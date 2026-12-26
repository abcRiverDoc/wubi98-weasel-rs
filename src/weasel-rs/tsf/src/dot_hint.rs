//! 插入点状态小圆点（2026-12-24 fix33 新增，fix34 修复可见性，fix35 默认常驻 + 三色实时刷新；
//! 借鉴 Yzime v2.1.0 `DotHint.ahk` 与 WindInput `status_display_mode` 思路，
//! **只学机制不抄代码**）。
//!
//! ## 做什么
//!
//! 在真实插入点下方画一个直径 9px 的圆点，颜色表示当前输入状态：
//! - 红 = 中文输入
//! - 蓝 = 英文输入（ascii_mode / Compartment 切到英文）
//! - 绿 = 大写锁定（CapsLock 亮）
//!
//! ## 怎么实现
//!
//! - 分层窗口（`WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`）+ `UpdateLayeredWindow`，
//!   32bpp 位图预乘 alpha 逐像素画抗锯齿圆（不依赖 GDI+）。
//! - **一个进程只建一个圆点窗口**：由全局 `State` 持有；TSF 真实输入路径
//!   `apply_response()` 把三级兜底定稿的可信坐标 `pt` 交给 `dot_hint::update()`。
//! - fix34 修复：fix33 把 update 放在**无调用者**的 `dispatch_key()` 且只靠
//!   `GetCaretPos`，导致圆点窗口从未创建、多数宿主也取不到系统插入符。
//! - fix35 修复：fix34 的 `CandidateWindow::hide()` 在「候选为空」时一并调
//!   `dot_hint::hide()` —— 英文模式、上屏后、CapsLock 切换都没有候选，导致蓝/绿
//!   从未显示、红点也只闪一下；且默认 Temp 2s 自隐。改为**默认 Always 常驻**：
//!   `hide()`（候选窗隐藏 / Shift 抬起）在常驻下不再收起圆点；仅 `on_deactivate()`
//!   （焦点离开宿主）收起，`on_activate()` 恢复。50ms 定时器实时读 `ASCII_STATE`
//!   与 `caps_lock_on()` 刷新三色，不依赖按键或候选。
//!
//! ## 开关与模式（默认 Always 常驻，2026-12-24 用户定案）
//!
//! 优先级：按应用规则 `HKCU\Software\Rime\Weasel\DotHintApps\<进程名>`（DWORD）
//! → 环境变量 `WEASEL_DOT_HINT` → 注册表 `HKCU\Software\Rime\Weasel\DotHint`（DWORD）
//! → 默认 Always（2）。
//! 取值：`0`/`off`/`false` = 关，`2`/`always` = 常驻（默认），`1`/`temp` = 临时（2s 自隐）。
//! `WEASEL_DOT_HINT_APPS=0` 可关闭按应用覆盖，仅用全局设置。

#![allow(non_snake_case)]

use std::ffi::c_void;

const DOT_BASE_PX: i32 = 9;
const GAP_PX: i32 = 1;
const TTL_MS: u32 = 2000;
/// 常驻圆点的空闲隐藏时间（fix42）：最后一次键盘活动后超过该毫秒数，
/// 圆点自动收起，避免「输入框早已离开/光标走了圆点还留在屏幕上」满屏罗盘。
const IDLE_HIDE_MS: u64 = 3000;
const TIMER_ID: usize = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DotColor {
    Cn = 0, // 红
    En = 1, // 蓝
    Caps = 2, // 绿
}

/// 由状态计算颜色：CapsLock 优先（与 Yzime 一致），其次 ascii_mode。
pub fn color_for(ascii: bool, caps: bool) -> DotColor {
    if caps {
        DotColor::Caps
    } else if ascii {
        DotColor::En
    } else {
        DotColor::Cn
    }
}

/// 圆点颜色（R,G,B）。红/蓝/绿，与状态语义对应。
fn rgb(c: DotColor) -> (u8, u8, u8) {
    match c {
        DotColor::Cn => (0xE5, 0x3E, 0x3E),
        DotColor::En => (0x2F, 0x7D, 0xF3),
        DotColor::Caps => (0x2E, 0xA8, 0x3A),
    }
}

/// 圆点显示模式：关闭 / 临时（TTL 自隐）/ 常驻（仅随焦点离开收起）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DotMode {
    Off,
    Temp,
    Always,
}

/// 解析模式串：0/off/false → 关，1/temp → 临时，2/always → 常驻。
/// 空串视为常驻（fix35 默认常驻后，旧版 `WEASEL_DOT_HINT=` 空值不再误降为临时）。
pub fn parse_dot_mode(s: &str) -> DotMode {
    match s.trim().to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "none" => DotMode::Off,
        "1" | "temp" | "temporary" => DotMode::Temp,
        _ => DotMode::Always,
    }
}

/// 当前方案简称（圆点下方展示，如 五 / 整 / 拼 / 形 / E）；由 TSF 的
/// `check_schema_change` 在状态响应里出现 `status.schema_id` 时更新。
static SCHEMA_LABEL: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// 方案 id → 简短展示名（圆点下方小标签；用户 2026-12-24 定案）。
pub fn short_schema_name(id: &str) -> String {
    match id {
        "wubi98_ci" => "五".to_string(),
        "wubi98s" => "整".to_string(),
        "luna_pinyin" => "拼".to_string(),
        "easy_en" => "E".to_string(),
        "wb_spelling" => "形".to_string(),
        other => other.chars().take(2).collect(),
    }
}

/// 同步当前方案（圆点下方简称）。变化时若圆点在显示就立即重画。
pub fn set_schema(id: &str) {
    let label = short_schema_name(id);
    if label.is_empty() {
        return;
    }
    let changed = {
        let mut g = SCHEMA_LABEL.lock().unwrap_or_else(|e| e.into_inner());
        if g.as_deref() == Some(label.as_str()) {
            false
        } else {
            *g = Some(label);
            true
        }
    };
    if changed {
        refresh_always();
    }
}

fn current_label() -> String {
    SCHEMA_LABEL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default()
}

/// 中英状态（进程级共享，供常驻圆点的 50ms 刷新定时器实时读颜色；
/// 由 TSF 的 `sync_ascii_mode` / `apply_response` / Shift 兜底统一写入）。
static ASCII_STATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 同步中英状态。常驻模式下若圆点已显示，立即按最新颜色重画。
pub fn set_ascii(ascii: bool) {
    ASCII_STATE.store(ascii, std::sync::atomic::Ordering::SeqCst);
    refresh_always();
}

fn global_mode() -> DotMode {
    static CACHE: std::sync::Mutex<Option<(DotMode, std::time::Instant)>> =
        std::sync::Mutex::new(None);
    let mut g = match CACHE.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    if let Some((v, t)) = *g {
        if t.elapsed() < std::time::Duration::from_secs(2) {
            return v;
        }
    }
    let v = if let Ok(s) = std::env::var("WEASEL_DOT_HINT") {
        parse_dot_mode(&s)
    } else {
        // 注册表未写时默认 Always（2，用户 2026-12-24 定案常驻）；写 0 关、1 临时。
        parse_dot_mode(&reg_dword(r"Software\Rime\Weasel", "DotHint").unwrap_or(2).to_string())
    };
    *g = Some((v, std::time::Instant::now()));
    v
}

/// 前台进程名（不含 .exe，小写）；注册表子键只允许安全字符。
fn foreground_process_name() -> Option<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let Ok(proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return None;
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            proc,
            PROCESS_NAME_FORMAT(0),
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(proc);
        if !ok || len == 0 || len as usize >= buf.len() {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        let name = path.rsplit(['\\', '/']).next()?;
        let name = name.strip_suffix(".exe").unwrap_or(name).to_ascii_lowercase();
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        {
            return None;
        }
        Some(name)
    }
}

/// 按应用独立覆盖（借鉴 WindInput `status_display_mode`）：
/// `HKCU\Software\Rime\Weasel\DotHintApps\<进程名>` DWORD 0/1/2；未配返回 None（跟随全局）。
fn app_mode() -> Option<DotMode> {
    if matches!(std::env::var("WEASEL_DOT_HINT_APPS").as_deref(), Ok("0")) {
        return None;
    }
    let name = foreground_process_name()?;
    let sub = format!(r"Software\Rime\Weasel\DotHintApps\{name}");
    reg_dword(&sub, "Mode").or_else(|| reg_dword(&sub, "")).map(|v| parse_dot_mode(&v.to_string()))
}

/// 当前生效模式：按应用规则优先，未配跟随全局。
pub fn mode() -> DotMode {
    app_mode().unwrap_or_else(global_mode)
}

/// 是否启用（**默认开启**：2026-12-24 用户定案；注册表/环境变量/按应用可关）。
pub fn enabled() -> bool {
    mode() != DotMode::Off
}

/// 是否应在 TTL 后自动隐藏（Always 模式不过期）。
pub fn expired_for_mode(last_update: Option<std::time::Instant>, m: DotMode) -> bool {
    if m == DotMode::Always {
        return false;
    }
    last_update
        .map(|t| t.elapsed().as_millis() as u32 > TTL_MS)
        .unwrap_or(true)
}

fn reg_dword(sub: &str, name: &str) -> Option<u32> {
    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(hkey: isize, sub: *const u16, opt: u32, sam: u32, out: *mut isize) -> i32;
        fn RegQueryValueExW(hkey: isize, name: *const u16, reserved: *mut u32, ty: *mut u32, data: *mut u8, len: *mut u32) -> i32;
        fn RegCloseKey(hkey: isize) -> i32;
    }
    let w = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    unsafe {
        let mut h: isize = 0;
        // HKEY_CURRENT_USER = 0x80000001 (sign-extended on x64)
        if RegOpenKeyExW(0x8000_0001u32 as i32 as isize, w(sub).as_ptr(), 0, 0x0001, &mut h) != 0 {
            return None;
        }
        let mut ty: u32 = 0;
        let mut data: u32 = 0;
        let mut len = 4u32;
        let rc = RegQueryValueExW(
            h,
            w(name).as_ptr(),
            std::ptr::null_mut(),
            &mut ty,
            &mut data as *mut u32 as *mut u8,
            &mut len,
        );
        RegCloseKey(h);
        if rc == 0 && ty == 4 && len == 4 {
            Some(data)
        } else {
            None
        }
    }
}

/// 圆点当前状态（进程级共享：TSF 按键回调线程与候选窗消息线程可能不同，
/// 用全局 Mutex 而不是 thread_local —— thread_local 在消息线程里看不到按键线程的
/// 状态，过期自隐就会失效）。
struct State {
    hwnd: isize,
    shown: bool,
    mode: DotMode,
    last_color: DotColor,
    last_x: i32,
    last_y: i32,
    last_caps: bool,
    /// 上次绘制时的方案简称（用于检测标签变化后重画）。
    last_label: String,
    /// 窗口像素尺寸（含下方标签）。
    win_w: i32,
    win_h: i32,
    last_update: Option<std::time::Instant>,
    /// 最近一次可信插入点（屏幕坐标）；常驻模式由此刷新颜色与保持显示。
    last_pt: Option<(i32, i32)>,
    size: i32,
    /// 本宿主是否处于 TSF 激活态；Deactivate 后置 false 阻止定时器把圆点
    /// 重新画到别的程序上，直到 Activate 或下一次 update 恢复。
    active: bool,
}

static STATE: std::sync::Mutex<Option<State>> = std::sync::Mutex::new(None);

fn lock_state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// 距离最后一次键盘活动是否已超过空闲阈值（fix47：与「当前是否显示」无关的
/// 墙上时钟判据）。旧代码把 `shown` 混进过期判据 —— 隐藏一次后判据立即变
/// false，`refresh_always()` 又把圆点重新画出来，形成 100ms 级「藏→显→藏」
/// 循环闪烁（用户反馈：小红点没有消失，还在不停闪）。
fn idle_elapsed(st: &State) -> bool {
    st.last_update
        .map(|t| t.elapsed().as_millis() as u64 > IDLE_HIDE_MS)
        .unwrap_or(true)
}

/// 圆点当前显示着且已空闲 → 需要收起（看门狗用；已隐藏时无需再调 ShowWindow）。
fn idle_expired(st: &State) -> bool {
    st.shown && idle_elapsed(st)
}

/// 后台看门狗：部分宿主的 TSF 线程没有消息泵，`WM_TIMER` 不触发；
/// 这里用独立线程每 150ms 检查空闲是否超时，超时即异步隐藏圆点窗口。
fn ensure_watchdog() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        std::thread::spawn(|| loop {
            std::thread::sleep(std::time::Duration::from_millis(150));
            let hwnd = {
                let g = lock_state();
                match g.as_ref() {
                    Some(st) if idle_expired(st) => Some(st.hwnd),
                    _ => None,
                }
            };
            if let Some(h) = hwnd {
                unsafe {
                    ShowWindowAsync(h, 0); // SW_HIDE
                }
                let mut g = lock_state();
                if let Some(st) = g.as_mut() {
                    if st.hwnd == h {
                        st.shown = false;
                    }
                }
            }
        });
    });
}

/// 任意按键活动：刷新空闲计时（避免正在输入时被看门狗误收）。
pub fn touch() {
    let mut g = lock_state();
    if let Some(st) = g.as_mut() {
        if st.active {
            st.last_update = Some(std::time::Instant::now());
        }
    }
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> isize;
}

#[link(name = "user32")]
extern "system" {
    fn SetLastError(err: u32);
    fn RegisterClassW(wc: *const WNDCLASSW) -> u16;
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: isize,
        menu: isize,
        inst: isize,
        param: *mut c_void,
    ) -> isize;
    fn DefWindowProcW(hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize;
    fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
    fn ShowWindowAsync(hwnd: isize, cmd: i32) -> i32;
    fn IsWindow(hwnd: isize) -> i32;
    fn DestroyWindow(hwnd: isize) -> i32;
    fn SetTimer(hwnd: isize, id: usize, ms: u32, proc: *const c_void) -> usize;
    fn KillTimer(hwnd: isize, id: usize) -> i32;
    fn SetWindowPos(
        hwnd: isize,
        after: isize,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        flags: u32,
    ) -> i32;
}

#[repr(C)]
struct WNDCLASSW {
    style: u32,
    lpfnWndProc: Option<unsafe extern "system" fn(isize, u32, usize, isize) -> isize>,
    cbClsExtra: i32,
    cbWndExtra: i32,
    hInstance: isize,
    hIcon: isize,
    hCursor: isize,
    hbrBackground: isize,
    lpszMenuName: *const u16,
    lpszClassName: *const u16,
}

#[repr(C)]
struct BITMAPINFOHEADER {
    biSize: u32,
    biWidth: i32,
    biHeight: i32,
    biPlanes: u16,
    biBitCount: u16,
    biCompression: u32,
    biSizeImage: u32,
    biXPelsPerMeter: i32,
    biYPelsPerMeter: i32,
    biClrUsed: u32,
    biClrImportant: u32,
}

#[repr(C)]
struct BLENDFUNCTION {
    BlendOp: u8,
    BlendFlags: u8,
    SourceConstantAlpha: u8,
    AlphaFormat: u8,
}

#[repr(C)]
struct POINT {
    x: i32,
    y: i32,
}

#[repr(C)]
struct SIZE {
    cx: i32,
    cy: i32,
}

#[link(name = "user32")]
extern "system" {
    fn UpdateLayeredWindow(
        hwnd: isize,
        hdc_dst: isize,
        ppt_dst: *const POINT,
        psize: *const SIZE,
        hdc_src: isize,
        ppt_src: *const POINT,
        cr_key: u32,
        pblend: *const BLENDFUNCTION,
        flags: u32,
    ) -> i32;
    fn GetDC(hwnd: isize) -> isize;
    fn ReleaseDC(hwnd: isize, hdc: isize) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateCompatibleDC(hdc: isize) -> isize;
    fn DeleteDC(hdc: isize) -> i32;
    fn CreateDIBSection(
        hdc: isize,
        bmi: *const BITMAPINFOHEADER,
        usage: u32,
        bits: *mut *mut c_void,
        section: isize,
        offset: u32,
    ) -> isize;
    fn SelectObject(hdc: isize, obj: isize) -> isize;
    fn DeleteObject(obj: isize) -> i32;
    fn CreateSolidBrush(color: u32) -> isize;
    fn GetStockObject(idx: i32) -> isize;
    fn CreateFontW(
        h: i32, w: i32, esc: i32, orient: i32, weight: i32,
        italic: u32, underline: u32, strike: u32, charset: u32,
        out_prec: u32, clip_prec: u32, quality: u32, pitch: u32, face: *const u16,
    ) -> isize;
    fn SetBkMode(hdc: isize, mode: i32) -> i32;
    fn SetTextColor(hdc: isize, color: u32) -> u32;
    fn DrawTextW(hdc: isize, text: *const u16, len: i32, rc: *mut RECT, fmt: u32) -> i32;
    fn RoundRect(hdc: isize, l: i32, t: i32, r: i32, b: i32, w: i32, h: i32) -> i32;
    fn GetTextExtentPoint32W(hdc: isize, text: *const u16, len: i32, sz: *mut SIZE) -> i32;
}

#[repr(C)]
struct RECT {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// 标签字体（px，逻辑值；实际按 DPI 缩放）。
const LABEL_BASE_PX: i32 = 10;
/// 标签与圆点的竖向间距（逻辑 px）。
const LABEL_GAP_PX: i32 = 1;

/// 圆点下方方案简称的像素尺寸：返回 (字体 px, pill 宽, pill 高)。
fn label_pill_size(label: &str, scale: f32) -> (i32, i32, i32) {
    let font_px = ((LABEL_BASE_PX as f32) * scale).round().max(9.0) as i32;
    let text_w = if label.is_empty() {
        0
    } else {
        unsafe {
            let dc = GetDC(0);
            if dc == 0 {
                0
            } else {
                let face: Vec<u16> = "Microsoft YaHei UI\0".encode_utf16().collect();
                let font = CreateFontW(
                    -font_px, 0, 0, 0, 700, 0, 0, 0, 1, 0, 0, 4, 0, face.as_ptr(),
                );
                let old = SelectObject(dc, font);
                let w: Vec<u16> = label.encode_utf16().collect();
                let mut sz = SIZE { cx: 0, cy: 0 };
                let _ = GetTextExtentPoint32W(dc, w.as_ptr(), w.len() as i32, &mut sz);
                SelectObject(dc, old);
                let _ = DeleteObject(font);
                ReleaseDC(0, dc);
                sz.cx.max(1)
            }
        }
    };
    let pad_x = ((4.0f32) * scale).round().max(3.0) as i32;
    let pad_y = ((2.0f32) * scale).round().max(1.0) as i32;
    (
        font_px,
        text_w + pad_x * 2,
        font_px + pad_y * 2,
    )
}

/// 把方案简称画到 `dst`（整窗 BGRA 预乘缓冲）的 (lx, ly) 处：
/// 深蓝黑圆角 pill + 白色粗体字。`pill_w × pill_h` 为标签区大小。
fn draw_label(
    dst: &mut [u8],
    win_w: i32,
    win_h: i32,
    lx: i32,
    ly: i32,
    label: &str,
    font_px: i32,
    pill_w: i32,
    pill_h: i32,
) {
    if label.is_empty() || pill_w <= 0 || pill_h <= 0 {
        return;
    }
    unsafe {
        let screen = GetDC(0);
        if screen == 0 {
            return;
        }
        let mem = CreateCompatibleDC(screen);
        if mem == 0 {
            ReleaseDC(0, screen);
            return;
        }
        let bmi = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: pill_w,
            biHeight: -pill_h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0,
            biSizeImage: (pill_w * pill_h * 4) as u32,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(mem, &bmi, 0, &mut bits, 0, 0);
        if hbmp == 0 || bits.is_null() {
            if hbmp != 0 {
                DeleteObject(hbmp);
            }
            DeleteDC(mem);
            ReleaseDC(0, screen);
            return;
        }
        let raw = std::slice::from_raw_parts_mut(
            bits as *mut u8,
            (pill_w * pill_h * 4) as usize,
        );
        raw.fill(0);
        let old = SelectObject(mem, hbmp);
        // 圆角深色底（#101A24，与托盘/提示同色系）。
        let brush = CreateSolidBrush(0x0024_1A10);
        let old_b = SelectObject(mem, brush);
        let old_p = SelectObject(mem, GetStockObject(8)); // NULL_PEN
        let _ = RoundRect(mem, 0, 0, pill_w, pill_h, pill_h, pill_h);
        SelectObject(mem, old_p);
        SelectObject(mem, old_b);
        let _ = DeleteObject(brush);
        // 白色粗体居中。
        let _ = SetBkMode(mem, 1); // TRANSPARENT
        SetTextColor(mem, 0x00FF_FFFF);
        let face: Vec<u16> = "Microsoft YaHei UI\0".encode_utf16().collect();
        let font = CreateFontW(
            -font_px, 0, 0, 0, 700, 0, 0, 0, 1, 0, 0, 4, 0, face.as_ptr(),
        );
        let old_f = SelectObject(mem, font);
        let mut wt: Vec<u16> = label.encode_utf16().collect();
        let n = wt.len() as i32;
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: pill_w,
            bottom: pill_h,
        };
        DrawTextW(mem, wt.as_mut_ptr(), n, &mut rc, 0x0001 | 0x0004 | 0x0020); // CENTER|VCENTER|SINGLELINE
        SelectObject(mem, old_f);
        let _ = DeleteObject(font);
        SelectObject(mem, old);
        // 拷入整窗缓冲：pill 内非纯黑像素视为不透明（预乘 alpha=255）。
        for y in 0..pill_h {
            let dy = ly + y;
            if dy < 0 || dy >= win_h {
                continue;
            }
            for x in 0..pill_w {
                let dx = lx + x;
                if dx < 0 || dx >= win_w {
                    continue;
                }
                let si = ((y * pill_w + x) * 4) as usize;
                let b = raw[si];
                let g = raw[si + 1];
                let r = raw[si + 2];
                if b == 0 && g == 0 && r == 0 {
                    continue;
                }
                let di = ((dy * win_w + dx) * 4) as usize;
                dst[di] = b;
                dst[di + 1] = g;
                dst[di + 2] = r;
                dst[di + 3] = 255;
            }
        }
        DeleteObject(hbmp);
        DeleteDC(mem);
        ReleaseDC(0, screen);
    }
}

/// 像素缩放（DPI）：读一次系统 DPI（96 → 1.0）。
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

/// 当前 CapsLock 是否开启（读键盘切换状态，不污染按键队列）。
fn caps_lock_on() -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn GetKeyState(vk: i32) -> i16;
    }
    // VK_CAPITAL = 0x14；GetKeyState 低 1 位是切换状态（1=开）。
    unsafe { (GetKeyState(0x14) & 1) != 0 }
}

/// 画一个抗锯齿实心圆到整窗 BGRA 预乘缓冲（在 (ox, oy) 处，size×size）。
fn draw_dot_at(buf: &mut [u8], win_w: i32, win_h: i32, ox: i32, oy: i32, size: i32, c: DotColor) {
    let (r, g, b) = rgb(c);
    let size_f = size as f32;
    let pad = 0.6f32;
    let rad = (size_f - 1.0) * 0.5 - pad;
    let cx = size_f * 0.5;
    let cy = size_f * 0.5;
    for y in 0..size {
        let dy_px = oy + y;
        if dy_px < 0 || dy_px >= win_h {
            continue;
        }
        for x in 0..size {
            let dx_px = ox + x;
            if dx_px < 0 || dx_px >= win_w {
                continue;
            }
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            // 1px 宽的覆盖过渡带：距离圆边越近越实。
            let cov = (rad - dist + 0.5).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let i = ((dy_px * win_w + dx_px) * 4) as usize;
            // 预乘 alpha：BGRA 顺序。
            buf[i] = (b as f32 * cov) as u8;
            buf[i + 1] = (g as f32 * cov) as u8;
            buf[i + 2] = (r as f32 * cov) as u8;
            buf[i + 3] = (255.0 * cov) as u8;
        }
    }
}

/// 圆点+下方方案简称的整体几何（窗口坐标 + 屏幕位置）。
struct Geo {
    win_w: i32,
    win_h: i32,
    dot_x: i32,
    label_x: i32,
    label_y: i32,
    font_px: i32,
    pill_w: i32,
    pill_h: i32,
    left: i32,
    top: i32,
}

fn geometry(pt: (i32, i32), dot_size: i32, label: &str) -> Geo {
    let scale = dpi_scale();
    let gap = ((GAP_PX as f32) * scale).round() as i32;
    let (font_px, pill_w, pill_h) = if label.is_empty() {
        (0, 0, 0)
    } else {
        label_pill_size(label, scale)
    };
    let win_w = dot_size.max(pill_w).max(1);
    let win_h = if label.is_empty() {
        dot_size
    } else {
        dot_size + ((LABEL_GAP_PX as f32) * scale).round() as i32 + pill_h
    };
    let dot_x = (win_w - dot_size) / 2;
    let label_x = (win_w - pill_w) / 2;
    let label_y = dot_size + ((LABEL_GAP_PX as f32) * scale).round() as i32;
    Geo {
        win_w,
        win_h,
        dot_x,
        label_x,
        label_y,
        font_px,
        pill_w,
        pill_h,
        // 圆点中心对准插入点 x，窗口顶边 = 插入点下方 gap。
        left: pt.0 - dot_x,
        top: pt.1 + gap,
    }
}

/// 画「圆点 + 下方方案简称」到已存在的分层窗口并置顶显示。
fn paint(hwnd: isize, dot_size: i32, c: DotColor, geo: &Geo, label: &str) -> bool {
    unsafe {
        let screen_dc = GetDC(0);
        if screen_dc == 0 {
            return false;
        }
        let mem = CreateCompatibleDC(screen_dc);
        if mem == 0 {
            ReleaseDC(0, screen_dc);
            return false;
        }
        let bmi = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: geo.win_w,
            biHeight: -geo.win_h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0, // BI_RGB
            biSizeImage: (geo.win_w * geo.win_h * 4) as u32,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(mem, &bmi, 0, &mut bits, 0, 0);
        let mut ok = false;
        if hbmp != 0 && !bits.is_null() {
            let buf = std::slice::from_raw_parts_mut(
                bits as *mut u8,
                (geo.win_w * geo.win_h * 4) as usize,
            );
            buf.fill(0);
            draw_dot_at(buf, geo.win_w, geo.win_h, geo.dot_x, 0, dot_size, c);
            draw_label(
                buf,
                geo.win_w,
                geo.win_h,
                geo.label_x,
                geo.label_y,
                label,
                geo.font_px,
                geo.pill_w,
                geo.pill_h,
            );
            let old = SelectObject(mem, hbmp);
            let pt_dst = POINT { x: geo.left, y: geo.top };
            let pt_src = POINT { x: 0, y: 0 };
            let sz = SIZE { cx: geo.win_w, cy: geo.win_h };
            let blend = BLENDFUNCTION {
                BlendOp: 0,      // AC_SRC_OVER
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: 1,  // AC_SRC_ALPHA
            };
            let r = UpdateLayeredWindow(
                hwnd,
                screen_dc,
                &pt_dst,
                &sz,
                mem,
                &pt_src,
                0,
                &blend,
                2, // ULW_ALPHA
            );
            // fix35 决定性修复：圆点窗口必须 HWND_TOPMOST（配合 SWP_NOACTIVATE 不抢焦点）。
            // 与候选窗同理：只靠 UpdateLayeredWindow / HWND_TOP 只在进程内置顶，
            // 跨进程会被宿主窗口（记事本/浏览器/微信）盖住 —— 用户看到的就是「圆点没成功」。
            // SWP_SHOWWINDOW 同时保证从 hide/SW_HIDE 状态恢复显示。
            // fix41：窗口尺寸随方案简称标签变化，这里显式给 x/y/cx/cy 同步尺寸。
            const HWND_TOPMOST: isize = -1;
            const SWP_NOACTIVATE: u32 = 0x0010;
            const SWP_SHOWWINDOW: u32 = 0x0040;
            let z = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                geo.left,
                geo.top,
                geo.win_w,
                geo.win_h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            ok = r != 0 && z != 0;
            SelectObject(mem, old);
            DeleteObject(hbmp);
        }
        DeleteDC(mem);
        ReleaseDC(0, screen_dc);
        ok
    }
}

unsafe extern "system" fn dot_wnd_proc(hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize {
    if msg == 0x0113 && wp == TIMER_ID {
        // WM_TIMER：Temp 模式过期自藏；Always 模式实时刷新三色（红/蓝/绿）
        // 并保证窗口保持显示。读 State 缓存的模式，避免每 50ms 查注册表。
        let (always, expired, idle) = {
            let g = lock_state();
            match g.as_ref() {
                Some(st) if st.hwnd == hwnd => (
                    st.mode == DotMode::Always && st.last_pt.is_some(),
                    st.shown && expired_for_mode(st.last_update, st.mode),
                    // fix47：用「墙上时钟空闲」而非「shown && 空闲」，否则隐藏后的
                    // 下一拍会走 refresh_always 重新显示，与隐藏交替闪烁。
                    idle_elapsed(st),
                ),
                _ => (false, false, false),
            }
        };
        if idle {
            hide_inner(false);
        } else if always {
            refresh_always();
        } else if expired {
            hide_inner(false);
        }
        return 0;
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// 常驻模式：按实时中英/CapsLock 状态刷新颜色，并确保窗口保持显示。
/// 英文/CapsLock 切换不产生候选、也不一定经过 `apply_response()`，
/// 所以由 50ms 定时器主动读 `ASCII_STATE` 与 `caps_lock_on()` 更新三色。
pub fn refresh_always() {
    let (hwnd, shown, pt, size, prev_color, prev_caps, prev_label, prev_win) = {
        let g = lock_state();
        match g.as_ref() {
            Some(st)
                if st.active
                    && st.mode == DotMode::Always
                    && st.last_pt.is_some()
                    && unsafe { IsWindow(st.hwnd) } != 0 =>
            {
                (
                    st.hwnd,
                    st.shown,
                    st.last_pt.unwrap(),
                    st.size,
                    st.last_color,
                    st.last_caps,
                    st.last_label.clone(),
                    (st.win_w, st.win_h),
                )
            }
            _ => return,
        }
    };
    {
        let g = lock_state();
        // fix47：空闲判据不再依赖 shown —— 已隐藏时同样保持「空闲」，
        // 不会每隔 100ms 被这里重新 paint 出来。
        if g.as_ref().map(idle_elapsed).unwrap_or(false) {
            drop(g);
            hide_inner(false);
            return;
        }
    }
    let label = current_label();
    let geo = geometry(pt, size, &label);
    // fix44：不再每次刷新都 SetWindowPos 置顶 —— 原实现每 50ms 对分层窗口
    // SetWindowPos(HWND_TOPMOST, SWP_SHOWWINDOW)，候选窗消失后圆点可见时
    // 表现为持续闪烁。置顶只在 paint() 真正重画（位置/颜色/标签变化）时做一次。
    let caps = caps_lock_on();
    let ascii = ASCII_STATE.load(std::sync::atomic::Ordering::SeqCst);
    let color = color_for(ascii, caps);
    let placed = (geo.left, geo.top) == (lock_state().as_ref().map(|s| (s.last_x, s.last_y)).unwrap_or((0, 0)));
    if shown
        && color == prev_color
        && caps == prev_caps
        && label == prev_label
        && placed
        && (geo.win_w, geo.win_h) == prev_win
    {
        return;
    }
    let ok = paint(hwnd, size, color, &geo, &label);
    let mut g = lock_state();
    if let Some(st) = g.as_mut() {
        if st.hwnd == hwnd {
            st.mode = DotMode::Always;
            st.last_color = color;
            st.last_x = geo.left;
            st.last_y = geo.top;
            st.last_caps = caps;
            st.last_label = label;
            st.win_w = geo.win_w;
            st.win_h = geo.win_h;
            if ok {
                st.shown = true;
            }
        }
    }
}

/// 焦点离开宿主（TSF Deactivate）：常驻圆点也收起，但保留 last_pt 供切回恢复。
pub fn on_deactivate() {
    if let Some(st) = lock_state().as_mut() {
        st.active = false;
    }
    hide_inner(true);
}

/// 焦点回到宿主（TSF Activate）：常驻模式按上次可信坐标立即恢复显示。
pub fn on_activate() {
    if let Some(st) = lock_state().as_mut() {
        st.active = true;
    }
    if mode() == DotMode::Always {
        refresh_always();
    }
}

fn ensure_window(size: i32) -> Option<isize> {
    let mut g = lock_state();
    if let Some(st) = g.as_ref() {
        if unsafe { IsWindow(st.hwnd) } != 0 {
            return Some(st.hwnd);
        }
        *g = None;
    }
    unsafe {
            let inst = GetModuleHandleW(std::ptr::null());
            let class_name: Vec<u16> = "WeaselRsDotHint\0".encode_utf16().collect();
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(dot_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: inst,
                hIcon: 0,
                hCursor: 0,
                hbrBackground: 0,
                lpszMenuName: std::ptr::null(),
                lpszClassName: class_name.as_ptr(),
            };
            // 进程内只注册一次类；重复注册（多次创建窗口）会返回失败但无所谓。
            SetLastError(0);
            RegisterClassW(&wc);
            // fix35：加 WS_EX_TOPMOST(0x0008)；去掉初始 WS_VISIBLE，
            // 由 paint() 的 SetWindowPos(HWND_TOPMOST, SWP_SHOWWINDOW) 统一显示，
            // 避免创建瞬间在 (0,0) 闪一下。
            let ex = 0x0008_0000u32 | 0x0800_0000u32 | 0x0000_0080u32 | 0x0000_0008u32; // LAYERED|NOACTIVATE|TOOLWINDOW|TOPMOST
            let style = 0x8000_0000u32; // WS_POPUP
            let hwnd = CreateWindowExW(
                ex,
                class_name.as_ptr(),
                std::ptr::null(),
                style,
                0,
                0,
                size,
                size,
                0,
                0,
                inst,
                std::ptr::null_mut(),
            );
            if hwnd == 0 {
                return None;
            }
            SetTimer(hwnd, TIMER_ID, 100, std::ptr::null());
            ensure_watchdog();
            *g = Some(State {
                hwnd,
                shown: false,
                mode: DotMode::Always,
                last_color: DotColor::Cn,
                last_x: 0,
                last_y: 0,
                last_caps: false,
                last_label: String::new(),
                win_w: size,
                win_h: size,
                last_update: None,
                last_pt: None,
                size,
                active: true,
            });
            Some(hwnd)
        }
}

fn hide_inner(clear: bool) {
    let mut g = lock_state();
    if let Some(st) = g.as_mut() {
        if st.shown || clear {
            unsafe {
                ShowWindow(st.hwnd, 0); // SW_HIDE
            }
            st.shown = false;
        }
        if clear {
            st.last_update = None;
        }
    }
}

/// 显示/更新圆点：放在插入点下方（pt 为插入点底边坐标，屏幕坐标）。
/// `ascii` = 当前是否英文模式；`caps` = CapsLock 是否开启。
///
/// 只在 `enabled()` 打开时有效；关闭时不做任何事（也不建窗口）。
pub fn update(pt: (i32, i32), ascii: bool, caps: bool) {
    let m = mode();
    if m == DotMode::Off {
        // 关闭开关后如果之前显示过，收掉。
        let shown = lock_state().as_ref().map(|st| st.shown).unwrap_or(false);
        if shown {
            hide_inner(true);
        }
        return;
    }
    ASCII_STATE.store(ascii, std::sync::atomic::Ordering::SeqCst);
    let scale = dpi_scale();
    let size = ((DOT_BASE_PX as f32) * scale).round().max(5.0) as i32;
    let caps = caps || caps_lock_on();
    let color = color_for(ascii, caps);
    let label = current_label();
    let geo = geometry(pt, size, &label);
    let (left, top) = (geo.left, geo.top);
    let Some(hwnd) = ensure_window(size) else {
        return;
    };
    // 位置/颜色/显示状态/模式/方案简称都没变就不重画（每键都在 update，重复 UpdateLayeredWindow 浪费）。
    let need = {
        let g = lock_state();
        g.as_ref()
            .map(|st| {
                !st.shown
                    || st.mode != m
                    || st.size != size
                    || st.last_color != color
                    || st.last_x != left
                    || st.last_y != top
                    || st.last_caps != caps
                    || st.last_label != label
                    || (st.win_w, st.win_h) != (geo.win_w, geo.win_h)
            })
            .unwrap_or(true)
    };
    if need {
        let ok = paint(hwnd, size, color, &geo, &label);
        let mut g = lock_state();
        if let Some(st) = g.as_mut() {
            st.mode = m;
            st.size = size;
            st.last_color = color;
            st.last_x = left;
            st.last_y = top;
            st.last_caps = caps;
            st.last_label = label;
            st.win_w = geo.win_w;
            st.win_h = geo.win_h;
            st.last_pt = Some(pt);
            if ok {
                st.shown = true;
            }
        }
    }
    if let Some(st) = lock_state().as_mut() {
        st.mode = m;
        st.last_pt = Some(pt);
        st.active = true;
        st.last_update = Some(std::time::Instant::now());
    }
}

/// 隐藏圆点（候选窗隐藏 / Shift 抬起等）。
/// **fix35：Always 常驻模式下这是 no-op** —— 英文模式、上屏后、CapsLock 切换
/// 都没有候选，候选窗隐藏会连带调用本函数，若照旧收起就永远看不到蓝/绿圆点、
/// 红点也只闪一下。常驻圆点只在 `on_deactivate()`（焦点离开宿主）时收起。
pub fn hide() {
    let always = lock_state()
        .as_ref()
        .map(|st| st.mode == DotMode::Always)
        .unwrap_or(false);
    if always {
        return;
    }
    hide_inner(true);
}

/// 由候选窗线程的 200ms 定时器调用：Temp 模式超过 TTL 自动隐藏；
/// Always 模式实时刷新三色。圆点自己的 50ms 定时器也负责同一件事，双保险。
pub fn tick(_now_ms: u64) -> bool {
    let (always, expired, idle) = {
        let g = lock_state();
        match g.as_ref() {
            Some(st) => (
                st.mode == DotMode::Always && st.last_pt.is_some(),
                st.shown && expired_for_mode(st.last_update, st.mode),
                // fix47：与 WM_TIMER 同源，用墙上时钟空闲判据。
                idle_elapsed(st),
            ),
            None => (false, false, false),
        }
    };
    if idle {
        hide_inner(false);
        return true;
    }
    if always {
        refresh_always();
        false
    } else if expired {
        hide_inner(false);
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_priority() {
        // CapsLock 最高优先
        assert!(matches!(color_for(false, true), DotColor::Caps));
        assert!(matches!(color_for(true, true), DotColor::Caps));
        // 然后 ascii_mode
        assert!(matches!(color_for(true, false), DotColor::En));
        assert!(matches!(color_for(false, false), DotColor::Cn));
    }

    #[test]
    fn draw_dot_has_alpha_and_color() {
        let size = 7;
        let mut buf = vec![0u8; (size * size * 4) as usize];
        draw_dot_at(&mut buf, size, size, 0, 0, size, DotColor::Cn);
        // 中心像素应该不透明、B/G 低 R 高（红点）。
        let c = ((size / 2 * size + size / 2) * 4) as usize;
        assert!(buf[c + 3] > 200, "center alpha {}", buf[c + 3]);
        assert!(buf[c + 2] > buf[c], "center should be red");
        // 四角必须全透明。
        assert_eq!(buf[3], 0);
        assert_eq!(buf[(size * size * 4 - 1) as usize], 0);
    }

    #[test]
    fn env_switch_parsing_shape() {
        // fix35：默认常驻；0/off/false 关，1/temp 临时（2s 自隐），其余（含空/2/always）常驻。
        assert_eq!(parse_dot_mode("0"), DotMode::Off);
        assert_eq!(parse_dot_mode(" FALSE "), DotMode::Off);
        assert_eq!(parse_dot_mode("off"), DotMode::Off);
        assert_eq!(parse_dot_mode("1"), DotMode::Temp);
        assert_eq!(parse_dot_mode("temp"), DotMode::Temp);
        assert_eq!(parse_dot_mode("2"), DotMode::Always);
        assert_eq!(parse_dot_mode(" ALWAYS "), DotMode::Always);
        assert_eq!(parse_dot_mode(""), DotMode::Always);
        assert!(DOT_BASE_PX >= 7);
    }

    #[test]
    fn short_schema_names() {
        assert_eq!(short_schema_name("wubi98_ci"), "五");
        assert_eq!(short_schema_name("wubi98s"), "整");
        assert_eq!(short_schema_name("luna_pinyin"), "拼");
        assert_eq!(short_schema_name("easy_en"), "E");
        assert_eq!(short_schema_name("wb_spelling"), "形");
        assert_eq!(short_schema_name("other_long_id"), "ot");
    }

    #[test]
    fn always_mode_never_expires() {
        assert!(!expired_for_mode(None, DotMode::Always));
        assert!(!expired_for_mode(Some(std::time::Instant::now()), DotMode::Always));
        assert!(expired_for_mode(None, DotMode::Temp));
        assert!(!expired_for_mode(Some(std::time::Instant::now()), DotMode::Temp));
    }

    /// fix47 回归：空闲判据必须是「墙上时钟」，隐藏之后仍然成立；
    /// 旧实现 idle_expired = shown && 空闲，隐藏后立即为 false，refresh_always
    /// 又把圆点画出来 → 100ms 级「藏→显→藏」闪烁。
    #[test]
    fn idle_elapsed_is_wall_clock_not_gated_by_shown() {
        fn st(shown: bool, last_update: Option<std::time::Instant>) -> State {
            State {
                hwnd: 0,
                shown,
                mode: DotMode::Always,
                last_color: DotColor::Cn,
                last_x: 0,
                last_y: 0,
                last_caps: false,
                last_label: String::new(),
                win_w: 9,
                win_h: 9,
                last_update,
                last_pt: Some((100, 100)),
                size: 9,
                active: true,
            }
        }
        let old = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_millis(IDLE_HIDE_MS + 300));
        if let Some(old) = old {
            // 显示 + 空闲：既过期，也应隐藏。
            assert!(idle_expired(&st(true, Some(old))));
            // 隐藏 + 仍空闲：空闲必须继续成立（修复核心）。
            assert!(idle_elapsed(&st(false, Some(old))), "隐藏后不得被判定为「不空闲」");
            // 旧判据在隐藏时为 false（即旧 bug 的触发条件）。
            assert!(!idle_expired(&st(false, Some(old))));
        }
        let now = std::time::Instant::now();
        assert!(!idle_elapsed(&st(true, Some(now))));
        assert!(!idle_expired(&st(true, Some(now))));
        // 从未记录按键活动 → 视为空闲（不显示）。
        assert!(idle_elapsed(&st(true, None)));
        assert!(!idle_expired(&st(false, None)));
    }
}
