//! 球面光刻（sphere 档）的 CPU 位图渲染 —— C++ `BitmapRenderer::FillRoundedLighting`
//! 的逐行移植。
//!
//! ## 为什么要移植而不是用 D2D 画
//!
//! D2D 只能画几何图形（圆角矩形 + 渐变），画不出「球」：
//! C++ 那套是**逐像素 SDF**——同一个圆角矩形的距离场，
//! 再叠加球心偏移的 Lambert、高光点、1px 内缘环、钢弧、菲涅尔衰减。
//! 这些只能在 CPU 上逐像素算，算完把 32bpp 位图交给 D2D 贴上去。
//!
//! ## 与 C++ 的对应关系
//!
//! | C++ | 这里 |
//! |---|---|
//! | `FillRoundedLighting(rc, radius, top, bottom, glow, lighting, hl, sh)` | `fill_lighting()` |
//! | sphere 分支的 Lambert / 高光 / 内缘环 / 钢弧 / 菲涅尔 | 同函数内 `if sphere` 段 |
//! | `BlendPixel`（预乘 alpha 源覆盖） | `blend()` |
//! | `lighten` / `darken` | 同名函数 |
//!
//! 颜色顺序：C++ 里是 `0xAARRGGBB`；输出缓冲区是 **BGRA 预乘**（D2D 要的格式）。

use crate::style::Style;

/// 球与球之间的留白（显示为底板，不带任何填充）。
/// 球与球之间的留白。
///
/// 2026-11-26 从 18 降到 8：18 时球径被压到 92、格宽却有 165，
/// 视觉上「三个小球稀稀拉拉」（用户反馈「候选间隔太大」）。
/// 球与球之间的净间距。
///
/// 2026-11-26 用户「球体之间的间隔都不要」→ 归零，球在格子里直接挨着。
/// 球与球的间隙。
///
/// 2026-11-26 用户：**「间隔可以稍微有一点」** —— 从 0（完全相切）放到 3px，
/// 球与球之间留一道细缝，既不相连也不显得散。
// 球间距（2026-11-27 20:24 用户「球之间的间隔稍大一些」）：3 → 9
// 球间距（2026-11-27 22:54 用户「mbts 这类候选离得太开」）：18 → 10
pub const SPHERE_GAP: f32 = 9.0;  // 2026-12-01 23:45: 曾试 6 但配合 scale 0.82 会
// 让 4字球径(114px)超过格宽(110.4px)→球重叠，故回退 9。间隔改由 scale 下限
// 0.72→0.82 收紧（球更大→格内空档更小），不碰 gap。

/// 行推进距离（上下相邻两行球心间距）相对球径的倍率。
///
/// 2026-12-06 用户截图反馈「候选多个时上下分层两层间隔太大」：原来行推进
/// 直接用 `line_h`（≈2.4×字号，为容纳 4 字大球 + 字根三层而留的上限），
/// 但单/双字球径只有它的 0.68/0.79 倍，于是上下行之间空出约 1/3 行高。
/// 行推进改为「该行最大球径 + 一点行距」后，空隙回到与左右球间距同级。
/// 保留 1.08 而非 1.0：相邻两行球留 ~8% 呼吸位，不与左右 gap 反差过大。
pub const ROW_PITCH_FACTOR: f32 = 1.08;

/// 由每行球径算行推进距离：行距 = 该行内最大球径 × 倍率，且不小于最小行距。
///
/// `ball_diameters` 是该行每个候选的球径；`min_pitch` 通常是 `SPHERE_GAP`，
/// 保证全小球时也不会贴死。纯函数，便于单测。
pub fn row_pitch_of(ball_diameters: &[f32], min_pitch: f32) -> f32 {
    let max_d = ball_diameters.iter().cloned().fold(0.0f32, f32::max);
    (max_d * ROW_PITCH_FACTOR).max(min_pitch)
}

/// 球下方留给「注释」的高度。
///
/// z 反查（`reverse_lookup_filter@ci_reverse_lookup`，tags: rvlk2）会给每个候选
/// 填上五笔字根/编码，前端要把它画在球下面 —— 用户要求「z 键反查候选后面带上字根反查」。
/// 普通五笔候选的 comment 是空的，这条带不会显示，只是格子高度统一多一点。
pub const SPHERE_COMMENT_H: f32 = 20.0;

#[inline]
fn a(c: u32) -> u32 {
    (c >> 24) & 0xFF
}
#[inline]
fn r(c: u32) -> i32 {
    ((c >> 16) & 0xFF) as i32
}
#[inline]
fn g(c: u32) -> i32 {
    ((c >> 8) & 0xFF) as i32
}
#[inline]
fn b(c: u32) -> i32 {
    (c & 0xFF) as i32
}
#[inline]
fn clamp255(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

/// 向白色靠拢 `t`（C++ `lighten`）。
pub fn lighten(c: u32, t: f32) -> u32 {
    let (r0, g0, b0) = (r(c) as f32, g(c) as f32, b(c) as f32);
    let r1 = r0 + (255.0 - r0) * t;
    let g1 = g0 + (255.0 - g0) * t;
    let b1 = b0 + (255.0 - b0) * t;
    ((a(c) as u32) << 24)
        | ((r1 as u32 & 0xFF) << 16)
        | ((g1 as u32 & 0xFF) << 8)
        | (b1 as u32 & 0xFF)
}

/// 向黑色靠拢 `t`（C++ `darken`）。
pub fn darken(c: u32, t: f32) -> u32 {
    let k = 1.0 - t;
    let r1 = r(c) as f32 * k;
    let g1 = g(c) as f32 * k;
    let b1 = b(c) as f32 * k;
    ((a(c) as u32) << 24)
        | ((r1 as u32 & 0xFF) << 16)
        | ((g1 as u32 & 0xFF) << 8)
        | (b1 as u32 & 0xFF)
}

/// 画布：BGRA 预乘 alpha。
pub struct Canvas {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>, // 每像素 0xAARRGGBB（预乘后）
}

impl Canvas {
    pub fn new(w: i32, h: i32) -> Self {
        Self {
            w,
            h,
            px: vec![0; (w.max(0) * h.max(0)) as usize],
        }
    }

    /// 源覆盖混合（C++ `BlendPixel`）。src 颜色未预乘，alpha=0..255。
    #[inline]
    pub fn blend_pub(&mut self, x: i32, y: i32, sr: u8, sg: u8, sb: u8, sa: u8) {
        self.blend(x, y, sr, sg, sb, sa)
    }

    fn blend(&mut self, x: i32, y: i32, sr: u8, sg: u8, sb: u8, sa: u8) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h || sa == 0 {
            return;
        }
        let i = (y * self.w + x) as usize;
        let dst = self.px[i];
        let da = ((dst >> 24) & 0xFF) as u32;
        let sa_f = sa as f32 / 255.0;
        let da_f = da as f32 / 255.0;
        let out_a = sa_f + da_f * (1.0 - sa_f);
        if out_a <= 0.0 {
            self.px[i] = 0;
            return;
        }
        let mix = |sc: u8, dc: u32| -> u32 {
            let sc = sc as f32 / 255.0;
            let dc = ((dc & 0xFF) as f32) / 255.0;
            let o = (sc * sa_f + dc * da_f * (1.0 - sa_f)) / out_a;
            (o * 255.0 + 0.5) as u32 & 0xFF
        };
        let (dr, dg, db) = (
            (dst >> 16) & 0xFF,
            (dst >> 8) & 0xFF,
            dst & 0xFF,
        );
        let or = mix(sr, dr);
        let og = mix(sg, dg);
        let ob = mix(sb, db);
        let oa = (out_a * 255.0 + 0.5) as u32 & 0xFF;
        self.px[i] = (oa << 24) | (or << 16) | (og << 8) | ob;
    }

    /// 供 D2D 用的 BGRA 字节序 + 预乘。
    ///
    /// 内部存的是「预乘后的 0xAARRGGBB」：预乘已经乘过 alpha，
    /// 这里只需换字节序，**不能再乘一次**。
    /// 导出 BGRA 字节序。
    ///
    /// **必须预乘 alpha**（2026-11-27 用户「现在还是有边框」的根因）。
    ///
    /// `blend()` 内部按「非预乘」方式存颜色（`px` 是 `RRGGBBAA`，
    /// RGB 没有乘 alpha）。而 `UpdateLayeredWindow` 我们传的是
    /// `AC_SRC_ALPHA`——这个标志要求源像素**已预乘**。
    ///
    /// 不预乘时，半透明像素的实际显示色 = RGB × alpha，
    /// 但 DWM 会拿一个「看起来饱和」的 RGB 去混背景 —— 球缘那一圈
    /// 低 alpha 但高饱和的像素就变成了一圈**亮边/边框**。
    /// 球内实心区域 alpha=255 不受影响，所以只有边缘露馅。
    pub fn to_bgra(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.px.len() * 4);
        for c in &self.px {
            let aa = (c >> 24) as u8;
            let rr = (c >> 16) as u8;
            let gg = (c >> 8) as u8;
            let bb = *c as u8;
            // 预乘：channel × alpha / 255（四舍五入）
            let a = aa as u32;
            let pm = |v: u8| -> u8 {
                if aa == 255 {
                    v
                } else if aa == 0 {
                    0
                } else {
                    ((v as u32 * a + 127) / 255) as u8
                }
            };
            out.push(pm(bb));
            out.push(pm(gg));
            out.push(pm(rr));
            out.push(aa);
        }
        out
    }
}

/// 移植自 C++ `FillRoundedLighting`（sphere 分支）。
///
/// `lighting`：0=off（平涂）、1=glass、2=neon、3=sphere。
#[allow(clippy::too_many_arguments)]
pub fn fill_lighting(
    cv: &mut Canvas,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    radius: i32,
    top_color: u32,
    bottom_color: u32,
    glow_color: u32,
    lighting: u8,
    highlight: f32,
    shade: f32,
) {
    if a(top_color) == 0 {
        return;
    }
    let x0 = x0.max(0);
    let y0 = y0.max(0);
    let x1 = x1.min(cv.w);
    let y1 = y1.min(cv.h);
    if x1 <= x0 || y1 <= y0 {
        return;
    }

    let w = (x1 - x0) as f32;
    let h = (y1 - y0) as f32;
    let half_w = w * 0.5;
    let half_h = h * 0.5;
    let rad = (radius.max(0) as f32).min(half_w.min(half_h));
    let cx = x0 as f32 + half_w;
    let cy = y0 as f32 + half_h;
    let bx = half_w - rad;
    let by = half_h - rad;

    let grad = bottom_color != 0 && bottom_color != top_color;
    let a0 = a(top_color);
    let (tr, tg, tb) = (r(top_color), g(top_color), b(top_color));
    let (br, bg, bb) = if grad {
        (r(bottom_color), g(bottom_color), b(bottom_color))
    } else {
        (tr, tg, tb)
    };
    let (gr, gg, gb) = (r(glow_color), g(glow_color), b(glow_color));
    let span = (y1 - y0 - 1).max(1) as f32;

    let glass = lighting == 1;
    let neon = lighting == 2;
    let sphere = lighting == 3;
    let highlight = highlight.max(0.0);
    let shade = shade.max(0.0);

    for y in y0..y1 {
        let py = y as f32 + 0.5;
        let dy = (py - cy).abs() - by;
        let my = dy.max(0.0);
        let t = (y - y0) as f32 / span;
        let hl = if t < 0.5 {
            highlight * (1.0 - t * 2.0)
        } else {
            0.0
        };
        let sh = if t > 0.62 {
            shade * (t - 0.62) / 0.38
        } else {
            0.0
        };
        let row_r = tr + ((br - tr) as f32 * t) as i32;
        let row_g = tg + ((bg - tg) as f32 * t) as i32;
        let row_b = tb + ((bb - tb) as f32 * t) as i32;

        for x in x0..x1 {
            let px = x as f32 + 0.5;
            let dx = (px - cx).abs() - bx;
            let mx = dx.max(0.0);
            let outside = (mx * mx + my * my).sqrt();
            let inside = dx.max(dy).min(0.0);
            let dist = outside + inside - rad;
            let mut cov = 0.5 - dist;
            if cov <= 0.0 {
                continue;
            }
            if cov > 1.0 {
                cov = 1.0;
            }
            // 抗锯齿用 smoothstep（C++ hq 分支）
            cov = cov * cov * (3.0 - 2.0 * cov);

            let mut cr = row_r;
            let mut cg = row_g;
            let mut cb = row_b;

            if sphere {
                // 左上点光源的 Lambert 近似
                let sx = (px - (x0 as f32 + w * 0.36)) / (w * 0.62);
                let sy = (py - (y0 as f32 + h * 0.30)) / (h * 0.72);
                let d2 = sx * sx + sy * sy;
                let mut lam = 1.0 - d2;
                if lam < 0.0 {
                    lam = 0.0;
                }
                lam = lam.powf(1.15);
                // **Lambert 对比加大**（2026-11-26「3d 感不强」）。
                // 原来 gain = 0.52 + lam*0.55 → 明暗差 0.55，球看着平。
                // 改成 0.40 + lam*0.78 → 背光面更暗、受光面更亮，弧面立刻鼓起来。
                let gain = 0.40 + lam * 0.78;
                cr = (cr as f32 * gain) as i32;
                cg = (cg as f32 * gain) as i32;
                cb = (cb as f32 * gain) as i32;

                // 顶部斜面白高光：**彻底关掉**（2026-11-26 用户「第一行白光消失了
                // 但是第二行候选又有了」）。
                //
                // 这一层按「行内 Y 比例 t」计算，每颗球都会在顶部叠一层白。
                // 之前 0.34 → 0.10 只是变淡，第二行（选中项底色更深）对比更明显
                // 就露出来了。既然用户要「不要白光」，这里直接给 0，
                // 立体感全部交给 top/bottom 渐变 + Lambert + 菲涅尔。
                let th = 1.0 - t * 3.2;
                if th > 0.0 {
                    let k = th * 0.0;
                    cr += ((255 - cr) as f32 * k) as i32;
                    cg += ((255 - cg) as f32 * k) as i32;
                    cb += ((255 - cb) as f32 * k) as i32;
                }
                // 球面高光点：0.20 → 0.05（用户「还是有白点」）
                // 收小范围 + 大幅降强度，从「一颗白点」变成极淡的受光暗示。
                let mut spec = 1.0 - d2.sqrt() * 2.6;
                if spec > 0.0 {
                    spec = spec * spec * spec * 0.05;
                    cr += ((255 - cr) as f32 * spec) as i32;
                    cg += ((255 - cg) as f32 * spec) as i32;
                    cb += ((255 - cb) as f32 * spec) as i32;
                }
                // **光刻感：内缘亮环加强**（2026-11-26 用户「增加一些光刻效果」）。
                //
                // 这一层模拟玻璃壳的内壁反射：球缘内侧 1.6px 一圈亮线。
                // 之前是 0.14（怕白边），现在球底已经换成深蓝 —— 深底上的亮环
                // 读起来是「玻璃厚度」，而不是「白描边」，所以可以放到 0.38。
                if dist > -1.6 && dist <= 0.0 {
                    let k = (1.0 + dist / 1.6) * 0.52;
                    cr += ((255 - cr) as f32 * k) as i32;
                    cg += ((255 - cg) as f32 * k) as i32;
                    cb += ((255 - cb) as f32 * k) as i32;
                }
                // 深空雕球：t≈0.27 的冷钢弧（0.45 → 0.60，刻痕更明显）
                let arc_d = (t - 0.27) / 0.10;
                let arc = (-arc_d * arc_d * 2.6).exp() * 0.60;
                if arc > 0.002 {
                    cr += ((235 - cr) as f32 * 0.18 * arc) as i32;
                    cg += ((245 - cg) as f32 * 0.20 * arc) as i32;
                    cb += ((255 - cb) as f32 * 0.24 * arc) as i32;
                }
                // **菲涅尔边缘提到 0.12**（光刻感）：掠射角一圈微亮，
                // 像玻璃表面在光线下的折射边缘。仍向底部衰减，不会底部发光。
                let nz = (1.0 - d2).max(0.0).sqrt();
                let fres = (1.0 - nz).powf(2.4) * 0.12 * (1.0 - t * 0.80);
                cr += ((255 - cr) as f32 * fres) as i32;
                cg += ((255 - cg) as f32 * fres) as i32;
                cb += ((255 - cb) as f32 * fres) as i32;
            }

            if hl > 0.0 {
                cr += ((255 - cr) as f32 * hl) as i32;
                cg += ((255 - cg) as f32 * hl) as i32;
                cb += ((255 - cb) as f32 * hl) as i32;
            }
            if neon && dist > -12.0 && dist <= 0.0 {
                let dd = -dist;
                let rim = (-dd / 1.8).exp() * 0.62;
                let halo = (-dd / 4.2).exp() * 0.30;
                let gval = (rim + halo).min(1.0) * 0.90;
                cr += ((gr - cr) as f32 * gval) as i32;
                cg += ((gg - cg) as f32 * gval) as i32;
                cb += ((gb - cb) as f32 * gval) as i32;
            }
            let mut dark = sh;
            if glass || neon {
                if dist > -2.2 {
                    let e = (dist + 2.2) / 2.2;
                    dark += 0.165 * (e * e * (3.0 - 2.0 * e));
                }
            }
            if dark > 0.0 {
                let k = 1.0 - dark.min(1.0);
                cr = (cr as f32 * k) as i32;
                cg = (cg as f32 * k) as i32;
                cb = (cb as f32 * k) as i32;
            }
            let eff_a = (a0 as f32 * cov + 0.5) as u8;
            cv.blend(x, y, clamp255(cr), clamp255(cg), clamp255(cb), eff_a);
        }
    }
}

/// 某个候选格的"球"框（正方形，居中，留间隙）。
///
/// ## 为什么要正方形
///
/// 圆角矩形的半径一旦取 `min(w,h)/2`，只有**正方形**才退化成圆；
/// 格子通常是扁的（宽 > 高），直接取半径会得到一条**胶囊**——
/// 这正是 v13 和 C++ 原版观感的差别所在（C++ 是一颗颗分开的圆球）。
///
/// 间隙 `gap` 是球与球之间的留白，C++ 靠格宽与球径的差自然形成。
pub fn ball_rect(
    cell_left: f32,
    cell_top: f32,
    cell_w: f32,
    line_h: f32,
    gap: f32,
    reserve_bottom: f32,
    reserve_left: f32,
) -> (f32, f32, f32, f32) {
    // 球在「扣掉**上方**注释带 + 左侧序号栏」之后的区域里居中。
    //
    // 2026-11-26 用户要求：**字根/拼音放球上方**（原来在球下方），
    // 序号放球左上角。所以 reserve_bottom 语义改成「上方预留」，
    // 名字保留是为了不动调用点。
    let usable_h = (line_h - reserve_bottom).max(8.0);
    let usable_w = (cell_w - reserve_left).max(8.0);
    // 2026-12-03 用户「球不要都一样大，按内容自适应」：
    // 原来 side = min(行高, 格宽)，而格宽最大 0.92×行高 < 行高-gap，
    // 导致所有球都被行高卡住=同样大，字数缩放完全失效。
    // 改成**格宽主导**：球径 = 格宽 - gap，行高只做安全上限（防溢出）。
    let side = (usable_w - gap).min(usable_h - gap * 0.5).max(8.0);
    let cx = cell_left + reserve_left + usable_w * 0.5;
    // 球整体下移 reserve_bottom，把上方让给字根/拼音
    let cy = cell_top + reserve_bottom + usable_h * 0.5;
    (
        cx - side * 0.5,
        cy - side * 0.5,
        cx + side * 0.5,
        cy + side * 0.5,
    )
}

/// 球外的柔光圈（"光球"的那层辉光）。
///
/// C++ 的 sphere 档 `glow=0`，球本身不带外发光；但用户要的是"光球"，
/// 所以在球外面补一圈**指数衰减**的柔光：`dist` 从 0 向外到 `reach`，
/// 强度按 `exp(-dd / k)` 掉，颜色取球的受光色再提亮。
///
/// 注意：这层画在球**外面**，所以不能走 `fill_lighting`（那里 `cov<=0` 直接跳过），
/// 得单独按"到圆周的距离"混合。
fn halo(
    cv: &mut Canvas,
    cx: f32,
    cy: f32,
    rad: f32,
    color: u32,
    reach: f32,
    strength: f32,
) {
    let (cr0, cg0, cb0) = (r(color) as u8, g(color) as u8, b(color) as u8);
    let x0 = (cx - rad - reach).floor().max(0.0) as i32;
    let x1 = (cx + rad + reach).ceil().min(cv.w as f32) as i32;
    let y0 = (cy - rad - reach).floor().max(0.0) as i32;
    let y1 = (cy + rad + reach).ceil().min(cv.h as f32) as i32;
    for y in y0..y1 {
        for x in x0..x1 {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let d = (dx * dx + dy * dy).sqrt();
            let dd = d - rad;
            if dd < -1.0 || dd > reach {
                continue;
            }
            // 在圆内不画（球体自己会盖住），只补外侧
            if dd < 0.0 {
                continue;
            }
            let k = (-dd / (reach * 0.42)).exp() * strength;
            if k <= 0.004 {
                continue;
            }
            let a = (k * 255.0).clamp(0.0, 255.0) as u8;
            cv.blend_pub(x, y, cr0, cg0, cb0, a);
        }
    }
}


/// 盒式模糊一遍（水平或垂直），用来做**软投影**。
///
/// 为什么不用真高斯：半径只有 6~10px，三趟盒式模糊在视觉上等价，
/// 但复杂度从 O(r²) 降到 O(r)，每帧几万像素也不卡。
fn box_blur(src: &[f32], dst: &mut [f32], w: usize, h: usize, r: usize, horizontal: bool) {
    let len = if horizontal { w } else { h };
    for line in 0..if horizontal { h } else { w } {
        let mut acc = 0.0f32;
        let idx = |i: usize| -> usize {
            if horizontal {
                line * w + i
            } else {
                i * w + line
            }
        };
        // 初始化窗口
        for i in 0..=r.min(len - 1) {
            acc += src[idx(i)];
        }
        let win = (2 * r + 1) as f32;
        for i in 0..len {
            dst[idx(i)] = acc / win;
            let out_i = i.saturating_sub(r);
            let in_i = (i + r + 1).min(len - 1);
            if i + r + 1 < len {
                acc += src[idx(in_i)] - src[idx(out_i)];
            } else {
                acc -= src[idx(out_i)];
            }
        }
    }
}

/// 柔投影（三趟盒式模糊 ≈ 高斯）：画在球之前，给球一个"压下去"的落影。
///
/// **贴图边界必须 ≥ 模糊半径**（2026-11-26 用户「辉光边缘紧贴球形边缘
/// 不要是正方形」）。
///
/// 之前 `pad = 6`，而 `blur_r = rad*0.22`（半径 75 → 16）——
/// **模糊半径 16 大于留白 6**，模糊核吃到贴图边界就被截断，
/// 结果球外出现一圈**直边**，看起来是个方框。
///
/// 现在 `blur_r` 固定为小值（4），`pad = blur_r*2 + 2` 保证模糊完全在
/// 贴图内部完成；投影只比球大 10px，边缘是连续的圆弧衰减。
fn shadow(cv: &mut Canvas, cx: f32, cy: f32, rad: f32, color: u32, strength: f32) {
    let blur_r = 4.0f32;
    // pad 从 10 收到 6（2026-11-26 用户「已经圆形了，可以稍微再小点」）。
    // 下限是 blur_r + 2 = 6 —— 再小模糊就会被截断成直边。
    let pad = 6.0f32;
    let w = ((rad + pad) * 2.0) as usize + 2;
    let h = w;
    let mut mask = vec![0.0f32; w * h];
    let (ox, oy) = (cx - w as f32 * 0.5, cy - h as f32 * 0.5);
    let rr = rad * 0.98;
    for y in 0..h {
        for x in 0..w {
            let dy = (oy + y as f32 + 0.5 - cy) / rr;
            let dx = (ox + x as f32 + 0.5 - cx) / rr;
            let d = (dx * dx + dy * dy).sqrt();
            if d < 1.0 {
                mask[y * w + x] = 1.0;
            }
        }
    }
    let mut tmp = vec![0.0f32; w * h];
    // 与上方的 `pad` 配套：固定 4，绝不超过留白（否则模糊被截断成直边）
    let blur_r = 4usize;
    for _ in 0..3 {
        box_blur(&mask, &mut tmp, w, h, blur_r, true);
        box_blur(&tmp, &mut mask, w, h, blur_r, false);
    }
    let (sr, sg, sb) = (r(color) as u8, g(color) as u8, b(color) as u8);
    for y in 0..h {
        for x in 0..w {
            let a = mask[y * w + x] * strength;
            if a <= 0.004 {
                continue;
            }
            let px = (ox + x as f32) as i32;
            let py = (oy + y as f32 + 3.0) as i32; // 往下偏 3px
            cv.blend_pub(px, py, sr, sg, sb, (a * 255.0) as u8);
        }
    }
}

/// 画整个候选窗：底板 + 每个候选一颗球。
///
/// 与 C++ `WeaselPanelQingjian` 的对应：
/// * 底板 `rc` 用 `back_color` 走同一个 `fill_lighting`（所以长面板也是上亮下暗）；
/// * 每个候选格 `rc` 用 `candidate_back_color`（选中用 `hilited_candidate_back_color`），
///   半径取 `min(w,h)/2` → 圆角矩形退化成**圆**，就是那颗球。
#[allow(clippy::too_many_arguments)]
pub fn render_panel(
    w: i32,
    h: i32,
    cand_count: usize,
    selected: usize,
    line_h: f32,
    // 2026-12-06：行推进口径。窗口高度按收紧后的 pitch 算，球也必须按 pitch
    // 落位，否则最后一行球落到窗口外。普通档/加词窗传 line_h 即等价旧行为。
    row_pitch: f32,
    pad_x: f32,
    pad_y: f32,
    cols: usize,
    st: &Style,
    reserve_bottom: f32,
    reserve_left: f32,
    // **右侧要扣掉的宽度**（光晕留白 + 速度栏）。
    // 画布本身仍是整窗 `w`（否则 UpdateLayeredWindow 尺寸对不上），
    // 但球的排布区域要排除这块，才能和文字用同一个 cell_w。
    pad_right: f32,
) -> Canvas {
    let mut cv = Canvas::new(w, h);

    // 底板：**2026-11-26 用户「只要候选，其它地方全部变成空白，不要边框」**
    // → 不画底板，整窗只留球（alpha=0 的像素在分层窗里就是全透明）。
    // 需要恢复浅灰底板时把下面这段注释放开即可。
    // {
    //     let bg: u32 = 0xFFEA_EAEA;
    //     let r = 14.0f32;
    //     for y in 0..h {
    //         for x in 0..w { ... }
    //     }
    // }
    // （浅灰底板已按用户 2026-11-26 要求移除：整窗只留球，其余全透明。）
    let _ = st;

    if cand_count == 0 {
        return cv;
    }

    let cell_w = ((w as f32 - pad_x * 2.0 - pad_right).max(16.0)) / cols.max(1) as f32;
    for i in 0..cand_count {
        let row = (i / cols) as f32;
        let col = (i % cols) as f32;
        let cx0 = pad_x + col * cell_w;
        let cy0 = pad_y + row * row_pitch;
        // 球面档用正方形球框（居中、留 10px 间隙），不是填满格子
        let (bx0, by0, bx1, by1) =
            ball_rect(cx0, cy0, cell_w, line_h, SPHERE_GAP, reserve_bottom, reserve_left);
        let x0 = bx0 as i32;
        let y0 = by0 as i32;
        let x1 = bx1 as i32;
        let y1 = by1 as i32;
        // 球底色：**不再直接吃配置色**。
        //
        // `graphite` 的 `candidate_back_color` 是 0xFF4E2C18（深棕），
        // `hilited_candidate_back_color` 是 0xFF6E4226（更深的棕）——
        // 压在浅灰底板上就是用户说的「巧克力色 / 有点屎色」。
        // 这里统一换成浅蓝玉：未选中浅、选中深，两种都在高明度区间，
        // 浅灰底上清爽，也给深色候选字留足对比度。
        // **换深底色**（2026-11-26 用户「更换更深的底色吧 还是有白边」）。
        //
        // 之前是浅蓝 0xC3D8EC —— 它本身接近白，任何提亮/内环/光晕叠上去
        // 都会被读成「白边」，怎么调参数都去不干净。根子在底色太浅。
        //
        // 现在换成中深蓝：
        //   未选中 0x4A6E96（沉稳的蓝灰）
        //   选中   0x2F5480（更深一档，靠「暗」区分选中而不是靠亮）
        // 深底还有个副作用是好的：候选字改用白字后对比度反而更高。
        // **深灰球面**（2026-11-27 20:05 用户：「球形背景用深灰，不用蓝色」）。
        // 未选中 0x3C3C3E，选中 0x2E2E30（靠更暗区分）。
        let base: u32 = if i == selected {
            0xFF_2E2E_30
        } else {
            0xFF_3C3C_3E
        };
        if a(base) == 0 {
            continue;
        }
        // 球面档的颜色推导（C++ fillLighting 里 lighting==3 的分支）
        let a0 = a(base);
        let aa = if a0 >= 0x28 {
            a0
        } else {
            (a0 + 0x28).min(0x60)
        };
        let opaque = (base & 0x00FF_FFFF) | (aa << 24);
        // 浅蓝球不需要深色时代那么重的明暗差：0.12 / 0.26 已能看出体积，
        // 再大就会把浅蓝压成灰蓝、受光面提成惨白（原来的 0.24 / 0.42 是给深棕球调的）。
        // **3D 加强**（2026-11-26 用户「3d 感不强 增强些」）。
        //
        // 只用「暗」建立体积，不加任何白色：
        //   top    +16%（不变，提亮多了会白）
        //   bottom -38%（原 -26%，球底明显沉下去）
        //   sh 0.40（原 0.26，底部阴影更深）
        // 再加下面的 Lambert 对比拉大，弧面明暗过渡更陡。
        // **顶部稍亮**（2026-11-26 用户「顶部可以稍亮一些，有一些光照亮的感觉」）。
        // top 16% → 24%：只提一点，让球顶像被上方光源照到；
        // 深蓝底色 +24% 仍是蓝调，不会冲到白（之前 30% 才发白）。
        let top = lighten(opaque, 0.24);
        let bottom = darken(opaque, 0.38);
        // 半径取短边一半 → 圆
        let radius = ((x1 - x0).min(y1 - y0) / 2).max(1);
        // 先铺外辉光，再画球体压在上面
        let ccx = (x0 + x1) as f32 * 0.5;
        let ccy = (y0 + y1) as f32 * 0.5;
        // **外辉光彻底关闭**（2026-11-27 用户「边框还在」）。
        //
        // 即使 reach 只有 1px、强度 0.10，它仍在球外写了一层半透明像素。
        // 在浅色背景下，这一圈低 alpha 的暗蓝看起来就是**一圈描边**。
        // 现在球外零图层：`halo` 强度 0，`shadow` 强度 0，
        // 唯一的过渡是 fill_lighting 内部的边缘抗锯齿。
        shadow(&mut cv, ccx, ccy, radius as f32, 0x00_1018_22, 0.0);
        halo(
            &mut cv,
            ccx,
            ccy,
            radius as f32,
            darken(opaque, 0.40),
            0.0,
            0.0,
        );
        // **sh 加深到 0.40**（原 0.26）：底部阴影是「球体压下去」的主要来源，
        // 加深它是增强 3D 又不产生白光的唯一手段。
        // **顶部微光**（`hl` 0 → 0.05）：只在球的上半部叠一层极淡的亮，
        // 模拟上方光源照亮球顶。0.05 这个量级不会成白边，只是"有光"。
        fill_lighting(
            &mut cv, x0, y0, x1, y1, radius, top, bottom, 0, 3, 0.05, 0.40,
        );
    }
    cv
}

#[cfg(test)]
mod row_pitch_tests {
    use super::*;

    #[test]
    fn two_char_row_is_tight() {
        // 双字球径 112px：旧行距 line_h≈154 → 空 42px；新行距 ≈121 → 空 9px。
        let pitch = row_pitch_of(&[112.0, 112.0, 112.0], SPHERE_GAP);
        assert!((pitch - 112.0 * ROW_PITCH_FACTOR).abs() < 0.01);
        assert!(pitch - 112.0 <= 12.0, "上下空隙应接近左右 gap");
    }

    #[test]
    fn pitch_follows_largest_ball_in_row() {
        // 一行里有 4 字大球(150)时行距必须跟着最大球，否则球会重叠。
        let pitch = row_pitch_of(&[80.0, 150.0, 96.0], SPHERE_GAP);
        assert!(pitch >= 150.0, "不能小于最大球径");
        assert!((pitch - 150.0 * ROW_PITCH_FACTOR).abs() < 0.01);
    }

    #[test]
    fn all_tiny_balls_keep_min_gap() {
        let pitch = row_pitch_of(&[2.0, 3.0], SPHERE_GAP);
        assert_eq!(pitch, SPHERE_GAP, "极小球也要有最小行距");
    }

    #[test]
    fn empty_row_is_safe() {
        assert_eq!(row_pitch_of(&[], SPHERE_GAP), SPHERE_GAP);
    }

    #[test]
    fn compares_with_old_fixed_line_h() {
        // 旧实现空隙 = line_h - ball_d；line_h=154、球径 112 → 42px。
        let old_gap = 154.0f32 - 112.0;
        let new_gap = row_pitch_of(&[112.0], SPHERE_GAP) - 112.0;
        assert!(new_gap < old_gap * 0.5, "空隙至少减半");
    }
}
