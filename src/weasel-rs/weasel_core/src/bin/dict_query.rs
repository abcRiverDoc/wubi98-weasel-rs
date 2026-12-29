//! 五笔98 · 词典反查（纯 Rust，2026-12-28 fix85）
//!
//! 替代 C++ 的 `orig\WeaselDictQuery.exe`（Freewb 词典反查对话框）：
//!
//! * 读 `%APPDATA%\Rime\dict_query.json` 的 `dbs` / `hidden` / `order`；
//! * 逐库查询：标准 `dict(word, meaning)` 表（精确 → 模糊）、
//!   以及 Freewb 私有库 `Library(code, content)`（前 16 字节魔数改写 + UTF-16LE
//!   逐单元异或 0x18，等价 C++ `PrepareFreewbDb` / `DecodeFreewbContent`）；
//! * 输出与 C++ 对话框同口径的「■ 词典名（N 条）」纯文本行；
//! * `--split` 时在最前面追加白箱字根拆分（复用 radical-keyboard）。
//!
//! 用法：
//!   dict_query.exe "可能"                 # 查全部可见词典（输出到 stdout，CLI/脚本用）
//!   dict_query.exe --split "我们"          # 附字根拆分
//!   dict_query.exe --json "可能"          # JSON 输出（供前端消费）
//!   dict_query.exe --gui "可能"           # 打开反查窗口（Ctrl+/ 路径）
//!   dict_query.exe --selftest
//!
//! 2026-12-28 fix87：补上 GUI 窗口（Win32 原生控件）。
//! fix88：整个 exe 改为 windows 子系统（`#![windows_subsystem]`）彻底不出现黑窗；
//! 窗口按 C++ `CandidateOps.cpp` 的 DialogKind::DictQuery 布局复刻：
//!   顶部：词条输入框 + 字号 + [查询][全选][全不选]
//!   左栏：词典列表（勾选 / 上移 / 移至顶部 / 下移 / 恢复全部 / 移除词典 / 导入词典）
//!   右栏：结果（RichEdit50W；无则退回只读 EDIT）+ 字根键盘（radical-keyboard）

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use std::fs;
use std::path::{Path, PathBuf};

// ---- 选项 ----

#[derive(Default)]
struct Opts {
    word: String,
    json: bool,
    split: bool,
    gui: bool,
    max_lines: usize,
}

fn print_usage() {
    eprintln!(
        "用法: dict_query.exe [--json] [--split] [--max-lines N] <词>\n \
         \t词              要反查的词\n \
         \t--json          JSON 输出（lines + per-dict）\n \
         \t--split         在结果前附字根拆分（五笔98）\n \
         \t--max-lines N   每个词典最多命中条数（默认 8）"
    );
}

fn parse_args() -> Option<Opts> {
    let mut o = Opts { max_lines: 8, ..Default::default() };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => o.json = true,
            "--split" => o.split = true,
            "--gui" => o.gui = true,
            "--max-lines" => {
                o.max_lines = it.next().and_then(|v| v.parse().ok()).unwrap_or(8);
            }
            "-h" | "--help" | "/?" => {
                print_usage();
                std::process::exit(0);
            }
            _ if a.starts_with('-') && a.len() > 1 => {
                print_usage();
                std::process::exit(1);
            }
            _ => {
                if o.word.is_empty() {
                    o.word = a;
                }
            }
        }
    }
    Some(o)
}

// ---- 配置 ----

#[derive(Debug, Default)]
struct DictQueryCfg {
    dbs: Vec<String>,
    hidden: Vec<String>,
    order: Vec<String>,
    /// 结果字号（点，默认 22；读 dict_query.json 的 font_size）
    font_size: i32,
    window_w: i32,
    window_h: i32,
    split_w: i32,
    radical_w: i32,
}

/// 读 `%APPDATA%\Rime\dict_query.json`（不存在则空配置）。
fn load_cfg() -> DictQueryCfg {
    let Some(p) = std::env::var("APPDATA").ok().map(|d| PathBuf::from(d).join("Rime/dict_query.json")) else {
        return Default::default();
    };
    let Ok(raw) = fs::read_to_string(&p) else {
        return Default::default();
    };
    let mut cfg = DictQueryCfg::default();
    // 极简 JSON 提取：只认 `"dbs": [...]` / `"hidden": [...]` / `"order": [...]` 数组。
    // 用户手写文件可能带注释或换行，这里按方括号配对扫。
    for (key, dst) in [("dbs", &mut cfg.dbs), ("hidden", &mut cfg.hidden), ("order", &mut cfg.order)] {
        if let Some(v) = json_string_array(&raw, key) {
            *dst = v;
        }
    }
    // 数字字段：font_size（9..=40，默认 22，与 C++ LoadDictQueryFontSize 一致）
    cfg.font_size = json_number(&raw, "font_size").map(|v| v.clamp(9, 40)).unwrap_or(22);
    cfg.window_w = json_number(&raw, "window_w").unwrap_or(0);
    cfg.window_h = json_number(&raw, "window_h").unwrap_or(0);
    cfg.split_w = json_number(&raw, "split_w").unwrap_or(0);
    cfg.radical_w = json_number(&raw, "radical_w").unwrap_or(0);
    cfg
}

/// 写回 `%APPDATA%\Rime\dict_query.json`（与 C++ SaveDictUiCfg 同字段）。
fn save_cfg(cfg: &DictQueryCfg) -> bool {
    let Some(p) = std::env::var("APPDATA").ok().map(|d| PathBuf::from(d).join("Rime/dict_query.json")) else {
        return false;
    };
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let arr = |v: &Vec<String>| -> String {
        let items: Vec<String> = v.iter().map(|x| format!("\"{}\"", esc(x))).collect();
        format!("[{}]", items.join(", "))
    };
    let json = format!(
        "{{\n  \"font_size\": {},\n  \"window_w\": {},\n  \"window_h\": {},\n  \"split_w\": {},\n  \"radical_w\": {},\n  \"pinned\": 0,\n  \"hidden\": {},\n  \"dbs\": {},\n  \"order\": {}\n}}\n",
        cfg.font_size,
        cfg.window_w,
        cfg.window_h,
        cfg.split_w,
        cfg.radical_w,
        arr(&cfg.hidden),
        arr(&cfg.dbs),
        arr(&cfg.order),
    );
    fs::write(&p, json).is_ok()
}

/// 从 JSON 文本里取一个数值字段（`"key": 22`）。
fn json_number(text: &str, key: &str) -> Option<i32> {
    let pat = format!("\"{}\"", key);
    let i = text.find(&pat)?;
    let rest = &text[i + pat.len()..];
    let colon = rest.find(':')?;
    let tail = rest[colon + 1..].trim_start();
    let end = tail.find(|c: char| !c.is_ascii_digit() && c != '-').unwrap_or(tail.len());
    tail[..end].parse().ok()
}

/// 从任意 JSON 文本里抠出 `"key": [ "a", "b", ... ]` 的字符串数组。
fn json_string_array(text: &str, key: &str) -> Option<Vec<String>> {
    let pat = format!("\"{}\"", key);
    let i = text.find(&pat)?;
    let rest = &text[i + pat.len()..];
    let lb = rest.find('[')?;
    let rb = rest[lb + 1..].find(']')? + lb + 1;
    let inner = &rest[lb + 1..rb];
    let mut out = Vec::new();
    let mut chars = inner.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c == '"' {
            chars.next();
            let mut s = String::new();
            let mut escaped = false;
            for ch in chars.by_ref() {
                if escaped {
                    // 只处理 \" \\ 与其余转义按原样保留
                    match ch {
                        '"' => s.push('"'),
                        '\\' => s.push('\\'),
                        '/' => s.push('/'),
                        'n' => s.push('\n'),
                        't' => s.push('\t'),
                        _ => s.push(ch),
                    }
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    break;
                } else {
                    s.push(ch);
                }
            }
            if !s.is_empty() {
                out.push(s);
            }
        } else {
            chars.next();
        }
    }
    Some(out)
}

/// 归一化路径：统一分隔符与大小写（Windows 路径比较用）。
fn norm(p: &str) -> String {
    let s = p.replace('/', "\\");
    s.trim_end_matches('\\').to_ascii_lowercase()
}

/// 决定要查的词典列表：优先 `dbs`；若没配，扫 `dicts/*.db`。
/// 把相对路径（如 `dicts/xxx.db`）解析为 `%APPDATA%\Rime\` 下的绝对路径。
/// 新机安装包里的 dict_query.json 用相对路径；进程工作目录不一定是 Rime 目录
/// （从开始菜单/快捷方式启动时），必须显式解析。
fn resolve_db_path(p: &str) -> String {
    let path = Path::new(p);
    if path.is_absolute() {
        return p.to_string();
    }
    if let Ok(app) = std::env::var("APPDATA") {
        let root = PathBuf::from(&app).join("Rime");
        let cand = root.join(p);
        if cand.exists() {
            return cand.to_string_lossy().to_string();
        }
        // 相对路径可能带 dicts/ 前缀；也试试直接放 Rime 下
        let p2 = root.join(p.trim_start_matches("dicts/").trim_start_matches("dicts\\"));
        if p2.exists() {
            return p2.to_string_lossy().to_string();
        }
        // 兼容旧版布局：$INSTDIR\dicts\（安装目录下也放了一份词典）
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let c3 = dir.join(p);
                if c3.exists() {
                    return c3.to_string_lossy().to_string();
                }
            }
        }
        return cand.to_string_lossy().to_string();
    }
    p.to_string()
}

fn pick_dbs(cfg: &DictQueryCfg) -> Vec<String> {
    let hidden: Vec<String> = cfg.hidden.iter().map(|h| norm(h)).collect();
    let mut list: Vec<String> = if !cfg.dbs.is_empty() {
        cfg.dbs.iter().map(|d| resolve_db_path(d)).collect()
    } else {
        let mut v = Vec::new();
        if let Some(dir) = std::env::var("APPDATA").ok().map(|d| PathBuf::from(d).join("Rime/dicts")) {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    if p.extension().map(|x| x.eq_ignore_ascii_case("db")).unwrap_or(false) {
                        v.push(p.to_string_lossy().to_string());
                    }
                }
            }
        }
        v
    };
    list.retain(|d| !hidden.contains(&norm(d)));
    // 若配置了 order，按 order 排一下（order 之外的保持原序）
    if !cfg.order.is_empty() {
        let pos = |d: &str| cfg.order.iter().position(|o| norm(o) == norm(d)).unwrap_or(usize::MAX);
        list.sort_by_key(|d| pos(d));
    }
    list
}

// ---- 查询 ----

/// 词典名：文件名（去 .db）。
pub fn dict_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string())
        .trim_end_matches(".db")
        .trim_end_matches(".DB")
        .to_string()
}

/// 判断是否是 Freewb 私有库（前 11 字节 `Freewb Dict`）。
fn is_freewb(path: &Path) -> bool {
    let Ok(mut f) = fs::File::open(path) else { return false };
    let mut buf = [0u8; 11];
    use std::io::Read;
    f.read_exact(&mut buf).is_ok() && &buf == b"Freewb Dict"
}

/// 等价 C++ `LooksLikeWordColumn`：列名像「词条列」。
fn looks_like_word_column(col: &str) -> bool {
    let c = col.to_ascii_lowercase();
    matches!(
        c.as_str(),
        "word" | "词" | "词条" | "词语" | "term" | "text" | "title" | "headword" | "ci" | "key" | "name"
            | "条目" | "汉字" | "字"
    ) || c.contains("word")
}

/// 等价 C++ `DecodeFreewbContent`：UTF-16LE 异或 0x18，去头、去 \r。
fn decode_freewb(data: &[u8]) -> String {
    let mut units: Vec<u16> = Vec::with_capacity(data.len() / 2);
    let mut i = 0;
    while i + 1 < data.len() {
        let v = (data[i] as u16) | ((data[i + 1] as u16) << 8);
        units.push(v ^ 0x18);
        i += 2;
    }
    let mut s = String::from_utf16_lossy(&units);
    // 去掉开头的 "\r\n*拼音\r\n"
    if s.starts_with("\r\n") {
        if let Some(next) = s[2..].find("\r\n") {
            s = s[2 + next + 2..].to_string();
        }
    }
    s.chars().filter(|&c| c != '\r').collect()
}

/// 截断到 `n` 字符（按字符，不切坏 UTF-8）。
fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n).collect()
    }
}

/// 查一个标准 SQLite 词典库（`dict(word, meaning)` 或任意含词条列的表）。
fn query_sqlite(path: &Path, word: &str, max_lines: usize) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(conn) = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return out;
    };
    let Ok(mut st) = conn.prepare("SELECT name FROM sqlite_master WHERE type='table'") else {
        return out;
    };
    let tables: Vec<String> = st
        .query_map([], |r| r.get::<_, String>(0))
        .map(|rows| rows.filter_map(|r| r.ok()).collect())
        .unwrap_or_default();
    for table in tables {
        if table.to_ascii_lowercase().starts_with("sqlite_") {
            continue;
        }
        let cols: Vec<String> = conn
            .prepare(&format!("PRAGMA table_info(\"{}\")", table.replace('"', "\"\"")))
            .and_then(|mut c| {
                c.query_map([], |r| r.get::<_, String>(1))
                    .map(|rows| rows.filter_map(|r| r.ok()).collect())
            })
            .unwrap_or_default();
        let Some(key_col) = cols.iter().find(|c| looks_like_word_column(c)) else {
            continue;
        };
        // 精确 → 模糊，各至多 5 条（与 C++ 同口径）
        for pass in 0..2 {
            if out.len() >= max_lines {
                break;
            }
            let op = if pass == 0 { "=" } else { "LIKE" };
            let param = if pass == 0 { word.to_string() } else { format!("%{}%", word) };
            let sql = format!(
                "SELECT * FROM \"{}\" WHERE \"{}\" {} ? LIMIT 5",
                table.replace('"', "\"\""),
                key_col.replace('"', "\"\""),
                op
            );
            let Ok(mut q) = conn.prepare(&sql) else { continue };
            let ncols = q.column_count();
            let mut rows_hit = 0usize;
            let Ok(mut rows) = q.query([param]) else { continue };
            while let Ok(Some(row)) = rows.next() {
                if out.len() >= max_lines {
                    break;
                }
                // 第一列非空 → 词；先找 key_col 的值，再拼后面第一个非空列
                let mut line = String::from("· ");
                let mut first = true;
                for c in 0..ncols {
                    let v: Option<String> = row.get::<_, Option<String>>(c).ok().flatten();
                    let Some(v) = v else { continue };
                    if v.is_empty() {
                        continue;
                    }
                    if first {
                        line.push_str(&truncate(&v, 60));
                        first = false;
                    } else {
                        line.push('：');
                        line.push_str(&truncate(&v, 120));
                        break;
                    }
                }
                if !first {
                    out.push(line);
                }
                rows_hit += 1;
            }
            if rows_hit > 0 {
                break; // 精确命中后不再模糊
            }
        }
    }
    out
}

/// 查一个 Freewb 私有库（`Library(code, content)`）。
fn query_freewb(path: &Path, word: &str, max_lines: usize) -> Vec<String> {
    let mut out = Vec::new();
    // 复制到临时目录并把前 16 字节魔数改回标准 SQLite 头（原件不动）。
    let Ok(raw) = fs::read(path) else { return out };
    if raw.len() < 16 {
        return out;
    }
    let mut patched = raw.clone();
    patched[..16].copy_from_slice(b"SQLite format 3\x00");
    let tmp = std::env::temp_dir().join(format!(
        "freewb_q_{}_{}.db",
        std::process::id(),
        weasel_core::util::now_ms()
    ));
    if fs::write(&tmp, &patched).is_err() {
        return out;
    }
    let res = (|| -> Vec<String> {
        let mut lines = Vec::new();
        let Ok(conn) = rusqlite::Connection::open_with_flags(
            &tmp,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) else {
            return lines;
        };
        for pass in 0..2 {
            if lines.len() >= max_lines {
                break;
            }
            let op = if pass == 0 { "=" } else { "LIKE" };
            let param = if pass == 0 { word.to_string() } else { format!("%{}%", word) };
            let sql = format!("SELECT code, content FROM Library WHERE code {} ? LIMIT 5", op);
            let Ok(mut q) = conn.prepare(&sql) else { continue };
            let mut rows_hit = 0usize;
            let Ok(mut rows) = q.query([param]) else { continue };
            while let Ok(Some(row)) = rows.next() {
                if lines.len() >= max_lines {
                    break;
                }
                let code: String = row.get::<_, Option<String>>(0).ok().flatten().unwrap_or_default();
                let blob: Option<Vec<u8>> = row.get::<_, Option<Vec<u8>>>(1).ok().flatten();
                let mut line = format!("· {}", code);
                if let Some(b) = blob {
                    let body = decode_freewb(&b);
                    if !body.is_empty() {
                        line.push('：');
                        line.push_str(&truncate(&body, 160));
                    }
                }
                lines.push(line);
                rows_hit += 1;
            }
            if rows_hit > 0 {
                break;
            }
        }
        lines
    })();
    let _ = fs::remove_file(&tmp);
    res
}

/// 查一个词典文件（自动识别 Freewb / 标准 SQLite）。
fn query_one(path: &str, word: &str, max_lines: usize) -> Vec<String> {
    let p = Path::new(path);
    if !p.exists() {
        return vec![format!("· 文件不存在：{}", path)];
    }
    if is_freewb(p) {
        query_freewb(p, word, max_lines)
    } else {
        query_sqlite(p, word, max_lines)
    }
}

// ---- 主流程 ----

#[derive(Debug)]
struct DictResult {
    name: String,
    path: String,
    lines: Vec<String>,
}

fn run(opts: &Opts, cfg: &DictQueryCfg) -> Vec<DictResult> {
    let dbs = pick_dbs(cfg);
    let mut results = Vec::new();
    for db in dbs {
        let lines = query_one(&db, &opts.word, opts.max_lines);
        results.push(DictResult {
            name: dict_name(&db),
            path: db,
            lines,
        });
    }
    results
}

fn render_text(opts: &Opts, results: &[DictResult]) -> String {
    let mut out = String::new();
    if opts.split {
        let split = radical_keyboard::build_split_analysis(&opts.word);
        if !split.is_empty() {
            out.push_str(&split);
        }
    }
    for r in results {
        out.push_str(&format!("■ {}（{} 条）\n", r.name, r.lines.len()));
        for l in &r.lines {
            out.push_str(l);
            out.push('\n');
        }
        out.push('\n');
    }
    out
}

fn json_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

fn render_json(opts: &Opts, results: &[DictResult]) -> String {
    let mut out = String::from("{\n");
    out.push_str(&format!("  \"word\": \"{}\",\n", json_escape(&opts.word)));
    if opts.split {
        let split = radical_keyboard::build_split_analysis(&opts.word);
        out.push_str(&format!("  \"split\": \"{}\",\n", json_escape(&split)));
    }
    out.push_str("  \"dicts\": [\n");
    for (i, r) in results.iter().enumerate() {
        out.push_str("    {");
        out.push_str(&format!("\"name\": \"{}\", ", json_escape(&r.name)));
        out.push_str(&format!("\"path\": \"{}\", ", json_escape(&r.path)));
        out.push_str("\"hits\": [");
        for (j, l) in r.lines.iter().enumerate() {
            if j > 0 {
                out.push_str(", ");
            }
            out.push_str(&format!("\"{}\"", json_escape(l)));
        }
        out.push_str("]}");
        if i + 1 < results.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("  ]\n}\n");
    out
}

// ---- 自测 ----

/// fix92：冷函数（仅 --selftest 走到），用 1.101 稳定的 `#[optimize(size)]` 省体积。
#[optimize(size)]
fn selftest() -> i32 {
    let dir = std::env::temp_dir().join(format!("dict_query_selftest_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::create_dir_all(&dir);

    // 1) 标准 SQLite 词典
    let std_db = dir.join("小词典.db");
    {
        let con = rusqlite::Connection::open(&std_db).unwrap();
        con.execute("CREATE TABLE dict(word TEXT, meaning TEXT)", []).unwrap();
        con.execute("INSERT INTO dict VALUES ('可能','也许'),('我们','称自己一方')", []).unwrap();
    }
    let hits = query_one(&std_db.to_string_lossy(), "可能", 8);
    let ok_std = hits.iter().any(|l| l.contains('·') && l.contains("可能") && l.contains("也许"));

    // 2) Freewb 词典（魔数 + UTF-16LE 异或 0x18）
    let fw_db = dir.join("freewb.db");
    {
        let raw = fs::read(&std_db).unwrap();
        let mut patched = raw.clone();
        patched[..16].copy_from_slice(b"SQLite format 3\x00");
        let tmp = dir.join("tmp_sqlite.db");
        fs::write(&tmp, &patched).unwrap();
        // 用 sqlite 建 Library 表再编码成 Freewb
        let con = rusqlite::Connection::open(&tmp).unwrap();
        con.execute("CREATE TABLE Library(code TEXT, content BLOB)", []).unwrap();
        let body = "\r\n*pinyin\r\n释义内容abc";
        let encoded: Vec<u8> = body
            .encode_utf16()
            .flat_map(|u| (u ^ 0x18).to_le_bytes())
            .collect();
        con.execute("INSERT INTO Library VALUES ('可能', ?1)", [&encoded]).unwrap();
        drop(con);
        // 把 tmp_sqlite.db 变成 Freewb：改魔数
        let mut b = fs::read(&tmp).unwrap();
        b[..16].copy_from_slice(b"Freewb Dict 2.0\x00");
        fs::write(&fw_db, &b).unwrap();
    }
    let fw_hits = query_one(&fw_db.to_string_lossy(), "可能", 8);
    let ok_fw = fw_hits.iter().any(|l| l.contains("可能") && l.contains("释义内容abc"));

    // 3) json 数组提取
    let arr = json_string_array("x \"dbs\": [\"a.db\", \"b/c.db\"], y", "dbs").unwrap_or_default();
    let ok_json = arr == vec!["a.db".to_string(), "b/c.db".to_string()];

    let _ = fs::remove_dir_all(&dir);
    if ok_std && ok_fw && ok_json {
        println!("SELFTEST_OK");
        0
    } else {
        eprintln!("SELFTEST_FAIL std={ok_std} fw={ok_fw} json={ok_json}");
        1
    }
}


// ------------------------------------------------------------------ GUI（fix90）
//
// 词典反查窗口：对齐 C++ `CandidateOps.cpp` 的 DialogKind::DictQuery 布局。
//
//  顶部行：词条 [EDIT]  字号 [EDIT]  [查询]
//  左栏  ：词典 ListView（带复选框；可上移/置顶/下移/恢复/移除/导入）
//  中栏  ：结果 RichEdit50W（有滚动条，字根拆分置顶 + 分词典释义）
//  右栏  ：字根键盘（自绘：QWERTY 三行键帽点亮 + 位序角标 + 98 口诀 + 逐字拆分，可滚动）
//  底部行：全选 / 全不选 / 删除词条 / 移除词典 / [最小化 / 隐藏侧栏] / 关闭
//  排序行：上移一位 / 移到最上面 / 下移一位 / 恢复全部词典 / 导入词典
//  三栏宽度可拖动；窗口可缩放（WM_SIZE 重排）。

#[cfg(windows)]
mod gui {
    use super::{dict_name, load_cfg, norm, pick_dbs, query_one, save_cfg};
    use std::sync::atomic::{AtomicIsize, Ordering};
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};

    // ---- 控件 id（对齐 C++ kIdDict*）----
    const IDC_WORD: i32 = 202;
    const IDC_FONT: i32 = 203;
    const IDC_SEARCH: i32 = 204;
    const IDC_RESULT: i32 = 205;
    const IDC_ALL: i32 = 206;
    const IDC_NONE: i32 = 207;
    const IDC_DELDB: i32 = 208;
    const IDC_DELWORD: i32 = 209;
    const IDC_UP: i32 = 210;
    const IDC_TOP: i32 = 211;
    const IDC_DOWN: i32 = 212;
    const IDC_RESTORE: i32 = 213;
    const IDC_SIDE: i32 = 214;
    const IDC_IMPORT: i32 = 215;
    const IDC_MIN: i32 = 216;
    const IDC_CLOSE: i32 = 2;
    const IDC_LIST: i32 = 201;
    const IDC_RADICAL: i32 = 217; // 字根面板子窗口（自定义类）
    const SPLIT_GAP: i32 = 12; // fix93：分栏分缝宽度（也是分隔线拖动热区）
    const IDC_LAB_WORD: i32 = 218; // 「词条：」标签（可被 layout 搬运）
    const IDC_LAB_FONT: i32 = 219; // 「字号：」标签

    // ---- ListView 消息 / 常量（避免依赖 Win32::UI::Controls feature）----
    const LVM_INSERTITEMW: u32 = 4173;
    const LVM_INSERTCOLUMNW: u32 = 4193;
    const LVM_SETITEMSTATE: u32 = 4139;
    const LVM_GETITEMSTATE: u32 = 4140;
    const LVM_SETEXTENDEDLISTVIEWSTYLE: u32 = 4150;
    const LVM_SETITEMW: u32 = 4172;
    const LVM_GETSELECTEDCOUNT: u32 = 4134;
    const LVM_GETNEXTITEM: u32 = 4108;
    const LVM_DELETEALLITEMS: u32 = 4105;
    const LVM_DELETEITEM: u32 = 4104;
    const LVIF_TEXT: u32 = 0x0001;
    const LVIF_STATE: u32 = 0x0008;
    const LVIS_STATEIMAGEMASK: u32 = 0xF000;
    const LVIS_SELECTED: u32 = 0x0002;
    const LVNI_SELECTED: u32 = 0x0002;
    const LVS_EX_CHECKBOXES: u32 = 0x4;
    const LVS_EX_FULLROWSELECT: u32 = 0x20;
    const LVS_EX_GRIDLINES: u32 = 0x1;
    const LVS_REPORT: u32 = 0x0001;
    const LVS_SINGLESEL: u32 = 0x0004;
    const LVS_SHOWSELALWAYS: u32 = 0x0008;
    const LVCF_TEXT: u32 = 0x0004;
    const LVCF_WIDTH: u32 = 0x0002;

    // ---- 自定义消息 ----
    const WM_APP: u32 = 0x8000;
    const WM_APP_REFRESH: u32 = WM_APP + 1; // 词条/勾选变化 → 刷新结果与字根
    const RADICAL_CLASS: &str = "WeaselDictQueryRadical";
    const RADICAL_SCROLL: u32 = WM_APP + 2;
    const RADICAL_WHEEL: u32 = WM_APP + 3;

    const WM_VSCROLL_M: u32 = 0x0115;
    const WM_MOUSEWHEEL_M: u32 = 0x020A;
    const WM_LBUTTONDOWN_M: u32 = 0x0201;
    const WM_MOUSEMOVE_M: u32 = 0x0200;
    const WM_LBUTTONUP_M: u32 = 0x0202;
    const WM_SETCURSOR_M: u32 = 0x0020;
    const WM_SIZE_M: u32 = 0x0005;
    const WM_GETMINMAXINFO_M: u32 = 0x0024;
    const WM_HSCROLL_M: u32 = 0x0114;


    static CTX: AtomicIsize = AtomicIsize::new(0);

    fn wide_z(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    fn read_wide(buf: &[u16]) -> String {
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..n])
    }

    #[derive(Default)]
    struct Layout {
        list_w: i32,
        radical_w: i32,
        hide_side: bool,
        drag: i32, // 0=无 1=左栏右缘 2=右栏左缘
    }

    struct Ctx {
        dbs: Vec<String>,
        checked: Vec<bool>,
        word: String,
        font_pt: i32,
        hwnd: isize,
        list_hwnd: isize,
        result_hwnd: isize,
        radical_hwnd: isize,
        btn_hwnd: [isize; 16],
        font_hwnd: isize,
        hfont_body: isize,   // 正文字体
        hfont_title: isize,  // 标题字体
        hfont_radical: isize, // 字根字体（98WB-2）
        layout: Layout,
        radical_scroll: i32,
        radical_max_scroll: i32,
        radical_content_h: i32,
        radical_viewport_top: i32,
        radical_viewport_bottom: i32,
        plan: radical_keyboard::PaintPlan,
        /// 当前结果文本（供测试/调试）
        last_result: String,
    }

    // ------------------------------------------------------------ 查询与结果

    /// 结果文本：字根拆分置顶 + 分词典释义（按勾选）。
    fn build_result(ctx: &Ctx, word: &str) -> String {
        let word = word.trim();
        if word.is_empty() {
            return "请先填一个词条。".to_string();
        }
        let mut out = String::new();
        // 1) 字根拆分（与 C++ BuildWubiSplitAnalysis 同源）
        let split = radical_keyboard::build_split_analysis(word);
        if !split.is_empty() {
            out.push_str(&split);
            // fix90：词语（≥2 字）追加【整词编码】行 + 拼音（原版 BuildWubiSplitAnalysis 行为）
            if word.chars().count() > 1 {
                if let Some(code) = radical_keyboard::phrase_code(word) {
                    let py = radical_keyboard::phrase_pinyin(word);
                    out.push_str(&format!("【整词编码】{} = {}", word, code));
                    if !py.is_empty() {
                        out.push_str("  ");
                        out.push_str(&py);
                    }
                    out.push_str("\r\n\r\n");
                }
            }
        }
        // 2) 每本勾选的词典
        let mut total = 0usize;
        for (i, db) in ctx.dbs.iter().enumerate() {
            if !ctx.checked.get(i).copied().unwrap_or(false) {
                continue;
            }
            if total >= 200 {
                break;
            }
            let lines = query_one(db, word, 60);
            let name = dict_name(db);
            out.push_str(&format!("■ {}    （{} 条）\r\n\r\n", name, lines.len()));
            if lines.is_empty() {
                out.push_str("\r\n    没有匹配\r\n\r\n");
                continue;
            }
            for l in &lines {
                let body = l.strip_prefix('·').map(|x| x.trim_start()).unwrap_or(l.as_str());
                let (head, def) = match body.split_once('：') {
                    Some((h, d)) => (h, d),
                    None => (body, ""),
                };
                out.push_str("  ");
                out.push_str(head);
                out.push_str("\r\n");
                if !def.is_empty() {
                    out.push_str("      ");
                    // fix93：释义里带 \r\n 时先归一再换行，避免出现 \r\r\n 空行
                    let norm_def = def.replace("\r\n", "\n").replace('\r', "\n");
                    out.push_str(&norm_def.replace('\n', "\r\n      "));
                    out.push_str("\r\n");
                }
            }
            out.push_str("\r\n");
            total += lines.len();
        }
        if out.is_empty() {
            out.push_str("没有勾选任何词典。");
        }
        // fix93：词典释义里可能夹着 NUL（U+0000，实见「21世纪英汉汉英双向词典」中国条），
        // SetWindowTextW 按 C 串会在此截断 → 后面所有词典和内容都显示不出来
        // （用户反馈"有的词典没被查询到"的根因）。这里剔除 NUL。
        out.replace('\0', "")
    }

    // ------------------------------------------------------------ 布局

    fn layout_widgets(c: &mut Ctx) {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, MoveWindow, ShowWindow, SW_HIDE, SW_SHOW};
        use windows::Win32::Foundation::HWND;
        unsafe {
            let mut rc = RECT::default();
            let _ = GetClientRect(HWND(c.hwnd as *mut _), &mut rc);
            let w = rc.right - rc.left;
            let h = rc.bottom - rc.top;
            if w <= 0 || h <= 0 {
                return;
            }
            let margin = 14i32;
            let btn_h = 36i32;
            let sort_h = 30i32;
            let row = 26i32;
            let gap = 14i32;

            // 顶部行
            let mut x = margin;
            // fix91：标签 48→60（「词条：」在 13pt 下要 52px，48 会被裁成「词」）
            mv(c.hwnd, IDC_LAB_WORD, margin, 17, 60, 22, false);
            x += 60;
            mv(c.hwnd, IDC_WORD, x, 14, 180, row, false);
            x += 180 + 14;
            mv(c.hwnd, IDC_LAB_FONT, x, 17, 60, 22, false);
            x += 60;
            mv(c.hwnd, IDC_FONT, x, 14, 54, row, false);
            x += 54;
            mv(c.hwnd, IDC_SEARCH, x + 30, 12, 84, btn_h, false);

            let y = margin + 40;
            let by = h - margin - btn_h;
            let oy = by - gap - sort_h;
            let bottom = oy - 18;
            let mut body_h = bottom - y;
            if body_h < 80 {
                body_h = 80;
            }

            // 三栏宽度
            let k_min_list = 150i32;
            let k_min_result = 360i32;
            let k_min_radical = 300i32;
            let mut avail = w - 2 * margin - 16 - k_min_result;
            if avail < k_min_list + k_min_radical {
                avail = k_min_list + k_min_radical;
            }
            let mut list_w = c.layout.list_w;
            let mut radical_w = c.layout.radical_w;
            if list_w < k_min_list {
                list_w = k_min_list;
            }
            if radical_w < k_min_radical {
                radical_w = k_min_radical;
            }
            if list_w + radical_w > avail {
                let sum = list_w + radical_w;
                let extra = avail - k_min_list - k_min_radical;
                if extra < 0 {
                    list_w = k_min_list;
                    radical_w = k_min_radical;
                } else {
                    list_w = k_min_list + (list_w - k_min_list) * extra / sum.max(1);
                    radical_w = avail - list_w;
                    if radical_w < k_min_radical {
                        radical_w = k_min_radical;
                        list_w = avail - radical_w;
                    }
                }
            }
            c.layout.list_w = list_w;
            c.layout.radical_w = radical_w;

            if c.layout.hide_side {
                let _ = ShowWindow(HWND(c.list_hwnd as *mut _), SW_HIDE);
                let _ = ShowWindow(HWND(c.radical_hwnd as *mut _), SW_HIDE);
                mv(c.hwnd, IDC_RESULT, margin, y, w - 2 * margin, body_h, false);
            } else {
                let _ = ShowWindow(HWND(c.list_hwnd as *mut _), SW_SHOW);
                let _ = ShowWindow(HWND(c.radical_hwnd as *mut _), SW_SHOW);
                mv(c.hwnd, IDC_LIST, margin, y, list_w, body_h, false);
                let res_x = margin + list_w + SPLIT_GAP;
                // fix93：结果区与字根面板之间也留 8px 分缝（原来紧贴，右侧分隔线没有可抓的位置）
                let res_w = w - 2 * margin - list_w - SPLIT_GAP - radical_w - SPLIT_GAP;
                mv(c.hwnd, IDC_RESULT, res_x, y, res_w.max(120), body_h, false);
                mv(c.hwnd, IDC_RADICAL, w - margin - radical_w, y, radical_w, body_h, false);
            }

            // 底部按钮行
            let bp = 10i32;
            let mut bx = margin;
            for (id, ww) in [
                (IDC_ALL, 78i32),
                (IDC_NONE, 92),
                (IDC_DELWORD, 104),
                (IDC_DELDB, 104),
            ] {
                mv(c.hwnd, id, bx, by, ww, btn_h, false);
                bx += ww + bp;
            }
            // 右侧：最小化 / 隐藏侧栏 / 关闭
            mv(c.hwnd, IDC_CLOSE, w - margin - 110, by, 110, btn_h, false);
            mv(c.hwnd, IDC_SIDE, w - margin - 110 - 12 - 110, by, 110, btn_h, false);
            mv(c.hwnd, IDC_MIN, w - margin - 110 - 12 - 110 - 12 - 90, by, 90, btn_h, false);

            // 排序行
            let mut sx = margin;
            for (id, ww) in [
                (IDC_UP, 96i32),
                (IDC_TOP, 112),
                (IDC_DOWN, 96),
                (IDC_RESTORE, 132),
                (IDC_IMPORT, 100),
            ] {
                mv(c.hwnd, id, sx, oy, ww, sort_h, false);
                sx += ww + 12;
            }
            set_list_col_width(c.list_hwnd, list_w - 26);
        }
    }

    unsafe fn mv(parent: isize, id: i32, x: i32, y: i32, w: i32, h: i32, center: bool) {
        use windows::Win32::UI::WindowsAndMessaging::{GetDlgItem, MoveWindow};
        use windows::Win32::Foundation::HWND;
        let _ = center;
        if id == 0 {
            // 标签用 id=0 无法 GetDlgItem；这里靠 MoveWindow 不行——保留简单方案：标签放在固定位置由创建时定位
            return;
        }
        if let Ok(ch) = GetDlgItem(Some(HWND(parent as *mut _)), id) {
            let _ = MoveWindow(ch, x, y, w, h, true);
        }
    }

    unsafe fn set_list_col_width(list_hwnd: isize, w: i32) {
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        // LVM_SETCOLUMNWIDTH = LVM_FIRST + 30
        const LVM_SETCOLUMNWIDTH: u32 = 4126;
        SendMessageW(
            HWND(list_hwnd as *mut _),
            LVM_SETCOLUMNWIDTH,
            Some(WPARAM(0)),
            Some(LPARAM(w as isize)),
        );
    }

    // ------------------------------------------------------------ 列表

    unsafe fn list_count(list_hwnd: isize) -> usize {
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
        use windows::Win32::Foundation::HWND;
        const LVM_GETITEMCOUNT: u32 = 4100;
        SendMessageW(HWND(list_hwnd as *mut _), LVM_GETITEMCOUNT, None, None).0 as usize
    }

    /// 当前列表里打勾的项 → 更新 c.checked。
    unsafe fn sync_checks(c: &mut Ctx) {
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
        let n = list_count(c.list_hwnd).min(c.dbs.len());
        for i in 0..n {
            let st = SendMessageW(
                HWND(c.list_hwnd as *mut _),
                LVM_GETITEMSTATE,
                Some(WPARAM(i)),
                Some(LPARAM(LVIS_STATEIMAGEMASK as isize)),
            );
            let on = ((st.0 as u32) >> 12) == 2; // 2 = checked
            c.checked[i] = on;
        }
    }

    unsafe fn set_check_state(list_hwnd: isize, idx: usize, on: bool) {
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
        use windows::Win32::Foundation::{HWND, WPARAM};
        // LVITEM 布局（64 位）：mask, iItem, iSubItem, state, stateMask, pszText, ...
        #[repr(C)]
        struct LvItem {
            mask: u32,
            i_item: i32,
            i_sub: i32,
            state: u32,
            state_mask: u32,
            psz_text: *mut u16,
            cch_text: i32,
            i_image: i32,
            l_param: isize,
            i_indent: i32,
            i_group: i32,
            c_columns: u32,
            pu_columns: *mut i32,
            i_image_list: i32,
        }
        // fix91：LVITEM.state 里的 state image index 必须左移 12 位
        // （stateMask = LVIS_STATEIMAGEMASK）。写成裸 2/1 时 CheckState 被当 0
        // → 勾选框不显示、sync_checks 永远读回 false。
        let mut it = LvItem {
            mask: LVIF_STATE,
            i_item: idx as i32,
            i_sub: 0,
            state: (if on { 2u32 } else { 1u32 }) << 12,
            state_mask: LVIS_STATEIMAGEMASK,
            psz_text: std::ptr::null_mut(),
            cch_text: 0,
            i_image: 0,
            l_param: 0,
            i_indent: 0,
            i_group: 0,
            c_columns: 0,
            pu_columns: std::ptr::null_mut(),
            i_image_list: 0,
        };
        SendMessageW(
            HWND(list_hwnd as *mut _),
            LVM_SETITEMSTATE,
            Some(WPARAM(idx)),
            Some(windows::Win32::Foundation::LPARAM(&mut it as *mut _ as isize)),
        );
    }

    /// 重建列表（勾选状态按 c.checked）。
    unsafe fn rebuild_list(c: &mut Ctx) {
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        let h = HWND(c.list_hwnd as *mut _);
        SendMessageW(h, LVM_DELETEALLITEMS, None, None);
        #[repr(C)]
        struct LvItem {
            mask: u32,
            i_item: i32,
            i_sub: i32,
            state: u32,
            state_mask: u32,
            psz_text: *mut u16,
            cch_text: i32,
            i_image: i32,
            l_param: isize,
            i_indent: i32,
            i_group: i32,
            c_columns: u32,
            pu_columns: *mut i32,
            i_image_list: i32,
        }
        for (i, db) in c.dbs.iter().enumerate() {
            let name = dict_name(db);
            let mut w = wide_z(&name);
            let mut it = LvItem {
                mask: LVIF_TEXT,
                i_item: i as i32,
                i_sub: 0,
                state: 0,
                state_mask: 0,
                psz_text: w.as_mut_ptr(),
                cch_text: 0,
                i_image: 0,
                l_param: 0,
                i_indent: 0,
                i_group: 0,
                c_columns: 0,
                pu_columns: std::ptr::null_mut(),
                i_image_list: 0,
            };
            SendMessageW(
                h,
                LVM_INSERTITEMW,
                Some(WPARAM(0)),
                Some(LPARAM(&mut it as *mut _ as isize)),
            );
            set_check_state(c.list_hwnd, i, c.checked.get(i).copied().unwrap_or(false));
        }
    }

    unsafe fn list_selected_index(list_hwnd: isize) -> Option<usize> {
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
        use windows::Win32::Foundation::{HWND, LPARAM};
        let sel = SendMessageW(
            HWND(list_hwnd as *mut _),
            LVM_GETNEXTITEM,
            None,
            Some(LPARAM(LVNI_SELECTED as isize)),
        )
        .0;
        if sel < 0 { None } else { Some(sel as usize) }
    }

    // ------------------------------------------------------------ 结果刷新

    unsafe fn set_result_text(c: &Ctx, text: &str) {
        use windows::Win32::UI::WindowsAndMessaging::SetWindowTextW;
        use windows::Win32::Foundation::HWND;
        let w = wide_z(text);
        let _ = SetWindowTextW(HWND(c.result_hwnd as *mut _), windows::core::PCWSTR(w.as_ptr()));
    }

    /// fix90：把 RichEdit 里的字根区间（码位 U+F0000–U+F0FFF 代理对）单独切成 98WB-2 字体。
    /// 不做这一步，正文会整篇用正文字体，字根 PUA 全是方块。
    unsafe fn apply_radical_runs(rich: isize, point: i32) {
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, GetWindowTextLengthW, GetWindowTextW};
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        ensure_radical_font();
        let h = HWND(rich as *mut _);
        // 关闭 AUTOFONT：RichEdit 会把 U+F0xxx 代理对当"未知脚本"自动换字体，盖掉 98WB-2。
        const EM_GETLANGOPTIONS: u32 = 1145;
        const EM_SETLANGOPTIONS: u32 = 1144;
        const EM_EXSETSEL: u32 = 1079;
        const EM_SETCHARFORMAT: u32 = 1092;
        const SCF_SELECTION: usize = 0x0001;
        const IMF_AUTOFONT: i32 = 0x0002;
        const IMF_AUTOFONTSIZEADJUST: i32 = 0x0010;
        const IMF_NORTFFONTSUBSTITUTE: i32 = 1024;
        let lang = SendMessageW(h, EM_GETLANGOPTIONS, None, None).0 as i32;
        SendMessageW(
            h,
            EM_SETLANGOPTIONS,
            Some(WPARAM(0)),
            Some(LPARAM((lang & !(IMF_AUTOFONT | IMF_AUTOFONTSIZEADJUST | IMF_NORTFFONTSUBSTITUTE)) as isize)),
        );

        let len = GetWindowTextLengthW(h) as usize;
        if len == 0 {
            return;
        }
        let mut buf = vec![0u16; len + 1];
        let got = GetWindowTextW(h, &mut buf) as usize;
        if got == 0 {
            return;
        }
        let text = &buf[..got];

        // 外部 UTF-16 索引 → 内部 cp（CRLF 在 RichEdit 内只算 1 个段落符）
        let mut ext_to_int = vec![0i32; got + 1];
        let mut shift = 0i32;
        for i in 0..got {
            ext_to_int[i] = i as i32 - shift;
            if text[i] == 0x000D && i + 1 < got && text[i + 1] == 0x000A {
                shift += 1;
            }
        }
        ext_to_int[got] = got as i32 - shift;

        // CHARFORMAT2W：手写布局（与 Win32 一致）
        #[repr(C)]
        struct CharFormat2W {
            cb_size: u32,
            dw_mask: u32,
            dw_effects: u32,
            y_height: i32,
            y_offset: i32,
            cr_text_color: u32,
            b_char_set: u8,
            b_pitch_and_family: u8,
            sz_face_name: [u16; 32],
            w_weight: u16,
            s_spacing: i16,
            cr_back_color: u32,
            lcid: u32,
            dw_reserved: u32,
            s_style: i16,
            w_kerning: u16,
            b_underline_type: u8,
            b_animation: u8,
            b_rev_author: u8,
            b_underline_color: u8,
        }
        const CFM_FACE: u32 = 0x2000_0000;
        const CFM_SIZE: u32 = 0x8000_0000;
        const CFM_CHARSET: u32 = 0x0800_0000;
        const CFM_LCID: u32 = 0x0200_0000;

        let mut cf = CharFormat2W {
            cb_size: std::mem::size_of::<CharFormat2W>() as u32,
            dw_mask: CFM_FACE | CFM_SIZE | CFM_CHARSET | CFM_LCID,
            dw_effects: 0,
            y_height: point * 20,
            y_offset: 0,
            cr_text_color: 0,
            b_char_set: windows::Win32::Graphics::Gdi::DEFAULT_CHARSET.0 as u8,
            b_pitch_and_family: 0,
            sz_face_name: [0u16; 32],
            w_weight: 0,
            s_spacing: 0,
            cr_back_color: 0,
            lcid: 0x0409,
            dw_reserved: 0,
            s_style: 0,
            w_kerning: 0,
            b_underline_type: 0,
            b_animation: 0,
            b_rev_author: 0,
            b_underline_color: 0,
        };
        let face: Vec<u16> = "98WB-2".encode_utf16().collect();
        for (i, c) in face.iter().take(31).enumerate() {
            cf.sz_face_name[i] = *c;
        }

        let mut runs: Vec<(i32, i32)> = Vec::new();
        let mut i = 0usize;
        while i < got {
            let c = text[i];
            let mut clen = 1usize;
            let mut is_radical = false;
            if (0xD800..=0xDBFF).contains(&c) && i + 1 < got {
                let c2 = text[i + 1];
                if (0xDC00..=0xDFFF).contains(&c2) {
                    let cp = 0x10000 + (((c as i32) - 0xD800) << 10) + ((c2 as i32) - 0xDC00);
                    is_radical = (0xF0000..=0xF0FFF).contains(&cp);
                    clen = 2;
                }
            }
            if is_radical {
                let start = ext_to_int[i];
                let mut end = ext_to_int[i + clen];
                if end <= start {
                    end = start + 1;
                }
                runs.push((start, end - start));
            }
            i += clen;
        }
        #[repr(C)]
        struct CharRange { cp_min: i32, cp_max: i32 }
        for (start, len) in &runs {
            let mut cr = CharRange { cp_min: *start, cp_max: *start + *len };
            SendMessageW(h, EM_EXSETSEL, None, Some(LPARAM(&mut cr as *mut _ as isize)));
            SendMessageW(
                h,
                EM_SETCHARFORMAT,
                Some(WPARAM(SCF_SELECTION)),
                Some(LPARAM(&mut cf as *mut _ as isize)),
            );
        }
        let mut cr0 = CharRange { cp_min: 0, cp_max: 0 };
        SendMessageW(h, EM_EXSETSEL, None, Some(LPARAM(&mut cr0 as *mut _ as isize)));
    }

    unsafe fn refresh_result(c: &mut Ctx) {
        let word = c.word.clone();
        let text = build_result(c, &word);
        c.last_result = text.clone();
        set_result_text(c, &text);
        apply_radical_runs(c.result_hwnd, c.font_pt);
        // 刷新字根面板
        c.plan = radical_keyboard::paint_plan(&word);
        c.radical_scroll = 0;
        c.radical_scroll = 0;
        if c.radical_hwnd != 0 {
            use windows::Win32::Graphics::Gdi::InvalidateRect;
            use windows::Win32::Foundation::HWND;
            let _ = InvalidateRect(Some(HWND(c.radical_hwnd as *mut _)), None, true);
        }
    }

    // ------------------------------------------------------------ 字根面板绘制

    /// fix90：加载 98WB 字根字体（进程内临时加载，不写注册表）。
    /// 98WB-1.otf 的家族名是 "98WB-2"（含全部汉字+PUA 字根），98WB-2.otf 同名。
    /// 漏掉这一步 → CreateFont("98WB-2") 落空 → 字根全变方块或落回正文字体（用户实机反馈）。
    fn ensure_radical_font() {
        use std::sync::Once;
        static ONCE: Once = Once::new();
        ONCE.call_once(|| unsafe {
            use windows::Win32::Graphics::Gdi::AddFontResourceW;
            use windows::core::PCWSTR;
            let mut cands: Vec<std::path::PathBuf> = Vec::new();
            if let Ok(app) = std::env::var("APPDATA") {
                cands.push(std::path::PathBuf::from(&app).join("Rime/fonts/98WB-1.otf"));
                cands.push(std::path::PathBuf::from(&app).join("Rime/fonts/98WB-2.otf"));
                cands.push(std::path::PathBuf::from(&app).join("Rime/fonts/98WB-0.otf"));
            }
            if let Ok(exe) = std::env::current_exe() {
                if let Some(d) = exe.parent() {
                    cands.push(d.join("fonts/98WB-1.otf"));
                    cands.push(d.join("fonts/98WB-2.otf"));
                    cands.push(d.join("fonts/98WB-0.otf"));
                }
            }
            for c in cands {
                if c.is_file() {
                    let w = wide_z(&c.to_string_lossy());
                    let n = AddFontResourceW(PCWSTR(w.as_ptr()));
                    if n > 0 {
                        return;
                    }
                }
            }
        });
    }

    /// 按字体名建字体；face 为空时用 Microsoft YaHei。
    fn make_font_face(pt: i32, face: &str, bold: bool) -> isize {
        use windows::Win32::Graphics::Gdi::*;
        unsafe {
            let wface: Vec<u16> = face.encode_utf16().collect();
            let h = CreateFontW(
                -(pt as i32) * 96 / 72,
                0,
                0,
                0,
                if bold { FW_BOLD.0 as i32 } else { FW_NORMAL.0 as i32 },
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                DEFAULT_PITCH.0 as u32,
                windows::core::PCWSTR(wface.as_ptr()),
            );
            h.0 as isize
        }
    }

    fn make_font(pt: i32, bold: bool) -> isize {
        ensure_radical_font();
        make_font_face(pt, "Microsoft YaHei", bold)
    }

    fn make_radical_font(pt: i32) -> isize {
        ensure_radical_font();
        make_font_face(pt, "98WB-2", false)
    }

    fn rgb(r: u8, g: u8, b: u8) -> u32 {
        (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
    }

    unsafe fn fill_rect(dc: windows::Win32::Graphics::Gdi::HDC, r: windows::Win32::Foundation::RECT, color: u32) {
        use windows::Win32::Graphics::Gdi::*;
        let brush = CreateSolidBrush(windows::Win32::Foundation::COLORREF(color));
        let _ = FillRect(dc, &r, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }

    unsafe fn draw_text_at(
        dc: windows::Win32::Graphics::Gdi::HDC,
        text: &str,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        color: u32,
        flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
    ) {
        use windows::Win32::Graphics::Gdi::*;
        use windows::Win32::Foundation::RECT;
        let mut wbuf = wide_z(text);
        let n = wbuf.len() - 1;
        let mut rc = RECT { left: x, top: y, right: x + w, bottom: y + h };
        SetTextColor(dc, windows::Win32::Foundation::COLORREF(color));
        SetBkMode(dc, TRANSPARENT);
        let _ = DrawTextW(dc, &mut wbuf[..n], &mut rc, flags);
    }

    unsafe fn paint_radical(hwnd: isize) {
        use windows::Win32::Graphics::Gdi::*;
        use windows::Win32::Foundation::{RECT, HWND};
        use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
        use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

        let cp = CTX.load(Ordering::SeqCst) as *mut Ctx;
        if cp.is_null() {
            return;
        }
        let c = &mut *cp;
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(HWND(hwnd as *mut _), &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(HWND(hwnd as *mut _), &mut rc);
        let w = rc.right;
        let h = rc.bottom;

        // 背景
        fill_rect(hdc, rc, rgb(0xFF, 0xFF, 0xFF));

        // 键盘（fix93：随字根面板宽/高自动放大缩小 —— 原来 clamp 26..54 固定，拖宽面板字根图不跟着变）
        let k_gap = (w / 90).clamp(4, 10);
        let avail = (w - 24).max(120);
        // 横向 10 列限制
        let kw_h = (avail - 9 * k_gap) / 10;
        // 纵向：键盘最多占面板高度 42%（下面还要出口诀/拆分）
        let kw_v = ((h * 42 / 100) - 36 - 2 * k_gap) / 3;
        let mut k_w = kw_h.min(kw_v.max(20));
        k_w = k_w.clamp(20, 120);
        let k_h = k_w;
        let total_kw = 10 * k_w + 9 * k_gap;
        let x0 = ((w - total_kw) / 2).max(12);
        let y0 = 36i32;
        let plan = &c.plan;
        let keys = &plan.keys;

        let old_font = if c.hfont_body != 0 {
            SelectObject(hdc, HGDIOBJ(c.hfont_body as *mut _))
        } else {
            HGDIOBJ::default()
        };

        draw_text_at(hdc, "这个字根在哪个键", 12, 8, w - 24, 24, rgb(0x5F, 0x5E, 0x5A), DT_LEFT | DT_SINGLELINE);

        // fix93：键帽字号跟键大小走（原来固定 13pt，键放大后字很小）
        let key_pt = (k_w * 30 / 100).clamp(9, 30);
        let key_font = make_font_face(key_pt, "Microsoft YaHei", false);
        let old_key_font = if key_font != 0 {
            SelectObject(hdc, HGDIOBJ(key_font as *mut _))
        } else {
            HGDIOBJ::default()
        };

        let rows: [&str; 3] = ["qwertyuiop", "asdfghjkl", "zxcvbnm"];
        let indents = [0i32, 1, 2];
        let k_step = k_w + k_gap;
        let rad = (k_w * 14 / 100).clamp(4, 16);
        let pw = (k_w * 5 / 100).clamp(2, 5);
        for (r, row) in rows.iter().enumerate() {
            let base = x0 + indents[r] * k_step / 2;
            for (ci, kc) in row.chars().enumerate() {
                let k = kc.to_ascii_lowercase();
                let kr = RECT {
                    left: base + ci as i32 * k_step,
                    top: y0 + r as i32 * (k_h + k_gap),
                    right: base + ci as i32 * k_step + k_w,
                    bottom: y0 + r as i32 * (k_h + k_gap) + k_h,
                };
                let on = keys.contains(&k);
                let bg = if on { rgb(0xFA, 0xC7, 0x75) } else { rgb(0xFF, 0xFF, 0xFF) };
                let pen_col = if on { rgb(0x85, 0x4F, 0x0B) } else { rgb(0xD3, 0xD1, 0xC7) };
                let brush = CreateSolidBrush(windows::Win32::Foundation::COLORREF(bg));
                let pen = CreatePen(PS_SOLID, if on { pw } else { 1 }, windows::Win32::Foundation::COLORREF(pen_col));
                let ob = SelectObject(hdc, HGDIOBJ(brush.0));
                let op = SelectObject(hdc, HGDIOBJ(pen.0));
                let _ = RoundRect(hdc, kr.left, kr.top, kr.right, kr.bottom, rad, rad);
                SelectObject(hdc, ob);
                SelectObject(hdc, op);
                let _ = DeleteObject(HGDIOBJ(brush.0));
                let _ = DeleteObject(HGDIOBJ(pen.0));
                let up = k.to_ascii_uppercase().to_string();
                let tcol = if on { rgb(0x41, 0x24, 0x02) } else { rgb(0xB4, 0xB2, 0xA9) };
                draw_text_at(hdc, &up, kr.left, kr.top, k_w, k_h, tcol, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                if on {
                    if let Some(ord) = plan.key_order.get(&k) {
                        let badge: String = ord.iter().map(|n| n.to_string()).collect::<Vec<_>>().join("·");
                        draw_text_at(hdc, &badge, kr.right - k_w * 62 / 100, kr.top, k_w * 62 / 100, k_w * 40 / 100, rgb(0xB0, 0x1A, 0x14), DT_RIGHT | DT_TOP | DT_SINGLELINE | DT_NOCLIP);
                    }
                }
            }
        }
        // 恢复正文字体并释放键帽临时字体
        if key_font != 0 {
            SelectObject(hdc, old_key_font);
            let _ = DeleteObject(HGDIOBJ(key_font as *mut _));
        }

        // 下方内容区（口诀 + 逐字拆分），可滚动
        let content_top0 = y0 + 3 * (k_h + k_gap) + 8;
        let clip_top = y0 + 3 * (k_h + k_gap);
        let clip_bottom = h - 4;
        let saved = SaveDC(hdc);
        let _ = IntersectClipRect(hdc, 4, clip_top, w - 4, clip_bottom);
        let mut ly = content_top0 - c.radical_scroll;

        if keys.is_empty() {
            draw_text_at(hdc, "（词条为空，或字根表未加载）", 12, ly, w - 24, 24, rgb(0x9A, 0x97, 0x8E), DT_LEFT | DT_SINGLELINE);
        } else {
            draw_text_at(hdc, "字根口诀（五笔98）：", 12, ly, w - 24, 28, rgb(0x63, 0x38, 0x06), DT_LEFT | DT_TOP | DT_SINGLELINE);
            ly += 32;
            for k in keys {
                let line = radical_keyboard::mnemonic_line(*k);
                draw_text_at(hdc, &line, 12, ly, w - 24, 30, rgb(0x41, 0x24, 0x02), DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOCLIP);
                ly += 32;
                if let Some(glyphs) = plan.radical_map.get(k) {
                    // fix90：字根是 PUA 字形，必须用 98WB-2 字体（正文 YaHei 里是方块）
                    let mut gx = 28;
                    let mut drawn = 0;
                    if c.hfont_radical != 0 {
                        SelectObject(hdc, HGDIOBJ(c.hfont_radical as *mut _));
                    }
                    for g in glyphs {
                        if gx > w - 40 || drawn >= 16 {
                            break;
                        }
                        draw_text_at(hdc, g, gx, ly, 40, 42, rgb(0x85, 0x4F, 0x0B), DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOCLIP);
                        // 估算宽度：用文本宽度不好拿，按 26px 近似推进
                        gx += 28;
                        drawn += 1;
                    }
                    if c.hfont_body != 0 {
                        SelectObject(hdc, HGDIOBJ(c.hfont_body as *mut _));
                    }
                    ly += 42;
                }
            }
            ly += 8;
            // 逐字拆分
            for ch in c.word.chars() {
                if let Some(s) = radical_keyboard::lookup(ch) {
                    let head = format!("{}  {}", ch, s.code);
                    draw_text_at(hdc, &head, 12, ly, w - 24, 26, rgb(0x63, 0x38, 0x06), DT_LEFT | DT_SINGLELINE);
                    ly += 26;
                    // fix90：字根段用 98WB-2，键标注 (K) 用正文字体 —— 逐段交替画
                    let mut rx = 12i32;
                    for (k, r) in s.radicals.iter().enumerate() {
                        if k > 0 {
                            rx += 4;
                        }
                        if c.hfont_radical != 0 {
                            SelectObject(hdc, HGDIOBJ(c.hfont_radical as *mut _));
                        }
                        draw_text_at(hdc, r, rx, ly, 40, 46, rgb(0x41, 0x24, 0x02), DT_LEFT | DT_SINGLELINE);
                        rx += (r.chars().count() as i32) * 24 + 2;
                        if c.hfont_body != 0 {
                            SelectObject(hdc, HGDIOBJ(c.hfont_body as *mut _));
                        }
                        let key = s.code.chars().nth(k).map(|x| x.to_ascii_uppercase()).unwrap_or('?');
                        let tag = format!("({})", key);
                        draw_text_at(hdc, &tag, rx, ly, 40, 46, rgb(0x41, 0x24, 0x02), DT_LEFT | DT_SINGLELINE);
                        rx += 22;
                    }
                    ly += 50;
                }
            }
            // 整词编码
            if c.word.chars().count() > 1 {
                if let Some(code) = radical_keyboard::phrase_code(&c.word) {
                    let head = format!("整词编码  {} = {}", c.word, code);
                    draw_text_at(hdc, &head, 12, ly, w - 24, 30, rgb(0x8B, 0x45, 0x13), DT_LEFT | DT_TOP | DT_SINGLELINE);
                    ly += 30;
                }
            }
        }

        // 滚动信息
        let content_h = (ly + c.radical_scroll) - content_top0;
        let viewport_h = clip_bottom - clip_top;
        let mut mx = content_h - viewport_h;
        if mx < 0 {
            mx = 0;
        }
        let mut clamped = false;
        if c.radical_scroll > mx {
            c.radical_scroll = mx;
            clamped = true;
        }
        c.radical_max_scroll = mx;
        c.radical_content_h = content_h;
        c.radical_viewport_top = clip_top;
        c.radical_viewport_bottom = clip_bottom;

        let _ = RestoreDC(hdc, saved);
        if c.hfont_body != 0 {
            SelectObject(hdc, old_font);
        }
        let _ = EndPaint(HWND(hwnd as *mut _), &ps);

        // 滚动条位置
        #[repr(C)]
        struct ScrollInfo {
            cb_size: u32,
            f_mask: u32,
            n_min: i32,
            n_max: i32,
            n_page: u32,
            n_pos: i32,
            n_track_pos: i32,
        }
        #[link(name = "user32")]
        extern "system" {
            fn SetScrollInfo(hwnd: *mut core::ffi::c_void, nbar: i32, lpsi: *const ScrollInfo, redraw: i32) -> i32;
        }
        const SIF_RANGE: u32 = 1;
        const SIF_PAGE: u32 = 2;
        const SIF_POS: u32 = 4;
        const SIF_DISABLENOSCROLL: u32 = 8; // fix93：内容不够长时也保留滚动条占位，避免布局跳动
        const SB_VERT: i32 = 1;
        let si = ScrollInfo {
            cb_size: std::mem::size_of::<ScrollInfo>() as u32,
            f_mask: SIF_RANGE | SIF_PAGE | SIF_POS | SIF_DISABLENOSCROLL,
            n_min: 0,
            // fix93：nMax 是"总内容高度"（Windows 可滚最大位置 = nMax - nPage + 1），
            // 之前填 max_scroll 导致滑块行程偏短、拖不到底。
            n_max: c.radical_max_scroll + viewport_h.max(1),
            n_page: viewport_h.max(1) as u32,
            n_pos: c.radical_scroll,
            n_track_pos: 0,
        };
        SetScrollInfo(hwnd as *mut core::ffi::c_void, SB_VERT, &si, 1);
        if clamped {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                Some(HWND(hwnd as *mut _)),
                None,
                true,
            );
        }
    }

    // ------------------------------------------------------------ 窗口过程

    // fix93：分隔线拖拽需要捕获鼠标（避免直接加 Win32_UI_Input_KeyboardAndMouse feature 增加体积）
    #[link(name = "user32")]
    extern "system" {
        fn SetCapture(hwnd: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
        fn ReleaseCapture() -> i32;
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
        if cp.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let c = &mut *cp;
        match msg {
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as i32;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
                match id {
                    IDC_SEARCH | IDC_WORD => {
                        if id == IDC_SEARCH || code == 0 {
                            sync_checks(c);
                            c.word = get_text(c.hwnd, IDC_WORD);
                            refresh_result(c);
                        }
                        LRESULT(0)
                    }
                    IDC_FONT => {
                        // 字号变化时重设结果字体
                        let s = get_text(c.hwnd, IDC_FONT);
                        if let Ok(v) = s.trim().parse::<i32>() {
                            let v = v.clamp(9, 40);
                            if v != c.font_pt {
                                c.font_pt = v;
                                apply_result_font(c);
                            }
                        }
                        LRESULT(0)
                    }
                    IDC_ALL => {
                        for v in c.checked.iter_mut() {
                            *v = true;
                        }
                        rebuild_list(c);
                        refresh_result(c);
                        LRESULT(0)
                    }
                    IDC_NONE => {
                        for v in c.checked.iter_mut() {
                            *v = false;
                        }
                        rebuild_list(c);
                        refresh_result(c);
                        LRESULT(0)
                    }
                    IDC_RESTORE => {
                        // fix91：恢复全部词典 = 清空 hidden 并按目录重扫（原版 RestoreAllHiddenDicts）
                        restore_hidden(c);
                        LRESULT(0)
                    }
                    IDC_UP => { move_sel(c, -1); persist_order(c); refresh_result(c); LRESULT(0) }
                    IDC_DOWN => { move_sel(c, 1); persist_order(c); refresh_result(c); LRESULT(0) }
                    IDC_TOP => { move_sel(c, i32::MIN); persist_order(c); refresh_result(c); LRESULT(0) }
                    IDC_DELDB => {
                        // fix91：移除勾选的词典 → 写 hidden 并保存（原版 HideCheckedDicts）
                        hide_checked(c);
                        LRESULT(0)
                    }
                    IDC_SIDE => {
                        c.layout.hide_side = !c.layout.hide_side;
                        let w = if c.layout.hide_side { "显示侧栏" } else { "隐藏侧栏" };
                        set_dlg_text(c.hwnd, IDC_SIDE, w);
                        layout_widgets(c);
                        LRESULT(0)
                    }
                    IDC_MIN => {
                        let _ = ShowWindow(hwnd, SW_MINIMIZE);
                        LRESULT(0)
                    }
                    IDC_IMPORT => {
                        do_import(c);
                        LRESULT(0)
                    }
                    IDC_CLOSE => {
                        DestroyWindow(hwnd).ok();
                        LRESULT(0)
                    }
                    IDC_DELWORD => {
                        delete_word_from_checked(c);
                        LRESULT(0)
                    }
                    IDC_LIST if code == 0 => {
                        // 列表框点击 → 同步勾选并刷新
                        sync_checks(c);
                        refresh_result(c);
                        LRESULT(0)
                    }
                    _ => LRESULT(0),
                }
            }
            WM_PAINT => {
                // fix93：两条分栏缝里各画一条浅灰竖线（标记可拖动分隔线），窗口其余仍走类背景
                if !c.layout.hide_side {
                    use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, FillRect, CreateSolidBrush, DeleteObject, HGDIOBJ, PAINTSTRUCT};
                    use windows::Win32::Foundation::{COLORREF, HWND};
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    let mut rc = windows::Win32::Foundation::RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    let w = rc.right;
                    let line = CreateSolidBrush(COLORREF(0x00C7D1D3)); // #D3D1C7
                    for cx in [14 + c.layout.list_w + SPLIT_GAP / 2, w - 14 - c.layout.radical_w - SPLIT_GAP / 2] {
                        let r = windows::Win32::Foundation::RECT {
                            left: cx - 1,
                            top: rc.top + 6,
                            right: cx + 1,
                            bottom: rc.bottom - 6,
                        };
                        let _ = FillRect(hdc, &r, line);
                    }
                    let _ = DeleteObject(HGDIOBJ(line.0));
                    let _ = EndPaint(hwnd, &ps);
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_SIZE => {
                layout_widgets(c);
                // fix93：重画主窗口（分隔线要跟着分栏宽度重新画）
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                // 重画字根面板（尺寸变化，需重算内容高度）
                if !c.layout.hide_side && c.radical_hwnd != 0 {
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(HWND(c.radical_hwnd as *mut _)), None, true);
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN_M => {
                // fix93：拖动三栏分隔线（左|结果、结果|字根 两条 8px 分缝）。
                // 之前缺 SetCapture → 鼠标一移进子控件就收不到 WM_MOUSEMOVE，看起来"拖不动"；
                // 且结果区与字根面板之间紧贴没有缝，右侧分隔线根本无法命中。
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                if !c.layout.hide_side {
                    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
                    use windows::Win32::Foundation::HWND;
                    let mut rc = windows::Win32::Foundation::RECT::default();
                    let _ = GetClientRect(HWND(c.hwnd as *mut _), &mut rc);
                    let w = rc.right;
                    let margin = 14i32;
                    let list_right = margin + c.layout.list_w + SPLIT_GAP / 2;
                    let radical_left = w - margin - c.layout.radical_w - SPLIT_GAP / 2;
                    if (x - list_right).abs() <= 8 {
                        c.layout.drag = 1;
                        SetCapture(hwnd.0);
                        return LRESULT(0);
                    }
                    if (x - radical_left).abs() <= 8 {
                        c.layout.drag = 2;
                        SetCapture(hwnd.0);
                        return LRESULT(0);
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_MOUSEMOVE_M => {
                if c.layout.drag != 0 {
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let margin = 14i32;
                    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
                    use windows::Win32::Foundation::HWND;
                    let mut rc = windows::Win32::Foundation::RECT::default();
                    let _ = GetClientRect(HWND(c.hwnd as *mut _), &mut rc);
                    let w = rc.right;
                    if c.layout.drag == 1 {
                        let nw = (x - margin - SPLIT_GAP / 2).clamp(150, (w - 2 * margin - 2 * SPLIT_GAP - 360 - 300).max(150));
                        c.layout.list_w = nw;
                    } else if c.layout.drag == 2 {
                        let nw = (w - margin - x - SPLIT_GAP / 2).clamp(300, (w - 2 * margin - 2 * SPLIT_GAP - 360 - 150).max(300));
                        c.layout.radical_w = nw;
                    }
                    layout_widgets(c);
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, true);
                    if c.radical_hwnd != 0 {
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(HWND(c.radical_hwnd as *mut _)), None, true);
                    }
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_LBUTTONUP_M => {
                if c.layout.drag != 0 {
                    c.layout.drag = 0;
                    ReleaseCapture();
                    save_geometry(c);
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            0x0215 /*WM_CAPTURECHANGED*/ => {
                c.layout.drag = 0;
                LRESULT(0)
            }
            WM_SETCURSOR_M => {
                // fix93：光标移到分缝（含相邻控件边缘 8px）→ 显示左右调整光标
                let ht = ((lparam.0 >> 16) & 0xFFFF) as u32;
                if ht == 1 /*HTCLIENT*/ && !c.layout.hide_side {
                    use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, LoadCursorW, IDC_SIZEWE, SetCursor};
                    use windows::Win32::Foundation::{HWND, POINT};
                    use windows::Win32::Graphics::Gdi::ScreenToClient;
                    let mut rc = windows::Win32::Foundation::RECT::default();
                    let _ = GetClientRect(HWND(c.hwnd as *mut _), &mut rc);
                    let mut pt = POINT::default();
                    if windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt).is_ok() {
                        let _ = ScreenToClient(HWND(c.hwnd as *mut _), &mut pt);
                        let margin = 14i32;
                        let list_right = margin + c.layout.list_w + SPLIT_GAP / 2;
                        let radical_left = rc.right - margin - c.layout.radical_w - SPLIT_GAP / 2;
                        if (pt.x - list_right).abs() <= 8 || (pt.x - radical_left).abs() <= 8 {
                            if let Ok(hc) = LoadCursorW(None, IDC_SIZEWE) {
                                let _ = SetCursor(Some(hc));
                            }
                            return LRESULT(1);
                        }
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CLOSE => {
                save_geometry(c);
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

    fn move_sel(c: &mut Ctx, dir: i32) {
        unsafe {
            if let Some(i) = list_selected_index(c.list_hwnd) {
                if i >= c.dbs.len() {
                    return;
                }
                let j = if dir == i32::MIN {
                    0
                } else {
                    let j = i as i32 + dir;
                    if j < 0 || j as usize >= c.dbs.len() {
                        return;
                    }
                    j as usize
                };
                if i == j {
                    return;
                }
                c.dbs.swap(i, j);
                c.checked.swap(i, j);
                rebuild_list(c);
            }
        }
    }

    unsafe fn apply_result_font(c: &Ctx) {
        // fix90：原版 MakeDictResultFont 用 "98WB-2" 做整个结果框的默认字体
        // （该字体含 20945 个汉字 + PUA 字根，字根才不会变方块）。
        // 不能用 Microsoft YaHei —— YaHei 没有 PUA 字根字形，全靠 fallback 不生效。
        use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_SETFONT};
        let f = make_radical_font(c.font_pt);
        if f != 0 {
            SendMessageW(HWND(c.result_hwnd as *mut _), WM_SETFONT, Some(WPARAM(f as usize)), Some(LPARAM(1)));
        }
    }

    unsafe fn get_text(hwnd: isize, id: i32) -> String {
        use windows::Win32::UI::WindowsAndMessaging::GetDlgItemTextW;
        use windows::Win32::Foundation::HWND;
        let mut buf = [0u16; 1024];
        let n = GetDlgItemTextW(HWND(hwnd as *mut _), id, &mut buf);
        String::from_utf16_lossy(&buf[..n as usize])
    }
    unsafe fn set_dlg_text(hwnd: isize, id: i32, text: &str) {
        use windows::Win32::UI::WindowsAndMessaging::SetDlgItemTextW;
        use windows::Win32::Foundation::HWND;
        let w = wide_z(text);
        let _ = SetDlgItemTextW(HWND(hwnd as *mut _), id, windows::core::PCWSTR(w.as_ptr()));
    }

    /// 保存当前词典顺序到 `dict_query.json` 的 `order`（对应 C++ PersistDictOrder）。
    fn persist_order(c: &Ctx) {
        let mut cfg = load_cfg();
        cfg.order = c.dbs.clone();
        cfg.dbs = c.dbs.clone();
        cfg.font_size = c.font_pt;
        save_cfg(&cfg);
    }

    /// 保存窗口几何 + 分栏宽度 + 字号（对应 C++ SaveDictUiCfg 写回窗口尺寸）。
    fn save_geometry(c: &Ctx) {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
        use windows::Win32::Foundation::HWND;
        unsafe {
            let mut rc = RECT::default();
            let _ = GetWindowRect(HWND(c.hwnd as *mut _), &mut rc);
            if rc.right > rc.left && rc.bottom > rc.top {
                let mut cfg = load_cfg();
                cfg.window_w = rc.right - rc.left;
                cfg.window_h = rc.bottom - rc.top;
                cfg.split_w = c.layout.list_w;
                cfg.radical_w = c.layout.radical_w;
                cfg.font_size = c.font_pt;
                cfg.dbs = c.dbs.clone();
                save_cfg(&cfg);
            }
        }
    }

    /// 移除勾选的词典（对应 C++ HideCheckedDicts）：只写 hidden，不删文件。
    fn hide_checked(c: &mut Ctx) {
        unsafe {
            sync_checks(c);
        }
        let mut keep: Vec<String> = Vec::new();
        let mut hide_n = 0usize;
        let mut cfg = load_cfg();
        let hn = cfg.hidden.iter().map(|h| norm(h)).collect::<Vec<_>>();
        for (i, db) in c.dbs.iter().enumerate() {
            if c.checked.get(i).copied().unwrap_or(false) {
                if !hn.contains(&norm(db)) {
                    cfg.hidden.push(db.clone());
                }
                hide_n += 1;
            } else {
                keep.push(db.clone());
            }
        }
        if hide_n == 0 {
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION, MB_OK};
                let t = wide_z("先勾选要移除的词典。");
                let cap = wide_z("词典反查");
                MessageBoxW(
                    Some(HWND(c.hwnd as *mut _)),
                    windows::core::PCWSTR(t.as_ptr()),
                    windows::core::PCWSTR(cap.as_ptr()),
                    MB_OK | MB_ICONINFORMATION,
                );
            }
            return;
        }
        cfg.dbs = keep.clone();
        cfg.order = keep.clone();
        save_cfg(&cfg);
        c.dbs = keep;
        c.checked = vec![true; c.dbs.len()];
        unsafe {
            rebuild_list(c);
            refresh_result(c);
        }
    }

    /// 恢复全部词典（对应 C++ RestoreAllHiddenDicts）：清 hidden 并按目录重扫。
    fn restore_hidden(c: &mut Ctx) {
        let mut cfg = load_cfg();
        if cfg.hidden.is_empty() {
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION, MB_OK};
                let t = wide_z("没有被移除的词典。");
                let cap = wide_z("词典反查");
                MessageBoxW(
                    Some(HWND(c.hwnd as *mut _)),
                    windows::core::PCWSTR(t.as_ptr()),
                    windows::core::PCWSTR(cap.as_ptr()),
                    MB_OK | MB_ICONINFORMATION,
                );
            }
            return;
        }
        cfg.hidden.clear();
        // fix93：恢复全部词典 = 清 hidden + 重新扫 %APPDATA%\Rime\dicts 把被移除过的词典补回 dbs。
        // 旧实现只清 hidden、不补 dbs：被「移除词典」拿掉的条目（实见 极点汉语词典）永远回不来。
        if let Ok(app) = std::env::var("APPDATA") {
            let dir = std::path::PathBuf::from(&app).join("Rime/dicts");
            let mut all: Vec<String> = cfg.dbs.clone();
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    if p.extension().map(|x| x.eq_ignore_ascii_case("db")).unwrap_or(false) {
                        let s = p.to_string_lossy().to_string();
                        if !all.iter().any(|d| norm(d) == norm(&s)) {
                            all.push(s);
                        }
                    }
                }
            }
            cfg.dbs = all;
        }
        save_cfg(&cfg);
        let cfg2 = load_cfg();
        c.dbs = pick_dbs(&cfg2);
        c.checked = vec![true; c.dbs.len()];
        unsafe {
            rebuild_list(c);
            refresh_result(c);
        }
    }

    /// 从所有勾选的词典库里删除当前词条（对应 C++ DeleteWordFromCheckedDicts）。
    /// 先弹确认框（默认「否」），删完重查。
    fn delete_word_from_checked(c: &mut Ctx) {
        unsafe {
            sync_checks(c);
        }
        let word = c.word.trim().to_string();
        if word.is_empty() {
            return;
        }
        let mut targets: Vec<String> = Vec::new();
        for (i, db) in c.dbs.iter().enumerate() {
            if c.checked.get(i).copied().unwrap_or(false) {
                targets.push(db.clone());
            }
        }
        if targets.is_empty() {
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION, MB_OK};
                let t = wide_z("先勾选要删词条的词典。");
                let cap = wide_z("词典反查");
                MessageBoxW(
                    Some(HWND(c.hwnd as *mut _)),
                    windows::core::PCWSTR(t.as_ptr()),
                    windows::core::PCWSTR(cap.as_ptr()),
                    MB_OK | MB_ICONINFORMATION,
                );
            }
            return;
        }
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, IDYES};
            let ask = format!(
                "要从 {} 本词典中删除「{}」？\n\n这是直接改词典库文件，删掉后无法恢复。",
                targets.len(),
                word
            );
            let t = wide_z(&ask);
            let cap = wide_z("确认删除");
            let r = MessageBoxW(
                Some(HWND(c.hwnd as *mut _)),
                windows::core::PCWSTR(t.as_ptr()),
                windows::core::PCWSTR(cap.as_ptr()),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            );
            if r != IDYES {
                return;
            }
        }
        let mut total = 0usize;
        let mut failed = 0usize;
        for db in &targets {
            match delete_word_from_db(db, &word) {
                Ok(n) => total += n,
                Err(_) => failed += 1,
            }
        }
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION, MB_OK};
            let mut msg = format!("已删除 {total} 条。");
            if failed > 0 {
                msg.push_str(&format!("\n有 {failed} 本库打不开（可能被占用）。"));
            }
            let t = wide_z(&msg);
            let cap = wide_z("词典反查");
            MessageBoxW(
                Some(HWND(c.hwnd as *mut _)),
                windows::core::PCWSTR(t.as_ptr()),
                windows::core::PCWSTR(cap.as_ptr()),
                MB_OK | MB_ICONINFORMATION,
            );
        }
        unsafe {
            refresh_result(c);
        }
    }

    /// 导入词典（对应 C++ ImportDictionary）：多选文件，交同目录 dict_tool.exe import。
    fn do_import(c: &mut Ctx) {
        unsafe {
            use windows::Win32::UI::Controls::Dialogs::{
                GetOpenFileNameW, OPENFILENAMEW, OFN_ALLOWMULTISELECT, OFN_EXPLORER,
                OFN_FILEMUSTEXIST, OFN_PATHMUSTEXIST,
            };
            let mut files = vec![0u16; 64 * 1024];
            let filter: Vec<u16> = "词典文件 (*.db;*.txt;*.mdx.txt)\0*.db;*.txt;*.mdx.txt\0SQLite 词典 (*.db)\0*.db\0文本词库 (*.txt)\0*.txt\0所有文件 (*.*)\0*.*\0\0"
                .encode_utf16()
                .collect();
            let title = wide_z("批量导入词典（可多选 .db / .txt；.txt 自动转 SQLite）");
            let mut ofn = OPENFILENAMEW::default();
            ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
            ofn.hwndOwner = HWND(c.hwnd as *mut _);
            ofn.lpstrFilter = windows::core::PCWSTR(filter.as_ptr());
            ofn.lpstrFile = windows::core::PWSTR(files.as_mut_ptr());
            ofn.nMaxFile = files.len() as u32;
            ofn.lpstrTitle = windows::core::PCWSTR(title.as_ptr());
            ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_EXPLORER | OFN_ALLOWMULTISELECT;
            if !GetOpenFileNameW(&mut ofn).as_bool() {
                return;
            }
            // 解析多选：Explorer 风格下首段是目录，其后是文件名（双 \0 结尾）
            let mut picked: Vec<String> = Vec::new();
            {
                let end = files.iter().position(|&c| c == 0).unwrap_or(0);
                let first = String::from_utf16_lossy(&files[..end]);
                let mut rest: Vec<u16> = files[end + 1..].to_vec();
                if rest.first().copied().unwrap_or(0) == 0 {
                    // 单选
                    if !first.is_empty() {
                        picked.push(first);
                    }
                } else {
                    let mut base = first.clone();
                    if !base.ends_with('\\') && !base.ends_with('/') {
                        base.push('\\');
                    }
                    let mut idx = 0usize;
                    while idx < rest.len() {
                        let e = rest[idx..].iter().position(|&c| c == 0).unwrap_or(0);
                        if e == 0 {
                            break;
                        }
                        let name = String::from_utf16_lossy(&rest[idx..idx + e]);
                        if !name.is_empty() {
                            picked.push(format!("{base}{name}"));
                        }
                        idx += e + 1;
                    }
                    let _ = &mut rest;
                }
            }
            if picked.is_empty() {
                return;
            }
            // 找 dict_tool.exe（exe 同目录）
            let exe_dir = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                .unwrap_or_default();
            let tool = exe_dir.join("dict_tool.exe");
            if !tool.is_file() {
                use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
                let t = wide_z("找不到 dict_tool.exe，无法导入。");
                let cap = wide_z("词典反查");
                MessageBoxW(
                    Some(HWND(c.hwnd as *mut _)),
                    windows::core::PCWSTR(t.as_ptr()),
                    windows::core::PCWSTR(cap.as_ptr()),
                    MB_OK | MB_ICONERROR,
                );
                return;
            }
            let mut cmd = std::process::Command::new(&tool);
            cmd.arg("import");
            for f in &picked {
                cmd.arg(f);
            }
            let _ = cmd.status();
        }
        // 重新读配置（dict_tool 已把新库写进 dbs），重建列表
        let cfg = load_cfg();
        c.dbs = pick_dbs(&cfg);
        c.checked = vec![true; c.dbs.len()];
        unsafe {
            rebuild_list(c);
            refresh_result(c);
        }
    }

    /// 从单个词典库删词条（等价 C++ DeleteWordFromOneDb）：按 code/word/name/ci/key 列匹配。
    fn delete_word_from_db(path: &str, word: &str) -> Result<usize, String> {
        use rusqlite::{Connection, OpenFlags};
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| e.to_string())?;
        let mut tables: Vec<String> = Vec::new();
        if let Ok(mut st) = conn.prepare("SELECT name FROM sqlite_master WHERE type='table'") {
            if let Ok(rows) = st.query_map([], |r| r.get::<_, String>(0)) {
                for t in rows.flatten() {
                    if !t.starts_with("sqlite_") {
                        tables.push(t);
                    }
                }
            }
        }
        let key_cols = ["code", "word", "name", "ci", "key"];
        let mut removed = 0usize;
        for table in &tables {
            let cols: Vec<String> = conn
                .prepare(&format!("PRAGMA table_info(\"{}\")", table.replace('"', "\"\"")))
                .and_then(|mut c| {
                    c.query_map([], |r| r.get::<_, String>(1))
                        .map(|rows| rows.flatten().map(|s| s.to_lowercase()).collect())
                })
                .unwrap_or_default();
            let col = match key_cols.iter().find(|k| cols.iter().any(|c| c == *k)) {
                Some(c) => *c,
                None => continue,
            };
            let sql = format!(
                "DELETE FROM \"{}\" WHERE \"{}\" = ?1",
                table.replace('"', "\"\""),
                col
            );
            if let Ok(mut del) = conn.prepare(&sql) {
                if del.execute([word]).is_ok() {
                    removed += conn.changes() as usize;
                }
            }
        }
        Ok(removed)
    }

    // ------------------------------------------------------------ 入口

    fn wide_class(name: &str) -> Vec<u16> {
        wide_z(name)
    }

    fn register_radical_class(hinst: windows::Win32::Foundation::HINSTANCE) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::Win32::Graphics::Gdi::HBRUSH;
        use windows::Win32::UI::WindowsAndMessaging::{LoadCursorW, IDC_ARROW, RegisterClassExW, WNDCLASSEXW, WNDCLASS_STYLES, WINDOW_EX_STYLE};
        unsafe {
            let cls = wide_class(RADICAL_CLASS);
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: WNDCLASS_STYLES(0),
                lpfnWndProc: Some(radical_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: Default::default(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: HBRUSH(16 as *mut std::ffi::c_void),
                lpszMenuName: windows::core::PCWSTR::null(),
                lpszClassName: windows::core::PCWSTR(cls.as_ptr()),
                hIconSm: Default::default(),
            };
            RegisterClassExW(&wc) != 0
        }
    }

    unsafe extern "system" fn radical_proc(
        hwnd: windows::Win32::Foundation::HWND,
        msg: u32,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::Win32::Graphics::Gdi::InvalidateRect;
        let cp = CTX.load(Ordering::SeqCst) as *mut Ctx;
        if cp.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let c = &mut *cp;
        match msg {
            WM_PAINT => {
                paint_radical(hwnd.0 as isize);
                LRESULT(0)
            }
            WM_VSCROLL => {
                // fix93：按 Win32 标准码处理（此前把 SB_LINEDOWN=1 当成 -40/SB_LINEUP，往下点箭头反而不动）。
                //   SB_LINEUP=0 SB_LINEDOWN=1 SB_PAGEUP=2 SB_PAGEDOWN=3
                //   SB_THUMBPOSITION=4 SB_THUMBTRACK=5 SB_TOP=6 SB_BOTTOM=7
                let code = (wparam.0 & 0xFFFF) as u32;
                let page = (c.radical_viewport_bottom - c.radical_viewport_top).max(1);
                let cur = c.radical_scroll;
                let np = match code {
                    0 => cur - 40,
                    1 => cur + 40,
                    2 => cur - page,
                    3 => cur + page,
                    4 | 5 => {
                        let track = ((wparam.0 >> 16) & 0xFFFF) as i32;
                        if c.radical_max_scroll > 0 {
                            track * c.radical_max_scroll / 65535
                        } else {
                            0
                        }
                    }
                    6 => 0,
                    7 => c.radical_max_scroll,
                    _ => cur,
                };
                c.radical_scroll = np.clamp(0, c.radical_max_scroll.max(0));
                let _ = InvalidateRect(Some(hwnd), None, true);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) as i16) as i32;
                let step = -delta / 120 * 60;
                c.radical_scroll = (c.radical_scroll + step).clamp(0, c.radical_max_scroll.max(0));
                let _ = InvalidateRect(Some(hwnd), None, true);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    /// 打开反查窗口（阻塞到关闭）。
    pub fn run(word: &str) {
        use windows::Win32::Foundation::HINSTANCE;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::Win32::Graphics::Gdi::HBRUSH;

        unsafe {
            let cfg = load_cfg();
            let dbs = pick_dbs(&cfg);
            let checked = vec![true; dbs.len()];

            let hinst = HINSTANCE(GetModuleHandleW(None).unwrap_or_default().0);
            let class = wide_class("WeaselDictQueryWindow");
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: WNDCLASS_STYLES(0),
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: Default::default(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: HBRUSH(16 as *mut std::ffi::c_void),
                lpszMenuName: windows::core::PCWSTR::null(),
                lpszClassName: windows::core::PCWSTR(class.as_ptr()),
                hIconSm: Default::default(),
            };
            let _ = RegisterClassExW(&wc);
            register_radical_class(hinst);

            let title = wide_z("五笔98 - 词典反查");
            // fix91：窗口尺寸 / 分栏宽度读 dict_query.json（原版行为），没有则用默认
            let wnd_w = if cfg.window_w >= 700 { cfg.window_w } else { 1160 };
            let wnd_h = if cfg.window_h >= 500 { cfg.window_h } else { 820 };
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                windows::core::PCWSTR(class.as_ptr()),
                windows::core::PCWSTR(title.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                140, 140, wnd_w, wnd_h,
                None, None, Some(hinst), None,
            )
            .unwrap_or_default();
            if hwnd.0.is_null() {
                return;
            }

            let mk = |class: windows::core::PCWSTR,
                      text: windows::core::PCWSTR,
                      style: u32,
                      x: i32,
                      y: i32,
                      w: i32,
                      h: i32,
                      id: i32|
             -> isize {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class,
                    text,
                    WINDOW_STYLE(style),
                    x,
                    y,
                    w,
                    h,
                    Some(hwnd),
                    Some(HMENU(id as *mut std::ffi::c_void)),
                    Some(hinst),
                    None,
                )
                .unwrap_or_default()
                .0 as isize
            };

            let ws_child = WS_CHILD.0 | WS_VISIBLE.0;
            let ws_edit = ws_child | 0x0080;
            // 顶部
            let _lab_word = mk(windows::core::w!("STATIC"), windows::core::w!("词条："), ws_child, 14, 17, 60, 22, IDC_LAB_WORD);
            let _word_h = mk(windows::core::w!("EDIT"), windows::core::w!(""), ws_edit | 0x2000, 74, 14, 180, 26, IDC_WORD);
            let _lab_font = mk(windows::core::w!("STATIC"), windows::core::w!("字号："), ws_child, 268, 17, 60, 22, IDC_LAB_FONT);
            let _font_h = mk(windows::core::w!("EDIT"), windows::core::w!(""), ws_edit | 0x2000 | 0x0001, 328, 14, 54, 26, IDC_FONT);
            let _btn_search = mk(windows::core::w!("BUTTON"), windows::core::w!("查询"), ws_child | 0x0002, 412, 12, 84, 36, IDC_SEARCH);
            // 列表（ListView）
            let mut style_list = ws_child | LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS | 0x02000000; // WS_EX_CLIENTEDGE 由 CreateWindowEx 的 ex 传
            style_list &= !0x0000_0000;
            let list = CreateWindowExW(
                windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(0x00000200), // WS_EX_CLIENTEDGE
                windows::core::w!("SysListView32"),
                windows::core::w!(""),
                windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(style_list | 0x02000000),
                14, 54, 200, 600,
                Some(hwnd),
                Some(HMENU(IDC_LIST as *mut std::ffi::c_void)),
                Some(hinst),
                None,
            )
            .unwrap_or_default()
            .0 as isize;
            // ListView 扩展样式
            SendMessageW(
                HWND(list as *mut _),
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(0)),
                Some(LPARAM((LVS_EX_CHECKBOXES | LVS_EX_FULLROWSELECT | LVS_EX_GRIDLINES) as isize)),
            );
            // 插入列
            #[repr(C)]
            struct LvCol {
                mask: u32,
                fmt: i32,
                cx: i32,
                psz_text: *mut u16,
                cch_text: i32,
                i_sub_item: i32,
                i_image: i32,
                i_order: i32,
                cx_min: i32,
                cx_default: i32,
                cx_max: i32,
            }
            let mut col_title = wide_z("词典");
            let mut col = LvCol {
                mask: LVCF_TEXT | LVCF_WIDTH,
                fmt: 0,
                cx: 180,
                psz_text: col_title.as_mut_ptr(),
                cch_text: 0,
                i_sub_item: 0,
                i_image: 0,
                i_order: 0,
                cx_min: 0,
                cx_default: 0,
                cx_max: 0,
            };
            SendMessageW(
                HWND(list as *mut _),
                LVM_INSERTCOLUMNW,
                Some(WPARAM(0)),
                Some(LPARAM(&mut col as *mut _ as isize)),
            );

            // 结果区 RichEdit50W（Msftedit）
            let mut rich = 0isize;
            // 先加载 Msftedit.dll
            let _ = windows::Win32::System::LibraryLoader::LoadLibraryW(windows::core::w!("Msftedit.dll"));
            // fix93：WS_VSCROLL 是 0x00200000（此前写成 0x0010=WS_VISIBLE，结果区没有滚动条）
            let ws_res = ws_child | 0x0004 /*ES_MULTILINE*/ | 0x0800 /*ES_READONLY*/ | 0x0020_0000 /*WS_VSCROLL*/ | 0x0040 /*ES_AUTOVSCROLL*/;
            if let Ok(r) = CreateWindowExW(
                windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(0x00000200),
                windows::core::w!("RICHEDIT50W"),
                windows::core::w!(""),
                windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ws_res),
                220, 54, 500, 600,
                Some(hwnd),
                Some(HMENU(IDC_RESULT as *mut std::ffi::c_void)),
                Some(hinst),
                None,
            ) {
                rich = r.0 as isize;
            }
            if rich == 0 {
                let r = CreateWindowExW(
                    windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(0x00000200),
                    windows::core::w!("EDIT"),
                    windows::core::w!(""),
                    windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ws_res),
                    220, 54, 500, 600,
                    Some(hwnd),
                    Some(HMENU(IDC_RESULT as *mut std::ffi::c_void)),
                    Some(hinst),
                    None,
                )
                .unwrap_or_default();
                rich = r.0 as isize;
            }
            if rich != 0 {
                // fix93：Msftedit 的 RichEdit50W 在创建时会丢掉 WS_VSCROLL（实测创建后样式=0x50000844），
                // 这里补回样式位并 SWP_FRAMECHANGED 刷新非客户区，滚动条才会出现。
                let hr = HWND(rich as *mut std::ffi::c_void);
                let cur = windows::Win32::UI::WindowsAndMessaging::GetWindowLongW(
                    hr,
                    windows::Win32::UI::WindowsAndMessaging::GWL_STYLE,
                ) as u32;
                // 实测 created style=0x50000844（ws_res=0x50200844）：Msftedit 的 RichEdit50W
                // 创建时确实吃掉了 WS_VSCROLL 位，所以必须创建后再补一次。
                if cur & 0x0020_0000 == 0 {
                    windows::Win32::UI::WindowsAndMessaging::SetWindowLongW(
                        hr,
                        windows::Win32::UI::WindowsAndMessaging::GWL_STYLE,
                        (cur | 0x0020_0000) as i32,
                    );
                    let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                        hr,
                        None,
                        0,
                        0,
                        0,
                        0,
                        windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
                            | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE
                            | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
                            | windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE
                            | windows::Win32::UI::WindowsAndMessaging::SWP_FRAMECHANGED,
                    );
                }
            }

            // 字根面板（自定义类）
            let radical = CreateWindowExW(
                windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(0x00000200),
                windows::core::PCWSTR(wide_z(RADICAL_CLASS).as_ptr()),
                windows::core::w!(""),
                // fix93：真正的 WS_VSCROLL=0x00200000、WS_TABSTOP=0x00010000（此前误写 0x0020/0x0002，滚动条不出现）
                windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ws_child | 0x0020_0000 /*WS_VSCROLL*/ | 0x0001_0000 /*WS_TABSTOP*/),
                0, 0, 300, 600,
                Some(hwnd),
                Some(HMENU(IDC_RADICAL as *mut std::ffi::c_void)),
                Some(hinst),
                None,
            )
            .unwrap_or_default()
            .0 as isize;

            // 底部按钮 + 排序行
            let mut mk_btn = |text: &str, id: i32, w: i32, h: i32| -> isize {
                let wt = wide_z(text);
                mk(windows::core::w!("BUTTON"), windows::core::PCWSTR(wt.as_ptr()), ws_child, 0, 0, w, h, id)
            };
            let _btn_all = mk_btn("全选", IDC_ALL, 78, 36);
            let _btn_none = mk_btn("全不选", IDC_NONE, 92, 36);
            let _btn_delword = mk_btn("删除词条", IDC_DELWORD, 104, 36);
            let _btn_deldb = mk_btn("移除词典", IDC_DELDB, 104, 36);
            let _btn_side = mk_btn("隐藏侧栏", IDC_SIDE, 110, 36);
            let _btn_min = mk_btn("最小化", IDC_MIN, 90, 36);
            let _btn_close = mk_btn("关闭", IDC_CLOSE, 110, 36);
            let _btn_up = mk_btn("上移一位", IDC_UP, 96, 30);
            let _btn_top = mk_btn("移到最上面", IDC_TOP, 112, 30);
            let _btn_down = mk_btn("下移一位", IDC_DOWN, 96, 30);
            let _btn_rest = mk_btn("恢复全部词典", IDC_RESTORE, 132, 30);
            let _btn_imp = mk_btn("导入词典", IDC_IMPORT, 100, 30);

            let hfont_body = make_font(13, false);
            let hfont_title = make_font(13, true);
            let hfont_radical = make_radical_font(13);
            // 给所有控件设置字体
            for ch in [
                list, rich, radical,
            ] {
                if ch != 0 && hfont_body != 0 {
                    SendMessageW(HWND(ch as *mut _), WM_SETFONT, Some(WPARAM(hfont_body as usize)), Some(LPARAM(1)));
                }
            }
            // 按钮字体：遍历子窗口
            let mut child = GetWindow(hwnd, GW_CHILD);
            while let Ok(ch) = child {
                if ch.0.is_null() {
                    break;
                }
                SendMessageW(ch, WM_SETFONT, Some(WPARAM(hfont_body as usize)), Some(LPARAM(1)));
                child = GetWindow(ch, GW_HWNDNEXT);
            }

            let cp = Box::leak(Box::new(Ctx {
                dbs: dbs.clone(),
                checked,
                word: word.to_string(),
                font_pt: cfg.font_size,
                hwnd: hwnd.0 as isize,
                list_hwnd: list,
                result_hwnd: rich,
                radical_hwnd: radical,
                btn_hwnd: [0; 16],
                font_hwnd: _font_h,
                hfont_body,
                hfont_title,
                hfont_radical,
                layout: Layout {
                    list_w: if cfg.split_w >= 150 { cfg.split_w } else { 220 },
                    radical_w: if cfg.radical_w >= 300 { cfg.radical_w } else { 380 },
                    hide_side: false,
                    drag: 0,
                },
                radical_scroll: 0,
                radical_max_scroll: 0,
                radical_content_h: 0,
                radical_viewport_top: 0,
                radical_viewport_bottom: 0,
                plan: Default::default(),
                last_result: String::new(),
            })) as *mut Ctx;
            CTX.store(cp as isize, Ordering::SeqCst);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cp as isize);

            rebuild_list(&mut *cp);
            let qw = wide_z(word);
            let _ = SetDlgItemTextW(hwnd, IDC_WORD, windows::core::PCWSTR(qw.as_ptr()));
            let fw = wide_z(&cfg.font_size.to_string());
            let _ = SetDlgItemTextW(hwnd, IDC_FONT, windows::core::PCWSTR(fw.as_ptr()));

            layout_widgets(&mut *cp);
            // fix90：先设默认字体（WM_SETFONT 会重置字符格式），再 refresh_result
            // 里的 apply_radical_runs 才能把字根段切成 98WB-2。
            apply_result_font(&*cp);
            refresh_result(&mut *cp);

            ShowWindow(hwnd, SW_SHOW);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            CTX.store(0, Ordering::SeqCst);
            let _ = Box::from_raw(cp);
        }
    }
}

fn main() {
    // fix93：windows_subsystem=windows 没有控制台，panic 信息落盘到 %TEMP%\dq_panic.txt 便于事后定位
    std::panic::set_hook(Box::new(|info| {
        let _ = std::fs::write(
            std::env::temp_dir().join("dq_panic.txt"),
            format!("{info}\n"),
        );
    }));
    if std::env::args().skip(1).any(|a| a == "--selftest") {
        std::process::exit(selftest());
    }
    let Some(opts) = parse_args() else {
        print_usage();
        std::process::exit(1);
    };
    // fix87：GUI 窗口模式（Ctrl+/ 路径）。无参数时也进窗口（双击打开反查）。
    #[cfg(windows)]
    if opts.gui || opts.word.is_empty() {
        gui::run(&opts.word);
        return;
    }
    let cfg = load_cfg();
    let results = run(&opts, &cfg);
    if opts.json {
        print!("{}", render_json(&opts, &results));
    } else {
        print!("{}", render_text(&opts, &results));
    }
    // 没有任何命中时退出码 1（便于脚本判断）
    let any = results.iter().any(|r| !r.lines.is_empty());
    std::process::exit(if any { 0 } else { 1 });
}
