//! 跨 FFI 的覆盖引擎调用（行式文本协议）。
//!
//! # 为什么用文本而不是二进制
//!
//! 数据量很小（一页候选 + 几十条记录，通常 < 2KB），文本协议的好处是：
//! 出问题时能直接把报文打出来看，不用写 dump 工具；C++ 侧拼接也只是
//! `swprintf_s` 级别的活。真到了 IPC 阶段（每次按键都要过一遍）再换 bincode，
//! 但那是另一层的事，不该把复杂度提前塞进 FFI 边界。
//!
//! # 协议
//!
//! 输入（每行一条，`\t` 分隔）：
//! ```text
//! P <rime_index> <text>              候选页项（顺序即 RIME 顺序）
//! R <action> <weight> <code> <text>  覆盖记录（action: 0=删 1=调序 2=新增 3=钉位）
//! H <highlighted_rime_index>         RIME 高亮序号
//! C <code>                           当前编码（空表示不追加新增词）
//! ```
//!
//! 输出：
//! ```text
//! O <rime_index> <text>   重排后的显示顺序
//! M <rime_index>          remap[显示序号] = RIME 序号；无覆盖时为空
//! X <highlighted>         高亮在新顺序里的位置
//! ```
//!
//! 文本里的 `\t` / `\n` 会被转义成 `\t`→空格、`\n`→空格 —— 候选文本本身
//! 不会含这两个字符（RIME 候选来自词库单行），这里只是防御性处理。

use crate::overrides::{apply_overrides, Action, CandView, Record};

fn unescape_field(s: &str) -> String {
    // 仅做最小防御：制表符/换行在协议里是分隔符，遇到就把它们换成空格，
    // 避免一条候选把后面的行吞掉。
    s.replace('\t', " ").replace('\n', " ")
}

/// 解析输入报文并返回输出报文。解析失败的行直接跳过（宁可少一条候选，
/// 也不能让整个候选列表因为一行脏数据变成空）。
pub fn apply_from_wire(input: &str) -> String {
    let mut page: Vec<CandView> = Vec::new();
    let mut recs: Vec<Record> = Vec::new();
    let mut highlighted: i32 = -1;
    let mut code = String::new();

    for line in input.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let mut it = line.split('\t');
        let Some(tag) = it.next() else { continue };
        match tag {
            "P" => {
                let Some(idx) = it.next().and_then(|s| s.parse::<i32>().ok()) else {
                    continue;
                };
                // 剩余段全部拼回来：万一文本里混了制表符，宁可多留字也别截断。
                let text = it.collect::<Vec<_>>().join(" ");
                page.push(CandView {
                    text,
                    rime_index: idx,
                });
            }
            "R" => {
                let Some(action) = it.next().and_then(|s| s.parse::<i32>().ok()) else {
                    continue;
                };
                let Some(weight) = it.next().and_then(|s| s.parse::<i32>().ok()) else {
                    continue;
                };
                let code = it.next().unwrap_or("");
                let text = it.next().unwrap_or("");
                let Some(action) = Action::from_i32(action) else {
                    continue;
                };
                recs.push(Record {
                    text: text.to_string(),
                    code: code.to_string(),
                    action,
                    weight,
                });
            }
            "H" => {
                if let Some(v) = it.next().and_then(|s| s.parse::<i32>().ok()) {
                    highlighted = v;
                }
            }
            "C" => {
                code = it.next().unwrap_or("").to_string();
            }
            _ => {}
        }
    }

    let res = apply_overrides(&page, &recs, highlighted, &code);
    let mut out = String::with_capacity(256);
    for c in &res.ordered {
        out.push_str("O\t");
        out.push_str(&c.rime_index.to_string());
        out.push('\t');
        out.push_str(&unescape_field(&c.text));
        out.push('\n');
    }
    for v in &res.remap {
        out.push_str("M\t");
        out.push_str(&v.to_string());
        out.push('\n');
    }
    out.push_str("X\t");
    out.push_str(&res.highlighted.to_string());
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_roundtrip_delete() {
        let input = "P\t0\t甲\nP\t1\t乙\nP\t2\t丙\nR\t0\t0\t\t乙\nH\t0\nC\t\n";
        let out = apply_from_wire(input);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "O\t0\t甲");
        assert_eq!(lines[1], "O\t2\t丙");
        assert_eq!(lines[2], "M\t0");
        assert_eq!(lines[3], "M\t2");
        assert_eq!(lines[4], "X\t0");
    }

    #[test]
    fn wire_handles_add_and_empty_code() {
        let input = "P\t0\t甲\nR\t2\t0\tabc\t新词\nH\t0\nC\tabc\n";
        let out = apply_from_wire(input);
        assert!(out.contains("O\t-1\t新词"), "新增词应排第一且 index=-1");
        assert!(out.trim_end().ends_with("X\t1"));
    }

    #[test]
    fn wire_ignores_malformed_lines() {
        // 注意 H 传 0（页内第一条的真实 rime_index）：无覆盖记录时走恒等快路径，
        // 与 C++ 一致 —— 快路径不重算高亮位置，直接把传入值带回。
        let input = "P\tbad\t甲\nR\tx\ty\t\t\nP\t0\t乙\nH\t0\nC\t\n";
        let out = apply_from_wire(input);
        assert!(out.contains("O\t0\t乙"), "坏行应跳过，好行照常");
        assert!(out.contains("X\t0"));
    }

    #[test]
    fn wire_escapes_tab_in_text() {
        // 理论上不会出现，但真出现时不能把行结构撑坏
        let input = "P\t0\t甲\t乙\nH\t0\nC\t\n";
        let out = apply_from_wire(input);
        assert_eq!(out.lines().next().unwrap(), "O\t0\t甲 乙");
    }
}
