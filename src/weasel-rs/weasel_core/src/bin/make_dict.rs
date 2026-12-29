//! 五笔98 · 码表处理工具（纯 Rust，2026-12-28 fix83）
//!
//! 替代 C++（PyInstaller）`WeaselMakeDict.exe` 与 `WeaselDictExport.exe` 的核心能力：
//!
//! 1. **无码加词 / 生成副词库**（原 WeaselMakeDict）：
//!    给一批「只有词、没有编码」的文本，按 98 五笔构词规则算出编码，
//!    生成一个副词库 `.dict.yaml`（1字全码 / 2字各取前两码 / 3字 a1b1c2 /
//!    4字以上 a1b1c1末字首码），供小狼毫挂在主词库旁边用；
//!    主词库已有的词自动跳过；缺字/重复/过长分别统计。
//!
//! 2. **合并导出现用词库**（原 WeaselDictExport）：
//!    沿 schema 的 `dictionary:` + `import_tables:` 递归读取在用的码表链，
//!    合并成一个 `merged_dict` yaml；应用 `candidate_overrides.db` 的
//!    删除 / 新增记录（与 `WeaselDictManager` 的 export 互补）。
//!
//! 用法：
//!   make_dict --action make   --input 词表.txt --schema wubi98_ci --output out.dict.yaml
//!   make_dict --action merge  --schema wubi98_ci --output wubi98_all.dict.yaml
//!   make_dict --selftest
//!
//! fix89（2026-12-28）：加 Win32 GUI 窗口。双击（无参数）或 `--gui` 打开码表处理窗口；
//! 程序改为 windows 子系统，双击不再出现黑窗；CLI 与 --selftest 路径完全保留。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use weasel_core::dict::parse_entry_line;
use weasel_core::dict_doc::load_cached;
use weasel_core::schema_chain::resolve_dict_chain;
use weasel_core::wubi;

const EXIT_OK: i32 = 0;
const EXIT_FAIL: i32 = 1;
const EXIT_USAGE: i32 = 2;

#[derive(Default, Debug)]
struct Args {
    action: String,
    input: String,
    output: String,
    schema: String,
    chars: String,
    user_dir: String,
    shared_dir: String,
    name: String,
    merge_override: bool,
    help: bool,
    selftest: bool,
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
            "--input" => a.input = next(),
            "--output" => a.output = next(),
            "--schema" => a.schema = next(),
            "--chars" => a.chars = next(),
            "--user-dir" => a.user_dir = next(),
            "--shared-dir" => a.shared_dir = next(),
            "--name" => a.name = next(),
            "--merge-override" => a.merge_override = true,
            "--selftest" => a.selftest = true,
            other => {
                if let Some(v) = other.strip_prefix("--input=") { a.input = v.to_string(); }
                else if let Some(v) = other.strip_prefix("--output=") { a.output = v.to_string(); }
                else if let Some(v) = other.strip_prefix("--schema=") { a.schema = v.to_string(); }
                else if let Some(v) = other.strip_prefix("--chars=") { a.chars = v.to_string(); }
                else if let Some(v) = other.strip_prefix("--action=") { a.action = v.to_string(); }
                else if let Some(v) = other.strip_prefix("--user-dir=") { a.user_dir = v.to_string(); }
            }
        }
        i += 1;
    }
    a
}

fn usage() {
    println!(
        "五笔98 · 码表处理工具（Rust 版）\n\
         \n\
         usage: make_dict <action> [options]\n\
         \n\
         actions:\n\
           make   无码加词 → 按 98 五笔算码生成副词库 .dict.yaml\n\
           merge  合并导出现用词库（schema 链 + override 删除/新增）\n\
         \n\
         options:\n\
           --input FILE     词表（每行一个词，或「词<TAB>码」）\n\
           --output FILE    输出 .dict.yaml\n\
           --schema NAME    方案（默认 wubi98_ci）\n\
           --chars FILE     单字表（字<TAB>全码，默认 <用户目录>/98单字.txt）\n\
           --name NAME      输出词典名（默认取输出文件名）\n\
           --user-dir DIR   用户目录（默认 %APPDATA%\\Rime）\n\
           --shared-dir DIR 安装数据目录\n\
           --merge-override 合并导出时应用 candidate_overrides.db\n\
           --selftest       只写临时目录自测\n\
           -h/--help        显示本帮助"
    );
}

fn default_user_dir() -> PathBuf {
    let appdata = std::env::var("APPDATA").unwrap_or_default();
    if appdata.is_empty() {
        PathBuf::from("Rime")
    } else {
        PathBuf::from(appdata).join("Rime")
    }
}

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

/// 词表切分：按换行/逗号/顿号/分号/竖线切（与原工具同口径）。
fn split_words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // 「词<TAB>码」形式：保留词，码忽略（auto 时不用）
        let line = line.split('\t').next().unwrap_or(line);
        for w in line.split(|c: char| matches!(c, ',' | '，' | '、' | ';' | '；' | '|')) {
            let w = w.trim();
            if !w.is_empty() {
                out.push(w.to_string());
            }
        }
    }
    out
}

/// 读主词库链里已有的词集合（用于去重）。
fn known_texts(chain: &[PathBuf]) -> HashSet<String> {
    let mut set = HashSet::new();
    for p in chain {
        let Ok(doc) = load_cached(&p.to_string_lossy()) else { continue };
        for i in 0..doc.line_count() {
            if !doc.is_entry_line(i) {
                continue;
            }
            if let Some(e) = parse_entry_line(doc.line(i), &doc.cols) {
                set.insert(e.text);
            }
        }
    }
    set
}

/// 读 schema 链（复用 weasel_core::schema_chain）。
fn chain_of(args: &Args, user_dir: &Path, shared_dir: &Path) -> Vec<PathBuf> {
    let schema = if args.schema.is_empty() { "wubi98_ci" } else { args.schema.as_str() };
    resolve_dict_chain(schema, user_dir, shared_dir).unwrap_or_default()
}

/// 生成副词库：无码加词 → 算码 → 写 .dict.yaml。
fn do_make(args: &Args, user_dir: &Path, shared_dir: &Path) -> i32 {
    if args.input.is_empty() || args.output.is_empty() {
        eprintln!("RESULT_FAIL 缺少 --input 或 --output");
        return EXIT_FAIL;
    }
    // 单字表：--chars 或 <user_dir>/98单字.txt
    let chars_path = if args.chars.is_empty() {
        user_dir.join("98单字.txt")
    } else {
        PathBuf::from(&args.chars)
    };
    if wubi::table_size() == 0 {
        let n = wubi::load_table(&chars_path.to_string_lossy());
        if n == 0 {
            eprintln!("RESULT_FAIL 载入单字表失败：{}", chars_path.display());
            return EXIT_FAIL;
        }
    }

    let raw = match fs::read_to_string(&args.input) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("RESULT_FAIL 读取词表失败：{e}");
            return EXIT_FAIL;
        }
    };
    let words = split_words(&raw);
    let chain = chain_of(args, user_dir, shared_dir);
    let known = known_texts(&chain);

    let mut entries: Vec<(String, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut stat_new = 0usize;
    let mut stat_exist = 0usize;
    let mut stat_nocode: Vec<String> = Vec::new();
    let mut stat_dup = 0usize;
    let mut stat_too_long = 0usize;

    for w in &words {
        if w.chars().count() > 20 {
            stat_too_long += 1;
            continue;
        }
        if !seen.insert(w.clone()) {
            stat_dup += 1;
            continue;
        }
        if known.contains(w) {
            stat_exist += 1;
            continue;
        }
        let code = wubi::make_code(w);
        if code.is_empty() {
            stat_nocode.push(w.clone());
            continue;
        }
        entries.push((code, w.clone()));
        stat_new += 1;
    }

    let dict_name = if !args.name.is_empty() {
        args.name.clone()
    } else {
        Path::new(&args.output)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("made_dict")
            .to_string()
    };
    let mut out = String::new();
    out.push_str(&format!("# Rime dictionary: {dict_name}\n"));
    out.push_str("# encoding: utf-8\n");
    out.push_str("# 由「码表处理工具」生成\n");
    out.push_str(&format!("name: {dict_name}\n"));
    out.push_str("version: \"1.0\"\n");
    out.push_str("sort: by_weight\n");
    out.push_str("use_preset_vocabulary: false\n");
    out.push_str("columns:\n  - code\n  - text\n  - weight\n");
    out.push_str("...\n\n");
    out.push_str("\n"); // 留空行分隔头与正文（Rime 可接受，无 ... 时按行解析）
    // 正文：code<TEXT>text<TAB>weight
    out.clear(); // 重写完整内容（上面拼接用于构造）
    let mut final_out = String::new();
    final_out.push_str(&format!("# Rime dictionary: {dict_name}\n"));
    final_out.push_str("# encoding: utf-8\n");
    final_out.push_str("# 由「码表处理工具」生成\n");
    final_out.push_str(&format!("name: {dict_name}\n"));
    final_out.push_str("version: \"1.0\"\n");
    final_out.push_str("sort: by_weight\n");
    final_out.push_str("use_preset_vocabulary: false\n");
    final_out.push_str("columns:\n  - code\n  - text\n  - weight\n");
    final_out.push_str("...\n\n");
    for (code, text) in &entries {
        final_out.push_str(&format!("{code}\t{text}\t0\n"));
    }
    if let Err(e) = fs::write(&args.output, final_out) {
        eprintln!("RESULT_FAIL 写副词库失败：{e}");
        return EXIT_FAIL;
    }
    println!(
        "RESULT_OK 生成 {} 条 → {}\n={} 新增 / {} 已存在 / {} 缺字 / {} 重复 / {} 过长",
        stat_new,
        args.output,
        stat_new,
        stat_exist,
        stat_nocode.len(),
        stat_dup,
        stat_too_long
    );
    if !stat_nocode.is_empty() {
        println!("WARN 缺字无法编码：{}", stat_nocode.join("、"));
    }
    EXIT_OK
}

/// 合并导出：沿 schema 链读所有码表 → 合并成 merged_dict，应用 override 删除/新增。
fn do_merge(args: &Args, user_dir: &Path, shared_dir: &Path) -> i32 {
    let chain = chain_of(args, user_dir, shared_dir);
    if chain.is_empty() {
        eprintln!("RESULT_FAIL 没有找到任何在用的词库（*.dict.yaml）。");
        return EXIT_FAIL;
    }
    let deleted: HashSet<String> = HashSet::new();
    let mut deleted = deleted;
    let mut adds: Vec<(String, String)> = Vec::new();
    if args.merge_override {
        let db = user_dir.join("candidate_overrides.db");
        if weasel_core::override_db::open(&db.to_string_lossy()) {
            for r in weasel_core::override_db::all_records() {
                match r.action {
                    weasel_core::override_db::Action::Delete => {
                        deleted.insert(r.text);
                    }
                    weasel_core::override_db::Action::Add => {
                        adds.push((r.code, r.text));
                    }
                    _ => {}
                }
            }
            weasel_core::override_db::close();
        }
    }

    let mut out = String::new();
    let base = args
        .output
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("wubi98_all.dict.yaml");
    let name = args.name.clone();
    let name = if name.is_empty() {
        Path::new(base).file_stem().and_then(|s| s.to_str()).unwrap_or("merged_dict").to_string()
    } else {
        name
    };
    out.push_str(&format!("# Rime dictionary: {name}\n"));
    out.push_str("# encoding: utf-8\n");
    out.push_str(&format!("# 由「码表处理工具」合并导出：包含 {} 个文件\n", chain.len()));
    if args.merge_override {
        out.push_str(&format!("# 已应用删除 {} 条 / 新增词 {} 条\n", deleted.len(), adds.len()));
    }
    out.push_str(&format!("name: {name}\n"));
    out.push_str("version: \"1.0\"\n");
    out.push_str("sort: by_weight\n");
    out.push_str("columns:\n  - text\n  - code\n  - weight\n");
    out.push_str("...\n\n");

    let mut n = 0usize;
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for f in &chain {
        let Ok(doc) = load_cached(&f.to_string_lossy()) else { continue };
        for i in 0..doc.line_count() {
            if !doc.is_entry_line(i) {
                continue;
            }
            let Some(e) = parse_entry_line(doc.line(i), &doc.cols) else { continue };
            if deleted.contains(&e.text) {
                continue;
            }
            if seen.insert((e.text.clone(), e.code.clone())) {
                out.push_str(&format!("{}\t{}\t{}\n", e.text, e.code, e.weight));
                n += 1;
            }
        }
    }
    for (code, text) in &adds {
        if seen.insert((text.clone(), code.clone())) {
            out.push_str(&format!("{text}\t{code}\t0\n"));
            n += 1;
        }
    }

    if args.output.is_empty() {
        print!("{out}");
    } else if let Err(e) = fs::write(&args.output, out) {
        eprintln!("RESULT_FAIL 写出失败：{e}");
        return EXIT_FAIL;
    }
    println!(
        "OK dicts={} 已导出 {} 条（合并 {} 个文件{}）",
        chain.len(),
        n,
        chain.len(),
        if args.merge_override {
            format!("，去掉删除 {} 条，补新增 {} 条", deleted.len(), adds.len())
        } else {
            String::new()
        }
    );
    EXIT_OK
}

/// 自测：临时目录里做「无码加词 → 副词库」与「合并导出」。
/// fix92：冷函数（仅 --selftest 走到），用 1.101 稳定的 `#[optimize(size)]` 省体积。
#[optimize(size)]
fn selftest() -> i32 {
    let dir = std::env::temp_dir().join(format!("wubi_make_dict_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::create_dir_all(dir.join("schema/wubi98_ci"));
    let _ = fs::create_dir_all(dir.join("dict/wubi98_ci"));
    // 单字表（字<TAB>全码，UTF-16LE 不需要：wubi::load_table 自动识别）
    let chars: Vec<(char, &str)> = vec![
        ('五', "gghg"), ('笔', "ttfn"), ('大', "dddd"), ('猫', "qqtl"),
        ('中', "khlg"), ('国', "lgyi"), ('测', "imgj"), ('试', "yaww"),
    ];
    // 单字表：UTF-16LE（与真实 98单字.txt 同格式；wubi::load_table 只认 UTF-16LE）
    let mut chars_text = String::new();
    for (c, code) in &chars {
        chars_text.push_str(&format!("{c}\t{code}\r\n"));
    }
    let mut utf16: Vec<u8> = Vec::new();
    for u in chars_text.encode_utf16() {
        utf16.extend_from_slice(&u.to_le_bytes());
    }
    let _ = fs::write(dir.join("98单字.txt"), &utf16);
    // 主词库（已有「五」「中国」）
    let _ = fs::write(
        dir.join("schema/wubi98_ci/wubi98_ci.schema.yaml"),
        "schema:\n  schema_id: wubi98_ci\nspeller:\n  dictionary: wubi98_ci\n...\n",
    );
    let _ = fs::write(
        dir.join("dict/wubi98_ci/wubi98_ci.dict.yaml"),
        "name: wubi98_ci\nversion: \"1\"\nsort: by_weight\ncolumns:\n  - text\n  - code\n  - weight\n...\n\n五\tgghg\t100\n中国\tkhlg\t50\n",
    );
    // 词表：有词有码 + 有词无码（算法可算）
    let _ = fs::write(dir.join("words.txt"), "五\n中国\n五笔\n测试\n");

    let user = dir.to_string_lossy().to_string();
    let a = Args {
        action: "make".into(),
        input: dir.join("words.txt").to_string_lossy().to_string(),
        output: dir.join("made.dict.yaml").to_string_lossy().to_string(),
        schema: "wubi98_ci".into(),
        user_dir: user.clone(),
        ..Default::default()
    };
    let rc1 = do_make(&a, &dir, &dir);
    let made = fs::read_to_string(dir.join("made.dict.yaml")).unwrap_or_default();
    println!("SELFTEST make rc={rc1} body_has_五笔={} image_lines={}", made.contains("五笔"), made.lines().count());

    let b = Args {
        action: "merge".into(),
        schema: "wubi98_ci".into(),
        output: dir.join("all.dict.yaml").to_string_lossy().to_string(),
        user_dir: user.clone(),
        ..Default::default()
    };
    let rc2 = do_merge(&b, &dir, &dir);
    let merged = fs::read_to_string(dir.join("all.dict.yaml")).unwrap_or_default();
    println!("SELFTEST merge rc={rc2} has_五={}", merged.contains("五\tgghg"));

    let _ = fs::remove_dir_all(&dir);
    if rc1 == 0 && rc2 == 0 && made.contains("五笔") && merged.contains("五\tgghg") {
        EXIT_OK
    } else {
        EXIT_FAIL
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = parse_args(&argv);
    if args.help {
        usage();
        std::process::exit(EXIT_OK);
    }
    if args.selftest {
        std::process::exit(selftest());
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
    // fix89：无参数双击 → 打开码表处理窗口（GUI 子系统 exe 不能只打印 usage）
    #[cfg(windows)]
    if args.action.is_empty() {
        std::process::exit(gui::run(&user_dir, &shared_dir, &args.schema));
    }
    if args.action.is_empty() {
        usage();
        std::process::exit(EXIT_USAGE);
    }
    let rc = match args.action.as_str() {
        "make" => do_make(&args, &user_dir, &shared_dir),
        "merge" => do_merge(&args, &user_dir, &shared_dir),
        other => {
            eprintln!("未知 action: {other}");
            EXIT_USAGE
        }
    };
    std::process::exit(rc);
}

// ------------------------------------------------------------------ GUI（fix89）
//
// 码表处理窗口：Win32 原生控件。顶部「动作」下拉（make / merge），
// 参数输入（输入文件 / 输出文件 / 方案 / 单字表），中间日志区，底部执行/关闭。
// 落盘仍走 do_make / do_merge 的同一套逻辑。
#[cfg(windows)]
mod gui {
    use super::*;
    use std::sync::atomic::{AtomicIsize, Ordering};

    const IDC_ACTION: i32 = 3001;
    const IDC_INPUT: i32 = 3002;
    const IDC_OUTPUT: i32 = 3003;
    const IDC_SCHEMA: i32 = 3004;
    const IDC_CHARS: i32 = 3005;
    const IDC_RUN: i32 = 3006;
    const IDC_LOG: i32 = 3007;
    const IDC_CLOSE: i32 = 3008;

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
        let _ = SendMessageW(h, EM_REPLACESEL, Some(WPARAM(0)), Some(LPARAM(w.as_ptr() as isize)));
    }

    fn run_action(c: &Ctx) -> String {
        unsafe {
            let action = get_text(c.hwnd, IDC_ACTION);
            let action = action.trim().to_string();
            let input = get_text(c.hwnd, IDC_INPUT);
            let output = get_text(c.hwnd, IDC_OUTPUT);
            let schema = get_text(c.hwnd, IDC_SCHEMA);
            let schema = if schema.trim().is_empty() { c.schema.clone() } else { schema };
            let chars = get_text(c.hwnd, IDC_CHARS);
            let a = Args {
                action: action.clone(),
                input,
                output,
                schema,
                chars,
                user_dir: c.user_dir.to_string_lossy().to_string(),
                shared_dir: c.shared_dir.to_string_lossy().to_string(),
                ..Default::default()
            };
            let rc = match action.as_str() {
                "make" => do_make(&a, &c.user_dir, &c.shared_dir),
                "merge" => do_merge(&a, &c.user_dir, &c.shared_dir),
                other => {
                    let _ = other;
                    -1
                }
            };
            format!("{action} 完成，rc={rc}")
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

    pub fn run(user_dir: &Path, shared_dir: &Path, schema: &str) -> i32 {
        use windows::Win32::Foundation::HINSTANCE;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::*;

        unsafe {
            let hinst = HINSTANCE(GetModuleHandleW(None).unwrap_or_default().0);
            let class = wide_z("WeaselMakeDictWindow");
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
            let title = wide_z("五笔98 - 码表处理");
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
            for (i, s) in ["make", "merge"].iter().enumerate() {
                let w = wide_z(s);
                use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, CB_ADDSTRING, CB_SETCURSEL};
                use windows::Win32::Foundation::HWND;
                let h = HWND(_action as *mut _);
                SendMessageW(h, CB_ADDSTRING, None, Some(windows::Win32::Foundation::LPARAM(w.as_ptr() as isize)));
                if i == 0 {
                    SendMessageW(h, CB_SETCURSEL, Some(windows::Win32::Foundation::WPARAM(0)), None);
                }
            }
            let _il = mk(windows::core::w!("STATIC"), windows::core::w!("输入文件（make 词表.txt）"), ws_child, 14, 74, 260, 20, 0);
            let _input = mk(windows::core::w!("EDIT"), windows::core::w!(""), ws_edit | 0x2000, 14, 96, 460, 26, IDC_INPUT);
            let _ol = mk(windows::core::w!("STATIC"), windows::core::w!("输出文件（.dict.yaml）"), ws_child, 14, 130, 260, 20, 0);
            let _output = mk(windows::core::w!("EDIT"), windows::core::w!(""), ws_edit | 0x2000, 14, 152, 460, 26, IDC_OUTPUT);
            let _sl = mk(windows::core::w!("STATIC"), windows::core::w!("方案"), ws_child, 490, 74, 50, 20, 0);
            let _schema = mk(windows::core::w!("EDIT"), windows::core::w!(""), ws_edit | 0x2000, 490, 96, 190, 26, IDC_SCHEMA);
            let _cl = mk(windows::core::w!("STATIC"), windows::core::w!("单字表（可选）"), ws_child, 490, 130, 120, 20, 0);
            let _chars = mk(windows::core::w!("EDIT"), windows::core::w!(""), ws_edit | 0x2000, 490, 152, 190, 26, IDC_CHARS);
            let _run = mk(windows::core::w!("BUTTON"), windows::core::w!("执行"), ws_child | 0x0002, 14, 192, 90, 32, IDC_RUN);
            let _close = mk(windows::core::w!("BUTTON"), windows::core::w!("关闭"), ws_child, 120, 192, 90, 32, IDC_CLOSE);
            let _log = mk(windows::core::w!("EDIT"), windows::core::w!(""),
                          ws_child | 0x0004 | 0x0010 | 0x0800 | 0x200000,
                          14, 236, 690, 320, IDC_LOG);

            let cp = Box::leak(Box::new(Ctx {
                user_dir: user_dir.to_path_buf(),
                shared_dir: shared_dir.to_path_buf(),
                schema: schema.to_string(),
                hwnd: hwnd.0 as isize,
            })) as *mut Ctx;
            CTX.store(cp as isize, Ordering::SeqCst);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cp as isize);
            if !schema.is_empty() {
                let w = wide_z(schema);
                use windows::Win32::UI::WindowsAndMessaging::SetDlgItemTextW;
                let _ = SetDlgItemTextW(hwnd, IDC_SCHEMA, windows::core::PCWSTR(w.as_ptr()));
            }
            set_text(hwnd.0 as isize, IDC_LOG,
                     "五笔98 · 码表处理\r\nmake = 无码加词生成副词库；merge = 合并导出现用词库\r\n");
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
