//! 极点「特殊输入」的移植（参考 `openkylin/freewb` 的 `src/core/special.{h,cpp}`）。
//!
//! # 许可证与做法
//!
//! 上游是 **MulanPSL-2.0**（木兰宽松许可，允许借鉴实现）。这里只移植**语义**，
//! 用 Rust 重新实现，不逐行翻译 —— 遵循本项目「读懂意图再重写」的原则。
//!
//! # 提供什么
//!
//! * [`expand_time_placeholders`]：把用户词条里的 `$y/$M/$d/$h/$m/$s` 展开成
//!   当前日期时间。典型用法：加词时写 `$y年$M月$d日`，输入该词条就得到当天日期。
//! * [`chinese_number`]：中文小写数字（`123` → `一百二十三`）。
//! * [`chinese_money`]：金额大写（`1234.56` → `壹仟贰佰叁拾肆元伍角陆分`）。
//! * [`chinese_date`]：中文日期（`2026-11-19` → `二〇二六年十一月十九日`）。
//!
//! # 为什么由调用方传时间字段
//!
//! Rust 标准库只有 UTC，取本地时区要额外依赖；而 C++ 侧 `GetLocalTime()`
//! 一行就拿到本地时间。传 6 个整数过来最简单，也彻底避开时区 / 夏令时的坑。

/// 由调用方填好的本地时间（C++ 侧 `GetLocalTime()`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

/// 展开时间占位符。
///
/// | 占位 | 含义 | 宽度 |
/// |------|------|------|
/// | `$y` | 年   | 4 位 |
/// | `$M` | 月   | 2 位（补零） |
/// | `$d` | 日   | 2 位（补零） |
/// | `$h` | 时   | 2 位（补零，24 小时制） |
/// | `$m` | 分   | 2 位（补零） |
/// | `$s` | 秒   | 2 位（补零） |
/// | `$$` | 字面 `$` | — |
///
/// 未知占位（如 `$x`）原样保留，避免把用户词条弄坏。
pub fn expand_time_placeholders(text: &str, t: &DateTime) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut it = text.chars().peekable();
    while let Some(ch) = it.next() {
        if ch != '$' {
            out.push(ch);
            continue;
        }
        match it.peek().copied() {
            Some('$') => {
                it.next();
                out.push('$');
            }
            Some('y') => {
                it.next();
                out.push_str(&format!("{:04}", t.year));
            }
            Some('M') => {
                it.next();
                out.push_str(&format!("{:02}", t.month));
            }
            Some('d') => {
                it.next();
                out.push_str(&format!("{:02}", t.day));
            }
            Some('h') => {
                it.next();
                out.push_str(&format!("{:02}", t.hour));
            }
            Some('m') => {
                it.next();
                out.push_str(&format!("{:02}", t.minute));
            }
            Some('s') => {
                it.next();
                out.push_str(&format!("{:02}", t.second));
            }
            // 未知占位：保留 `$`，下一个字符照常输出
            _ => out.push('$'),
        }
    }
    out
}

const DIGITS: [&str; 10] = [
    "零", "一", "二", "三", "四", "五", "六", "七", "八", "九",
];
const DIGITS_UPPER: [&str; 10] = [
    "零", "壹", "贰", "叁", "肆", "伍", "陆", "柒", "捌", "玖",
];
/// 万进制内的小单位（个位不写单位）。
const UNITS: [&str; 4] = ["", "十", "百", "千"];
/// 万进制节的大单位。
const BIG_UNITS: [&str; 3] = ["", "万", "亿"];
const UNITS_UPPER: [&str; 4] = ["", "拾", "佰", "仟"];
const BIG_UNITS_UPPER: [&str; 3] = ["", "万", "亿"];

/// 年份专用：中文习惯用「〇」而不是「零」（二〇二六年，不是二零二六年）。
const DIGITS_YEAR: [&str; 10] = [
    "〇", "一", "二", "三", "四", "五", "六", "七", "八", "九",
];

/// 把一个 0..=9999 的节转成中文（个位不写「个」）。
///
/// `omit_one_ten`：最高位是「一十」时是否按口语省略「一」（十、十一…）。
/// 小写数字要省略；**财务大写不能省略**（必须「壹拾元整」）。
fn section_to_chinese(
    section: u32,
    digits: &[&str; 10],
    units: &[&str; 4],
    omit_one_ten: bool,
) -> String {
    debug_assert!(section < 10_000);
    let mut out = String::new();
    let mut started = false;
    let mut pending_zero = false;
    for pos in (0..4).rev() {
        let d = (section / 10u32.pow(pos as u32)) % 10;
        if d == 0 {
            if started {
                pending_zero = true;
            }
            continue;
        }
        if pending_zero {
            out.push_str(digits[0]);
            pending_zero = false;
        }
        // 「一十」在最高位按口语省略「一」（十、十一、十二…）
        if !(omit_one_ten && pos == 1 && d == 1 && !started) {
            out.push_str(digits[d as usize]);
        }
        out.push_str(units[pos]);
        started = true;
    }
    out
}

/// 中文小写数字：`0` → 零、`10` → 十、`101` → 一百零一、`12345` → 一万二千三百四十五。
///
/// 只支持 `u64` 能表示的范围；超过「亿亿」的部分按最大节处理（实际用不到）。
pub fn chinese_number(n: u64) -> String {
    chinese_number_impl(n, &DIGITS, &UNITS, &BIG_UNITS, true)
}

/// 中文大写数字（财务体）：`10` → 壹拾、`101` → 壹佰零壹、`1234` → 壹仟贰佰叁拾肆。
///
/// 与 [`chinese_money`] 的区别：不带「元」「整」，也不拆角分 —— 就是纯数字的大写。
/// 与 [`chinese_number`] 的区别有两点：
/// * 字面用 [`DIGITS_UPPER`]（壹贰叁…）而不是小写（一二三…）；
/// * **不省略「壹拾」**。小写中文习惯说「十」「十一」，财务大写必须写「壹拾」「壹拾壹」，
///   否则支票上会被改动（「拾」前添「贰」就变成二十）。
pub fn chinese_number_upper(n: u64) -> String {
    chinese_number_impl(n, &DIGITS_UPPER, &UNITS_UPPER, &BIG_UNITS_UPPER, false)
}

fn chinese_number_impl(
    n: u64,
    digits: &[&str; 10],
    units: &[&str; 4],
    big: &[&str; 3],
    omit_one_ten: bool,
) -> String {
    if n == 0 {
        return digits[0].to_string();
    }
    // 切成 4 位一节，从低到高
    let mut sections: Vec<u32> = Vec::with_capacity(3);
    let mut rest = n;
    while rest > 0 {
        sections.push((rest % 10_000) as u32);
        rest /= 10_000;
    }
    if sections.len() > big.len() {
        sections.truncate(big.len());
    }

    let mut out = String::new();
    let mut need_zero = false; // 高位节之后、当前节需要补「零」
    for idx in (0..sections.len()).rev() {
        let sec = sections[idx];
        if sec == 0 {
            if !out.is_empty() {
                need_zero = true;
            }
            continue;
        }
        if !out.is_empty() && (need_zero || sec < 1000) {
            out.push_str(digits[0]);
        }
        need_zero = false;
        out.push_str(&section_to_chinese(sec, digits, units, omit_one_ten));
        out.push_str(big[idx]);
    }
    out
}

/// 中文日期：`2026-11-19` → 二〇二六年十一月十九日。
///
/// 年按位读（二〇二六），月/日按数值读（十一月、十九日；一月、二日）。
pub fn chinese_date(year: i32, month: u32, day: u32) -> String {
    let mut out = String::new();
    for ch in format!("{:04}", year).chars() {
        if let Some(d) = ch.to_digit(10) {
            out.push_str(DIGITS_YEAR[d as usize]);
        }
    }
    out.push('年');
    out.push_str(&chinese_number(month as u64));
    out.push('月');
    out.push_str(&chinese_number(day as u64));
    out.push('日');
    out
}

/// 金额大写：`(1234, 5, 6)` → 壹仟贰佰叁拾肆元伍角陆分。
///
/// 规则（对齐财务习惯）：
/// * 元、角、分都为零 → `零元整`
/// * 有元无角分 → `X元整`
/// * 有元有角无分 → `X元Y角`
/// * 有元有分 → `X元Y角Z分`（角为零时写「零」）
/// * 无元有角 → `Y角`（后接分则 `Y角Z分`）
/// * 无元无角有分 → `Z分`
pub fn chinese_money(yuan: u64, jiao: u8, fen: u8) -> String {
    let jiao = jiao % 10;
    let fen = fen % 10;
    if yuan == 0 && jiao == 0 && fen == 0 {
        return "零元整".to_string();
    }

    let mut out = String::new();
    if yuan > 0 {
        out.push_str(&chinese_number_upper(yuan));
        out.push('元');
        if jiao == 0 && fen == 0 {
            out.push('整');
            return out;
        }
    }
    if jiao > 0 {
        out.push_str(DIGITS_UPPER[jiao as usize]);
        out.push('角');
    } else if yuan > 0 && fen > 0 {
        // 有元有分但角为零：「X元零Z分」
        out.push_str(DIGITS_UPPER[0]);
    }
    if fen > 0 {
        out.push_str(DIGITS_UPPER[fen as usize]);
        out.push('分');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dt(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> DateTime {
        DateTime {
            year: y,
            month: mo,
            day: d,
            hour: h,
            minute: mi,
            second: s,
        }
    }

    #[test]
    fn expands_time_placeholders() {
        let t = dt(2026, 11, 19, 14, 5, 3);
        assert_eq!(expand_time_placeholders("$y-$M-$d", &t), "2026-11-19");
        assert_eq!(
            expand_time_placeholders("$y年$M月$d日 $h:$m:$s", &t),
            "2026年11月19日 14:05:03"
        );
    }

    #[test]
    fn escapes_dollar_and_keeps_unknown() {
        let t = dt(2026, 1, 2, 3, 4, 5);
        assert_eq!(expand_time_placeholders("$$", &t), "$");
        assert_eq!(expand_time_placeholders("价格$$100", &t), "价格$100");
        // 未知占位原样保留
        assert_eq!(expand_time_placeholders("$x", &t), "$x");
        // 结尾单个 $
        assert_eq!(expand_time_placeholders("abc$", &t), "abc$");
        // 普通文本不受影响
        assert_eq!(expand_time_placeholders("大猫", &t), "大猫");
    }

    #[test]
    fn chinese_numbers_small() {
        assert_eq!(chinese_number(0), "零");
        assert_eq!(chinese_number(1), "一");
        assert_eq!(chinese_number(9), "九");
        assert_eq!(chinese_number(10), "十");
        assert_eq!(chinese_number(11), "十一");
        assert_eq!(chinese_number(19), "十九");
        assert_eq!(chinese_number(20), "二十");
        assert_eq!(chinese_number(99), "九十九");
        assert_eq!(chinese_number(100), "一百");
        assert_eq!(chinese_number(101), "一百零一");
        assert_eq!(chinese_number(110), "一百一十");
        assert_eq!(chinese_number(111), "一百一十一");
        assert_eq!(chinese_number(1000), "一千");
        assert_eq!(chinese_number(1001), "一千零一");
        assert_eq!(chinese_number(1010), "一千零一十");
    }

    #[test]
    fn chinese_numbers_large() {
        assert_eq!(chinese_number(10_000), "一万");
        assert_eq!(chinese_number(10_001), "一万零一");
        assert_eq!(chinese_number(12_345), "一万二千三百四十五");
        assert_eq!(chinese_number(100_000), "十万");
        assert_eq!(chinese_number(1_000_000), "一百万");
        assert_eq!(chinese_number(100_000_000), "一亿");
        assert_eq!(chinese_number(100_000_001), "一亿零一");
        assert_eq!(chinese_number(123_456_789), "一亿二千三百四十五万六千七百八十九");
    }

    #[test]
    fn chinese_money_basic() {
        assert_eq!(chinese_money(0, 0, 0), "零元整");
        assert_eq!(chinese_money(1, 0, 0), "壹元整");
        assert_eq!(chinese_money(10, 0, 0), "壹拾元整");
        assert_eq!(chinese_money(100, 0, 0), "壹佰元整");
        assert_eq!(chinese_money(1234, 0, 0), "壹仟贰佰叁拾肆元整");
        assert_eq!(chinese_money(1234, 5, 6), "壹仟贰佰叁拾肆元伍角陆分");
        assert_eq!(chinese_money(1234, 0, 6), "壹仟贰佰叁拾肆元零陆分");
        assert_eq!(chinese_money(0, 5, 0), "伍角");
        assert_eq!(chinese_money(0, 5, 6), "伍角陆分");
        assert_eq!(chinese_money(0, 0, 6), "陆分");
        assert_eq!(chinese_money(10_000, 0, 0), "壹万元整");
    }

    #[test]
    fn chinese_dates() {
        assert_eq!(chinese_date(2026, 11, 19), "二〇二六年十一月十九日");
        assert_eq!(chinese_date(2026, 1, 1), "二〇二六年一月一日");
        assert_eq!(chinese_date(2026, 10, 10), "二〇二六年十月十日");
    }

    /// 大写数字与金额必须用同一套字面与单位 —— `chinese_money(1234,0,0)`
    /// 去掉「元整」后必须逐字等于 `chinese_number_upper(1234)`。
    /// 这两条以前是两段重复逻辑（money 内联了一份），改一处漏一处就会
    /// 出现「壹仟贰佰叁拾肆元整」和「一千二百三十四」混排的怪结果。
    #[test]
    fn chinese_numbers_upper() {
        assert_eq!(chinese_number_upper(0), "零");
        assert_eq!(chinese_number_upper(1), "壹");
        assert_eq!(chinese_number_upper(10), "壹拾"); // 不省「壹」
        assert_eq!(chinese_number_upper(11), "壹拾壹");
        assert_eq!(chinese_number_upper(100), "壹佰");
        assert_eq!(chinese_number_upper(101), "壹佰零壹");
        assert_eq!(chinese_number_upper(110), "壹佰壹拾");
        assert_eq!(chinese_number_upper(1234), "壹仟贰佰叁拾肆");
        assert_eq!(chinese_number_upper(10_000), "壹万");
        assert_eq!(chinese_number_upper(100_000), "壹拾万");
        assert_eq!(chinese_number_upper(123_456_789), "壹亿贰仟叁佰肆拾伍万陆仟柒佰捌拾玖");

        for n in [1u64, 10, 11, 100, 1001, 1234, 10_000, 100_000, 1_000_001] {
            let money = chinese_money(n, 0, 0);
            let stripped = money.strip_suffix("元整").unwrap_or(&money);
            assert_eq!(stripped, chinese_number_upper(n), "n={n}");
        }
    }
}
