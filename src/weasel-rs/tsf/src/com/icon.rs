//! 语言栏 / 状态栏图标：内嵌 64×64 RGBA 机械螃蟹图 → HICON（2026-12-24 用户指定）。
//!
//! 语言栏按钮此前 `GetIcon` 返回空（只显示「五/拼/英」文字）；现在返回由内嵌图
//! （与托盘图标同一张：裁剪 + 轻微增强 + 圆角透明）按 `SM_CXSMICON` 面积平均
//! 降采样得到的 HICON。HICON 按线程缓存一次，进程生命周期内复用。

#![allow(non_snake_case)]

use std::cell::Cell;

use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, GetDC, ReleaseDC, BITMAPINFO, BITMAPV5HEADER,
    BI_BITFIELDS, DIB_RGB_COLORS, HGDIOBJ,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, GetSystemMetrics, HICON, ICONINFO, SM_CXSMICON,
};

/// 源图：128×128 直通 alpha RGBA（与 server-bin/assets/crab_icon.rgba 逐字节一致）。
const APP_ICON_SIDE: usize = 128;
const APP_ICON_RGBA: &[u8] = include_bytes!("../../assets/crab_icon.rgba");

/// 把内嵌 64×64 图标缩放到 `size×size`（面积平均、预乘空间累计避免透明角拉黑），
/// 返回 `0xAARRGGBB` 的 BGRA 直通 alpha 像素。
pub fn render_app_icon(size: usize) -> Vec<u32> {
    let n = APP_ICON_SIDE;
    let src = APP_ICON_RGBA;
    let mut out = vec![0u32; size * size];
    if size == 0 || src.len() < n * n * 4 {
        return out;
    }
    let scale = n as f32 / size as f32;
    for dy in 0..size {
        let fy0 = dy as f32 * scale;
        let fy1 = (dy + 1) as f32 * scale;
        for dx in 0..size {
            let fx0 = dx as f32 * scale;
            let fx1 = (dx + 1) as f32 * scale;
            let (mut r, mut g, mut b, mut a, mut wsum) = (0f32, 0f32, 0f32, 0f32, 0f32);
            let sy0 = fy0.floor() as usize;
            let sy1 = (fy1.ceil() as usize).min(n);
            let sx0 = fx0.floor() as usize;
            let sx1 = (fx1.ceil() as usize).min(n);
            for sy in sy0..sy1 {
                let wy = ((sy + 1) as f32).min(fy1) - (sy as f32).max(fy0);
                if wy <= 0.0 {
                    continue;
                }
                for sx in sx0..sx1 {
                    let wx = ((sx + 1) as f32).min(fx1) - (sx as f32).max(fx0);
                    if wx <= 0.0 {
                        continue;
                    }
                    let w = wx * wy;
                    let i = (sy * n + sx) * 4;
                    let al = src[i + 3] as f32 / 255.0;
                    r += src[i] as f32 * al * w;
                    g += src[i + 1] as f32 * al * w;
                    b += src[i + 2] as f32 * al * w;
                    a += src[i + 3] as f32 * w;
                    wsum += w;
                }
            }
            if wsum <= 0.0 {
                continue;
            }
            let alpha = a / wsum;
            let (rr, gg, bb) = if a > 0.0 {
                (r / a * 255.0, g / a * 255.0, b / a * 255.0)
            } else {
                (0.0, 0.0, 0.0)
            };
            let ri = rr.round().clamp(0.0, 255.0) as u32;
            let gi = gg.round().clamp(0.0, 255.0) as u32;
            let bi = bb.round().clamp(0.0, 255.0) as u32;
            let ai = alpha.round().clamp(0.0, 255.0) as u32;
            out[dy * size + dx] = (ai << 24) | (ri << 16) | (gi << 8) | bi;
        }
    }
    out
}

thread_local! {
    static CRAB_ICON: Cell<isize> = const { Cell::new(0) };
}

/// 语言栏按钮图标（按线程缓存，创建一次；进程退出时由系统回收）。
pub fn crab_hicon() -> HICON {
    let cached = CRAB_ICON.with(|c| c.get());
    if cached != 0 {
        return HICON(cached as *mut core::ffi::c_void);
    }
    let icon = create_crab_icon();
    if !icon.0.is_null() {
        CRAB_ICON.with(|c| c.set(icon.0 as isize));
    }
    icon
}

fn create_crab_icon() -> HICON {
    unsafe {
        let size = GetSystemMetrics(SM_CXSMICON).max(16);
        let pixels = render_app_icon(size as usize);
        let header = |dim: i32| BITMAPV5HEADER {
            bV5Size: std::mem::size_of::<BITMAPV5HEADER>() as u32,
            bV5Width: dim,
            bV5Height: -dim,
            bV5Planes: 1,
            bV5BitCount: 32,
            bV5Compression: BI_BITFIELDS,
            bV5RedMask: 0x00FF0000,
            bV5GreenMask: 0x0000FF00,
            bV5BlueMask: 0x000000FF,
            bV5AlphaMask: 0xFF000000,
            ..Default::default()
        };
        let screen = GetDC(None);
        if screen.is_invalid() {
            return HICON::default();
        }
        let bi = header(size);
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmp = match CreateDIBSection(
            Some(screen),
            &bi as *const BITMAPV5HEADER as *const BITMAPINFO,
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        ) {
            Ok(b) => b,
            Err(_) => {
                ReleaseDC(None, screen);
                return HICON::default();
            }
        };
        ReleaseDC(None, screen);
        if bmp.is_invalid() || bits.is_null() {
            return HICON::default();
        }
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u32, pixels.len());
        let mask = CreateBitmap(size, size, 1, 1, None);
        let info = ICONINFO {
            fIcon: windows::core::BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: bmp,
        };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(HGDIOBJ(mask.0));
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        icon
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_downsample_shape_and_alpha() {
        let p = render_app_icon(16);
        assert_eq!(p.len(), 256);
        let center = p[8 * 16 + 8];
        assert_eq!(center >> 24, 255, "中心必须不透明");
        assert_ne!(center & 0x00FF_FFFF, 0, "中心必须有颜色");
        assert!(p.iter().any(|&x| (x >> 24) < 16), "圆角外沿应透明");
        assert_eq!(render_app_icon(32).len(), 1024);
    }
}
