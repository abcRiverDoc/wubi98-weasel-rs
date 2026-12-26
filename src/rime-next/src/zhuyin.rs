//! `~` 以形查音：用五笔码（形）查候选并给出拼音注释（音）。
//!
//! # 为什么不用 Rime 的 translator 实现
//!
//! Rime 侧有同名功能（`rvl_zhuyin` 段，`prefix: "~"`），但实测它**只能查单字**：
//! `~khl` → 盅，而 `~khlg`（中国）恒为 0 候选。穷举过五种配置改法
//! （`enable_completion`、`max_code_length`、移除 `affix_segmentor`、
//! 补 `stem` 拼音列、`always_show_comments`）全部无效，且 probe 拿不到
//! Rime 内部日志，无法继续定位。
//!
//! 因此改为**在 Rust 侧独立实现**：直接读词库文件、自己建前缀索引、自己拼拼音。
//! 好处是行为完全可控、可单测，也不必受 Rime 组件语义的限制。
//!
//! # 数据源（两份都在用户目录，可独立更新）
//!
//! * `<Rime>/dict/wubi98_ci/wubi98_ci.dict.yaml` —— 五笔词表（`code \t text`，37 万条）
//! * `<Rime>/dict/luna_pinyin/luna_pinyin.dict.yaml` —— 拼音表（`text \t pinyin \t weight`，6.5 万条）
//!
//! 拼音覆盖不全（单字约 1.7 万 / 词组约 4.8 万），所以词组拼音采取
//! **两级策略**：先查整词拼音，查不到就用单字拼音拼；再查不到就留空
//! （候选照常显示，只是没有读音注释）。
//!
//! # 内存与耗时
//!
//! 37 万条 + 全前缀索引约 30~50 MB，首次加载约 300~500 ms（服务端启动时一次）。
//! 之后每次查询是哈希查找，微秒级。若将来嫌内存大，可把 `by_code` 换成
//! 双数组 trie —— 接口不用变，这正是把索引封装在本模块内的原因。

use std::collections::HashMap;
use std::fs;
use std::sync::{Mutex, OnceLock};

/// 一条命中的候选：文本 + 拼音（可能为空）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZhuyinHit {
    pub text: String,
    pub pinyin: String,
}

struct ZhuyinIndex {
    /// 编码前缀 → 命中下标（按词条原始顺序；权重缺失时保持文件顺序）
    by_code: HashMap<Box<str>, Vec<u32>>,
    entries: Vec<(String, String)>, // (code, text)
    /// 单字 → 拼音（给词组拼读音用）
    char_pinyin: HashMap<char, Box<str>>,
    /// 整词 → 拼音（优先于拼字）
    word_pinyin: HashMap<Box<str>, Box<str>>,
    max_code_len: usize,
}

fn slot() -> &'static Mutex<Option<ZhuyinIndex>> {
    static IDX: OnceLock<Mutex<Option<ZhuyinIndex>>> = OnceLock::new();
    IDX.get_or_init(|| Mutex::new(None))
}

/// 取 YAML 词典的正文：`...` 之后的部分（`---` 之前是文件头注释）。
///
/// 不引 YAML 库：这两个文件格式固定，手写解析比拉依赖更省事，
/// 也避免给离线构建增加负担。
fn yaml_body(text: &str) -> impl Iterator<Item = &str> {
    let mut in_body = false;
    text.lines().filter_map(move |line| {
        if !in_body {
            if line.trim() == "..." {
                in_body = true;
            }
            return None;
        }
        let l = line.trim_end_matches(['\r', ' ']);
        if l.is_empty() || l.starts_with('#') {
            None
        } else {
            Some(l)
        }
    })
}

/// 解析五笔词表（`code \t text`，可带 weight 列）。
fn parse_wubi(text: &str) -> (Vec<(String, String)>, usize) {
    let mut out = Vec::with_capacity(400_000);
    let mut max_len = 1usize;
    for line in yaml_body(text) {
        let mut it = line.split('\t');
        let (Some(code), Some(word)) = (it.next(), it.next()) else { continue };
        let code = code.trim();
        let word = word.trim();
        if code.is_empty() || word.is_empty() {
            continue;
        }
        max_len = max_len.max(code.chars().count());
        out.push((code.to_string(), word.to_string()));
    }
    (out, max_len)
}

/// 解析 `wb_spelling.dict.yaml` 的**带调拼音**。
///
/// 每行格式：`字 \t [※字根PUA※,※五笔码※,※带调拼音※,※字符集※]`
/// 第三段形如 `dà_dài_tài`（多音字用 `_` 分隔），这里取**第一个**读音。
///
/// 为什么用它而不是 luna_pinyin：后者是**无调**的（`zhong`），
/// 而用户要的是带调（`zhōng`）。wb_spelling 覆盖全部 9.9 万行汉字，
/// 是项目里唯一的带调拼音数据源。
fn parse_pinyin(
    text: &str,
    char_pinyin: &mut HashMap<char, Box<str>>,
    word_pinyin: &mut HashMap<Box<str>, Box<str>>,
) {
    let _ = &word_pinyin;  // wb_spelling 只有单字，词组走拆字拼接
    for line in yaml_body(text) {
        let mut it = line.split('\t');
        let (Some(word), Some(rest)) = (it.next(), it.next()) else { continue };
        let word = word.trim();
        if word.chars().count() != 1 {
            continue;
        }
        let inner = rest.trim().trim_start_matches('[').trim_end_matches(']');
        let parts: Vec<&str> = inner.split(',').collect();
        if parts.len() < 3 {
            continue;
        }
        let py_field = parts[2].trim().trim_matches('※');
        let first = py_field.split('_').next().unwrap_or("").trim();
        if first.is_empty() {
            continue;
        }
        if let Some(c) = word.chars().next() {
            char_pinyin.entry(c).or_insert_with(|| first.into());
        }
    }
}

/// 给一条候选求拼音：整词优先，其次按字拼接。
fn pinyin_of(idx: &ZhuyinIndex, word: &str) -> String {
    // 注释里**不留空格**：候选窗注释字号固定（comment_font_point），
    // 带空格的 "zhōng guó" 比两个汉字还宽，会把候选窗撑长、显得拼音过大。
    // 整词拼音若存在则优先用（无调），否则拆单字拼（带调）。
    //
    // **2026-12-03 显式音节边界**（借鉴 librime `Syllabifier::delimiters_`）：
    // 上游本来就知道每个字的读音边界，旧代码 `join("")` 把这份真值丢了，
    // 渲染层只能靠「音节表 + 贪心最长匹配」反猜：`keneng` 被猜成 `ken+eng`，
    // 折行时「可」的 kě 被粘成 kěn、「能」的 néng 被劈成 éng —— 同一个字
    // 的拼音没在一起。这里用 `'` 显式标注边界，GPU 按边界折行、绘制时剥离
    // （视觉仍是连写 kěnéng）。只学思路，不抄 librime 的音节图实现。
    if let Some(py) = idx.word_pinyin.get(word) {
        // luna_pinyin 词组拼音形如 "zhong guo"，空格本身就是音节边界
        return py.split_whitespace().collect::<Vec<_>>().join("'");
    }
    // 拆单字拼：任一字缺读音就整条留空，避免给出半个错的读音
    let mut parts: Vec<&str> = Vec::new();
    for ch in word.chars() {
        match idx.char_pinyin.get(&ch) {
            Some(py) => parts.push(py),
            None => return String::new(),
        }
    }
    parts.join("'")
}

/// 从 `.../dict/wb_spelling/wb_spelling.dict.yaml` 推导出
/// `.../dict/luna_pinyin/luna_pinyin.dict.yaml` 的路径。
///
/// 为什么要推导而不是让调用方多传一个参数：C++ 侧只传两条路径（五笔词表 +
/// 带调单字表），保持接口不变。两个词库在用户目录里的相对位置是固定的
/// （`dict/<name>/<name>.dict.yaml`），推导比传参更省事，也不容易传错。
fn luna_path_from(radical_dict: &str) -> Option<std::path::PathBuf> {
    let p = std::path::Path::new(radical_dict);
    p.parent()?.parent().map(|d| d.join("luna_pinyin").join("luna_pinyin.dict.yaml"))
}

/// 解析 luna_pinyin 的**词组**拼音（无调，`text \t pinyin \t weight`）。
///
/// 只收多字词：单字的带调读音由 `wb_spelling` 提供，这里要的是词组级
/// 断词（避免「重庆」拆字取第一个读音读成 zhòngqìng 这类错误）。
/// 词组拼音保留空格，`pinyin_of` 输出时会去掉。
fn parse_luna_phrases(text: &str, word_pinyin: &mut HashMap<Box<str>, Box<str>>) {
    for line in yaml_body(text) {
        let mut it = line.split('\t');
        let (Some(word), Some(py)) = (it.next(), it.next()) else { continue };
        let word = word.trim();
        let py = py.trim();
        if word.chars().count() < 2 || py.is_empty() {
            continue;
        }
        word_pinyin.entry(word.into()).or_insert_with(|| py.into());
    }
}

/// 加载索引（幂等：已加载则直接返回条目数）。
///
/// 返回 `Ok(条目数)` 或 `Err(原因)`。**失败不缓存**：与 `wubi.rs` 同一套经验 ——
/// 新装/刚部署时文件可能还没就位，下次调用要能重试。
pub fn load(user_dir: &str) -> Result<usize, String> {
    {
        let g = slot().lock().map_err(|_| "锁中毒".to_string())?;
        if let Some(idx) = g.as_ref() {
            return Ok(idx.entries.len());
        }
    }

    // 文件布局由本函数负责拼装：调用方（C++）只传 Rime 用户目录。
    //
    // 为什么放在 Rust：词库路径属于「数据源知识」，随数据格式一起演进；
    // 放在 C++ 会让每次调整布局都要重编服务端。这里只依赖一条固定约定
    // （`dict/<name>/<name>.dict.yaml`），换布局只改这一处。
    let base = std::path::Path::new(user_dir);
    let wubi_path = base.join("dict").join("wubi98_ci").join("wubi98_ci.dict.yaml");
    let spell_path = base.join("dict").join("wb_spelling").join("wb_spelling.dict.yaml");

    let wubi_text = fs::read_to_string(&wubi_path)
        .map_err(|e| format!("读五笔词表失败 {}: {e}", wubi_path.display()))?;
    let pinyin_text = fs::read_to_string(&spell_path)
        .map_err(|e| format!("读带调拼音表失败 {}: {e}", spell_path.display()))?;

    let (entries, max_code_len) = parse_wubi(&wubi_text);
    if entries.is_empty() {
        return Err("五笔词表为空".to_string());
    }

    let mut char_pinyin: HashMap<char, Box<str>> = HashMap::new();
    let mut word_pinyin: HashMap<Box<str>, Box<str>> = HashMap::new();
    // 单字：wb_spelling 的带调读音（zhōng）
    parse_pinyin(&pinyin_text, &mut char_pinyin, &mut word_pinyin);
    // 词组：luna_pinyin 的断词读音（无调，zhong guo）。读不到不影响单字。
    if let Some(luna) = luna_path_from(&spell_path.to_string_lossy()) {
        match fs::read_to_string(&luna) {
            Ok(t) => {
                let before = word_pinyin.len();
                parse_luna_phrases(&t, &mut word_pinyin);
                let _ = before;
            }
            Err(_) => { /* 词组源缺失时静默降级为拆字 */ }
        }
    }

    // 前缀索引：每条词挂到它的每个前缀下（含全长），查询时一次哈希命中。
    let mut by_code: HashMap<Box<str>, Vec<u32>> = HashMap::with_capacity(entries.len() * 2);
    for (i, (code, _)) in entries.iter().enumerate() {
        let mut end_bytes: Vec<usize> = Vec::with_capacity(max_code_len);
        for (b, _) in code.char_indices().skip(1) {
            end_bytes.push(b);
        }
        end_bytes.push(code.len());
        for end in end_bytes {
            by_code.entry(code[..end].into()).or_default().push(i as u32);
        }
    }

    let idx = ZhuyinIndex { by_code, entries, char_pinyin, word_pinyin, max_code_len };
    let n = idx.entries.len();
    *slot().lock().map_err(|_| "锁中毒".to_string())? = Some(idx);
    Ok(n)
}

/// 按编码前缀查候选（已剥掉 `~`）。
///
/// 返回顺序即词库顺序；同一编码下通常会同时命中单字与词组，由调用方决定怎么排。
pub fn lookup(code: &str) -> Vec<ZhuyinHit> {
    let Ok(g) = slot().lock() else { return Vec::new() };
    let Some(idx) = g.as_ref() else { return Vec::new() };
    if code.is_empty() {
        return Vec::new();
    }
    let Some(hits) = idx.by_code.get(code) else { return Vec::new() };
    let mut out = Vec::with_capacity(hits.len().min(50));
    for &i in hits.iter().take(50) {
        let (_, word) = &idx.entries[i as usize];
        out.push(ZhuyinHit { text: word.clone(), pinyin: pinyin_of(idx, word) });
    }
    out
}

/// 词语拼音（z 键反查同源）：逐字取**带调**读音，用 `'` 标音节边界。
/// 如「可能」→ `kě'néng`。区别于 `pinyin_of` 优先整词无调拼音：
/// 整词编码行要显示带调、分音节的读音，所以直接用单字带调表拼。
/// 索引未加载或任一字缺读音时返回空串。
pub fn phrase_pinyin(word: &str) -> String {
    let g = match slot().lock() {
        Ok(g) => g,
        Err(_) => return String::new(),
    };
    let Some(idx) = g.as_ref() else {
        return String::new();
    };
    let mut parts: Vec<&str> = Vec::new();
    for ch in word.chars() {
        match idx.char_pinyin.get(&ch) {
            Some(py) => parts.push(py),
            None => return String::new(),
        }
    }
    parts.join("'")
}

/// 已加载的条目数（0 = 未加载）。
pub fn size() -> usize {
    slot().lock()
        .ok()
        .and_then(|g| g.as_ref().map(|i| i.entries.len()))
        .unwrap_or(0)
}

/// 索引是否已加载。
pub fn is_loaded() -> bool {
    slot().lock().map(|g| g.is_some()).unwrap_or(false)
}

/// 最长编码长度（供调用方限制输入）。
pub fn max_code_len() -> usize {
    slot().lock()
        .ok()
        .and_then(|g| g.as_ref().map(|i| i.max_code_len))
        .unwrap_or(4)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mini() -> &'static str {
        "# 五笔词表\n---\nname: t\n...\nkhlg\t中国\nkhlg\t跑车\nkhl\t盅\nwwww\t人\n"
    }

    /// wb_spelling 的真实格式：`字 \t [※字根※,※五笔码※,※带调拼音※,※字符集※]`
    fn mini_py() -> &'static str {
        "# 字根表\n---\nname: p\n...\n\
中\t[※a※,※khk※,※zhōng_zhòng※,※GB2312※]\n\
国\t[※b※,※lgyi※,※guó※,※GB2312※]\n\
盅\t[※c※,※khl※,※zhōng※,※GB2312※]\n\
人\t[※d※,※wwww※,※rén※,※GB2312※]\n"
    }

    #[test]
    fn parses_body_only() {
        let (e, max) = parse_wubi(mini());
        assert_eq!(e.len(), 4, "只应解析 ... 之后的 4 行");
        assert_eq!(max, 4);
    }

    /// 单字读音来自 wb_spelling 的第 3 字段，**带声调**；多音字取第一个。
    #[test]
    fn pinyin_takes_first_tone_reading() {
        let mut cp = HashMap::new();
        let mut wp = HashMap::new();
        parse_pinyin(mini_py(), &mut cp, &mut wp);
        assert_eq!(cp.get(&'中').map(|s| s.as_ref()), Some("zhōng"), "多音字取第一个读音");
        assert_eq!(cp.get(&'国').map(|s| s.as_ref()), Some("guó"));
        assert!(wp.is_empty(), "wb_spelling 只有单字，不产生词组拼音");
    }

    /// 词组若在 luna 里查不到，就拆单字拼：**不留空格**（避免撑宽候选窗）。
    #[test]
    fn pinyin_falls_back_to_syllables() {
        let mut cp = HashMap::new();
        let mut wp = HashMap::new();
        parse_pinyin(mini_py(), &mut cp, &mut wp);
        let idx = ZhuyinIndex {
            by_code: HashMap::new(),
            entries: vec![],
            char_pinyin: cp,
            word_pinyin: wp,
            max_code_len: 4,
        };
        assert_eq!(pinyin_of(&idx, "中国"), "zhōng'guó", "拆字拼接、显式音节边界、带调");
        assert_eq!(pinyin_of(&idx, "跑车"), "", "缺读音时整条留空");
        assert_eq!(pinyin_of(&idx, "人"), "rén");
    }

    /// 词组拼音来自 luna（无调），整词优先于拆字，且输出时去掉空格。
    #[test]
    fn word_pinyin_wins_and_strips_space() {
        let mut wp: HashMap<Box<str>, Box<str>> = HashMap::new();
        wp.insert("中国".into(), "zhong guo".into());
        let idx = ZhuyinIndex {
            by_code: HashMap::new(),
            entries: vec![],
            char_pinyin: HashMap::new(),
            word_pinyin: wp,
            max_code_len: 4,
        };
        assert_eq!(pinyin_of(&idx, "中国"), "zhong'guo");
    }

    /// 2026-12-03：连写拼音必须带显式音节边界，剥离标记后仍是原读音。
    /// 上游已知逐字边界就别让渲染层反猜（keneng 会被贪心切成 ken+eng）。
    #[test]
    fn pinyin_keeps_explicit_syllable_boundary() {
        let mut cp = HashMap::new();
        let mut wp = HashMap::new();
        parse_pinyin(mini_py(), &mut cp, &mut wp);
        let idx = ZhuyinIndex {
            by_code: HashMap::new(),
            entries: vec![],
            char_pinyin: cp,
            word_pinyin: wp,
            max_code_len: 4,
        };
        let s = pinyin_of(&idx, "中国");
        assert_eq!(s, "zhōng'guó", "词组必须带显式边界");
        assert_eq!(s.replace('\'', ""), "zhōngguó", "剥离边界后仍是原连写读音");
        assert_eq!(pinyin_of(&idx, "人"), "rén", "单字不产生边界标记");
    }
}
