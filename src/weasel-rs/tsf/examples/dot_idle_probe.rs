//! fix47 回归探针：常驻圆点在停止输入 3 秒后必须「真正隐藏且不再反复显示」。
//!
//! 复现场景：fix42 引入空闲自隐，但 `idle_expired()` 把 `shown` 混进判据 ——
//! 隐藏后判据立刻变 false，refresh_always() 随即将圆点重新画出来，
//! 形成 100ms 级「藏→显→藏」闪烁（用户反馈：小红点没有消失，还在不停闪）。
//! 本探针要求：3s 后隐藏且不再翻转；任意新按键（touch+update）可恢复显示。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct Msg {
    hwnd: isize,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    x: i32,
    y: i32,
}

#[link(name = "user32")]
extern "system" {
    fn EnumWindows(cb: unsafe extern "system" fn(isize, isize) -> i32, lp: isize) -> i32;
    fn GetClassNameW(h: isize, buf: *mut u16, n: i32) -> i32;
    fn GetWindowThreadProcessId(h: isize, pid: *mut u32) -> u32;
    fn IsWindowVisible(h: isize) -> i32;
    fn GetWindowRect(h: isize, rc: *mut Rect) -> i32;
    fn PeekMessageW(m: *mut Msg, hwnd: isize, min: u32, max: u32, remove: u32) -> i32;
    fn TranslateMessage(m: *const Msg) -> i32;
    fn DispatchMessageW(m: *const Msg) -> isize;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcessId() -> u32;
}

fn find_dot_window() -> Option<isize> {
    unsafe extern "system" fn cb(h: isize, lp: isize) -> i32 {
        let mut cls = [0u16; 64];
        let n = GetClassNameW(h, cls.as_mut_ptr(), 64).max(0) as usize;
        let name = String::from_utf16_lossy(&cls[..n.min(64)]);
        if name == "WeaselRsDotHint" {
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, &mut pid);
            if pid == GetCurrentProcessId() {
                unsafe { *(lp as *mut isize) = h };
            }
        }
        1
    }
    let mut out: isize = 0;
    unsafe {
        EnumWindows(cb, &mut out as *mut isize as isize);
    }
    if out != 0 { Some(out) } else { None }
}

fn main() {
    // 固定为常驻模式，避免宿主环境变量/注册表干扰。
    std::env::set_var("WEASEL_DOT_HINT", "2");
    let done = std::sync::Arc::new(AtomicBool::new(false));
    let start = Instant::now();
    // 模拟一次输入：显示红点。
    weasel_tsf_rs::dot_hint::update((700, 300), false, false);
    std::thread::sleep(Duration::from_millis(250));
    let Some(hwnd) = find_dot_window() else {
        println!("FAIL: 找不到 WeaselRsDotHint 圆点窗口");
        std::process::exit(1);
    };
    let mut rc = Rect { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe {
        GetWindowRect(hwnd, &mut rc);
    }
    let visible0 = unsafe { IsWindowVisible(hwnd) != 0 };
    println!(
        "圆点窗口 hwnd={hwnd:#x} rect=({},{},{},{}) 初始可见={visible0}",
        rc.left, rc.top, rc.right, rc.bottom
    );

    let done2 = std::sync::Arc::clone(&done);
    let sampler = std::thread::spawn(move || {
        let t0 = Instant::now();
        let mut last = unsafe { IsWindowVisible(hwnd) != 0 };
        let mut flips = 0usize;
        let mut hidden_at: Option<f64> = None;
        let mut late_flips = 0usize;
        while t0.elapsed() < Duration::from_millis(5200) {
            let vis = unsafe { IsWindowVisible(hwnd) != 0 };
            if vis != last {
                let t = t0.elapsed().as_secs_f64();
                println!("{t:5.2}s visible={vis}");
                flips += 1;
                if !vis && hidden_at.is_none() {
                    hidden_at = Some(t);
                } else if hidden_at.is_some() {
                    late_flips += 1;
                }
                last = vis;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let hidden_final = !last;
        // 再按一次键：圆点应能恢复正常显示。
        weasel_tsf_rs::dot_hint::touch();
        weasel_tsf_rs::dot_hint::update((700, 300), false, false);
        std::thread::sleep(Duration::from_millis(200));
        let recovered = unsafe { IsWindowVisible(hwnd) != 0 };
        println!(
            "统计: flips={flips} hidden_at={:?} late_flips={late_flips} 最终隐藏={hidden_final} 按键后恢复={recovered}",
            hidden_at.map(|t| (t * 100.0).round() / 100.0)
        );
        let ok = hidden_at.is_some() && late_flips == 0 && hidden_final && recovered;
        println!("RESULT: {}", if ok { "PASS" } else { "FAIL" });
        done2.store(true, Ordering::SeqCst);
        ok
    });

    // 主线程跑消息泵：让圆点窗口的 WM_TIMER / 看门狗路径都真实执行。
    unsafe {
        let mut msg: Msg = std::mem::zeroed();
        while !done.load(Ordering::SeqCst) {
            while PeekMessageW(&mut msg, 0, 0, 0, 1) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let ok = sampler.join().unwrap_or(false);
    println!("总耗时 {:.2}s", start.elapsed().as_secs_f64());
    std::process::exit(if ok { 0 } else { 1 });
}
