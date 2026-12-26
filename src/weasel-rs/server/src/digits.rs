//! 数字转中文（大写金额），逐行对齐 C++ `RimeWithWeasel.cpp::DigitsToChinese`
//! 与 `_BuildNumCandidates`。
//!
//! 这里有意为之「不聪明」：口语里 10 的小写写作「十」而不是「一十」、
//! 万/亿位为 0 时仍保留节单位。任何「优化」都会改变已上屏文本，
//! 必须通过 golden 测试才准改。

const NUM_UPPER: [char; 10] = ['零', '壹', '贰', '叁', '肆', '伍', '陆', '柒', '捌', '玖'];
const NUM_LOWER: [char; 10] = ['零', '一', '二', '三', '四', '五', '六', '七', '八', '九'];

const UNIT_UPPER: [&str; 13] = [
    "", "拾", "佰", "仟", "万", "拾", "佰", "仟", "亿", "拾", "佰", "仟", "万",
];
const UNIT_LOWER: [&str; 13] = [
    "", "十", "百", "千", "万", "十", "百", "千", "亿", "十", "百", "千", "万",
];

/// 把纯数字串读成中文。`upper` 决定用「壹贰叁」还是「一二三」。
///
/// * 空串 → `None`（C++ 调用方本来就不会对空 buf 调用）
/// * 全 0 → `Some("零")`
/// * 有效位超过 12 → `None`（超过千亿不硬算）
pub fn digits_to_chinese(digits: &str, upper: bool) -> Option<String> {
    if digits.is_empty() {
        return None;
    }
    let bytes = digits.as_bytes();
    if !bytes.iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // C++ find_first_not_of('0') == npos 时直接返回 L"零"。
    let Some(st) = bytes.iter().position(|&b| b != b'0') else {
        return Some("零".to_string());
    };
    let s = &digits[st..];
    if s.len() > 12 {
        return None;
    }

    let num = if upper { &NUM_UPPER } else { &NUM_LOWER };
    let unit = if upper { &UNIT_UPPER } else { &UNIT_LOWER };

    let mut out = String::new();
    let mut zero_pending = false;
    let n = s.len();
    for (i, ch) in s.bytes().enumerate() {
        let d = (ch - b'0') as usize;
        let pos = n - 1 - i;
        if d == 0 {
            zero_pending = true;
            // 万 / 亿 位上即使是 0 也要保留节单位（十万、十亿）
            if pos == 4 || pos == 8 {
                out.push_str(unit[pos]);
                zero_pending = false;
            }
            continue;
        }
        if zero_pending && !out.is_empty() {
            out.push(num[0]);
        }
        zero_pending = false;
        // 口语习惯：小写「十」前面不写「一」（10 → 十，不是一十）
        if !upper && d == 1 && pos == 1 && out.is_empty() {
            out.push_str(unit[pos]);
            continue;
        }
        out.push(num[d]);
        out.push_str(unit[pos]);
    }
    Some(out)
}

/// C++ `_BuildNumCandidates()` 的等价实现。
/// 顺序：大写 / 金额 / 中文 / 原样。
pub fn num_candidates(digits: &str) -> Vec<String> {
    let mut out = Vec::new();
    if digits.is_empty() {
        return out;
    }
    if let Some(up) = digits_to_chinese(digits, true) {
        out.push(up.clone());
        out.push(format!("{up}元整"));
    }
    if let Some(lo) = digits_to_chinese(digits, false) {
        out.push(lo);
    }
    out.push(digits.to_string());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn golden_1234_matches_cpp_server() {
        assert_eq!(
            num_candidates("1234"),
            vec!["壹仟贰佰叁拾肆", "壹仟贰佰叁拾肆元整", "一千二百三十四", "1234"]
        );
    }

    #[test]
    fn golden_10_lower_omits_leading_yi() {
        assert_eq!(digits_to_chinese("10", false).as_deref(), Some("十"));
        assert_eq!(digits_to_chinese("10", true).as_deref(), Some("壹拾"));
    }

    #[test]
    fn zero_and_internal_zero() {
        assert_eq!(digits_to_chinese("0", true).as_deref(), Some("零"));
        assert_eq!(digits_to_chinese("000", false).as_deref(), Some("零"));
        assert_eq!(digits_to_chinese("105", false).as_deref(), Some("一百零五"));
        assert_eq!(digits_to_chinese("10000", false).as_deref(), Some("一万"));
        // 以下两条刻意保留 C++ 现状（pos=5/9 取 unit「拾/十」，
        // 下一位 0 在 pos=4/8 再补「万/亿」）——R1 是等价移植，不是改算法。
        assert_eq!(digits_to_chinese("100000", false).as_deref(), Some("一十万"));
        assert_eq!(digits_to_chinese("1000000000", false).as_deref(), Some("一十亿万"));
    }

    #[test]
    fn too_long_returns_none() {
        assert_eq!(digits_to_chinese("1234567890123", true), None);
        assert_eq!(num_candidates("1234567890123"), vec!["1234567890123"]);
    }
}
