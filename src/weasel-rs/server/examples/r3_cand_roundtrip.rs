//! R3 候选序列化 round-trip 验证。
//!
//! 用 `cand_ser` 生成 boost 串 → 前端实际用的 `weasel_tsf_rs::cand::parse_candidates`
//! 解析回来 → 比对候选文本。这才是「能否替代 C++ ctx 段」的关键：
//! 前端只按解析器读候选，不做逐字节校验。
//!
//! 同时把真实 golden 也过一遍解析器，作为解析器本身的 sanity check。

use weasel_server_rs::cand_ser::{serialize_candidates, CandText};

fn main() {
    let golden = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/r3_cand_golden.txt"
    ))
    .unwrap_or_default();

    let mut pass = 0usize;
    let mut fail = 0usize;

    // 1) 真实 golden 先过解析器（sanity）
    for line in golden.lines().filter(|l| l.starts_with("22 serialization::archive")) {
        let cands = weasel_tsf_rs::cand::parse_candidates(line);
        if !cands.is_empty() {
            println!("golden 解析 OK: {} 条 {:?}", cands.len(), cands.iter().map(|c| &c.text).collect::<Vec<_>>());
            pass += 1;
        } else {
            println!("golden 解析 FAIL: {}", &line[..line.len().min(60)]);
            fail += 1;
        }
    }

    // 2) 用 cand_ser 生成 → 解析器读回
    for texts in [
        vec!["中"],
        vec!["中国", "跑车", "跨国"],
        vec!["壹", "壹元整", "一", "1"],
    ] {
        let input: Vec<CandText> = texts.iter().map(|t| CandText { text: t.to_string() }).collect();
        let blob = serialize_candidates(&input);
        let parsed = weasel_tsf_rs::cand::parse_candidates(&blob);
        let got: Vec<String> = parsed.iter().map(|c| c.text.clone()).collect();
        let want: Vec<String> = texts.iter().map(|s| s.to_string()).collect();
        let ok = got == want;
        println!("roundtrip {:?} => {:?} {}", want, got, if ok { "PASS" } else { "FAIL" });
        if ok { pass += 1 } else { fail += 1 }
    }

    println!("\n==== R3 候选 round-trip: PASS={pass} FAIL={fail} ====");
    if fail > 0 { std::process::exit(1); }
}
