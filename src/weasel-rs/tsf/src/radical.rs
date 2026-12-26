//! 字根查询数据层：读 `wb_spelling.dict.yaml`，按字查「字根 / 五笔码 / 读音」。
//!
//! ## 数据格式（实测）
//!
//! ```text
//! 你	[※󰄥※󰄾※󰃅※󰁶※,※wqiy※,※nǐ※,※GB2312※]
//! ⺂	[※󰃦※󰃦※󰃒※󰃒※,※nnll※,※GBK※]
//! ```
//!
//! * 第一列是**单字**（不是字根）—— 这一点容易误解
//! * 第二列是 `※...※` 用逗号分隔的若干段：
//!   `字根`、`五笔码`、`读音或 GB 标记`、可选 `GB2312/GBK`
//! * 第三段可能是拼音（`nǐ`）也可能是编码标记（`GBK`），要按内容判断
//!
//! ## 为什么自己解析而不是查 Rime
//!
//! 这是 `Ctrl+Shift+J` 拆字窗的数据源。走 Rime 需要发起一次组字+反查，
//! 会干扰正在输入的上下文；而这批数据是**静态的**（部署后不变），
//! 直接读文件既能离线用，也不碰输入法状态。

use std::collections::HashMap;
use std::sync::OnceLock;

/// 一个字的拆解信息。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RadicalInfo {
    /// 字根（PUA 字符，需 98WB-2 字体渲染）。
    pub glyphs: String,
    /// 五笔编码，如 `wqiy`。
    pub code: String,
    /// 读音，如 `nǐ`；没有拼音时为空（原数据里是 `GBK` 之类的标记）。
    pub pinyin: String,
}

fn is_pua(c: char) -> bool {
    let v = c as u32;
    (0xE000..=0xF8FF).contains(&v) || (0xF0000..=0xFFFFD).contains(&v)
}

fn dict_path() -> Option<std::path::PathBuf> {
    let base = std::env::var("APPDATA").ok()?;
    let p = std::path::PathBuf::from(base)
        .join("Rime")
        .join("dict")
        .join("wb_spelling")
        .join("wb_spelling.dict.yaml");
    if p.exists() {
        Some(p)
    } else {
        None
    }
}

/// 解析单行。格式不对就返回 `None`。
fn parse_line(line: &str) -> Option<(char, RadicalInfo)> {
    // 第一列必须是单个字，紧跟一个制表符。
    let mut chars = line.chars();
    let ch = chars.next()?;
    if chars.next()? != '\t' {
        return None;
    }
    let rest = chars.as_str();
    // 第二列形如 `[※..※,※..※,...]`
    if !rest.starts_with('[') || !rest.contains('※') {
        return None;
    }
    // **字段分隔符是 `※,※`**（2026-11-25 实测）：
    // `※` 是每个字根的包裹符，`,` 是字段分隔符，两者连在一起才分字段。
    // 按单个 `※` 切会把每个字根都切成一"段"，`parts[1]` 就成了第二个字根
    // 而不是五笔码 —— 之前就是这里错，导致 `code` 取到 PUA 字符。
    let inner = rest.trim_start_matches('[').trim_end_matches(']');
    let fields: Vec<&str> = inner.split("※,※").collect();
    let strip = |s: &str| -> String {
        s.trim_matches('※').trim().to_string()
    };

    // 字根字段内部仍有 `※` 分隔多个字根，去掉即连成一串
    let glyphs: String = fields
        .first()
        .map(|f| f.chars().filter(|c| *c != '※').collect())
        .unwrap_or_default();
    let code = fields.get(1).map(|f| strip(f)).unwrap_or_default();
    let third_raw = fields.get(2).map(|f| strip(f)).unwrap_or_default();
    let third = third_raw.as_str();
    // 第三段可能是拼音（`nǐ`）也可能是编码标记（`GBK`/`GB2312`），按内容判断
    let looks_like_gb = third.starts_with("GB");
    let pinyin = if looks_like_gb {
        String::new()
    } else {
        third.to_string()
    };

    // 字根段必须真的含 PUA（否则这行可能是别的表混进来）
    if !glyphs.chars().any(is_pua) {
        return None;
    }
    Some((
        ch,
        RadicalInfo {
            glyphs,
            code,
            pinyin,
        },
    ))
}

fn load() -> &'static HashMap<char, RadicalInfo> {
    static MAP: OnceLock<HashMap<char, RadicalInfo>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut map = HashMap::new();
        let Some(path) = dict_path() else {
            crate::com::log_event("字根表: 找不到 wb_spelling.dict.yaml");
            return map;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            crate::com::log_event("字根表: 读取失败");
            return map;
        };
        for line in text.lines() {
            if let Some((ch, info)) = parse_line(line) {
                map.insert(ch, info);
            }
        }
        crate::com::log_event(&format!("字根表已加载: {} 条", map.len()));
        map
    })
}

/// 查一个字的拆解。首次调用会读整张表（约 6MB，一次约 100ms）。
pub fn lookup(ch: char) -> Option<RadicalInfo> {
    load().get(&ch).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_you() {
        let line = "你\t[※󰄥※󰄾※󰃅※󰁶※,※wqiy※,※nǐ※,※GB2312※]";
        let (ch, info) = parse_line(line).expect("应能解析");
        assert_eq!(ch, '你');
        assert_eq!(info.code, "wqiy");
        assert_eq!(info.pinyin, "nǐ");
        assert!(info.glyphs.chars().any(is_pua), "字根应含 PUA");
        assert_eq!(info.glyphs.chars().filter(|c| is_pua(*c)).count(), 4);
    }

    #[test]
    fn gb_marker_is_not_pinyin() {
        let line = "⺂\t[※󰃦※󰃦※󰃒※󰃒※,※nnll※,※GBK※]";
        let (_, info) = parse_line(line).expect("应能解析");
        assert_eq!(info.code, "nnll");
        assert_eq!(info.pinyin, "", "GBK 标记不应被当成读音");
    }

    #[test]
    fn reject_non_data_lines() {
        assert!(parse_line("---").is_none());
        assert!(parse_line("name: wb_spelling").is_none());
        assert!(parse_line("# comment").is_none());
        assert!(parse_line("").is_none());
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// 读真实词库（本机环境下跑）。验证 6MB / 99769 行能在合理时间内解析。
    #[test]
    fn lookup_real_dict() {
        if dict_path().is_none() {
            println!("跳过：本机没有 wb_spelling.dict.yaml");
            return;
        }
        let t0 = std::time::Instant::now();
        let n = load().len();
        let ms = t0.elapsed().as_millis();
        println!("字根表加载: {n} 条, 耗时 {ms}ms");

        for ch in ['你', '好', '的'] {
            match lookup(ch) {
                Some(i) => println!("  {ch}: 字根={:?} 码={} 音={}", i.glyphs, i.code, i.pinyin),
                None => println!("  {ch}: 未找到"),
            }
        }
        assert!(n > 5000, "解析出的条目太少: {n}");
        let you = lookup('你').expect("「你」应在表里");
        assert_eq!(you.code, "wqiy", "「你」的五笔码不对");
    }
}

// ---------------------------------------------------------------------------
// 五笔编码自动生成（加词框用）
//
// 对应 C++ 的 `WEASEL_IPC_MAKE_WUBI_CODE`：那边走「临时文件 + IPC 往返」，
// 因为 C++ 前端够不到字表。我们这边 `weasel_core` 里已经有纯 Rust 实现的
// `wubi::make_code`（98 规则：1 字取 4 码、2 字各取前 2 码、3 字以上按规则），
// 所以**本地直接算**，不需要临时文件和 IPC —— 少两个故障点、也没有延迟。
//
// 字表是 `data\98单字.txt`（「字 + 编码」，同字多行时取**第一条全码**，
// 这条规则踩过坑：用 `insert` 会取到简码，`五` 会从 gghg 变成 gg）。
// ---------------------------------------------------------------------------

/// 找 `98单字.txt` 的路径：优先安装目录 data，其次打包目录。
fn wubi_table_path() -> Option<std::path::PathBuf> {
    let mut cands: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        // DLL 在安装目录根，data 在同级
        if let Some(dir) = exe.parent() {
            cands.push(dir.join("data").join("98单字.txt"));
            cands.push(dir.join("98单字.txt"));
        }
    }
    // 2026-12-01 A-7：动态探测安装目录（原写死 1.0.0）
    if let Some(dir) = crate::paths::install_dir() {
        cands.push(dir.join("data").join("98单字.txt"));
    }
    // 2026-12-06 用户「加词自动码未算出」：注册表里的 WeaselRoot 可能指向旧版本
    // （本机有 weasel-1.0.0~88 多套并存），而当前自启的却是新版本目录；
    // 只信注册表就会读到旧字表或干脆读不到。扫描 Program Files\Rime 下所有
    // weasel-* 目录，按版本号倒序取第一份存在的字表，与服务端同款兜底。
    if let Ok(pf) = std::env::var("ProgramFiles") {
        let base = std::path::PathBuf::from(pf).join("Rime");
        let mut dirs: Vec<std::path::PathBuf> = std::fs::read_dir(&base)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.is_dir()
                    && p.file_name()
                        .and_then(|s| s.to_str())
                        .map_or(false, |s| s.starts_with("weasel-"))
            })
            .collect();
        dirs.sort();
        for dir in dirs.into_iter().rev() {
            cands.push(dir.join("data").join("98单字.txt"));
        }
    }
    cands.into_iter().find(|p| p.exists())
}

fn ensure_wubi_table() -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        let Some(p) = wubi_table_path() else {
            crate::com::log_event("五笔字表: 找不到 98单字.txt，编码无法自动生成");
            return false;
        };
        let n = weasel_core::wubi::load_table(&p.to_string_lossy());
        crate::com::log_event(&format!("五笔字表已加载: {n} 字 ({})", p.display()));
        n > 0
    })
}

/// 按 98 五笔规则给词条生成编码。字表不可用时返回空串。
pub fn make_wubi_code(word: &str) -> String {
    if word.is_empty() || !ensure_wubi_table() {
        return String::new();
    }
    weasel_core::wubi::make_code(word)
}

#[cfg(test)]
mod wubi_tests {
    use super::*;

    #[test]
    fn make_code_real_words() {
        if wubi_table_path().is_none() {
            println!("跳过：本机没有 98单字.txt");
            return;
        }
        // 这些是 98 五笔的标准码，和 C++ 侧应当一致
        for (word, want) in [
            ("你", "wqiy"),
            ("好", "vbg"),
            ("你好", "wqvb"),
            ("中国", "khlg"),
            ("大猫", "ddqt"),
        ] {
            let got = make_wubi_code(word);
            println!("  {word} → {got} (期望 {want})");
            assert_eq!(got, want, "{word} 的编码不对");
        }
    }
}
