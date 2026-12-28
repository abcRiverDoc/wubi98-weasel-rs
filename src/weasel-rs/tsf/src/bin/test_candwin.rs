//! 候选窗独立验证：不依赖 TSF 宿主，直接创建窗口并检查可见性与尺寸。
//!
//! 用来复现「候选超过 2 个就不显示」——如果这里也复现，说明是窗口逻辑问题；
//! 如果这里正常，说明是 TSF 上下文里才有的问题（时机/线程）。
//!
//! ```text
//! cargo run --release --bin test_candwin
//! ```

#![allow(non_snake_case)]

fn main() {
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, IsWindowVisible, TranslateMessage, MSG, PeekMessageW,
            PM_REMOVE,
        };

        println!("=== 候选窗独立验证 ===");
        let w = match weasel_tsf_rs::candidate_window::CandidateWindow::new() {
            Some(w) => w,
            None => {
                println!("窗口创建失败");
                std::process::exit(1);
            }
        };

        let make = |n: usize| -> Vec<weasel_tsf_rs::cand::Candidate> {
            (0..n)
                .map(|i| weasel_tsf_rs::cand::Candidate {
                    text: format!("候选{}", i + 1),
                    // 一半带注释（模拟以形查音的拼音 / z 反查的编码）
                    comment: if i % 2 == 0 {
                        format!("py{}", i)
                    } else {
                        String::new()
                    },
                })
                .collect()
        };

        for n in [1usize, 2, 3, 5, 10] {
            let cands = make(n);
            let pt = windows::Win32::Foundation::POINT { x: 400, y: 300 };
            w.show(&cands, pt, None);

            // 泵一轮消息，让 WM_PAINT 有机会执行。
            let mut msg = MSG::default();
            let mut pumped = 0;
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
                pumped += 1;
                if pumped > 50 {
                    break;
                }
            }

            let visible = IsWindowVisible(w.hwnd()).as_bool();
            let mut rc = windows::Win32::Foundation::RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(w.hwnd(), &mut rc);
            let mut cr = windows::Win32::Foundation::RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(w.hwnd(), &mut cr);
            println!(
                "  n={n:2}  visible={visible}  窗口=({},{} {}x{})  客户区={}x{}  消息={pumped}",
                rc.left,
                rc.top,
                rc.right - rc.left,
                rc.bottom - rc.top,
                cr.right - cr.left,
                cr.bottom - cr.top
            );
        }

        // 多停一会儿，方便肉眼看窗口。
        println!();
        println!("窗口会存在 5 秒，观察最后一个（n=10，应为 10 行）。");
        let start = std::time::Instant::now();
        while start.elapsed().as_secs() < 5 {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        let _ = GetMessageW;
        println!("结束");
    }
}
