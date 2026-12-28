//! Rust 托盘 / 菜单 / UI 状态机（完整替换 C++ WeaselTrayIcon + WeaselServerApp 菜单）。
//!
//! 参考：
//! - `WeaselServer/WeaselTrayIcon.cpp`：英 / 拼 / 猫 字形、tooltip、维护气球、刷新去重。
//! - `WeaselServer/WeaselServer.rc`（IDR_MENU_POPUP）：13 项右键菜单与 ID。
//! - `WeaselServerApp.cpp::SetupMenuHandlers()`：菜单动作。
//! - tao `system_tray.rs` / window-switcher `trayicon.rs`：隐藏窗 + Shell_NotifyIconW +
//!   TrackPopupMenu + TaskbarCreated 重注册（只学机制，不抄代码）。
//!
//! 与 C++ 一样，`Shell_NotifyIconW` 只在服务端消息线程调用，管道工作线程通过
//! `TrayHandle::request_refresh()` PostMessage(WM_WEASEL_SERVICE_NOTIFY) 触发刷新，
//! 避免与任务栏 UI 线程互锁。

use crate::session::ServerState;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

// ---- 与 C++ resource.h 逐项对齐 ----
pub const ID_QUIT: u32 = 40001;
pub const ID_DEPLOY: u32 = 40002;
pub const ID_CHECKUPDATE: u32 = 40003;
pub const ID_FORUM: u32 = 40004;
pub const ID_HOMEPAGE: u32 = 40005;
pub const ID_INSTALLDIR: u32 = 40006;
pub const ID_USERCONFIG: u32 = 40007;
pub const ID_SETTINGS: u32 = 40008;
pub const ID_WIKI: u32 = 40009;
pub const ID_DICT_MANAGEMENT: u32 = 40010;
pub const ID_SYNC: u32 = 40012;
pub const ID_ENABLE_ASCII: u32 = 40013;
pub const ID_DISABLE_ASCII: u32 = 40014;
#[allow(dead_code)]
pub const ID_RERUN_SERVICE: u32 = 40015;
pub const ID_LOGDIR: u32 = 40016;
pub const ID_DICT_EXPORT: u32 = 40017;

/// 托盘右键菜单（WeaselServer.rc `IDR_MENU_POPUP` 简体段，含分隔条位置）。
pub const MENU_ITEMS: &[(u32, &str)] = &[
    (ID_SETTINGS, "输入法设定 (&S)"),
    (ID_DICT_MANAGEMENT, "用户词典管理 (&D)"),
    (ID_DICT_EXPORT, "导出词库 (&E)"),
    (ID_SYNC, "用户资料同步 (&N)"),
    (0, "-"),
    (ID_USERCONFIG, "用户文件夹 (&C)"),
    (ID_INSTALLDIR, "程序文件夹 (&P)"),
    (ID_LOGDIR, "日志文件夹 (&L)"),
    (0, "-"),
    (ID_WIKI, "帮助文档 (&H)"),
    (ID_FORUM, "参加讨论 (&J)"),
    (0, "-"),
    (ID_CHECKUPDATE, "检查新版本 (&U)"),
    (ID_DEPLOY, "重新部署 (&R)"),
    (ID_QUIT, "退出 (&Q)"),
];

pub const IME_NAME: &str = "五笔98";

/// 超采样倍率：在 `SS×` 分辨率画好圆角底+字形，再降采样到托盘小图标尺寸。
/// 16px 直接 DrawText 时「猫」的犭/苗细节会糊成一团；4× 后按覆盖率平均，
/// 边缘得到平滑 alpha（而非 GDI 那种非黑即 255 的硬边），小尺寸下笔画清楚。
pub const GLYPH_SS: usize = 4;

/// 把一个 SS×SS 的 32bpp BGRA 块降采样成 1 个像素。
///
/// - `src`：大画布的像素切片，`row_stride` 为大画布宽度（像素）。
/// - 返回合成后的 BGRA(u32)：RGB 按**非透明像素**加权平均（圆角底/字形），
///   alpha = 块内非黑像素覆盖率（0..255），这样圆角外沿和笔画边缘都平滑。
/// - 纯函数，便于单测钉死「覆盖率 alpha」与「颜色不被透明区拉黑」。
pub fn supersample_block(
    src: &[u32],
    row_stride: usize,
    x0: usize,
    y0: usize,
    ss: usize,
) -> u32 {
    let mut count = 0u32;
    let mut r = 0u32;
    let mut g = 0u32;
    let mut b = 0u32;
    for dy in 0..ss {
        let row = (y0 * ss + dy) * row_stride + x0 * ss;
        for dx in 0..ss {
            let p = src[row + dx];
            // GDI 只写 RGB、alpha=0；非黑即「有内容」（圆角底或字形）。
            if p & 0x00FF_FFFF != 0 {
                b += (p & 0xFF) as u32;
                g += ((p >> 8) & 0xFF) as u32;
                r += ((p >> 16) & 0xFF) as u32;
                count += 1;
            }
        }
    }
    if count == 0 {
        return 0;
    }
    let total = (ss * ss) as u32;
    let alpha = (count * 255 / total).min(255);
    ((alpha << 24)
        | ((r / count) << 16)
        | ((g / count) << 8)
        | (b / count))
}

/// 状态栏图标源图：128×128 直通 alpha RGBA（2026-12-24 fix40 矢量风机械螃蟹图，
/// 由用户原图重绘：深蓝圆角底牌 + 琥珀描边 + 亮黄蟹壳/双眼/橙腿/双钳，小尺寸更醒目）。
const APP_ICON_SIDE: usize = 128;
const APP_ICON_RGBA: &[u8] = include_bytes!("../assets/crab_icon.rgba");

/// 把内嵌 64×64 图标缩放到 `size×size`。
///
/// 面积平均降采样在**预乘空间**累计（透明圆角不会把边缘颜色拉黑），结果按
/// `supersample_block` 同口径输出 BGRA 直通 alpha 的 u32（`0xAARRGGBB`）。
/// 纯函数，便于单测钉死形状与透明度。
pub fn render_app_icon(size: usize) -> Vec<u32> {
    let n = APP_ICON_SIDE;
    let src = APP_ICON_RGBA;
    let mut out = vec![0u32; size * size];
    if size == 0 || src.len() < n * n * 4 {
        return out;
    }
    let scale = n as f32 / size as f32;
    for dy in 0..size {
        let fy0 = dy as f32 * scale;
        let fy1 = (dy + 1) as f32 * scale;
        for dx in 0..size {
            let fx0 = dx as f32 * scale;
            let fx1 = (dx + 1) as f32 * scale;
            let (mut r, mut g, mut b, mut a, mut wsum) = (0f32, 0f32, 0f32, 0f32, 0f32);
            let sy0 = fy0.floor() as usize;
            let sy1 = (fy1.ceil() as usize).min(n);
            let sx0 = fx0.floor() as usize;
            let sx1 = (fx1.ceil() as usize).min(n);
            for sy in sy0..sy1 {
                let wy = ((sy + 1) as f32).min(fy1) - (sy as f32).max(fy0);
                if wy <= 0.0 {
                    continue;
                }
                for sx in sx0..sx1 {
                    let wx = ((sx + 1) as f32).min(fx1) - (sx as f32).max(fx0);
                    if wx <= 0.0 {
                        continue;
                    }
                    let w = wx * wy;
                    let i = (sy * n + sx) * 4;
                    let al = src[i + 3] as f32 / 255.0;
                    r += src[i] as f32 * al * w;
                    g += src[i + 1] as f32 * al * w;
                    b += src[i + 2] as f32 * al * w;
                    a += src[i + 3] as f32 * w;
                    wsum += w;
                }
            }
            if wsum <= 0.0 {
                continue;
            }
            let alpha = a / wsum;
            let (rr, gg, bb) = if a > 0.0 {
                (r / a * 255.0, g / a * 255.0, b / a * 255.0)
            } else {
                (0.0, 0.0, 0.0)
            };
            let ri = rr.round().clamp(0.0, 255.0) as u32;
            let gi = gg.round().clamp(0.0, 255.0) as u32;
            let bi = bb.round().clamp(0.0, 255.0) as u32;
            let ai = alpha.round().clamp(0.0, 255.0) as u32;
            out[dy * size + dx] = (ai << 24) | (ri << 16) | (gi << 8) | bi;
        }
    }
    out
}

/// WM_WEASEL_TRAY_NOTIFY = WEASEL_IPC_LAST_COMMAND(WM_APP+19) + 100
pub const WM_WEASEL_TRAY_NOTIFY: u32 = 0x8000 + 119;
/// WM_WEASEL_SERVICE_NOTIFY = WEASEL_IPC_LAST_COMMAND + 200
pub const WM_WEASEL_SERVICE_NOTIFY: u32 = 0x8000 + 219;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TrayMode {
    Initial,
    Zhung,
    Ascii,
    Disabled,
}

/// C++ `WeaselTrayIcon::Refresh`：disabled 优先，其次 ascii_mode。
pub fn resolve_mode(disabled: bool, ascii_mode: bool) -> TrayMode {
    if disabled {
        TrayMode::Disabled
    } else if ascii_mode {
        TrayMode::Ascii
    } else {
        TrayMode::Zhung
    }
}

/// 英文方案（easy_en 等）：无论 ascii_mode 与否，图标都显示「英」。
/// 2026-12-06 用户定案：切到英文输入方案时托盘要显示英，不能还是猫。
pub fn is_english_schema(schema_id: &str, schema_name: &str) -> bool {
    let id = schema_id.to_ascii_lowercase();
    id == "easy_en"
        || id.contains("english")
        || id.contains("_en")
        || schema_name.to_ascii_lowercase().contains("english")
}

/// C++ `GlyphFor()`（2026-11-29 用户定案）：英 / 拼 / 猫 / 维，
/// 2026-12-06 追加：英文方案恒显示英。
pub fn glyph_for(mode: TrayMode, schema_name: &str, schema_id: &str) -> &'static str {
    match mode {
        TrayMode::Ascii => "英",
        TrayMode::Disabled => "维",
        TrayMode::Initial | TrayMode::Zhung => {
            if is_english_schema(schema_id, schema_name) {
                "英"
            } else if schema_id == "wubi98s" || schema_name.contains("整句") {
                // 2026-12-19 用户定案：五笔整句方案托盘图标显示「整」，与普通五笔「貓」区分。
                "整"
            } else if schema_name.contains('拼') {
                "拼"
            } else {
                // 2026-12-07 用户定案：中文五笔态托盘字用繁体「貓」，红色字体。
                "貓"
            }
        }
    }
}

pub fn tooltip_for(ime_name: &str, schema_name: &str) -> String {
    if schema_name.is_empty() {
        ime_name.to_string()
    } else {
        format!("{ime_name} · {schema_name}")
    }
}

/// 2026-12-06 用户定案：托盘提示要同时显示「当前输入方案」和
/// 「现在是中文还是英文状态」。图标本身只有 16px，放不下这些文字，
/// 所以把完整状态放进 tooltip（鼠标悬停即可看到）。
///
/// - 英文态：图标「英」，tip `五笔98 · 英文`（ascii 态不再显示方案名，
///   因为英文态下方案不参与输入，与 C++ 仅显示状态口径一致）。
/// - 中文态：图标「猫」/「拼」，tip `五笔98 · 方案名 · 中文`。
/// - 维护态：图标「维」，tip `五笔98 · 维护中`。
pub fn tooltip_with_mode(
    ime_name: &str,
    schema_name: &str,
    mode: TrayMode,
    schema_id: &str,
) -> String {
    match mode {
        TrayMode::Ascii => format!("{ime_name} · 英文"),
        TrayMode::Disabled => format!("{ime_name} · 维护中"),
        TrayMode::Initial | TrayMode::Zhung => {
            // 英文方案即使 ascii_mode=0，也按英文态显示，与图标「英」一致。
            if is_english_schema(schema_id, schema_name) {
                return format!("{ime_name} · {schema_name} · 英文");
            }
            if schema_name.is_empty() {
                format!("{ime_name} · 中文")
            } else {
                format!("{ime_name} · {schema_name} · 中文")
            }
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TrayAction {
    Quit,
    Deploy,
    Settings,
    DictManagement,
    DictExport,
    Sync,
    Wiki,
    Homepage,
    Forum,
    CheckUpdate,
    InstallDir,
    UserConfig,
    LogDir,
    EnableAscii,
    DisableAscii,
}

pub fn menu_id_to_action(id: u32) -> Option<TrayAction> {
    match id {
        ID_QUIT => Some(TrayAction::Quit),
        ID_DEPLOY => Some(TrayAction::Deploy),
        ID_CHECKUPDATE => Some(TrayAction::CheckUpdate),
        ID_FORUM => Some(TrayAction::Forum),
        ID_HOMEPAGE => Some(TrayAction::Homepage),
        ID_INSTALLDIR => Some(TrayAction::InstallDir),
        ID_USERCONFIG => Some(TrayAction::UserConfig),
        ID_SETTINGS => Some(TrayAction::Settings),
        ID_WIKI => Some(TrayAction::Wiki),
        ID_DICT_MANAGEMENT => Some(TrayAction::DictManagement),
        ID_SYNC => Some(TrayAction::Sync),
        ID_ENABLE_ASCII => Some(TrayAction::EnableAscii),
        ID_DISABLE_ASCII => Some(TrayAction::DisableAscii),
        ID_LOGDIR => Some(TrayAction::LogDir),
        ID_DICT_EXPORT => Some(TrayAction::DictExport),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_icon_downsample_shape_and_alpha() {
        let p = super::render_app_icon(16);
        assert_eq!(p.len(), 256);
        let center = p[8 * 16 + 8];
        assert_eq!(center >> 24, 255, "中心必须不透明");
        assert_ne!(center & 0x00FF_FFFF, 0, "中心必须有颜色");
        assert!(p.iter().any(|&x| (x >> 24) < 16), "圆角外沿应透明");
        assert_eq!(super::render_app_icon(32).len(), 1024);
        assert_eq!(super::render_app_icon(0).len(), 0);
    }

    #[test]
    fn supersample_coverage_alpha_and_color() {
        // 4×4 块：8 个不透明深棕像素 + 8 个透明 → alpha≈128，
        // RGB 取不透明像素平均，不被透明区的 0 拉黑。
        let mut big = vec![0u32; 16];
        for y in 0..2 {
            for x in 0..4 {
                big[y * 4 + x] = 0x00_1B_2A_3A; // BGRA: B=0x3A G=0x2A R=0x1B? 见下方按字节断言
            }
        }
        let out = supersample_block(&big, 4, 0, 0, 4);
        let a = (out >> 24) & 0xFF;
        assert_eq!(a, 127, "8/16 覆盖率 → alpha 127 (整数除法)");
        // 颜色分量必须等于不透明像素本身（未被透明黑色拉低）。
        assert_eq!(out & 0x00FF_FFFF, 0x00_1B_2A_3A);

        // 全空块 → 全透明
        let empty = vec![0u32; 16];
        assert_eq!(supersample_block(&empty, 4, 0, 0, 4), 0);
        // 全满块 → 不透明且颜色保持
        let full = vec![0xFF_11_22_33u32; 16];
        let out = supersample_block(&full, 4, 0, 0, 4);
        assert_eq!((out >> 24) & 0xFF, 255);
        assert_eq!(out & 0x00FF_FFFF, 0x00_11_22_33);
    }

    #[test]
    fn mode_precedence_matches_cpp() {
        assert_eq!(resolve_mode(true, true), TrayMode::Disabled);
        assert_eq!(resolve_mode(false, true), TrayMode::Ascii);
        assert_eq!(resolve_mode(false, false), TrayMode::Zhung);
    }

    #[test]
    fn glyphs_match_installed_behavior() {
        assert_eq!(glyph_for(TrayMode::Ascii, "标准98五笔", "wubi98_ci"), "英");
        assert_eq!(glyph_for(TrayMode::Zhung, "拼音", "luna_pinyin"), "拼");
        assert_eq!(glyph_for(TrayMode::Zhung, "标准98五笔", "wubi98_ci"), "貓");
        assert_eq!(glyph_for(TrayMode::Disabled, "标准98五笔", "wubi98_ci"), "维");
    }

    #[test]
    fn english_schema_shows_yinka() {
        // 2026-12-06 用户反馈：切到英文方案托盘还是猫。ascii_mode=0 时也要按方案显示英。
        assert_eq!(glyph_for(TrayMode::Zhung, "Easy English", "easy_en"), "英");
        assert_eq!(
            tooltip_with_mode(IME_NAME, "Easy English", TrayMode::Zhung, "easy_en"),
            "五笔98 · Easy English · 英文"
        );
        // 中文五笔方案不受影响
        assert_eq!(glyph_for(TrayMode::Zhung, "标准98五笔", "wubi98_ci"), "貓");
    }

    #[test]
    fn tooltip_matches_cpp() {
        assert_eq!(tooltip_for(IME_NAME, "标准98五笔"), "五笔98 · 标准98五笔");
        assert_eq!(tooltip_for(IME_NAME, ""), "五笔98");
    }

    #[test]
    fn tooltip_shows_schema_and_language_state() {
        // 2026-12-06 用户定案：tooltip 要同时显示方案 + 中文/英文状态。
        assert_eq!(
            tooltip_with_mode(IME_NAME, "标准98五笔", TrayMode::Zhung, "wubi98_ci"),
            "五笔98 · 标准98五笔 · 中文"
        );
        assert_eq!(
            tooltip_with_mode(IME_NAME, "朙月拼音", TrayMode::Zhung, "luna_pinyin"),
            "五笔98 · 朙月拼音 · 中文"
        );
        assert_eq!(tooltip_with_mode(IME_NAME, "标准98五笔", TrayMode::Ascii, "wubi98_ci"), "五笔98 · 英文");
        assert_eq!(tooltip_with_mode(IME_NAME, "标准98五笔", TrayMode::Disabled, "wubi98_ci"), "五笔98 · 维护中");
        assert_eq!(tooltip_with_mode(IME_NAME, "", TrayMode::Zhung, ""), "五笔98 · 中文");
    }

    #[test]
    fn menu_ids_match_resource_h() {
        assert_eq!(ID_QUIT, 40001);
        assert_eq!(ID_DICT_EXPORT, 40017);
        let ids: Vec<u32> = MENU_ITEMS.iter().map(|x| x.0).filter(|x| *x != 0).collect();
        assert_eq!(ids.len(), 12);
        assert_eq!(ids[0], ID_SETTINGS);
        assert_eq!(*ids.last().unwrap(), ID_QUIT);
    }

    #[test]
    fn menu_action_mapping() {
        assert_eq!(menu_id_to_action(ID_SETTINGS), Some(TrayAction::Settings));
        assert_eq!(menu_id_to_action(ID_ENABLE_ASCII), Some(TrayAction::EnableAscii));
        assert_eq!(menu_id_to_action(0), None);
    }

    #[test]
    fn notification_messages_match_cpp() {
        assert_eq!(WM_WEASEL_TRAY_NOTIFY, 0x8077);
        assert_eq!(WM_WEASEL_SERVICE_NOTIFY, 0x80DB);
    }
}

// =========================== Win32 实现 ===========================

#[cfg(windows)]
mod win32 {
    use super::*;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM,
    };
    use windows::Win32::Graphics::Gdi::{
        CreateBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontIndirectW, CreatePen,
        CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, GetDC, ReleaseDC, RoundRect,
        SelectObject, SetBkMode, SetTextColor, BITMAPINFO, BITMAPV5HEADER, CLEARTYPE_QUALITY,
        DIB_RGB_COLORS, HBRUSH, HGDIOBJ, LOGFONTW, PS_NULL, TRANSPARENT,
    };
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::Shell::{
        Shell_NotifyIconW, ShellExecuteW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIM_ADD,
        NIM_DELETE, NIM_MODIFY, NIIF_WARNING, NOTIFYICONDATAW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
        DestroyMenu, DispatchMessageW, GetCursorPos, GetMessageW, GetWindowLongPtrW,
        LoadIconW, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
        SetForegroundWindow, SetWindowLongPtrW, TrackPopupMenu, TranslateMessage, AppendMenuW,
        GetSystemMetrics, HICON, ICONINFO, IDI_APPLICATION, MF_SEPARATOR, MF_STRING, MSG,
        SM_CXSMICON,
        SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, WNDCLASSW, WM_COMMAND, WM_DESTROY,
        WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WS_EX_LAYERED,
        WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP, GWLP_USERDATA,
    };

    const TRAY_CLASS: &str = "WeaselTrayRsClass";
    const TRAY_TITLE: &str = "五笔98托盘";
    const TRAY_ICON_ID: u32 = 1;

    /// 主线程持有的句柄：用于从管道工作线程触发托盘刷新。
    #[derive(Clone, Copy)]
    pub struct TrayHandle {
        hwnd: HWND,
    }
    unsafe impl Send for TrayHandle {}
    unsafe impl Sync for TrayHandle {}

    impl TrayHandle {
        pub fn request_refresh(&self) {
            unsafe {
                let _ = PostMessageW(
                    Some(self.hwnd),
                    WM_WEASEL_SERVICE_NOTIFY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }

    static TRAY_HANDLE: std::sync::OnceLock<TrayHandle> = std::sync::OnceLock::new();

    /// 供管道工作线程安装/触发刷新（不传 HWND，避免改动 18 命令的参数结构）。
    pub fn install_handle(handle: TrayHandle) {
        let _ = TRAY_HANDLE.set(handle);
    }

    pub fn request_refresh() {
        if let Some(h) = TRAY_HANDLE.get() {
            h.request_refresh();
        }
    }

    struct TrayCtx {
        state: Arc<Mutex<ServerState>>,
        shutdown: Arc<AtomicBool>,
        hwnd: HWND,
        taskbar_created: u32,
        nid: Option<NOTIFYICONDATAW>,
        glyph_icon: Option<HICON>,
        last_glyph: String,
        last_tip: String,
        last_mode: TrayMode,
        last_display: bool,
        balloon_shown: bool,
        installed: bool,
    }

    /// 启动托盘线程。影子模式调用方应传 `enabled=false`：只跑状态机不抢图标。
    pub fn spawn(
        state: Arc<Mutex<ServerState>>,
        shutdown: Arc<AtomicBool>,
        enabled: bool,
    ) -> io::Result<Option<TrayHandle>> {
        if !enabled {
            return Ok(None);
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("weasel-rs-tray".to_string())
            .spawn(move || {
                let r = tray_thread(state, shutdown, tx);
                if let Err(e) = r {
                    eprintln!("[RustTray] thread error: {e}");
                }
            })
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;
        rx.recv()
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e))
    }

    fn tray_thread(
        state: Arc<Mutex<ServerState>>,
        shutdown: Arc<AtomicBool>,
        tx: std::sync::mpsc::Sender<TrayHandle>,
    ) -> io::Result<()> {
        unsafe {
            let class_name: Vec<u16> = TRAY_CLASS.encode_utf16().chain(Some(0)).collect();
            let wc = WNDCLASSW {
                style: Default::default(),
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: Default::default(),
                hIcon: HICON::default(),
                hCursor: Default::default(),
                hbrBackground: HBRUSH::default(),
                lpszMenuName: PCWSTR::null(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
            };
            if RegisterClassW(&wc) == 0 {
                let err = windows::core::Error::from_thread();
                // 类已注册（同进程重启）不算致命。
                if err.code().0 as u32 != 1410 {
                    return Err(io::Error::new(io::ErrorKind::Other, format!("{err}")));
                }
            }
            let title: Vec<u16> = TRAY_TITLE.encode_utf16().chain(Some(0)).collect();
            // 不能用 WS_EX_NOACTIVATE：托盘菜单必须先 SetForegroundWindow 才不会闪退。
            let hwnd = CreateWindowExW(
                WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
            .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("{e}")))?;

            let taskbar_name = wide("TaskbarCreated");
            let mut ctx = Box::new(TrayCtx {
                state,
                shutdown,
                hwnd,
                taskbar_created: RegisterWindowMessageW(PCWSTR(taskbar_name.as_ptr())),
                nid: None,
                glyph_icon: None,
                last_glyph: String::new(),
                last_tip: String::new(),
                last_mode: TrayMode::Initial,
                last_display: true,
                balloon_shown: false,
                installed: false,
            });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&mut *ctx as *mut TrayCtx) as isize);

            tx.send(TrayHandle { hwnd })
                .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;

            ctx.refresh();

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            ctx.remove_icon();
            eprintln!("[RustTray] message loop ended pid={}", GetCurrentProcessId());
        }
        Ok(())
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TrayCtx;
        if ptr.is_null() {
            if msg == WM_WEASEL_TRAY_NOTIFY {
                eprintln!("[RustTray] notify with null ctx (msg={msg:x})");
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let ctx = &mut *ptr;
        if msg == WM_WEASEL_TRAY_NOTIFY {
            // Shell 回调口径：LOWORD(lParam)=鼠标消息，HIWORD(lParam)=图标 uID。
            // （C++ SystemTraySDK::OnTrayNotification(WPARAM uID, LPARAM lEvent) 同口径）
            let mouse_msg = (lparam.0 as u32) & 0xFFFF;
            match mouse_msg {
                WM_RBUTTONUP | WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                    ctx.show_menu();
                }
                _ => {}
            }
            return LRESULT(0);
        }
        if msg == ctx.taskbar_created && msg != 0 {
            ctx.reinstall();
            return LRESULT(0);
        }
        match msg {
            WM_WEASEL_SERVICE_NOTIFY => {
                ctx.refresh();
                LRESULT(0)
            }
            WM_COMMAND => {
                let id = (wparam.0 as u32) & 0xFFFF;
                ctx.on_menu(id);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    impl TrayCtx {
        fn ensure_nid(&mut self) -> &mut NOTIFYICONDATAW {
            if self.nid.is_none() {
                self.nid = Some(NOTIFYICONDATAW {
                    cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: self.hwnd,
                    uID: TRAY_ICON_ID,
                    uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                    uCallbackMessage: WM_WEASEL_TRAY_NOTIFY,
                    hIcon: HICON::default(),
                    szTip: [0; 128],
                    ..Default::default()
                });
            }
            self.nid.as_mut().unwrap()
        }

        fn reinstall(&mut self) {
            self.nid = None;
            self.installed = false;
            self.last_glyph.clear();
            self.refresh();
        }

        fn remove_icon(&mut self) {
            if let Some(nid) = self.nid.take() {
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                }
            }
            self.installed = false;
            if let Some(icon) = self.glyph_icon.take() {
                unsafe {
                    let _ = DestroyIcon(icon);
                }
            }
        }

        fn refresh(&mut self) {
            let (ascii, disabled, schema, display, schema_id) = {
                let mut s = self.state.lock().unwrap();
                s.tray_snapshot()
            };
            if !display {
                self.remove_icon();
                self.last_display = false;
                return;
            }
            self.last_display = true;
            let mode = resolve_mode(disabled, ascii);
            let glyph = glyph_for(mode, &schema, &schema_id);
            let tip = tooltip_with_mode(IME_NAME, &schema, mode, &schema_id);

            // 先完成所有 self 字段更新，再借 nid，避免与 Shell_NotifyIconW 的可变借用冲突。
            if glyph != self.last_glyph || mode != self.last_mode {
                let icon = make_glyph_icon(glyph, mode == TrayMode::Ascii);
                if let Some(old) = self.glyph_icon.replace(icon) {
                    if !old.is_invalid() {
                        unsafe {
                            let _ = DestroyIcon(old);
                        }
                    }
                }
                self.last_glyph = glyph.to_string();
                self.last_mode = mode;
                self.balloon_shown = false;
            }
            let icon = self.glyph_icon.unwrap_or_default();
            // C++ 维护模式：首次进入弹气球（IDS_STR_UNDER_MAINTENANCE）。
            let balloon = mode == TrayMode::Disabled && !self.balloon_shown;
            if balloon {
                self.balloon_shown = true;
            }
            let installed = self.installed;
            let hwnd = self.hwnd;

            let nid = self.ensure_nid();
            let mut flags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            for (dst, src) in nid.szTip.iter_mut().zip(wide(&tip)) {
                *dst = src;
            }
            nid.hIcon = icon;
            if balloon {
                let text = wide("输入法正在维护，暂时不可用");
                let title = wide(IME_NAME);
                for (dst, src) in nid.szInfo.iter_mut().zip(text) {
                    *dst = src;
                }
                for (dst, src) in nid.szInfoTitle.iter_mut().zip(title) {
                    *dst = src;
                }
                nid.dwInfoFlags = NIIF_WARNING;
                flags |= NIF_INFO;
            }

            nid.uFlags = flags;
            let msg = if installed { NIM_MODIFY } else { NIM_ADD };
            let ok = unsafe { Shell_NotifyIconW(msg, nid) }.as_bool();
            if !ok && msg == NIM_MODIFY {
                // 任务栏重建 / 图标被外部移除：退回 NIM_ADD 重建。
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_ADD, nid);
                }
            }
            self.installed = true;
            self.last_tip = tip.clone();
            eprintln!(
                "[RustTray] refresh mode={mode:?} glyph={glyph} tip={tip} display={display}"
            );
        }

        fn show_menu(&mut self) {
            // NOTIFYICONDATA 回调的 lParam 只带 uID + 鼠标消息，不带坐标；
            // 与 C++ CSystemTray::OnTrayNotification 一样用 GetCursorPos。
            let mut pt = windows::Win32::Foundation::POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
            }
            let (x, y) = (pt.x, pt.y);
            unsafe {
                let menu = match CreatePopupMenu() {
                    Ok(m) => m,
                    Err(e) => {
                        eprintln!("[RustTray] CreatePopupMenu failed: {e}");
                        return;
                    }
                };
                for &(id, text) in MENU_ITEMS {
                    if id == 0 {
                        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    } else {
                        let label = wide(text);
                        let _ = AppendMenuW(menu, MF_STRING, id as usize, PCWSTR(label.as_ptr()));
                    }
                }
                let _ = SetForegroundWindow(self.hwnd);
                let cmd = TrackPopupMenu(
                    menu,
                    TPM_RIGHTBUTTON | TPM_RETURNCMD,
                    x,
                    y,
                    Some(0),
                    self.hwnd,
                    None,
                );
                let _ = DestroyMenu(menu);
                // C++ TrackPopupMenu 的标准收尾，保证菜单能再次弹出。
                let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
                if cmd.0 > 0 {
                    self.on_menu(cmd.0 as u32);
                }
            }
        }

        fn on_menu(&mut self, id: u32) {
            let Some(action) = menu_id_to_action(id) else { return };
            let sid = {
                let s = self.state.lock().unwrap();
                s.sessions.keys().copied().max().unwrap_or(0)
            };
            if execute_action(action, &self.state, sid) {
                self.shutdown.store(true, Ordering::SeqCst);
                unsafe {
                    PostQuitMessage(0);
                }
            }
            self.refresh();
            eprintln!("[RustTray] menu action={action:?}");
        }
    }

    /// 执行菜单动作（托盘右键与 TSF 发来的 TrayCommand 共用）。返回 true = 要求退出。
    pub fn execute_action(
        action: TrayAction,
        state: &Arc<Mutex<ServerState>>,
        sid: u32,
    ) -> bool {
        let install = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|x| x.to_path_buf()))
            .unwrap_or_default();
        let appdata = std::env::var("APPDATA").unwrap_or_default();
        let user_dir = std::path::Path::new(&appdata).join("Rime");
        match action {
            TrayAction::Quit => return true,
            // fix79：/deploy 与 /sync 优先走纯 Rust 的 weasel_deploy.exe；
            // 该 exe 不存在（旧版安装）才回退 C++ WeaselDeployer.exe。
            TrayAction::Deploy => run_deploy_or_legacy(&install, "/deploy"),
            // fix86：设置/词典管理优先走纯 Rust weasel_deploy.exe；没有才回退 C++。
            TrayAction::Settings => run_deploy_or_legacy(&install, ""),
            TrayAction::DictManagement => run_deploy_or_legacy(&install, "/dict"),
            TrayAction::DictExport => run_exe(&install.join("WeaselDictExport.exe"), None),
            TrayAction::Sync => run_deploy_or_legacy(&install, "/sync"),
            TrayAction::Wiki => open_url("https://rime.im/docs/"),
            TrayAction::Homepage => open_url("https://rime.im/"),
            TrayAction::Forum => open_url("https://rime.im/discuss/"),
            // C++ 走 WinSparkle；Rust 侧无 WinSparkle，退化为官网下载页。
            TrayAction::CheckUpdate => open_url("https://rime.im/download/"),
            TrayAction::InstallDir => explore(&install),
            TrayAction::UserConfig => explore(&user_dir),
            TrayAction::LogDir => explore(&user_dir.join("log")),
            TrayAction::EnableAscii | TrayAction::DisableAscii => {
                if sid != 0 {
                    let s = state.lock().unwrap();
                    let _ = s.set_ascii_mode(sid, action == TrayAction::EnableAscii);
                }
            }
        }
        false
    }

    /// fix79：优先纯 Rust 部署器 `weasel_deploy.exe`，没有时回退 C++ WeaselDeployer.exe。
    fn run_deploy_or_legacy(install: &std::path::Path, arg: &str) {
        let rust = install.join("weasel_deploy.exe");
        let arg_opt = if arg.is_empty() { None } else { Some(arg) };
        if rust.exists() {
            run_exe(&rust, arg_opt);
        } else {
            run_exe(&install.join("WeaselDeployer.exe"), arg_opt);
        }
    }

    fn run_exe(path: &std::path::Path, arg: Option<&str>) {
        if !path.exists() {
            return;
        }
        let file = wide(&path.to_string_lossy());
        let params = arg.map(wide);
        unsafe {
            let _ = ShellExecuteW(
                None,
                PCWSTR(wide("open").as_ptr()),
                PCWSTR(file.as_ptr()),
                PCWSTR(params.as_ref().map(|p| p.as_ptr()).unwrap_or(std::ptr::null())),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    fn open_url(url: &str) {
        let u = wide(url);
        unsafe {
            let _ = ShellExecuteW(
                None,
                PCWSTR(wide("open").as_ptr()),
                PCWSTR(u.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    fn explore(path: &std::path::Path) {
        let p = wide("explorer.exe");
        let arg = wide(&format!("\"{}\"", path.to_string_lossy()));
        unsafe {
            let _ = ShellExecuteW(
                None,
                PCWSTR(wide("open").as_ptr()),
                PCWSTR(p.as_ptr()),
                PCWSTR(arg.as_ptr()),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    /// 高清托盘字形：在 SS× 分辨率画圆角底 + 大字号字形，再按覆盖率降采样到
    /// 系统小图标尺寸。2026-12-06 用户「这个猫太不清楚，弄个高清的」——
    /// 原来 16px 直接 DrawText + ClearType，GDI 又不写 alpha（非黑即 255），
    /// 笔画边缘的彩边被当实色，小尺寸下「猫」糊成一团。改为 4× 超采样 +
    /// 覆盖率 alpha（见 supersample_block），圆角与笔画边缘都平滑。
    /// 状态栏托盘图标 = 用户指定的机械螃蟹图（2026-12-24 定案）。
    ///
    /// 原实现是 GDI 在 4× 画布画圆角底 + 「貓/英/拼/整/维」字形再降采样；现改为
    /// 直接使用内嵌的 64×64 RGBA 图（圆角透明已烘在图里），按 `SM_CXSMICON`
    /// （DPI 感知）做面积平均降采样后建 HICON。`glyph`/`light` 保留仅维持调用方
    /// 与日志口径不变；中英/方案状态继续由 tooltip、语言栏文字和插入点圆点体现。
    fn make_glyph_icon(_glyph: &str, _light: bool) -> HICON {
        unsafe {
            let size = GetSystemMetrics(SM_CXSMICON).max(16);
            let pixels = render_app_icon(size as usize);
            let header = |dim: i32| BITMAPV5HEADER {
                bV5Size: std::mem::size_of::<BITMAPV5HEADER>() as u32,
                bV5Width: dim,
                bV5Height: -dim,
                bV5Planes: 1,
                bV5BitCount: 32,
                bV5Compression: windows::Win32::Graphics::Gdi::BI_BITFIELDS,
                bV5RedMask: 0x00FF0000,
                bV5GreenMask: 0x0000FF00,
                bV5BlueMask: 0x000000FF,
                bV5AlphaMask: 0xFF000000,
                ..Default::default()
            };
            let fallback = || LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
            let bi = header(size);
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let screen = GetDC(None);
            if screen.is_invalid() {
                return fallback();
            }
            let bmp = match CreateDIBSection(
                Some(screen),
                &bi as *const BITMAPV5HEADER as *const BITMAPINFO,
                DIB_RGB_COLORS,
                &mut bits,
                None,
                0,
            ) {
                Ok(b) => b,
                Err(_) => {
                    ReleaseDC(None, screen);
                    return fallback();
                }
            };
            ReleaseDC(None, screen);
            if bmp.is_invalid() || bits.is_null() {
                return fallback();
            }
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u32, pixels.len());

            let mask = CreateBitmap(size, size, 1, 1, None);
            let info = ICONINFO {
                fIcon: windows::core::BOOL(1),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: mask,
                hbmColor: bmp,
            };
            let icon = CreateIconIndirect(&info).unwrap_or_default();
            let _ = DeleteObject(HGDIOBJ(mask.0));
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            icon
        }
    }
}

#[cfg(windows)]
#[allow(unused_imports)]
pub use win32::{execute_action, install_handle, request_refresh, spawn, TrayHandle};

#[cfg(not(windows))]
pub fn request_refresh() {}
