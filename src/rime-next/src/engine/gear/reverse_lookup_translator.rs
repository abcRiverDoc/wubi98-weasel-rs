//! `gear/reverse_lookup_translator.cc`：反查翻译器。
//!
//! 出厂 18 个方案在用，是"输入法里怎么打出不会念的字"的标准答案：打 `` ` ``
//! 进反查模式，再打笔画码 `hspnz`，出「你」，候选右侧注释显示它的拼音 `ni`。
//!
//! # 它同时用两份词典，方向相反
//!
//! | 角色 | 配置键 | 实际文件 | 拿去干什么 |
//! |---|---|---|---|
//! | 正查 | `reverse_lookup/dictionary`（原生写法；本仓库数据改用 `reverse_lookup/schema:`） | `build/stroke.table.bin` | 码 → 字（`hspnz` → 「你」） |
//! | 反查 | `reverse_lookup/target`（默认 `translator`）→ 目标方案的 `translator/dict`（`luna_pinyin`） | `build/luna_pinyin.reverse.bin` | 字 → 码（「你」 → `ni`），填候选注释 |
//!
//! 反查表是编译期从词表建的（`ReverseDb::build`），键是**词面**、值是**码串**，
//! 正好和主词典相反。所以"反查"这个名字是从用户视角起的：用户想从字形查到读音。
//!
//! # 前缀/后缀是给 recognizer 用的
//!
//! 方案里 `prefix: "`"`、`suffix: "'"`，同时 `recognizer/patterns` 里有
//! ``reverse_lookup: "`[a-z]*'?$"``。recognizer 先按这个 pattern 把 `` `hspnz' ``
//! 切成一个独立段并打 `reverse_lookup` 标签，翻译器再削掉前缀后缀拿到 `hspnz`。
//! 所以这两个字段**不能只当装饰**：削不掉就查不到。
//!
//! # 与 C++ 的两处接口差异
//!
//! * **不做 lazy init。** C++ 在首次 `Query` 时 `Initialize()` 才去 `Load()` 词典
//!   （因为引擎构造时可能还没部署完）。LRN 的组件一律在 `registry` 里构造时就打开，
//!   与 `table_translator` / `script_translator` 保持一致。
//! * **排序靠 `quality` 近似。** C++ 的 `ReverseLookupTranslation::Compare` 是对
//!   `Translation` 流做两两比较（"排在所有非补全、非整句候选之后"）。LRN 的菜单是
//!   急切模型，只能用一个常数 `quality` 表达。实际方案里反查段由 recognizer 单独切出、
//!   段内只有本翻译器认领，所以这个近似不会改变可见行为。

use crate::engine::gear::translation::Translation as TranslationTrait;
use std::path::Path;

use serde_json::Value;

use crate::algo::syllabifier::{Syllabifier, SyllableGraph};
use crate::dict::dict_entry_iterator::DictEntryIterator;
use crate::dict::dictionary::Dictionary;
use crate::dict::reverse_lookup_dictionary::ReverseDb;
use crate::dict::vocabulary::DictEntry;
use crate::engine::candidate::Candidate;
use crate::engine::gear::translator::Translator;
use crate::engine::gear::translator_options::TranslatorOptions;
use crate::engine::segmentation::Segment;

/// 反查模式默认挂的段标签（`reverse_lookup/tag` 可改）。
const K_DEFAULT_TAG: &str = "reverse_lookup";
/// 反查表默认取自哪个命名空间的 `dictionary`（`reverse_lookup/target` 可改）。
const K_DEFAULT_TARGET: &str = "translator";
/// 补全模式下的首屏额度（C++ `LookupWords(&iter, code, true, 100, nullptr)`）。
const K_INITIAL_SEARCH_LIMIT: usize = 100;

/// 反查的目标从哪来：**`schema:` 是第一写法（用哪份方案反查）**。
///
/// 方案方言里 `reverse_lookup: schema: <id>` 的意思就是"把输入交给这份方案"，
/// 所以目标方案的**词典和棱镜都归它自己**（2026-10-28 20:0x 起 `prism:` 名一律等于
/// 方案 id：`pinyin.luna` 的棱镜叫 `pinyin.luna`、`zhuyin` 的叫 `zhuyin`）。
/// 这里直接打开 `build/` 里那份已部署的方案，取它的
/// `translator/dict` + `translator/prism`——不再需要调用方写 `prism:`，也不会
/// 因为方案改名（`luna_pinyin` → `pinyin.luna`）就静默掉翻译器（旧行为：棱镜名
/// 缺省按词典名推，C++ `dictionary.cc:439-441`，只在两个名字恰好相同时才对）。
///
/// 兼容：原生 rime 写法 `dictionary:`(+`prism:`) 照旧认 —— `schema:` 缺省时才走它，
/// 行为与 C++ 完全一致。
///
/// 兜底：写了 `schema:` 但 `build/` 里没有那份方案（没部署/没选进清单）→ 把 id
/// 当词典名用（棱镜名同 id），至少不会连带把当前方案的翻译器打掉。
fn resolve_target(
    build_dir: &Path,
    config: &Value,
    ns: &str,
) -> Option<(String, String)> {
    let get = |key: &str| {
        config
            .pointer(&format!("/{ns}/{key}"))
            .and_then(Value::as_str)
    };
    if let Some(schema_id) = get("schema") {
        if let Some((dict, prism)) = crate::engine::schema::Schema::open(build_dir, schema_id)
            .and_then(|schema| schema.first_translator_dict())
        {
            return Some((dict, prism));
        }
        return Some((
            schema_id.to_string(),
            get("prism").unwrap_or(schema_id).to_string(),
        ));
    }
    // 没写 `schema:` 时走原生 rime 写法 `reverse_lookup/dictionary` —— 这是**反查表源**
    // 的键，跟 translator 的词库键 `dict` 不是一回事；Rime-Next 自己的方案一律用 `schema:`。
    let dict = get("dictionary")?;
    Some((dict.to_string(), get("prism").unwrap_or(dict).to_string()))
}

/// 延迟加载词典所需的全部参数（装配期只解析配置，不碰文件）。
#[derive(Clone)]
struct DictSpec {
    build_dir: std::path::PathBuf,
    dict_name: String,
    prism_name: String,
    fallback: Option<(String, String)>,
}

pub struct ReverseLookupTranslator {
    /// 认领哪些段（`segment.HasTag(tag_)`）。
    tag: String,
    /// 正查词典：码 → 字。
    ///
    /// **懒加载**（C++ `ReverseLookupTranslator::Initialize()` 在首次 `Query` 才
    /// `Load()` 词典）。原因很实际：本机 98 五笔的拼音反查词典是 `pinyin_simp`，
    /// 它的 marisa trie 解析要 18.6 MB 私有内存 —— 而这份内存只有用户真打 `z`
    /// 前缀时才用得上。装配期无条件加载等于让所有用户替"少数用拼音反查的人"买单。
    dict: Option<std::sync::Arc<Dictionary>>,
    /// 延迟加载所需的参数：`(build_dir, dict_name, prism_name)`，外加失败回退用的
    /// `(fallback_dict, fallback_prism)`。
    dict_spec: Option<DictSpec>,
    /// 反查表：字 → 码。文件缺失时退化成"不填注释"（`None`），不是致命错误。
    ///
    /// 用 `Arc` 是因为它和 `reverse_lookup_filter` / Lua `ReverseDb` 可能指向
    /// **同一个** `.reverse.bin`：共享一份解析结果，别各解析各的。
    rev_dict: Option<std::sync::Arc<ReverseDb>>,
    /// 复用查询缓冲：非补全模式每次按键都要建音节图，原来每次 `SyllableGraph::default()`
    /// 都是新分配 3 个 `BTreeMap`，打字时是实打实的抖动来源。
    ///
    /// 注意只缓存**图**不缓存 `Syllabifier`：后者持有 `Box<dyn Corrector>`，
    /// 而 `Translator` 要求 `Send + Sync`，那个 trait 对象不是线程安全的。
    /// 切分器本身的构造只是一次小字符串拷贝，留在热路径上无所谓。
    graph: SyllableGraph,
    options: TranslatorOptions,
    prefix: String,
    suffix: String,
    /// 打了反查前缀之后在输入区显示的提示（`〔筆畫〕`）。
    tips: String,
}

impl ReverseLookupTranslator {
    /// `ReverseLookupTranslator::Initialize()`（`reverse_lookup_translator.cc:76-118`）。
    ///
    /// `name_space` 就是组件创建时的命名空间（`Ticket::name_space`）。C++ 里
    /// `if (ticket.name_space == "translator") name_space_ = "reverse_lookup";`
    /// —— 因为 `- reverse_lookup_translator` 这种不带 alias 的写法，命名空间默认
    /// 是组件类型名 `translator`，而反查的配置块一律叫 `reverse_lookup:`。
    pub fn load(config: &Value, name_space: &str, build_dir: &Path) -> Option<Self> {
        let ns = if name_space == "translator" {
            "reverse_lookup"
        } else {
            name_space
        };
        let get = |key: &str| {
            config
                .pointer(&format!("/{ns}/{key}"))
                .and_then(Value::as_str)
        };

        let (dict_name, prism_name) = resolve_target(build_dir, config, ns).or_else(|| {
            eprintln!("[registry] reverse_lookup: resolve_target 失败 (ns={ns})");
            None
        })?;
        // 装配期**不打开词典**：只把参数记下来，等第一次真正需要时再 open。
        // `resolve_target` 已经确认配置里有可用的目标，所以这里不返回 None。
        let dict_spec = Some(DictSpec {
            build_dir: build_dir.to_path_buf(),
            dict_name: dict_name.clone(),
            prism_name: prism_name.clone(),
            fallback: get("dictionary").map(|f| {
                (f.to_string(), get("prism").unwrap_or(f).to_string())
            }),
        });

        let mut options = TranslatorOptions::from_config(config, ns);
        // C++ 的写法值得单独解释：`GetBool(...)` 返回 **false 表示键不存在**，
        // 于是 `if (!GetBool(...)) set_enable_completion(false);` —— 读不到就**强制关**，
        // 覆盖掉 TranslatorOptions 里的默认 true。反查默认不做前缀补全。
        options.enable_completion = config
            .pointer(&format!("/{ns}/enable_completion"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        options.strict_spelling = config
            .pointer(&format!("/{ns}/strict_spelling"))
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let tag = get("tag").unwrap_or(K_DEFAULT_TAG).to_string();
        let prefix = get("prefix").unwrap_or("").to_string();
        let suffix = get("suffix").unwrap_or("").to_string();
        let tips = get("tips").unwrap_or("").to_string();

        // 反查表的目标命名空间：读 `{target}/dict`（默认 `translator/dict`），
        // 也就是"主词典的反查表"。找不到就用正查词典名兜底（stroke 方案里两者同名）。
        let target = get("target").unwrap_or(K_DEFAULT_TARGET);
        let rev_name = config
            .pointer(&format!("/{target}/dict"))
            .and_then(Value::as_str)
            .or_else(|| {
                // 本机 98 五笔的编译产物只写 `translator/dictionary:`，
                // 不能让反查表因此退回 pinyin_simp（注释就变成拼音而非五笔码）。
                config
                    .pointer(&format!("/{target}/dictionary"))
                    .and_then(Value::as_str)
            })
            .map(str::to_string)
            .unwrap_or_else(|| dict_name.clone());
        // `open` 只把文件映进来，`load` 才解析两个 trie —— 少这一步 `lookup` 恒返回
        // `None`，表现为"候选出得来、注释永远是空的"（C++ 侧对应
        // `ReverseLookupDictionary::Load()` 里的 `db_->Load()`）。
        let rev_dict = crate::dict::reverse_lookup_dictionary::open_shared(
            crate::dict::dictionary::bin_resource_path(build_dir, &rev_name, ".reverse"),
        );

        Some(Self {
            tag,
            dict: None,
            dict_spec,
            rev_dict,
            options,
            prefix,
            suffix,
            tips,
            graph: SyllableGraph::default(),
        })
    }

    /// 首次使用时打开正查词典（C++ `Initialize()` 的落点）。
    ///
    /// 返回 `Arc` 而不是 `&Dictionary`，这样调用方不必同时借 `&self` 的其它字段
    /// （热路径上还要复用 `self.graph` 的可变借用）。
    fn ensure_dict(&mut self) -> Option<std::sync::Arc<Dictionary>> {
        if let Some(d) = &self.dict {
            return Some(d.clone());
        }
        let spec = self.dict_spec.clone()?;
        let mut opened = Dictionary::open(&spec.build_dir, &spec.dict_name, &spec.prism_name);
        if opened.is_none()
            && let Some((fallback, prism)) = &spec.fallback
        {
            eprintln!(
                "[registry] reverse_lookup: {} 不可用，回退 dictionary: {fallback}",
                spec.dict_name
            );
            opened = Dictionary::open(&spec.build_dir, fallback, prism);
        }
        let Some(dict) = opened else {
            eprintln!(
                "[registry] reverse_lookup: Dictionary::open 失败 (dict={}, prism={})",
                spec.dict_name, spec.prism_name
            );
            // 别每次按键都重试：清掉 spec，彻底降级为"不认这段"。
            self.dict_spec = None;
            return None;
        };
        let dict = std::sync::Arc::new(dict);
        self.dict = Some(dict.clone());
        Some(dict)
    }

    /// 正查：`code` → 词条。补全模式走前缀扫，否则建音节图取**最远**那一桶。
    ///
    /// 为什么非补全模式要建图而不是直接 `lookup_words`：反查码（笔画 `hspnz`）是
    /// 多音节串，C++ 要确认整串能被切成合法音节且**吃满**（`consumed == code.length()`），
    /// 否则说明输入打错了，宁可不给候选。`lookup_words(code, false, ...)` 的语义不同 ——
    /// 它按"码串在音节边界处"匹配，会把半截码也算命中。
    fn lookup_entries(&mut self, code: &str) -> Vec<DictEntry> {
        if code.is_empty() {
            return Vec::new();
        }
        let Some(dict) = self.ensure_dict() else {
            return Vec::new();
        };
        if self.options.enable_completion {
            let mut iter = DictEntryIterator::new();
            dict.lookup_words(
                &mut iter,
                code,
                true,
                K_INITIAL_SEARCH_LIMIT,
                Some(&self.options.blacklist),
            );
            return iter.collect_entries();
        }
        // 复用缓冲：`reset()` 只 clear 不清空容量，稳态下不再分配 3 个 BTreeMap。
        self.graph.reset();
        let mut syllabifier = Syllabifier::with_options(
            &self.options.delimiters,
            true,
            self.options.strict_spelling,
            None,
        );
        let consumed = syllabifier.build_syllable_graph(code, &dict.prism, &mut self.graph);
        if consumed <= 0 || consumed as usize != code.len() {
            return Vec::new();
        }
        let collector = dict.lookup_from_graph(&self.graph, 0, None, false);
        // `collector->rbegin()`：`end_pos` 最大的那一桶 = 吃掉最多输入的那条路径
        match collector.iter().next_back() {
            Some((end, bucket)) if *end == consumed as usize => bucket.clone(),
            _ => Vec::new(),
        }
    }
}

impl Translator for ReverseLookupTranslator {
    fn query(
        &mut self,
        input: &str,
        segment: &mut Segment,
        _history: &crate::engine::commit_history::CommitHistory,
    ) -> Option<Box<dyn TranslationTrait>> {
        if crate::dbg_on() {
            eprintln!(
                "[dbg_reverse] query input={input:?} tags={:?} want={} start={} end={}",
                segment.tags, self.tag, segment.start, segment.end
            );
        }
        if !segment.tags.iter().any(|t| *t == self.tag) {
            return None;
        }

        // C++ 的 `preedit` 是**完整 input**（含前缀），然后套 preedit_format
        // （`TableTranslation` 构造里 `options_->preedit_formatter().Apply(&preedit_)`）。
        // luna_pinyin 配的是 `xlit/hspnz/一丨丿丶乙/`，所以输入区显示 `` `一丨丿丶乙 ``。
        let mut preedit = input.to_string();
        self.options.format_preedit(&mut preedit);

        let mut start = 0;
        if !self.prefix.is_empty() && input.starts_with(self.prefix.as_str()) {
            start = self.prefix.len();
        }
        let mut code = &input[start..];
        if !self.suffix.is_empty() && code.ends_with(self.suffix.as_str()) {
            code = &code[..code.len() - self.suffix.len()];
        }

        if start > 0 {
            // C++ 在这里 `const_cast<Segment*>(&segment)->prompt = tips_;`
            // —— "usually translators do not modify the segment directly"，
            // 但反查就是要让输入区显示〔筆畫〕，属于明知故犯的例外。
            segment.prompt = self.tips.clone();
        }

        // `start < input.length()`：只打了前缀（`` ` ``）时不出候选。
        if start >= input.len() {
            return None;
        }

        let entries = self.lookup_entries(code);
        if crate::dbg_on() {
            eprintln!(
                "[dbg_reverse] code={code:?} entries={} completion={}",
                entries.len(),
                self.options.enable_completion
            );
            for (i, e) in entries.iter().take(12).enumerate() {
                eprintln!("[dbg_reverse]   [{i}] {:?} w={}", e.text, e.weight);
            }
        }
        if entries.is_empty() {
            return None;
        }

        let end = input.len();
        let mut out = Vec::with_capacity(entries.len());
        for entry in entries {
            // 反查表：字 → 码。命中就用码当注释，没命中退回词条自带的注释
            // （C++：`!tips.empty() ? tips : entry->comment`，注意只对 tips 套
            // `comment_format`，`entry->comment` 原样透出）。
            let mut tips = self
                .rev_dict
                .as_ref()
                .and_then(|rev| rev.lookup(&entry.text))
                .unwrap_or_default();
            if !tips.is_empty() {
                self.options.format_comment(&mut tips);
            }
            let comment = if tips.is_empty() {
                entry.comment.clone()
            } else {
                tips
            };
            // `SimpleCandidate` 不带质量分（默认 0）；C++ 靠 `Compare` 决定与别的
            // 翻译流谁先出，这里只留 `initial_quality` 当可配置偏移。
            let quality = self.options.initial_quality;
            out.push(
                Candidate::new("reverse_lookup", 0, end, entry.text, quality)
                    .with_comment(comment)
                    .with_preedit(preedit.clone()),
            );
        }
        Some(Box::new(crate::engine::gear::translation::VecTranslation::new(out)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::gear::translation::drain_opt;
    use serde_json::json;

    fn build_dir() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("test/e2e/build")
    }

    fn segment_with(tag: &str) -> Segment {
        let mut seg = Segment::new(0, 0);
        seg.tags.push(tag.to_string());
        seg
    }

    fn luna_config() -> Value {
        json!({
            "reverse_lookup": {
                "dictionary": "stroke",
                "enable_completion": true,
                "prefix": "`",
                "suffix": "'",
                "tips": "〔筆畫〕",
                "preedit_format": ["xlit/hspnz/一丨丿丶乙/"]
            },
            "translator": { "dict": "luna_pinyin" }
        })
    }

    #[test]
    fn loads_stroke_dictionary_and_luna_reverse_table() {
        let t = ReverseLookupTranslator::load(&luna_config(), "translator", &build_dir())
            .expect("应能加载");
        assert_eq!(t.tag, "reverse_lookup");
        assert_eq!(t.prefix, "`");
        assert_eq!(t.suffix, "'");
        assert!(t.options.enable_completion, "方案里显式写了 true");
        assert!(t.rev_dict.is_some(), "应读到 luna_pinyin.reverse.bin");
    }

    /// 配置里没写 `enable_completion` → C++ 会**强制关**（覆盖默认 true）。
    #[test]
    fn enable_completion_defaults_to_false_not_true() {
        let config = json!({
            "reverse_lookup": { "dictionary": "stroke" },
            "translator": { "dict": "luna_pinyin" }
        });
        let t = ReverseLookupTranslator::load(&config, "translator", &build_dir()).unwrap();
        assert!(!t.options.enable_completion, "反查默认不做前缀补全");
    }

    #[test]
    fn does_not_claim_segments_without_the_tag() {
        let mut t = ReverseLookupTranslator::load(&luna_config(), "translator", &build_dir())
            .expect("应能加载");
        let mut seg = segment_with("abc");
        assert!(drain_opt(t.query("`hspnz", &mut seg, &crate::engine::commit_history::CommitHistory::new())).is_empty(), "没反查标签就不认领");
    }

    /// 端到端核心断言：`` `h' `` → 笔画「一」（`h` = 橫），注释是它的拼音 `yi`。
    #[test]
    fn reverse_lookup_finds_word_by_stroke_code() {
        let mut t = ReverseLookupTranslator::load(&luna_config(), "translator", &build_dir())
            .expect("应能加载");
        let mut seg = segment_with("reverse_lookup");
        let cands = drain_opt(t.query("`h'", &mut seg, &crate::engine::commit_history::CommitHistory::new()));
        assert!(!cands.is_empty(), "`h' 应出候选");
        let yi = cands.iter().find(|c| c.text == "一").unwrap_or_else(|| {
            panic!(
                "应含「一」，实际：{:?}",
                cands.iter().map(|c| &c.text).take(12).collect::<Vec<_>>()
            )
        });
        assert_eq!(yi.kind, "reverse_lookup");
        assert_eq!(yi.comment, "yi", "「一」的注释应是从反查表取的拼音");
        // prompt 与 preedit 都按 C++ 的规矩来
        assert_eq!(seg.prompt, "〔筆畫〕", "打前缀后要设提示");
        // C++ 的 `preedit` 是**完整 input**（连前缀后缀一起），只把码字过一遍 xlit
        assert_eq!(yi.preedit, "`一'", "preedit 是完整 input 经 xlit 后的结果");
        assert_eq!((yi.start, yi.end), (0, 3), "坐标相对本段（runtime 再加 seg.start）");
    }

    /// 不带后缀也能查（suffix 只在输入真带后缀时削）。
    #[test]
    fn suffix_is_optional() {
        let mut t = ReverseLookupTranslator::load(&luna_config(), "translator", &build_dir())
            .expect("应能加载");
        let mut seg = segment_with("reverse_lookup");
        let cands = drain_opt(t.query("`h", &mut seg, &crate::engine::commit_history::CommitHistory::new()));
        assert!(cands.iter().any(|c| c.text == "一"), "`h 不带后缀也要能出「一」");
    }

    /// 反查目标解析：`schema:` 是方言主写法（用方案反查），`dictionary:` 是原生写法。
    ///
    /// 造一份假的 `build/`（只有编译后的方案 YAML，没有 .bin）来验规则：
    /// `pinyin.luna` 方案里 `translator/prism: pinyin`，所以 `schema: pinyin.luna`
    /// 必须解析成词典 `pinyin.luna` + 棱镜 `pinyin`（旧行为会按词典名推成
    /// `pinyin.luna`，棱镜文件不存在 → 翻译器静默建不出来）。
    #[test]
    fn schema_ref_resolves_target_scheme() {
        let root = std::env::temp_dir().join(format!(
            "lrn-rl-target-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let schema_dir = root.join("pinyin/luna");
        std::fs::create_dir_all(&schema_dir).unwrap();
        std::fs::write(
            schema_dir.join("pinyin.luna.schema.yaml"),
            "schema:\n  schema_id: pinyin.luna\ntranslator:\n  dict: pinyin.luna\n  prism: pinyin\n",
        )
        .unwrap();

        let target = |config: Value| resolve_target(&root, &config, "reverse_lookup");

        // 1) 方言主写法 `schema:`：词典+棱镜都取目标方案自己的
        assert_eq!(
            target(json!({ "reverse_lookup": { "schema": "pinyin.luna" } })),
            Some(("pinyin.luna".to_string(), "pinyin".to_string())),
            "`schema: X` 应解析成 X 方案自己的 translator 词典+棱镜"
        );
        // 2) 原生写法 `dictionary:`：行为与 C++ 完全一致（棱镜缺省 = 词典名）
        assert_eq!(
            target(json!({ "reverse_lookup": { "dictionary": "stroke" } })),
            Some(("stroke".to_string(), "stroke".to_string()))
        );
        assert_eq!(
            target(json!({
                "reverse_lookup": { "dictionary": "luna_pinyin", "prism": "pinyin" }
            })),
            Some(("luna_pinyin".to_string(), "pinyin".to_string()))
        );
        // 3) 写了方案但没部署：兜底把 id 当词典名，不把翻译器搞没
        assert_eq!(
            target(json!({ "reverse_lookup": { "schema": "没部署的方案" } })),
            Some(("没部署的方案".to_string(), "没部署的方案".to_string()))
        );
        // 4) 什么都没写：不是反查
        assert_eq!(target(json!({ "reverse_lookup": { "prefix": "`" } })), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bare_prefix_yields_nothing() {
        let mut t = ReverseLookupTranslator::load(&luna_config(), "translator", &build_dir())
            .expect("应能加载");
        let mut seg = segment_with("reverse_lookup");
        assert!(drain_opt(t.query("`", &mut seg, &crate::engine::commit_history::CommitHistory::new())).is_empty(), "只打前缀不该出候选");
        assert_eq!(seg.prompt, "〔筆畫〕", "但提示照设");
    }
}
