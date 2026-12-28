//! candhost 协议自测（Rust 版，2026-11-28 10:45）
//!
//! 与 `probe/_gputest/cand_selftest.cpp` 等价，但走的是**前端真正用的那份代码**
//! （`weasel_tsf_rs::candhost::send_show`）。C 版 PASS 而 Rust 版 FAIL，
//! 就说明问题在 Rust 这一侧的映射/布局/时序，而不是渲染器。
//!
//! 用法：`cand_selftest.exe`（同目录要有 candhost64.exe）
//! 输出每帧的返回值与耗时，最后给出 PASS / FAIL。

fn main() {
    unsafe {
        std::env::set_var("WEASEL_TSF_LOG", "1");
        std::env::set_var("WEASEL_CAND_HOST", "1");
    }

    println!(
        "[RUST-SELFTEST] sizeof(CandSM)={} sizeof(BallSM)={}",
        std::mem::size_of::<weasel_tsf_rs::candhost::CandSM>(),
        std::mem::size_of::<weasel_tsf_rs::candhost::BallSM>()
    );

    let dir = match weasel_tsf_rs::candhost::dll_dir() {
        Some(d) => d,
        None => {
            println!("[RUST-SELFTEST] FAIL: 取不到 dll_dir");
            std::process::exit(1);
        }
    };
    let exe = dir.join("candhost64.exe");
    if !exe.exists() {
        println!("[RUST-SELFTEST] FAIL: 找不到 {}", exe.display());
        std::process::exit(1);
    }
    // 允许外部先起好 candhost（本机调试用）：SKIP_SPAWN=1 时不再自己拉
    if std::env::var("SKIP_SPAWN").is_err() {
        weasel_tsf_rs::candhost::ensure_process(&exe);
        println!("[RUST-SELFTEST] 已拉起 {}", exe.display());
    } else {
        println!("[RUST-SELFTEST] 跳过拉起（外部已启动）");
    }
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
    eprintln!("[BIN] A: ensure_process 返回");

    // 等到渲染进程把映射建起来（它不是必需，但能让第一帧更稳）
    for k in 0..7 {
        eprintln!("[BIN] tick {k}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    eprintln!("[BIN] B: 7 个 tick 结束");

    // 三个球，坐标是**窗口内**像素；窗口放在 (200,200)
    let balls: Vec<(f32, f32, f32, f32, f32, f32, f32, bool, &str, &str, &str)> = (0..3)
        .map(|i| {
            let x0 = 8.0 + i as f32 * 130.0;
            (
                x0,
                56.0,
                x0 + 128.0,
                184.0,
                0.92,
                0.95,
                1.0,
                i == 0,
                ["在", "大", "石"][i],
                ["1", "2", "3"][i],
                "",
            )
        })
        .collect();

    let mut ok_count = 0;
    eprintln!("[BIN] 准备发帧，balls={}", balls.len());
    for i in 0..5 {
        eprintln!("[BIN] 调 send_show 第 {} 帧", i + 1);
        let t0 = std::time::Instant::now();
        let ok = weasel_tsf_rs::candhost::send_show(
            200,
            200,
            384,
            212,
            &balls,
            "",
            "Microsoft YaHei UI",
        );
        println!(
            "[RUST-SELFTEST] 第 {} 帧 send_show={} 耗时={}ms",
            i + 1,
            ok,
            t0.elapsed().as_millis()
        );
        if ok {
            ok_count += 1;
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
    }

    std::thread::sleep(std::time::Duration::from_millis(800));
    weasel_tsf_rs::candhost::send_hide();

    if ok_count > 0 {
        println!("[RUST-SELFTEST] PASS：{ok_count}/5 帧拿到 ack");
        std::process::exit(0);
    }
    println!("[RUST-SELFTEST] FAIL：5 帧全都没有 ack");
    std::process::exit(2);
}
