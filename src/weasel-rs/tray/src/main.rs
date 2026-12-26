//! 五笔98 · 纯 Rust 独立系统托盘（补位 C++ WeaselServer 托盘的 7 项词典工具菜单）。
//!
//! 来源：把 E:\bf 参考项目 WeaselServer.rc / WeaselServerApp.cpp 里的 7 项词典工具菜单
//! 用 Rust 自主实现（只学功能、不照搬 C++ 代码）。零第三方依赖，只用 Win32 FFI。
//!
//! 菜单项（ID 与参考项目一致，便于对照）：
//!   40018 码表处理工具 → WeaselMakeDict.exe
//!   40019 新增字词到码表 → WeaselDictManager.exe --action add
//!   40020 从码表删除字词 → --action delete
//!   40021 批量无码加词 → --action batch
//!   40022 导入 YAML 词库 → --action import
//!   40023 导出全部词组 → --action export
//!   40024 同步码表并重新部署 → --action deploy
//!
//! exe 从本程序所在目录（安装目录）找，与 C++ install_dir() 语义一致。
//! 退出：右键菜单末尾「退出托盘」(0xE000) 或 WM_CLOSE。

#![cfg(windows)]

use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::ptr;

// ---- Win32 常量 ----
const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_COMMAND: u32 = 0x0111;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_LBUTTONDBLCLK: u32 = 0x0203;
const WM_USER: u32 = 0x0400;
const WM_TRAYICON: u32 = WM_USER + 1;

const NIF_MESSAGE: u32 = 0x0001;
const NIF_ICON: u32 = 0x0002;
const NIF_TIP: u32 = 0x0004;
const NIM_ADD: u32 = 0x0000;
const NIM_DELETE: u32 = 0x0002;

const MF_STRING: u32 = 0x0000;
const MF_SEPARATOR: u32 = 0x0800;
const TPM_RIGHTBUTTON: u32 = 0x0002;

const IDI_APPLICATION: u32 = 32512;
const SW_SHOWNORMAL: i32 = 1;

// 菜单命令 ID（与参考项目 40018-40024 对齐）
const ID_DICT_TOOL: usize = 40018;
const ID_DM_ADD: usize = 40019;
const ID_DM_DELETE: usize = 40020;
const ID_DM_BATCH: usize = 40021;
const ID_DM_IMPORT: usize = 40022;
const ID_DM_EXPORT: usize = 40023;
const ID_DM_DEPLOY: usize = 40024;
const ID_EXIT: usize = 0xE000;

// ---- Win32 类型 ----
type HINSTANCE = *mut c_void;
type HWND = *mut c_void;
type HMENU = *mut c_void;
type HICON = *mut c_void;
type WPARAM = usize;
type LPARAM = isize;
type LRESULT = isize;

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct NotifyIconDataW {
    cb_size: u32,
    hwnd: HWND,
    u_id: u32,
    u_flags: u32,
    u_callback_message: u32,
    h_icon: HICON,
    sz_tip: [u16; 128],
}

// ---- Win32 FFI（纯声明，零依赖）----
#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(lp_module_name: *const u16) -> HINSTANCE;
    fn GetModuleFileNameW(h_module: HINSTANCE, lp_filename: *mut u16, n_size: u32) -> u32;
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassW(lp_wnd_class: *const WndClassW) -> u16;
    fn CreateWindowExW(
        dw_ex_style: u32,
        lp_class_name: *const u16,
        lp_window_name: *const u16,
        dw_style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        hwnd_parent: HWND,
        h_menu: HMENU,
        h_instance: HINSTANCE,
        lp_param: *mut c_void,
    ) -> HWND;
    fn DefWindowProcW(hwnd: HWND, msg: u32, w_param: WPARAM, l_param: LPARAM) -> LRESULT;
    fn GetMessageW(lp_msg: *mut Msg, hwnd: HWND, msg_filter_min: u32, msg_filter_max: u32) -> i32;
    fn TranslateMessage(lp_msg: *const Msg) -> i32;
    fn DispatchMessageW(lp_msg: *const Msg) -> LRESULT;
    fn PostQuitMessage(n_exit_code: i32);
    fn LoadIconW(h_instance: HINSTANCE, lp_icon_name: *const u16) -> HICON;
    fn CreatePopupMenu() -> HMENU;
    fn AppendMenuW(h_menu: HMENU, u_flags: u32, u_id_new_item: usize, lp_new_item: *const u16) -> i32;
    fn TrackPopupMenu(
        h_menu: HMENU,
        u_flags: u32,
        x: i32,
        y: i32,
        n_reserved: i32,
        hwnd: HWND,
        lp_rect: *const c_void,
    ) -> i32;
    fn DestroyMenu(h_menu: HMENU) -> i32;
    fn GetCursorPos(lp_point: *mut Point) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(dw_message: u32, lp_data: *mut NotifyIconDataW) -> i32;
    fn ShellExecuteW(
        hwnd: HWND,
        lp_operation: *const u16,
        lp_file: *const u16,
        lp_parameters: *const u16,
        lp_directory: *const u16,
        n_show_cmd: i32,
    ) -> *mut c_void;
}

#[repr(C)]
struct WndClassW {
    style: u32,
    lpfn_wnd_proc: Option<unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT>,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: HINSTANCE,
    h_icon: HICON,
    h_cursor: *mut c_void,
    hbr_background: *mut c_void,
    lpsz_class_name: *const u16,
    lpsz_menu_name: *const u16,
}

#[repr(C)]
struct Msg {
    hwnd: HWND,
    message: u32,
    w_param: WPARAM,
    l_param: LPARAM,
    time: u32,
    pt: Point,
}

// ---- 工具函数 ----
fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

/// 取本程序所在目录（= 安装目录），与 C++ install_dir() 语义一致。
fn install_dir() -> std::path::PathBuf {
    let mut buf = vec![0u16; 4096];
    unsafe {
        let n = GetModuleFileNameW(ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) as usize;
        let path = std::ffi::OsString::from_wide(&buf[..n]);
        std::path::PathBuf::from(path)
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_default()
    }
}

/// ShellExecuteW 启动 exe（立即返回，不阻塞消息循环）。
fn launch(dir: &std::path::Path, exe: &str, args: &str) {
    let op = wide("open");
    let file = wide(&dir.join(exe).to_string_lossy());
    let params = wide(args);
    let dir_w = wide(&dir.to_string_lossy());
    let r = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            op.as_ptr(),
            file.as_ptr(),
            params.as_ptr(),
            dir_w.as_ptr(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW 返回值 >32 表示成功；<=32 是错误码。
    if (r as usize) <= 32 {
        eprintln!("[weasel_tray_rs] ShellExecute failed: {exe} {args} (rc={:?})", r as usize);
    }
}

/// 建 7 项词典工具 + 分隔 + 退出的弹出菜单。
fn build_menu() -> HMENU {
    unsafe {
        let menu = CreatePopupMenu();
        let items: [(usize, &str); 8] = [
            (ID_DICT_TOOL, "码表处理工具 (&M)"),
            (ID_DM_ADD, "新增字词到码表 (&A)"),
            (ID_DM_DELETE, "从码表删除字词 (&X)"),
            (ID_DM_BATCH, "批量无码加词 (&B)"),
            (ID_DM_IMPORT, "导入 YAML 词库 (&I)"),
            (ID_DM_EXPORT, "导出全部词组 (&O)"),
            (ID_DM_DEPLOY, "同步码表并重新部署 (&Y)"),
            (ID_EXIT, "退出托盘 (&Q)"),
        ];
        for (i, (id, label)) in items.iter().enumerate() {
            if i == 7 {
                AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
            }
            let text = wide(label);
            AppendMenuW(menu, MF_STRING, *id, text.as_ptr());
        }
        menu
    }
}

/// 菜单 ID → (exe 文件名, 参数)。抽成纯函数便于单测验证 7 项映射不写错。
fn command_for(id: usize) -> Option<(&'static str, &'static str)> {
    match id {
        ID_DICT_TOOL => Some(("WeaselMakeDict.exe", "")),
        ID_DM_ADD => Some(("WeaselDictManager.exe", "--action add")),
        ID_DM_DELETE => Some(("WeaselDictManager.exe", "--action delete")),
        ID_DM_BATCH => Some(("WeaselDictManager.exe", "--action batch")),
        ID_DM_IMPORT => Some(("WeaselDictManager.exe", "--action import")),
        ID_DM_EXPORT => Some(("WeaselDictManager.exe", "--action export")),
        ID_DM_DEPLOY => Some(("WeaselDictManager.exe", "--action deploy")),
        _ => None,
    }
}

/// 处理菜单命令。
fn on_command(id: usize) {
    if id == ID_EXIT {
        unsafe { PostQuitMessage(0) };
        return;
    }
    if let Some((exe, args)) = command_for(id) {
        launch(&install_dir(), exe, args);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seven_menu_commands_map_to_correct_exe_and_action() {
        let expected = [
            (ID_DICT_TOOL, "WeaselMakeDict.exe", ""),
            (ID_DM_ADD, "WeaselDictManager.exe", "--action add"),
            (ID_DM_DELETE, "WeaselDictManager.exe", "--action delete"),
            (ID_DM_BATCH, "WeaselDictManager.exe", "--action batch"),
            (ID_DM_IMPORT, "WeaselDictManager.exe", "--action import"),
            (ID_DM_EXPORT, "WeaselDictManager.exe", "--action export"),
            (ID_DM_DEPLOY, "WeaselDictManager.exe", "--action deploy"),
        ];
        for (id, exe, args) in expected {
            assert_eq!(command_for(id), Some((exe, args)), "ID {id} 映射错误");
        }
        assert_eq!(command_for(ID_EXIT), None, "退出不是词典命令");
        assert_eq!(command_for(0), None, "未知 ID 应无命令");
    }

    #[test]
    fn menu_ids_match_reference_project() {
        // 与 E:\bf 参考项目 resource.h 的 40018-40024 对齐
        assert_eq!((ID_DICT_TOOL, ID_DM_DEPLOY), (40018, 40024));
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAYICON => {
            let ev = (l_param & 0xFFFF) as u32;
            if ev == WM_RBUTTONUP || ev == WM_LBUTTONDBLCLK {
                let mut pt = Point { x: 0, y: 0 };
                GetCursorPos(&mut pt);
                let menu = build_menu();
                TrackPopupMenu(menu, TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, ptr::null());
                DestroyMenu(menu);
            }
            0
        }
        WM_COMMAND => {
            on_command((w_param & 0xFFFF) as usize);
            0
        }
        WM_DESTROY | WM_CLOSE => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, w_param, l_param),
    }
}

fn main() {
    unsafe {
        let h_instance = GetModuleHandleW(ptr::null());
        let class_name = wide("WeaselTrayRsClass");
        let wc = WndClassW {
            style: 0,
            lpfn_wnd_proc: Some(wnd_proc),
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance,
            h_icon: ptr::null_mut(),
            h_cursor: ptr::null_mut(),
            hbr_background: ptr::null_mut(),
            lpsz_class_name: class_name.as_ptr(),
            lpsz_menu_name: ptr::null(),
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            wide("WeaselTrayRs").as_ptr(),
            0,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            h_instance,
            ptr::null_mut(),
        );
        if hwnd.is_null() {
            eprintln!("[weasel_tray_rs] CreateWindowExW failed");
            std::process::exit(1);
        }

        let icon = LoadIconW(ptr::null_mut(), IDI_APPLICATION as *const u16);
        let mut tip = [0u16; 128];
        for (i, c) in wide("五笔98 · 词典工具").iter().take(127).enumerate() {
            tip[i] = *c;
        }
        let mut nid = NotifyIconDataW {
            cb_size: std::mem::size_of::<NotifyIconDataW>() as u32,
            hwnd,
            u_id: 1,
            u_flags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            u_callback_message: WM_TRAYICON,
            h_icon: icon,
            sz_tip: tip,
        };
        if Shell_NotifyIconW(NIM_ADD, &mut nid) == 0 {
            eprintln!("[weasel_tray_rs] Shell_NotifyIconW(NIM_ADD) failed");
            std::process::exit(2);
        }

        eprintln!("[weasel_tray_rs] tray ready, install_dir={:?}", install_dir());

        let mut msg = Msg {
            hwnd: ptr::null_mut(),
            message: 0,
            w_param: 0,
            l_param: 0,
            time: 0,
            pt: Point { x: 0, y: 0 },
        };
        loop {
            let r = GetMessageW(&mut msg, ptr::null_mut(), 0, 0);
            if r <= 0 {
                break;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        Shell_NotifyIconW(NIM_DELETE, &mut nid);
    }
}
