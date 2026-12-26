//! IPC wire 定义：与 C++ `WeaselIPC.h` / `PipeChannel.h` 逐字节对齐。
//!
//! # 协议（实测自真实服务端 + C++ 源码）
//!
//! * **请求**：`PipeMessage { Msg: u32, wParam: u32, lParam: u32 }`（12 字节，little-endian），
//!   部分命令后面带 UTF-16LE body（如 START_SESSION 的 client info）。
//! * **响应**：先 4 字节 `DWORD result`（handled / session_id），
//!   再 UTF-16LE 行式 body（每行 `key=value`，末尾单独一行 `.`）。
//!
//! 命令号从 `WM_APP + 1 = 0x8001` 起连续编号，见 [`Cmd`]。
//!
//! # 为什么不用 serde
//!
//! C++ 端是裸 `reinterpret_cast<PipeMessage*>` 读写定长结构，没有 schema，
//! 任何对齐/字节序偏差都会让前端解析错位。这里用最直白的 `to_le_bytes` /
//! `from_le_bytes`，逐字段对齐，不引入任何序列化框架。

/// WM_APP = 0x8000；命令从 WM_APP+1 开始。
pub const WM_APP: u32 = 0x8000;

/// 18 个 IPC 命令号（与 `enum WEASEL_IPC_COMMAND` 一一对应）。
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    Echo = WM_APP + 1,
    StartSession = WM_APP + 2,
    EndSession = WM_APP + 3,
    ProcessKey = WM_APP + 4,
    ShutdownServer = WM_APP + 5,
    FocusIn = WM_APP + 6,
    FocusOut = WM_APP + 7,
    UpdateInputPos = WM_APP + 8,
    StartMaintenance = WM_APP + 9,
    EndMaintenance = WM_APP + 10,
    CommitComposition = WM_APP + 11,
    ClearComposition = WM_APP + 12,
    TrayCommand = WM_APP + 13,
    SelectCandidate = WM_APP + 14,
    HighlightCandidate = WM_APP + 15,
    ChangePage = WM_APP + 16,
    AddWordCommit = WM_APP + 17,
    MakeWubiCode = WM_APP + 18,
    /// fix37：隐私输入框开关（前端新增，老前端不发；老服务端不认识会忽略）。
    SetPrivate = WM_APP + 19,
}

impl Cmd {
    /// 从原始 u32 解析；未知命令返回 None（前端增补命令时不至于崩）。
    pub fn from_u32(v: u32) -> Option<Self> {
        use Cmd::*;
        Some(match v {
            x if x == Echo as u32 => Echo,
            x if x == StartSession as u32 => StartSession,
            x if x == EndSession as u32 => EndSession,
            x if x == ProcessKey as u32 => ProcessKey,
            x if x == ShutdownServer as u32 => ShutdownServer,
            x if x == FocusIn as u32 => FocusIn,
            x if x == FocusOut as u32 => FocusOut,
            x if x == UpdateInputPos as u32 => UpdateInputPos,
            x if x == StartMaintenance as u32 => StartMaintenance,
            x if x == EndMaintenance as u32 => EndMaintenance,
            x if x == CommitComposition as u32 => CommitComposition,
            x if x == ClearComposition as u32 => ClearComposition,
            x if x == TrayCommand as u32 => TrayCommand,
            x if x == SelectCandidate as u32 => SelectCandidate,
            x if x == HighlightCandidate as u32 => HighlightCandidate,
            x if x == ChangePage as u32 => ChangePage,
            x if x == AddWordCommit as u32 => AddWordCommit,
            x if x == MakeWubiCode as u32 => MakeWubiCode,
            x if x == SetPrivate as u32 => SetPrivate,
            _ => return None,
        })
    }
}

/// 请求消息（12 字节）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PipeMessage {
    pub msg: u32,
    pub w_param: u32,
    pub l_param: u32,
}

impl PipeMessage {
    pub const SIZE: usize = 12;

    /// 从 12 字节 little-endian 解析。不足 12 字节返回 None。
    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        if b.len() < Self::SIZE {
            return None;
        }
        Some(Self {
            msg: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            w_param: u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            l_param: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
        })
    }

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut b = [0u8; Self::SIZE];
        b[0..4].copy_from_slice(&self.msg.to_le_bytes());
        b[4..8].copy_from_slice(&self.w_param.to_le_bytes());
        b[8..12].copy_from_slice(&self.l_param.to_le_bytes());
        b
    }
}

/// KeyEvent：C++ 是 `{ keycode: u16, mask: u16 }`，通过 wParam 传递，
/// 编码为 `keycode | (mask << 16)`（见 KeyEvent.h 的位域与 `operator UINT32`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    pub keycode: u16,
    pub mask: u16,
}

impl KeyEvent {
    pub fn from_wparam(v: u32) -> Self {
        Self {
            keycode: (v & 0xFFFF) as u16,
            mask: ((v >> 16) & 0xFFFF) as u16,
        }
    }

    pub fn to_wparam(self) -> u32 {
        (self.keycode as u32) | ((self.mask as u32) << 16)
    }
}

/// 把 UTF-16LE 字节解成 String（前端 body 用 `std::wstring`，即 UTF-16LE）。
pub fn utf16le_to_string(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

/// 把 String 编码成 UTF-16LE 字节（不含终止符）。
pub fn string_to_utf16le(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 2);
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_numbers_match_cpp() {
        assert_eq!(Cmd::Echo as u32, 0x8001);
        assert_eq!(Cmd::StartSession as u32, 0x8002);
        assert_eq!(Cmd::ProcessKey as u32, 0x8004);
        assert_eq!(Cmd::MakeWubiCode as u32, 0x8012);
        assert_eq!(Cmd::from_u32(0x8004), Some(Cmd::ProcessKey));
        assert_eq!(Cmd::from_u32(0x9999), None);
        // fix37：隐私输入框开关（前端新增命令，旧值不变）
        assert_eq!(Cmd::SetPrivate as u32, 0x8013);
        assert_eq!(Cmd::from_u32(0x8013), Some(Cmd::SetPrivate));
    }

    #[test]
    fn pipe_message_roundtrip() {
        let m = PipeMessage {
            msg: 0x8004,
            w_param: 0x0042006B,
            l_param: 7,
        };
        let b = m.to_bytes();
        assert_eq!(b.len(), 12);
        assert_eq!(PipeMessage::from_bytes(&b), Some(m));
        assert_eq!(PipeMessage::from_bytes(&b[..11]), None);
    }

    #[test]
    fn key_event_wparam_encoding() {
        let e = KeyEvent {
            keycode: 0x004B,
            mask: 0x0002,
        };
        assert_eq!(e.to_wparam(), 0x0002004B);
        assert_eq!(KeyEvent::from_wparam(0x0002004B), e);
    }

    #[test]
    fn utf16_roundtrip_with_chinese() {
        let s = "action=status,ctx\nctx.preedit=中国\n.";
        assert_eq!(utf16le_to_string(&string_to_utf16le(s)), s);
    }
}
