//! 用真实码表验证 `dict::parse_entry_line`：统计识别率并抽样打印。
//!
//! 运行：
//!   cargo run --release --example dict_scan -- <码表路径>
//!
//! 判读标准（对照 C++ 侧行为）：
//!   * 词条行应占绝大多数（37 万行码表里注释/表头只占少数）
//!   * 抽样条目的 text/code/weight 应与文件里看到的一致
//!   * `a<TAB>工` 这类「码在前」的行应被正确识别出 text=工、code=a

use std::env;
use std::fs;

use weasel_core::dict::{parse_entry_line, ColumnMap};

fn main() {
    let path = env::args().nth(1).unwrap_or_else(|| {
        r"C:\Users\daomao\AppData\Roaming\Rime\dict\wubi98_ci\extended\wubi98_ci.extended.dict.yaml"
            .to_string()
    });
    let bytes = match fs::read(&path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("读不到 {path}: {e}");
            std::process::exit(1);
        }
    };
    let text = String::from_utf8_lossy(&bytes);

    // 未声明列序（默认），与「老码表靠内容猜」的路径一致。
    let cols = ColumnMap::default();

    // 找正文起点：码表用 `...` 分隔表头与词条区。`parse_entry_line` 只负责
    // 单行解析，"正文从哪开始"是 LoadDict 的职责 —— 这里补上，否则表头里的
    // `- length_equal: 2` 也会被当成词条（第一版就踩了这个）。
    let mut body_start = 0usize;
    for (i, line) in text.lines().enumerate() {
        if line.trim() == "..." {
            body_start = i + 1;
            break;
        }
    }
    println!("正文起点: 第 {} 行", body_start + 1);

    let mut total = 0usize;
    let mut entries = 0usize;
    let mut with_weight = 0usize;
    let mut samples: Vec<String> = Vec::new();

    for (i, line) in text.lines().enumerate() {
        if i < body_start {
            continue;
        }
        total += 1;
        if let Some(e) = parse_entry_line(line, &cols) {
            entries += 1;
            if e.has_weight {
                with_weight += 1;
            }
            if samples.len() < 8 && !line.starts_with('#') && !line.trim().is_empty() {
                samples.push(format!(
                    "  L{i:<7} text={} code={} weight={} rest={:?}",
                    e.text,
                    e.code,
                    if e.has_weight {
                        e.weight.to_string()
                    } else {
                        "-".into()
                    },
                    e.rest
                ));
            }
        }
    }

    println!("文件: {path}");
    println!("总行数: {total}");
    println!(
        "识别为词条: {entries} ({:.1}%)",
        entries as f64 * 100.0 / total.max(1) as f64
    );
    println!("其中带权重: {with_weight}");
    println!("抽样:");
    for s in samples {
        println!("{s}");
    }
}
