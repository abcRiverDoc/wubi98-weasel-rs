//! 98 五笔 Lua 滤镜的原生 Rust 实现（方向 D，2026-11-08）。
//!
//! 逐字复刻 `data/rime.lua::single_char` 与 `data/lua/new_spelling.lua::filter`，
//! 让 `wubi98_ci` 主链路不再依赖这两个外部 Lua 脚本。默认启用；
//! `LRN_NATIVE_FILTER=0` 可显式回落 Lua 做对照，不认识的
//! `lua_filter@*xxx` 一律回落原 Lua 组件，其它方案 / `llm_rerank` /
//! processor / translator 完全不受影响。
//!
//! # 语义对齐要点（改动前务必核对）
//!
//! * `LuaFilter::apply` 把上游候选全量物化后交给 Lua，`rust_candidate_table`
//!   把 `preedit` 置空、丢弃 `entry`；本实现同样归一，否则后续滤镜看到的
//!   候选字段与 Lua 路径不同。
//! * `script_text` 必须补回 `~` / `z` 引导符：`Composition::get_script_text`
//!   会跳过 `phony` 段，复刻 `lua_component.rs:1254-1283`。
//! * `ReverseDb::lookup` 的 `None` 在 Lua 桥里是空串 `""`，脚本全用 `~= ''`
//!   判断；而空串在 Lua 里是 **truthy**，`code_comment and ...` 恒真。
//! * Lua `Candidate(...)` 新建候选：quality=0 / preedit="" / entry=None。
//! * `segment.prompt` 赋值忽略：`Filter::apply` 只拿 `&Context`，且原
//!   `LuaFilter::apply` 本来就没回读 prompt（只有 `LuaTranslator::query` 回读）。
//! * `env.name_space == 'new_for_rvlk'` 恒不成立（本组件是 `spelling`），
//!   该 `cand.type == 'simplifier'` 子分支按不可达处理。

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use serde_json::Value;

use crate::dict::reverse_lookup_dictionary::ReverseDb;
use crate::engine::candidate::Candidate;
use crate::engine::context::Context;
use crate::engine::gear::filter::Filter;
use crate::engine::gear::registry::Ticket;
use crate::engine::gear::translation::{Translation, VecTranslation};

const BORDER_BEGAN: &str = "〔";
const BORDER_END: &str = "〕";
const SPELLING_KEYWORD: &str = "new_spelling";
/// `rime.lua:12` `rv_var` 的全部 value，供 `table.vIn(rv_var, input_text)` 用。
const RV_VALUES: [&str; 8] = ["week", "date", "nl", "time", "jq", "next", "help", "mode"];

/// 默认启用原生滤镜；**只有**显式 `LRN_NATIVE_FILTER=0` 才回落 Lua，
/// 供 A/B 对照与现场排障。进程级只读一次，零热路径开销。
///
/// 2026-11-08 用户口径：只要语义逐字一致就保留 Rust 化（减少外部依赖），
/// 因此交付包必须默认走这条路径，而不是靠用户自己设环境变量。
pub fn native_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("LRN_NATIVE_FILTER").ok().as_deref(),
            Some("0")
        )
    })
}

/// 只接管这几个原生滤镜；返回 `None` 时 `registry::create_filter` 回落 Lua。
pub fn create_native_filter(ticket: &Ticket<'_>) -> Option<Box<dyn Filter + Send + Sync>> {
    match ticket.name_space.as_str() {
        "single_char" => Some(Box::new(NativeSingleChar)),
        "demote_full_single" => Some(Box::new(NativeDemoteFullSingle)),
        ns if ns.starts_with("new_spelling") => Some(Box::new(NativeNewSpelling::load(ticket))),
        _ => None,
    }
}

// ---------------------------------------------------------------- Lua 辅助函数

// 2026-11-10 23:47 五笔98性能实验：
// 剖析（LRN_PROF=1, ROUNDS=5）显示 filters_total=82.2us/键，其中
// lua_filter@new_spelling@spelling 独占 73.1us/键（89%）。该滤镜每键对每个
// 候选反复调用 ReverseDb::lookup，而它是纯查询、(词典,文本) -> 结果在会话内
// 恒定。加一层跨键缓存，所有调用点自动受益。
//   * 2026-11-11 07:02 方案 A：取消「满表整表 clear」。实测
//     perf_cache_saturation_20261111.log 显示旧淘汰会把 P99 从 830us
//     打回 1685us（≈无缓存 1695us）——热点被周期性一起丢掉。
//     key 含 LOOKUP_GEN，组件重新装配时代次递增并清空，不会跨会话累积；
//     真实工作集只有百余条不同候选文本，每条仅短字符串，内存几十 KB。
//   * LRN_WUBI98_CACHE=0 关闭缓存做 A/B；
//     LRN_WUBI98_CACHE_CLEAR=1 (+ LRN_WUBI98_CACHE_MAX=N) 可显式
//     复现旧的整表清空行为，用于同一 DLL 上的对照（默认关闭）。
static LOOKUP_GEN: AtomicUsize = AtomicUsize::new(0);
const LOOKUP_CACHE_MAX: usize = 8192;  // legacy bound, A/B reproduction only

fn lookup_cache_clear_on_full() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        matches!(std::env::var("LRN_WUBI98_CACHE_CLEAR").ok().as_deref(),
                 Some("1"))
    })
}

fn lookup_cache_legacy_max() -> usize {
    static MAX: OnceLock<usize> = OnceLock::new();
    *MAX.get_or_init(|| {
        std::env::var("LRN_WUBI98_CACHE_MAX")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(LOOKUP_CACHE_MAX)
    })
}

thread_local! {
    // 2026-11-11 PROF2 实测：旧键是 (usize, usize, String)，一次命中 598ns ——
    // 大头是 std 默认 SipHash 对短字符串 + 每次 `text.to_string()` 建键。
    // 改成「FNV-1a 文本哈希」当键，命中后**比对原文**防碰撞：
    //   * 命中路径不再分配 String；
    //   * 哈希只遍历十几字节，比 SipHash 快一个量级。
    // 语义不变：值仍然是同一个 ReverseDb 查询结果，碰撞只是多算一次。
    static LOOKUP_CACHE: RefCell<HashMap<(usize, usize, u64), (Box<str>, String)>> =
        RefCell::new(HashMap::new());
}

/// FNV-1a 64：短字符串上比 SipHash 便宜得多，够做缓存键（碰撞由原文比对兜底）。
fn fnv1a(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

fn lookup_cache_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(std::env::var("LRN_WUBI98_CACHE").ok().as_deref(), Some("0"))
    })
}

// ---------------------------------------------------------------------------
// LRN_PROF2：只读分段计时（默认完全关闭，零热路径开销）
//
// 目的：把 `new_spelling` 的 23us/键 拆成「缓存查询 / key 构造 / 滤镜主体」，
// 免得为了 1% 的猜测去改语义敏感代码。只在 `LRN_PROF2=1` 时计时与打印。
// ---------------------------------------------------------------------------
fn prof2_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LRN_PROF2").is_some())
}

static P2_LOOKUP_NS: AtomicU64 = AtomicU64::new(0);
static P2_LOOKUP_N: AtomicU64 = AtomicU64::new(0);
static P2_KEY_NS: AtomicU64 = AtomicU64::new(0);
static P2_APPLY_NS: AtomicU64 = AtomicU64::new(0);
static P2_APPLY_N: AtomicU64 = AtomicU64::new(0);

fn p2_add(counter: &AtomicU64, started: Option<std::time::Instant>) {
    if let Some(t) = started {
        counter.fetch_add(t.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
}

// 2026-11-21 PROF3：把 apply 内部三块分开计时，判断优化该往哪投。
// 默认关闭、零热路径开销（只在入口读一次 env 并缓存）。
fn prof3_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LRN_PROF3").is_some())
}
static P3_TIER_NS: AtomicU64 = AtomicU64::new(0);
static P3_KEEP_NS: AtomicU64 = AtomicU64::new(0);
static P3_CLONE_NS: AtomicU64 = AtomicU64::new(0);
static P3_KEEPCALL_NS: AtomicU64 = AtomicU64::new(0);
static P3_TRI_NS: AtomicU64 = AtomicU64::new(0);
static P3_TRI_N: AtomicU64 = AtomicU64::new(0);
static P3_TRI_HIT: AtomicU64 = AtomicU64::new(0);
static P3_APPLY_N: AtomicU64 = AtomicU64::new(0);

fn lookup(db: &Option<Arc<ReverseDb>>, text: &str) -> String {
    if !prof2_on() {
        return lookup_inner(db, text);
    }
    let t0 = std::time::Instant::now();
    let v = lookup_inner(db, text);
    P2_LOOKUP_NS.fetch_add(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
    P2_LOOKUP_N.fetch_add(1, Ordering::Relaxed);
    v
}

fn lookup_inner(db: &Option<Arc<ReverseDb>>, text: &str) -> String {
    let value = || {
        db.as_ref()
            .and_then(|d| d.lookup(text))
            .unwrap_or_default()
    };
    if !lookup_cache_enabled() {
        return value();
    }
    let generation = LOOKUP_GEN.load(Ordering::Relaxed);
    let id = db.as_ref().map(|a| Arc::as_ptr(a) as usize).unwrap_or(0);
    let key_t0 = if prof2_on() {
        Some(std::time::Instant::now())
    } else {
        None
    };
    let key = (generation, id, fnv1a(text));
    p2_add(&P2_KEY_NS, key_t0);
    // 命中要求「哈希相等 + 原文相等」——碰撞不会给出错误结果，只会多算一次。
    let hit = LOOKUP_CACHE.with(|c| {
        c.borrow()
            .get(&key)
            .filter(|(stored, _)| &**stored == text)
            .map(|(_, v)| v.clone())
    });
    if let Some(v) = hit {
        return v;
    }
    let v = value();
    LOOKUP_CACHE.with(|c| {
        let mut map = c.borrow_mut();
        // Default path (A): never drop hot entries. Whole-table clear survives
        // only behind the explicit A/B switch above.
        if lookup_cache_clear_on_full() &&
           map.len() >= lookup_cache_legacy_max() {
            map.clear();
        }
        map.insert(key, (text.into(), v.clone()));
    });
    v
}

/// `xform`：`[`→〔 `]`→〕 `※`→空格 `_`→空格 `,`→·（顺序执行，不二次替换）。
fn xform(s: &str) -> String {
    s.replace('[', BORDER_BEGAN)
        .replace(']', BORDER_END)
        .replace('※', " ")
        .replace('_', " ")
        .replace(',', "·")
}

fn utf8_chars(s: &str) -> Vec<String> {
    s.chars().map(|c| c.to_string()).collect()
}

fn ascii_letters(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphabetic()).collect()
}

fn take_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn has_ws(s: &str) -> bool {
    s.chars().any(char::is_whitespace)
}

fn collapse_ws(s: &str, repl: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c.is_whitespace() {
            out.push_str(repl);
            while it.peek().map_or(false, |p| p.is_whitespace()) {
                it.next();
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// `spelling:gsub('{(.-)}', '<%1>')`。
fn braces_to_angle(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(st) = rest.find('{') {
        out.push_str(&rest[..st]);
        let after = &rest[st + 1..];
        if let Some(en) = after.find('}') {
            out.push('<');
            out.push_str(&after[..en]);
            out.push('>');
            rest = &after[en + 1..];
        } else {
            out.push_str(&rest[st..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}

#[derive(Clone, Copy)]
enum BracketRepl {
    Fourth,          // '[%4]'
    Second,          // '[%2]'
    Third,           // '%3'
    FirstSecondThird,// '[%1 · %2 · %3]'
    ThirdFirst,      // '[%3 · %1]'
    FirstSecond,     // '[%1 · %2]'
    First,           // '[%1]'
}

fn render_bracket(r: BracketRepl, c1: &str, c2: &str, c3: &str, c4: &str) -> String {
    match r {
        BracketRepl::Fourth => format!("[{c4}]"),
        BracketRepl::Second => format!("[{c2}]"),
        BracketRepl::Third => c3.to_string(),
        BracketRepl::FirstSecondThird => format!("[{c1} · {c2} · {c3}]"),
        BracketRepl::ThirdFirst => format!("[{c3} · {c1}]"),
        BracketRepl::FirstSecond => format!("[{c1} · {c2}]"),
        BracketRepl::First => format!("[{c1}]"),
    }
}

/// 复刻 `%[(.-),(.-),(.-),(.-)%]` + 各种替换模板的**全局** gsub。
/// 四个 `(.-)` 依次是最短匹配，等价于按前 3 个逗号切分、第 4 段吃到 `]`。
/// 段数不足 4 时 Lua 模式不匹配，原块保留。
fn gsub4(s: &str, repl: BracketRepl) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    loop {
        let Some(st) = rest.find('[') else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..st]);
        let after = &rest[st + 1..];
        let Some(en) = after.find(']') else {
            out.push_str(&rest[st..]);
            break;
        };
        let inner = &after[..en];
        let mut p = inner.splitn(4, ',');
        let c1 = p.next().unwrap_or("");
        let c2 = p.next();
        let c3 = p.next();
        let c4 = p.next();
        match (c2, c3, c4) {
            (Some(c2), Some(c3), Some(c4)) => {
                out.push_str(&render_bracket(repl, c1, c2, c3, c4));
            }
            _ => {
                out.push('[');
                out.push_str(inner);
                out.push(']');
            }
        }
        rest = &after[en + 1..];
    }
    out
}

/// 复刻 `'%[(.-),.+%]'` → `'[%1]'`（`.+` 贪婪，吃到最后一个 `]`）。
fn gsub_first(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    loop {
        let Some(st) = rest.find('[') else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..st]);
        let after = &rest[st + 1..];
        let Some(en) = after.rfind(']') else {
            out.push_str(&rest[st..]);
            break;
        };
        let inner = &after[..en];
        let head = inner.split(',').next().unwrap_or(inner);
        out.push('[');
        out.push_str(head);
        out.push(']');
        rest = &after[en + 1..];
    }
    out
}

/// `parse_spll`：`string.gsub(str, ',.*', '')` 再去掉开头 `[`。
fn parse_spll(s: &str) -> String {
    let head = s.split(',').next().unwrap_or(s);
    head.strip_prefix('[').unwrap_or(head).to_string()
}

/// `parse_encode`：gsub 取 `%2` 后去掉开头 `[`（结尾 `]` 按 Lua 行为保留）。
fn parse_encode(s: &str) -> String {
    let replaced = gsub4(s, BracketRepl::Second);
    replaced
        .strip_prefix('[')
        .unwrap_or(&replaced)
        .to_string()
}

/// `subspelling(str, first, last)`：`{...}` 视作一个单元，其余按 UTF-8 字符拆，
/// 取 1-based 闭区间拼接。
fn subspelling(s: &str, first: usize, last: usize) -> String {
    let spaced = s.replace('{', " {").replace('}', "} ");
    let mut parts: Vec<String> = Vec::new();
    for seg in spaced.split_whitespace() {
        if seg.starts_with('{') && seg.ends_with('}') && seg.chars().count() > 2 {
            parts.push(seg.to_string());
        } else {
            for ch in seg.chars() {
                parts.push(ch.to_string());
            }
        }
    }
    if first == 0 || first > parts.len() {
        return String::new();
    }
    let hi = last.min(parts.len());
    if first > hi {
        return String::new();
    }
    parts[first - 1..hi].concat()
}

/// `spell_phrase`：逐字反查后按字数组装编码提示。
fn spell_phrase(s: &str, spll: &Option<Arc<ReverseDb>>) -> String {
    let chars = utf8_chars(s);
    let n = chars.len();
    if n < 2 {
        return String::new();
    }
    let picked: Vec<String> = if n == 2 || n == 3 {
        chars.clone()
    } else {
        vec![
            chars[0].clone(),
            chars[1].clone(),
            chars[2].clone(),
            chars[n - 1].clone(),
        ]
    };
    let results: Vec<String> = picked.iter().map(|c| lookup(spll, c)).collect();
    if results.iter().any(|r| r.is_empty()) {
        return String::new();
    }
    let sp: Vec<String> = results.iter().map(|r| parse_spll(r)).collect();
    let sup = "◇";
    match n {
        2 => format!(
            "{}{}{}{}",
            subspelling(&format!("{}{}", sp[0], sup), 2, 2),
            subspelling(&format!("{}{}", sp[0], sup), 4, 4),
            subspelling(&format!("{}{}", sp[1], sup), 2, 2),
            subspelling(&format!("{}{}", sp[1], sup), 4, 4),
        ),
        3 => format!(
            "{}{}{}{}",
            subspelling(&sp[0], 2, 2),
            subspelling(&sp[1], 2, 2),
            subspelling(&format!("{}{}", sp[2], sup), 2, 2),
            subspelling(&format!("{}{}", sp[2], sup), 4, 4),
        ),
        _ => format!(
            "{}{}{}{}",
            subspelling(&sp[0], 2, 2),
            subspelling(&sp[1], 2, 2),
            subspelling(&sp[2], 2, 2),
            subspelling(&sp[3], 2, 2),
        ),
    }
}

/// `get_en_code`：把反查编码压成纯 ASCII 字母再按字数截取。
fn get_en_code(s: &str, spll: &Option<Arc<ReverseDb>>) -> String {
    let chars = utf8_chars(s);
    let n = chars.len();
    if n == 0 {
        return String::new();
    }
    let picked: Vec<String> = if n == 1 || n == 2 || n == 3 {
        chars.clone()
    } else {
        vec![
            chars[0].clone(),
            chars[1].clone(),
            chars[2].clone(),
            chars[n - 1].clone(),
        ]
    };
    let results: Vec<String> = picked.iter().map(|c| lookup(spll, c)).collect();
    if results.iter().any(|r| r.is_empty()) {
        return String::new();
    }
    let sp: Vec<String> = results
        .iter()
        .map(|r| ascii_letters(&parse_encode(r)))
        .collect();
    match n {
        1 => sp[0].clone(),
        2 => format!("{}{}", take_chars(&sp[0], 2), take_chars(&sp[1], 2)),
        3 => format!(
            "{}{}{}",
            take_chars(&sp[0], 1),
            take_chars(&sp[1], 1),
            take_chars(&sp[2], 2)
        ),
        _ => format!(
            "{}{}{}{}",
            take_chars(&sp[0], 1),
            take_chars(&sp[1], 1),
            take_chars(&sp[2], 1),
            take_chars(&sp[3], 1)
        ),
    }
}

/// `get_tricomment`：单字给拼音/编码注释，多字给拆字 + 编码。
fn get_tricomment(
    text: &str,
    hide_pinyin: bool,
    spll: &Option<Arc<ReverseDb>>,
    code: &Option<Arc<ReverseDb>>,
) -> String {
    if text.chars().count() == 1 {
        let raw = lookup(spll, text);
        if !raw.is_empty() {
            return if hide_pinyin {
                xform(&gsub_first(&raw))
            } else {
                xform(&gsub4(&raw, BracketRepl::FirstSecondThird))
            };
        }
    } else {
        let spelling = spell_phrase(text, spll);
        if !spelling.is_empty() {
            let spelling = braces_to_angle(&spelling);
            let code_raw = lookup(code, text);
            if !code_raw.is_empty() {
                let mut words: Vec<String> =
                    code_raw.split_whitespace().map(str::to_string).collect();
                // Lua `table.sort` 按 `i:len()`（字节）升序，且不稳定；Rust
                // 稳定排序在同长时可能给出不同顺序，由 A/B 快照实测把关。
                words.sort_by_key(|w| w.len());
                return format!(
                    "{BORDER_BEGAN} {spelling} · {} {BORDER_END}",
                    words.join(" ")
                );
            }
            return format!("{BORDER_BEGAN} {spelling} {BORDER_END}");
        }
    }
    String::new()
}

// ---------------------------------------------------------------------------
// GB2312 全集位图（一级3755+二级3008=6763字，2026-11-21 性能优化）
//
// wb_spelling 词源里 6763 条 GB2312 标记与 Python 的标准 gb2312 编码
// 可编码的 6763 字**逐字完全一致**（双向差集为 0，已验证）。原实现每个新汉字
// 首次出现都要查 125 MB 反查库 + gsub4 + xform（LRN_PROF2 实测 5.9us/字，
// 12 键累计 29 次 = 170us，占 keepcall 的 85%）。改用静态位图后 O(1) 命中，
// 零查库、零分配、零锁。范围与 L1 位图相同 U+4E00..U+9FFF。
const GB2312_ALL_BITS: [u8; 2624] = [
    0x8b,0x7f,0x7b,0x7f,0xb4,0x3d,0x55,0xef,0xa8,0xfb,0x5d,0xf3,0x43,0x02,0x0b,0x40,
    0x40,0xfb,0x3e,0x8d,0xf7,0x7b,0x2c,0x8c,0xff,0x6e,0xfa,0xe3,0x3a,0x1d,0xed,0xa8,
    0x02,0xe6,0x83,0xcf,0xf5,0x8c,0x55,0x35,0x48,0xe0,0xab,0xff,0xb9,0x92,0x59,0xd8,
    0x18,0xab,0x92,0x28,0xe9,0xd7,0x20,0x80,0x38,0xc4,0x83,0xf5,0x4a,0xe7,0x0a,0x45,
    0x00,0xb0,0x14,0x97,0x62,0x77,0x00,0x54,0x88,0xd1,0x20,0x14,0x20,0x10,0xc0,0xc8,
    0x21,0x21,0x00,0x00,0xa8,0x13,0x04,0x0c,0x00,0x80,0x40,0x04,0xc0,0x70,0x28,0x08,
    0xc0,0x08,0x04,0x00,0x02,0x00,0x00,0x80,0x7b,0x2b,0x72,0x14,0x24,0x79,0xfb,0x3b,
    0x27,0x33,0xe4,0x1a,0x35,0x98,0xef,0x38,0xd1,0x9a,0x02,0x28,0x13,0xa8,0x69,0xbf,
    0xcf,0x65,0xc6,0x2f,0x11,0x6b,0xc9,0xaf,0x0f,0x34,0x53,0x50,0xa2,0x86,0x04,0xa0,
    0x06,0x01,0x09,0xe8,0x0f,0x3f,0x0e,0xc0,0x88,0x0a,0x45,0x81,0x10,0x00,0x01,0xc6,
    0x61,0xa1,0xe1,0x26,0x4b,0x44,0x00,0xce,0xaa,0xc7,0xee,0xd4,0xdf,0xca,0xbb,0x85,
    0x74,0x3a,0x20,0xa5,0x6c,0x43,0x40,0x88,0x06,0x3f,0xd2,0x8b,0x79,0xff,0xef,0x3b,
    0x5a,0xf7,0xef,0xe8,0xcb,0xfb,0x36,0x5b,0x49,0x0d,0xfd,0x1b,0x54,0x01,0xee,0x39,
    0x55,0xd8,0x75,0x2e,0xd8,0xbf,0x1a,0xa9,0xd7,0xf3,0xbf,0xf6,0xe0,0x67,0x0c,0xb4,
    0xc2,0x82,0x13,0x08,0x9d,0xd4,0x8b,0xd0,0x5a,0x06,0x61,0x10,0xf2,0x74,0xe0,0x59,
    0x9f,0x8f,0x12,0xb3,0x80,0x00,0xaa,0x6a,0x30,0x32,0x5e,0xb0,0x7a,0x9d,0xac,0x60,
    0x03,0xd3,0x00,0xc9,0x98,0x30,0x56,0x8a,0x00,0x70,0x90,0x13,0x14,0x1f,0x42,0x18,
    0x60,0xc0,0x08,0x00,0x08,0x80,0x80,0x10,0x00,0x04,0x90,0xec,0x17,0x28,0x33,0xe6,
    0x58,0x07,0x00,0x90,0x08,0xf7,0x09,0x4e,0x85,0xf4,0x83,0xfc,0x53,0xaf,0xc8,0x18,
    0x7c,0x18,0x0c,0x08,0xdf,0x6a,0x14,0x01,0x0c,0xc8,0x34,0xa7,0x11,0xa0,0x10,0x27,
    0xc5,0x28,0x22,0x42,0x13,0x04,0x21,0x00,0x10,0x30,0x12,0x41,0x20,0x18,0x00,0x40,
    0x2b,0x02,0x0c,0xc6,0x00,0x03,0x00,0x10,0x22,0x00,0x22,0x00,0x10,0x58,0x49,0x02,
    0x94,0xa0,0x70,0x96,0xb0,0xee,0x92,0x17,0x96,0xcb,0xf2,0x05,0x25,0x00,0x58,0x23,
    0xde,0x25,0xcc,0x42,0x38,0xcf,0x04,0x4a,0x40,0x0c,0x9f,0x35,0x28,0x11,0x00,0x8a,
    0xfa,0x13,0x0a,0x91,0x29,0x02,0x56,0x10,0x41,0x06,0x20,0x04,0x84,0x04,0xf0,0x84,
    0x00,0x00,0x04,0x0c,0x00,0x04,0x2c,0x41,0x06,0x12,0x54,0x11,0x4b,0x0a,0x02,0x00,
    0x00,0x02,0xc0,0x00,0x00,0x00,0x94,0x00,0x01,0x00,0xbb,0xbf,0x7c,0x16,0x2b,0x24,
    0xbb,0x9b,0xa8,0x7f,0x7f,0x0c,0x79,0xe3,0xf4,0x10,0x0d,0xe0,0x32,0x41,0x01,0x9f,
    0x52,0x86,0x72,0x35,0xb4,0x10,0x12,0xff,0x27,0xcf,0x23,0x42,0x6b,0xc0,0x02,0x86,
    0x06,0x31,0xd3,0x1f,0x0c,0x3a,0xaa,0xa1,0x12,0x08,0x04,0x02,0x72,0x25,0x01,0x08,
    0xcc,0x40,0x50,0x48,0xd0,0x62,0x10,0x60,0x80,0x1c,0x00,0x29,0x00,0x9a,0x10,0x00,
    0x04,0x00,0x00,0x22,0x00,0x00,0x80,0x00,0x20,0x20,0x00,0x68,0xe6,0xcb,0x9e,0x60,
    0x6e,0x91,0x73,0x3f,0xc0,0x60,0x82,0x39,0x34,0x10,0x30,0x48,0x06,0x00,0x5c,0xbd,
    0xd1,0x8c,0xfb,0xd6,0xe1,0x20,0xe8,0x43,0x00,0x06,0x4e,0x08,0x00,0x05,0xd0,0xc4,
    0x1f,0x8d,0xaa,0x89,0xe1,0xa6,0x02,0x16,0x01,0x00,0xed,0x21,0x56,0x36,0x8b,0x1a,
    0xb7,0x1f,0xa5,0x13,0x02,0x65,0xa0,0x30,0x78,0xb2,0xc7,0x23,0x93,0x6c,0x22,0xe9,
    0x7f,0xe4,0x74,0x3a,0xe3,0x8f,0x20,0x98,0x0e,0x28,0x25,0x26,0x9c,0xbf,0x49,0xbf,
    0x18,0x32,0x54,0xac,0x49,0xb9,0x16,0x19,0x60,0x0c,0x22,0xb5,0xc1,0xfb,0x59,0x06,
    0x43,0xe3,0x20,0x84,0xd9,0x08,0x00,0x80,0x00,0x55,0x22,0x20,0x84,0x01,0xa1,0x00,
    0x00,0x48,0x10,0x20,0x80,0x13,0x80,0x40,0x04,0x0d,0x16,0x00,0x40,0x00,0x20,0x80,
    0x40,0xfd,0xe7,0x8d,0x36,0x54,0x98,0xe0,0x8b,0x7b,0x1e,0x09,0xc8,0xfe,0x49,0xd2,
    0x11,0x06,0xee,0x8d,0x37,0x19,0x22,0xba,0xf4,0x77,0xdd,0x9f,0xec,0xf3,0xda,0xf0,
    0x86,0x43,0x42,0xec,0x3f,0x8d,0x04,0x26,0x6c,0xfa,0x21,0xc0,0x8e,0x62,0xc2,0x0c,
    0x85,0xd7,0x45,0x01,0xad,0x77,0x99,0x55,0x50,0xe2,0x45,0x40,0x0b,0x26,0x54,0xa1,
    0x27,0x98,0x19,0x58,0x43,0x34,0x10,0xa4,0xf2,0x05,0x14,0x41,0x80,0x22,0x00,0x07,
    0xb4,0x00,0x66,0x42,0x10,0x72,0xa1,0x15,0x25,0x60,0x85,0x41,0x54,0x00,0x00,0x00,
    0x01,0x02,0x04,0x01,0x20,0xc8,0x70,0xcb,0x20,0x93,0x62,0x6a,0x4c,0x18,0x95,0x00,
    0x80,0x18,0x8b,0x9a,0xb2,0xaa,0x01,0x32,0x7a,0xd8,0xc4,0x00,0xe5,0xf3,0xc3,0x04,
    0x4d,0xd4,0x38,0xa2,0xa1,0xa1,0x72,0x50,0x0a,0x98,0xfc,0x84,0x52,0xc1,0xd1,0x44,
    0x94,0x10,0xc2,0x20,0x80,0x41,0x10,0x42,0x00,0x00,0x00,0x3a,0x40,0x02,0x9d,0xd2,
    0x01,0x2f,0xb1,0xa8,0x40,0xbd,0x32,0x24,0x4d,0xd3,0x4b,0xd0,0x23,0xa7,0xad,0xd0,
    0x92,0x0a,0xa1,0x75,0xac,0xad,0xe9,0x01,0x1a,0x80,0x1f,0x77,0x25,0x92,0x1b,0xa0,
    0xa1,0xdf,0xca,0x20,0x02,0x06,0x8c,0x73,0x7f,0x57,0x3b,0x00,0xff,0x0b,0xd0,0x00,
    0x6a,0x80,0x88,0x00,0xc4,0xa1,0x29,0x00,0x05,0x2a,0x24,0x05,0x09,0x40,0x23,0x16,
    0x22,0x68,0x05,0x80,0x11,0x20,0x11,0xa2,0x04,0x00,0x90,0x64,0x49,0x48,0x82,0x13,
    0xd5,0x23,0x30,0x19,0x80,0x29,0x92,0x08,0x02,0x54,0x11,0x88,0x01,0x20,0x04,0xa0,
    0x00,0x04,0x80,0x81,0x02,0x85,0x22,0x60,0x90,0x00,0x01,0x0b,0x22,0x00,0x02,0x12,
    0x11,0x40,0x83,0x00,0x01,0x1a,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,
    0x00,0x00,0x00,0x00,0x9f,0x00,0x84,0x46,0xc8,0x12,0x00,0x02,0xfc,0x04,0x00,0x1a,
    0xde,0x2e,0x4c,0x0c,0x02,0x04,0xb8,0x80,0x26,0xa8,0xfc,0x0a,0x02,0x8c,0x28,0x22,
    0xe0,0xa0,0x7b,0x8f,0xd6,0xc7,0x35,0x21,0xc7,0x06,0xb1,0xf8,0x13,0x07,0x55,0x62,
    0x6e,0x93,0x19,0x8a,0xfa,0x6e,0x0e,0xfb,0x30,0x16,0xf9,0x48,0x2f,0xcd,0xeb,0x7d,
    0x92,0x58,0x84,0x4e,0xa0,0x4c,0x2e,0x7a,0xea,0xed,0x1e,0x56,0x49,0xc6,0x90,0x11,
    0x24,0x53,0x3a,0xe8,0xdb,0xcf,0x24,0x81,0xf1,0x18,0x42,0x63,0x53,0x58,0x8a,0x1a,
    0x20,0x74,0xd3,0x24,0x3b,0xaa,0x14,0x05,0x18,0x60,0x58,0x89,0x00,0x48,0x00,0xc0,
    0x68,0x82,0x01,0x91,0xa4,0x84,0xd6,0x2c,0x86,0x88,0xba,0xc4,0x77,0x03,0x10,0x02,
    0x44,0x82,0x38,0x00,0x11,0xae,0x4a,0x40,0xc0,0x28,0x00,0x51,0x44,0x60,0x14,0x15,
    0x10,0x73,0x00,0x10,0x82,0x00,0x48,0x02,0x05,0x02,0x06,0x40,0x03,0xc0,0x00,0x00,
    0x00,0x00,0x02,0x0c,0x08,0x00,0x20,0x02,0x00,0x90,0x00,0x40,0x00,0xb8,0x61,0xd1,
    0x21,0x46,0x74,0x32,0x00,0xf8,0x8a,0x3b,0x0f,0x05,0x00,0x8b,0xd0,0xbb,0x80,0x22,
    0x00,0x06,0x69,0x07,0x40,0x80,0x43,0x00,0x20,0x54,0x00,0x50,0xd0,0x41,0x0c,0x25,
    0x10,0x84,0x10,0x83,0x01,0x11,0x28,0x02,0x08,0x40,0x30,0x00,0xa1,0x40,0x00,0x02,
    0x40,0x00,0x00,0x20,0x00,0x15,0xe3,0xab,0x80,0x31,0x44,0xaa,0xc6,0xc2,0x24,0xc6,
    0x13,0xac,0x04,0x80,0x00,0xb0,0xd1,0x03,0x1e,0x61,0x85,0x42,0x03,0xf3,0x9f,0x1d,
    0x0a,0x44,0xe8,0x78,0x26,0x5e,0x92,0xc3,0x00,0x20,0x85,0x00,0x01,0xb0,0x00,0x40,
    0x90,0x4a,0x42,0x88,0x04,0xca,0x8d,0x0c,0x05,0xa7,0x03,0x42,0xa1,0x22,0x04,0x00,
    0x68,0x86,0x01,0x0c,0x64,0x55,0x79,0x10,0x02,0x00,0xa0,0xde,0x00,0x20,0xc1,0x40,
    0x8b,0x48,0x01,0x50,0x80,0x03,0x00,0x04,0x00,0x00,0x04,0x50,0x5d,0xc0,0xd0,0x80,
    0x10,0xa0,0x0a,0x97,0x20,0xbb,0xaf,0x4d,0x21,0xd9,0x10,0x1e,0x60,0x04,0x14,0x83,
    0x48,0x88,0xd6,0xa6,0x3b,0xd8,0x3f,0x73,0xbc,0x27,0x74,0x49,0xdc,0x0d,0x13,0x92,
    0x2b,0x14,0xa1,0x8b,0x75,0x2e,0x39,0xd1,0x09,0x30,0x50,0x50,0x08,0x88,0x00,0x69,
    0xd4,0x49,0x4a,0x02,0x10,0x40,0x16,0x80,0x64,0xe5,0xd7,0x89,0x20,0xc0,0x16,0x53,
    0x92,0x2b,0x00,0x86,0x45,0xa3,0xe0,0x15,0x8b,0x00,0x03,0x0c,0x6e,0x19,0x00,0xe2,
    0x31,0x70,0x06,0x80,0xa5,0x16,0x29,0xa8,0x00,0x20,0x80,0x18,0xac,0x7a,0x48,0xe1,
    0x07,0x32,0xd6,0xb5,0xe8,0x32,0x91,0x5f,0xa1,0x50,0xe5,0x20,0x00,0x7c,0x80,0x10,
    0x80,0x72,0x8a,0x9d,0xaa,0x00,0x1f,0x42,0x22,0x0e,0x31,0x02,0x00,0x11,0x94,0x04,
    0x22,0x00,0x08,0x40,0x10,0x00,0x10,0x5c,0x43,0x03,0xc8,0xfc,0xa5,0xa1,0x80,0x05,
    0x33,0x84,0x00,0x04,0x80,0x00,0x08,0x6e,0x4b,0x2a,0x26,0x81,0xd8,0xaa,0x01,0x29,
    0x4d,0x68,0x90,0x44,0x09,0x00,0x88,0xba,0x40,0x00,0x82,0x00,0x00,0x00,0xd1,0x87,
    0x5b,0x21,0xe6,0xb1,0x61,0x31,0x08,0x80,0x00,0x08,0x40,0xc2,0x69,0xa0,0x00,0xa6,
    0x58,0x8d,0x32,0x4a,0x71,0x5d,0x0a,0x55,0xa0,0x9a,0x57,0x2d,0x05,0x40,0xa6,0x4a,
    0x21,0x20,0xb1,0x30,0xc6,0x3f,0x12,0x01,0xc2,0x10,0x0a,0x26,0x62,0x44,0x82,0x50,
    0x80,0x98,0x40,0x80,0xc0,0x04,0x00,0x81,0x03,0x20,0x00,0x00,0x00,0x00,0x18,0x38,
    0x00,0x02,0xa6,0xf1,0x34,0x44,0x0e,0x72,0xa2,0x35,0xe0,0x92,0x01,0x81,0x00,0x09,
    0x00,0x04,0x00,0x00,0x85,0x88,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x40,0x80,0x00,
    0x00,0x00,0x00,0x00,0x40,0x40,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,
    0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x08,0x82,0x00,0x00,0x00,0x00,0x00,0x00,0x00,
    0x04,0x00,0x00,0x88,0xff,0xbf,0xef,0xe7,0xff,0xff,0xbf,0xff,0xef,0xef,0xff,0xfd,
    0xff,0xfb,0xfe,0xbf,0xff,0xff,0x7f,0x05,0x34,0x00,0xb3,0x85,0x06,0x47,0x16,0x42,
    0x02,0x54,0x10,0xe4,0x92,0x80,0x05,0xb3,0x22,0x54,0x30,0x81,0x63,0x42,0x0b,0x18,
    0x7b,0x38,0xf5,0x13,0xe5,0x07,0xea,0xa9,0x4c,0x3c,0x14,0x05,0x00,0x06,0x02,0x80,
    0xd9,0x1a,0x48,0xbd,0x37,0xee,0x96,0xf4,0x5f,0x70,0xc0,0x7e,0xb2,0xbf,0x5f,0x35,
    0x44,0xe6,0x5f,0x45,0x00,0x90,0x46,0x41,0x40,0x1d,0x3b,0x06,0xa1,0x62,0x13,0xfe,
    0x05,0x85,0x02,0x39,0x48,0x05,0x08,0x0c,0x4f,0x14,0x00,0x00,0x88,0x34,0x18,0x58,
    0x77,0x30,0x15,0xd8,0x0e,0xbd,0xfb,0x4b,0x90,0x8a,0x00,0x85,0x00,0xc1,0x1d,0xe6,
    0x14,0xed,0x86,0xb3,0x72,0xff,0x9b,0x63,0x92,0xfd,0xbe,0xd9,0x7b,0x88,0x92,0x0a,
    0xfe,0xd3,0xb2,0x1c,0x80,0xb9,0x7a,0x17,0xc9,0x82,0x17,0xdc,0xfb,0xff,0x80,0x39,
    0x60,0x42,0x0c,0x59,0x01,0x0f,0xdf,0x37,0xa3,0x94,0x50,0xb1,0x23,0x06,0x07,0x23,
    0x5a,0xf8,0x02,0x31,0xf0,0x01,0x02,0x31,0x40,0x00,0x82,0x1e,0x0a,0x3a,0x6a,0x05,
    0x84,0x5b,0x80,0x12,0x02,0x80,0x14,0xa7,0x12,0x26,0x4b,0xa0,0x69,0x10,0x01,0x90,
    0x00,0x10,0x8a,0x84,0x02,0x18,0x80,0x3f,0x08,0x07,0x40,0x42,0x10,0x01,0x14,0x4e,
    0xb0,0x80,0x00,0x18,0x10,0xc5,0x81,0x02,0x02,0x82,0x29,0x10,0x10,0x02,0x00,0x88,
    0x20,0x00,0x42,0x00,0x80,0x02,0x00,0x11,0x00,0xe0,0x13,0x44,0x04,0x58,0x02,0xfe,
    0x07,0x3c,0x28,0x30,0x98,0x97,0x73,0x04,0xd1,0xce,0x13,0xcb,0x10,0x62,0x1f,0x43,
    0x8d,0x27,0xac,0x55,0x2e,0x42,0x92,0xc8,0x80,0x53,0x88,0x02,0x39,0x40,0x51,0x78,
    0x2c,0x29,0x88,0x80,0x00,0xb9,0x28,0x24,0x41,0x0c,0x0e,0x08,0x21,0x44,0x00,0x42,
    0x08,0x04,0x68,0x08,0x06,0x00,0x04,0x12,0x31,0x30,0x90,0x02,0x3e,0x5b,0x85,0xe0,
    0x36,0x29,0x44,0x10,0x14,0x28,0x82,0x10,0x66,0x42,0x34,0x83,0x3c,0x01,0x1b,0x53,
    0x04,0x04,0x0d,0x0e,0x22,0x0c,0x51,0x00,0x12,0x00,0x00,0xc0,0x40,0x00,0x00,0x88,
    0x4a,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0xf6,0xdf,0x47,0x54,0x68,0x88,0x08,0x00,
    0x81,0x00,0x00,0x00,0x00,0x00,0x00,0x40,0x00,0x01,0x00,0x00,0x00,0x00,0x00,0x02,
    0x00,0x06,0x08,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,
    0x80,0x00,0x00,0x00,0x40,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x40,0x10,0x00,0x00,
    0x00,0x00,0x00,0x00,0xff,0xef,0xfd,0xf7,0x7f,0xff,0xfe,0xff,0xff,0xfb,0xff,0xff,
    0xff,0xfd,0xff,0xbf,0xff,0xff,0xff,0x00,0xc2,0x12,0x20,0x04,0x06,0x0c,0x08,0x07,
    0x24,0x16,0x10,0x01,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,
    0x00,0x00,0x00,0xe0,0xfe,0xff,0xff,0xff,0xff,0xff,0x79,0x7f,0xdf,0x28,0xf9,0x00,
    0x32,0x0c,0x12,0x80,0x08,0x00,0x3a,0xd5,0x58,0xd8,0xc2,0xec,0x18,0x9d,0xa8,0x2f,
    0x20,0x96,0x10,0xe0,0x0c,0xd6,0x22,0x26,0x97,0x0f,0x06,0x02,0x40,0xb2,0x55,0x90,
    0xa2,0x80,0x11,0x50,0x00,0x98,0x04,0x04,0x00,0x40,0x00,0x00,0x00,0x00,0x00,0x00,
    0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0xc0,0xfb,0xff,0xff,
    0xfe,0xef,0xfb,0xdf,0x08,0x0b,0x43,0x62,0xb6,0x41,0x3b,0xfb,0x74,0x6f,0x89,0x23,
    0x7f,0xae,0xd7,0xec,0x47,0xe0,0x60,0x59,0x96,0xa0,0x8f,0x09,0x2c,0x61,0x30,0xa0,
    0x0d,0x09,0xaa,0x2a,0x4e,0xd4,0x7b,0x4f,0xb2,0xc4,0x8b,0x38,0xc6,0xa9,0x10,0x61,
    0x14,0x00,0x00,0x42,0x0c,0x80,0x02,0x02,0x48,0xfe,0x85,0x64,0x3e,0xd6,0xf7,0xe3,
    0xa0,0x3a,0x07,0x0c,0x0c,0xe4,0x30,0x04,0x80,0xf6,0x02,0x10,0x00,0x00,0x00,0x00,
    0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x10,0x00,
    0x00,0x40,0x00,0x00,0x00,0x40,0x00,0x00,0x00,0x01,0x00,0x00,0x00,0x00,0x00,0x00,
    0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x40,0x00,0x00,0x00,0x00,0x00,0x04,0x00,0x00,
    0x00,0x80,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x04,0x40,0x00,0x00,0x00,0x00,0x00,
    0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x40,0x00,0x00,0x00,0x00,0x00,0x08,0x00,0x00,
    0xe0,0xff,0xbd,0xfe,0xff,0xff,0xff,0xff,0x7f,0x7f,0xe7,0xfb,0xbf,0xff,0xff,0xf7,
    0xff,0xff,0xff,0xef,0x7e,0xff,0xf7,0xdf,0xf7,0xf6,0xdf,0xfb,0xfe,0xbf,0x4f,0x80,
    0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0xef,0xff,0x7f,
    0x7f,0xff,0xf7,0xb6,0x06,0x44,0x7e,0xb8,0xf5,0x3b,0x31,0x88,0x96,0x17,0xf4,0x00,
    0x60,0xa9,0x91,0x13,0x80,0x00,0x49,0x72,0xf3,0xf2,0x24,0x00,0x01,0x87,0xc8,0x42,
    0xd3,0xe3,0x48,0x50,0x00,0x24,0x05,0x43,0x00,0x00,0x4c,0x4a,0x27,0x02,0x58,0x10,
    0x20,0x28,0x16,0x01,0x09,0xa8,0x14,0x00,0x00,0x00,0x00,0x00,0xc0,0x3e,0x68,0x00,
    0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0xe0,0xff,
    0xff,0xb7,0xdb,0xfd,0xf7,0x00,0x00,0x00,0x00,0x40,0x2e,0xc7,0x80,0x01,0x00,0x00,
    0x00,0x20,0x01,0x00,0x00,0x40,0x00,0x00,0x00,0x00,0x30,0x00,0xa8,0xff,0xf7,0xb4,
    0xf3,0xad,0xff,0x03,0x20,0x01,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,
    0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0xf0,0xfb,0xff,
    0xf7,0x9d,0xcf,0xfd,0xbf,0x01,0xc3,0x15,0x27,0x18,0x0a,0x81,0x42,0xa8,0x00,0x0a,
    0x08,0x81,0x08,0x80,0x08,0x80,0x04,0x18,0xbe,0xa3,0x12,0x00,0x00,0x00,0x00,0x00,
    0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,
    0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x90,
    0xe6,0x69,0x37,0xdc,0xff,0x6b,0xff,0x3d,0xf8,0xfc,0xf9,0xf3,0x04,0x00,0x00,0x00,
    0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,
    0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,
    0x00,0x00,0x00,0x80,0x6f,0xbf,0xee,0xe7,0xfe,0xdf,0xa2,0x5d,0xd8,0x3f,0x0b,0xc0,
    0x84,0x09,0x0c,0xa0,0x40,0x00,0x10,0x69,0x10,0xe2,0x12,0xb9,0xa5,0x86,0x00,0x5a,
    0x00,0x68,0x89,0x02,0x05,0x90,0x80,0x6a,0x10,0x00,0x03,0x00,0x00,0x00,0x00,0x80,
    0xf9,0x1f,0x00,0x8e,0x01,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,
];

// ---------------------------------------------------------------------------
// GB2312 一级字集（2026-11-18，P0-1 三级分档用）
//
// 背景：`wb_spelling.dict.yaml` 的字符集标注只有 `GB2312` / `GBK` 两档，
// 分不出「一级常用 3755」与「二级次常用 3008」。要按 lyyIme 那样做三级排序
// （一级 > 二级 > 生僻），必须自带一级字表。
//
// 这里存成位图：覆盖 U+4E00..U+9FFF（GB2312 汉字全部落在这一段），
// 每码点 1 bit，共 2624 字节 —— 比「2611 个区间对」的写法（约 21KB）小得多，
// 查找也是 O(1)。
//
// 数据由 `bench/gen_gb2312_l1.py` 从 GB2312 区位表（区 16-55）生成，
// 已断言数量恰为 3755（GB2312-80 一级汉字标准数量）。改数据请重跑该脚本。
// ---------------------------------------------------------------------------
const GB2312_LEVEL1_BASE: u32 = 0x4E00;
const GB2312_LEVEL1_END: u32 = 0x9FFF;

const GB2312_L1_BITS: [u8; 2624] = [
    139, 111, 90, 63, 180, 44, 21, 111, 40, 251, 93, 227, 67, 0, 11, 64, 64, 219, 54, 12, 246, 123, 4, 132,
    227, 108, 250, 131, 56, 20, 197, 168, 2, 228, 131, 199, 81, 132, 81, 21, 72, 224, 43, 26, 9, 146, 9, 128,
    16, 41, 128, 40, 233, 195, 32, 128, 24, 132, 129, 97, 2, 226, 2, 4, 0, 32, 20, 135, 66, 4, 0, 84,
    128, 128, 0, 20, 32, 0, 192, 128, 33, 33, 0, 0, 8, 17, 4, 8, 0, 128, 0, 4, 128, 0, 40, 8,
    0, 0, 4, 0, 2, 0, 0, 128, 122, 43, 18, 20, 36, 57, 251, 59, 33, 51, 164, 26, 17, 144, 237, 8,
    81, 154, 2, 40, 19, 160, 73, 175, 203, 4, 134, 47, 17, 75, 193, 47, 14, 36, 83, 0, 160, 134, 4, 128,
    0, 1, 0, 232, 11, 15, 14, 128, 136, 10, 4, 129, 16, 0, 0, 196, 97, 1, 192, 34, 11, 4, 0, 142,
    138, 199, 238, 84, 151, 136, 187, 129, 116, 26, 32, 133, 68, 3, 0, 136, 6, 63, 210, 11, 121, 252, 205, 19,
    26, 247, 171, 232, 193, 251, 50, 91, 65, 5, 33, 25, 4, 1, 40, 57, 65, 216, 101, 2, 0, 145, 10, 33,
    211, 99, 130, 128, 96, 103, 4, 20, 194, 2, 1, 0, 16, 208, 2, 64, 88, 4, 0, 0, 114, 68, 0, 17,
    149, 6, 0, 49, 128, 0, 136, 8, 32, 0, 8, 16, 10, 0, 0, 32, 0, 66, 0, 9, 0, 0, 86, 136,
    0, 64, 0, 0, 0, 21, 64, 0, 0, 192, 0, 0, 8, 0, 128, 16, 0, 4, 0, 76, 21, 32, 19, 100,
    72, 1, 0, 128, 8, 33, 1, 68, 129, 228, 131, 236, 83, 132, 128, 0, 28, 8, 4, 8, 76, 72, 0, 0,
    12, 72, 16, 128, 1, 0, 0, 6, 68, 0, 34, 0, 18, 4, 33, 0, 0, 16, 18, 65, 0, 8, 0, 0,
    40, 0, 12, 194, 0, 3, 0, 0, 2, 0, 32, 0, 16, 88, 73, 2, 144, 160, 96, 148, 128, 206, 146, 7,
    144, 203, 210, 0, 37, 0, 88, 35, 212, 5, 76, 2, 32, 65, 0, 10, 64, 8, 27, 20, 32, 17, 0, 136,
    154, 0, 0, 145, 33, 2, 66, 0, 64, 2, 0, 4, 0, 4, 80, 128, 0, 0, 4, 4, 0, 0, 8, 0,
    6, 18, 0, 0, 2, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 177, 179, 88, 6, 33, 36,
    170, 155, 128, 127, 95, 12, 121, 226, 244, 16, 13, 224, 34, 1, 0, 159, 82, 134, 82, 37, 144, 0, 2, 247,
    39, 207, 34, 64, 35, 128, 2, 130, 6, 0, 144, 8, 0, 34, 8, 129, 0, 0, 0, 2, 66, 37, 1, 8,
    128, 64, 80, 0, 0, 34, 0, 0, 0, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 32, 0, 96, 230, 75, 158, 64, 110, 17, 97, 61, 192, 96, 0, 33, 36, 16, 32, 0, 4, 0, 92, 185,
    208, 132, 185, 214, 192, 32, 192, 1, 0, 6, 72, 0, 0, 0, 192, 4, 29, 132, 168, 137, 225, 128, 2, 6,
    0, 0, 44, 32, 84, 54, 3, 26, 51, 13, 133, 1, 2, 68, 128, 32, 104, 48, 128, 3, 129, 8, 34, 168,
    7, 64, 116, 48, 161, 133, 0, 8, 8, 40, 37, 0, 20, 187, 73, 144, 16, 34, 16, 128, 73, 145, 4, 17,
    32, 12, 34, 144, 193, 235, 73, 6, 2, 131, 0, 132, 144, 0, 0, 128, 0, 81, 34, 0, 132, 1, 129, 0,
    0, 72, 0, 0, 0, 1, 0, 64, 4, 5, 4, 0, 64, 0, 0, 0, 0, 245, 71, 5, 0, 68, 152, 128,
    131, 104, 30, 9, 200, 250, 73, 210, 17, 6, 238, 13, 55, 25, 34, 178, 244, 115, 93, 155, 236, 179, 154, 240,
    134, 66, 66, 236, 59, 141, 0, 36, 100, 242, 33, 192, 142, 64, 192, 8, 133, 147, 69, 1, 173, 7, 136, 5,
    0, 162, 69, 0, 10, 38, 16, 32, 39, 128, 25, 80, 0, 52, 0, 36, 208, 5, 16, 1, 128, 2, 0, 3,
    164, 0, 38, 64, 16, 114, 33, 16, 36, 96, 4, 64, 64, 0, 0, 0, 1, 0, 4, 1, 0, 136, 64, 202,
    32, 145, 66, 106, 76, 16, 149, 0, 128, 24, 130, 146, 178, 162, 1, 34, 34, 136, 128, 0, 229, 51, 194, 4,
    68, 208, 24, 128, 161, 161, 0, 80, 8, 24, 44, 4, 80, 193, 81, 68, 132, 0, 194, 0, 0, 64, 16, 0,
    0, 0, 0, 34, 0, 0, 29, 210, 1, 43, 144, 168, 0, 189, 50, 36, 77, 194, 67, 144, 35, 161, 1, 192,
    18, 2, 161, 52, 12, 140, 192, 0, 16, 128, 31, 80, 33, 144, 26, 128, 160, 137, 202, 0, 2, 4, 128, 51,
    108, 17, 27, 0, 40, 3, 64, 0, 98, 0, 128, 0, 196, 161, 9, 0, 1, 42, 36, 5, 1, 64, 34, 4,
    32, 96, 4, 0, 0, 32, 1, 160, 0, 0, 16, 68, 0, 0, 128, 16, 68, 0, 16, 16, 0, 1, 144, 0,
    0, 0, 1, 8, 0, 0, 0, 32, 0, 4, 0, 128, 2, 4, 2, 0, 128, 0, 0, 2, 2, 0, 2, 0,
    17, 0, 0, 0, 0, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 143, 0, 4, 68,
    128, 18, 0, 0, 252, 4, 0, 26, 72, 14, 64, 0, 0, 0, 176, 128, 34, 168, 244, 10, 2, 136, 0, 0,
    0, 128, 90, 136, 196, 193, 17, 1, 135, 2, 161, 232, 19, 4, 5, 98, 14, 131, 0, 138, 242, 76, 8, 251,
    48, 22, 32, 72, 46, 5, 41, 56, 2, 8, 132, 72, 32, 4, 6, 120, 226, 76, 10, 6, 64, 70, 144, 1,
    36, 83, 32, 168, 218, 135, 36, 1, 81, 24, 66, 1, 18, 88, 138, 10, 32, 36, 145, 32, 27, 162, 16, 5,
    8, 32, 64, 9, 0, 0, 0, 192, 40, 2, 1, 16, 4, 132, 64, 4, 130, 8, 26, 68, 114, 3, 16, 0,
    68, 128, 24, 0, 1, 8, 10, 64, 0, 32, 0, 81, 64, 96, 0, 0, 16, 65, 0, 16, 2, 0, 8, 0,
    1, 0, 4, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 16, 0, 0, 0, 168, 97, 209,
    0, 70, 52, 2, 0, 240, 8, 51, 14, 1, 0, 139, 208, 186, 128, 34, 0, 6, 32, 6, 64, 0, 65, 0,
    0, 80, 0, 64, 144, 64, 0, 32, 16, 132, 16, 130, 0, 16, 0, 0, 8, 64, 32, 0, 32, 0, 0, 0,
    64, 0, 0, 0, 0, 20, 226, 35, 128, 17, 0, 138, 134, 2, 36, 6, 3, 4, 0, 0, 0, 144, 64, 2,
    20, 1, 129, 66, 3, 112, 3, 17, 0, 64, 64, 24, 0, 78, 16, 192, 0, 0, 0, 0, 0, 32, 0, 0,
    144, 10, 64, 8, 0, 138, 5, 8, 0, 36, 1, 0, 1, 32, 0, 0, 104, 2, 1, 0, 4, 0, 120, 16,
    0, 0, 0, 196, 0, 0, 65, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 16, 92, 64, 192, 0,
    16, 0, 0, 149, 32, 43, 175, 9, 32, 144, 16, 18, 96, 4, 16, 1, 64, 128, 130, 134, 50, 200, 36, 114,
    160, 7, 52, 73, 4, 4, 17, 2, 2, 0, 0, 128, 80, 14, 16, 1, 0, 16, 0, 0, 8, 0, 0, 105,
    212, 8, 66, 0, 0, 64, 2, 128, 100, 197, 215, 137, 0, 192, 20, 81, 2, 10, 0, 128, 1, 131, 192, 20,
    3, 0, 0, 8, 74, 24, 0, 2, 48, 64, 4, 0, 160, 22, 8, 8, 0, 0, 128, 8, 44, 106, 8, 224,
    6, 48, 84, 4, 128, 0, 145, 65, 33, 0, 36, 32, 0, 88, 128, 16, 0, 114, 130, 129, 128, 0, 27, 64,
    34, 12, 33, 0, 0, 1, 128, 4, 2, 0, 0, 0, 0, 0, 0, 84, 2, 1, 64, 224, 32, 33, 128, 1,
    18, 128, 0, 0, 0, 0, 0, 106, 75, 42, 6, 129, 208, 130, 1, 41, 1, 104, 128, 4, 1, 0, 8, 184,
    64, 0, 128, 0, 0, 0, 208, 132, 26, 32, 198, 177, 32, 0, 0, 128, 0, 8, 64, 194, 41, 160, 0, 130,
    64, 8, 18, 8, 64, 17, 0, 20, 0, 138, 87, 8, 0, 0, 128, 66, 1, 32, 176, 0, 2, 34, 2, 0,
    192, 0, 8, 2, 2, 64, 130, 0, 128, 0, 0, 0, 128, 0, 0, 128, 0, 32, 0, 0, 0, 0, 8, 40,
    0, 2, 164, 129, 48, 68, 10, 66, 0, 4, 96, 146, 1, 128, 0, 8, 0, 4, 0, 0, 133, 136, 0, 0,
    0, 0, 0, 0, 0, 64, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0, 213, 156, 238, 167,
    248, 229, 46, 247, 236, 38, 185, 177, 113, 66, 120, 37, 1, 67, 16, 5, 0, 0, 163, 4, 4, 70, 4, 0,
    0, 84, 16, 68, 18, 0, 0, 34, 34, 16, 16, 129, 1, 0, 3, 24, 43, 48, 161, 3, 0, 4, 72, 169,
    4, 28, 16, 5, 0, 4, 0, 0, 216, 26, 64, 45, 55, 198, 4, 196, 75, 80, 64, 84, 2, 128, 73, 37,
    68, 134, 75, 4, 0, 128, 2, 65, 64, 12, 51, 0, 32, 64, 1, 206, 1, 132, 0, 57, 0, 1, 8, 0,
    77, 0, 0, 0, 8, 36, 24, 24, 97, 48, 20, 208, 0, 20, 227, 2, 128, 0, 0, 1, 0, 128, 13, 68,
    4, 40, 4, 48, 96, 176, 10, 34, 128, 160, 146, 200, 96, 136, 2, 2, 62, 64, 0, 0, 128, 25, 96, 3,
    64, 2, 21, 4, 154, 136, 128, 0, 64, 66, 0, 0, 0, 8, 134, 34, 128, 148, 0, 16, 1, 2, 6, 0,
    16, 112, 0, 32, 176, 1, 0, 32, 0, 0, 128, 8, 10, 24, 34, 0, 4, 8, 0, 18, 0, 0, 4, 1,
    16, 2, 66, 160, 0, 16, 0, 0, 0, 0, 138, 4, 2, 24, 128, 48, 0, 6, 0, 0, 0, 0, 16, 64,
    16, 0, 0, 8, 0, 132, 0, 0, 0, 130, 33, 0, 16, 2, 0, 8, 0, 0, 2, 0, 0, 0, 0, 1,
    0, 192, 3, 68, 0, 8, 2, 98, 7, 20, 32, 16, 16, 0, 0, 0, 193, 12, 16, 10, 16, 64, 1, 66,
    5, 0, 164, 17, 2, 0, 0, 0, 128, 66, 128, 0, 0, 0, 80, 0, 0, 32, 0, 128, 0, 0, 0, 4,
    0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 32, 0, 4, 0, 0, 0, 33, 48, 144, 2, 42, 25, 129, 0,
    18, 40, 68, 16, 0, 40, 2, 0, 38, 0, 48, 2, 16, 0, 24, 3, 4, 0, 5, 0, 32, 4, 0, 0,
    16, 0, 0, 128, 0, 0, 0, 128, 66, 0, 0, 0, 0, 0, 0, 0, 118, 3, 4, 0, 72, 0, 0, 0,
    1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 6, 8, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 64, 16, 0, 0,
    0, 0, 0, 0, 62, 235, 77, 247, 115, 55, 162, 108, 238, 184, 182, 109, 106, 109, 137, 20, 92, 51, 147, 0,
    66, 16, 0, 0, 6, 12, 0, 6, 0, 18, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 224, 254, 255, 179, 215, 30, 220, 81, 77, 95, 8, 241, 0, 34, 12, 0, 128, 8, 0, 24, 64,
    8, 24, 2, 160, 0, 133, 40, 4, 0, 148, 0, 64, 4, 6, 0, 0, 16, 9, 0, 0, 64, 48, 4, 128,
    130, 0, 0, 0, 0, 152, 4, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 192, 211, 17, 168, 104, 7, 235, 218, 8, 11, 3, 98, 182, 65, 19, 251, 4, 44, 129, 35,
    79, 134, 149, 236, 5, 64, 0, 89, 134, 160, 136, 0, 40, 96, 32, 128, 1, 0, 10, 0, 76, 196, 34, 10,
    2, 68, 2, 32, 130, 33, 16, 33, 4, 0, 0, 2, 0, 0, 0, 0, 0, 58, 132, 100, 40, 84, 226, 129,
    128, 10, 4, 12, 0, 0, 0, 0, 128, 246, 2, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 67, 12, 226, 231, 67, 42, 72, 111, 0, 0, 48, 10, 48, 71, 69, 51, 25, 131, 6, 122, 225, 1, 10,
    131, 36, 3, 16, 8, 32, 65, 128, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 229, 149, 47,
    39, 66, 19, 144, 0, 64, 124, 136, 241, 57, 33, 8, 22, 7, 224, 0, 96, 136, 17, 19, 128, 0, 64, 64,
    243, 176, 32, 0, 0, 5, 192, 66, 145, 34, 72, 80, 0, 0, 4, 3, 0, 0, 68, 74, 7, 2, 88, 0,
    0, 40, 0, 1, 1, 32, 0, 0, 0, 0, 0, 0, 192, 34, 104, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 224, 238, 246, 5, 203, 49, 145, 0, 0, 0, 0, 64, 0, 193, 0, 0, 0, 0,
    0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 32, 224, 103, 148, 98, 137, 68, 2, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 240, 91, 90,
    212, 152, 130, 4, 18, 1, 0, 1, 0, 0, 8, 1, 0, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 16,
    22, 128, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 16, 2, 32, 0, 16, 16, 0, 0, 1,
    8, 0, 64, 64, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 106, 160, 40, 160,
    40, 132, 0, 0, 16, 0, 1, 128, 0, 0, 8, 0, 64, 0, 0, 8, 16, 96, 18, 1, 0, 0, 0, 0,
    0, 64, 8, 0, 1, 0, 0, 8, 0, 0, 1, 0, 0, 0, 0, 128, 16, 8, 0, 134, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0,
];

/// 是否属于 GB2312 **一级**汉字（3755 个常用字）。
fn is_gb2312_level1(ch: char) -> bool {
    let cp = ch as u32;
    if !(GB2312_LEVEL1_BASE..=GB2312_LEVEL1_END).contains(&cp) {
        return false;
    }
    let i = (cp - GB2312_LEVEL1_BASE) as usize;
    GB2312_L1_BITS[i / 8] & (1 << (i % 8)) != 0
}

/// 字符集分档：2 = GB2312 一级（最常用）、1 = GB2312 二级、0 = 更外层/未知。
fn gb2312_tier(text: &str, spll: &Option<Arc<ReverseDb>>) -> u8 {
    if is_gb2312(text, spll) != Some(1) {
        return 0;
    }
    // 单字才谈得上「一级/二级」；词组按是否能拆出全一级字来定档。
    let mut all_l1 = true;
    let mut any = false;
    for ch in text.chars() {
        any = true;
        if !is_gb2312_level1(ch) {
            all_l1 = false;
            break;
        }
    }
    if any && all_l1 { 2 } else { 1 }
}

/// 单字的 GB 分级缓存：`1` = GB2312 内，`0` = GBK/生僻。
///
/// 2026-11-20：`is_gb2312` 原来**每个字**都要 `lookup` 125 MB 反查库
/// 再跑一次正则（`gsub4` + `xform`），而多字候选是逐字循环 ——
/// 一个 4 字词就是 4 次查库 + 4 次正则；更何况 `gb2312_tier` 和 `keep`
/// 会对同一批候选各调一次，等于双倍。剖析显示两个 `native_filter` 合计
/// 47.7 µs/键（五笔 process_key 的三分之一）。
///
/// 单字的 GB 分级是**静态属性**（GB2312 一级 3755 + 二级 3008 字，其余为 GBK），
/// 与输入无关，所以按字符缓存一次即可。命中后完全跳过查库与正则。
fn char_gb_level(ch: char, spll: &Option<Arc<ReverseDb>>) -> u8 {
    // 2026-11-21 性能：CJK 基本区（GB2312 全部 6763 字都在此）直接查静态位图，
    // O(1)、零查库、零锁、零分配。只有范围外的字符（符号/扩展区）才回落查库，
    // 保持与词源注释完全一致的语义。6763 字逐字等价性已验证（见位图注释）。
    let cp = ch as u32;
    if (0x4E00..=0x9FFF).contains(&cp) {
        let i = (cp - 0x4E00) as usize;
        return if GB2312_ALL_BITS[i / 8] & (1 << (i % 8)) != 0 { 1 } else { 0 };
    }
    // 范围外：原逻辑（查 125MB 反查库），这类字符极少见，不影响热路径。
    let mut buf = [0u8; 4];
    let raw = lookup(spll, ch.encode_utf8(&mut buf));
    if raw.is_empty() {
        1
    } else {
        let t = xform(&gsub4(&raw, BracketRepl::Fourth));
        if t.contains("GB2312") { 1 } else { 0 }
    }
}

/// `isgb2312`：返回 `None` 对应 Lua 的 nil（空文本）。
fn is_gb2312(text: &str, spll: &Option<Arc<ReverseDb>>) -> Option<i32> {
    let n = text.chars().count();
    if n == 1 {
        let ch = text.chars().next()?;
        Some(char_gb_level(ch, spll) as i32)
    } else if n > 1 {
        // 多字：任一字是 GBK（非 GB2312）即判 0。逐字走单字缓存。
        for ch in text.chars() {
            if char_gb_level(ch, spll) == 0 {
                return Some(0);
            }
        }
        Some(1)
    } else {
        None
    }
}

/// 纯位图快判：全部字符都在 CJK 基本区时，无需 125MB 反查库即可定论。
///
/// 返回 `Some(1/0)` = 已能判定；`None` = 含范围外字符（符号 / 扩展区），
/// 仍需回落 [`is_gb2312`] 查库。
///
/// 2026-11-22 性能：`keep()` 的调用点原来是
/// `keep(&text, gb2312, self.spll_db())` —— `spll_db()` 会被**先求值**，
/// 首次触发 `get_or_init` 打开 125 MB 反查库（实测 ~1.0 ms）。而 CJK 基本区
/// 走的是静态位图，压根不需要这个库。改成先快判、命中就不碰库，
/// 「装完第一次打字」的那一下卡顿随之消失。
fn is_gb2312_fast(text: &str) -> Option<i32> {
    let mut any = false;
    for ch in text.chars() {
        any = true;
        let cp = ch as u32;
        if !(0x4E00..=0x9FFF).contains(&cp) {
            return None;  // 范围外：需要查库才能定论
        }
        let i = (cp - 0x4E00) as usize;
        if GB2312_ALL_BITS[i / 8] & (1 << (i % 8)) == 0 {
            return Some(0);  // 基本区内但不在 GB2312
        }
    }
    if any { Some(1) } else { None }
}

/// Lua：`if isgb2312(cand,env)==1 and GB2312 or not GB2312 then`
fn keep(text: &str, gb2312: bool, spll: &Option<Arc<ReverseDb>>) -> bool {
    !gb2312 || is_gb2312(text, spll) == Some(1)
}

/// `Composition::get_script_text` 跳过 `phony` 段 ⇒ 必须补回 `~` / `z` 引导符。
fn script_text_with_guide(ctx: &Context) -> String {
    let mut s = ctx.get_script_text();
    let mut guide = String::new();
    for seg in &ctx.composition.segmentation.segments {
        if seg.has_tag("phony") && seg.tags.iter().any(|t| t.ends_with("_prefix")) {
            if let Some(slice) = ctx.input.get(seg.start..seg.end) {
                guide.push_str(slice);
            }
        }
    }
    if !guide.is_empty() {
        s.insert_str(0, &guide);
    }
    s
}

fn ends_punct(s: &str) -> bool {
    s.chars().last().map_or(false, |c| c.is_ascii_punctuation())
}

/// `script_text:find("^%`*(%l+%`%l+)")`：前导反引号 + 小写串 + 反引号 + 小写串。
fn has_backtick_pattern(s: &str) -> bool {
    let t = s.trim_start_matches('`');
    let Some(pos) = t.find('`') else {
        return false;
    };
    let left = &t[..pos];
    let right = &t[pos + 1..];
    !left.is_empty()
        && left.chars().all(|c| c.is_ascii_lowercase())
        && right
            .chars()
            .next()
            .map_or(false, |c| c.is_ascii_lowercase())
}

fn normalize(c: &mut Candidate) {
    c.entry = None;
    c.preedit.clear();
}

fn new_cand(kind: &str, c: &Candidate, comment: String) -> Candidate {
    Candidate {
        kind: kind.to_string(),
        start: c.start,
        end: c.end,
        quality: 0.0,
        text: c.text.clone(),
        comment,
        preedit: String::new(),
        entry: None,
    }
}

// ---------------------------------------------------------------- 组件 1：single_char

/// `rime.lua:374-382`：`single_char` 打开时丢弃多字候选，
/// 但放行 rv_var 关键字 / `^z` / 首字符大写或标点。
pub struct NativeSingleChar;

impl Filter for NativeSingleChar {
    fn apply(
        &mut self,
        ctx: &Context,
        translation: Box<dyn Translation>,
        _candidates: &mut Vec<Candidate>,
    ) -> Box<dyn Translation> {
        let on = ctx.get_option("single_char");
        let input = ctx.input.as_str();
        let bypass = RV_VALUES.contains(&input)
            || input.starts_with('z')
            || input
                .chars()
                .next()
                .map_or(false, |c| c.is_ascii_uppercase() || c.is_ascii_punctuation());
        // 2026-11-20：`take_all` 按值取完（零克隆）。原来 `while peek { push }`
        // 会把每个候选完整深拷贝一遍（`Candidate` 含 3~4 个 `String`）。
        let mut translation = translation;
        let all = translation.take_all();
        let mut items = Vec::with_capacity(all.len());
        for mut c in all {
            if !on || c.text.chars().count() == 1 || bypass {
                normalize(&mut c);
                items.push(c);
            }
        }
        Box::new(VecTranslation::new(items))
    }
}

// ---------------------------------------------------------------- 组件 1b：demote_full_single

/// 2026-12-23 用户定案：把「码表四码的单字」全部放到候选末尾。
///
/// 借鉴 WindInput「出简让全 / 简码权重层级」与 rime-llm-rerank「类型分层」思路：
/// 四码定长输入下，词组优先，码表四码的单字全部沉底；只重排、不增删，
/// 两组内部保持原相对顺序。
/// 判据：`ctx.input` 为 4 个小写字母（排除 `z` 拼音反查）、候选文本为**单个 CJK 汉字**。
/// 不区分候选来源（`table` / `user_table` / `completion` / `history` / 固定码表）：
/// 2026-12-24 实测 `dddd` 的「大」是一级简码字，以 `completion`/`history` 等非
/// `table` 种类产出，旧判据（`entry.is_some()` 且 `kind` 为表词典）漏掉它，
/// 导致「大」排在「大厦/套套/硕大/大大」之前。用户要求「四码单字排到最后」，
/// 故统一按「单字 CJK 汉字」判据沉底，不看出处。
/// 注：tabledb 的 `DictEntry.code` 是整串 4 字母对应的**单个**音节 id，
/// 不能用 `code.len() == 4` 判断码长。标点 / 英文字母 / 数字 / 符号不受影响。
/// **必须排在 `native_filter@single_char` 之前**，后者会 `normalize` 清掉 `entry`。
pub struct NativeDemoteFullSingle;

/// 是否单个 CJK 汉字（基本区 / Ext-A / Ext-B+），排除标点、符号、字母、数字。
fn is_cjk_single(s: &str) -> bool {
    let mut it = s.chars();
    matches!(it.next(), Some(c) if
        matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x20000..=0x2FA1F))
        && it.next().is_none()
}

impl Filter for NativeDemoteFullSingle {
    fn apply(
        &mut self,
        ctx: &Context,
        mut translation: Box<dyn Translation>,
        _candidates: &mut Vec<Candidate>,
    ) -> Box<dyn Translation> {
        let input = ctx.input.trim();
        // 非四码定长输入（或 `z` 拼音反查）直接透传（零物化、零开销）
        if input.len() != 4
            || input.starts_with('z')
            || !input.bytes().all(|b| b.is_ascii_lowercase())
        {
            return translation;
        }
        let all = translation.take_all();
        let mut front = Vec::with_capacity(all.len());
        let mut tail = Vec::new();
        for mut c in all {
            // 四码定长输入下，所有汉字单字沉底（不区分 table/completion/history 等来源）。
            let full_single = is_cjk_single(&c.text);
            normalize(&mut c);
            if full_single {
                tail.push(c);
            } else {
                front.push(c);
            }
        }
        front.extend(tail);
        Box::new(VecTranslation::new(front))
    }
}

// ---------------------------------------------------------------- 组件 2：new_spelling

pub struct NativeNewSpelling {
    /// 2026-11-11 性能：反查库**懒加载**。换方案时原先要同步打开
    /// 拼音反查表（125 MB），实测占 select_schema 的大头（~20 ms），
    /// 而只有按 z/~ 真反查时才用得上。这里只存路径，首次用到才映射。
    spll_path: std::path::PathBuf,
    code_path: std::path::PathBuf,
    spll: std::sync::OnceLock<Option<Arc<ReverseDb>>>,
    code: std::sync::OnceLock<Option<Arc<ReverseDb>>>,
    /// `get_horizontal_style` 的装配期缓存。实测三处 custom.yaml 都没有
    /// `style/horizontal`，Lua 侧每键读文件得 `""`；这里读一次等价且不再有 IO。
    horizontal: String,
    /// `get_tricomment` 结果缓存（2026-11-20）。
    ///
    /// 为什么值得：这个函数要查反查库（`ReverseDb`）、跑正则替换、拼 `format!`，
    /// 而 `apply` 是**对全部候选**逐个调用的。剖析显示
    /// `native_filter@new_spelling@spelling` 独占 36.6 µs/键，比翻译本身
    /// （31.5 µs）还贵，是五笔 `process_key` 的最大单项。
    /// 连续输入时同一批候选词反复出现（同一个「你」每键都要注解一次），
    /// 缓存命中率很高。
    ///
    /// key = 候选文本；`hide_pinyin` 会切换注解格式，所以按它拆成两张表，
    /// 而不是把 bool 塞进元组 key。
    ///
    /// 2026-11-23：原来是 `HashMap<(String, bool), String>`，每候选都要
    /// `text.clone()` 造 key —— **命中路径也要克隆**。拆成 `[HashMap<String, _>; 2]`
    /// 后可以用 `get(&str)` 借用查询，命中时零分配（只剩返回值 `hit.clone()`）。
    /// `hide_pinyin` 只有两种取值，容量上限按每张表 8192 计，与原来同量级。
    tri_cache: std::sync::Mutex<[std::collections::HashMap<String, String>; 2]>,
}

impl NativeNewSpelling {
    #[inline]
    fn spll_db(&self) -> &Option<Arc<ReverseDb>> {
        self.spll.get_or_init(|| {
            crate::dict::reverse_lookup_dictionary::open_shared(self.spll_path.clone())
        })
    }

    #[inline]
    fn code_db(&self) -> &Option<Arc<ReverseDb>> {
        self.code.get_or_init(|| {
            crate::dict::reverse_lookup_dictionary::open_shared(self.code_path.clone())
        })
    }

    fn load(ticket: &Ticket<'_>) -> Self {
        // 组件重新装配 ⇒ 词典可能已换，跨键缓存整体失效。
        LOOKUP_GEN.fetch_add(1, Ordering::Relaxed);
        LOOKUP_CACHE.with(|c| c.borrow_mut().clear());
        // 2026-11-11：键名从 `lua_reverse_db` 改成 `native_reverse_db`（Lua 已移除）。
        // 仍然回落旧键，用户自己方案里的老写法不会突然失效。
        let name_of = |key: &str| {
            ticket
                .config
                .pointer(&format!("/native_reverse_db/{key}"))
                .or_else(|| ticket.config.pointer(&format!("/lua_reverse_db/{key}")))
                .and_then(Value::as_str)
                .unwrap_or("wb_spelling")
                .to_string()
        };
        let path_of = |name: &str| {
            crate::dict::dictionary::bin_resource_path(ticket.build_dir, name, ".reverse")
        };
        let spll_path = path_of(&name_of("spelling"));
        let code_path = path_of(&name_of("code"));
        let schema_id = ticket
            .config
            .pointer("/schema/schema_id")
            .and_then(Value::as_str)
            .unwrap_or("wubi98_ci")
            .to_string();
        let horizontal = read_horizontal(ticket, &schema_id);
        if crate::dbg_on() {
            eprintln!(
                "[dbg_nwf] spll={} code={} horizontal={:?} (lazy)",
                spll_path.exists(),
                code_path.exists(),
                horizontal
            );
        }
        // 2026-11-22：**后台预打开反查库**，消除「进程启动后第一次打满码」那一下卡顿。
        //
        // 实测（LRN_PROF2，连打 8 键）：前 3 键各 10~20 µs，第 4 键（首次满码）
        // 独占 5.1 ms —— 就是 `open_shared` 打开 1.6 MB `wb_spelling.reverse.bin`
        // 的一次性开销；之后每键回落到 7~20 µs。
        //
        // 放后台线程而不是同步打开：不拖慢组件装配与输入法启动；
        // `open_shared` 内部有进程内缓存 + 互斥，先跑一次后热路径的
        // `get_or_init` 直接命中，不会再出现 5 ms 毛刺。
        // `OnceLock` 保证整个进程只预打开一次（schema 切换会反复调 load）。
        {
            static PREWARM: std::sync::OnceLock<()> = std::sync::OnceLock::new();
            let p = spll_path.clone();
            PREWARM.get_or_init(|| {
                std::thread::spawn(move || {
                    let _ = crate::dict::reverse_lookup_dictionary::open_shared(p);
                });
            });
        }
        Self {
            spll_path,
            code_path,
            spll: std::sync::OnceLock::new(),
            code: std::sync::OnceLock::new(),
            horizontal,
            tri_cache: std::sync::Mutex::new([
                std::collections::HashMap::new(),
                std::collections::HashMap::new(),
            ]),
        }
    }
}

fn read_horizontal(ticket: &Ticket<'_>, schema_id: &str) -> String {
    for root in ticket.data_roots {
        for name in [
            format!("{schema_id}.custom.yaml"),
            "weasel.custom.yaml".to_string(),
        ] {
            let Ok(text) = std::fs::read_to_string(root.join(&name)) else {
                continue;
            };
            for line in text.lines() {
                if line.contains("style/horizontal") && !line.contains('#') {
                    if let Some((_, v)) = line.split_once(':') {
                        return v.trim().to_string();
                    }
                }
            }
        }
    }
    String::new()
}

impl Filter for NativeNewSpelling {
    fn apply(
        &mut self,
        ctx: &Context,
        translation: Box<dyn Translation>,
        _candidates: &mut Vec<Candidate>,
    ) -> Box<dyn Translation> {
        let p2_t0 = if prof2_on() {
            Some(std::time::Instant::now())
        } else {
            None
        };
        let script_text = script_text_with_guide(ctx);
        let gb2312 = ctx.get_option("GB2312");
        let spelling_states = ctx.get_option(SPELLING_KEYWORD);
        let hide_pinyin = ctx.get_option("new_hide_pinyin");
        let rvl_zhuyin = ctx.get_option("rvl_zhuyin");
        let punct_end = ends_punct(&script_text);
        let z_or_slash =
            (script_text.starts_with('z') || script_text.starts_with('/')) && !punct_end;
        let tilde = script_text.starts_with('~') && !punct_end;
        let horizontal_true = self.horizontal.contains("true");

        // LuaFilter::apply 本身就是全量物化；这里同步做字段归一。
        // 2026-11-20：用 `take_all` 按值取完，省掉逐条深拷贝。
        let mut translation = translation;
        let mut items = translation.take_all();
        for c in &mut items {
            normalize(c);
        }

        // 2026-11-17（借鉴 lyyIme 的 GB2312 分档）：GB2312 关闭时按「常用字优先」
        // 做稳定分区 —— 原来关掉过滤后完全按码表原序，生僻字可能插在常用字前面。
        // **组内保持原序**，不扰动用户词频/置顶的相对次序；生僻字仍可翻页选到。
        // GB2312 开启时走下面的 keep() 过滤，这里不重复处理。
        //
        // 2026-11-18（P0-1 收尾）：从两档升级为 lyyIme 的三级分档 ——
        //   一级常用(3755) > 二级次常用(3008) > 生僻/GBK。
        // 二级字（佟、侃、偌…）不再跟一级字抢前排，但仍在一屏内可翻到。
        if prof3_on() { P3_APPLY_N.fetch_add(1, Ordering::Relaxed); }
        let p3_tier = if prof3_on() { Some(std::time::Instant::now()) } else { None };
        if !gb2312 && items.len() > 1 {
            let mut lv1 = Vec::with_capacity(items.len());
            let mut lv2 = Vec::new();
            let mut rare = Vec::new();
            for c in items {
                match gb2312_tier(&c.text, self.spll_db()) {
                    2 => lv1.push(c),
                    1 => lv2.push(c),
                    _ => rare.push(c),
                }
            }
            lv1.extend(lv2);
            lv1.extend(rare);
            items = lv1;
        }
        p2_add(&P3_TIER_NS, p3_tier);

        let p3_keep = if prof3_on() { Some(std::time::Instant::now()) } else { None };
        let mut out: Vec<Candidate> = Vec::with_capacity(items.len());
        for cand in items {
            let p3_one = if prof3_on() { Some(std::time::Instant::now()) } else { None };
            let text = cand.text.clone();
            p2_add(&P3_CLONE_NS, p3_one);
            let p3_keepcall = if prof3_on() { Some(std::time::Instant::now()) } else { None };
            // 先走纯位图快判：全部落在 CJK 基本区时不必碰 125MB 反查库。
            // 只有含符号/扩展区字符时才回落 `keep`（内部才 `spll_db()`）。
            let keep_ok = if !gb2312 {
                true
            } else {
                match is_gb2312_fast(&text) {
                    Some(v) => v == 1,
                    None => keep(&text, gb2312, self.spll_db()),
                }
            };
            p2_add(&P3_KEEPCALL_NS, p3_keepcall);
            if !keep_ok {
                continue;
            }
            // 2026-11-20：`lookup` 会查 125 MB 反查库，而它只在下面几个
            // **互斥分支**里用到（单字注解 / z 反查 / 顶码显示）。
            // 原来无条件对**每个候选**都查一次，即使该分支根本走不到。
            // 改成 `OnceCell` 惰性求值：真用到才查，且只查一次。
            let code_cell: std::cell::OnceCell<String> = std::cell::OnceCell::new();
            let code_comment = || {
                code_cell
                    .get_or_init(|| lookup(self.code_db(), &text))
                    .as_str()
            };
            let tri = || {
                let p3 = if prof3_on() { Some(std::time::Instant::now()) } else { None };
                P3_TRI_N.fetch_add(1, Ordering::Relaxed);
                let slot = hide_pinyin as usize;
                if let Ok(g) = self.tri_cache.lock() {
                    if let Some(hit) = g[slot].get(text.as_str()) {
                        P3_TRI_HIT.fetch_add(1, Ordering::Relaxed);
                        p2_add(&P3_TRI_NS, p3);
                        return hit.clone();
                    }
                }
                let value = get_tricomment(&text, hide_pinyin, self.spll_db(), self.code_db());
                if let Ok(mut g) = self.tri_cache.lock() {
                    if g[slot].len() < 8192 {
                        g[slot].insert(text.clone(), value.clone());
                    }
                }
                p2_add(&P3_TRI_NS, p3);
                value
            };

            if spelling_states {
                // :265-336 拆分开关开启
                if z_or_slash {
                    let ac = tri();
                    // Lua `if add_comment~=nil or add_comment~=""` 恒真。
                    if cand.comment.is_empty() {
                        out.push(new_cand(SPELLING_KEYWORD, &cand, ac));
                    } else if cand.comment.contains('☯') {
                        // segment.prompt 写入无效，原样透传。
                        out.push(cand);
                    } else if text.chars().count() == 1 && !hide_pinyin {
                        // code_comment 是 Lua 字符串 ⇒ truthy，恒真。
                        out.push(new_cand(
                            SPELLING_KEYWORD,
                            &cand,
                            xform(&gsub4(code_comment(), BracketRepl::FirstSecondThird)),
                        ));
                    } else {
                        let prefix = ac.replace(BORDER_END, " · ");
                        out.push(new_cand(
                            SPELLING_KEYWORD,
                            &cand,
                            format!("{prefix}{} {BORDER_END}", cand.comment),
                        ));
                    }
                } else if tilde && rvl_zhuyin {
                    if code_comment().is_empty() {
                        out.push(cand);
                    } else {
                        out.push(new_cand(
                            "rvl_zhuyin",
                            &cand,
                            xform(&gsub4(code_comment(), BracketRepl::ThirdFirst)),
                        ));
                    }
                    } else {
                        let mut ac = String::new();
                        if cand.kind == "punct" {
                            ac = xform(&gsub4(code_comment(), BracketRepl::FirstSecondThird));
                        } else if cand.kind != "sentence" {
                            ac = tri();
                        }
                    let mut c = cand;
                    if !ac.is_empty() && c.comment.is_empty() {
                        c.comment = ac;
                    }
                    // 2026-12-06 用户要求：词语反查时除逐字字根外，再显示整词
                    // 五笔编码（参考 z 键反查）。用 radical_keyboard::phrase_code
                    // 按五笔词组规则从单字全码拼出（可能=skce / 教师=ftjg），
                    // 追加到注释 `〕` 前：`〔 󰄆󰃏󰂙󰂧 〕` → `〔 ... skce 〕`。
                    // 单字不动；code 库本身对词组返回空，不能靠 code_comment()。
                    if text.chars().count() > 1 && !c.comment.is_empty() {
                        if let Some(code) = radical_keyboard::phrase_code(&text) {
                            if !c.comment.contains(&code) {
                                c.comment = c
                                    .comment
                                    .replace(BORDER_END, &format!(" {code} {BORDER_END}"));
                            }
                        }
                    }
                    let tilde_prefix = c.comment.starts_with('~')
                        && c
                            .comment
                            .chars()
                            .nth(1)
                            .map_or(false, |x| x.is_ascii_alphanumeric());
                    if tilde_prefix {
                        let a = tri().replace(BORDER_END, "");
                        out.push(new_cand(SPELLING_KEYWORD, &c, format!("{a}{BORDER_END}")));
                    } else {
                        out.push(c);
                    }
                }
            } else if script_text.starts_with('z') {
                // :339-364 拆分关闭 + `z` 拼音反查
                let ac = tri();
                let mut c = cand;
                if c.comment.is_empty() {
                    c.comment = ac;
                } else if !horizontal_true {
                    if text.chars().count() == 1 && !hide_pinyin {
                        c.comment =
                            xform(&gsub4(code_comment(), BracketRepl::FirstSecondThird));
                    } else if text.chars().count() == 1 && hide_pinyin {
                        c.comment = xform(&gsub4(code_comment(), BracketRepl::FirstSecond));
                    } else {
                        let prefix = ac.replace(BORDER_END, " · ");
                        c.comment = format!("{prefix}{} {BORDER_END}", c.comment);
                    }
                } else if has_ws(&c.comment) {
                    c.comment = format!(" {}", collapse_ws(&c.comment, " · "));
                } else {
                    c.comment = format!(" {}", c.comment);
                }
                out.push(c);
            } else if tilde && rvl_zhuyin {
                // :366-377 拆分关闭 + `~` 以形查音（code 为空直接丢候选）
                if !code_comment().is_empty() {
                    let mut cc = xform(&gsub4(code_comment(), BracketRepl::Third));
                    cc = cc.trim().to_string();
                    if has_ws(&cc) {
                        cc = collapse_ws(&cc, " · ");
                    }
                    // 2026-12-03 修正：多音字不能一律取第一个读音。
                    // 实测：单字候选"地"注=`dì · de`（要保留全部读音）；
                    // 词语候选引擎已按上下文生成每字一个正确读音（如 dà · xiǎo）。
                    // 原来的 split_once('·') 把单字也砍成第一个 → 错误，已撤销。
                    out.push(new_cand("zhuyin_rvlk", &cand, format!(" {cc}")));
                }
            } else {
                // :378-390 默认路径：只有 GB2312 过滤，候选原样透传。
                // 这是五笔满码 `iiii` 走的路，也是 P99 热点所在。
                out.push(cand);
            }
        }
        p2_add(&P3_KEEP_NS, p3_keep);
        if prof2_on() {
            p2_add(&P2_APPLY_NS, p2_t0);
            let n = P2_APPLY_N.fetch_add(1, Ordering::Relaxed) + 1;
            let lookups = P2_LOOKUP_N.load(Ordering::Relaxed).max(1);
            eprintln!(
                "[prof2] apply#{n} {:.1}us | lookup {:.1}us/键({}次, {:.0}ns/次) | key构造 {:.1}us/键 | keep/其余 {:.1}us",
                P2_APPLY_NS.load(Ordering::Relaxed) as f64 / n as f64 / 1000.0,
                P2_LOOKUP_NS.load(Ordering::Relaxed) as f64 / n as f64 / 1000.0,
                lookups,
                P2_LOOKUP_NS.load(Ordering::Relaxed) as f64 / lookups as f64,
                P2_KEY_NS.load(Ordering::Relaxed) as f64 / n as f64 / 1000.0,
                (P2_APPLY_NS.load(Ordering::Relaxed)
                    .saturating_sub(P2_LOOKUP_NS.load(Ordering::Relaxed)))
                    as f64
                    / n as f64
                    / 1000.0,
            );
        }
        Box::new(VecTranslation::new(out))
    }
}

/// PROF3 报告（由 runtime::prof_report 在会话结束时统一打印）。
pub fn prof3_report() {
    if !prof3_on() {
        return;
    }
    let n = P3_APPLY_N.load(Ordering::Relaxed).max(1);
    let tri_n = P3_TRI_N.load(Ordering::Relaxed);
    eprintln!(
        "[prof3] apply={n} tier={:.1}us keep={:.1}us clone={:.1}us keepcall={:.1}us tri={:.1}us/键 (调用{}次, 命中{})",
        P3_TIER_NS.load(Ordering::Relaxed) as f64 / n as f64 / 1000.0,
        P3_KEEP_NS.load(Ordering::Relaxed) as f64 / n as f64 / 1000.0,
        P3_CLONE_NS.load(Ordering::Relaxed) as f64 / n as f64 / 1000.0,
        P3_KEEPCALL_NS.load(Ordering::Relaxed) as f64 / n as f64 / 1000.0,
        P3_TRI_NS.load(Ordering::Relaxed) as f64 / n as f64 / 1000.0,
        tri_n,
        P3_TRI_HIT.load(Ordering::Relaxed),
    );
    P3_APPLY_N.store(0, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xform_follows_lua_order() {
        assert_eq!(xform("[a,b_c※d]"), "〔a·b c d〕");
    }

    #[test]
    fn gsub4_splits_first_three_commas_only() {
        assert_eq!(gsub4("[a,b,c,d]", BracketRepl::Fourth), "[d]");
        assert_eq!(
            gsub4("[a,b,c,d]", BracketRepl::FirstSecondThird),
            "[a · b · c]"
        );
        assert_eq!(gsub4("[a,b,c,d,e]", BracketRepl::Fourth), "[d,e]");
        assert_eq!(gsub4("[a,b]", BracketRepl::Fourth), "[a,b]");
    }

    #[test]
    fn gsub_first_keeps_only_head() {
        assert_eq!(gsub_first("[a,b,c,d]"), "[a]");
    }

    #[test]
    fn parse_helpers_match_lua() {
        assert_eq!(parse_spll("[abc,def,ghi,jkl]"), "abc");
        assert_eq!(parse_encode("[abc,def,ghi,jkl]"), "def]");
    }

    #[test]
    fn subspelling_treats_braces_as_one_unit() {
        assert_eq!(subspelling("a{xy}b", 2, 2), "{xy}");
        assert_eq!(subspelling("abcd", 2, 3), "bc");
    }

    #[test]
    fn guide_and_backtick_patterns() {
        assert!(has_backtick_pattern("``abc`def"));
        assert!(!has_backtick_pattern("abcd"));
        assert!(!has_backtick_pattern("`A`b"));
        assert!(ends_punct("wq)"));
        assert!(!ends_punct("wq"));
    }


    /// 2026-11-18（P0-1）：GB2312 一级字集必须恰好 3755 个 —— 这是 GB2312-80
    /// 标准里一级汉字的数量，位图生成错一位这里就会红。
    #[test]
    fn gb2312_level1_bitmap_has_exactly_3755_chars() {
        let total: u32 = super::GB2312_L1_BITS.iter().map(|b| b.count_ones()).sum();
        assert_eq!(total, 3755, "GB2312 一级汉字标准数量是 3755");
    }

    /// 分级判定：一级常用字命中，二级次常用字不命中，非汉字不命中。
    /// 这样二级字（佟/侃/偌）在 GB2312 关闭时会沉到一级字后面，但仍可翻到。
    #[test]
    fn gb2312_level1_membership_is_correct() {
        for ch in ['一', '的', '啊', '是', '在'] {
            assert!(super::is_gb2312_level1(ch), "{ch} 应属一级常用字");
        }
        for ch in ['佟', '偌', '侃', '亍'] {
            assert!(!super::is_gb2312_level1(ch), "{ch} 属二级字，不该判成一级");
        }
        for ch in ['a', '1', '㐀', '中'] {
            if ch == '中' {
                assert!(super::is_gb2312_level1(ch));
            } else {
                assert!(!super::is_gb2312_level1(ch), "{ch} 不是汉字不该命中");
            }
        }
    }

    /// 四码定长输入：4 码全码单字全部沉底，词组 / 简码字保持原相对顺序。
    #[test]
    fn demote_full_single_puts_four_code_chars_last() {
        use crate::dict::vocabulary::{Code, DictEntry};
        use crate::engine::candidate::Candidate;
        use crate::engine::gear::translation::VecTranslation;
        use crate::engine::gear::native_wubi_filter::NativeDemoteFullSingle;

        let mk = |text: &str, kind: &str, has_entry: bool| {
            let mut c = Candidate::new(kind, 0, 4, text, 1.0);
            if has_entry {
                let mut e = DictEntry::default();
                // tabledb 精确命中时整串 4 字母对应 1 个音节 id
                e.code = Code(vec![1]);
                c = c.with_entry(e);
            }
            c
        };
        let ctx = crate::engine::context::Context {
            input: "abcd".to_string(),
            ..Default::default()
        };
        let items = vec![
            mk("藏", "table", true),            // 四码单字 → 沉底
            mk("中华人民共和国", "table", true), // 词组 → 前排
            mk("式", "completion", false),      // 补全/无词条的单字 → 同样沉底
            mk("戒", "user_table", true),       // 四码单字 → 沉底
            mk("藏起来", "table", true),        // 词组 → 前排
        ];
        let mut out = NativeDemoteFullSingle.apply(
            &ctx,
            Box::new(VecTranslation::new(items)),
            &mut Vec::new(),
        );
        let texts: Vec<String> = (0..5)
            .map(|_| {
                let t = out.peek().unwrap().text;
                out.next();
                t
            })
            .collect();
        assert_eq!(texts, ["中华人民共和国", "藏起来", "藏", "式", "戒"]);

        // 回归：dddd 的「大」是一级简码（completion/history 来源，无表词条），必须排在词组之后
        let dddd = crate::engine::context::Context {
            input: "dddd".to_string(),
            ..Default::default()
        };
        let items_dddd = vec![
            mk("大", "completion", false),
            mk("大厦", "table", true),
            mk("套套", "table", true),
            mk("硕大", "table", true),
            mk("大大", "table", true),
            mk("大", "history", false),
        ];
        let mut out = NativeDemoteFullSingle.apply(
            &dddd,
            Box::new(VecTranslation::new(items_dddd)),
            &mut Vec::new(),
        );
        let texts: Vec<String> = (0..6)
            .map(|_| {
                let t = out.peek().unwrap().text;
                out.next();
                t
            })
            .collect();
        assert_eq!(texts, ["大厦", "套套", "硕大", "大大", "大", "大"]);

        // 非四码输入直接透传，不重排
        let short_ctx = crate::engine::context::Context {
            input: "ab".to_string(),
            ..Default::default()
        };
        let items2 = vec![mk("藏", "table", true), mk("式", "completion", false)];
        let mut out2 = NativeDemoteFullSingle.apply(
            &short_ctx,
            Box::new(VecTranslation::new(items2)),
            &mut Vec::new(),
        );
        let texts2: Vec<String> = (0..2)
            .map(|_| {
                let t = out2.peek().unwrap().text;
                out2.next();
                t
            })
            .collect();
        assert_eq!(texts2, ["藏", "式"]);
    }
}
