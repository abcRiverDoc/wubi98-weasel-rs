//! 命名管道客户端（迁自 `WeaselIPC/PipeChannel.cpp` 的客户端侧）。
//!
//! # 为什么必须是重叠 I/O
//!
//! 管道读写跑在**宿主应用的 UI 线程**上（TSF 的按键回调就在这个线程）。
//! 服务端一旦卡住，同步 `ReadFile` 会让整个宿主应用失去响应 —— 用户看到的是
//! 「输入法把 Word 卡死了」。原 C++ 实现用的就是重叠 I/O + 超时，这里必须等价。
//!
//! 超时之后还要 `CancelIoEx` 取消未完成的 I/O：否则那条迟到的响应会残留在
//! 管道里，被**下一次请求**读走 —— 表现为「候选内容错位一次，之后才恢复」，
//! 这种 bug 极难查。
//!
//! # 协议要点
//!
//! * 管道名 `\\.\pipe\<用户名>\<WEASEL_IPC_PIPE_NAME>`
//! * **消息模式** `PIPE_READMODE_MESSAGE`：一条 Write 对应一条 Read
//! * 不 `FlushFileBuffers`（命名管道上它会阻塞到对端读取，而请求/响应本身就是同步点）
//! * 消息大于缓冲时 `ReadFile` 报 `ERROR_MORE_DATA`，必须续读把剩余部分取完

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_PIPE_BUSY, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, SetNamedPipeHandleState,
    NAMED_PIPE_MODE, PIPE_READMODE_MESSAGE, PIPE_TYPE_MESSAGE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

// fix79：wide 统一走 crate::util。
use crate::util::wide;

/// 拼管道名：`\\.\pipe\<user>\<name>`。与 C++ `GetPipeName()` 一致。
pub fn pipe_path(user: &str, name: &str) -> String {
    format!(r"\\.\pipe\{user}\{name}")
}

#[derive(Debug, PartialEq, Eq)]
pub enum PipeError {
    /// 所有实例都忙：上层应重试，不是致命错误。
    Busy,
    /// 管道不存在（服务端没起来）。
    NotFound,
    /// 超时：已取消 I/O，上层应放弃本次事务（下一事务会重连）。
    Timeout,
    Io(String),
}

impl std::fmt::Display for PipeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PipeError::Busy => write!(f, "所有管道实例都忙"),
            PipeError::NotFound => write!(f, "管道不存在（服务端没起？）"),
            PipeError::Timeout => write!(f, "管道 I/O 超时"),
            PipeError::Io(s) => write!(f, "管道错误: {s}"),
        }
    }
}

fn last_err() -> u32 {
    unsafe { GetLastError().0 }
}

/// `windows` crate 把 Win32 错误码包在 `HRESULT` 里（0x8007_xxxx 形式），
/// 直接和 997 比较永远不成立 —— 第一版就是这么错的，结果 ERROR_IO_PENDING
/// 被当成「真错误」返回，而重叠 I/O 已经在进行中。
fn is_pending(e: &windows::core::Error) -> bool {
    e.code() == windows::core::HRESULT::from_win32(ERROR_IO_PENDING.0)
}

fn is_more_data(e: &windows::core::Error) -> bool {
    e.code() == windows::core::HRESULT::from_win32(ERROR_MORE_DATA.0)
}

// ---------------------------------------------------------------------------
// 服务端（2026-11-18，迁自 PipeChannel.cpp 的服务端侧）
//
// 与客户端的关键差别：**服务端允许同步 I/O**。它跑在自己的进程/线程里
// （WeaselServer 的主循环 + 每连接一线程），不在宿主 UI 线程上，阻塞不会
// 让用户应用失去响应。C++ 侧同样用的是 `PIPE_WAIT` 同步模式。
// ---------------------------------------------------------------------------

/// 管道服务端：一次只服务一个客户端连接，用完 `disconnect` 再 `accept` 下一个。
/// 多连接并发由调用方「每连接一线程 + 各自一个实例」实现（与 C++ 一致）。
pub struct PipeServer {
    handle: HANDLE,
}

unsafe impl Send for PipeServer {}

impl PipeServer {
    /// 创建管道实例。`buf_size` 与 C++ 的 `buff_size` 对齐（默认 4096）。
    pub fn create(user: &str, name: &str, buf_size: u32) -> Result<Self, PipeError> {
        let w = wide(&pipe_path(user, name));
        let handle = unsafe {
            CreateNamedPipeW(
                PCWSTR(w.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                buf_size.max(1024),
                buf_size.max(1024),
                0,
                None,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(PipeError::Io(format!("CreateNamedPipeW 失败 ({})", last_err())));
        }
        Ok(Self { handle })
    }

    /// 等客户端连上。返回 false 表示对端已连接（ERROR_PIPE_CONNECTED）或失败。
    pub fn accept(&self) -> bool {
        // 535 = ERROR_PIPE_CONNECTED：客户端在我们调用前就连上了，属正常。
        unsafe { ConnectNamedPipe(self.handle, None).is_ok() || last_err() == 535 }
    }

    /// 读一条消息（同步阻塞在 ReadFile 上，空闲时线程睡着、零定时唤醒）。
    pub fn read(&self, buf_size: usize) -> Vec<u8> {
        let mut buf = vec![0u8; buf_size.max(1)];
        let mut n = 0u32;
        let ok = unsafe { ReadFile(self.handle, Some(&mut buf), Some(&mut n), None) };
        if ok.is_err() {
            return Vec::new();
        }
        let cap = buf.len();
        buf.truncate(n as usize);
        // 一次读满缓冲说明消息更长，继续读到读不满为止（与客户端 read 同口径）。
        // 注意：比较的是原始缓冲容量 cap，不是 truncate 之后的 buf.len()。
        if (n as usize) >= cap {
            loop {
                let mut more = vec![0u8; buf_size.max(1)];
                let mut n2 = 0u32;
                let r = unsafe { ReadFile(self.handle, Some(&mut more), Some(&mut n2), None) };
                if r.is_err() || n2 == 0 {
                    break;
                }
                buf.extend_from_slice(&more[..n2 as usize]);
                if (n2 as usize) < more.len() {
                    break;
                }
            }
        }
        buf
    }

    /// 写一条消息。
    pub fn write(&self, data: &[u8]) -> bool {
        let mut n = 0u32;
        unsafe { WriteFile(self.handle, Some(data), Some(&mut n), None).is_ok() && n > 0 }
    }

    /// 与当前客户端断开，准备 accept 下一个。
    pub fn disconnect(&self) {
        unsafe {
            let _ = DisconnectNamedPipe(self.handle);
        }
    }

    pub fn handle(&self) -> HANDLE {
        self.handle
    }
}

impl Drop for PipeServer {
    fn drop(&mut self) {
        unsafe {
            let _ = DisconnectNamedPipe(self.handle);
            let _ = CloseHandle(self.handle);
        }
    }
}

/// 客户端：连上一个已存在的管道，所有 I/O 带超时。
pub struct PipeClient {
    handle: HANDLE,
    /// 手动重置事件，重叠 I/O 用它等待完成。
    event: HANDLE,
    timeout_ms: u32,
}

/// 默认超时。一次按键事务不该等太久，也不能太短（服务端偶发 GC/部署会到几百毫秒）。
const DEFAULT_TIMEOUT_MS: u32 = 4000;

impl PipeClient {
    /// 连接。失败区分「忙」与「不存在」——上层据此决定重试还是拉起服务端。
    pub fn connect(user: &str, name: &str) -> Result<Self, PipeError> {
        let path = wide(&pipe_path(user, name));
        let handle = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
        };
        let handle = match handle {
            Ok(h) if h != INVALID_HANDLE_VALUE => h,
            _ => {
                let e = last_err();
                // 2 = ERROR_FILE_NOT_FOUND, 3 = ERROR_PATH_NOT_FOUND。
                // 这两个才是「真的找不到」，归 NotFound 供上层判断服务端没起。
                return Err(if e == ERROR_PIPE_BUSY.0 {
                    PipeError::Busy
                } else if e == 2 || e == 3 {
                    // 2 = ERROR_FILE_NOT_FOUND, 3 = ERROR_PATH_NOT_FOUND。
                    // 注意：**Git Bash 环境下这两个错误会一直出现**，即使管道存在
                    // （实测 Python/cargo 在里面都看不到 \\.\pipe\，PowerShell 能）。
                    // 所以在本机调试 IPC 必须用 PowerShell 跑，不能用 Git Bash。
                    PipeError::NotFound
                } else {
                    // 2026-11-24：其它错误**必须带错误码**。
                    // 原来一律归 NotFound，排查「管道明明在却连不上」时
                    // 完全看不出是权限、实例耗尽还是名字拼错。
                    PipeError::Io(format!("CreateFileW 失败, GetLastError={e}"))
                });
            }
        };

        // 必须切到消息模式：服务端按消息边界写，字节模式会把多段糊在一起。
        let mode = NAMED_PIPE_MODE(PIPE_READMODE_MESSAGE.0);
        if unsafe { SetNamedPipeHandleState(handle, Some(&mode), None, None) }.is_err() {
            let e = last_err();
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(PipeError::Io(format!("SetNamedPipeHandleState 失败 ({e})")));
        }

        let event = match unsafe { CreateEventW(None, true, false, None) } {
            Ok(h) => h,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return Err(PipeError::Io(format!("CreateEventW 失败 ({e})")));
            }
        };

        Ok(Self {
            handle,
            event,
            timeout_ms: DEFAULT_TIMEOUT_MS,
        })
    }

    /// 自定义超时（测试与特殊场景用）。
    pub fn with_timeout(mut self, ms: u32) -> Self {
        self.timeout_ms = ms;
        self
    }

    /// 等这次重叠 I/O 完成；超时就取消它（避免残留响应污染下一次请求）。
    fn wait_io(&self, ov: &mut OVERLAPPED) -> Result<u32, PipeError> {
        let w = unsafe { WaitForSingleObject(self.event, self.timeout_ms) };
        if w != WAIT_OBJECT_0 {
            // 关键：取消之后必须**等到它真的完成**再返回。
            // 否则 `ov` 随函数返回销毁，内核稍后仍会往那块栈内存写 ——
            // 实测就是 STATUS_HEAP_CORRUPTION（0xc0000374）。
            unsafe {
                let _ = CancelIoEx(self.handle, Some(ov));
                let _ = WaitForSingleObject(self.event, 1000);
                let _ = ResetEvent(self.event);
            }
            return Err(PipeError::Timeout);
        }
        let mut transferred = 0u32;
        let r = unsafe { GetOverlappedResult(self.handle, ov, &mut transferred, false) };
        let err = if r.is_err() { last_err() } else { 0 };
        unsafe {
            let _ = ResetEvent(self.event);
        }
        if err == ERROR_MORE_DATA.0 {
            // 不是失败：消息比缓冲大，把已读长度带出去，由调用方续读。
            return Ok(transferred);
        }
        if r.is_err() {
            return Err(PipeError::Io(format!("GetOverlappedResult 失败 ({err})")));
        }
        Ok(transferred)
    }

    /// 发一条消息。不 Flush（见模块文档）。
    pub fn write(&self, data: &[u8]) -> Result<usize, PipeError> {
        let mut ov = OVERLAPPED::default();
        ov.hEvent = self.event;
        let ok = unsafe { WriteFile(self.handle, Some(data), None, Some(&mut ov)) };
        match ok {
            Ok(()) => {}
            Err(e) if is_pending(&e) => {}
            Err(e) => {
                // 未知错误：先把可能已挂起的 I/O 取消并等它收尾，再返回。
                unsafe {
                    let _ = CancelIoEx(self.handle, Some(&mut ov));
                    let _ = WaitForSingleObject(self.event, 1000);
                    let _ = ResetEvent(self.event);
                }
                return Err(PipeError::Io(format!("WriteFile 失败 ({:?})", e.code())));
            }
        }
        let n = self.wait_io(&mut ov)?;
        if n == 0 {
            return Err(PipeError::Io("WriteFile 写了 0 字节".to_string()));
        }
        Ok(n as usize)
    }

    /// 读一条消息。缓冲不够时自动续读，把同一条消息的剩余部分取完。
    pub fn read(&self, buf_size: usize) -> Result<Vec<u8>, PipeError> {
        let mut buf = vec![0u8; buf_size.max(1)];
        let mut ov = OVERLAPPED::default();
        ov.hEvent = self.event;
        let ok = unsafe { ReadFile(self.handle, Some(&mut buf), None, Some(&mut ov)) };
        match ok {
            Ok(()) => {}
            Err(e) if is_pending(&e) => {}
            Err(e) => {
                unsafe {
                    let _ = CancelIoEx(self.handle, Some(&mut ov));
                    let _ = WaitForSingleObject(self.event, 1000);
                    let _ = ResetEvent(self.event);
                }
                return Err(PipeError::Io(format!("ReadFile 失败 ({:?})", e.code())));
            }
        }
        let n = self.wait_io(&mut ov)?;
        let mut out = buf[..n as usize].to_vec();

        // 一次读满缓冲说明消息可能更长，继续读直到读不满为止。
        if n as usize >= buf.len() {
            loop {
                let mut more = vec![0u8; buf_size.max(1)];
                let mut ov2 = OVERLAPPED::default();
                ov2.hEvent = self.event;
                let r = unsafe { ReadFile(self.handle, Some(&mut more), None, Some(&mut ov2)) };
                match r {
                    Ok(()) => {}
                    Err(e) if is_pending(&e) => {}
                    Err(e) if is_more_data(&e) => {}
                    Err(e) => {
                        return Err(PipeError::Io(format!("续读失败 ({:?})", e.code())))
                    }
                }
                let got = self.wait_io(&mut ov2)?;
                out.extend_from_slice(&more[..got as usize]);
                if (got as usize) < more.len() {
                    break;
                }
            }
        }
        Ok(out)
    }

    pub fn handle(&self) -> HANDLE {
        self.handle
    }
}

impl Drop for PipeClient {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.event);
            let _ = CloseHandle(self.handle);
        }
    }
}

// 句柄是内核对象，可跨线程传递。
unsafe impl Send for PipeClient {}

/// IPC 命令号：`WEASEL_IPC_ECHO = WM_APP + 1`（见 C++ `WeaselIPC.h`）。
pub const IPC_ECHO: u32 = 0x8001;

/// 一次性连通性探针：连上真实服务端，发一个 ECHO，读回响应。
///
/// 存在意义：管道实现要证明「能跟**真实服务端**完成一次请求-响应」，
/// 而不只是跟自己的测试服务端玩。返回响应的第一个 DWORD（服务端回显的命令号），
/// 失败返回 `Err`。
///
/// 请求/响应的结构都是 C++ 的 `PipeMessage { Msg(u32), wParam(u32), lParam(u32) }`，
/// 共 12 字节；响应可能超过 12 字节（带 body），所以按消息整体读。
pub fn echo_probe(user: &str, name: &str) -> Result<u32, PipeError> {
    let client = PipeClient::connect(user, name)?;
    let mut req = [0u8; 12];
    req[0..4].copy_from_slice(&IPC_ECHO.to_le_bytes());
    req[4..8].copy_from_slice(&0u32.to_le_bytes());
    req[8..12].copy_from_slice(&0u32.to_le_bytes());
    client.write(&req)?;
    let resp = client.read(4096)?;
    if resp.len() < 4 {
        return Err(PipeError::Io(format!("响应过短（{} 字节）", resp.len())));
    }
    Ok(u32::from_le_bytes([resp[0], resp[1], resp[2], resp[3]]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard, OnceLock};

    /// 管道测试必须串行：多个测试同时 `CreateNamedPipeW` 会互相干扰
    /// （实测全量跑时 roundtrip 会失败、单跑却通过）。
    fn serial() -> MutexGuard<'static, ()> {
        static L: OnceLock<Mutex<()>> = OnceLock::new();
        let m = L.get_or_init(|| Mutex::new(()));
        // 前一个测试 panic 会让锁中毒，这里直接取内部值继续。
        m.lock().unwrap_or_else(|e| e.into_inner())
    }
    use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_TYPE_MESSAGE,
        PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    // 用正式版的 PipeServer（刚在模块顶部实现），不再在测试里重复定义。
    type TestServer = PipeServer;

    #[test]
    fn pipe_path_matches_cpp() {
        assert_eq!(pipe_path("daomao", "weasel"), r"\\.\pipe\daomao\weasel");
    }

    #[test]
    fn connect_fails_when_no_server() {
        let e = PipeClient::connect("nonexistent_user_zzz", "no_such_pipe");
        assert!(matches!(e, Err(PipeError::NotFound) | Err(PipeError::Busy)));
    }

    #[test]
    fn roundtrip_message_mode_and_large_message() {
        let _g = serial();
        let user = "weasel_core_test";
        let name = format!("pipe_{}", std::process::id());
        let Some(srv) = TestServer::create(user, &name, 8192).ok() else {
            eprintln!("跳过：无法创建测试管道");
            return;
        };

        let srv_thread = std::thread::spawn(move || {
            if !srv.accept() {
                return;
            }
            let req = srv.read(8192);
            let mut resp = format!("OK:{}", String::from_utf8_lossy(&req)).into_bytes();
            resp.resize(7000, b'.'); // 大于客户端 4096 缓冲（但小于服务端 8192），触发续读
            let _ = srv.write(&resp);
            // 等客户端把大消息续读完再断开，否则客户端会收到
            // ERROR_PIPE_NOT_CONNECTED（0xE9）—— 这是测试构造问题，不是实现问题。
            std::thread::sleep(std::time::Duration::from_millis(800));
        });

        std::thread::sleep(std::time::Duration::from_millis(60));
        let client = PipeClient::connect(user, &name).expect("应能连上自建管道");
        client.write(b"hello").expect("写入应成功");
        let resp = client.read(4096).expect("读取应成功");
        assert!(resp.len() >= 7000, "大消息应完整取回，实际 {}", resp.len());
        assert!(resp.starts_with(b"OK:hello"));
        let _ = srv_thread.join();
    }

    /// 自建服务端回一个 12 字节 PipeMessage，验证 echo_probe 的解析路径。
    #[test]
    fn echo_probe_parses_response() {
        let _g = serial();
        let user = "weasel_core_test";
        let name = format!("pipe_echo_{}", std::process::id());
        let Some(srv) = TestServer::create(user, &name, 8192).ok() else {
            eprintln!("跳过：无法创建测试管道");
            return;
        };
        let srv_thread = std::thread::spawn(move || {
            if !srv.accept() {
                return;
            }
            let _req = srv.read(8192);
            // 回 ECHO 命令号 + 两个 0
            let mut resp = Vec::new();
            resp.extend_from_slice(&IPC_ECHO.to_le_bytes());
            resp.extend_from_slice(&0u32.to_le_bytes());
            resp.extend_from_slice(&0u32.to_le_bytes());
            let _ = srv.write(&resp);
            std::thread::sleep(std::time::Duration::from_millis(300));
        });
        std::thread::sleep(std::time::Duration::from_millis(60));
        let got = echo_probe(user, &name).expect("应能收到响应");
        assert_eq!(got, IPC_ECHO, "响应首字段应是回显的命令号");
        let _ = srv_thread.join();
    }

    /// 服务端「收下请求但不回」时必须超时返回，而不是把宿主 UI 线程卡死。
    #[test]
    fn read_times_out_when_server_silent() {
        let _g = serial();
        let user = "weasel_core_test";
        let name = format!("pipe_to_{}", std::process::id());
        let Some(srv) = TestServer::create(user, &name, 8192).ok() else {
            eprintln!("跳过：无法创建测试管道");
            return;
        };

        let srv_thread = std::thread::spawn(move || {
            if !srv.accept() {
                return;
            }
            let _ = srv.read(8192); // 收下请求，故意不回
            std::thread::sleep(std::time::Duration::from_millis(800));
        });

        std::thread::sleep(std::time::Duration::from_millis(60));
        let client = PipeClient::connect(user, &name)
            .expect("应能连上")
            .with_timeout(300);
        client.write(b"ping").expect("写入应成功");
        let r = client.read(4096);
        assert_eq!(r, Err(PipeError::Timeout), "服务端沉默时应超时返回");
        let _ = srv_thread.join();
    }
}
