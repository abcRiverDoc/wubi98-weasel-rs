//! 覆盖库命令行工具：备份 / 恢复 / 按方案导入导出。
//!
//! 为什么不做上游 weasel 那套 `/dict backup|restore`（Rime userdb）：
//!   本项目的「词典」是 `candidate_overrides.db`（候选覆盖库），
//!   用户目录里**根本没有 `*.userdb`** —— 实测 `find %APPDATA%\Rime -name "*.userdb"`
//!   零结果。Rime 的 userdb 快照在本项目用不上，需要的是覆盖库的备份恢复。
//!
//! 数据格式直接复用 `override_db::record_to_wire`（`\x1f` 分隔的六字段），
//! 与 IPC 用的是同一套编码，不会出现「备份文件解析不了」的两套格式。
//!
//! 用法：
//!   dict_cli list                        列出各方案的覆盖条数
//!   dict_cli backup  <file>              导出全部覆盖记录
//!   dict_cli restore <file>              从备份合并导入（按 schema 自动归位）
//!   dict_cli export  <schema> <file>     只导出某个方案
//!   dict_cli import  <schema> <file>     只导入某个方案（文件里的 schema 会被强制替换）

use std::path::PathBuf;

use weasel_core::override_db;

const EXIT_USAGE: i32 = 2;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(run(&args));
}

fn usage() {
    eprintln!("用法: dict_cli <command> [参数]");
    eprintln!();
    eprintln!("  list                     列出各方案的覆盖条数");
    eprintln!("  backup  <file>           导出全部覆盖记录");
    eprintln!("  restore <file>           从备份合并导入");
    eprintln!("  export  <schema> <file>  只导出某个方案");
    eprintln!("  import  <schema> <file>  只导入某个方案");
}

/// 默认 `%APPDATA%\Rime\candidate_overrides.db`；
/// `WEASEL_OVERRIDE_DB` 可覆盖（测试与多用户环境）。
fn db_path() -> PathBuf {
    if let Ok(p) = std::env::var("WEASEL_OVERRIDE_DB") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    let appdata = std::env::var("APPDATA").unwrap_or_default();
    PathBuf::from(appdata)
        .join("Rime")
        .join("candidate_overrides.db")
}

fn run(args: &[String]) -> i32 {
    let Some(cmd) = args.first().map(String::as_str) else {
        usage();
        return EXIT_USAGE;
    };
    if cmd == "help" || cmd == "--help" || cmd == "-h" || cmd == "/?" {
        usage();
        return 0;
    }

    let path = db_path();
    if !override_db::open(&path.to_string_lossy()) {
        eprintln!("无法打开覆盖库: {}", path.display());
        return 1;
    }

    let code = match cmd {
        "list" if args.len() == 1 => cmd_list(),
        "backup" if args.len() == 2 => cmd_backup(&args[1]),
        "restore" if args.len() == 2 => cmd_restore(&args[1], None),
        "export" if args.len() == 3 => cmd_export(&args[1], &args[2]),
        "import" if args.len() == 3 => cmd_restore(&args[2], Some(args[1].as_str())),
        _ => {
            usage();
            EXIT_USAGE
        }
    };

    override_db::close();
    code
}

fn cmd_list() -> i32 {
    let records = override_db::all_records();
    if records.is_empty() {
        println!("（覆盖库为空）");
        return 0;
    }
    // 按 schema 聚合：BTreeMap 保证输出顺序稳定。
    let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
    for r in &records {
        *counts.entry(r.schema_id.clone()).or_insert(0) += 1;
    }
    println!("{:<28} {:>8}", "方案", "条数");
    for (schema, n) in &counts {
        println!("{schema:<28} {n:>8}");
    }
    println!("{:<28} {:>8}", "合计", records.len());
    0
}

fn cmd_backup(file: &str) -> i32 {
    let records = override_db::all_records();
    let wire = override_db::records_to_wire(&records);
    match std::fs::write(file, wire) {
        Ok(_) => {
            println!("已导出 {} 条到 {file}", records.len());
            0
        }
        Err(e) => {
            eprintln!("写入失败: {e}");
            1
        }
    }
}

/// `force_schema` 为 `Some` 时，把文件里每条记录的 schema 都改成它（`import` 用）。
fn cmd_restore(file: &str, force_schema: Option<&str>) -> i32 {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("读取失败: {e}");
            return 1;
        }
    };
    let mut records = override_db::records_from_wire(&text);
    if records.is_empty() {
        eprintln!("文件里没有有效记录: {file}");
        return 1;
    }
    if let Some(schema) = force_schema {
        for r in &mut records {
            r.schema_id = schema.to_string();
        }
    }

    let mut ok = 0usize;
    let mut fail = 0usize;
    for r in &records {
        if override_db::put(r) {
            ok += 1;
        } else {
            fail += 1;
        }
    }
    println!("导入 {ok} 条{}", if fail > 0 { format!("，失败 {fail} 条") } else { String::new() });
    if fail > 0 {
        1
    } else {
        0
    }
}

fn cmd_export(schema: &str, file: &str) -> i32 {
    let records = override_db::query_schema(schema);
    if records.is_empty() {
        eprintln!("方案 {schema} 没有覆盖记录");
        return 1;
    }
    let wire = override_db::records_to_wire(&records);
    match std::fs::write(file, wire) {
        Ok(_) => {
            println!("已导出 {schema} 的 {} 条到 {file}", records.len());
            0
        }
        Err(e) => {
            eprintln!("写入失败: {e}");
            1
        }
    }
}
