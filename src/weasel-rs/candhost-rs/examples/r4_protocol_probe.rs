//! R4 协议级 A/B 探针：模拟 TSF 前端写共享内存 + SetEvent，
//! 分别驱动 C++ candhost64.exe 与 Rust candhost64-rs.exe，对比
//! ready / SHOW ack / HIDE ack / SHUTDOWN 的时序与回执正确性。
//!
//! 用法（PowerShell，本机）：
//!   r4_protocol_probe.exe <candhost.exe 路径> <标签>
//! 探针自身 pid 作为 host_pid 传给渲染进程，保证宿主存活检测通过。

use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::time::Instant;
use windows::core::PCWSTR;
use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
    MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};

const SM_MAGIC: u32 = 0x5742_4333;
const CMD_NONE: i32 = 0;
const CMD_SHOW: i32 = 1;
const CMD_HIDE: i32 = 2;
const CMD_SHUTDOWN: i32 = 3;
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

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 { eprintln!("用法: r4_protocol_probe.exe <candhost.exe> <标签>"); std::process::exit(2); }
    let exe = &args[1];
    let label = &args[2];
    let my_pid = std::process::id();

    let sm_name = wide(&format!("Local\\WeaselCandHost_v3_{my_pid}"));
    let ev_name = wide(&format!("Local\\WeaselCandHostEvent_v3_{my_pid}"));
    let t0 = Instant::now();
    let ms = |t: Instant| t.elapsed().as_millis();

    unsafe {
        let map = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0,
            size_of::<CandSM>() as u32, PCWSTR(sm_name.as_ptr())).expect("CreateFileMapping");
        let view = MapViewOfFile(map, FILE_MAP_ALL_ACCESS, 0, 0, size_of::<CandSM>());
        assert!(!view.Value.is_null(), "MapViewOfFile");
        let sm = &mut *(view.Value as *mut CandSM);
        *sm = std::mem::zeroed::<CandSM>();
        sm.magic = SM_MAGIC;
        sm.host_pid = my_pid;
        let ev = CreateEventW(None, false, false, PCWSTR(ev_name.as_ptr())).expect("CreateEvent");

        // 拉起渲染进程（CREATE_NO_WINDOW，bInheritHandles=FALSE 口径同前端）
        let child = std::process::Command::new(exe)
            .arg(my_pid.to_string())
            .creation_flags(0x0800_0000)
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {exe}: {e}"));

        // 1) 等 ready
        let mut ok_ready = false;
        for _ in 0..100 {
            if sm.ready == 1 { ok_ready = true; break; }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let t_ready = ms(t0);
        println!("[{label}] ready={ok_ready} @{}ms", t_ready);

        // 2) SHOW 一帧（1 个球），等 ack
        sm.seq = 1; sm.cmd = CMD_SHOW; sm.count = 1;
        sm.x = 200; sm.y = 300; sm.w = 400; sm.h = 60;
        sm.balls[0] = zero_ball();
        for (i, ch) in "中".encode_utf16().enumerate() { sm.balls[0].text[i] = ch; }
        sm.balls[0].x0 = 200.0; sm.balls[0].y0 = 300.0;
        sm.balls[0].x1 = 260.0; sm.balls[0].y1 = 360.0;
        sm.balls[0].selected = 1;
        let _ = SetEvent(ev);
        let mut ack_show = false;
        for _ in 0..100 {
            if sm.ack_seq >= 1 { ack_show = true; break; }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let t_show = ms(t0);
        println!("[{label}] SHOW ack={ack_show} seq=1 ack_seq={} @{}ms cmd_consumed={}",
                 sm.ack_seq, t_show, sm.cmd == CMD_NONE);

        // 3) HIDE，等 ack
        sm.seq = 2; sm.cmd = CMD_HIDE;
        let _ = SetEvent(ev);
        let mut ack_hide = false;
        for _ in 0..100 {
            if sm.ack_seq >= 2 { ack_hide = true; break; }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let t_hide = ms(t0);
        println!("[{label}] HIDE ack={ack_hide} seq=2 ack_seq={} @{}ms cmd_consumed={}",
                 sm.ack_seq, t_hide, sm.cmd == CMD_NONE);

        // 4) SHUTDOWN，等进程退出
        sm.seq = 3; sm.cmd = CMD_SHUTDOWN;
        let _ = SetEvent(ev);
        let mut exited = false;
        let mut child = child;
        for _ in 0..100 {
            if matches!(child.try_wait(), Ok(Some(_))) { exited = true; break; }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if !exited { let _ = child.kill(); }
        let t_exit = ms(t0);
        println!("[{label}] SHUTDOWN exited={exited} @{}ms", t_exit);

        println!("[{label}] SUMMARY ready={} show={} hide={} exit={}",
                 ok_ready as u8, ack_show as u8, ack_hide as u8, exited as u8);

        let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.Value });
        let _ = windows::Win32::Foundation::CloseHandle(ev);
        let _ = windows::Win32::Foundation::CloseHandle(map);
    }
}
