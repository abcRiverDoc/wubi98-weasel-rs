//! 码表写操作（迁自 `DictEditor.cpp` 的 `ReplaceWeightInLine` /
//! `MakeEntryLine` / `WriteLines` / `DeleteHit` / `SetWeight`）。
//!
//! # 三个必须照搬的安全细节
//!
//! 1. **先写临时文件再原子替换**。直接往原文件写，一旦中途断电/被杀，
//!    37 万行的主码表就毁了。C++ 用 `MoveFileExW(REPLACE_EXISTING |
//!    WRITE_THROUGH)`，这里用 `fs::rename`（Windows 上 Rust 底层同样是
//!    `MoveFileExW` + `REPLACE_EXISTING`）。
//! 2. **保留原文件的 BOM / 行尾 / 末尾换行**。否则改一次权重，整份码表在
//!    git 里会显示成"全文修改"。
//! 3. **写前校验目标行**。文件可能被外部改过（用户手编、另一个工具），
//!    这时按行号删会删错。所以先校验 (text, code) 是否仍匹配，不匹配就
//!    重新查一次，查不到就报 NotFound 而不是硬删。

use std::fs;

use crate::dict::{join_tabs, split_fields, trim, ColumnMap, Entry};
use crate::dict_doc::DictDoc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpStatus {
    Ok,
    NotFound,
    ReadFailed,
    WriteFailed,
    NotWritable,
}

impl OpStatus {
    pub fn as_i32(self) -> i32 {
        match self {
            OpStatus::Ok => 0,
            OpStatus::NotFound => 1,
            OpStatus::ReadFailed => 2,
            OpStatus::WriteFailed => 3,
            OpStatus::NotWritable => 4,
        }
    }
}

/// 把 `weight` 写进该行的权重列，其余列原样保留。
///
/// 注意：切分用 `split_fields`（与解析器同一套规则），所以「空列」不会被吃掉 ——
/// 否则 `词\t码\t\tstem` 这种行改完权重会错位。
pub fn replace_weight_in_line(line: &str, cols: &ColumnMap, weight: i32) -> String {
    let mut parts: Vec<String> = split_fields(trim(line))
        .iter()
        .map(|s| s.to_string())
        .collect();
    let need = (cols.weight_col + 1).max(0) as usize;
    while parts.len() < need {
        parts.push(String::new());
    }
    if let Some(slot) = parts.get_mut(cols.weight_col as usize) {
        *slot = weight.to_string();
    }
    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
    join_tabs(&refs)
}

/// 由 `Entry` 拼出一行（加词时用）。
pub fn make_entry_line(e: &Entry, cols: &ColumnMap) -> String {
    let slots = (cols.text_col.max(cols.code_col).max(cols.weight_col) + 1).max(0) as usize;
    let mut parts: Vec<String> = vec![String::new(); slots];
    if let Some(s) = parts.get_mut(cols.text_col.max(0) as usize) {
        *s = e.text.clone();
    }
    if let Some(s) = parts.get_mut(cols.code_col.max(0) as usize) {
        *s = e.code.clone();
    }
    if let Some(s) = parts.get_mut(cols.weight_col.max(0) as usize) {
        *s = if e.has_weight {
            e.weight.to_string()
        } else {
            String::new()
        };
    }
    if !e.rest.is_empty() {
        for s in split_fields(&e.rest) {
            parts.push(s.to_string());
        }
    }
    // 去掉尾随的空占位：避免写出「词 码 (空) (空)」这种多余制表符
    while parts.len() > 2 {
        let last = parts.len() - 1;
        let prev_all_filled = parts[..last].iter().all(|s| !s.is_empty());
        if !parts[last].is_empty() || !prev_all_filled {
            break;
        }
        parts.pop();
    }
    let refs: Vec<&str> = parts.iter().map(|s| s.as_str()).collect();
    join_tabs(&refs)
}

/// 按原文件的 BOM / 行尾风格把行列表拼成字节。
pub fn compose_bytes(
    lines: &[String],
    crlf: bool,
    trailing_newline: bool,
    bom: bool,
) -> Vec<u8> {
    let eol: &[u8] = if crlf { b"\r\n" } else { b"\n" };
    let mut out = Vec::with_capacity(lines.iter().map(|l| l.len() + 2).sum::<usize>() + 3);
    if bom {
        out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    }
    for (i, line) in lines.iter().enumerate() {
        out.extend_from_slice(line.as_bytes());
        if i + 1 < lines.len() || trailing_newline {
            out.extend_from_slice(eol);
        }
    }
    out
}

/// 原子写：先写 `.tmp` 再 rename 覆盖。
pub fn write_lines_atomic(
    path: &str,
    lines: &[String],
    crlf: bool,
    trailing_newline: bool,
    bom: bool,
) -> Result<(), String> {
    let data = compose_bytes(lines, crlf, trailing_newline, bom);
    let tmp = format!("{path}.tmp");
    fs::write(&tmp, &data).map_err(|e| format!("写临时文件失败: {tmp}: {e}"))?;
    // Windows 上 std::fs::rename 会覆盖已存在的目标（内部是 MoveFileExW + REPLACE_EXISTING）。
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("替换原文件失败: {path}: {e}"));
    }
    Ok(())
}

/// 目标路径是否可写（必须在用户目录下，安装目录会被系统拦）。
fn is_writable(path: &str, user_dir: &str) -> bool {
    if user_dir.is_empty() {
        return false;
    }
    let norm = |s: &str| s.replace('/', "\\").to_lowercase();
    let p = norm(path);
    let u = norm(user_dir);
    !u.is_empty() && p.starts_with(u.trim_end_matches('\\'))
}

/// 校验某一行仍是 (text, code)，否则在文档里重新定位。
fn locate(doc: &DictDoc, line: usize, text: &str, code: &str) -> Option<usize> {
    if line < doc.line_count() {
        if let Some(e) = crate::dict::parse_entry_line(doc.line(line), &doc.cols) {
            if e.same_pair(&Entry {
                text: text.to_string(),
                code: code.to_string(),
                ..Default::default()
            }) {
                return Some(line);
            }
        }
    }
    // 文件被外部改过：按 (text, code) 重新查
    doc.find_by_text_code(text, code)
        .first()
        .map(|h| h.line)
}

/// 删除一行词条。
pub fn delete_hit(
    file: &str,
    line: usize,
    text: &str,
    code: &str,
    user_dir: &str,
) -> (OpStatus, String) {
    if !is_writable(file, user_dir) {
        return (
            OpStatus::NotWritable,
            format!("码表不在用户目录，已拒绝写入：{file}"),
        );
    }
    let doc = match crate::dict_doc::load_cached(file) {
        Ok(d) => d,
        Err(e) => return (OpStatus::ReadFailed, e),
    };
    let mut lines = doc.materialize_lines();
    let Some(index) = locate(&doc, line, text, code) else {
        return (OpStatus::NotFound, "码表里找不到这条记录".to_string());
    };
    if index >= lines.len() {
        return (OpStatus::NotFound, "行号越界".to_string());
    }
    lines.remove(index);
    let res = write_lines_atomic(file, &lines, doc.crlf, doc.trailing_newline, doc.bom);
    // 写完必须失效缓存，否则下次读到旧内容（mtime 精度可能不够区分）
    crate::dict_doc::invalidate(file);
    match res {
        Ok(()) => (OpStatus::Ok, String::new()),
        Err(e) => (OpStatus::WriteFailed, e),
    }
}

/// 改某一行词条的权重（调序用）。
pub fn set_weight(
    file: &str,
    line: usize,
    text: &str,
    code: &str,
    weight: i32,
    user_dir: &str,
) -> (OpStatus, String) {
    if !is_writable(file, user_dir) {
        return (
            OpStatus::NotWritable,
            format!("码表不在用户目录，已拒绝写入：{file}"),
        );
    }
    let doc = match crate::dict_doc::load_cached(file) {
        Ok(d) => d,
        Err(e) => return (OpStatus::ReadFailed, e),
    };
    let mut lines = doc.materialize_lines();
    let Some(index) = locate(&doc, line, text, code) else {
        return (OpStatus::NotFound, "码表里找不到这条记录".to_string());
    };
    if index >= lines.len() {
        return (OpStatus::NotFound, "行号越界".to_string());
    }
    lines[index] = replace_weight_in_line(&lines[index], &doc.cols, weight);
    let res = write_lines_atomic(file, &lines, doc.crlf, doc.trailing_newline, doc.bom);
    crate::dict_doc::invalidate(file);
    match res {
        Ok(()) => (OpStatus::Ok, String::new()),
        Err(e) => (OpStatus::WriteFailed, e),
    }
}

/// 往码表末尾追加一条词条（加词用）。已存在同 (text, code) 时不重复追加。
pub fn add_entry(
    file: &str,
    text: &str,
    code: &str,
    weight: Option<i32>,
    user_dir: &str,
) -> (OpStatus, String) {
    if !is_writable(file, user_dir) {
        return (
            OpStatus::NotWritable,
            format!("码表不在用户目录，已拒绝写入：{file}"),
        );
    }
    let doc = match crate::dict_doc::load_cached(file) {
        Ok(d) => d,
        Err(e) => return (OpStatus::ReadFailed, e),
    };
    if !doc.find_by_text_code(text, code).is_empty() {
        return (OpStatus::Ok, "已存在".to_string());
    }
    let mut lines = doc.materialize_lines();
    let entry = Entry {
        text: text.to_string(),
        code: code.to_string(),
        rest: String::new(),
        has_weight: weight.is_some(),
        weight: weight.unwrap_or(0),
    };
    lines.push(make_entry_line(&entry, &doc.cols));
    let res = write_lines_atomic(file, &lines, doc.crlf, doc.trailing_newline, doc.bom);
    crate::dict_doc::invalidate(file);
    match res {
        Ok(()) => (OpStatus::Ok, String::new()),
        Err(e) => (OpStatus::WriteFailed, e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cols() -> ColumnMap {
        ColumnMap {
            declared: true,
            text_col: 0,
            code_col: 1,
            weight_col: 2,
        }
    }

    #[test]
    fn replace_weight_keeps_other_columns() {
        let out = replace_weight_in_line("工\ta\t100\tstem", &cols(), 500);
        assert_eq!(out, "工\ta\t500\tstem");
    }

    #[test]
    fn replace_weight_fills_missing_column() {
        // 原来只有两列：要补出权重列
        let out = replace_weight_in_line("工\ta", &cols(), 7);
        assert_eq!(out, "工\ta\t7");
    }

    #[test]
    fn replace_weight_keeps_empty_stem_slot() {
        let out = replace_weight_in_line("工\ta\t\tstem", &cols(), 9);
        assert_eq!(out, "工\ta\t9\tstem");
    }

    #[test]
    fn make_entry_drops_trailing_empty_slots() {
        let e = Entry {
            text: "新词".into(),
            code: "abcd".into(),
            rest: String::new(),
            has_weight: false,
            weight: 0,
        };
        assert_eq!(make_entry_line(&e, &cols()), "新词\tabcd");
    }

    #[test]
    fn make_entry_keeps_weight_when_present() {
        let e = Entry {
            text: "新词".into(),
            code: "abcd".into(),
            rest: String::new(),
            has_weight: true,
            weight: 300,
        };
        assert_eq!(make_entry_line(&e, &cols()), "新词\tabcd\t300");
    }

    #[test]
    fn compose_preserves_bom_crlf_and_trailing() {
        let lines = vec!["a".to_string(), "b".to_string()];
        assert_eq!(
            compose_bytes(&lines, false, true, false),
            b"a\nb\n".to_vec()
        );
        assert_eq!(
            compose_bytes(&lines, true, false, true),
            [b"\xEF\xBB\xBF".as_slice(), b"a\r\nb"].concat()
        );
    }

    #[test]
    fn not_writable_outside_user_dir() {
        let (st, _) = delete_hit(
            r"C:\Program Files\Rime\weasel-1.0.0\data\x.dict.yaml",
            1,
            "工",
            "a",
            r"C:\Users\daomao\AppData\Roaming\Rime",
        );
        assert_eq!(st, OpStatus::NotWritable);
    }

    #[test]
    fn delete_roundtrip_on_temp_file() {
        let dir = std::env::temp_dir().join("weasel_core_dict_ops");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("t.dict.yaml");
        let original = "---\ncolumns:\n  - text\n  - code\n  - weight\n...\n工\ta\t100\n业\tog\t200\n";
        std::fs::write(&path, original).unwrap();

        let p = path.to_string_lossy().to_string();
        let user_dir = dir.to_string_lossy().to_string();
        let (st, err) = delete_hit(&p, 9, "业", "og", &user_dir);
        assert_eq!(st, OpStatus::Ok, "{err}");

        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.contains("工\ta\t100"));
        assert!(!after.contains("业\tog"), "目标行应被删除");
        assert!(after.ends_with('\n'), "末尾换行要保留");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn set_weight_roundtrip_keeps_rest() {
        let dir = std::env::temp_dir().join("weasel_core_dict_ops2");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("t.dict.yaml");
        let original = "---\ncolumns:\n  - text\n  - code\n  - weight\n...\n工\ta\t100\tstem\n";
        std::fs::write(&path, original).unwrap();

        let p = path.to_string_lossy().to_string();
        let user_dir = dir.to_string_lossy().to_string();
        let (st, err) = set_weight(&p, 7, "工", "a", 999, &user_dir);
        assert_eq!(st, OpStatus::Ok, "{err}");
        let after = std::fs::read_to_string(&path).unwrap();
        assert!(after.contains("工\ta\t999\tstem"), "权重改了，stem 列要保住");
        let _ = std::fs::remove_file(&path);
    }
}
