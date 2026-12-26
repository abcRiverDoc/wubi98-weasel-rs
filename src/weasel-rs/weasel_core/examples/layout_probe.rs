//! 离线验证竖排布局：喂典型输入，打印所有矩形，人工核对几何合理性。
//!
//! 运行：
//!   cargo run --release --example layout_probe
//!
//! 核对要点（与 C++ `VerticalLayout::DoLayout` 的语义对齐）：
//!   * 候选垂直堆叠，相邻间距 = candidate_spacing
//!   * label 与 text 左边缘相差 label 宽 + space
//!   * comment 左边缘对所有候选一致（右对齐到最宽行）
//!   * 高亮矩形纵向覆盖 label/text/comment 的并集
//!   * 内容尺寸 >= min_width / min_height，且恒为正

use weasel_core::layout::{layout_vertical, Align, Size, VLayoutInput};

fn main() {
    let inp = VLayoutInput {
        offset_x: 0,
        offset_y: 0,
        margin_x: 8,
        margin_y: 6,
        candidate_spacing: 8,
        space: 4,
        min_width: 0,
        min_height: 0,
        spacing: 4,
        align: Align::Center,
        highlighted: 0,
        base_offset: 6, // 高亮标记占位
        label_font_valid: true,
        text_font_valid: true,
        cmt_font_valid: true,
        labels: vec![
            Size { cx: 10, cy: 16 },
            Size { cx: 10, cy: 16 },
            Size { cx: 10, cy: 16 },
        ],
        texts: vec![
            Size { cx: 52, cy: 20 },
            Size { cx: 78, cy: 20 }, // 最宽
            Size { cx: 44, cy: 20 },
        ],
        comments: vec![
            Size { cx: 24, cy: 14 },
            Size { cx: 24, cy: 14 },
            Size { cx: 0, cy: 0 }, // 第三个没有 comment
        ],
        has_comment: vec![true, true, false],
    };

    let out = layout_vertical(&inp);

    println!("内容尺寸: {} x {}", out.content_width, out.content_height);
    println!();
    println!("{:<4} {:<26} {:<26} {:<26} {:<26}", "idx", "label", "text", "comment", "highlight");
    for i in 0..out.candidate_rects.len() {
        let f = |r: &weasel_core::layout::Rect| {
            format!("({},{},{},{})", r.left, r.top, r.right, r.bottom)
        };
        println!(
            "{:<4} {:<26} {:<26} {:<26} {:<26}",
            i,
            f(&out.label_rects[i]),
            f(&out.text_rects[i]),
            f(&out.comment_rects[i]),
            f(&out.candidate_rects[i])
        );
    }

    // 自动核对几条硬性关系
    println!();
    let mut ok = true;
    let mut check = |name: &str, cond: bool| {
        println!("{} {}", if cond { "[ OK ]" } else { "[FAIL]" }, name);
        if !cond {
            ok = false;
        }
    };

    // 1) 垂直堆叠：第 i+1 个的 top 应 = 第 i 个的 bottom + spacing（同一行高时）
    let gap01 = out.text_rects[1].top - out.text_rects[0].bottom;
    check(
        &format!("相邻候选垂直间距 = candidate_spacing(8)，实际 {gap01}"),
        gap01 == 8,
    );

    // 2) label 与 text 的水平关系
    let lw = 10;
    let space = 4;
    check(
        &format!(
            "text.left - label.left = label宽+space = {}，实际 {}",
            lw + space,
            out.text_rects[0].left - out.label_rects[0].left
        ),
        out.text_rects[0].left - out.label_rects[0].left == lw + space,
    );

    // 3) comment 左边缘一致（右对齐）
    check(
        &format!(
            "两个 comment 左边缘一致：{} vs {}",
            out.comment_rects[0].left, out.comment_rects[1].left
        ),
        out.comment_rects[0].left == out.comment_rects[1].left,
    );

    // 4) 高亮矩形纵向覆盖三段
    for i in 0..out.candidate_rects.len() {
        let c = out.candidate_rects[i];
        let covered = c.top <= out.label_rects[i].top
            && c.top <= out.text_rects[i].top
            && c.bottom >= out.label_rects[i].bottom
            && c.bottom >= out.text_rects[i].bottom;
        check(&format!("候选{i} 高亮矩形覆盖 label/text"), covered);
    }

    // 5) 尺寸为正
    check("内容尺寸为正", out.content_width >= 1 && out.content_height >= 1);

    // 6) 全部候选右边界一致（右侧对齐）
    let rights: Vec<i32> = out.candidate_rects.iter().map(|r| r.right).collect();
    check(
        &format!("所有候选右边界一致: {rights:?}"),
        rights.windows(2).all(|w| w[0] == w[1]),
    );

    println!();
    if ok {
        println!("全部检查通过");
    } else {
        println!("有检查未通过");
        std::process::exit(1);
    }
}
