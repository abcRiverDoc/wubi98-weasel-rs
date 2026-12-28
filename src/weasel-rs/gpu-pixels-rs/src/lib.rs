//! 五笔98 64 位候选窗 GPU 像素层（正式交付件 `weasel_gpu64.dll`）
//!
//! 第143次 A 路线落地：由 B 路线验证实现提升为正式工程，
//! 编译产物直接进 NSIS 双包并覆盖安装到现网，替代原 C++ `weasel_gpu64.dll`。
//! 导出与旧 C++ DLL 同名的 9 个 C ABI 函数，渲染内核复用项目里已存在的
//! `tsf/src/dcomp.rs` DComp 后端（球面渐变 / 文字 / 序号 / HUD /
//! ResizeBuffers / Present / Commit），只把 crate 日志依赖换成本文件实现。
//! 32 位 `weasel_gpu.dll` 仍由原 C++ 实现提供（本机 64 位外壳 candhost64.exe
//! 只加载 64 位 DLL）。

#![allow(non_snake_case)]

mod dcomp_backend;

use dcomp_backend::{Ball, DComp};
use std::io::Write;
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::ID2D1DeviceContext;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::Graphics::Gdi::{AddFontResourceExW, UpdateWindow, FR_PRIVATE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, IsWindow, IsWindowVisible, RegisterClassExW, SetWindowPos,
    ShowWindow, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    WNDCLASSEXW,
    HWND_TOPMOST,
};

/// C++ `struct GpuBall` 逐字段对齐（与 candhost-rs 里的定义一致，56 字节）。
#[repr(C)]
#[derive(Clone, Copy)]
struct GpuBall {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    text: *const u16,
    seq: *const u16,
    r: f32,
    g: f32,
    b: f32,
    selected: i32,
    comment: *const u16,
}

static mut WND: Option<HWND> = None;
static mut BACKEND: Option<DComp> = None;
static mut INITED: bool = false;
static mut CLASS_ATOM: u16 = 0;
/// 定位缓存：与 C++ `g_last_move_x/y` 同职责，避免每帧重复 SetWindowPos。
static mut LAST_X: i32 = i32::MIN;
static mut LAST_Y: i32 = i32::MIN;
/// fix84（用户 2026-12-28「按下字母后第一个候选出来慢」）：
/// 首帧 cloak+DwmFlush 协议只在**窗口第一次显示**时走一次（防 fix64/77 的首帧重叠）。
/// 后续 hidden→show 不再 cloak/DwmFlush —— 否则每次显示都要阻塞等 DWM 合成一帧（~16ms），
/// 短时间频繁隐藏/显示时首候选明显变慢。窗口销毁（GpuReleaseIdle）时复位。
static mut FIRST_FRAME_DONE: bool = false;

/// fix77：DWMWA_CLOAK 首帧协议（借鉴 ksqsf/weasel-rs 4eb09372，只学机制）。
///
/// 窗口创建/隐藏后先 cloak（DWM 仍合成但不显示任何像素），等 DComp 画完完整一帧、
/// SetWindowPos 定位与尺寸都对齐、DwmFlush 合成落地后再解除 cloak —— 第一眼就是
/// 完整候选帧，杜绝「空窗/旧帧先出现 → 新帧叠上来」的首次打字候选重叠。
unsafe fn set_cloak(hw: HWND, hidden: bool) {
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CLOAK};
    let v = i32::from(hidden);
    let _ = DwmSetWindowAttribute(
        hw,
        DWMWA_CLOAK,
        (&v as *const i32).cast(),
        std::mem::size_of_val(&v) as u32,
    );
}

fn log_event(s: &str) {
    // 进包后不能依赖开发机绝对路径；统一写 %TEMP%，失败静默不影响主流程。
    let p = std::env::temp_dir().join("gpu_pixels_rs.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "{}", s);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, wp, lp)
}

unsafe fn wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0usize;
    while *p.add(n) != 0 {
        n += 1;
        if n > 4096 {
            break;
        }
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
}

unsafe fn ensure_init() {
    if INITED {
        return;
    }
    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    INITED = true;
}

unsafe fn ensure_window(w: i32, h: i32) -> Option<HWND> {
    if let Some(hw) = WND {
        if IsWindow(Some(hw)).as_bool() {
            return Some(hw);
        }
    }
    let hinst = match GetModuleHandleW(None) {
        Ok(m) => HINSTANCE(m.0),
        Err(_) => return None,
    };
    if CLASS_ATOM == 0 {
        let cls: Vec<u16> = "GpuPixelsRsWnd\0".encode_utf16().collect();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        CLASS_ATOM = RegisterClassExW(&wc);
        if CLASS_ATOM == 0 {
            log_event("ERR RegisterClassExW");
            return None;
        }
    }
    let cls: Vec<u16> = "GpuPixelsRsWnd\0".encode_utf16().collect();
    let ttl: Vec<u16> = "GpuPixelsRs\0".encode_utf16().collect();
    let hw = CreateWindowExW(
        WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
        PCWSTR(cls.as_ptr()),
        PCWSTR(ttl.as_ptr()),
        WS_POPUP,
        300, 200, w, h,
        None, None, Some(hinst), None,
    );
    match hw {
        Ok(hwnd_new) => {
            WND = Some(hwnd_new);
            // fix64（用户 2026-12-26「候选第一次时 候选重叠」）：
            // 原来创建窗口后立刻 ShowWindow+UpdateWindow —— 此时 DComp 合成链还没建、
            // 第一帧也没画，窗口先以「空白/未合成」状态出现在屏幕上，随后第一帧
            // 才 Present（且窗口尺寸在 n=1→2→3 之间还会变）→ 视觉上就是「候选叠在一起」。
            // 现在创建后**保持隐藏 + DWMWA_CLOAK**，由 GpuShowFrame 先画完完整一帧、
            // DwmFlush 合成落地后再一次性解除 cloak 并显示（fix77，补 fix64 残留的首帧重叠）。
            set_cloak(hwnd_new, true);
            log_event(&format!("窗口已建 hwnd={:?} {}x{}（保持隐藏+cloak，等首帧画完再显示）", hwnd_new.0, w, h));
            Some(hwnd_new)
        }
        Err(e) => {
            log_event(&format!("ERR CreateWindowExW 0x{:08X}", e.code().0 as u32));
            None
        }
    }
}

/// 建立/复用 Rust 后端；尺寸变化时走 `resize`（ResizeBuffers 前置释放）。
/// 返回 `Some(resized)` 表示成功，`None` 表示失败；`resized` 供 GpuShowFrame
/// 决定「画完完整帧后一次性显示」，与 C++ 尺寸变化帧防闪烁规程同义。
unsafe fn backend_for(hwnd: HWND, w: i32, h: i32) -> Option<bool> {
    if BACKEND.is_none() {
        match DComp::create(hwnd, w as u32, h as u32) {
            Some(b) => BACKEND = Some(b),
            None => {
                log_event("ERR DComp::create 失败");
                return None;
            }
        }
        return Some(false);
    }
    let b = BACKEND.as_mut().unwrap();
    if b.size() != (w as u32, h as u32) {
        // 窗口尺寸同步：只改尺寸、绝不改位置（SWP_NOMOVE），否则窗口会被甩到 (0,0)。
        // 尺寸变化帧先隐藏，避免 DWM 把「新尺寸 + 旧内容」合成一帧出现闪烁/残影，
        // 画完完整帧后由 GpuShowFrame 一次性显示。
        let _ = ShowWindow(hwnd, SW_HIDE);
        let _ = SetWindowPos(hwnd, None, 0, 0, w, h,
                             SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOZORDER);
        if !b.resize(w as u32, h as u32) {
            log_event("ERR resize 失败");
            return None;
        }
        return Some(true);
    }
    Some(false)
}

unsafe fn to_balls(p: *const GpuBall, count: i32) -> Vec<Ball> {
    if p.is_null() || count <= 0 {
        return Vec::new();
    }
    let n = count.min(64) as usize;
    let slice = std::slice::from_raw_parts(p, n);
    slice.iter().map(|g| Ball {
        x0: g.x0, y0: g.y0, x1: g.x1, y1: g.y1,
        text: wide(g.text), seq: wide(g.seq),
        color: (g.r, g.g, g.b),
        selected: g.selected != 0,
        comment: wide(g.comment),
    }).collect()
}

// ------------------------------ 9 个 C ABI 导出 ------------------------------

#[no_mangle]
pub unsafe extern "system" fn GpuWarm() -> i32 {
    ensure_init();
    1
}

#[no_mangle]
pub unsafe extern "system" fn GpuSelfTest() -> i32 {
    0
}

#[no_mangle]
pub unsafe extern "system" fn GpuDogAnim(action: i32, phase: f32, offset_x: f32) {
    dcomp_backend::dog_anim::set(action, phase, offset_x);
}

/// 品红判据：与 _gputest.cpp 同义，用于验证 Rust 后端确实上屏。
#[no_mangle]
pub unsafe extern "system" fn GpuDrawMagenta(hwnd: HWND, w: i32, h: i32) -> i32 {
    ensure_init();
    let hw = if hwnd.0.is_null() { ensure_window(w, h) } else { Some(hwnd) };
    let Some(hw) = hw else { return -1 };
    if backend_for(hw, w, h).is_none() { return -1; }
    let b = BACKEND.as_mut().unwrap();
    let Some(dc): Option<ID2D1DeviceContext> = b.begin() else { return -1 };
    let magenta = D2D1_COLOR_F { r: 1.0, g: 0.0, b: 1.0, a: 1.0 };
    if let Ok(brush) = dc.CreateSolidColorBrush(&magenta, None) {
        let rect = D2D_RECT_F { left: 0.0, top: 0.0, right: w as f32, bottom: h as f32 };
        dc.FillRectangle(&rect, &brush);
    }
    drop(dc);
    let ok = b.end();
    log_event(&format!("GpuDrawMagenta {}x{} ok={}", w, h, ok));
    if ok { 0 } else { -1 }
}

/// 用给定 hwnd 画一帧真实候选内容。
#[no_mangle]
pub unsafe extern "system" fn GpuDrawFrame(
    hwnd: HWND, w: i32, h: i32, balls: *const GpuBall, count: i32,
    hud: *const u16, face: *const u16,
) -> i32 {
    ensure_init();
    if hwnd.0.is_null() || w <= 0 || h <= 0 { return -1; }
    if backend_for(hwnd, w, h).is_none() { return -1; }
    let bs = to_balls(balls, count);
    let f = wide(face);
    let face_s = if f.is_empty() { "Microsoft YaHei UI" } else { &f };
    let hud_s = wide(hud);
    log_event(&format!("GpuDrawFrame {}x{} n={} hud={:?} face={}", w, h, bs.len(), hud_s, face_s));
    let hud = if hud_s.is_empty() { None } else { Some((0.0, 0.0, hud_s)) };
    let ok = BACKEND.as_mut().unwrap().draw_balls(&bs, hud, face_s);
    if ok { 0 } else { -1 }
}

/// candhost 实际调用的入口：自建窗口 + 定位 + 画帧。
#[no_mangle]
pub unsafe extern "system" fn GpuShowFrame(
    x: i32, y: i32, w: i32, h: i32, balls: *const GpuBall, count: i32,
    hud: *const u16, face: *const u16, rad_face: *const u16,
) -> i32 {
    ensure_init();
    // 第 9 参数：FR_PRIVATE 私有注册字根字体（与 C++ GpuShowFrame 同职责）。
    // DWrite 系统集合在工厂创建时固定，注册后需要重建工厂才生效。
    static mut RAD_LOADED: bool = false;
    let rf = wide(rad_face);
    if !RAD_LOADED && rf.contains(".otf") {
        let w: Vec<u16> = rf.encode_utf16().chain(std::iter::once(0)).collect();
        let n = AddFontResourceExW(windows::core::PCWSTR(w.as_ptr()), FR_PRIVATE, None);
        log_event(&format!("AddFontResourceExW n={} rad_face={}", n, rf));
        if n > 0 { RAD_LOADED = true; }
    }
    if w <= 0 || h <= 0 { return -1; }
    let Some(hw) = ensure_window(w, h) else { return -1 };
    let Some(resized) = backend_for(hw, w, h) else { return -1 };
    let bs = to_balls(balls, count);
    let f = wide(face);
    let face_s = if f.is_empty() { "Microsoft YaHei UI" } else { &f };
    let hud_s = wide(hud);
    let hud_opt = if hud_s.is_empty() { None } else { Some((0.0, 0.0, hud_s)) };
    let ok = BACKEND.as_mut().unwrap().draw_balls(&bs, hud_opt, face_s);
    // 先画好完整帧再显示；隐藏态或尺寸变化帧必须补 SWP_SHOWWINDOW，
    // 位置未变且窗口已显示时跳过重复 SetWindowPos（与 C++ 定位缓存同职责）。
    // fix64：创建时窗口是隐藏的（见 ensure_window）；首帧必须画完再显示，
    // 且显示时位置要在 x/y、尺寸已由 SetWindowPos(backend_for) 设好，一次性 SWP_SHOWWINDOW。
    let need_show = !IsWindowVisible(hw).as_bool() || resized;
    let moved = x != LAST_X || y != LAST_Y;
    if need_show || moved {
        // fix64/77：每次都把窗口尺寸同步成当前帧的 w×h，杜绝「位置已更新、
        // 尺寸滞留旧值，而 DComp 交换链与新帧已按新尺寸画」导致的错位/重叠。
        let flags = SWP_NOACTIVATE.0 | SWP_NOZORDER.0
            | if need_show { SWP_SHOWWINDOW.0 } else { 0 };
        let _ = SetWindowPos(hw, Some(HWND_TOPMOST), x, y, w, h,
                             windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(flags));
        LAST_X = x;
        LAST_Y = y;
    }
    if need_show {
        if !FIRST_FRAME_DONE {
            // fix77：等 DWM 把已 Present 的完整帧合成落地，再解除 cloak；
            // 否则第一帧会以空窗/旧内容露出，随后新帧叠上来 → 首次打字候选重叠。
            use windows::Win32::Graphics::Dwm::DwmFlush;
            let _ = DwmFlush();
            set_cloak(hw, false);
            FIRST_FRAME_DONE = true;
            log_event("fix77: 首帧合成落地，解除 DWMWA_CLOAK");
        } else {
            // fix84：后续 hidden→show 不再 cloak/DwmFlush（首帧协议只用于防首次重叠），
            // 直接显示当前帧 —— 省掉每帧一次的 DWM 合成等待，首候选即按即显。
            log_event("fix84: 后续显示直通（不 cloak 不 DwmFlush）");
        }
    }
    log_event(&format!("GpuShowFrame @ {},{} {}x{} n={} rad_face={:?} ok={}",
                       x, y, w, h, bs.len(), wide(rad_face), ok));
    if ok { 0 } else { -1 }
}

#[no_mangle]
pub unsafe extern "system" fn GpuHideFrame() {
    if let Some(hw) = WND {
        // fix84：隐藏时不再 cloak（cloak+DwmFlush 只用于首次显示防重叠）。
        // 后续 hidden→show 不再等 DWM 合成，首候选即按即显（用户「按下字母后候选出来慢」）。
        let _ = ShowWindow(hw, SW_HIDE);
    }
}

#[no_mangle]
pub unsafe extern "system" fn GpuReleaseIdle() -> i32 {
    if let Some(hw) = WND {
        let _ = ShowWindow(hw, SW_HIDE);
        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hw);
    }
    WND = None;
    BACKEND = None;
    dcomp_backend::clear_rad_cache();   // 位图绑定旧 D2D 设备，必须随实例一起释放
    LAST_X = i32::MIN;
    LAST_Y = i32::MIN;
    FIRST_FRAME_DONE = false;           // fix84：窗口销毁后下次首次显示重新走首帧协议
    log_event("GpuReleaseIdle 已释放");
    0
}

#[no_mangle]
pub unsafe extern "system" fn GpuShutdown() {
    GpuReleaseIdle();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn abi_size_and_offsets() {
        // 32 位（i686）与 64 位（x86_64）同源编译，指针宽度不同：4 个 f32 偏移不变、
        // 3 个指针字段 4/8 字节，结构体 44/56 字节。两档都钉死，防跨位宽错位。
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<GpuBall>(), 56);
            assert_eq!(std::mem::offset_of!(GpuBall, text), 16);
            assert_eq!(std::mem::offset_of!(GpuBall, seq), 24);
            assert_eq!(std::mem::offset_of!(GpuBall, selected), 44);
            assert_eq!(std::mem::offset_of!(GpuBall, comment), 48);
        }
        #[cfg(target_pointer_width = "32")]
        {
            assert_eq!(std::mem::size_of::<GpuBall>(), 44);
            assert_eq!(std::mem::offset_of!(GpuBall, text), 16);
            assert_eq!(std::mem::offset_of!(GpuBall, seq), 20);
            assert_eq!(std::mem::offset_of!(GpuBall, selected), 36);
            assert_eq!(std::mem::offset_of!(GpuBall, comment), 40);
        }
        assert_eq!(std::mem::offset_of!(GpuBall, x0), 0);
        // r/g/b 紧跟 2 个指针字段（8 或 4 字节）之后：64 位 32、32 位 24
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::offset_of!(GpuBall, r), 32);
        #[cfg(target_pointer_width = "32")]
        assert_eq!(std::mem::offset_of!(GpuBall, r), 24);
    }
}
