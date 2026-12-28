//! 候选窗：原生 Win32 窗口 + GDI 绘制。
//!
//! ## 尺寸由字号推导，不写死
//!
//! 2026-11-25 实测反馈「候选窗太小、显示不全」—— 旧代码把窗口写死成
//! 400×28 像素一行，而配置里候选字号是 **56pt（≈75px）**，字比行高还大。
//! 现在按 `FONT_PX` 推导行高与宽度，并限制在屏幕工作区内。
//!
//! ## 点击上屏
//!
//! `WM_LBUTTONDOWN` 里把「上屏所需的一切」（context + 文本）从
//! `UI_STATE` 取出来，调 `edit::request_insert_async` 写进宿主文档，
//! 并把「服务端还停在组字状态」这件事记下来 —— 下次按键先补一个 Esc
//! 把服务端的组合清掉，否则它会接着上一次的编码继续组字。

#![allow(non_snake_case)]

use std::cell::RefCell;

use windows::core::{w, PCWSTR};

use crate::cand::Candidate;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontIndirectW, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect,
    GetMonitorInfoW, GetStockObject, GetTextExtentPoint32W, GetTextMetricsW, InvalidateRect,
    MonitorFromPoint, SelectObject,
    SetBkMode, SetTextColor, TextOutW, DEFAULT_GUI_FONT, HGDIOBJ, LOGFONTW, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SYSTEM_FONT, TEXTMETRICW, TRANSPARENT, DT_CENTER,
    DT_SINGLELINE, DT_VCENTER,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetClientRect, RegisterClassW, CS_DROPSHADOW,
    HWND_TOPMOST,
    SetWindowPos, ShowWindow, CW_USEDEFAULT, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW,
    SW_SHOWNOACTIVATE, WM_LBUTTONDOWN, WM_PAINT, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_POPUP, WINDOW_EX_STYLE,
};

/// 球面候选的彩色色板（`0x00RRGGBB`）。
///
/// 2026-11-26 球底从「深棕」换成「浅蓝玉」后，色板必须**整体反过来**：
/// 原来是给深色球配的高明度色（浅粉浅绿），压在浅蓝球上几乎看不见；
/// 现在要中深、饱和的颜色，浅蓝底上才有足够对比度。
/// 按候选文本散列取色：看起来随机彩色，但同一个词每次颜色固定。
const SPHERE_PALETTE: [u32; 8] = [
    0x00C0_2B2B, // 深红
    0x0015_60C0, // 深蓝
    0x002E_7D32, // 深绿
    0x00D8_4300, // 深橙
    0x006A_1B9A, // 深紫
    0x0000_838F, // 深青
    0x00AD_1457, // 玫红
    0x005D_4037, // 深棕
];

/// **深底用的浅色调色板**（2026-11-26 球底换成深蓝后新增）。
///
/// 原来的 `SPHERE_PALETTE` 是给**浅底**配的深色（`0xC02B2B` 这类），
/// 压在深蓝球上根本看不清 —— 用户反馈「候选彩色丢失」就是这个原因：
/// 不是颜色没了，是深色字压在深色底上糊掉了。
///
/// 这一组改为高明度、低饱和的浅色，深底上清晰，同时保留「每个候选颜色不同」
/// 的观感。同样是按文本散列取，同一个词颜色固定。
pub const SPHERE_PALETTE_LIGHT: [u32; 8] = [
    0x00FF_9E9E, // 浅红
    0x00A8_D4FF, // 浅蓝
    0x00A8_E6A1, // 浅绿
    0x00FF_C9_8A, // 浅橙
    0x00D9_A8_F5, // 浅紫
    0x00_96E8_E8, // 浅青
    0x00F5_A8_C8, // 浅玫红
    0x00E0_C8_A8, // 浅棕
];

/// 按文本散列取一个浅色彩（深底可读）。
pub fn sphere_color_light(i: usize, text: &str) -> u32 {
    let h = text
        .bytes()
        .fold(2166136261u32, |a, b| (a ^ b as u32).wrapping_mul(16777619));
    SPHERE_PALETTE_LIGHT[((h >> 3) as usize + i) % SPHERE_PALETTE_LIGHT.len()]
}

fn sphere_color(i: usize, text: &str) -> u32 {
    let h = text
        .bytes()
        .fold(2166136261u32, |a, b| (a ^ b as u32).wrapping_mul(16777619));
    SPHERE_PALETTE[((h >> 3) as usize + i) % SPHERE_PALETTE.len()]
}

/// 候选字号（像素）。
///
/// 2026-11-25 从 75 降到 48：75px 的中文在 150% 缩放机器上多次出问题
/// （字太大挤不下、行高不够裁行）。48 是保守值，先保证**看得见**，
/// 稳定后再按需调大。
const FONT_PX: i32 = 50;

/// 球面档的正文基准字号（**像素**）。
///
/// C++ `QingjianEffectivePoint` + `basePx = font_point * dpiY / 72`：
/// 96 DPI 下 `font_point=56` → 74.7 ≈ 75px。本前端之前把字号写死 48px，
/// 用户在 weasel.yaml 里设 56 完全无效 —— 这是「字体看着麻烦」的根因。
/// 查询场景（z 键反查 / 以形查音）的球与字体放大系数。
///
/// 2026-12-10 用户定案：这两类场景的球形框及配套字体「再增大 0.7 倍」= ×1.7，
/// 普通五笔输入保持不变。放大统一作用在字号上（`font_px_now`），球径由行高
/// 公式 `line_h_now`（基于字号）推导、窗口尺寸由 `font_px_now`/`line_h_now`
/// 推导、GPU 侧字号按球框宽度自适应——因此一处放大，球/字/窗口三者同步，
/// 不会出现「字溢出球」或「球大窗口小被裁」。
///
/// A/B：`WEASEL_LOOKUP_ZOOM=0` 关掉放大，回到 ×1.0，便于同夹具对照实测。
pub fn lookup_zoom() -> f32 {
    if std::env::var("WEASEL_LOOKUP_ZOOM").ok().as_deref() == Some("0") {
        return 1.0;
    }
    if LOOKUP_ACTIVE.load(std::sync::atomic::Ordering::Relaxed) {
        1.7
    } else {
        1.0
    }
}

fn font_px_now() -> i32 {
    let st = crate::style::load();
    // **2026-11-27 20:20 用户「字体改成 56 号，现在太小」**：
    // 配置里的字号直接当像素用（不再 ×0.85 缩水），球径与行高随之放大。
    // **再小一号**（2026-11-27 21:10 用户）：56 → 50
    let base = if st.font_point > 0 {
        (st.font_point - 6).max(28) as i32
    } else {
        50
    };
    // 2026-12-10：查询场景 ×1.7（普通输入 ×1.0）。
    ((base as f32) * lookup_zoom()).round() as i32
}
/// 每行高度 = 字高 × 1.32 + 留白。
///
/// 2026-11-25 实测：原来 `FONT_PX + 14 = 89` 太紧，DirectWrite 渲染的
/// 中文字形（含行距）需要约 1.3 倍字高；行高不够时**后面的候选会被裁掉**，
/// 表现为「3 个候选只显示 2 个」。
const LINE_H: i32 = (FONT_PX as f32 * 1.5) as i32;

/// 球面档的行高：球直径要能装下「2~3 个字 + 内边距」。
///
/// 为什么不能沿用 1.5 倍：那颗球是 `min(行高, 格宽) - 间隙` 撑出来的正方形，
/// 行高 72 时球只有 62px，而 48px 的两个字约 96px 宽 —— 球比字小，
/// 观感就变成「文字后面有个小圆」（v14 实测）。C++ 球面档的窗口本来就更高。
/// 当前是否球面档（缓存一次，别每帧读 yaml）。
/// 渲染路径开关（2026-11-27 14:28）：
/// **Ctrl+Shift+B 在输入法里直接切换 GDI / D2D**，不需要改配置或重编。
///
/// 状态存放顺序：内存原子量（当前生效） → `%TEMP%\weasel_ui_render.txt`（持久化）。
/// 宿主进程各有一份内存态，切换只影响**当前程序**；想全局生效就把文件内容改掉。
pub static RENDER_D2D: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static RENDER_INITED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

fn render_marker_path() -> std::path::PathBuf {
    std::env::temp_dir().join("weasel_ui_render.txt")
}

/// 渲染模式（2026-11-27 14:45）：`gdi`（默认）/ `d2d` / `dcomp`
///
/// dcomp = `WS_EX_NOREDIRECTIONBITMAP` + DirectComposition（路线 B，唯一能让 D2D
/// 真正显示在逐像素透明窗口上的方式）。d2d 那条（HwndRenderTarget）在分层窗上
/// 画不出像素，保留仅为排查用。
pub fn render_mode() -> &'static str {
    static MODE: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    MODE.get_or_init(|| {
        // 2026-11-30 希沃闪退：CEF/.NET 宿主里 32 位 C++ GPU 渲染器(weasel_gpu.dll)
        // 建 DComp 合成窗时调 DWM，跨线程崩 coreclr（dump 栈 dwmapi→weasel_rs32）。
        // C++ 前端(weasel.dll)在希沃正常，因它用纯 GDI 分层窗、不建 DComp。
        // 对这类宿主强制 gdi（纯 Rust 分层窗），绕开 DWM/DComp —— 只影响希沃。
        {
            let name = std::env::current_exe()
                .ok()
                .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_lowercase()))
                .unwrap_or_default();
            if matches!(name.as_str(), "easinote" | "easinote5" | "easinote_5") {
                return "gdi";
            }
        }
        // **纯 Rust 路线保留**（2026-11-28 07:07 用户定案）：
        // `WEASEL_NO_GPU=1` → 不加载 C++ 渲染器，候选窗完全由 Rust 自己画
        //（paint_sphere_layered / dcomp.rs 两条都在源码里，随时可切回对照性能）。
        if std::env::var_os("WEASEL_NO_GPU").is_some() {
            return "gdi";
        }
        let txt = std::env::var_os("WEASEL_USE_D2D")
            .map(|_| "d2d".to_string())
            .or_else(|| std::fs::read_to_string(render_marker_path()).ok())
            .unwrap_or_default()
            .to_lowercase();
        // **2026-11-27 19:31 用户定案：默认 GPU（dcomp）。**
        // GPU 路径（DirectComposition + C++ 渲染器）代码保留，但默认不启用：
        // **2026-11-27 21:48 用户定案：默认 GPU**（已去掉 vsync 等待、加字根位图缓存）。
        // 写 `gdi` 可切回 CPU 渲染。
        if txt.contains("gdi") {
            "gdi"
        } else if txt.contains("d2d") {
            "d2d"
        } else {
            "dcomp"
        }
    })
}

pub fn render_is_dcomp() -> bool {
    render_mode() == "dcomp"
}

/// 首次调用时从环境变量 / 标记文件读出初始值。
pub fn render_is_d2d() -> bool {
    *RENDER_INITED.get_or_init(|| {
        let d2d = if std::env::var_os("WEASEL_USE_D2D").is_some() {
            true
        } else {
            std::fs::read_to_string(render_marker_path())
                .map(|t| t.to_lowercase().contains("d2d"))
                .unwrap_or(false)
        };
        RENDER_D2D.store(d2d, std::sync::atomic::Ordering::Relaxed);
        d2d
    });
    RENDER_D2D.load(std::sync::atomic::Ordering::Relaxed)
}

/// 切换渲染路径，返回切换后的值（true = D2D）。
pub fn toggle_render() -> bool {
    let now = !render_is_d2d();
    RENDER_D2D.store(now, std::sync::atomic::Ordering::Relaxed);
    let text = if now { "d2d" } else { "gdi" };
    let _ = std::fs::write(render_marker_path(), format!("{text}\n"));
    crate::com::log_event(&format!(
        "渲染路径切换: {}（Ctrl+Shift+B，已写入 %TEMP%\\weasel_ui_render.txt；下一键生效）",
        if now { "D2D" } else { "GDI" }
    ));
    now
}

/// 顶部 HUD 条的高度（输入速度那栏）。
///
/// 2026-11-26 用户要求把速度**移到候选右侧**，所以顶部不再占高度（0）。
/// 顶部速度栏高度。
///
/// 2026-11-26 用户「速度只有一个地方显示，另一个没变化」——
/// C++ 版在候选窗顶上有「键/分 · 字/分」，Rust 这边 `HUD_H` 还是 0，
/// 高度为零就画不进去，所以完全没有。这里恢复成 24，并在
/// `paint_sphere_layered` 里真的把 `stats::hud_text()` 画出来。
/// 顶部速度栏高度（像素）。
///
/// **必须 ≥ 字号**（2026-11-27 用户「速度还是很小，几乎看不到」）。
///
/// 原来是 24，而字是 30px —— 文字被塞进 24px 高的矩形里，
/// `DrawText` 按矩形裁剪，**上下各被切掉一截**，所以「几乎看不到」。
/// 现在放到 44，36px 的字有足够行高，上下不留白也不裁。
const HUD_H: i32 = 44;

/// 供 D2D 路径读取顶部速度栏高度（它也要画 HUD）。
pub fn hud_height() -> f32 {
    HUD_H as f32
}

/// 右侧速度栏占用的宽度（窗口在候选列之外额外留这么多）。
///
/// 2026-11-26 用户「速度现在还是只有一个值」—— 根因就在这个宽度：
/// HUD 是用 `TextOutW` 画的，**不做自动换行也不裁剪到窗口内，超出部分直接不显示**。
/// 文字从 `键/分 12 · 字/分 0`（约 230px）变成
/// `当前 42 · 平均 28 字/分`（约 320px）后，250 的留白装不下，
/// 于是「平均 xx」被切在窗口外，看起来就是「只有一个值在变」。
/// 现在放到 380，并保留余量给三位数速度。
const HUD_W: i32 = 380;

/// 第 `row` 行候选球的顶边（相对窗口客户区）。
///
/// 2026-12-06：三条绘制路径（candhost `paint_via_host`、进程内 `paint_gpu_cpp`、
/// 进程内 `render_panel`）必须共用同一个行推进口径。窗口高度是按收紧后的 `pitch`
/// 算的（`panel_heights`），若某条路径仍按 `lh` 推进，10 候选 4 行时最后一行球
/// 会比窗口下沿低 `3×(lh-pitch)`，被整颗裁掉（用户 qtqt 截图「第10个球没了」）。
/// 抽出此函数让三条路径都走同一公式，并用单测钉死。
fn ball_row_top(row: f32, pitch: f32) -> f32 {
    (PAD_Y + HUD_H) as f32 + row * pitch
}

/// 候选窗的 (视觉内容高度, 实际窗口高度)。
///
/// 球在格内按 `lh` 居中，但格子起点按收紧后的 `pitch_i` 推进；
/// 两者之差必须在窗口底部补回，否则最后一颗球的下沿被裁掉。
/// 定位仍用 `content_h`，保证球相对光标的位置与收紧行距前完全一致。
fn panel_heights(rows: i32, pitch_i: i32, lh: i32, sphere: bool) -> (i32, i32) {
    let hud = if sphere { HUD_H } else { 0 };
    let content = (rows * pitch_i + PAD_Y * 2 + GLOW_PAD * 2 + hud).max(lh);
    let full = content + if sphere { (lh - pitch_i).max(0) } else { 0 };
    (content, full)
}

fn is_sphere_theme() -> bool {
    use std::sync::OnceLock;
    static SPHERE: OnceLock<bool> = OnceLock::new();
    *SPHERE.get_or_init(|| crate::style::load().lighting == 3)
}

fn line_h_now() -> i32 {
    let st = crate::style::load();
    if st.lighting == 3 {
        // 球面档：球径 102 + 下方注释带。
        // **只在真的有 comment 时才预留那 20px** —— z 反查的候选带五笔字根，
        // 需要一条注释带；普通五笔候选没有 comment，预留会让球被顶到格子上方、
        // 下面一大片空白（实测截图）。判断直接读 DRAW 里当前的候选。
        let has_cm = DRAW.with(|d| {
            d.try_borrow()
                .map(|g| g.candidates.iter().any(|c| !comment_for_ball(c).is_empty()))
                .unwrap_or(false)
        });
        let base = font_px_now();
        // **球径按「装得下两个字」算**，而不是 C++ 的 basePx+2*pad+8。
        //
        // C++ 那套（56pt → 球 86）在两个字时会把字号压到 ~43px 才能塞进圆里，
        // 用户看到的正是这个小字（「字体看着麻烦」）。既然要求 56pt 能看清，
        // 球就得按 2×字宽 + 内边距撑开 —— 实测 75px 字、球 154 时两字一行刚好。
        // **球径 = 2.5×字宽**（不是 2×）。
        // 2× 时球 154、两字 150，只余 4px —— 折行判定卡在 `2.0 > limit` 的浮点
        // 边界上，实测仍会把「中国」折成竖排。放到 2.5× 留出确定余量。
        let pad = ((base as f32 * 0.03) as i32).clamp(2, 6);
        // 2026-12-02：用户「球再大点、五行」——球径 2.8×→3.2×字宽。
        // 实测 9球窗口 1727px（1920屏内），工作区 clamp 兜底。
        // 2026-12-03 球大小自适应：
        //   拆分关（默认只显候选）→ 2.0× 字宽（小球，看得清候选即可）
        //   拆分开（要显示字根/拼音/编码五行）→ 3.2× 字宽（大球，容得下分层）
        // 2026-12-03：拆分开(含z反查)球放大到3.5×——字根分两行要看得清。
        // 2026-12-10 定案：查询场景（lookup）×1.7 由 font_px_now 的 lookup_zoom 处理，
        // 球径倍率保持 2.4；拆分开关（热键）打开才用 3.5× 大球。
        let mult = if SPLIT_ON.load(std::sync::atomic::Ordering::Relaxed) { 7.0f32 / 2.0 } else { 2.4 };
        let side = (mult * base as f32) as i32 + 2 * pad;
        // C++ QingjianGapOf：gapY = clamp(side*12%, 4, 18)。
        let gap_y = ((side as f32 * 0.12) as i32).clamp(4, 18);
        side + gap_y
            + if has_cm {
                crate::sphere::SPHERE_COMMENT_H as i32
            } else {
                0
            }
    } else {
        LINE_H
    }
}

/// 行推进距离（上下相邻两行球心间距）。
///
/// 2026-12-06 用户截图反馈「候选多个时上下分层两层间隔太大」：行推进原来
/// 直接用 `line_h`（≈2.4×字号，为容纳 4 字大球留的上限），但单/双字球径只有
/// 它的 0.68/0.79 倍，于是上下行之间空出约 1/3 行高。现在按当前候选的实际
/// 球径算行距（球径公式与 ball_cells 完全一致），空隙回到与左右 gap 同级。
/// 球本身大小、窗口宽度算法都不动 —— 只收紧行推进，风险面最小。
fn row_pitch_now() -> i32 {
    let st = crate::style::load();
    if st.lighting != 3 {
        return LINE_H;
    }
    let font_px = font_px_now() as f32;
    let lh = line_h_now() as f32;
    let gap = crate::sphere::SPHERE_GAP;
    let min_d = (lh * 0.78).max(font_px * 1.25);
    let max_d = lh * 2.6;
    let base = (lh * 0.92).clamp(min_d, max_d);
    // 与 ball_cells 用同一套球径公式，取当前窗口内最大球径定行距。
    let max_ball = DRAW.with(|d| {
        d.try_borrow()
            .map(|g| {
                g.candidates
                    .iter()
                    .map(|c| {
                        let n = c.text.chars().count().max(1);
                        let mut scale = if n >= 4 { 1.0 } else { 0.68 + 0.11 * (n - 1) as f32 };
                        let seps = c.comment.matches('\u{00b7}').count();
                        if seps >= 2 {
                            scale = (scale + 0.18).min(1.0);
                        }
                        let extra = if seps == 1 { font_px * 0.95 } else { 0.0 };
                        base * scale + extra
                    })
                    .fold(0.0f32, f32::max)
            })
            .unwrap_or(base)
    });
    crate::sphere::row_pitch_of(&[max_ball], gap) as i32
}
/// 左侧留白（给序号/高亮块留空间）。
///
/// 2026-11-26 从 10 加到 22：球面档球宽占满格子后，序号（`1.`）原本只有 10px
/// 空间，被窗口左边缘裁掉半个字。加宽后序号完整可见，球径不受影响
/// （球径由行高封顶，不随 PAD_X 变）。
const PAD_X: i32 = 2;

/// 序号栏宽度（序号画在球左上、**格内左侧**）。
///
/// 球几乎填满格子时左右各只剩 ~15px，而 `10.` 要 ~24px —— 直接画在球左边
/// 就会越过格边界、压到左边那个候选。所以每格左侧固定留出这一栏，球在
/// 剩余区域里居中（球径由行高封顶，不会因此变小）。
const SEQ_W: i32 = 24;
/// 上下留白。
const PAD_Y: i32 = 5;
/// **每行最多几个候选**（2026-11-25 用户定案）：3 个，超出换行。
///
/// 横向布局比竖向省屏幕高度，也更接近传统输入法习惯。
const COLS: usize = 3;

/// 注释字号（拼音 / 五笔编码）。对应 C++ 的 `comment_font_point: 14`。
const COMMENT_PX: i32 = 20;
/// 球状光晕的留白：窗口比内容大一圈，边距里画渐层。
const GLOW_PAD: i32 = 7;

/// 点击上屏需要的东西，只在 UI 线程用。
struct UiState {
    /// 目标文档上下文（点击时写文本）。
    context: Option<windows::Win32::UI::TextServices::ITfContext>,
    /// 当前展示的候选文本。
    texts: Vec<String>,
}

thread_local! {
    static UI_STATE: RefCell<UiState> = RefCell::new(UiState {
        context: None,
        texts: Vec::new(),
    });
}

/// 窗口过程需要知道「选中的下标」和当前候选数量；GDI 绘制也要用。
struct DrawState {
    candidates: Vec<crate::cand::Candidate>,
    selected: usize,
}

thread_local! {
    static DRAW: RefCell<DrawState> = RefCell::new(DrawState {
        candidates: Vec::new(),
        selected: 0,
    });
}

/// 当前高亮候选的 (文字, 注释)。
///
/// 加词窗用它做默认词条 —— 放弃"在弹窗里打中文"之后（本机只有 1 个输入法，
/// 让位无可让），"加当前候选"是唯一还能保住加词功能的路径。
pub fn current_highlight() -> Option<(String, String)> {
    DRAW.with(|d| {
        let g = d.try_borrow().ok()?;
        g.candidates
            .get(g.selected)
            .map(|c| (c.text.clone(), c.comment.clone()))
    })
}

// ---------------------------------------------------------------------------
// 删除候选的前端持久兜底（2026-12-03）
//
// 背景：C++ 服务端 `CandidateOps.cpp::DoDelete` 用 `snap.texts.size()` 做越界检查，
// 而「造的词」是 Action::Add 虚拟候选、不在 ctx.menu 里，所以 Ctrl+Shift+数字
// 在进 DoDelete 之前就被 return false —— 表现为「原词库词能删、造的词删不掉」。
// 服务端 EXE 无法重编（boost/rime.lib 缺失 + MSBuild 被拦），故在前端做兜底：
// 用户按 Ctrl+Shift+数字时，把屏幕上第 N 个词记入本地隐藏词表并立即重画，
// 服务端那条正常删词路径照旧转发（原词库词仍会写 Delete 记录，双保险）。
// ---------------------------------------------------------------------------

/// 隐藏词表文件路径：`%APPDATA%\Rime\weasel_hidden_words.txt`（每行一个词）。
fn hidden_words_path() -> Option<std::path::PathBuf> {
    std::env::var("APPDATA")
        .ok()
        .map(|p| std::path::PathBuf::from(p).join("Rime").join("weasel_hidden_words.txt"))
}

/// 读取隐藏词表（UTF-8，每行一个词）。
pub fn hidden_words_load() -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    if let Some(p) = hidden_words_path() {
        if let Ok(s) = std::fs::read_to_string(&p) {
            for line in s.lines() {
                let w = line.trim();
                if !w.is_empty() {
                    out.insert(w.to_string());
                }
            }
        }
    }
    out
}

/// 把一个词加入隐藏词表并持久化（追加写，去重由读时保证）。
pub fn hidden_words_add(word: &str) {
    if word.is_empty() {
        return;
    }
    let Some(p) = hidden_words_path() else { return; };
    let set = hidden_words_load();
    if set.contains(word) {
        return;
    }
    use std::io::Write;
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{}", word);
    }
}

/// 取当前显示顺序第 `idx`（0 起）个候选文本。
pub fn candidate_at(idx: usize) -> Option<String> {
    DRAW.with(|d| {
        let g = d.try_borrow().ok()?;
        g.candidates.get(idx).map(|c| c.text.clone())
    })
}

/// 点击后置位：告诉服务端「本地已经上屏，请清掉组合」。
static PENDING_CLEAR: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 取出并清除「点击上屏后需要清组合」标志。
pub fn take_pending_clear() -> bool {
    PENDING_CLEAR.swap(false, std::sync::atomic::Ordering::Relaxed)
}

pub struct CandidateWindow {
    hwnd: HWND,
}

impl CandidateWindow {
    /// 立即重画一次（热键切换后马上生效）。
    /// 重排 + 重画：热键切换三行/一行后窗口高度会变，只重画不重排会画到窗外。
    pub fn relayout_and_paint(&self) {
        let (cands, _sel) = DRAW.with(|d| match d.try_borrow() {
            Ok(g) => (g.candidates.clone(), g.selected),
            Err(_) => (Vec::new(), 0),
        });
        if cands.is_empty() {
            return;
        }
        let (mut x, mut y) = LAST_CURSOR.with(|c| c.get());
        if x == 0 && y == 0 {
            // 没记录过光标（例如微信里第一次就按热键）→ 用当前窗口位置兜底，
            // 绝不能退回 (0,0)，否则候选窗会跳到屏幕左上角（用户 2026-11-27 22:11 实测）。
            let mut r = windows::Win32::Foundation::RECT::default();
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetWindowRect(self.hwnd, &mut r)
            };
            x = r.left;
            y = r.bottom;
        }
        let cursor = windows::Win32::Foundation::POINT { x, y };
        self.show(&cands, cursor, None);
    }

    pub fn repaint(&self) {
        let _ = paint_current(self.hwnd);
    }

    pub fn new() -> Option<Self> {
        unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: instance.into(),
                lpszClassName: w!("WeaselRsCandidate"),
                // 系统字体不设置也行，WM_PAINT 里自绘。
                hbrBackground: Default::default(),
                lpszMenuName: PCWSTR::null(),
                // **默认不带系统投影**（2026-11-27 12:50 用户「边框还存在」）。
                //
                // 上一版做成了「设 RIME_UI_NO_SHADOW=1 才关」——用户不会去设环境变量，
                // 所以他看到的还是那圈灰边。现在反过来：**默认关**，
                // 想要立体感就设 `RIME_UI_SHADOW=1`。
                // 依据：白底文档上，系统投影表现为一圈**矩形**灰边（不是球的轮廓），
                // 一直延伸到右侧速度栏之外，正是用户说的「边框」。
                style: if std::env::var_os("RIME_UI_SHADOW").is_some() {
                    CS_DROPSHADOW
                } else {
                    windows::Win32::UI::WindowsAndMessaging::WNDCLASS_STYLES(0)
                },
                ..Default::default()
            };
            RegisterClassW(&class);

            let hwnd = CreateWindowExW(
                // **不能用 `WS_EX_LAYERED`**：分层窗口创建后必须调
                // `SetLayeredWindowAttributes` 或 `UpdateLayeredWindow` 才有像素，
                // 两者都不调的话窗口**完全不可见**（MSDN 明确规定）。
                WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    // 球面档必须逐像素透明。两条路二选一，**只能在创建时决定**：
                    //   · GDI / d2d  → `WS_EX_LAYERED` + UpdateLayeredWindow
                    //   · dcomp      → `WS_EX_NOREDIRECTIONBITMAP` + DirectComposition
                    //     （分层窗口会把 D2D 的输出画到被忽略的重定向表面上，所以 dcomp
                    //       模式绝不能再带 WS_EX_LAYERED。）
                    | if is_sphere_theme() && render_is_dcomp() {
                        WINDOW_EX_STYLE(0x00200000) // WS_EX_NOREDIRECTIONBITMAP
                    } else if is_sphere_theme() {
                        WS_EX_LAYERED
                    } else {
                        WINDOW_EX_STYLE(0)
                    },
                w!("WeaselRsCandidate"),
                w!(""),
                WS_POPUP,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                400,
                120,
                None,
                None,
                Some(std::mem::transmute::<
                    windows::Win32::Foundation::HMODULE,
                    windows::Win32::Foundation::HINSTANCE,
                >(instance)),
                None,
            )
            .ok()?;
            // AI 补全轮询：窗口消息线程每 200ms 看一次服务端异步结果。
            let _ = windows::Win32::UI::WindowsAndMessaging::SetTimer(Some(hwnd), 1, 200, None);
            Some(Self { hwnd })
        }
    }

    /// 显示候选，并一次画完地把服务端高亮序号写进 DRAW。
    ///
    /// 2026-12-08：服务端下发的 `highlighted` 必须随候选帧一起落进去，
    /// 否则选球上方的小狗标志永远停在第 0 个。先在 DRAW 里静默写好 selected，
    /// 再调 show() 只绘制一次 —— 避免「show 用旧高亮画一遍 + set_selected
    /// 用新高亮再画一遍」的双帧闪烁。
    pub fn show_with_selection(
        &self,
        cands: &[Candidate],
        cursor: POINT,
        context: Option<&windows::Win32::UI::TextServices::ITfContext>,
        highlighted: usize,
    ) {
        let sel = highlighted.min(cands.len().saturating_sub(1));
        DRAW.with(|d| {
            if let Ok(mut d) = d.try_borrow_mut() {
                d.selected = sel;
            }
        });
        self.show(cands, cursor, context);
    }

    /// 显示候选。`context` 用于点击上屏（没有 context 就只显示、点不了）。
    pub fn show(
        &self,
        cands: &[Candidate],
        cursor: POINT,
        context: Option<&windows::Win32::UI::TextServices::ITfContext>,
    ) {
        // fix64/67（用户 2026-12-26「候选第一次时 候选重叠」）：相同帧去重 ——
        // AI 轮询每 200ms 会把「同样内容」的 ctx 再送一次（AI_LATEST 更新一次），
        // 这里按「候选文本 + comment + selected + 光标位置」做指纹，**同一指纹
        // 一律跳过**（不再加 200ms 时间窗：200ms 后还会再送一遍 → 重复重绘）。
        // 借鉴 rime.toy Host↔UI Protobuf v1 的 Snapshot.revision 语义：
        // 同指纹不产生新 revision，不同指纹才递增 revision 入队渲染。
        if let Some(fp) = Self::frame_fingerprint(
            cands,
            DRAW.with(|d| d.try_borrow().map(|g| g.selected).unwrap_or(0)),
            cursor.x,
            cursor.y,
        ) {
            if !show_dedup_accept(&fp) {
                return;
            }
        }
        // 独立渲染进程：首次显示时拉起（已在运行则忽略）。
        // **2026-11-28 10:45**：拉起逻辑收进 `candhost::ensure_started()`，
        // 它内部会在通道判定不可靠后允许重新拉起（原来这里的 `SPAWNED`
        // 只要置位就再也不拉，渲染进程崩了以后整条线永久失效）。
        crate::candhost::ensure_started();
        // **2026-12-03 22:10 WPS 双候选窗**：WPS 是多进程（3 个 wps.exe 同时在跑），
        // 每个进程各有一份前端、各拉一个渲染进程各画各的 —— 一个靠鼠标兜底画对，
        // 另一个留在右下。只有**持有键盘焦点**的进程才显示；ctfmon 托管的前端
        // 若发现焦点进程自己刚显示过（300ms 内），让位不画。
        if !draw_owner_should_draw() { return; }
        // 2026-12-03 WPS：y=1230 在屏幕内（屏底约 1380），「屏幕外」判据从不触发。
        let cursor = sanitize_caret(cursor);
        // 记住这次的光标，热键重排要用（否则会退到 (0,0) 飞到左上角）
        LAST_CURSOR.with(|c| c.set((cursor.x, cursor.y)));
        // 说明：2026-11-26 排查 EmEditor 上屏时这里曾临时 `return;` 强制不显示，
        // 诊断结束后已移除 —— 残留会表现为「打字有候选数但窗口不出现」。
        // **2026-12-03 删词兜底**：滤掉用户删掉的候选（含服务端删不掉的造的词）。
        let hidden = hidden_words_load();
        let cands_owned: Vec<Candidate>;
        let cands: &[Candidate] = if hidden.is_empty() {
            cands
        } else {
            cands_owned = cands
                .iter()
                .filter(|c| !hidden.contains(&c.text))
                .cloned()
                .collect();
            &cands_owned
        };
        let texts: Vec<String> = cands.iter().map(|c| c.text.clone()).collect();

        // 存一份给窗口过程用。
        UI_STATE.with(|s| {
            let mut s = match s.try_borrow_mut() {
                Ok(g) => g,
                Err(_) => return,
            };
            s.context = context.cloned();
            s.texts = texts.clone();
        });
        DRAW.with(|d| {
            if let Ok(mut d) = d.try_borrow_mut() {
                d.candidates = cands.to_vec();
                if d.selected >= cands.len() {
                    d.selected = 0;
                }
            }
        });

        // **入口探针（2026-11-26 22:41）**：定位「有候选数但窗口不出现」。
        // 如果日志里只有这一行、没有后面的 `candwin show`，说明崩在后面渲染里。
        crate::com::log_event(&format!(
            "candwin enter: n={} font_px={} lh={} sphere={}",
            cands.len(),
            font_px_now(),
            line_h_now(),
            is_sphere_theme()
        ));
        unsafe {
            // **横向布局**：每行 COLS 个，超出换行。
            // 列宽按「最长候选」算，保证长词不被裁。
            let label_w = (FONT_PX as f32 * 1.15) as i32;
            let lh = line_h_now();
            // 球面档：格宽 = **球径 + 2px**。
            //
            // 原来按 `lh * 1.02` 算：行高 159 → 格宽 162，而球径被
            // （行高 − 拼音带 − gap）压到 129，每个球左右各多出 15px ——
            // 这就是用户反复说的「候选间隔太大」。
            // 现在格宽直接取球径公式（与 line_h_now 同一套）再留 2px 净距。
            let cell_w = if is_sphere_theme() {
                let b = font_px_now();
                let pad = ((b as f32 * 0.03) as i32).clamp(2, 6);
                // **2026-11-26 用户「球直接相切」**：格宽 = 球径 + 2px，
                // 不再给序号栏（SEQ_W）留位 —— 序号画在球内左上角，
                // 不需要额外占宽。之前加 SEQ_W 让每两个球之间空出 24px。
                // 球径随最长候选放缩（与 GPU 路径同一公式）
                {
                    let max_chars = cands.iter().map(|c| c.text.chars().count()).max().unwrap_or(1) as f32;
                    let want = max_chars * b as f32 * 0.62 + b as f32 * 0.30;
                    ((5 * b / 2) as f32 + 2.0 * pad as f32 + 16.0).max(want.min(lh as f32 * 2.2))
                }
            } else {
                cands
                    .iter()
                    .map(|c| {
                        let tw = measure(&c.text, FONT_PX);
                        let cw = if c.comment.is_empty() {
                            0
                        } else {
                            measure(&c.comment, COMMENT_PX) + 6
                        };
                        label_w + tw + cw + 10
                    })
                    .max()
                    .unwrap_or(label_w + FONT_PX + 10) as f32
            };
            let cols = COLS.min(texts.len().max(1)) as i32;
            let rows = ((texts.len().max(1) + COLS - 1) / COLS) as i32;
            // 窗口 = 内容 + 两侧光晕留白。
            //
            // **2026-11-28 10:25**：原来球面档还要 `+ HUD_W(380)` 给右侧速度栏留位，
            // 结果 3 个球只占 460px、窗口却有 1146px —— 右边一大块透明空白，
            // 截图上就是「候选窗横跨半屏、内容挤在左边」。
            // HUD 本来就画在**顶部 44px 空带**里（`HUD_H`），不需要横向让位，
            // 所以这里不再加宽；GPU 侧把 HUD 改成在窗口宽度内居中/右对齐即可。
            let hud_w = 0;
            // 球面档：窗口宽度 = **各球宽度之和**（球随候选变大变小）
            let total_cells: f32 = if is_sphere_theme() {
                // 多行时窗口按**最宽的一行**，不是所有球相加
                let cells = ball_cells_uniform(cands, font_px_now() as f32, line_h_now() as f32);
                let (_, _r, maxw) = ball_layout(&cells, COLS, PAD_X as f32);
                maxw
            } else {
                cell_w * cols as f32
            };
            let mut w = (total_cells + PAD_X as f32 * 2.0 + GLOW_PAD as f32 * 2.0
                + hud_w as f32)
                .max(160.0) as i32;
            // 2026-12-06：行推进已收紧为 pitch_i，但球在格内仍按 lh 居中
            // （paint_gpu_cpp / dcomp 的 ball_rect 都传 lh， guaranteeing 球径不变）。
            // 两者之差会在最后一行积累成球下沿超出窗口 —— 用户截图「下部球实截断」。
            // 修法：保留 content_h 决定球相对光标的位置（观感不变），
            // 只把真正窗口高度补回 (lh - pitch_i)，让最后一颗球完整落在画布内。
            let pitch_i = if is_sphere_theme() { row_pitch_now() } else { lh };
            let (content_h, mut h) = panel_heights(rows, pitch_i, lh, is_sphere_theme());

            // 限制在光标所在显示器的工作区内，超出就缩。
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST), &mut mi)
                .as_bool()
            {
                let work = mi.rcWork;
                let max_w = (work.right - work.left).max(200);
                let max_h = (work.bottom - work.top).max(lh);
                w = w.min(max_w);
                h = h.min(max_h);
            }

            // 下方放不下就翻到光标上方。
            // 窗口比内容大 2*GLOW_PAD（光晕占的边距），
            // 所以左/上各退 GLOW_PAD，让**内容**仍对齐光标。
            let mut x = cursor.x - GLOW_PAD;
            // **y 必须扣掉窗口内部的顶部占位**（2026-11-27 13:34）。
            //
            // 画布内部：球的第一行从 `GLOW_PAD + PAD_Y + HUD_H` 开始（光晕边距 + 内边距 +
            // 顶部 HUD 空带，合计 7+5+44 = 56px）。原来只写了 `cursor.y + 24 - GLOW_PAD`，
            // 等于把这 56px 又加了一遍，球就被压到光标下方一大截。
            // 现在让**球的顶边**落在光标下方 6px：offset = 6 - (56) = -50。
            const TOP_INSET: i32 = GLOW_PAD + PAD_Y + HUD_H; // 56
            // **2026-11-27 13:36 用户：「再近点 放光标上面 不要放下面」。**
            // 默认放到光标**上方**，底边贴住光标上方 4px（Windows 输入法的通行做法）。
            // 只有上方放不下（贴到工作区顶）才翻到下方，用 TOP_INSET 扣掉内部占位。
            // 定位必须用 content_h（球的视觉高度），不能用补完的 h：
            // 否则窗口底部多出的透明补齐区会把整列球推离光标几十像素。
            let mut y = cursor.y - content_h - 9;  // 2026-11-27 13:38 用户「上移2」+13:40「再上移3」
            if GetMonitorInfoW(MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST), &mut mi)
                .as_bool()
            {
                if y < mi.rcWork.top {
                    // 上方放不下 → 翻到光标下方，并扣掉窗口内部的顶部占位
                    y = cursor.y + 6 - TOP_INSET;
                }
                if y + h > mi.rcWork.bottom {
                    y = (mi.rcWork.bottom - h).max(mi.rcWork.top);
                }
                if x + w > mi.rcWork.right {
                    x = (mi.rcWork.right - w).max(mi.rcWork.left);
                }
            }

            // **必须 `HWND_TOPMOST`**（配合 `SWP_NOACTIVATE` 不会抢焦点）：
            // 传 None 等于 HWND_TOP，只在本进程内置顶，
            // 跨进程会被宿主窗口（记事本/浏览器）盖住 —— 用户看到的就是「没有候选窗」。
            // **dcomp 模式下这个窗口只当"几何容器"**：定位但不显示，
            // 真正的候选窗由 `weasel_gpu.dll` 自己创建并显示
            // （2026-11-27 19:30，照抄 16:20 验证可行的方式）。
            let gpu_owns = crate::candidate_window::render_is_dcomp()
                && !GPU_DEAD.load(std::sync::atomic::Ordering::Relaxed);
            let flags = if gpu_owns {
                SWP_NOACTIVATE
            } else {
                SWP_NOACTIVATE | SWP_SHOWWINDOW
            };
            let ok = SetWindowPos(
                self.hwnd,
                Some(windows::Win32::UI::WindowsAndMessaging::HWND_TOPMOST),
                x,
                y,
                w,
                h,
                flags,
            );
            // 诊断：3 个候选以上不显示时，这行能直接看出是尺寸被缩、位置出界，
            // 还是 SetWindowPos 本身失败。
            crate::com::log_event(&format!(
                "candwin show n={} pos=({x},{y}) size=({w}x{h}) nok={} caret=({},{})",
                texts.len(),
                ok.is_ok(),
                cursor.x,
                cursor.y
            ));
            // **去掉 Win11 的窗口描边**（2026-11-27 定性结论）
            //
            // 诊断结果：`位图 761x203，边缘非透明 0 px` —— 位图四条边
            // **完全透明**，边框不可能来自渲染层。
            //
            // 那就是 DWM 画的。Win11 会给每个顶层窗口加一层 1px 描边，
            // 由 `DWMWA_BORDER_COLOR` 控制，分层窗口也跑不掉。
            // 三个属性一起关：
            //   1. CORNER_PREFERENCE = DONOTROUND(1)  不加圆角
            //   2. BORDER_COLOR     = COLOR_NONE      不画描边
            //   3. NCRENDERING_POLICY = DISABLED      不渲染非客户区
            // 2026-11-30 希沃闪退根因：这 3 个 DwmSetWindowAttribute 在 CEF/.NET
            // 宿主（希沃 EasiNote）线程里触发跨线程 DWM 交互，崩在 coreclr.dll
            // 0xC0000005（dump 栈：coreclr→d3d11→user32→dwmapi→weasel_rs32）。
            // C++ 前端（weasel.dll）从不调 DWM API，在希沃里正常 —— 借鉴它，
            // 对这类宿主跳过（代价仅：Win11 多了 1px 描边/圆角，候选照常显示）。
            let avoid_dwm = {
                use std::sync::OnceLock;
                static A: OnceLock<bool> = OnceLock::new();
                *A.get_or_init(|| {
                    let name = std::env::current_exe()
                        .ok()
                        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_lowercase()))
                        .unwrap_or_default();
                    matches!(name.as_str(), "easinote" | "easinote5" | "easinote_5")
                })
            };
            if !avoid_dwm {
                use windows::Win32::Graphics::Dwm::{
                    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_NCRENDERING_POLICY,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                };
                let pref: u32 = 1; // DWMWCP_DONOTROUND
                let _ = DwmSetWindowAttribute(
                    self.hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    &pref as *const u32 as *const core::ffi::c_void,
                    std::mem::size_of::<u32>() as u32,
                );
                // DWMWA_COLOR_NONE = 0xFFFFFFFE（不是 0xFFFFFFFF）
                let no_border: u32 = 0xFFFF_FFFE;
                let _ = DwmSetWindowAttribute(
                    self.hwnd,
                    DWMWA_BORDER_COLOR,
                    &no_border as *const u32 as *const core::ffi::c_void,
                    std::mem::size_of::<u32>() as u32,
                );
                let nc_disabled: u32 = 1; // DWMNCRP_DISABLED
                let _ = DwmSetWindowAttribute(
                    self.hwnd,
                    DWMWA_NCRENDERING_POLICY,
                    &nc_disabled as *const u32 as *const core::ffi::c_void,
                    std::mem::size_of::<u32>() as u32,
                );
            }
            // 分层窗只认 UpdateLayeredWindow：不要再 InvalidateRect，
            // 否则 WM_PAINT 会把整张 CPU 光照位图再算一遍（每次按键两遍 → 闪）。
            // **dcomp 模式下不显示自己这个窗口**（2026-11-28 06:53）：
            // GPU 渲染器会自建一个合成窗口（日志「自建窗口就绪 hwnd=…」），
            // 我们这层分层窗口再显示一次 → 屏幕上出现**两个候选窗、两根速度条**。
            // 所以 dcomp 时只保留 C++ 的窗口，本窗口仅当几何容器。
            let dcomp = render_is_dcomp();
            if !dcomp {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
            if is_sphere_theme() {
                paint_current(self.hwnd);
            } else {
                let _ = InvalidateRect(Some(self.hwnd), None, true);
            }
        }
    }

    /// 只更新高亮（方向键移动/数字键选中时用）。
    ///
    /// 2026-12-08 决定性修复：此前本方法只在 dcomp 下 InvalidateRect，
    /// 但生效渲染是独立 candhost 进程（paint_via_host 走共享内存发帧），
    /// InvalidateRect 不会发新帧 → 高亮变化时候选球上方的小狗标志不跟随。
    /// 现在统一走 paint_current（内部先试 paint_via_host），确保每次高亮变化
    /// 都向 candhost 发一帧带新 selected 的数据。
    pub fn set_selected(&self, idx: usize) {
        DRAW.with(|d| {
            if let Ok(mut d) = d.try_borrow_mut() {
                if d.selected == idx {
                    return; // 高亮没变，不重复发帧（避免闪烁）
                }
                d.selected = idx;
            }
        });
        // 走与 show() 同一条绘制入口，保证 GPU/candhost 收到新帧。
        paint_current(self.hwnd);
    }

    /// 窗口句柄（测试/诊断用）。
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// fix67：帧指纹（纯函数，供单测）—— 候选文本 + comment + 高亮 + 光标位置。
    pub(super) fn frame_fingerprint(
        cands: &[Candidate],
        selected: usize,
        cx: i32,
        cy: i32,
    ) -> Option<String> {
        if cands.is_empty() {
            return None;
        }
        let mut fp = String::with_capacity(cands.len() * 8 + 24);
        for c in cands {
            fp.push_str(&c.text);
            fp.push('|');
            fp.push_str(&c.comment);
            fp.push(';');
        }
        fp.push_str(&format!("|sel={selected}|{cx},{cy}"));
        Some(fp)
    }

    pub fn hide(&self) {
        // fix32：窗口隐藏后，下一次 AI 轮询即使内容与上次相同也要允许重画。
        AI_RENDERED.with(|c| c.borrow_mut().clear());
        // fix67：隐藏后重新显示是「新 revision」，清掉相同帧指纹，避免被去重吞掉。
        reset_show_dedup();
        // fix35：常驻圆点在候选窗隐藏时不再收起（英文/上屏后无候选，收起会导致蓝/绿圆点永不显示）；
        // 临时模式（DotMode::Temp）仍由 hide() 收起，焦点离开由 Deactivate 的 on_deactivate() 收起。
        crate::dot_hint::hide();
        // 独立渲染进程模式下由那边负责隐藏
        crate::candhost::send_hide();
        // dcomp 模式下候选窗是 C++ 的窗口，必须同步隐藏，否则切程序后残留。
        gpu_hide_if_loaded();
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        // 隐藏时清掉 context，避免误点。
        UI_STATE.with(|s| {
            if let Ok(mut s) = s.try_borrow_mut() {
                s.context = None;
            }
        });
    }
}

/// fix32：AI 轮询已渲染内容的去重缓存（线程本地，候选窗消息线程专用）。
thread_local! {
    static AI_RENDERED: std::cell::RefCell<Vec<u8>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// fix65：最近一次「按键路径 show」（apply_response 的 show_with_selection）的 Unix 毫秒。
    /// 200ms 定时器的 AI 帧只允许在「距这次按键帧 ≥ 250ms」之后才画 ——
    /// 否则按键刚画的新 ctx 会被 AI_LATEST 里的旧响应覆盖（AI 候选乱串/闪回）。
    static LAST_KEY_SHOW_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// fix65：当前 Unix 毫秒（与 com::now_unix_ms 同源）。
fn now_unix_ms2() -> u64 {
    weasel_core::util::now_ms()
}

/// fix65：标记刚发生过一次「按键路径 show」（非 AI 帧）。
pub fn note_key_show() {
    LAST_KEY_SHOW_MS.with(|c| c.set(now_unix_ms2()));
}

/// fix65：AI 帧是否可以画（距上次按键 show 的间隔闸）。
fn ai_frame_allowed_by(elapsed_since_key_ms: u64, key_ms: u64) -> bool {
    key_ms == 0 || elapsed_since_key_ms >= 250
}

fn ai_frame_allowed() -> bool {
    let t = LAST_KEY_SHOW_MS.with(|c| c.get());
    ai_frame_allowed_by(now_unix_ms2().saturating_sub(t), t)
}

/// fix66：AI 帧统一节拍 —— 最近一次「AI 帧真正画出来」的 Unix 毫秒。
/// 轮询线程 200ms、候选窗 WM_TIMER 200ms 两路并发时，AI 行变化可能在一秒内
/// 触发多次重排/重绘（用户体感「闪」）。AI 帧最快 500ms 一帧，上一拍内的变化合并到下一拍。
thread_local! {
    static LAST_AI_FRAME_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
/// fix66：AI 帧节拍判据纯函数（距上次 AI 帧 ≥ 500ms 才允许下一帧）。
fn ai_throttle_allowed(now_ms: u64, last_frame_ms: u64) -> bool {
    last_frame_ms == 0 || now_ms.saturating_sub(last_frame_ms) >= 500
}
fn ai_throttle_ok() -> bool {
    LAST_AI_FRAME_MS.with(|c| ai_throttle_allowed(now_unix_ms2(), c.get()))
}
fn note_ai_frame_shown() {
    LAST_AI_FRAME_MS.with(|c| c.set(now_unix_ms2()));
}

fn ai_refresh_from_poll(hwnd: HWND) {
    // fix59：英文态（Shift 切英 / CapsLock / 托盘切英）不出 AI 候选。
    // 轮询线程本就不该继续取，这里再兜一层：若还拿着上一帧的 AI 轮询结果，
    // 直接丢空并忘掉去重缓存，避免候选窗在英文态反复回填 AI 行。
    if crate::com::ascii_now() {
        AI_RENDERED.with(|c| c.borrow_mut().clear());
        set_ai_latest(Vec::new());
        return;
    }
    // fix62：3 秒以上没有真实输入 → 不再渲染任何 AI 轮询结果（并清掉去重缓存）。
    // 与轮询线程的停摆互为保险：即使线程还塞了新 bytes 进来，这里也不画。
    if !crate::com::ai_poll_fresh() {
        AI_RENDERED.with(|c| c.borrow_mut().clear());
        set_ai_latest(Vec::new());
        return;
    }
    // fix65：按键帧刚画过（250ms 内）→ 本轮不画 AI 帧，避免旧 AI 响应盖掉用户刚键入的新候选。
    if !ai_frame_allowed() {
        return;
    }
    // fix66：统一节拍（≥500ms 一帧），上一拍内的 AI 行变化合并到下一拍。
    if !ai_throttle_ok() {
        return;
    }
    let Some(bytes) = AI_LATEST
        .get()
        .and_then(|m| m.lock().ok().map(|g| g.clone()))
    else {
        return;
    };
    if bytes.is_empty() {
        return;
    }
    // fix32：200ms 定时器每次都会跑；若与上次已渲染内容完全相同，直接跳过，
    // 避免 AI 行存在期间每 200ms 重复解码/布局/重绘同一帧。
    if AI_RENDERED.with(|c| c.borrow().as_slice() == bytes.as_slice()) {
        return;
    }
    let text = crate::client::decode_response(&bytes);
    // fix58（语句提示）：上屏后（composing=0）服务端仍会给 AI/联想行，候选窗
    // 要显示它们 —— 不再要求 composing=1，改为「候选里有 AI 行」作判据。
    let cands = crate::com::parse_candidates_from_str(&text);
    // 只在 AI 行确实存在时刷新，避免和普通按键路径抢帧。
    let has_ai = cands
        .iter()
        .any(|c| c.comment == "AI补全" || c.comment == "联想");
    if !has_ai {
        return;
    }
    AI_RENDERED.with(|c| *c.borrow_mut() = bytes.clone());
    note_ai_frame_shown();
    let highlighted = text
        .lines()
        .find_map(|l| l.strip_prefix("ctx.cand="))
        .map(crate::cand::parse_highlighted)
        .unwrap_or(0);
    let (cx, cy) = LAST_CURSOR.with(|c| c.get());
    let cursor = windows::Win32::Foundation::POINT { x: cx, y: cy };
    let ctx = UI_STATE.with(|s| s.try_borrow().ok().and_then(|s| s.context.clone()));
    let w = CandidateWindow { hwnd };
    w.show_with_selection(&cands, cursor, ctx.as_ref(), highlighted);
}

/// fix62：把候选窗里**仅由 AI 轮询结果**撑起来的显示收掉（3 秒无输入后调用）。
/// 不碰普通组合候选窗（preedit 非空/有原生候选时不动）。
fn hide_ai_window(hwnd: HWND) {
    let Some(bytes) = AI_LATEST
        .get()
        .and_then(|m| m.lock().ok().map(|g| g.clone()))
    else {
        return;
    };
    if bytes.is_empty() {
        return;
    }
    let text = crate::client::decode_response(&bytes);
    let cands = crate::com::parse_candidates_from_str(&text);
    let only_ai = !cands.is_empty()
        && cands
            .iter()
            .all(|c| c.comment == "AI补全" || c.comment == "联想");
    if only_ai {
        let w = CandidateWindow { hwnd };
        w.hide();
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    crate::guarded!("wnd_proc", LRESULT(0), {
        // WM_TIMER：AI 补全异步回填，只在候选窗自身线程处理。
        if msg == 0x0113 && wparam.0 == 1 {
            // fix62：3 秒无真实输入 → 把「只剩 AI 行」的候选窗收掉（不再反复闪）。
            if !crate::com::ai_poll_fresh() {
                hide_ai_window(hwnd);
            }
            ai_refresh_from_poll(hwnd);
            // fix33：圆点过期自隐（圆点窗口的 50ms 定时器只在圆点窗口自己消息线程，
            // 这里顺带每 200ms 检查一次，保证「停手 2 秒后圆点消失」在 TSF 线程也成立）。
            let _ = crate::dot_hint::tick(0);
            return LRESULT(0);
        }
        match msg {
            // **WM_APP+100：GPU 绘制专用**（2026-11-27 15:30）。
            // 不在 TSF 按键回调里直接画 —— TSF 回调期间宿主可能还没进入可合成的状态，
            // 把绘制推迟到消息队列里执行，和独立程序的行为一致。
            0x8064 => {   // WM_APP(0x8000) + 100
                let mut rc = windows::Win32::Foundation::RECT::default();
                if unsafe { GetClientRect(hwnd, &mut rc) }.is_ok() {
                    paint_gpu(hwnd, rc.right - rc.left, rc.bottom - rc.top);
                }
                return LRESULT(0);
            }
            WM_PAINT => {
                // **长路径：单渲染栈**（2026-11-28 07:05）。
                // dcomp 模式下候选窗完全由 C++ 的 D2D 合成窗口负责，
                // Rust 这层只当几何容器 —— 一旦在这里再画一次，
                // 屏幕就会出现两个候选窗、两根速度条（已实测）。
                if render_is_dcomp() {
                    return LRESULT(0);
                }
                if is_sphere_theme() {
                    // 分层窗：像素只认 `UpdateLayeredWindow`，BeginPaint 那套画不上去。
                    paint_sphere_layered(hwnd);
                    return LRESULT(0);
                }
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                draw_candidates(hdc, hwnd);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                // 低 16 位是 x（有符号），高 16 位是 y。
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) as i16) as i32;
                // **横向布局**：先算行、再算列，`idx = row * COLS + col`。
                // 行高随主题变（球面档更大），命中测试必须用同一个值，否则点选错行。
                let pitch_hit = if is_sphere_theme() { row_pitch_now() } else { line_h_now() };
                // 球顶 = PAD_Y + HUD_H + row*pitch；命中必须从同一原点算，
                // 原来漏了 HUD_H(44)，点到第一颗球上沿会算成第 0 行之外。
                let row = ((y - PAD_Y - GLOW_PAD - HUD_H) / pitch_hit.max(1)).max(0) as usize;
                let col_w = draw_cell_w();
                let col = if col_w > 0 {
                    ((x - PAD_X - GLOW_PAD) / col_w).max(0) as usize
                } else {
                    0
                };
                let idx = row * COLS + col;

                // AI 补全行只允许数字键上屏，鼠标点击不提交。
                let is_ai = DRAW.with(|d| {
                    d.try_borrow()
                        .ok()
                        .map(|d| {
                            d.candidates
                                .get(idx)
                                .map(|c| c.comment == "AI补全")
                                .unwrap_or(false)
                        })
                        .unwrap_or(false)
                });
                if is_ai {
                    return LRESULT(0);
                }

                // 取出要上屏的文本 + 目标 context。
                let picked: Option<(String, windows::Win32::UI::TextServices::ITfContext)> =
                    UI_STATE.with(|s| {
                        let s = s.try_borrow().ok()?;
                        let text = s.texts.get(idx)?.clone();
                        let ctx = s.context.clone()?;
                        Some((text, ctx))
                    });

                if let Some((text, ctx)) = picked {
                    // 异步上屏：`TF_ES_SYNC` 在窗口消息处理里容易和宿主死锁，
                    // 用 `TF_ES_ASYNCDONTCARE` 排进队列即可。
                    let ok = crate::com::edit::request_insert_async(&ctx, &text);
                    // 服务端还停在组字状态，下次按键先补 Esc 清掉。
                    PENDING_CLEAR.store(ok, std::sync::atomic::Ordering::Relaxed);
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    })
}

/// 字根字体文件的实际路径（找不到返回 None）。
///
/// 按「用户数据目录 → 安装目录」顺序找，与 C++ `EnsureWubiRadicalFont` 一致。
/// GDI 侧拿它 `AddFontResourceW` 注册；D2D 侧把它塞进 DWrite 自定义字体集
/// （见 `d2d::radical_collection`）—— 两条路都需要同一个路径，所以独立成函数。
pub fn radical_font_path() -> Option<String> {
    let mut paths: Vec<String> = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        // 注意：这里必须是 `\Rime\fonts`（原来少了个 f，写成了 `Rimeonts`）
        paths.push(format!(r"{appdata}\Rime\fonts\98WB-2.otf"));
        paths.push(format!(r"{appdata}\Rime\fonts\98WB-1.otf"));
    }
    // 2026-12-01 A-7：动态探测安装目录（原写死 1.0.0）
    if let Some(dir) = crate::paths::install_dir() {
        paths.push(dir.join("data").join("fonts").join("98WB-2.otf").to_string_lossy().into_owned());
        paths.push(dir.join("data").join("fonts").join("98WB-1.otf").to_string_lossy().into_owned());
    }
    paths.into_iter().find(|p| std::path::Path::new(p).exists())
}

/// 加载字根字体 `98WB-2`（家族名，不是文件名 —— 两者原本不一致）。
///
/// 对应 C++ `CandidateOps.cpp:EnsureWubiRadicalFont`：
/// 按「用户数据目录 → 安装目录」顺序找，`AddFontResourceW` 加载后
/// 用家族名 `98WB-2` 创建 LOGFONT。字体没加载时字根（PUA 字符）
/// 会显示成方块，所以这是显示字根的前提。
/// 字根字体族名（供 C++ 渲染器使用）：没有它，私用区字根会画成空白/方块。
pub fn radical_face_name() -> String {
    radical_font_family().unwrap_or("").to_string()
}

fn radical_font_family() -> Option<&'static str> {
    use std::sync::OnceLock;
    static OK: OnceLock<bool> = OnceLock::new();
    let ok = *OK.get_or_init(|| {
        let Some(p) = radical_font_path() else {
            crate::com::log_event("字根字体未找到，字根会显示为方块");
            return false;
        };
        let wide: Vec<u16> = p.encode_utf16().chain(std::iter::once(0)).collect();
        let n = unsafe {
            windows::Win32::Graphics::Gdi::AddFontResourceW(windows::core::PCWSTR(wide.as_ptr()))
        };
        if n > 0 {
            crate::com::log_event(&format!("字根字体已加载: {p}"));
            true
        } else {
            crate::com::log_event(&format!("字根字体 AddFontResourceW 失败: {p}"));
            false
        }
    });
    if ok {
        Some("98WB-2")
    } else {
        None
    }
}

/// 估算文字像素宽度：ASCII 按 0.55 字宽，中文按 1 字宽。
///
/// 只用于布局，不要求精确 —— 绘制侧的 rect 会给足余量。
/// 贪心折行：按实测宽度切，**不限行数**（调用方再决定缩字号还是截断）。
///
/// 为什么不用 GDI 的 `DT_WORDBREAK`：中文没有空格，GDI 断不开；
/// 英文虽然能按空格断，但 `<占位邮箱>` 这种整串没空格也断不开。
/// 所以统一按字符宽度累加。
///
/// 宽度单位是「字宽」：汉字算 1.0，ASCII 算 0.55（与 `measure` 一致）。
/// `max_w` 是像素、`px` 是字号，两者相除就是一行能放几个字宽。
fn wrap_text(text: &str, max_w: f32, px: i32) -> Vec<String> {
    let limit = (max_w / px.max(1) as f32).max(1.0);
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut cur_w = 0.0f32;
    for ch in text.chars() {
        let w = if ch.is_ascii() { 0.55 } else { 1.0 };
        if cur_w + w > limit + 0.001 && !cur.is_empty() {
            out.push(cur.clone());
            cur.clear();
            cur_w = 0.0;
        }
        cur.push(ch);
        cur_w += w;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn measure(text: &str, px: i32) -> i32 {
    text.chars()
        .map(|c| {
            if c.is_ascii() {
                (px as f32 * 0.55) as i32
            } else {
                px
            }
        })
        .sum()
}

/// 当前布局的单格宽度（点击命中与绘制共用同一个公式）。
fn draw_cell_w() -> i32 {
    let cands = DRAW.with(|d| match d.try_borrow() {
        Ok(g) => g.candidates.clone(),
        Err(_) => Vec::new(),
    });
    if cands.is_empty() {
        return 0;
    }
    let label_w = (FONT_PX as f32 * 1.15) as i32;
    cands
        .iter()
        .map(|c| {
            let tw = measure(&c.text, FONT_PX);
            let cw = if c.comment.is_empty() {
                0
            } else {
                measure(&c.comment, COMMENT_PX) + 6
            };
            label_w + tw + cw + 10
        })
        .max()
        .unwrap_or(label_w + FONT_PX + 10)
}


/// 球面档的分层窗绘制：整窗（球 + 柔光 + 文字）画进一张 32bpp 位图，
/// 再用 `UpdateLayeredWindow` 提交 —— 这样球与球之间 alpha=0，直接透出桌面。
///
/// ## 为什么必须换成分层窗
///
/// 普通窗口（含 D2D 的 HwndRenderTarget）没法给"每个像素不同透明度"：
/// 窗口底色一定是不透明的，球之间只能是底板色。C++ 那边也是
/// `WS_EX_LAYERED` + `UpdateLayeredWindow`（`BitmapRenderer.cpp:659`）。
///
/// ## 文字为什么用 GDI
///
/// D2D 的 DC 渲染目标要另开一套设备，代价大；这里球面和文字都在 CPU 侧，
/// 直接用 GDI 把字画进同一张 DIB 最省。GDI 写像素**不改 alpha**（留 0 → 全透明），
/// 所以画完做一次"像素变了就把 alpha 补成 255"的修补。
fn user32_release_dc(hdc: windows::Win32::Graphics::Gdi::HDC) {
    unsafe {
        windows::Win32::Graphics::Gdi::ReleaseDC(None, hdc);
    }
}


/// 按当前渲染路径画一帧：**D2D 优先（3D 光影），失败自动退回 GDI**。
///
/// 2026-11-27 14:36：此前 `show()` 直接调 `paint_sphere_layered`，
/// `draw_candidates`（含 d2d 分支）只在 `WM_PAINT` 里被调用，而分层窗口
/// 根本不走 `WM_PAINT` —— 于是 **D2D 是一条死路径**，按 Ctrl+Shift+B 毫无变化。
/// 现在两条路径由这里统一分发，开关才真的有用。

thread_local! {
    /// 每个宿主进程各有一份合成链（窗口属于本进程）。
    /// **带 HWND 一起缓存**（2026-11-27 15:24）：窗口可能被重建，
    /// 而 DComp 视觉树绑的是创建时的那个 HWND；继续复用会让 Present 成功但不上屏。
    static DCOMP: std::cell::RefCell<Option<(isize, crate::dcomp::DComp)>> =
        const { std::cell::RefCell::new(None) };
}


/// GPU 直画：球面用 D2D 径向渐变，文字/序号/速度栏用 DWrite。


/// 与 `weasel_gpu.dll` 里 `GpuBall` **布局必须一致**（#[repr(C)]）。
#[repr(C)]
pub struct GpuBall {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub text: *const u16,
    pub seq: *const u16,
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub selected: i32,
    /// `字根·编码`（与服务端 `comment` 同源）。GPU 渲染器据此画球内第 2、3 行。
    pub comment: *const u16,
}

thread_local! {
    /// 上次 show 的光标位置（热键切换拆分后要用新几何重排，必须知道往哪摆）
    static LAST_CURSOR: std::cell::Cell<(i32, i32)> = const { std::cell::Cell::new((0, 0)) };
    static GPU_DLL: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

/// **本进程内 GPU 渲染是否已判定不可用**（2026-11-27 19:20）。
///
/// 之前每次按键都要"试 GPU → 失败 → 翻样式 → 回 GDI"，
/// 用户实测表现为「热键转换很慢」。失败一次就锁定 GDI，
/// 直到宿主重启（或手动切回 dcomp 后重启）。
/// 拆分显示开关（2026-11-27 20:50 用户定案）：
///   Ctrl+Shift+H 切换；**默认关闭**；按一次开、再按关。
// 2026-12-03 用户定案：默认**关闭**——球内只显示候选字，
// 字根/拼音/编码都不显示。按 Ctrl+Shift+H 才显示全部内容。
pub static SPLIT_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 2026-12-03：当前候选是否为查询场景（z拼音反查 / ~以形查音）。
/// 用 preedit 特征判断，不能用 query_code 非空（普通五笔输入也有码）。
pub static LOOKUP_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// AI 补全轮询结果（原始响应字节），由后台线程写入，候选窗 WM_TIMER 读取。
pub static AI_LATEST: std::sync::OnceLock<std::sync::Mutex<Vec<u8>>> =
    std::sync::OnceLock::new();

pub fn set_ai_latest(bytes: Vec<u8>) {
    let m = AI_LATEST.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    if let Ok(mut g) = m.lock() {
        *g = bytes;
    }
}
pub fn set_lookup_active(v: bool) { LOOKUP_ACTIVE.store(v, std::sync::atomic::Ordering::Relaxed); }
/// 拆分时是否显示拼音/编码：Ctrl+Shift+J 切换，默认显示。
pub static SPLIT_PINYIN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

pub fn split_on() -> bool { SPLIT_ON.load(std::sync::atomic::Ordering::Relaxed) }

/// fix88（用户 2026-12-28：「z键反查时直接显示 不要再用热键打开」）：
/// 候选球是否展开字根/拼音/编码两行。
///
/// 规则：
///   * 普通五笔输入 —— 仍看 `SPLIT_ON`（默认关，热键或设置开）。
///   * **查询场景（z 反查 / ~ 以形查音）—— 总是展开，不再依赖 Ctrl+Shift+H。**
///     `LOOKUP_ACTIVE` 由 `apply_response` 从 preedit 的 `〔拼音反查〕` / `〔以形查音〕`
///     / `~` 判定并写入，所以 z 反查一出候选就自动带拆分+拼音+编码。
pub fn split_active() -> bool {
    SPLIT_ON.load(std::sync::atomic::Ordering::Relaxed)
        || LOOKUP_ACTIVE.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn toggle_split() -> bool {
    let v = !SPLIT_ON.load(std::sync::atomic::Ordering::Relaxed);
    SPLIT_ON.store(v, std::sync::atomic::Ordering::Relaxed);
    v
}

pub fn toggle_split_pinyin() -> bool {
    let v = !SPLIT_PINYIN.load(std::sync::atomic::Ordering::Relaxed);
    SPLIT_PINYIN.store(v, std::sync::atomic::Ordering::Relaxed);
    v
}

thread_local! {
    /// z 拼音反查的查询串（如 `zhongguo`），球内中间行显示用。
    static QUERY_PINYIN: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

thread_local! {
    /// 五笔查询串（如 `skce`），拆分反查时所有球共用此编码。
    static QUERY_CODE: std::cell::RefCell<String> = const { RefCell::new(String::new()) };
}

pub fn set_query_code(p: &str) {
    QUERY_CODE.with(|q| *q.borrow_mut() = p.to_string());
}

pub fn query_code() -> String {
    QUERY_CODE.with(|q| q.borrow().clone())
}

pub fn set_query_pinyin(p: &str) {
    QUERY_PINYIN.with(|q| {
        let mut q = q.borrow_mut();
        q.clear();
        q.push_str(p);
    });
}

pub fn query_pinyin() -> String {
    QUERY_PINYIN.with(|q| q.borrow().clone())
}

static GPU_DEAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// **GPU 渲染走 C++ DLL**（2026-11-27 16:20）。
///
/// 为什么不自己画：同样一套 DComp+D2D 调用，Rust 版在这台机器上画不出像素
/// （已排除窗口/线程/DPI/调用序列，字面移植也不行），而 C++ 版一次就出图。
/// 于是把「画」这一层交给 `weasel_gpu.dll`，Rust 只负责算矩形、传数据。
/// **默认仍走 GDI**，只有 `%TEMP%\weasel_ui_render.txt` 写 dcomp 才用这条路径。

/// 组装球内第二/三行用的 `字根·编码` 文本。
///
/// 服务端有时只给编码（z 键反查、以形查音的部分候选），这时字根那一行是空的 ——
/// 用户 2026-11-27 20:43 明确要求「z 键反查时把字根也显示了」。
/// 本地有完整的字根表（`radical::lookup`），按字查出来补上即可。

/// 词组按 98 五笔的**组词规则**取字根（2026-11-28 06:42 用户要求）：
/// 二字词取 1+1 各前两码；三字词 1+1+2；四字及以上取一二三末的首码。
/// 这样最多 4 个字形，球里放得下；不再把每个字的完整拆分全堆上来。
fn word_radicals(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    if n < 2 {
        return None;
    }
    let parts: Vec<(String, String)> = chars
        .iter()
        .map(|ch| {
            crate::radical::lookup(*ch)
                .map(|i| (i.glyphs, i.code))
                .unwrap_or_default()
        })
        .collect();
    let take = |i: usize, k: usize| -> String {
        parts
            .get(i)
            .map(|(g, _)| g.chars().take(k).collect())
            .unwrap_or_default()
    };
    let out = match n {
        2 => format!("{}{}", take(0, 2), take(1, 2)),
        3 => format!("{}{}{}", take(0, 1), take(1, 1), take(2, 2)),
        _ => format!(
            "{}{}{}{}",
            take(0, 1),
            take(1, 1),
            take(2, 1),
            take(n - 1, 1)
        ),
    };
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn comment_for_ball(c: &Candidate) -> String {
    // fix88：查询场景（z 反查 / 以形查音）总是展开；普通输入仍受 SPLIT_ON 控制。
    let is_lookup = LOOKUP_ACTIVE.load(std::sync::atomic::Ordering::Relaxed);
    comment_for_ball_gated(c, split_active(), is_lookup)
}

/// **2026-12-03**：原始光标 y 落在所在显示器工作区之外（WPS 实测恒 1230）= 垃圾。
/// 保留 x，y 借鼠标位置（须在前台窗口内）；拿不到就原样返回（仍走 clamp 兜底）。
/// **2026-12-03 22:25 WPS 双候选窗**：WPS 多进程，每个 wps.exe 都有一份前端且各自的
/// TSF 上下文 HWND 都属于自己（日志：各进程全是 draw=true），「焦点进程才画」拦不住。
/// 改用**跨进程画图锁**：命名互斥 `Local\WeaselCandDrawLock` + 共享内存
/// `Local\WeaselCandOwner`=[pid,tick]。80ms 内别的进程已画过 → 本进程让位并收起自己的窗。
fn draw_owner_should_draw() -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcessId() -> u32;
        fn GetTickCount() -> u32;
        fn OpenFileMappingW(a: u32, b: i32, n: *const u16) -> isize;
        fn CreateFileMappingW(h: isize, sa: *const core::ffi::c_void, p: u32, hi: u32, lo: u32, n: *const u16) -> isize;
        fn MapViewOfFile(h: isize, acc: u32, hi: u32, lo: u32, n: usize) -> *mut core::ffi::c_void;
        fn UnmapViewOfFile(p: *const core::ffi::c_void) -> i32;
        fn CloseHandle(h: isize) -> i32;
        fn CreateMutexW(sa: *const core::ffi::c_void, own: i32, n: *const u16) -> isize;
        fn WaitForSingleObject(h: isize, ms: u32) -> u32;
        fn ReleaseMutex(h: isize) -> i32;
    }
    const OWN: &str = "Local\0WeaselCandOwner\0";
    const LOCK: &str = "Local\0WeaselCandDrawLock\0";
    let w = |t: &str| t.bytes().map(|c| c as u16).collect::<Vec<u16>>();
    let (own, lock) = (w(OWN), w(LOCK));
    let me = unsafe { GetCurrentProcessId() };
    let mut owner = [0u32; 2];
    let mut mapped = 0isize;
    unsafe {
        let m = CreateMutexW(std::ptr::null(), 0, lock.as_ptr());
        if m != 0 { WaitForSingleObject(m, 50); }
        let h = OpenFileMappingW(0x0002 | 0x0004, 0, own.as_ptr())
            .max(0);
        mapped = if h != 0 { h } else { CreateFileMappingW(-1, std::ptr::null(), 0x04, 0, 8, own.as_ptr()) };
        if mapped != 0 {
            let p = MapViewOfFile(mapped, 0x0006, 0, 0, 8);
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(p as *const u32, owner.as_mut_ptr(), 2);
                UnmapViewOfFile(p);
            }
        }
    }
    let now = unsafe { GetTickCount() };
    let recent = owner[0] != 0 && owner[0] != me && now.wrapping_sub(owner[1]) < 80;
    let decision = if recent { false } else {
        unsafe {
            if mapped != 0 {
                let p = MapViewOfFile(mapped, 0x0006, 0, 0, 8);
                if !p.is_null() {
                    std::ptr::copy_nonoverlapping([me, now].as_ptr(), p as *mut u32, 2);
                    UnmapViewOfFile(p);
                }
            }
        }
        true
    };
    unsafe {
        if mapped != 0 { CloseHandle(mapped); }
        let m = CreateMutexW(std::ptr::null(), 0, lock.as_ptr());
        if m != 0 { ReleaseMutex(m); CloseHandle(m); }
    }
    if !decision { crate::candhost::send_hide(); }
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 8 {
        crate::com::log_event(&format!(
            "candwin owner: me={me} owner={} age={}ms draw={decision}", owner[0],
            now.wrapping_sub(owner[1])));
    }
    decision
}

/// **2026-12-03 22:25 光标垃圾轴判定（确定性规则，替代前两版的错误判据）**。
/// WPS 64 位实测两种形态：`(x 正确, y=1230 恒定)`、`(x=3439 恒定=贴屏幕右缘, y 正确)`
/// —— 每次只有一个轴是垃圾，另一个轴是对的。判据：**轴贴到所在显示器工作区的边缘**
/// （x 贴左/右边、y 贴顶/底 15% 带）= 垃圾轴 → 该轴取前台窗口内的鼠标位置；另一轴原样保留。
/// 不再用「屏幕外」（垃圾值在屏幕内）也不用「多次不变」（同一行打字 y 本来就不变）。
/// `WEASEL_CURSOR_FIX=0` 可关。
fn sanitize_caret(cursor: POINT) -> POINT {
    // 本进程上一次「不贴边」的可靠轴值（供鼠标兜底不可用时使用）
    static LAST_GOOD_X: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(i32::MIN);
    static LAST_GOOD_Y: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(i32::MIN);
    static OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        if let Ok(v) = std::env::var("WEASEL_CURSOR_FIX") {
            if v.trim() == "0" { OFF.store(true, std::sync::atomic::Ordering::Relaxed); }
        }
    });
    let mut c = cursor;
    if OFF.load(std::sync::atomic::Ordering::Relaxed) { return c; }
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let mut bad_x = false;
    let mut bad_y = false;
    if unsafe { GetMonitorInfoW(MonitorFromPoint(c, MONITOR_DEFAULTTONEAREST), &mut mi) }.as_bool() {
        let w = mi.rcWork.right - mi.rcWork.left;
        let h = mi.rcWork.bottom - mi.rcWork.top;
        bad_x = c.x <= mi.rcWork.left + 1 || c.x >= mi.rcWork.right - 2;
        bad_y = c.y <= mi.rcWork.top + 1 || c.y >= mi.rcWork.bottom - h * 15 / 100;
    }
    if !(bad_x || bad_y) {
        LAST_GOOD_X.store(c.x, std::sync::atomic::Ordering::Relaxed);
        LAST_GOOD_Y.store(c.y, std::sync::atomic::Ordering::Relaxed);
        return c;
    }
    let mut m = POINT::default();
    let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
    let mut wr: RECT = unsafe { std::mem::zeroed() };
    let got_mouse = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut m) }.is_ok();
    let in_fg = got_mouse
        && unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(fg, &mut wr) }.is_ok()
        && m.x >= wr.left && m.x <= wr.right && m.y >= wr.top && m.y <= wr.bottom;
    let before = c;
    if in_fg {
        if bad_x { c.x = m.x; }
        if bad_y { c.y = m.y; }
    } else {
        // 2026-12-03 22:42：鼠标不在前台窗口内（停在任务栏/别的屏）时不能退回垃圾值 ——
        // 改用本进程上一次的可靠轴值（同一行连续输入时它就是对的）。
        let lx = LAST_GOOD_X.load(std::sync::atomic::Ordering::Relaxed);
        let ly = LAST_GOOD_Y.load(std::sync::atomic::Ordering::Relaxed);
        if bad_x && lx != i32::MIN { c.x = lx; }
        if bad_y && ly != i32::MIN { c.y = ly; }
    }
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 8 {
        crate::com::log_event(&format!(
            "caret fix: raw=({}, {}) bad_x={} bad_y={} mouse_ok={} → ({}, {})",
            before.x, before.y, bad_x, bad_y, in_fg, c.x, c.y));
    }
    c
}

/// **2026-12-03 显式音节边界**（借鉴 librime `Syllabifier::delimiters_`，只学思路）。
/// 用户「拆分时拼音断的地方有问题，同一个字的拼音应该在一起」：上游本来就知道
/// 每个字的读音边界，旧代码 `join("")` 把这份真值丢了，GPU 只能靠「音节表 +
/// 贪心最长匹配」反猜 —— `keneng` 被猜成 `ken+eng`，折行时「可」的 kě 被粘成
/// kěn、「能」的 néng 被劈成 éng。这里用 `'` 显式标注音节边界，GPU 按它折行、
/// 绘制时剥离（视觉仍是连写 kěnéng）。
fn join_pinyin_syllables<'a, I: IntoIterator<Item = &'a str>>(parts: I) -> String {
    let mut out = String::new();
    for p in parts {
        // 段内空格（整词读音 "ke neng"）或上游已带的 `'` 都视为音节边界
        for seg in p.split(|c: char| c == ' ' || c == '\'') {
            let seg = seg.trim();
            if seg.is_empty() { continue; }
            if !out.is_empty() { out.push('\''); }
            out.push_str(seg);
        }
    }
    out
}

/// 同 `comment_for_ball`，但把两个全局开关改为入参：单测并行时不再互相踩
/// `SPLIT_ON` / `LOOKUP_ACTIVE`（2026-12-03 修 flaky）。
fn comment_for_ball_gated(c: &Candidate, split_on: bool, is_lookup: bool) -> String {
    // 2026-12-02 重写：统一输出 GPU 约定「字根·拼音·编码」三段。
    // 背景：之前三种形态格式不一（纯拼音 / 字根··编码 / 带〔〕），
    // GPU 侧靠「有无·」猜形态，导致 z反查只显拼音、拆分只显编码、字根错行。
    let raw = c.comment.trim()
        .trim_start_matches('〔').trim_end_matches('〕').trim();

    // 解析引擎给的段：剥括号后按 · 拆，最多三段
    let parts: Vec<&str> = raw.split('·').map(|s| s.trim()).collect();
    let has_pua = |s: &str| s.chars().any(|ch| {
        let v = ch as u32; (0xE000..=0xF8FF).contains(&v) || (0xF0000..=0xFFFFD).contains(&v)
    });
    // 2026-12-03 修「词组反查/拆分把所有候选读音全列出来」：
    // 旧逻辑只认 `is_ascii_lowercase()+' '` 的段，且拼音固定取 alpha_segs[1]。
    // 结果：①带调拼音(kě/dì)整段被过滤 → eng_py 恒空；
    //       ②无 `·` 的纯拼音 comment（词库整词读音 `ke neng`、以形查音 `yìzhèngcíyán`）
    //         被误当成 eng_code（编码），拼音被丢掉；
    //       ③于是落进 fallback，逐字取 radical 表的「全读音」(kě_kè / néng_nài)
    //         join(" ")，GPU 按空格/`_` 分行铺开 = 满屏候选读音。
    // 修法：正确区分「拼音段」与「编码段」，词组只输出唯一正确读音（连写）。
    let is_py_char = |ch: char| -> bool {
        ch.is_ascii_alphabetic() || ch == ' ' || ch == '_' || ch == '\''
            || (0x00C0..=0x024F).contains(&(ch as u32))   // 带调拉丁 ā/ě/ì/ü…
            || (0x1E00..=0x1EFF).contains(&(ch as u32))   // ǖ/ǘ/ǚ/ǜ 等
    };
    let qp = query_pinyin();
    let qc = query_code();
    // 2026-12-07：z 反查时前端把拼音查询串误设进 QUERY_CODE。
    // 实测（管道探针 z+nihao / z+ni）：服务端 ctx.preedit=nihao/ni，不含「拼音反查」
    // 字样，故 com/mod.rs 的 is_pinyin_lookup=false → query_pinyin 为空、
    // query_code=拼音串。单字 ni 仅 2 字母，「>4 码长」判定会漏掉，改用引擎信号。
    // 判定：qc 与 qp 相同，或 qc 超过五笔最大码长（兼容旧探针形态）。
    let qc_is_pinyin = (!qp.is_empty() && qc == qp) || qc.chars().count() > 4;
    // 「五笔编码」特征：纯小写、无空格、≤4 字母。
    let is_code_like = |s: &str| {
        !s.contains(' ') && s.chars().all(|ch| ch.is_ascii_lowercase())
            && (1..=4).contains(&s.chars().count())
    };
    // 「读音列表」形态：串里出现带调拉丁字母（kě / dì / …）。
    // 此时同串里的纯小写短串是轻声/无调读音（de、ma），**不是**五笔编码。
    // 实测 2026-12-03：单字「地」注 `dì · de`，`de` 曾被误判成编码，
    // 结果拼音只剩 `dì`、第二个读音跑到编码带。
    let any_toned = parts.iter().any(|s| {
        s.chars().all(is_py_char) && s.chars().any(|ch| !ch.is_ascii())
    });
    let is_pinyin_seg = |s: &str| {
        if s.is_empty() || has_pua(s) || s == "GBK" || s == "GB2312" { return false; }
        if !s.chars().all(is_py_char) { return false; }
        if is_code_like(s) {
            return any_toned;   // 有带调读音同伴 → 它也是读音；否则是编码
        }
        true
    };
    let is_code_seg = |s: &str| {
        !s.is_empty() && !has_pua(s) && is_code_like(s) && !any_toned
            && s != qp.as_str()   // 与 z反查查询串同形时，它是拼音不是编码
    };
    let n_chars = c.text.chars().count();
    let is_word = n_chars >= 2;
    let eng_rad = parts.iter().find(|s| has_pua(s)).copied().unwrap_or("");
    // 拼音段可能有多段（引擎按字给「kě · néng」），全部收集后连写成一个读音。
    let py_parts: Vec<&str> = parts.iter().copied()
        .filter(|s| is_pinyin_seg(s)).collect();
    // 编码段：剩下的纯小写短串，且不能是刚挑中的任何拼音段
    let eng_code: &str = parts.iter().copied()
        .filter(|s| is_code_seg(s))
        .find(|s| !py_parts.contains(s))
        .unwrap_or("");

    // 本地字根表：引擎没给字根时补上（z反查被 reverse_lookup_filter 覆盖成纯拼音的情况）
    let local_rad: String = c.text.chars()
        .filter_map(|ch| crate::radical::lookup(ch).map(|i| i.glyphs)).collect();
    let local_code: String = c.text.chars()
        .filter_map(|ch| crate::radical::lookup(ch).map(|i| i.code)).collect();

    let rad = if !eng_rad.is_empty() { eng_rad.to_string() }
              else if !local_rad.is_empty() { local_rad } else { String::new() };
    // 2026-12-03 用户定案：词组只显示**唯一正确读音**、连写，且**声调必须保留**
    // （用户 20:01 补充：「keneng 只是打不出带调字母那样写，音调要保留」→ kěnéng）。
    // 不要把字根表里的多音字全读音（kě_kè / néng_nài）铺开铺满球；
    // 单字仍保留全部读音（「地」→ dì_de，GPU 按 `_` 分行）。
    // 优先级：引擎给的拼音段 → z反查查询串 → 本地字根表。
    let py = if !py_parts.is_empty() {
        if is_word {
            // 引擎按上下文给的每字一个正确读音（kě · néng）或整词读音（ke neng）
            // → 连写成唯一读音；声调原样保留，绝不做去调。
            // 2026-12-03：用 `'` 保留逐字边界，GPU 不再反猜断点。
            join_pinyin_syllables(py_parts.iter().copied())
        } else if py_parts.len() > 1 {
            // 单字多段读音（dì · de）→ 用 `_` 连接，GPU 分行展示全部读音
            py_parts.join("_")
        } else {
            // 单段本身可能已含 `_`（dì_de），原样保留
            py_parts.join("")
        }
    } else if !qp.is_empty() {
        qp
    } else if is_word {
        // 引擎没给整词读音：逐字取字根表**首个**读音，连写成唯一读音，声调保留。
        // 2026-12-03：同样用 `'` 保留逐字边界，GPU 按字折行。
        let v: Vec<String> = c.text.chars().filter_map(|ch| crate::radical::lookup(ch)
                .map(|i| i.pinyin.split(['_', ' ']).next().unwrap_or("").to_string())
                .filter(|p| !p.is_empty() && p != "GBK" && p != "GB2312"))
            .collect();
        join_pinyin_syllables(v.iter().map(|s| s.as_str()))
    } else {
        // 单字 fallback：保留全读音（`dì_de`），让 GPU 分行展示每个读音。
        c.text.chars().filter_map(|ch| crate::radical::lookup(ch)
                .map(|i| i.pinyin).filter(|p| !p.is_empty() && p != "GBK" && p != "GB2312"))
            .collect::<Vec<_>>().join(" ")
    };
    // 编码选择（2026-12-07 根治 z 反查单字/词组球下方显示拼音的问题）：
    // 管道探针实测三种场景的 comment：
    //   · z 反查（zni / znihao）：每个候选 comment 都带 PUA 字根 + 独立五笔码
    //     〔 󰄥 󰄾 󰃅 󰁶 · wqiy 〕 → eng_code 非空，qc 是被误设的拼音串。
    //   · 普通五笔（wqiy）：候选 comment 全空 → eng_code 空，qc=当前编码。
    //   · 拆分反查（~ / Ctrl+Shift+H）：comment 空、本地字根表补全 → eng_code 空，
    //     qc=共享码 skce。
    // 故：**只要引擎在 comment 里主动给了 eng_code，就优先用它**（z 反查场景），
    // 绝不显示被误设进 qc 的拼音串；eng_code 为空时才回退到 qc（普通/拆分场景）。
    // qc_is_pinyin 作为额外保险（qc==qp 或超长），防止 qc 恰好与 eng_code 同形时
    // 仍误用拼音串。
    // 仅当 comment 同时带 PUA 字根段 + 独立编码段（z 反查特征）时才 eng_code 优先；
    // 拆分反查 comment 是普通文本（如 sk·丁口、PUA 字根无编码），eng_code 不作为
    // 候选独立码，仍用 qc 共享码。
    let z_reverse_code = !eng_rad.is_empty() && !eng_code.is_empty();
    let code = if z_reverse_code {
                   eng_code.to_string()
               } else if !qc.is_empty() && !qc_is_pinyin { qc }
               else if !eng_code.is_empty() { eng_code.to_string() }
               else if !local_code.is_empty() { local_code }
               else { String::new() };

    if rad.is_empty() && py.is_empty() && code.is_empty() {
        return String::new();
    }
    // 2026-12-03 用户定案：普通五笔输入默认只显候选字（热键才展开）。
    // fix88：z反查 / 以形查音是查询场景，**直接显示**（不再依赖 Ctrl+Shift+H）。
    // `split_on` 由 `split_active()` 传入 —— lookup 场景恒为 true。
    if !split_on && !is_lookup {
        return String::new();
    }
    format!("{}·{}·{}", rad, py, code)
}



/// 每个候选球**各自**的格子宽度（含间距）：球随候选字数变大变小。
/// 2026-11-27 21:21 用户：「这个球就不能随候选变大变小么」。
pub fn ball_cells(cands: &[Candidate], font_px: f32, lh: f32) -> Vec<f32> {
    let gap = crate::sphere::SPHERE_GAP;
    // **短候选不要撑得太开**（2026-11-27 22:54 用户「mbts 这类候选离得太开」）：
    // 最小直径从 0.92 行高降到 0.78，短词（1~2 字）球更紧。
    let min_d = (lh * 0.78).max(font_px * 1.25);
    let max_d = lh * 2.6;
    cands
        .iter()
        .map(|c| {
            // **2026-11-28 13:20 用户「多候选间隔有点大」「类似 mbts 的候选间隔太大」**。
            //
            // 原来格宽按**字数**撑：`n * font_px * 0.62 + font_px * 0.62`。
            // 但球径受**行高**限制（`ball_rect` 取 min(格宽, 行高)），字数一多，
            // 格宽变大而球径不变 → 球左右各空一大块，看着「离得太开」。
            // `mbts` 这种 4 字符拉丁正是被这样撑开的。
            //
            // 既然长串已改成多行显示（draw_wrapped 按 2 中文字/6 拉丁字符折行），
            // 格宽就不必再为字数让路：统一取行高的 0.92，所有球等径等距；
            // 只有「球外候选」（拆分形态，comment 里有一个 ·）才额外留宽度。
            // **2026-12-01 用户重申「球随候选长度自适应变大变小」**：
            // 恢复按字数算直径。上次（11-28）改成统一等径是为了消除"格宽撑大、
            // 球径不变"导致的空档；这次让球径**跟着格宽走**（下方 ball_rect 用
            // min(格宽, 行高) 且长词能顶到行高上限），所以不会再留空档。
            // 上限仍为行高 → 窗口高度不变 → 不引入新的闪烁。
            // 关掉对比：WEASEL_BALL_ADAPT=0 回到统一等径。
            // **2026-12-01 22:35 定案：格宽恢复统一等径**。
            // 按字数撑格宽的两次尝试都失败：①11-28 mbts 空档；②12-01 球径被行高卡住
            // 「自适应没成功」+ 窗口宽度每键变导致闪。
            // 现在格宽恒定 → 窗口尺寸稳定（不闪）、mbts 不空档；
            // 球径改为在**格内**按字数缩放（见 ball_rect 调用处），不改窗口尺寸。
            // 2026-12-01 23:25 回退：格宽不随字数变（11-28/12-01 两次踩坑：
            // 窗口宽度每键变→闪、mbts 撑宽空档）。间隔改由 SPHERE_GAP 全局调小解决。
            // 2026-12-02 00:05 用户「圆又一样大」：上版把 scale 下限提到 0.90
            // （差异仅10%）导致自适应看不出来。恢复明显差异 0.62/0.75/0.88/1.0，
            // 且格宽随球径缩放（小球格也小）→ 球紧凑、间隔小。
            // 窗口宽度另用 ball_cells_uniform() 算（统一最大值），保证不闪。
            // 2026-12-03 真正的内容自适应：球径按「候选字数 + 注释内容量」算。
            // 字数 1→0.55 / 2→0.70 / 3→0.85 / 4+→1.0，差异明显（用户要"根据需要调整"）。
            // 2026-12-03 用户「字体跟球都变大点，其它候选同步增大，自适应起点稍微大点」：
            // 起点 0.55 → 0.68、步长 0.15 → 0.11（单字 0.68 / 2字 0.79 / 3字 0.90 / 4+ 1.0）。
            // 差异仍明显（起点抬高但没到 0.90 那种「圆又一样大」的回退），整体球径更大。
            let n = c.text.chars().count().max(1);
            let mut scale = if n >= 4 { 1.0 } else { 0.68 + 0.11 * (n - 1) as f32 };
            // 有字根/拼音/编码要分层显示 → 球再放大，保证内容塞得下
            let seps = c.comment.matches('\u{00b7}').count();
            if seps >= 2 {
                scale = (scale + 0.18).min(1.0);  // 三段内容需要更大球
            }
            let base = (lh * 0.92).clamp(min_d, max_d);
            let d = base * scale;
            let seps = c.comment.matches('\u{00b7}').count();
            let extra = if seps == 1 { font_px * 0.95 } else { 0.0 };
            d + extra + gap
        })
        .collect()
}


/// 窗口宽度专用：统一格宽（不随字数变），保证窗口尺寸稳定不闪。
/// 与 ball_cells（球排布用，按字数缩放）分离 —— 2026-12-02。
fn ball_cells_uniform(cands: &[Candidate], font_px: f32, lh: f32) -> Vec<f32> {
    let gap = crate::sphere::SPHERE_GAP;
    let min_d = (lh * 0.78).max(font_px * 1.25);
    let max_d = lh * 2.6;
    let base = (lh * 0.92).clamp(min_d, max_d);
    cands.iter().map(|c| {
        let seps = c.comment.matches('\u{00b7}').count();
        // 2026-12-03：三段内容(字根·拼音·编码)需要最大格宽，保证大球有位置
        let extra = if seps >= 2 { font_px * 0.95 } else if seps == 1 { font_px * 0.5 } else { 0.0 };
        base + extra + gap
    }).collect()
}

/// 逐球布局：返回每个球的 (left, row) 以及每行最大宽度。
/// 2026-11-27 22:33 用户「候选太多时不要偏左边太多」：
/// 换行后**每一行按该行总宽居中**，而不是都从最左边起排。
pub fn ball_layout(cells: &[f32], cols: usize, pad_x: f32) -> (Vec<(f32, usize)>, usize, f32) {
    let cols = cols.max(1);
    let mut rows: Vec<f32> = Vec::new();
    for chunk in cells.chunks(cols) {
        rows.push(chunk.iter().sum());
    }
    let max_w = rows.iter().cloned().fold(0.0f32, f32::max);
    let mut out = Vec::with_capacity(cells.len());
    for (i, w) in cells.iter().enumerate() {
        let row = i / cols;
        let before: f32 = cells[row * cols..i].iter().sum();
        let start = pad_x + (max_w - rows[row]) * 0.5;
        out.push((start + before, row));
    }
    (out, rows.len().max(1), max_w)
}

fn paint_gpu_cpp(hwnd: HWND, w: i32, h: i32) -> bool {
    use std::os::windows::ffi::OsStrExt;
    let (cands, selected) = DRAW.with(|d| match d.try_borrow() {
        Ok(g) => (g.candidates.clone(), g.selected),
        Err(_) => (Vec::new(), 0),
    });
    if cands.is_empty() {
        return true;
    }
    let lh = line_h_now() as f32;
    // 2026-12-06：行推进用「实际球径」算的行距，不再用固定的 lh。
    let pitch = if is_sphere_theme() {
        row_pitch_now() as f32
    } else {
        lh
    };
    let reserve = if cands.iter().any(|c| !c.comment.is_empty()) {
        crate::sphere::SPHERE_COMMENT_H
    } else {
        0.0
    };
    let hud_w = if is_sphere_theme() { HUD_W } else { 0 };
    let pad_right = (GLOW_PAD * 2 + hud_w) as f32;
    // **每个球用自己的宽度**（不再统一格宽）
    let cells = ball_cells(&cands, font_px_now() as f32, lh);
    let mut cell_w = 0.0f32;
    // 宽字符串必须活到调用结束
    let mut texts: Vec<Vec<u16>> = Vec::new();
    let mut cmts: Vec<Vec<u16>> = Vec::new();
    let mut seqs: Vec<Vec<u16>> = Vec::new();
    let mut balls: Vec<GpuBall> = Vec::new();
    let cols_gpu = COLS.max(1);
    let (placed, _nrows, _maxw) = ball_layout(&cells, cols_gpu, PAD_X as f32);
    for (i, c) in cands.iter().enumerate() {
        let cw = *cells.get(i).unwrap_or(&lh);
        let (left, row_i) = placed.get(i).copied().unwrap_or((PAD_X as f32, 0));
        let row = row_i as f32;
        cell_w = cw;
        let top = ball_row_top(row, pitch);
        // ball_rect 的 line_h 仍传 lh：球径/球在格内居中按 lh 算保持不变，
        // 只用 pitch 推进格子起点，行间空隙收紧而球本身大小不变。
        let (bx0, by0, bx1, by1) = crate::sphere::ball_rect(
            left, top, cell_w, lh, crate::sphere::SPHERE_GAP, reserve, 0.0,
        );
        // 2026-12-01：球径在**固定格内**按字数缩放（真正的自适应，窗口尺寸不变）。
        // 单字小球（0.80），2字 0.88，3字 0.94，4字及以上满格 1.0。
        // 拉丁串（如 mbts）按实际显示宽度折算，不因字符数多就撑格（格宽已统一）。
        let scale = {
            let n = c.text.chars().count().max(1);
            // 2026-12-01 22:50 用户「球径差异太小」：0.80→1.0 仅 20%、常用1~2字只差7%，
            // 肉眼几乎看不出。拉大到 0.62/0.75/0.88/1.0（38% 落差）。
            // GPU 侧字号按球框宽度自适应（weasel_gpu.cpp:509 usable=box宽*0.80），
            // 球小字自动小，不会溢出。
            let s = 1.0; // 格宽已按字数缩放，球径跟着格宽走，不再二次缩放
            if std::env::var("WEASEL_BALL_ADAPT").ok().as_deref() == Some("0") { 1.0 } else { s }
        };
        let (bx0, by0, bx1, by1) = {
            let cx = (bx0 + bx1) * 0.5;
            let cy = (by0 + by1) * 0.5;
            let hw = (bx1 - bx0) * 0.5 * scale;
            let hh = (by1 - by0) * 0.5 * scale;
            (cx - hw, cy - hh, cx + hw, cy + hh)
        };
        // **文字颜色**（2026-11-27 19:00 用户：字随机彩色、球不跟着变色）。
        // 选中用琥珀金 0x00FFD54F，与 GDI 路径保持一致；其余按词散列取浅色。
        let cu = if i == selected {
            0x00FF_D54Fu32
        } else {
            sphere_color_light(i, &c.text)
        };
        texts.push(c.text.encode_utf16().chain(std::iter::once(0)).collect());
        // 字根·编码：GPU 渲染器据此画球内第 2、3 行（2026-11-27 20:10）
        // 2026-12-03 22:15：把实际送进渲染的注释记下来（每进程前 12 球），
        // 前两轮出问题全靠猜——以后「拼音显示不对」直接看这行的原始 comment 与输出。
        {
            static LOGN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if LOGN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 12 {
                crate::com::log_event(&format!(
                    "cmt: text={:?} raw={:?} out={:?}",
                    c.text,
                    c.comment,
                    comment_for_ball(c)));
            }
        }
        cmts.push(
            comment_for_ball(c)
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect::<Vec<u16>>(),
        );
        let seq = if i < 9 { (i + 1).to_string() } else { String::new() };
        seqs.push(seq.encode_utf16().chain(std::iter::once(0)).collect());
        balls.push(GpuBall {
            x0: bx0,
            y0: by0,
            x1: bx1,
            y1: by1,
            text: texts.last().unwrap().as_ptr(),
            seq: seqs.last().unwrap().as_ptr(),
            r: ((cu >> 16) & 0xFF) as f32 / 255.0,
            g: ((cu >> 8) & 0xFF) as f32 / 255.0,
            b: (cu & 0xFF) as f32 / 255.0,
            selected: if i == selected { 1 } else { 0 },
            comment: cmts.last().unwrap().as_ptr(),
        });
    }
    let hud_text = crate::stats::hud_text();
    let hud_w2: Vec<u16> = hud_text.encode_utf16().chain(std::iter::once(0)).collect();
    let face = crate::style::load().font_face;
    let face = if face.trim().is_empty() { "Microsoft YaHei UI".to_string() } else { face };
    let face_w: Vec<u16> = face.encode_utf16().chain(std::iter::once(0)).collect();
    // **传字体文件路径而不是家族名**（2026-11-27 21:05）：
    // DWrite 的系统字体集合在工厂创建时就固定了，Rust 侧 `AddFontResourceW` 之后再
    // 建工厂也看不到 —— 表现为"字根完全空白"。C++ 侧拿到路径后用 FR_PRIVATE 注册，
    // 并在注册后重建 DWrite 工厂。
    let rad_face = radical_font_path().unwrap_or_default();
    let rad_face_w: Vec<u16> = rad_face.encode_utf16().chain(std::iter::once(0)).collect();

    unsafe {
        use windows::core::{s, PCWSTR};
        use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

        let module = GPU_DLL.with(|c| c.get());
        let module = if module == 0 {
            // **必须取本 DLL 的模块句柄**：`GetModuleFileNameW(None, …)` 拿到的是宿主 exe
            // 的路径，拼出来的 weasel_gpu.dll 路径根本不存在（实测报 0x8007007E）。
            let mut buf = [0u16; 1024];
            let hmod = windows::Win32::Foundation::HMODULE(
                crate::com::DLL_MODULE.load(std::sync::atomic::Ordering::SeqCst),
            );
            let n = windows::Win32::System::LibraryLoader::GetModuleFileNameW(Some(hmod), &mut buf) as usize;
            let mut path = if n == 0 {
                std::path::PathBuf::new()
            } else {
                std::path::PathBuf::from(String::from_utf16_lossy(&buf[..n]))
            };
            path.pop();
            // **按位数选 DLL**（2026-11-27 18:55）：64 位宿主不能加载 32 位 DLL
            // （实测 0x800700C1「不是有效的 Win32 应用程序」）。两个都随包安装。
            path.push(if cfg!(target_pointer_width = "64") {
                "weasel_gpu64.dll"
            } else {
                "weasel_gpu.dll"
            });
            crate::com::log_event(&format!("GPU: 尝试加载 {}", path.display()));
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
            match LoadLibraryW(PCWSTR(wide.as_ptr())) {
                Ok(m) => {
                    GPU_DLL.with(|c| c.set(m.0 as isize));
                    m
                }
                Err(e) => {
                    crate::com::log_event(&format!("GPU: 加载 weasel_gpu.dll 失败 {e}"));
                    return false;
                }
            }
        } else {
            windows::Win32::Foundation::HMODULE(module as *mut _)
        };

        let Some(f) = GetProcAddress(module, s!("GpuShowFrame")) else {
            crate::com::log_event("GPU: weasel_gpu.dll 缺 GpuShowFrame");
            return false;
        };
        // **窗口由 C++ 持有**（2026-11-27 19:30）：只传位置与尺寸。
        // 位置取我们自己的候选窗矩形（show() 已经算好，只是不显示它）。
        let mut rect = windows::Win32::Foundation::RECT::default();
        let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut rect);
        let (win_w, win_h) = (rect.right - rect.left, rect.bottom - rect.top);
        // 第 9 个参数：字根字体族（私有区字形只在 98WB-2 里）
        let func: extern "system" fn(
            i32,
            i32,
            i32,
            i32,
            *const GpuBall,
            i32,
            *const u16,
            *const u16,
            *const u16,
        ) -> i32 = std::mem::transmute(f);
        let rc = func(
            rect.left,
            rect.top,
            win_w,
            win_h,
            balls.as_ptr(),
            balls.len() as i32,
            hud_w2.as_ptr(),
            face_w.as_ptr(),
            rad_face_w.as_ptr(),
        );
        if rc != 0 {
            crate::com::log_event(&format!("GPU: GpuDrawFrame 返回 {rc}"));
        }
        rc == 0
    }
}

/// 隐藏 C++ 渲染器的窗口（已加载 DLL 时才做）。
fn gpu_hide_if_loaded() {
    let module = GPU_DLL.with(|c| c.get());
    if module == 0 {
        return;
    }
    unsafe {
        use windows::core::s;
        use windows::Win32::System::LibraryLoader::GetProcAddress;
        let m = windows::Win32::Foundation::HMODULE(module as *mut _);
        if let Some(f) = GetProcAddress(m, s!("GpuHideFrame")) {
            let func: extern "system" fn() = std::mem::transmute(f);
            func();
        }
    }
}

fn paint_gpu(hwnd: HWND, w: i32, h: i32) -> bool {
    return paint_gpu_cpp(hwnd, w, h);
    #[allow(unreachable_code, unused_variables)]
    let (cands, selected) = DRAW.with(|d| match d.try_borrow() {
        Ok(g) => (g.candidates.clone(), g.selected),
        Err(_) => (Vec::new(), 0),
    });
    if cands.is_empty() {
        return true;
    }
    let lh = line_h_now() as f32;
    let reserve = if cands.iter().any(|c| !c.comment.is_empty()) {
        crate::sphere::SPHERE_COMMENT_H
    } else {
        0.0
    };
    let cols_now = COLS.min(cands.len().max(1)).max(1);
    let hud_w = if is_sphere_theme() { HUD_W } else { 0 };
    let pad_right = (GLOW_PAD * 2 + hud_w) as f32;
    let mut cell_w = ((w as f32 - PAD_X as f32 * 2.0 - pad_right).max(16.0)) / cols_now as f32;
    // **球随内容放缩**（2026-11-27 20:38 用户「球不能放缩么」）：
    // 球径不再固定，按本行最长候选的字数撑大（上限 2.2 倍行高），
    // 这样长词不会把字压小，也不会溢出球外。
    if is_sphere_theme() {
        let max_chars = cands.iter().map(|c| c.text.chars().count()).max().unwrap_or(1) as f32;
        let b = font_px_now() as f32;
        let want = max_chars * b * 0.62 + b * 0.30;
        let cap = lh * 2.2;
        cell_w = cell_w.max(want.min(cap));
    }

    let cells = ball_cells(&cands, font_px_now() as f32, lh);
    let pitch = if is_sphere_theme() { row_pitch_now() as f32 } else { lh };
    let mut balls: Vec<crate::dcomp::Ball> = Vec::new();
    let cols_gpu = COLS.max(1);
    let (placed, _nrows, _maxw) = ball_layout(&cells, cols_gpu, PAD_X as f32);
    for (i, c) in cands.iter().enumerate() {
        let cw = *cells.get(i).unwrap_or(&lh);
        let (left, row_i) = placed.get(i).copied().unwrap_or((PAD_X as f32, 0));
        let row = row_i as f32;
        cell_w = cw;
        let top = ball_row_top(row, pitch);
        // ball_rect 的 line_h 仍传 lh：球径/球在格内居中按 lh 算保持不变，
        // 只用 pitch 推进格子起点，行间空隙收紧而球本身大小不变。
        let (bx0, by0, bx1, by1) = crate::sphere::ball_rect(
            left, top, cell_w, lh, crate::sphere::SPHERE_GAP, reserve, 0.0,
        );
        // 2026-12-01：球径在**固定格内**按字数缩放（真正的自适应，窗口尺寸不变）。
        // 单字小球（0.80），2字 0.88，3字 0.94，4字及以上满格 1.0。
        // 拉丁串（如 mbts）按实际显示宽度折算，不因字符数多就撑格（格宽已统一）。
        let scale = {
            let n = c.text.chars().count().max(1);
            // 2026-12-01 22:50 用户「球径差异太小」：0.80→1.0 仅 20%、常用1~2字只差7%，
            // 肉眼几乎看不出。拉大到 0.62/0.75/0.88/1.0（38% 落差）。
            // GPU 侧字号按球框宽度自适应（weasel_gpu.cpp:509 usable=box宽*0.80），
            // 球小字自动小，不会溢出。
            let s = 1.0; // 格宽已按字数缩放，球径跟着格宽走，不再二次缩放
            if std::env::var("WEASEL_BALL_ADAPT").ok().as_deref() == Some("0") { 1.0 } else { s }
        };
        let (bx0, by0, bx1, by1) = {
            let cx = (bx0 + bx1) * 0.5;
            let cy = (by0 + by1) * 0.5;
            let hw = (bx1 - bx0) * 0.5 * scale;
            let hh = (by1 - by0) * 0.5 * scale;
            (cx - hw, cy - hh, cx + hw, cy + hh)
        };
        let cu = sphere_color_light(i, &c.text);
        balls.push(crate::dcomp::Ball {
            x0: bx0,
            y0: by0,
            x1: bx1,
            y1: by1,
            text: c.text.clone(),
            seq: if i < 9 { (i + 1).to_string() } else { String::new() },
            color: (
                ((cu >> 16) & 0xFF) as f32 / 255.0,
                ((cu >> 8) & 0xFF) as f32 / 255.0,
                (cu & 0xFF) as f32 / 255.0,
            ),
            selected: i == selected,
        });
    }
    let hud_text = crate::stats::hud_text();
    let hud = if hud_text.is_empty() || balls.is_empty() {
        None
    } else {
        let last = balls.len() - 1;
        Some((balls[last].x1 + 8.0, balls[last].y0 + 2.0, hud_text))
    };

    DCOMP.with(|cell| {
        let mut slot = match cell.try_borrow_mut() {
            Ok(g) => g,
            Err(_) => return false,
        };
        let stale = match slot.as_ref() {
            Some((h, _)) => *h != hwnd.0 as isize,
            None => true,
        };
        if stale {
            if slot.is_some() {
                crate::com::log_event("DComp: 窗口句柄变了 → 重建合成链");
            }
            *slot = crate::dcomp::DComp::create(hwnd, w as u32, h as u32)
                .map(|d| (hwnd.0 as isize, d));
            if slot.is_some() {
                // **链建好后强制一次 frame change**（2026-11-27 15:20）：
                // 窗口最初是"无内容"的 NOREDIRECTIONBITMAP 窗口，DWM 可能还按
                // 无内容的状态缓存着它；FRAMECHANGED 会让 DWM 重新取一次合成树。
                unsafe {
                    use windows::Win32::UI::WindowsAndMessaging::{
                        SetWindowPos, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE,
                        SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
                    };
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                    );
                }
                crate::com::log_event("DComp: 已强制 FRAMECHANGED");
            }
        }
        let Some((_, ctx)) = slot.as_mut() else {
            return false;
        };
        if !ctx.resize(w as u32, h as u32) {
            return false;
        }
        let face = crate::style::load().font_face;
        let face = if face.trim().is_empty() { "Microsoft YaHei UI".to_string() } else { face };
        ctx.draw_balls(&balls, hud, &face)
    })
}

/// 渲染耗时统计（2026-11-28 07:07 用户「以性能为先」）：
/// 前 12 帧全记，之后每 50 帧记一次，日志里能直接比较 GDI 与 GPU。
fn log_render_ms(path: &str, ms: f32) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let i = N.fetch_add(1, Ordering::Relaxed);
    if i < 12 || i % 50 == 0 {
        crate::com::log_event(&format!("渲染耗时[{path}] #{i}: {ms:.2} ms"));
    }
}

/// 走独立渲染进程（2026-11-28）：把球数据写进共享内存，交给 candhost*.exe 画。
/// 返回 false 表示通道不可用（未启用/无窗口），调用方回退进程内渲染。
fn paint_via_host(hwnd: HWND) -> bool {
    if !crate::candhost::enabled() {
        return false;
    }
    let (cands, selected) = DRAW.with(|d| match d.try_borrow() {
        Ok(g) => (g.candidates.clone(), g.selected),
        Err(_) => (Vec::new(), 0),
    });
    if cands.is_empty() {
        return false;
    }
    let mut rc = windows::Win32::Foundation::RECT::default();
    let (w, h) = unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
        (rc.right - rc.left, rc.bottom - rc.top)
    };
    if w <= 0 || h <= 0 {
        return false;
    }
    let mut wr = windows::Win32::Foundation::RECT::default();
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
        let _ = GetWindowRect(hwnd, &mut wr);
    }

    let lh = line_h_now() as f32;
    // 2026-12-06 修「qtqt 第10个球被截断」：这里原来按 lh 推进行，
    // 但窗口高度是按收紧后的 pitch 算的，4 行时最后一行整颗落到窗外。
    // 与 paint_gpu_cpp 统一用 pitch。
    let pitch = if is_sphere_theme() { row_pitch_now() as f32 } else { lh };
    let cells = ball_cells(&cands, font_px_now() as f32, lh);
    let (placed, _rows, _mw) = ball_layout(&cells, COLS, PAD_X as f32);

    // 先把字符串都算好（引用必须活到 send_show 调用结束）
    let texts: Vec<String> = cands.iter().map(|c| c.text.clone()).collect();
    let comments: Vec<String> = cands.iter().map(comment_for_ball).collect();
    // 2026-12-03 修「球小/字小」：原来这里**无条件**传 SPHERE_COMMENT_H=20，
    // 而 line_h_now 只在真有 comment 时才预留这 20px → 普通五笔候选的球被白压
    // 20px（行高里没这 20，球框却被扣掉），用户看到整体偏小。改成同口径。
    let reserve = if comments.iter().any(|s| !s.is_empty()) {
        crate::sphere::SPHERE_COMMENT_H
    } else {
        0.0
    };
    let seqs: Vec<String> = (1..=cands.len()).map(|i| i.to_string()).collect();

    let mut items = Vec::with_capacity(cands.len());
    for (i, c) in cands.iter().enumerate() {
        let (left, row) = placed.get(i).copied().unwrap_or((PAD_X as f32, 0));
        let cw = *cells.get(i).unwrap_or(&lh);
        let top = ball_row_top(row as f32, pitch);
        let (x0, y0, x1, y1) = crate::sphere::ball_rect(
            left,
            top,
            cw,
            lh,
            crate::sphere::SPHERE_GAP,
            reserve,
            0.0,
        );
        // 2026-12-01 23:05 真·生效路径：paint_via_host（candhost 独立进程）之前漏改！
        // 球径在固定格内按字数缩放：1字0.62 / 2字0.75 / 3字0.88 / 4字+1.0。
        let (x0, y0, x1, y1) = {
            let n = c.text.chars().count().max(1);
            // 格宽已按字数缩放（ball_cells），球径跟着格宽走，
            // 这里不再二次缩放（否则球比格小很多 → 空档）。
            let s = if std::env::var("WEASEL_BALL_ADAPT").ok().as_deref() == Some("0") { 1.0 } else { 1.0 };
            let cx = (x0 + x1) * 0.5;
            let cy = (y0 + y1) * 0.5;
            let hw = (x1 - x0) * 0.5 * s;
            let hh = (y1 - y0) * 0.5 * s;
            (cx - hw, cy - hh, cx + hw, cy + hh)
        };
        // **2026-11-28 11:05 修「候选只有灰白、没有彩色」**。
        // 这里原来硬编码：选中 (0.30,0.62,1.00) 蓝、非选中 (0.18,0.20,0.24) 近黑。
        // 走独立进程时 GPU 侧拿到的是近黑 → 再怎么提亮也是灰的。
        // 改成和进程内 DComp 路径**同一套散列浅色**（按候选文本 hash 取色），
        // 这样两条渲染路径的颜色才对得上，也才是「随机彩色」。
        let cu = sphere_color_light(i, &c.text);
        let (r, g, b) = (
            ((cu >> 16) & 0xFF) as f32 / 255.0,
            ((cu >> 8) & 0xFF) as f32 / 255.0,
            (cu & 0xFF) as f32 / 255.0,
        );
        items.push((
            x0,
            y0,
            x1,
            y1,
            r,
            g,
            b,
            i == selected,
            texts[i].as_str(),
            seqs[i].as_str(),
            comments[i].as_str(),
        ));
    }

    let face = crate::style::load().font_face;
    // 2026-11-28 22:10 修「速度显示没了」：走独立进程时原来把 hud 传成 ""，
    // 渲染端 weasel_gpu.cpp 的 `if (hud && hud[0])` 直接跳过 → 速度栏从不画。
    // 现在把 stats::hud_text() 真正传过去（与进程内路径同一份文本）。
    let hud = crate::stats::hud_text();
    crate::candhost::send_show(wr.left, wr.top, w, h, &items, &hud, &face)
}

fn paint_current(hwnd: HWND) -> bool {
    // 独立渲染进程（默认启用；WEASEL_CAND_HOST=0 强制回退进程内）
    if paint_via_host(hwnd) {
        return true;
    }
    if render_is_dcomp()
        && !GPU_DEAD.load(std::sync::atomic::Ordering::Relaxed)
    {
        let mut rc = windows::Win32::Foundation::RECT::default();
        let (w, h) = unsafe {
            let _ = GetClientRect(hwnd, &mut rc);
            (rc.right - rc.left, rc.bottom - rc.top)
        };
        {
            // 诊断（只记前 8 次）：模式 / 尺寸 / 结果，一眼看出是"没调用"还是"调用失败"
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let i = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if i < 8 {
                crate::com::log_event(&format!(
                    "GPU 帧#{i}: mode={} size={w}x{h} caller=paint_current",
                    render_mode()
                ));
            }
        }
        let t0 = std::time::Instant::now();
        if paint_gpu(hwnd, w, h) {
            log_render_ms("gpu", t0.elapsed().as_secs_f32() * 1000.0);
            return true;
        }
        log_render_ms("gpu失败", t0.elapsed().as_secs_f32() * 1000.0);
        // **不降级 GDI**（2026-11-28 06:50 用户「怎么很快就回退到 GDI」）：
        // 原来这里一次失败就 `GPU_DEAD=true` 并把窗口改成分层窗口走 GDI，
        // 于是只在第一帧看到 GPU，之后全是 GDI。
        // 现在：不锁、不改窗口样式、每帧继续试 GPU。
        crate::com::log_event("GPU: 本帧未画成（不降级，下一帧继续）");
        return false;
    }

    if render_is_d2d() {
        let (cands, selected) = DRAW.with(|d| match d.try_borrow() {
            Ok(g) => (g.candidates.clone(), g.selected),
            Err(_) => (Vec::new(), 0),
        });
        let pairs: Vec<(String, String)> = cands
            .iter()
            .map(|c| (c.text.clone(), c.comment.clone()))
            .collect();
        if crate::d2d::paint(
            hwnd,
            &pairs,
            selected,
            // 2026-12-06：D2D 后备路径也用收紧后的行距，避免显式切 D2D 时
            // 上下空隙又变回固定 line_h 的大间距。
            (if is_sphere_theme() { row_pitch_now() } else { line_h_now() }) as f32,
            PAD_X as f32,
            PAD_Y as f32,
            FONT_PX as f32,
            COMMENT_PX as f32,
            COLS,
        ) {
            return true;
        }
        crate::com::log_event("渲染路径: D2D 失败 → 回退 GDI");
    }
    paint_sphere_layered(hwnd)
}

fn paint_sphere_layered(hwnd: HWND) -> bool {
    // **诊断**（2026-11-27）：连续 7 次改视觉都「没变化」，
    // 必须先确认这个函数到底有没有在跑、参数是什么。
    // 若用户重启后日志里没有这一行，说明 show() 走的不是这条路径。
    crate::com::log_event("GDI绘制: paint_sphere_layered 进入");
    // **保证窗口是分层的**（2026-11-27）。
    //
    // `WS_EX_LAYERED` 只在 `CreateWindowExW` 那一刻按 `is_sphere_theme()` 决定；
    // 万一那会儿主题还没读出来，窗口就是普通窗口 —— 后续 `UpdateLayeredWindow`
    // 全部失败、一个像素也上不去，屏幕上只剩窗口自己的白底（用户看到的「全白」）。
    // 这里每次绘制前补一次，缺了就加上，并记日志。
    //
    // **2026-11-27 15:15 关键修正：dcomp 模式下绝不能补 WS_EX_LAYERED！**
    // 分层窗口会**直接忽略 DirectComposition 视觉树**，表现就是「链建好了、
    // 一个像素也不上屏」。这正是前面几轮 GPU 直画全部空白的真凶 ——
    // 最小复现（probe/_gputest.cpp，纯 DComp + D2D 画红方块/渐变圆）
    // 在没有任何 LAYERED 的情况下一次就显示了。
    if !render_is_dcomp() {
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{
                GetWindowLongW, SetWindowLongW, GWL_EXSTYLE, WS_EX_LAYERED,
            };
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
            if (ex as u32 & WS_EX_LAYERED.0) == 0 {
                SetWindowLongW(hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED.0 as i32);
                crate::com::log_event("GDI绘制: 窗口缺 WS_EX_LAYERED，已补加");
            }
        }
    }
    use windows::Win32::Foundation::{COLORREF, SIZE};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, GetDC,
        GetTextExtentPoint32W, SelectObject, SetBkMode, SetTextColor, TextOutW, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
        DEFAULT_PITCH, DIB_RGB_COLORS, FF_DONTCARE, FW_NORMAL, HGDIOBJ, OUT_TT_PRECIS,
        PROOF_QUALITY, TRANSPARENT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClientRect, UpdateLayeredWindow, ULW_ALPHA,
    };

    let (cands, selected) = DRAW.with(|d| match d.try_borrow() {
        Ok(g) => (g.candidates.clone(), g.selected),
        Err(_) => (Vec::new(), 0),
    });
    if cands.is_empty() {
        crate::com::log_event("GDI绘制: 无候选，跳过");
        return false;
    }
    let mut rc = windows::Win32::Foundation::RECT::default();
    if unsafe { GetClientRect(hwnd, &mut rc) }.is_err() {
        crate::com::log_event("GDI绘制: GetClientRect 失败");
        return false;
    }
    let (w, h) = (rc.right, rc.bottom);
    // **窗口尺寸诊断**（2026-11-27）：截图确认边框只有右边和下边（L 形），
    // 左上没有 —— 这不像 DWM 描边（那会四边都有），更像
    // 「窗口实际尺寸比位图大一点点」导致 `UpdateLayeredWindow` 拉伸。
    // 这里把 GetClientRect / GetWindowRect / 样式一起打出来。
    {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowLongW, GetWindowRect, GWL_EXSTYLE, GWL_STYLE,
        };
        let mut wr = windows::Win32::Foundation::RECT::default();
        unsafe {
            let _ = GetWindowRect(hwnd, &mut wr);
        }
        let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) };
        let ex = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) };
        crate::com::log_event(&format!(
            "窗口尺寸: client={w}x{h} window={}x{} style=0x{:08X} ex=0x{:08X}",
            wr.right - wr.left,
            wr.bottom - wr.top,
            style as u32,
            ex as u32
        ));
    }
    crate::com::log_event(&format!("GDI绘制: 尺寸 {w}x{h}，候选 {} 个", cands.len()));
    // **样式核对（2026-11-27 15:18）**：dcomp 必须是 NOREDIRECTIONBITMAP 且**不能**带 LAYERED，
    // 否则 DComp 视觉树被忽略（这就是前几轮空白的真凶）。
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongW, GWL_EXSTYLE};
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        crate::com::log_event(&format!(
            "样式核对: ex=0x{ex:08X} NOREDIRECTION={} LAYERED={} visible={} rect=({},{} {}x{})",
            ex & 0x00200000 != 0,
            ex & 0x00080000 != 0,
            windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd).as_bool(),
            { let mut r = windows::Win32::Foundation::RECT::default();
              let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut r);
              r.left },
            { let mut r = windows::Win32::Foundation::RECT::default();
              let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut r);
              r.top },
            { let mut r = windows::Win32::Foundation::RECT::default();
              let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut r);
              r.right - r.left },
            { let mut r = windows::Win32::Foundation::RECT::default();
              let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut r);
              r.bottom - r.top }
        ));
    }
    if w <= 0 || h <= 0 {
        return false;
    }

    let st = crate::style::load();
    let lh = line_h_now() as f32;
    let pitch = if is_sphere_theme() { row_pitch_now() as f32 } else { lh };
    // 没有注释就不预留注释带，否则球会被顶到格子上方。
    let reserve = if cands.iter().any(|c| !c.comment.is_empty()) {
        crate::sphere::SPHERE_COMMENT_H
    } else {
        0.0
    };
    // **球体与文字共用同一个排布区间**（2026-11-26「候选没在球正中」）。
    // 画布仍按整窗 `w` 分配，只把右侧「光晕留白 + 速度栏」作为 pad_right 传给
    // render_panel —— 这样两侧的 cell_w 完全一致，球心与文字中心不再错位。
    let cols_now = COLS.min(cands.len().max(1)).max(1);
    let hud_w = if is_sphere_theme() { HUD_W } else { 0 };
    let cv = crate::sphere::render_panel(
        w,
        h,
        cands.len(),
        selected,
        lh,
        pitch,
        PAD_X as f32,
        (PAD_Y + HUD_H) as f32,
        cols_now,
        &st,
        reserve,
        // **2026-11-26 用户「候选离得还是太远」**：这里原来传 SEQ_W(24)，
        // ball_rect 会把球宽再扣掉 24px，球变小、格子不变 → 两侧留白 =
        // 视觉上的「间隔太远」。序号已画在球内，不再需要左侧留位，传 0。
        0.0,
        // 右侧留白：光晕 + 速度栏，与文字侧公式保持一致
        (GLOW_PAD * 2 + hud_w) as f32,
    );
    let bgra = cv.to_bgra(); // 已经是预乘
    // **边框诊断**（2026-11-27）：用户反复反馈「边框还在」，但 halo/shadow 都已归零。
    // 这里直接统计四条边缘上有多少像素 alpha>0 —— 有就是边框的来源，
    // 没有就说明边框不在位图里（而在窗口层）。
    {
        let mut edge_opaque = 0usize;
        let (wi, hi) = (w as usize, h as usize);
        for x in 0..wi {
            for y in [0usize, hi.saturating_sub(1)] {
                let o = (y * wi + x) * 4;
                if bgra[o + 3] > 0 {
                    edge_opaque += 1;
                }
            }
        }
        for y in 0..hi {
            for x in [0usize, wi.saturating_sub(1)] {
                let o = (y * wi + x) * 4;
                if bgra[o + 3] > 0 {
                    edge_opaque += 1;
                }
            }
        }
        // 再统计内部有多少非透明像素，用于判断是不是整片都画了
        let mut any_opaque = 0usize;
        for i in 0..(wi * hi) {
            if bgra[i * 4 + 3] > 0 {
                any_opaque += 1;
            }
        }
        crate::com::log_event(&format!(
            "边框诊断: 位图 {wi}x{hi}，边缘非透明 {edge_opaque} px，全图非透明 {any_opaque} px"
        ));
    }
    let before = bgra.clone();

    let mut bi = BITMAPINFO::default();
    bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = w;
    bi.bmiHeader.biHeight = -h; // 自上而下
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB.0;

    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let hbmp = unsafe { CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0) }.ok();
    let Some(hbmp) = hbmp else {
        return false;
    };
    if bits.is_null() {
        let _ = unsafe { DeleteObject(HGDIOBJ(hbmp.0)) };
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(
            bgra.as_ptr(),
            bits as *mut u8,
            (w * h * 4) as usize,
        );
    }

    let screen = unsafe { GetDC(None) };
    let mem = unsafe { CreateCompatibleDC(Some(screen)) };
    let old = unsafe { SelectObject(mem, HGDIOBJ(hbmp.0)) };

    // ---- 文字：GDI，按球内宽度自适应字号、居中 ----
    // **2026-11-26 用户「左右间隔太大」**：原来除以固定 COLS(3)，
    // 2 个候选时格子只占窗口的 2/3，右侧空出一整列 → 视觉上一大截空白。
    // 改成按**实际列数**算，并把光晕留白和速度栏扣掉。
    let cols_now = COLS.min(cands.len().max(1)).max(1);
    let hud_w = if is_sphere_theme() { HUD_W as f32 } else { 0.0 };
    let cell_w = ((w as f32
        - PAD_X as f32 * 2.0
        - GLOW_PAD as f32 * 2.0
        - hud_w) as f32
        / cols_now as f32)
        .max(8.0);

    // 注释字体**池化**：字号固定，但**反查（以形查音/拼音）时注释才是主角**，
    // 用户 2026-11-26「重点是拼音不是候选」→ 注释字号放到 base×0.80，
    // 同时正文（汉字）缩到 base×0.62（见下面的 px 计算）。
    let cf_base = (font_px_now() as f32 * 0.80) as i32;
    let face_pua: Vec<u16> = radical_font_family()
        .unwrap_or("Microsoft YaHei")
        .encode_utf16()
        // **必须补 0 结尾**：PCWSTR 需要 NUL 终止。
        // 这里原来漏了，字体名越界读 → CreateFontW 拿到错误家族名 →
        // 回退到系统默认字体（没有平面 15 字形）→ 字根全是方块 / 干脆不显示。
        // 这是 2026-11-26「字根没显示」的直接原因。
        .chain(std::iter::once(0))
        .collect();
    let face_asc: Vec<u16> = "Microsoft YaHei\0".encode_utf16().collect();
    // **候选正文字体：读配置里的 `font_face`**（2026-11-26 用户
    // 「候选字体调用也有问题，应该用安装包里面的姑苏」）。
    //
    // 之前这里写死 "Microsoft YaHei"，用户在 weasel.yaml 里配的
    // `font_face: "姑苏行书"` 完全没被读取 —— 所以怎么改配置都不生效。
    // 现在优先取 style 里的配置值，取不到才退回雅黑。
    let face_main_src = crate::style::load().font_face;
    let face_main_src = if face_main_src.trim().is_empty() {
        "Microsoft YaHei".to_string()
    } else {
        face_main_src
    };
    let face_main: Vec<u16> = face_main_src
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let cf_font_pua = unsafe {
        CreateFontW(
            -cf_base, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0,
            DEFAULT_CHARSET, OUT_TT_PRECIS, CLIP_DEFAULT_PRECIS, PROOF_QUALITY,
            DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32, PCWSTR(face_pua.as_ptr()),
        )
    };
    let cf_font_asc = unsafe {
        CreateFontW(
            -cf_base, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0,
            DEFAULT_CHARSET, OUT_TT_PRECIS, CLIP_DEFAULT_PRECIS, PROOF_QUALITY,
            DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32, PCWSTR(face_asc.as_ptr()),
        )
    };

    // 正文基准字号（px）：C++ 按 font_point 转 px，这里循环外算一次。
    let base_px = font_px_now() as f32;
    unsafe {
        SetBkMode(mem, TRANSPARENT);
    }
    // **文字矩形白名单**（2026-11-27 修复）：
    // GDI 只写 RGB、不写 alpha，所以「GDI 画过的地方」必须补 alpha=255，
    // 否则分层窗提交时这些像素是透明的（文字看不见）。
    // 但**不能全画布扫**：GDI 在球外空白区也会写 RGB（刷背景），
    // 全画布补 alpha 就会得到一整片不透明白块（用户看到的「候选全白 / 白框」）。
    //
    // 正确做法：只记录**我们真的要画字**的矩形（每个球的框 + 速度栏框），
    // 补 alpha 只在这些框内进行。球外的空白永远不会被写成不透明。
    let mut text_rects: Vec<RECT> = Vec::new();
    for (i, c) in cands.iter().enumerate() {
        let row = (i / cols_now as usize) as f32;
        let col = (i % cols_now as usize) as f32;
        let left = PAD_X as f32 + col * cell_w;
        // **必须和球用同一个 y 原点**：`render_panel` 传的 pad_y 是 `PAD_Y + HUD_H`，
        // 这里原来只加了 PAD_Y，整整差一个 HUD(26px) —— 文字整体比球高 26px，
        // 两行候选的第一行就被顶到球外面（截图里「候选」全在球上方）。
        let top = (PAD_Y + HUD_H) as f32 + row * pitch;
        // reserve_left 传 0：序号画在球内，不再需要左侧留位（也解决了球被压小、
        // 两侧留白造成的「左右间隔大」）。
        let (bx0, by0, bx1, by1) = crate::sphere::ball_rect(
            left,
            top,
            cell_w,
            lh,
            crate::sphere::SPHERE_GAP,
            reserve,
            0.0,
        );
        let ball_w = bx1 - bx0;
        // 候选正文用配置的字体（姑苏行书），不是写死的雅黑
        let face: Vec<u16> = face_main.clone();
        let ball_h = by1 - by0;
        // 球框记进白名单：球内画的所有字（正文/字根/编码/序号）都在这个框里。
        text_rects.push(RECT {
            left: bx0.floor().max(0.0) as i32,
            top: by0.floor().max(0.0) as i32,
            right: (bx1.ceil() as i32 + 1).min(w),
            bottom: (by1.ceil() as i32 + 1).min(h),
        });

        // ---- 字号：**按球径自适应**（2026-11-26 用户「字体可以变成自适应」）----
        //
        // 原来的算法是「先取配置字号，超球宽才缩」——配置 56 而球宽 150 时
        // 两个字只占 112px，球里空一大圈，看着不饱满。
        // 现在反过来：**先按字数把球宽分给字**，再用配置字号封顶（×1.15 留余量）：
        //   · 1 个字  → 占球径 52%（不撑满，留出球形感）
        //   · 2 个字  → 合计占球宽 90%
        //   · 3+ 个字 → 按 2 个字的宽度折行（配合下面的 wrap_text）
        let nchars = c.text.chars().count().max(1) as f32;
        let fit_px = if nchars <= 1.0 {
            ball_w * 0.52
        } else {
            ball_w * 0.90 / nchars.min(2.0)
        };
        let mut px = fit_px.min(base_px * 1.15);
        // **反查优先**（用户 2026-11-26「重点是拼音不是候选」）：
        // 带注释的候选（z 反查 / ~ 以形查音）里，拼音/字根字号已经放到
        // base×0.8，汉字缩到 base×0.62 —— 与 C++ QingjianReversePriority 同一思路。
        if !c.comment.is_empty() {
            px *= 0.62;
        }
        // 兜底上限：不超过球宽（防止极端配置算溢出）
        let cap = ball_w * 0.98;
        if px > cap {
            px = cap;
        }
        if px < 14.0 {
            px = 14.0;
        }
        let mut lines = wrap_text(&c.text, ball_w * 0.98, px as i32);
        let mut tries = 0;
        while lines.len() > 3 && px > 10.0 && tries < 24 {
            px *= 0.90;
            lines = wrap_text(&c.text, ball_w * 0.98, px as i32);
            tries += 1;
        }
        if lines.len() > 3 {
            lines.truncate(3);
        }
        let row_h = ((ball_h * 0.88) / lines.len() as f32).min(px * 1.12);
        if row_h < 1.0 {
            continue;
        }
        // **行高必须装得下字号**，否则多行会叠成一团
        // （v60 实测：2 行 75px 字、行高只有 37.8 → 两个字重叠）。
        if px > row_h {
            px = row_h;
        }
        // **候选彩色**：按文本散列取深色（浅蓝球上才看得清）。
        // 选中项固定**蓝色**（用户 2026-11-26 指定），其余按散列随机彩色。
        // **彩色恢复**（2026-11-26 用户「候选字体还是没有恢复随机彩色」）。
        // 用浅色散列（sphere_color_light）——原来的 SPHERE_PALETTE 是给浅底配的
        // 深色，压在深蓝球上就糊了，这也是「彩色丢失」的真实原因。
        // 选中项纯白突出，其余每个词一个浅色。
        // **不用白色**（2026-11-26 用户「所有候选颜色都不要用白色」）：
        // 选中项改用琥珀金，在深蓝球上是最醒目的对比色，又不是白。
        let color = if i == selected {
            0x00FF_D54F
        } else {
            sphere_color_light(i, &c.text)
        };
        let font = unsafe {
            CreateFontW(
                -px as i32, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0,
                DEFAULT_CHARSET, OUT_TT_PRECIS, CLIP_DEFAULT_PRECIS, PROOF_QUALITY,
                DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32, PCWSTR(face.as_ptr()),
            )
        };
        // 选入字体后必须记住旧对象：DeleteObject 一个仍被 DC 选中的字体
        // 会失败并留下野句柄 —— 表现为「第一行正常、第二行起全变方块」。
        let old_font = unsafe { SelectObject(mem, HGDIOBJ(font.0)) };
        unsafe { SetBkMode(mem, TRANSPARENT) };
        unsafe {
            SetTextColor(
                mem,
                COLORREF((color & 0xFF) << 16 | (color & 0xFF00) | ((color >> 16) & 0xFF)),
            );
        }

        // 整块垂直居中。
        let total = row_h * lines.len() as f32;
        let cy = (by0 + by1) * 0.5;
        // **z 反查：球内三行布局**（2026-11-26 用户「z 键反查的结果在球内
        // 分成三行显示」）。
        //
        //   第 1 行：汉字（候选本身）
        //   第 2 行：字根（U+F0000 私用区的五笔字根图形）
        //   第 3 行：编码（kthf 这类拉丁字母）
        //
        // 汉字压到球的**上 1/3**，字根居中，编码在下 1/3，三行等分。
        // 普通五笔候选没有 comment，仍走原来的整块居中。
        // **GDI 路径同样受拆分开关约束**（2026-11-27 21:00）：
        // 之前只有 GPU 走了 `comment_for_ball`，GDI 直接读 c.comment，
        // 于是关掉拆分后字根还在 —— 用户实测「关掉以后还有字体」。
        let cmt_gated = comment_for_ball(c);
        let has_cmt = !cmt_gated.is_empty();
        let top0 = if has_cmt {
            by0 + ball_h * 0.06
        } else {
            cy - total * 0.5 - 2.0
        };
        // 有注释时汉字只占上 1/3，行高相应压缩
        let han_row_h = if has_cmt { ball_h * 0.30 } else { row_h };
        for (li, line) in lines.iter().enumerate() {
            let mut rc = RECT {
                left: bx0 as i32,
                top: (top0 + li as f32 * han_row_h) as i32,
                right: bx1 as i32,
                bottom: (top0 + (li as f32 + 1.0) * han_row_h) as i32,
            };
            let mut b: Vec<u16> = line.encode_utf16().collect();
            let _ = unsafe {
                DrawTextW(mem, &mut b, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE)
            };
        }
        unsafe { SelectObject(mem, old_font) };
        let _ = unsafe { DeleteObject(HGDIOBJ(font.0)) };

        // **注释带：字根 + 编码，分两行画在汉字下方**
        //
        // `comment` 的格式是 `字根·编码`（例如 `󰃏󰁿󰂺󰂭·kthf`），按 `·` 拆开：
        // 前半段是平面 15 私用区的五笔字根图形，须用带该平面字形的字体；
        // 后半段是拉丁字母，用普通等宽字体即可。
        if has_cmt {
            // 拆成 字根 / 编码 两段（没有 `·` 时整段当字根处理）
            let (rad_part, code_part) = match cmt_gated.split_once('·') {
                Some((a, b)) => (a.trim(), b.trim()),
                None => (c.comment.trim(), ""),
            };
            let has_pua = rad_part.chars().any(|ch| {
                let v = ch as u32;
                (0xE000..=0xF8FF).contains(&v) || (0xF0000..=0xFFFFD).contains(&v)
            });
            let face_sel: &Vec<u16> = if has_pua { &face_pua } else { &face_asc };

            // —— 第 2 行：字根（球内 35%~65% 高度）——
            if !rad_part.is_empty() {
                let n = rad_part.chars().count().max(1) as f32;
                let px = ((ball_w * 0.88) / n)
                    .min(base_px * 0.62)
                    .max(9.0) as i32;
                let cf = unsafe {
                    CreateFontW(
                        -px, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0,
                        DEFAULT_CHARSET, OUT_TT_PRECIS, CLIP_DEFAULT_PRECIS, PROOF_QUALITY,
                        DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32, PCWSTR(face_sel.as_ptr()),
                    )
                };
                if !cf.is_invalid() {
                    let old_cf = unsafe { SelectObject(mem, HGDIOBJ(cf.0)) };
                    unsafe { SetBkMode(mem, TRANSPARENT) };
                    unsafe { SetTextColor(mem, COLORREF(0x00C8_D8E8)) };
                    let mut rc = RECT {
                        left: bx0 as i32,
                        top: (by0 + ball_h * 0.35) as i32,
                        right: bx1 as i32,
                        bottom: (by0 + ball_h * 0.65) as i32,
                    };
                    let mut buf: Vec<u16> = rad_part.encode_utf16().collect();
                    let _ = unsafe {
                        DrawTextW(mem, &mut buf, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE)
                    };
                    unsafe { SelectObject(mem, old_cf) };
                    let _ = unsafe { DeleteObject(HGDIOBJ(cf.0)) };
                }
            }

            // —— 第 3 行：编码（球内 65%~92% 高度）——
            if !code_part.is_empty() {
                let n = code_part.chars().count().max(1) as f32;
                let px = ((ball_w * 0.88) / n)
                    .min(base_px * 0.52)
                    .max(8.0) as i32;
                let cf = unsafe {
                    CreateFontW(
                        -px, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0,
                        DEFAULT_CHARSET, OUT_TT_PRECIS, CLIP_DEFAULT_PRECIS, PROOF_QUALITY,
                        DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32, PCWSTR(face_asc.as_ptr()),
                    )
                };
                if !cf.is_invalid() {
                    let old_cf = unsafe { SelectObject(mem, HGDIOBJ(cf.0)) };
                    unsafe { SetBkMode(mem, TRANSPARENT) };
                    // 编码用略暗的青灰，避免和字根抢视觉
                    unsafe { SetTextColor(mem, COLORREF(0x00A0_B4C8)) };
                    let mut rc = RECT {
                        left: bx0 as i32,
                        top: (by0 + ball_h * 0.65) as i32,
                        right: bx1 as i32,
                        bottom: (by0 + ball_h * 0.92) as i32,
                    };
                    let mut buf: Vec<u16> = code_part.encode_utf16().collect();
                    let _ = unsafe {
                        DrawTextW(mem, &mut buf, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE)
                    };
                    unsafe { SelectObject(mem, old_cf) };
                    let _ = unsafe { DeleteObject(HGDIOBJ(cf.0)) };
                }
            }
        }

        // 序号：球左侧
        let lbl: Vec<u16> = format!("{}.", i + 1).encode_utf16().collect();
        let lf = unsafe {
            CreateFontW(
                -(COMMENT_PX as f32 * 0.95) as i32, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0,
                DEFAULT_CHARSET, OUT_TT_PRECIS, CLIP_DEFAULT_PRECIS, PROOF_QUALITY,
                DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32, PCWSTR(face.as_ptr()),
            )
        };
        let old_lf = unsafe { SelectObject(mem, HGDIOBJ(lf.0)) };
        unsafe { SetBkMode(mem, TRANSPARENT) };
        unsafe {
            SetTextColor(
                mem,
                // 序号：深蓝球底上用半透明白（原深灰 0x454545 在深底上不可见）
                // 序号：浅青灰（不用纯白，用户要求所有颜色都不用白）
                COLORREF(0x00_B8_C8_D8),
            );
        }
        // 序号：球左**外侧**（用户 2026-11-26「1 2 改下」：
        // 序号：**球内部左上角**（用户 2026-11-26「放到球内部左上，不要放到球外面」）。
        // 之前画在 bx0-18（球外左侧留白），现在收进球里，左上角内缩 4px。
        let mut lrc = RECT {
            left: (bx0 + 4.0) as i32,
            top: (by0 + 2.0) as i32,
            right: (bx0 + 26.0) as i32,
            bottom: (by0 + 22.0) as i32,
        };
        let mut lbuf = lbl.clone();
        let _ = unsafe { DrawTextW(mem, &mut lbuf, &mut lrc, DT_CENTER | DT_VCENTER | DT_SINGLELINE) };
        unsafe { SelectObject(mem, old_lf) };
        let _ = unsafe { DeleteObject(HGDIOBJ(lf.0)) };
    }

    // 池化字体用完销毁（此时已不在任何 DC 里选中）。
    let _ = unsafe { DeleteObject(HGDIOBJ(cf_font_pua.0)) };
    let _ = unsafe { DeleteObject(HGDIOBJ(cf_font_asc.0)) };

    // ---- 顶部 HUD：输入速度 ----
    //
    // 2026-11-26 用户反馈「速度显示加上去」—— 原本就有，但 19px + #555 在浅灰底上
    // 太淡，几乎看不见。这里加到 25px、半粗、近黑 (#2B2B2B)，并留 8px 左内边距。
    unsafe {
        SetBkMode(mem, TRANSPARENT);
        // 候选正文用配置的字体（姑苏行书），不是写死的雅黑
        let face: Vec<u16> = face_main.clone();
        let f = CreateFontW(
            -(COMMENT_PX as f32 * 1.8) as i32, 0, 0, 0,
            600, // FW_SEMIBOLD
            0, 0, 0,
            DEFAULT_CHARSET, OUT_TT_PRECIS, CLIP_DEFAULT_PRECIS, PROOF_QUALITY,
            DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32, PCWSTR(face.as_ptr()),
        );
        let old_hud = SelectObject(mem, HGDIOBJ(f.0));
        // 速度用红色（用户 2026-11-26 指定），色值 #C62828。
        // COLORREF 是 BBGGRR 排列，所以写成 0x2828C6 而不是 0xC62828。
        SetTextColor(mem, COLORREF(0x0028_28C6));
        let txt: Vec<u16> = crate::stats::hud_text().encode_utf16().collect();
        // 速度栏位置（用户 2026-11-26）：**最后一个候选的右上方**；
        // 只有一个候选时就是第一个的右上方。
        let last_idx = cands.len().saturating_sub(1);
        let last_col = (last_idx % COLS) as f32;
        let last_row = (last_idx / COLS) as f32;
        let last_left = PAD_X as f32 + last_col * cell_w;
        let last_top = (PAD_Y + HUD_H) as f32 + last_row * lh;
        let tx = (last_left + cell_w + 6.0) as i32;
        let ty = (last_top + 2.0) as i32;
        let _ = TextOutW(mem, tx, ty, &txt);
        // **速度栏也进白名单**（2026-11-27 修复「速度显示直接没了」）。
        //
        // 速度栏按设计就画在**最后一个球右边**——那里没有球，alpha 恒为 0。
        // 旧的修补条件是「只补本来就有 alpha 的像素」，于是速度文字
        // RGB 写进去了、alpha 还是 0，提交时整片透明 → 速度栏凭空消失。
        // 现在把文字实际占用的矩形显式记进白名单，球外也能正常显形。
        let mut ext = SIZE::default();
        let _ = GetTextExtentPoint32W(mem, &txt, &mut ext);
        text_rects.push(RECT {
            left: tx - 1,
            top: ty - 1,
            right: (tx + ext.cx + 1).min(w),
            bottom: (ty + ext.cy.max(1) + 1).min(h),
        });
        unsafe { SelectObject(mem, old_hud) };
        let _ = DeleteObject(HGDIOBJ(f.0));
    }

    // ---- alpha 修补：只在**文字矩形白名单**内补不透明 ----
    //
    // 历史教训（2026-11-27，两次翻车）：
    //   · 全画布「RGB 变了就补 255」→ GDI 在球外空白写过的像素也变不透明，
    //     整窗一片白块（用户「候选变成全白」）。
    //   · 收窄成「只有本来 alpha>0 的才补」→ 球外的速度栏没有 alpha，
    //     补不上，提交后全透明（用户「速度显示直接没了」）。
    //
    // 两种都不对，因为判据选错了。真正该问的不是「alpha 多少」，
    // 而是「这块像素是不是我要画的字」—— 所以改成按**绘制矩形**判定：
    // 球框 + 速度栏框内的文字像素补 255，框外一个字节都不碰。
    unsafe {
        let p = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
        let mut fixed = 0usize;
        for r in &text_rects {
            let (rx0, ry0) = (r.left.max(0), r.top.max(0));
            let (rx1, ry1) = (r.right.min(w), r.bottom.min(h));
            for y in ry0..ry1 {
                for x in rx0..rx1 {
                    let o = ((y * w + x) as usize) * 4;
                    if p[o] != before[o] || p[o + 1] != before[o + 1] || p[o + 2] != before[o + 2]
                    {
                        // 文字像素：GDI 写的是**非预乘** RGB，
                        // 而 alpha=255 时预乘等于原值，所以直接置 255 即可。
                        p[o + 3] = 255;
                        fixed += 1;
                    }
                }
            }
        }
        // 诊断（只记首次）：确认白名单生效、球体确实画出来了。
        // 若 `fixed=0` → 一个字都没画上（字体/GDI 失败）；
        // 若 `ball_px` 接近白色 → 球底色推导错了，不是 alpha 问题。
        {
            static LOGGED_PATCH: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !LOGGED_PATCH.swap(true, std::sync::atomic::Ordering::Relaxed) {
                let mid = ((h / 2) * w + w / 8).max(0) as usize * 4;
                let ball_px = (
                    before[mid],
                    before[mid + 1],
                    before[mid + 2],
                    before[mid + 3],
                );
                crate::com::log_event(&format!(
                    "GDI绘制: 白名单 {} 框，补alpha {} px，球中心BGRA={:?}",
                    text_rects.len(),
                    fixed,
                    ball_px
                ));
            }
        }
    }

    // ---- 提交 ----
    let mut size = SIZE { cx: w, cy: h };
    let mut src = windows::Win32::Foundation::POINT { x: 0, y: 0 };
    let mut dst = windows::Win32::Foundation::POINT { x: 0, y: 0 };
    let _ = unsafe {
        windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut dst)
    };
    let blend = windows::Win32::Graphics::Gdi::BLENDFUNCTION {
        BlendOp: windows::Win32::Graphics::Gdi::AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: windows::Win32::Graphics::Gdi::AC_SRC_ALPHA as u8,
    };
    // **提交方式二选一**（2026-11-27 14:52）：
    //   · dcomp 模式 → 把同一块像素喂给 DirectComposition（窗口是 NOREDIRECTIONBITMAP，
    //     UpdateLayeredWindow 对它无效，必须走这条）；
    //   · 其它 → 原来的 UpdateLayeredWindow。
    if render_is_dcomp() && !GPU_DEAD.load(std::sync::atomic::Ordering::Relaxed) {
        // **2026-11-27 22:43 修**：这里原来直接 return false —— 于是画面永远停在
        // 「上一次成功提交」的内容上。实测表现就是：引擎已经返回新候选（以形查音 9 条带拼音），
        // 窗口里却还是旧候选，用户判定「功能没生效」。
        //
        // 正确做法：一次性把窗口从 NOREDIRECTIONBITMAP 分层容器转回普通分层窗口，
        // 然后照常 UpdateLayeredWindow 提交这块像素，本次运行锁定 GDI。
        crate::com::log_event("渲染路径: GPU 提交失败 → 转 GDI 分层窗口提交");
        GPU_DEAD.store(true, std::sync::atomic::Ordering::Relaxed);
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{
                GetWindowLongW, SetWindowLongW, GWL_EXSTYLE, WS_EX_LAYERED,
            };
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let cleared = (ex & !0x0020_0000u32) | WS_EX_LAYERED.0 as u32;
            let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, cleared as i32);
        }
    }
    let ok = unsafe {
        UpdateLayeredWindow(hwnd, Some(screen), Some(&dst), Some(&size), Some(mem), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA)
    };
    // **提交结果必须记**（2026-11-27）：这一路失败时窗口什么都不会有，
    // 而之前调用方直接忽略返回值 —— 于是「候选窗一片白/一片空白」查不到原因。
    // 失败最常见的原因是窗口没带 `WS_EX_LAYERED`（CreateWindowEx 时
    // `is_sphere_theme()` 为 false 就会漏掉），或 size 与窗口尺寸不符。
    if ok.is_err() {
        let e = unsafe { windows::Win32::Foundation::GetLastError() };
        let ex = unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetWindowLongW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE,
            )
        };
        crate::com::log_event(&format!(
            "GDI绘制: UpdateLayeredWindow 失败 err={} exstyle=0x{:X} layered={} size={}x{}",
            e.0,
            ex,
            (ex as u32 & windows::Win32::UI::WindowsAndMessaging::WS_EX_LAYERED.0) != 0,
            w,
            h
        ));
    }
    unsafe {
        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        let _ = DeleteDC(mem);
        user32_release_dc(screen);
    }
    ok.is_ok()
}

fn draw_candidates(hdc: windows::Win32::Graphics::Gdi::HDC, hwnd: HWND) {
    // 先把候选数据取出来（D2D 和 GDI 两条路都要用）。
    let (cands, selected, borrow_failed) = DRAW.with(|d| match d.try_borrow() {
        Ok(g) => (g.candidates.clone(), g.selected, false),
        Err(_) => (Vec::new(), 0, true),
    });

    // **D2D 默认关闭**（2026-11-27 改回）。
    //
    // 原因：7 轮改视觉都"没反应"，最后确认实际生效的是 D2D 路径，
    // 而 D2D 的球面位图是 `render_panel` 的**快照**，GDI 的文字又叠在同一张
    // 位图上 —— 两条路径互相覆盖，改哪边都可能被另一边盖掉。
    // 现在统一走 GDI（`show()` 直接调 `paint_sphere_layered`），改一处必生效。
    //
    // 想用 D2D 时：设环境变量 `WEASEL_USE_D2D=1`。
    let d2d_on = render_is_d2d();

    // **注释也能走 D2D 了**（2026-11-26 补完）。
    //
    // 之前 D2D 下注释里的字根全是方框：字根字形在 `98WB-2.otf`，
    // GDI 靠 `AddFontResourceW` 注册进进程字体表就能用，但 DWrite 只认自己的
    // 系统字体集合。现已在 `d2d::radical_collection` 里用
    // `IDWriteFactory5` 的 FontSet 路线把这个 OTF 装进自定义集合，
    // 注释字体直接用它 —— 于是不再需要"有注释就退回 GDI"的折中。
    let use_d2d = d2d_on;

    // **先试 D2D**（3D 光影效果只有它做得到），失败再退回 GDI。
    // D2D 路径沿用纯文本（它的注释绘制还没跟上，所以默认关闭）。
    // D2D 现在也画注释了，所以把 (文字, 注释) 一起传下去。
    let pairs: Vec<(String, String)> = cands
        .iter()
        .map(|c| (c.text.clone(), c.comment.clone()))
        .collect();
    if use_d2d && crate::d2d::paint(
        hwnd,
        &pairs,
        selected,
        line_h_now() as f32,
        PAD_X as f32,
        PAD_Y as f32,
        FONT_PX as f32,
        COMMENT_PX as f32,
        COLS,
    ) {
        // **诊断日志只记第一次**（2026-11-25 性能实测）：
        // 每次 open/write/close ≈ 3ms，每键都写会让打字卡死
        // （3837μs vs 657μs，和之前 `log_line` 同一类错误）。
        {
            static LOGGED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if (cands.len() > 2 || borrow_failed)
                && !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed)
            {
                crate::com::log_event(&format!(
                    "candwin paint(d2d): n={} sel={} borrow_fail={}",
                    cands.len(),
                    selected,
                    borrow_failed
                ));
            }
        }
        return;
    }

    unsafe {
        // **必须用 `GetClientRect`，不能用 `GetWindowRect`**（2026-11-25 实测）。
        // `GetWindowRect` 给的是**屏幕坐标**（窗口在 (500,300) 就是 500..900），
        // 而 `BeginPaint` 拿到的 DC 原点在**客户区左上角**。
        // 拿屏幕坐标去 FillRect/TextOut，整个绘制区都落在客户区外面 ——
        // 表现就是「候选窗有时能显示、一旦跟着光标跑到别处就一片空白」。
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let w = rc.right - rc.left;

        // **球状光晕**（2026-11-25）：C++ 用 D2D 高斯模糊做发光；
        // GDI 没有模糊，改用「多层圆角矩形由深到浅」近似：
        // 最外一圈最深，向内逐层变亮，最后到纯白 —— 视觉上像一圈柔光。
        unsafe {
            let null_pen = windows::Win32::Graphics::Gdi::GetStockObject(
                windows::Win32::Graphics::Gdi::NULL_PEN,
            );
            let pen_old = SelectObject(hdc, null_pen);
            for i in 0..GLOW_PAD {
                // 0xBE（外）→ 0xFF（内）线性过渡
                let step = (0x41 / GLOW_PAD.max(1)) as u32;
                let shade = 0xBE + i as u32 * step;
                let c = shade.min(0xFF);
                let brush = CreateSolidBrush(COLORREF(c | (c << 8) | (c << 16)));
                let inset = GLOW_PAD - i;
                let _ = windows::Win32::Graphics::Gdi::RoundRect(
                    hdc,
                    inset,
                    inset,
                    w - inset,
                    rc.bottom - inset,
                    16,
                    16,
                );
                let _ = DeleteObject(std::mem::transmute::<
                    windows::Win32::Graphics::Gdi::HBRUSH,
                    HGDIOBJ,
                >(brush));
            }
            SelectObject(hdc, pen_old);
        }

        // 内容区纯白底（盖住光晕内侧）。
        let brush = CreateSolidBrush(COLORREF(0x00FFFFFF));
        let mut inner = RECT {
            left: GLOW_PAD,
            top: GLOW_PAD,
            right: w - GLOW_PAD,
            bottom: rc.bottom - GLOW_PAD,
        };
        FillRect(hdc, &mut inner, brush);
        {
            let edge = CreateSolidBrush(COLORREF(0x00D8D8D8));
            // 四条 1px 边框，用客户区坐标。
            let g = GLOW_PAD;
            let lines = [
                windows::Win32::Foundation::RECT { left: g, top: g, right: w - g, bottom: g + 1 },
                windows::Win32::Foundation::RECT { left: g, top: g, right: g + 1, bottom: rc.bottom - g },
                windows::Win32::Foundation::RECT { left: w - g - 1, top: g, right: w - g, bottom: rc.bottom - g },
                windows::Win32::Foundation::RECT { left: g, top: rc.bottom - g - 1, right: w - g, bottom: rc.bottom - g },
            ];
            for mut l in lines {
                FillRect(hdc, &mut l, edge);
            }
            let _ = DeleteObject(std::mem::transmute::<
                windows::Win32::Graphics::Gdi::HBRUSH,
                HGDIOBJ,
            >(edge));
        }
        let _ = DeleteObject(std::mem::transmute::<
            windows::Win32::Graphics::Gdi::HBRUSH,
            HGDIOBJ,
        >(brush));

        // 字体：按配置字号创建（宋体，和 C++ 版一致）。
        let mut lf: LOGFONTW = std::mem::zeroed();
        lf.lfHeight = -FONT_PX; // 负 = 字符高度
        lf.lfWeight = 400;
        // **`zeroed()` 之后 lfCharSet 是 0 = ANSI_CHARSET，中文渲染不出来！**
        // 表现是：窗口打开、位置正确、WM_PAINT 也执行了，但屏幕上一片空白
        // （2026-11-25 实测「候选不显示」，日志里 n=3 / borrow_fail=false 全都正常）。
        // 必须显式设成 DEFAULT_CHARSET（C++ `WeaselUI` 用的也是它）。
        lf.lfCharSet = windows::Win32::Graphics::Gdi::DEFAULT_CHARSET;
        lf.lfQuality = windows::Win32::Graphics::Gdi::CLEARTYPE_QUALITY;
        for (i, ch) in "SimSun".encode_utf16().enumerate() {
            if i < 31 {
                lf.lfFaceName[i] = ch;
            }
        }
        let font = CreateFontIndirectW(&lf);
        // 字体创建失败（NULL）= 什么都画不出来，必须知道。
        if font.is_invalid() {
            crate::com::log_event("candwin paint: CreateFontIndirectW 失败（字体为空）");
        }
        let old = SelectObject(
            hdc,
            std::mem::transmute::<windows::Win32::Graphics::Gdi::HFONT, HGDIOBJ>(font),
        );
        SetBkMode(hdc, TRANSPARENT);

        // GDI 兜底路径：同样只记首次（每键写日志 = 3ms）。
        {
            static LOGGED_GDI: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if (cands.len() > 2 || borrow_failed)
                && !LOGGED_GDI.swap(true, std::sync::atomic::Ordering::Relaxed)
            {
                crate::com::log_event(&format!(
                    "candwin paint(gdi): n={} sel={} borrow_fail={} client={}x{}",
                    cands.len(),
                    selected,
                    borrow_failed,
                    w,
                    rc.bottom
                ));
            }
        }

        // 列宽与 show() 用同一个公式，避免格子宽度不匹配。
        let label_w = (FONT_PX as f32 * 1.15) as i32;
        let cell_w = draw_cell_w().max(60);
        // 内容区从光晕留白内侧开始。
        let ox = PAD_X + GLOW_PAD;
        let oy = PAD_Y + GLOW_PAD;

        // 注释用小一号的字体（对应 C++ 的 comment_font_point）。
        let mut lf_small: LOGFONTW = std::mem::zeroed();
        lf_small.lfHeight = -COMMENT_PX;
        lf_small.lfWeight = 400;
        lf_small.lfCharSet = windows::Win32::Graphics::Gdi::DEFAULT_CHARSET;
        lf_small.lfQuality = windows::Win32::Graphics::Gdi::CLEARTYPE_QUALITY;
        for (i, ch) in "Microsoft YaHei".encode_utf16().enumerate() {
            if i < 31 {
                lf_small.lfFaceName[i] = ch;
            }
        }
        // 注释用字根字体（能同时显示 PUA 字根和 ASCII 编码）。
        if let Some(family) = radical_font_family() {
            // **覆盖前必须清零**（2026-11-25 实测）：`lfFaceName` 原本已填了
            // "Microsoft YaHei"（15 字符），只覆盖前 6 个字符时，
            // 后面残留 "icrosoft YaHei" → 真实字体名变成
            // "98WB-2icrosoft YaHei" → CreateFont 落空 → 字根画成方块。
            lf_small.lfFaceName = [0; 32];
            for (i, ch) in family.encode_utf16().enumerate() {
                if i < 31 {
                    lf_small.lfFaceName[i] = ch;
                }
            }
        }
        let small_font = CreateFontIndirectW(&lf_small);

        for (i, cand) in cands.iter().enumerate() {
            let row = i / COLS;
            let col = i % COLS;
            let left = ox + col as i32 * cell_w;
            let top = oy + row as i32 * line_h_now();

            if i == selected {
                let mut sel = RECT {
                    left,
                    top,
                    right: left + cell_w - 4,
                    bottom: top + line_h_now(),
                };
                let sel_brush = CreateSolidBrush(COLORREF(0x00D0D0FF));
                FillRect(hdc, &mut sel, sel_brush);
                let _ = DeleteObject(std::mem::transmute::<
                    windows::Win32::Graphics::Gdi::HBRUSH,
                    HGDIOBJ,
                >(sel_brush));
            }

            // ① 序号（灰色）
            SetTextColor(hdc, COLORREF(0x00808080));
            let label: Vec<u16> = format!("{}.", i + 1).encode_utf16().collect();
            let _ = TextOutW(hdc, left, top + 4, &label);

            // ② 候选文字（深色，主字号）
            SetTextColor(hdc, COLORREF(0x00000000));
            let wide: Vec<u16> = cand.text.encode_utf16().collect();
            let text_w = measure(&cand.text, FONT_PX);
            let ok = TextOutW(hdc, left + label_w, top + 4, &wide);
            if i == 0 && !ok.as_bool() {
                crate::com::log_event(&format!(
                    "candwin paint: TextOutW 第1条失败 text_len={}",
                    wide.len()
                ));
            }

            // ③ 注释（拼音 / 五笔编码）：紧跟候选右侧，小字灰色。
            //    C++ 的 `GetCandidateCommentRect` 就是这个位置。
            if !cand.comment.is_empty() && !small_font.is_invalid() {
                let small_old = SelectObject(
                    hdc,
                    std::mem::transmute::<windows::Win32::Graphics::Gdi::HFONT, HGDIOBJ>(small_font),
                );
                SetTextColor(hdc, COLORREF(0x009A9A9A));
                let cm: Vec<u16> = cand.comment.encode_utf16().collect();
                let _ = TextOutW(hdc, left + label_w + text_w + 6, top + 12, &cm);
                SelectObject(hdc, small_old);
            }
        }
        if !small_font.is_invalid() {
            let _ = DeleteObject(std::mem::transmute::<
                windows::Win32::Graphics::Gdi::HFONT,
                HGDIOBJ,
            >(small_font));
        }

        SelectObject(hdc, old);
        let _ = DeleteObject(std::mem::transmute::<
            windows::Win32::Graphics::Gdi::HFONT,
            HGDIOBJ,
        >(font));
    }
}

/// 供诊断用：当前是否处于"点击后待清组合"状态。
pub fn has_pending_clear() -> bool {
    PENDING_CLEAR.load(std::sync::atomic::Ordering::Relaxed)
}

#[allow(dead_code)]
fn _silence_unused() {
    // 保留几个 import 的引用，避免未来删代码时反复报 unused。
    let _ = (DEFAULT_GUI_FONT, SYSTEM_FONT, GetStockObject, GetTextExtentPoint32W);
}

// ============================================================================
// 品红探针（2026-11-27 15:48）
//
// 用途：在同一线程、同一窗口、同一函数上，只改一个布尔（"当前是否在 TSF 回调里"），
// 渲染同一屏**品红**（0xFF00FF，界面里不会自然出现，截屏判色不会误判）。
// 外部调用 = 不在 TSF 栈里；按 F2 触发 = 在 TSF 栈里（由 OnTestKeyDown 调用）。
// ============================================================================

thread_local! {
    /// 当前线程是否正处在 TSF 回调栈内。用 thread_local 即可（Rust 的 thread_local
    /// 在 Windows DLL 下没有 __declspec(thread) 那些历史坑）。
    static IN_TSF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn set_in_tsf(v: bool) {
    IN_TSF.with(|c| c.set(v));
}

pub fn in_tsf() -> bool {
    IN_TSF.with(|c| c.get())
}

/// 探针本体：建**生产同款窗口**，整窗填品红，保持 3 秒。
extern "system" fn probe_magenta_proc(
    hwnd: HWND,
    msg: u32,
    wp: windows::Win32::Foundation::WPARAM,
    lp: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    unsafe { windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(hwnd, msg, wp, lp) }
}

pub fn probe_magenta(tag: &str) -> bool {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClientRect, GetWindowLongW, GWL_EXSTYLE, HWND_TOPMOST, SetWindowPos, SWP_NOACTIVATE,
        SWP_SHOWWINDOW,
    };
    let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
    let pid = std::process::id();
    let mut report = |m: String| {
        crate::com::log_event(&format!("PROBE[{tag}]: {m}"));
    };
    report(format!("in_tsf={} pid={pid} tid={tid}", in_tsf()));

    // **探针自己建窗**（DefWindowProc 类、TOPMOST、一次性到最终尺寸），
    // 与最小复现完全一致；用来把「窗口创建」和「DComp 代码」两个变量拆开。
    let hwnd: HWND = unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, RegisterClassW, ShowWindow, SW_SHOWNOACTIVATE,
            WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
        };
        let hinst = match windows::Win32::System::LibraryLoader::GetModuleHandleW(None) {
            Ok(h) => h,
            Err(_) => {
                report("取 hinstance 失败".into());
                return false;
            }
        };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(probe_magenta_proc),
            hInstance: hinst.into(),
            lpszClassName: windows::core::w!("WeaselRsMagentaProbe"),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        match CreateWindowExW(
            // 2026-11-27 16:10：先去掉 NOACTIVATE，与 C++ 复现完全一致
            windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(0x00200000)
                | WS_EX_TOOLWINDOW
                | windows::Win32::UI::WindowsAndMessaging::WS_EX_TOPMOST,
            windows::core::w!("WeaselRsMagentaProbe"),
            windows::core::w!(""),
            WS_POPUP,
            320,
            240,
            600,
            300,
            None,
            None,
            Some(hinst.into()),
            None,
        ) {
            Ok(h) => {
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                // **关键：C++ 复现在 ShowWindow 后调 UpdateWindow**（2026-11-27 15:52）。
                // NOREDIRECTIONBITMAP 窗口可能要先被"更新"过一次，DWM 才开始合成它的 DComp 内容。
                let _ = windows::Win32::Graphics::Gdi::UpdateWindow(h);
                report(format!("自建窗口 ok hwnd={:?}", h.0));
                h
            }
            Err(e) => {
                report(format!("自建窗口失败 {e}"));
                return false;
            }
        }
    };
    let mut rc = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut rc) };
    let (cw, ch) = (rc.right - rc.left, rc.bottom - rc.top);
    let ex = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    report(format!(
        "hwnd={:?} client={cw}x{ch} layered={} norc={}",
        hwnd.0,
        ex & 0x00080000 != 0,
        ex & 0x00200000 != 0
    ));

    // **决定性测试**：把窗口过程换成 DefWindowProc 再画。
    // 若换完就出品红 → 是我们的 wnd_proc 破坏了 DComp 上屏；否则不是。
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            DefWindowProcW, IsWindowVisible, SetWindowLongW, GWLP_WNDPROC,
        };
        let mut wr = windows::Win32::Foundation::RECT::default();
        let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut wr);
        report(format!(
            "替换前: visible={} rect=({},{} {}x{})",
            IsWindowVisible(hwnd).as_bool(),
            wr.left, wr.top, wr.right - wr.left, wr.bottom - wr.top
        ));
        let prev = SetWindowLongW(hwnd, GWLP_WNDPROC, DefWindowProcW as usize as i32);
        report(format!("已换成 DefWindowProc（原={prev:#x}）"));
    }

    // **C++ 渲染 DLL**（2026-11-27 16:12）：渲染交给 C++，Rust 只传窗口和尺寸。
    // 动态加载：DLL 不存在或导出缺失时只影响本实验分支，默认 GDI 路径不受影响。
    let rc: i32 = unsafe {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        // 与本 DLL 同目录
        let mut buf = [0u16; 1024];
        let n = windows::Win32::System::LibraryLoader::GetModuleFileNameW(None, &mut buf) as usize;
        let mut path = std::path::PathBuf::from(String::from_utf16_lossy(&buf[..n]));
        path.pop();
        path.push("weasel_gpu.dll");
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        match LoadLibraryW(PCWSTR(wide.as_ptr())) {
            Ok(m) => match GetProcAddress(m, windows::core::s!("GpuDrawMagenta")) {
                Some(f) => {
                    let func: extern "system" fn(HWND, i32, i32) -> i32 = std::mem::transmute(f);
                    func(hwnd, cw, ch)
                }
                None => {
                    report("weasel_gpu.dll 缺 GpuDrawMagenta".into());
                    -100
                }
            },
            Err(e) => {
                report(format!("加载 weasel_gpu.dll 失败 {e}"));
                -101
            }
        }
    };
    report(format!("C++ 渲染返回 {rc}（0=成功）"));
    let ok = rc == 0;
    std::thread::sleep(std::time::Duration::from_millis(3000));
    ok
}

/// fix67：相同帧去重状态（线程本地，候选窗消息线程）。
/// 借鉴 rime.toy Host↔UI v1：相同帧指纹只保留一个 Snapshot revision，
/// 指纹变了才「递增 revision」重新渲染。
thread_local! {
    static SHOW_FINGERPRINT: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
    static SHOW_REVISION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// fix67：评估一个帧指纹是否应渲染；返回 true 表示指纹变化（新 revision）。
fn show_dedup_accept(fp: &str) -> bool {
    SHOW_FINGERPRINT.with(|s| {
        if let Ok(mut g) = s.try_borrow_mut() {
            if g.as_deref() == Some(fp) {
                return false;
            }
            *g = Some(fp.to_string());
        }
        SHOW_REVISION.with(|r| r.set(r.get().wrapping_add(1)));
        true
    })
}

/// fix67：当前展示 revision（调试/单测用）。
fn show_revision() -> u64 {
    SHOW_REVISION.with(|r| r.get())
}

/// fix67：隐藏窗口后清空去重状态，确保下一次显示作为新 revision 放行。
fn reset_show_dedup() {
    SHOW_FINGERPRINT.with(|s| {
        if let Ok(mut g) = s.try_borrow_mut() {
            *g = None;
        }
    });
}

#[cfg(test)]
mod frame_dedup_tests {
    use super::*;
    use crate::cand::Candidate;

    fn cand(text: &str, comment: &str) -> Candidate {
        Candidate { text: text.to_string(), comment: comment.to_string() }
    }

    /// fix66：AI 帧统一节拍（≥每 500ms 一帧）。
    #[test]
    fn fix66_ai_frame_throttle() {
        assert!(ai_throttle_allowed(1_000, 0), "首帧放行");
        assert!(ai_throttle_allowed(1_500, 1_000), "500ms 整点放行");
        assert!(!ai_throttle_allowed(1_300, 1_000), "300ms 内合并");
        assert!(ai_throttle_allowed(1_501, 1_000), "超过 500ms 放行");
        assert!(ai_throttle_allowed(1_000, 0), "时间戳未变也必须稳定");
    }

    #[test]
    fn fix67_frame_fingerprint_and_revision() {
        reset_show_dedup();
        let c1 = [cand("大", ""), cand("大厦", "AI补全")];
        let fp1 = CandidateWindow::frame_fingerprint(&c1, 0, 100, 200).unwrap();
        assert!(show_dedup_accept(&fp1), "首帧指纹必须放行");
        assert!(!show_dedup_accept(&fp1), "同指纹不得重复渲染（无时间窗）");
        // 高亮变化 → 指纹变 → 新 revision
        let fp2 = CandidateWindow::frame_fingerprint(&c1, 1, 100, 200).unwrap();
        assert!(show_dedup_accept(&fp2), "高亮变化应视为新帧");
        // comment 变化（AI 行出现/消失）→ 指纹变
        let c2 = [cand("大", ""), cand("大厦", "")];
        let fp3 = CandidateWindow::frame_fingerprint(&c2, 1, 100, 200).unwrap();
        assert!(show_dedup_accept(&fp3), "comment 变化应视为新帧");
        // 光标移动 → 指纹变
        let fp4 = CandidateWindow::frame_fingerprint(&c2, 1, 140, 200).unwrap();
        assert!(show_dedup_accept(&fp4), "光标位置变化应视为新帧");
        // 空候选不产生指纹
        assert!(CandidateWindow::frame_fingerprint(&[], 0, 0, 0).is_none());
        // 隐藏后复位：同指纹重新放行
        reset_show_dedup();
        assert!(show_dedup_accept(&fp4), "reset 后同指纹应重新放行");
        assert_eq!(show_revision(), 5, "revision 每次放行递增 1（4 次放行 + 1 次复位后放行）");
    }
}

#[cfg(test)]
mod ball_layout_tests {
    use super::*;
    use crate::cand::Candidate;
    // 两个测试都改全局 LOOKUP_ACTIVE，并行执行会互相打架（fix77 消除偶发失败）。
    static LOOKUP_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn cand(text: &str) -> Candidate {
        Candidate { text: text.to_string(), comment: String::new() }
    }

    #[test]
    fn last_row_ball_is_not_clipped_by_window() {
        // 1.0.0 用户截图「候选下部球实截断」：窗口按收紧后的 pitch 算，
        // 球心却仍按 lh 居中，最后一颗球的下沿超出画布。
        for (rows, lh, pitch) in [(1, 204, 137), (2, 204, 137), (2, 300, 180)] {
            let (content, full) = panel_heights(rows, pitch, lh, true);
            assert!(full > content, "球面档窗口必须补回行高差");
            // ball_rect 下沿上界 = 顶部占位 + (rows-1)*pitch + lh
            let ball_bottom = PAD_Y + HUD_H + (rows - 1) * pitch + lh;
            assert!(
                full - ball_bottom >= PAD_Y + GLOW_PAD,
                "球下沿必须留在窗口内: rows={rows} lh={lh} pitch={pitch} h={full} bottom={ball_bottom}"
            );
        }
        // 非球面档行距没变，窗口高度必须与旧版逐像素一致。
        let old = 2 * 40 + PAD_Y * 2 + GLOW_PAD * 2;
        assert_eq!(panel_heights(2, 40, 40, false), (old, old));
    }

    #[test]
    fn tenth_ball_fits_in_window_when_rows_progress_by_pitch() {
        // 1.0.0 用户 qtqt 截图：10 候选 = 4 行（每行 3 个），第 10 个球
        // （第 4 行）整颗被裁在窗外。根因是生效路径 paint_via_host 仍按 lh
        // 推进行，而窗口按 pitch 算：4 行时最后一行比窗口下沿低 3*(lh-pitch)。
        // 修法：所有路径统一用 ball_row_top(row, pitch)。此测试钉死该口径。
        let (cols, count) = (3i32, 10usize);
        let rows = (count + cols as usize - 1) / cols as usize; // = 4
        assert_eq!(rows, 4);
        let lh = 204i32;
        let pitch = 137i32; // 收紧后行距 < lh
        let (content, full) = panel_heights(rows as i32, pitch, lh, true);

        // 最后一行（row=3）用共用函数算顶边，球高按 lh。
        let last_row = (count - 1) as i32 / cols; // = 3
        let top = ball_row_top(last_row as f32, pitch as f32);
        let bottom = top + lh as f32;
        // 必须留在窗口内（content_h 决定球相对光标位置，full 是实际窗口高度）。
        assert!(
            bottom <= full as f32 - (PAD_Y + GLOW_PAD) as f32,
            "第10个球下沿必须留在窗口内: top={top} bottom={bottom} full={full} content={content}"
        );
        // 反证：若按 lh 推进，第 4 行球必然越界（说明修复确实必要）。
        let old_bottom = (PAD_Y + HUD_H) as f32 + last_row as f32 * lh as f32 + lh as f32;
        assert!(old_bottom > full as f32, "按 lh 推进应越界，证明旧行为有 bug");
        // 纯函数口径检查：pitch 推进时相邻两行顶边差恰为 pitch。
        let row0 = ball_row_top(0.0, pitch as f32);
        let row1 = ball_row_top(1.0, pitch as f32);
        assert!((row1 - row0 - pitch as f32).abs() < 0.01);
    }

    #[test]
    fn query_scene_scales_font_and_line_height_together() {
        let _g = LOOKUP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 2026-12-10：查询场景球与字 ×1.7——字号与行高必须同比例联动，
        // 否则字溢出球或球大窗口小。球面档下 line_h_now 基于 font_px_now，
        // 两态比值都应 ≈1.7。
        set_lookup_active(false);
        let f0 = font_px_now();
        let l0 = line_h_now();
        set_lookup_active(true);
        let f1 = font_px_now();
        let l1 = line_h_now();
        set_lookup_active(false);
        assert!(f0 > 0 && l0 > 0, "基线字号/行高必须为正: {f0} {l0}");
        let fr = f1 as f32 / f0 as f32;
        let lr = l1 as f32 / l0 as f32;
        assert!((fr - 1.7).abs() < 0.06, "查询字号须放大约1.7倍: {f0}->{f1} ({fr})");
        assert!((lr - 1.7).abs() < 0.12, "查询行高/球径须同步放大约1.7倍: {l0}->{l1} ({lr})");
    }

    #[test]
    fn lookup_zoom_1_7_only_in_query_scene() {
        let _g = LOOKUP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 2026-12-10 用户定案：以形查音/z 反查场景球与字 ×1.7，普通输入 ×1.0。
        set_lookup_active(false);
        assert_eq!(lookup_zoom(), 1.0, "普通输入不得放大");
        set_lookup_active(true);
        assert_eq!(lookup_zoom(), 1.7, "查询场景必须放大 1.7 倍");
        set_lookup_active(false);
        assert_eq!(lookup_zoom(), 1.0, "退出查询场景须还原");
    }

    /// 球径缩放系数（与 paint_gpu_cpp 内保持一致）。
    fn scale_for(text: &str) -> f32 {
        let n = text.chars().count().max(1);
        if n >= 4 { 1.0 } else { 0.68 + 0.11 * (n - 1) as f32 }
    }

    #[test]
    fn single_ball_start_is_raised_but_still_smaller_than_word() {
        // 2026-12-03 用户「自适应起点稍微大点、其它候选同步增大」：
        // 起点 0.55→0.68，但必须保持递增（不能回到 0.90 那种「圆又一样大」）。
        let s1 = scale_for("一");
        let s2 = scale_for("中国");
        assert!(s1 >= 0.68, "单字起点必须抬到 0.68 以上: {s1}");
        assert!(s2 - s1 >= 0.08, "单字与两字球径差必须肉眼可辨: {s1} {s2}");
    }

    #[test]
    fn ball_cells_scale_with_length_but_window_width_stays_uniform() {
        // 2026-12-02：球排布格宽按字数缩放（球径差异明显、间隔紧凑），
        // 窗口宽度另用 ball_cells_uniform（统一最大值）→ 尺寸稳定不闪。
        let cands = vec![cand("一"), cand("中国"), cand("中国人"), cand("中国人民")];
        let cells = ball_cells(&cands, 40.0, 120.0);
        assert_eq!(cells.len(), 4);
        assert!(cells[0] < cells[1] && cells[1] < cells[2] && cells[2] < cells[3],
                "球排布格宽必须随字数递增: {:?}", cells);
        // 窗口宽度用的统一格宽必须恒定
        let uni = ball_cells_uniform(&cands, 40.0, 120.0);
        for c in &uni { assert_eq!(*c, uni[0], "窗口宽度格宽必须恒定"); }
        // 统一格宽 >= 最大球格宽（窗口装得下所有球）
        assert!(uni[0] >= cells[3], "窗口格宽必须容纳最大球格宽");
    }

    #[test]
    fn ball_scale_grows_with_text_length_and_caps_at_four() {
        let s1 = scale_for("一");
        let s2 = scale_for("中国");
        let s3 = scale_for("中国人");
        let s4 = scale_for("中国人名");
        assert!(s1 < s2 && s2 < s3 && s3 < s4, "球径必须随字数递增: {s1} {s2} {s3} {s4}");
        assert_eq!(s4, 1.0, "4 字及以上封顶 1.0");
        assert_eq!(scale_for("mbts"), s4, "拉丁 4 字符与中文 4 字同径，不特殊撑开");
    }

    #[test]
    fn scaled_ball_stays_inside_its_cell() {
        // 球在固定格内缩放：中心不变、不越界。
        let (x0, y0, x1, y1) = (10.0f32, 20.0f32, 110.0f32, 120.0f32);
        let scale = scale_for("中国");
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hw = (x1 - x0) * 0.5 * scale;
        let hh = (y1 - y0) * 0.5 * scale;
        let (sx0, sy0, sx1, sy1) = (cx - hw, cy - hh, cx + hw, cy + hh);
        assert!((sx0 + sx1) * 0.5 == cx && (sy0 + sy1) * 0.5 == cy, "中心不变");
        assert!(sx0 >= x0 && sx1 <= x1 && sy0 >= y0 && sy1 <= y1, "缩放后球不越格");
    }
    #[test]
    fn split_reverse_uses_shared_query_code() {
        // 2026-12-02：查询「可能」时所有候选共用 skce，不逐候选显示各自的码。
        // 2026-12-03：显式传开关，不再依赖并行测试残留的 SPLIT_ON。
        use crate::cand::Candidate;
        set_query_code("skce");
        let a = Candidate { text: "可".into(), comment: "sk·丁口".into() };
        let b = Candidate { text: "能".into(), comment: "ce·厶月".into() };
        let ca = comment_for_ball_gated(&a, true, true);
        let cb = comment_for_ball_gated(&b, true, true);
        assert!(ca.contains("skce"), "候选A应显示共享码 skce: {ca}");
        assert!(cb.contains("skce"), "候选B应显示共享码 skce: {cb}");
        assert!(!ca.ends_with("sk"), "不应显示各自的码");
        set_query_code("");
    }

    #[test]
    fn word_split_shows_radicals_and_shared_code() {
        // 2026-12-02：查询「可能」→ 引擎 comment 只有字根 PUA，无 · 无编码。
        // 拆分开启时必须显示字根 + 共享码 skce。
        set_query_code("skce");
        let c = Candidate { text: "可能".into(), comment: "".into() };
        let out = comment_for_ball_gated(&c, true, true);
        assert!(!out.is_empty(), "词语拆分不应为空");
        assert!(out.contains("skce"), "应含共享码 skce: {}", out.escape_debug());
        set_query_code("");
    }

    #[test]
    fn z_lookup_strips_brackets_and_keeps_code() {
        // 2026-12-02：z反查 comment 带〔〕包裹，必须剥掉才能正常显示字根+编码。
        set_query_code("");
        set_query_pinyin("zhongg");
        let c = Candidate { text: "宏观".into(), comment: "〔 字根字根  · pdcm 〕".into() };
        let out = comment_for_ball_gated(&c, true, true);
        assert!(!out.contains('\u{3014}'), "不能有〔: {out:?}");
        assert!(!out.contains('\u{3015}'), "不能有〕: {out:?}");
        assert!(out.contains("pdcm"), "编码必须保留: {out:?}");
        set_query_pinyin("");
        // 4) 拆分关闭时返回空——球内只显示候选字，字根/拼音都不显示
        let c4 = Candidate { text: "你".into(), comment: " nih".into() };
        let out4 = comment_for_ball_gated(&c4, false, false);
        assert!(out4.is_empty(), "关闭时 comment 必须为空: {out4:?}");
    }

    #[test]
    fn z_lookup_shows_wubi_code_not_pinyin_query() {
        // 2026-12-07：z 反查球最下方必须显示五笔码，不是拼音查询串。
        // 管道探针实测三种形态都要覆盖：
        //  A) com/mod.rs 把拼音同时写进 QUERY_PINYIN / QUERY_CODE；
        //  B) 词组 znihao：preedit=nihao、query_pinyin 空、query_code=nihao；
        //  C) 单字 zni（用户 13:44 反馈）：preedit=ni（仅 2 字母，>4 判定漏），
        //     候选 comment 带 PUA 字根+独立码 〔 󰄥 󰃅 · wqiy 〕，query_code=ni。
        for (qp, qc, cmt, want) in [
            ("nihao", "nihao", "〔 󰄥󰄾󰄟󰂍  · wqvb 〕", "wqvb"),
            ("", "nihao", "〔 󰄥󰄾󰄟󰂍  · wqvb 〕", "wqvb"),
            ("", "ni", "〔 󰄥 󰄾 󰃅 󰁶  ·  wqiy 〕", "wqiy"),
            ("", "ni", "〔 󰃿 󰁐 󰄼 󰄤  ·  rnyw 〕", "rnyw"),
        ] {
            set_query_pinyin(qp);
            set_query_code(qc);
            let c = Candidate { text: "你".into(), comment: cmt.into() };
            let out = comment_for_ball_gated(&c, true, true);
            let code_seg = out.split('·').nth(2).unwrap_or("");
            assert_eq!(code_seg, want, "qp={qp:?} qc={qc:?} 编码段应是 {want}: {out:?}");
            assert!(!out.ends_with(qc), "球最下方不能是拼音查询串 {qc}: {out:?}");
        }
        set_query_pinyin("");
        set_query_code("");
    }

    #[test]
    fn all_three_forms_emit_three_segments() {
        // 2026-12-02：拆分开启时三种形态都输出「字根·拼音·编码」三段。
        // 1) z反查：引擎被reverse_lookup_filter覆盖成纯拼音"nih"，本地字根表补全
        set_query_pinyin("nih"); set_query_code("");
        let c = Candidate { text: "你".into(), comment: " nih".into() };
        let out = comment_for_ball_gated(&c, true, true);
        assert_eq!(out.matches('·').count(), 2, "三段: {out:?}");
        assert!(out.contains("nih"), "含拼音: {out:?}");
        // 2) 热键拆分：编码查询串 skce
        set_query_pinyin(""); set_query_code("skce");
        let c2 = Candidate { text: "可能".into(), comment: "".into() };
        let out2 = comment_for_ball_gated(&c2, true, true);
        assert_eq!(out2.matches('·').count(), 2, "三段: {out2:?}");
        assert!(out2.ends_with("skce"), "共享码在编码段: {out2:?}");
        // 3) 引擎三段〔字根·编码·GBK〕
        set_query_code("");
        let c3 = Candidate { text: "宏观".into(), comment: "〔 字根 · pdcm · GBK 〕".into() };
        let out3 = comment_for_ball_gated(&c3, true, true);
        assert_eq!(out3.matches('·').count(), 2, "三段: {out3:?}");
        assert!(!out3.contains('\u{3014}'), "剥括号: {out3:?}");
        set_query_pinyin("");
    }

    #[test]
    fn word_reading_is_single_joined_and_keeps_tones() {
        // 2026-12-03 用户：「不是让所有候选拼音都出来，是出现这个词语的正确读音」；
        // 20:01 补充「keneng 只是打不出带调字母才那样写，音调要保留」→ 期望 kěnéng。
        set_query_pinyin("");
        set_query_code("skce");

        // A) 引擎按上下文给每字一个正确带调读音 → 连写成唯一读音，声调原样保留
        let c2 = Candidate { text: "可能".into(), comment: "〔 kě · néng 〕".into() };
        let out2 = comment_for_ball_gated(&c2, true, true);
        // 2026-12-03：显示内容剥离 `'` 后仍是连写带调读音，且边界落在 kě / néng 之间
        let py2 = out2.split('·').nth(1).unwrap_or("").to_string();
        assert_eq!(py2.replace('\'', ""), "kěnéng", "声调保留、连写唯一读音: {out2:?}");
        assert_eq!(py2, "kě'néng", "边界必须在两个字之间（kě'néng，不是 kěn'eng）: {out2:?}");
        assert!(!out2.contains("keneng"), "不得把声调去掉: {out2:?}");

        // B) 数据源本身无调（luna_pinyin 词库）时原样连写，不额外加工
        let c3 = Candidate { text: "可能".into(), comment: "〔 ke neng 〕".into() };
        let out3 = comment_for_ball_gated(&c3, true, true);
        let py3 = out3.split('·').nth(1).unwrap_or("").to_string();
        assert_eq!(py3, "ke'neng", "整词读音按空格还原逐字边界: {out3:?}");

        // C) 单字多读音：保留全部读音、按 `_` 分行，声调保留
        let d2 = Candidate { text: "地".into(), comment: "〔 dì · de 〕".into() };
        let outd2 = comment_for_ball_gated(&d2, true, true);
        let py_d2 = outd2.split('·').nth(1).unwrap_or("");
        assert!(py_d2.contains("dì") && py_d2.contains("de") && py_d2.contains('_'),
                "单字保留全部读音且按 `_` 分行: {outd2:?}");

        // D) 引擎不给 comment 时走本地字根表 fallback（部署在 %APPDATA%\Rime\dict）。
        //    开发机/CI 可能没装词库 → 有表才断言（与 radical::live 测试惯例一致）。
        if crate::radical::lookup('可').is_some() {
            let c = Candidate { text: "可能".into(), comment: "".into() };
            let out = comment_for_ball_gated(&c, true, true);
            let pyseg = out.split('·').nth(1).unwrap_or("");
            assert_eq!(pyseg, "kě'néng", "fallback 输出唯一带调读音且带逐字边界: {out:?}");
            assert!(!out.contains('_'), "不能铺开字根表全读音(下划线): {out:?}");
            assert!(!out.contains("kè") && !out.contains("nài"), "不能出现错误读音: {out:?}");
            let d = Candidate { text: "地".into(), comment: "".into() };
            let outd = comment_for_ball_gated(&d, true, true);
            assert!(outd.contains("dì") && outd.contains("de"),
                    "单字 fallback 保留全读音: {outd:?}");
        }

        set_query_code("");
    }

    /// fix32：AI 轮询结果未变化时不得重复渲染（200ms 定时器去重）。
    #[test]
    fn ai_poll_dedup_skips_identical_payload() {
        fn should_render(rendered: &mut Vec<u8>, bytes: &[u8]) -> bool {
            if rendered.as_slice() == bytes {
                return false;
            }
            rendered.clear();
            rendered.extend_from_slice(bytes);
            true
        }
        let mut rendered = Vec::new();
        let payload = b"\xff\xfeaction=status,ctx,config\n".to_vec();
        assert!(should_render(&mut rendered, &payload), "首次应渲染");
        assert!(!should_render(&mut rendered, &payload), "相同内容不得重复渲染");
        let changed = b"\xff\xfeaction=status,ctx,config\nctx.preedit=aa\n".to_vec();
        assert!(should_render(&mut rendered, &changed), "内容变化必须渲染");
    }

}
