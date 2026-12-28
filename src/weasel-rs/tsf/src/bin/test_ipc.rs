//! 通过 IPC 验证按键序列 → 候选，对比不同修饰键掩码的影响。
//!
//! ```text
//! cargo run --release --bin test_ipc -- xxvk
//! ```

fn main() {
    let seq = std::env::args().nth(1).unwrap_or_else(|| "xxvk".to_string());

    let mut client = match weasel_tsf_rs::client::Client::connect() {
        Ok(c) => c,
        Err(e) => {
            println!("连服务端失败: {e}");
            std::process::exit(1);
        }
    };
    if !client.echo() || !client.start_session() {
        println!("会话建立失败");
        std::process::exit(2);
    }
    println!("=== 序列 {seq:?}（sid={}）===\n", client.session_id);

    // 三种掩码各跑一遍全新会话，看候选数是否受影响。
    for (name, mask) in [("mask=0", 0u32), ("LOCK_MASK", 1 << 1), ("SHIFT_MASK", 1 << 0)] {
        // 重新开会话，保证状态干净。
        client.end_session();
        if !client.start_session() {
            println!("{name}: 开会话失败");
            continue;
        }
        print!("  {name:<12}");
        let mut last: Vec<String> = Vec::new();
        for ch in seq.chars() {
            // keysym 就是 ASCII 值（`khlg` 能跑通用的是 107 而不是 VK 75），
            // 所以反斜杠直接传 0x5C；传 VK_OEM_5(0xDC) 引擎不认。
            let code = ch as u32;
            let (_h, resp) = client.process_key(code | (mask << 16));
            let text = weasel_tsf_rs::client::decode_response(&resp);
            let cands = text
                .lines()
                .find_map(|l| l.strip_prefix("ctx.cand="))
                .map(weasel_tsf_rs::cand::parse_candidates)
                .unwrap_or_default();
            print!(" '{ch}'→{}", cands.len());
            last = cands
                .iter()
                .map(|c| {
                    if c.comment.is_empty() {
                        c.text.clone()
                    } else {
                        format!("{}({})", c.text, c.comment)
                    }
                })
                .collect();
        }
        println!();
        if !last.is_empty() {
            print!("        末位候选: ");
            for t in last.iter().take(8) {
                print!("[{t}] ");
            }
            println!();
        }
    }
    client.end_session();
    println!();
    println!("（末位数字 = 该键之后的候选数；0 表示查不到）");
}
