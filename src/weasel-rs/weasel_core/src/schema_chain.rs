//! 方案 → 码表链解析（迁自 `DictEditor.cpp` 的
//! `ParseYamlList` / `ParseDictionaryNames` / `ParseImportTables` /
//! `CollectChain` / `ResolveDictChain`）。
//!
//! # 它在做什么
//!
//! 候选的删除 / 调序 / 加词要知道「这个词可能存在哪几个码表文件里」。
//! 链路是：
//!
//! ```text
//! <schema_id>.schema.yaml
//!   └─ translator/dictionary: wubi98_ci.extended    （方案里声明的码表名）
//!        └─ dict/wubi98_ci/extended/wubi98_ci.extended.dict.yaml
//!             └─ import_tables: [基础词库, 扩展词库]   （码表自己再引别的码表）
//! ```
//!
//! 所以要解析两层 YAML，再按名字去用户目录 / 共享目录找文件。
//!
//! # YAML 列表的三种写法都要认
//!
//! 原实现踩过坑（注释里写着）：早期只支持块列表，于是
//! `dictionary: wubi98_ci.extended`（行内标量）明明存在却报「方案里没有
//! translator/dictionary 配置」。所以这里三种写法必须齐全：
//!
//! ```yaml
//! dictionary: [a, b]        # 行内列表
//! dictionary: a             # 行内标量  ← 最常踩
//! dictionary:               # 块列表
//!   - a
//!   - b
//! ```

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::dict::trim;

/// 去掉行尾注释。引号里的 `#` 不算注释（码表里偶尔会有 `#` 出现在词条中）。
fn strip_inline_comment(s: &str) -> &str {
    let b = s.as_bytes();
    let mut quote: u8 = 0;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
        } else if c == b'"' || c == b'\'' {
            quote = c;
        } else if c == b'#' {
            return trim(&s[..i]);
        }
        i += 1;
    }
    trim(s)
}

fn strip_quotes(s: &str) -> &str {
    let t = trim(s);
    let b = t.as_bytes();
    if b.len() >= 2 {
        let c = b[0];
        if (c == b'"' || c == b'\'') && b[b.len() - 1] == c {
            return &t[1..t.len() - 1];
        }
    }
    t
}

/// 归一化一个列表项：去引号、去 `{...}`、去 `schema: xxx` 前缀、去尾随 `,` `}`。
fn normalize_list_item(raw: &str) -> String {
    let mut s = trim(raw).to_string();
    if s.len() >= 2 && s.starts_with('{') && s.ends_with('}') {
        s = trim(&s[1..s.len() - 1]).to_string();
    }
    if let Some(rest) = s.strip_prefix("schema") {
        let r = trim(rest);
        if let Some(after) = r.strip_prefix(':') {
            s = trim(after).to_string();
        }
    }
    while s.ends_with(',') || s.ends_with('}') {
        s.pop();
    }
    strip_quotes(&s).to_string()
}

/// 取 `key:` 的值列表。`body_start > 0` 时只在表头范围内找
/// （码表正文里可能有同名文本；`body_start = 0` 表示没有 `...`，要扫全文）。
pub fn parse_yaml_list(lines: &[&str], body_start: usize, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    let limit = if body_start > 0 && body_start <= lines.len() {
        body_start
    } else {
        lines.len()
    };

    for i in 0..limit {
        let t = trim(lines[i]);
        // key 自带冒号（与 C++ 的 `ParseYamlList(lines, start, "columns:")` 一致）。
        // `dictionary_extra:` 因为第 11 个字符不是冒号，不会被 `dictionary:`
        // 命中 —— 不需要额外判断。
        let Some(rest) = t.strip_prefix(key) else {
            continue;
        };
        let val = strip_inline_comment(rest);

        // 写法一：key: [a, b, c]
        if val.starts_with('[') {
            let inner = match val.find(']') {
                Some(rb) => &val[1..rb],
                None => &val[1..],
            };
            for item in inner.split(',') {
                let it = normalize_list_item(item);
                if !it.is_empty() {
                    out.push(it);
                }
            }
            return out;
        }

        // 写法二：key: value（行内标量）—— 方案里最常见的写法
        if !val.is_empty() {
            let v = normalize_list_item(val);
            if !v.is_empty() {
                out.push(v);
            }
            return out;
        }

        // 写法三：key: 下面跟 "- a" / "- b"
        for line in lines.iter().skip(i + 1).take(limit.saturating_sub(i + 1)) {
            let t2 = trim(line);
            if t2.is_empty() || t2.starts_with('#') {
                continue;
            }
            if let Some(item) = t2.strip_prefix('-') {
                let it = normalize_list_item(strip_inline_comment(item));
                if !it.is_empty() {
                    out.push(it);
                }
            } else {
                break;
            }
        }
        return out;
    }
    out
}

/// 只读文件头部（到 `...` 为止）。码表正文几十万行，解析链路时没必要全读。
fn read_header_lines(path: &Path) -> Vec<String> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let body = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        &bytes[3..]
    } else {
        &bytes[..]
    };
    let text = String::from_utf8_lossy(body);
    let mut out = Vec::new();
    for line in text.lines() {
        let l = line.trim_end_matches('\r');
        out.push(l.to_string());
        if trim(l) == "..." {
            break;
        }
    }
    out
}

/// 方案文件里声明的码表名（`dictionary:`，可多个）。
pub fn parse_dictionary_names(schema_file: &Path) -> Vec<String> {
    let lines = read_header_lines(schema_file);
    if lines.is_empty() {
        return Vec::new();
    }
    let refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    let body_start = refs
        .iter()
        .position(|l| trim(l) == "...")
        .map(|i| i + 1)
        .unwrap_or(0);
    let raw = parse_yaml_list(&refs, body_start, "dictionary:");

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for name in raw {
        let mut n = strip_quotes(&name).to_string();
        if let Some(hash) = n.find('#') {
            n = trim(&n[..hash]).to_string();
        }
        if n.is_empty() || !seen.insert(n.clone()) {
            continue;
        }
        out.push(n);
    }
    out
}

/// 码表文件里 `import_tables:` 引用的其它码表名。
pub fn parse_import_tables(dict_file: &Path) -> Vec<String> {
    let lines = read_header_lines(dict_file);
    if lines.is_empty() {
        return Vec::new();
    }
    let refs: Vec<&str> = lines.iter().map(|s| s.as_str()).collect();
    // 注意这里传 `lines.len()`：import_tables 在 `...` 之前，
    // 但 `read_header_lines` 已经把正文截掉了（与 C++ 一致）。
    parse_yaml_list(&refs, refs.len(), "import_tables:")
}

/// 按码表名在用户目录 / 共享目录找 `.dict.yaml`。
fn locate_dict(name: &str, user_dir: &Path, shared_dir: &Path) -> Option<PathBuf> {
    let file = format!("{name}.dict.yaml");
    // rime 的布局：`dict/<名字里的点换成目录>/<名字>.dict.yaml`
    //   wubi98_ci.extended → dict/wubi98_ci/extended/wubi98_ci.extended.dict.yaml
    //   luna_pinyin        → dict/luna_pinyin/luna_pinyin.dict.yaml
    // 原实现只找 `<base>/<name>.dict.yaml`，链永远为空（码表编辑直接失效）。
    let mut sub = PathBuf::new();
    for seg in name.split('.') {
        sub.push(seg);
    }
    let sub_file = sub.join(&file);
    let candidates = [
        user_dir.join(&file),
        user_dir.join("dict").join(&sub_file),
        shared_dir.join(&file),
        shared_dir.join("dict").join(&sub_file),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

fn path_key(p: &Path) -> String {
    // 简化版的 canonical + 小写：只用于去重，不用于写盘判断。
    let s = std::fs::canonicalize(p)
        .unwrap_or_else(|_| p.to_path_buf())
        .to_string_lossy()
        .to_string();
    s.to_lowercase()
}

fn collect_chain(
    dict_name: &str,
    depth: i32,
    user_dir: &Path,
    shared_dir: &Path,
    out: &mut Vec<PathBuf>,
    seen: &mut HashSet<String>,
) {
    // 深度上限 3，与 C++ 一致：码表互相 import 成环时不至于爆栈
    if depth > 3 || dict_name.is_empty() {
        return;
    }
    let Some(target) = locate_dict(dict_name, user_dir, shared_dir) else {
        return;
    };
    let key = path_key(&target);
    if !seen.insert(key) {
        return;
    }
    out.push(target.clone());
    for sub in parse_import_tables(&target) {
        collect_chain(&sub, depth + 1, user_dir, shared_dir, out, seen);
    }
}

/// 从 schema_id 解析出完整码表链（按查找优先级排序）。
pub fn resolve_dict_chain(
    schema_id: &str,
    user_dir: &Path,
    shared_dir: &Path,
) -> Result<Vec<PathBuf>, String> {
    if schema_id.is_empty() {
        return Ok(Vec::new());
    }
    let name = format!("{schema_id}.schema.yaml");
    // 方案文件可能在三处（按优先级）：
    //   1. <user>/<id>.schema.yaml                  —— 老布局 / 用户手放
    //   2. <user>/schema/<id>/<id>.schema.yaml      —— 本项目随包部署的实际布局
    //   3. <shared>/... 同上两种                    —— 安装目录兜底
    // 原实现只找第 1 种，在本项目布局下必然失败（码表编辑会弹「没能定位」）。
    let candidates = [
        user_dir.join(&name),
        user_dir.join("schema").join(schema_id).join(&name),
        shared_dir.join(&name),
        shared_dir.join("schema").join(schema_id).join(&name),
    ];
    let schema = candidates
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| format!("找不到方案文件：{}", user_dir.join(&name).display()))?;

    let names = parse_dictionary_names(&schema);
    if names.is_empty() {
        return Err(format!(
            "方案里没有 translator/dictionary 配置：{}",
            schema.display()
        ));
    }

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for n in names {
        collect_chain(&n, 0, user_dir, shared_dir, &mut out, &mut seen);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_inline_list() {
        let lines = vec!["dictionary: [a, b, c]"];
        assert_eq!(parse_yaml_list(&lines, 0, "dictionary:"), vec!["a", "b", "c"]);
    }

    #[test]
    fn parses_inline_scalar() {
        // 这是原实现踩过的坑：只支持块列表时这种写法会被漏掉
        let lines = vec!["dictionary: wubi98_ci.extended"];
        assert_eq!(
            parse_yaml_list(&lines, 0, "dictionary:"),
            vec!["wubi98_ci.extended"]
        );
    }

    #[test]
    fn parses_block_list_skipping_comments_and_blanks() {
        let lines = vec![
            "dictionary:",
            "  # 注释",
            "",
            "  - a",
            "  - b",
            "other: x",
        ];
        assert_eq!(parse_yaml_list(&lines, 0, "dictionary:"), vec!["a", "b"]);
    }

    #[test]
    fn does_not_match_similar_keys() {
        // `dictionary_extra:` 不能被 `dictionary:` 命中
        let lines = vec!["dictionary_extra: nope"];
        assert!(parse_yaml_list(&lines, 0, "dictionary:").is_empty());
    }

    #[test]
    fn strips_inline_comment_but_not_inside_quotes() {
        assert_eq!(strip_inline_comment("a  # 注释"), "a");
        assert_eq!(strip_inline_comment("\"a#b\""), "\"a#b\"");
    }

    #[test]
    fn normalizes_braces_and_schema_prefix() {
        assert_eq!(normalize_list_item("{ schema: luna_pinyin }"), "luna_pinyin");
        assert_eq!(normalize_list_item("  \"abc\", "), "abc");
    }

    #[test]
    fn parses_import_tables_block() {
        let dir = std::env::temp_dir().join("weasel_core_chain");
        let _ = std::fs::create_dir_all(&dir);
        let f = dir.join("t.dict.yaml");
        std::fs::write(
            &f,
            "---\nname: t\nimport_tables:\n  - base\n  - extra\n...\nbase\t词\t100\n",
        )
        .unwrap();
        assert_eq!(parse_import_tables(&f), vec!["base", "extra"]);
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn resolves_chain_through_import_tables() {
        let dir = std::env::temp_dir().join("weasel_core_chain2");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        // 方案声明主码表
        std::fs::write(
            dir.join("demo.schema.yaml"),
            "---\nschema:\n  id: demo\ntranslator:\n  dictionary: main\n...\n",
        )
        .unwrap();
        // 主码表 import 子码表
        std::fs::write(
            dir.join("main.dict.yaml"),
            "---\nname: main\nimport_tables:\n  - sub\n...\nmain\t词\t1\n",
        )
        .unwrap();
        std::fs::write(dir.join("sub.dict.yaml"), "---\nname: sub\n...\nsub\t词\t1\n").unwrap();

        let chain = resolve_dict_chain("demo", &dir, &dir).expect("应解析成功");
        assert_eq!(chain.len(), 2, "主码表 + 一个 import");
        assert!(chain[0].ends_with("main.dict.yaml"));
        assert!(chain[1].ends_with("sub.dict.yaml"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_schema_reports_error() {
        let dir = std::env::temp_dir().join("weasel_core_chain3");
        let _ = std::fs::create_dir_all(&dir);
        let err = resolve_dict_chain("nope", &dir, &dir).unwrap_err();
        assert!(err.contains("找不到方案文件"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_cycle_is_bounded() {
        let dir = std::env::temp_dir().join("weasel_core_chain4");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(
            dir.join("demo.schema.yaml"),
            "---\ntranslator:\n  dictionary: a\n...\n",
        )
        .unwrap();
        std::fs::write(dir.join("a.dict.yaml"), "---\nimport_tables:\n  - b\n...\n").unwrap();
        std::fs::write(dir.join("b.dict.yaml"), "---\nimport_tables:\n  - a\n...\n").unwrap();
        // 成环不能死循环：a → b → a 被 seen 挡住
        let chain = resolve_dict_chain("demo", &dir, &dir).expect("应解析成功");
        assert_eq!(chain.len(), 2, "a 与 b 各一次，不会无限递归");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// ---------------------------------------------------------------------------
// 链式查询（迁自 `DictEditor.cpp` 的 `FindWordInChain` / `FindCodeInChain`）
// ---------------------------------------------------------------------------

use crate::dict_doc::{load_cached, Hit};

/// 在整条码表链里找某个词的记录。
///
/// 评分规则（与 C++ 一致）：
/// * 0 = 编码完全一致
/// * 1 = 编码是查询串的前缀（词条编码更长）
/// * 2 = 不限编码
///
/// 优先返回**最小评分**的那一组；并且**在某个文件里找到「编码完全一致」就停止
/// 继续往下读** —— 链是按「离方案由近到远」排的，用户平时改的多半是前面那本
/// 小码表，没必要为了查一条记录去碰后面 37 万行的主码表。
pub fn find_word_in_chain(chain: &[PathBuf], text: &str, code: &str) -> Vec<Hit> {
    let mut by_score: [Vec<Hit>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for f in chain {
        let Ok(doc) = load_cached(&f.to_string_lossy()) else {
            continue;
        };
        for h in doc.find_by_text(text) {
            let score = if code.is_empty() {
                2
            } else if h.entry.code == code {
                0
            } else if h.entry.code.len() > code.len() && h.entry.code.starts_with(code) {
                1
            } else {
                2
            };
            by_score[score].push(h);
        }
        if !by_score[0].is_empty() {
            break;
        }
    }
    for bucket in by_score.into_iter() {
        if !bucket.is_empty() {
            return bucket;
        }
    }
    Vec::new()
}

/// 某个编码下的全部记录，按权重降序（≈ 候选栏里的顺序）。
pub fn find_code_in_chain(chain: &[PathBuf], code: &str) -> Vec<Hit> {
    let mut all = Vec::new();
    for f in chain {
        let Ok(doc) = load_cached(&f.to_string_lossy()) else {
            continue;
        };
        all.extend(doc.find_by_code(code));
    }
    all.sort_by(|a, b| {
        let wa = if a.entry.has_weight { a.entry.weight } else { 0 };
        let wb = if b.entry.has_weight { b.entry.weight } else { 0 };
        wb.cmp(&wa)
    });
    all
}

#[cfg(test)]
mod chain_query_tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("weasel_core_q_{tag}"));
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::create_dir_all(&d);
        d
    }

    #[test]
    fn word_found_with_exact_code_scores_first() {
        let d = tmpdir("exact");
        let near = d.join("near.dict.yaml");
        let far = d.join("far.dict.yaml");
        std::fs::write(&near, "...\n工\tgong\t10\n").unwrap();
        std::fs::write(&far, "...\n工\tgong\t99\n工\tg\t5\n").unwrap();

        // 编码完全一致 → 在 near 里就命中并停止，不会读到 far
        let hits = find_word_in_chain(&[near.clone(), far.clone()], "工", "gong");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry.weight, 10, "应取靠前那个文件的记录");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn falls_back_to_prefix_then_any() {
        let d = tmpdir("prefix");
        let f = d.join("a.dict.yaml");
        std::fs::write(&f, "...\n工\ta\t1\n工\tab\t2\n").unwrap();

        // 查询码 "a"：词条 a 完全一致（score 0），ab 是前缀（score 1）
        let hits = find_word_in_chain(&[f.clone()], "工", "a");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry.code, "a");

        // 查询码 "abc"：两个都不满足 0/1 → 落到 score 2（不限码）
        let hits2 = find_word_in_chain(&[f.clone()], "工", "abc");
        assert_eq!(hits2.len(), 2, "不限码时应返回全部");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn code_query_sorts_by_weight_desc() {
        let d = tmpdir("bycode");
        let f = d.join("a.dict.yaml");
        std::fs::write(&f, "...\n甲\tab\t10\n乙\tab\t50\n丙\tab\t30\n").unwrap();
        let hits = find_code_in_chain(&[f.clone()], "ab");
        assert_eq!(hits.len(), 3);
        let ws: Vec<i32> = hits.iter().map(|h| h.entry.weight).collect();
        assert_eq!(ws, vec![50, 30, 10], "权重大的在前");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn missing_file_is_skipped() {
        let d = tmpdir("miss");
        let real = d.join("real.dict.yaml");
        std::fs::write(&real, "...\n工\ta\t1\n").unwrap();
        let ghost = d.join("nope.dict.yaml");
        let hits = find_word_in_chain(&[ghost, real.clone()], "工", "a");
        assert_eq!(hits.len(), 1, "不存在的文件应跳过而不是中断");
        let _ = std::fs::remove_dir_all(&d);
    }
}
