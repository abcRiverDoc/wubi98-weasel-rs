//! 把 `overrides::apply_overrides` 跑一遍与 C++ oracle 相同的用例，输出同样格式。
//!
//! 用途：与 `probe/override_oracle.cpp`（直接编译 C++ 原源码）的输出逐字节比对，
//! 证明 Rust 迁移版与 C++ 原实现在所有分支上行为一致 —— 不是"看起来一样"。
//!
//! 运行：
//!   cargo run --release --example override_dump > rust_actual.txt
//!   diff oracle_expected.txt rust_actual.txt

use weasel_core::overrides::{apply_overrides, Action, CandView, Record};

fn c(t: &str, i: i32) -> CandView {
    CandView {
        text: t.to_string(),
        rime_index: i,
    }
}

fn r(t: &str, a: Action, w: i32, code: &str) -> Record {
    Record {
        text: t.to_string(),
        code: code.to_string(),
        action: a,
        weight: w,
    }
}

fn page() -> Vec<CandView> {
    vec![c("甲", 0), c("乙", 1), c("丙", 2)]
}

fn dump(name: &str, pg: &[CandView], recs: &[Record], hl: i32, code: &str) {
    let res = apply_overrides(pg, recs, hl, code);
    print!("CASE {name}\n");
    print!("  ordered:");
    for v in &res.ordered {
        print!(" {}({})", v.text, v.rime_index);
    }
    print!("\n  remap:");
    for v in &res.remap {
        print!(" {v}");
    }
    print!("\n  highlighted: {}\n", res.highlighted);
}

fn main() {
    dump("no_records", &page(), &[], 1, "");
    dump("delete", &page(), &[r("乙", Action::Delete, 0, "")], 0, "");
    dump(
        "reorder",
        &page(),
        &[
            r("丙", Action::Reorder, 100, ""),
            r("甲", Action::Reorder, 50, ""),
        ],
        0,
        "",
    );
    dump("pin", &page(), &[r("丙", Action::Pin, 1, "")], 0, "");
    dump("pin_skip_highlighted", &page(), &[r("丙", Action::Pin, 1, "")], 2, "");
    dump(
        "reorder_beats_pin",
        &page(),
        &[
            r("丙", Action::Pin, 1, ""),
            r("丙", Action::Reorder, 10, ""),
        ],
        0,
        "",
    );
    dump("add", &page(), &[r("新词", Action::Add, 0, "abc")], 0, "abc");
    dump(
        "add_code_mismatch",
        &page(),
        &[r("新词", Action::Add, 0, "abc")],
        0,
        "xyz",
    );
    dump("add_present", &page(), &[r("甲", Action::Add, 0, "abc")], 0, "abc");
    dump(
        "add_deleted",
        &page(),
        &[
            r("新词", Action::Add, 0, "abc"),
            r("新词", Action::Delete, 0, ""),
        ],
        0,
        "abc",
    );
    dump(
        "add_reordered_first",
        &page(),
        &[
            r("新一", Action::Add, 0, "abc"),
            r("新二", Action::Add, 0, "abc"),
            r("新二", Action::Reorder, 99, ""),
        ],
        0,
        "abc",
    );
    // 2026-12-06：fifd 调序失效回归——新增词不应压过更高权重的调序词。
    dump(
        "add_loses_to_reorder",
        &page(),
        &[
            r("新词", Action::Add, 100, "abc"),
            r("甲", Action::Reorder, 9999, ""),
        ],
        0,
        "abc",
    );
    dump(
        "add_then_delete_then_reorder",
        &page(),
        &[
            r("新词", Action::Add, 100, "abc"),
            r("新词", Action::Delete, 0, ""),
            r("甲", Action::Reorder, 9999, ""),
        ],
        0,
        "abc",
    );
    dump("empty_page", &[], &[r("甲", Action::Delete, 0, "")], 0, "");
}
