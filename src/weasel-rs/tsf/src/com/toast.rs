//! 方案切换屏幕提示（OSD 胶囊弹窗，2026-12-24 fix40 用户要求「方案切换请给出弹窗提醒」）。
//!
//! ## 做什么
//!
//! `F4` / `Ctrl+Shift+M`（服务端 `switch_schema`）或其他途径切方案后，响应里的
//! `status.schema_id` 变成新方案 → 在插入点上方弹出一个圆角胶囊：「已切换：五笔98 整句」，
//! 约 1.4 秒后自动收起。连续切换会直接改写文字并重新计时。
//!
//! ## 怎么画
//!
//! 分层窗口（`WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`）+
//! `UpdateLayeredWindow`：2× 超采样画布上用 GDI 画圆角底 + 白字，再按覆盖率降采样
//! 转成预乘 alpha 的 BGRA（与 `dot_hint` 同一套呈现方式）。位置优先放在最近一次
//! 可信插入点上方（避开下方候选窗），无锚点时放主屏顶部居中，并夹到显示器工作区内。
//! 不依赖按键线程消息循环：80ms 线程定时器只在窗口所在线程跑（TSF 回调线程）。

#![allow(non_snake_case)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, Ordering};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DeleteDC, DeleteObject,
    DrawTextW, GetDC, GetMonitorInfoW, GetTextExtentPoint32W, MonitorFromPoint, ReleaseDC,
    SelectObject, SetBkMode, SetTextColor, BITMAPINFO, BITMAPV5HEADER, BI_BITFIELDS,
    BLENDFUNCTION, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_SINGLELINE,
    DT_VCENTER, FW_BOLD, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST, OUT_DEFAULT_PRECIS,
    TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetSystemMetrics, IsWindow, KillTimer,
    RegisterClassW, SetTimer, SetWindowPos, ShowWindow, HWND_TOPMOST, SM_CXSCREEN, SM_CYSCREEN,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, ULW_ALPHA, WNDCLASS_STYLES,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

/// 最近一次可信插入点（屏幕坐标），由 `apply_response` 在取点成功后写入。
static ANCHOR_X: AtomicI32 = AtomicI32::new(i32::MIN);
static ANCHOR_Y: AtomicI32 = AtomicI32::new(i32::MIN);

/// 提示停留时长（毫秒）。
const SHOW_MS: u64 = 1400;
/// 提示定时器 ID 与检查间隔。
const TIMER_ID: usize = 0x7057;
const TIMER_MS: u32 = 80;
/// 超采样倍率与字号（96dpi 基准）。
const SS: i32 = 2;
const FONT_PX: f32 = 15.0;

/// 记录最近一次可信插入点，供提示定位。
pub fn set_anchor(x: i32, y: i32) {
    ANCHOR_X.store(x, Ordering::Relaxed);
    ANCHOR_Y.store(y, Ordering::Relaxed);
}

/// 方案 id → 展示名（与 `schema/*.schema.yaml` 的 `name:` 口径一致，更口语化）。
pub fn schema_display_name(id: &str) -> String {
    match id {
        "wubi98_ci" => "五笔98 常用版".to_string(),
        "wubi98s" => "五笔98 整句".to_string(),
        "luna_pinyin" => "全拼（反查）".to_string(),
        "easy_en" => "Easy English".to_string(),
        "wb_spelling" => "形码反拼".to_string(),
        other => other.to_string(),
    }
}

/// 完整提示文案。
pub fn schema_toast_text(id: &str) -> String {
    format!("已切换：{}", schema_display_name(id))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn dpi_scale() -> f32 {
    #[link(name = "user32")]
    extern "system" {
        fn GetDpiForSystem() -> u32;
    }
    let dpi = unsafe { GetDpiForSystem() };
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / 96.0
    }
}

struct ToastState {
    hwnd: isize,
    hide_at_ms: u64,
}

thread_local! {
    static STATE: RefCell<Option<ToastState>> = const { RefCell::new(None) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 在 2× 画布上量文字宽高（像素，已含 2×）。
fn measure_text(text: &str, font_px: i32) -> (i32, i32) {
    unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let font = CreateFontW(
            -font_px,
            0,
            0,
            0,
            FW_BOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            windows::Win32::Graphics::Gdi::CLEARTYPE_QUALITY,
            DEFAULT_PITCH.0 as u32,
            PCWSTR(wide("Microsoft YaHei UI").as_ptr()),
        );
        let old = SelectObject(dc, HGDIOBJ(font.0));
        let mut w = wide(text);
        let mut sz = windows::Win32::Foundation::SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &w[..w.len() - 1], &mut sz);
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        (sz.cx, sz.cy)
    }
}

/// 生成预乘 alpha 的 BGRA 像素（w×h）并更新到分层窗口。
/// 返回实际窗口尺寸 (w, h)。
fn render_and_paint(hwnd: isize, text: &str, scale: f32) -> Option<(i32, i32)> {
    unsafe {
        let font_px = (FONT_PX * scale).round().max(11.0) as i32;
        let (tw, th) = measure_text(text, font_px);
        let pad_x = (16.0 * scale).round() as i32;
        let pad_y = (8.0 * scale).round() as i32;
        let w = (tw + pad_x * 2).max(48);
        let h = (th + pad_y * 2).max(24);
        let bw = w * SS;
        let bh = h * SS;

        let screen = GetDC(None);
        if screen.is_invalid() {
            return None;
        }
        let mem = CreateCompatibleDC(Some(screen));
        let header = |dw: i32, dh: i32| BITMAPV5HEADER {
            bV5Size: std::mem::size_of::<BITMAPV5HEADER>() as u32,
            bV5Width: dw,
            bV5Height: -dh,
            bV5Planes: 1,
            bV5BitCount: 32,
            bV5Compression: BI_BITFIELDS,
            bV5RedMask: 0x00FF0000,
            bV5GreenMask: 0x0000FF00,
            bV5BlueMask: 0x000000FF,
            bV5AlphaMask: 0xFF000000,
            ..Default::default()
        };
        let bi = header(bw, bh);
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bmp = match CreateDIBSection(
            Some(screen),
            &bi as *const BITMAPV5HEADER as *const BITMAPINFO,
            windows::Win32::Graphics::Gdi::DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        ) {
            Ok(b) => b,
            Err(_) => {
                ReleaseDC(None, screen);
                return None;
            }
        };
        if bmp.is_invalid() || bits.is_null() {
            ReleaseDC(None, screen);
            return None;
        }
        std::ptr::write_bytes(bits, 0, (bw * bh * 4) as usize);
        let old = SelectObject(mem, HGDIOBJ(bmp.0));
        // 圆角胶囊底：深蓝黑（与托盘底牌同色系），2× 画布上圆角半径 = 高度一半。
        let brush = CreateSolidBrush(COLORREF(0x00241A10)); // 低字节 B → #101A24
        let old_b = SelectObject(mem, HGDIOBJ(brush.0));
        let old_pen = SelectObject(
            mem,
            HGDIOBJ(windows::Win32::Graphics::Gdi::GetStockObject(
                windows::Win32::Graphics::Gdi::NULL_PEN,
            ).0),
        );
        let radius = bh; // RoundRect 的宽高入参是椭圆直径
        let _ = windows::Win32::Graphics::Gdi::RoundRect(mem, 0, 0, bw, bh, radius, radius);
        SelectObject(mem, old_pen);
        SelectObject(mem, old_b);
        let _ = DeleteObject(HGDIOBJ(brush.0));

        // 文字（白色、居中、雅黑粗体）。
        let _ = SetBkMode(mem, TRANSPARENT);
        SetTextColor(mem, COLORREF(0x00FFFFFF));
        let font = CreateFontW(
            -(font_px * SS),
            0,
            0,
            0,
            FW_BOLD.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            windows::Win32::Graphics::Gdi::CLEARTYPE_QUALITY,
            DEFAULT_PITCH.0 as u32,
            PCWSTR(wide("Microsoft YaHei UI").as_ptr()),
        );
        let old_f = SelectObject(mem, HGDIOBJ(font.0));
        let mut wt = wide(text);
        let n = wt.len().saturating_sub(1);
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: bw,
            bottom: bh,
        };
        DrawTextW(
            mem,
            &mut wt[..n],
            &mut rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        SelectObject(mem, old_f);
        let _ = DeleteObject(HGDIOBJ(font.0));
        SelectObject(mem, old);
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);

        // 2× 画布 → w×h：覆盖率 alpha（非黑像素占比）+ 颜色按非黑像素平均，再预乘。
        let big = std::slice::from_raw_parts(bits as *const u32, (bw * bh) as usize);
        let mut pixels = vec![0u32; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let (mut r, mut g, mut b, mut cnt) = (0u32, 0u32, 0u32, 0u32);
                for dy in 0..SS {
                    let row = ((y * SS + dy) * bw + x * SS) as usize;
                    for dx in 0..SS {
                        let p = big[row + dx as usize];
                        if p & 0x00FF_FFFF != 0 {
                            b += p & 0xFF;
                            g += (p >> 8) & 0xFF;
                            r += (p >> 16) & 0xFF;
                            cnt += 1;
                        }
                    }
                }
                if cnt == 0 {
                    continue;
                }
                let total = (SS * SS) as u32;
                let alpha = (cnt * 255 / total).min(255);
                let rr = (r / cnt).min(255);
                let gg = (g / cnt).min(255);
                let bb = (b / cnt).min(255);
                // 预乘 alpha（UpdateLayeredWindow 的 AC_SRC_ALPHA 要求）。
                let pr = rr * alpha / 255;
                let pg = gg * alpha / 255;
                let pb = bb * alpha / 255;
                pixels[(y * w + x) as usize] = (alpha << 24) | (pr << 16) | (pg << 8) | pb;
            }
        }
        let _ = DeleteObject(HGDIOBJ(bmp.0));

        // 最终 w×h DIB + UpdateLayeredWindow。
        let fbi = header(w, h);
        let mut fbits: *mut c_void = std::ptr::null_mut();
        let screen = GetDC(None);
        let fbmp = match CreateDIBSection(
            Some(screen),
            &fbi as *const BITMAPV5HEADER as *const BITMAPINFO,
            windows::Win32::Graphics::Gdi::DIB_RGB_COLORS,
            &mut fbits,
            None,
            0,
        ) {
            Ok(b) => b,
            Err(_) => {
                ReleaseDC(None, screen);
                return None;
            }
        };
        ReleaseDC(None, screen);
        if fbmp.is_invalid() || fbits.is_null() {
            return None;
        }
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), fbits as *mut u32, pixels.len());
        let fdc = CreateCompatibleDC(Some(screen));
        let fold = SelectObject(fdc, HGDIOBJ(fbmp.0));

        let (left, top) = place(w, h, scale);
        let pt_dst = POINT { x: left, y: top };
        let pt_src = POINT { x: 0, y: 0 };
        let sz = windows::Win32::Foundation::SIZE { cx: w, cy: h };
        let blend = BLENDFUNCTION {
            BlendOp: 0,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: 1,
        };
        let _ = windows::Win32::UI::WindowsAndMessaging::UpdateLayeredWindow(
            HWND(hwnd as *mut c_void),
            Some(screen),
            Some(&pt_dst),
            Some(&sz),
            Some(fdc),
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        SelectObject(fdc, fold);
        let _ = DeleteObject(HGDIOBJ(fbmp.0));
        let _ = DeleteDC(fdc);
        ReleaseDC(None, screen);

        let _ = SetWindowPos(
            HWND(hwnd as *mut c_void),
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        Some((w, h))
    }
}

/// 计算显示位置：插入点上方 → 放不下放下方 → 夹到显示器工作区。
fn place(w: i32, h: i32, scale: f32) -> (i32, i32) {
    let ax = ANCHOR_X.load(Ordering::Relaxed);
    let ay = ANCHOR_Y.load(Ordering::Relaxed);
    unsafe {
        let mut work = RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN).max(w + 8),
            bottom: GetSystemMetrics(SM_CYSCREEN).max(h + 8),
        };
        if ax == i32::MIN || ay == i32::MIN {
            // 无插入点锚点：主屏上方居中。
            return (
                ((work.right - w) / 2).max(4),
                (72.0 * scale) as i32,
            );
        }
        let mon = MonitorFromPoint(POINT { x: ax, y: ay }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            work = mi.rcWork;
        }
        let gap = (48.0 * scale).round() as i32;
        let mut left = ax - w / 2;
        let mut top = ay - h - gap;
        if top < work.top + 4 {
            // 上方放不下 → 放插入点下方（避开下方候选窗再多让 6px 也无妨）。
            top = ay + gap;
        }
        left = left.clamp(work.left + 4, (work.right - w - 4).max(work.left + 4));
        top = top.clamp(work.top + 4, (work.bottom - h - 4).max(work.top + 4));
        (left, top)
    }
}

unsafe extern "system" fn toast_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    if msg == 0x0113 && wp.0 == TIMER_ID {
        let hide = STATE.with(|s| {
            s.borrow()
                .as_ref()
                .map(|st| st.hwnd == hwnd.0 as isize && now_ms() >= st.hide_at_ms)
                .unwrap_or(false)
        });
        if hide {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

fn ensure_window() -> Option<isize> {
    let existing = STATE.with(|s| s.borrow().as_ref().map(|st| st.hwnd));
    if let Some(hwnd) = existing {
        if unsafe { IsWindow(Some(HWND(hwnd as *mut c_void))) }.as_bool() {
            return Some(hwnd);
        }
        STATE.with(|s| *s.borrow_mut() = None);
    }
    unsafe {
        let inst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).ok()?;
        let class_name = wide("WeaselRsSchemaToast");
        let wc = WNDCLASSW {
            style: WNDCLASS_STYLES(0),
            lpfnWndProc: Some(toast_wnd_proc),
            hInstance: HINSTANCE(inst.0),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            Some(HINSTANCE(inst.0)),
            None,
        )
        .ok()?;
        let h = hwnd.0 as isize;
        SetTimer(Some(hwnd), TIMER_ID, TIMER_MS, None);
        STATE.with(|s| *s.borrow_mut() = Some(ToastState { hwnd: h, hide_at_ms: 0 }));
        Some(h)
    }
}

/// 弹出/刷新一条提示（约 1.4 秒后自动隐藏）。
pub fn show(text: &str) {
    let Some(hwnd) = ensure_window() else {
        crate::com::log_event("toast: 创建提示窗口失败");
        return;
    };
    let scale = dpi_scale();
    if render_and_paint(hwnd, text, scale).is_none() {
        crate::com::log_event("toast: 绘制失败");
        return;
    }
    STATE.with(|s| {
        if let Some(st) = s.borrow_mut().as_mut() {
            st.hide_at_ms = now_ms() + SHOW_MS;
        }
    });
    crate::com::log_line(&format!("toast: {text}"));
}

/// 惰性到期检查：不依赖线程消息泵的 WM_TIMER；每次按键响应顺手调用一次。
pub fn tick() {
    let expired_hwnd = STATE.with(|s| {
        s.borrow().as_ref().and_then(|st| {
            if st.hide_at_ms != 0 && now_ms() >= st.hide_at_ms {
                Some(st.hwnd)
            } else {
                None
            }
        })
    });
    if let Some(h) = expired_hwnd {
        unsafe {
            let _ = ShowWindow(HWND(h as *mut c_void), SW_HIDE);
        }
        STATE.with(|s| {
            if let Some(st) = s.borrow_mut().as_mut() {
                st.hide_at_ms = 0;
            }
        });
    }
}

/// 停用/切换宿主时收起提示。
pub fn clear() {
    STATE.with(|s| {
        if let Some(st) = s.borrow_mut().as_ref() {
            unsafe {
                let _ = ShowWindow(HWND(st.hwnd as *mut c_void), SW_HIDE);
                let _ = KillTimer(Some(HWND(st.hwnd as *mut c_void)), TIMER_ID);
            }
        }
        if let Some(st) = s.borrow_mut().take() {
            unsafe {
                let _ = DestroyWindow(HWND(st.hwnd as *mut c_void));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_names() {
        assert_eq!(schema_display_name("wubi98_ci"), "五笔98 常用版");
        assert_eq!(schema_display_name("wubi98s"), "五笔98 整句");
        assert_eq!(schema_display_name("luna_pinyin"), "全拼（反查）");
        assert_eq!(schema_display_name("easy_en"), "Easy English");
        assert_eq!(schema_display_name("unknown_x"), "unknown_x");
        assert_eq!(schema_toast_text("wubi98s"), "已切换：五笔98 整句");
    }
}
