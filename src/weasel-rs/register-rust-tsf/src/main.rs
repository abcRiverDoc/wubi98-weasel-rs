//! 五笔98纯 Rust TSF 注册器（fix77）。
//!
//! 替代 C++ `WeaselSetup.exe`：安装目录不再需要 `weaselx64.dll` / `weasel.dll`
//! 这两个 C++ 注册载体，也不再调用 `regsvr32` 注册 C++ 前端。
//!
//! 职责：
//! 1. 若系统尚未注册本 TSF（首次安装），用 `ITfInputProcessorProfileMgr::RegisterProfile`
//!    + `ITfCategoryMgr::RegisterCategory` 注册生产 CLSID / profile / 分类；
//! 2. 强制把 HKLM/HKCU × 64/32 视图的 `InprocServer32` 指向 Rust 前端；
//! 3. 清理 System32 中遗留的 C++ 注册载体（`weasel.dll` / `weaselx64.dll` / `weasel.ime`）。
//!
//! 全程只依赖 Rust + Windows COM/Registry API，不加载任何 C++ 输入法 DLL。

#![allow(non_snake_case)]

use windows::core::{GUID, PCWSTR};
use windows::Win32::UI::Input::KeyboardAndMouse::HKL;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Registry::{
    RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY, KEY_WRITE, REG_SAM_FLAGS,
    REG_OPEN_CREATE_OPTIONS, REG_SZ,
};
use windows::Win32::UI::TextServices::{
    ITfCategoryMgr, ITfInputProcessorProfileMgr, CLSID_TF_CategoryMgr,
    CLSID_TF_InputProcessorProfiles, GUID_TFCAT_CATEGORY_OF_TIP, GUID_TFCAT_TIP_KEYBOARD,
    GUID_TFCAT_TIPCAP_COMLESS, GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT,
    GUID_TFCAT_TIPCAP_INPUTMODECOMPARTMENT, GUID_TFCAT_TIPCAP_SECUREMODE,
    GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT, GUID_TFCAT_TIPCAP_UIELEMENTENABLED,
    GUID_TFCAT_TIPCAP_WOW16,
};

/// 生产 TSF CLSID（与 Rust 前端 `com/mod.rs::CLSID_WEASEL_RS` 一致）。
const CLSID_WEASEL: GUID = GUID::from_u128(0xA3F4CDED_B1E9_41EE_9CA6_7B4D0DE6CB0A);
const PROFILE_GUID: GUID = GUID::from_u128(0x3D02CAB6_2B8E_4781_BA20_1C9267529467);

const SUPPORT_CATEGORIES: &[GUID] = &[
    GUID_TFCAT_CATEGORY_OF_TIP,
    GUID_TFCAT_TIP_KEYBOARD,
    GUID_TFCAT_TIPCAP_SECUREMODE,
    GUID_TFCAT_TIPCAP_UIELEMENTENABLED,
    GUID_TFCAT_TIPCAP_INPUTMODECOMPARTMENT,
    GUID_TFCAT_TIPCAP_COMLESS,
    GUID_TFCAT_TIPCAP_WOW16,
    GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT,
    GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT,
];

// fix92：这两个小工具只用到 wide() 一个帮手；为此依赖整个 weasel_core 会把
// rusqlite/SQLite 等一并拖进产物（曾达 1.8MB）。改为本地内联，等价 weasel_core::util::wide。
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn log(msg: &str) {
    println!("register_rust_tsf: {msg}");
}

fn reg_open(root: HKEY, path: &str, wow64: REG_SAM_FLAGS) -> Option<HKEY> {
    let p = wide(path);
    let mut h = HKEY::default();
    unsafe {
        RegOpenKeyExW(root, PCWSTR(p.as_ptr()), Some(0), KEY_READ | wow64, &mut h).ok()
    }
    .ok()
    .map(|_| h)
}

fn reg_set(root: HKEY, path: &str, name: &str, value: &str, wow64: REG_SAM_FLAGS) -> bool {
    let p = wide(path);
    let n = wide(name);
    let v = wide(value);
    let bytes = unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2) };
    unsafe {
        let mut h = HKEY::default();
        if RegCreateKeyExW(root, PCWSTR(p.as_ptr()), Some(0), None, REG_OPEN_CREATE_OPTIONS(0), KEY_WRITE | wow64, None, &mut h, None)
            .is_err()
        {
            return false;
        }
        let ok = RegSetValueExW(h, PCWSTR(n.as_ptr()), Some(0), REG_SZ, Some(bytes)).is_ok();
        windows::Win32::System::Registry::RegCloseKey(h);
        ok
    }
}

fn reg_delete_value(root: HKEY, path: &str, name: &str, wow64: REG_SAM_FLAGS) {
    if let Some(h) = reg_open(root, path, wow64) {
        let n = wide(name);
        unsafe {
            let _ = RegDeleteValueW(h, PCWSTR(n.as_ptr()));
            windows::Win32::System::Registry::RegCloseKey(h);
        }
    }
}

/// 若 CTF TIP 尚未注册则完整注册（首次安装）；已注册则跳过，避免重复写系统分类树。
fn ensure_profile(inst_dir: &str) {
    let profile_key = format!(
        "SOFTWARE\\Microsoft\\CTF\\TIP\\{{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}}\\LanguageProfile\\0x00000804\\{{3D02CAB6-2B8E-4781-BA20-1C9267529467}}"
    );
    if reg_open(HKEY_LOCAL_MACHINE, &profile_key, KEY_WOW64_64KEY).is_some() {
        log("CTF TIP 已注册，跳过 profile 注册");
        return;
    }
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let Ok(mgr): Result<ITfInputProcessorProfileMgr, _> =
            CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)
        else {
            log("警告：拿不到 ITfInputProcessorProfileMgr，profile 未注册");
            return;
        };
        let desc = wide("五笔98");
        let icon = wide(&format!("{inst_dir}\\weaselx64_rs.dll"));
        let r = mgr.RegisterProfile(
            &CLSID_WEASEL,
            0x0804,
            &PROFILE_GUID,
            &desc[..desc.len() - 1],
            &icon[..icon.len() - 1],
            0,
            HKL::default(),
            0,
            true,
            0,
        );
        log(&format!("RegisterProfile -> {r:?}"));
        let Ok(cat): Result<ITfCategoryMgr, _> =
            CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)
        else {
            log("警告：拿不到 ITfCategoryMgr");
            return;
        };
        let mut failed = 0;
        for g in SUPPORT_CATEGORIES {
            if cat.RegisterCategory(&CLSID_WEASEL, g, &CLSID_WEASEL).is_err() {
                failed += 1;
            }
        }
        log(&format!("RegisterCategory: {} 个，失败 {failed}", SUPPORT_CATEGORIES.len()));
    }
}

fn clean_cpp_files() {
    let Ok(sys) = std::env::var("WINDIR") else { return };
    for name in ["weasel.dll", "weaselx64.dll", "weasel.ime"] {
        let p = std::path::Path::new(&sys).join("System32").join(name);
        if p.exists() {
            match std::fs::remove_file(&p) {
                Ok(()) => log(&format!("已清理 C++ 注册载体 {}", p.display())),
                Err(e) => log(&format!("清理 {} 失败（可能被占用）: {e}", p.display())),
            }
        }
    }
}

fn main() {
    let exe = std::env::current_exe().unwrap_or_default();
    let inst_dir = exe
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    if inst_dir.is_empty() {
        log("错误：取不到安装目录");
        return;
    }
    let dll64 = format!("{inst_dir}\\weaselx64_rs.dll");
    let dll32 = format!("{inst_dir}\\weasel_rs32.dll");

    // 1) 清掉 HKCU 覆盖（COM 解析 HKCU 优先于 HKLM）
    for (root, path, wow64) in [
        (HKEY_CURRENT_USER, "Software\\Classes\\CLSID\\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\\InprocServer32", KEY_WOW64_64KEY),
        (HKEY_CURRENT_USER, "Software\\Classes\\WOW6432Node\\CLSID\\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}\\InprocServer32", KEY_WOW64_32KEY),
    ] {
        reg_delete_value(root, path, "", wow64);
    }

    // 2) 写全 HKLM × 64/32 视图的 InprocServer32 -> Rust DLL
    let clsid = "SOFTWARE\\Classes\\CLSID\\{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}";
    let ok64 = reg_set(HKEY_LOCAL_MACHINE, &format!("{clsid}\\InprocServer32"), "", &dll64, KEY_WOW64_64KEY)
        && reg_set(HKEY_LOCAL_MACHINE, &format!("{clsid}\\InprocServer32"), "ThreadingModel", "Apartment", KEY_WOW64_64KEY);
    let ok32 = reg_set(HKEY_LOCAL_MACHINE, &format!("{clsid}\\InprocServer32"), "", &dll32, KEY_WOW64_32KEY)
        && reg_set(HKEY_LOCAL_MACHINE, &format!("{clsid}\\InprocServer32"), "ThreadingModel", "Apartment", KEY_WOW64_32KEY);
    log(&format!("InprocServer32 64={ok64} 32={ok32}"));
    if !ok64 || !ok32 {
        return;
    }

    // 3) 仅首次安装时注册 TSF profile 与分类
    ensure_profile(&inst_dir);
    // 4) 清理 System32 遗留的 C++ 前端文件
    clean_cpp_files();
    log("完成（纯 Rust 前端）");
}
