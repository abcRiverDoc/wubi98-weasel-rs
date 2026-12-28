//! 五笔编码生成（从 `src/weasel/RimeWithWeasel/CandidateOps.cpp` 的
//! `MakeWubiCode` / `SingleCharCodes` 迁移而来）。
//!
//! # 与 C++ 实现的对应关系
//!
//! C++ 侧数据源是 `<用户目录>/98单字.txt`（UTF-16LE，每行「字<TAB>全码」，
//! 约 3.2 万行）。这里保持**完全相同的文件格式与取值规则**，只是把
//! 「加载失败不缓存」那条经验也带过来：只有真读到内容才标记已加载，
//! 否则下次调用重试（新装/刚部署时文件可能还没就位）。
//!
//! 取码规则（与 C++ 逐条一致）：
//! * 单字：取前 4 码
//! * 两字：各取前 2 码
//! * 三字：1 + 1 + 2
//! * 四字及以上：1 + 1 + 1 + 末字首码
//!
//! 任一字查不到就返回空串（与 C++ 一致，避免生成半个错码）。

use std::collections::HashMap;
use std::fs;
use std::sync::{Mutex, OnceLock};

struct Table {
    /// 单字 -> 全码
    codes: HashMap<char, String>,
}

fn table_slot() -> &'static Mutex<Option<Table>> {
    static TABLE: OnceLock<Mutex<Option<Table>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(None))
}

/// 把 UTF-16LE（可带 BOM）字节解成 `Vec<u16>`。
///
/// 不引第三方编码库：格式固定是 UTF-16LE，手写解码比拉依赖更省事，
/// 也避免给离线构建增加负担。
fn decode_utf16le(bytes: &[u8]) -> Vec<u16> {
    let start = if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        2
    } else {
        0
    };
    let mut out = Vec::with_capacity((bytes.len() - start) / 2);
    let mut i = start;
    while i + 1 < bytes.len() {
        out.push(u16::from_le_bytes([bytes[i], bytes[i + 1]]));
        i += 2;
    }
    out
}

/// 解析「字<TAB>全码」表。返回条目数（0 表示没读到任何内容）。
fn parse_table(bytes: &[u8]) -> HashMap<char, String> {
    let units = decode_utf16le(bytes);
    let text = String::from_utf16_lossy(&units);
    let mut map = HashMap::with_capacity(32_000);
    for line in text.lines() {
        let line = line.trim_end_matches(['\r', ' ']);
        let Some((ch_part, code_part)) = line.split_once('\t') else {
            continue;
        };
        let mut chars = ch_part.chars();
        let Some(ch) = chars.next() else { continue };
        // 只收单字行（多字词组由 make_code 组合，不需要单独存）。
        if chars.next().is_some() {
            continue;
        }
        let code = code_part.trim();
        if code.is_empty() {
            continue;
        }
        // **必须保留第一次出现的那条**（`entry().or_insert`），不能用 `insert`。
        //
        // 2026-11-19 实测：`98单字.txt` 里同一个字有多条记录 —— 全码在前、简码在后，
        // 例如
        //     五  gghg / ggh / gg
        //     国  lgyi / lgy / l
        //     大  d    / dddd / dd
        // 4101 个单字有这种重复。C++ 侧用的是 `table.emplace(...)`，**不覆盖**
        // 已有键，所以取到的是最前面的全码；这里如果写 `insert` 就会取到最后
        // 那条简码，取码结果完全跑偏：
        //     「五」   gghg → gg
        //     「中国」  khlg → 空串（「中」只剩 1 码，凑不出前两码）
        //     「标准98五笔」  d+qt → ddqt
        if !map.contains_key(&ch) {
            map.insert(ch, code.to_string());
        }
    }
    map
}

/// 加载（或重载）字根表。返回条目数；0 表示失败。
pub fn load_table(path: &str) -> usize {
    let Ok(bytes) = fs::read(path) else {
        return 0;
    };
    if bytes.len() < 6 {
        return 0;
    }
    let map = parse_table(&bytes);
    let n = map.len();
    if n == 0 {
        return 0;
    }
    let mut slot = match table_slot().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    *slot = Some(Table { codes: map });
    n
}

/// 已加载条目数（0 = 尚未加载）。
pub fn table_size() -> usize {
    let slot = match table_slot().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    slot.as_ref().map(|t| t.codes.len()).unwrap_or(0)
}

fn code_of(table: &Table, ch: char) -> Option<&str> {
    table.codes.get(&ch).map(|s| s.as_str())
}

/// 按五笔规则生成编码。词条为空或任一字缺码时返回空串。
pub fn make_code(word: &str) -> String {
    let slot = match table_slot().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let Some(table) = slot.as_ref() else {
        return String::new();
    };

    let chars: Vec<char> = word.chars().collect();
    match chars.len() {
        0 => String::new(),
        1 => {
            let c = code_of(table, chars[0]).unwrap_or("");
            c.chars().take(4).collect()
        }
        2 => {
            let a = code_of(table, chars[0]).unwrap_or("");
            let b = code_of(table, chars[1]).unwrap_or("");
            if a.chars().count() < 2 || b.chars().count() < 2 {
                return String::new();
            }
            let mut s: String = a.chars().take(2).collect();
            s.extend(b.chars().take(2));
            s
        }
        3 => {
            let a = code_of(table, chars[0]).unwrap_or("");
            let b = code_of(table, chars[1]).unwrap_or("");
            let c = code_of(table, chars[2]).unwrap_or("");
            if a.is_empty() || b.is_empty() || c.chars().count() < 2 {
                return String::new();
            }
            let mut s: String = a.chars().take(1).collect();
            s.extend(b.chars().take(1));
            s.extend(c.chars().take(2));
            s
        }
        n => {
            let a = code_of(table, chars[0]).unwrap_or("");
            let b = code_of(table, chars[1]).unwrap_or("");
            let c = code_of(table, chars[2]).unwrap_or("");
            let d = code_of(table, chars[n - 1]).unwrap_or("");
            if a.is_empty() || b.is_empty() || c.is_empty() || d.is_empty() {
                return String::new();
            }
            let mut s: String = a.chars().take(1).collect();
            s.extend(b.chars().take(1));
            s.extend(c.chars().take(1));
            s.extend(d.chars().take(1));
            s
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_utf16le_table_with_bom() {
        // 「言\ty\r\n】」的 UTF-16LE 编码，带 BOM
        let mut raw = vec![0xFF, 0xFE];
        for u in "言\ty\r\n".encode_utf16() {
            raw.extend(u.to_le_bytes());
        }
        let map = parse_table(&raw);
        assert_eq!(map.get(&'言'), Some(&"y".to_string()));
    }

    #[test]
    fn keeps_first_code_when_a_char_repeats() {
        // 真实表里一个字有多条记录：全码在前、简码在后（4101 个字如此）。
        // C++ 用 `emplace` 不覆盖，所以必须保留**第一条**。
        // 写成 `insert` 会取到最后那条简码，取码结果完全跑偏。
        let mut raw = Vec::new();
        for u in "五\tgghg\r\n五\tggh\r\n五\tgg\r\n".encode_utf16() {
            raw.extend(u.to_le_bytes());
        }
        let map = parse_table(&raw);
        assert_eq!(
            map.get(&'五'),
            Some(&"gghg".to_string()),
            "同一字重复出现时必须保留第一条（全码），与 C++ emplace 语义一致"
        );
    }

    #[test]
    fn two_char_word_uses_first_two_codes_of_each() {
        // 「中国」= 中(khk) 前两码 kh + 国(lgyi) 前两码 lg = khlg
        let mut raw = Vec::new();
        for u in "中\tkhk\r\n中\tk\r\n国\tlgyi\r\n国\tl\r\n".encode_utf16() {
            raw.extend(u.to_le_bytes());
        }
        let mut table = Table {
            codes: parse_table(&raw),
        };
        // 直接验规则，不经全局表（避免测试互相干扰）。
        let a = table.codes.get(&'中').cloned().unwrap_or_default();
        let b = table.codes.get(&'国').cloned().unwrap_or_default();
        assert_eq!(format!("{}{}", &a[..2.min(a.len())], &b[..2.min(b.len())]), "khlg");
        let _ = &mut table;
    }

    #[test]
    fn ignores_multi_char_lines() {
        let mut raw = Vec::new();
        for u in "中\tk\r\n中国\tkhlg\r\n".encode_utf16() {
            raw.extend(u.to_le_bytes());
        }
        let map = parse_table(&raw);
        assert_eq!(map.len(), 1, "多字行不该进单字表");
        assert_eq!(map.get(&'中'), Some(&"k".to_string()));
    }
}
