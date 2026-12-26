//! 用真实码表验证 `DictDoc`：加载、查询、以及**逐字节回写**。
//!
//! 运行：
//!   cargo run --release --example dict_query -- <码表路径> [查询词...]
//!
//! 回写验证尤其重要：写回时若丢了 BOM / 改了行尾 / 少了末尾换行，
//! 每改一次权重整份 37 万行码表在 git 里都会显示成"全文件修改"。

use std::env;
use std::fs;

use weasel_core::dict_doc::DictDoc;

fn main() {
    let mut args = env::args().skip(1);
    let path = args.next().unwrap_or_else(|| {
        r"C:\Users\daomao\AppData\Roaming\Rime\dict\luna_pinyin\luna_pinyin.dict.yaml".to_string()
    });
    let queries: Vec<String> = {
        let v: Vec<String> = args.collect();
        if v.is_empty() {
            vec!["工".into(), "中国".into(), "输入法".into()]
        } else {
            v
        }
    };

    let t0 = std::time::Instant::now();
    let doc = match DictDoc::load(&path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let load_ms = t0.elapsed().as_millis();

    println!("文件: {path}");
    println!(
        "行数: {}  正文起点: {}  分组: {}  BOM: {}  CRLF: {}  末尾换行: {}  列声明: {}",
        doc.line_count(),
        doc.body_start,
        doc.has_groups,
        doc.bom,
        doc.crlf,
        doc.trailing_newline,
        doc.cols.declared
    );
    println!("加载+建索引耗时: {load_ms} ms");

    for q in &queries {
        let hits = doc.find_by_text(q);
        print!("查「{q}」→ {} 条", hits.len());
        for h in hits.iter().take(3) {
            print!(
                "  [{} code={} w={}]",
                h.entry.text,
                h.entry.code,
                if h.entry.has_weight {
                    h.entry.weight.to_string()
                } else {
                    "-".into()
                }
            );
        }
        println!();
    }

    // 逐字节回写验证
    let original = fs::read(&path).unwrap_or_default();
    let rebuilt = doc.to_bytes();
    if original == rebuilt {
        println!("回写: ✅ 与原始文件逐字节一致（{} 字节）", original.len());
    } else {
        println!(
            "回写: ❌ 不一致（原始 {} 字节 / 重建 {} 字节）",
            original.len(),
            rebuilt.len()
        );
        // 找出第一个差异位置，便于定位（BOM？行尾？末尾换行？）
        let n = original.len().min(rebuilt.len());
        let mut at = n;
        for i in 0..n {
            if original[i] != rebuilt[i] {
                at = i;
                break;
            }
        }
        println!("  首个差异位置: 字节 {at}");
        let lo = at.saturating_sub(16);
        println!("  原始: {:?}", &original[lo..(at + 16).min(original.len())]);
        println!("  重建: {:?}", &rebuilt[lo..(at + 16).min(rebuilt.len())]);
        std::process::exit(1);
    }
}
