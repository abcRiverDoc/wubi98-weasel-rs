//! 墨奇五笔整句方案里由 Lua 提供的辅助翻译器，按用户定案用 Rust 原生重构：
//!
//! * `native_date_translator`   —— 日期 / 时间 / 星期 / ISO8601 / 时间戳
//! * `native_unicode_translator`—— U+十六进制 → Unicode 字符
//! * `native_number_translator` —— R + 数字 → 大写中文 / 金额 / 小写中文
//! * `native_calculator_translator` —— V + 四则运算表达式 → 计算结果
//!
//! 统一走 recognizer/patterns 打的上车 tag；分段标签在方案里配置（见
//! `wubi98s.schema.yaml` 的 `date_time` / `unicode` / `number` / `calc`）。
//! 未命中 tag、输入不合法、解析失败一律返回 `None`，静默降级不拖累打字。

// 与 special_num_translator 共用同一份 weasel_core 数字算法源码。
#[path = "../../../../weasel-rs/weasel_core/src/special.rs"]
mod special;

use std::collections::HashMap;

use crate::engine::candidate::Candidate;
use crate::engine::commit_history::CommitHistory;
use crate::engine::gear::translation::{Translation as TranslationTrait, VecTranslation};
use crate::engine::gear::translator::Translator;
use crate::engine::segmentation::Segment;

const Q_TOP: f64 = 1.0e17;

fn tag_of(config: &serde_json::Value, ns: &str) -> String {
    config
        .pointer(&format!("/{ns}/tag"))
        .and_then(|v| v.as_str())
        .unwrap_or(ns)
        .to_string()
}

fn claims(segment: &Segment, tag: &str) -> bool {
    segment.tags.iter().any(|t| t == tag)
}

fn make(kind: &str, text: String, comment: &str, quality: f64, len: usize) -> Candidate {
    Candidate::new(kind, 0, len, text, quality).with_comment(comment)
}

fn translation(cands: Vec<Candidate>) -> Option<Box<dyn TranslationTrait>> {
    if cands.is_empty() {
        None
    } else {
        Some(Box::new(VecTranslation::new(cands)))
    }
}

// ------------------------------------------------------------------ 日期时间

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct LocalTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[cfg(windows)]
fn local_now() -> LocalTime {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocalTime(lp_system_time: *mut LocalTime);
    }
    let mut st = LocalTime::default();
    unsafe { GetLocalTime(&mut st) };
    st
}

#[cfg(not(windows))]
fn local_now() -> LocalTime {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let (y, m, d, dow) = civil_from_days(days);
    LocalTime {
        year: y as u16,
        month: m as u16,
        day_of_week: dow as u16,
        day: d as u16,
        hour: (rem / 3600) as u16,
        minute: ((rem % 3600) / 60) as u16,
        second: (rem % 60) as u16,
        milliseconds: 0,
    }
}

/// 1970-01-01 起的天数 → (年, 月, 日, 星期天=0)。
#[cfg(not(windows))]
fn civil_from_days(z: i64) -> (i64, i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    let dow = (z - 719468 + 4).rem_euclid(7);
    (y, m, d, dow)
}

/// `date_translator`：按配置里的触发词输出日期/时间/星期/ISO8601/时间戳。
///
/// 配置（方案 `date_time:` 节）：
/// ```yaml
/// date_time:
///   tag: date_time
///   date: date
///   time: time
///   week: week
///   datetime: datetime
///   timestamp: timestamp
/// ```
pub struct DateTranslator {
    tag: String,
    triggers: HashMap<String, String>, // 触发词 -> kind
}

impl DateTranslator {
    pub fn from_config(config: &serde_json::Value, ns: &str) -> Self {
        let tag = tag_of(config, ns);
        let mut triggers = HashMap::new();
        if let Some(map) = config.get(ns).and_then(|v| v.as_object()) {
            for (key, val) in map {
                if let Some(trigger) = val.as_str() {
                    if !trigger.is_empty() {
                        triggers.insert(trigger.to_string(), key.clone());
                    }
                }
            }
        }
        Self { tag, triggers }
    }

    fn render(kind: &str, now: &LocalTime) -> Option<String> {
        let y = now.year as i32;
        let mo = now.month as u32;
        let d = now.day as u32;
        match kind {
            "date" => Some(format!("{y:04}-{mo:02}-{d:02}")),
            "time" => Some(format!("{:02}:{:02}", now.hour, now.minute)),
            "week" => Some(
                ["星期日", "星期一", "星期二", "星期三", "星期四", "星期五", "星期六"]
                    [ (now.day_of_week as usize) % 7]
                    .to_string(),
            ),
            "datetime" => Some(format!(
                "{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}+08:00",
                now.hour, now.minute, now.second
            )),
            "timestamp" => {
                let secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|x| x.as_secs())
                    .unwrap_or(0);
                Some(secs.to_string())
            }
            "lunar_date" => Some(special::chinese_date(y, mo, d).replace('〇', "零")),
            _ => None,
        }
    }
}

impl Translator for DateTranslator {
    fn query(
        &mut self,
        input: &str,
        segment: &mut Segment,
        _history: &CommitHistory,
    ) -> Option<Box<dyn TranslationTrait>> {
        if !claims(segment, &self.tag) {
            return None;
        }
        let kind = self.triggers.get(input.trim())?;
        let now = local_now();
        let text = Self::render(kind, &now)?;
        Some(Box::new(VecTranslation::new(vec![make(
            "date",
            text,
            kind,
            Q_TOP,
            input.len(),
        )])))
    }
}

// ------------------------------------------------------------------ Unicode

pub struct UnicodeTranslator {
    tag: String,
}

impl UnicodeTranslator {
    pub fn from_config(config: &serde_json::Value, ns: &str) -> Self {
        Self {
            tag: tag_of(config, ns),
        }
    }
}

impl Translator for UnicodeTranslator {
    fn query(
        &mut self,
        input: &str,
        segment: &mut Segment,
        _history: &CommitHistory,
    ) -> Option<Box<dyn TranslationTrait>> {
        if !claims(segment, &self.tag) {
            return None;
        }
        let body = input
            .strip_prefix('U')
            .or_else(|| input.strip_prefix('u'))?
            .trim_start_matches('+');
        if body.is_empty() || body.len() > 6 || !body.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let cp = u32::from_str_radix(body, 16).ok()?;
        let ch = char::from_u32(cp)?;
        if ch.is_control() || ch == '\u{fffd}' {
            return None;
        }
        let c = make(
            "unicode",
            ch.to_string(),
            &format!("U+{cp:04X}"),
            Q_TOP,
            input.len(),
        );
        translation(vec![c])
    }
}

// ------------------------------------------------------------------ 数字大写

pub struct NumberTranslator {
    tag: String,
    prefix: char,
}

impl NumberTranslator {
    pub fn from_config(config: &serde_json::Value, ns: &str) -> Self {
        let prefix = config
            .pointer(&format!("/{ns}/prefix"))
            .and_then(|v| v.as_str())
            .and_then(|s| s.chars().next())
            .unwrap_or('R');
        Self {
            tag: tag_of(config, ns),
            prefix,
        }
    }
}

fn upper_with_point(yuan: u64, frac: &str) -> String {
    let mut s = special::chinese_number_upper(yuan);
    s.push('点');
    for b in frac.bytes() {
        s.push_str(&special::chinese_number_upper((b - b'0') as u64));
    }
    s
}

fn lower_with_point(yuan: u64, frac: &str) -> String {
    let mut s = special::chinese_number(yuan);
    s.push('点');
    for b in frac.bytes() {
        s.push_str(&special::chinese_number((b - b'0') as u64));
    }
    s
}

impl Translator for NumberTranslator {
    fn query(
        &mut self,
        input: &str,
        segment: &mut Segment,
        _history: &CommitHistory,
    ) -> Option<Box<dyn TranslationTrait>> {
        if !claims(segment, &self.tag) {
            return None;
        }
        let body = input.strip_prefix(self.prefix)?;
        let (int_part, frac) = match body.split_once('.') {
            Some((i, f)) => (i, Some(f)),
            None => (body, None),
        };
        if int_part.is_empty() || !int_part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let yuan: u64 = int_part.parse().ok()?;
        let len = input.len();
        let mut out = Vec::with_capacity(5);
        match frac {
            None => {
                out.push(make(
                    "number",
                    special::chinese_number_upper(yuan),
                    "大写",
                    Q_TOP + 3.0,
                    len,
                ));
                out.push(make(
                    "number",
                    special::chinese_money(yuan, 0, 0),
                    "金额",
                    Q_TOP + 2.0,
                    len,
                ));
                out.push(make(
                    "number",
                    special::chinese_number(yuan),
                    "中文",
                    Q_TOP + 1.0,
                    len,
                ));
            }
            Some(f) => {
                if f.is_empty() || f.len() > 2 || !f.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let jiao = f.as_bytes()[0] - b'0';
                let fen = if f.len() == 2 {
                    f.as_bytes()[1] - b'0'
                } else {
                    0
                };
                out.push(make(
                    "number",
                    special::chinese_money(yuan, jiao, fen),
                    "金额",
                    Q_TOP + 3.0,
                    len,
                ));
                out.push(make(
                    "number",
                    upper_with_point(yuan, f),
                    "大写",
                    Q_TOP + 2.0,
                    len,
                ));
                out.push(make(
                    "number",
                    lower_with_point(yuan, f),
                    "中文",
                    Q_TOP + 1.0,
                    len,
                ));
            }
        }
        translation(out)
    }
}

// ------------------------------------------------------------------ 计算器

pub struct CalculatorTranslator {
    tag: String,
    prefix: char,
}

impl CalculatorTranslator {
    pub fn from_config(config: &serde_json::Value, ns: &str) -> Self {
        let prefix = config
            .pointer(&format!("/{ns}/prefix"))
            .or_else(|| config.pointer(&format!("/{ns}/trigger")))
            .and_then(|v| v.as_str())
            .and_then(|s| s.chars().next())
            .unwrap_or('V');
        Self {
            tag: tag_of(config, ns),
            prefix,
        }
    }
}

impl Translator for CalculatorTranslator {
    fn query(
        &mut self,
        input: &str,
        segment: &mut Segment,
        _history: &CommitHistory,
    ) -> Option<Box<dyn TranslationTrait>> {
        if !claims(segment, &self.tag) {
            return None;
        }
        let expr = input.strip_prefix(self.prefix)?;
        let val = eval_expr(expr)?;
        if !val.is_finite() {
            return None;
        }
        let text = format_number(val);
        let c = make("calc", text, "计算", Q_TOP, input.len());
        translation(vec![c])
    }
}

fn format_number(v: f64) -> String {
    let rounded = (v * 1e10).round() / 1e10;
    if (rounded - rounded.round()).abs() < 1e-9 {
        format!("{}", rounded.round() as i64)
    } else {
        let s = format!("{rounded:.10}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// 递归下降四则运算：expr := term (('+'|'-') term)*；term := factor (('*'|'/'|'×'|'÷') factor)*；
/// factor := ('+'|'-') factor | number | '(' expr ')'。非法表达式返回 None。
fn eval_expr(s: &str) -> Option<f64> {
    let chars: Vec<char> = s.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.is_empty() {
        return None;
    }
    let mut p = Parser { chars: &chars, pos: 0 };
    let v = p.expr()?;
    if p.pos != chars.len() {
        return None;
    }
    Some(v)
}

struct Parser<'a> {
    chars: &'a [char],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }
    fn expr(&mut self) -> Option<f64> {
        let mut v = self.term()?;
        while let Some(c) = self.peek() {
            if c == '+' {
                self.pos += 1;
                v += self.term()?;
            } else if c == '-' {
                self.pos += 1;
                v -= self.term()?;
            } else {
                break;
            }
        }
        Some(v)
    }
    fn term(&mut self) -> Option<f64> {
        let mut v = self.factor()?;
        while let Some(c) = self.peek() {
            if c == '*' || c == '×' {
                self.pos += 1;
                v *= self.factor()?;
            } else if c == '/' || c == '÷' {
                self.pos += 1;
                let d = self.factor()?;
                if d == 0.0 {
                    return None;
                }
                v /= d;
            } else {
                break;
            }
        }
        Some(v)
    }
    fn factor(&mut self) -> Option<f64> {
        let c = self.peek()?;
        if c == '+' {
            self.pos += 1;
            return self.factor();
        }
        if c == '-' {
            self.pos += 1;
            return Some(-self.factor()?);
        }
        if c == '(' {
            self.pos += 1;
            let v = self.expr()?;
            if self.peek() != Some(')') {
                return None;
            }
            self.pos += 1;
            return Some(v);
        }
        // 数字（含小数）
        let start = self.pos;
        let mut seen_dot = false;
        while let Some(ch) = self.peek() {
            if ch.is_ascii_digit() {
                self.pos += 1;
            } else if ch == '.' && !seen_dot {
                seen_dot = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return None;
        }
        let s: String = self.chars[start..self.pos].iter().collect();
        s.parse::<f64>().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calc_basic() {
        assert_eq!(eval_expr("1+2*3"), Some(7.0));
        assert_eq!(eval_expr("(1+2)*3"), Some(9.0));
        assert_eq!(eval_expr("10/4"), Some(2.5));
        assert_eq!(eval_expr("1/0"), None);
        assert_eq!(eval_expr("2+"), None);
        assert_eq!(format_number(7.0), "7");
        assert_eq!(format_number(2.5), "2.5");
    }

    #[test]
    fn number_upper() {
        assert_eq!(special::chinese_number_upper(1234), "壹仟贰佰叁拾肆");
        assert_eq!(special::chinese_money(1234, 5, 6), "壹仟贰佰叁拾肆元伍角陆分");
    }

    #[cfg(not(windows))]
    #[test]
    fn civil_date_epoch() {
        assert_eq!(civil_from_days(0), (1970, 1, 1, 4));
    }
}
