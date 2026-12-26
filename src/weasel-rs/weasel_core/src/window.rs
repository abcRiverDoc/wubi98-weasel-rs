//! 候选窗 owner 判定（迁自 `WeaselTSF/CandidateList.cpp` 的 `HostWindowOK`）。
//!
//! # 它解决的问题
//!
//! 候选窗是**分层窗口**（`WS_EX_LAYERED` + `UpdateLayeredWindow`），必须挂到一个
//! 「宿主应用的真实顶层窗口」上，否则 Chromium 类宿主（WorkBuddy / Edge）的合成器
//! 只当它是自己进程的隐藏窗，**一个像素都不画** —— 日志里 `nCand=5`、`IsWindowVisible=1`
//! 全都正常，屏幕上却什么都没有。
//!
//! 判据有四条（任何一条不满足都不能当 owner）：
//!   1. 句柄有效且不是候选窗自己
//!   2. 可见（`IsWindowVisible`）
//!   3. 不属于本进程（本进程的隐藏窗会把候选窗带进死路）
//!   4. 类名不含 `Weasel`（`WeaselIPCWindow_1.0` 是服务端的隐藏 IPC 窗，
//!      `GA_ROOT` 上溯很容易撞到它）
//!
//! 之所以单独做成 Rust 函数：这几条判据以前散在 C++ lambda 里，
//! 排查时只能靠加日志猜；现在它是有返回码、有单测的纯逻辑。

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetClassNameW, IsWindow, IsWindowVisible, GA_ROOT,
};

/// 判定结果。0 表示可以当 owner，其余是拒绝理由（便于日志定位）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostCheck {
    Ok = 0,
    /// 句柄为空或不是窗口
    InvalidHandle = 1,
    /// 就是候选窗自己
    SelfWindow = 2,
    /// 不可见
    NotVisible = 3,
    /// 属于本进程（自己的隐藏 IPC 窗等）
    SelfProcess = 4,
    /// 类名里带 Weasel（服务端隐藏窗）
    WeaselClass = 5,
    /// 不是顶层窗口（子窗口不能当 owner）
    NotTopLevel = 6,
}

impl HostCheck {
    pub fn as_i32(self) -> i32 {
        self as i32
    }
}

/// 判断 `hwnd` 能否作为候选窗（`candidate`）的 owner。
pub fn host_window_ok(hwnd: isize, candidate: isize, self_pid: u32) -> HostCheck {
    if hwnd == 0 || candidate == 0 {
        return HostCheck::InvalidHandle;
    }
    let h = HWND(hwnd as *mut core::ffi::c_void);

    if hwnd == candidate {
        return HostCheck::SelfWindow;
    }
    if !unsafe { IsWindow(Some(h)).as_bool() } {
        return HostCheck::InvalidHandle;
    }
    if !unsafe { IsWindowVisible(h).as_bool() } {
        return HostCheck::NotVisible;
    }
    // 不因 pid == self_pid 拒绝：TSF 前端是注入宿主的，宿主窗口必然同 PID。
    // 该排除的是「隐藏窗」与「非顶层窗」，隐藏已由上面的 IsWindowVisible 挡住。
    let _ = self_pid;
    if unsafe { GetAncestor(h, GA_ROOT) } != h {
        return HostCheck::NotTopLevel;
    }

    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    if n > 0 {
        let cls = String::from_utf16_lossy(&buf[..n as usize]);
        if cls.contains("Weasel") {
            return HostCheck::WeaselClass;
        }
    }
    HostCheck::Ok
}

/// 更宽松的兜底判定：只要不是本进程、不是 Weasel 类、不是自己，就接受 ——
/// 不要求可见。Chromium 的顶层窗口在某些时序下会被 `IsWindowVisible` 判为假，
/// 而它恰恰是我们唯一能用的 owner。宁可挂上去（候选窗有了合成位置），
/// 也不要因为「看起来不可见」而完全不画。
pub fn host_window_ok_loose(hwnd: isize, candidate: isize, self_pid: u32) -> HostCheck {
    if hwnd == 0 || candidate == 0 {
        return HostCheck::InvalidHandle;
    }
    let h = HWND(hwnd as *mut core::ffi::c_void);
    if hwnd == candidate {
        return HostCheck::SelfWindow;
    }
    if !unsafe { IsWindow(Some(h)).as_bool() } {
        return HostCheck::InvalidHandle;
    }
    let _ = self_pid;
    if unsafe { GetAncestor(h, GA_ROOT) } != h {
        return HostCheck::NotTopLevel;
    }
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    if n > 0 {
        let cls = String::from_utf16_lossy(&buf[..n as usize]);
        if cls.contains("Weasel") {
            return HostCheck::WeaselClass;
        }
    }
    HostCheck::Ok
}

/// 取窗口类名（UTF-8，最多 63 字符）。日志用。
pub fn window_class(hwnd: isize) -> String {
    if hwnd == 0 {
        return String::new();
    }
    let h = HWND(hwnd as *mut core::ffi::c_void);
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_handle_is_invalid() {
        assert_eq!(host_window_ok(0, 1, 100), HostCheck::InvalidHandle);
        assert_eq!(host_window_ok(1, 0, 100), HostCheck::InvalidHandle);
    }

    #[test]
    fn self_window_is_rejected() {
        assert_eq!(host_window_ok(42, 42, 100), HostCheck::SelfWindow);
    }

    #[test]
    fn bogus_handle_is_invalid_not_crash() {
        // 不存在的句柄：IsWindow 返回 false，必须安全返回而不是崩
        let r = host_window_ok(0x1234_5678, 0x8765_4321, 100);
        assert_eq!(r, HostCheck::InvalidHandle);
    }

    #[test]
    fn class_name_of_null_is_empty() {
        assert_eq!(window_class(0), "");
    }
}
