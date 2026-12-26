//! 输入串形态判定：数字键该「按屏幕位置选词」，还是该交回引擎继续组字。
//!
//! # 为什么需要这个
//!
//! 2026-11-19 实测出来的一个硬冲突：
//!
//! * `RimeWithWeasel.cpp::ProcessKeyEvent` 里有一段「位置化选词」——按数字键
//!   等于「选屏幕上第 N 个候选」（为了修正调序后 RIME 序号与屏幕对不上的问题）。
//! * 这段跑在 `rime_api->process_key()` **之前**，只要 `m_remap` 里还有本会话的
//!   映射就直接 `return TRUE`。
//! * 可 Rime 的正常顺序是 `recognizer`（processor 链里排在 `selector` 之前）
//!   先判断这个键能不能**继续扩展输入串**：能就 `push_input`，`\12`、`/10`
//!   都靠这一步。
//!
//! 两边一撞，症状是：`\1` 出 4 条候选后按 `2`，直接被当成「选第 2 条」上屏
//! 「壹元整」，`recognizer` 永远接不到第二个数字；连官方符号表 `/10`
//! 也打不出来（`/` 后按 `1` 就上屏「、」）。
//!
//! # 判据
//!
//! 看当前输入串里有没有「字母 / 数字以外的字符」：
//!
//! * 纯字母（五笔编码 `lgyi`）→ 不是前缀模式，位置化选词照常生效（行为不变）；
//! * 含 `\`、`/`、`.` 等符号 → 一定是多字符前缀模式，数字键必须交回引擎；
//! * 空串 → 不是前缀模式（此时也没有候选可选）。
//!
//! UTF-8 多字节字符（中文标点、全角符号）同样算「非字母数字」—— 落进前缀模式
//! 是对的：那类输入本来也不该让数字键去选词。
//!
//! # 为什么放这里
//!
//! 纯字符串逻辑，放 C++ 里只能靠人工 review；放 Rust 能写单测把所有边界钉死
//! （空串、纯字母、纯数字、含反斜杠、含小数点、中文、超长串）。跨语言开销是
//! 一次 `extern "C"` 调用 + 一次 `CStr` 扫描，只在数字键上走，可忽略。

/// `true` 表示当前输入串处于「多字符前缀模式」，数字键应交回引擎。
///
/// 与 C++ 侧原内联判断逐字符等价：
/// `(c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9')`
/// —— 只要出现一个不满足的字符就返回 `true`。
pub fn is_prefix_mode(input: &str) -> bool {
    !input.chars().all(|c| c.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_input_is_not_prefix_mode() {
        // 空串时既没有候选也没有组字，位置化选词本来就不会命中；
        // 返回 false 让调用方保持原路径。
        assert!(!is_prefix_mode(""));
    }

    #[test]
    fn pure_letters_are_not_prefix_mode() {
        // 五笔编码：行为必须与改动前完全一致，否则调序后按数字会错位。
        assert!(!is_prefix_mode("lgyi"));
        assert!(!is_prefix_mode("a"));
        assert!(!is_prefix_mode("abcdefghijklmnopqrstuvwxyz"));
        // 大写字母（uppercase 模式）也算可组字编码。
        assert!(!is_prefix_mode("ABC"));
    }

    #[test]
    fn pure_digits_are_not_prefix_mode() {
        // 数字串本身不是引导符输入；让它走原路径。
        assert!(!is_prefix_mode("1234"));
        assert!(!is_prefix_mode("0"));
    }

    #[test]
    fn backslash_prefix_is_prefix_mode() {
        // 本次修复的主角：`\1234` 的每一个中间态都必须交回引擎。
        assert!(is_prefix_mode("\\"));
        assert!(is_prefix_mode("\\1"));
        assert!(is_prefix_mode("\\12"));
        assert!(is_prefix_mode("\\1234"));
        assert!(is_prefix_mode("\\1234."));
        assert!(is_prefix_mode("\\1234.56"));
    }

    #[test]
    fn slash_prefix_is_prefix_mode() {
        // 官方符号表：`/1`、`/10`、`/fh` 同一套机制。
        assert!(is_prefix_mode("/"));
        assert!(is_prefix_mode("/1"));
        assert!(is_prefix_mode("/10"));
        assert!(is_prefix_mode("/fh"));
    }

    #[test]
    fn tilde_and_tick_prefixes_are_prefix_mode() {
        // ~ 以形查音、` 精准造词 —— 同样靠 recognizer 续接输入。
        assert!(is_prefix_mode("~"));
        assert!(is_prefix_mode("~a"));
        assert!(is_prefix_mode("`"));
        assert!(is_prefix_mode("a`b"));
    }

    #[test]
    fn mixed_alnum_with_symbol_is_prefix_mode() {
        assert!(is_prefix_mode("a1\\"));
        assert!(is_prefix_mode("1234."));
        assert!(is_prefix_mode("ab-cd"));
    }

    #[test]
    fn non_ascii_is_prefix_mode() {
        // UTF-8 多字节：中文标点 / 全角符号都不该让数字键去选词。
        assert!(is_prefix_mode("、"));
        assert!(is_prefix_mode("。，"));
        assert!(is_prefix_mode("壹"));
    }

    #[test]
    fn whitespace_is_prefix_mode() {
        assert!(is_prefix_mode(" "));
        assert!(is_prefix_mode("ab cd"));
    }

    #[test]
    fn very_long_input_does_not_panic() {
        let long: String = std::iter::repeat('a').take(10_000).collect();
        assert!(!is_prefix_mode(&long));
        let long_sym = format!("\\{}", long);
        assert!(is_prefix_mode(&long_sym));
    }
}
