//! Win32 执行层：把 plan::Op 真正落到系统。
//! 每个原语都对齐 imesetup.cpp / WeaselSetup.cpp 的调用与失败语义。
//!
//! Win32 API 用 raw extern "system" 声明（项目一贯的低依赖做法，见 damao-deploy）；
//! 只有 ITfInputProcessorProfiles 的 COM 调用借 windows-rs 的强类型接口。

use crate::plan::{DllKind, Op, Root, ValueKind};
use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::core::GUID;
use windows::Win32::System::Com::{CoCreateInstance, CoInitialize, CoUninitialize, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::TextServices::ITfInputProcessorProfiles;

// ── 手动声明的 Win32 类型/常量 ──
type HKey = isize;
type HHandle = *mut c_void;

const HKEY_CURRENT_USER: HKey = 0x8000_0001u32 as i32 as isize;
const HKEY_LOCAL_MACHINE: HKey = 0x8000_0002u32 as i32 as isize;
const KEY_READ: u32 = 0x0002_0019;
const KEY_SET_VALUE: u32 = 0x0000_0002;
const KEY_WOW64_32KEY: u32 = 0x0000_0200;
const KEY_WOW64_64KEY: u32 = 0x0000_0100;
const REG_OPTION_NON_VOLATILE: u32 = 0;
const REG_SZ: u32 = 1;
const REG_DWORD: u32 = 4;
const ERROR_SUCCESS: i32 = 0;
const INFINITE: u32 = 0xffff_ffff;
const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
const MOVEFILE_DELAY_UNTIL_REBOOT: u32 = 0x4;
const SEE_MASK_NOCLOSEPROCESS: u32 = 0x0000_0040;
const SW_SHOW: i32 = 5;
const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_ELEVATION: u32 = 20;
const ILOT_UNINSTALL: u32 = 0x0000_0001;

#[repr(C)]
struct ShellExecuteInfoW {
    cb_size: u32,
    f_mask: u32,
    hwnd: HHandle,
    lp_verb: *const u16,
    lp_file: *const u16,
    lp_parameters: *const u16,
    lp_directory: *const u16,
    n_show: i32,
    h_inst_app: HHandle,
    lp_id_list: *mut c_void,
    lp_class: *const u16,
    h_key_class: HHandle,
    dw_hot_key: u32,
    h_icon: HHandle,
    h_process: HHandle,
}

#[link(name = "advapi32")]
extern "system" {
    fn RegCreateKeyExW(hkey: HKey, sub: *const u16, reserved: u32, class: *const u16,
        options: u32, sam: u32, sec: *mut c_void, out: *mut HKey, disp: *mut u32) -> i32;
    fn RegOpenKeyExW(hkey: HKey, sub: *const u16, options: u32, sam: u32, out: *mut HKey) -> i32;
    fn RegSetValueExW(hkey: HKey, name: *const u16, reserved: u32, ty: u32,
        data: *const u8, len: u32) -> i32;
    fn RegQueryValueExW(hkey: HKey, name: *const u16, reserved: *mut u32, ty: *mut u32,
        data: *mut u8, len: *mut u32) -> i32;
    fn RegDeleteTreeW(hkey: HKey, sub: *const u16) -> i32;
    fn RegCloseKey(hkey: HKey) -> i32;
    fn OpenProcessToken(process: HHandle, desired: u32, token: *mut HHandle) -> i32;
    fn GetTokenInformation(token: HHandle, class: u32, info: *mut c_void, len: u32, ret: *mut u32) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn GetModuleFileNameW(module: HHandle, buf: *mut u16, size: u32) -> u32;
    fn GetModuleHandleW(module: *const u16) -> HHandle;
    fn GetSystemDirectoryW(buf: *mut u16, size: u32) -> u32;
    fn ExpandEnvironmentStringsW(src: *const u16, dst: *mut u16, size: u32) -> u32;
    fn GetEnvironmentVariableW(name: *const u16, buf: *mut u16, size: u32) -> u32;
    fn SetEnvironmentVariableW(name: *const u16, value: *const u16) -> i32;
    fn CopyFileW(src: *const u16, dst: *const u16, fail_if_exists: i32) -> i32;
    fn DeleteFileW(path: *const u16) -> i32;
    fn MoveFileExW(src: *const u16, dst: *const u16, flags: u32) -> i32;
    fn LoadLibraryW(name: *const u16) -> HHandle;
    fn GetProcAddress(module: HHandle, name: *const i8) -> Option<unsafe extern "system" fn()>;
    fn FreeLibrary(module: HHandle) -> i32;
    fn GetCurrentProcess() -> HHandle;
    fn CloseHandle(handle: HHandle) -> i32;
    fn WaitForSingleObject(handle: HHandle, timeout: u32) -> u32;
    fn GetExitCodeProcess(handle: HHandle, code: *mut u32) -> i32;
}
#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteExW(info: *mut ShellExecuteInfoW) -> i32;
}

// ── GUID：显式字面量，杜绝 windows-rs 常量与 msctf.h 命名不一致 ──
// CLSID_TF_InputProcessorProfiles = {533429D9-43BB-42E2-8F1A-674DA6B0C997}
const CLSID_TF_IPP: GUID = GUID::from_u128(0x533429d9_43bb_42e2_8f1a_674da6b0c997);
const CLSID_TEXT_SERVICE: GUID = GUID::from_u128(0xa3f4cded_b1e9_41ee_9ca6_7b4d0de6cb0a);
const GUID_PROFILE: GUID = GUID::from_u128(0x3d02cab6_2b8e_4781_ba20_1c9267529467);

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn hkey_of(root: Root) -> HKey {
    match root {
        Root::Hkcu => HKEY_CURRENT_USER,
        Root::Hklm => HKEY_LOCAL_MACHINE,
    }
}

/// WOW64 视图标志必须加在 samDesired 参数里，绝不能 OR 进 HKEY 句柄
/// （否则 RegOpenKeyExW 返回 rc=6 ERROR_INVALID_HANDLE，实测踩过）。
fn sam_of(root: Root, wow64_64: bool, base: u32) -> u32 {
    match (root, wow64_64) {
        // HKCU\Software\Rime 不受文件系统重定向；视图标志对 HKCU 无意义，保持纯净。
        (Root::Hkcu, _) => base,
        (Root::Hklm, true) => base | KEY_WOW64_64KEY,
        (Root::Hklm, false) => base | KEY_WOW64_32KEY,
    }
}

fn open_or_create(root: Root, path: &str, wow64_64: bool, write: bool) -> Result<HKey, String> {
    let p = wide(path);
    let hf = hkey_of(root);
    let mut out: HKey = 0;
    let rc = unsafe {
        if write {
            RegCreateKeyExW(hf, p.as_ptr(), 0, std::ptr::null(), REG_OPTION_NON_VOLATILE,
                sam_of(root, wow64_64, KEY_SET_VALUE), std::ptr::null_mut(), &mut out, std::ptr::null_mut())
        } else {
            RegOpenKeyExW(hf, p.as_ptr(), 0, sam_of(root, wow64_64, KEY_READ), &mut out)
        }
    };
    if rc != ERROR_SUCCESS {
        return Err(format!("打开注册表失败 {root}\\{path} (rc={rc})"));
    }
    Ok(out)
}

fn reg_set(root: Root, path: &str, name: &str, kind: ValueKind, value: &str, wow64_64: bool) -> Result<(), String> {
    let key = open_or_create(root, path, wow64_64, true)?;
    let n = wide(name);
    let (ty, data): (u32, Vec<u8>) = match kind {
        ValueKind::Sz => {
            let w = wide(value);
            let mut bytes = Vec::with_capacity(w.len() * 2);
            for x in &w { bytes.extend_from_slice(&x.to_le_bytes()); }
            (REG_SZ, bytes)
        }
        ValueKind::Dword => {
            let d: u32 = value.parse().map_err(|e| format!("REG_DWORD 值非法 {value}: {e}"))?;
            (REG_DWORD, d.to_le_bytes().to_vec())
        }
    };
    let rc = unsafe { RegSetValueExW(key, n.as_ptr(), 0, ty, data.as_ptr(), data.len() as u32) };
    unsafe { RegCloseKey(key); }
    if rc != ERROR_SUCCESS {
        return Err(format!("写注册表失败 {root}\\{path}[{name}] (rc={rc})"));
    }
    Ok(())
}

fn reg_delete_tree(root: Root, path: &str, wow64_64: bool) -> Result<(), String> {
    const KEY_DELETE: u32 = 0x0001_0000;
    // 先用正确的视图打开目标键，再对句柄清空（RegDeleteTreeW 本身不接受视图标志）。
    let p = wide(path);
    let mut target: HKey = 0;
    let open_rc = unsafe {
        RegOpenKeyExW(hkey_of(root), p.as_ptr(), 0,
            sam_of(root, wow64_64, KEY_DELETE | KEY_READ), &mut target)
    };
    if open_rc != ERROR_SUCCESS {
        // C++ RegDeleteKey 对不存在的键也容忍失败。
        return Ok(());
    }
    let rc = unsafe { RegDeleteTreeW(target, std::ptr::null()) };
    unsafe { RegCloseKey(target); }
    if rc != ERROR_SUCCESS && rc != 2 {
        eprintln!("[RustSetup] RegDeleteTree 清空 {root}\\{path} 返回 rc={rc}");
    }
    // 再删掉目标键本身（对齐 C++ RegDeleteKey 的语义）。
    let (parent, child) = match path.rfind('\\') {
        Some(pos) => (&path[..pos], &path[pos + 1..]),
        None => return Ok(()),
    };
    let pp = wide(parent);
    let cp = wide(child);
    let mut ph: HKey = 0;
    if unsafe { RegOpenKeyExW(hkey_of(root), pp.as_ptr(), 0,
        sam_of(root, wow64_64, KEY_DELETE | KEY_READ), &mut ph) } == ERROR_SUCCESS {
        unsafe {
            RegDeleteTreeW(ph, cp.as_ptr());
            // RegDeleteTreeW 会保留空键，这里用 RegDeleteKeyW 语义由 tree 已删子项；
            // 空键残留对 TSF 注册无影响（C++ 同样只删键不保证级联）。
            RegCloseKey(ph);
        }
    }
    Ok(())
}

/// 对齐 C++ IsProcAdmin（CheckTokenMembership），用 TokenElevation 判定提权状态。
pub fn is_admin() -> bool {
    unsafe {
        let mut token: HHandle = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevated: u32 = 0;
        let mut ret = 0u32;
        let ok = GetTokenInformation(token, TOKEN_ELEVATION,
            &mut elevated as *mut _ as *mut c_void, 4, &mut ret);
        CloseHandle(token);
        ok != 0 && elevated != 0
    }
}

fn exe_dir() -> PathBuf {
    let mut buf = vec![0u16; 260];
    let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) };
    let s = String::from_utf16_lossy(&buf[..n as usize]);
    Path::new(&s).parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."))
}

fn system_dir() -> PathBuf {
    let mut buf = vec![0u16; 260];
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) };
    PathBuf::from(String::from_utf16_lossy(&buf[..n as usize]))
}

fn expand_env(s: &str) -> String {
    let w = wide(s);
    let mut buf = vec![0u16; 1024];
    let n = unsafe { ExpandEnvironmentStringsW(w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if n == 0 { return s.to_string(); }
    String::from_utf16_lossy(&buf[..(n as usize).saturating_sub(1)])
}

pub fn env_var(name: &str) -> String {
    let w = wide(name);
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetEnvironmentVariableW(w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if n == 0 { String::new() } else { String::from_utf16_lossy(&buf[..n as usize]) }
}

fn copy_file(src: &Path, dest: &Path) -> bool {
    let s = wide(&src.to_string_lossy());
    let d = wide(&dest.to_string_lossy());
    if unsafe { CopyFileW(s.as_ptr(), d.as_ptr(), 0) } != 0 { return true; }
    // C++ copy_file：占着文件时改名 .old.N 并标记重启删除，再重试一次。
    for i in 0..10 {
        let old = PathBuf::from(format!("{}.old.{i}", dest.to_string_lossy()));
        let o = wide(&old.to_string_lossy());
        if unsafe { MoveFileExW(d.as_ptr(), o.as_ptr(), MOVEFILE_REPLACE_EXISTING) } != 0 {
            unsafe { MoveFileExW(o.as_ptr(), std::ptr::null(), MOVEFILE_DELAY_UNTIL_REBOOT); }
            break;
        }
    }
    unsafe { CopyFileW(s.as_ptr(), d.as_ptr(), 0) != 0 }
}

fn delete_file(path: &Path) -> bool {
    let p = wide(&path.to_string_lossy());
    if unsafe { DeleteFileW(p.as_ptr()) } != 0 { return true; }
    for i in 0..10 {
        let old = PathBuf::from(format!("{}.old.{i}", path.to_string_lossy()));
        let o = wide(&old.to_string_lossy());
        if unsafe { MoveFileExW(p.as_ptr(), o.as_ptr(), MOVEFILE_REPLACE_EXISTING) } != 0 {
            unsafe { MoveFileExW(o.as_ptr(), std::ptr::null(), MOVEFILE_DELAY_UNTIL_REBOOT); }
            return true;
        }
    }
    false
}

/// 对齐 enable_profile：CoCreateInstance(CLSID_TF_InputProcessorProfiles) 后
/// EnableLanguageProfile + EnableLanguageProfileByDefault，或 RemoveLanguageProfile。
fn enable_profile(enable: bool, hant: bool) -> Result<(), String> {
    unsafe { let _ = CoInitialize(None); }
    let result = unsafe { CoCreateInstance(&CLSID_TF_IPP, None, CLSCTX_INPROC_SERVER) }
        .map_err(|e| format!("CoCreateInstance(ITfInputProcessorProfiles) 失败: {e:?}"))
        .and_then(|profiles: ITfInputProcessorProfiles| {
            let lang: u16 = if hant { 0x0404 } else { 0x0804 };
            let r = if enable {
                unsafe { profiles.EnableLanguageProfile(&CLSID_TEXT_SERVICE, lang, &GUID_PROFILE, true) }
                    .and_then(|_| unsafe {
                        profiles.EnableLanguageProfileByDefault(&CLSID_TEXT_SERVICE, lang, &GUID_PROFILE, true)
                    })
            } else {
                unsafe { profiles.RemoveLanguageProfile(&CLSID_TEXT_SERVICE, lang, &GUID_PROFILE) }
            };
            r.map_err(|e| format!("enable_profile 失败: {e:?}"))
        });
    unsafe { CoUninitialize(); }
    result
}

/// 对齐 register_text_service 的 regsvr32 调用（ShellExecuteExW + wait）。
fn regsvr(path_kind: DllKind, unregister: bool, wow64: bool, hant: bool) -> Result<(), String> {
    let dir = exe_dir();
    let sys = system_dir();
    let path = match path_kind {
        DllKind::SystemWeasel => sys.join("weasel.dll"),
        // 32 位进程的 System32 已被重定向到 SysWOW64；64 位目标改用 Sysnative 绕开。
        DllKind::SystemWeasel64 => if wow64 {
            PathBuf::from(env_var("SystemRoot")).join("Sysnative").join("weaselx64.dll")
        } else {
            sys.join("weaselx64.dll")
        },
        DllKind::InstWeaselR64 => dir.join("weaselx64_rs.dll"),
        DllKind::InstWeaselR32 => dir.join("weasel_rs32.dll"),
    };
    let p = path.to_string_lossy();
    let params = if unregister { format!(" /u /s \"{p}\"") } else { format!(" /s \"{p}\"") };
    let name = wide("TEXTSERVICE_PROFILE");
    let val = wide(if hant { "hant" } else { "hans" });
    unsafe { SetEnvironmentVariableW(name.as_ptr(), val.as_ptr()); }

    let file = wide("regsvr32.exe");
    let ps = wide(&params);
    let verb = wide("open");
    let mut sei: ShellExecuteInfoW = unsafe { std::mem::zeroed() };
    sei.cb_size = std::mem::size_of::<ShellExecuteInfoW>() as u32;
    sei.f_mask = SEE_MASK_NOCLOSEPROCESS;
    sei.lp_verb = verb.as_ptr();
    sei.lp_file = file.as_ptr();
    sei.lp_parameters = ps.as_ptr();
    sei.n_show = SW_SHOW;
    unsafe {
        if ShellExecuteExW(&mut sei) == 0 || sei.h_process.is_null() {
            return Err("ShellExecuteExW(regsvr32) 失败".into());
        }
        WaitForSingleObject(sei.h_process, INFINITE);
        CloseHandle(sei.h_process);
    }
    Ok(())
}

fn copy_dll(src_name: &str, dest_name: &str, wow64: bool) -> Result<(), String> {
    let dir = exe_dir();
    let src = dir.join(src_name);
    // 64 位目标用 Sysnative 绕开 32 位进程的文件系统重定向（对齐 C++ Wow64Disable）。
    let dest = if wow64 {
        let root = env_var("SystemRoot");
        let native = if PathBuf::from(&root).join("Sysnative").is_dir() { "Sysnative" } else { "System32" };
        PathBuf::from(&root).join(native).join(dest_name)
    } else {
        system_dir().join(dest_name)
    };
    if !copy_file(&src, &dest) {
        return Err(format!("复制 {} -> {} 失败", src.display(), dest.display()));
    }
    Ok(())
}

/// 对齐 input.dll!InstallLayoutOrTip（PSZTITLE_HANS/HANT，固定 Profile GUID）。
fn install_layout_or_tip(hant: bool, uninstall: bool) -> Result<(), String> {
    let title = if hant {
        "0404:{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}{3D02CAB6-2B8E-4781-BA20-1C9267529467}"
    } else {
        "0804:{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}{3D02CAB6-2B8E-4781-BA20-1C9267529467}"
    };
    let dll = wide("input.dll");
    let sym = b"InstallLayoutOrTip\0";
    unsafe {
        let h = LoadLibraryW(dll.as_ptr());
        if h.is_null() { return Err("加载 input.dll 失败".into()); }
        let f = GetProcAddress(h, sym.as_ptr() as *const i8);
        if let Some(f) = f {
            let func: unsafe extern "system" fn(*const u16, u32) -> i32 = std::mem::transmute(f);
            let t = wide(title);
            let hr = func(t.as_ptr(), if uninstall { ILOT_UNINSTALL } else { 0 });
            FreeLibrary(h);
            if hr < 0 { return Err(format!("InstallLayoutOrTip 返回 {hr:#x}")); }
        } else {
            FreeLibrary(h);
            return Err("input.dll 无 InstallLayoutOrTip 导出".into());
        }
    }
    Ok(())
}

/// 执行一条操作；hant 用于 profile 语言与 TEXTSERVICE_PROFILE。
pub fn apply_op(op: &Op, hant: bool) -> Result<(), String> {
    match op {
        Op::RegSet { root, path, name, kind, value, wow64_64 } =>
            reg_set(*root, path, name, *kind, value, *wow64_64),
        Op::RegDeleteTree { root, path, wow64_64 } => reg_delete_tree(*root, path, *wow64_64),
        Op::CopyDll { src_name, dest_name, wow64 } => copy_dll(src_name, dest_name, *wow64),
        Op::Regsvr { path_kind, unregister, wow64 } => regsvr(*path_kind, *unregister, *wow64, hant),
        Op::EnableProfile { enable, hant: h } => enable_profile(*enable, *h),
        Op::InstallLayoutOrTip { hant: h, uninstall } => install_layout_or_tip(*h, *uninstall),
    }
}

/// 读取 HKCU\Software\Rime\Weasel 的 Hant（对齐 C++ uninstall 判断 PSZTITLE）。
pub fn read_hant() -> bool {
    let key = match open_or_create(Root::Hkcu, crate::plan::WEASEL_REG_KEY, false, false) {
        Ok(k) => k,
        Err(_) => return false,
    };
    let name = wide("Hant");
    let mut data = [0u8; 4];
    let mut len = 4u32;
    let mut ty = REG_DWORD;
    let rc = unsafe {
        RegQueryValueExW(key, name.as_ptr(), std::ptr::null_mut(), &mut ty, data.as_mut_ptr(), &mut len)
    };
    unsafe { RegCloseKey(key); }
    rc == ERROR_SUCCESS && u32::from_le_bytes(data) != 0
}

/// 派生路径：安装目录 / 日志目录 / 用户目录（对齐 C++ 的 derive）。
pub fn derived_paths() -> (String, String, String) {
    let dir = exe_dir();
    let inst = dir.to_string_lossy().trim_end_matches('\\').to_string();
    let log = dir.join("log").to_string_lossy().to_string();
    let appdata = env_var("APPDATA");
    let user = if appdata.is_empty() {
        expand_env("%APPDATA%\\Rime")
    } else {
        format!("{appdata}\\Rime")
    };
    (inst, log, user)
}

/// 对齐 C++ RestartAsAdmin：ShellExecuteEx("runas") 并等子进程退出，返回其退出码。
pub fn restart_as_admin(arg: &str) -> i32 {
    let mut buf = vec![0u16; 260];
    let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) };
    let exe = String::from_utf16_lossy(&buf[..n as usize]);
    let exe_w = wide(&exe);
    let arg_w = wide(arg);
    let verb = wide("runas");
    let mut sei: ShellExecuteInfoW = unsafe { std::mem::zeroed() };
    sei.cb_size = std::mem::size_of::<ShellExecuteInfoW>() as u32;
    sei.f_mask = SEE_MASK_NOCLOSEPROCESS;
    sei.lp_verb = verb.as_ptr();
    sei.lp_file = exe_w.as_ptr();
    sei.lp_parameters = arg_w.as_ptr();
    sei.n_show = SW_SHOW;
    unsafe {
        if ShellExecuteExW(&mut sei) != 0 && !sei.h_process.is_null() {
            WaitForSingleObject(sei.h_process, INFINITE);
            let mut code = 0u32;
            GetExitCodeProcess(sei.h_process, &mut code);
            CloseHandle(sei.h_process);
            return code as i32;
        }
    }
    -1
}

// 保留给未来扩展：删除测试 CLSID 的 GUID（NSIS 亦删，双保险）。
#[allow(dead_code)]
const _CLSID_TEST: GUID = GUID::from_u128(0x7c3d9e5a_4b21_4f8c_a6d0_1e2b3c4d5e6f);
