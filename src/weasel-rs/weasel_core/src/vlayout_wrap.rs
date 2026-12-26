//! 竖排 + 自动换行布局（`VHorizontalLayout::DoLayoutWithWrap` 的 Rust 版）。
//!
//! 为什么单独一个文件：`layout.rs` 里的 `layout_vertical` 对应的是**非 wrap**
//! 分支（`DoLayout`），而 `weasel.yaml` 里 `vertical_text_with_wrap: true`，
//! 生产上实际走的是本文件这个分支。两者不是同一套算法：
//!   * 非 wrap：候选横向排开，不换列；
//!   * wrap：候选先纵向堆叠，超过 `max_height` 就**另起一列**，最后还要按
//!     `vertical_text_left_to_right` 决定列序（右到左时整体镜像）。
//!
//! 迁移原则（与项目其它 Rust 化一致）：
//!   1. 只搬几何计算，不碰 D2D。`mark_width/height` 由 C++ 侧测好后传入；
//!   2. 逐行对照 C++，包括那些看起来"多余"的 `* font_valid` 乘法 ——
//!      字体无效时它会把高度归零，改变后续换列判断；
//!   3. 不改调用点，先影子比对，全绿后再切换。

use crate::layout::{Align, Rect, Size, MAX_CANDIDATES_COUNT};

/// `VHorizontalLayout::DoLayoutWithWrap` 的输入。
///
/// 字段顺序与 C++ 里的计算顺序对应，便于逐行核对。
#[derive(Debug, Clone, Default)]
pub struct VWrapInput {
    pub offset_x: i32,
    pub offset_y: i32,
    pub margin_x: i32,
    pub margin_y: i32,
    pub candidate_spacing: i32,
    /// `_style.hilite_spacing`
    pub space: i32,
    pub min_width: i32,
    pub min_height: i32,
    /// `_style.spacing`
    pub spacing: i32,
    /// `_style.max_height`；<= 0 表示不换列
    pub max_height: i32,
    pub align: Align,
    /// `_style.vertical_text_left_to_right`
    pub left_to_right: bool,
    pub highlighted: usize,
    /// C++ 里等于「mark 有效 ? mark_gap : 0」
    pub base_offset: i32,
    pub label_font_valid: bool,
    pub text_font_valid: bool,
    pub cmt_font_valid: bool,
    /// `_pageEnabled`
    pub page_enabled: bool,
    pub page_prev: Size,
    pub page_next: Size,
    /// `_style.hilite_padding_y`
    pub hilite_padding_y: i32,
    pub status_icon_size: i32,
    pub show_status_icon: bool,
    pub inline_preedit: bool,
    pub has_preedit: bool,
    pub preedit_size: Size,
    pub has_aux: bool,
    pub aux_size: Size,
    pub labels: Vec<Size>,
    pub texts: Vec<Size>,
    pub comments: Vec<Size>,
    pub has_comment: Vec<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct VWrapOutput {
    pub label_rects: Vec<Rect>,
    pub text_rects: Vec<Rect>,
    pub comment_rects: Vec<Rect>,
    pub candidate_rects: Vec<Rect>,
    pub preedit_rect: Rect,
    pub aux_rect: Rect,
    pub highlight_rect: Rect,
    pub width: i32,
    pub height: i32,
    /// 每个候选落在第几列（DEBUG：影子比对时能看出换列是否一致）
    pub column_of: Vec<usize>,
    pub column_count: usize,
}

/// 竖排 + 自动换行布局。纯计算，无副作用。
pub fn layout_vertical_wrap(input: &VWrapInput) -> VWrapOutput {
    let n = input
        .labels
        .len()
        .min(input.texts.len())
        .min(input.comments.len())
        .min(MAX_CANDIDATES_COUNT);

    let mut out = VWrapOutput {
        label_rects: vec![Rect::default(); n],
        text_rects: vec![Rect::default(); n],
        comment_rects: vec![Rect::default(); n],
        candidate_rects: vec![Rect::default(); n],
        ..Default::default()
    };

    let lf = i32::from(input.label_font_valid);
    let tf = i32::from(input.text_font_valid);
    let cf = i32::from(input.cmt_font_valid);

    // ---- 页指示器尺寸（只影响 preedit 的高度与宽度下限）----
    let pgh = if input.page_enabled {
        input.page_prev.cy + input.page_next.cy + input.space + input.hilite_padding_y * 2
    } else {
        0
    };
    let pgw = if input.page_enabled {
        input.page_prev.cx.max(input.page_next.cx)
    } else {
        0
    };

    let mut height = input.offset_y;
    let mut width = input.offset_x + input.margin_x;
    let mut h = input.offset_y + input.margin_y;

    // ---- Preedit ----
    if !input.inline_preedit && input.has_preedit {
        let szx = input.preedit_size.cx.max(pgw);
        let szy = pgh;
        // 状态图标比 preedit 宽时居中
        let xoffset = if input.status_icon_size >= szx && input.show_status_icon {
            (input.status_icon_size - szx) / 2
        } else {
            0
        };
        out.preedit_rect = Rect::new(
            width + xoffset,
            h,
            width + xoffset + input.preedit_size.cx,
            h + input.preedit_size.cy,
        );
        width += input.preedit_size.cx + xoffset * 2 + input.spacing;
        height = height.max(input.offset_y + input.margin_y + input.preedit_size.cy + szy);
        if input.show_status_icon {
            height += input.status_icon_size;
        }
    }

    // ---- 辅助行 ----
    if input.has_aux {
        let xoffset = if input.status_icon_size >= input.aux_size.cx && input.show_status_icon {
            (input.status_icon_size - input.aux_size.cx) / 2
        } else {
            0
        };
        out.aux_rect = Rect::new(
            width + xoffset,
            h,
            width + xoffset + input.aux_size.cx,
            h + input.aux_size.cy,
        );
        width += input.aux_size.cx + xoffset * 2 + input.spacing;
        height = height.max(input.offset_y + input.margin_y + input.aux_size.cy);
    }

    if n == 0 {
        width -= input.spacing + input.offset_x;
        width += input.margin_x;
        height += input.margin_y;
        out.width = width;
        out.height = height;
        return out;
    }

    // ---- 第一遍：纵向堆叠 + 超限换列 ----
    let mut col_cnt = 0usize;
    let mut max_height_of_cols = 0i32;
    let mut width_of_cols = vec![0i32; n];
    let mut col_of_candidate = vec![0usize; n];
    let mut minleft_of_cols = vec![0i32; n];

    h = input.offset_y + input.margin_y;
    for i in 0..n {
        let mut current_cand_height = 0i32;
        if i > 0 {
            h += input.candidate_spacing;
        }
        if i == input.highlighted {
            h += input.base_offset;
        }

        // Label
        let ls = input.labels[i];
        out.label_rects[i] = Rect::new(width, h, width + ls.cx, h + ls.cy * lf);
        h += ls.cy * lf;
        current_cand_height += ls.cy * lf;

        // Text（注意 space 是无条件累加的，与字体是否有效无关）
        h += input.space;
        let ts = input.texts[i];
        out.text_rects[i] = Rect::new(width, h, width + ts.cx, h + ts.cy * tf);
        h += ts.cy * tf;
        current_cand_height += (ts.cy + input.space) * tf;

        // Comment
        if input.has_comment.get(i).copied().unwrap_or(false) && cf != 0 {
            let cs = input.comments[i];
            h += input.space;
            out.comment_rects[i] = Rect::new(width, h, width + cs.cx, h + cs.cy * cf);
            h += cs.cy * cf;
            current_cand_height += (cs.cy + input.space) * cf;
        } else {
            out.comment_rects[i] = Rect::new(width, h, width + ts.cx, h);
        }

        let base_top = if i == input.highlighted {
            out.label_rects[i].top - input.base_offset
        } else {
            out.label_rects[i].top
        };

        // 换列：只有 i>0 才可能触发（base_top > margin+offset 是前提）
        if input.max_height > 0
            && base_top > input.margin_y + input.offset_y
            && out.comment_rects[i].bottom - input.offset_y + input.margin_y
                > input.max_height
        {
            max_height_of_cols = max_height_of_cols.max(out.comment_rects[i - 1].bottom);
            let mut nh = input.offset_y + input.margin_y;
            if i == input.highlighted {
                nh += input.base_offset;
            }
            h = nh;
            let ofy = h - out.label_rects[i].top;
            let ofx = width_of_cols[col_cnt] + input.candidate_spacing;
            out.label_rects[i].offset(ofx, ofy);
            out.text_rects[i].offset(ofx, ofy);
            out.comment_rects[i].offset(ofx, ofy);
            max_height_of_cols = max_height_of_cols.max(out.comment_rects[i].bottom);
            minleft_of_cols[col_cnt] = width;
            width += ofx;
            h += current_cand_height;
            col_cnt += 1;
        } else {
            max_height_of_cols = max_height_of_cols.max(h);
        }

        minleft_of_cols[col_cnt] = width;
        width_of_cols[col_cnt] = width_of_cols[col_cnt]
            .max(out.label_rects[i].width())
            .max(out.text_rects[i].width())
            .max(out.comment_rects[i].width());
        col_of_candidate[i] = col_cnt;
    }

    // ---- 第二遍：候选整体矩形 + 三档对齐 ----
    for i in 0..n {
        let base_top = if i == input.highlighted {
            out.label_rects[i].top - input.base_offset
        } else {
            out.label_rects[i].top
        };
        let col = col_of_candidate[i];
        out.candidate_rects[i] = Rect::new(
            minleft_of_cols[col],
            base_top,
            minleft_of_cols[col] + width_of_cols[col],
            out.comment_rects[i].bottom,
        );

        let (mut ol, mut ot, mut oc) = (0i32, 0i32, 0i32);
        let colw = width_of_cols[col];
        match input.align {
            Align::Center => {
                ol = (colw - out.label_rects[i].width()) / 2;
                ot = (colw - out.text_rects[i].width()) / 2;
                oc = (colw - out.comment_rects[i].width()) / 2;
            }
            Align::Bottom => {
                if input.left_to_right {
                    ol = colw - out.label_rects[i].width();
                    ot = colw - out.text_rects[i].width();
                    oc = colw - out.comment_rects[i].width();
                }
            }
            Align::Top => {
                if !input.left_to_right {
                    ol = colw - out.label_rects[i].width();
                    ot = colw - out.text_rects[i].width();
                    oc = colw - out.comment_rects[i].width();
                }
            }
        }
        out.label_rects[i].offset(ol, 0);
        out.text_rects[i].offset(ot, 0);
        out.comment_rects[i].offset(oc, 0);

        // 每列最后一个候选：把整列拉齐到同一底边
        let is_col_end = (i + 1 < n && col < col_of_candidate[i + 1]) || i + 1 == n;
        if is_col_end {
            out.candidate_rects[i].bottom = height.max(max_height_of_cols);
        }
    }

    width = minleft_of_cols[col_cnt] + width_of_cols[col_cnt] - input.offset_x;
    height = height.max(max_height_of_cols);
    out.highlight_rect = out.candidate_rects[input.highlighted.min(n - 1)];

    // ---- 右到左：整列镜像 ----
    if !input.left_to_right {
        let base_left = if !input.inline_preedit && input.has_preedit {
            out.preedit_rect.left
        } else if input.has_aux {
            out.aux_rect.left
        } else {
            out.candidate_rects[0].left
        };

        let mut first_cand_of_cols = vec![0usize; col_cnt + 1];
        for col_t in 0..=col_cnt {
            for i in 0..n {
                if col_of_candidate[i] == col_t {
                    first_cand_of_cols[col_t] = i;
                    break;
                }
            }
        }
        let mut offset_of_cols = vec![0i32; col_cnt + 1];
        for i in (0..=col_cnt).rev() {
            let offset = if i == col_cnt {
                base_left - out.candidate_rects[first_cand_of_cols[i]].left
            } else {
                out.candidate_rects[first_cand_of_cols[i + 1]].right
                    + input.candidate_spacing
                    - out.candidate_rects[first_cand_of_cols[i]].left
            };
            offset_of_cols[i] = offset;
            out.candidate_rects[first_cand_of_cols[i]].offset(offset_of_cols[i], 0);
        }
        for i in 0..n {
            let col = col_of_candidate[i];
            if i != first_cand_of_cols[col] {
                out.candidate_rects[i].offset(offset_of_cols[col], 0);
            }
            out.label_rects[i].offset(offset_of_cols[col], 0);
            out.text_rects[i].offset(offset_of_cols[col], 0);
            out.comment_rects[i].offset(offset_of_cols[col], 0);
        }
        out.highlight_rect = out.candidate_rects[input.highlighted.min(n - 1)];
        let right = out.candidate_rects[0].right + input.spacing;
        if !input.inline_preedit && input.has_preedit {
            out.preedit_rect.offset(right - out.preedit_rect.left, 0);
        }
        if input.has_aux {
            out.aux_rect.offset(right - out.aux_rect.left, 0);
        }
    }

    // ---- 收尾尺寸 ----
    width += input.margin_x;
    height += input.margin_y;
    width = width.max(input.min_width);
    height = height.max(input.min_height);

    out.highlight_rect = out.candidate_rects[input.highlighted.min(n - 1)];
    out.width = width;
    out.height = height;
    out.column_of = col_of_candidate;
    out.column_count = col_cnt + 1;
    out
}

// ======================= wire 协议（给 C++ 影子比对） =======================

fn parse_i32(s: &str) -> i32 {
    s.trim().parse().unwrap_or(0)
}

/// wire → Rust 布局 → wire。
///
/// **输入**：首行 32 个 `\x1f` 分隔的整数，顺序：
/// `offset_x, offset_y, margin_x, margin_y, candidate_spacing, space,
///   min_width, min_height, spacing, max_height, align, left_to_right,
///   highlighted, base_offset, label_font_valid, text_font_valid,
///   cmt_font_valid, page_enabled, page_prev_cx, page_prev_cy,
///   page_next_cx, page_next_cy, hilite_padding_y, status_icon_size,
///   show_status_icon, inline_preedit, has_preedit, preedit_cx, preedit_cy,
///   has_aux, aux_cx, aux_cy`
///
/// 之后每候选一行 7 个：`labelW, labelH, textW, textH, cmtW, cmtH, hasComment`。
///
/// **输出**：首行 `width \x1f height \x1f colCount`，之后每候选一行 17 个：
/// `label(4) / text(4) / comment(4) / candidate(4) / col`。
///
/// 只给影子比对用：C++ 侧解析后与自己的结果逐字段比，**不一致才写日志**，
/// 不覆盖既有结果。
pub fn vwrap_from_wire(input: &str) -> String {
    let mut lines = input.lines();
    let Some(head) = lines.next() else {
        return String::new();
    };
    let f: Vec<&str> = head.split('\x1f').collect();
    if f.len() < 32 {
        return String::new();
    }

    let align = match parse_i32(f[10]) {
        0 => Align::Bottom,
        1 => Align::Center,
        _ => Align::Top,
    };

    let mut labels = Vec::new();
    let mut texts = Vec::new();
    let mut comments = Vec::new();
    let mut has_comment = Vec::new();
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let p: Vec<&str> = line.split('\x1f').collect();
        if p.len() < 7 {
            continue;
        }
        labels.push(Size {
            cx: parse_i32(p[0]),
            cy: parse_i32(p[1]),
        });
        texts.push(Size {
            cx: parse_i32(p[2]),
            cy: parse_i32(p[3]),
        });
        comments.push(Size {
            cx: parse_i32(p[4]),
            cy: parse_i32(p[5]),
        });
        has_comment.push(parse_i32(p[6]) != 0);
    }

    let inp = VWrapInput {
        offset_x: parse_i32(f[0]),
        offset_y: parse_i32(f[1]),
        margin_x: parse_i32(f[2]),
        margin_y: parse_i32(f[3]),
        candidate_spacing: parse_i32(f[4]),
        space: parse_i32(f[5]),
        min_width: parse_i32(f[6]),
        min_height: parse_i32(f[7]),
        spacing: parse_i32(f[8]),
        max_height: parse_i32(f[9]),
        align,
        left_to_right: parse_i32(f[11]) != 0,
        highlighted: parse_i32(f[12]).max(0) as usize,
        base_offset: parse_i32(f[13]),
        label_font_valid: parse_i32(f[14]) != 0,
        text_font_valid: parse_i32(f[15]) != 0,
        cmt_font_valid: parse_i32(f[16]) != 0,
        page_enabled: parse_i32(f[17]) != 0,
        page_prev: Size {
            cx: parse_i32(f[18]),
            cy: parse_i32(f[19]),
        },
        page_next: Size {
            cx: parse_i32(f[20]),
            cy: parse_i32(f[21]),
        },
        hilite_padding_y: parse_i32(f[22]),
        status_icon_size: parse_i32(f[23]),
        show_status_icon: parse_i32(f[24]) != 0,
        inline_preedit: parse_i32(f[25]) != 0,
        has_preedit: parse_i32(f[26]) != 0,
        preedit_size: Size {
            cx: parse_i32(f[27]),
            cy: parse_i32(f[28]),
        },
        has_aux: parse_i32(f[29]) != 0,
        aux_size: Size {
            cx: parse_i32(f[30]),
            cy: parse_i32(f[31]),
        },
        labels,
        texts,
        comments,
        has_comment,
    };

    let out = layout_vertical_wrap(&inp);
    let n = out.candidate_rects.len();
    // 首行 11 个：width, height, colCount, preedit(4), aux(4)。
    //
    // 为什么必须带 preedit/aux：准备删掉 C++ 那份 wrap 实现、主路径只走 Rust，
    // 而 C++ 里 preedit/aux 的宽度是**累加进 width 再参与候选排布**的。
    // 只输出候选矩形的话，删掉 C++ 就会丢掉 preedit/aux 的位置、候选整体偏移。
    let mut s = String::with_capacity(128 + n * 120);
    let head_nums = [
        out.width,
        out.height,
        out.column_count as i32,
        out.preedit_rect.left,
        out.preedit_rect.top,
        out.preedit_rect.right,
        out.preedit_rect.bottom,
        out.aux_rect.left,
        out.aux_rect.top,
        out.aux_rect.right,
        out.aux_rect.bottom,
    ];
    s.push_str(
        &head_nums
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\x1f"),
    );
    s.push('\n');
    for i in 0..n {
        let l = out.label_rects[i];
        let t = out.text_rects[i];
        let c = out.comment_rects[i];
        let d = out.candidate_rects[i];
        // 用 join 而不是 17 个占位符 —— 手写占位符数错三次了（多/少一个直接编译不过）。
        let nums = [
            l.left, l.top, l.right, l.bottom,
            t.left, t.top, t.right, t.bottom,
            c.left, c.top, c.right, c.bottom,
            d.left, d.top, d.right, d.bottom,
            out.column_of[i] as i32,
        ];
        let line: Vec<String> = nums.iter().map(|v| v.to_string()).collect();
        s.push_str(&line.join("\x1f"));
        s.push('\n');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sz(cx: i32, cy: i32) -> Size {
        Size { cx, cy }
    }

    fn base_input() -> VWrapInput {
        VWrapInput {
            offset_x: 0,
            offset_y: 0,
            margin_x: 8,
            margin_y: 8,
            candidate_spacing: 4,
            space: 2,
            min_width: 0,
            min_height: 0,
            spacing: 6,
            max_height: 0, // 不换列
            align: Align::Bottom,
            left_to_right: true,
            highlighted: 0,
            base_offset: 0,
            label_font_valid: true,
            text_font_valid: true,
            cmt_font_valid: true,
            page_enabled: false,
            page_prev: Size::default(),
            page_next: Size::default(),
            hilite_padding_y: 0,
            status_icon_size: 32,
            show_status_icon: false,
            inline_preedit: false,
            has_preedit: false,
            preedit_size: Size::default(),
            has_aux: false,
            aux_size: Size::default(),
            labels: vec![],
            texts: vec![],
            comments: vec![],
            has_comment: vec![],
        }
    }

    /// 单候选：垂直堆叠 label(10x12) + space + text(20x14)，
    /// 期望 label 在 (8,8)，text 在 (8,22)，候选矩形顶 = label.top。
    #[test]
    fn single_candidate_stacks_vertically() {
        let mut inp = base_input();
        inp.labels = vec![sz(10, 12)];
        inp.texts = vec![sz(20, 14)];
        inp.comments = vec![sz(0, 0)];
        inp.has_comment = vec![false];

        let out = layout_vertical_wrap(&inp);
        // 列宽 = max(label 10, text 20) = 20。
        // align=Bottom + left_to_right ⇒ 右对齐，label 贴列右缘：left = 8 + (20-10) = 18。
        assert_eq!(out.label_rects[0], Rect::new(18, 8, 28, 20));
        // 8 + 12(label) + 2(space) = 22
        assert_eq!(out.text_rects[0], Rect::new(8, 22, 28, 36));
        assert_eq!(out.candidate_rects[0].top, 8);
        assert_eq!(out.column_count, 1);
    }

    /// max_height 很小的两候选：第二个必须换到第二列。
    #[test]
    fn wraps_when_exceeding_max_height() {
        let mut inp = base_input();
        inp.max_height = 20;
        inp.labels = vec![sz(10, 12), sz(10, 12)];
        inp.texts = vec![sz(20, 14), sz(20, 14)];
        inp.comments = vec![sz(0, 0), sz(0, 0)];
        inp.has_comment = vec![false, false];

        let out = layout_vertical_wrap(&inp);
        assert_eq!(out.column_of[0], 0);
        assert_eq!(out.column_of[1], 1, "第二个候选应换列");
        assert_eq!(out.column_count, 2);
        assert!(
            out.candidate_rects[1].left > out.candidate_rects[0].left,
            "第二列必须在第一列右侧"
        );
    }

    /// 注释有效时占第三行，且候选高度增加。
    #[test]
    fn comment_adds_height_when_present() {
        let mut with_cmt = base_input();
        with_cmt.labels = vec![sz(10, 12)];
        with_cmt.texts = vec![sz(20, 14)];
        with_cmt.comments = vec![sz(16, 10)];
        with_cmt.has_comment = vec![true];

        let mut without = base_input();
        without.labels = vec![sz(10, 12)];
        without.texts = vec![sz(20, 14)];
        without.comments = vec![sz(16, 10)];
        without.has_comment = vec![false];

        let a = layout_vertical_wrap(&with_cmt);
        let b = layout_vertical_wrap(&without);
        assert!(
            a.comment_rects[0].height() > 0,
            "有注释时注释矩形应有高度"
        );
        assert_eq!(b.comment_rects[0].height(), 0, "无注释时高度为 0");
        assert!(a.height > b.height, "带注释整体更高");
    }

    /// 字体无效时 label 高度归零（C++ 里 * labelFontValid 的语义）。
    #[test]
    fn invalid_font_collapses_label_height() {
        let mut inp = base_input();
        inp.label_font_valid = false;
        inp.labels = vec![sz(10, 12)];
        inp.texts = vec![sz(20, 14)];
        inp.comments = vec![sz(0, 0)];
        inp.has_comment = vec![false];

        let out = layout_vertical_wrap(&inp);
        assert_eq!(out.label_rects[0].height(), 0);
        // label 高度为 0，text 仍从 8+0+2 = 10 开始
        assert_eq!(out.text_rects[0].top, 10);
    }

    /// 右到左：列序镜像后，第二列应在第一列左侧。
    #[test]
    fn right_to_left_mirrors_columns() {
        let mut inp = base_input();
        inp.max_height = 20;
        inp.left_to_right = false;
        inp.labels = vec![sz(10, 12), sz(10, 12)];
        inp.texts = vec![sz(20, 14), sz(20, 14)];
        inp.comments = vec![sz(0, 0), sz(0, 0)];
        inp.has_comment = vec![false, false];

        let out = layout_vertical_wrap(&inp);
        assert_eq!(out.column_of[1], 1);
        assert!(
            out.candidate_rects[1].right <= out.candidate_rects[0].left,
            "右到左时第二列应在第一列左侧"
        );
    }
}
