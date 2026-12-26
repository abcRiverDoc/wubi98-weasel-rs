//! 决定性验证：前端 cand.rs 解析器分别解析 C++ 与 Rust 服务端产出的 ctx.cand 串，
//! 比对候选文本是否一致。若一致，则 Rust 服务端的候选格式对前端完全等价。

fn main() {
    let cpp_cases = vec![
        // khlg 第1键
        "22 serialization::archive 20 0 0 0 0 0 1 0 0 3 0 0 0 1 中 0 0 0 0 1 口 0 0 1 川 0 0 3 0 0  0 0 0  0 0 0  0 0 3 0 1 1 0 0 1 2 0 0 1 3 0 0",
        // khlg 第2键
        "22 serialization::archive 20 0 0 0 0 0 1 0 0 3 0 0 0 1 贵 0 0 0 0 1 遗 0 0 1 蹭 0 0 3 0 0  0 0 0  0 0 0  0 0 3 0 1 1 0 0 1 2 0 0 1 3 0 0",
        // khl 第3键
        "22 serialization::archive 20 0 0 0 0 0 1 0 0 1 0 0 0 1 盅 0 0 0 0 1 0 0  0 0 1 0 1 1 0 0",
    ];
    let rust_cases = vec![
        "22 serialization::archive 20 0 0 0 0 0 1 0 0 3 0 1 中 0 0 1 口 0 0 1 川 0 ",
        "22 serialization::archive 20 0 0 0 0 0 1 0 0 3 0 1 贵 0 0 1 遗 0 0 1 蹭 0 ",
        "22 serialization::archive 20 0 0 0 0 0 1 0 0 1 0 1 盅 0 ",
    ];

    let mut pass = 0;
    let mut fail = 0;
    for (i, (cpp, rust)) in cpp_cases.iter().zip(rust_cases.iter()).enumerate() {
        let a = weasel_tsf_rs::cand::parse_candidates(cpp);
        let b = weasel_tsf_rs::cand::parse_candidates(rust);
        let ta: Vec<&str> = a.iter().map(|c| c.text.as_str()).collect();
        let tb: Vec<&str> = b.iter().map(|c| c.text.as_str()).collect();
        let ok = ta == tb;
        println!("case{} C++={:?} Rust={:?} => {}", i + 1, ta, tb, if ok { "PASS" } else { "FAIL" });
        if ok { pass += 1 } else { fail += 1 }
    }
    println!("\n==== cand parser parity: PASS={pass} FAIL={fail} ====");
    if fail > 0 { std::process::exit(1) }
}
