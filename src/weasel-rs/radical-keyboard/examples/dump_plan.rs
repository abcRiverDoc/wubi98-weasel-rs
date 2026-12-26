//! 导出字根键盘绘制计划（用于与 C++ CandidateOps.cpp 对拍）。
use radical_keyboard::{build_split_analysis, paint_plan, mnemonic_line};
fn main() {
    for word in ["中国", "教师", "可能"] {
        let p = paint_plan(word);
        println!("=== {word} ===");
        println!("keys={:?}", p.keys);
        println!("key_order={:?}", p.key_order.iter().map(|(k,v)| (*k, v.clone())).collect::<Vec<_>>());
        println!("radical_map_keys={:?}", p.radical_map.keys().collect::<Vec<_>>());
        for (k, glyphs) in &p.radical_map {
            println!("  {k}: glyphs={} first={:?}", glyphs.len(), glyphs.first().map(|s| s.chars().next().map(|c| c as u32)));
        }
        println!("mnemonic_lines:");
        for k in &p.keys { println!("  {}", mnemonic_line(*k)); }
        println!("analysis:");
        for line in p.analysis.lines() { println!("  {line}"); }
        assert_eq!(p.analysis, build_split_analysis(word));
    }
}
