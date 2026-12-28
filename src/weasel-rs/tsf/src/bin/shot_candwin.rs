//! 单次绘制 + 真实候选的视觉验证程序（不参与交付，仅本地截图用）。
//!
//! 为什么单独写：`test_candwin` 会循环 n=1..10 反复 `show()`，
//! 分层窗在小尺寸变大尺寸时旧像素会残留，截图里看起来"文字叠在球上"，
//! 无法判断字号/折行/居中到底对不对。这里只画一次，候选也是真实文本：
//! 2 字词、4 字词、英文长串（用户要求 `<占位邮箱>` 能折三行）。
#![allow(non_snake_case)]

fn main() {
    // **2026-11-28 10:35 测试用**：让预览进程和真实宿主（EmEditor / Chromium）一样
    // 是 per-monitor-v2，否则本进程 DPI 不感知，坐标会被系统按缩放虚拟化，
    // 量出来的位置/尺寸全是错的（之前窗口跑到 y=1806 就是 1204×1.5）。
    unsafe {
        use windows::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
        };

        let w = match weasel_tsf_rs::candidate_window::CandidateWindow::new() {
            Some(w) => w,
            None => {
                println!("窗口创建失败");
                std::process::exit(1);
            }
        };

        // (候选文本, 注释)。注释用来验证「z 反查候选后面带字根」那条注释带：
        // 有注释的会多出一行小字，没注释的不会多占空间。
        // **2026-11-28 10:20 预览用**：改成普通五笔候选（无注释），
        // 与用户实际打字时看到的形态一致 —— 单字 + 双字各一组。
        // 原来那组全是带 comment 的（khlg 等），走的是「球内三层 + 候选在球外」
        // 的拆字形态，截图会误导。
        let items = [
            ("日行一善", ""),
            ("禽蛋类", ""),
            ("中华人民共和国", ""),
            ("<占位邮箱>", ""),
            ("00000000000", ""),
            ("在", ""),
        ];
        let cands: Vec<weasel_tsf_rs::cand::Candidate> = items
            .iter()
            .map(|(t, cm)| weasel_tsf_rs::cand::Candidate {
                text: (*t).to_string(),
                comment: (*cm).to_string(),
            })
            .collect();

        let pt = windows::Win32::Foundation::POINT { x: 500, y: 300 };
        w.show(&cands, pt, None);

        println!("单次绘制 12 秒，候选 6 个（2字/4字/email/2字/2字/2字）");
        let start = std::time::Instant::now();
        while start.elapsed().as_secs() < 12 {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        println!("结束");
    }
}
