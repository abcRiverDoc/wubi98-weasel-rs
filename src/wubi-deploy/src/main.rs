// 发布版必须是 GUI 子系统：安装器 ExecToLog 调用时弹黑控制台会让用户误关/卡死
// （与 WeaselServer.exe 同一教训）。调试版保留控制台看 dry-run 输出。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! 五笔98 · 部署器
//!
//! # 为什么有这个东西
//!
//! `WeaselDeployer.exe` 是 C++ 写的 MFC/GUI 程序，职责其实只有两件：
//! 1. 触发一次引擎部署（把 `dict/` 与 `schema/` 编成 `build/*.bin`）；
//! 2. 提供一个界面改配置。
//!
//! 第 2 件是锦上添花，第 1 件是刚需 —— 而它依赖整套 MSVC + ATL 工具链才能重编。
//! 这个工具用纯 Rust 把第 1 件**等效重写**：动态加载 `rime.dll`，直接调它的
//! deploy 入口，零外部依赖、单文件、启动几十毫秒。配置改动仍可手改 YAML。
//!
//! # 做了什么
//!
//! ```text
//! rime_get_api() → api->setup(traits) → api->initialize(traits)
//!                → api->deployer_initialize(traits)    ← 少这步 start_maintenance 会静默失败
//!                → api->deploy()                        ← 完整部署
//!                  或 api->start_maintenance(false)     ← 有改动才部署
//!                → api->finalize()
//! ```
//!
//! 调用顺序与 `probe.c` / `RimeWithWeaselHandler::Initialize` 完全一致，
//! 差别只是这里把「部署」做成了给人用的命令行。
//!
//! # 用法
//!
//! ```text
//! damao-deploy [--dll <rime.dll>] [--shared <数据目录>] [--user <用户目录>] <命令>
//!
//!   deploy   完整部署（等同「重新部署」）
//!   check    只判断是否需要部署，不做重活
//!   status   打印路径、产物与上次部署时间
//!   version  打印引擎信息
//! ```

use std::os::raw::{c_char, c_int, c_void};

mod settings_ui;
use std::path::{Path, PathBuf};
use std::time::Instant;

type Bool = c_int;

// ─────────────────────────── 与 librime ABI 对应的结构 ───────────────────────────

/// `rime_api.h` 的 `RimeTraits`（12 个字段，顺序不可动）。
#[repr(C)]
struct RimeTraits {
    data_size: c_int,
    shared_data_dir: *const c_char,
    user_data_dir: *const c_char,
    distribution_name: *const c_char,
    distribution_code_name: *const c_char,
    distribution_version: *const c_char,
    app_name: *const c_char,
    modules: *const *const c_char,
    min_log_level: c_int,
    log_dir: *const c_char,
    prebuilt_data_dir: *const c_char,
    staging_dir: *const c_char,
}

impl RimeTraits {
    fn new() -> Self {
        Self {
            data_size: std::mem::size_of::<Self>() as c_int,
            shared_data_dir: std::ptr::null(),
            user_data_dir: std::ptr::null(),
            distribution_name: std::ptr::null(),
            distribution_code_name: std::ptr::null(),
            distribution_version: std::ptr::null(),
            app_name: std::ptr::null(),
            modules: std::ptr::null(),
            min_log_level: 0,
            log_dir: std::ptr::null(),
            prebuilt_data_dir: std::ptr::null(),
            staging_dir: std::ptr::null(),
        }
    }
}

/// `RimeApi` 的**前缀**。
///
/// 前缀布局与完整 `RimeApi` 逐字段一致，故把 `*const RimeApi` 当作
/// `*const RimeApiPrefix` 读这些字段是安全的；后面的字段不碰。
/// 声明到 `sync_user_data` 为止 —— 覆盖 WeaselDeployer 的 deploy/install/sync 契约。
#[repr(C)]
struct RimeApiPrefix {
    data_size: c_int,
    setup: Option<unsafe extern "C" fn(*mut RimeTraits)>,
    set_notification_handler: Option<unsafe extern "C" fn(*const c_void, *mut c_void)>,
    initialize: Option<unsafe extern "C" fn(*mut RimeTraits)>,
    finalize: Option<unsafe extern "C" fn()>,
    start_maintenance: Option<unsafe extern "C" fn(Bool) -> Bool>,
    is_maintenance_mode: Option<unsafe extern "C" fn() -> Bool>,
    join_maintenance_thread: Option<unsafe extern "C" fn()>,
    deployer_initialize: Option<unsafe extern "C" fn(*mut RimeTraits)>,
    prebuild: Option<unsafe extern "C" fn() -> Bool>,
    deploy: Option<unsafe extern "C" fn() -> Bool>,
    deploy_schema: Option<unsafe extern "C" fn(*const c_char) -> Bool>,
    deploy_config_file: Option<unsafe extern "C" fn(*const c_char, *const c_char) -> Bool>,
    sync_user_data: Option<unsafe extern "C" fn() -> Bool>,
}

#[allow(non_snake_case)]
extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    fn FreeLibrary(module: *mut c_void) -> Bool;
    fn GetModuleFileNameW(module: *mut c_void, buf: *mut u16, size: u32) -> u32;
    fn GetEnvironmentVariableW(name: *const u16, buf: *mut u16, size: u32) -> u32;
}

// ─────────────────────────── 路径发现 ───────────────────────────

fn exe_dir() -> PathBuf {
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) };
    if n == 0 {
        return PathBuf::from(".");
    }
    buf.truncate(n as usize);
    let s = String::from_utf16_lossy(&buf);
    Path::new(&s).parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."))
}

fn env_dir(name: &str) -> Option<PathBuf> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetEnvironmentVariableW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if n == 0 || n as usize >= buf.len() {
        return None;
    }
    buf.truncate(n as usize);
    Some(PathBuf::from(String::from_utf16_lossy(&buf)))
}

/// 按「显式指定 → exe 同目录 → 已安装目录」的顺序找 rime.dll。
fn find_dll(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return p.exists().then(|| p.to_path_buf());
    }
    let mut candidates = vec![exe_dir().join("rime.dll")];
    for base in [
        "C:/Program Files/Rime/weasel-1.0.0.0",
        "C:/Program Files (x86)/Rime/weasel-1.0.0.0",
    ] {
        candidates.push(PathBuf::from(base).join("rime.dll"));
    }
    candidates.into_iter().find(|p| p.exists())
}

fn default_shared(dll: &Path) -> PathBuf {
    // 安装布局：rime.dll 与 data/ 同级
    dll.parent().map(|d| d.join("data")).unwrap_or_else(|| PathBuf::from("data"))
}

fn default_user() -> PathBuf {
    env_dir("APPDATA").map(|p| p.join("Rime")).unwrap_or_else(|| PathBuf::from("Rime"))
}

// ─────────────────────────── 部署期服务端协调（mmap 占用永久修复） ───────────────────────────

/// 2026-12-13：重新部署时改动的码表不生效的根因与修法。
///
/// 运行中的 `WeaselServer.exe` 通过 `shared_cache` 把
/// `wubi98_ci.extended.table.bin` 钉在 `MapViewOfFile` 视图上；Windows 不允许
/// 跨进程覆盖仍被映射的文件，部署器独立进程里的 `Table::compile()` 因此报
/// `os error 1224`（请求的操作无法在使用用户映射区域打开的文件上执行）。
/// 实测 `FILE_SHARE_DELETE` + 临时文件 + `MoveFileExW(MOVEFILE_REPLACE_EXISTING)`
/// 都绕不过活动映射视图，唯一可靠办法是让服务端先退出、释放全部映射。
///
/// 这里沿用安装器 `install-damao.nsi` 的既有口径：部署前停服、部署后经
/// `explorer.exe` 以普通桌面用户身份重启（避免提权部署器把服务拉进管理员会话）。
/// 不依赖 `taskkill.exe`，直接用 Win32 API，免得系统 PATH 缺工具时静默失效。
#[cfg(windows)]
mod server_guard {
    use super::{env_dir, exe_dir, Bool};
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};

    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const PROCESS_TERMINATE: u32 = 0x0001;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    /// WaitForSingleObject 等待进程句柄必须有 SYNCHRONIZE 权限，否则直接 WAIT_FAILED。
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_OBJECT_0: u32 = 0x0000_0000;
    const WAIT_MS: u32 = 3000;
    const INVALID: *mut c_void = usize::MAX as *mut c_void;

    /// Win32 `PROCESSENTRY32W`；`th32DefaultHeapID` 在 x64 是指针宽，故用 usize。
    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
        fn Process32FirstW(snap: *mut c_void, entry: *mut ProcessEntry32W) -> Bool;
        fn Process32NextW(snap: *mut c_void, entry: *mut ProcessEntry32W) -> Bool;
        fn OpenProcess(access: u32, inherit: Bool, pid: u32) -> *mut c_void;
        fn QueryFullProcessImageNameW(
            process: *mut c_void,
            flags: u32,
            buf: *mut u16,
            size: *mut u32,
        ) -> Bool;
        fn TerminateProcess(process: *mut c_void, code: u32) -> Bool;
        fn WaitForSingleObject(handle: *mut c_void, ms: u32) -> u32;
        fn CloseHandle(handle: *mut c_void) -> Bool;
    }

    /// 只有本次真的停过服务才负责重启，避免重复拉起导致双托盘图标。
    pub struct ServerGuard {
        server: PathBuf,
        stopped_pids: Vec<u32>,
    }

    fn expected_server() -> PathBuf {
        // 测试/诊断可显式指定服务端路径；正常安装包里服务端就在部署器同目录。
        env_dir("DAMAO_DEPLOY_SERVER_PATH").unwrap_or_else(|| exe_dir().join("WeaselServer.exe"))
    }

    /// Windows 上 `C:/x` 与 `C:\x` 在 Rust `PathBuf` 里不相等，
    /// 统一成 canonical 形式再比，避免明明是自己的服务却漏停。
    pub(super) fn same_dir(a: &Path, b: &Path) -> bool {
        let norm = |p: &Path| {
            let c = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            c.to_string_lossy().replace('/', "\\").to_lowercase()
        };
        norm(a) == norm(b)
    }

    /// PROCESSENTRY32W.szExeFile 是定长 260 字符数组，必须先截掉尾部 NUL，
    /// 否则 from_utf16_lossy 得到的字符串带一整串 \0，名字比较永远不成立。
    pub(super) fn exe_name(raw: &[u16]) -> String {
        let len = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
        String::from_utf16_lossy(&raw[..len])
    }

    fn is_target(pid: u32, name: &[u16], expected_dir: &Path, trace: bool) -> bool {
        let name = exe_name(name);
        if !name.eq_ignore_ascii_case("WeaselServer.exe") {
            return false;
        }
        // 能拿到完整路径时校验目录，避免误杀用户自己写的同名程序；
        // 拿不到（权限不足）时按名字匹配，宁可多停一个也别让部署失败。
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() || h == INVALID {
            return true;
        }
        let mut buf = vec![0u16; 32_768];
        let mut len = buf.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) };
        unsafe { CloseHandle(h) };
        if ok == 0 || len == 0 {
            return true;
        }
        buf.truncate(len as usize);
        let full = PathBuf::from(String::from_utf16_lossy(&buf));
        let hit = full.parent().map(|p| same_dir(p, expected_dir)).unwrap_or(false);
        if trace {
            eprintln!("[guard] pid={pid} full={} hit={hit}", full.display());
        }
        hit
    }

    fn stop_one(pid: u32, trace: bool) -> bool {
        let h = unsafe {
            OpenProcess(
                PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE,
                0,
                pid,
            )
        };
        if h.is_null() || h == INVALID {
            if trace {
                eprintln!("[guard] pid={pid} OpenProcess failed");
            }
            return false;
        }
        let killed = unsafe { TerminateProcess(h, 0) };
        // 等映射视图真正释放后才让部署器开始编译，否则仍可能撞上 1224。
        let waited = unsafe { WaitForSingleObject(h, WAIT_MS) };
        unsafe { CloseHandle(h) };
        if trace {
            eprintln!("[guard] pid={pid} killed={killed} waited=0x{waited:x}");
        }
        killed != 0 && waited == WAIT_OBJECT_0
    }

    impl ServerGuard {
        fn pids(expected_dir: &Path, trace: bool) -> Vec<u32> {
            let mut pids = Vec::new();
            unsafe {
                let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
                if !snap.is_null() && snap != INVALID {
                    let mut e: ProcessEntry32W = std::mem::zeroed();
                    e.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
                    if Process32FirstW(snap, &mut e) != 0 {
                        loop {
                            if is_target(e.th32_process_id, &e.sz_exe_file, expected_dir, trace) {
                                pids.push(e.th32_process_id);
                            }
                            if Process32NextW(snap, &mut e) == 0 {
                                break;
                            }
                        }
                    }
                    CloseHandle(snap);
                }
            }
            pids
        }

        pub fn acquire(enabled: bool) -> Option<Self> {
            if !enabled {
                return None;
            }
            let trace = std::env::var_os("DAMAO_DEPLOY_TRACE").is_some();
            let server = expected_server();
            let expected_dir = server.parent().unwrap_or_else(|| Path::new("."));
            if trace {
                eprintln!(
                    "[guard] expected={} dir={}",
                    server.display(),
                    expected_dir.display()
                );
            }
            let pids = Self::pids(expected_dir, trace);
            if pids.is_empty() {
                return None;
            }
            let stopped: Vec<u32> = pids
                .into_iter()
                .filter(|pid| stop_one(*pid, trace))
                .collect();
            if stopped.is_empty() {
                None
            } else {
                Some(Self { server, stopped_pids: stopped })
            }
        }

        pub fn stopped_pids(&self) -> &[u32] {
            &self.stopped_pids
        }

        /// 部署结束后把服务拉起来。先直接启动并校验进程确实存在；
        /// 失败再用 explorer.exe 中转兜底（提权部署器需要普通桌面用户会话）。
        pub fn restart(&self) {
            if self.stopped_pids.is_empty() {
                return;
            }
            if !self.server.exists() {
                eprintln!(
                    "部署完成，但找不到 {}，请手动启动输入法服务",
                    self.server.display()
                );
                return;
            }
            let dir = self.server.parent().unwrap_or_else(|| Path::new("."));
            let wait_up = || {
                for _ in 0..15 {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    if !Self::pids(dir, false).is_empty() {
                        return true;
                    }
                }
                false
            };
            // 服务端是 GUI 子系统，直接启动不会弹控制台。
            // 必须把 stdio 接到空设备：否则服务继承部署器的 stdout/stderr，
            // 调用方（尤其管道/后台启动）会一直等句柄关闭而挂住。
            use std::process::Stdio;
            let inline = std::process::Command::new(&self.server)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .is_ok();
            let mut up = inline && wait_up();
            if !up {
                // 实测 explorer.exe <exe> 有时只拉起 explorer 自身，故放在兜底位。
                let by_explorer = std::env::var_os("WINDIR")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("C:/Windows"))
                    .join("explorer.exe");
                if by_explorer.exists() {
                    let _ = std::process::Command::new(&by_explorer)
                        .arg(&self.server)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn();
                    up = wait_up();
                }
            }
            let name = self.server.file_name().unwrap_or_default().to_string_lossy();
            if up {
                println!("已重启输入法服务（{name}）");
            } else {
                eprintln!("部署完成，但 {name} 未能自动启动，请手动运行一次");
            }
        }
    }
}

// ─────────────────────────── 引擎载体 ───────────────────────────

struct Engine {
    module: *mut c_void,
    api: *const RimeApiPrefix,
}

impl Engine {
    fn load(dll: &Path) -> Result<Self, String> {
        // LoadLibraryW：安装路径可能是中文（LoadLibraryA 用 ANSI 代码页会加载失败）
        let w: Vec<u16> = dll.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
        let module = unsafe { LoadLibraryW(w.as_ptr()) };
        if module.is_null() {
            return Err(format!("加载失败：{}（可能是位数不符或缺依赖）", dll.display()));
        }
        let sym = unsafe { GetProcAddress(module, c"rime_get_api".as_ptr()) };
        if sym.is_null() {
            unsafe { FreeLibrary(module) };
            return Err("这个 dll 没有导出 rime_get_api，不是 librime".to_string());
        }
        // SAFETY: 符号签名就是 `RimeApi* rime_get_api(void)`（与 librime 的 ABI 约定一致）
        let get_api: unsafe extern "C" fn() -> *const RimeApiPrefix =
            unsafe { std::mem::transmute(sym) };
        let api = unsafe { get_api() };
        if api.is_null() {
            unsafe { FreeLibrary(module) };
            return Err("rime_get_api 返回空指针".to_string());
        }
        Ok(Self { module, api })
    }

    fn prepare(&self, shared: &Path, user: &Path) -> Vec<std::ffi::CString> {
        // CString 必须活到 finalize 之后，调用方持有返回值
        let shared_c = std::ffi::CString::new(shared.to_string_lossy().as_bytes()).unwrap();
        let user_c = std::ffi::CString::new(user.to_string_lossy().as_bytes()).unwrap();
        let dist = std::ffi::CString::new("Weasel").unwrap();
        let code = std::ffi::CString::new("weasel").unwrap();
        let ver = std::ffi::CString::new(env!("CARGO_PKG_VERSION")).unwrap();
        let app = std::ffi::CString::new("rime").unwrap();

        let mut traits = RimeTraits::new();
        traits.shared_data_dir = shared_c.as_ptr();
        traits.user_data_dir = user_c.as_ptr();
        traits.distribution_name = dist.as_ptr();
        traits.distribution_code_name = code.as_ptr();
        traits.distribution_version = ver.as_ptr();
        traits.app_name = app.as_ptr();

        unsafe {
            if let Some(f) = (*self.api).setup {
                f(&mut traits);
            }
            if let Some(f) = (*self.api).initialize {
                f(&mut traits);
            }
            if let Some(f) = (*self.api).deployer_initialize {
                f(&mut traits);
            }
        }
        vec![shared_c, user_c, dist, code, ver, app]
    }

    fn deploy(&self) -> bool {
        unsafe { (*self.api).deploy.map(|f| f() != 0).unwrap_or(false) }
    }

    /// 对齐 C++ `rime->deploy_config_file("weasel.yaml", "config_version")`。
    fn deploy_config_file(&self, file: &str, version_key: &str) -> bool {
        let f = std::ffi::CString::new(file).unwrap();
        let k = std::ffi::CString::new(version_key).unwrap();
        unsafe {
            (*self.api)
                .deploy_config_file
                .map(|fn_| fn_(f.as_ptr(), k.as_ptr()) != 0)
                .unwrap_or(false)
        }
    }

    /// 对齐 C++ `Configurator::SyncUserData`：sync_user_data() 成功后 join。
    fn sync_user_data(&self) -> bool {
        unsafe {
            let ok = (*self.api).sync_user_data.map(|f| f() != 0).unwrap_or(false);
            if ok {
                if let Some(join) = (*self.api).join_maintenance_thread {
                    join();
                }
            }
            ok
        }
    }

    /// `full_check = false` 时只在数据目录有改动时才真正重建（部署收敛的那个门）。
    fn start_maintenance(&self, full_check: bool) -> bool {
        unsafe {
            let ok = (*self.api)
                .start_maintenance
                .map(|f| f(full_check as Bool) != 0)
                .unwrap_or(false);
            if ok {
                if let Some(join) = (*self.api).join_maintenance_thread {
                    join();
                }
            }
            ok
        }
    }

    fn finalize(&self) {
        unsafe {
            if let Some(f) = (*self.api).finalize {
                f();
            }
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        unsafe {
            FreeLibrary(self.module);
        }
    }
}

// ─────────────────────────── 命令 ───────────────────────────

fn print_status(dll: &Path, shared: &Path, user: &Path) {
    println!("引擎  rime.dll : {}", dll.display());
    if let Ok(md) = std::fs::metadata(dll) {
        println!("      大小      : {} 字节", md.len());
        if let Ok(t) = md.modified() {
            println!("      构建时间  : {}", fmt_time(t));
        }
    }
    println!("共享数据目录 : {}{}", shared.display(), if shared.exists() { "" } else { "  （不存在）" });
    println!("用户数据目录 : {}{}", user.display(), if user.exists() { "" } else { "  （不存在）" });

    let build = user.join("build");
    if build.exists() {
        let mut count = 0usize;
        let mut newest: Option<std::time::SystemTime> = None;
        if let Ok(rd) = std::fs::read_dir(&build) {
            for e in rd.flatten() {
                if let Ok(rd2) = std::fs::read_dir(e.path()) {
                    for f in rd2.flatten() {
                        if f.path().extension().is_some_and(|x| x == "bin") {
                            count += 1;
                            if let Ok(t) = f.metadata().and_then(|m| m.modified()) {
                                newest = Some(newest.map_or(t, |n| n.max(t)));
                            }
                        }
                    }
                }
            }
        }
        println!("已编译产物   : {} 个 .bin{}", count, newest.map(|t| format!("，最新 {}", fmt_time(t))).unwrap_or_default());
    } else {
        println!("已编译产物   : 无（还没部署过）");
    }

    let user_yaml = user.join("user.yaml");
    if let Ok(text) = std::fs::read_to_string(&user_yaml) {
        for line in text.lines() {
            let l = line.trim();
            if let Some(rest) = l.strip_prefix("last_build_time:") {
                let v = rest.trim();
                match v.parse::<u64>() {
                    Ok(secs) => {
                        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
                        println!("上次部署时间 : {}（{v}）", fmt_time(t));
                    }
                    Err(_) => println!("上次部署时间 : {v}"),
                }
            }
        }
    }
}

/// 把 `SystemTime` 格式化成 `YYYY-MM-DD HH:MM:SS UTC`。
///
/// 不引第三方 crate，用 Howard Hinnant 的 civil_from_days 算法自己算日期。
/// 刻意显示 UTC 而不是本地时间：部署排障关心的是「两次构建谁更新」，
/// 绝对时区反而容易和日志里的时间戳对不上。
fn fmt_time(t: std::time::SystemTime) -> String {
    let Ok(d) = t.duration_since(std::time::UNIX_EPOCH) else {
        return "未知".to_string();
    };
    let secs = d.as_secs() as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, day) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{day:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

fn usage() {
    println!(
        "五笔98 · 部署器（Rust 版 WeaselDeployer，忠实兼容其 CLI）

用法:
  WeaselDeployer.exe [选项] <命令>

WeaselDeployer 兼容命令（安装包/快捷方式实际调用的口径）:
  /install  首次部署（等同 Configurator::Run(true) → UpdateWorkspace）
  /deploy   完整部署（等同 Configurator::UpdateWorkspace）
  /sync     同步用户数据（rime->sync_user_data + join）
  /dict     拉起完整词典对话框 WeaselDictQuery.exe（不降级）
  （无参数） 打开「输入法设定」窗口（勾选方案/默认方案）
  /? | /help 显示本帮助

damao-deploy 诊断命令:
  deploy    完整部署（等同 /deploy）
  check     只判断是否需要部署（有改动才重建）
  status    打印路径、已编译产物与上次部署时间
  version   打印引擎信息

选项:
  --dll <路径>      rime.dll 路径（默认自动查找）
  --shared <目录>   共享数据目录（默认 rime.dll 同级的 data）
  --user <目录>     用户数据目录（默认 %APPDATA%\\Rime）
  --dry-run         只打印将要执行的操作清单，不加载引擎、不落盘
  --keep-server     部署期不暂停输入法服务（旧行为；词库被映射占用时可能报 1224）

部署期服务协调（修复改码表后重新部署不生效）:
  运行中 WeaselServer.exe 会把 *.table.bin 钉在 MapViewOfFile 上，跨进程无法覆盖，
  编译会报 os error 1224。deploy /deploy /install /check 会先暂停服务释放映射，
  部署完成后经 explorer.exe 以普通桌面用户身份重启。可用环境变量
  DAMAO_DEPLOY_SERVER_PATH 指定服务端 exe 路径（默认部署器同目录）。"
    );
}

/// 打印 `/install`、`/deploy`、`/sync` 的操作清单（dry-run，与 C++ Configurator 逐条对齐）。
fn print_update_workspace_plan(cmd: &str, dll: &Path, shared: &Path, user: &Path) {
    println!("=== WeaselDeployer dry-run ===");
    println!("command : {cmd}");
    println!("dll     : {}", dll.display());
    println!("shared  : {}", shared.display());
    println!("user    : {}", user.display());
    match cmd {
        "/install" | "/deploy" | "deploy" => {
            println!("ops     : 6");
            println!("  [01] STOP    WeaselServer.exe（释放 *.table.bin 的 mmap，避免 os error 1224）");
            println!("  [02] ENSURE  <user>/schema/schema.yaml（首次部署生成方案清单，已存在则跳过）");
            println!("  [03] CALL    rime.deploy()");
            println!("  [04] CALL    rime.deploy_config_file(\"weasel.yaml\", \"config_version\")");
            println!("  [05] CALL    rime.start_maintenance(TRUE) + rime.join_maintenance_thread()");
            println!("  [06] START   explorer.exe → WeaselServer.exe（普通桌面用户会话）");
        }
        "check" => {
            println!("ops     : 4（start_maintenance(FALSE) 检测到改动时也会编译，故同样需要停服）");
            println!("  [01] STOP    WeaselServer.exe（释放 *.table.bin 的 mmap）");
            println!("  [02] CALL    rime.start_maintenance(FALSE) + rime.join_maintenance_thread()");
            println!("  [03] START   explorer.exe → WeaselServer.exe");
        }
        "/sync" => {
            println!("ops     : 2");
            println!("  [01] CALL    rime.sync_user_data()");
            println!("  [02] CALL    rime.join_maintenance_thread()");
        }
        "/dict" => {
            println!("ops     : 1");
            println!("  [01] SPAWN   WeaselDictQuery.exe（复用旧版完整词典对话框）");
        }
        _ => println!("ops     : 0（无副作用）"),
    }
}

fn main() -> std::process::ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut dll_arg: Option<PathBuf> = None;
    let mut shared_arg: Option<PathBuf> = None;
    let mut user_arg: Option<PathBuf> = None;
    let mut cmd: Option<String> = None;
    let mut dry_run = false;
    let mut keep_server = false;

    let mut i = 0;
    while i < argv.len() {
        match argv[i].as_str() {
            "--dll" => {
                i += 1;
                dll_arg = argv.get(i).map(PathBuf::from);
            }
            "--shared" => {
                i += 1;
                shared_arg = argv.get(i).map(PathBuf::from);
            }
            "--user" => {
                i += 1;
                user_arg = argv.get(i).map(PathBuf::from);
            }
            "--dry-run" => dry_run = true,
            "--keep-server" => keep_server = true,
            "-h" | "--help" | "help" | "/?" | "/help" => {
                usage();
                return std::process::ExitCode::SUCCESS;
            }
            other => cmd = Some(other.to_string()),
        }
        i += 1;
    }

    let Some(cmd) = cmd else {
        // 无参数 = 托盘右键「输入法设定」：打开设置窗口。
        // （旧行为只打印用法并 exit 2；GUI 子系统下用户看到的就是「打不开」。）
        let user = user_arg.unwrap_or_else(default_user);
        if settings_ui::run(&user) {
            return std::process::ExitCode::SUCCESS;
        }
        usage();
        return std::process::ExitCode::from(2);
    };

    // dry-run：只打印操作清单，不加载引擎、不落盘；DLL 缺失时用占位路径即可。
    if dry_run {
        let dll = find_dll(dll_arg.as_deref()).unwrap_or_else(|| PathBuf::from("<rime.dll>"));
        let shared = shared_arg.unwrap_or_else(|| default_shared(&dll));
        let user = user_arg.unwrap_or_else(default_user);
        print_update_workspace_plan(&cmd, &dll, &shared, &user);
        return std::process::ExitCode::SUCCESS;
    }

    let Some(dll) = find_dll(dll_arg.as_deref()) else {
        eprintln!("找不到 rime.dll。用 --dll 指定，或把本程序放到 rime.dll 旁边。");
        return std::process::ExitCode::from(1);
    };
    let shared = shared_arg.unwrap_or_else(|| default_shared(&dll));
    let user = user_arg.unwrap_or_else(default_user);
    // 升级迁移：老用户 default.custom.yaml 的 schema_list 整表覆盖不会自动
    // 包含新内置方案 wubi98s，部署/安装时自动补一行（幂等）。
    if matches!(cmd.as_str(), "deploy" | "/deploy" | "/install" | "check") {
        settings_ui::ensure_builtin_schemas(&user);
    }

    // /dict：拉起完整词典对话框，不阻塞、不降级（与 Rust 服务端 Ctrl+/ 同口径）。
    if cmd == "/dict" {
        let exe = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("WeaselDictQuery.exe")))
            .filter(|p| p.exists());
        match exe {
            Some(path) => {
                if std::process::Command::new(&path).spawn().is_err() {
                    eprintln!("/dict 拉起 {:?} 失败", path);
                }
            }
            None => eprintln!("/dict 找不到 WeaselDictQuery.exe"),
        }
        return std::process::ExitCode::SUCCESS;
    }

    if cmd == "status" {
        print_status(&dll, &shared, &user);
        return std::process::ExitCode::SUCCESS;
    }
    if cmd == "version" {
        println!("damao-deploy {}", env!("CARGO_PKG_VERSION"));
        println!("rime.dll   {}", dll.display());
        return std::process::ExitCode::SUCCESS;
    }

    // 2026-12-13 永久修复：部署期临时停服，释放字典 mmap。
    // check 也会触发 start_maintenance(FALSE) 编译，同样需要协调。
    #[cfg(windows)]
    let guard = if matches!(cmd.as_str(), "deploy" | "/deploy" | "/install" | "check") {
        server_guard::ServerGuard::acquire(!keep_server)
    } else {
        None
    };
    #[cfg(not(windows))]
    let _ = keep_server;

    #[cfg(windows)]
    if let Some(g) = &guard {
        println!(
            "已暂停输入法服务以释放词典映射：PID {}",
            g.stopped_pids()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",")
        );
    }

    let engine = match Engine::load(&dll) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("{e}");
            #[cfg(windows)]
            if let Some(g) = guard {
                g.restart();
            }
            return std::process::ExitCode::from(1);
        }
    };
    let _keep = engine.prepare(&shared, &user);

    let t0 = Instant::now();
    let code = match cmd.as_str() {
        // /install 与 /deploy 都走 Configurator::UpdateWorkspace 的完整序列：
        //   rime.deploy() → deploy_config_file("weasel.yaml","config_version")
        //   → start_maintenance(TRUE) → join_maintenance_thread()
        // 旧实现只做 deploy，缺 deploy_config_file → weasel.yaml 配置版本不更新。
        "deploy" | "/deploy" | "/install" => {
            println!("完整部署中…（首次会编全部词库，约 8-15 秒）");
            let ok = engine.deploy();
            // 对齐 C++：配置初始化（安装时写默认 weasel.yaml）。
            let cfg_ok = engine.deploy_config_file("weasel.yaml", "config_version");
            // 2026-11-11 修复：/deploy 必须真正编译词库（start_maintenance）。
            // start_maintenance 内部已 join_maintenance_thread（见 Engine::start_maintenance）。
            let maint_ok = engine.start_maintenance(true);
            let ms = t0.elapsed().as_millis();
            engine.finalize();
            // C++ 只在 start_maintenance 失败时返回 1；deploy 即使返回 0 也常成功
            // （NSIS 注释已记录）。这里保持同一口径，不因 deploy=0 误报失败。
            if cfg_ok && maint_ok {
                println!("完成（{ms} ms，deploy={ok}，config={cfg_ok}，maintenance={maint_ok}）");
                std::process::ExitCode::SUCCESS
            } else {
                eprintln!("部署返回失败（{ms} ms）—— deploy={ok} config={cfg_ok} maintenance={maint_ok}");
                eprintln!("可设 RIME_CONFIG_VERBOSE=1 重跑看详细日志。");
                std::process::ExitCode::from(1)
            }
        }
        // /sync 对齐 Configurator::SyncUserData：sync_user_data + join。
        "/sync" => {
            println!("同步用户数据…");
            let ok = engine.sync_user_data();
            let ms = t0.elapsed().as_millis();
            engine.finalize();
            if ok {
                println!("同步完成（{ms} ms）");
                std::process::ExitCode::SUCCESS
            } else {
                eprintln!("同步失败（{ms} ms）");
                std::process::ExitCode::from(1)
            }
        }
        "check" => {
            println!("检查是否需要部署…");
            // 返回值语义是「有没有启动维护线程」，不是成败：
            //   true  = 数据目录有改动，已经顺手重建
            //   false = 已是最新，什么都没做（正常状态，不是错误）
            let changed = engine.start_maintenance(false);
            let ms = t0.elapsed().as_millis();
            engine.finalize();
            if changed {
                println!("检测到改动，已重新编译（{ms} ms）");
            } else {
                println!("已是最新，无需部署（{ms} ms）");
            }
            std::process::ExitCode::SUCCESS
        }
        other => {
            eprintln!("未知命令：{other}");
            usage();
            engine.finalize();
            std::process::ExitCode::from(2)
        }
    };

    // FreeLibrary 必须发生在重启服务之前：确保部署器持有的 dll 不再占用编译产物。
    drop(_keep);
    drop(engine);
    #[cfg(windows)]
    if let Some(g) = guard {
        g.restart();
    }
    code
}

#[cfg(all(test, windows))]
mod tests {
    use super::server_guard::{exe_name, same_dir};
    use std::path::Path;

    /// 回归：szExeFile 是定长数组，不截 NUL 会让名字比较永远失败，
    /// 结果就是服务没停、部署静默报 os error 1224。
    #[test]
    fn exe_name_truncates_nul_padding() {
        let mut raw = vec![0u16; 260];
        for (i, ch) in "WeaselServer.exe".encode_utf16().enumerate() {
            raw[i] = ch;
        }
        assert_eq!(exe_name(&raw), "WeaselServer.exe");
        assert!("WeaselServer.exe".eq_ignore_ascii_case(&exe_name(&raw)));
    }

    #[test]
    fn same_dir_handles_slash_and_case() {
        let here = std::env::current_dir().unwrap();
        assert!(same_dir(&here, Path::new(&here.to_string_lossy().replace('\\', "/"))));
    }
}
