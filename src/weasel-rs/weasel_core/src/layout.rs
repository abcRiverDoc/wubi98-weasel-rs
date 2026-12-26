//! 候选窗横向布局（迁自 `WeaselUI/HorizontalLayout.cpp`）。
//!
//! # 分工：Rust 算几何，C++ 只负责测量
//!
//! 布局唯一的外部依赖是**文字尺寸**（label / text / comment 各多宽多高），
//! 那必须由 D2D/DWrite 给。所以这里把测量结果**当输入传进来**，
//! 函数本身是纯计算 —— 可单测、可跨平台验证，也不需要 Rust 去碰 COM。
//!
//! ```text
//! C++: 测量 → LayoutInput ──► Rust: layout_horizontal ──► LayoutOutput ──► C++ 绘制
//! ```
//!
//! # 与 C++ 的对应
//!
//! 逐行对照 `HorizontalLayout::DoLayout`：
//!
//! | C++ | 这里 |
//! |---|---|
//! | `w = offsetX + real_margin_x` | `x` 初值 |
//! | `height = offsetY + real_margin_y` | `top` 初值 |
//! | `w += _style.candidate_spacing`（i>0） | 同 |
//! | `if (id == i) w += base_offset` | 同（高亮候选前的标记占位） |
//! | 超 `max_width` 换行 + `row_of_candidate` | 同 |
//! | `align_type` 三种垂直对齐 | 同 |
//! | 每行末尾候选 `right = width - real_margin_x` | 同 |
//!
//! # 本文件的范围
//!
//! 只做**候选区**（label/text/comment/candidate 四组矩形 + 内容尺寸）。
//! 不含 preedit / aux 行、翻页指示、状态图标、圆角信息 —— 那些在
//! `_LayoutInlineRect` / `_CalcPageIndicator` / `_PrepareRoundInfo` 里，
//! 依赖更多状态，留到下一步单独迁。

/// 候选数量上限（与 C++ `Layout.h` 的 `MAX_CANDIDATES_COUNT` 一致）。
pub const MAX_CANDIDATES_COUNT: usize = 100;

/// 垂直对齐方式（对应 `UIStyle::align_type`）。
///
/// `Default = Bottom` 与 C++ 的 `align_type(ALIGN_BOTTOM)` 初值保持一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    Top,
    Center,
    #[default]
    Bottom,
}

/// 整数矩形（与 Win32 `CRect` 等价：right/bottom 是开区间）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn new(l: i32, t: i32, r: i32, b: i32) -> Self {
        Self {
            left: l,
            top: t,
            right: r,
            bottom: b,
        }
    }
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
    pub fn offset(&mut self, dx: i32, dy: i32) {
        self.left += dx;
        self.right += dx;
        self.top += dy;
        self.bottom += dy;
    }
}

/// 一个候选的三段尺寸 `(宽, 高)`。
#[derive(Debug, Clone, Copy, Default)]
pub struct Size {
    pub cx: i32,
    pub cy: i32,
}

#[derive(Debug, Clone)]
pub struct LayoutInput {
    pub offset_x: i32,
    pub offset_y: i32,
    pub margin_x: i32,
    pub margin_y: i32,
    /// 候选之间的间距（`_style.candidate_spacing`）。
    pub candidate_spacing: i32,
    /// 高亮标记与文字之间的间距（`_style.hilite_spacing`）。
    pub hilite_spacing: i32,
    /// 0 表示不限宽（原实现的 `_style.max_width > 0` 判断）。
    pub max_width: i32,
    pub min_width: i32,
    pub min_height: i32,
    pub border: i32,
    pub spacing: i32,
    pub align: Align,
    /// 高亮候选的序号（`id`）。
    pub highlighted: usize,
    /// 高亮标记的宽度占位（`_CalcMarkMetrics` 的返回值）。
    pub base_offset: i32,
    pub labels: Vec<Size>,
    pub texts: Vec<Size>,
    /// 空 `Vec` 或长度不足时，对应候选视为「没有 comment」。
    pub comments: Vec<Size>,
    /// 每个候选是否真的有 comment 文字（为空则按 `comments` 是否有尺寸判断）。
    pub has_comment: Vec<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct LayoutOutput {
    pub label_rects: Vec<Rect>,
    pub text_rects: Vec<Rect>,
    pub comment_rects: Vec<Rect>,
    pub candidate_rects: Vec<Rect>,
    pub content_width: i32,
    pub content_height: i32,
    /// 每个候选所在行号（原实现的 `row_of_candidate`）。
    pub row_of_candidate: Vec<usize>,
}

/// 横向布局。纯计算，无副作用。
pub fn layout_horizontal(input: &LayoutInput) -> LayoutOutput {
    let n = input.labels.len().min(input.texts.len());
    let mut out = LayoutOutput {
        label_rects: vec![Rect::default(); n],
        text_rects: vec![Rect::default(); n],
        comment_rects: vec![Rect::default(); n],
        candidate_rects: vec![Rect::default(); n],
        row_of_candidate: vec![0; n],
        ..Default::default()
    };

    // 与 C++ 一致：width 从 margin 起算，height 从 margin 起算
    let mut width = input.offset_x + input.margin_x;
    let mut height = input.offset_y + input.margin_y;
    let mut w = width;

    if n == 0 {
        // 没有候选：按 C++ 的空分支收窄
        height -= input.spacing + input.offset_y;
        width += input.hilite_spacing + input.border;
        width += input.margin_x;
        height += input.margin_y;
        out.content_width = width + input.offset_x;
        out.content_height = height + 2 * input.offset_y;
        return out;
    }

    let mut row_cnt = 0usize;
    let mut max_width_of_rows = 0i32;
    let mut mintop_of_rows = vec![0i32; n.max(1)];
    let mut height_of_rows = vec![0i32; n.max(1)];

    w = input.offset_x + input.margin_x;

    for i in 0..n {
        if i > 0 {
            w += input.candidate_spacing;
        }
        if i == input.highlighted {
            w += input.base_offset;
        }

        // Label
        let ls = input.labels[i];
        out.label_rects[i] = Rect::new(w, height, w + ls.cx, height + ls.cy);
        w += ls.cx;

        // Text
        w += input.hilite_spacing;
        let ts = input.texts[i];
        out.text_rects[i] = Rect::new(w, height, w + ts.cx, height + ts.cy);
        w += ts.cx;

        // Comment：只有真的有文字才占位（C++ 还看字体透明度，这里由调用方
        // 通过 has_comment 直接给出结论，避免把颜色计算带进来）。
        let has_cmt = input
            .has_comment
            .get(i)
            .copied()
            .unwrap_or_else(|| input.comments.get(i).map(|c| c.cx > 0).unwrap_or(false));
        if has_cmt {
            if let Some(cs) = input.comments.get(i).copied() {
                w += input.hilite_spacing;
                out.comment_rects[i] = Rect::new(w, height, w + cs.cx, height + cs.cy);
                w += cs.cx;
            } else {
                out.comment_rects[i] = Rect::new(w, height, w, height + ts.cy);
            }
        } else {
            out.comment_rects[i] = Rect::new(w, height, w, height + ts.cy);
        }

        let base_left = if i == input.highlighted {
            out.label_rects[i].left - input.base_offset
        } else {
            out.label_rects[i].left
        };

        // 换行判断：非本行第一个，且右侧超出 max_width
        let need_wrap = input.max_width > 0
            && base_left > input.margin_x + input.offset_x
            && (out.comment_rects[i].right - input.offset_x + input.margin_x > input.max_width);

        if need_wrap {
            if i > 0 {
                max_width_of_rows = max_width_of_rows.max(out.comment_rects[i - 1].right);
            }
            w = input.offset_x
                + input.margin_x
                + if i == input.highlighted {
                    input.base_offset
                } else {
                    0
                };
            let ofx = w - out.label_rects[i].left;
            let ofy = height_of_rows[row_cnt] + input.candidate_spacing;
            out.label_rects[i].offset(ofx, ofy);
            out.text_rects[i].offset(ofx, ofy);
            out.comment_rects[i].offset(ofx, ofy);
            max_width_of_rows = max_width_of_rows.max(out.comment_rects[i].right);
            mintop_of_rows[row_cnt] = height;
            height += ofy;
            row_cnt += 1;
        } else {
            max_width_of_rows = max_width_of_rows.max(w);
        }

        mintop_of_rows[row_cnt] = height;
        height_of_rows[row_cnt] = height_of_rows[row_cnt]
            .max(out.label_rects[i].height())
            .max(out.text_rects[i].height())
            .max(out.comment_rects[i].height());
        out.row_of_candidate[i] = row_cnt;
    }

    // 按行高重新定位（对齐）
    for i in 0..n {
        let base_left = if i == input.highlighted {
            out.label_rects[i].left - input.base_offset
        } else {
            out.label_rects[i].left
        };
        let row = out.row_of_candidate[i];
        let raw_h = height_of_rows[row];
        out.candidate_rects[i] = Rect::new(
            base_left,
            mintop_of_rows[row],
            out.comment_rects[i].right,
            mintop_of_rows[row] + raw_h,
        );
        if input.align != Align::Top {
            let (ol, ot, oc) = match input.align {
                Align::Center => (
                    (raw_h - out.label_rects[i].height()) / 2,
                    (raw_h - out.text_rects[i].height()) / 2,
                    (raw_h - out.comment_rects[i].height()) / 2,
                ),
                Align::Bottom => (
                    raw_h - out.label_rects[i].height(),
                    raw_h - out.text_rects[i].height(),
                    raw_h - out.comment_rects[i].height(),
                ),
                Align::Top => (0, 0, 0),
            };
            out.label_rects[i].offset(0, ol);
            out.text_rects[i].offset(0, ot);
            out.comment_rects[i].offset(0, oc);
        }
    }

    height = mintop_of_rows[row_cnt] + height_of_rows[row_cnt] - input.offset_y;
    width = width.max(max_width_of_rows);

    width += input.margin_x;
    height += input.margin_y;

    width = width.max(input.min_width);
    height = height.max(input.min_height);

    // 每行最后一个候选的 right 对齐到 width - margin（视觉整齐）
    for i in 0..n {
        let is_row_end = (i < n - 1 && out.row_of_candidate[i] < out.row_of_candidate[i + 1])
            || i == n - 1;
        if is_row_end {
            out.candidate_rects[i].right = width - input.margin_x;
        }
    }

    out.content_width = width + input.offset_x;
    out.content_height = height + 2 * input.offset_y;
    out
}

// ---------------------------------------------------------------------------
// 行式报文（跨 FFI 用）
//
// 为什么用文本：字段全是整数，C++ 侧 `swprintf` 级别就能拼；
// 出错时能直接把报文打出来看，不用写 dump 工具。
//
// 输入首行：
//   ox \x1f oy \x1f mx \x1f my \x1f cand_sp \x1f hilite_sp \x1f max_w \x1f
//   min_w \x1f min_h \x1f border \x1f spacing \x1f align \x1f hl \x1f base_off \x1f n
// 后续 n 行：
//   lcx \x1f lcy \x1f tcx \x1f tcy \x1f ccx \x1f ccy \x1f has_comment
//
// 输出首行：cw \x1f ch \x1f n
// 后续 n 行：四个矩形（l,t,r,b 各 4 个）\x1f row
// ---------------------------------------------------------------------------

fn parse_i32(s: &str) -> i32 {
    s.trim().parse::<i32>().unwrap_or(0)
}

pub fn layout_from_wire(input: &str) -> String {
    let mut lines = input.lines();
    let Some(head) = lines.next() else {
        return String::new();
    };
    let f: Vec<&str> = head.split('\x1f').collect();
    if f.len() < 15 {
        return String::new();
    }
    let align = match parse_i32(f[11]) {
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

    let input = LayoutInput {
        offset_x: parse_i32(f[0]),
        offset_y: parse_i32(f[1]),
        margin_x: parse_i32(f[2]),
        margin_y: parse_i32(f[3]),
        candidate_spacing: parse_i32(f[4]),
        hilite_spacing: parse_i32(f[5]),
        max_width: parse_i32(f[6]),
        min_width: parse_i32(f[7]),
        min_height: parse_i32(f[8]),
        border: parse_i32(f[9]),
        spacing: parse_i32(f[10]),
        align,
        highlighted: parse_i32(f[12]).max(0) as usize,
        base_offset: parse_i32(f[13]),
        labels,
        texts,
        comments,
        has_comment,
    };

    let out = layout_horizontal(&input);
    let mut s = String::with_capacity(128 + out.candidate_rects.len() * 80);
    s.push_str(&format!(
        "{}\x1f{}\x1f{}\n",
        out.content_width,
        out.content_height,
        out.candidate_rects.len()
    ));
    for i in 0..out.candidate_rects.len() {
        let l = out.label_rects[i];
        let t = out.text_rects[i];
        let c = out.comment_rects[i];
        let d = out.candidate_rects[i];
        s.push_str(&format!(
            "{},{},{},{}\x1f{},{},{},{}\x1f{},{},{},{}\x1f{},{},{},{}\x1f{}\n",
            l.left, l.top, l.right, l.bottom, t.left, t.top, t.right, t.bottom, c.left,
            c.top, c.right, c.bottom, d.left, d.top, d.right, d.bottom, out.row_of_candidate[i]
        ));
    }
    s
}

/// 竖排布局的跨界报文（格式与 `layout_from_wire` 同风格）。
///
/// 输入首行 16 个整数：
///   ox oy mx my cand_sp space min_w min_h spacing align hl base_off lf tf cf n
/// 后续 n 行：lcx lcy tcx tcy ccx ccy has_comment
/// 输出首行：cw ch n；后续每行四个矩形（16 个坐标）。
pub fn vlayout_from_wire(input: &str) -> String {
    let mut lines = input.lines();
    let Some(head) = lines.next() else {
        return String::new();
    };
    let f: Vec<&str> = head.split('\x1f').collect();
    if f.len() < 16 {
        return String::new();
    }
    let align = match parse_i32(f[9]) {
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
        labels.push(Size { cx: parse_i32(p[0]), cy: parse_i32(p[1]) });
        texts.push(Size { cx: parse_i32(p[2]), cy: parse_i32(p[3]) });
        comments.push(Size { cx: parse_i32(p[4]), cy: parse_i32(p[5]) });
        has_comment.push(parse_i32(p[6]) != 0);
    }

    let inp = VLayoutInput {
        offset_x: parse_i32(f[0]),
        offset_y: parse_i32(f[1]),
        margin_x: parse_i32(f[2]),
        margin_y: parse_i32(f[3]),
        candidate_spacing: parse_i32(f[4]),
        space: parse_i32(f[5]),
        min_width: parse_i32(f[6]),
        min_height: parse_i32(f[7]),
        spacing: parse_i32(f[8]),
        align,
        highlighted: parse_i32(f[10]).max(0) as usize,
        base_offset: parse_i32(f[11]),
        label_font_valid: parse_i32(f[12]) != 0,
        text_font_valid: parse_i32(f[13]) != 0,
        cmt_font_valid: parse_i32(f[14]) != 0,
        labels,
        texts,
        comments,
        has_comment,
    };

    let out = layout_vertical(&inp);
    // 输出「中间」尺寸（= C++ 在 _UpdateStatusIconLayout 之前那一刻的 width/height），
    // 而不是最终 content（那个含 offset*2 且不含图标扩张，与 C++ 不同阶段，不可比）。
    let mid_w = out.content_width - inp.offset_x * 2;
    let mid_h = out.content_height - inp.offset_y * 2;
    let mut s = String::with_capacity(128 + out.candidate_rects.len() * 80);
    s.push_str(&format!(
        "{}\x1f{}\x1f{}\n",
        mid_w,
        mid_h,
        out.candidate_rects.len()
    ));
    for i in 0..out.candidate_rects.len() {
        let l = out.label_rects[i];
        let t = out.text_rects[i];
        let c = out.comment_rects[i];
        let d = out.candidate_rects[i];
        s.push_str(&format!(
            "{},{},{},{}\x1f{},{},{},{}\x1f{},{},{},{}\x1f{},{},{},{}\n",
            l.left, l.top, l.right, l.bottom, t.left, t.top, t.right, t.bottom, c.left,
            c.top, c.right, c.bottom, d.left, d.top, d.right, d.bottom
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sz(cx: i32, cy: i32) -> Size {
        Size { cx, cy }
    }

    fn base_input(n: usize) -> LayoutInput {
        LayoutInput {
            offset_x: 0,
            offset_y: 0,
            margin_x: 8,
            margin_y: 6,
            candidate_spacing: 10,
            hilite_spacing: 4,
            max_width: 0,
            min_width: 0,
            min_height: 0,
            border: 0,
            spacing: 4,
            align: Align::Center,
            highlighted: 0,
            base_offset: 0,
            labels: vec![sz(10, 20); n],
            texts: vec![sz(40, 20); n],
            comments: vec![sz(20, 16); n],
            has_comment: vec![false; n],
        }
    }

    #[test]
    fn single_candidate_advances_x_by_label_text() {
        let mut inp = base_input(1);
        inp.has_comment = vec![false];
        let out = layout_horizontal(&inp);
        // label 在 x=8，text 在 8+10+4=22
        assert_eq!(out.label_rects[0].left, 8);
        assert_eq!(out.text_rects[0].left, 22);
        assert_eq!(out.text_rects[0].right, 62);
    }

    #[test]
    fn comment_takes_space_only_when_present() {
        let mut inp = base_input(2);
        inp.has_comment = vec![true, false];
        let out = layout_horizontal(&inp);
        // 第 0 个有 comment：占位 4 + 20
        assert!(out.comment_rects[0].width() > 0);
        // 第 1 个没有：宽度为 0（与 C++ 的 SetRect(w, height, w, ...) 一致）
        assert_eq!(out.comment_rects[1].width(), 0);
    }

    #[test]
    fn wraps_when_exceeding_max_width() {
        let mut inp = base_input(4);
        inp.max_width = 100;
        let out = layout_horizontal(&inp);
        // 每个候选 10+4+40=54，加间距 10 → 第二个就会超 100
        assert_eq!(out.row_of_candidate[0], 0);
        assert!(
            out.row_of_candidate[1] > 0 || out.row_of_candidate[2] > 0,
            "应该发生换行: {:?}",
            out.row_of_candidate
        );
        // 换行后第二个候选的 top 应该增大
        assert!(out.label_rects[1].top > out.label_rects[0].top);
    }

    #[test]
    fn row_height_is_max_of_three_segments() {
        let mut inp = base_input(1);
        inp.labels = vec![sz(10, 12)];
        inp.texts = vec![sz(40, 24)]; // 最高
        inp.comments = vec![sz(20, 16)];
        let out = layout_horizontal(&inp);
        assert_eq!(out.candidate_rects[0].height(), 24, "行高取三段最大值");
    }

    #[test]
    fn center_alignment_pushes_shorter_segments_down() {
        let mut inp = base_input(1);
        inp.labels = vec![sz(10, 10)];
        inp.texts = vec![sz(40, 30)];
        inp.comments = vec![sz(20, 30)];
        inp.has_comment = vec![false];
        inp.align = Align::Center;
        let out = layout_horizontal(&inp);
        // label 高 10，行高 30 → 下移 (30-10)/2 = 10
        assert_eq!(
            out.label_rects[0].top,
            out.candidate_rects[0].top + 10,
            "label 应垂直居中"
        );
    }

    #[test]
    fn bottom_alignment_pushes_shorter_segments_to_bottom() {
        let mut inp = base_input(1);
        inp.labels = vec![sz(10, 10)];
        inp.texts = vec![sz(40, 30)];
        inp.comments = vec![sz(20, 30)];
        inp.has_comment = vec![false];
        inp.align = Align::Bottom;
        let out = layout_horizontal(&inp);
        assert_eq!(
            out.label_rects[0].top,
            out.candidate_rects[0].top + 20,
            "label 应贴底"
        );
    }

    #[test]
    fn row_end_candidate_right_is_aligned() {
        let mut inp = base_input(2);
        inp.max_width = 200; // 不换行
        let out = layout_horizontal(&inp);
        // 最后一个候选的 right 应对齐到 width - margin_x
        assert_eq!(
            out.candidate_rects[1].right,
            out.content_width - inp.offset_x - inp.margin_x
        );
    }

    #[test]
    fn empty_input_is_safe_and_adds_margins() {
        let inp = LayoutInput {
            labels: vec![],
            texts: vec![],
            comments: vec![],
            has_comment: vec![],
            ..base_input(0)
        };
        let out = layout_horizontal(&inp);
        assert!(out.candidate_rects.is_empty());
        assert!(out.content_width > 0, "空态也要有边距宽度");
    }

    #[test]
    fn min_size_is_respected() {
        let mut inp = base_input(1);
        inp.min_width = 500;
        inp.min_height = 300;
        let out = layout_horizontal(&inp);
        assert!(out.content_width >= 500);
        assert!(out.content_height >= 300);
    }
}

// ---------------------------------------------------------------------------
// 竖排布局（迁自 `WeaselUI/VerticalLayout.cpp`）
//
// 这是**默认布局**：`UIStyle::layout_type` 默认 `LAYOUT_VERTICAL = 0`，
// 没在 weasel.custom.yaml 里配置过就是它。所以这一份才是实际生效的那个。
//
// 与横向布局的三个差别：
//   1. 候选**垂直**堆叠（`height += h`），宽度取所有候选的最大值；
//   2. comment 不在 text 右边紧挨着，而是**右对齐**到「有 comment 的候选里
//      最宽那个的右边」—— 需要两遍扫描（先求 `comment_shift_width`，再统一偏移）；
//   3. 高亮矩形取 label / text / comment 三者的**垂直范围并集**。
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct VLayoutInput {
    pub offset_x: i32,
    pub offset_y: i32,
    pub margin_x: i32,
    pub margin_y: i32,
    pub candidate_spacing: i32,
    /// `_style.hilite_spacing`
    pub space: i32,
    pub min_width: i32,
    pub min_height: i32,
    pub spacing: i32,
    pub align: Align,
    pub highlighted: usize,
    pub base_offset: i32,
    /// 字体是否有效（C++ 里用 `labelFontValid` 这类 0/1 标志参与宽度累加）
    pub label_font_valid: bool,
    pub text_font_valid: bool,
    pub cmt_font_valid: bool,
    pub labels: Vec<Size>,
    pub texts: Vec<Size>,
    pub comments: Vec<Size>,
    pub has_comment: Vec<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct VLayoutOutput {
    pub label_rects: Vec<Rect>,
    pub text_rects: Vec<Rect>,
    pub comment_rects: Vec<Rect>,
    pub candidate_rects: Vec<Rect>,
    pub content_width: i32,
    pub content_height: i32,
}

/// 竖排布局。纯计算，无副作用。
pub fn layout_vertical(input: &VLayoutInput) -> VLayoutOutput {
    let n = input
        .labels
        .len()
        .min(input.texts.len())
        .min(crate::layout::MAX_CANDIDATES_COUNT);
    let mut out = VLayoutOutput {
        label_rects: vec![Rect::default(); n],
        text_rects: vec![Rect::default(); n],
        comment_rects: vec![Rect::default(); n],
        candidate_rects: vec![Rect::default(); n],
        ..Default::default()
    };

    let lf = if input.label_font_valid { 1 } else { 0 };
    let tf = if input.text_font_valid { 1 } else { 0 };
    let cf = if input.cmt_font_valid { 1 } else { 0 };

    let mut width = 0i32;
    let mut height = input.margin_y;

    let mut comment_shift_width = 0i32;
    let mut max_candidate_width = 0i32;
    let mut max_comment_width = 0i32;

    for i in 0..n {
        if i > 0 {
            height += input.candidate_spacing;
        }

        let mut w = input.margin_x + input.base_offset;
        let mut h = 0i32;
        let mut candidate_width = input.base_offset;
        let mut comment_width = 0i32;

        // Label
        let ls = input.labels[i];
        out.label_rects[i] = Rect::new(w, height, w + ls.cx, height + ls.cy);
        w += (ls.cx + input.space) * lf;
        h = h.max(ls.cy);
        candidate_width += (ls.cx + input.space) * lf;

        // Text
        let ts = input.texts[i];
        out.text_rects[i] = Rect::new(w, height, w + ts.cx, height + ts.cy);
        w += ts.cx * tf;
        h = h.max(ts.cy);
        candidate_width += ts.cx * tf;
        max_candidate_width = max_candidate_width.max(candidate_width);

        // Comment：先记成 x 从 0 起，宽度统一到最后再偏移
        let has_cmt = input
            .has_comment
            .get(i)
            .copied()
            .unwrap_or_else(|| input.comments.get(i).map(|c| c.cx > 0).unwrap_or(false));
        if has_cmt {
            if let Some(cs) = input.comments.get(i).copied() {
                w += input.space;
                comment_shift_width = comment_shift_width.max(w);
                out.comment_rects[i] = Rect::new(0, height, cs.cx, height + cs.cy);
                w += cs.cx * cf;
                h = h.max(cs.cy);
                comment_width += cs.cx * cf;
                max_comment_width = max_comment_width.max(comment_width);
            }
        }

        // 行内垂直对齐
        if input.align != Align::Top {
            let (ol, ot, oc) = match input.align {
                Align::Center => (
                    (h - out.label_rects[i].height()) / 2,
                    (h - out.text_rects[i].height()) / 2,
                    (h - out.comment_rects[i].height()) / 2,
                ),
                Align::Bottom => (
                    h - out.label_rects[i].height(),
                    h - out.text_rects[i].height(),
                    h - out.comment_rects[i].height(),
                ),
                Align::Top => (0, 0, 0),
            };
            out.label_rects[i].offset(0, ol);
            out.text_rects[i].offset(0, ot);
            out.comment_rects[i].offset(0, oc);
        }

        // 高亮矩形垂直范围：label / text / comment 并集
        let mut hl_top = out.text_rects[i].top;
        let mut hl_bot = out.text_rects[i].bottom;
        if out.label_rects[i].height() > 0 {
            hl_top = hl_top.min(out.label_rects[i].top);
            hl_bot = hl_bot.max(out.text_rects[i].bottom);
        }
        if out.comment_rects[i].height() > 0 {
            hl_top = hl_top.min(out.comment_rects[i].top);
            hl_bot = hl_bot.max(out.comment_rects[i].bottom);
        }
        out.candidate_rects[i] = Rect::new(
            input.margin_x + input.offset_x,
            hl_top,
            width - input.margin_x + input.offset_x,
            hl_bot,
        );

        width = width.max(w);
        height += h;
    }

    // comment 统一右移：对齐到「有 comment 的最宽候选」的右侧
    let max_content_width = max_candidate_width.max(comment_shift_width + max_comment_width);
    width = width.max(max_content_width + 2 * input.margin_x);

    for i in 0..n {
        out.comment_rects[i].offset(input.margin_x + comment_shift_width, 0);
        let mut hl_top = out.text_rects[i].top;
        let mut hl_bot = out.text_rects[i].bottom;
        if out.label_rects[i].height() > 0 {
            hl_top = hl_top.min(out.label_rects[i].top);
            hl_bot = hl_bot.max(out.text_rects[i].bottom);
        }
        if out.comment_rects[i].height() > 0 {
            hl_top = hl_top.min(out.comment_rects[i].top);
            hl_bot = hl_bot.max(out.comment_rects[i].bottom);
        }
        out.candidate_rects[i] = Rect::new(
            input.margin_x + input.offset_x,
            hl_top,
            width - input.margin_x + input.offset_x,
            hl_bot,
        );
    }

    if n == 0 {
        height -= input.spacing;
    }
    height += input.margin_y;

    if n > 0 {
        width = width.max(input.min_width);
        height = height.max(input.min_height);
    }
    // 上游 rime/weasel#1975：inline_preedit + 零候选时高度可能算出 -1，
    // 绝不能把非正尺寸丢给 SetWindowPos / UpdateLayeredWindow（会让分层窗
    // 与它的 DIB 脱同步）。这里对所有情况都夹到 >= 1。
    width = width.max(1);
    height = height.max(1);

    // 右侧对齐：候选矩形右边贴到 width - margin_x
    for i in 0..n {
        let right = out.candidate_rects[i]
            .right
            .max(out.candidate_rects[i].left - input.margin_x + width - input.margin_x);
        out.comment_rects[i].offset(right - out.candidate_rects[i].right, 0);
        out.candidate_rects[i].right = right;
    }

    out.content_width = width + input.offset_x * 2;
    out.content_height = height + input.offset_y * 2;
    out
}

#[cfg(test)]
mod vertical_tests {
    use super::*;

    fn sz(cx: i32, cy: i32) -> Size {
        Size { cx, cy }
    }

    fn input(n: usize) -> VLayoutInput {
        VLayoutInput {
            offset_x: 0,
            offset_y: 0,
            margin_x: 5,
            margin_y: 4,
            candidate_spacing: 6,
            space: 3,
            min_width: 0,
            min_height: 0,
            spacing: 4,
            align: Align::Center,
            highlighted: 0,
            base_offset: 0,
            label_font_valid: true,
            text_font_valid: true,
            cmt_font_valid: true,
            labels: vec![sz(12, 18); n],
            texts: vec![sz(60, 18); n],
            comments: vec![sz(30, 14); n],
            has_comment: vec![false; n],
        }
    }

    #[test]
    fn candidates_stack_vertically() {
        let out = layout_vertical(&input(3));
        assert!(out.text_rects[1].top > out.text_rects[0].top, "应向下堆叠");
        assert!(out.text_rects[2].top > out.text_rects[1].top);
        // 同一列：label/text 左边缘一致
        assert_eq!(out.text_rects[0].left, out.text_rects[1].left);
    }

    #[test]
    fn row_height_is_max_of_label_text_comment() {
        let mut inp = input(1);
        inp.label_font_valid = true;
        inp.labels = vec![sz(12, 10)];
        inp.texts = vec![sz(60, 26)];
        inp.comments = vec![sz(30, 14)];
        inp.has_comment = vec![true];
        let out = layout_vertical(&inp);
        let h = out.text_rects[0].bottom - out.text_rects[0].top;
        assert_eq!(h, 26);
        // comment 垂直居中：top 应下移 (26-14)/2 = 6
        assert_eq!(out.comment_rects[0].top, out.text_rects[0].top + 6);
    }

    #[test]
    fn comments_align_to_widest_comment_row() {
        let mut inp = input(2);
        inp.has_comment = vec![true, true];
        inp.texts = vec![sz(40, 18), sz(80, 18)];
        let out = layout_vertical(&inp);
        // 两个 comment 左边缘必须一致（对齐到最宽那行的右侧）
        assert_eq!(out.comment_rects[0].left, out.comment_rects[1].left);
    }

    #[test]
    fn highlighted_rect_covers_all_three_segments() {
        let mut inp = input(1);
        inp.has_comment = vec![true];
        inp.labels = vec![sz(12, 10)];
        inp.texts = vec![sz(60, 26)];
        inp.comments = vec![sz(30, 14)];
        let out = layout_vertical(&inp);
        let c = out.candidate_rects[0];
        assert!(c.top <= out.label_rects[0].top.min(out.text_rects[0].top));
        assert!(c.bottom >= out.text_rects[0].bottom.max(out.comment_rects[0].bottom));
    }

    #[test]
    fn zero_candidates_clamps_to_positive_size() {
        // 上游 #1975：空列表 + inline_preedit 时高度可能算出负数
        let inp = VLayoutInput {
            labels: vec![],
            texts: vec![],
            comments: vec![],
            has_comment: vec![],
            ..input(0)
        };
        let out = layout_vertical(&inp);
        assert!(out.content_width >= 1);
        assert!(out.content_height >= 1, "尺寸必须为正，否则分层窗脱同步");
    }

    #[test]
    fn min_size_applies() {
        let mut inp = input(1);
        inp.min_width = 400;
        inp.min_height = 200;
        let out = layout_vertical(&inp);
        assert!(out.content_width >= 400);
        assert!(out.content_height >= 200);
    }
}

// ---------------------------------------------------------------------------
// 内联行布局（迁自 `StandardLayout::_LayoutInlineRect` + `_CalcStatusIconOffset`）
//
// preedit 与 aux 各占一行，三个布局（横/竖/竖排文字）共用这段逻辑。
// 它是个**改引用**的过程：既产出矩形，又把 width/height 推进一步。
// Rust 里用 `&mut` 表达同样的语义，调用方仍是 C++（它要拿回新尺寸）。
// ---------------------------------------------------------------------------

/// 状态图标的边长（与 C++ `Layout.h` 的 `STATUS_ICON_SIZE` 一致，
/// 那里取的是 `GetSystemMetrics(SM_CXICON)`）。
pub const STATUS_ICON_SIZE: i32 = 32;

#[derive(Debug, Clone, Copy)]
pub struct InlineRectInput {
    pub vertical_text_layout: bool,
    pub is_preedit: bool,
    pub size: Size,
    /// 翻页指示区宽度（横向布局用）
    pub pgw: i32,
    /// 翻页指示区高度（竖排用）
    pub pgh: i32,
    /// 横向布局传 margin_x，竖排传当前 width（决定 rect 的左/上）
    pub base_coord: i32,
    /// 左右边距。**注意与 base_coord 不是同一个量**：C++ 里 width 用的是
    /// `real_margin_x * 2 + size.cx`，而 rect 用 `base_coord`（= 1 倍 margin）。
    pub margin_x: i32,
    pub offset_y: i32,
    pub margin_y: i32,
    pub spacing: i32,
    pub show_status_icon: bool,
    pub icon_size: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Copy)]
pub struct InlineRectOutput {
    pub rect: Rect,
    pub width: i32,
    pub height: i32,
}

/// 状态图标相对文本的偏移：图标比文本高时上下居中，否则 0。
pub fn status_icon_offset(show: bool, icon_size: i32, extent: i32) -> i32 {
    if !show {
        return 0;
    }
    if icon_size >= extent {
        (icon_size - extent) / 2
    } else {
        0
    }
}

pub fn layout_inline_rect(inp: &InlineRectInput) -> InlineRectOutput {
    let mut width = inp.width;
    let mut height = inp.height;
    let rect;

    if inp.vertical_text_layout {
        // 竖排：沿 x 推进
        let _szx = if inp.is_preedit {
            inp.size.cx.max(inp.pgw)
        } else {
            inp.size.cx
        };
        let szy = if inp.is_preedit { inp.pgh } else { inp.size.cy };
        let xoffset = status_icon_offset(inp.show_status_icon, inp.icon_size, _szx);
        rect = Rect::new(
            width + xoffset,
            inp.base_coord,
            width + xoffset + inp.size.cx,
            inp.base_coord + inp.size.cy,
        );
        width += inp.size.cx + xoffset * 2 + inp.spacing;
        height = height.max(inp.offset_y + inp.margin_y + inp.size.cy + szy);
        if inp.show_status_icon && inp.is_preedit {
            height += STATUS_ICON_SIZE;
        }
    } else {
        // 横向：沿 y 推进
        let szx = if inp.is_preedit { inp.pgw } else { inp.size.cx };
        let szy = if inp.is_preedit {
            inp.size.cy.max(inp.pgh)
        } else {
            inp.size.cy
        };
        let yoffset = status_icon_offset(inp.show_status_icon, inp.icon_size, szy);
        rect = Rect::new(
            inp.base_coord,
            height + yoffset,
            inp.base_coord + inp.size.cx,
            height + yoffset + inp.size.cy,
        );
        height += inp.size.cy + 2 * yoffset + inp.spacing;
        // 与 C++ 一致：这里用 2 倍 margin，不是 base_coord
        width = width.max(
            inp.margin_x * 2 + inp.size.cx + if inp.is_preedit { szx } else { 0 },
        );
        if inp.show_status_icon && inp.is_preedit {
            width += STATUS_ICON_SIZE;
        }
    }

    InlineRectOutput {
        rect,
        width,
        height,
    }
}

/// 翻页指示区尺寸。`page_enabled` 为假时返回 0。
pub fn calc_page_indicator(
    page_enabled: bool,
    vertical_text_layout: bool,
    prev: Size,
    next: Size,
    hilite_spacing: i32,
    pad_x: i32,
    pad_y: i32,
) -> (i32, i32) {
    if !page_enabled {
        return (0, 0);
    }
    if vertical_text_layout {
        let h = prev.cy + next.cy + hilite_spacing + pad_y * 2;
        let w = prev.cx.max(next.cx);
        (w, h)
    } else {
        let w = prev.cx + next.cx + hilite_spacing + pad_x * 2;
        let h = prev.cy.max(next.cy);
        (w, h)
    }
}

#[cfg(test)]
mod inline_tests {
    use super::*;

    fn base(vertical: bool) -> InlineRectInput {
        InlineRectInput {
            vertical_text_layout: vertical,
            is_preedit: true,
            size: Size { cx: 100, cy: 20 },
            pgw: 30,
            pgh: 24,
            base_coord: 8,
            margin_x: 8,
            offset_y: 2,
            margin_y: 6,
            spacing: 4,
            show_status_icon: false,
            icon_size: STATUS_ICON_SIZE,
            width: 8,
            height: 6,
        }
    }

    #[test]
    fn horizontal_preedit_advances_height() {
        let inp = base(false);
        let out = layout_inline_rect(&inp);
        // rect 在 (base_coord=8, height=6) 起
        assert_eq!(out.rect.left, 8);
        assert_eq!(out.rect.top, 6);
        assert_eq!(out.rect.right, 108);
        assert_eq!(out.rect.bottom, 26);
        // 高度推进 = cy + spacing
        assert_eq!(out.height, 6 + 20 + 4);
    }

    #[test]
    fn horizontal_width_uses_double_margin() {
        // C++ 是 `real_margin_x * 2 + size.cx`，不是 `base_coord + size.cx`
        let mut inp = base(false);
        inp.margin_x = 8;
        inp.base_coord = 8;
        inp.size = Size { cx: 50, cy: 20 };
        inp.pgw = 0; // 关掉翻页指示，单独验证 margin 部分
        let out = layout_inline_rect(&inp);
        assert_eq!(out.width, 8 * 2 + 50, "width 必须用 2 倍 margin");
    }

    #[test]
    fn vertical_preedit_advances_width() {
        let inp = base(true);
        let out = layout_inline_rect(&inp);
        assert_eq!(out.rect.top, 8); // vertical 用 base_coord 当 y
        assert_eq!(out.rect.left, 8);
        assert_eq!(out.width, 8 + 100 + 4, "宽度 = 起点 + 文本宽 + spacing");
    }

    #[test]
    fn status_icon_offset_centers_when_icon_taller() {
        assert_eq!(status_icon_offset(true, 32, 20), 6);
        assert_eq!(status_icon_offset(true, 32, 40), 0, "图标比文本矮时不偏移");
        assert_eq!(status_icon_offset(false, 32, 20), 0);
    }

    #[test]
    fn status_icon_adds_size_only_for_preedit() {
        let mut inp = base(false);
        inp.show_status_icon = true;
        let preedit = layout_inline_rect(&inp);
        inp.is_preedit = false;
        let aux = layout_inline_rect(&inp);
        // 只有 preedit 会额外加图标尺寸
        assert!(preedit.width > aux.width);
    }

    #[test]
    fn page_indicator_horizontal() {
        let (w, h) = calc_page_indicator(
            true,
            false,
            Size { cx: 12, cy: 16 },
            Size { cx: 12, cy: 16 },
            4,
            3,
            2,
        );
        assert_eq!(w, 12 + 12 + 4 + 3 * 2);
        assert_eq!(h, 16);
    }

    #[test]
    fn page_indicator_vertical() {
        let (w, h) = calc_page_indicator(
            true,
            true,
            Size { cx: 12, cy: 16 },
            Size { cx: 12, cy: 16 },
            4,
            3,
            2,
        );
        assert_eq!(h, 16 + 16 + 4 + 2 * 2);
        assert_eq!(w, 12);
    }

    #[test]
    fn page_indicator_disabled_returns_zero() {
        let (w, h) = calc_page_indicator(false, false, Size { cx: 9, cy: 9 }, Size { cx: 9, cy: 9 }, 4, 3, 2);
        assert_eq!((w, h), (0, 0));
    }
}

// ---------------------------------------------------------------------------
// 候选窗定位（迁自 `WeaselPanel::_Reposition`）
//
// 决定候选窗出现在光标下方还是上方、左右贴哪边。用户对这块最敏感 ——
// 位置错一点就"候选窗跑到屏幕外/压住输入框"。
//
// 全部是整数几何，唯一的外部状态是 `sticky` / `istorepos` 两个标志，
// 所以做成「传入旧值、返回新值」的纯函数，调用方负责持久化。
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct RepositionInput {
    /// 显示器工作区（已排除任务栏）
    pub work_left: i32,
    pub work_top: i32,
    pub work_right: i32,
    pub work_bottom: i32,
    pub win_width: i32,
    pub win_height: i32,
    /// 输入光标矩形（只需要 left / top / bottom）
    pub input_left: i32,
    pub input_top: i32,
    pub input_bottom: i32,
    /// 阴影相关（C++ 侧已按 DPI 缩放后传入）
    pub shadow_radius: i32,
    pub shadow_offset_x: i32,
    pub shadow_offset_y: i32,
    pub shadow_transparent: bool,
    /// 布局的 offsetX / offsetY（分层窗留白）
    pub layout_offset_x: i32,
    pub layout_offset_y: i32,
    /// 是否为竖排文字布局、是否从左到右
    pub is_vertical_text: bool,
    pub vertical_text_left_to_right: bool,
    /// 是否为普通竖排（`vertical_auto_reverse` 只对它生效）
    pub is_vertical: bool,
    pub vertical_auto_reverse: bool,
    /// 调用方是否要求"顶部对齐"处理（C++ 的 `adj` 参数）
    pub adj: bool,
    /// 进入时的状态标志
    pub sticky: bool,
    pub istorepos: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepositionOutput {
    pub x: i32,
    pub y: i32,
    pub sticky: bool,
    pub istorepos: bool,
}

/// 计算候选窗左上角坐标。纯函数。
pub fn reposition(inp: &RepositionInput) -> RepositionOutput {
    // 可放置范围：右下边界各让出窗口自身尺寸
    let max_right = inp.work_right - inp.win_width;
    let max_bottom = inp.work_bottom - inp.win_height;

    let mut x = inp.input_left;
    let mut y = inp.input_bottom;
    let mut sticky = inp.sticky;
    let mut istorepos = inp.istorepos;

    if inp.shadow_radius != 0 {
        x -= if inp.shadow_offset_x >= 0 || inp.shadow_transparent {
            inp.layout_offset_x
        } else {
            inp.layout_offset_x / 2
        };
        if inp.adj {
            y -= if inp.shadow_offset_y > 0 || inp.shadow_transparent {
                inp.layout_offset_y
            } else {
                inp.layout_offset_y / 2
            };
        }
    }

    // 竖排文字且从右往左：窗口要贴到光标左侧
    if inp.is_vertical_text && !inp.vertical_text_left_to_right {
        x += inp.layout_offset_x - inp.win_width;
        if inp.shadow_offset_x < 0 {
            x += inp.layout_offset_x;
        }
    }

    if inp.adj {
        istorepos = false;
    }

    // 左右夹紧
    if x > max_right {
        x = max_right;
    }
    if x < inp.work_left {
        x = inp.work_left;
    }

    // 下方放不下（或已经吸顶）：翻到光标上方
    if y > max_bottom || sticky {
        sticky = true;
        y = inp.input_top - inp.win_height - 6;
        if inp.shadow_radius != 0 && inp.shadow_offset_y > 0 {
            y -= inp.shadow_offset_y;
        }
        istorepos = inp.vertical_auto_reverse && inp.is_vertical;
        if inp.shadow_radius > 0 {
            y += if inp.shadow_offset_y < 0 || inp.shadow_transparent {
                inp.layout_offset_y
            } else {
                inp.layout_offset_y / 2
            };
        }
    }

    if y < inp.work_top {
        y = inp.work_top;
    }

    RepositionOutput {
        x,
        y,
        sticky,
        istorepos,
    }
}

#[cfg(test)]
mod reposition_tests {
    use super::*;

    fn base() -> RepositionInput {
        RepositionInput {
            work_left: 0,
            work_top: 0,
            work_right: 1920,
            work_bottom: 1080,
            win_width: 200,
            win_height: 100,
            input_left: 300,
            input_top: 500,
            input_bottom: 520,
            shadow_radius: 0,
            shadow_offset_x: 0,
            shadow_offset_y: 0,
            shadow_transparent: false,
            layout_offset_x: 0,
            layout_offset_y: 0,
            is_vertical_text: false,
            vertical_text_left_to_right: true,
            is_vertical: true,
            vertical_auto_reverse: false,
            adj: false,
            sticky: false,
            istorepos: false,
        }
    }

    #[test]
    fn default_drops_below_caret() {
        let out = reposition(&base());
        assert_eq!((out.x, out.y), (300, 520));
        assert!(!out.sticky);
    }

    #[test]
    fn clamps_to_right_edge() {
        let mut inp = base();
        inp.input_left = 1900; // 窗口宽 200，放不下
        let out = reposition(&inp);
        assert_eq!(out.x, 1920 - 200, "右边不能超出工作区");
    }

    #[test]
    fn flips_above_when_no_room_below() {
        let mut inp = base();
        inp.input_top = 1000;
        inp.input_bottom = 1020; // 下方只剩 60px，窗口要 100
        let out = reposition(&inp);
        assert_eq!(out.y, 1000 - 100 - 6, "应翻到光标上方并留 6px");
        assert!(out.sticky, "翻上去后应置 sticky");
    }

    #[test]
    fn sticky_keeps_flipped_position() {
        let mut inp = base();
        inp.sticky = true;
        let out = reposition(&inp);
        assert_eq!(out.y, 500 - 100 - 6, "sticky 时即使下方有空间也保持在上方");
    }

    #[test]
    fn clamps_to_top_when_above_out_of_screen() {
        let mut inp = base();
        inp.input_top = 50;
        inp.input_bottom = 70; // 上方放不下
        inp.sticky = false;
        // 下方能放下，不会翻；这里强制 sticky 走翻转分支
        inp.sticky = true;
        let out = reposition(&inp);
        assert_eq!(out.y, 0, "翻上去后不能超出工作区顶部");
    }

    #[test]
    fn vertical_text_rtl_places_window_left_of_caret() {
        let mut inp = base();
        inp.is_vertical_text = true;
        inp.vertical_text_left_to_right = false;
        inp.win_width = 120;
        inp.layout_offset_x = 8;
        let out = reposition(&inp);
        // x = 300 + 8 - 120 = 188
        assert_eq!(out.x, 188);
    }

    #[test]
    fn adj_clears_istorepos() {
        let mut inp = base();
        inp.istorepos = true;
        inp.adj = true;
        let out = reposition(&inp);
        assert!(!out.istorepos, "adj 应把 istorepos 清掉");
    }

    #[test]
    fn vertical_auto_reverse_sets_istorepos_when_flipped() {
        let mut inp = base();
        inp.input_top = 1000;
        inp.input_bottom = 1020;
        inp.vertical_auto_reverse = true;
        inp.is_vertical = true;
        let out = reposition(&inp);
        assert!(out.istorepos, "竖排 + auto_reverse 翻转时应置 istorepos");
    }
}

// ---------------------------------------------------------------------------
// 状态图标布局（迁自 `StandardLayout::_UpdateStatusIconLayout`）
//
// 图标要和 preedit（或 aux）文字垂直居中、并且贴到内容区右侧/底部，
// 同时可能撑大整体尺寸。三个条件互相牵制，属于典型的"看起来简单、错一点就歪"。
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct StatusIconInput {
    /// 竖排文字布局走另一套坐标轴
    pub vertical_text: bool,
    pub show: bool,
    pub preedit: Rect,
    pub aux: Rect,
    pub spacing: i32,
    pub margin_x: i32,
    pub margin_y: i32,
    pub offset_x: i32,
    pub offset_y: i32,
    pub vertical_text_with_wrap: bool,
    pub fullscreen: bool,
    pub border: i32,
    pub width: i32,
    pub height: i32,
    pub icon_size: i32,
}

#[derive(Debug, Clone, Copy)]
pub struct StatusIconOutput {
    pub rect: Rect,
    pub width: i32,
    pub height: i32,
}

fn rect_is_null(r: &Rect) -> bool {
    r.left == 0 && r.top == 0 && r.right == 0 && r.bottom == 0
}

pub fn layout_status_icon(inp: &StatusIconInput) -> StatusIconOutput {
    let mut width = inp.width;
    let mut height = inp.height;
    let mut rect = Rect::default();

    if inp.show {
        if inp.vertical_text {
            let mut top = 0;
            let mut middle = 0;
            if !rect_is_null(&inp.preedit) {
                top = inp.preedit.bottom + inp.spacing;
                middle = (inp.preedit.left + inp.preedit.right) / 2;
            } else if !rect_is_null(&inp.aux) {
                top = inp.aux.bottom + inp.spacing;
                middle = (inp.aux.left + inp.aux.right) / 2;
            }
            if top != 0 && middle != 0 {
                let bottom_alignment = height - inp.margin_y - inp.icon_size;
                if top > bottom_alignment {
                    height = top + inp.icon_size + inp.margin_y;
                } else {
                    top = bottom_alignment;
                }
                rect = Rect::new(
                    middle - inp.icon_size / 2 + 1,
                    top,
                    middle + inp.icon_size / 2 + 1,
                    top + inp.icon_size + 1,
                );
            } else {
                rect = Rect::new(0, 0, inp.icon_size, inp.icon_size);
                rect.offset(inp.offset_x, inp.offset_y);
                width = inp.icon_size;
                height = (if inp.vertical_text_with_wrap {
                    inp.offset_y
                } else {
                    0
                }) + inp.icon_size;
            }
        } else {
            let mut left = 0;
            let mut middle = 0;
            if !rect_is_null(&inp.preedit) {
                left = inp.preedit.right + inp.spacing;
                middle = (inp.preedit.top + inp.preedit.bottom) / 2;
            } else if !rect_is_null(&inp.aux) {
                left = inp.aux.right + inp.spacing;
                middle = (inp.aux.top + inp.aux.bottom) / 2;
            }
            if left != 0 && middle != 0 {
                let right_alignment = width - inp.margin_x - inp.icon_size;
                if left > right_alignment {
                    width = left + inp.icon_size + inp.margin_x;
                } else {
                    left = right_alignment;
                }
                rect = Rect::new(
                    left,
                    middle - inp.icon_size / 2 + 1,
                    left + inp.icon_size,
                    middle + inp.icon_size / 2 + 1,
                );
            } else {
                rect = Rect::new(0, 0, inp.icon_size, inp.icon_size);
                rect.offset(inp.offset_x, inp.offset_y);
                width = inp.icon_size;
                height = inp.icon_size;
            }
        }
    }

    if inp.fullscreen {
        rect.offset(-inp.border, -inp.border);
    }

    StatusIconOutput {
        rect,
        width,
        height,
    }
}

#[cfg(test)]
mod status_icon_tests {
    use super::*;

    fn base() -> StatusIconInput {
        StatusIconInput {
            vertical_text: false,
            show: true,
            preedit: Rect::new(0, 0, 100, 20),
            aux: Rect::default(),
            spacing: 4,
            margin_x: 8,
            margin_y: 6,
            offset_x: 0,
            offset_y: 0,
            vertical_text_with_wrap: false,
            fullscreen: false,
            border: 0,
            width: 300,
            height: 100,
            icon_size: STATUS_ICON_SIZE,
        }
    }

    #[test]
    fn hidden_icon_leaves_everything_untouched() {
        let mut inp = base();
        inp.show = false;
        let out = layout_status_icon(&inp);
        assert_eq!(out.width, 300);
        assert_eq!(out.height, 100);
        assert_eq!(out.rect, Rect::default());
    }

    #[test]
    fn horizontal_icon_is_vertically_centered_with_preedit() {
        let out = layout_status_icon(&base());
        // preedit 垂直中心 = (0+20)/2 = 10；图标 32 → top = 10-16+1 = -5
        assert_eq!(out.rect.top, 10 - 32 / 2 + 1);
        // 水平位置由「贴右」还是「紧跟 preedit」决定，见下面两个用例
    }

    #[test]
    fn icon_sits_right_after_preedit_when_width_is_tight() {
        // 宽度刚好不够贴右时，图标紧跟 preedit 右侧并撑大宽度
        let mut inp = base();
        inp.width = 120;
        let out = layout_status_icon(&inp);
        assert_eq!(out.rect.left, inp.preedit.right + inp.spacing);
    }

    #[test]
    fn icon_pushes_width_when_too_close_to_right() {
        let mut inp = base();
        inp.width = 120; // 放不下：left=104, 需要 104+32+8=144
        let out = layout_status_icon(&inp);
        assert_eq!(out.width, 104 + 32 + 8, "宽度应被撑大");
    }

    #[test]
    fn icon_right_aligns_when_room_is_enough() {
        let mut inp = base();
        inp.width = 400;
        let out = layout_status_icon(&inp);
        // right_alignment = 400-8-32 = 360，left(104) < 360 → 贴右
        assert_eq!(out.rect.left, 360);
    }

    #[test]
    fn no_preedit_falls_back_to_corner_and_resizes() {
        let mut inp = base();
        inp.preedit = Rect::default();
        inp.aux = Rect::default();
        inp.offset_x = 3;
        inp.offset_y = 5;
        let out = layout_status_icon(&inp);
        assert_eq!((out.width, out.height), (32, 32), "无文字时尺寸就是图标大小");
        assert_eq!(out.rect.left, 3);
        assert_eq!(out.rect.top, 5);
    }

    #[test]
    fn fullscreen_shifts_icon_by_border() {
        let mut inp = base();
        inp.fullscreen = true;
        inp.border = 2;
        let normal = layout_status_icon(&base());
        let fs = layout_status_icon(&inp);
        assert_eq!(fs.rect.left, normal.rect.left - 2);
        assert_eq!(fs.rect.top, normal.rect.top - 2);
    }

    #[test]
    fn vertical_text_uses_bottom_alignment() {
        let mut inp = base();
        inp.vertical_text = true;
        inp.height = 200;
        let out = layout_status_icon(&inp);
        // bottom_alignment = 200-6-32 = 162；top = preedit.bottom+spacing = 24 → 取 162
        assert_eq!(out.rect.top, 162);
    }
}
