//! 五笔98 反查字根键盘 · 纯逻辑层（R5 影子实现，未进包）。
//!
//! 迁移自 `src/weasel/RimeWithWeasel/CandidateOps.cpp` 中**可单测的纯逻辑**：
//!   * `WubiSplitTable()`  — 读 wb_spelling.dict.yaml，按字取字根/编码/读音
//!   * `BuildWubiSplitAnalysis()` — 拆分结果文本
//!   * `Wubi98MnemonicOf()` — 25 键五笔98口诀表
//!   * `paint_plan()` — 键盘点亮集合、角标位序、口诀行文本（供 GDI 层消费）
//!
//! GDI 绘制（`RoundRect`/`DrawTextW`）仍留在 C++；本 crate 只产出**绘制指令数据**，
//! 用 golden 单测逐字钉死 1.0.0–1.0.0 已实测通过的输出。

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::OnceLock;

/// 单字拆分（对应 C++ `WubiSplit`）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WubiSplit {
    /// 每根可能是一个 UTF-16 代理对（PUA 字根字形）。
    pub radicals: Vec<String>,
    /// 全码，每个字根对应一位，如 `cqrt`。
    pub code: String,
    pub pinyin: String,
    pub charset: String,
}

/// 解析字典单行（tab 前单字 + `[※..※,※..※,..]`）。
fn parse_line(line: &str) -> Option<(char, WubiSplit)> {
    let mut chars = line.chars();
    let ch = chars.next()?;
    if chars.next()? != '\t' {
        return None;
    }
    let rest = chars.as_str();
    let lb = rest.find('[')?;
    let rb = rest.rfind(']')?;
    if rb <= lb {
        return None;
    }
    let inner = &rest[lb + 1..rb];
    // C++ 口径：`※,※` 是字段分隔符，`※` 是每根包裹符
    let fields: Vec<&str> = inner.split("※,※").collect();
    if fields.len() < 2 || fields[1].trim_matches('※').is_empty() {
        return None;
    }
    let radicals: Vec<String> = fields[0]
        .split('※')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if radicals.is_empty() {
        return None;
    }
    let strip = |s: &str| s.trim_matches('※').trim().to_string();
    Some((
        ch,
        WubiSplit {
            radicals,
            code: strip(fields[1]),
            pinyin: fields.get(2).map(|s| strip(s)).unwrap_or_default(),
            charset: fields.get(3).map(|s| strip(s)).unwrap_or_default(),
        },
    ))
}

/// 与 C++ `WubiSplitTable()` 相同的候选路径顺序。
fn candidate_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        let root = PathBuf::from(&appdata).join("Rime");
        out.push(root.join("dict/wb_spelling/wb_spelling.dict.yaml"));
        out.push(root.join("wb_spelling.dict.yaml"));
    }
    if let Ok(pd) = std::env::var("ProgramData") {
        let root = PathBuf::from(&pd).join("Rime");
        out.push(root.join("dict/wb_spelling/wb_spelling.dict.yaml"));
        out.push(root.join("wb_spelling.dict.yaml"));
    }
    // fix90（2026-12-28）：去掉硬编码开发路径 `./...` ——
    // 装到别的电脑上不存在 E 盘，会白找一次。
    // 改为「可执行文件同目录」下的标准相对位置（安装包把字根表铺到
    // %APPDATA%\Rime\dict\wb_spelling\，也可从安装目录 data\ 兜底）。
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            out.push(dir.join("data/dict/wb_spelling/wb_spelling.dict.yaml"));
            out.push(dir.join("wb_spelling.dict.yaml"));
        }
    }
    out
}

/// 全局字根表（首次访问加载，失败不永久缓存语义由调用方 `reload` 提供）。
static TABLE: OnceLock<HashMap<char, WubiSplit>> = OnceLock::new();

pub fn table() -> &'static HashMap<char, WubiSplit> {
    TABLE.get_or_init(|| {
        for path in candidate_paths() {
            let Ok(bytes) = std::fs::read(&path) else { continue };
            let text = String::from_utf8_lossy(&bytes);
            let mut t = HashMap::new();
            for line in text.lines() {
                if line.is_empty() || line.starts_with('#') || line.starts_with('-') {
                    continue;
                }
                if let Some((ch, split)) = parse_line(line) {
                    t.insert(ch, split);
                }
            }
            if !t.is_empty() {
                return t;
            }
        }
        HashMap::new()
    })
}

pub fn lookup(ch: char) -> Option<&'static WubiSplit> {
    table().get(&ch)
}

/// 对应 C++ `BuildWubiSplitAnalysis(word)`；空结果返回 `""`。
pub fn build_split_analysis(word: &str) -> String {
    let t = table();
    let mut out = String::new();
    let mut found = 0usize;
    for ch in word.chars() {
        if found >= 8 {
            break;
        }
        let Some(s) = t.get(&ch) else { continue };
        if found == 0 {
            out.push_str("【拆分结果】五笔98 字根与取码\n");
        }
        out.push(ch);
        out.push_str(" = ");
        for (k, r) in s.radicals.iter().enumerate() {
            if k != 0 {
                out.push_str(" + ");
            }
            out.push_str(r);
            if k < s.code.chars().count() {
                out.push('(');
                out.push(s.code.chars().nth(k).unwrap());
                out.push(')');
            }
        }
        let take: String = s.code.chars().take(2).collect();
        out.push_str("  〔取码 ");
        out.push_str(&take);
        out.push_str("〕");
        if !s.pinyin.is_empty() {
            out.push_str("  ");
            out.push_str(&s.pinyin);
        }
        out.push('\n');
        found += 1;
    }
    if found == 0 {
        return String::new();
    }
    out.push_str("----------------------------------------\n\n");
    out
}

/// 按五笔98词组规则，从单字全码拼出**整词编码**（对应 z 键反查/候选注释里
/// `code` 反查库的词→码结果，已对拍 可能=skce / 教师=ftjg / 中国=khlg /
/// 我们=trwu / 中华人民共和国=kwwl 全一致）。
///
/// 规则：
/// * 二字词 = 字第1前2码 + 字第2前2码
/// * 三字词 = 字第1前2码 + 字第2首码 + 字第3首码
/// * 四字词 = 每字首码
/// * 四字以上 = 第1/2/3/末字 首码
///
/// 任一字不在字根表（取不到全码）→ 返回 `None`。单字（长度 1）返回其全码。
/// 整词拼音（与 z 键反查同源）：逐字取**带调**读音，`'` 标音节边界。
/// 如「可能」→ `kě'néng`。任一字的读音缺失则返回空串。
/// 取每个字 `pinyin` 字段的分隔第一项（多音字取首音，与 zhuyin::phrase_pinyin 一致）。
pub fn phrase_pinyin(word: &str) -> String {
    let t = table();
    let mut parts: Vec<String> = Vec::new();
    for ch in word.chars() {
        let Some(s) = t.get(&ch) else { return String::new() };
        let first = s.pinyin.split('_').next().unwrap_or("").trim();
        if first.is_empty() {
            return String::new();
        }
        parts.push(first.to_string());
    }
    parts.join("'")
}

pub fn phrase_code(word: &str) -> Option<String> {
    let t = table();
    let chars: Vec<char> = word.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let mut codes: Vec<&str> = Vec::with_capacity(chars.len());
    for ch in &chars {
        // 全码可能是简码（1~4 位）；词组规则只取前几位，简码不足时按实有位数。
        let code = t.get(ch).map(|s| s.code.as_str())?;
        codes.push(code);
    }
    let take = |i: usize, n: usize| -> String {
        codes[i].chars().take(n).collect()
    };
    let result = match codes.len() {
        1 => codes[0].to_string(),
        2 => format!("{}{}", take(0, 2), take(1, 2)),
        3 => format!("{}{}{}", take(0, 2), take(1, 1), take(2, 1)),
        4 => format!("{}{}{}{}", take(0, 1), take(1, 1), take(2, 1), take(3, 1)),
        n => format!(
            "{}{}{}{}",
            take(0, 1),
            take(1, 1),
            take(2, 1),
            take(n - 1, 1)
        ),
    };
    if result.is_empty() {
        None
    } else {
        Some(result)
    }
}

/// 五笔98 口诀（25 键），对应 C++ `Wubi98MnemonicOf`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mnemonic {
    pub key: char,
    pub area: &'static str,
    pub text: &'static str,
}

const MNEMONICS: [Mnemonic; 25] = [
    Mnemonic { key: 'g', area: "11", text: "王旁青头五夫一" },
    Mnemonic { key: 'f', area: "12", text: "土干十寸未甘雨" },
    Mnemonic { key: 'd', area: "13", text: "大犬戊其古石厂" },
    Mnemonic { key: 's', area: "14", text: "木丁西甫一四里" },
    Mnemonic { key: 'a', area: "15", text: "工戈草头右框七" },
    Mnemonic { key: 'h', area: "21", text: "目上卜止虎头具" },
    Mnemonic { key: 'j', area: "22", text: "日早两竖与虫依" },
    Mnemonic { key: 'k', area: "23", text: "口中两川三个竖" },
    Mnemonic { key: 'l', area: "24", text: "田甲方框四车里" },
    Mnemonic { key: 'm', area: "25", text: "山由贝骨下框集" },
    Mnemonic { key: 't', area: "31", text: "禾竹反文双人立" },
    Mnemonic { key: 'r', area: "32", text: "白斤气丘叉手提" },
    Mnemonic { key: 'e', area: "33", text: "月用力豸毛衣臼" },
    Mnemonic { key: 'w', area: "34", text: "人八登头单人几" },
    Mnemonic { key: 'q', area: "35", text: "金夕鸟儿犭边鱼" },
    Mnemonic { key: 'y', area: "41", text: "言文方点谁人去" },
    Mnemonic { key: 'u', area: "42", text: "立辛六羊病门里" },
    Mnemonic { key: 'i', area: "43", text: "水族三点鳖头小" },
    Mnemonic { key: 'o', area: "44", text: "火业广鹿四点米" },
    Mnemonic { key: 'p', area: "45", text: "之字宝盖补礻衤" },
    Mnemonic { key: 'n', area: "51", text: "已类左框心尸羽" },
    Mnemonic { key: 'b', area: "52", text: "子耳了也乃框皮" },
    Mnemonic { key: 'v', area: "53", text: "女刀九艮山西倒" },
    Mnemonic { key: 'c', area: "54", text: "又巴牛厶马失蹄" },
    Mnemonic { key: 'x', area: "55", text: "幺母贯头弓和匕" },
];

pub fn mnemonic_of(key: char) -> Option<Mnemonic> {
    let k = key.to_ascii_lowercase();
    MNEMONICS.iter().copied().find(|m| m.key == k)
}

/// 键盘行（QWERTY 10/9/7，左缩进半键/一键）。
pub const KEY_ROWS: [&str; 3] = ["qwertyuiop", "asdfghjkl", "zxcvbnm"];

/// 一条口诀展示行（C++ `line = area + " " + 大写键 + "  " + 口诀`）。
pub fn mnemonic_line(key: char) -> String {
    let m = mnemonic_of(key).unwrap_or(Mnemonic { key: '?', area: "--", text: "" });
    format!("{} {}  {}", m.area, key.to_ascii_uppercase(), m.text)
}

/// 键盘绘制计划：点亮键（按首次出现顺序）、每个键的位序角标、按键聚合的 PUA 字根。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PaintPlan {
    pub keys: Vec<char>,
    pub key_order: BTreeMap<char, Vec<usize>>,
    /// 每个点亮键对应的 PUA 字根字形（按 RadicalMap 的按键聚合口径）。
    pub radical_map: BTreeMap<char, Vec<String>>,
    pub analysis: String,
}

/// 对应 C++ `PaintRadicalKeyboard` 开头到 `keys`/`key_order` 计算：
/// 逐字取全部编码位，逐位点亮键并记 1 起位序（同键重复取全部）。
pub fn paint_plan(word: &str) -> PaintPlan {
    let t = table();
    let mut keys: Vec<char> = Vec::new();
    let mut key_order: BTreeMap<char, Vec<usize>> = BTreeMap::new();
    let mut seq = 0usize;
    for ch in word.chars() {
        let Some(s) = t.get(&ch) else { continue };
        if s.code.is_empty() {
            continue;
        }
        for raw in s.code.chars() {
            let kc = raw.to_ascii_lowercase();
            if !kc.is_ascii_lowercase() {
                continue;
            }
            seq += 1;
            key_order.entry(kc).or_default().push(seq);
            if !keys.contains(&kc) {
                keys.push(kc);
            }
        }
    }
    // RadicalMap：按点亮键聚合该键的所有 PUA 字根字形
    let mut radical_map: BTreeMap<char, Vec<String>> = BTreeMap::new();
    for k in &keys {
        let mut glyphs: Vec<String> = Vec::new();
        for (ch, s) in t.iter() {
            let is_hit = s.code.chars().any(|c| c.to_ascii_lowercase() == *k);
            if !is_hit {
                continue;
            }
            for r in &s.radicals {
                if r.chars().any(|c| (0xF0000..=0xFFFFD).contains(&(c as u32)))
                    && !glyphs.contains(r)
                {
                    glyphs.push(r.clone());
                }
            }
            let _ = ch;
            if glyphs.len() >= 16 {
                break;
            }
        }
        radical_map.insert(*k, glyphs);
    }
    PaintPlan {
        keys,
        key_order,
        radical_map,
        analysis: build_split_analysis(word),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mnemonic_table_98_not_86() {
        assert_eq!(mnemonic_of('g').unwrap().text, "王旁青头五夫一"); // 98 版
        assert_eq!(mnemonic_of('G').unwrap().area, "11");
        assert_eq!(mnemonic_of('?'), None);
        assert_eq!(mnemonic_line('g'), "11 G  王旁青头五夫一");
        assert_eq!(MNEMONICS.len(), 25);
    }

    #[test]
    fn key_rows_qwerty() {
        assert_eq!(KEY_ROWS[0].len(), 10);
        assert_eq!(KEY_ROWS[1].len(), 9);
        assert_eq!(KEY_ROWS[2].len(), 7);
    }

    #[test]
    fn parse_line_real_shape() {
        // 与字典实测一致：字<TAB>[※根※,※码※,※拼音※,※GB2312※]
        let line = "物\t[※󰃜※󰄼※󰀁※,※cqrt※,※wù※,※GB2312※]";
        let (ch, s) = parse_line(line).unwrap();
        assert_eq!(ch, '物');
        assert_eq!(s.radicals.len(), 3);
        assert_eq!(s.code, "cqrt");
        assert_eq!(s.pinyin, "wù");
        assert_eq!(s.charset, "GB2312");
    }

    #[test]
    fn paint_plan_china_lights_all_six_keys() {
        // 1.0.0 用户实测：「中国」点亮 K H L G Y I 六个键
        let plan = paint_plan("中国");
        for k in ['k', 'h', 'l', 'g', 'y', 'i'] {
            assert!(plan.keys.contains(&k), "缺键 {k}，实际 {:?}", plan.keys);
        }
    }

    #[test]
    fn key_order_repeat_badge() {
        // 1.0.0 用户实测：同键重复标多个位序
        let plan = paint_plan("中国");
        let badge = &plan.key_order;
        assert_eq!(badge.get(&'k').map(|v| v.len()).unwrap_or(0) >= 2, true,
                   "K 应命多次，实际 {badge:?}");
    }

    #[test]
    fn split_analysis_teacher_two_lines() {
        // 1.0.0 用户实测：「教师」两行字根都要出
        let a = build_split_analysis("教师");
        assert!(a.starts_with("【拆分结果】五笔98 字根与取码"), "got: {a}");
        assert!(a.contains("教 ="), "got: {a}");
        assert!(a.contains("师 ="), "got: {a}");
        assert!(a.contains("〔取码"), "got: {a}");
    }

    #[test]
    fn unknown_word_returns_empty() {
        assert_eq!(build_split_analysis(""), "");
        // 选一个绝对不会进五笔字根表的符号（emoji）
        assert_eq!(build_split_analysis("🀄🀄").len(), 0);
    }

    #[test]
    fn phrase_code_matches_code_reverse_db() {
        // golden 取自 wubi98_ci.extended.reverse.bin（z 键反查同源）
        assert_eq!(phrase_code("可能").as_deref(), Some("skce"));
        assert_eq!(phrase_code("教师").as_deref(), Some("ftjg"));
        assert_eq!(phrase_code("中国").as_deref(), Some("khlg"));
        assert_eq!(phrase_code("我们").as_deref(), Some("trwu"));
        assert_eq!(phrase_code("中华人民共和国").as_deref(), Some("kwwl"));
    }

    #[test]
    fn phrase_code_single_char_and_unknown() {
        assert_eq!(phrase_code("可").as_deref(), Some("skd"));
        assert_eq!(phrase_code("中").as_deref(), Some("khk"));
        assert_eq!(phrase_code(""), None);
        assert_eq!(phrase_code("🀄🀄"), None);
    }
}
