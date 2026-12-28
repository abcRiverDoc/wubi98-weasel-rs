//! 五笔98 · 纯 Rust 部署器（2026-12-28 fix79）
//!
//! 目标是替代 C++ `WeaselDeployer.exe` 的**全部子命令**：
//!   `weasel_deploy.exe /deploy`  → 重新部署（编译词典、配置）
//!   `weasel_deploy.exe /sync`    → 同步用户数据
//!   `weasel_deploy.exe /install` → 首次安装（配置初始化 + 部署）
//!   `weasel_deploy.exe /dict`    → 词典管理（GUI 列表）
//!   `weasel_deploy.exe`          → 输入法设置（GUI：方案清单 / 快捷键）
//!
//! 机制（不抄 C++ 代码，只复刻行为契约）：
//!   1. 抢 `Local\WeaselDeployerMutex` 互斥锁（30s 超时）；失败返回 2（忙）。
//!   2. 取进程内 `librime-next` 的 `RimeApi`，`setup` + `initialize`。
//!   3. `/deploy`：`rime->deploy()` → `deploy_config_file("weasel.yaml","config_version")`
//!      → `start_maintenance(TRUE)` → `join_maintenance_thread()`。
//!      `/sync`：`rime->sync_user_data()` → `join_maintenance_thread()`。
//!   4. 释放锁。
//!
//! fix86：GUI 用 Win32 原生控件（`comctl32` 列表框/复选框/编辑框，无第三方 GUI 依赖）。
//! 设置对话框通过 `librime-next` 的 levers 模块读写方案清单与快捷键；词典管理对话框
//! 通过 levers 的用户词典迭代器列出现有用户词典。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::ffi::CString;

use librime_next::c_api::{rime_get_api, RimeApi, RimeTraits};

#[cfg(windows)]
use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT};
#[cfg(windows)]
use windows::Win32::System::Threading::ReleaseMutex;

const MUTEX_NAME: &str = "Local\\WeaselDeployerMutex";

/// 退出码：0 成功 / 1 失败 / 2 忙（有另一个部署在跑）。
const RC_OK: i32 = 0;
const RC_FAIL: i32 = 1;
const RC_BUSY: i32 = 2;

#[cfg(windows)]
struct DeployMutex {
    handle: windows::Win32::Foundation::HANDLE,
    owned: bool,
}

#[cfg(windows)]
impl DeployMutex {
    /// 抢 `Local\WeaselDeployerMutex`；30s 超时。返回 None 表示没拿到（忙/失败）。
    fn acquire(name: &str, wait_ms: u32) -> Option<Self> {
        let w = weasel_core::util::wide(name);
        let handle = unsafe { CreateMutexW(None, false, windows::core::PCWSTR(w.as_ptr())) }.ok()?;
        let r = unsafe { WaitForSingleObject(handle, wait_ms) };
        if r == WAIT_TIMEOUT {
            // 忙：不持有，关掉句柄。
            unsafe {
                let _ = CloseHandle(handle);
            }
            return None;
        }
        let owned = r == WAIT_OBJECT_0 || r == WAIT_ABANDONED;
        if !owned {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return None;
        }
        Some(Self { handle, owned })
    }
}

#[cfg(windows)]
impl Drop for DeployMutex {
    fn drop(&mut self) {
        if self.owned {
            unsafe {
                let _ = ReleaseMutex(self.handle);
            }
            self.owned = false;
        }
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

/// 初始化进程内引擎（与 WeaselServer 的 setup 口径一致）。
fn init_engine(api: &'static RimeApi) {
    let (Some(setup), Some(initialize)) = (api.setup, api.initialize) else {
        return;
    };

    let appdata = std::env::var("APPDATA").unwrap_or_default();
    let user_dir = if appdata.is_empty() {
        "Rime".to_string()
    } else {
        format!("{appdata}/Rime")
    };
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let shared_dir = exe_dir
        .map(|d| d.join("data").to_string_lossy().into_owned())
        .unwrap_or_else(|| user_dir.clone());

    let c_user = CString::new(user_dir.as_str()).unwrap_or_default();
    let c_shared = CString::new(shared_dir.as_str()).unwrap_or_default();
    let c_dist = CString::new("五笔98").unwrap_or_default();
    let c_code = CString::new("weasel").unwrap_or_default();
    let c_ver = CString::new(env!("CARGO_PKG_VERSION")).unwrap_or_default();
    let c_app = CString::new("rime.weasel").unwrap_or_default();

    let mut traits = RimeTraits {
        data_size: std::mem::size_of::<RimeTraits>() as _,
        shared_data_dir: c_shared.as_ptr(),
        user_data_dir: c_user.as_ptr(),
        distribution_name: c_dist.as_ptr(),
        distribution_code_name: c_code.as_ptr(),
        distribution_version: c_ver.as_ptr(),
        app_name: c_app.as_ptr(),
        modules: std::ptr::null(),
        min_log_level: 0,
        log_dir: std::ptr::null(),
        prebuilt_data_dir: c_shared.as_ptr(),
        staging_dir: std::ptr::null(),
    };
    unsafe {
        setup(&mut traits);
        initialize(std::ptr::null_mut());
    }
}

/// `/deploy`：部署（编译词典 + 配置）。
fn do_deploy(api: &'static RimeApi) -> i32 {
    if let Some(deploy) = api.deploy {
        unsafe {
            deploy();
        }
    }
    if let Some(deploy_cfg) = api.deploy_config_file {
        let f = CString::new("weasel.yaml").unwrap();
        let k = CString::new("config_version").unwrap();
        unsafe {
            deploy_cfg(f.as_ptr(), k.as_ptr());
        }
    }
    if let Some(start) = api.start_maintenance {
        let ok = unsafe { start(1) };
        if ok == 0 {
            eprintln!("[weasel_deploy] start_maintenance 失败");
            return RC_FAIL;
        }
        if let Some(join) = api.join_maintenance_thread {
            unsafe {
                join();
            }
        }
    }
    RC_OK
}

/// `/sync`：同步用户数据。
fn do_sync(api: &'static RimeApi) -> i32 {
    let Some(sync) = api.sync_user_data else {
        eprintln!("[weasel_deploy] 该引擎不支持 sync_user_data");
        return RC_FAIL;
    };
    let ok = unsafe { sync() };
    if ok == 0 {
        eprintln!("[weasel_deploy] sync_user_data 失败");
        return RC_FAIL;
    }
    if let Some(join) = api.join_maintenance_thread {
        unsafe {
            join();
        }
    }
    RC_OK
}


// ------------------------------------------------------------------ GUI（fix86）

#[cfg(windows)]
mod gui {
    //! 输入法设置 / 词典管理窗口（Win32 原生控件，无第三方 GUI 依赖，无 .rc 资源）。
    //!
    //! 结构（与 C++ `SwitcherSettingsDialog` / `DictManagementDialog` 等价）：
    //!   * 设置：方案清单（已启用打 ✓，单击切换）、方案详情、快捷键、确定/取消；
    //!     确定 → `select_schemas` + `set_hotkeys` + `save_settings`（写入
    //!     `default.custom.yaml`），随后走 `weasel_deploy /deploy` 重编译。
    //!   * 词典管理：用户词典列表（`user_dict_iterator`），备份到同步目录。
    //!
    //! 所有 levers 调用都经 `slots` 表 + 固定槽位号（与
    //! `librime-next/src/c_api_levers.rs` 的 SLOT_COUNT 表同一顺序）。

    use std::ffi::c_void;
    use std::sync::atomic::{AtomicIsize, Ordering};

    use librime_next::c_api::{rime_get_api, RimeSchemaList};

    // 控件 id
    const IDC_SCHEMA_LIST: i32 = 1000;
    const IDC_SCHEMA_DESC: i32 = 1001;
    const IDC_HOTKEYS: i32 = 1003;
    const IDC_USER_DICT_LIST: i32 = 1007;
    const IDC_BACKUP: i32 = 1008;
    const BTN_OK: i32 = 1;
    const BTN_CANCEL: i32 = 2;
    const IDC_BACKUP_U: i32 = IDC_BACKUP;

    // levers 槽位号（见 c_api_levers.rs 的 fns 表）
    const S_CUSTOM_SETTINGS_DESTROY: usize = 1;
    const S_LOAD_SETTINGS: usize = 2;
    const S_SAVE_SETTINGS: usize = 3;
    const S_SWITCHER_SETTINGS_INIT: usize = 11;
    const S_GET_AVAILABLE_SCHEMA_LIST: usize = 12;
    const S_GET_SELECTED_SCHEMA_LIST: usize = 13;
    const S_SCHEMA_LIST_DESTROY: usize = 14;
    const S_GET_SCHEMA_ID: usize = 15;
    const S_GET_SCHEMA_NAME: usize = 16;
    const S_GET_SCHEMA_AUTHOR: usize = 18;
    const S_GET_SCHEMA_DESCRIPTION: usize = 19;
    const S_SELECT_SCHEMAS: usize = 21;
    const S_GET_HOTKEYS: usize = 22;
    const S_SET_HOTKEYS: usize = 23;
    const S_USER_DICT_ITER_INIT: usize = 24;
    const S_USER_DICT_ITER_DESTROY: usize = 25;
    const S_NEXT_USER_DICT: usize = 26;
    const S_BACKUP_USER_DICT: usize = 27;

    fn wide_z(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn wc_style() -> windows::Win32::UI::WindowsAndMessaging::WNDCLASS_STYLES {
        windows::Win32::UI::WindowsAndMessaging::WNDCLASS_STYLES(0)
    }

    fn br_btnface() -> windows::Win32::Graphics::Gdi::HBRUSH {
        windows::Win32::Graphics::Gdi::HBRUSH(16 as *mut c_void)
    }

    unsafe fn read_cstr(p: *const i8) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut bytes = Vec::new();
        let mut i = 0isize;
        loop {
            let c = *p.offset(i) as u8;
            if c == 0 {
                break;
            }
            bytes.push(c);
            i += 1;
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// 取 levers 表第 `idx` 个槽位并强转为函数指针类型 `T`。
    /// `levers` 是 `LeversApi*`：`data_size(4) + _pad(4)` 共 8 字节，接着是 `slots[0..]`。
    /// 按**字节偏移**读取（`read_unaligned`），不依赖 `usize` 对齐/指针宽度假设。
    unsafe fn slot<T: Copy>(levers: *mut c_void, idx: usize) -> Option<T> {
        if levers.is_null() {
            return None;
        }
        let base = (levers as *const u8).add(8 + idx * std::mem::size_of::<usize>());
        let raw = (base as *const usize).read_unaligned();
        if raw == 0 {
            return None;
        }
        Some(std::mem::transmute_copy::<usize, T>(&raw))
    }

    /// 取 levers 模块 → 初始化 switcher_settings 并 load；返回 (设置句柄, levers 表)。
    pub unsafe fn init_settings() -> Option<(*mut c_void, *mut c_void)> {
        let api = rime_get_api();
        if api.is_null() {
            return None;
        }
        let api = &*api;
        let find = api.find_module?;
        let m = find(b"levers\0".as_ptr() as *const i8);
        if m.is_null() {
            return None;
        }
        let get_api = (*m).get_api?;
        let lev = get_api() as *mut c_void;
        if lev.is_null() {
            return None;
        }
        let init: Option<unsafe extern "C" fn() -> *mut c_void> =
            slot(lev, S_SWITCHER_SETTINGS_INIT);
        let init = init?;
        let s = init();
        if s.is_null() {
            return None;
        }
        if let Some(load) = slot::<unsafe extern "C" fn(*mut c_void) -> i32>(lev, S_LOAD_SETTINGS) {
            load(s);
        }
        Some((s, lev))
    }

    pub unsafe fn destroy_settings(s: *mut c_void, lev: *mut c_void) {
        if let Some(d) = slot::<unsafe extern "C" fn(*mut c_void)>(lev, S_CUSTOM_SETTINGS_DESTROY) {
            d(s);
        }
    }

    // ---------------------------------------------------------- 设置窗口

    struct SettingsCtx {
        settings: *mut c_void,
        lev: *mut c_void,
        /// (schema_id, name, reserved)
        schemas: Vec<(String, String, *mut c_void)>,
        /// 初始是否启用（已选方案）
        enabled: Vec<bool>,
    }

    static SETTINGS_OK: AtomicIsize = AtomicIsize::new(0);

    unsafe fn fill_schemas(ctx: &mut SettingsCtx) {
        let mut avail = RimeSchemaList { size: 0, list: std::ptr::null_mut() };
        let mut sel = RimeSchemaList { size: 0, list: std::ptr::null_mut() };
        if let Some(f) = slot::<unsafe extern "C" fn(*mut c_void, *mut RimeSchemaList) -> i32>(
            ctx.lev, S_GET_SELECTED_SCHEMA_LIST) {
            f(ctx.settings, &mut sel);
        }
        if let Some(f) = slot::<unsafe extern "C" fn(*mut c_void, *mut RimeSchemaList) -> i32>(
            ctx.lev, S_GET_AVAILABLE_SCHEMA_LIST) {
            f(ctx.settings, &mut avail);
        }
        // 先追加已选（✓），再追加未选的可用方案。
        if !sel.list.is_null() && sel.size > 0 {
            for i in 0..sel.size {
                let it = &*sel.list.add(i);
                let id = read_cstr(it.schema_id as *const i8);
                let name = read_cstr(it.name as *const i8);
                let name = if name.is_empty() { id.clone() } else { name };
                ctx.schemas.push((id, name, it.reserved));
                ctx.enabled.push(true);
            }
        }
        if !avail.list.is_null() && avail.size > 0 {
            for i in 0..avail.size {
                let it = &*avail.list.add(i);
                let id = read_cstr(it.schema_id as *const i8);
                if ctx.schemas.iter().any(|(x, _, _)| *x == id) {
                    continue;
                }
                let name = read_cstr(it.name as *const i8);
                let name = if name.is_empty() { id.clone() } else { name };
                ctx.schemas.push((id, name, it.reserved));
                ctx.enabled.push(false);
            }
        }
    }

    unsafe fn show_detail(ctx: &SettingsCtx, hwnd: windows::Win32::Foundation::HWND, idx: usize) {
        if idx >= ctx.schemas.len() {
            return;
        }
        let info = ctx.schemas[idx].2;
        let mut text = String::new();
        if let Some(f) = slot::<unsafe extern "C" fn(*mut c_void) -> *const i8>(ctx.lev, S_GET_SCHEMA_NAME) {
            let n = read_cstr(f(info));
            if !n.is_empty() {
                text.push_str(&n);
            }
        }
        if let Some(f) = slot::<unsafe extern "C" fn(*mut c_void) -> *const i8>(ctx.lev, S_GET_SCHEMA_AUTHOR) {
            let n = read_cstr(f(info));
            if !n.is_empty() {
                text.push_str("\r\n\r\n");
                text.push_str(&n);
            }
        }
        if let Some(f) = slot::<unsafe extern "C" fn(*mut c_void) -> *const i8>(ctx.lev, S_GET_SCHEMA_DESCRIPTION) {
            let n = read_cstr(f(info));
            if !n.is_empty() {
                text.push_str("\r\n\r\n");
                text.push_str(&n);
            }
        }
        let w = wide_z(&text);
        windows::Win32::UI::WindowsAndMessaging::SetDlgItemTextW(
            hwnd, IDC_SCHEMA_DESC, windows::core::PCWSTR(w.as_ptr())).ok();
    }

    unsafe fn get_dlg_text(hwnd: windows::Win32::Foundation::HWND, id: i32) -> String {
        use windows::Win32::UI::WindowsAndMessaging::GetDlgItemTextW;
        let mut buf = [0u16; 1024];
        let n = GetDlgItemTextW(hwnd, id, &mut buf);
        String::from_utf16_lossy(&buf[..n as usize])
    }

    unsafe fn list_item_text(hlist: windows::Win32::Foundation::HWND, idx: usize) -> String {
        use windows::Win32::UI::WindowsAndMessaging::*;
        let len = SendMessageW(hlist, LB_GETTEXTLEN, Some(windows::Win32::Foundation::WPARAM(idx)), None).0 as usize;
        let mut buf = vec![0u16; len + 1];
        SendMessageW(hlist, LB_GETTEXT, Some(windows::Win32::Foundation::WPARAM(idx)),
                     Some(windows::Win32::Foundation::LPARAM(buf.as_mut_ptr() as isize)));
        String::from_utf16_lossy(&buf[..len])
    }

    unsafe fn list_set_text_prefix(hlist: windows::Win32::Foundation::HWND, idx: usize, text: &str) {
        use windows::Win32::UI::WindowsAndMessaging::*;
        // 删除旧项 + 在对应位置插入新文本：LB_INSERTSTRING。
        SendMessageW(hlist, LB_DELETESTRING, Some(windows::Win32::Foundation::WPARAM(idx)), None);
        let w = wide_z(text);
        SendMessageW(hlist, LB_INSERTSTRING, Some(windows::Win32::Foundation::WPARAM(idx)),
                     Some(windows::Win32::Foundation::LPARAM(w.as_ptr() as isize)));
    }

    unsafe extern "system" fn settings_wnd_proc(
        hwnd: windows::Win32::Foundation::HWND,
        msg: u32,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::UI::WindowsAndMessaging::*;

        let ctx = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsCtx;
        match msg {
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as i32;
                let code = ((wparam.0 >> 16) & 0xFFFF) as i32;
                match id {
                    BTN_OK => {
                        if !ctx.is_null() {
                            let c = &mut *ctx;
                            let hlist = GetDlgItem(Some(hwnd), IDC_SCHEMA_LIST).unwrap_or_default();
                            let mut picked: Vec<String> = Vec::new();
                            for i in 0..c.schemas.len() {
                                let t = list_item_text(hlist, i);
                                if t.starts_with('✓') {
                                    picked.push(c.schemas[i].0.clone());
                                }
                            }
                            if !picked.is_empty() {
                                let cstrs: Vec<std::ffi::CString> = picked.iter()
                                    .filter_map(|s| std::ffi::CString::new(s.as_str()).ok()).collect();
                                let ptrs: Vec<*const i8> = cstrs.iter().map(|c| c.as_ptr()).collect();
                                if let Some(f) = slot::<unsafe extern "C" fn(*mut c_void, *const *const i8, i32) -> i32>(
                                    c.lev, S_SELECT_SCHEMAS) {
                                    f(c.settings, ptrs.as_ptr(), ptrs.len() as i32);
                                }
                            }
                            let hk = get_dlg_text(hwnd, IDC_HOTKEYS);
                            if !hk.is_empty() {
                                if let Some(f) = slot::<unsafe extern "C" fn(*mut c_void, *const i8) -> i32>(
                                    c.lev, S_SET_HOTKEYS) {
                                    if let Ok(cs) = std::ffi::CString::new(hk.as_str()) {
                                        f(c.settings, cs.as_ptr());
                                    }
                                }
                            }
                            if let Some(f) = slot::<unsafe extern "C" fn(*mut c_void) -> i32>(c.lev, S_SAVE_SETTINGS) {
                                f(c.settings);
                            }
                        }
                        SETTINGS_OK.store(1, Ordering::SeqCst);
                        DestroyWindow(hwnd).ok();
                        LRESULT(0)
                    }
                    BTN_CANCEL => {
                        SETTINGS_OK.store(0, Ordering::SeqCst);
                        DestroyWindow(hwnd).ok();
                        LRESULT(0)
                    }
                    IDC_SCHEMA_LIST if code == 1 => {
                        // 双击（LBN_DBLCLK=2）切换 ✓；单击（LBN_SELCHANGE=1）看详情。
                        let c = &mut *ctx;
                        let hlist = GetDlgItem(Some(hwnd), IDC_SCHEMA_LIST).unwrap_or_default();
                        let sel = SendMessageW(hlist, LB_GETCURSEL, None, None).0 as usize;
                        if sel < c.schemas.len() {
                            show_detail(c, hwnd, sel);
                        }
                        LRESULT(0)
                    }
                    IDC_SCHEMA_LIST if code == 2 => {
                        let c = &mut *ctx;
                        let hlist = GetDlgItem(Some(hwnd), IDC_SCHEMA_LIST).unwrap_or_default();
                        let sel = SendMessageW(hlist, LB_GETCURSEL, None, None).0 as usize;
                        if sel < c.schemas.len() {
                            let t = list_item_text(hlist, sel);
                            let new_t = if t.starts_with('✓') {
                                format!("  {}", c.schemas[sel].1)
                            } else {
                                format!("✓ {}", c.schemas[sel].1)
                            };
                            list_set_text_prefix(hlist, sel, &new_t);
                            SendMessageW(hlist, LB_SETCURSEL, Some(windows::Win32::Foundation::WPARAM(sel)), None);
                        }
                        LRESULT(0)
                    }
                    _ => LRESULT(0),
                }
            }
            WM_CLOSE => {
                SETTINGS_OK.store(0, Ordering::SeqCst);
                DestroyWindow(hwnd).ok();
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    /// 打开「输入法设置」窗口。返回用户是否点了确定。
    pub unsafe fn run_settings_dialog() -> bool {
        use windows::Win32::Foundation::HINSTANCE;
        use windows::Win32::UI::WindowsAndMessaging::HMENU;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::*;

        let Some((settings, lev)) = init_settings() else {
            return false;
        };
        // 堆上分配（leak）：wndproc 通过 GWLP_USERDATA 读写同一个地址，
        // 不能在栈上（消息循环期间栈帧地址虽稳定，但借用检查不允许 &ctx 长期外借）。
        let ctx_owned = Box::leak(Box::new(SettingsCtx { settings, lev, schemas: Vec::new(), enabled: Vec::new() }));
        fill_schemas(ctx_owned);
        let ctx: &SettingsCtx = &*ctx_owned;

        let hinst = HINSTANCE(GetModuleHandleW(None).unwrap_or_default().0);
        let class = wide_z("WeaselDeployerSettings");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: wc_style(),
            lpfnWndProc: Some(settings_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: Default::default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: br_btnface(),
            lpszMenuName: windows::core::PCWSTR::null(),
            lpszClassName: windows::core::PCWSTR(class.as_ptr()),
            hIconSm: Default::default(),
        };
        RegisterClassExW(&wc);
        let title = wide_z("五笔98 - 输入法设置");
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            windows::core::PCWSTR(class.as_ptr()),
            windows::core::PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            200, 200, 680, 460,
            None, None, Some(hinst), None,
        ).unwrap_or_default();
        if hwnd.0.is_null() {
            destroy_settings(settings, lev);
            return false;
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx as *const SettingsCtx as isize);
        let hlist = CreateWindowExW(
            WINDOW_EX_STYLE(0), windows::core::w!("LISTBOX"), windows::core::w!(""),
            WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(LBS_NOTIFY as u32 | WS_VSCROLL.0),
            16, 24, 280, 340, Some(hwnd), Some(HMENU(IDC_SCHEMA_LIST as *mut c_void)),
            Some(hinst), None,
        ).unwrap_or_default();
        let _ = CreateWindowExW(
            WINDOW_EX_STYLE(0), windows::core::w!("EDIT"), windows::core::w!(""),
            WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_MULTILINE as u32 | ES_READONLY as u32 | WS_VSCROLL.0),
            312, 24, 340, 300, Some(hwnd), Some(HMENU(IDC_SCHEMA_DESC as *mut c_void)),
            Some(hinst), None,
        ).unwrap_or_default();
        let _ = CreateWindowExW(
            WINDOW_EX_STYLE(0), windows::core::w!("EDIT"), windows::core::w!(""),
            WS_CHILD | WS_VISIBLE | WS_BORDER,
            312, 336, 340, 24, Some(hwnd), Some(HMENU(IDC_HOTKEYS as *mut c_void)),
            Some(hinst), None,
        ).unwrap_or_default();
        let _ = CreateWindowExW(
            WINDOW_EX_STYLE(0), windows::core::w!("BUTTON"), windows::core::w!("确定"),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            480, 380, 80, 28, Some(hwnd), Some(HMENU(BTN_OK as *mut c_void)), Some(hinst), None,
        ).unwrap_or_default();
        let _ = CreateWindowExW(
            WINDOW_EX_STYLE(0), windows::core::w!("BUTTON"), windows::core::w!("取消"),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_PUSHBUTTON as u32),
            570, 380, 80, 28, Some(hwnd), Some(HMENU(BTN_CANCEL as *mut c_void)), Some(hinst), None,
        ).unwrap_or_default();
        // 填充列表：已启用打 ✓。
        for i in 0..ctx.schemas.len() {
            let mark = if ctx.enabled.get(i).copied().unwrap_or(false) { "✓ " } else { "  " };
            let text = format!("{}{}", mark, ctx.schemas[i].1);
            let w = wide_z(&text);
            SendMessageW(hlist, LB_ADDSTRING,
                         Some(windows::Win32::Foundation::WPARAM(0)),
                         Some(windows::Win32::Foundation::LPARAM(w.as_ptr() as isize)));
        }
        if let Some(f) = slot::<unsafe extern "C" fn(*mut c_void) -> *const i8>(lev, S_GET_HOTKEYS) {
            let hk = read_cstr(f(settings));
            let w = wide_z(&hk);
            SetDlgItemTextW(hwnd, IDC_HOTKEYS, windows::core::PCWSTR(w.as_ptr())).ok();
        }
        ShowWindow(hwnd, SW_SHOW);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        destroy_settings(settings, lev);
        SETTINGS_OK.load(Ordering::SeqCst) != 0
    }

    // ---------------------------------------------------------- 词典管理窗口

    struct DictCtx {
        lev: *mut c_void,
        dicts: Vec<String>,
    }

    static DICT_CTX: AtomicIsize = AtomicIsize::new(0);

    unsafe extern "system" fn dict_wnd_proc(
        hwnd: windows::Win32::Foundation::HWND,
        msg: u32,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::UI::WindowsAndMessaging::*;

        match msg {
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as i32;
                let ctx = DICT_CTX.load(Ordering::SeqCst) as *mut DictCtx;
                if id == IDC_BACKUP && !ctx.is_null() {
                    let c = &*ctx;
                    let hlist = GetDlgItem(Some(hwnd), IDC_USER_DICT_LIST).unwrap_or_default();
                    let sel = SendMessageW(hlist, LB_GETCURSEL, None, None).0 as usize;
                    if sel < c.dicts.len() {
                        let name = c.dicts[sel].clone();
                        if let Ok(cs) = std::ffi::CString::new(name.as_str()) {
                            let ok = slot::<unsafe extern "C" fn(*const i8) -> i32>(c.lev, S_BACKUP_USER_DICT)
                                .map(|f| f(cs.as_ptr()))
                                .unwrap_or(0);
                            let msg = if ok != 0 {
                                "已备份到同步目录（见 userdb.txt）"
                            } else {
                                "备份失败"
                            };
                            let t = wide_z(msg);
                            let cap = wide_z("词典管理");
                            MessageBoxW(Some(hwnd), windows::core::PCWSTR(t.as_ptr()),
                                        windows::core::PCWSTR(cap.as_ptr()), MB_OK);
                        }
                    }
                    return LRESULT(0);
                }
                if id == BTN_CANCEL || id == BTN_OK {
                    DestroyWindow(hwnd).ok();
                    return LRESULT(0);
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                DestroyWindow(hwnd).ok();
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    /// 打开「词典管理」窗口。
    pub unsafe fn run_dict_dialog() {
        use windows::Win32::Foundation::HINSTANCE;
        use windows::Win32::UI::WindowsAndMessaging::HMENU;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::*;

        let Some((settings, lev)) = init_settings() else {
            return;
        };
        // 用户词典迭代（levers 的 user_dict_iterator）。
        let mut dicts: Vec<String> = Vec::new();
        if let Some(init) = slot::<unsafe extern "C" fn(*mut c_void) -> i32>(lev, S_USER_DICT_ITER_INIT) {
            // iterator 是 8 字节小结构（opaque），用一个 64 字节缓冲传。
            let mut iter = [0u8; 64];
            let _ = init(iter.as_mut_ptr() as *mut c_void);
            if let Some(next) = slot::<unsafe extern "C" fn(*mut c_void) -> *const i8>(lev, S_NEXT_USER_DICT) {
                loop {
                    let p = next(iter.as_mut_ptr() as *mut c_void);
                    if p.is_null() {
                        break;
                    }
                    let s = read_cstr(p);
                    if s.is_empty() {
                        break;
                    }
                    dicts.push(s);
                }
            }
            if let Some(destroy) = slot::<unsafe extern "C" fn(*mut c_void)>(lev, S_USER_DICT_ITER_DESTROY) {
                destroy(iter.as_mut_ptr() as *mut c_void);
            }
        }
        destroy_settings(settings, lev);

        let hinst = HINSTANCE(GetModuleHandleW(None).unwrap_or_default().0);
        let class = wide_z("WeaselDeployerDict");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: wc_style(),
            lpfnWndProc: Some(dict_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: Default::default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: br_btnface(),
            lpszMenuName: windows::core::PCWSTR::null(),
            lpszClassName: windows::core::PCWSTR(class.as_ptr()),
            hIconSm: Default::default(),
        };
        RegisterClassExW(&wc);
        let title = wide_z("五笔98 - 词典管理");
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0), windows::core::PCWSTR(class.as_ptr()),
            windows::core::PCWSTR(title.as_ptr()), WS_OVERLAPPEDWINDOW,
            200, 200, 520, 380, None, None, Some(hinst), None,
        ).unwrap_or_default();
        if hwnd.0.is_null() {
            return;
        }
        let hlist = CreateWindowExW(
            WINDOW_EX_STYLE(0), windows::core::w!("LISTBOX"), windows::core::w!(""),
            WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(LBS_NOTIFY as u32 | WS_VSCROLL.0),
            16, 24, 360, 260, Some(hwnd), Some(HMENU(IDC_USER_DICT_LIST as *mut c_void)),
            Some(hinst), None,
        ).unwrap_or_default();
        for d in &dicts {
            let w = wide_z(d);
            SendMessageW(hlist, LB_ADDSTRING,
                         Some(windows::Win32::Foundation::WPARAM(0)),
                         Some(windows::Win32::Foundation::LPARAM(w.as_ptr() as isize)));
        }
        let _ = CreateWindowExW(
            WINDOW_EX_STYLE(0), windows::core::w!("BUTTON"), windows::core::w!("备份"),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_PUSHBUTTON as u32),
            400, 24, 90, 28, Some(hwnd), Some(HMENU(IDC_BACKUP as *mut c_void)), Some(hinst), None,
        ).unwrap_or_default();
        let _ = CreateWindowExW(
            WINDOW_EX_STYLE(0), windows::core::w!("BUTTON"), windows::core::w!("关闭"),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_PUSHBUTTON as u32),
            400, 292, 90, 28, Some(hwnd), Some(HMENU(BTN_CANCEL as *mut c_void)), Some(hinst), None,
        ).unwrap_or_default();
        let ctx = Box::leak(Box::new(DictCtx { lev, dicts })) as *mut DictCtx;
        DICT_CTX.store(ctx as isize, Ordering::SeqCst);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx as isize);
        ShowWindow(hwnd, SW_SHOW);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        DICT_CTX.store(0, Ordering::SeqCst);
        drop(unsafe { Box::from_raw(ctx) });
    }
}

fn print_usage() {
    eprintln!(
        "用法: weasel_deploy.exe [子命令]\n\
         （无参数）  打开输入法设置（方案清单 / 快捷键）\n\
         /dict     打开词典管理（用户词典备份）\n\
         /install  首次安装（配置初始化 + 部署）\n\
         /deploy   重新部署（编译词典与配置）\n\
         /sync     同步用户数据\n\
         /?        显示本帮助"
    );
}

fn main() {
    // 支持 `/deploy` 与 `deploy` 两种写法（NSIS 用前者，手工试可用后者）。
    // 无参数 = 打开输入法设置（GUI），等同 C++ WeaselDeployer 双击。
    let arg = std::env::args().skip(1).find(|a| !a.is_empty()).unwrap_or_default();
    let cmd = arg.trim_start_matches('/').trim_start_matches('-').to_ascii_lowercase();

    if cmd == "?" || cmd == "help" {
        print_usage();
        std::process::exit(RC_OK);
    }

    // 引擎初始化（GUI 与 CLI 都要）。
    let api_pre = rime_get_api();
    if api_pre.is_null() {
        eprintln!("[weasel_deploy] rime_get_api 返回空");
        std::process::exit(RC_FAIL);
    }
    // SAFETY: rime_get_api 返回进程内静态表。
    let api: &'static RimeApi = unsafe { &*api_pre };
    init_engine(api);

    // GUI 分支：不进 DeployMutex（与 C++ 一致——设置对话框不占部署锁）。
    #[cfg(windows)]
    if cmd.is_empty() || cmd == "dict" {
        let rc = unsafe {
            if cmd.is_empty() {
                // 确定 → 需要部署一次（方案清单/快捷键已写入 default.custom.yaml）。
                let ok = gui::run_settings_dialog();
                if ok {
                    // 走部署路径（无窗口子命令已实现）。
                    do_deploy(api)
                } else {
                    RC_OK
                }
            } else {
                gui::run_dict_dialog();
                RC_OK
            }
        };
        std::process::exit(rc);
    }

    if cmd != "deploy" && cmd != "sync" && cmd != "install" {
        print_usage();
        std::process::exit(RC_FAIL);
    }

    // 抢锁（30s 超时）。
    #[cfg(windows)]
    let guard = match DeployMutex::acquire(MUTEX_NAME, 30_000) {
        Some(g) => g,
        None => {
            eprintln!("[weasel_deploy] 另一个部署正在运行，已放弃");
            std::process::exit(RC_BUSY);
        }
    };
    #[cfg(not(windows))]
    let _guard = ();

    // /install 与 /deploy 同一路径：配置初始化 + 部署（Rust 版无图形向导）。
    let rc = if cmd == "deploy" || cmd == "install" { do_deploy(api) } else { do_sync(api) };
    drop(guard);
    std::process::exit(rc);
}
