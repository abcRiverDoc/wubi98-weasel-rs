//! 候选窗常驻渲染进程的客户端（2026-11-28）
//!
//! 借鉴 OpenIme1126_win 的形态：TSF 前端只把「候选数据 + 光标位置」写进共享内存，
//! 真正的 D2D/DComp 渲染交给独立进程 `candhost64.exe` / `candhost32.exe`。
//!
//! 开关：**默认启用**独立渲染进程；`WEASEL_CAND_HOST=0` 强制回退进程内渲染（对照用）。
//! （2026-12-01 更正：旧注释写"=1 才启用、默认进程内"是过期描述，实际代码 `Err(_) => true` 默认启用。）
//!
//! 为什么值得做：
//! * 宿主进程内不再创建 D2D/DComp 资源 → 「GDI 分层窗 + D2D 窗同时显示」这类问题从架构上消失
//! * 渲染进程崩溃不拖累输入法宿主
//!
//! 代价：多一个常驻进程（约 20~40MB）、跨进程传数据（定长数组，无指针）。

#![allow(non_snake_case)]

use std::cell::RefCell;
use std::ffi::c_void;

pub const MAX_BALLS: usize = 16;
// **v2（2026-11-28 10:45）**：magic 与共享内存名字一起升版。
// v1 是「写完就 SetEvent、不管对方画没画」，漏一次事件就整条候选窗不出现；
// v2 加了 ack_seq（渲染端画完回写）与 host_pid（渲染端据前端存活判断收摊）。
const MAGIC: u32 = 0x5742_4333; // 'WBC3'
const CMD_SHOW: i32 = 1;
const CMD_HIDE: i32 = 2;

/// 等渲染端回执的最长时间。
///
/// 首帧要建 D3D 设备 + 首个 swapchain（实测 150~170ms），所以首帧单独放宽；
/// 之后稳态一帧只有几毫秒，60ms 足够，超时就判定这条通道不可靠。
const ACK_TIMEOUT_FIRST_MS: u32 = 900;
const ACK_TIMEOUT_MS: u32 = 60;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct BallSM {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub selected: i32,
    pub text: [u16; 64],
    pub seq: [u16; 8],
    pub comment: [u16; 512],
}

impl Default for BallSM {
    fn default() -> Self {
        Self {
            x0: 0.0,
            y0: 0.0,
            x1: 0.0,
            y1: 0.0,
            r: 0.0,
            g: 0.0,
            b: 0.0,
            selected: 0,
            text: [0; 64],
            seq: [0; 8],
            comment: [0; 512],
        }
    }
}

#[repr(C)]
pub struct CandSM {
    pub magic: u32,
    pub ready: i32,
    pub seq: u32,
    /// 渲染端**画完之后**回写本帧 seq；前端等它才认为这一帧真的上屏了。
    pub ack_seq: u32,
    pub cmd: i32,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub count: i32,
    /// 前端进程 pid：渲染端据此判断前端是否已经退出，退出就自己收摊。
    pub host_pid: u32,
    pub hud: [u16; 128],
    pub face: [u16; 64],
    pub balls: [BallSM; MAX_BALLS],
    /// fix69：会话归属（前端 host pid；通道名 v3 已按 pid 隔离，这里显式带在帧上）。
    pub session_id: u32,
    /// fix69：隐藏/显示代际；隐藏时在同一写锁内递增，渲染端拒绝过期回调帧。
    pub generation: u32,
}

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
    fn MapViewOfFile(h: isize, access: u32, hi: u32, lo: u32, n: usize) -> *mut c_void;
    fn CreateEventW(attr: *const c_void, manual: i32, init: i32, name: *const u16) -> isize;
    fn SetEvent(h: isize) -> i32;
    fn CloseHandle(h: isize) -> i32;
    fn GetCurrentProcessId() -> u32;
}

// fix79：wide 统一走 weasel_core::util。
use weasel_core::util::wide;

fn copy_wide(dst: &mut [u16], src: &str) {
    dst.fill(0);
    for (i, u) in src.encode_utf16().take(dst.len().saturating_sub(1)).enumerate() {
        dst[i] = u;
    }
}

struct Host {
    map: isize,
    sm: *mut CandSM,
    ev: isize,
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
}

/// 是否启用「独立渲染进程」。
pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        // **只走 64 位**（2026-11-28 08:44 用户定案）：32 位宿主一律回退进程内渲染，
        // 免得两套渲染进程并存、日志与视觉不一致。
        // 2026-11-30 希沃例外：32 位 CEF/.NET 宿主（EasiNote）里进程内绘制会崩 coreclr
        // （dump 栈 coreclr→d3d11/dwmapi→weasel_rs32），且高 DPI 下球被画到屏幕外。
        // 借鉴 hkm-a/shurufa「候选窗迁出宿主进程」+ weasel WeaselServer 同款模型：
        // 让这类宿主走 candhost64.exe 独立渲染进程（位数无关，系统本身是 64 位），
        // 进程内不再建 D2D/DWM 资源 → 崩溃面与 DPI 问题从架构上消失。
        let cef_host = {
            let name = std::env::current_exe()
                .ok()
                .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_lowercase()))
                .unwrap_or_default();
            matches!(name.as_str(), "easinote" | "easinote5" | "easinote_5")
        };
        if !cfg!(target_arch = "x86_64") && !cef_host {
            return false;
        }
        // **2026-11-28 11:00 恢复默认开启**。
        // 阻塞点已定位并修掉：`ensure_process` 原来用 `WinExec`，调用之后本进程的
        // `thread::sleep` 永不返回（自测里卡在 tick 0）。换成
        // `CreateProcessW` + `bInheritHandles=FALSE` 后，自测 5/5 帧全部拿到 ack
        // （首帧 136ms 建 D3D 设备，之后 9~15ms）。
        // 想强制走进程内渲染：`WEASEL_CAND_HOST=0`。
        match std::env::var("WEASEL_CAND_HOST") {
            Ok(v) => {
                let v = v.trim();
                !(v == "0" || v.eq_ignore_ascii_case("false"))
            }
            Err(_) => true,
        }
    })
}

/// 通道健康度：一旦确认不可靠（连续超时 / 映射失败），本进程内就永久回退，
/// 不再每次 show 都白等几十毫秒。
static UNHEALTHY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 连续几次等不到 ack 才判定通道不可靠。
/// 冷启动的第一帧经常超时（进程还没起来），不能一次失败就永久放弃。
static ACK_FAILS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// 已经拉起过渲染进程（每进程只拉一次）。
static SPAWNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// fix69：会话归属与代际校验（与候选发布/隐藏共用同一 `HOST` 写锁）。
thread_local! {
    static SESSION_GUARD: std::cell::RefCell<crate::frame_policy::SessionGuard> =
        const { std::cell::RefCell::new(crate::frame_policy::SessionGuard::new(0)) };
}

fn current_session() -> u32 {
    SESSION_GUARD.with(|g| {
        let mut g = g.borrow_mut();
        let pid = unsafe { GetCurrentProcessId() };
        if g.session() != pid {
            g.set_session(pid);
        }
        g.session()
    })
}

/// 首次显示时拉起渲染进程（已在跑则忽略）。渲染进程崩溃退出后，
/// `send_show` 会把 `SPAWNED` 复位，下次显示重新拉起。
pub fn ensure_started() {
    if !enabled() || UNHEALTHY.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    if SPAWNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    // 优先 DLL 自己的目录（current_exe 是宿主进程路径）；
    // 2026-12-01：找不到时统一走 paths 模块兜底（扫描安装目录，不再写死版本）。
    let exe = dll_dir()
        .map(|d| d.join("candhost64.exe"))
        .filter(|p| p.exists())
        .or_else(crate::paths::candhost_exe);
    if let Some(exe) = exe {
        ensure_process(&exe);
        crate::com::log_event("candhost: 已拉起 candhost64.exe");
    } else {
        crate::com::log_event("candhost: 找不到 candhost64.exe，本进程内回退");
    }
}

fn mark_unhealthy(reason: &str) {
    if !UNHEALTHY.swap(true, std::sync::atomic::Ordering::Relaxed) {
        crate::com::log_event(&format!("candhost: 通道判定不可靠（{reason}）→ 本进程内回退"));
    }
    // 允许下一轮重新拉起（进程可能已经被杀）
    SPAWNED.store(false, std::sync::atomic::Ordering::Relaxed);
}

fn init() -> bool {
    HOST.with(|h| {
        if h.borrow().is_some() {
            return true;
        }
        unsafe {
            // **v3：通道名带本进程 pid**（2026-11-28 12:30）。
            // v2 用全局名，多个宿主的 candhost 共享同一块内存与事件 →
            // 一次显示所有渲染进程各画一窗，屏幕上是「几个候选叠着、上屏也不消失」。
            let my_pid = GetCurrentProcessId();
            let name = wide(&format!("Local\\WeaselCandHost_v3_{my_pid}"));
            let map = CreateFileMappingW(
                -1isize,
                std::ptr::null(),
                0x04, // PAGE_READWRITE
                0,
                std::mem::size_of::<CandSM>() as u32,
                name.as_ptr(),
            );
            if map == 0 {
                return false;
            }
            let p = MapViewOfFile(map, 0xF001F, 0, 0, std::mem::size_of::<CandSM>());
            if p.is_null() {
                CloseHandle(map);
                return false;
            }
            let ev_name = wide(&format!("Local\\WeaselCandHostEvent_v3_{my_pid}"));
            let ev = CreateEventW(std::ptr::null(), 0, 0, ev_name.as_ptr());
            if ev == 0 {
                crate::com::log_event("candhost: CreateEvent 失败");
                CloseHandle(map);
                return false;
            }
            let sm = p as *mut CandSM;
            (*sm).magic = MAGIC;
            // 渲染端靠这个 pid 判断前端是否还活着（前端退出就自己收摊）
            (*sm).host_pid = my_pid;
            *h.borrow_mut() = Some(Host { map, sm, ev });
            true
        }
    })
}

/// 送一帧候选过去。返回 false 表示通道不可用（调用方应回退进程内渲染）。
#[allow(clippy::too_many_arguments)]
pub fn send_show(
    x: i32,
    y: i32,
    w: i32,
    ht: i32,
    balls: &[(f32, f32, f32, f32, f32, f32, f32, bool, &str, &str, &str)],
    hud: &str,
    face: &str,
) -> bool {
    if UNHEALTHY.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    if !init() {
        mark_unhealthy("共享内存映射失败");
        return false;
    }
    // **2026-11-28 10:40 删掉 `ready` 等待**。
    //
    // 原来先等 candhost 置 `ready=1` 再发帧，结果前端在这个环境里读到的一直是 0
    // （C 版自测能读到 1），于是走到静默的 `if !ok { return false }`，
    // 一帧都没发出去，而日志上看不出任何异常。
    //
    // 其实 `ready` 是**多余的**：命名事件是自动复位的，candhost 晚启动也没关系 ——
    // 它一旦开始 `WaitForSingleObject` 就会立刻拿到我们已经 Set 的那一次信号，
    // 照样处理这一帧、照样回 ack。所以现在**只认 ack**：
    // 发出去了、对方画完了 → true；等不到 → HIDE + 本进程内回退。
    send_show_inner(x, y, w, ht, balls, hud, face)
}

fn send_show_inner(
    x: i32,
    y: i32,
    w: i32,
    ht: i32,
    balls: &[(f32, f32, f32, f32, f32, f32, f32, bool, &str, &str, &str)],
    hud: &str,
    face: &str,
) -> bool {
    HOST.with(|hcell| {
        let mut guard = hcell.borrow_mut();
        let Some(h) = guard.as_mut() else {
            crate::com::log_event("candhost: inner 里 host 为空（不该发生）");
            return false;
        };
        unsafe {
            let sm = &mut *h.sm;
            let my_seq = sm.seq.wrapping_add(1);
            sm.seq = my_seq;
            // fix69：在同一写锁内带会话归属 + 当前代际发布候选帧。
            let session = current_session();
            sm.session_id = session;
            sm.generation = SESSION_GUARD.with(|g| g.borrow().generation());
            sm.cmd = CMD_SHOW;
            sm.x = x;
            sm.y = y;
            sm.w = w;
            sm.h = ht;
            sm.count = balls.len().min(MAX_BALLS) as i32;
            copy_wide(&mut sm.hud, hud);
            copy_wide(&mut sm.face, face);
            for (i, b) in balls.iter().take(MAX_BALLS).enumerate() {
                let d = &mut sm.balls[i];
                d.x0 = b.0;
                d.y0 = b.1;
                d.x1 = b.2;
                d.y1 = b.3;
                d.r = b.4;
                d.g = b.5;
                d.b = b.6;
                d.selected = if b.7 { 1 } else { 0 };
                copy_wide(&mut d.text, b.8);
                copy_wide(&mut d.seq, b.9);
                copy_wide(&mut d.comment, b.10);
            }
            let ptr = h.sm;
            if SetEvent(h.ev) == 0 {
                return false;
            }
            let t0 = std::time::Instant::now();
            // **2026-11-28 12:05 去掉稳态等待，修「候选上屏有延迟」**。
            //
            // 原来每帧都死等 ack（实测 9~15 ms），而这段等待跑在 **TSF 按键线程**上
            // —— 每按一个键就白搭十几毫秒，用户能直接感觉到「字出来得慢半拍」。
            //
            // 现在分三种情况：
            //   · 首帧：必须等（要用它确认通道真的通，否则第一屏空白）
            //   · 通道刚失败过：等一次，确认恢复
            //   · 其余：**发完立即返回**，只用「ack 有没有前进」做零成本健康检查。
            //     连续 2 帧没回执就判死并回退（这一帧由调用方在进程内补画）。
            use std::sync::atomic::Ordering;
            static FIRST: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(true);
            static FRAMES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let first = FIRST.swap(false, Ordering::Relaxed);
            let recovering = ACK_FAILS.load(Ordering::Relaxed) > 0;
            FRAMES.fetch_add(1, Ordering::Relaxed);

            if first || recovering {
                let budget_ms = if first { ACK_TIMEOUT_FIRST_MS } else { ACK_TIMEOUT_MS };
                let mut spent = 0u32;
                while spent < budget_ms {
                    if (*ptr).ack_seq == my_seq {
                        ACK_FAILS.store(0, Ordering::Relaxed);
                        crate::com::log_event(&format!(
                            "candhost: 首帧 ack 命中（等 {spent}ms，共 {:.1}ms）",
                            t0.elapsed().as_secs_f64() * 1000.0
                        ));
                        return true;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(2));
                    spent += 2;
                }
                (*ptr).cmd = CMD_HIDE;
                SetEvent(h.ev);
                let fails = ACK_FAILS.fetch_add(1, Ordering::Relaxed) + 1;
                crate::com::log_event(&format!("candhost: 等 ack 超时（第 {fails} 次）"));
                if fails >= 3 {
                    mark_unhealthy("连续 3 次等不到渲染端回执");
                }
                return false;
            }

            // 稳态：不等，只看 ack 落后多少（读共享内存，纳秒级）
            let ack = (*ptr).ack_seq;
            let lag = my_seq.wrapping_sub(ack);
            if lag > 2 && lag < 1000 {
                // 连续 2 帧以上没回执 → 渲染端可能已经死了，这一帧回退进程内画
                let fails = ACK_FAILS.fetch_add(1, Ordering::Relaxed) + 1;
                crate::com::log_event(&format!(
                    "candhost: ack 落后 {lag} 帧（第 {fails} 次）→ 本帧回退进程内"
                ));
                if fails >= 2 {
                    mark_unhealthy("渲染端连续丢帧");
                }
                return false;
            }
            ACK_FAILS.store(0, Ordering::Relaxed);
            true
        }
    })
}

pub fn send_hide() {
    if !enabled() || !init() {
        return;
    }
    HOST.with(|hcell| {
        let mut guard = hcell.borrow_mut();
        if let Some(h) = guard.as_mut() {
            unsafe {
                // fix69：隐藏与候选发布共用同一写锁；核对 session 后递增 generation，
                // 使隐藏前发出的异步回调帧在渲染端被判定为过期而丢弃。
                let session = current_session();
                let gen = SESSION_GUARD.with(|g| g.borrow_mut().hide_in_lock(session));
                (*h.sm).session_id = session;
                (*h.sm).generation = gen;
                (*h.sm).cmd = CMD_HIDE;
                SetEvent(h.ev);
            }
        }
    });
}

/// 本 DLL 自己所在的目录（`current_exe()` 返回的是宿主进程路径，不能用）。
pub fn dll_dir() -> Option<std::path::PathBuf> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleExW(flags: u32, name: *const u16, out: *mut isize) -> i32;
        fn GetModuleFileNameW(h: isize, buf: *mut u16, n: u32) -> u32;
    }
    let addr = dll_dir as *const u16;
    let mut h: isize = 0;
    unsafe {
        // GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS = 4 | UNCHANGED_REFCOUNT = 2
        if GetModuleHandleExW(6, addr, &mut h) == 0 {
            return None;
        }
        let mut buf = [0u16; 1024];
        let n = GetModuleFileNameW(h, buf.as_mut_ptr(), buf.len() as u32);
        if n == 0 {
            return None;
        }
        let s = String::from_utf16_lossy(&buf[..n as usize]);
        let p = std::path::PathBuf::from(s);
        p.parent().map(|d| d.to_path_buf())
    }
}

/// 拉起渲染进程（已在运行时 CreateProcess 会失败，忽略即可）。
pub fn ensure_process(exe: &std::path::Path) {
    if !exe.exists() {
        return;
    }
    use windows::Win32::System::Threading::{PROCESS_INFORMATION, STARTUPINFOW};

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateProcessW(
            app: *const u16,
            cmd: *mut u16,
            pa: *const c_void,
            ta: *const c_void,
            inherit: i32,
            flags: u32,
            env: *const c_void,
            cwd: *const u16,
            si: *mut STARTUPINFOW,
            pi: *mut PROCESS_INFORMATION,
        ) -> i32;
        fn GetLastError() -> u32;
    }

    // **2026-11-28 10:50 从 WinExec 换成 CreateProcessW**（这是「独立进程不通」的真正原因）。
    //
    // 原来用 `WinExec`（16 位时代的 API）。实测它的副作用极严重：
    // 调用之后本进程的 `std::thread::sleep` **再也不返回** —— 自测程序在
    // `tick 0` 之后整段卡死 10 秒，`timeout` 才把它杀掉。
    // 在 TSF 里的表现就是日志停在 `init ok` 之后、候选窗永远不出现；
    // 更糟的是按键线程会一直挂在那儿，输入法等于假死。
    //
    // C 版自测用的是 CreateProcessW + bInheritHandles=FALSE，同一台机器上
    // 睡眠/事件全部正常 —— 差别就在这里。所以照 C 版来：
    //   · `bInheritHandles = FALSE`：不把宿主的 std 句柄（可能是坏管道）传下去
    //   · `CREATE_NO_WINDOW`：无控制台窗口
    //   · 立刻关掉 hProcess/hThread，不留句柄
    // **v3**：把宿主 pid 作为参数传给渲染进程，它据此拼自己的通道名
    let mut cmd: Vec<u16> = format!("\"{}\" {}", exe.display(), unsafe { GetCurrentProcessId() })
        .encode_utf16()
        .collect();
    cmd.push(0);
    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

    let ok = unsafe {
        CreateProcessW(
            std::ptr::null(),
            cmd.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,                    // bInheritHandles = FALSE（关键）
            0x0800_0000,          // CREATE_NO_WINDOW
            std::ptr::null(),
            std::ptr::null(),
            &mut si,
            &mut pi,
        )
    };
    if ok == 0 {
        crate::com::log_event(&format!(
            "candhost: CreateProcessW 失败 err={}",
            unsafe { GetLastError() }
        ));
        return;
    }
    unsafe {
        CloseHandle(pi.hProcess.0 as isize);
        CloseHandle(pi.hThread.0 as isize);
    }
    crate::com::log_event(&format!("candhost: 已创建渲染进程 pid={}", pi.dwProcessId));
}
