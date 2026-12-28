//! 陈桥式「用户语句库」——融入 AI 补全快通道（fix74）。
//!
//! 借鉴智能陈桥语句功能的核心价值，但不复刻它的分号 / 每字第一码 / 句号逗号独立按键体系：
//!
//! * **语句库自动积累**：用户每次上屏的汉字串（3~20 字，按标点切分）自动入库，
//!   持久化到 `%APPDATA%\Rime\chenqiao_sentence.txt`，无需手工造词；
//! * **语句提示**：以上屏前文末尾 2~8 字为前缀，检索曾输入过的整句，给出「后续语句」
//!   作为零延迟联想行，与 `local_assoc` 固定短语表合并后走同一套 AI 补全链路
//!   （数字键上屏、显示稳定器、500ms 节拍、英文态/闲置超时过滤全部自动复用）；
//! * **整句 / 前缀截取**：`Ctrl+.` 取整句、`Ctrl+,` 逐字加长 + 空格取前缀，
//!   语义对齐陈桥「句号取整句、逗号逐字取前一部分」，但只在提示行可见时认领，
//!   绝不抢占中文标点与符号上屏；
//! * **文章库导入**：`import_articles` 可把历史文稿批量纳入语句库（陈桥文章库技术）。
//!
//! 纯标准库实现，无 I/O 热路径：打字时只做内存前缀检索，落盘在每次上屏后执行一次。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// 语句最短 / 最长汉字数（对齐陈桥「三字到二十字左右」）。
pub const MIN_CHARS: usize = 3;
pub const MAX_CHARS: usize = 20;
/// 提示续写的最短 / 最长汉字数（太短是碎片，太长会压过候选窗）。
pub const MIN_HINT_CHARS: usize = 2;
pub const MAX_HINT_CHARS: usize = 12;
/// 语句库容量上限（超出后按「频次 + 时间」淘汰最旧条目）。
pub const MAX_ENTRIES: usize = 4000;
/// 匹配前文的最大尾长。
pub const MAX_PREFIX_CHARS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SentenceEntry {
    pub text: String,
    pub count: u32,
    pub last_ms: u64,
}

impl SentenceEntry {
    /// 排序权重：频次为主，同频次按最近使用时间。
    fn score(&self) -> (u32, u64) {
        (self.count, self.last_ms)
    }
}

#[derive(Clone, Debug)]
pub struct SentenceMemory {
    path: PathBuf,
    entries: HashMap<String, SentenceEntry>,
    dirty: bool,
}

fn now_ms() -> u64 {
    // fix79：统一走 weasel_core::util::now_ms。
    weasel_core::util::now_ms()
}

fn is_han(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c)
}

/// 全汉字串才入库；空串返回 None。
pub fn han_only(s: &str) -> Option<String> {
    let t: String = s.chars().filter(|c| is_han(*c)).collect();
    if t.is_empty() {
        None
    } else {
        Some(t)
    }
}

/// 按非汉字切出 3..=20 字的连续汉字串；超长串按 MAX_CHARS 分块。
pub fn split_chunks(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in text.chars() {
        if is_han(c) {
            cur.push(c);
        } else {
            flush_chunk(&mut cur, &mut out);
        }
    }
    flush_chunk(&mut cur, &mut out);
    out
}

fn flush_chunk(cur: &mut String, out: &mut Vec<String>) {
    let chars: Vec<char> = cur.chars().collect();
    if chars.len() >= MIN_CHARS {
        if chars.len() <= MAX_CHARS {
            out.push(cur.clone());
        } else {
            // 长段落按 MAX_CHARS 分块，不做全量滑窗以免爆炸。
            for piece in chars.chunks(MAX_CHARS) {
                if piece.len() >= MIN_CHARS {
                    out.push(piece.iter().collect());
                }
            }
        }
    }
    cur.clear();
}

impl SentenceMemory {
    pub fn new(path: PathBuf) -> Self {
        let mut mem = Self {
            path,
            entries: HashMap::new(),
            dirty: false,
        };
        mem.load();
        mem
    }

    /// 默认路径：`%APPDATA%\Rime\chenqiao_sentence.txt`。
    pub fn default_path() -> PathBuf {
        let appdata = std::env::var("APPDATA").unwrap_or_default();
        if appdata.is_empty() {
            PathBuf::from("Rime/chenqiao_sentence.txt")
        } else {
            PathBuf::from(appdata).join("Rime").join("chenqiao_sentence.txt")
        }
    }

    pub fn load(&mut self) {
        self.entries.clear();
        let Ok(text) = fs::read_to_string(&self.path) else {
            return;
        };
        let ts = now_ms();
        for line in text.lines() {
            let mut it = line.split('\t');
            let (Some(sent), Some(cnt), Some(ms)) = (it.next(), it.next(), it.next()) else {
                continue;
            };
            let sent = sent.trim();
            if sent.chars().count() < MIN_CHARS || sent.chars().count() > MAX_CHARS {
                continue;
            }
            if !is_han(sent.chars().next().unwrap_or(' ')) {
                continue;
            }
            let count = cnt.trim().parse::<u32>().unwrap_or(1).max(1);
            let last_ms = ms.trim().parse::<u64>().unwrap_or(ts);
            self.entries.insert(
                sent.to_string(),
                SentenceEntry {
                    text: sent.to_string(),
                    count,
                    last_ms,
                },
            );
        }
        self.dirty = false;
    }

    /// 原子落盘（tmp + rename）；无变更直接返回。
    pub fn save(&mut self) -> bool {
        if !self.dirty {
            return true;
        }
        let Some(parent) = self.path.parent() else {
            return false;
        };
        if fs::create_dir_all(parent).is_err() {
            return false;
        }
        let mut lines: Vec<&SentenceEntry> = self.entries.values().collect();
        lines.sort_by(|a, b| b.score().cmp(&a.score()));
        let mut body = String::new();
        for e in lines {
            body.push_str(&format!("{}\t{}\t{}\n", e.text, e.count, e.last_ms));
        }
        let tmp = self.path.with_extension("txt.tmp");
        if fs::write(&tmp, body).is_err() {
            return false;
        }
        if fs::rename(&tmp, &self.path).is_err() {
            let _ = fs::remove_file(&tmp);
            return false;
        }
        self.dirty = false;
        true
    }

    /// 用户上屏文本入库；返回新收录的语句条数（重复上屏仍会累加频次）。
    pub fn ingest(&mut self, text: &str) -> usize {
        let ts = now_ms();
        let mut added = 0;
        for chunk in split_chunks(text) {
            match self.entries.get_mut(&chunk) {
                Some(e) => {
                    e.count = e.count.saturating_add(1);
                    e.last_ms = ts;
                }
                None => {
                    self.entries.insert(
                        chunk.clone(),
                        SentenceEntry {
                            text: chunk,
                            count: 1,
                            last_ms: ts,
                        },
                    );
                    added += 1;
                }
            }
        }
        if self.entries.len() > MAX_ENTRIES {
            let mut all: Vec<(String, (u32, u64))> = self
                .entries
                .iter()
                .map(|(k, e)| (k.clone(), e.score()))
                .collect();
            all.sort_by(|a, b| b.1.cmp(&a.1));
            for (k, _) in all.into_iter().skip(MAX_ENTRIES) {
                self.entries.remove(&k);
            }
        }
        if added > 0 || !self.entries.is_empty() {
            self.dirty = true;
        }
        added
    }

    /// 从文章库目录导入 `.txt` 文稿（陈桥「文章库技术」）。
    pub fn import_articles(&mut self, dir: &Path) -> usize {
        let Ok(rd) = fs::read_dir(dir) else {
            return 0;
        };
        let mut added = 0;
        for item in rd.flatten() {
            let p = item.path();
            if p.extension().and_then(|e| e.to_str()) != Some("txt") {
                continue;
            }
            if let Ok(content) = fs::read_to_string(&p) {
                for line in content.lines() {
                    added += self.ingest(line);
                }
            }
        }
        added
    }

    /// 删除一条提示语句（陈桥「提示语句快捷删除」）。
    pub fn delete(&mut self, text: &str) -> bool {
        let removed = self.entries.remove(text).is_some();
        if removed {
            self.dirty = true;
        }
        removed
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 以上屏前文为前缀，检索语句库并给出「后续语句」提示。
    ///
    /// 例如用户输入过「今天天气真不错」，当屏幕上已有「今天」时，
    /// 返回「天气真不错」供一键上屏（与已上屏前文拼成完整整句）。
    pub fn build_hints(&self, history: &str, top: &[String], limit: usize) -> Vec<String> {
        if limit == 0 || self.entries.is_empty() {
            return Vec::new();
        }
        let tail: String = {
            let hs: Vec<char> = history.chars().filter(|c| is_han(*c)).collect();
            let n = hs.len().min(MAX_PREFIX_CHARS);
            hs[hs.len() - n..].iter().collect()
        };
        if tail.chars().count() < 2 {
            return Vec::new();
        }
        let tail_chars: Vec<char> = tail.chars().collect();
        let mut candidates: Vec<(String, (u32, u64))> = Vec::new();
        // 优先最长前缀匹配，避免短前缀泛化出无关语句。
        for plen in (2..=tail_chars.len()).rev() {
            let prefix: String = tail_chars[tail_chars.len() - plen..].iter().collect();
            for e in self.entries.values() {
                if let Some(rest) = e.text.strip_prefix(&prefix) {
                    let rc = rest.chars().count();
                    if rc < MIN_HINT_CHARS || rc > MAX_HINT_CHARS {
                        continue;
                    }
                    if top.iter().any(|c| c == rest) {
                        continue;
                    }
                    candidates.push((rest.to_string(), e.score()));
                }
            }
            if !candidates.is_empty() {
                break;
            }
        }
        candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let mut out: Vec<String> = Vec::new();
        for (text, _) in candidates {
            if out.len() >= limit {
                break;
            }
            if !out.contains(&text) {
                out.push(text);
            }
        }
        out
    }

    /// 陈桥「逗号逐字加长」：返回整句的前 n 个汉字。
    pub fn take_prefix(sentence: &str, n: usize) -> String {
        sentence.chars().take(n.max(1)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> SentenceMemory {
        SentenceMemory {
            path: PathBuf::from("unused.txt"),
            entries: HashMap::new(),
            dirty: false,
        }
    }

    #[test]
    fn split_chunks_respects_min_max_and_punctuation() {
        let v = split_chunks("今天，天气真不错！我们去公园散步吧。a123");
        // 「今天」仅 2 字，按陈桥语句 3~20 字口径不入句库。
        assert_eq!(v, vec!["天气真不错", "我们去公园散步吧"]);
        assert!(split_chunks("a, 1 !").is_empty());
    }

    #[test]
    fn ingest_dedup_and_count() {
        let mut m = mem();
        assert_eq!(m.ingest("今天天气真不错，我们去公园。"), 2);
        assert_eq!(m.len(), 2);
        assert_eq!(m.ingest("今天天气真不错！"), 0);
        assert_eq!(m.entries.get("今天天气真不错").unwrap().count, 2);
    }

    #[test]
    fn build_hints_returns_suffix_only() {
        let mut m = mem();
        m.ingest("今天天气真不错");
        m.ingest("今天天气有点冷");
        let hints = m.build_hints("今天", &[], 3);
        assert!(hints.contains(&"天气真不错".to_string()));
        assert!(hints.contains(&"天气有点冷".to_string()));
        assert!(hints.iter().all(|h| !h.starts_with("今天")));
    }

    #[test]
    fn build_hints_prefers_longest_prefix() {
        let mut m = mem();
        m.ingest("今天天气真不错");
        m.ingest("天气真适合出门");
        let hints = m.build_hints("今天天气", &[], 3);
        assert_eq!(hints, vec!["真不错"]);
    }

    #[test]
    fn build_hints_excludes_top_and_short_tail() {
        let mut m = mem();
        m.ingest("今天天气真不错");
        assert!(m.build_hints("今天", &["天气真不错".into()], 3).is_empty());
        assert!(m.build_hints("今", &[], 3).is_empty());
    }

    #[test]
    fn take_prefix_and_delete() {
        assert_eq!(SentenceMemory::take_prefix("今天天气真不错", 4), "今天天气");
        let mut m = mem();
        m.ingest("今天天气真不错");
        assert!(m.delete("今天天气真不错"));
        assert!(!m.delete("今天天气真不错"));
        assert!(m.is_empty());
    }

    #[test]
    fn save_and_load_roundtrip() {
        let path = std::env::temp_dir().join(format!("cq_sent_test_{}.txt", now_ms()));
        let mut m = SentenceMemory::new(path.clone());
        m.ingest("今天天气真不错");
        m.ingest("今天天气真不错");
        assert!(m.save());
        let m2 = SentenceMemory::new(path.clone());
        assert_eq!(m2.len(), 1);
        assert_eq!(m2.entries.get("今天天气真不错").unwrap().count, 2);
        let _ = fs::remove_file(&path);
    }
}
