//! 采集完整 ctx.cand 串（PowerShell 运行），供 boost 序列化格式对拍。

use weasel_core::pipe::PipeClient;

const IPC_START: u32 = 0x8002;
const IPC_END: u32 = 0x8003;
const IPC_KEY: u32 = 0x8004;

fn main() {
    let user = std::env::var("USERNAME").unwrap_or_default();
    let pipe = match PipeClient::connect(&user, "WeaselNamedPipe") {
        Ok(p) => p,
        Err(e) => {
            eprintln!("连接失败（请用 PowerShell）：{e:?}");
            std::process::exit(2);
        }
    };
    let tr = |msg: u32, wp: u32, lp: u32| -> Vec<u8> {
        let mut b = [0u8; 12];
        b[0..4].copy_from_slice(&msg.to_le_bytes());
        b[4..8].copy_from_slice(&wp.to_le_bytes());
        b[8..12].copy_from_slice(&lp.to_le_bytes());
        if pipe.write(&b).is_err() {
            return Vec::new();
        }
        pipe.read(16384).unwrap_or_default()
    };
    let r = tr(IPC_START, 0, 0);
    let sid = if r.len() >= 4 {
        u32::from_le_bytes([r[0], r[1], r[2], r[3]])
    } else {
        0
    };

    for (name, keys) in [
        ("k", vec![0x6Bu32]),
        ("kh", vec![0x6B, 0x68]),
        ("khlg", vec![0x6B, 0x68, 0x6C, 0x67]),
        ("num1234", vec![0x5C, 0x31, 0x32, 0x33, 0x34]),
    ] {
        for &kc in &keys {
            let r = tr(IPC_KEY, kc, sid);
            if r.len() < 4 {
                continue;
            }
            let units: Vec<u16> = r[4..]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let text = String::from_utf16_lossy(&units);
            if let Some(line) = text.lines().find(|l| l.starts_with("ctx.cand=")) {
                let cand = &line["ctx.cand=".len()..];
                println!("=== {name} cand_len={} ===", cand.chars().count());
                println!("{cand}");
            }
        }
    }
    tr(IPC_END, 0, sid);
}
