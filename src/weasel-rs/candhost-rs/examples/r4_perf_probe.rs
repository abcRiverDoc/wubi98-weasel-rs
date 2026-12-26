//! R4 性能 A/B 探针：测 candhost 的「首帧延迟」与「中位帧延迟」。
//! 用共享内存 + SetEvent 模拟前端送帧，忙等 ack_seq 取高精度延迟（Instant/QPC）。
//! 两版同法测量：C++ candhost64.exe（静态链接 GPU） vs Rust candhost64-rs.exe（动态加载 DLL）。
//!
//! 用法：r4_perf_probe.exe <candhost.exe> <标签> [帧数=40]
//! 必须在 PowerShell 运行（命名对象可见性）。

use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
    MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};

const SM_MAGIC: u32 = 0x5742_4333;
const MAX_BALLS: usize = 16;

#[repr(C)]
#[derive(Clone, Copy)]
struct BallSM {
    x0: f32, y0: f32, x1: f32, y1: f32,
    r: f32, g: f32, b: f32, selected: i32,
    text: [u16; 64], seq: [u16; 8], comment: [u16; 512],
}
#[repr(C)]
struct CandSM {
    magic: u32, ready: i32, seq: u32, ack_seq: u32, cmd: i32,
    x: i32, y: i32, w: i32, h: i32, count: i32, host_pid: u32,
    hud: [u16; 128], face: [u16; 64], balls: [BallSM; MAX_BALLS],
}
fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() }
fn zero_ball() -> BallSM {
    BallSM { x0:0.0,y0:0.0,x1:0.0,y1:0.0,r:0.0,g:0.0,b:0.0,selected:0,
             text:[0;64],seq:[0;8],comment:[0;512] }
}
fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a,b| a.partial_cmp(b).unwrap());
    let n = v.len();
    if n % 2 == 1 { v[n/2] } else { (v[n/2-1] + v[n/2]) / 2.0 }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 { eprintln!("用法: r4_perf_probe.exe <candhost.exe> <标签> [帧数]"); std::process::exit(2); }
    let exe = &args[1];
    let label = &args[2];
    let frames: u32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(40);
    let my_pid = std::process::id();

    let sm_name = wide(&format!("Local\\WeaselCandHost_v3_{my_pid}"));
    let ev_name = wide(&format!("Local\\WeaselCandHostEvent_v3_{my_pid}"));
    let t_start = Instant::now();

    unsafe {
        let map = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0,
            size_of::<CandSM>() as u32, PCWSTR(sm_name.as_ptr())).expect("CreateFileMapping");
        let view = MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, size_of::<CandSM>());
        assert!(!view.Value.is_null(), "MapViewOfFile");
        let sm = &mut *(view.Value as *mut CandSM);
        *sm = std::mem::zeroed::<CandSM>();
        sm.magic = SM_MAGIC; sm.host_pid = my_pid;
        let ev = CreateEventW(None, false, false, PCWSTR(ev_name.as_ptr())).expect("CreateEvent");

        let mut child = std::process::Command::new(exe)
            .arg(my_pid.to_string()).creation_flags(0x0800_0000).spawn()
            .unwrap_or_else(|e| panic!("spawn {exe}: {e}"));

        // 等 ready（含进程启动 + GpuWarm 预热）
        let t_ready;
        loop {
            if sm.ready == 1 { t_ready = t_start.elapsed().as_millis(); break; }
            if t_start.elapsed() > Duration::from_secs(10) { panic!("ready 超时"); }
            std::thread::sleep(Duration::from_millis(5));
        }

        let mut lat_ms: Vec<f64> = Vec::with_capacity(frames as usize);
        for i in 0..frames {
            let seq = i + 1;
            sm.seq = seq; sm.cmd = 1; sm.count = 1;
            sm.x = 300; sm.y = 250; sm.w = 425; sm.h = 206;
            sm.balls[0] = zero_ball();
            for (j, ch) in "中".encode_utf16().enumerate() { sm.balls[0].text[j] = ch; }
            sm.balls[0].x0 = 300.0; sm.balls[0].y0 = 250.0;
            sm.balls[0].x1 = 430.0; sm.balls[0].y1 = 456.0;
            sm.balls[0].selected = 1;
            let t0 = Instant::now();
            let _ = SetEvent(ev);
            // 忙等 ack（短 yield，避免长 sleep 污染延迟）
            loop {
                if sm.ack_seq >= seq { break; }
                if t0.elapsed() > Duration::from_secs(3) { panic!("帧 {seq} ack 超时"); }
                std::thread::yield_now();
            }
            lat_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            std::thread::sleep(Duration::from_millis(15));  // 模拟打字节奏
        }

        // HIDE + SHUTDOWN
        sm.seq = frames + 1; sm.cmd = 2; let _ = SetEvent(ev);
        std::thread::sleep(Duration::from_millis(50));
        sm.seq = frames + 2; sm.cmd = 3; let _ = SetEvent(ev);
        std::thread::sleep(Duration::from_millis(100));
        let _ = child.kill();

        let first = lat_ms[0];
        let rest = &lat_ms[1..];
        let mid = median(rest.to_vec());
        let p90 = { let mut v = rest.to_vec(); v.sort_by(|a,b| a.partial_cmp(b).unwrap()); v[(v.len()*90)/100] };
        let max = rest.iter().cloned().fold(0.0f64, f64::max);
        println!("[{label}] ready={t_ready}ms 首帧={first:.2}ms 中位={mid:.2}ms p90={p90:.2}ms max={max:.2}ms (n={})", rest.len());

        let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.Value });
        let _ = windows::Win32::Foundation::CloseHandle(ev);
        let _ = windows::Win32::Foundation::CloseHandle(map);
    }
}
