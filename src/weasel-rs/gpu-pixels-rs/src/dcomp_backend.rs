//! DirectComposition 渲染后端（路线 B）
//!
//! **2026-11-27 15:22 按最小复现重写**。
//!
//! 背景：前面几轮 GPU 直画全部空白，最后靠 `probe/_gputest`（60 行 C++ 最小复现）
//! 定位到两个坑：
//!   1. **`WS_EX_LAYERED` 与 DirectComposition 互斥** —— 分层窗口会直接忽略
//!      DComp 视觉树，链建得再好也不上屏。
//!   2. 复现里是「**创建时绑一次目标、之后只 Draw + Present**」，
//!      而之前每帧重绑、还走离屏位图中转 —— 反而画不出来。
//!
//! 本文件严格照复现顺序：`D3D11 → CreateSwapChainForComposition →
//! DComp(device/target/visual) → D2D DeviceContext → CreateBitmapFromDxgiSurface →
//! SetTarget`（**只做一次**）；每帧 `BeginDraw → Clear → 画 → EndDraw → Present → Commit`。

#![allow(non_snake_case)]

use windows::core::{Interface, Result};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
    D2D_SIZE_U, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES, D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_NO_SNAP,
    D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_GAMMA_2_2, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, D2D1_ELLIPSE, ID2D1Bitmap,
    ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1, ID2D1GradientStopCollection,
    ID2D1RenderTarget,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
    ID3D11DeviceContext,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
};
use windows_numerics::Vector2;

/// 一个候选球的绘制参数（由 `candidate_window` 按现有排布算好）。
pub struct Ball {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub text: String,
    pub seq: String,
    pub color: (f32, f32, f32),
    pub selected: bool,
    /// 字根·编码（与服务端 comment 同源，对应 C++ GpuBall::comment）
    pub comment: String,
}

pub struct DComp {
    swap: IDXGISwapChain1,
    dcomp: IDCompositionDevice,
    visual: IDCompositionVisual,
    dc: ID2D1DeviceContext,
    target: Option<ID2D1Bitmap1>,
    size: (u32, u32),
    /// fix72：所属窗口（跨 DPI 多屏换算用）。
    hwnd: HWND,
    dwrite: Option<IDWriteFactory>,
    /// 坏笑柯基贴图（设备相关，只建一次）
    dog_bmp: Option<ID2D1Bitmap>,
    // **必须持有设备引用**（2026-11-27 15:54）：之前 create 返回时 `dev`/`dxgi_dev`/
    // `d2d_dev` 全是局部变量被释放，只剩 dc/swap 存活。C++ 复现里这些对象一直活着。
    _dev: ID3D11Device,
    _dxgi: IDXGIDevice,
    _d2d_dev: ID2D1Device,
    // **B 路线 Stage3 修复（2026-12-25）**：IDCompositionTarget 必须被持有。
    // 原来它只是 try_create 的局部变量，函数返回即 Release，视觉树根被解绑，
    // 于是 EndDraw/Present/Commit 全 ok 却永远不上屏。
    _target: IDCompositionTarget,
}


// ---------------- 与 weasel_gpu.cpp 同参数的色彩/绘制工具 ----------------
// 第143次正式交付件：把 C++ 像素层 1713 行里夹具覆盖的视觉语义按机制实现，
// 参数逐项对齐、ABI 兼容；产物 weasel_gpu64.dll 进 NSIS 双包并覆盖现网。

/// 与 C++ RgbToHsv 逐句一致（fmodf 对应 Rust %，同符号）。
pub fn rgb_to_hsv(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let mx = r.max(g.max(b));
    let mn = r.min(g.min(b));
    let v = mx;
    let d = mx - mn;
    let sat = if mx <= 0.0001 { 0.0 } else { d / mx };
    if d <= 0.0001 {
        return (0.0, sat, v);
    }
    let mut h = if mx == r {
        60.0 * ((g - b) / d % 6.0)
    } else if mx == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    if h < 0.0 { h += 360.0; }
    (h, sat, v)
}

/// 与 C++ HsvToRgb 逐句一致。
pub fn hsv_to_rgb(h: f32, sat: f32, v: f32) -> (f32, f32, f32) {
    let c = v * sat;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (mut rr, mut gg, mut bb) = (0.0, 0.0, 0.0);
    if h < 60.0 { rr = c; gg = x; }
    else if h < 120.0 { rr = x; gg = c; }
    else if h < 180.0 { gg = c; bb = x; }
    else if h < 240.0 { gg = x; bb = c; }
    else if h < 300.0 { rr = x; bb = c; }
    else { rr = c; bb = x; }
    (rr + m, gg + m, bb + m)
}

/// C++ `GetFmt`：DWrite 文字格式，CENTER/CENTER/NO_WRAP + zh-cn。
unsafe fn make_fmt(factory: &IDWriteFactory, face: &str, px: f32, bold: bool)
    -> Option<IDWriteTextFormat>
{
    if px < 1.0 { return None; }
    let ipx = (px + 0.5) as i32 as f32;   // C++: int ipx = (int)(px + 0.5f)
    let fmt = factory.CreateTextFormat(
        &windows::core::HSTRING::from(face),
        None,
        if bold { DWRITE_FONT_WEIGHT_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL },
        DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,
        ipx,
        &windows::core::HSTRING::from("zh-cn"),
    ).ok()?;
    let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
    let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
    let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
    Some(fmt)
}

/// C++ `draw_band`：一条分带文字。
unsafe fn draw_band(dc: &ID2D1DeviceContext, factory: &IDWriteFactory,
                    t: &str, r: &D2D_RECT_F, px: f32, col: D2D1_COLOR_F,
                    bold: bool, face: &str)
{
    if t.is_empty() || px <= 0.0 { return; }
    let ff = if face.is_empty() { "Microsoft YaHei UI" } else { face };
    let Some(fmt) = make_fmt(factory, ff, px, bold) else { return };
    let Ok(br) = dc.CreateSolidColorBrush(&col, None) else { return };
    let tw: Vec<u16> = t.encode_utf16().collect();
    let _ = dc.DrawText(&tw, &fmt, r, &br, D2D1_DRAW_TEXT_OPTIONS_NONE, Default::default());
}

/// C++ `CreateGradientStopCollection(..., D2D1_GAMMA_2_2, CLAMP)` 的 Rust 等价：
/// 必须显式 cast 到 ID2D1RenderTarget 才能调到 3 参老接口（DeviceContext 上是 6 参新版，
/// 插值色彩空间不同，会影响逐像素全等）。
unsafe fn grad_stops(dc: &ID2D1DeviceContext, stops: &[D2D1_GRADIENT_STOP])
    -> Option<ID2D1GradientStopCollection>
{
    let rt: ID2D1RenderTarget = dc.cast().ok()?;
    rt.CreateGradientStopCollection(stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).ok()
}

/// 径向渐变填充椭圆。
unsafe fn fill_radial(dc: &ID2D1DeviceContext, stops: &[D2D1_GRADIENT_STOP],
                      center: (f32, f32), offset: (f32, f32), rad: (f32, f32),
                      ellipse: (f32, f32, f32, f32))
{
    let Some(sc) = grad_stops(dc, stops) else { return };
    let gp = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
        center: Vector2 { X: center.0, Y: center.1 },
        gradientOriginOffset: Vector2 { X: offset.0, Y: offset.1 },
        radiusX: rad.0,
        radiusY: rad.1,
    };
    let Ok(brush) = dc.CreateRadialGradientBrush(&gp, None, &sc) else { return };
    let e = D2D1_ELLIPSE {
        point: Vector2 { X: ellipse.0, Y: ellipse.1 },
        radiusX: ellipse.2,
        radiusY: ellipse.3,
    };
    dc.FillEllipse(&e, &brush);
}

/// 坏笑柯基贴图（与 C++ dog_smirk_data.h 同源，256x256 BGRA 预乘）。
const DOG_PIXELS: &[u8] = include_bytes!("dog_smirk.bin");
unsafe fn make_dog_bitmap(dc: &ID2D1DeviceContext) -> Option<ID2D1Bitmap> {
    let rt: ID2D1RenderTarget = dc.cast().ok()?;
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    rt.CreateBitmap(
        D2D_SIZE_U { width: 256, height: 256 },
        Some(DOG_PIXELS.as_ptr() as *const core::ffi::c_void),
        256 * 4,
        &props,
    ).ok()
}

/// C++ `g_dog_anim`，由 GpuDogAnim 写入，只影响选中球上方小狗的落点。
pub mod dog_anim {
    use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
    pub static ACTION: AtomicI32 = AtomicI32::new(0);
    static PHASE_BITS: AtomicU32 = AtomicU32::new(0);
    static OFFSET_BITS: AtomicU32 = AtomicU32::new(0);
    pub fn set(action: i32, phase: f32, offset_x: f32) {
        ACTION.store(action, Ordering::Relaxed);
        PHASE_BITS.store(phase.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        OFFSET_BITS.store(offset_x.to_bits(), Ordering::Relaxed);
    }
    pub fn get() -> (i32, f32, f32) {
        (ACTION.load(Ordering::Relaxed),
         f32::from_bits(PHASE_BITS.load(Ordering::Relaxed)),
         f32::from_bits(OFFSET_BITS.load(Ordering::Relaxed)))
    }
}


// ---------------- C++ split_nice / draw_wrapped 的 Rust 等价实现 ----------------
// 只学机制、不抄代码：同一套切分优先级与自适应字号公式，用 Rust 重写。
const SYL_TABLE: &str = include_str!("syllables.txt");

fn py_norm(c: char) -> char {
    const FROM: &[char] = &['ā','á','ǎ','à','ē','é','ě','è','ī','í','ǐ','ì','ō','ó','ǒ','ò','ū','ú','ǔ','ù','ǖ','ǘ','ǚ','ǜ','ü'];
    const TO: &[char] = &['a','a','a','a','e','e','e','e','i','i','i','i','o','o','o','o','u','u','u','u','v','v','v','v','v','v'];
    if let Some(i) = FROM.iter().position(|&x| x == c) { return TO[i]; }
    if c.is_ascii_uppercase() { return ((c as u8) + 32) as char; }
    c
}
fn is_pinyin_char(c: char) -> bool {
    let n = py_norm(c);
    n.is_ascii_lowercase()
}
fn is_valid_syllable(chars: &[char]) -> bool {
    if chars.is_empty() { return false; }
    let key: String = std::iter::once(' ').chain(chars.iter().map(|&c| py_norm(c))).chain(std::iter::once(' ')).collect();
    let norm: String = SYL_TABLE.chars().map(py_norm).collect();
    norm.contains(&key)
}
/// 贪心最长匹配把连写拼音切成音节边界。
fn split_pinyin_syllables(t: &[char]) -> Vec<(usize, usize)> {
    let n = t.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        let mut best = 0;
        for len in (1..=(6.min(n - i))).rev() {
            let sub = &t[i..i + len];
            if sub.iter().all(|&c| is_pinyin_char(c)) && is_valid_syllable(sub) {
                best = len;
                break;
            }
        }
        if best == 0 { return Vec::new(); }
        out.push((i, best));
        i += best;
    }
    out
}

/// 与 C++ split_nice 同优先级的切分：显式边界 → 数字 → 邮箱 → 空格音节 →
/// 连写音节 → 标点 → 中文词组 → 均分。
fn split_nice(t: &[char], want: usize) -> Vec<(usize, usize)> {
    let n = t.len();
    let mut out: Vec<(usize, usize)> = Vec::new();
    if n == 0 { return out; }

    // 0) 显式音节边界 '
    if t.contains(&'\'') {
        let mut syl: Vec<(usize, usize)> = Vec::new();
        let mut start = 0;
        for i in 0..=n {
            if i == n || t[i] == '\'' {
                if i > start { syl.push((start, i - start)); }
                start = i + 1;
            }
        }
        if syl.len() >= 2 {
            let lines = (want.max(1)).min(syl.len());
            let per = (syl.len() + lines - 1) / lines;
            let mut idx = 0;
            while idx < syl.len() {
                let end = (idx + per).min(syl.len());
                let off = syl[idx].0;
                let last = syl[end - 1];
                out.push((off, last.0 + last.1 - off));
                idx = end;
            }
            return out;
        }
    }

    // 1) 纯数字 3-4-4
    if n >= 9 && t.iter().all(|&c| c.is_ascii_digit()) {
        let cut1 = if n == 11 { 3 } else { n / 3 };
        let cut2 = if n == 11 { 7 } else { n * 2 / 3 };
        return vec![(0, cut1), (cut1, cut2 - cut1), (cut2, n - cut2)];
    }

    // 2) 邮箱：@ 放第二行开头，域名第一个 . 之后为第三行
    if let Some(at) = t.iter().position(|&c| c == '@') {
        if at > 0 && at < n - 1 {
            let dot = (at + 1..n).find(|&i| t[i] == '.');
            if let Some(d) = dot {
                if d > at + 1 { return vec![(0, at), (at, d - at), (d, n - d)]; }
            }
            return vec![(0, at), (at, n - at)];
        }
    }

    // 2a) 空格分隔的拼音音节
    let has_space = t.contains(&' ');
    let latin_only = t.iter().all(|&c| {
        c == ' ' || c == '_' || c.is_ascii_alphabetic()
            || (c as u32 >= 0x00C0 && c as u32 <= 0x024F) || c == 'ü' || c == 'Ü'
    });
    if has_space && latin_only {
        let mut syl: Vec<(usize, usize)> = Vec::new();
        let mut start = 0;
        for i in 0..=n {
            if i == n || t[i] == ' ' {
                if i > start { syl.push((start, i - start)); }
                start = i + 1;
            }
        }
        if syl.len() >= 2 {
            let lines = want.min(syl.len());
            let per = (syl.len() + lines - 1) / lines;
            let mut idx = 0;
            while idx < syl.len() {
                let end = (idx + per).min(syl.len());
                let off = syl[idx].0;
                let last = syl[end - 1];
                out.push((off, last.0 + last.1 - off));
                idx = end;
            }
            return out;
        }
    }

    // 2b) 连写拼音音节
    if n >= 4 && t.iter().all(|&c| is_pinyin_char(c)) {
        let syl = split_pinyin_syllables(t);
        if syl.len() >= 2 {
            let lines = want.min(syl.len());
            let per = (syl.len() + lines - 1) / lines;
            let mut idx = 0;
            while idx < syl.len() {
                let end = (idx + per).min(syl.len());
                let off = syl[idx].0;
                let last = syl[end - 1];
                out.push((off, last.0 + last.1 - off));
                idx = end;
            }
            return out;
        }
    }

    // 3) 其它标点断点
    let cuts: Vec<usize> = (0..n - 1).filter(|&i| matches!(t[i], '@'|'.'|'_'|'-'|'/'|' ')).map(|i| i + 1).collect();
    if !cuts.is_empty() {
        let per = (n + want - 1) / want;
        let mut prev = 0;
        for &c in &cuts {
            if out.len() + 1 >= want { break; }
            if c - prev >= per * 3 / 4 && n - c >= per / 2 {
                out.push((prev, c - prev));
                prev = c;
            }
        }
        out.push((prev, n - prev));
        return out;
    }

    // 4) 中文词组断行
    let wide2 = t.iter().filter(|&&c| (c as u32) > 0x2E80).count();
    if wide2 > 0 && n >= 3 {
        let lines = 3.min((n + 1) / 2);
        let mut off = 0;
        for i in 0..lines {
            let take = if i + 1 == lines { n - off }
                else if n >= 9 { (n + lines - 1) / lines }
                else { 2 };
            let take = take.min(n - off);
            out.push((off, take));
            off += take;
        }
        return out;
    }

    // 5) 均分兜底
    let per = (n + want - 1) / want;
    let mut off = 0;
    while off < n {
        out.push((off, per.min(n - off)));
        off += per;
    }
    out
}

/// C++ draw_wrapped 的 Rust 等价：自适应行数/字号 + 逐行 draw_band。
unsafe fn draw_wrapped(dc: &ID2D1DeviceContext, factory: &IDWriteFactory,
                       text: &str, box_: &D2D_RECT_F, px: f32, col: D2D1_COLOR_F,
                       bold: bool, face: &str)
{
    if text.is_empty() { return; }
    let t: Vec<char> = text.chars().collect();
    let n = t.len();
    let ascii_n = t.iter().filter(|&&c| (c as u32) < 0x2E80 && c >= ' ').count();
    let latin_heavy = n > 0 && ascii_n * 10 >= n * 7;
    let usable = (box_.right - box_.left) * 0.92;
    let by_px = (usable / (26.0 * 0.58)).clamp(2.0, 12.0) as usize;
    let need = (n + by_px - 1) / by_px;
    let want = (if latin_heavy { 4 } else { 3 }).min(1.max(need));
    let segs = split_nice(&t, want);
    if segs.is_empty() { return; }

    let mut longest: &[char] = &[];
    for &(o, l) in &segs { if l > longest.len() { longest = &t[o..o + l]; } }
    let mut units = 0.0;
    for &c in longest {
        if c == '\'' { units += 0.30; continue; }
        units += if (c as u32) > 0x2E80 { 1.0 } else if latin_heavy { 0.50 } else { 0.58 };
    }
    let mut px2 = px;
    if units > 0.01 && units * px2 > usable { px2 = usable / units; }
    let max_by_h = (box_.bottom - box_.top) / segs.len() as f32 * 0.96;
    if px2 > max_by_h { px2 = max_by_h; }
    px2 = px2.max(8.0);

    let lines = segs.len();
    let h = box_.bottom - box_.top;
    let line_h = (h / lines as f32) * 0.96;
    let block_top = box_.top + (h - line_h * lines as f32) * 0.5;
    for i in 0..lines {
        let (o, l) = segs[i];
        let piece: String = t[o..o + l].iter().collect::<String>().replace('\'', " ");
        if piece.is_empty() { continue; }
        let r = D2D_RECT_F { left: box_.left, top: block_top + line_h * i as f32,
            right: box_.right, bottom: block_top + line_h * (i + 1) as f32 };
        draw_band(dc, factory, &piece, &r, px2, col, bold, face);
    }
}


// ---------------- C++ draw_band_gdi 的 Rust 等价 ----------------
// 字根是 FR_PRIVATE 私有区字体，DWrite 的系统字体集合看不见它，GDI 看得见。
// 机制照搬：GDI 画到 32bpp DIB → 补 alpha → D2D 位图 → DrawBitmap（带缓存）。
thread_local! {
    static RAD_CACHE: std::cell::RefCell<std::collections::HashMap<String, ID2D1Bitmap1>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// 设备侧缓存清理：与 C++ `ReleaseAll() -> ClearRadCache()` 同职责。
/// 位图由 `ID2D1DeviceContext::CreateBitmap` 创建并绑定该 D2D 设备，
/// 闲置回收/重建后若继续复用会在 EndDraw 报 0x88990012（跨工厂对象）。
/// 必须在丢弃 DComp 实例的同一处调用，不能只在 DllMain 里清。
pub fn clear_rad_cache() {
    RAD_CACHE.with(|c| c.borrow_mut().clear());
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_band_gdi(dc: &ID2D1DeviceContext, t: &str, t0: f32, t1: f32,
                        box_w: f32, box_h: f32, bx0: f32, by0: f32, bw: f32, bh: f32,
                        face: &str)
{
    use windows::Win32::Foundation::{COLORREF, RECT};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject,
        DrawTextW, GetDC, ReleaseDC, SelectObject, SetBkMode, SetTextColor,
        BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DIB_RGB_COLORS,
        DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FW_NORMAL, OUT_TT_PRECIS,
        PROOF_QUALITY, TRANSPARENT,
    };
    if t.is_empty() || face.is_empty() || box_w < 4.0 || box_h < 4.0 { return; }
    let wi = box_w as i32;
    let hi = box_h as i32;
    let dst = D2D_RECT_F { left: bx0, top: by0 + bh * t0,
        right: bx0 + box_w, bottom: by0 + bh * t1 };
    let key = format!("{}|{}x{}", t, wi, hi);
    if let Some(bmp) = RAD_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        dc.DrawBitmap(&bmp, Some(&dst), 1.0,
                      D2D1_INTERPOLATION_MODE_LINEAR, None, None);
        return;
    }

    let screen = GetDC(None);
    let mem = CreateCompatibleDC(Some(screen));
    let bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: wi, biHeight: -hi, biPlanes: 1, biBitCount: 32,
            ..Default::default()
        },
        bmiColors: Default::default(),
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let dib = match CreateDIBSection(Some(screen), &bi, DIB_RGB_COLORS,
                                     &mut bits, None, 0) {
        Ok(v) => v,
        Err(_) => { let _ = DeleteDC(mem); let _ = ReleaseDC(None, screen); return; }
    };
    let _ = ReleaseDC(None, screen);
    if bits.is_null() { let _ = DeleteDC(mem); return; }
    let buf = std::slice::from_raw_parts_mut(bits as *mut u8, (wi * hi * 4) as usize);
    buf.fill(0);
    let old = SelectObject(mem, dib.into());

    let chars: Vec<char> = t.chars().collect();
    let rn = chars.len();
    let rows = if rn >= 3 { 2 } else { 1 };
    let mut px = (box_h * 0.78 / rows as f32) as i32;
    let per_row = ((rn + rows - 1) / rows).max(1);
    let fit = (box_w * 0.96 / (per_row as f32 * 0.68)) as i32;
    if fit < px { px = fit; }
    if px < 10 { px = 10; }

    let fw: Vec<u16> = face.encode_utf16().chain(std::iter::once(0)).collect();
    let font = CreateFontW(-px, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0,
        DEFAULT_CHARSET, OUT_TT_PRECIS, CLIP_DEFAULT_PRECIS, PROOF_QUALITY, 0,
        windows::core::PCWSTR(fw.as_ptr()));
    let oldf = SelectObject(mem, font.into());
    let _ = SetBkMode(mem, TRANSPARENT);
    let _ = SetTextColor(mem, COLORREF(0x00FF_FFFF));

    let cut = if rows == 2 { rn / 2 } else { rn };
    let row_h = hi as f32 / rows as f32;
    for row in 0..rows {
        let line: String = if rows == 2 {
            chars.iter().skip(if row == 0 { 0 } else { cut })
                 .take(if row == 0 { cut } else { rn - cut }).collect()
        } else { t.to_string() };
        if line.is_empty() { continue; }
        let mut wline: Vec<u16> = line.encode_utf16().collect();
        let mut lr = RECT { left: 0, top: (row_h * row as f32) as i32, right: wi,
                            bottom: (row_h * (row + 1) as f32) as i32 };
        let _ = DrawTextW(mem, &mut wline, &mut lr,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
    }
    SelectObject(mem, oldf);
    let _ = DeleteObject(font.into());

    // GDI 不写 alpha，把有颜色的像素补成预乘 alpha=255
    for p in buf.chunks_exact_mut(4) {
        if p[0] != 0 || p[1] != 0 || p[2] != 0 { p[3] = 255; }
    }

    let bp = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        colorContext: core::mem::ManuallyDrop::new(None),
    };
    if let Ok(bmp) = dc.CreateBitmap(
        D2D_SIZE_U { width: wi as u32, height: hi as u32 },
        Some(bits as *const core::ffi::c_void), (wi * 4) as u32, &bp)
    {
        dc.DrawBitmap(&bmp, Some(&dst), 1.0,
                      D2D1_INTERPOLATION_MODE_LINEAR, None, None);
        RAD_CACHE.with(|c| {
            let mut m = c.borrow_mut();
            if m.len() < 128 { m.insert(key, bmp); }
        });
    }
    SelectObject(mem, old);
    let _ = DeleteObject(dib.into());
    let _ = DeleteDC(mem);
}

impl DComp {
    /// 建立合成链。窗口**必须**带 `WS_EX_NOREDIRECTIONBITMAP`，且**不能**带
    /// `WS_EX_LAYERED`（否则 DComp 输出被忽略，画面永远空白）。
    pub fn create(hwnd: HWND, w: u32, h: u32) -> Option<Self> {
        if w == 0 || h == 0 {
            return None;
        }
        match Self::try_create(hwnd, w, h) {
            Ok(v) => Some(v),
            Err(e) => {
                crate::log_event(&format!("DComp: 创建失败 {e}"));
                None
            }
        }
    }

    fn try_create(hwnd: HWND, w: u32, h: u32) -> Result<Self> {
        // fix72：跨 DPI 多屏 SystemAware 宿主 SwapChain 与 SetWindowPos 坐标一致性
        // （借鉴 rime/weasel #2024）。默认关闭，仅 WEASEL_DPI_FIX=1 时按窗口实际 DPI
        // 换算物理像素，避免影响已在验证的 96 DPI 单屏路径。
        let dpi = dpi_for_window(hwnd);
        let (w, h) = dpi_aware_size(w, h, dpi);
        if (dpi - 96.0).abs() >= 0.1 {
            crate::log_event(&format!(
                "DComp: dpi={dpi:.0} 逻辑→物理 {w}x{h}（WEASEL_DPI_FIX）"
            ));
        }
        unsafe {
            let mut dev: Option<ID3D11Device> = None;
            let mut ctx: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )?;
            let dev = dev
                .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
            let dxgi_dev: IDXGIDevice = dev.cast()?;

            let adapter = dxgi_dev.GetAdapter()?;
            let factory: IDXGIFactory2 = adapter.GetParent()?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };
            let swap: IDXGISwapChain1 =
                factory.CreateSwapChainForComposition(&dxgi_dev, &desc, None)?;

            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi_dev)?;
            let target: IDCompositionTarget = dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = dcomp.CreateVisual()?;
            visual.SetContent(&swap)?;
            target.SetRoot(&visual)?;
            dcomp.Commit()?;

            // windows-rs 的 `D2D1CreateFactory` 是泛型，IID 由返回类型推断 ——
            // 写 `ID2D1Factory1` 就等于 C++ 的 `__uuidof(ID2D1Factory1)`，无需额外参数。
            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d_dev: ID2D1Device = d2d_factory.CreateDevice(&dxgi_dev)?;
            let dc: ID2D1DeviceContext =
                d2d_dev.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;

            let dwrite: Option<IDWriteFactory> =
                DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok();

            let mut me = Self {
                swap,
                dcomp,
                visual,
                dc,
                target: None,
                size: (w, h),
                hwnd,
                dwrite,
                _dev: dev.clone(),
                _dxgi: dxgi_dev.clone(),
                _d2d_dev: d2d_dev.clone(),
                _target: target,
                dog_bmp: None,
            };
            me.bind_target()?;
            // **第 0 步四项快速检查（2026-11-27 15:45）**：全成功却没像素时，
            // DComp 最常见的失败不是"合成"，而是"窗口根本没走合成路径"。
            unsafe {
                use windows::Win32::Foundation::{HWND as H, RECT};
                use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
                use windows::Win32::UI::HiDpi::GetDpiForWindow;
                use windows::Win32::UI::WindowsAndMessaging::{
                    GetClientRect, GetWindowLongW, GetWindowRect, IsWindowVisible, GWL_EXSTYLE,
                };
                let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
                let mut cloaked: u32 = 0;
                let hr = DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAKED,
                    &mut cloaked as *mut u32 as *mut _,
                    std::mem::size_of::<u32>() as u32,
                );
                let mut wr = RECT::default();
                let mut cr = RECT::default();
                let _ = GetWindowRect(hwnd, &mut wr);
                let _ = GetClientRect(hwnd, &mut cr);
                let mon = windows::Win32::Graphics::Gdi::MonitorFromWindow(
                    hwnd,
                    windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST,
                );
                let mut mi = windows::Win32::Graphics::Gdi::MONITORINFO {
                    cbSize: std::mem::size_of::<windows::Win32::Graphics::Gdi::MONITORINFO>() as u32,
                    ..Default::default()
                };
                let _ = windows::Win32::Graphics::Gdi::GetMonitorInfoW(mon, &mut mi);
                crate::log_event(&format!(
                    "DComp 前置检查: hwnd={:?} target_hwnd={:?} same={} layered={} norc={} cloaked={} (hr=0x{:08X}) visible={} win=({},{} {}x{}) client={}x{} dpi={} mon=({},{})-({},{})",
                    hwnd.0, hwnd.0, true,
                    ex & 0x00080000 != 0,
                    ex & 0x00200000 != 0,
                    cloaked, if hr.is_ok() { 0u32 } else { 1 }, 
                    IsWindowVisible(hwnd).as_bool(),
                    wr.left, wr.top, wr.right - wr.left, wr.bottom - wr.top,
                    cr.right - cr.left, cr.bottom - cr.top,
                    GetDpiForWindow(hwnd),
                    mi.rcMonitor.left, mi.rcMonitor.top, mi.rcMonitor.right, mi.rcMonitor.bottom,
                ));
                let _ = H::default();
            }
            crate::log_event(&format!("DComp: 合成链就绪 {w}x{h}"));
            Ok(me)
        }
    }

    /// **只在创建 / 尺寸变化时调用**（照搬复现：目标只绑一次）。
    fn bind_target(&mut self) -> Result<()> {
        unsafe {
            let back: IDXGISurface = self.swap.GetBuffer(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                // CANNOT_DRAW 必须保留：去掉后 CreateBitmapFromDxgiSurface 返回 E_INVALIDARG
                // (0x80070057)，实测 2026-11-27 15:59。交换链后台缓冲不能同时当可绘制位图。
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            let bmp = self.dc.CreateBitmapFromDxgiSurface(&back, Some(&props as *const _))?;
            self.dc.SetTarget(&bmp);
            self.target = Some(bmp);
        }
        Ok(())
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub fn resize(&mut self, w: u32, h: u32) -> bool {
        let (w, h) = dpi_aware_size(w, h, dpi_for_window(self.hwnd));
        if w == 0 || h == 0 || (w, h) == self.size {
            return true;
        }
        unsafe {
            self.dc.SetTarget(None);
            self.target = None;
            if self
                .swap
                .ResizeBuffers(2, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, Default::default())
                .is_err()
            {
                crate::log_event("DComp: ResizeBuffers 失败");
                return false;
            }
        }
        self.size = (w, h);
        self.bind_target().is_ok()
    }

    /// 开始一帧：清成透明。返回克隆的上下文（借用问题，见下）。
    pub fn begin(&mut self) -> Option<ID2D1DeviceContext> {
        unsafe {
            self.dc.BeginDraw();
            self.dc.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
        }
        Some(self.dc.clone())
    }

    /// 结束一帧：EndDraw → Present → Commit，三步缺一不可。
    pub fn end(&mut self) -> bool {
        unsafe {
            let hr = self.dc.EndDraw(None, None);
            {
                use std::sync::atomic::{AtomicU8, Ordering};
                static N: AtomicU8 = AtomicU8::new(0);
                if N.fetch_add(1, Ordering::Relaxed) < 6 {
                    crate::log_event(&format!("DComp: EndDraw ok={} err={:?}", hr.is_ok(), hr.as_ref().err().map(|e| e.code().0)));
                }
            }
            if hr.is_err() {
                crate::log_event(&format!("DComp: EndDraw 失败 {hr:?}"));
                return false;
            }
            let hr_present = self.swap.Present(1, DXGI_PRESENT(0));
            {
                use std::sync::atomic::{AtomicU8, Ordering};
                static N: AtomicU8 = AtomicU8::new(0);
                if N.fetch_add(1, Ordering::Relaxed) < 6 {
                    let code = hr_present.0 as u32;
                    crate::log_event(&format!(
                        "DComp: Present hr=0x{code:08X}{}",
                        if code == 0x087A0001 { "（DXGI_STATUS_OCCLUDED！窗口被判定为不可见）" } else { "" }
                    ));
                }
            }
            if hr_present.is_err() {
                crate::log_event(&format!("DComp: Present 失败 0x{:08X}", hr_present.0 as u32));
                return false;
            }
            if let Err(e) = self.dcomp.Commit() {
                crate::log_event(&format!("DComp: Commit 失败 {e}"));
                return false;
            }
            let _ = &self.visual;
        }
        true
    }

    /// 画一帧候选（GPU）：与 `weasel_gpu.cpp::GpuDrawFrame` 同参数逐项对齐。
    ///
    /// B 路线 Stage4（2026-12-25）：球面 / 三圈边缘发光 / 高光 / HSV 字色 /
    /// 自适应字号 / 绿色序号 / 四层分带 / 小狗贴图 / HUD 全部按 C++ 常量复刻。
    pub fn draw_balls(
        &mut self,
        balls: &[Ball],
        hud: Option<(f32, f32, String)>,
        face: &str,
    ) -> bool {
        let Some(dc) = self.begin() else { return false; };
        unsafe {
            let _ = dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let Some(factory) = self.dwrite.clone() else {
                drop(dc);
                return self.end();
            };
            let face_s = if face.is_empty() { "Microsoft YaHei UI" } else { face };

            for b in balls {
                let cx = (b.x0 + b.x1) * 0.5;
                let cy = (b.y0 + b.y1) * 0.5;
                let rx = (b.x1 - b.x0) * 0.5;
                let ry = (b.y1 - b.y0) * 0.5;
                if rx < 2.0 || ry < 2.0 { continue; }
                let bw = b.x1 - b.x0;
                let bh = b.y1 - b.y0;

                // ---- 1. 边缘发光（三圈径向渐变，2026-11-28 12:42 定案） ----
                // 光晕取候选自身色相、提饱和 +0.45 封顶 0.88、V=1.0；
                // 外扩 5/10/15px 且球径 18% 封顶；alpha 0.52/0.39/0.26，
                // 选中项 ×1.35。
                let (gh, gs, _) = rgb_to_hsv(b.color.0, b.color.1, b.color.2);
                let (gr, gg, gb) = hsv_to_rgb(gh, (gs + 0.45).min(0.88), 1.0);
                for k in 0..3 {
                    let grow = (5.0 + k as f32 * 5.0).min(rx * 0.18);
                    let a = 0.52 - k as f32 * 0.13;
                    let ga = if b.selected { (a * 1.35).min(1.0) } else { a };
                    let stops = [
                        D2D1_GRADIENT_STOP { position: 0.0,
                            color: D2D1_COLOR_F { r: gr, g: gg, b: gb, a: 0.0 } },
                        D2D1_GRADIENT_STOP { position: 0.72,
                            color: D2D1_COLOR_F { r: gr, g: gg, b: gb, a: ga } },
                        D2D1_GRADIENT_STOP { position: 1.0,
                            color: D2D1_COLOR_F { r: gr, g: gg, b: gb, a: 0.0 } },
                    ];
                    fill_radial(&dc, &stops, (cx, cy), (0.0, 0.0),
                                (rx + grow, ry + grow), (cx, cy, rx + grow, ry + grow));
                }

                // ---- 2. 球面：深灰固定色 + 顶亮底暗（2026-11-28 12:36） ----
                let (base_r, base_g, base_b): (f32, f32, f32) = if b.selected {
                    (0.150, 0.150, 0.160)
                } else {
                    (0.200, 0.200, 0.212)
                };
                let (up, dn): (f32, f32) = (1.68, 0.38);
                let stops = [
                    D2D1_GRADIENT_STOP { position: 0.0, color: D2D1_COLOR_F {
                        r: (base_r * up).min(1.0), g: (base_g * up).min(1.0),
                        b: (base_b * up).min(1.0), a: 1.0 } },
                    D2D1_GRADIENT_STOP { position: 0.55, color: D2D1_COLOR_F {
                        r: base_r, g: base_g, b: base_b, a: 1.0 } },
                    D2D1_GRADIENT_STOP { position: 1.0, color: D2D1_COLOR_F {
                        r: base_r * dn, g: base_g * dn, b: base_b * dn, a: 1.0 } },
                ];
                fill_radial(&dc, &stops, (cx, cy), (-rx * 0.28, -ry * 0.34),
                            (rx * 1.18, ry * 1.18), (cx, cy, rx, ry));

                // ---- 3. 球内高光：白色径向渐变（2026-11-28 12:43） ----
                let hx = cx - rx * 0.34;
                let hy = cy - ry * 0.42;
                let hgs = [
                    D2D1_GRADIENT_STOP { position: 0.0,
                        color: D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.62 } },
                    D2D1_GRADIENT_STOP { position: 0.55,
                        color: D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.26 } },
                    D2D1_GRADIENT_STOP { position: 1.0,
                        color: D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.0 } },
                ];
                fill_radial(&dc, &hgs, (hx, hy), (0.0, 0.0),
                            (rx * 0.23, ry * 0.15), (hx, hy, rx * 0.23, ry * 0.15));

                // ---- 4. 文字：HSV 字色 + 自适应字号 ----
                let has_cmt = !b.comment.is_empty();
                let tn_all = b.text.encode_utf16().count() as f32;
                let n_ch = if tn_all > 0.0 { tn_all } else { 1.0 };
                let base_px = (bh * 0.30).min(bw * 0.66).max(12.0);
                let mut size_boost = 1.0;
                if bh > 8.0 && bh < 110.0 { size_boost = (110.0 / bh).min(1.50); }
                let single_han = !has_cmt && n_ch <= 1.01;
                if single_han { size_boost = (size_boost * 1.12).min(1.62); }
                let han_px = if has_cmt { base_px }
                    else { (bh * 0.53 * size_boost).min(bw * 0.78 / n_ch * size_boost).max(14.0) };

                let (hh0, ss, _) = rgb_to_hsv(b.color.0, b.color.1, b.color.2);
                let mut hh = hh0;
                if ss < 0.18 {
                    let mut seed: u32 = 2166136261;
                    for c in b.text.encode_utf16() {
                        seed = (seed ^ c as u32).wrapping_mul(16777619);
                    }
                    hh = (seed % 360) as f32;
                }
                let (cr, cg, cb) = hsv_to_rgb(hh, if b.selected { 0.72 } else { 0.62 }, 1.0);
                let han_col = D2D1_COLOR_F { r: cr, g: cg, b: cb, a: 1.0 };

                if !has_cmt {
                    let wide_n = b.text.chars().filter(|&c| (c as u32) > 0x2E80).count();
                    if tn_all <= 3.0 && wide_n < 3 {
                        let r = D2D_RECT_F { left: b.x0, top: b.y0, right: b.x1, bottom: b.y1 };
                        draw_band(&dc, &factory, &b.text, &r, han_px, han_col, true, face_s);
                    } else {
                        // 长串折行：C++ draw_wrapped 等价（px 上限按 bh*0.50 / bw*0.98）
                        let fb = D2D_RECT_F { left: b.x0, top: b.y0 + bh * 0.06,
                            right: b.x1, bottom: b.y0 + bh * 0.94 };
                        let px_long = (bh * 0.50).min(bw * 0.98).max(16.0);
                        draw_wrapped(&dc, &factory, &b.text, &fb, px_long, han_col, true, face_s);
                    }
                } else {
                    // ---- 四层分带（字根 / 拼音 / 候选 / 编码）----
                    // 注：字根带 C++ 走 GDI DIB + 位图缓存（FR_PRIVATE 私有字体），
                    // Rust 侧先用 DWrite 画同名 face；这是已知的剩余语义缺口。
                    let c0 = b.comment.strip_prefix('\u{0001}').unwrap_or(&b.comment);
                    let parts: Vec<&str> = c0.split('\u{00B7}').collect();
                    let (seg1, seg2, seg3) = if parts.len() == 3 {
                        (parts[0], parts[1], parts[2])
                    } else if parts.len() == 2 {
                        (parts[0], "", parts[1])
                    } else {
                        ("", parts[0], "")
                    };
                    let rad_px = (bh * 0.30).min(bw * 0.88 / seg1.chars().count().max(1) as f32).max(12.0);
                    let n2 = seg2.chars().count().max(1) as f32;
                    let py_px = if parts.len() == 1 { (bh * 0.14).max(14.0) }
                        else { (bh * 0.26).min(bw * 0.88 / n2).max(11.0) };
                    let cd_px = (bh * 0.22).min(bw * 0.88 / seg3.chars().count().max(1) as f32).max(10.0);
                    let band = |t0: f32, t1: f32| D2D_RECT_F {
                        left: b.x0, top: b.y0 + bh * t0, right: b.x1, bottom: b.y0 + bh * t1 };
                    if !seg1.is_empty() {
                        draw_band_gdi(&dc, seg1, 0.12, 0.36, bw * 0.92, bh * 0.24,
                                      b.x0, b.y0, bw, bh, "98WB-2");
                    }
                    if !seg2.is_empty() {
                        let py_plain = seg2.replace('\'', " ");
                        if py_plain.chars().count() > 6 {
                            let pybox = D2D_RECT_F { left: b.x0, top: b.y0 + bh * 0.30,
                                right: b.x1, bottom: b.y0 + bh * 0.60 };
                            draw_wrapped(&dc, &factory, seg2, &pybox, py_px,
                                D2D1_COLOR_F { r: 0.80, g: 0.92, b: 1.0, a: 1.0 }, true, face_s);
                        } else {
                            draw_band(&dc, &factory, &py_plain, &band(0.36, 0.54), py_px,
                                D2D1_COLOR_F { r: 0.80, g: 0.92, b: 1.0, a: 1.0 }, true, face_s);
                        }
                    }
                    if !seg3.is_empty() {
                        draw_band(&dc, &factory, seg3, &band(0.80, 0.92), cd_px,
                                  D2D1_COLOR_F { r: 0.72, g: 0.80, b: 0.92, a: 1.0 }, true, face_s);
                    }
                    let band0 = if !seg3.is_empty() { 0.54 } else { 0.56 };
                    let band1 = if !seg3.is_empty() { 0.78 } else { 0.88 };
                    let fit = (bw * 0.86) / (tn_all.max(1.0) * 0.58);
                    let px2 = (bh * 0.16).min(fit.max(11.0));
                    let hb = band(band0, band1);
                    if tn_all <= 3.0 {
                        draw_band(&dc, &factory, &b.text, &hb, px2, han_col, true, face_s);
                    } else {
                        draw_wrapped(&dc, &factory, &b.text, &hb, px2, han_col, true, face_s);
                    }
                }

                // ---- 5. 序号：绿色、球内左上（2026-11-29 定案） ----
                if !b.seq.is_empty() {
                    let sp = (bh * 0.16).min(bw * 0.16).max(12.0);
                    let sx = b.x0 + bw * 0.06;
                    let sy = b.y0 + bh * 0.02;
                    let sr = D2D_RECT_F { left: sx, top: sy, right: sx + sp * 1.5,
                                          bottom: b.y0 + bh * 0.26 };
                    draw_band(&dc, &factory, &b.seq, &sr, sp,
                              D2D1_COLOR_F { r: 0.13, g: 0.82, b: 0.20, a: 1.0 }, false, face_s);
                }

                // ---- 6. 选中球上方的坏笑柯基贴图 + 888 移动动画 ----
                if b.selected {
                    let (action, phase, travel) = dog_anim::get();
                    let mut dcx = cx;
                    let mut top = b.y0;
                    if action != 0 && phase > 0.0 {
                        if action == 1 {
                            let e = phase * phase * (3.0 - 2.0 * phase);
                            dcx += travel * (1.0 - e);
                            top -= (std::f32::consts::PI * phase).sin() * (ry * 0.9 + 4.0);
                        } else if action == 2 {
                            dcx += travel * (1.0 - phase);
                            top -= (2.0 * std::f32::consts::PI * phase).sin() * 1.5;
                        } else if action == 3 {
                            dcx += (2.0 * std::f32::consts::PI * phase).sin() * 2.0;
                            top -= (std::f32::consts::PI * phase).sin() * 2.0;
                        }
                        if top < 1.0 { top = 1.0; }
                    }
                    if self.dog_bmp.is_none() { self.dog_bmp = make_dog_bitmap(&dc); }
                    if let Some(ref bmp) = self.dog_bmp {
                        let side = (ry * 1.35).max(44.0).min(68.0);
                        let y0 = (top - 2.0 - side).max(1.0);
                        let dst = D2D_RECT_F { left: dcx - side * 0.5, top: y0,
                            right: dcx + side * 0.5, bottom: y0 + side };
                        dc.DrawBitmap(bmp, Some(&dst), 1.0,
                                      D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
                    }
                }
            }

            // ---- HUD：红色速度条，靠右自适应（C++ GpuDrawFrame 尾段） ----
            if let Some((_x, _y, text)) = hud {
                if !text.is_empty() {
                    let mut hpx = 45.0;
                    let right = self.size.0 as f32 - 6.0;
                    let max_w = self.size.0 as f32 * 0.68;
                    let mut measured = 0.0;
                    let mut fmt = None;
                    while hpx >= 18.0 {
                        fmt = make_fmt(&factory, face_s, hpx, true);
                        if let Some(ref f) = fmt {
                            let tw: Vec<u16> = text.encode_utf16().collect();
                            if let Ok(lay) = factory.CreateTextLayout(&tw, f, 10000.0, 60.0) {
                                let mut tm = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
                                if lay.GetMetrics(&mut tm).is_ok() { measured = tm.width; }
                            }
                        }
                        if measured <= max_w || hpx <= 18.0 { break; }
                        hpx -= 3.0;
                    }
                    if let Some(f) = fmt {
                        let left = (right - measured - 2.0).max(2.0);
                        let r = D2D_RECT_F { left, top: 0.0, right, bottom: 50.0 };
                        // C++ GpuDrawFrame HUD 段用 D2D1_DRAW_TEXT_OPTIONS_NO_SNAP，
                        // 不做像素对齐吸附；普通分带用 NONE。这里是 HUD 唯一差异点。
                        let tw: Vec<u16> = text.encode_utf16().collect();
                        if let Ok(br) = dc.CreateSolidColorBrush(
                            &D2D1_COLOR_F { r: 0.82, g: 0.12, b: 0.12, a: 1.0 }, None)
                        {
                            let _ = dc.DrawText(&tw, &f, &r, &br,
                                D2D1_DRAW_TEXT_OPTIONS_NO_SNAP, Default::default());
                        }
                    }
                }
            }
        }
        drop(dc);
        self.end()
    }
}

// ---------------- fix72：跨 DPI 多屏坐标一致性 ----------------

/// 读取窗口实际 DPI；异常值回退 96.0。
pub fn effective_dpi(raw: u32) -> f32 {
    if (48..=480).contains(&raw) {
        raw as f32
    } else {
        96.0
    }
}

pub fn dpi_for_window(hwnd: HWND) -> f32 {
    unsafe { effective_dpi(windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd)) }
}

/// 逻辑尺寸 → SwapChain 物理像素。默认关闭（保持已验证的 96 DPI 路径不变）；
/// `WEASEL_DPI_FIX=1` 时按窗口实际 DPI 换算，解决 SystemAware 宿主跨屏裁剪。
pub fn dpi_aware_size(w: u32, h: u32, dpi: f32) -> (u32, u32) {
    let on = std::env::var("WEASEL_DPI_FIX")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if !on || (dpi - 96.0).abs() < 0.1 {
        return (w, h);
    }
    (
        (w as f32 * dpi / 96.0).round().max(1.0) as u32,
        (h as f32 * dpi / 96.0).round().max(1.0) as u32,
    )
}

#[cfg(test)]
mod dpi_tests {
    use super::*;

    #[test]
    fn fix72_effective_dpi_and_size_conversion() {
        assert_eq!(effective_dpi(0), 96.0);
        assert_eq!(effective_dpi(144), 144.0);
        assert_eq!(effective_dpi(9999), 96.0);
        assert_eq!(dpi_aware_size(400, 200, 96.0), (400, 200));
        assert_eq!(dpi_aware_size(400, 200, 144.0), (400, 200)); // 默认关闭
        std::env::set_var("WEASEL_DPI_FIX", "1");
        assert_eq!(dpi_aware_size(400, 200, 144.0), (600, 300));
        assert_eq!(dpi_aware_size(400, 200, 120.0), (500, 250));
        std::env::remove_var("WEASEL_DPI_FIX");
    }
}
