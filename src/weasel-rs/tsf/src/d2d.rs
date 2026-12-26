//! 候选窗的 D2D 渲染层（替代 GDI，出 3D 光影效果）。
//!
//! ## 为什么需要这一层
//!
//! GDI 只能画硬边矩形和单色填充，做不出 C++ 版那种立体感。D2D + DirectWrite 才有：
//!
//! * **渐变边框**：左上偏亮、右下偏暗 —— 立体光源感
//! * **圆角**：D2D 原生 `FillRoundedRectangle`，不需要 `SetWindowRgn`
//! * **选中高亮**：竖向渐变（上浅下深），像按下去的高光条
//! * **文字抗锯齿**：DirectWrite 的 grayscale/ClearType 比 GDI 的 `TextOutW` 干净
//!
//! 结构上保留 GDI 兜底：D2D 初始化失败（老系统/驱动异常）时自动退回
//! `candidate_window::draw_candidates_gdi`，功能不受影响。
//!
//! ## 线程模型
//!
//! D2D 设备是 STA 资源，只在创建它的线程（TSF 的 UI 线程）用。
//! 全部放 `thread_local`，不涉及跨线程。

#![allow(non_snake_case)]

use std::cell::RefCell;

use windows::core::{w, Interface, HSTRING, PCWSTR};
use windows_numerics::Vector2;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1LinearGradientBrush,
    ID2D1SolidColorBrush, D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_GAMMA_2_2, D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_BITMAP_PROPERTIES,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
    D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
};

/// 渲染上下文（每线程一份，绑定到一个 HWND）。
pub struct D2d {
    factory: ID2D1Factory,
    dwrite: IDWriteFactory,
    rt: Option<ID2D1HwndRenderTarget>,
    /// 候选字号。
    text_fmt: IDWriteTextFormat,
    /// 序号字号（略小）。
    label_fmt: IDWriteTextFormat,
    /// 候选注释字号（更小，C++ 的 comment_font_point 对应物）。
    comment_fmt: IDWriteTextFormat,
    /// 居中版候选格式（球面档：文字要落在球心，不是格子左边）。
    text_center_fmt: IDWriteTextFormat,
    /// 按字号缓存的居中格式（球面档字号自适应用，避免每帧重建）。
    size_fmts: RefCell<Vec<(i32, IDWriteTextFormat)>>,
    /// 主题配色（球面档要用它算球色与文字色）。
    style: crate::style::Style,
    /// 绑定的窗口；换窗口就要重建 rt。
    hwnd: HWND,
    /// **刷子缓存**：每帧 `CreateSolidColorBrush` 5 次 ≈ 3.6ms（实测），
    /// 建一次留着复用。rt 重建时一并重建（刷子绑定到 rt）。
    brushes: Option<Brushes>,
}

struct Brushes {
    bg: ID2D1SolidColorBrush,
    sel: ID2D1SolidColorBrush,
    hi: ID2D1SolidColorBrush,
    edge: ID2D1SolidColorBrush,
    label: ID2D1SolidColorBrush,
    text: ID2D1SolidColorBrush,
    comment: ID2D1SolidColorBrush,
    /// 顶边高光（纯白，模拟受光面）。
    top_light: ID2D1SolidColorBrush,
    /// 底边暗边（模拟背光面 → 立体感）。
    bottom_shade: ID2D1SolidColorBrush,
    /// 面板竖向渐变（对应 C++ `FillRoundedLighting` 的 top→bottom 端点色）。
    panel_grad: ID2D1LinearGradientBrush,
    /// 选中格竖向渐变。
    sel_grad: ID2D1LinearGradientBrush,
    /// 选中格顶部柔光（白 → 透明），代替生硬的 2px 白条。
    sel_sheen: ID2D1LinearGradientBrush,
    /// 内描边（C++ 那条 0.165 暗边的对应物，压在边框内侧）。
    inner: ID2D1SolidColorBrush,
    /// 外缘柔光（C++ 霓虹内缘辉光的简化：两圈低透明度描边）。
    glow: ID2D1SolidColorBrush,
}

thread_local! {
    static CTX: RefCell<Option<D2d>> = const { RefCell::new(None) };
}

impl D2d {
    /// 为窗口创建（或复用）渲染上下文。失败返回 `None`，调用方退回 GDI。
    fn acquire(hwnd: HWND, font_px: f32, comment_px: f32) -> Option<()> {
        CTX.with(|c| {
            let mut slot = c.try_borrow_mut().ok()?;
            // 已存在且窗口一致 → 复用。
            if let Some(cur) = slot.as_ref() {
                if cur.hwnd == hwnd {
                    return Some(());
                }
            }
            unsafe {
                let factory: ID2D1Factory =
                    D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()?;
                let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;

                // 微软雅黑：中英文都好看，系统必装。
                let text_fmt = dwrite
                    .CreateTextFormat(
                        w!("Microsoft YaHei"),
                        None,
                        DWRITE_FONT_WEIGHT_NORMAL,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        font_px,
                        w!("zh-cn"),
                    )
                    .ok()?;
                let label_fmt = dwrite
                    .CreateTextFormat(
                        w!("Microsoft YaHei"),
                        None,
                        DWRITE_FONT_WEIGHT_NORMAL,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        font_px * 0.62,
                        w!("zh-cn"),
                    )
                    .ok()?;
                // 注释字号格式：**优先用字根字体**（`98WB-2.otf`）。
                //
                // 为什么不能像正文那样直接用系统字体：字根是自定义字形，
                // 系统字体集合里没有，DWrite 会回退成方框（实测 `过 □□□□·fpi`）。
                // GDI 侧靠 `AddFontResourceW` 注册到进程字体表就够，但 DWrite
                // 只看自己的系统集合 —— 必须用 Factory5 的 FontSet 路线把文件塞进去。
                let comment_fmt = match radical_collection(&dwrite) {
                    Some((coll, family)) => {
                        let base: windows::Win32::Graphics::DirectWrite::IDWriteFontCollection =
                            coll.cast().ok()?;
                        match dwrite.CreateTextFormat(
                            &HSTRING::from(family.as_str()),
                            Some(&base),
                            DWRITE_FONT_WEIGHT_NORMAL,
                            DWRITE_FONT_STYLE_NORMAL,
                            DWRITE_FONT_STRETCH_NORMAL,
                            comment_px,
                            w!("zh-cn"),
                        ) {
                            Ok(f) => {
                                crate::com::log_event(&format!(
                                    "d2d: 注释字体已用自定义集合 family={family}"
                                ));
                                f
                            }
                            Err(e) => {
                                crate::com::log_event(&format!(
                                    "d2d: 自定义集合建格式失败 {e}，回退雅黑"
                                ));
                                dwrite.CreateTextFormat(
                                    w!("Microsoft YaHei"), None,
                                    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL,
                                    DWRITE_FONT_STRETCH_NORMAL, comment_px, w!("zh-cn"),
                                ).ok()?
                            }
                        }
                    }
                    None => dwrite
                        .CreateTextFormat(
                            w!("Microsoft YaHei"),
                            None,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            DWRITE_FONT_STYLE_NORMAL,
                            DWRITE_FONT_STRETCH_NORMAL,
                            font_px * 0.62,
                            w!("zh-cn"),
                        )
                        .ok()?,
                };

                // **必须关掉自动换行**（2026-11-25 实测）：
                // `DrawText` 默认 word-wrap，候选文字比 rect 宽时会折到第二行，
                // 而第二行落在 rect 外被裁掉 —— 表现就是「三字以上的候选不显示」。
                // 同时设居中，让文字在行高内垂直居中（行高 99 > 字高 75）。
                let _ = text_fmt.SetWordWrapping(
                    windows::Win32::Graphics::DirectWrite::DWRITE_WORD_WRAPPING_NO_WRAP,
                );
                let _ = text_fmt.SetParagraphAlignment(
                    windows::Win32::Graphics::DirectWrite::DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                );
                let _ = text_fmt.SetTextAlignment(
                    windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT_LEADING,
                );
                let _ = label_fmt.SetWordWrapping(
                    windows::Win32::Graphics::DirectWrite::DWRITE_WORD_WRAPPING_NO_WRAP,
                );
                let _ = label_fmt.SetParagraphAlignment(
                    windows::Win32::Graphics::DirectWrite::DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                );
                // 居中版：球面档专用
                let text_center_fmt = dwrite
                    .CreateTextFormat(
                        w!("Microsoft YaHei"),
                        None,
                        DWRITE_FONT_WEIGHT_NORMAL,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        font_px,
                        w!("zh-cn"),
                    )
                    .ok()?;
                let _ = text_center_fmt.SetWordWrapping(
                    windows::Win32::Graphics::DirectWrite::DWRITE_WORD_WRAPPING_NO_WRAP,
                );
                let _ = text_center_fmt.SetParagraphAlignment(
                    windows::Win32::Graphics::DirectWrite::DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                );
                let _ = text_center_fmt.SetTextAlignment(
                    windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT_CENTER,
                );
                let _ = comment_fmt.SetWordWrapping(
                    windows::Win32::Graphics::DirectWrite::DWRITE_WORD_WRAPPING_NO_WRAP,
                );
                let _ = comment_fmt.SetParagraphAlignment(
                    windows::Win32::Graphics::DirectWrite::DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                );

                let style = crate::style::load();
                crate::com::log_event(&format!(
                    "d2d: 配色 {} · lighting={} back={:08X} cand={:08X}",
                    style.source, style.lighting, style.back, style.cand_back
                ));
                *slot = Some(D2d {
                    factory,
                    dwrite,
                    rt: None,
                    text_fmt,
                    label_fmt,
                    comment_fmt,
                    text_center_fmt,
                    size_fmts: RefCell::new(Vec::new()),
                    hwnd,
                    style,
                    brushes: None,
                });
                crate::com::log_event("d2d: 渲染上下文初始化成功");
                Some(())
            }
        })
    }

    /// 确保 render target 存在且尺寸匹配。
    fn ensure_rt(&mut self, w: u32, h: u32) -> Option<()> {
        if w == 0 || h == 0 {
            return None;
        }
        if let Some(rt) = self.rt.as_ref() {
            {
                let size = unsafe { rt.GetPixelSize() };
                if size.width == w && size.height == h {
                    return Some(());
                }
                // 尺寸变了就 Resize（比重建便宜）。
                let new_size = D2D_SIZE_U {
                    width: w,
                    height: h,
                };
                if unsafe { rt.Resize(&new_size) }.is_ok() {
                    return Some(());
                }
            }
            self.rt = None;
        }
        unsafe {
            // **必须显式指定 96 DPI**（2026-11-25 实测）：
            // 默认 `dpiX/dpiY = 0` 表示「用系统 DPI」。用户机器是 144（150% 缩放），
            // 于是 75 DIP 的字体被渲染成 112 像素 —— 窗口 170 宽装不下
            // 「序号 + 一个字」，行高 89 也只够 2 行，第 3 个候选直接被裁掉。
            // 我们的窗口尺寸和行高都按 **物理像素** 算，所以这里也必须固定 96。
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U {
                    width: w,
                    height: h,
                },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            match self
                .factory
                .CreateHwndRenderTarget(&rt_props, &hwnd_props)
            {
                Ok(rt) => {
                    self.rt = Some(rt);
                    self.brushes = None;
                    Some(())
                }
                Err(e) => {
                    crate::com::log_event(&format!("d2d: CreateHwndRenderTarget 失败 {e}"));
                    None
                }
            }
        }
    }

    /// 丢一次 `BeginDraw`/`EndDraw`，把整个候选窗画出来。
    /// 取指定字号的居中格式（按 0.5px 粒度缓存）。
    ///
    /// 球面档每颗球的可用宽度不同，字号要各自缩；
    /// 每帧新建 TextFormat 会拖慢绘制，所以按字号缓存复用。
    fn fmt_at(&self, size: f32) -> Option<IDWriteTextFormat> {
        let key = (size * 2.0).round() as i32;
        if let Some((_, f)) = self.size_fmts.borrow().iter().find(|(k, _)| *k == key) {
            return Some(f.clone());
        }
        let f = unsafe {
            self.dwrite
                .CreateTextFormat(
                    w!("Microsoft YaHei"),
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    key as f32 / 2.0,
                    w!("zh-cn"),
                )
                .ok()?
        };
        unsafe {
            let _ = f.SetWordWrapping(
                windows::Win32::Graphics::DirectWrite::DWRITE_WORD_WRAPPING_NO_WRAP,
            );
            let _ = f.SetParagraphAlignment(
                windows::Win32::Graphics::DirectWrite::DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            );
            let _ = f.SetTextAlignment(
                windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }
        self.size_fmts.borrow_mut().push((key, f.clone()));
        Some(f)
    }

    fn paint(
        &mut self,
        cands: &[(String, String)],
        selected: usize,
        line_h: f32,
        pad_x: f32,
        pad_y: f32,
        font_px: f32,
        cols: usize,
    ) {
        let (w, h) = match self.rt.as_ref() {
            Some(rt) => {
                let s = unsafe { rt.GetPixelSize() };
                (s.width as f32, s.height as f32)
            }
            None => return,
        };
        let Some(rt_arc) = self.rt.as_ref() else {
            return;
        };

        // 懒创建刷子（一次），之后每帧复用 —— 这是 3.6ms → <1ms 的关键。
        if self.brushes.is_none() {
            let mk = |c: D2D1_COLOR_F| unsafe { rt_arc.CreateSolidColorBrush(&c, None).ok() };
            let bg = mk(D2D1_COLOR_F_RGBA(1.0, 1.0, 1.0, 1.0));
            let sel = mk(D2D1_COLOR_F_RGBA(0.80, 0.88, 1.0, 1.0));
            let hi = mk(D2D1_COLOR_F_RGBA(1.0, 1.0, 1.0, 0.55));
            let edge = mk(D2D1_COLOR_F_RGBA(0.78, 0.80, 0.84, 1.0));
            let label = mk(D2D1_COLOR_F_RGBA(0.45, 0.47, 0.50, 1.0));
            let text = mk(D2D1_COLOR_F_RGBA(0.10, 0.11, 0.12, 1.0));
            // 注释灰：比正文浅、比序号深一点，读得出但不抢主体
            let comment = mk(D2D1_COLOR_F_RGBA(0.42, 0.45, 0.50, 1.0));
            let top_light = mk(D2D1_COLOR_F_RGBA(1.0, 1.0, 1.0, 0.95));
            let bottom_shade = mk(D2D1_COLOR_F_RGBA(0.62, 0.65, 0.72, 0.55));
            let inner = mk(D2D1_COLOR_F_RGBA(0.16, 0.20, 0.28, 0.10));
            let glow = mk(D2D1_COLOR_F_RGBA(0.31, 0.52, 0.88, 0.12));

            // 竖向渐变刷子。端点每帧按实际高度重设（见 paint 里 SetEndPoint）。
            let grad = |stops: &[(f32, D2D1_COLOR_F)]| {
                let v: Vec<D2D1_GRADIENT_STOP> = stops
                    .iter()
                    .map(|(pos, c)| D2D1_GRADIENT_STOP {
                        position: *pos,
                        color: *c,
                    })
                    .collect();
                unsafe {
                    let coll = rt_arc
                        .CreateGradientStopCollection(&v, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
                        .ok()?;
                    let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                        startPoint: Vector2 { X: 0.0, Y: 0.0 },
                        endPoint: Vector2 { X: 0.0, Y: 1.0 },
                    };
                    rt_arc.CreateLinearGradientBrush(&props, None, &coll).ok()
                }
            };
            // 面板：近白 → 淡灰蓝。照 C++ neon 档的「上亮下暗」思路，但换成浅色主题。
            let panel_grad = grad(&[
                (0.0, D2D1_COLOR_F_RGBA(0.99, 0.99, 1.0, 1.0)),
                (0.55, D2D1_COLOR_F_RGBA(0.96, 0.97, 0.99, 1.0)),
                (1.0, D2D1_COLOR_F_RGBA(0.90, 0.93, 0.97, 1.0)),
            ]);
            // 选中格：亮蓝 → 稍深，配合顶部柔光形成凸起感。
            let sel_grad = grad(&[
                (0.0, D2D1_COLOR_F_RGBA(0.83, 0.90, 1.0, 1.0)),
                (1.0, D2D1_COLOR_F_RGBA(0.68, 0.80, 0.97, 1.0)),
            ]);
            // 选中格顶部柔光：白 0.75 → 透明
            let sel_sheen = grad(&[
                (0.0, D2D1_COLOR_F_RGBA(1.0, 1.0, 1.0, 0.75)),
                (1.0, D2D1_COLOR_F_RGBA(1.0, 1.0, 1.0, 0.0)),
            ]);
            match (
                bg, sel, hi, edge, label, text, comment, top_light, bottom_shade, inner, glow,
                panel_grad, sel_grad, sel_sheen,
            ) {
                (
                    Some(bg),
                    Some(sel),
                    Some(hi),
                    Some(edge),
                    Some(label),
                    Some(text),
                    Some(comment),
                    Some(top_light),
                    Some(bottom_shade),
                    Some(inner),
                    Some(glow),
                    Some(panel_grad),
                    Some(sel_grad),
                    Some(sel_sheen),
                ) => {
                    self.brushes = Some(Brushes {
                        bg,
                        sel,
                        hi,
                        edge,
                        label,
                        text,
                        comment,
                        top_light,
                        bottom_shade,
                        panel_grad,
                        sel_grad,
                        sel_sheen,
                        inner,
                        glow,
                    });
                }
                _ => {
                    crate::com::log_event("d2d: 创建刷子失败");
                    return;
                }
            }
        }
        let Some(br) = self.brushes.as_ref() else {
            return;
        };

        unsafe {
            rt_arc.BeginDraw();

            // ---- 背景 ----
            // sphere 档：CPU 逐像素算好（球面 SDF），当位图贴上来 —— D2D 画不出球。
            // 其余档：竖向渐变圆角面板（端点每帧按实际高度重设）。
            let sphere_mode = self.style.lighting == 3;
            if sphere_mode {
                let cv = crate::sphere::render_panel(
                    w as i32,
                    h as i32,
                    cands.len(),
                    selected,
                    line_h,
                    // D2D 是兜底回退路径，窗口高度口径未收紧，沿用 line_h 保持原行为。
                    line_h,
                    pad_x,
                    pad_y,
                    cols,
                    &self.style,
                    crate::sphere::SPHERE_COMMENT_H,
                    24.0,
                    // D2D 路径没有单独的速度栏，右侧留白按 0 处理，
                    // 与 `pad_x` 对称即可。
                    0.0,
                );
                let mut bgra = cv.to_bgra();
                let props = D2D1_BITMAP_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                };
                if let Ok(bmp) = rt_arc.CreateBitmap(
                    D2D_SIZE_U {
                        width: w as u32,
                        height: h as u32,
                    },
                    Some(bgra.as_mut_ptr() as *const core::ffi::c_void),
                    (w as u32) * 4,
                    &props,
                ) {
                    // 参数顺序是 (bitmap, destRect, opacity, interp, srcRect) ——
                    // 与 MSDN 的 C++ 签名不同，别照抄。
                    rt_arc.DrawBitmap(
                        &bmp,
                        None,
                        1.0,
                        D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                        None,
                    );
                } else {
                    crate::com::log_event("d2d: 球面位图创建失败");
                }
            } else {
                let outer = D2D1_ROUNDED_RECT_R(0.0, 0.0, w, h, 8.0);
                let _ = br.panel_grad.SetStartPoint(Vector2 { X: 0.0, Y: 0.0 });
                let _ = br.panel_grad.SetEndPoint(Vector2 { X: 0.0, Y: h });
                rt_arc.FillRoundedRectangle(&outer, &br.panel_grad);
            }

            // 选中行：竖向渐变 + 顶部高光，做出「压下去」的立体感。
            // **横向布局**：每行最多 cols 个，超出换行。
            let label_w = font_px * 0.85;
            let cell_w = (w - pad_x * 2.0) / cols as f32;
            if !sphere_mode && selected < cands.len() {
                let s_row = (selected / cols) as f32;
                let s_col = (selected % cols) as f32;
                let left = pad_x + s_col * cell_w;
                let top = pad_y + s_row * line_h;
                let sel_rect =
                    D2D1_ROUNDED_RECT_R(left, top, left + cell_w - 4.0, top + line_h, 6.0);

                // 外缘柔光：选中格外面套一圈低透明度描边，模拟 C++ 的内缘辉光。
                // 真正的 DP 模糊要用 ID2D1DeviceContext + Effect，这里用两圈描边
                // 近似 —— 尺寸只有几十像素，肉眼分辨不出差别。
                let g1 = D2D1_ROUNDED_RECT_R(
                    left - 0.5,
                    top - 0.5,
                    left + cell_w - 3.5,
                    top + line_h + 0.5,
                    7.0,
                );
                rt_arc.DrawRoundedRectangle(&g1, &br.glow, 2.0, None);

                // 选中格：竖向渐变（亮 → 稍深）
                let _ = br.sel_grad.SetStartPoint(Vector2 { X: 0.0, Y: top });
                let _ = br
                    .sel_grad
                    .SetEndPoint(Vector2 { X: 0.0, Y: top + line_h });
                rt_arc.FillRoundedRectangle(&sel_rect, &br.sel_grad);

                // 顶部柔光：白 → 透明，比原来那条 45% 高的硬边白块自然
                let hi_rect = D2D1_ROUNDED_RECT_R(
                    left + 1.0,
                    top + 1.0,
                    left + cell_w - 5.0,
                    top + line_h * 0.55,
                    5.0,
                );
                let _ = br.sel_sheen.SetStartPoint(Vector2 {
                    X: 0.0,
                    Y: top + 1.0,
                });
                let _ = br.sel_sheen.SetEndPoint(Vector2 {
                    X: 0.0,
                    Y: top + line_h * 0.55,
                });
                rt_arc.FillRoundedRectangle(&hi_rect, &br.sel_sheen);
            }

            // 边框：非球面档才画（球面档的边由 SDF 自己出）。
            if !sphere_mode {
                let stroke = D2D1_ROUNDED_RECT_R(0.5, 0.5, w - 0.5, h - 0.5, 8.0);
                rt_arc.DrawRoundedRectangle(&stroke, &br.edge, 1.0, None);
            }

            // ---- 立体感：顶边高光 + **内描边** ----
            // 渐变负责大面明暗；这里补两条线：
            //   ① 顶边 1.5px 白线（受光棱，比原来的 2px 白条细，不抢文字）
            //   ② 内侧 1px 暗线（C++ `FillRoundedLighting` 里 0.165 暗边的对应物）
            if !sphere_mode {
                let top_band = D2D1_ROUNDED_RECT_R(2.0, 1.0, w - 2.0, 2.5, 1.0);
                rt_arc.FillRoundedRectangle(&top_band, &br.top_light);
                let inner_r = D2D1_ROUNDED_RECT_R(1.0, 1.0, w - 1.0, h - 1.0, 7.5);
                rt_arc.DrawRoundedRectangle(&inner_r, &br.inner, 1.0, None);
            }
            let _ = br.bottom_shade;

            // 文字：序号（灰、小一号）+ 候选（深灰黑）。
            // 和窗口宽度计算保持同一个公式，否则序号会压在候选上。
            for (i, (text, comment)) in cands.iter().enumerate() {
                let row = (i / cols) as f32;
                let col = (i % cols) as f32;
                let left = pad_x + col * cell_w;
                let top = pad_y + row * line_h;

                // **球面档：恢复「每个候选不同颜色」**（2026-11-26 用户
                // 「候选彩色又丢失」）。
                //
                // 之前这里统一用了 style.text（深色）——那是给浅色球配的。
                // 现在球底换成深蓝，深字压上去直接糊掉，看起来就像「彩色丢了」。
                // 改用 candidate_window::sphere_color_light 的浅色散列：
                // 每个词拿一个高明度低饱和的颜色，深底上清楚且仍然有区分度。
                // 选中项用纯白（比其它候选更亮，视觉上自然突出）。
                let (lbl_color, txt_color) = if sphere_mode {
                    (
                        0x00C8_D8E8, // 序号：浅青灰
                        if i == selected {
                            // 选中项用琥珀金（用户要求「不要用白色」），
                            // 在深蓝球上是最高对比的非白颜色。
                            0x00FF_D54F
                        } else {
                            crate::candidate_window::sphere_color_light(i, text)
                        },
                    )
                } else {
                    (0x0000_0000, 0x0000_0000) // 0 = 用缓存刷子
                };
                let mk_brush = |c: u32| {
                    if c == 0 {
                        return None;
                    }
                    let f = D2D1_COLOR_F_RGBA(
                        ((c >> 16) & 0xFF) as f32 / 255.0,
                        ((c >> 8) & 0xFF) as f32 / 255.0,
                        (c & 0xFF) as f32 / 255.0,
                        ((c >> 24) & 0xFF) as f32 / 255.0,
                    );
                    unsafe { rt_arc.CreateSolidColorBrush(&f, None).ok() }
                };
                let lbl_brush = mk_brush(lbl_color);
                let txt_brush = mk_brush(txt_color);

                let label: Vec<u16> = format!("{}.", i + 1).encode_utf16().collect();
                let rect = rect_f(left, top - 2.0, left + label_w, top + line_h);
                let _ = rt_arc.DrawText(
                    &label,
                    &self.label_fmt,
                    &rect,
                    lbl_brush.as_ref().unwrap_or(&br.label),
                    windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE,
                    windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                );

                let wide: Vec<u16> = text.encode_utf16().collect();
                // 球面档：文字要落在球心；非球面档仍在格子内右移一个序号的宽度。
                let (fmt, rect) = if sphere_mode {
                    let (bx0, by0, bx1, by1) = crate::sphere::ball_rect(
                        left,
                        top,
                        cell_w,
                        line_h,
                        crate::sphere::SPHERE_GAP,
                        crate::sphere::SPHERE_COMMENT_H,
                        24.0,
                    );
                    // **字号自适应**：球是圆的，文字必须落在内接矩形里，
                    // 否则两三个字就会顶出球边（v15 就是这样）。
                    // 先按基准字号量一次宽度，超了就按比例缩，最低不缩到 60%。
                    let ball_w = (bx1 - bx0) * 0.72; // 圆内可用宽度（留内切余量）
                    let mut size = font_px;
                    if let Ok(layout) =
                        self.dwrite
                            .CreateTextLayout(&wide, &self.text_fmt, 2000.0, line_h)
                    {
                        let mut m = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
                        if unsafe { layout.GetMetrics(&mut m) }.is_ok() && m.widthIncludingTrailingWhitespace > 0.0 {
                            let tw = m.widthIncludingTrailingWhitespace;
                            if tw > ball_w {
                                size = (font_px * ball_w / tw).max(font_px * 0.6);
                            }
                        }
                    }
                    let fmt = self
                        .fmt_at(size)
                        .unwrap_or_else(|| self.text_center_fmt.clone());
                    (fmt, rect_f(bx0, by0, bx1, by1))
                } else {
                    (
                        self.text_fmt.clone(),
                        rect_f(left + label_w, top - 2.0, left + cell_w, top + line_h),
                    )
                };
                let _ = rt_arc.DrawText(
                    &wide,
                    &fmt,
                    &rect,
                    txt_brush.as_ref().unwrap_or(&br.text),
                    windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE,
                    windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                );

                // ---- 注释（编码 / 字根）----
                // D2D 路径此前**只画纯文本**，注释整块缺失（GDI 路径有）。
                // 补上后信息才完整：候选 + 编码/字根，和 C++ 版对齐。
                // 位置照 GDI：候选文字右侧 +6px，字号 0.62 倍。
                if !comment.is_empty() {
                    // 量出候选文字实际宽度，注释才能紧跟在它后面（而非固定位置）
                    let mut text_w = cell_w - label_w;
                    if let Ok(layout) = self.dwrite.CreateTextLayout(
                        &wide,
                        &self.text_fmt,
                        cell_w.max(1.0),
                        line_h.max(1.0),
                    ) {
                        // windows 0.62：GetMetrics 是出参，不是返回值
                        let mut m = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
                        if unsafe { layout.GetMetrics(&mut m) }.is_ok() {
                            text_w = m.widthIncludingTrailingWhitespace;
                        }
                    }
                    let cm: Vec<u16> = comment.encode_utf16().collect();
                    let crect = rect_f(
                        left + label_w + text_w + 6.0,
                        top - 2.0,
                        left + cell_w,
                        top + line_h,
                    );
                    let _ = rt_arc.DrawText(
                        &cm,
                        &self.comment_fmt,
                        &crect,
                        &br.comment,
                        windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE,
                        windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
            }

            // ---- 顶部速度栏（HUD）----
            //
            // 2026-11-27 用户「速度显示的字号太小了 看不到」：
            // 原来 15px + 浅色 (0.82,0.88,0.94)，在浅底上又小又淡。
            // 现在 30px + 深蓝灰 (0.16,0.26,0.38)，一眼可读。
            let hud = crate::stats::hud_text();
            if !hud.is_empty() {
                let hw: Vec<u16> = hud.encode_utf16().collect();
                let hh = crate::candidate_window::hud_height();
                let hr = rect_f(pad_x, 1.0, w - pad_x, 1.0 + hh);
                let hf = self
                    .fmt_at(36.0)
                    .unwrap_or_else(|| self.text_fmt.clone());
                // `mk_brush` 是候选循环内的局部闭包，这里在循环外，
                // 直接建一支临时刷子（只在有速度文字时才建，代价可忽略）。
                let hb = unsafe {
                    rt_arc
                        .CreateSolidColorBrush(
                            &D2D1_COLOR_F_RGBA(0.16, 0.26, 0.38, 1.0),
                            None,
                        )
                        .ok()
                };
                let _ = rt_arc.DrawText(
                    &hw,
                    &hf,
                    &hr,
                    hb.as_ref().unwrap_or(&br.label),
                    windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE,
                    windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                );
            }

            if rt_arc.EndDraw(None, None).is_err() {
                // 设备丢失（切显示器/驱动重置）：丢掉 rt，下次重建。
                self.rt = None;
            }
        }
    }
}

// D2D 的结构体在 windows crate 里是带命名的联合/结构，这里用最小构造器封装。
#[allow(non_snake_case)]
fn D2D1_COLOR_F_RGBA(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

#[allow(non_snake_case)]
fn D2D1_ROUNDED_RECT_R(
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    radius: f32,
) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left,
            top,
            right,
            bottom,
        },
        radiusX: radius,
        radiusY: radius,
    }
}

fn rect_f(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

/// 用 D2D 画一帧。返回 `false` 表示 D2D 不可用，调用方应退回 GDI。
/// 把字根字体装进一个**自定义 DWrite 字体集合**，返回 (集合, 家族名)。
///
/// ## 为什么需要它
///
/// 字根字形在 `98WB-2.otf` 里。GDI 用 `AddFontResourceW` 把它加进**进程字体表**，
/// `CreateFontW("98WB-2")` 就能取到；但 DWrite 解析字体只认自己的**系统字体集合**，
/// 看不到进程内注册的字体 —— 于是注释里的字根全部退化成方框（实测。
///
/// ## 为什么不用 IDWriteFontFileLoader
///
/// 那要自己实现 COM 回调（CreateStreamFromKey / CreateEnumeratorFromKey），
/// 代码量翻倍。Windows 10 起 `IDWriteFactory5` 提供了更直接的路线：
/// `CreateFontFileReference` → `IDWriteFontSetBuilder1::AddFontFile`
/// → `CreateFontSet` → `IDWriteFactory3::CreateFontCollectionFromFontSet`。
fn radical_collection(
    factory: &windows::Win32::Graphics::DirectWrite::IDWriteFactory,
) -> Option<(
    windows::Win32::Graphics::DirectWrite::IDWriteFontCollection1,
    String,
)> {
    use windows::Win32::Graphics::DirectWrite::{
        IDWriteFactory3, IDWriteFactory5, IDWriteFontCollection1, IDWriteFontSetBuilder1,
    };
    let path = crate::candidate_window::radical_font_path()?;
    unsafe {
        let f5: IDWriteFactory5 = factory.cast().ok()?;
        let f3: IDWriteFactory3 = factory.cast().ok()?;
        let file = factory
            .CreateFontFileReference(&HSTRING::from(path.as_str()), None)
            .ok()?;
        let builder: IDWriteFontSetBuilder1 = f5.CreateFontSetBuilder().ok()?;
        builder.AddFontFile(&file).ok()?;
        let set = builder.CreateFontSet().ok()?;
        let coll: IDWriteFontCollection1 = f3.CreateFontCollectionFromFontSet(&set).ok()?;

        // 家族名从集合里读，不硬编码（文件名 98WB-2.otf 与家族名未必一致）
        let fam = coll.GetFontFamily(0).ok()?;
        let names = fam.GetFamilyNames().ok()?;
        // windows 0.62：GetStringLength 直接返回长度（不是出参）
        let len = names.GetStringLength(0).ok()?;
        let mut buf = vec![0u16; len as usize + 1];
        names.GetString(0, &mut buf).ok()?;
        let family = String::from_utf16_lossy(&buf[..len as usize]);
        Some((coll, family))
    }
}

pub fn paint(
    hwnd: HWND,
    cands: &[(String, String)],
    selected: usize,
    line_h: f32,
    pad_x: f32,
    pad_y: f32,
    font_px: f32,
    comment_px: f32,
    cols: usize,
) -> bool {
    // 取窗口客户区尺寸。
    let mut rc = windows::Win32::Foundation::RECT::default();
    if unsafe { windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc) }.is_err() {
        return false;
    }
    let (w, h) = ((rc.right - rc.left) as u32, (rc.bottom - rc.top) as u32);

    if D2d::acquire(hwnd, font_px, comment_px).is_none() {
        return false;
    }
    CTX.with(|c| {
        let mut slot = match c.try_borrow_mut() {
            Ok(g) => g,
            Err(_) => return false,
        };
        let Some(ctx) = slot.as_mut() else {
            return false;
        };
        if ctx.ensure_rt(w, h).is_none() {
            return false;
        }
        ctx.paint(cands, selected, line_h, pad_x, pad_y, font_px, cols);
        true
    })
}

/// DLL 卸载 / 换窗口时释放设备（可选，主要是避免持有着色器资源）。
pub fn release() {
    CTX.with(|c| {
        if let Ok(mut slot) = c.try_borrow_mut() {
            *slot = None;
        }
    });
}

#[allow(dead_code)]
fn _unused(_: PCWSTR) {}
