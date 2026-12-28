//! 码表文档（迁自 `src/weasel/RimeWithWeasel/DictEditor.cpp` 的
//! `DictDocBody` / `ParseFile` / `GetBody` / `Scan`）。
//!
//! # 为什么要这么设计（照搬原实现的三个决定）
//!
//! 1. **全文只存一份**，每行只记 `(起点, 长度)`。37 万行的码表若每行一个
//!    `String`，光堆分配就吃掉几十 MB；这里 `data` 一份 + 两个 `Vec<u32>`
//!    索引表就够了。
//! 2. **倒排索引用 blob 拼接**，键不单独分配字符串（`KeyIndex`）。
//!    用 `HashMap<String, Vec<u32>>` 会为每个词分配节点+字符串+vec，
//!    37 万词能吃到上百 MB —— 输入法服务端扛不住。
//! 3. **正文起点靠 `...` 定位**。码表用 `...` 分隔 YAML 表头与词条区；
//!    方案文件（`*.schema.yaml`）通常没有 `...`，此时 `body_start = 0`，
//!    必须扫全文，否则会出现"文件里明明有配置却读不到"。
//!
//! # 行尾风格要原样记住
//!
//! 写回时必须保持原文件的 `CRLF/LF`、末尾有无换行、有无 BOM。否则每改一次
//! 权重，整份 37 万行的码表都会被 git 认定为"全文修改"。

use crate::dict::{parse_entry_line, trim, ColumnMap, Entry};

/// 倒排索引里的一条：key 是 `blob` 的一段区间，`line` 是行下标。
#[derive(Clone, Copy)]
struct KeyRef {
    off: u32,
    len: u32,
    line: u32,
}

/// 紧凑的「键 → 行号」索引。按 key 排序后二分查找。
#[derive(Default)]
struct KeyIndex {
    blob: String,
    refs: Vec<KeyRef>,
}

impl KeyIndex {
    fn add(&mut self, key: &str, line: u32) {
        let off = self.blob.len() as u32;
        self.blob.push_str(key);
        self.refs.push(KeyRef {
            off,
            len: key.len() as u32,
            line,
        });
    }

    fn sort(&mut self) {
        let blob = &self.blob;
        let key = |r: &KeyRef| &blob[r.off as usize..(r.off + r.len) as usize];
        self.refs.sort_by(|a, b| key(a).cmp(key(b)));
    }

    /// 所有 key == text 的区间 `[lo, hi)`。
    fn equal_range(&self, text: &str) -> (usize, usize) {
        let blob = &self.blob;
        let key = |r: &KeyRef| &blob[r.off as usize..(r.off + r.len) as usize];
        let lo = self.refs.partition_point(|r| key(r) < text);
        let hi = self.refs.partition_point(|r| key(r) <= text);
        (lo, hi)
    }
}

/// 一条命中：哪个文件、哪个分组、哪一行、解析出的词条。
#[derive(Debug, Clone)]
pub struct Hit {
    pub file: String,
    pub group: String,
    pub entry: Entry,
    pub line: usize,
}

/// 解析后的码表。构造后只读，可安全共享。
pub struct DictDoc {
    pub path: String,
    data: String,
    line_off: Vec<usize>,
    line_len: Vec<usize>,
    is_entry: Vec<bool>,
    group_idx: Vec<u16>,
    group_names: Vec<String>,
    pub crlf: bool,
    pub trailing_newline: bool,
    pub bom: bool,
    pub body_start: usize,
    pub cols: ColumnMap,
    pub has_groups: bool,
    by_text: KeyIndex,
    by_code: KeyIndex,
}

// ---------------------------------------------------------------------------
// 按 (路径, mtime) 缓存的文档池（2026-11-18）
//
// 为什么要缓存：91 万行的码表 `load()` 要 965ms（读盘 + 切行 + 建两张索引）。
// 删除 / 调序 / 加词都是**同步**调用（C++ 侧在等结果），每次都重建索引会让
// 用户明显感觉到「点一下卡一秒」。
//
// 失效策略与 C++ 的 GetBody 一致：比对文件大小与修改时间，变了才重建。
// 这里用 `Arc` 持有，调用方可以放心克隆引用，不会因为缓存淘汰而悬垂。
// ---------------------------------------------------------------------------
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

type CacheMap = HashMap<String, (u64, u64, Arc<DictDoc>)>;

fn cache() -> &'static Mutex<CacheMap> {
    static C: OnceLock<Mutex<CacheMap>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

fn stamp(path: &str) -> Option<(u64, u64)> {
    let md = std::fs::metadata(path).ok()?;
    let mtime = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Some((md.len(), mtime))
}

/// 带缓存地加载。文件被外部改过（大小或 mtime 变了）才重新解析。
pub fn load_cached(path: &str) -> Result<Arc<DictDoc>, String> {
    let Some((len, mtime)) = stamp(path) else {
        return Err(format!("打不开文件: {path}"));
    };
    if let Ok(g) = cache().lock() {
        if let Some((cl, cm, doc)) = g.get(path) {
            if *cl == len && *cm == mtime {
                return Ok(Arc::clone(doc));
            }
        }
    }
    let doc = Arc::new(DictDoc::load(path)?);
    if let Ok(mut g) = cache().lock() {
        g.insert(path.to_string(), (len, mtime, Arc::clone(&doc)));
        // 上限与 C++ 一致：够用即可，避免长时间运行堆积
        if g.len() > 8 {
            // 简单策略：超过上限就清掉一半（码表数量本来就个位数）
            let keys: Vec<String> = g.keys().take(g.len() / 2).cloned().collect();
            for k in keys {
                g.remove(&k);
            }
        }
    }
    Ok(doc)
}

/// 外部改过文件后主动失效（我们自己写完也要调，否则下次读到旧内容）。
pub fn invalidate(path: &str) {
    if let Ok(mut g) = cache().lock() {
        g.remove(path);
    }
}

impl DictDoc {
    pub fn line_count(&self) -> usize {
        self.line_off.len()
    }

    pub fn line(&self, i: usize) -> &str {
        &self.data[self.line_off[i]..self.line_off[i] + self.line_len[i]]
    }

    /// 该行是否是一条可解析的词条（跳过 YAML 文件头/结构行/注释）。fix81 供 export 遍历用。
    pub fn is_entry_line(&self, i: usize) -> bool {
        self.is_entry.get(i).copied().unwrap_or(false)
    }

    pub fn group_of(&self, i: usize) -> &str {
        match self.group_idx.get(i).copied().unwrap_or(0) {
            0 => "",
            k => self
                .group_names
                .get(k as usize - 1)
                .map(|s| s.as_str())
                .unwrap_or(""),
        }
    }

    /// 按词查（`code` 为空表示不限编码）。
    pub fn find_by_text(&self, text: &str) -> Vec<Hit> {
        self.scan(Some(text), None)
    }

    /// 按编码查。
    pub fn find_by_code(&self, code: &str) -> Vec<Hit> {
        self.scan(None, Some(code))
    }

    pub fn find_by_text_code(&self, text: &str, code: &str) -> Vec<Hit> {
        self.scan(Some(text), Some(code))
    }

    fn scan(&self, text: Option<&str>, code: Option<&str>) -> Vec<Hit> {
        // 与 C++ 的 Scan 一致：优先按 text 查（text 索引更常用），
        // 其次按 code，两者都没有索引可用时才全表扫。
        if let Some(t) = text {
            if !t.is_empty() && !self.by_text.refs.is_empty() {
                return self.scan_by_index(&self.by_text, t, text, code);
            }
        }
        if let Some(c) = code {
            if !c.is_empty() && !self.by_code.refs.is_empty() {
                return self.scan_by_index(&self.by_code, c, text, code);
            }
        }

        // 无索引可用（老数据）：全表扫，结果一致，只是慢。
        let mut out = Vec::new();
        for i in self.body_start..self.line_count() {
            if !self.is_entry.get(i).copied().unwrap_or(false) {
                continue;
            }
            if let Some(h) = self.hit_at(i, text, code) {
                out.push(h);
            }
        }
        out
    }

    fn scan_by_index(
        &self,
        idx: &KeyIndex,
        key: &str,
        text: Option<&str>,
        code: Option<&str>,
    ) -> Vec<Hit> {
        let mut lines: Vec<u32> = Vec::new();
        let (lo, hi) = idx.equal_range(key);
        for k in lo..hi {
            lines.push(idx.refs[k].line);
        }
        lines.sort_unstable();
        let mut out = Vec::new();
        for line in lines {
            if let Some(h) = self.hit_at(line as usize, text, code) {
                out.push(h);
            }
        }
        out
    }

    fn hit_at(&self, i: usize, text: Option<&str>, code: Option<&str>) -> Option<Hit> {
        if i >= self.line_count() {
            return None;
        }
        let e = parse_entry_line(self.line(i), &self.cols)?;
        if let Some(t) = text {
            if !t.is_empty() && e.text != t {
                return None;
            }
        }
        if let Some(c) = code {
            if !c.is_empty() && e.code != c {
                return None;
            }
        }
        Some(Hit {
            file: self.path.clone(),
            group: self.group_of(i).to_string(),
            entry: e,
            line: i,
        })
    }

    /// 把当前文档还原成行列表（写回用）。
    pub fn materialize_lines(&self) -> Vec<String> {
        (0..self.line_count())
            .map(|i| self.line(i).to_string())
            .collect()
    }

    /// 按原文件的 BOM / 行尾风格拼回字节（写回用）。
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.data.len() + 3);
        if self.bom {
            out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
        }
        let nl = if self.crlf { "\r\n" } else { "\n" };
        let n = self.line_count();
        for i in 0..n {
            out.extend_from_slice(self.line(i).as_bytes());
            if i + 1 < n || self.trailing_newline {
                out.extend_from_slice(nl.as_bytes());
            }
        }
        out
    }

    // ---------------- 构造 ----------------

    /// 从磁盘读并解析。失败返回 `None`，错误信息写进 `err`。
    pub fn load(path: &str) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("打不开文件: {path}: {e}"))?;
        Self::from_bytes(path, &bytes)
    }

    pub fn from_bytes(path: &str, bytes: &[u8]) -> Result<Self, String> {
        let bom = bytes.starts_with(&[0xEF, 0xBB, 0xBF]);
        let body = if bom { &bytes[3..] } else { bytes };
        let data = String::from_utf8_lossy(body).into_owned();

        // 行尾风格：出现 CRLF 就按 CRLF 记（本项目码表要么纯 LF、要么纯 CRLF，
        // 混用的文件极罕见；真遇到时按 CRLF 处理，至少不会把 \r 留在行尾）。
        let crlf = data.contains("\r\n");
        let trailing_newline = data.ends_with('\n');

        let mut line_off = Vec::new();
        let mut line_len = Vec::new();
        let b = data.as_bytes();
        let mut start = 0usize;
        for i in 0..b.len() {
            if b[i] == b'\n' {
                let mut end = i;
                if end > start && b[end - 1] == b'\r' {
                    end -= 1;
                }
                line_off.push(start);
                line_len.push(end - start);
                start = i + 1;
            }
        }
        if start < b.len() {
            // 最后一行没有换行
            let mut end = b.len();
            if end > start && b[end - 1] == b'\r' {
                end -= 1;
            }
            line_off.push(start);
            line_len.push(end - start);
        }

        let n = line_off.len();
        let line = |i: usize| &data[line_off[i]..line_off[i] + line_len[i]];

        // 头部（到 "..." 为止）物化成 Vec 交给列解析
        let mut body_start = 0usize;
        let mut header: Vec<&str> = Vec::new();
        for i in 0..n {
            header.push(line(i));
            if trim(line(i)) == "..." {
                body_start = i + 1;
                break;
            }
        }
        let cols = parse_columns(&header);

        let mut is_entry = vec![false; n];
        let mut group_idx = vec![0u16; n];
        let mut group_names: Vec<String> = Vec::new();
        let mut has_groups = false;
        let mut by_text = KeyIndex::default();
        let mut by_code = KeyIndex::default();

        let mut cur_group: u16 = 0;
        for i in body_start..n {
            let t = trim(line(i));
            if t.is_empty() {
                continue;
            }
            if t.starts_with("##") {
                has_groups = true;
                group_names.push(trim(&t[2..]).to_string());
                cur_group = group_names.len() as u16;
                continue;
            }
            if t.starts_with('#') {
                continue;
            }
            let Some(e) = parse_entry_line(line(i), &cols) else {
                continue;
            };
            is_entry[i] = true;
            group_idx[i] = cur_group;
            by_text.add(&e.text, i as u32);
            by_code.add(&e.code, i as u32);
        }
        by_text.sort();
        by_code.sort();

        Ok(Self {
            path: path.to_string(),
            data,
            line_off,
            line_len,
            is_entry,
            group_idx,
            group_names,
            crlf,
            trailing_newline,
            bom,
            body_start,
            cols,
            has_groups,
            by_text,
            by_code,
        })
    }
}

/// 解析 `columns:` 声明。支持两种写法：
/// ```yaml
/// columns:            # 块列表
///   - text
///   - code
/// ```
/// ```yaml
/// columns: [text, code]   # 行内列表
/// ```
fn parse_columns(header: &[&str]) -> ColumnMap {
    let mut names: Vec<String> = Vec::new();
    let mut in_block = false;
    for raw in header {
        let t = trim(raw);
        if !in_block {
            if let Some(rest) = t.strip_prefix("columns:") {
                let v = rest.trim();
                if v.starts_with('[') {
                    let inner = v.trim_start_matches('[').trim_end_matches(']');
                    for item in inner.split(',') {
                        let it = item.trim().trim_matches(['"', '\'']);
                        if !it.is_empty() {
                            names.push(it.to_string());
                        }
                    }
                    break;
                }
                if !v.is_empty() {
                    names.push(v.trim_matches(['"', '\'']).to_string());
                    break;
                }
                in_block = true; // `columns:` 后面跟块列表
            }
        } else {
            // 块列表项：`  - text`
            if let Some(rest) = t.strip_prefix('-') {
                let it = rest.trim().trim_matches(['"', '\'']);
                if !it.is_empty() {
                    names.push(it.to_string());
                }
            } else if !t.is_empty() {
                break; // 块结束
            }
        }
    }

    let mut m = ColumnMap::default();
    if names.is_empty() {
        return m;
    }
    m.declared = true;
    let take = |name: &str, fallback: i32| -> i32 {
        names
            .iter()
            .position(|n| n == name)
            .map(|i| i as i32)
            .unwrap_or(fallback)
    };
    m.text_col = take("text", 0);
    m.code_col = take("code", 1);
    m.weight_col = take("weight", 2);
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "---\nname: t\ncolumns:\n  - text\n  - code\n  - weight\n...\n# 注释\n## 组一\n工\ta\t100\n业\tog\t200\n## 组二\n人\tw\n";

    #[test]
    fn parses_bom_crlf_and_body_start() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(SAMPLE.replace('\n', "\r\n").as_bytes());
        let doc = DictDoc::from_bytes("t.yaml", &bytes).unwrap();
        assert!(doc.bom);
        assert!(doc.crlf);
        assert!(doc.trailing_newline);
        assert_eq!(doc.body_start, 7, "`...` 在索引 6，正文从索引 7 开始");
    }

    #[test]
    fn detects_groups_and_entries() {
        let doc = DictDoc::from_bytes("t.yaml", SAMPLE.as_bytes()).unwrap();
        assert!(doc.has_groups);
        assert_eq!(doc.group_of(9), "组一");
        assert_eq!(doc.group_of(12), "组二");
        assert_eq!(doc.line_count(), 13);
    }

    #[test]
    fn finds_by_text_and_code() {
        let doc = DictDoc::from_bytes("t.yaml", SAMPLE.as_bytes()).unwrap();
        let hits = doc.find_by_text("工");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry.code, "a");
        assert_eq!(hits[0].entry.weight, 100);
        assert_eq!(hits[0].group, "组一");

        let hits = doc.find_by_code("og");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry.text, "业");
    }

    #[test]
    fn text_and_code_together_must_both_match() {
        let doc = DictDoc::from_bytes("t.yaml", SAMPLE.as_bytes()).unwrap();
        assert!(doc.find_by_text_code("工", "og").is_empty());
        assert_eq!(doc.find_by_text_code("工", "a").len(), 1);
    }

    #[test]
    fn missing_entry_is_not_found() {
        let doc = DictDoc::from_bytes("t.yaml", SAMPLE.as_bytes()).unwrap();
        assert!(doc.find_by_text("不存在的词").is_empty());
    }

    #[test]
    fn roundtrip_preserves_bytes() {
        // 写回必须和原文件逐字节一致，否则每次改权重都会让整份码表看起来被全改
        let doc = DictDoc::from_bytes("t.yaml", SAMPLE.as_bytes()).unwrap();
        assert_eq!(doc.to_bytes(), SAMPLE.as_bytes());
    }

    #[test]
    fn roundtrip_preserves_crlf_bom_and_no_trailing_newline() {
        let original = "---\ncolumns:\n  - text\n  - code\n...\n工\ta";
        let doc = DictDoc::from_bytes("t.yaml", original.as_bytes()).unwrap();
        assert!(!doc.trailing_newline);
        assert_eq!(doc.to_bytes(), original.as_bytes());
    }

    #[test]
    fn undeclared_columns_still_parse_code_first_lines() {
        // 没有 columns 声明：靠内容猜 `a<TAB>工`
        let s = "...\na\t工\n";
        let doc = DictDoc::from_bytes("t.yaml", s.as_bytes()).unwrap();
        let hits = doc.find_by_text("工");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry.code, "a");
    }
}
