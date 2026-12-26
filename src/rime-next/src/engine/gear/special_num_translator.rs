//! `\` + 数字 → 中文数字 / 金额大写 / 中文日期（输入入口）。
//!
//! # 为什么需要这一层
//!
//! 极点「特殊输入」的中文数字算法早就移植进了 `weasel_core::special`
//! （`chinese_number` / `chinese_money` / `chinese_date`），但**一直没有按键入口**：
//! 算法只能被 C ABI 调，用户在键盘上敲不出来。这里补上入口。
//!
//! 算法本体不复制第二份 —— 通过 `#[path]` 直接引用 `weasel_core` 那份源码
//! （它零外部依赖，纯函数）。两个 crate 共用同一文件，改一处两边同时生效，
//! 不会出现「C ABI 算出来是壹拾、引擎算出来是拾」这种分裂。
//!
//! # 为什么不是 punct 机制
//!
//! Rime 的 `PunctSegmentor` 只为**单字符**建段（`Segment::new(k, k + 1)`），
//! `\1234` 这种多字符输入不会被整段识别 —— 它会被拆成 `\`（punct）+ `1234`
//! （abc），`\` 还可能被 punctuator 直接上屏。所以必须自己建段。
//!
//! # 分工
//!
//! * `special_num` 配置节点里的 `patterns` 由 `matcher@special_num` 读取，
//!   把整段 `\1234` 标上 tag；正则要求「≥2 位整数」或「带小数点」，
//!   这样 `\1`~`\9` 仍然走原来的符号表（① ② ③ …），一个都没抢。
//! * 本翻译器按 tag 认领该段，产出候选。
//!
//! # 候选顺序
//!
//! 整数：大写 → 金额 → 小写中文 → 原样；
//! 带小数：金额 → 大写 → 小写中文 → 原样（有小数时金额才是主诉求）。
//!
//! 形如 `\20261119` 的 8 位合法日期会**额外**补两条日期候选，排最后，
//! 不影响主候选顺序 —— 这类数字同时是大写数字和日期，让用户自己选。

// 与 `weasel_core/src/special.rs` 共用同一份源码（`..` 层级：
// gear → engine → src → rime-next → src，再进 weasel-rs）。
#[path = "../../../../weasel-rs/weasel_core/src/special.rs"]
mod special;

use crate::engine::candidate::Candidate;
use crate::engine::commit_history::CommitHistory;
use crate::engine::gear::translation::{Translation as TranslationTrait, VecTranslation};
use crate::engine::gear::translator::Translator;
use crate::engine::segmentation::Segment;

/// 候选类型（与方案里的 tag 同名，便于排障日志对照）。
const KIND: &str = "special_num";

/// 引导符。与 `mysymbols.yaml` 的 `\1`~`\9` 同一个字符，靠「位数」区分：
/// 单字符继续给符号表，≥2 位才归本翻译器。
const PREFIX: char = '\\';

/// 候选质量分。数值本身无意义，只要保证降序即可（`Menu` 按 quality 排序）。
const Q_PRIMARY: f64 = 5.0;
const Q_SECOND: f64 = 4.0;
const Q_THIRD: f64 = 3.0;
const Q_RAW: f64 = 2.0;
const Q_EXTRA: f64 = 1.5;

/// `\` + 数字的翻译器。
pub struct SpecialNumTranslator {
    tag: String,
}

impl SpecialNumTranslator {
    pub fn new(tag: impl Into<String>) -> Self {
        Self { tag: tag.into() }
    }

    /// 从方案配置读 `tag`（`special_num: { tag: special_num }`）。
    /// 缺省用命名空间本身，与 Rime 其他组件的约定一致。
    pub fn from_config(config: &serde_json::Value, name_space: &str) -> Self {
        let tag = config
            .pointer(&format!("/{name_space}/tag"))
            .and_then(|v| v.as_str())
            .unwrap_or(name_space);
        Self::new(tag)
    }
}

impl Translator for SpecialNumTranslator {
    fn query(
        &mut self,
        input: &str,
        segment: &mut Segment,
        _history: &CommitHistory,
    ) -> Option<Box<dyn TranslationTrait>> {
        // 只认领自己那段：别的段即便长得像也不碰。
        if !segment.tags.iter().any(|t| t == &self.tag) {
            return None;
        }
        let body = input.strip_prefix(PREFIX)?;
        let cands = build_candidates(body, input.len())?;
        if cands.is_empty() {
            return None;
        }
        // 注意：**不设 `segment.prompt`**。设了之后输入区会显示提示文字而不是
        // 用户真正敲的 `\1234`，反而看不出自己打到第几位。
        Some(Box::new(VecTranslation::new(cands)))
    }
}

// ------------------------------------------------------------------ 候选生成

fn push(out: &mut Vec<Candidate>, text: String, comment: &str, quality: f64, len: usize) {
    out.push(Candidate::new(KIND, 0, len, text, quality).with_comment(comment));
}

/// 把 `\` 后面的部分（如 `1234` / `1234.56`）转成候选。
///
/// 返回 `None` 表示这段不该由本翻译器处理（空、非数字、小数超过 2 位等），
/// 交给后续翻译器 / 兜底回显。
fn build_candidates(body: &str, len: usize) -> Option<Vec<Candidate>> {
    let (int_part, frac) = match body.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (body, None),
    };
    if int_part.is_empty() || !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // u64 上限约 1.8e19；超长金额在实际场景里不存在，溢出就放弃这段。
    let yuan: u64 = int_part.parse().ok()?;

    let mut out: Vec<Candidate> = Vec::with_capacity(6);
    match frac {
        None => {
            push(&mut out, special::chinese_number_upper(yuan), "大写", Q_PRIMARY, len);
            push(&mut out, special::chinese_money(yuan, 0, 0), "金额", Q_SECOND, len);
            push(&mut out, special::chinese_number(yuan), "中文", Q_THIRD, len);
            push(&mut out, body.to_string(), "原样", Q_RAW, len);
            if let Some((y, m, d)) = as_ymd(body) {
                // 这里把 `〇` 换成 `零`：`chinese_date` 用的是正字「二〇二六年」，
                // 但 `〇`(U+3007) **不在 GB2312 字符集内**，而主链路默认开着
                // `GB2312` 开关（`states: [ 扩, 常 ]` reset 1 = 常），
                // `native_filter@new_spelling` 的 `keep()` 会把它整条滤掉 ——
                // 症状就是「候选算术上有 6 条，界面上只有 5 条且没有任何报错」。
                // 换「零」后既能过字符集过滤，又和日常写法「二零二六年」一致。
                // 算法层（`special::chinese_date`）保持「〇」不变，它还要给 C ABI 用。
                push(
                    &mut out,
                    special::chinese_date(y, m, d).replace('〇', "零"),
                    "日期",
                    Q_EXTRA,
                    len,
                );
                push(
                    &mut out,
                    format!("{y:04}-{m:02}-{d:02}"),
                    "日期",
                    Q_EXTRA - 0.1,
                    len,
                );
            }
        }
        Some(f) => {
            // 金额只到「分」，3 位以上小数没有财务含义；这类输入交给兜底回显。
            if f.is_empty() || f.len() > 2 || !f.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let jiao = f.as_bytes()[0] - b'0';
            let fen = if f.len() == 2 {
                f.as_bytes()[1] - b'0'
            } else {
                0
            };
            push(
                &mut out,
                special::chinese_money(yuan, jiao, fen),
                "金额",
                Q_PRIMARY,
                len,
            );
            push(&mut out, upper_with_point(yuan, f), "大写", Q_SECOND, len);
            push(&mut out, lower_with_point(yuan, f), "中文", Q_THIRD, len);
            push(&mut out, body.to_string(), "原样", Q_RAW, len);
        }
    }
    Some(out)
}

/// `1234.56` → `壹仟贰佰叁拾肆点伍陆`（整数照大写读，小数逐位读）。
fn upper_with_point(yuan: u64, frac: &str) -> String {
    let mut s = special::chinese_number_upper(yuan);
    s.push('点');
    for b in frac.bytes() {
        s.push_str(&special::chinese_number_upper((b - b'0') as u64));
    }
    s
}

/// `1234.56` → `一千二百三十四点五六`。
fn lower_with_point(yuan: u64, frac: &str) -> String {
    let mut s = special::chinese_number(yuan);
    s.push('点');
    for b in frac.bytes() {
        s.push_str(&special::chinese_number((b - b'0') as u64));
    }
    s
}

/// 8 位合法 `YYYYMMDD` → 日期三元组；否则 `None`。
///
/// 做真实日历校验（含闰年），避免把 8 位金额误判成日期。
fn as_ymd(s: &str) -> Option<(i32, u32, u32)> {
    if s.len() != 8 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let y: i32 = s[0..4].parse().ok()?;
    let m: u32 = s[4..6].parse().ok()?;
    let d: u32 = s[6..8].parse().ok()?;
    if !(1900..=2100).contains(&y) || !(1..=12).contains(&m) || d < 1 {
        return None;
    }
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let max = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => return None,
    };
    if d > max {
        return None;
    }
    Some((y, m, d))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::gear::translation::drain_opt;

    fn seg_with_tag() -> Segment {
        let mut s = Segment::new(0, 5);
        s.tags.push("special_num".to_string());
        s
    }

    fn texts(input: &str) -> Vec<String> {
        let mut t = SpecialNumTranslator::new("special_num");
        let seg = seg_with_tag();
        let mut seg = seg;
        drain_opt(t.query(input, &mut seg, &CommitHistory::new()))
            .into_iter()
            .map(|c| c.text)
            .collect()
    }

    #[test]
    fn integer_gives_four_forms_in_order() {
        let got = texts("\\1234");
        assert_eq!(got[0], "壹仟贰佰叁拾肆", "首条是大写数字");
        assert_eq!(got[1], "壹仟贰佰叁拾肆元整", "次条是金额");
        assert_eq!(got[2], "一千二百三十四", "第三条是小写中文");
        assert_eq!(got[3], "1234", "末条原样");
        assert_eq!(got.len(), 4, "4 位数字不是合法日期，不该多出日期候选");
    }

    #[test]
    fn decimal_puts_money_first() {
        let got = texts("\\1234.56");
        assert_eq!(got[0], "壹仟贰佰叁拾肆元伍角陆分");
        assert_eq!(got[1], "壹仟贰佰叁拾肆点伍陆");
        assert_eq!(got[2], "一千二百三十四点五六");
        assert_eq!(got[3], "1234.56");
    }

    #[test]
    fn one_decimal_digit_is_still_valid() {
        let got = texts("\\0.5");
        assert_eq!(got[0], "伍角", "无元有角");
        assert!(got.contains(&"零点伍".to_string()));
    }

    #[test]
    fn ten_is_not_abbreviated() {
        // 财务大写不能写成「拾」：支票上「拾」前添「贰」就变二十。
        assert!(texts("\\10").contains(&"壹拾".to_string()));
        assert!(texts("\\10").contains(&"壹拾元整".to_string()));
    }

    #[test]
    fn eight_digit_date_appends_extra_candidates() {
        let got = texts("\\20261119");
        assert_eq!(got[0], "贰仟零贰拾陆万壹仟壹佰壹拾玖", "主候选仍是大写数字");
        // 用「零」不用「〇」：`〇` 不在 GB2312 内，会被主链路的字符集过滤整条滤掉。
        assert!(
            got.contains(&"二零二六年十一月十九日".to_string()),
            "日期候选要用 GB2312 内的字，实际: {got:?}"
        );
        assert!(got.contains(&"2026-11-19".to_string()));
        assert_eq!(got.len(), 6);
    }

    #[test]
    fn invalid_date_does_not_add_candidates() {
        // 2026-11-31 不存在
        let got = texts("\\20261131");
        assert_eq!(got.len(), 4, "非法日期不该补日期候选");
    }

    #[test]
    fn rejects_non_numeric_and_too_many_decimals() {
        assert!(build_candidates("abc", 4).is_none());
        assert!(build_candidates("", 1).is_none());
        assert!(build_candidates("12.345", 6).is_none(), "3 位小数没有财务含义");
        assert!(build_candidates("1.", 2).is_none());
    }

    #[test]
    fn ignores_segments_without_our_tag() {
        let mut t = SpecialNumTranslator::new("special_num");
        let mut seg = Segment::new(0, 5); // 无 tag
        assert!(t.query("\\1234", &mut seg, &CommitHistory::new()).is_none());
    }

    #[test]
    fn ignores_input_without_prefix() {
        let mut t = SpecialNumTranslator::new("special_num");
        let mut seg = seg_with_tag();
        assert!(t.query("1234", &mut seg, &CommitHistory::new()).is_none());
    }

    #[test]
    fn candidates_cover_the_whole_segment() {
        let mut t = SpecialNumTranslator::new("special_num");
        let mut seg = seg_with_tag();
        for c in drain_opt(t.query("\\1234", &mut seg, &CommitHistory::new())) {
            assert_eq!((c.start, c.end), (0, 5), "坐标相对本段，覆盖整段");
            assert_eq!(c.kind, KIND);
        }
    }
}
