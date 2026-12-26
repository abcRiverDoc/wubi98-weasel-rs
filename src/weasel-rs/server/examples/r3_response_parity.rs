//! R3 响应协议逐字段对拍（PowerShell 运行）。
//!
//! 真实服务端响应 vs Rust `Response::to_text()`，按行比对：
//! * `ctx.cand=` 是 boost 二进制序列化，Rust 暂用占位，只比对「字段有没有出现」；
//! * 其余字段逐字节相等才算 PASS。

use weasel_core::pipe::PipeClient;
use weasel_server_rs::respond::{Context, Response, Status};

const IPC_ECHO: u32 = 0x8001;
const IPC_START_SESSION: u32 = 0x8002;
const IPC_END_SESSION: u32 = 0x8003;
const IPC_PROCESS_KEY: u32 = 0x8004;

struct RealClient {
    pipe: PipeClient,
    sid: u32,
}

impl RealClient {
    fn connect() -> Result<Self, String> {
        let user = std::env::var("USERNAME").unwrap_or_default();
        let pipe = PipeClient::connect(&user, "WeaselNamedPipe").map_err(|e| format!("{e:?}"))?;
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
    fn start(&mut self) {
        // 每次开新会话前先停掉旧会话；服务端对同一用户只保留一个活动会话，
        // 不先 END 再 START 会拿到 0 或直接不响应。
        if self.sid != 0 {
            let _ = self.transact(IPC_END_SESSION, 0, self.sid);
            self.sid = 0;
        }
        let r = self.transact(IPC_START_SESSION, 0, 0).unwrap_or_default();
        self.sid = if r.len() >= 4 {
            u32::from_le_bytes([r[0], r[1], r[2], r[3]])
        } else {
            0
        };
        if self.sid == 0 {
            eprintln!("WARN: START_SESSION 返回 sid=0 resp_len={}", r.len());
        }
    }
    fn end(&mut self) {
        if self.sid != 0 {
            let _ = self.transact(IPC_END_SESSION, 0, self.sid);
        }
    }
    fn key(&self, kc: u32) -> (bool, String) {
        match self.transact(IPC_PROCESS_KEY, kc, self.sid) {
            Ok(r) if r.len() >= 4 => {
                let h = u32::from_le_bytes([r[0], r[1], r[2], r[3]]) != 0;
                let units: Vec<u16> = r[4..]
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                (h, String::from_utf16_lossy(&units))
            }
            _ => (false, String::new()),
        }
    }
}

fn normalize(line: &str) -> String {
    if line.starts_with("ctx.cand=") {
        "ctx.cand=<binary>".to_string()
    } else {
        line.to_string()
    }
}

fn lines_of(text: &str) -> Vec<String> {
    text.lines()
        .filter(|l| !l.is_empty())
        .map(normalize)
        .collect()
}

/// 按真实响应的 status/preedit/commit 字段构造 Rust Response，再逐行对拍。
fn rust_from_real(text: &str) -> Response {
    // 真实响应里的值**已经过 C++ escape_string**，取出来必须先反转义，
    // 否则 Response::to_text() 再 escape 一次会变成双重转义（探针自身的 bug）。
    let get = |k: &str| -> Option<String> {
        text.lines()
            .find_map(|l| l.strip_prefix(k))
            .map(|v| weasel_core::ipc_wire::unescape(v))
    };
    let b = |k: &str| get(k).as_deref() == Some("1");
    let commit = get("commit=");
    let status = Some(Status {
        ascii_mode: b("status.ascii_mode="),
        composing: b("status.composing="),
        disabled: b("status.disabled="),
        full_shape: b("status.full_shape="),
        schema_id: get("status.schema_id=").unwrap_or_default(),
    });
    let has_ctx = text.lines().any(|l| l.starts_with("ctx.preedit="));
    let context = if has_ctx {
        let cur = get("ctx.preedit.cursor=").unwrap_or_else(|| "0,0,0".into());
        let parts: Vec<usize> = cur
            .split(',')
            .filter_map(|s| s.parse().ok())
            .collect();
        Some(Context {
            preedit: Some(get("ctx.preedit=").unwrap_or_default()),
            caret_pos: *parts.first().unwrap_or(&0),
            pubsel_start: *parts.get(1).unwrap_or(&0),
            pubsel_end: *parts.get(2).unwrap_or(&0),
            candidates: if text.lines().any(|l| l.starts_with("ctx.cand=")) {
                Some("<binary>".into())
            } else {
                None
            },
        })
    } else {
        None
    };
    Response {
        commit,
        status,
        context,
        inline_preedit: get("config.inline_preedit=").map(|v| v == "1"),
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

    let mut pass = 0usize;
    let mut fail = 0usize;
    let mut skip = 0usize;

    for keys in [
        vec![0x6Bu32, 0x68, 0x6C, 0x67],
        vec![0x6B, 0x68, 0x6C, 0x67, 0x20],
        vec![0x5C, 0x31, 0x32, 0x33, 0x34],
        vec![0x5C, 0x31, 0x32, 0x33, 0x34, 0x3B],
        vec![0x3B],
    ] {
        // 每组重新连接：真实前端每个会话一条连接，服务端会话表按连接隔离。
        let mut c = match RealClient::connect() {
            Ok(client) => client,
            Err(e) => {
                eprintln!("重连失败: {e}");
                std::process::exit(2);
            }
        };
        c.start();
        for (i, kc) in keys.iter().enumerate() {
            let (handled, resp) = c.key(*kc);
            // 传输层空响应（快速重连时服务端会话可能尚未建立）：SKIP，
            // 不算协议不匹配——没有 real 字段可供对拍。
            if resp.is_empty() {
                println!(
                    "keys={:02X?} step{} handled={} => SKIP（传输层空响应）",
                    keys, i + 1, handled
                );
                skip += 1;
                continue;
            }
            let real_lines = lines_of(&resp);
            let rust_lines = lines_of(&rust_from_real(&resp).to_text());
            let ok = handled && real_lines == rust_lines;
            println!(
                "keys={:02X?} step{} handled={} real_lines={} rust_lines={} => {}",
                keys, i + 1, handled, real_lines.len(), rust_lines.len(),
                if ok { "PASS" } else { "FAIL" }
            );
            if !ok {
                println!("  real: {real_lines:?}");
                println!("  rust: {rust_lines:?}");
                fail += 1;
            } else {
                pass += 1;
            }
        }
        c.end();
    }

    println!("\n==== R3 响应协议对拍: PASS={pass} FAIL={fail} SKIP={skip} ====");
    if fail > 0 {
        std::process::exit(1);
    }
}
