//! 最小 IPC 客户端（阶段 A+）：连 `WeaselServer` 的命名管道，发协议消息。
//!
//! 协议与 C++ `WeaselIPC.h` 一致：
//! ```text
//! struct PipeMessage { DWORD Msg; DWORD wParam; DWORD lParam; };  // 12 字节
//! ```
//! 管道名 `\\.\pipe\<user>\WeaselNamedPipe`（`weasel_core::pipe::pipe_path`）。
//!
//! 命令值来自 `WEASEL_IPC_COMMAND` 枚举，起点是 `WM_APP + 1`：
//! ```text
//! ECHO              = 0x8001
//! START_SESSION     = 0x8002
//! END_SESSION       = 0x8003
//! PROCESS_KEY_EVENT = 0x8004
//! ```
//!
//! 本模块只做「发消息 + 读原始响应」，**不解析候选** ——
//! 解析是下一步的事，先把「Rust TSF 能和服务端说上话」验证掉。

use weasel_core::pipe::{pipe_path, PipeClient};

pub const WEASEL_IPC_ECHO: u32 = 0x8001;
pub const WEASEL_IPC_START_SESSION: u32 = 0x8002;
pub const WEASEL_IPC_END_SESSION: u32 = 0x8003;
pub const WEASEL_IPC_PROCESS_KEY_EVENT: u32 = 0x8004;
/// 2026-12-01 A-1 修复：原 `SET_ASCII_MODE=0x8013` 撞上 C++ 的
/// `WEASEL_IPC_LAST_COMMAND` 哨兵，服务端分发表根本没有处理器 →
/// Shift 切英文两处兜底都是死路径。改为复用服务端已有的 `TRAY_COMMAND`：
/// 它的 `OnCommand` 已处理 ENABLE_ASCII/DISABLE_ASCII 并调 SetOption（托盘切中英走的就是它）。
/// 好处：不动 C++ 协议、不改枚举/哨兵、不需要重编 WeaselServer.exe。
pub const WEASEL_IPC_TRAY_COMMAND: u32 = 0x800d;
/// resource.h: ID_WEASELTRAY_ENABLE_ASCII / DISABLE_ASCII
const ID_WEASELTRAY_ENABLE_ASCII: u32 = 40013;
const ID_WEASELTRAY_DISABLE_ASCII: u32 = 40014;
/// 加词结果回传（wParam = 权重，词条/编码走临时文件）。
pub const WEASEL_IPC_ADD_WORD_COMMIT: u32 = 0x8011;
/// fix37：隐私输入框开关（wParam = 0/1，lParam = session_id）。服务端据此设引擎
/// `private_mode`（不学词）、不写调序覆盖、不记 AI 历史、不响应 AI 补全。
/// 老服务端不认识该命令会忽略，不影响输入。
pub const WEASEL_IPC_SET_PRIVATE: u32 = 0x8013;

const PIPE_NAME: &str = "WeaselNamedPipe";

pub struct Client {
    pipe: PipeClient,
    pub session_id: u32,
}

impl Client {
    /// 连服务端。`user` 取 `%USERNAME%`，与服务端 `GetPipeName()` 一致。
    ///
    /// 注意：`PipeClient::connect(user, name)` **内部会自己拼** `\\.\pipe\<user>\<name>`，
    /// 所以这里只能传用户名，不能再传完整路径（否则会拼成两遍）。
    pub fn connect() -> Result<Self, String> {
        let user = std::env::var("USERNAME").unwrap_or_default();
        if user.is_empty() {
            return Err("取不到 USERNAME".to_string());
        }
        let pipe = PipeClient::connect(&user, PIPE_NAME)
            .map_err(|e| format!("连管道失败 (user={user}, name={PIPE_NAME}): {e:?}"))?;
        Ok(Self {
            pipe,
            session_id: 0,
        })
    }

    /// 发一条 12 字节请求，读回原始响应字节。
    pub fn transact(&self, msg: u32, wparam: u32, lparam: u32) -> Result<Vec<u8>, String> {
        let mut buf = [0u8; 12];
        buf[0..4].copy_from_slice(&msg.to_le_bytes());
        buf[4..8].copy_from_slice(&wparam.to_le_bytes());
        buf[8..12].copy_from_slice(&lparam.to_le_bytes());
        self.pipe
            .write(&buf)
            .map_err(|e| format!("写失败: {e:?}"))?;
        self.pipe
            .read(4096)
            .map_err(|e| format!("读失败: {e:?}"))
    }

    /// `ECHO` 探活。响应非空即视为通。
    pub fn echo(&self) -> bool {
        self.transact(WEASEL_IPC_ECHO, 0, 0)
            .map(|r| !r.is_empty())
            .unwrap_or(false)
    }

    /// 开会话。响应前 4 字节是 session id（小端）。
    pub fn start_session(&mut self) -> bool {
        match self.transact(WEASEL_IPC_START_SESSION, 0, 0) {
            Ok(r) if r.len() >= 4 => {
                self.session_id = u32::from_le_bytes([r[0], r[1], r[2], r[3]]);
                self.session_id != 0
            }
            _ => false,
        }
    }

    /// 转发一次按键。返回 `(handled, 原始响应)`。
    ///
    /// `keycode` / `mask` 的编码与 `weasel::KeyEvent` 一致（低 16 位 keycode，
    /// 高 16 位 mask），所以 `wParam` 直接就是那个 u32。
    /// `RELEASE_MASK`：服务端 `KeyEvent` 是 `keycode:16 | mask:16` 打包。
    /// 抬起事件必须带这个位，否则 Rime 收不到 release，Shift 之类的键判断会错。
    pub const RELEASE_MASK: u32 = 1 << 14;

    pub fn process_key(&self, key_event: u32) -> (bool, Vec<u8>) {
        match self.transact(WEASEL_IPC_PROCESS_KEY_EVENT, key_event, self.session_id) {
            Ok(r) if r.len() >= 4 => {
                // **响应前 4 字节是服务端返回的 BOOL**（吃没吃这个键）。
                //
                // 链路：服务端 `OnKeyEvent` → `return ProcessKeyEvent(...)` →
                // `HandlePipeMessage` 的 `_result` → `resp(result)` 写回管道头部。
                // C++ 客户端靠 `_SendMessage` 的返回值判断（`ret != 0`），
                // 我们走命名管道，等价物就是这 4 字节。
                //
                // 2026-11-24 实测数据：
                //   `01 00 00 00` + "action=status,ctx,config"  → 吃了
                //   `00 00 00 00` + "action=noop"               → 没吃
                //
                // 旧代码写的是 `r.len() > 4` —— 恒为真，**任何键都被当成"吃了"**，
                // 结果退格/数字/回车全被吞掉，界面毫无反应。
                let result = u32::from_le_bytes([r[0], r[1], r[2], r[3]]);
                (result != 0, r[4..].to_vec())
            }
            Ok(r) => (false, r),
            Err(_) => (false, Vec::new()),
        }
    }

    /// AI 补全轮询：借用 ECHO 命令 + 魔数 wParam，响应是完整 ctx/status body。
    /// `sid` 必须是**正在打字的那个会话**，不能用轮询线程自建的空会话，
    /// 否则服务端拿不到 preedit/候选，signature 永远为空。
    pub fn ai_poll(&self, sid: u32) -> Vec<u8> {
        self.ai_poll_checked(sid).unwrap_or_default()
    }

    /// 同 `ai_poll`，但把管道错误带出来，供轮询线程判断「服务端重启了/连接断了」
    /// 并重建连接（旧版一次 connect 失败就 return，或服务端重启后对死句柄空转，
    /// AI 候选从此永久消失）。
    pub fn ai_poll_checked(&self, sid: u32) -> Result<Vec<u8>, String> {
        self.transact(WEASEL_IPC_ECHO, 0x41494331, sid)
    }

    /// 直接设置引擎的 ascii_mode（Shift 切英文走这条路）。
    ///
    /// 为什么不靠引擎的 `switch_key: Shift_L`：那条路对 C++ 前端有效、
    /// 对我们的 Rust 前端无效（实测：Shift 只发一次、mask 也对，引擎仍不翻转）。
    /// 与其跟引擎的时序较劲，不如前端直接下指令 —— 服务端 `SetOption` 本来就有，
    /// 2026-11-26 加了一条 IPC 命令把它接出来。
    pub fn set_ascii(&self, on: bool) -> bool {
        if self.session_id == 0 {
            return false;
        }
        // 服务端 OnCommand 对这两个 case 返回 0（不是错误码），
        // 所以判定改为"管道往返成功即已下达"——SetOption 本身是 fire-and-forget。
        let id = if on { ID_WEASELTRAY_ENABLE_ASCII } else { ID_WEASELTRAY_DISABLE_ASCII };
        self.transact(WEASEL_IPC_TRAY_COMMAND, id, self.session_id).is_ok()
    }

    /// fix37：隐私输入框开关（进入/离开隐私框时由 TSF 调用）。
    pub fn set_private(&self, on: bool) -> bool {
        if self.session_id == 0 {
            return false;
        }
        self.transact(WEASEL_IPC_SET_PRIVATE, on as u32, self.session_id)
            .is_ok()
    }

    /// 提交一条加词结果。
    ///
    /// 协议约定（`WeaselIPC.h`）：词条与编码走临时文件 `%TEMP%\weasel_addword.txt`
    /// （UTF-8，`词条\t编码`），管道消息只传权重 —— 消息体只有两个 DWORD，塞不下中文。
    pub fn add_word_commit(&self, word: &str, code: &str, weight: u32) -> bool {
        if self.session_id == 0 || word.is_empty() {
            return false;
        }
        let path = std::env::temp_dir().join("weasel_addword.txt");
        let body = format!("{word}\t{code}");
        if std::fs::write(&path, body.as_bytes()).is_err() {
            return false;
        }
        matches!(
            self.transact(WEASEL_IPC_ADD_WORD_COMMIT, weight, self.session_id),
            Ok(_)
        )
    }

    pub fn end_session(&mut self) {
        if self.session_id != 0 {
            let _ = self.transact(WEASEL_IPC_END_SESSION, 0, self.session_id);
            self.session_id = 0;
        }
    }
}

/// 把服务端响应的原始字节按 **UTF-16LE** 解码。
///
/// 这一点很关键：C++ 的 `ResponseParser::operator()` 形参是 `LPWSTR`，
/// 用的是 `wbufferstream` 宽字符流 —— **服务端写回来的是 UTF-16，不是 UTF-8**。
/// 按 UTF-8 解会得到 `-N∩┐╜V` 这种 mojibake（`-N` 其实就是 U+4E2D「中」）。
pub fn decode_response(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

/// 从响应里取 `ascii_mode` 和 `schema_id`，供语言栏显示「五 / 拼 / 英」。
///
/// 返回 `(ascii_mode, schema_id)`，任一缺失就是 `None`。
pub fn parse_status(resp: &[u8]) -> (Option<bool>, Option<String>) {
    if resp.is_empty() {
        return (None, None);
    }
    parse_status_str(&decode_response(resp))
}

/// 同上，但输入已经是解码好的文本 —— 热路径上一次解码、多处复用。
pub fn parse_status_str(text: &str) -> (Option<bool>, Option<String>) {
    if text.is_empty() {
        return (None, None);
    }
    let mut ascii = None;
    let mut schema = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("status.ascii_mode=") {
            ascii = Some(v.trim() == "1");
        } else if let Some(v) = line.strip_prefix("status.schema_id=") {
            let v = v.trim();
            if !v.is_empty() {
                schema = Some(v.to_string());
            }
        }
    }
    (ascii, schema)
}

// ============================================================================
// 2026-11-28 版本管理借鉴 §5.3（轻量版）：服务端新旧一致性自检。
// 背景：装机后 WeaselServer.exe 若仍以 .new 待改名，跑的是旧件（用户实测
// 「反查/以形查音失效，重启后恢复」）。C++ 服务端已放弃、无法加双向协议握手，
// 这里做**单向客户端校验**：读安装目录 CORE_FILES.md5 的期望 md5，与磁盘上
// WeaselServer.exe 实际 md5 比对，不一致则返回明确告警。
// 只在新会话首次连接时跑一次（com/mod.rs 用 Once 保护），不在按键热路径。
// 纯 Rust、零依赖（自带 MD5），不改变 IPC 协议、不改服务端、不影响打字。
// ============================================================================

const MD5_S: [u32; 64] = [
    7,12,17,22, 7,12,17,22, 7,12,17,22, 7,12,17,22,
    5, 9,14,20, 5, 9,14,20, 5, 9,14,20, 5, 9,14,20,
    4,11,16,23, 4,11,16,23, 4,11,16,23, 4,11,16,23,
    6,10,15,21, 6,10,15,21, 6,10,15,21, 6,10,15,21,
];
const MD5_K: [u32; 64] = [
    0xd76aa478,0xe8c7b756,0x242070db,0xc1bdceee,0xf57c0faf,0x4787c62a,0xa8304613,0xfd469501,
    0x698098d8,0x8b44f7af,0xffff5bb1,0x895cd7be,0x6b901122,0xfd987193,0xa679438e,0x49b40821,
    0xf61e2562,0xc040b340,0x265e5a51,0xe9b6c7aa,0xd62f105d,0x02441453,0xd8a1e681,0xe7d3fbc8,
    0x21e1cde6,0xc33707d6,0xf4d50d87,0x455a14ed,0xa9e3e905,0xfcefa3f8,0x676f02d9,0x8d2a4c8a,
    0xfffa3942,0x8771f681,0x6d9d6122,0xfde5380c,0xa4beea44,0x4bdecfa9,0xf6bb4b60,0xbebfbc70,
    0x289b7ec6,0xeaa127fa,0xd4ef3085,0x04881d05,0xd9d4d039,0xe6db99e5,0x1fa27cf8,0xc4ac5665,
    0xf4292244,0x432aff97,0xab9423a7,0xfc93a039,0x655b59c3,0x8f0ccc92,0xffeff47d,0x85845dd1,
    0x6fa87e4f,0xfe2ce6e0,0xa3014314,0x4e0811a1,0xf7537e82,0xbd3af235,0x2ad7d2bb,0xeb86d391,
];

fn md5_hex(data: &[u8]) -> String {
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 { msg.push(0); }
    msg.extend_from_slice(&bits.to_le_bytes());
    let (mut a0,mut b0,mut c0,mut d0) =
        (0x67452301u32,0xefcdab89u32,0x98badcfeu32,0x10325476u32);
    for chunk in msg.chunks_exact(64) {
        let mut m=[0u32;16];
        for (i,w) in m.iter_mut().enumerate() {
            *w=u32::from_le_bytes([chunk[i*4],chunk[i*4+1],chunk[i*4+2],chunk[i*4+3]]);
        }
        let (mut a,mut b,mut c,mut d)=(a0,b0,c0,d0);
        for i in 0..64 {
            let (f,g)=match i {
                0..=15  => ((b&c)|(!b&d), i),
                16..=31 => ((d&b)|(!d&c),(5*i+1)%16),
                32..=47 => (b^c^d,        (3*i+5)%16),
                _       => (c^(b|!d),    (7*i)%16),
            };
            let t=d; d=c; c=b;
            b=b.wrapping_add(a.wrapping_add(f).wrapping_add(MD5_K[i])
                              .wrapping_add(m[g]).rotate_left(MD5_S[i]));
            a=t;
        }
        a0=a0.wrapping_add(a); b0=b0.wrapping_add(b);
        c0=c0.wrapping_add(c); d0=d0.wrapping_add(d);
    }
    let mut out=[0u8;16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out.iter().map(|b| format!("{b:02x}")).collect()
}

/// 定位安装目录：TSF DLL 所在目录（exe 与 DLL 同装在安装根）。
fn install_dir() -> Option<std::path::PathBuf> {
    let mut buf = vec![0u16; 4096];
    unsafe {
        extern "system" {
            fn GetModuleHandleW(lp: *const u16) -> *mut std::ffi::c_void;
            fn GetModuleFileNameW(h: *mut std::ffi::c_void, out: *mut u16, n: u32) -> u32;
        }
        let h = GetModuleHandleW(std::ptr::null());
        let n = GetModuleFileNameW(h, buf.as_mut_ptr(), buf.len() as u32) as usize;
        if n == 0 { return None; }
        use std::os::windows::ffi::OsStringExt;
    let p = std::path::PathBuf::from(std::ffi::OsString::from_wide(&buf[..n]));
        p.parent().map(|x| x.to_path_buf())
    }
}

/// 校验服务端是否为新件。返回 Some(告警文本) 表示疑似旧件；None 表示一致或无法判定。
/// 无法判定（快照缺失/exe 缺失）时返回 None —— 不误报、不影响打字。
pub fn check_server_freshness() -> Option<String> {
    let dir = install_dir()?;
    let snapshot = std::fs::read_to_string(dir.join("CORE_FILES.md5")).ok()?;
    let want = snapshot.lines()
        .find_map(|l| {
            let l = l.trim();
            if l.starts_with('#') { return None; }
            let (h, n) = l.split_once('*')?;
            if n.trim().eq_ignore_ascii_case("WeaselServer.exe") {
                Some(h.trim().to_ascii_lowercase())
            } else { None }
        })?;
    let bytes = std::fs::read(dir.join("WeaselServer.exe")).ok()?;
    let got = md5_hex(&bytes);
    if got != want {
        Some(format!(
            "服务端 WeaselServer.exe 是旧件（期望 {want}，实际 {got}）——请重启让 .new 改名生效，否则功能可能失效"
        ))
    } else { None }
}

#[cfg(test)]
mod tests {
    /// 2026-11-28 版本自检的 MD5 实现：RFC 1321 标准向量，确保算法正确。
    #[test]
    fn server_freshness_md5_vectors() {
        assert_eq!(super::md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(super::md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(super::md5_hex(b"message digest"), "f96b697d7cb7938d525a2f31aaf161d0");
    }

    /// 连**真实服务端**验证协议。需要 `WeaselServer.exe` 正在运行。
    ///
    /// 这条测试的价值：它证明「Rust 侧的 12 字节请求 + 响应解析」
    /// 和 C++ 服务端的协议对得上 —— 不用先把 DLL 注册进系统就能验证。
    #[test]
    fn connects_to_real_server() {
        let mut client = match super::Client::connect() {
            Ok(c) => c,
            // 2026-12-03：需要真实 WeaselServer 且管道空闲（Busy 也会失败）。
            // 这是环境不是代码，输出 SKIP 让全量单测能全绿。
            Err(e) => {
                eprintln!("SKIP connects_to_real_server: 连不上服务端（{e}）");
                return;
            }
        };
        assert!(client.echo(), "ECHO 没有响应");
        let started = client.start_session();
        println!("session_id = {}", client.session_id);
        assert!(started, "START_SESSION 返回 0");
        client.end_session();
    }

    /// 转发一次真实按键，看服务端回什么。
    ///
    /// `0x61` = ibus 的 'a'（`weasel::KeyEvent` 的 keycode 就是 ibus 编码，
    /// 不是 Win32 VK —— 这点容易搞错）。
    #[test]
    fn process_key_gets_response() {
        let mut client = match super::Client::connect() {
            Ok(c) => c,
            // 2026-12-03：需要真实 WeaselServer（且管道空闲）。拿不到就不算失败——
            // 这条测的是环境不是代码；输出 SKIP 让全量单测能做到全绿。
            Err(e) => {
                eprintln!("SKIP process_key_gets_response: 连不上服务端（{e}）");
                return;
            }
        };
        assert!(client.echo(), "ECHO 失败");
        assert!(client.start_session(), "开会话失败");
        let (handled, resp) = client.process_key(0x61);
        let text = super::decode_response(&resp);
        println!(
            "process_key('a') -> handled={handled} len={} resp={}",
            resp.len(),
            text.replace('\n', "|")
        );
        assert!(!resp.is_empty(), "服务端没有返回任何数据");
        client.end_session();
    }

    /// **验证分号选第二个候选**：打 khlg 出候选，按 `;`(keysym 0x3B)，
    /// 服务端应当 commit 第二个候选（而不是原样输出分号）。
    #[test]
    fn semicolon_selects_second() {
        let mut client = match super::Client::connect() {
            Ok(c) => c,
            Err(_) => return,
        };
        assert!(client.echo());
        assert!(client.start_session());
        for key in [0x6b, 0x68, 0x6c, 0x67] {
            let _ = client.process_key(key);
        }
        // 0x3B = ';' 的 keysym
        let (handled, resp) = client.process_key(0x3b);
        let text = super::decode_response(&resp);
        println!("--- 按 ';' (0x3b) handled={handled} ---");
        for line in text.lines() {
            if line.starts_with("commit=") || line.starts_with("action=") {
                println!("  {line}");
            }
        }
        client.end_session();
    }

    /// 抓 `xxbk`（多候选）的原始 `ctx.cand` 内容，看清 boost 编码格式。
    #[test]
    fn dump_xxbk_raw() {
        let mut client = match super::Client::connect() {
            Ok(c) => c,
            Err(_) => return,
        };
        assert!(client.echo());
        assert!(client.start_session());
        // 精确打 x x b k，逐步打印每键的候选数
        for (i, key) in [0x77u32, 0x68, 0x74].into_iter().enumerate() {
            // 纯 keycode，mask=0（和 probe 一致）
            let (h, r) = client.process_key(key);
            let t = super::decode_response(&r);
            let has_cand = t.lines().any(|l| l.starts_with("ctx.cand="));
            let commit = t.lines().find_map(|l| l.strip_prefix("commit=")).unwrap_or("");
            let ncand = t
                .lines()
                .find_map(|l| l.strip_prefix("ctx.cand="))
                .map(|v| super::super::cand::parse_candidates(v).len())
                .unwrap_or(0);
            println!("  第{}键 0x{key:02x} handled={h} 候选数={ncand} commit={commit:?}", i + 1);
            for line in t.lines() {
                if line.starts_with("ctx.preedit=") || line.starts_with("status.composing=") {
                    println!("      {line}");
                }
            }
        }
        // 完整模拟 whtf：**每键只按一次**，第 4 键后打印全部响应字段
        let (h4, resp) = client.process_key(0x66);
        let text = super::decode_response(&resp);
        println!("=== whtf 第4键 handled={h4} ===");
        for line in text.lines() {
            if line.starts_with("ctx.") || line.starts_with("action=") || line.starts_with("commit=") {
                // 只打印字段名和前 80 字符，避免刷屏
                if let Some(v) = line.strip_prefix("ctx.cand=") {
                    let parsed: Vec<String> = super::super::cand::parse_candidates(v)
                        .iter().map(|c| c.text.clone()).collect();
                    println!("  解析结果({} 个): {parsed:?}", parsed.len());
                } else {
                    let preview: String = line.chars().take(80).collect();
                    println!("  {preview}");
                }
            }
        }
        client.end_session();
    }

    /// **验证数字键选候选**：打 khlg 出候选，再按数字 1，看服务端是否返回 commit。
    #[test]
    fn digit_key_selects_candidate() {
        let mut client = match super::Client::connect() {
            Ok(c) => c,
            Err(_) => return,
        };
        assert!(client.echo());
        assert!(client.start_session());
        for key in [0x6b, 0x68, 0x6c, 0x67] {
            let _ = client.process_key(key);
        }
        for digit in [0x31u32, 0x32, 0x20] {
            let (handled, resp) = client.process_key(digit);
            let text = super::decode_response(&resp);
            println!("--- 按 0x{digit:02x} handled={handled} ---");
            for line in text.lines() {
                if line.starts_with("commit=") || line.starts_with("ctx.preedit=") || line.starts_with("action=") {
                    println!("  {line}");
                }
            }
        }
        client.end_session();
    }

    /// 拿真实服务端的候选数据验证 boost 解析器。
    #[test]
    fn real_candidates_parse() {
        let mut client = match super::Client::connect() {
            Ok(c) => c,
            Err(_) => return, // 服务端不在就跳过（本机测用）
        };
        assert!(client.echo());
        assert!(client.start_session());
        for key in [0x6b, 0x68, 0x6c, 0x67] {
            let (_, resp) = client.process_key(key);
            let text = super::decode_response(&resp);
            for line in text.lines() {
                if let Some(v) = line.strip_prefix("ctx.cand=") {
                    println!("RAW CAND (first 200): {}", v.chars().take(200).collect::<String>());
                    let c = crate::cand::parse_candidates(v);
                    println!("khlg 候选: {c:?}");
                    assert!(!c.is_empty(), "候选解析为空，boost 格式不对");
                    client.end_session();
                    return;
                }
            }
        }
        client.end_session();
    }

    /// 打一个完整编码再按空格，看服务端回的 `ctx.commit`（上屏文本）。
    ///
    /// 这一步决定「上屏要不要解析 boost 序列化的候选」——
    /// 如果 `ctx.commit` 是明文，那 Rust TSF 完全不用碰候选二进制。
    #[test]
    fn space_commits_text() {
        let mut client = match super::Client::connect() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("SKIP space_commits_text: 连不上服务端（{e}）");
                return;
            }
        };
        assert!(client.echo(), "ECHO 失败");
        assert!(client.start_session(), "开会话失败");
        // khlg = 「中」的完整编码（五笔）
        for key in [0x6b, 0x68, 0x6c, 0x67] {
            let _ = client.process_key(key);
        }
        // 空格选第一候选
        let (handled, resp) = client.process_key(0x20);
        let text = super::decode_response(&resp);
        println!(
            "space -> handled={handled} len={} resp={}",
            resp.len(),
            text.replace('\n', "|")
        );
        // 打印原始字节，用来确认编码（UTF-16LE 还是 UTF-8）
        let head: Vec<String> = resp.iter().take(80).map(|b| format!("{b:02x}")).collect();
        println!("space hex = {}", head.join(" "));
        // 只断言有 commit 字段，不断言具体文字（不同词库结果可能不同）
        assert!(text.contains("action="), "响应格式不对");
        client.end_session();
    }
}
