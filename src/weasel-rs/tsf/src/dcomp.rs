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
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, D2D1_ELLIPSE, ID2D1Bitmap1,
    ID2D1Device, ID2D1DeviceContext, ID2D1Factory1, ID2D1GradientStopCollection,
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
    DWriteCreateFactory, IDWriteFactory,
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
}

pub struct DComp {
    swap: IDXGISwapChain1,
    dcomp: IDCompositionDevice,
    visual: IDCompositionVisual,
    dc: ID2D1DeviceContext,
    target: Option<ID2D1Bitmap1>,
    size: (u32, u32),
    dwrite: Option<IDWriteFactory>,
    // **必须持有设备引用**（2026-11-27 15:54）：之前 create 返回时 `dev`/`dxgi_dev`/
    // `d2d_dev` 全是局部变量被释放，只剩 dc/swap 存活。C++ 复现里这些对象一直活着。
    _dev: ID3D11Device,
    _dxgi: IDXGIDevice,
    _d2d_dev: ID2D1Device,
    // **B 路线 Stage3 同步修复（2026-12-25）**：IDCompositionTarget 必须被持有。
    // 原来它只是 try_create 的局部变量，函数返回即 Release，视觉树根被解绑，
    // 于是 EndDraw/Present/Commit 全 ok 却永远不上屏（影子 DLL 品红判据已证实）。
    _target: IDCompositionTarget,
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
                crate::com::log_event(&format!("DComp: 创建失败 {e}"));
                None
            }
        }
    }

    fn try_create(hwnd: HWND, w: u32, h: u32) -> Result<Self> {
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
                dwrite,
                _dev: dev.clone(),
                _dxgi: dxgi_dev.clone(),
                _d2d_dev: d2d_dev.clone(),
                _target: target,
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
                crate::com::log_event(&format!(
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
            crate::com::log_event(&format!("DComp: 合成链就绪 {w}x{h}"));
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
                crate::com::log_event("DComp: ResizeBuffers 失败");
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
                    crate::com::log_event(&format!("DComp: EndDraw ok={} err={:?}", hr.is_ok(), hr.as_ref().err().map(|e| e.code().0)));
                }
            }
            if hr.is_err() {
                crate::com::log_event(&format!("DComp: EndDraw 失败 {hr:?}"));
                return false;
            }
            let hr_present = self.swap.Present(1, DXGI_PRESENT(0));
            {
                use std::sync::atomic::{AtomicU8, Ordering};
                static N: AtomicU8 = AtomicU8::new(0);
                if N.fetch_add(1, Ordering::Relaxed) < 6 {
                    let code = hr_present.0 as u32;
                    crate::com::log_event(&format!(
                        "DComp: Present hr=0x{code:08X}{}",
                        if code == 0x087A0001 { "（DXGI_STATUS_OCCLUDED！窗口被判定为不可见）" } else { "" }
                    ));
                }
            }
            if hr_present.is_err() {
                crate::com::log_event(&format!("DComp: Present 失败 0x{:08X}", hr_present.0 as u32));
                return false;
            }
            if let Err(e) = self.dcomp.Commit() {
                crate::com::log_event(&format!("DComp: Commit 失败 {e}"));
                return false;
            }
            let _ = &self.visual;
        }
        true
    }

    /// 画一帧候选（GPU）：径向渐变球 + 高光 + 文字 + 序号 + 速度栏。
    pub fn draw_balls(
        &mut self,
        balls: &[Ball],
        hud: Option<(f32, f32, String)>,
        face: &str,
    ) -> bool {
        let Some(dc) = self.begin() else {
            return false;
        };
        unsafe {
            {
                use std::sync::atomic::{AtomicU8, Ordering};
                static N: AtomicU8 = AtomicU8::new(0);
                if N.fetch_add(1, Ordering::Relaxed) < 5 {
                    crate::com::log_event(&format!(
                        "GPU: draw_balls 开始，{} 个球，尺寸 {}x{}，首球=({:.0},{:.0})-({:.0},{:.0})",
                        balls.len(), self.size.0, self.size.1,
                        balls.first().map(|b| b.x0).unwrap_or(-1.0),
                        balls.first().map(|b| b.y0).unwrap_or(-1.0),
                        balls.first().map(|b| b.x1).unwrap_or(-1.0),
                        balls.first().map(|b| b.y1).unwrap_or(-1.0),
                    ));
                }
            }
            let _ = dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            for b in balls {
                let cx = (b.x0 + b.x1) * 0.5;
                let cy = (b.y0 + b.y1) * 0.5;
                let rx = (b.x1 - b.x0) * 0.5;
                let ry = (b.y1 - b.y0) * 0.5;
                if rx < 2.0 || ry < 2.0 {
                    continue;
                }

                let inner = if b.selected {
                    D2D1_COLOR_F { r: 0.62, g: 0.84, b: 1.00, a: 1.0 }
                } else {
                    D2D1_COLOR_F { r: 0.44, g: 0.64, b: 0.82, a: 1.0 }
                };
                let mid = D2D1_COLOR_F {
                    r: (b.color.0 * 0.55 + 0.10).min(1.0),
                    g: (b.color.1 * 0.55 + 0.14).min(1.0),
                    b: (b.color.2 * 0.55 + 0.20).min(1.0),
                    a: 1.0,
                };
                let outer = D2D1_COLOR_F {
                    r: 0.03,
                    g: 0.07,
                    b: 0.13,
                    a: 1.0,
                };
                let stops = [
                    D2D1_GRADIENT_STOP {
                        position: 0.00,
                        color: inner,
                    },
                    D2D1_GRADIENT_STOP {
                        position: 0.58,
                        color: mid,
                    },
                    D2D1_GRADIENT_STOP {
                        position: 1.00,
                        color: outer,
                    },
                ];
                let sc1 = match dc.CreateGradientStopCollection(
                    &stops,
                    windows::Win32::Graphics::Direct2D::D2D1_COLOR_SPACE_SRGB,
                    windows::Win32::Graphics::Direct2D::D2D1_COLOR_SPACE_SRGB,
                    windows::Win32::Graphics::Direct2D::D2D1_BUFFER_PRECISION_8BPC_UNORM,
                    D2D1_EXTEND_MODE_CLAMP,
                    windows::Win32::Graphics::Direct2D::D2D1_COLOR_INTERPOLATION_MODE_STRAIGHT,
                ) {
                    Ok(c) => c,
                    Err(e) => {
                        crate::com::log_event(&format!("GPU: 色标失败 {e}"));
                        continue;
                    }
                };
                let sc: ID2D1GradientStopCollection = match sc1.cast() {
                    Ok(c) => c,
                    Err(e) => {
                        crate::com::log_event(&format!("GPU: 色标 cast 失败 {e}"));
                        continue;
                    }
                };
                let gp = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                    center: Vector2 { X: cx, Y: cy },
                    gradientOriginOffset: Vector2 {
                        X: -rx * 0.28,
                        Y: -ry * 0.34,
                    },
                    radiusX: rx * 1.18,
                    radiusY: ry * 1.18,
                };
                let brush = match dc.CreateRadialGradientBrush(&gp, None, &sc) {
                    Ok(br) => br,
                    Err(e) => {
                        crate::com::log_event(&format!("GPU: 渐变画笔失败 {e}"));
                        continue;
                    }
                };
                let ellipse = D2D1_ELLIPSE {
                    point: Vector2 { X: cx, Y: cy },
                    radiusX: rx,
                    radiusY: ry,
                };
                dc.FillEllipse(&ellipse, &brush);

                // 高光（左上偏内的小椭圆）
                if let Ok(hl) = dc.CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 0.28,
                    },
                    None,
                ) {
                    let h = D2D1_ELLIPSE {
                        point: Vector2 {
                            X: cx - rx * 0.34,
                            Y: cy - ry * 0.40,
                        },
                        radiusX: rx * 0.30,
                        radiusY: ry * 0.22,
                    };
                    dc.FillEllipse(&h, &hl);
                }

                let Some(factory) = self.dwrite.as_ref() else {
                    continue;
                };
                let font_px = (ry * 0.82).min(rx * 0.66).max(12.0);
                if let Ok(fmt) = factory.CreateTextFormat(
                    &windows::core::HSTRING::from(face),
                    None,
                    DWRITE_FONT_WEIGHT_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    font_px,
                    &windows::core::HSTRING::from("zh-cn"),
                ) {
                    let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
                    let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
                    if let Ok(tb) = dc.CreateSolidColorBrush(
                        &D2D1_COLOR_F {
                            r: 1.0,
                            g: 1.0,
                            b: 1.0,
                            a: 1.0,
                        },
                        None,
                    ) {
                        let rect = D2D_RECT_F {
                            left: b.x0,
                            top: b.y0,
                            right: b.x1,
                            bottom: b.y1,
                        };
                        let tw: Vec<u16> = b.text.encode_utf16().collect();
                        let _ = dc.DrawText(
                            &tw,
                            &fmt,
                            &rect,
                            &tb,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            Default::default(),
                        );
                    }
                }

                if !b.seq.is_empty() {
                    if let Ok(sfmt) = factory.CreateTextFormat(
                        &windows::core::HSTRING::from(face),
                        None,
                        DWRITE_FONT_WEIGHT_NORMAL,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        (font_px * 0.40).max(10.0),
                        &windows::core::HSTRING::from("zh-cn"),
                    ) {
                        let _ = sfmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
                        let _ = sfmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
                        if let Ok(sb) = dc.CreateSolidColorBrush(
                            &D2D1_COLOR_F {
                                r: 1.0,
                                g: 1.0,
                                b: 1.0,
                                a: 0.85,
                            },
                            None,
                        ) {
                            let srect = D2D_RECT_F {
                                left: b.x0 + rx * 0.16,
                                top: b.y0 + ry * 0.08,
                                right: b.x1,
                                bottom: b.y1,
                            };
                            let sw: Vec<u16> = b.seq.encode_utf16().collect();
                            let _ = dc.DrawText(
                                &sw,
                                &sfmt,
                                &srect,
                                &sb,
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                                Default::default(),
                            );
                        }
                    }
                }
            }

            if let Some((x, y, text)) = hud {
                if let Some(factory) = self.dwrite.as_ref() {
                    if let Ok(fmt) = factory.CreateTextFormat(
                        &windows::core::HSTRING::from(face),
                        None,
                        DWRITE_FONT_WEIGHT_BOLD,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        28.0,
                        &windows::core::HSTRING::from("zh-cn"),
                    ) {
                        if let Ok(rb) = dc.CreateSolidColorBrush(
                            &D2D1_COLOR_F {
                                r: 0.82,
                                g: 0.12,
                                b: 0.12,
                                a: 1.0,
                            },
                            None,
                        ) {
                            let rect = D2D_RECT_F {
                                left: x,
                                top: y,
                                right: x + 360.0,
                                bottom: y + 44.0,
                            };
                            let hw: Vec<u16> = text.encode_utf16().collect();
                            let _ = dc.DrawText(
                                &hw,
                                &fmt,
                                &rect,
                                &rb,
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                                Default::default(),
                            );
                        }
                    }
                }
            }
        }
        drop(dc);
        self.end()
    }
}
