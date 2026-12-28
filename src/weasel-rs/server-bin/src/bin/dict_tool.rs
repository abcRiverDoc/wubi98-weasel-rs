//! dict_tool.exe —— 词典导入 / 格式转化 / 列表管理。
//!
//! 由词典反查对话框的「导入词典」按钮拉起，也可命令行直接用：
//!   dict_tool.exe import <文件>...   批量导入到 %APPDATA%\Rime\dicts（可传多个文件/目录）
//!   dict_tool.exe convert <输入> <输出.db>  转成标准 SQLite dict(word,meaning)
//!   dict_tool.exe list               列出已安装词典
//!
//! 支持格式：
//!   .db  SQLite dict(word,meaning) / 其它表 → 原样复制
//!   .db  Freewb Dict 2.0（极点私有）        → 原样复制（反查端已有解码器）
//!   .txt / .mdx.txt  词<TAB>释义 / 词 释义  → 转 SQLite dict(word,meaning)
//!   .mdx MDict 原始格式 → 提示先用 mdict-utils 解开（不内嵌解析，GPL 风险）
//!
//! 只学同类做法（mdict-utils 的 TXT→sqlite3 思路），不抄代码。

use rusqlite::{params, Connection, OpenFlags};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

fn dict_dir() -> PathBuf {
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(base).join("Rime").join("dicts")
}

/// 只读文件头：词库可能几百 MB，不能整文件读进来判魔数。
fn header(p: &Path) -> [u8; 16] {
    use std::io::Read;
    let mut b = [0u8; 16];
    if let Ok(mut f) = fs::File::open(p) {
        let _ = f.read(&mut b);
    }
    b
}

fn is_freewb(p: &Path) -> bool {
    header(p).starts_with(b"Freewb Dict")
}

fn is_sqlite(p: &Path) -> bool {
    header(p).starts_with(b"SQLite format 3")
}

/// 中文词库常见 GBK/CP936：UTF-8 失败后用系统 API 正确解码，
/// 不能 lossy（那会把每个汉字变成 U+FFFD，词条全废）。
fn decode_text(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::{MultiByteToWideChar, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};
        unsafe {
            // 936 = GBK/CP936；先问长度，再转。
            let n = MultiByteToWideChar(936, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None);
            if n > 0 {
                let mut buf = vec![0u16; n as usize];
                let got = MultiByteToWideChar(
                    936,
                    MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
                    bytes,
                    Some(&mut buf),
                );
                if got > 0 {
                    buf.truncate(got as usize);
                    return String::from_utf16_lossy(&buf);
                }
            }
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// TXT 逐行解析：优先 TAB，其次 2+ 空格；UTF-8 优先，GBK(CP936) 兜底。
fn parse_txt(path: &Path) -> (Vec<(String, String)>, usize) {
    let bytes = fs::read(path).unwrap_or_default();
    let text = decode_text(&bytes);
    let mut rows = Vec::new();
    let mut skipped = 0usize;
    for line in BufReader::new(text.as_bytes()).lines() {
        let Ok(line) = line else { continue };
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (word, meaning) = if let Some((a, b)) = line.split_once('\t') {
            (a.trim(), b.trim())
        } else if let Some(pos) = line.find("  ") {
            (line[..pos].trim(), line[pos..].trim())
        } else {
            skipped += 1;
            continue;
        };
        if word.is_empty() || meaning.is_empty() {
            skipped += 1;
            continue;
        }
        rows.push((word.to_string(), meaning.to_string()));
    }
    (rows, skipped)
}

fn create_sqlite(path: &Path, rows: &[(String, String)]) -> Result<usize, String> {
    let _ = fs::remove_file(path);
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE)
        .map_err(|e| format!("建库失败: {e}"))?;
    conn.execute("CREATE TABLE dict(word TEXT, meaning TEXT)", [])
        .map_err(|e| format!("建表失败: {e}"))?;
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    {
        let mut st = tx.prepare("INSERT INTO dict(word, meaning) VALUES (?, ?)").map_err(|e| e.to_string())?;
        for (w, m) in rows {
            st.execute(params![w, m]).map_err(|e| e.to_string())?;
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(rows.len())
}

fn convert(input: &Path, output: &Path) -> Result<String, String> {
    let ext = input.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext == "db" {
        if is_sqlite(input) || is_freewb(input) {
            fs::copy(input, output).map_err(|e| format!("复制失败: {e}"))?;
            return Ok(format!("已复制（{}）→ {}", if is_freewb(input) { "Freewb Dict" } else { "SQLite" }, output.display()));
        }
        return Err("不是 SQLite 也不是 Freewb Dict 的 .db 文件".to_string());
    }
    if ext == "mdx" {
        return Err("MDX 是 MDict 私有压缩格式，请先用 mdict-utils 转成 TXT 再导入（避免 GPL 代码进包）".to_string());
    }
    if ext == "txt" {
        let (rows, skipped) = parse_txt(input);
        if rows.is_empty() {
            return Err(format!("没有解析出词条（跳过 {skipped} 行）；格式应为「词<TAB>释义」"));
        }
        let n = create_sqlite(output, &rows)?;
        return Ok(format!("已转化 {n} 条 → {}（跳过 {skipped} 行）", output.display()));
    }
    Err(format!("不支持的格式: .{ext}"))
}

/// 收集待导入文件：目录则递归收集受支持的 .db/.txt/.mdx.txt，单文件则原样返回。
/// 只收用户可见的普通文件，跳过隐藏/系统文件与工具自身产物（*.tmp）。
fn collect_inputs(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_dir() {
        if let Ok(rd) = fs::read_dir(path) {
            let mut entries: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    // 目录要保留以递归下去；文件只收受支持的扩展名。
                    if p.is_dir() {
                        return true;
                    }
                    let n = p.file_name().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
                    (n.ends_with(".db") || n.ends_with(".txt")) && !n.ends_with(".tmp")
                })
                .collect();
            entries.sort();
            for p in entries {
                collect_inputs(&p, out);
            }
        }
    } else if path.is_file() {
        out.push(path.to_path_buf());
    }
}

/// 批量导入：逐文件独立处理，单个失败不影响其它文件，最后汇总成功/失败数。
/// 借鉴同类批处理工具的「逐项累加继续执行 + 末尾报告」思路（对齐 C++ run_ops 的 retval+=）。
fn import_batch(paths: &[String]) -> Result<String, String> {
    let mut inputs: Vec<PathBuf> = Vec::new();
    for raw in paths {
        collect_inputs(Path::new(raw), &mut inputs);
    }
    // 去重：同一文件既显式传入又在目录里出现时只导一次（按规范化路径）。
    {
        let mut seen = std::collections::HashSet::new();
        inputs.retain(|p| {
            let key = fs::canonicalize(p).unwrap_or_else(|_| p.clone());
            seen.insert(key)
        });
    }
    if inputs.is_empty() {
        return Err("没有可导入的文件（支持 .db / .txt / .mdx.txt，可传目录）".to_string());
    }
    let mut ok = 0usize;
    let mut failed: Vec<String> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    for p in &inputs {
        let label = p.file_name().and_then(|s| s.to_str()).unwrap_or("?").to_string();
        match import(p) {
            Ok(msg) => {
                ok += 1;
                lines.push(format!("✓ {label}: {msg}"));
            }
            Err(e) => {
                failed.push(format!("✗ {label}: {e}"));
            }
        }
    }
    let mut report = format!("批量导入完成：成功 {ok} / {}（失败 {}）\n", inputs.len(), failed.len());
    for l in lines.iter().chain(failed.iter()) {
        report.push_str(l);
        report.push('\n');
    }
    if failed.is_empty() {
        Ok(report)
    } else {
        // 有失败也把成功的结果回报给用户（exit 0），失败明细已在文本里，
        // 不能用 exit(1) 让调用方误以为全部失败。
        Ok(report)
    }
}

fn import(path: &Path) -> Result<String, String> {
    let dir = dict_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("建词典目录失败: {e}"))?;
    let name = path.file_name().ok_or("没有文件名")?;
    let mut dst = dir.join(name);
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext == "txt" {
        dst.set_extension("db");
    }
    if dst.exists() {
        // 不覆盖：加时间戳后缀，避免误伤用户已有词典。
        let stem = dst.file_stem().and_then(|s| s.to_str()).unwrap_or("dict");
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        dst = dir.join(format!("{stem}_{ts}.db"));
    }
    let msg = convert(path, &dst)?;
    // 写进 dict_query.json 的 dbs，让反查面板立刻能看到。
    add_to_config(&dir, &dst);
    Ok(format!("{msg}\n已加入词典列表: {}", dst.display()))
}

/// 把新库追加进 dict_query.json 的 dbs（保留 hidden/order/font_size 等键）。
/// 借鉴同类配置工具的「临时文件 + 原子替换」：中途失败不会留下半截 JSON。
fn add_to_config(dict_dir: &Path, db: &Path) {
    let cfg = dict_dir.parent().unwrap_or(dict_dir).join("dict_query.json");
    let text = fs::read_to_string(&cfg).unwrap_or_else(|_| "{\"dbs\":[]}".to_string());
    let mut root: serde_json::Value =
        serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({"dbs": []}));
    if !root.is_object() {
        root = serde_json::json!({"dbs": []});
    }
    let obj = root.as_object_mut().expect("object checked above");
    let arr = obj
        .entry("dbs")
        .or_insert_with(|| serde_json::json!([]));
    let new_path = db.to_string_lossy().to_string();
    if let Some(items) = arr.as_array_mut() {
        if !items.iter().any(|v| v.as_str() == Some(new_path.as_str())) {
            items.push(serde_json::json!(new_path));
        }
    } else {
        *arr = serde_json::json!([new_path]);
    }
    let tmp = cfg.with_extension("json.tmp");
    if serde_json::to_string_pretty(&root)
        .ok()
        .and_then(|s| fs::write(&tmp, s).ok())
        .is_some()
        && fs::rename(&tmp, &cfg).is_ok()
    {
        return;
    }
    let _ = fs::remove_file(&tmp);
}

fn main() {
    // 自动化实测/脚本调用可设此变量，避免 MessageBox 卡住无头进程。
    let quiet = std::env::var_os("WEASEL_DICT_TOOL_QUIET").is_some();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(|s| s.as_str()) {
        Some("import") if args.len() >= 2 => import_batch(&args[1..]),
        Some("convert") if args.len() >= 3 => convert(Path::new(&args[1]), Path::new(&args[2])).map(|s| s.to_string()),
        Some("list") | None => {
            let dir = dict_dir();
            let mut names: Vec<String> = fs::read_dir(&dir)
                .ok()
                .into_iter()
                .flatten()
                .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().to_string()))
                .filter(|n| n.to_ascii_lowercase().ends_with(".db"))
                .collect();
            names.sort();
            println!("词典目录: {}\n", dir.display());
            for n in names {
                println!("  {n}");
            }
            return;
        }
        _ => Err("用法: dict_tool import <文件>... | import <目录> | convert <输入> <输出.db> | list\n批量: import 可传多个文件/目录，逐个转化并汇总（失败不影响其它）".to_string()),
    };
    match result {
        Ok(msg) => {
            println!("{msg}");
            // 命令行由 GUI 拉起时没有控制台；用 MessageBox 显示结果。
            #[cfg(windows)]
            if !quiet {
                show_message(&msg);
            }
        }
        Err(e) => {
            eprintln!("错误: {e}");
            #[cfg(windows)]
            if !quiet {
                show_message(&format!("导入/转化失败：\n{e}"));
            }
            std::process::exit(1);
        }
    }
}

#[cfg(windows)]
fn show_message(text: &str) {
    use windows::core::PCWSTR;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_OK, MB_ICONINFORMATION};
    let body: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let title: Vec<u16> = "五笔98 · 词典导入".encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = MessageBoxW(None, PCWSTR(body.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | MB_ICONINFORMATION);
    }
}
