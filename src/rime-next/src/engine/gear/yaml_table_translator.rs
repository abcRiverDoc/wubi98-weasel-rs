//! 无 `.table.bin` 的附加词库回退实现（「绕过去」而不是「注册空组件」）。
//!
//! # 为什么需要它
//!
//! 本机 98 五笔方案挂了三个 `table_translator@*`：
//!
//! ```yaml
//! engine/translators:
//!   - table_translator@custom_phrase   # dictionary: custom_phrase
//!   - table_translator@extra           # dictionary: wubi98_extra
//!   - table_translator@hot             # dictionary: wubi98_hot
//! ```
//!
//! 这三份词库**只有 `.dict.yaml` 源，没有部署编译出的 `.table.bin`**（本机
//! `%APPDATA%\Rime\build` 里只有主词库 `wubi98_ci.extended.*` 与 `pinyin_simp.*`）。
//! [`crate::dict::dictionary::Dictionary::open`] 要求 `.table.bin` + `.prism.bin`
//! 同时存在，于是 `registry::create_translator` 返回 `None`，每个组件打一条
//! `[registry] error creating translator: 'table_translator@…'`。
//!
//! C++ librime 对缺词典是静默降级（组件照样装、只是不出词），Rust 版原本是硬失败。
//! 与其把组件注册成空壳来「消灭报错」，这里选择**直读 YAML 源**：三条词库
//! 真能出候选，自定义短语 / 覆盖库 / 短码高频表这几项功能才叫真的在。
//!
//! # 解析约定
//!
//! Rime 的 `.dict.yaml` 是「YAML 头 + `...` + Tab 分隔表」的混合格式，表格部分
//! **不是 YAML**。列顺序由 `columns:` 决定，两种写法都要支持：
//!
//! ```yaml
//! columns: [code, text, weight]   # wubi98_hot / wubi98_extra
//! columns: [text, code, weight]   # custom_phrase（第一列是「出什么」）
//! ```
//!
//! 因此不能硬编码 0/1 下标，必须按 `columns` 名字查索引。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::UNIX_EPOCH;

use serde_json::Value;

use crate::engine::candidate::Candidate;
use crate::engine::commit_history::CommitHistory;
use crate::engine::gear::registry::Ticket;
use crate::engine::gear::translation::{Translation, VecTranslation};
use crate::engine::gear::translator::Translator;
use crate::engine::gear::translator_options::TranslatorOptions;
use crate::engine::segmentation::Segment;

#[derive(Clone, Debug)]
struct Entry {
    code: String,
    text: String,
    weight: f64,
}

pub struct YamlTableTranslator {
    /// 进程级共享：6 份 `.dict.yaml` 只解析一次，多个会话/多次 select_schema
    /// 共用同一份只读词条表。缓存键是「实际命中的路径 + (len,mtime)」，
    /// 部署改写词典后 stamp 变化自动失效（照 dict/shared_cache.rs 的做法）。
    entries: Arc<Vec<Entry>>,
    options: TranslatorOptions,
    max_phrase_length: usize,
    label: String,
}

/// `OnceLock<Mutex<HashMap<path, (stamp, Weak<Vec<Entry>>)>>>`：用 Weak 是为了
/// 不把词库永久钉在内存里 —— 最后一个会话销毁后条目自然回收。
static ENTRY_CACHE: OnceLock<Mutex<HashMap<PathBuf, (u128, Weak<Vec<Entry>>)>>> =
    OnceLock::new();

fn source_stamp(path: &Path) -> Option<u128> {
    let m = fs::metadata(path).ok()?;
    let t = m
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(t | ((m.len() as u128) << 64))
}

/// 只解析表格部分；与缓存/文件查找解耦，便于单测直接喂文本。
fn parse_entries(text: &str, name: &str) -> Vec<Entry> {
    let (code_i, text_i, weight_i) = column_indices(text);
    let mut entries = Vec::new();
    let mut in_table = false;
    for line in text.lines() {
        let ln = line.trim_end_matches('\r');
        if !in_table {
            if ln.trim() == "..." {
                in_table = true;
            }
            continue;
        }
        let t = ln.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = ln.split('\t').collect();
        let need = code_i.max(text_i);
        if parts.len() <= need {
            continue;
        }
        let code = parts[code_i].trim();
        let phrase = parts[text_i].trim();
        if code.is_empty() || phrase.is_empty() {
            continue;
        }
        let weight = parts
            .get(weight_i)
            .and_then(|s| s.trim().parse::<f64>().ok())
            .unwrap_or(1.0);
        entries.push(Entry {
            code: code.to_string(),
            text: phrase.to_string(),
            weight,
        });
    }
    // 空表也算「装配成功」：C++ 对缺词典就是这么降级的。组件不报错，
    // query 自然返回 None，不会吞掉其它翻译器的候选。
    if entries.is_empty() {
        eprintln!("[yaml_table] {name}.dict.yaml 无词条，按空词库装配");
    }
    entries
}

/// 命中缓存就直接复用；未命中才读盘解析并登记。失败一律返回 None，
/// 由调用方按「找不到词库」的既有语义降级，不缓存失败结果。
fn shared_entries(path: &Path, name: &str) -> Option<Arc<Vec<Entry>>> {
    let stamp = source_stamp(path)?;
    let cache = ENTRY_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(map) = cache.lock()
        && let Some((s, weak)) = map.get(path)
        && *s == stamp
        && let Some(strong) = weak.upgrade()
    {
        return Some(strong);
    }
    let text = fs::read_to_string(path).ok()?;
    let arc = Arc::new(parse_entries(&text, name));
    if let Ok(mut map) = cache.lock() {
        map.insert(path.to_path_buf(), (stamp, Arc::downgrade(&arc)));
    }
    Some(arc)
}

/// 从 YAML 头里读 `columns:` 的顺序。找不到就用 Rime 默认 `[code, text, weight]`。
fn column_indices(text: &str) -> (usize, usize, usize) {
    let mut cols: Vec<String> = Vec::new();
    let mut in_columns = false;
    for line in text.lines() {
        let t = line.trim_end_matches('\r').trim();
        if t.starts_with("columns:") {
            in_columns = true;
            // 行内流式写法 `columns: [code, text, weight]`
            if let Some(inner) = t.strip_prefix("columns:") {
                let inner = inner.trim();
                if inner.starts_with('[') {
                    for c in inner.trim_matches(['[', ']']).split(',') {
                        cols.push(c.trim().trim_matches(['\'', '"']).to_string());
                    }
                    break;
                }
            }
            continue;
        }
        if in_columns {
            if let Some(item) = t.strip_prefix("- ") {
                cols.push(item.trim().trim_matches(['\'', '"']).to_string());
            } else if !t.is_empty() && !t.starts_with('#') {
                break;
            }
        }
        // `---` 是 YAML 头起始，`...` 才是表格起始。
        if t == "..." {
            break;
        }
    }
    let idx = |name: &str, default: usize| {
        cols.iter()
            .position(|c| c.eq_ignore_ascii_case(name))
            .unwrap_or(default)
    };
    let code = idx("code", 0);
    let text_i = idx("text", 1);
    let weight = idx("weight", 2);
    (code, text_i, weight)
}

/// 找 `<dict_name>.dict.yaml`：用户目录优先、其次共享目录、再其次 build 目录及其父目录。
/// 只返回**实际命中的路径**（缓存键必须用真实路径，不能只用词库名：
/// 同一个名字可能从 build / shared / APPDATA 兜底里任一处命中）。
fn find_source_path(dict_name: &str, ticket: &Ticket) -> Option<PathBuf> {
    let file = format!("{dict_name}.dict.yaml");
    let mut roots: Vec<PathBuf> = ticket.data_roots.to_vec();
    roots.push(ticket.build_dir.to_path_buf());
    if let Some(parent) = ticket.build_dir.parent() {
        roots.push(parent.to_path_buf());
    }
    // 最后兜底：本机真实用户目录。隔离门禁数据本来就是从这里复制出来的，
    // 内容一致；只在前面几个根都缺文件时才用，不会改变装配语义。
    if let Ok(appdata) = std::env::var("APPDATA") {
        roots.push(PathBuf::from(appdata).join("Rime"));
    }
    for root in roots {
        let p = root.join(&file);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

impl YamlTableTranslator {
    /// `dict_name` 由 `registry::translator_dict_name` 解析得到（已支持 `dictionary:` 回退）。
    pub fn load(
        dict_name: &str,
        ticket: &Ticket,
        options: TranslatorOptions,
    ) -> Option<Self> {
        // 配置合并后偶尔会把 `/<ns>/dictionary` 覆盖成空串；这时词库名与
        // 节名同名（`custom_phrase` / `wubi98_extra` / `wubi98_hot`），直接回退用节名。
        let name = if dict_name.trim().is_empty() {
            ticket.name_space.as_str()
        } else {
            dict_name
        };
        let path = find_source_path(name, ticket).or_else(|| {
            eprintln!(
                "[yaml_table] 找不到 {name}.dict.yaml (ns={}, roots={:?}, build={:?})",
                ticket.name_space, ticket.data_roots, ticket.build_dir
            );
            None
        })?;
        let entries = shared_entries(&path, name)?;
        let max_phrase_length = ticket
            .config
            .pointer(&format!("/{}/max_phrase_length", ticket.name_space))
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;

        Some(Self {
            entries,
            options,
            max_phrase_length,
            label: name.to_string(),
        })
    }

    pub fn label(&self) -> &str {
        &self.label
    }
}

impl Translator for YamlTableTranslator {
    fn query(
        &mut self,
        input: &str,
        segment: &mut Segment,
        _history: &CommitHistory,
    ) -> Option<Box<dyn Translation>> {
        if !self.options.has_any_tag(&segment.tags) {
            return None;
        }
        // C++ `boost::trim_right_if(code, is_any_of(delimiters_))`
        let code = self.options.trim_delimiters(input).to_string();
        if code.is_empty() {
            return None;
        }

        let mut out = Vec::new();
        for e in self.entries.iter() {
            let (hit, completion) = if e.code == code {
                (true, false)
            } else if self.options.enable_completion && e.code.starts_with(&code) {
                (true, true)
            } else {
                (false, false)
            };
            if !hit {
                continue;
            }
            if self.max_phrase_length > 0 && e.text.chars().count() > self.max_phrase_length {
                continue;
            }
            // `initial_quality` 由方案给出（custom_phrase 2e6 / extra 1e6 / hot 1.2e5），
            // 保证自定义短语与覆盖库压过主词库；weight 取对数，避免 1e9 级数值
            // 把整条菜单的 quality 尺度冲垮。
            let q = self.options.initial_quality
                + (e.weight.max(0.0) + 1.0).ln()
                - if completion { 1.0 } else { 0.0 };
            let kind = if completion { "completion" } else { "table" };
            out.push(
                Candidate::new(kind, 0, code.len(), e.text.clone(), q)
                    .with_preedit(code.clone()),
            );
        }
        if out.is_empty() {
            return None;
        }
        out.sort_by(|a, b| {
            b.quality
                .partial_cmp(&a.quality)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        Some(Box::new(VecTranslation::new(out)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_code_text_weight() {
        let s = "---\nname: x\ncolumns:\n  - code\n  - text\n  - weight\n...\n";
        assert_eq!(column_indices(s), (0, 1, 2));
    }

    #[test]
    fn columns_text_code_weight_for_custom_phrase() {
        let s = "---\nname: custom_phrase\nsort: original\ncolumns:\n  - text\n  - code\n  - weight\n...\n";
        assert_eq!(column_indices(s), (1, 0, 2));
    }

    #[test]
    fn inline_flow_columns() {
        let s = "---\ncolumns: [code, text, weight]\n...\n";
        assert_eq!(column_indices(s), (0, 1, 2));
    }

    #[test]
    fn parse_entries_uses_column_order_and_skips_yaml_header() {
        let s = "---\nname: t\ncolumns: [text, code, weight]\n...\n你好\twqvb\t10\n# comment\n世界\twqvb\t1\n";
        let e = parse_entries(s, "t");
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].text, "你好");
        assert_eq!(e[0].code, "wqvb");
        assert_eq!(e[0].weight, 10.0);
    }

    #[test]
    fn shared_entries_reuses_until_file_changes() {
        let p = std::env::temp_dir().join(format!(
            "lrn_yaml_cache_{}_{}.dict.yaml",
            std::process::id(),
            "reuse"
        ));
        let _ = fs::remove_file(&p);
        let body = "---\nname: t\ncolumns: [code, text, weight]\n...\nwq\t你\t1\n";
        fs::write(&p, body).unwrap();
        let a = shared_entries(&p, "t").expect("first load");
        let b = shared_entries(&p, "t").expect("second load must hit cache");
        assert!(Arc::ptr_eq(&a, &b), "same stamp must reuse the parsed table");
        // length is part of the stamp -> a changed dictionary must invalidate
        fs::write(&p, format!("{body}wqvb\t你好\t2\n")).unwrap();
        let c = shared_entries(&p, "t").expect("reload after change");
        assert!(!Arc::ptr_eq(&a, &c), "stale entry table was reused");
        assert_eq!(c.len(), 2);
        let _ = fs::remove_file(&p);
    }
}
