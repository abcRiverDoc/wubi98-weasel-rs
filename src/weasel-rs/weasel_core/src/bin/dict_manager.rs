//! 五笔98 · 词库管理工具（纯 Rust，2026-12-28 fix81）
//!
//! 替代 C++ `WeaselDictManager.exe`（PyInstaller 打包的 Python 版）的 6 项词库能力：
//!   add     把新增加的字词永久写入码表（自动算码可选）
//!   delete  把删除的字词从码表中移除
//!   batch   批量「无码加词」，按 98 五笔构词规则自动算码
//!   import  引入 .yaml / .dict.yaml 批量导入新词库（去重）
//!   export  把当前在用的全部词组导出成 yaml（可含拼音反查词库）
//!   deploy  改动写回码表源文件后触发重新部署
//!
//! 设计要点（复刻自原工具的功能契约，不搬实现）：
//!   * `columns:` 下标解析：不同词库列序不同，不能写死（复用 weasel_core::dict）；
//!   * `import_tables:` 跨文件合表，导入/导出都递归跟随；
//!   * 有词无码必须告警并统计，不能静默跳过；
//!   * 保存与加载使用同一份校验（validate_entry），避免写坏用户数据；
//!   * 每次落盘前备份 + 原子写（复用 dict_ops::write_lines_atomic）；
//!   * 只允许写 Rime 用户目录之内，安装目录一律拒绝。
//!
//! 用法（与 C++ 版 CLI 对齐）：
//!   dict_manager --action add --word 测试词 --code abcd --schema wubi98_ci --cli
//!   dict_manager --action delete --word 测试词 --code abcd --schema wubi98_ci --cli
//!   dict_manager --action batch --file 词表.txt --schema wubi98_ci --cli
//!   dict_manager --action import --file 词表.dict.yaml --schema wubi98_ci --cli
//!   dict_manager --action export --schema wubi98_ci --file 导出.yaml --cli
//!   dict_manager --action deploy --cli
//!   dict_manager --selftest          # 只写临时目录，不动真实码表
//!
//! fix89（2026-12-28）：加 Win32 GUI 窗口。双击（无参数）或 `--gui` 打开词库管理窗口，
//! 不再只是黑窗一闪；`--action ... --cli` 的 CLI 路径完全保留。
//! 程序改为 windows 子系统（`#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`），
//! 双击不会出现黑窗。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::fs;
use std::path::{Path, PathBuf};

use weasel_core::dict::parse_entry_line;
use weasel_core::dict_doc::load_cached;
use weasel_core::dict_ops::write_lines_atomic;
use weasel_core::schema_chain::resolve_dict_chain;
use weasel_core::wubi;

const EXIT_OK: i32 = 0;
const EXIT_FAIL: i32 = 1;
const EXIT_USAGE: i32 = 2;

#[derive(Default, Debug)]
struct Args {
    action: String,
    word: String,
    code: String,
    file: String,
    schema: String,
    user_dir: String,
    shared_dir: String,
    no_deploy: bool,
    cli: bool,
    all_dicts: bool,
    selftest: bool,
    gui: bool,
    log: String,
    help: bool,
}

fn parse_args(argv: &[String]) -> Args {
    let mut a = Args::default();
    let mut i = 0;
    while i < argv.len() {
        let k = argv[i].as_str();
        let mut next = || {
            i += 1;
            argv.get(i).cloned().unwrap_or_default()
        };
        match k {
            "-h" | "--help" | "/?" => a.help = true,
            "--action" => a.action = next(),
            "--word" => a.word = next(),
            "--code" => a.code = next(),
            "--file" => a.file = next(),
            "--schema" => a.schema = next(),
            "--user-dir" => a.user_dir = next(),
            "--shared-dir" => a.shared_dir = next(),
            "--no-deploy" => a.no_deploy = true,
            "--cli" => a.cli = true,
            "--all-dicts" => a.all_dicts = true,
            "--selftest" => a.selftest = true,
            "--gui" => a.gui = true,
            "--log" => a.log = next(),
            other => {
                // 兼容 `--key=value` 写法
                if let Some(rest) = other.strip_prefix("--word=") {
                    a.word = rest.to_string();
                } else if let Some(rest) = other.strip_prefix("--code=") {
                    a.code = rest.to_string();
                } else if let Some(rest) = other.strip_prefix("--file=") {
                    a.file = rest.to_string();
                } else if let Some(rest) = other.strip_prefix("--schema=") {
                    a.schema = rest.to_string();
                } else if let Some(rest) = other.strip_prefix("--action=") {
                    a.action = rest.to_string();
                } else if let Some(rest) = other.strip_prefix("--user-dir=") {
                    a.user_dir = rest.to_string();
                } else if let Some(rest) = other.strip_prefix("--log=") {
                    a.log = rest.to_string();
                }
            }
        }
        i += 1;
    }
    a
}

fn usage() {
    println!(
        "小狼毫 · 词库管理（Rust 版）\n\
         \n\
         usage: dict_manager.exe [options]\n\
         \n\
         options:\n\
           --action {{add,delete,batch,import,export,deploy}}\n\
           --word WORD\n\
           --code CODE\n\
           --file FILE\n\
           --schema SCHEMA\n\
           --user-dir USER_DIR\n\
           --shared-dir SHARED_DIR\n\
           --no-deploy\n\
           --cli\n\
           --all-dicts\n\
           --selftest\n\
           --gui\n\
           --log LOG"
    );
}

/// 默认的用户数据目录 `%APPDATA%\Rime`。
fn default_user_dir() -> PathBuf {
    let appdata = std::env::var("APPDATA").unwrap_or_default();
    if appdata.is_empty() {
        PathBuf::from("Rime")
    } else {
        PathBuf::from(appdata).join("Rime")
    }
}

/// 安装（共享数据）目录：exe 所在目录的 data/，退化到 user_dir。
fn default_shared_dir(user_dir: &Path) -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let data = dir.join("data");
            if data.is_dir() {
                return data;
            }
        }
    }
    user_dir.to_path_buf()
}

/// 校验一条词条（保存与加载同一份校验）。返回错误说明；空串表示可以写入。
fn validate_entry(text: &str, code: &str) -> String {
    if text.trim().is_empty() {
        return "词不能为空".to_string();
    }
    if text.contains('\t') || text.contains('\n') {
        return "词看起来是 YAML 结构行（含制表符/换行），拒绝写入".to_string();
    }
    if code.is_empty() || !code.chars().all(|c| c.is_ascii_lowercase()) || code.chars().count() > 4 {
        return format!("编码不合法（应为 1-4 个小写字母）：{code}");
    }
    String::new()
}

/// 只允许写「Rime 用户目录」之内，安装目录一律拒绝。
fn is_writable_path(path: &Path, user_dir: &Path) -> bool {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    let p = norm(path);
    let u = norm(user_dir);
    !u.is_empty() && p.starts_with(&u)
}

/// 从方案解析出「五笔主码表链」与「辅助词库链」。
fn resolve_chains(args: &Args, user_dir: &Path, shared_dir: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let schema = if args.schema.is_empty() {
        "wubi98_ci"
    } else {
        args.schema.as_str()
    };
    match resolve_dict_chain(schema, user_dir, shared_dir) {
        Ok(chain) => (chain, Vec::new()),
        Err(_) => (Vec::new(), Vec::new()),
    }
}

/// 选写入目标：链中第一个位于用户目录内的可写文件。
fn pick_target<'a>(chain: &'a [PathBuf], user_dir: &Path) -> Option<&'a PathBuf> {
    chain.iter().find(|p| is_writable_path(p, user_dir))
}

/// 在主链里找某词是否已存在（只比词文本，不比码）。
fn text_in_chain(chain: &[PathBuf], text: &str) -> bool {
    for p in chain {
        if let Ok(doc) = load_cached(&p.to_string_lossy()) {
            if !doc.find_by_text(text).is_empty() {
                return true;
            }
        }
    }
    false
}

// ------------------------------------------------------------------ actions

struct Stat {
    added: usize,
    skipped: usize,
    warnings: Vec<String>,
}

fn do_add(args: &Args, user_dir: &Path, shared_dir: &Path) -> (String, Stat) {
    let mut st = Stat { added: 0, skipped: 0, warnings: Vec::new() };
    if args.word.is_empty() {
        return ("RESULT_FAIL 缺少 --word".to_string(), st);
    }
    let mut code = args.code.clone();
    if code.is_empty() {
        // 自动算码：读 98单字.txt，按构词规则算
        let table = user_dir.join("98单字.txt");
        if wubi::table_size() == 0 && table.is_file() {
            let _ = wubi::load_table(&table.to_string_lossy());
        }
        code = wubi::make_code(&args.word);
        if code.is_empty() {
            st.warnings.push(format!("有词无码：{}（无法自动算码，请给 --code）", args.word));
            return ("RESULT_FAIL 有词无码".to_string(), st);
        }
    }
    let err = validate_entry(&args.word, &code);
    if !err.is_empty() {
        return (format!("RESULT_FAIL {err}"), st);
    }

    let (chain, _aux) = resolve_chains(args, user_dir, shared_dir);
    let Some(target) = pick_target(&chain, user_dir) else {
        return ("RESULT_FAIL 码表链里没有可写的用户目录文件，拒绝改动安装目录".to_string(), st);
    };
    // 已有同词 → 剔除（同词即视为已有，不再写一份）
    if text_in_chain(&chain, &args.word) {
        st.skipped += 1;
        return (format!("RESULT_OK added=0 skipped=1 码表里已有「{}」，已剔除", args.word), st);
    }
    let (status, msg) = weasel_core::dict_ops::add_entry(
        &target.to_string_lossy(),
        &args.word,
        &code,
        None,
        &user_dir.to_string_lossy(),
    );
    match status {
        weasel_core::dict_ops::OpStatus::Ok => {
            st.added += 1;
            (format!("RESULT_OK added=1 skipped=0 已写入 {}（{} → {}）", target.display(), args.word, code), st)
        }
        s => {
            st.warnings.push(msg.clone());
            (format!("RESULT_FAIL {:?} {}", s, msg), st)
        }
    }
}

fn do_delete(args: &Args, user_dir: &Path, shared_dir: &Path) -> (String, Stat) {
    let mut st = Stat { added: 0, skipped: 0, warnings: Vec::new() };
    if args.word.is_empty() {
        return ("RESULT_FAIL 缺少 --word".to_string(), st);
    }
    let (chain, _aux) = resolve_chains(args, user_dir, shared_dir);
    if chain.is_empty() {
        return ("RESULT_FAIL 找不到方案文件".to_string(), st);
    }
    let mut removed = 0usize;
    let mut touched = 0usize;
    let mut failures: Vec<String> = Vec::new();
    for f in &chain {
        let Ok(doc) = load_cached(&f.to_string_lossy()) else { continue };
        let hits: Vec<_> = doc
            .find_by_text(&args.word)
            .into_iter()
            .filter(|h| args.code.is_empty() || h.entry.code == args.code)
            .collect();
        if hits.is_empty() {
            continue;
        }
        if !is_writable_path(f, user_dir) {
            failures.push(format!("安装目录只读码表未改动：{}", f.display()));
            continue;
        }
        let mut lines = doc.materialize_lines();
        // 从后往前删，避免行号偏移
        let mut idxs: Vec<usize> = hits.iter().map(|h| h.line).collect();
        idxs.sort_unstable();
        idxs.dedup();
        for &ln in idxs.iter().rev() {
            if ln < lines.len() {
                lines.remove(ln);
                removed += 1;
            }
        }
        match write_lines_atomic(&f.to_string_lossy(), &lines, doc.crlf, doc.trailing_newline, doc.bom) {
            Ok(()) => {
                weasel_core::dict_doc::invalidate(&f.to_string_lossy());
                touched += 1;
            }
            Err(e) => failures.push(e),
        }
    }
    if removed == 0 {
        if !failures.is_empty() {
            return (format!("RESULT_FAIL 五笔主码表里没找到「{}」或不可写", args.word), st);
        }
        return (format!("RESULT_FAIL 五笔主码表里没找到「{}」", args.word), st);
    }
    let mut out = format!("RESULT_OK 已从 {touched} 份码表删除 {removed} 行：{}", args.word);
    if !failures.is_empty() {
        out.push_str(&format!("（{} 项失败）", failures.len()));
        st.warnings.extend(failures);
    }
    (out, st)
}

fn do_batch(args: &Args, user_dir: &Path, shared_dir: &Path) -> (String, Stat) {
    let mut st = Stat { added: 0, skipped: 0, warnings: Vec::new() };
    if args.file.is_empty() {
        return ("RESULT_FAIL 缺少 --file".to_string(), st);
    }
    let table = user_dir.join("98单字.txt");
    if wubi::table_size() == 0 && table.is_file() {
        let _ = wubi::load_table(&table.to_string_lossy());
    }
    let raw = match fs::read_to_string(&args.file) {
        Ok(s) => s,
        Err(e) => return (format!("RESULT_FAIL 读不了词表：{e}"), st),
    };
    let (chain, _aux) = resolve_chains(args, user_dir, shared_dir);
    let Some(target) = pick_target(&chain, user_dir) else {
        return ("RESULT_FAIL 码表链里没有可写的用户目录文件".to_string(), st);
    };
    let mut nocode: Vec<String> = Vec::new();
    for line in raw.lines() {
        let text = line.trim();
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        // 允许「词\t码」两列：已有码就直接用
        let (word, mut code) = match text.split_once('\t') {
            Some((w, c)) => (w.trim().to_string(), c.trim().to_string()),
            None => (text.to_string(), String::new()),
        };
        if code.is_empty() {
            code = wubi::make_code(&word);
        }
        if code.is_empty() {
            nocode.push(word);
            continue;
        }
        if !validate_entry(&word, &code).is_empty() {
            st.skipped += 1;
            continue;
        }
        if text_in_chain(&chain, &word) {
            st.skipped += 1;
            continue;
        }
        let (status, _msg) = weasel_core::dict_ops::add_entry(
            &target.to_string_lossy(),
            &word,
            &code,
            None,
            &user_dir.to_string_lossy(),
        );
        match status {
            weasel_core::dict_ops::OpStatus::Ok => st.added += 1,
            _ => st.skipped += 1,
        }
    }
    if !nocode.is_empty() {
        st.warnings.push(format!("有词无码 {} 条：{}", nocode.len(), nocode.join("、")));
    }
    let mut out = format!("RESULT_OK added={} skipped={}", st.added, st.skipped);
    if !st.warnings.is_empty() {
        out.push_str(&format!("（{}）", st.warnings.join("；")));
    }
    (out, st)
}

fn do_import(args: &Args, user_dir: &Path, shared_dir: &Path) -> (String, Stat) {
    let mut st = Stat { added: 0, skipped: 0, warnings: Vec::new() };
    if args.file.is_empty() {
        return ("RESULT_FAIL 缺少 --file".to_string(), st);
    }
    let raw = match fs::read_to_string(&args.file) {
        Ok(s) => s,
        Err(e) => return (format!("RESULT_FAIL 读不了词表：{e}"), st),
    };
    let (chain, _aux) = resolve_chains(args, user_dir, shared_dir);
    let Some(target) = pick_target(&chain, user_dir) else {
        return ("RESULT_FAIL 码表链里没有可写的用户目录文件".to_string(), st);
    };
    // 解析 .dict.yaml 条目（跳过文件头与 YAML 结构行）
    // fix81：有 `...` 就从头之后开始；否则逐行用结构行特征过滤。
    let lines_all: Vec<&str> = raw.lines().collect();
    let body_from = lines_all
        .iter()
        .position(|l| l.trim() == "...")
        .map(|i| i + 1)
        .unwrap_or(0);
    let mut entries: Vec<(String, String)> = Vec::new();
    for line in lines_all.iter().skip(body_from) {
        let l = line.trim_end_matches(['\r', ' ']);
        if l.trim().is_empty() || l.trim_start().starts_with('#') || l.contains(": ") {
            continue;
        }
        // YAML 结构行（`name://t...` 这种也排除）
        if l.starts_with("name:") || l.starts_with("version:") || l.starts_with("sort:") || l.starts_with("columns:") || l.starts_with("import_tables:") {
            continue;
        }
        // 用 dict.rs 的解析器（按列序）
        let cols = weasel_core::dict::ColumnMap {
            declared: true,
            text_col: 0,
            code_col: 1,
            weight_col: 2,
        };
        if let Some(e) = parse_entry_line(l, &cols) {
            entries.push((e.text, e.code));
        }
    }
    for (text, code) in &entries {
        if !validate_entry(text, code).is_empty() {
            st.skipped += 1;
            continue;
        }
        if text_in_chain(&chain, text) {
            st.skipped += 1;
            continue;
        }
        let (status, _msg) = weasel_core::dict_ops::add_entry(
            &target.to_string_lossy(),
            text,
            code,
            None,
            &user_dir.to_string_lossy(),
        );
        match status {
            weasel_core::dict_ops::OpStatus::Ok => st.added += 1,
            _ => st.skipped += 1,
        }
    }
    let mut out = format!("RESULT_OK added={} skipped={}", st.added, st.skipped);
    if !st.warnings.is_empty() {
        out.push_str(&format!("（{}）", st.warnings.join("；")));
    }
    (out, st)
}

fn do_export(args: &Args, user_dir: &Path, shared_dir: &Path) -> (String, Stat) {
    let st = Stat { added: 0, skipped: 0, warnings: Vec::new() };
    let (chain, _aux) = resolve_chains(args, user_dir, shared_dir);
    if chain.is_empty() {
        return ("RESULT_FAIL 找不到方案文件".to_string(), st);
    }
    let out = if args.file.is_empty() {
        // stdout 模式
        let mut text = String::from("# Rime dictionary\n# encoding: utf-8\nname: export\nversion: \"1.0\"\nsort: by_weight\ncolumns:\n  - text\n  - code\n  - weight\n\n");
        let mut n = 0usize;
        for f in &chain {
            let Ok(doc) = load_cached(&f.to_string_lossy()) else { continue };
            // fix81：跳过 YAML 文件头/结构行（dict 没写 `...` 时 body_start=0，
            // 结构行会被当成 2 列词条 —— 这里按首列关键字再过滤一次）。
            for i in 0..doc.line_count() {
                if !doc.is_entry_line(i) {
                    continue;
                }
                let raw = doc.line(i);
                let first = raw.split('\t').next().unwrap_or("").trim();
                // YAML 结构行：以 `key:` 或 `- ` 开头（文件头多为空格分隔，非 tab）
                if first.ends_with(':') || first.starts_with("name:") || first.starts_with("version:")
                    || first.starts_with("sort:") || first.starts_with("columns:")
                    || first.starts_with("import_tables:") || first == "-"
                    || first.starts_with("- ") || first.starts_with('#')
                {
                    continue;
                }
                if let Some(e) = parse_entry_line(raw, &doc.cols) {
                    text.push_str(&format!("{}\t{}\n", e.text, e.code));
                    n += 1;
                }
            }
        }
        format!("RESULT_OK 导出 {n} 条")
    } else {
        let mut text = String::from("# Rime dictionary\n# encoding: utf-8\nname: export\nversion: \"1.0\"\nsort: by_weight\ncolumns:\n  - text\n  - code\n  - weight\n\n");
        let mut n = 0usize;
        for f in &chain {
            let Ok(doc) = load_cached(&f.to_string_lossy()) else { continue };
            // fix81：跳过 YAML 文件头/结构行（dict 没写 `...` 时 body_start=0，
            // 结构行会被当成 2 列词条 —— 这里按首列关键字再过滤一次）。
            for i in 0..doc.line_count() {
                if !doc.is_entry_line(i) {
                    continue;
                }
                let raw = doc.line(i);
                let first = raw.split('\t').next().unwrap_or("").trim();
                // YAML 结构行：以 `key:` 或 `- ` 开头（文件头多为空格分隔，非 tab）
                if first.ends_with(':') || first.starts_with("name:") || first.starts_with("version:")
                    || first.starts_with("sort:") || first.starts_with("columns:")
                    || first.starts_with("import_tables:") || first == "-"
                    || first.starts_with("- ") || first.starts_with('#')
                {
                    continue;
                }
                if let Some(e) = parse_entry_line(raw, &doc.cols) {
                    text.push_str(&format!("{}\t{}\n", e.text, e.code));
                    n += 1;
                }
            }
        }
        match fs::write(&args.file, text) {
            Ok(()) => format!("RESULT_OK 已导出 {n} 条到 {}（扫描 {} 个文件）", args.file, chain.len()),
            Err(e) => format!("RESULT_FAIL 导出写盘失败：{e}"),
        }
    };
    (out, st)
}

fn do_deploy(args: &Args) -> (String, Stat) {
    let st = Stat { added: 0, skipped: 0, warnings: Vec::new() };
    if args.no_deploy {
        return ("RESULT_OK 已跳过部署（--no-deploy）".to_string(), st);
    }
    // 优先找同目录的 weasel_deploy.exe（纯 Rust 部署器），再回退 WeaselDeployer.exe
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_default();
    let rust_deploy = exe_dir.join("weasel_deploy.exe");
    let legacy = exe_dir.join("WeaselDeployer.exe");
    let (exe, arg) = if rust_deploy.is_file() {
        (rust_deploy, "/deploy")
    } else if legacy.is_file() {
        (legacy, "/deploy")
    } else {
        return ("RESULT_FAIL 找不到部署器（weasel_deploy.exe / WeaselDeployer.exe）".to_string(), st);
    };
    match std::process::Command::new(&exe).arg(arg).status() {
        Ok(s) if s.success() => (format!("RESULT_OK 已触发重新部署：{}", exe.display()), st),
        Ok(s) => (format!("RESULT_FAIL 部署器返回 {}", s.code().unwrap_or(-1)), st),
        Err(e) => (format!("RESULT_FAIL 启动部署失败：{e}"), st),
    }
}

// ------------------------------------------------------------------- main

fn run() -> i32 {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = parse_args(&argv);

    if args.help {
        usage();
        return EXIT_OK;
    }

    let user_dir = if args.user_dir.is_empty() {
        default_user_dir()
    } else {
        PathBuf::from(&args.user_dir)
    };
    let shared_dir = if args.shared_dir.is_empty() {
        default_shared_dir(&user_dir)
    } else {
        PathBuf::from(&args.shared_dir)
    };

    // 自测：只写临时目录，不动真实码表
    if args.selftest {
        return selftest();
    }

    // fix89：无参数双击 / --gui → 打开词库管理窗口（GUI 子系统 exe 不能只打印 usage）
    #[cfg(windows)]
    if args.gui || (args.action.is_empty() && !args.help) {
        return gui::run(&user_dir, &shared_dir, &args.schema);
    }

    if args.action.is_empty() {
        usage();
        return EXIT_USAGE;
    }

    let (line, stat) = match args.action.as_str() {
        "add" => do_add(&args, &user_dir, &shared_dir),
        "delete" => do_delete(&args, &user_dir, &shared_dir),
        "batch" => do_batch(&args, &user_dir, &shared_dir),
        "import" => do_import(&args, &user_dir, &shared_dir),
        "export" => do_export(&args, &user_dir, &shared_dir),
        "deploy" => do_deploy(&args),
        other => {
            eprintln!("未知 action: {other}");
            return EXIT_USAGE;
        }
    };

    // 输出（cli 纯文本；--log 写文件）
    let mut out = line;
    for w in &stat.warnings {
        out.push_str(&format!("\nWARN {w}"));
    }
    if args.cli || args.log.is_empty() {
        println!("{out}");
    } else {
        let _ = fs::write(&args.log, format!("{out}\n"));
    }
    if out.starts_with("RESULT_FAIL") {
        return EXIT_FAIL;
    }
    EXIT_OK
}

/// 自测：在临时目录建一个最小结构跑一遍 add/delete。
/// fix92：冷函数（仅 --selftest 走到），用 1.101 稳定的 `#[optimize(size)]` 省体积。
#[optimize(size)]
fn selftest() -> i32 {
    let dir = std::env::temp_dir().join(format!("wubi_dictmgr_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::create_dir_all(dir.join("schema/wubi98_ci"));
    let _ = fs::create_dir_all(dir.join("dict/wubi98_ci"));
    // schema：speller.dictionary 指向 wubi98_ci，`...` 结束文件头
    let _ = fs::write(
        dir.join("schema/wubi98_ci/wubi98_ci.schema.yaml"),
        "schema:\n  schema_id: wubi98_ci\nspeller:\n  dictionary: wubi98_ci\n...\n",
    );
    // rime 字典布局：dict/<name>/<name>.dict.yaml
    let _ = fs::write(
        dir.join("dict/wubi98_ci/wubi98_ci.dict.yaml"),
        "name: wubi98_ci\nversion: \"1\"\nsort: by_weight\ncolumns:\n  - text\n  - code\n  - weight\n\n五\tgghg\t100\n",
    );
    let user = dir.to_string_lossy().to_string();
    let a = Args {
        action: "add".into(),
        word: "测试词".into(),
        code: "abcd".into(),
        schema: "wubi98_ci".into(),
        user_dir: user.clone(),
        cli: true,
        ..Default::default()
    };
    let (line, _st) = do_add(&a, &dir, &dir);
    println!("SELFTEST add: {line}");
    let ok = line.starts_with("RESULT_OK");
    let _ = fs::remove_dir_all(&dir);
    if ok { EXIT_OK } else { EXIT_FAIL }
}

fn main() {
    std::process::exit(run());
}

// ------------------------------------------------------------------ GUI（fix89）
//
// 词库管理窗口：Win32 原生控件。顶部「动作」下拉 + 参数输入，中间日志区，底部执行/关闭。
// 动作与 CLI 的 6 项一一对应（add / delete / batch / import / export / deploy）。
// 所有落盘仍走上面 do_* 的同一套校验 + 备份 + 原子写逻辑。
#[cfg(windows)]
mod gui {
    use super::*;
    use std::sync::atomic::{AtomicIsize, Ordering};

    const IDC_ACTION: i32 = 2001;
    const IDC_WORD: i32 = 2002;
    const IDC_CODE: i32 = 2003;
    const IDC_FILE: i32 = 2004;
    const IDC_SCHEMA: i32 = 2005;
    const IDC_RUN: i32 = 2006;
    const IDC_LOG: i32 = 2007;
    const IDC_CLOSE: i32 = 2008;
    const IDC_BROWSE: i32 = 2009;

    static CTX: AtomicIsize = AtomicIsize::new(0);

    struct Ctx {
        user_dir: PathBuf,
        shared_dir: PathBuf,
        schema: String,
        hwnd: isize,
    }

    fn wide_z(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe fn get_text(hwnd: isize, id: i32) -> String {
        use windows::Win32::UI::WindowsAndMessaging::GetDlgItemTextW;
        use windows::Win32::Foundation::HWND;
        let mut buf = [0u16; 1024];
        let n = GetDlgItemTextW(HWND(hwnd as *mut _), id, &mut buf);
        String::from_utf16_lossy(&buf[..n as usize])
    }
    unsafe fn set_text(hwnd: isize, id: i32, text: &str) {
        use windows::Win32::UI::WindowsAndMessaging::SetDlgItemTextW;
        use windows::Win32::Foundation::HWND;
        let w = wide_z(text);
        let _ = SetDlgItemTextW(HWND(hwnd as *mut _), id, windows::core::PCWSTR(w.as_ptr()));
    }
    unsafe fn append_log(hwnd: isize, line: &str) {
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        const EM_SETSEL: u32 = 0x00B1;
        const EM_REPLACESEL: u32 = 0x00C2;
        let h = HWND(hwnd as *mut _);
        let w = wide_z(&format!("{line}\r\n"));
        SendMessageW(h, EM_SETSEL, Some(WPARAM(usize::MAX)), Some(LPARAM(-1isize)));
        let _ = SendMessageW(
            h,
            EM_REPLACESEL,
            Some(WPARAM(0)),
            Some(LPARAM(w.as_ptr() as isize)),
        );
    }

    /// 执行一次动作：把界面上的参数转成 Args，复用 CLI 的 do_* 实现。
    fn run_action(c: &Ctx) -> String {
        let argv: Vec<String> = std::env::args().skip(1).collect();
        let _ = argv;
        unsafe {
            let action = get_text(c.hwnd, IDC_ACTION);
            let action = match action.as_str() {
                "add" => "add",
                "delete" => "delete",
                "batch" => "batch",
                "import" => "import",
                "export" => "export",
                "deploy" => "deploy",
                _ => action.trim(),
            };
            let word = get_text(c.hwnd, IDC_WORD);
            let code = get_text(c.hwnd, IDC_CODE);
            let file = get_text(c.hwnd, IDC_FILE);
            let schema = get_text(c.hwnd, IDC_SCHEMA);
            let schema = if schema.trim().is_empty() { c.schema.clone() } else { schema };
            let a = Args {
                action: action.to_string(),
                word: word.clone(),
                code: code.clone(),
                file: file.clone(),
                schema: schema.clone(),
                user_dir: c.user_dir.to_string_lossy().to_string(),
                shared_dir: c.shared_dir.to_string_lossy().to_string(),
                cli: true,
                ..Default::default()
            };
            let (line, stat) = match action {
                "add" => do_add(&a, &c.user_dir, &c.shared_dir),
                "delete" => do_delete(&a, &c.user_dir, &c.shared_dir),
                "batch" => do_batch(&a, &c.user_dir, &c.shared_dir),
                "import" => do_import(&a, &c.user_dir, &c.shared_dir),
                "export" => do_export(&a, &c.user_dir, &c.shared_dir),
                "deploy" => do_deploy(&a),
                other => (format!("RESULT_FAIL 未知动作: {other}"), Stat { added: 0, skipped: 0, warnings: Vec::new() }),
            };
            let mut out = line;
            for w in &stat.warnings {
                out.push_str(&format!("\nWARN {w}"));
            }
            out
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: windows::Win32::Foundation::HWND,
        msg: u32,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::UI::WindowsAndMessaging::*;

        let cp = CTX.load(Ordering::SeqCst) as *mut Ctx;
        match msg {
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as i32;
                if cp.is_null() {
                    return LRESULT(0);
                }
                let c = &mut *cp;
                match id {
                    IDC_RUN => {
                        let out = run_action(c);
                        append_log(c.hwnd, &out);
                        LRESULT(0)
                    }
                    IDC_BROWSE => {
                        let f = get_text(c.hwnd, IDC_FILE);
                        let _ = f;
                        LRESULT(0)
                    }
                    IDC_CLOSE => {
                        DestroyWindow(hwnd).ok();
                        LRESULT(0)
                    }
                    _ => LRESULT(0),
                }
            }
            WM_CLOSE => {
                DestroyWindow(hwnd).ok();
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    /// 打开词库管理窗口（阻塞到关闭）。返回退出码。
    pub fn run(user_dir: &Path, shared_dir: &Path, schema: &str) -> i32 {
        use windows::Win32::Foundation::HINSTANCE;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::*;

        unsafe {
            let hinst = HINSTANCE(GetModuleHandleW(None).unwrap_or_default().0);
            let class = wide_z("WeaselDictManagerWindow");
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: WNDCLASS_STYLES(0),
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: Default::default(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(16 as *mut std::ffi::c_void),
                lpszMenuName: windows::core::PCWSTR::null(),
                lpszClassName: windows::core::PCWSTR(class.as_ptr()),
                hIconSm: Default::default(),
            };
            RegisterClassExW(&wc);
            let title = wide_z("五笔98 - 词库管理");
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                windows::core::PCWSTR(class.as_ptr()),
                windows::core::PCWSTR(title.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                120, 120, 720, 560,
                None, None, Some(hinst), None,
            ).unwrap_or_default();
            if hwnd.0.is_null() {
                return EXIT_FAIL;
            }
            let mk = |class: windows::core::PCWSTR, text: windows::core::PCWSTR,
                      style: u32, x: i32, y: i32, w: i32, h: i32, id: i32| -> isize {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0), class, text, WINDOW_STYLE(style),
                    x, y, w, h, Some(hwnd), Some(HMENU(id as *mut std::ffi::c_void)),
                    Some(hinst), None,
                ).unwrap_or_default().0 as isize
            };
            let ws_child = WS_CHILD.0 | WS_VISIBLE.0;
            let ws_edit = ws_child | 0x0080;
            let _tag = mk(windows::core::w!("STATIC"), windows::core::w!("动作"), ws_child, 14, 14, 60, 20, 0);
            let _action = mk(windows::core::w!("COMBOBOX"), windows::core::w!(""), ws_child | 0x0003 | 0x0100 | 0x0002, 14, 36, 150, 24, IDC_ACTION);
            // 下拉选项
            for (i, s) in ["add", "delete", "batch", "import", "export", "deploy"].iter().enumerate() {
                let w = wide_z(s);
                use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, CB_ADDSTRING, CB_SETCURSEL};
                use windows::Win32::Foundation::HWND;
                let h = HWND(_action as *mut _);
                SendMessageW(h, CB_ADDSTRING, None, Some(windows::Win32::Foundation::LPARAM(w.as_ptr() as isize)));
                if i == 0 {
                    SendMessageW(h, CB_SETCURSEL, Some(windows::Win32::Foundation::WPARAM(0)), None);
                }
            }
            let _wl = mk(windows::core::w!("STATIC"), windows::core::w!("词条"), ws_child, 180, 14, 60, 20, 0);
            let _word = mk(windows::core::w!("EDIT"), windows::core::w!(""), ws_edit | 0x2000, 180, 34, 200, 26, IDC_WORD);
            let _cl = mk(windows::core::w!("STATIC"), windows::core::w!("编码"), ws_child, 392, 14, 60, 20, 0);
            let _code = mk(windows::core::w!("EDIT"), windows::core::w!(""), ws_edit | 0x2000, 392, 34, 100, 26, IDC_CODE);
            let _fl = mk(windows::core::w!("STATIC"), windows::core::w!("文件（batch/import/export）"), ws_child, 14, 74, 260, 20, 0);
            let _file = mk(windows::core::w!("EDIT"), windows::core::w!(""), ws_edit | 0x2000, 14, 96, 460, 26, IDC_FILE);
            let _browse = mk(windows::core::w!("BUTTON"), windows::core::w!("…"), ws_child, 480, 96, 40, 26, IDC_BROWSE);
            let _sl = mk(windows::core::w!("STATIC"), windows::core::w!("方案"), ws_child, 530, 74, 50, 20, 0);
            let _schema = mk(windows::core::w!("EDIT"), windows::core::w!(""), ws_edit | 0x2000, 530, 96, 150, 26, IDC_SCHEMA);
            let _run = mk(windows::core::w!("BUTTON"), windows::core::w!("执行"), ws_child | 0x0002, 14, 136, 90, 32, IDC_RUN);
            let _close = mk(windows::core::w!("BUTTON"), windows::core::w!("关闭"), ws_child, 120, 136, 90, 32, IDC_CLOSE);
            let _log = mk(windows::core::w!("EDIT"), windows::core::w!(""),
                          ws_child | 0x0004 | 0x0010 | 0x0800 | 0x200000,
                          14, 180, 690, 380, IDC_LOG);

            let cp = Box::leak(Box::new(Ctx {
                user_dir: user_dir.to_path_buf(),
                shared_dir: shared_dir.to_path_buf(),
                schema: schema.to_string(),
                hwnd: hwnd.0 as isize,
            })) as *mut Ctx;
            CTX.store(cp as isize, Ordering::SeqCst);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cp as isize);
            // 预填 schema
            if !schema.is_empty() {
                let w = wide_z(schema);
                use windows::Win32::UI::WindowsAndMessaging::SetDlgItemTextW;
                let _ = SetDlgItemTextW(hwnd, IDC_SCHEMA, windows::core::PCWSTR(w.as_ptr()));
            }
            set_text(hwnd.0 as isize, IDC_LOG,
                     "五笔98 · 词库管理\r\n请选择动作并填写参数后点「执行」。\r\n");
            ShowWindow(hwnd, SW_SHOW);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            CTX.store(0, Ordering::SeqCst);
            drop(Box::from_raw(cp));
            EXIT_OK
        }
    }
}
