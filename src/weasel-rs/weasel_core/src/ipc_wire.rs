//! IPC 文本协议解析（迁自 `ResponseParser.cpp` 的 `Feed` 与
//! `ContextUpdater.cpp` 的文本字段处理，以及 `WeaselUtility.h` 的转义）。
//!
//! # 协议长什么样
//!
//! 服务端回给前端的是一段**行式文本**，每行 `key.path=value`，以单独一行 `.`
//! 结束：
//!
//! ```text
//! ctx.preedit=ni hao
//! ctx.preedit.cursor=2,5
//! ctx.cand=...（这一段是 boost 序列化的二进制文本，不在这里处理）
//! status.composing=1
//! .
//! ```
//!
//! * `key` 按 `.` 拆成路径，第一段是**动作类型**（`ctx` / `status` / `commit`…），
//!   前端用它决定交给哪个 deserializer；查不到就**静默忽略这一行**
//!   （老前端遇到新字段不会崩，这是协议向前兼容的关键）。
//! * `value` 是原文；只有部分字段需要 `unescape`。
//!
//! # 转义规则（`escape_string` / `unescape_string`）
//!
//! `\` 是转义符：`\n` → 换行、`\t` → 制表符、`\\` → 反斜杠、其它 `\X` → `X`。
//! 末尾孤立的 `\` 直接丢弃（C++ 就是这么写的，保持一致）。

/// 反转义。末尾孤立的 `\` 丢弃。
pub fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other), // \X => X
            None => break,                  // 末尾孤立反斜杠：丢弃
        }
    }
    out
}

/// 转义。与 [`unescape`] 互逆。
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

/// 一行拆成 `(key 路径, value)`。没有 `=`、或 key 为空时返回 `None`
/// （原实现在这两种情况下直接忽略该行）。
pub fn parse_line(line: &str) -> Option<(Vec<&str>, &str)> {
    // 空行与注释行直接跳过（原实现：`line.empty() || line[0] == '#'`）
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let sep = line.find('=')?;
    let key_part = &line[..sep];
    if key_part.is_empty() {
        return None;
    }
    let keys: Vec<&str> = key_part.split('.').collect();
    if keys.is_empty() {
        return None;
    }
    Some((keys, &line[sep + 1..]))
}

/// 加词请求（`ctx.addword=active|word|code|weight`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddWord {
    pub active: bool,
    pub word: String,
    pub code: String,
    pub weight: String,
}

/// 解析 `ctx.addword` 的 value。字段不足 4 段返回 `None`。
pub fn parse_addword(value: &str) -> Option<AddWord> {
    let parts: Vec<&str> = value.split('|').collect();
    if parts.len() < 4 {
        return None;
    }
    Some(AddWord {
        active: parts[0] == "1",
        word: unescape(parts[1]),
        code: unescape(parts[2]),
        weight: unescape(parts[3]),
    })
}

/// 文本字段（`preedit` / `aux`）的一次更新。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextUpdate {
    /// `ctx.preedit=<text>`：整段替换
    Replace { text: String },
    /// `ctx.preedit.cursor=start,end[,cursor]`：高亮区间
    Cursor { start: i32, end: i32, cursor: i32 },
}

/// 解析 `preedit` / `aux` 的字段。
///
/// * 2 段（`ctx.<field>`）→ 整段文本
/// * 3 段且末段是 `cursor` → 高亮区间；**`cursor` 是可选项**，
///   只有两个数时保持默认 0（上游 weasel PR #1943 / 82b50c9 的修复：
///   老代码无条件读第 3 个值，两个元素时越界崩溃）
pub fn parse_text_update(keys: &[&str], value: &str) -> Option<TextUpdate> {
    match keys.len() {
        2 => Some(TextUpdate::Replace {
            text: unescape(value),
        }),
        3 if keys[2] == "cursor" => {
            let nums: Vec<i32> = value
                .split(',')
                .map(|s| s.trim().parse::<i32>().unwrap_or(0))
                .collect();
            if nums.len() < 2 {
                return None;
            }
            Some(TextUpdate::Cursor {
                start: nums[0],
                end: nums[1],
                // 可选字段：缺失时保持 0，绝不越界
                cursor: nums.get(2).copied().unwrap_or(0),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unescape_handles_newline_tab_backslash() {
        assert_eq!(unescape("a\\nb"), "a\nb");
        assert_eq!(unescape("a\\tb"), "a\tb");
        assert_eq!(unescape("a\\\\b"), "a\\b");
        // \X => X
        assert_eq!(unescape("a\\qb"), "aqb");
        // 末尾孤立反斜杠丢弃
        assert_eq!(unescape("ab\\"), "ab");
    }

    #[test]
    fn escape_roundtrips() {
        for s in ["abc", "a\nb", "a\tb", "a\\b", "中文\t混合\n文本"] {
            assert_eq!(unescape(&escape(s)), s, "往返应一致: {s:?}");
        }
    }

    #[test]
    fn parses_key_path_and_value() {
        let (k, v) = parse_line("ctx.preedit.cursor=2,5").unwrap();
        assert_eq!(k, vec!["ctx", "preedit", "cursor"]);
        assert_eq!(v, "2,5");
    }

    #[test]
    fn value_may_contain_equals() {
        // 只按第一个 = 拆，后面的原样保留（某些字段值里会有 =）
        let (k, v) = parse_line("commit=a=b=c").unwrap();
        assert_eq!(k, vec!["commit"]);
        assert_eq!(v, "a=b=c");
    }

    #[test]
    fn ignores_blank_and_comment_lines() {
        assert!(parse_line("").is_none());
        assert!(parse_line("# 注释").is_none());
        assert!(parse_line("no_equals_here").is_none());
        assert!(parse_line("=value").is_none(), "空 key 应忽略");
    }

    #[test]
    fn parses_addword() {
        let a = parse_addword("1|新词|abcd|300").unwrap();
        assert!(a.active);
        assert_eq!(a.word, "新词");
        assert_eq!(a.code, "abcd");
        assert_eq!(a.weight, "300");

        let b = parse_addword("0|词|ab|0").unwrap();
        assert!(!b.active);

        assert!(parse_addword("1|缺字段").is_none());
    }

    #[test]
    fn addword_unescapes_fields() {
        let a = parse_addword("1|a\\tb|x\\ny|1").unwrap();
        assert_eq!(a.word, "a\tb");
        assert_eq!(a.code, "x\ny");
    }

    #[test]
    fn parses_text_replace() {
        let u = parse_text_update(&["ctx", "preedit"], "ni\\nhao").unwrap();
        assert_eq!(
            u,
            TextUpdate::Replace {
                text: "ni\nhao".to_string()
            }
        );
    }

    #[test]
    fn parses_cursor_with_three_numbers() {
        let u = parse_text_update(&["ctx", "preedit", "cursor"], "2,5,3").unwrap();
        assert_eq!(
            u,
            TextUpdate::Cursor {
                start: 2,
                end: 5,
                cursor: 3
            }
        );
    }

    #[test]
    fn cursor_field_is_optional() {
        // 上游 PR #1943 的修复点：只有两个数时不能越界
        let u = parse_text_update(&["ctx", "aux", "cursor"], "1,4").unwrap();
        assert_eq!(
            u,
            TextUpdate::Cursor {
                start: 1,
                end: 4,
                cursor: 0
            }
        );
    }

    #[test]
    fn cursor_with_too_few_numbers_is_rejected() {
        assert!(parse_text_update(&["ctx", "preedit", "cursor"], "2").is_none());
        assert!(parse_text_update(&["ctx", "preedit", "cursor"], "").is_none());
    }
}
