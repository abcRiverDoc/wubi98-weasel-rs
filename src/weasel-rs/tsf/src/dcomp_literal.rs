//! 字面移植（2026-11-27 16:05）
//!
//! 目的：把 `probe/_gputest/_gputest_dll.cpp` 的调用序列**一条语句对应一条**搬成 Rust，
//! 不做任何抽象（不拆 create/begin/end、不存结构体、不复用），用来判断
//! 「C++ 能显示、Rust 不能」到底是我们的封装引入的，还是 windows crate 的类型转换问题。
//!
//! 用法：只给品红探针用。验证通过后再考虑替换 `dcomp.rs`。

#![allow(non_snake_case)]

use windows::core::Interface;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1CreateFactory,
    ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
};
use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

/// 返回值 = 走到哪一步（0 成功）。日志写在 `weasel_tsf_rs.log`。
pub fn run(hwnd: HWND, w: u32, h: u32) -> i32 {
    unsafe {
        macro_rules! step {
            ($e:expr, $name:literal) => {{
                match $e {
                    Ok(v) => v,
                    Err(e) => {
                        crate::com::log_event(&format!(
                            "LITERAL[{}] 失败 {:?}",
                            $name,
                            e.code().0
                        ));
                        return -1;
                    }
                }
            }};
        }

        // ---- D3D11 ----
        let mut dev = None;
        let mut ctx = None;
        let hr = D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        );
        if hr.is_err() {
            crate::com::log_event("LITERAL[D3D11CreateDevice] 失败");
            return -1;
        }
        let dev = dev.unwrap();
        let dxgi: windows::Win32::Graphics::Dxgi::IDXGIDevice = step!(dev.cast(), "cast IDXGIDevice");

        // ---- 交换链 ----
        let adapter = step!(dxgi.GetAdapter(), "GetAdapter");
        let factory: windows::Win32::Graphics::Dxgi::IDXGIFactory2 =
            step!(adapter.GetParent(), "GetParent");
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
        let swap = step!(
            factory.CreateSwapChainForComposition(&dxgi, &desc, None),
            "CreateSwapChainForComposition"
        );

        // ---- DirectComposition ----
        let dcomp: windows::Win32::Graphics::DirectComposition::IDCompositionDevice =
            step!(DCompositionCreateDevice(&dxgi), "DCompositionCreateDevice");
        let target = step!(dcomp.CreateTargetForHwnd(hwnd, true), "CreateTargetForHwnd");
        let visual = step!(dcomp.CreateVisual(), "CreateVisual");
        step!(visual.SetContent(&swap), "SetContent");
        step!(target.SetRoot(&visual), "SetRoot");
        step!(dcomp.Commit(), "Commit(1)");

        // ---- D2D ----
        let d2df: ID2D1Factory1 =
            step!(D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None), "D2D1CreateFactory");
        let d2ddev: ID2D1Device = step!(d2df.CreateDevice(&dxgi), "CreateDevice");
        let dc: ID2D1DeviceContext =
            step!(d2ddev.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE), "CreateDeviceContext");

        let back: windows::Win32::Graphics::Dxgi::IDXGISurface =
            step!(swap.GetBuffer(0), "GetBuffer(0)");
        let bp = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..Default::default()
        };
        let tb: ID2D1Bitmap1 =
            step!(dc.CreateBitmapFromDxgiSurface(&back, Some(&bp as *const _)), "CreateBitmapFromDxgiSurface");
        dc.SetTarget(&tb);

        // ---- 画：品红整窗 + 一个白圆（两个不同图元，便于判断部分成功）----
        dc.BeginDraw();
        dc.Clear(Some(&D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        }));
        let red = D2D1_COLOR_F {
            r: 1.0,
            g: 0.0,
            b: 1.0,
            a: 1.0,
        };
        let brush = step!(dc.CreateSolidColorBrush(&red, None), "CreateSolidColorBrush");
        let r1 = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: w as f32,
            bottom: h as f32,
        };
        dc.FillRectangle(&r1, &brush);
        let hr_end = dc.EndDraw(None, None);
        crate::com::log_event(&format!("LITERAL[EndDraw] ok={}", hr_end.is_ok()));

        let hr_present = swap.Present(1, DXGI_PRESENT(0));
        crate::com::log_event(&format!(
            "LITERAL[Present] hr=0x{:08X}",
            hr_present.0 as u32
        ));
        let hr_commit = dcomp.Commit();
        crate::com::log_event(&format!(
            "LITERAL[Commit(2)] hr=0x{:08X}",
            if hr_commit.is_ok() { 0u32 } else { 1 }
        ));

        // 保活到函数结束（C++ 版也是局部变量，但它们在作用域里一直活着）
        let _ = (&dev, &ctx, &swap, &dcomp, &target, &visual, &d2ddev, &dc, &tb);
        0
    }
}
