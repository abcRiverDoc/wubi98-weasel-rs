//! R3 响应协议 golden 采集器（PowerShell 运行）。
//!
//! 连真实 C++ 服务端，按预设序列送键，把每次响应按字段拆开写到 stdout，
//! 作为 Rust `respond` 模块逐字段对齐的基准。

use weasel_core::pipe::PipeClient;

const IPC_ECHO: u32 = 0x8001;
const IPC_START_SESSION: u32 = 0x8002;
const IPC_END_SESSION: u32 = 0x8003;
const IPC_PROCESS_KEY: u32 = 0x8004;
const PIPE_NAME: &str = "WeaselNamedPipe";

struct RealClient {
    pipe: PipeClient,
    sid: u32,
}

impl RealClient {
    fn connect() -> Result<Self, String> {
        let user = std::env::var("USERNAME").unwrap_or_default();
        let pipe = PipeClient::connect(&user, PIPE_NAME).map_err(|e| format!("{e:?}"))?;
        Ok(Self { pipe, sid: 0 })
    }

    fn transact(&self, msg: u32, wp: u32, lp: u32) -> Result<Vec<u8>, String> {
        let mut buf = [0u8; 12];
        buf[0..4].copy_from_slice(&msg.to_le_bytes());
        buf[4..8].copy_from_slice(&wp.to_le_bytes());
        buf[8..12].copy_from_slice(&lp.to_le_bytes());
        self.pipe.write(&buf).map_err(|e| format!("write:{e:?}"))?;
        self.pipe.read(16384).map_err(|e| format!("read:{e:?}"))
    }

    fn start_session(&mut self) {
        let r = self.transact(IPC_START_SESSION, 0, 0).unwrap_or_default();
        self.sid = if r.len() >= 4 {
            u32::from_le_bytes([r[0], r[1], r[2], r[3]])
        } else {
            0
        };
    }

    fn end_session(&mut self) {
        if self.sid != 0 {
            let _ = self.transact(IPC_END_SESSION, 0, self.sid);
        }
    }

    fn key(&self, keycode: u32) -> (bool, String) {
        let ev = keycode;
        match self.transact(IPC_PROCESS_KEY, ev, self.sid) {
            Ok(r) if r.len() >= 4 => {
                let handled = u32::from_le_bytes([r[0], r[1], r[2], r[3]]) != 0;
                let units: Vec<u16> = r[4..]
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                (handled, String::from_utf16_lossy(&units))
            }
            _ => (false, String::new()),
        }
    }
}

fn main() {
    let mut c = match RealClient::connect() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("连不上服务端（请用 PowerShell）：{e}");
            std::process::exit(2);
        }
    };
    if !c.transact(IPC_ECHO, 0, 0).map(|r| !r.is_empty()).unwrap_or(false) {
        std::process::exit(2);
    }

    let sequences: Vec<(&str, Vec<u32>)> = vec![
        (
            "五笔 khlg + 空格",
            vec![0x6B, 0x68, 0x6C, 0x67, 0x20],
        ),
        (
            "五笔 khlg 出候选",
            vec![0x6B, 0x68, 0x6C, 0x67],
        ),
        (
            "大写数字 \\1234 ;",
            vec![0x5C, 0x31, 0x32, 0x33, 0x34, 0x3B],
        ),
        (
            "标点 ; 单独",
            vec![0x3B],
        ),
    ];

    for (name, keys) in sequences {
        c.start_session();
        println!("\n========== {name} ==========");
        for (i, kc) in keys.iter().enumerate() {
            let (handled, resp) = c.key(*kc);
            println!("--- 第{}键 0x{kc:02X} handled={handled} ---", i + 1);
            for line in resp.lines() {
                // ctx.cand 是 boost 二进制序列化，只打字段名前 120 字符。
                if let Some(v) = line.strip_prefix("ctx.cand=") {
                    let preview: String = v.chars().take(120).collect();
                    println!("  ctx.cand=<{} chars> {}", v.len(), preview);
                } else if !line.is_empty() {
                    println!("  {line}");
                }
            }
        }
        c.end_session();
    }
}
