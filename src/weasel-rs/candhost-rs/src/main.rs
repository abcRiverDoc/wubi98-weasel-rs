// 2026-12-09 0.17.123：release 用 GUI 子系统，避免每个宿主进程拉起 candhost64.exe
// 时 Windows 额外分配一个 conhost.exe（实测 explorer/WorkBuddy/微信/浏览器/任务管理器
// 各一个，共 5 个）。借鉴 RFC 1665 / 与 WeaselServer.exe、weasel-setup 同款做法。
// 运行时日志全部写 %TEMP%\weasel_candhost_rs.log，不依赖 stdout/stderr，故切 GUI 不影响功能。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! 五笔98候选窗渲染进程 · Rust 版进程外壳（0.17.84 起已进包，替换 C++ 静态版）。
//!
//! 目标：用 Rust 重写 C++ `candhost_main.cpp` 的**进程外壳**
//! （DPI 感知 / 共享内存 / 事件 / ack 回执 / 闲置回收 / 宿主存活检查 /
//! 光标坐标兜底），渲染仍复用 `weasel_gpu64.dll`（`GpuWarm` / `GpuShowFrame` /
//! `GpuHideFrame` / `GpuReleaseIdle` / `GpuShutdown`），因此像素输出与 C++
//! candhost 完全一致，风险可控。
//!
//! 协议与 `probe/_gputest/cand_sm.h` 逐字段对齐：
//! `Local\\WeaselCandHost_v3_<host_pid>` + `...Event_v3_<host_pid>`。

use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use windows::core::{s, w, PCWSTR};
use windows::Win32::Foundation::{
    HMODULE, INVALID_HANDLE_VALUE, POINT, RECT, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetProcAddress, LoadLibraryW,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
    MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, OpenProcess,
    SetProcessWorkingSetSize, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_ACCESS_RIGHTS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowRect, SM_CXSCREEN, SM_CYSCREEN,
};

const SM_NAME_FMT: &str = "Local\\WeaselCandHost_v3_";
const EV_NAME_FMT: &str = "Local\\WeaselCandHostEvent_v3_";
const SM_MAGIC: u32 = 0x5742_4333; // 'WBC3'
const MAX_BALLS: usize = 16;
const CMD_NONE: i32 = 0;
const CMD_SHOW: i32 = 1;
const CMD_HIDE: i32 = 2;
const CMD_SHUTDOWN: i32 = 3;
const IDLE_RELEASE_MS: u64 = 15_000;

/// C++ `struct CandBallSM` 逐字段对齐。
#[repr(C)]
#[derive(Clone, Copy)]
struct BallSM {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    r: f32,
    g: f32,
    b: f32,
    selected: i32,
    text: [u16; 64],
    seq: [u16; 8],
    comment: [u16; 512],
}

/// C++ `struct CandSM` 逐字段对齐。
#[repr(C)]
struct CandSM {
    magic: u32,
    ready: i32,
    seq: u32,
    ack_seq: u32,
    cmd: i32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    count: i32,
    host_pid: u32,
    hud: [u16; 128],
    face: [u16; 64],
    balls: [BallSM; MAX_BALLS],
    /// fix69：会话归属与代际（追加在尾部，保持既有字段偏移不变）。
    session_id: u32,
    generation: u32,
}

/// C++ `struct GpuBall` 逐字段对齐（candhost_main.cpp 顶部定义）。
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

/// GPU DLL 导出函数表（复用 C++ 渲染，像素输出一致）。
struct Gpu {
    #[allow(dead_code)]
    module: HMODULE,
    warm: unsafe extern "system" fn() -> i32,
    show: unsafe extern "system" fn(
        i32,
        i32,
        i32,
        i32,
        *const GpuBall,
        i32,
        *const u16,
        *const u16,
        *const u16,
    ) -> i32,
    hide: unsafe extern "system" fn(),
    release_idle: unsafe extern "system" fn() -> i32,
    shutdown: unsafe extern "system" fn(),
    // 888 小狗移动动画：旧 DLL 无此导出时为 None，直接退化为静态小狗（零回归）。
    dog_anim: Option<unsafe extern "system" fn(i32, f32, f32)>,
}

impl Gpu {
    fn load() -> Result<Self, String> {
        let mut buf = [0u16; 1024];
        let n = unsafe { GetModuleFileNameW(None, &mut buf) } as usize;
        let mut path = if n == 0 {
            std::path::PathBuf::new()
        } else {
            std::path::PathBuf::from(String::from_utf16_lossy(&buf[..n]))
        };
        path.pop();
        path.push(if cfg!(target_pointer_width = "64") {
            "weasel_gpu64.dll"
        } else {
            "weasel_gpu.dll"
        });
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let module =
            unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) }.map_err(|e| format!("LoadLibrary {:?}: {e}", path))?;
        unsafe {
            let warm = std::mem::transmute::<_, unsafe extern "system" fn() -> i32>(
                GetProcAddress(module, s!("GpuWarm")).ok_or("缺 GpuWarm")?,
            );
            let show = std::mem::transmute::<
                _,
                unsafe extern "system" fn(
                    i32,
                    i32,
                    i32,
                    i32,
                    *const GpuBall,
                    i32,
                    *const u16,
                    *const u16,
                    *const u16,
                ) -> i32,
            >(GetProcAddress(module, s!("GpuShowFrame")).ok_or("缺 GpuShowFrame")?);
            let hide = std::mem::transmute::<_, unsafe extern "system" fn()>(
                GetProcAddress(module, s!("GpuHideFrame")).ok_or("缺 GpuHideFrame")?,
            );
            let release_idle = std::mem::transmute::<_, unsafe extern "system" fn() -> i32>(
                GetProcAddress(module, s!("GpuReleaseIdle")).ok_or("缺 GpuReleaseIdle")?,
            );
            let shutdown = std::mem::transmute::<_, unsafe extern "system" fn()>(
                GetProcAddress(module, s!("GpuShutdown")).ok_or("缺 GpuShutdown")?,
            );
            // 888：新导出可选，老 DLL 缺它就退回静态小狗。
            let dog_anim = GetProcAddress(module, s!("GpuDogAnim")).map(|p| {
                std::mem::transmute::<_, unsafe extern "system" fn(i32, f32, f32)>(p)
            });
            Ok(Self {
                module,
                warm,
                show,
                hide,
                release_idle,
                shutdown,
                dog_anim,
            })
        }
    }
}

// fix92：这两个小工具只用到 wide() 一个帮手；为此依赖整个 weasel_core 会把
// rusqlite/SQLite 等一并拖进产物（曾达 1.8MB）。改为本地内联，等价 weasel_core::util::wide。
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn log(msg: &str) {
    // fix32：统一走 `%TEMP%` 追加；日志失败静默忽略。
    let path = std::env::temp_dir().join("weasel_candhost_rs.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        use std::io::Write;
        let _ = writeln!(f, "{}", msg);
    }
}

fn env_off(name: &str) -> bool {
    matches!(std::env::var(name), Ok(ref v) if v == "0")
}

/// 2026-12-13 性能实测开关：WEASEL_CANDHOST_TIMING=1 时把每帧「事件唤醒→show ack」
/// 的耗时写进日志，用于验证动画非阻塞改造效果；默认关闭，不增加任何开销。
fn timing_on() -> bool {
    matches!(std::env::var("WEASEL_CANDHOST_TIMING"), Ok(ref v) if v == "1")
}

// ---- 888 小狗移动动画驱动（在 candhost 侧，GPU 只负责按相位画）----
// 选球变化时，在若干帧内把相位 0→1 推给 GPU，做出跳跃/爬行/摇尾三种动作。
// 全部可关：WEASEL_DOG_ANIM=0 关闭；动作由 WEASEL_DOG_ANIM_ACTION=1/2/3 选择（默认 1 跳跃）。
const DOG_ANIM_FRAMES: u32 = 7;
const DOG_ANIM_STEP_MS: u64 = 18; // 7 帧约 126ms（仅作动画节拍，不再阻塞主循环）

/// 2026-12-13 性能优化：动画改为「主循环逐帧驱动」的状态机。
/// 旧实现在一帧渲染里嵌套 7 次 GpuShowFrame + sleep(18ms)，连续打字时
/// 新候选帧要等整段动画跑完（最坏 ~126ms）才能被处理，表现为候选跟不上打字。
/// 现在每轮主循环只推进一帧动画，且 WaitForSingleObject 超时由事件唤醒，
/// 新帧一到立刻走正常渲染路径，动画被抢占，输入零阻塞。
struct DogAnim {
    action: i32,
    offset_x: f32,
    frame: u32, // 下一帧序号：1..=DOG_ANIM_FRAMES
    show_x: i32,
    show_y: i32,
}

fn dog_anim_on() -> bool {
    !env_off("WEASEL_DOG_ANIM")
}

fn dog_anim_action() -> i32 {
    match std::env::var("WEASEL_DOG_ANIM_ACTION").ok().as_deref() {
        Some("2") => 2, // 爬行
        Some("3") => 3, // 摇尾摆身
        _ => 1,         // 跳跃
    }
}

/// 从一条共享内存帧里找高亮球的球心 x。用于算起点→终点横向位移。
fn selected_ball_cx(balls: &[GpuBall], n: usize) -> Option<f32> {
    (0..n)
        .find(|&i| balls[i].selected != 0)
        .map(|i| (balls[i].x0 + balls[i].x1) * 0.5f32)
}

// 2026-12-07 卡死兜底：GPU Present/DComposition 偶发卡住时，主循环会一直停在
// GpuShowFrame 里，TSF 只能靠丢帧回退，但挂起的渲染进程会永久留在系统里。
// 独立看门狗线程每 5 秒检查一次心跳，超时就直接退出本进程；TSF 检测到 ack
// 落后会回退进程内绘制，并在下一帧重新拉起干净的 candhost64.exe。
// A/B：WEASEL_CANDHOST_WATCHDOG=0 关闭看门狗，恢复旧行为。
static HEARTBEAT: AtomicU64 = AtomicU64::new(0);

fn touch_heartbeat() {
    HEARTBEAT.store(unsafe { GetTickCount64() }, Ordering::Relaxed);
}

fn spawn_watchdog() {
    if env_off("WEASEL_CANDHOST_WATCHDOG") {
        log("看门狗已关闭（WEASEL_CANDHOST_WATCHDOG=0）");
        return;
    }
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_millis(1000));
        let last = HEARTBEAT.load(Ordering::Relaxed);
        if last != 0 && unsafe { GetTickCount64() }.wrapping_sub(last) > 5000 {
            log("看门狗：5 秒未推进心跳，强制退出渲染进程");
            std::process::exit(3);
        }
    });
}

fn set_dpi_awareness() {
    unsafe {
        if let Ok(user32) = LoadLibraryW(w!("user32.dll")) {
            if let Some(f) = GetProcAddress(user32, s!("SetProcessDpiAwarenessContext")) {
                let func: unsafe extern "system" fn(isize) -> i32 = std::mem::transmute(f);
                // PER_MONITOR_AWARE_V2 = (HANDLE)-4
                if func(-4) != 0 {
                    log("DPI: per-monitor-v2");
                    return;
                }
            }
        }
        // Win7/8 回退：SetProcessDPIAware
        if let Ok(user32) = LoadLibraryW(w!("user32.dll")) {
            if let Some(f) = GetProcAddress(user32, s!("SetProcessDPIAware")) {
                let func: unsafe extern "system" fn() -> i32 = std::mem::transmute(f);
                func();
                log("DPI: fallback SetProcessDPIAware");
            }
        }
    }
}

/// 光标坐标兜底：TSF 坐标可疑时用鼠标位置（借鉴 C++ candhost_main.cpp 的最后兜底）。
/// 只采纳落在前台窗口矩形内的鼠标点，避免任务栏/别处误判。
fn mouse_fallback() -> Option<(i32, i32)> {
    unsafe {
        let mut cp = POINT::default();
        if GetCursorPos(&mut cp).is_err() {
            return None;
        }
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return None;
        }
        let mut wr = RECT::default();
        if GetWindowRect(fg, &mut wr).is_err() {
            return None;
        }
        if cp.x >= wr.left && cp.x <= wr.right && cp.y >= wr.top && cp.y <= wr.bottom {
            Some((cp.x, cp.y))
        } else {
            None
        }
    }
}

fn main() {
    set_dpi_awareness();

    let args: Vec<String> = std::env::args().collect();
    let host_pid: u32 = args.last().and_then(|s| s.parse().ok()).unwrap_or(0);
    if host_pid == 0 {
        log("缺少宿主 pid 参数，退出");
        std::process::exit(1);
    }
    log(&format!(
        "candhost-rs 启动 pid={} 服务宿主={}",
        unsafe { GetCurrentProcessId() },
        host_pid
    ));
    touch_heartbeat();
    spawn_watchdog();

    let sm_name = wide(&format!("{SM_NAME_FMT}{host_pid}"));
    let ev_name = wide(&format!("{EV_NAME_FMT}{host_pid}"));
    unsafe {
        let map = CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            None,
            PAGE_READWRITE,
            0,
            size_of::<CandSM>() as u32,
            PCWSTR(sm_name.as_ptr()),
        )
        .expect("CreateFileMapping 失败");
        let view = MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, size_of::<CandSM>());
        if view.Value.is_null() {
            log("MapViewOfFile 失败");
            std::process::exit(1);
        }
        let sm = &mut *(view.Value as *mut CandSM);
        let ev = CreateEventW(None, false, false, PCWSTR(ev_name.as_ptr())).expect("CreateEvent 失败");

        let gpu = match Gpu::load() {
            Ok(g) => g,
            Err(e) => {
                log(&format!("GPU DLL 加载失败: {e}"));
                std::process::exit(1);
            }
        };
        let warm_rc = (gpu.warm)();
        log(&format!("预热 rc={warm_rc}"));

        sm.ready = 1;
        log("就绪，等待事件");

        let mut last_seq = 0u32;
        // fix69：会话归属与隐藏代际；拒绝隐藏前发出的过期异步回调帧。
        let mut active_session = sm.session_id;
        let mut last_generation = sm.generation;
        // 888 动画：记住上一帧高亮球心；选球变化才播放移动动画。
        let mut last_sel_cx: Option<f32> = None;
        let anim_enabled = gpu.dog_anim.is_some() && dog_anim_on();
        // 2026-12-13：动画状态机（非阻塞）。新候选帧到达即被正常渲染路径抢占。
        let mut anim: Option<DogAnim> = None;
        // 字根字体路径与 APPDATA 有关，整进程不变，提到循环外只算一次。
        let mut rad_face = [0u16; 260];
        if let Ok(appdata) = std::env::var("APPDATA") {
            let p = std::path::Path::new(&appdata).join("Rime/fonts/98WB-2.otf");
            let w: Vec<u16> = p.as_os_str().encode_wide().collect();
            let len = w.len().min(rad_face.len() - 1);
            rad_face[..len].copy_from_slice(&w[..len]);
        }
        let mut balls = [GpuBall {
            x0: 0.0,
            y0: 0.0,
            x1: 0.0,
            y1: 0.0,
            text: std::ptr::null(),
            seq: std::ptr::null(),
            r: 0.0,
            g: 0.0,
            b: 0.0,
            selected: 0,
            comment: std::ptr::null(),
        }; MAX_BALLS];
        let mut idle_since = GetTickCount64();
        let mut last_active = GetTickCount64();
        let mut visible = false;
        let mut released = false;
        let caret_probe_off = env_off("WEASEL_CARET_PROBE");
        let mouse_off = env_off("WEASEL_MOUSE_FALLBACK");
        let measure = timing_on();

        loop {
            touch_heartbeat();
            // 有动画在播时用短超时（18ms）推进节拍；无动画时长等待省 CPU。
            // 新帧会 SetEvent 立即唤醒，所以动画永远不会拖慢候选显示。
            let wait_ms = if anim.is_some() { DOG_ANIM_STEP_MS as u32 } else { 120 };
            let wr = WaitForSingleObject(ev, wait_ms);
            if wr == WAIT_OBJECT_0 {
                idle_since = GetTickCount64();
            }
            if sm.magic != SM_MAGIC {
                continue;
            }

            // 闲置回收（隐藏 15s 后释放 D3D/D2D + 清空工作集）
            if !released && !visible && GetTickCount64() - last_active > IDLE_RELEASE_MS {
                (gpu.release_idle)();
                SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX).ok();
                released = true;
                log("闲置释放渲染资源");
            }

            // 宿主进程退出检测（每秒一次）
            if GetTickCount64() - idle_since > 1000 && sm.host_pid != 0 {
                // SYNCHRONIZE = 0x00100000（FILE_ACCESS_RIGHTS），按位或进 PROCESS_ACCESS_RIGHTS
                let desired = PROCESS_ACCESS_RIGHTS(0x0010_0000) | PROCESS_QUERY_LIMITED_INFORMATION;
                let alive = match OpenProcess(desired, false, sm.host_pid) {
                    Ok(h) => {
                        let a = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
                        let _ = windows::Win32::Foundation::CloseHandle(h);
                        a
                    }
                    Err(_) => false,
                };
                if !alive {
                    log("宿主已退出，渲染进程收摊");
                    break;
                }
                idle_since = GetTickCount64();
            }

            if sm.cmd == CMD_SHUTDOWN {
                log("收到 shutdown");
                break;
            }
            if sm.cmd == CMD_HIDE {
                (gpu.hide)();
                visible = false;
                // fix69：隐藏时记录 session/generation/seq，之后同会话的新帧才准显示。
                active_session = sm.session_id;
                last_generation = sm.generation;
                last_seq = sm.seq;
                last_active = GetTickCount64();
                sm.cmd = CMD_NONE;
                sm.ack_seq = sm.seq;
                log(&format!("HIDE ack seq={} gen={}", sm.seq, sm.generation));
                continue;
            }
            if sm.cmd != CMD_SHOW || sm.seq == last_seq {
                // 无新候选帧：推进一帧动画（每轮只一帧，不 sleep、不占主循环）。
                // 新帧到达时上面事件已唤醒，下一轮直接走正常渲染，动画自动让位。
                if anim.is_some() {
                    let mut frame_done = false;
                    if let Some(a) = anim.as_mut() {
                        if a.frame <= DOG_ANIM_FRAMES && visible {
                            let phase = a.frame as f32 / DOG_ANIM_FRAMES as f32;
                            if let Some(da) = gpu.dog_anim {
                                da(a.action, phase, a.offset_x);
                                touch_heartbeat();
                                let n = (sm.count as usize).min(MAX_BALLS);
                                let arc = (gpu.show)(
                                    a.show_x,
                                    a.show_y,
                                    sm.w,
                                    sm.h,
                                    balls.as_ptr(),
                                    n as i32,
                                    sm.hud.as_ptr(),
                                    sm.face.as_ptr(),
                                    rad_face.as_ptr(),
                                );
                                touch_heartbeat();
                                if arc != 0 {
                                    frame_done = true;
                                }
                            }
                            a.frame += 1;
                            if a.frame > DOG_ANIM_FRAMES {
                                frame_done = true;
                            }
                        } else {
                            frame_done = true;
                        }
                    }
                    if frame_done {
                        if let Some(da) = gpu.dog_anim {
                            da(0, 0.0, 0.0); // 相位归零，恢复静态小狗，避免残影
                        }
                        anim = None;
                    }
                }
                continue;
            }
            let my_seq = sm.seq;
            // fix69：会话归属 + generation 校验；过期异步回调帧不得覆盖新隐藏后的画面。
            // 首次握手（active_session==0）直接接纳并锁定会话。
            let stale = active_session != 0
                && (sm.session_id != active_session
                    || sm.generation.wrapping_sub(last_generation) >= 0x8000_0000);
            if stale {
                log(&format!(
                    "STALE 丢弃 session={} gen={}（active={} gen={} seq={}）",
                    sm.session_id, sm.generation, active_session, last_generation, my_seq
                ));
                sm.ack_seq = my_seq;
                sm.cmd = CMD_NONE;
                continue;
            }
            if active_session == 0 {
                active_session = sm.session_id;
            }
            last_generation = sm.generation;
            last_seq = my_seq;
            visible = true;
            last_active = GetTickCount64();
            released = false;
            let frame_t0 = if measure {
                Some(GetTickCount64())
            } else {
                None
            };

            let n = (sm.count as usize).min(MAX_BALLS);
            for i in 0..n {
                let s = &sm.balls[i];
                let b = &mut balls[i];
                b.x0 = s.x0;
                b.y0 = s.y0;
                b.x1 = s.x1;
                b.y1 = s.y1;
                b.r = s.r;
                b.g = s.g;
                b.b = s.b;
                b.selected = s.selected;
                b.text = s.text.as_ptr();
                b.seq = s.seq.as_ptr();
                b.comment = s.comment.as_ptr();
            }

            // 字根字体路径已在循环外算好（rad_face），避免每帧重复拼接。

            // 光标坐标兜底：只在 TSF 坐标可疑时启用，正常坐标绝不覆盖
            let (mut show_x, mut show_y) = (sm.x, sm.y);
            let sx = GetSystemMetrics(SM_CXSCREEN);
            let sy = GetSystemMetrics(SM_CYSCREEN);
            let mut suspicious = (show_x <= 1 && show_y <= 1)
                || show_x < 0
                || show_y < 0
                || show_x > sx
                || show_y > sy
                || (show_x + sm.w >= sx - 120 && show_y + sm.h >= sy - 120);
            if suspicious && !caret_probe_off && !mouse_off {
                if let Some((mx, my)) = mouse_fallback() {
                    log(&format!("鼠标兜底: TSF({},{}) → ({},{})", sm.x, sm.y, mx, my));
                    show_x = mx;
                    show_y = my;
                    suspicious = false;
                }
            }
            if suspicious {
                log(&format!("光标坐标可疑（未兜底）: TSF({},{})", sm.x, sm.y));
            }

            // 888：新帧到达即抢占动画，清掉残留相位，避免污染静态帧。
            if anim.is_some() {
                if let Some(da) = gpu.dog_anim {
                    da(0, 0.0, 0.0);
                }
                anim = None;
            }
            touch_heartbeat();
            let rc = (gpu.show)(
                show_x,
                show_y,
                sm.w,
                sm.h,
                balls.as_ptr(),
                n as i32,
                sm.hud.as_ptr(),
                sm.face.as_ptr(),
                rad_face.as_ptr(),
            );
            touch_heartbeat();
            if rc != 0 {
                log(&format!("GpuShowFrame rc={rc} n={n} {}x{} @ {},{}（不回执，让前端回退）",
                             sm.w, sm.h, show_x, show_y));
            } else {
                sm.ack_seq = my_seq;
                log(&format!("show ok n={n} {}x{} @ {},{} (seq={my_seq})",
                             sm.w, sm.h, show_x, show_y));
            }
            if let Some(t0) = frame_t0 {
                log(&format!(
                    "TIMING 事件→ack {}ms anim={} seq={}",
                    GetTickCount64().wrapping_sub(t0),
                    anim.is_some(),
                    my_seq
                ));
            }
            sm.cmd = CMD_NONE;

            // 888 小狗移动动画：高亮球心变化时登记动画状态，由主循环逐帧推进。
            // 关键：这里只 O(1) 登记，绝不嵌套渲染/睡眠，因此连续打字零阻塞。
            if anim_enabled && rc == 0 {
                if let Some(cur_cx) = selected_ball_cx(&balls, n) {
                    if let Some(prev) = last_sel_cx {
                        let moved = (cur_cx - prev).abs() > 0.5f32;
                        if moved {
                            anim = Some(DogAnim {
                                action: dog_anim_action(),
                                offset_x: prev - cur_cx,
                                frame: 1,
                                show_x,
                                show_y,
                            });
                        }
                    }
                    last_sel_cx = Some(cur_cx);
                } else {
                    last_sel_cx = None;
                }
            }
        }

        (gpu.shutdown)();
        let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
            Value: view.Value as *mut c_void,
        });
        let _ = windows::Win32::Foundation::CloseHandle(ev);
        let _ = windows::Win32::Foundation::CloseHandle(map);
        log("candhost-rs 退出");
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn dump_and_assert_layout() {
        // x64 MSVC C++ ABI 与 repr(C) 一致，这些值即 C++ 侧真实布局
        let vals = format!(
            "BallSM size={} x0={} r={} selected={} text={} seq={} comment={}\n\
             CandSM size={} magic={} ready={} seq={} ack={} cmd={} x={} y={} w={} h={} count={} hostpid={} hud={} face={} balls={}\n\
             GpuBall size={} text={} seq={} r={} selected={} comment={}",
            size_of::<BallSM>(),
            offset_of!(BallSM, x0), offset_of!(BallSM, r), offset_of!(BallSM, selected),
            offset_of!(BallSM, text), offset_of!(BallSM, seq), offset_of!(BallSM, comment),
            size_of::<CandSM>(),
            offset_of!(CandSM, magic), offset_of!(CandSM, ready), offset_of!(CandSM, seq),
            offset_of!(CandSM, ack_seq), offset_of!(CandSM, cmd), offset_of!(CandSM, x),
            offset_of!(CandSM, y), offset_of!(CandSM, w), offset_of!(CandSM, h),
            offset_of!(CandSM, count), offset_of!(CandSM, host_pid), offset_of!(CandSM, hud),
            offset_of!(CandSM, face), offset_of!(CandSM, balls),
            size_of::<GpuBall>(),
            offset_of!(GpuBall, text), offset_of!(GpuBall, seq), offset_of!(GpuBall, r),
            offset_of!(GpuBall, selected), offset_of!(GpuBall, comment),
        );
        println!("{vals}");
        // 与 probe/_gputest/cand_sm.h 的 C++ 布局逐字段钉死（x64）
        assert_eq!(size_of::<BallSM>(), 1200);
        assert_eq!((offset_of!(BallSM, x0), offset_of!(BallSM, r), offset_of!(BallSM, selected)), (0, 16, 28));
        assert_eq!((offset_of!(BallSM, text), offset_of!(BallSM, seq), offset_of!(BallSM, comment)), (32, 160, 176));
        assert_eq!(size_of::<CandSM>(), 19636);
        assert_eq!(offset_of!(CandSM, magic), 0);
        assert_eq!(offset_of!(CandSM, ack_seq), 12);
        assert_eq!((offset_of!(CandSM, hud), offset_of!(CandSM, face), offset_of!(CandSM, balls)), (44, 300, 428));
        assert_eq!((offset_of!(CandSM, session_id), offset_of!(CandSM, generation)), (19628, 19632));
        assert_eq!(size_of::<GpuBall>(), 56);
        assert_eq!((offset_of!(GpuBall, text), offset_of!(GpuBall, seq)), (16, 24));
        assert_eq!((offset_of!(GpuBall, selected), offset_of!(GpuBall, comment)), (44, 48));
    }
}
