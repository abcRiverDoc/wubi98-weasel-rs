//! 码表行解析（迁自 `src/weasel/RimeWithWeasel/DictEditor.cpp` 的
//! `ParseEntryLine` 及其辅助函数）。
//!
//! # 为什么要迁这一层
//!
//! 候选的删除 / 调序 / 加词最终都要落到「改码表里的某一行」。这个解析器是
//! 全部写操作的地基，而它同时要兼容几种历史写法：
//!
//! * 声明了 `columns:` 的码表（列序由文件头决定，不能写死）
//! * 没声明列的老码表 —— 要**靠内容猜**（`a<TAB>工` 这种「码在前」）
//! * 权重列可能不存在、可能是空串、可能带正负号
//! * 四列以上时，后面的 stem / 备注列必须原样保留，不能丢
//!
//! 这些分支之间互相影响（比如「未声明 + 码在前」时 `rest` 不填），
//! 所以逐条照搬原实现，不做"优化"。
//!
//! # 与 C++ 的对应
//!
//! | C++ | 这里 |
//! |---|---|
//! | `Trim` | `trim`（同样把 `<= ' '` 都算空白） |
//! | `SplitFields` | `split_fields`（**有 tab 与无 tab 是两套规则**） |
//! | `IsCodeLike` / `ContainsNonAscii` | 同名 |
//! | `ParseEntryLine` | `parse_entry_line` |

/// 归一化后的词条三元组。`rest` 保存第 4 列起的原始内容（stem / 备注等）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    pub text: String,
    pub code: String,
    pub rest: String,
    pub has_weight: bool,
    pub weight: i32,
}

impl Entry {
    pub fn same_pair(&self, other: &Entry) -> bool {
        self.text == other.text && self.code == other.code
    }
}

/// 码表声明的列顺序；`declared = false` 时按行内容猜（见 `parse_entry_line`）。
#[derive(Debug, Clone, Copy)]
pub struct ColumnMap {
    pub declared: bool,
    pub text_col: i32,
    pub code_col: i32,
    pub weight_col: i32,
}

impl Default for ColumnMap {
    fn default() -> Self {
        Self {
            declared: false,
            text_col: 0,
            code_col: 1,
            weight_col: 2,
        }
    }
}

/// 去首尾空白。注意 C++ 用的是 `<= ' '`（含 `\t \r \n \v \f`），这里保持一致 ——
/// 若只用 `char::is_whitespace` 会把全角空格也当空白，与 C++ 行为不一致。
pub fn trim(s: &str) -> &str {
    let b = s.as_bytes();
    let mut start = 0;
    let mut end = b.len();
    while start < end && b[start] <= b' ' {
        start += 1;
    }
    while end > start && b[end - 1] <= b' ' {
        end -= 1;
    }
    &s[start..end]
}

pub fn contains_non_ascii(s: &str) -> bool {
    s.bytes().any(|c| c > 0x7f)
}

/// 编码列通常只含字母数字。
pub fn is_code_like(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric())
}

/// 只把 ASCII 大写字母转小写，其余字节**原样保留**。
///
/// 不能直接 `bytes().map(|b| b as char)` —— 那会把 UTF-8 多字节字符拆成
/// 单个字节再当 char，中文会被毁成 "å·¥" 这种乱码（第一版实现就踩了这个坑）。
/// C++ 的 `Lower` 本来就是逐字节只改 A-Z，这里等价实现。
pub fn lower(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    for b in s.bytes() {
        out.push(if b.is_ascii_uppercase() { b + 32 } else { b });
    }
    // 输入是合法 UTF-8，只改了 ASCII 字节，结果仍是合法 UTF-8。
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// 切分字段。**两套规则，与 C++ 完全一致**：
///
/// * 含制表符 → 只按 `\t` 切，**保留空字段**（码表本来就是 tab 分隔，
///   空列代表「这一列没写」，不能被合并掉）；
/// * 不含制表符 → 按 ` ` / `\t` 切，**跳过空段**（兼容用空格对齐的老文件）。
pub fn split_fields(line: &str) -> Vec<&str> {
    if line.contains('\t') {
        line.split('\t').collect()
    } else {
        let mut out = Vec::new();
        let b = line.as_bytes();
        let mut start = 0usize;
        loop {
            // 找下一个空格或制表符
            let mut pos = start;
            while pos < b.len() && b[pos] != b' ' && b[pos] != b'\t' {
                pos += 1;
            }
            if pos >= b.len() {
                // C++ 在末尾会无条件 push 一次 substr(start)，
                // 所以「以空格结尾」时这里会多一个空串 —— 保持一致。
                out.push(&line[start..]);
                break;
            }
            if pos > start {
                out.push(&line[start..pos]);
            }
            start = pos + 1;
        }
        out
    }
}

pub fn join_tabs(parts: &[&str]) -> String {
    parts.join("\t")
}

/// 解析一行词条。不是词条行（空行/注释/字段不足）返回 `None`。
pub fn parse_entry_line(line: &str, cols: &ColumnMap) -> Option<Entry> {
    let trimmed = trim(line);
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let parts = split_fields(trimmed);
    if parts.len() < 2 {
        return None;
    }

    let mut text_col = cols.text_col;
    let mut code_col = cols.code_col;
    let weight_col = cols.weight_col;

    // 未声明 columns 的老码表：靠内容猜。
    // `a<TAB>工` 这种「码在前」的写法在五笔码表里很常见，
    // 判据是第一列纯字母数字、第二列含非 ASCII。
    let mut code_first = false;
    if !cols.declared {
        code_first = is_code_like(parts[0]) && contains_non_ascii(parts[1]);
    }
    if !cols.declared && code_first {
        std::mem::swap(&mut text_col, &mut code_col);
    }

    let at = |idx: i32| -> &str {
        if idx >= 0 && (idx as usize) < parts.len() {
            parts[idx as usize]
        } else {
            ""
        }
    };

    let tv = at(text_col);
    let cv = at(code_col);
    if tv.is_empty() || cv.is_empty() {
        return None;
    }

    let mut out = Entry {
        text: tv.to_string(),
        code: lower(cv),
        rest: String::new(),
        has_weight: false,
        weight: 0,
    };

    // 权重列：空串不算；只有「可选的符号 + 全数字」才算数值，
    // 否则（比如写了个备注）就当没有权重。
    let w = at(weight_col);
    if !w.is_empty() {
        let bytes = w.as_bytes();
        let start = if bytes[0] == b'-' || bytes[0] == b'+' {
            1
        } else {
            0
        };
        let numeric = start <= bytes.len()
            && bytes[start..].iter().all(|c| c.is_ascii_digit())
            && bytes.len() > start;
        if numeric {
            out.has_weight = true;
            out.weight = w.parse::<i32>().unwrap_or(0);
        }
    }

    // 权重列之后的剩余列原样保留（stem / 备注）。
    // 注意条件：只有「声明了列序」或「不是码在前」时才收 rest —— 与 C++ 一致。
    let next = (weight_col + 1) as usize;
    if (cols.declared || !code_first) && next < parts.len() {
        out.rest = join_tabs(&parts[next..]);
    }

    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declared() -> ColumnMap {
        ColumnMap {
            declared: true,
            text_col: 0,
            code_col: 1,
            weight_col: 2,
        }
    }

    #[test]
    fn parses_standard_line() {
        let e = parse_entry_line("工\ta\t100", &declared()).unwrap();
        assert_eq!(e.text, "工");
        assert_eq!(e.code, "a");
        assert!(e.has_weight);
        assert_eq!(e.weight, 100);
    }

    #[test]
    fn uppercases_in_code_are_lowered() {
        let e = parse_entry_line("工\tA", &declared()).unwrap();
        assert_eq!(e.code, "a");
    }

    #[test]
    fn skips_comments_and_blank_lines() {
        assert!(parse_entry_line("# 注释", &declared()).is_none());
        assert!(parse_entry_line("   ", &declared()).is_none());
        assert!(parse_entry_line("只有一列", &declared()).is_none());
    }

    #[test]
    fn guesses_code_first_when_columns_undeclared() {
        // 未声明列序 + `a<TAB>工` → 自动把 code 当第 0 列
        let e = parse_entry_line("a\t工", &ColumnMap::default()).unwrap();
        assert_eq!(e.text, "工");
        assert_eq!(e.code, "a");
    }

    #[test]
    fn keeps_declared_order_even_if_code_looks_first() {
        // 声明了列序就照办，不再猜
        let e = parse_entry_line("ab\t工", &declared()).unwrap();
        assert_eq!(e.text, "ab");
        assert_eq!(e.code, "工");
    }

    #[test]
    fn non_numeric_weight_is_ignored() {
        let e = parse_entry_line("工\ta\t备注", &declared()).unwrap();
        assert!(!e.has_weight);
        assert_eq!(e.weight, 0);
    }

    #[test]
    fn negative_weight_is_parsed() {
        let e = parse_entry_line("工\ta\t-5", &declared()).unwrap();
        assert!(e.has_weight);
        assert_eq!(e.weight, -5);
    }

    #[test]
    fn rest_keeps_stem_columns() {
        let e = parse_entry_line("工\ta\t100\tstem1\t备注", &declared()).unwrap();
        assert_eq!(e.text, "工");
        assert_eq!(e.code, "a");
        assert_eq!(e.rest, "stem1\t备注");
    }

    #[test]
    fn space_separated_legacy_line_is_split_and_empties_dropped() {
        // 无 tab → 按空格切，连续空格不产生空字段
        let parts = split_fields("工   a   100");
        assert_eq!(parts, vec!["工", "a", "100"]);
        let e = parse_entry_line("工   a   100", &declared()).unwrap();
        assert_eq!(e.text, "工");
        assert_eq!(e.code, "a");
        assert_eq!(e.weight, 100);
    }

    #[test]
    fn tab_split_keeps_empty_fields() {
        // 有空列（比如没有权重但后面有 stem）时不能把空列吃掉
        let parts = split_fields("工\ta\t\tstem");
        assert_eq!(parts, vec!["工", "a", "", "stem"]);
        let e = parse_entry_line("工\ta\t\tstem", &declared()).unwrap();
        assert!(!e.has_weight);
        assert_eq!(e.rest, "stem");
    }

    #[test]
    fn trim_matches_cpp_whitespace_set() {
        // C++ 用 <= ' '，所以 \r \t \n 都算空白；普通空格当然也算
        assert_eq!(trim(" \t\r\n工\n\t "), "工");
    }
}
