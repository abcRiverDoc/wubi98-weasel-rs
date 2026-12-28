//! 托盘右键「输入法设定」窗口（纯 Win32，零额外依赖）。
//!
//! 2026-12-19 用户反馈「右键输入设定打不开」：旧版 `WeaselDeployer.exe` 是
//! damao-deploy 的纯 CLI（无参数只打印用法并 exit 2，GUI 子系统下什么都看不见）。
//! 这里补一个最小可用设置窗：
//! * 勾选要启用的输入方案（决定 Ctrl+Shift+M 的循环顺序：五笔98 / 五笔98整句 / 拼音 / 英文）；
//! * 单选新建会话的默认方案（写 `%APPDATA%\Rime\schema\schema.yaml` 的 `active:`）；
//! * 「保存」写 `%APPDATA%\Rime\default.custom.yaml` 的 `schema_list` 补丁；
//! * 「保存并重新部署」保存后启动 `WeaselDeployer.exe /deploy`。
//!
//! 另含 `ensure_builtin_schemas()`：老用户 `default.custom.yaml` 的
//! `schema_list` 补丁是「整表覆盖」，升级后不会自动出现新的 `wubi98s`，
//! 部署/安装时补一行 `- {schema: wubi98s}`（幂等，保留原有注释与换行）。

use std::os::raw::c_void;
use std::sync::Mutex;

const SCHEMES: [(&str, &str); 4] = [
    ("wubi98_ci", "五笔98（标准98五笔）"),
    ("wubi98s", "五笔98整句"),
    ("luna_pinyin", "拼音"),
    ("easy_en", "英文输入法"),
];

const SCHEME_COMMENT: [&str; 4] = ["标准98五笔", "五笔98整句", "拼音", "英文输入法"];

const ID_CHK_BASE: usize = 1001;
const ID_RADIO_BASE: usize = 1101;
const ID_SAVE_DEPLOY: usize = 1202;
const ID_OPEN_USER: usize = 1203;

static USER_DIR: Mutex<String> = Mutex::new(String::new());

fn user_dir() -> std::path::PathBuf {
    let g = USER_DIR.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_empty() {
        crate::default_user()
    } else {
        std::path::PathBuf::from(g.clone())
    }
}

// ───────────────────────────── 配置文件读写（纯文本，保留注释/换行） ─────────────────────────────

fn parse_schema_ids_in_list_block(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut base_indent: Option<usize> = None;
    for line in text.lines() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if base_indent.is_none() {
            if trimmed.starts_with("schema_list:") {
                base_indent = Some(indent);
            }
            continue;
        }
        let b = base_indent.unwrap();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if indent <= b && !trimmed.starts_with('-') {
            break;
        }
        if !trimmed.starts_with('-') {
            continue;
        }
        // 支持 `- {schema: id}` / `- schema: id`
        if let Some(pos) = trimmed.find("schema:") {
            let rest = trimmed[pos + "schema:".len()..].trim_start();
            let id: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '.' || *c == '-')
                .collect();
            if !id.is_empty() && !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out
}

fn read_schema_list(user: &std::path::Path) -> Vec<String> {
    let custom = user.join("default.custom.yaml");
    if let Ok(s) = std::fs::read_to_string(&custom) {
        let ids = parse_schema_ids_in_list_block(&s);
        if !ids.is_empty() {
            return ids;
        }
    }
    SCHEMES.iter().map(|(id, _)| id.to_string()).collect()
}

fn read_active(user: &std::path::Path) -> String {
    let p = user.join("schema").join("schema.yaml");
    if let Ok(s) = std::fs::read_to_string(&p) {
        for line in s.lines() {
            let t = line.trim();
            if let Some(rest) = t.strip_prefix("active:") {
                let v = rest.trim();
                if !v.is_empty() && !v.starts_with('#') {
                    return v.to_string();
                }
            }
        }
    }
    "wubi98_ci".to_string()
}

/// 重写 default.custom.yaml 里的 `schema_list:` 块；没有就补到 `patch:` 下。
fn write_schema_list(user: &std::path::Path, ids: &[String]) -> std::io::Result<()> {
    std::fs::create_dir_all(user)?;
    let path = user.join("default.custom.yaml");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|_| "patch:\n".to_string());
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let lines: Vec<String> = text.split('\n').map(|l| l.trim_end_matches('\r').to_string()).collect();

    // 找 schema_list 块范围
    let mut start: Option<usize> = None;
    let mut base = 2usize;
    for (i, l) in lines.iter().enumerate() {
        let t = l.trim_start();
        if t.starts_with("schema_list:") {
            start = Some(i);
            base = l.len() - t.len();
            break;
        }
    }
    let entries: Vec<String> = ids
        .iter()
        .map(|id| {
            let comment = SCHEMES
                .iter()
                .position(|(sid, _)| sid == id)
                .map(|idx| format!("    # {}", SCHEME_COMMENT[idx]))
                .unwrap_or_default();
            format!("{}- {{schema: {}}}{}", " ".repeat(base + 2), id, comment)
        })
        .collect();

    let new_lines: Vec<String> = if let Some(s) = start {
        let mut end = s + 1;
        while end < lines.len() {
            let t = lines[end].trim_start();
            let indent = lines[end].len() - t.len();
            if t.trim().is_empty() || t.starts_with('#') {
                end += 1;
                continue;
            }
            if indent > base {
                end += 1;
                continue;
            }
            break;
        }
        let mut v = Vec::new();
        v.extend_from_slice(&lines[..s + 1]);
        v.extend(entries);
        v.extend_from_slice(&lines[end..]);
        v
    } else {
        let mut v = lines.clone();
        // 找 patch: 行
        let patch_idx = v.iter().position(|l| l.trim() == "patch:");
        let block: Vec<String> = std::iter::once("  schema_list:".to_string())
            .chain(entries.iter().map(|e| format!("    {}", e.trim_start())))
            .collect();
        if let Some(pi) = patch_idx {
            v.splice(pi + 1..pi + 1, block);
        } else {
            if !v.last().map(|l| l.is_empty()).unwrap_or(true) {
                v.push(String::new());
            }
            v.push("patch:".to_string());
            v.extend(block);
        }
        v
    };
    // 条目用 base+2 缩进，无 schema_list 补块时默认 4 空格
    let body = if start.is_none() {
        let mut s = new_lines.join(nl);
        // 统一把 2+"  - " 的 4 空格条目修好（上面 block 里是 2 + 2 = 4）
        if !s.ends_with(nl) {
            s.push_str(nl);
        }
        s
    } else {
        let mut s = new_lines.join(nl);
        if !s.ends_with(nl) {
            s.push_str(nl);
        }
        s
    };
    std::fs::write(&path, body)
}

/// 写 `schema/schema.yaml` 的 active（保留其余内容）。
fn write_active(user: &std::path::Path, id: &str) -> std::io::Result<()> {
    let dir = user.join("schema");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("schema.yaml");
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    if text.is_empty() {
        let mut s = format!("active: {id}\nschemas:\n");
        for (sid, _) in SCHEMES.iter() {
            s.push_str(&format!("  - {sid}\n"));
        }
        return std::fs::write(&path, s);
    }
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.split('\n').map(|l| l.trim_end_matches('\r').to_string()).collect();
    let mut done = false;
    for l in lines.iter_mut() {
        if l.starts_with("active:") {
            *l = format!("active: {id}");
            done = true;
            break;
        }
    }
    if !done {
        let mut s = format!("active: {id}{nl}{}", text);
        return std::fs::write(&path, s);
    }
    let mut s = lines.join(nl);
    if !s.ends_with(nl) {
        s.push_str(nl);
    }
    std::fs::write(&path, s)
}

/// 升级迁移：老用户的 `default.custom.yaml` 有 schema_list 整表覆盖时，
/// 自动补上新的内置方案 `wubi98s`（没有就加，有就不动）。
pub fn ensure_builtin_schemas(user: &std::path::Path) {
    let custom = user.join("default.custom.yaml");
    let Ok(s) = std::fs::read_to_string(&custom) else {
        return;
    };
    let ids = parse_schema_ids_in_list_block(&s);
    if ids.is_empty() || ids.iter().any(|x| x == "wubi98s") {
        return;
    }
    let nl = if s.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = s.split('\n').map(|l| l.trim_end_matches('\r').to_string()).collect();
    let mut base = 2usize;
    let mut insert_at: Option<usize> = None;
    let mut after_ci: Option<usize> = None;
    for i in 0..lines.len() {
        let t = lines[i].trim_start();
        if t.starts_with("schema_list:") {
            base = lines[i].len() - t.len();
            // 找块尾最后一个条目
            let mut j = i + 1;
            let mut last_entry: Option<usize> = None;
            while j < lines.len() {
                let tt = lines[j].trim_start();
                let ind = lines[j].len() - tt.len();
                if tt.trim().is_empty() || tt.starts_with('#') {
                    j += 1;
                    continue;
                }
                if ind > base {
                    if tt.starts_with('-') {
                        last_entry = Some(j);
                        if tt.contains("wubi98_ci") {
                            after_ci = Some(j);
                        }
                    }
                    j += 1;
                    continue;
                }
                break;
            }
            insert_at = Some(last_entry.unwrap_or(i));
            break;
        }
    }
    let Some(pos) = insert_at else { return };
    let entry = format!("{}- {{schema: wubi98s}}      # 五笔98整句", " ".repeat(base + 2));
    let at = after_ci.map(|p| p + 1).unwrap_or(pos + 1);
    lines.insert(at, entry);
    let mut out = lines.join(nl);
    if !out.ends_with(nl) {
        out.push_str(nl);
    }
    let _ = std::fs::write(&custom, out);
}

// ───────────────────────────── Win32 GUI ─────────────────────────────

#[repr(C)]
struct WndClassExW {
    cb_size: u32,
    style: u32,
    lpfn_wnd_proc: Option<unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize>,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: *mut c_void,
    h_icon: *mut c_void,
    h_cursor: *mut c_void,
    hbr_background: *mut c_void,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
    h_icon_sm: *mut c_void,
}

#[repr(C)]
struct Msg {
    hwnd: *mut c_void,
    message: u32,
    w_param: usize,
    l_param: isize,
    time: u32,
    pt_x: i32,
    pt_y: i32,
}

#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassExW(wc: *const WndClassExW) -> u16;
    fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: *mut c_void,
        menu: *mut c_void,
        instance: *mut c_void,
        param: *mut c_void,
    ) -> *mut c_void;
    fn ShowWindow(hwnd: *mut c_void, cmd: i32) -> i32;
    fn UpdateWindow(hwnd: *mut c_void);
    fn GetMessageW(msg: *mut Msg, hwnd: *mut c_void, min: u32, max: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn DefWindowProcW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn SendMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn PostQuitMessage(code: i32);
    fn MessageBoxW(hwnd: *mut c_void, text: *const u16, caption: *const u16, ty: u32) -> i32;
    fn LoadCursorW(instance: *mut c_void, cursor: *const u16) -> *mut c_void;
    fn GetDlgItem(hwnd: *mut c_void, id: i32) -> *mut c_void;
    fn DestroyWindow(hwnd: *mut c_void) -> i32;
    fn GetClientRect(hwnd: *mut c_void, rc: *mut Rect) -> i32;
    fn MoveWindow(hwnd: *mut c_void, x: i32, y: i32, w: i32, h: i32, repaint: i32) -> i32;
    fn AdjustWindowRect(rc: *mut Rect, style: u32, menu: i32) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn GetStockObject(index: i32) -> *mut c_void;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> *mut c_void;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_COMMAND: u32 = 0x0111;
const WM_SETFONT: u32 = 0x0030;
const BM_GETCHECK: u32 = 0x00F0;
const BM_SETCHECK: u32 = 0x00F1;
const BST_CHECKED: usize = 1;
const IDOK: usize = 1;
const IDCANCEL: usize = 2;
const WS_CHILD: u32 = 0x4000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_OVERLAPPED: u32 = 0x00CF_0000;
const WS_CAPTION: u32 = 0x00C0_0000;
const WS_SYSMENU: u32 = 0x0008_0000;
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BS_AUTORADIOBUTTON: u32 = 0x0009;
const BS_PUSHBUTTON: u32 = 0x0000;
const WS_GROUP: u32 = 0x0002_0000;
const WS_TABSTOP: u32 = 0x0001_0000;

fn control(hwnd: *mut c_void, class: &str, text: &str, style: u32, x: i32, y: i32, w: i32, h: i32, id: usize, font: *mut c_void) -> *mut c_void {
    let cls = wide(class);
    let txt = wide(text);
    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let child = unsafe {
        CreateWindowExW(
            0,
            cls.as_ptr(),
            txt.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            x,
            y,
            w,
            h,
            hwnd,
            id as *mut c_void,
            hinst,
            std::ptr::null_mut(),
        )
    };
    unsafe { SendMessageW(child, WM_SETFONT, font as usize, 1) };
    child
}

fn checked(hwnd: *mut c_void, id: usize) -> bool {
    unsafe { SendMessageW(GetDlgItem(hwnd, id as i32), BM_GETCHECK, 0, 0) == BST_CHECKED as isize }
}

fn set_checked(hwnd: *mut c_void, id: usize, on: bool) {
    unsafe {
        SendMessageW(
            GetDlgItem(hwnd, id as i32),
            BM_SETCHECK,
            if on { BST_CHECKED } else { 0 },
            0,
        );
    }
}

fn do_save(hwnd: *mut c_void) -> bool {
    let user = user_dir();
    let mut ids = Vec::new();
    for (i, (sid, _)) in SCHEMES.iter().enumerate() {
        if checked(hwnd, ID_CHK_BASE + i) {
            ids.push((*sid).to_string());
        }
    }
    if ids.is_empty() {
        let msg = wide("至少勾选一个输入方案。");
        let cap = wide("五笔98 · 输入法设定");
        unsafe { MessageBoxW(hwnd, msg.as_ptr(), cap.as_ptr(), 0x30) };
        return false;
    }
    // 选中的 radio 作为默认方案；若它没被勾选则退到第一个已启用方案
    let mut active = ids[0].clone();
    for (i, (sid, _)) in SCHEMES.iter().enumerate() {
        if checked(hwnd, ID_RADIO_BASE + i) && ids.iter().any(|x| x == sid) {
            active = (*sid).to_string();
            break;
        }
    }
    let r1 = write_schema_list(&user, &ids);
    let r2 = write_active(&user, &active);
    match (r1, r2) {
        (Ok(_), Ok(_)) => {
            unsafe {
                let msg = wide("已保存。\n\n方案循环顺序：按勾选顺序（Ctrl+Shift+M 切换）。\n默认方案：已写入 schema/schema.yaml 的 active。");
                let cap = wide("五笔98 · 输入法设定");
                MessageBoxW(hwnd, msg.as_ptr(), cap.as_ptr(), 0x40);
            }
            true
        }
        (e1, e2) => {
            let err = format!("保存失败：\n{:?}\n{:?}", e1.err(), e2.err());
            let msg = wide(&err);
            let cap = wide("五笔98 · 输入法设定");
            unsafe { MessageBoxW(hwnd, msg.as_ptr(), cap.as_ptr(), 0x10) };
            false
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize {
    match msg {
        WM_COMMAND => {
            let id = wparam & 0xFFFF;
            match id {
                IDOK => {
                    do_save(hwnd);
                    0
                }
                x if x == ID_SAVE_DEPLOY => {
                    if do_save(hwnd) {
                        if let Ok(exe) = std::env::current_exe() {
                            let _ = std::process::Command::new(exe).arg("/deploy").spawn();
                        }
                        DestroyWindow(hwnd);
                    }
                    0
                }
                x if x == ID_OPEN_USER => {
                    let user = user_dir();
                    let _ = std::process::Command::new("explorer.exe").arg(&user).spawn();
                    0
                }
                x if x == IDCANCEL => {
                    DestroyWindow(hwnd);
                    0
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 打开设置窗口（消息循环直到关闭）。托盘右键「输入法设定」走这里。
pub fn run(user: &std::path::Path) -> bool {
    if let Ok(mut g) = USER_DIR.lock() {
        *g = user.to_string_lossy().to_string();
    }
    let class_name = wide("DamaoImeSettingsWnd");
    let title = wide("五笔98 · 输入法设定");
    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let wc = WndClassExW {
        cb_size: std::mem::size_of::<WndClassExW>() as u32,
        style: 0,
        lpfn_wnd_proc: Some(wnd_proc),
        cb_cls_extra: 0,
        cb_wnd_extra: 0,
        h_instance: hinst,
        h_icon: std::ptr::null_mut(),
        h_cursor: unsafe { LoadCursorW(std::ptr::null_mut(), 32512usize as *const u16) },
        hbr_background: 16usize as *mut c_void, // COLOR_BTNFACE + 1
        lpsz_menu_name: std::ptr::null(),
        lpsz_class_name: class_name.as_ptr(),
        h_icon_sm: std::ptr::null_mut(),
    };
    unsafe {
        RegisterClassExW(&wc);
    }
    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
    let mut rc = Rect { left: 0, top: 0, right: 470, bottom: 372 };
    unsafe { AdjustWindowRect(&mut rc, style, 0) };
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            style,
            200,
            160,
            rc.right - rc.left,
            rc.bottom - rc.top,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null_mut(),
        )
    };
    if hwnd.is_null() {
        return false;
    }
    let font = unsafe { GetStockObject(17) }; // DEFAULT_GUI_FONT
    let current_ids = read_schema_list(user);
    let active = read_active(user);

    control(hwnd, "STATIC", "勾选要启用的输入方案（Ctrl+Shift+M 按勾选顺序循环切换）：", 0, 16, 14, 440, 22, 0, font);
    for (i, (sid, name)) in SCHEMES.iter().enumerate() {
        let label = format!("{}  [{}]", name, sid);
        control(hwnd, "BUTTON", &label, BS_AUTOCHECKBOX | WS_TABSTOP, 24, 42 + i as i32 * 28, 400, 24, ID_CHK_BASE + i, font);
        set_checked(hwnd, ID_CHK_BASE + i, current_ids.iter().any(|x| x == sid));
    }
    control(hwnd, "STATIC", "新建会话的默认方案（单选）：", 0, 16, 168, 440, 22, 0, font);
    let mut active_idx = SCHEMES.iter().position(|(sid, _)| *sid == active).unwrap_or(0);
    if !current_ids.contains(&SCHEMES[active_idx].0.to_string()) {
        active_idx = 0;
    }
    for (i, (sid, name)) in SCHEMES.iter().enumerate() {
        let label = format!("{}  [{}]", name, sid);
        let extra = if i == 0 { WS_GROUP | WS_TABSTOP } else { WS_TABSTOP };
        control(hwnd, "BUTTON", &label, BS_AUTORADIOBUTTON | extra, 24, 196 + i as i32 * 28, 400, 24, ID_RADIO_BASE + i, font);
        set_checked(hwnd, ID_RADIO_BASE + i, i == active_idx);
    }
    control(hwnd, "BUTTON", "保存", BS_PUSHBUTTON | WS_TABSTOP, 16, 326, 96, 30, IDOK, font);
    control(hwnd, "BUTTON", "保存并重新部署", BS_PUSHBUTTON | WS_TABSTOP, 118, 326, 116, 30, ID_SAVE_DEPLOY, font);
    control(hwnd, "BUTTON", "打开用户文件夹", BS_PUSHBUTTON | WS_TABSTOP, 240, 326, 116, 30, ID_OPEN_USER, font);
    control(hwnd, "BUTTON", "关闭", BS_PUSHBUTTON | WS_TABSTOP, 362, 326, 92, 30, IDCANCEL, font);

    unsafe {
        ShowWindow(hwnd, 5);
        UpdateWindow(hwnd);
        let mut msg = Msg { hwnd: std::ptr::null_mut(), message: 0, w_param: 0, l_param: 0, time: 0, pt_x: 0, pt_y: 0 };
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let _ = GetClientRect;
    let _ = MoveWindow;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_list_from_custom() {
        let s = "patch:\n  schema_list:\n    - {schema: wubi98_ci}    # x\n    - {schema: luna_pinyin}\n  switcher:\n    hotkeys:\n      - Control+Shift+m\n";
        assert_eq!(parse_schema_ids_in_list_block(s), vec!["wubi98_ci", "luna_pinyin"]);
    }

    #[test]
    fn migration_inserts_wubi98s_once() {
        let dir = std::env::temp_dir().join(format!("damao_ui_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("default.custom.yaml");
        let src = "patch:\n  schema_list:\n    - {schema: wubi98_ci}    # a\n    - {schema: luna_pinyin}  # b\n  switcher:\n    hotkeys:\n      - Control+Shift+m\n";
        std::fs::write(&p, src).unwrap();
        ensure_builtin_schemas(&dir);
        let s = std::fs::read_to_string(&p).unwrap();
        assert_eq!(parse_schema_ids_in_list_block(&s), vec!["wubi98_ci", "wubi98s", "luna_pinyin"]);
        ensure_builtin_schemas(&dir);
        let s2 = std::fs::read_to_string(&p).unwrap();
        assert_eq!(s2.matches("schema: wubi98s").count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
