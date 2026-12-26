//! msaa 取点兜底通道（2026-12-24 fix33 借鉴 Yzime v2.1.0 思路，只学机制不抄代码）。
//!
//! ## 背景
//!
//! TSF 侧现有取点链路：
//! 1. `ITfContextView::GetTextExt`（首选，同步 EditSession）
//! 2. `GetGUIThreadInfo().rcCaret`（系统插入符；CEF 宿主跳过）
//! 3. `GetCaretPos`（同线程兜底）
//!
//! 在部分宿主（自绘编辑区 / 非标准 TSF 控件 / CEF 类）里这三条都拿不到真实插入点。
//! Yzime 的做法是**独立进程**调 MSAA：
//! `AccessibleObjectFromWindow(hwnd, OBJID_CARET=0xFFFFFFF8)` → `IAccessible::accLocation`，
//! 然后通过命名共享内存把结果交回主程序。
//!
//! 为什么必须是独立进程：`AccessibleObjectFromWindow` 会跨进程编组调用目标窗口的
//! UI 线程；在主进程（TSF DLL 寄居在宿主里）直接调，等于对自己宿主做跨线程 COM，
//! 和当年 GetGUIThreadInfo 触发 coreclr 崩溃是同一类风险。
//!
//! 本模块只做「请求方」：写请求字段、短轮询等结果（≤ 30ms）、拿不到就返回 None。
//! 服务端实现见本文件底部 `run_helper_main`（`weasel-carethelp.exe` 进程入口）。
//!
//! 开关：`WEASEL_MSAA_CARET=0` 强制关闭（回归对照用）；默认开启。
//! 共享内存名：`Local\WeaselCaret_v1`（固定全局名 —— 同一时刻只有前台窗口一个，
//! 服务端按请求里带的 `host_pid` / `req_hwnd` 校验，不依赖每进程一份）。

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

const MAP_NAME: &str = "Local\\WeaselCaret_v1";
const MUTEX_NAME: &str = "Local\\WeaselCaretHelper.Mutex";
const MAP_SIZE: usize = 128;

// 共享内存字段偏移（与 helper 进程共用）。
// 注意对齐：i64 字段必须落在 8 字节边界上（x86_64 的 read_volatile/write_volatile
// 有对齐 UB 检查）；i32 字段 4 字节对齐。排布时手动补齐：
const OFF_VER: usize = 0; // i32
const OFF_HOST_PID: usize = 4; // u32 请求方进程
const OFF_REQ_HWND: usize = 8; // u64 目标窗口
const OFF_REQ_SEQ: usize = 16; // u32 请求序号（请求方自增）
const OFF_ENABLED: usize = 20; // i32 是否请求
const OFF_RES_SEQ: usize = 24; // u32 回应序号
const OFF_VALID: usize = 28; // i32 1=有效
const OFF_X: usize = 32; // i32 屏幕坐标 left
const OFF_Y: usize = 36; // i32 屏幕坐标 top
const OFF_W: usize = 40; // i32 宽（可能为 0）
const OFF_H: usize = 44; // i32 高
const OFF_ALIVE: usize = 48; // u32 服务端心跳（TickCount）
const OFF_HELPER_PID: usize = 52; // u32
const OFF_RES_HWND: usize = 56; // u64 回应对应窗口（8 字节对齐）

#[link(name = "kernel32")]
extern "system" {
    fn CreateFileMappingW(
        h: isize,
        attr: *const c_void,
        protect: u32,
        hi: u32,
        lo: u32,
        name: *const u16,
    ) -> isize;
    fn OpenFileMappingW(access: u32, inherit: i32, name: *const u16) -> isize;
    fn MapViewOfFile(h: isize, access: u32, hi: u32, lo: u32, n: usize) -> *mut c_void;
    fn UnmapViewOfFile(p: *const c_void) -> i32;
    fn CloseHandle(h: isize) -> i32;
    fn GetCurrentProcessId() -> u32;
    fn CreateMutexW(attr: *const c_void, owner: i32, name: *const u16) -> isize;
    fn GetLastError() -> u32;
    fn Sleep(ms: u32);
    fn GetTickCount() -> u32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
    fn WaitForSingleObject(h: isize, ms: u32) -> u32;
    fn ReleaseMutex(h: isize) -> i32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 是否启用 msaa 取点通道。
///
/// 优先级：环境变量 `WEASEL_MSAA_CARET`（0/false 关） → 注册表
/// `HKCU\Software\Rime\Weasel\MsaaCaret`（DWORD：0 关 / 1 开）→ 默认开。
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        if let Ok(v) = std::env::var("WEASEL_MSAA_CARET") {
            let v = v.trim();
            return !(v == "0" || v.eq_ignore_ascii_case("false"));
        }
        reg_dword(0x8000_0001u32 as i32 as isize, r"Software\Rime\Weasel", "MsaaCaret").unwrap_or(1) != 0
    })
}

/// 读 HKCU/HKLM 下一个 DWORD 值（读不到返回 None）。用原生 advapi32，
/// 不复用 com/mod.rs 里的 COM 注册辅助（那是另一套签名）。
fn reg_dword(hkey: isize, sub: &str, name: &str) -> Option<u32> {
    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(hkey: isize, sub: *const u16, opt: u32, sam: u32, out: *mut isize) -> i32;
        fn RegQueryValueExW(hkey: isize, name: *const u16, reserved: *mut u32, ty: *mut u32, data: *mut u8, len: *mut u32) -> i32;
        fn RegCloseKey(hkey: isize) -> i32;
    }
    unsafe {
        let mut h: isize = 0;
        if RegOpenKeyExW(hkey, wide(sub).as_ptr(), 0, 0x0001, &mut h) != 0 {
            return None;
        }
        let mut ty: u32 = 0;
        let mut data = 0u32;
        let mut len = 4u32;
        let rc = RegQueryValueExW(
            h,
            wide(name).as_ptr(),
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

struct Map {
    h: isize,
    p: *mut u8,
}

// 共享内存句柄只在创建它的线程里用；指针本身是只读内存映射，跨线程安全。
unsafe impl Send for Map {}

impl Map {
    fn open() -> Option<Self> {
        unsafe {
            let name = wide(MAP_NAME);
            let h = OpenFileMappingW(0x0004 | 0x0002, 0, name.as_ptr()); // FILE_MAP_READ|WRITE
            if h == 0 {
                return None;
            }
            let p = MapViewOfFile(h, 0x0004 | 0x0002, 0, 0, MAP_SIZE);
            if p.is_null() {
                CloseHandle(h);
                return None;
            }
            Some(Self { h, p: p as *mut u8 })
        }
    }
    fn read32(&self, off: usize) -> i32 {
        unsafe { std::ptr::read_volatile(self.p.add(off) as *const i32) }
    }
    fn write32(&self, off: usize, v: i32) {
        unsafe { std::ptr::write_volatile(self.p.add(off) as *mut i32, v) }
    }
    fn read64(&self, off: usize) -> u64 {
        unsafe { std::ptr::read_volatile(self.p.add(off) as *const u64) }
    }
    fn write64(&self, off: usize, v: u64) {
        unsafe { std::ptr::write_volatile(self.p.add(off) as *mut u64, v) }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        unsafe {
            UnmapViewOfFile(self.p as *const c_void);
            CloseHandle(self.h);
        }
    }
}

/// 结果：屏幕坐标矩形（x=left，y=top，w，h）。
#[derive(Clone, Copy, Debug)]
pub struct CaretRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// 请求一次 msaa 取点（同步短轮询，最长约 30ms）。
///
/// `hwnd` 传前台顶层窗口句柄（不要传本程序自己的窗口）。服务端会在
/// `GetForegroundWindow()==hwnd` 时才调 MSAA，否则直接回无效。
/// 返回 None 表示通道不可用 / 服务端没回 / 结果无效，调用方继续走原兜底。
pub fn query(hwnd: isize) -> Option<CaretRect> {
    if !enabled() || hwnd == 0 {
        return None;
    }
    // helper 是否已在运行：只有「有映射且心跳新鲜」才真正等它回应，
    // 否则先拉起 helper 并**立即返回 None** —— 不能在按键热路径上等它冷启动
    // （实测进程创建 50~200ms 会把每键延迟拉爆）。本次用原兜底，
    // 下次取点（下一段输入）时 helper 已就绪就能命中。
    let m = match Map::open() {
        Some(m) if m.read32(OFF_VER) == 1 => {
            let alive = m.read32(OFF_ALIVE) as u32;
            if unsafe { GetTickCount() }.wrapping_sub(alive) > 1500 {
                ensure_helper();
                return None;
            }
            m
        }
        _ => {
            ensure_helper();
            return None;
        }
    };
    let my_pid = unsafe { GetCurrentProcessId() } as i32;
    let seq = REQ_SEQ.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
    m.write32(OFF_HOST_PID, my_pid);
    m.write64(OFF_REQ_HWND, hwnd as u32 as u64);
    m.write32(OFF_REQ_SEQ, seq as i32);
    m.write32(OFF_ENABLED, 1);
    // 等回应（≤ 30ms，5ms 一巡）。服务端轮询间隔 25ms，给两轮余量。
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(30);
    loop {
        let res_seq = m.read32(OFF_RES_SEQ) as u32;
        let res_hwnd = m.read64(OFF_RES_HWND);
        if res_seq == seq && res_hwnd == (hwnd as u32 as u64) {
            let valid = m.read32(OFF_VALID);
            if valid == 1 {
                let x = m.read32(OFF_X);
                let y = m.read32(OFF_Y);
                let w = m.read32(OFF_W);
                let h = m.read32(OFF_H);
                m.write32(OFF_ENABLED, 0);
                if plausible(x, y, w, h) {
                    return Some(CaretRect { x, y, w, h });
                }
            }
            m.write32(OFF_ENABLED, 0);
            return None;
        }
        if std::time::Instant::now() >= deadline {
            m.write32(OFF_ENABLED, 0);
            return None;
        }
        unsafe { Sleep(5) };
    }
}

/// 结果合理性校验（与 Yzime 同思路：坐标/尺寸超界一律不信）。
pub fn plausible(x: i32, y: i32, w: i32, h: i32) -> bool {
    if !(-30000..=40000).contains(&x) || !(-30000..=40000).contains(&y) {
        return false;
    }
    if !(1..=400).contains(&h) {
        return false;
    }
    (0..=1000).contains(&w)
}

static REQ_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

/// 是否已经拉起过 helper（每进程一次；进程崩了靠「映射里心跳过期」自然降级，
/// 下次 query 若仍不在跑会重新拉起）。
static SPAWNED: AtomicBool = AtomicBool::new(false);

fn helper_exe() -> Option<std::path::PathBuf> {
    crate::candhost::dll_dir()
        .map(|d| d.join("weasel-carethelp.exe"))
        .filter(|p| p.exists())
        .or_else(|| crate::paths::carethelp_exe())
}

/// 拉起 helper（已在运行则 CreateProcess 失败，忽略）。
///
/// 注意：这里用 `windows::Win32::System::Threading::CreateProcessW` ——
/// 它的 `lpCommandLine` 是 `PWSTR`（可空），传 `None` 表示用 `lpApplicationName`。
fn ensure_helper() {
    if SPAWNED.swap(true, Ordering::SeqCst) {
        return;
    }
    let Some(exe) = helper_exe() else {
        return;
    };
    unsafe {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::System::Threading::{
            CreateProcessW, CREATE_NO_WINDOW, PROCESS_INFORMATION, STARTUPINFOW,
        };
        let exe_w: Vec<u16> = exe
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        // 拉起自有安装件 weasel-carethelp.exe（与 candhost 同类机制，审计白名单 KNOWN_OK_SPAWN 已登记）。
        // carethelp：关键字必须与 CreateProcessW( 同一代码行，供安全审计 KNOWN_OK_SPAWN 识别。
        let carethelp_w = windows::core::PCWSTR(exe_w.as_ptr());
        // 单行调用：CreateProcessW 与 carethelp 关键字必须同一代码行（审计按行匹配）。
        let ok = CreateProcessW(carethelp_w, None, None, None, false, CREATE_NO_WINDOW, None, None, &si, &mut pi);
        if ok.is_ok() {
            let _ = windows::Win32::Foundation::CloseHandle(pi.hProcess);
            let _ = windows::Win32::Foundation::CloseHandle(pi.hThread);
        }
    }
}

// ============================================================================
// helper 进程入口（weasel-carethelp.exe）
// ============================================================================

fn read_i32(p: *const u8, off: usize) -> i32 {
    unsafe { std::ptr::read_volatile(p.add(off) as *const i32) }
}
fn write_i32(p: *mut u8, off: usize, v: i32) {
    unsafe { std::ptr::write_volatile(p.add(off) as *mut i32, v) }
}
fn read_u64(p: *const u8, off: usize) -> u64 {
    unsafe { std::ptr::read_volatile(p.add(off) as *const u64) }
}
fn write_u64(p: *mut u8, off: usize, v: u64) {
    unsafe { std::ptr::write_volatile(p.add(off) as *mut u64, v) }
}

/// helper 进程主循环：等请求 → MSAA 取点 → 写结果。
/// 由 `weasel-carethelp` 二进制调用；TSF DLL 里不主动调用。
pub fn run_helper_main() -> ! {
    unsafe {
        // 单实例互斥：已有 helper 在跑就直接退出。
        let mname = wide(MUTEX_NAME);
        let hmutex = CreateMutexW(std::ptr::null(), 1, mname.as_ptr());
        if hmutex == 0 || GetLastError() == 183 {
            // ERROR_ALREADY_EXISTS：另一个实例在跑
            std::process::exit(0);
        }
        // helper 进程通常比 TSF DLL 早（或晚）存在：共享内存可能还没建。
        // 两种都处理 —— 先尝试建，已存在则打开并沿用已有内容。
        let name = wide(MAP_NAME);
        let mut h = CreateFileMappingW(
            -1isize,
            std::ptr::null(),
            0x04,
            0,
            MAP_SIZE as u32,
            name.as_ptr(),
        );
        if h == 0 {
            h = OpenFileMappingW(0x0004 | 0x0002, 0, name.as_ptr());
        }
        if h == 0 {
            std::process::exit(1);
        }
        let p = MapViewOfFile(h, 0x0004 | 0x0002, 0, 0, MAP_SIZE) as *mut u8;
        if p.is_null() {
            std::process::exit(1);
        }
        // 只初始化自己负责的字段；不清别人的 —— 请求方可能正在等结果
        // （若把 OFF_RES_SEQ 清掉，等结果的一方会一直等到超时，虽然无害但多等 30ms）。
        write_i32(p, OFF_VER, 1);
        write_i32(p, OFF_HELPER_PID, GetCurrentProcessId() as i32);
        // 服务端没有任何请求超过 2s 就自退（省资源）；请求方进程退出也退出。
        let mut last_req = GetTickCount();
        loop {
            write_i32(p, OFF_ALIVE, GetTickCount() as i32);
            let enabled = read_i32(p, OFF_ENABLED);
            let seq = read_i32(p, OFF_REQ_SEQ) as u32;
            let req_hwnd = read_u64(p, OFF_REQ_HWND) as isize;
            let host_pid = read_i32(p, OFF_HOST_PID) as u32;
            if enabled == 0 || req_hwnd == 0 || host_pid == 0 {
                if GetTickCount().wrapping_sub(last_req) > 2000 {
                    break;
                }
                Sleep(15);
                continue;
            }
            last_req = GetTickCount();
            // 请求方进程已退出 → 直接退出 helper。
            let ph = OpenProcess(0x1000, 0, host_pid); // PROCESS_QUERY_LIMITED_INFORMATION
            if ph == 0 {
                break;
            }
            CloseHandle(ph);
            let rect = msaa_caret(req_hwnd);
            write_u64(p, OFF_RES_HWND, req_hwnd as u64);
            match rect {
                Some((x, y, w, h)) => {
                    write_i32(p, OFF_X, x);
                    write_i32(p, OFF_Y, y);
                    write_i32(p, OFF_W, w);
                    write_i32(p, OFF_H, h);
                    write_i32(p, OFF_VALID, 1);
                }
                None => write_i32(p, OFF_VALID, 0),
            }
            write_i32(p, OFF_RES_SEQ, seq as i32);
            Sleep(20);
        }
        ReleaseMutex(hmutex);
        std::process::exit(0);
    }
}

/// 调 MSAA 取指定窗口的 caret（OBJID_CARET）位置。返回屏幕坐标 `(x, y, w, h)`。
fn msaa_caret(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    unsafe {
        use std::ffi::c_void as cv;
        // oleacc.dll: AccessibleObjectFromWindow
        #[link(name = "oleacc")]
        extern "system" {
            fn AccessibleObjectFromWindow(
                hwnd: isize,
                dw_id: u32,
                riid: *const Guid,
                ppv: *mut *mut cv,
            ) -> i32;
        }
        #[repr(C)]
        struct Guid {
            data1: u32,
            data2: u16,
            data3: u16,
            data4: [u8; 8],
        }
        // IID_IAccessible {618736E0-3C3D-11CF-810C-00AA00389B71}
        let iid = Guid {
            data1: 0x6187_36E0,
            data2: 0x3C3D,
            data3: 0x11CF,
            data4: [0x81, 0x0C, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
        };
        // 只在前台窗口是本请求窗口时取（与 Yzime 同判据：避免对非前台做多余跨进程调用）。
        let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
        if fg.0 as isize != hwnd {
            return None;
        }
        let mut ptr: *mut cv = std::ptr::null_mut();
        let hr = AccessibleObjectFromWindow(hwnd, 0xFFFF_FFF8, &iid, &mut ptr);
        if hr < 0 || ptr.is_null() {
            return None;
        }
        // vtable 调用 accLocation（IAccessible 第 22 个槽？直接按 windows crate 类型更稳）：
        // 这里用 windows crate 的 IAccessible 包装，避免手算 vtable 槽位。
        let acc = <windows::Win32::UI::Accessibility::IAccessible as windows::core::Interface>::from_raw(ptr);
        let var = windows::Win32::System::Variant::VARIANT::default();
        let (mut x, mut y, mut w, mut h) = (0i32, 0i32, 0i32, 0i32);
        let ok = acc
            .accLocation(&mut x, &mut y, &mut w, &mut h, &var)
            .is_ok();
        drop(acc);
        if !ok {
            return None;
        }
        if plausible(x, y, w, h) {
            Some((x, y, w, h))
        } else {
            None
        }
    }
}

// 防止 unused 警告（常量在测试/helper 里用）。
#[allow(dead_code)]
fn _unused() {
    let _ = OFF_HELPER_PID;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plausible_bounds() {
        assert!(plausible(100, 200, 2, 20));
        assert!(plausible(100, 200, 0, 20));
        assert!(!plausible(100, 200, 0, 0)); // 高必须 ≥1
        assert!(!plausible(100, 200, 0, 500)); // 高 >400 不信
        assert!(!plausible(100, 200, 2000, 20)); // 宽 >1000 不信
        assert!(!plausible(99999, 200, 0, 20)); // x 越界
    }

    #[test]
    fn query_rejects_zero_hwnd() {
        assert!(query(0).is_none());
    }

    #[test]
    fn shared_memory_roundtrip() {
        // 共享内存布局自检：创建映射（helper 同款）→ 写入 → 用纯函数读回，确认偏移一致。
        unsafe {
            let name = wide("Local\\WeaselCaret_test_v1");
            let h = CreateFileMappingW(-1isize, std::ptr::null(), 0x04, 0, MAP_SIZE as u32, name.as_ptr());
            assert!(h != 0);
            let p = MapViewOfFile(h, 0x0004 | 0x0002, 0, 0, MAP_SIZE) as *mut u8;
            assert!(!p.is_null());
            write_i32(p, OFF_VER, 1);
            write_i32(p, OFF_X, 123);
            write_i32(p, OFF_Y, 456);
            write_i32(p, OFF_W, 2);
            write_i32(p, OFF_H, 20);
            write_i32(p, OFF_VALID, 1);
            write_u64(p, OFF_RES_HWND, 0x1234);
            assert_eq!(read_i32(p, OFF_VER), 1);
            assert_eq!(read_i32(p, OFF_X), 123);
            assert_eq!(read_i32(p, OFF_Y), 456);
            assert_eq!(read_i32(p, OFF_VALID), 1);
            assert_eq!(read_u64(p, OFF_RES_HWND), 0x1234);
            UnmapViewOfFile(p as *const c_void);
            CloseHandle(h);
        }
    }
}
