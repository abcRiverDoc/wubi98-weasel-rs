//! R3 引擎直连验证：Rust 直接驱动 librime-next（不经 C++ 服务端 / 不经过 DLL FFI）。
//!
//! 用本机真实 build 产物加载 wubi98_ci，逐键送 khlg + 空格，
//! 打印每键候选与最终 commit；目标与 r3_response_golden.txt 对齐
//! （khlg → 中国/跑车/跨国…，空格 → commit 中国）。

use librime_next::engine::Session;
use std::path::PathBuf;

fn main() {
    let appdata = std::env::var("APPDATA").unwrap_or_default();
    if appdata.is_empty() {
        eprintln!("取不到 APPDATA");
        std::process::exit(2);
    }
    let rime_root = PathBuf::from(&appdata).join("Rime");
    let build = rime_root.join("build");
    let program_data = PathBuf::from(r"C:\Program Files\Rime\weasel-1.0.0\data");
    let roots = vec![rime_root.clone(), program_data];

    let mut session = Session::create_with_roots(&build, "wubi98_ci", &roots);
    if !session.has_engine() {
        eprintln!("引擎装配失败：build={} schema=wubi98_ci", build.display());
        std::process::exit(2);
    }

    let mut pass = 0usize;
    let mut fail = 0usize;

    for (i, &kc) in [0x6Bu32, 0x68, 0x6C, 0x67].iter().enumerate() {
        let handled = session.process_key(kc, 0);
        let ctx = session.context();
        let preedit = ctx
            .map(|c| c.input.clone())
            .unwrap_or_else(|| "<no ctx>".into());
        let mut cands: Vec<String> = Vec::new();
        if let Some(ctx) = ctx {
            for seg in &ctx.composition.segmentation.segments {
                if let Some(menu) = &seg.menu {
                    menu.prepare(8);
                    for idx in 0..menu.candidate_count().min(8) {
                        if let Some(c) = menu.candidate_at(idx) {
                            cands.push(c.text.clone());
                        }
                    }
                }
            }
        }
        println!(
            "step{} 0x{kc:02X} handled={handled} preedit={preedit:?} cands={cands:?}",
            i + 1
        );
        let want_preedit = ["k", "kh", "khl", "khlg"][i];
        if handled && preedit == want_preedit {
            pass += 1;
        } else {
            println!("  FAIL: expected preedit={want_preedit:?}");
            fail += 1;
        }
    }

    // 空格上屏（真实 golden 第 5 键 commit=中国）。
    let handled = session.process_key(0x20, 0);
    let commit = session.take_commit();
    println!("step5 0x20 handled={handled} commit={commit:?}");
    if commit.as_deref() == Some("中国") {
        pass += 1;
    } else {
        println!("  FAIL: expected commit=Some(\"中国\")");
        fail += 1;
    }

    println!("\n==== R3 引擎直连: PASS={pass} FAIL={fail} ====");
    if fail > 0 {
        std::process::exit(1);
    }
}
