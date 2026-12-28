//! 独立加词浮层：**弹窗自己收字母、自己问引擎、自己出候选**。
//!
//! # 为什么不能让输入法进来
//!
//! 本机只装了 1 个输入法（就是五笔98自己）。加词窗里一旦「让位」，
//! 没有第二个中文 IME 接手，EDIT 里只能打出英文字母。换进程也一样——
//! 见 `src/addword.rs` 开头那段实测记录。
//!
//! 所以只剩「弹窗内置输入」一条路：字母由窗口自己收（先摘掉 IMM，拿原始 WM_CHAR），
//! 编码送 `WeaselServer` 换候选，选中的汉字直接填词条。中文是我们自己生成的，
//! 不依赖任何外部 IME。
//!
//! # 与 C++ 那版的关系
//!
//! C++ 用三个原生 EDIT + 模态 DoModal 循环。这里**不照搬**：
//! 模态循环会把宿主线程卡住（当年服务端弹窗就死在这上面），
//! 而且 EDIT 在只有一个输入法的环境里打不出中文。
//!
//! 改成无边框自绘浮层：没有子控件、没有模态循环，键盘全在 `wndproc` 里同步处理，
//! 每次按键当场刷新，不存在"等窗口返回"的卡死路径。

// **必须：不加这句会弹一个黑色控制台窗口，而且它会抢走焦点**，
// 导致浮层收不到 WM_CHAR —— 用户看到的就是「加词窗出来了但打不进字」。
#![windows_subsystem = "windows"]

use std::cell::RefCell;
use std::sync::OnceLock;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW,
    CreateRoundRectRgn, CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect,
    GetMonitorInfoW, GetTextExtentPoint32W, InvalidateRect, MonitorFromPoint, SelectObject,
    SetBkMode, SetDIBitsToDevice, SetTextColor, SetWindowRgn, TextOutW, UpdateWindow,
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
    DT_CENTER, DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, FW_BOLD, FW_NORMAL, HGDIOBJ,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, OUT_TT_PRECIS, PAINTSTRUCT, PROOF_QUALITY, SRCCOPY,
    TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SetProcessDpiAwarenessContext};
use windows::Win32::UI::Input::Ime::{ImmAssociateContext, HIMC};
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    GetCursorPos, GetForegroundWindow, GetMessageW, GetSystemMetrics,
    GetWindowThreadProcessId, LoadCursorW, PostQuitMessage, RegisterClassW,
    SendMessageW, SetForegroundWindow, SetWindowTextW, SetWindowPos, ShowWindow, TranslateMessage,
    CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, HTCAPTION, HWND_TOPMOST, IDC_ARROW,
    MSG, SM_CXSCREEN, SM_CYSCREEN, SWP_NOSIZE, SWP_NOZORDER, SW_SHOW,
    WM_CHAR, WM_CLOSE, WM_CREATE, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS,
    WM_LBUTTONDOWN, WM_NCLBUTTONDOWN, WM_PAINT, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP, WS_VISIBLE,
};

// ---------- 布局（逻辑像素，实际绘制按 DPI 缩放） ----------

const LW: i32 = 640;
const LH: i32 = 360;
const TITLE_H: i32 = 40;
/// 候选球区：3 列 × 3 行，和打字时的球面候选窗同一套渲染。
const CAND_TOP: i32 = 96;
const CAND_H: i32 = 180;
const CAND_LINE_H: f32 = 60.0;
const CAND_COLS: usize = 3;

/// RGB → COLORREF。
///
/// `COLORREF` 的内存序是 `0x00BBGGRR`（蓝在低位），直接按 RGB 写常量会红蓝互换 ——
/// 之前"编码"设成蓝色却显示成橙棕就是这个坑。统一从这里过一道，不再手写字面量。
const fn rgb(r: u32, g: u32, b: u32) -> u32 {
    (b << 16) | (g << 8) | r
}

/// 候选色板：浅灰底上都够深、彼此区分明显的一组。
///
/// 不用纯随机 RGB —— 随机会出接近白的颜色，在浅底上直接看不见。
/// 按候选文本散列取色，看起来是"随机彩色"，但同一词每次颜色固定。
const PALETTE: [u32; 8] = [
    rgb(0xC4, 0x2B, 0x1C), // 红
    rgb(0x0F, 0x6C, 0xBD), // 蓝
    rgb(0x10, 0x7C, 0x41), // 绿
    rgb(0xC5, 0x5A, 0x11), // 橙
    rgb(0x77, 0x19, 0xAA), // 紫
    rgb(0x0E, 0x7C, 0x7B), // 青
    rgb(0x8B, 0x5E, 0x00), // 棕
    rgb(0xB4, 0x00, 0x9E), // 品红
];

/// 球面内的候选色（COLORREF 0x00BBGGRR，都是高明度色）。
///
/// 球是深棕渐变，浅底那套深色板压上去看不见，必须单独用亮色。
const BALL_PALETTE: [u32; 8] = [
    0x006B_6BFF, // #FF6B6B 珊瑚红
    0x00F7_C34F, // #4FC3F7 天蓝
    0x0084_C781, // #81C784 浅绿
    0x004F_D5FF, // #FFD54F 明黄
    0x00C8_68BA, // #BA68C8 浅紫
    0x00E1_D04D, // #4DD0E1 青
    0x004D_B7FF, // #FFB74D 橙
    0x0092_62F0, // #F06292 粉
];

fn ball_color(i: usize, text: &str) -> u32 {
    let h = text
        .bytes()
        .fold(2166136261u32, |a, b| (a ^ b as u32).wrapping_mul(16777619));
    BALL_PALETTE[((h >> 3) as usize + i) % BALL_PALETTE.len()]
}

/// 按候选文本散列取色：同一候选每次颜色一致，相邻候选颜色不同。
fn cand_color(i: usize, text: &str) -> u32 {
    let h = text
        .bytes()
        .fold(2166136261u32, |a, b| (a ^ b as u32).wrapping_mul(16777619));
    PALETTE[((h >> 3) as usize + i) % PALETTE.len()]
}

// ---------- 状态 ----------

/// 当前编辑焦点（2026-12-02：让编码/词条两个字段都能直接改）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus { Code, Word, AutoCode }

struct State {
    /// 正在输入的编码（五笔码，或 `z`+拼音 的反查串）。
    code: String,
    /// 已逐字组好的词条。选一个候选就追加一个字/词。
    word: String,
    /// 词条对应的五笔编码，`word` 一变就重算。
    auto_code: String,
    /// 编码行里的值还是 Ctrl+= 带进来的自动码、用户没动过。
    /// true 时第一次敲键/退格会整段清掉，实现「改码」而不是「续码」
    /// （2026-12-04：用户反馈"自动生成的编码也要能改"的根因）。
    code_autofill: bool,
    candidates: Vec<String>,
    selected: usize,
    /// 引擎是否连上（决定状态灯颜色）。
    server: bool,
    hint: String,
    /// 提示是"成功"还是"失败"，决定颜色。
    hint_ok: bool,
    /// DPI 缩放系数（96=1.0）。
    scale: f32,
    /// 当前编辑焦点字段。
    focus: Focus,
}

impl Default for State {
    fn default() -> Self {
        Self {
            code: String::new(),
            word: String::new(),
            auto_code: String::new(),
            code_autofill: false,
            candidates: Vec::new(),
            selected: 0,
            server: false,
            hint: "敲五笔编码取字 · 数字/空格上屏 · 回车写库（z 开头可拼音反查）".into(),
            hint_ok: true,
            scale: 1.0,
            focus: Focus::Code,
        }
    }
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State::default());
    /// 上一次已经送给引擎的编码，用来判断能不能走"只发新键"的增量路径。
    static LAST_CODE: RefCell<String> = const { RefCell::new(String::new()) };
    /// 已被候选消费的按键 VK：在它抬起前，TranslateMessage 派生出的 WM_CHAR 必须吞掉。
    /// 否则数字选完候选后，同一个数字又被 WM_CHAR 写回编码框（截图里「2 没有候选」）。
    static SWALLOW_CHAR_VK: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

// ---------- 引擎 ----------

/// 拉起 `WeaselServer.exe`（安装目录固定）。
fn launch_server() {
    use std::os::windows::process::CommandExt;
    // 2026-12-01 A-7：写死版本改为 paths 动态探测
    let Some(exe) = weasel_tsf_rs::paths::server_exe() else { return; };
    let work_dir = exe.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    let _ = std::process::Command::new(exe)
        .current_dir(work_dir)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn();
}

/// 真引擎：连服务端 + 开一次会话，之后把编码转发过去。
///
/// 链路和 TSF 前端一样（`process_key` → 响应里带 `ctx.cand=`），
/// 区别只在于**谁来显示候选**：TSF 前端画在宿主窗口旁，这里画在自己窗口里。
struct Engine {
    client: weasel_tsf_rs::client::Client,
}

impl Engine {
    fn open() -> Option<Self> {
        // 服务端按需启动、空闲退出：没人打字它就退了。连不上就自己拉一次。
        let mut client = match weasel_tsf_rs::client::Client::connect() {
            Ok(c) => c,
            Err(_) => {
                launch_server();
                let mut got = None;
                for _ in 0..24 {
                    std::thread::sleep(std::time::Duration::from_millis(150));
                    if let Ok(c) = weasel_tsf_rs::client::Client::connect() {
                        got = Some(c);
                        break;
                    }
                }
                got?
            }
        };
        if !client.start_session() {
            return None;
        }
        Some(Self { client })
    }

    /// 转发一个键。返回 `(候选列表, 上屏文本)`。
    fn send(&self, keycode: u32) -> (Vec<String>, Option<String>) {
        let (_, resp) = self.client.process_key(keycode);
        if resp.is_empty() {
            return (Vec::new(), None);
        }
        let text = weasel_tsf_rs::client::decode_response(&resp);
        let mut cands = Vec::new();
        let mut commit = None;
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("ctx.cand=") {
                cands = weasel_tsf_rs::cand::parse_candidates(v)
                    .into_iter()
                    .map(|c| c.text)
                    .collect();
            } else if let Some(v) = line.strip_prefix("commit=") {
                if !v.is_empty() {
                    commit = Some(v.to_string());
                }
            }
        }
        (cands, commit)
    }
}

thread_local! {
    static ENGINE: RefCell<Option<Engine>> = const { RefCell::new(None) };
}

fn with_engine<R>(f: impl FnOnce(&Engine) -> R) -> Option<R> {
    ENGINE.with(|e| {
        let mut slot = e.borrow_mut();
        if slot.is_none() {
            *slot = Engine::open();
        }
        slot.as_ref().map(f)
    })
}

/// 重新取候选。
///
/// 走**增量**：编码是在上次基础上多敲一个字母时只发那一个键，
/// 其它情况（退格、清空、重开）才 Esc 重放整串。
/// 之前每敲一个键都重放全串，输入 8 个字母就是 9 次同步 IPC，界面会一顿一顿的。
fn refresh_candidates() {
    let code = ST.with(|s| s.borrow().code.clone());
    let prev = LAST_CODE.with(|c| c.borrow().clone());

    if code.is_empty() {
        if !prev.is_empty() {
            let _ = with_engine(|eng| eng.send(0xFF1B));
        }
        LAST_CODE.with(|c| c.borrow_mut().clear());
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.candidates.clear();
            s.selected = 0;
            s.server = ENGINE.with(|e| e.borrow().is_some());
        });
        return;
    }

    let incremental = code.len() == prev.len() + 1 && code.starts_with(&prev);
    let result = with_engine(|eng| {
        if incremental {
            let ch = code.chars().last().unwrap_or('\0');
            eng.send(ch as u32).0
        } else {
            eng.send(0xFF1B); // Esc 先清空会话里的编码，再重放
            let mut last = Vec::new();
            for ch in code.chars() {
                last = eng.send(ch as u32).0;
            }
            last
        }
    });

    LAST_CODE.with(|c| *c.borrow_mut() = code.clone());
    ST.with(|s| {
        let mut s = s.borrow_mut();
        match result {
            Some(c) if !c.is_empty() => {
                s.candidates = c;
                s.server = true;
                s.hint = "五笔候选 · 数字/空格取字（可连续取）· 回车写库".into();
                s.hint_ok = true;
            }
            Some(_) => {
                s.candidates.clear();
                s.server = true;
                s.hint = format!("「{code}」没有候选");
                s.hint_ok = false;
            }
            None => {
                s.candidates.clear();
                s.server = false;
                s.hint = "引擎未连接（WeaselServer 没起来）".into();
                s.hint_ok = false;
            }
        }
        if s.selected >= s.candidates.len() {
            s.selected = 0;
        }
    });
}

/// 键盘轨迹：只在 `WEASEL_ADDWORD_TRACE` 存在时写 %TEMP%，默认零开销。
/// 用来实机复验「数字选候选后同一个数字没有再写回编码框」。
fn trace_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("WEASEL_ADDWORD_TRACE").is_some())
}

fn trace_raw(line: &str) {
    use std::io::Write;
    let Some(temp) = std::env::var_os("TEMP") else { return; };
    let p = std::path::PathBuf::from(temp).join("weasel_addword_trace.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "{line}");
    }
}

/// 数字 VK（小键盘之外的主键盘 1~9）对应的候选下标。
#[inline]
fn candidate_index_for_vk(vk: u32) -> Option<usize> {
    if (0x31..=0x39).contains(&vk) {
        Some((vk - 0x31) as usize)
    } else {
        None
    }
}

/// 更新"吞 WM_CHAR"闸门。
///
/// - `picked=true`（这个键刚被候选消费）：闸门设为该 VK，直到它抬起。
/// - `picked=false`：异键按下说明上一个闸门已过期，清掉；同键重复按下保留，
///   这样按住数字自动重复时不会第二次把数字写进编码框。
#[inline]
fn advance_swallow_guard(guard: u32, vk: u32, picked: bool) -> u32 {
    if picked {
        vk
    } else if guard != 0 && guard != vk {
        0
    } else {
        guard
    }
}

#[inline]
fn release_swallow_guard(guard: u32, vk: u32) -> u32 {
    if guard == vk { 0 } else { guard }
}

#[inline]
fn reset_swallow_guard() -> u32 {
    0
}

#[inline]
fn char_is_swallowed(guard: u32) -> bool {
    guard != 0
}

/// 选下一个候选：**追加**到词条，然后重算五笔码。
///
/// 加词的真实场景是"词库里没有这个词"（人名、术语），所以不能"选一个已有候选就完事"。
/// 逐字追加才能拼出「赵艺涵」这种库里没有的整词：
/// 敲 zhao 选「赵」→ 敲 yi 选「艺」→ 敲 han 选「涵」。
fn pick_candidate(text: &str) {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.word.push_str(text);
        s.code.clear();
        s.code_autofill = false;
        s.candidates.clear();
        s.selected = 0;
    });
    LAST_CODE.with(|c| c.borrow_mut().clear());
    let _ = with_engine(|e| e.send(0xFF1B));
    recompute_code();
}

/// 按当前词条重算五笔编码。
fn recompute_code() {
    let w = ST.with(|s| s.borrow().word.clone());
    if w.is_empty() {
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.auto_code.clear();
            s.hint = "敲五笔编码取字 · 数字/空格上屏 · 回车写库（z 开头可拼音反查）".into();
            s.hint_ok = true;
        });
        return;
    }
    let code = weasel_tsf_rs::radical::make_wubi_code(&w);
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.auto_code = code.clone();
        s.hint_ok = true;
        s.hint = if code.is_empty() {
            format!("词条「{w}」· 码未算出，继续取字或回车手填")
        } else {
            format!("词条「{w}」→ 码 {code} · 点自动码可改 · 回车写库")
        };
    });
}

/// 编码行开始手动编辑：若当前值还是自动预填码，先整段清掉。
///
/// 2026-12-04 用户反馈「加词时自动生成的编码也要能改」。此前 Ctrl+= 把
/// `make_wubi_code()` 的结果预填进查询码缓冲，用户在编码行打字只会**续在后面**
/// （`khlg` → `khlgabc`），只能靠反复退格来改，体感就是"改不了"。
/// 借鉴极点五笔「手工造词」的交互：自动码只是默认值，第一次动手即接管。
fn begin_code_edit(code: &mut String, autofill: &mut bool) {
    if *autofill {
        code.clear();
        *autofill = false;
    }
}

// ---------- 绘制 ----------

fn wtext(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

unsafe fn rc_w(hwnd: HWND) -> i32 {
    let mut r = RECT::default();
    let _ = GetClientRect(hwnd, &mut r);
    r.right - r.left
}
unsafe fn rc_h(hwnd: HWND) -> i32 {
    let mut r = RECT::default();
    let _ = GetClientRect(hwnd, &mut r);
    r.bottom - r.top
}

/// 临时选一个字体画完就恢复，避免"删掉仍被 DC 选中的字体"那个老坑。
unsafe fn with_font<R>(hdc: windows::Win32::Graphics::Gdi::HDC, px: i32, bold: bool, f: impl FnOnce() -> R) -> R {
    let face: Vec<u16> = "Microsoft YaHei UI\0".encode_utf16().collect();
    let font = CreateFontW(
        -px,
        0,
        0,
        0,
        if bold { FW_BOLD.0 as i32 } else { FW_NORMAL.0 as i32 },
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_TT_PRECIS,
        windows::Win32::Graphics::Gdi::CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32,
        PCWSTR(face.as_ptr()),
    );
    let old = SelectObject(hdc, HGDIOBJ(font.0));
    let r = f();
    SelectObject(hdc, old);
    let _ = DeleteObject(HGDIOBJ(font.0));
    r
}

unsafe fn text_at(hdc: windows::Win32::Graphics::Gdi::HDC, x: i32, y: i32, color: u32, s: &str) {
    SetTextColor(hdc, COLORREF(color));
    let _ = TextOutW(hdc, x, y, &wtext(s));
}

unsafe fn text_width(hdc: windows::Win32::Graphics::Gdi::HDC, s: &str) -> i32 {
    let mut sz = windows::Win32::Foundation::SIZE::default();
    let _ = GetTextExtentPoint32W(hdc, &wtext(s), &mut sz);
    sz.cx
}

/// 候选区：直接复用打字时那套 **3D 球面光照渲染**（`sphere::render_panel`），
/// 再把彩色候选文字画进每个球。这样加词窗里出现的就是熟悉的候选窗口，
/// 而且是货真价实的五笔输入 —— 编码送引擎、拿真候选、选中上屏。
///
/// 不是照搬 C++：那边是模态对话框 + 系统 IME；这里是自绘浮层 + 自己走 IPC。
unsafe fn draw_balls(mem: windows::Win32::Graphics::Gdi::HDC, scale: f32, cands: &[String], sel: usize) {
    let pv = |v: f32| (v * scale) as i32;
    let x0 = pv(10.0);
    let y0 = pv(CAND_TOP as f32);
    let cw = pv((LW - 20) as f32);
    let ch = pv(CAND_H as f32);
    let lh = CAND_LINE_H * scale;
    let pad_x = 10.0 * scale;
    // 必须与 sphere::render_panel 内部用的常量一致，否则文字和球错位
    let gap = 18.0f32;

    if cands.is_empty() {
        with_font(mem, pv(16.0), false, || {
            text_at(mem, pv(20.0), pv(112.0), rgb(0xA0, 0xA0, 0xA0),
                    "敲五笔编码后这里会出现 3D 候选球");
        });
        return;
    }

    let n = cands.len().min(9);
    let st = weasel_tsf_rs::style::load();
    let cv = weasel_tsf_rs::sphere::render_panel(
        // 最后三个 f32：reserve_bottom / reserve_left / pad_right。
        // 2026-11-27 render_panel 新增了 pad_right（右侧光晕留白 + 速度栏），
        // 加词窗预览不画速度栏，传 0 即可。之前漏了这个参数导致全量
        // `cargo build --release` 编不过（只有 --lib 能过）。
        cw, ch, n, sel, lh, lh, pad_x, 0.0, CAND_COLS, &st, 0.0, 0.0, 0.0,
    );
    let mut bgra = cv.to_bgra();
    // 加词窗是**普通窗口**，没有每像素 alpha。分层窗那套里 alpha=0 的像素
    // （圆角外）交给 SetDIBitsToDevice 会按 RGB=0 画成黑块 —— 实测四角有黑三角。
    // 把透明像素统一补成窗口底色，圆角靠窗口自身的 SetWindowRgn 负责。
    for pix in bgra.chunks_exact_mut(4) {
        if pix[3] == 0 {
            pix[0] = 0xEA;
            pix[1] = 0xEA;
            pix[2] = 0xEA;
            pix[3] = 0xFF;
        }
    }
    let mut bi = BITMAPINFO::default();
    bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = cw;
    bi.bmiHeader.biHeight = -ch;
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB.0;
    let _ = SetDIBitsToDevice(
        mem, x0, y0, cw as u32, ch as u32, 0, 0, 0, ch as u32,
        bgra.as_ptr() as *const std::ffi::c_void,
        &bi as *const BITMAPINFO,
        DIB_RGB_COLORS,
    );

    let cell_w = (cw as f32 - pad_x * 2.0) / CAND_COLS as f32;
    for (i, c) in cands.iter().enumerate().take(9) {
        let row = i / CAND_COLS;
        let col = i % CAND_COLS;
        let left = pad_x + col as f32 * cell_w;
        let top = row as f32 * lh;
        let (bx0, by0, bx1, by1) =
            weasel_tsf_rs::sphere::ball_rect(left, top, cell_w, lh, gap, 0.0, 0.0);

        let face: Vec<u16> = "Microsoft YaHei\0".encode_utf16().collect();
        let mk = |sz: i32| unsafe {
            CreateFontW(
                -sz, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0, DEFAULT_CHARSET, OUT_TT_PRECIS,
                windows::Win32::Graphics::Gdi::CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY,
                DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32, PCWSTR(face.as_ptr()),
            )
        };
        let mut fpx = pv(34.0);
        let mut font = mk(fpx);
        let old = SelectObject(mem, HGDIOBJ(font.0));
        let t: Vec<u16> = c.encode_utf16().collect();
        let mut sz = windows::Win32::Foundation::SIZE::default();
        let _ = GetTextExtentPoint32W(mem, &t, &mut sz);
        let avail = (bx1 - bx0) * 0.72;
        if sz.cx as f32 > avail {
            fpx = ((fpx as f32 * avail / sz.cx as f32).max(14.0 * scale)) as i32;
            SelectObject(mem, old);
            let _ = DeleteObject(HGDIOBJ(font.0));
            font = mk(fpx);
            SelectObject(mem, HGDIOBJ(font.0));
        }
        let color = if i == sel { 0x00FF_FFFF } else { ball_color(i, c) };
        SetTextColor(mem, COLORREF(color));
        let _ = SetBkMode(mem, TRANSPARENT);
        // 中文在 GDI 字符格里偏上，和球面候选窗同一套补偿
        let shift = (by1 - by0) * 0.21;
        let mut rc = RECT {
            left: x0 + bx0 as i32,
            top: y0 + (by0 + shift) as i32,
            right: x0 + bx1 as i32,
            bottom: y0 + (by1 + shift) as i32,
        };
        let mut buf = t.clone();
        let _ = DrawTextW(mem, &mut buf, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(font.0));

        // 序号：球左上角，浅底上用深灰，方便按数字键选词
        with_font(mem, pv(13.0), true, || {
            let label = format!("{}.", i + 1);
            text_at(
                mem,
                x0 + bx0 as i32 - pv(26.0),
                y0 + by0 as i32 + pv(6.0),
                rgb(0x55, 0x55, 0x55),
                &label,
            );
        });
    }
}

unsafe fn draw(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc_win = BeginPaint(hwnd, &mut ps);

    let w = rc_w(hwnd);
    let h = rc_h(hwnd);

    // 双缓冲：先全画在内存 DC，最后一次性 BitBlt。
    // 直接画屏幕会在"擦底 → 描字"之间露出中间态，看起来就是闪。
    let mem = CreateCompatibleDC(Some(hdc_win));
    let bmp = CreateCompatibleBitmap(hdc_win, w, h);
    let old_bmp = SelectObject(mem, HGDIOBJ(bmp.0));

    let s = ST.with(|st| st.borrow().scale);
    let px = |v: i32| (v as f32 * s) as i32;

    // 底层：浅灰
    let bg = CreateSolidBrush(COLORREF(rgb(0xF5, 0xF5, 0xF5)));
    let full = RECT { left: 0, top: 0, right: w, bottom: h };
    FillRect(mem, &full, bg);
    let _ = DeleteObject(HGDIOBJ(bg.0));

    // 标题条：比底色再浅一点点，靠一条分隔线划分
    let bar = CreateSolidBrush(COLORREF(rgb(0xEE, 0xEE, 0xEE)));
    let bar_rc = RECT { left: 0, top: 0, right: w, bottom: px(TITLE_H) };
    FillRect(mem, &bar_rc, bar);
    let _ = DeleteObject(HGDIOBJ(bar.0));

    let _ = SetBkMode(mem, TRANSPARENT);

    let (code, cands, sel, word, auto_code, server, hint, hint_ok, focus) = ST.with(|st| {
        let st = st.borrow();
        (
            st.code.clone(),
            st.candidates.clone(),
            st.selected,
            st.word.clone(),
            st.auto_code.clone(),
            st.server,
            st.hint.clone(),
            st.hint_ok,
                    st.focus,
)
    });

    // 标题 + 副标题
    with_font(mem, px(15), true, || {
        text_at(mem, px(18), px(12), rgb(0x1F, 0x1F, 0x1F), "五笔98 · 加词");
    });
    with_font(mem, px(12), false, || {
        text_at(
            mem,
            px(150),
            px(15),
            if server { rgb(0x10, 0x7C, 0x41) } else { rgb(0xB0, 0x30, 0x30) },
            if server { "· 引擎已连接" } else { "· 引擎离线" },
        );
    });

    // 关闭按钮：右下一点的两条斜线
    {
        let cx = w - px(26);
        let cy = px(20);
        let r = px(6);
        SetTextColor(mem, COLORREF(rgb(0x60, 0x60, 0x60)));
        // 用文字画 × 最省事，字形由字体负责
        with_font(mem, px(18), false, || {
            let t = wtext("✕");
            let tw = text_width(mem, "✕");
            let _ = TextOutW(mem, cx - tw / 2, cy - px(11), &t);
        });
        let _ = r;
    }

    // ---- 编码行 ----
    // 2026-12-02：焦点字段的标签变蓝加粗，用户一眼知道在改哪个
    let code_focus = focus == Focus::Code;
    with_font(mem, px(12), code_focus, || {
        let c = if code_focus { rgb(0x0F, 0x6C, 0xBD) } else { rgb(0x80, 0x80, 0x80) };
        text_at(mem, px(20), px(60), c, "编码(可改)");
    });
    with_font(mem, px(26), true, || {
        if focus == Focus::AutoCode {
            // 正在下方「自动码」处改码，顶部不再显示同一缓冲，避免两处都亮。
            text_at(mem, px(92), px(52), rgb(0xB0, 0xB0, 0xB0), "↓见自动码");
        } else {
            let shown = if code.is_empty() { "—" } else { &code };
            let color = if code.is_empty() { rgb(0xB0, 0xB0, 0xB0) } else { rgb(0x0F, 0x6C, 0xBD) };
            text_at(mem, px(92), px(52), color, shown);
        }
    });

    // ---- 候选区：和打字时同一套 3D 球面渲染 ----
    // 改自动码时不出候选：此处 code 是「最终写库的码」而非查询码，
    // 强制画空态（draw_balls 空候选会显示提示），避免残留查询候选干扰。
    let empty_cands: Vec<String> = Vec::new();
    let shown_cands: &[String] = if focus == Focus::AutoCode { &empty_cands } else { &cands };
    draw_balls(mem, s, shown_cands, sel);

    // ---- 分隔线 ----
    let sep = CreateSolidBrush(COLORREF(rgb(0xE2, 0xE2, 0xE2)));
    let sep_rc = RECT { left: px(20), top: px(284), right: w - px(20), bottom: px(285) };
    FillRect(mem, &sep_rc, sep);
    let _ = DeleteObject(HGDIOBJ(sep.0));

    // ---- 词条行 ----
    let word_focus = focus == Focus::Word;
    with_font(mem, px(12), word_focus, || {
        let c = if word_focus { rgb(0x0F, 0x6C, 0xBD) } else { rgb(0x80, 0x80, 0x80) };
        text_at(mem, px(20), px(296), c, "词条");
    });
    with_font(mem, px(26), true, || {
        let shown = if word.is_empty() { "—" } else { &word };
        let color = if word.is_empty() { rgb(0xB0, 0xB0, 0xB0) } else { rgb(0x1F, 0x1F, 0x1F) };
        text_at(mem, px(72), px(288), color, shown);
    });

    // 自动码：词条右边固定位置。**焦点在 AutoCode 时直接就地编辑这个位置**：
    // 显示 code（用户正在敲的值）而非 auto_code，并用深色 + 下划线提示可编辑。
    let ac_focus = focus == Focus::AutoCode;
    if !auto_code.is_empty() || ac_focus {
        with_font(mem, px(12), ac_focus, || {
            let c = if ac_focus { rgb(0x0F, 0x6C, 0xBD) } else { rgb(0x80, 0x80, 0x80) };
            text_at(mem, px(330), px(296), c, "自动码(点改)");
        });
        let shown = if ac_focus { &code } else { &auto_code };
        with_font(mem, px(20), true, || {
            let c = if ac_focus { rgb(0x0F, 0x6C, 0xBD) } else { rgb(0x5A, 0x9A, 0xD0) };
            text_at(mem, px(400), px(290), c, shown);
        });
        // 焦点时画一条下划线当"输入框"视觉提示
        if ac_focus {
            let ul = CreateSolidBrush(COLORREF(rgb(0x0F, 0x6C, 0xBD)));
            let tw = (shown.chars().count().max(1) * 12) as i32;
            let ul_rc = RECT {
                left: px(400), top: px(312),
                right: px(400) + px(tw), bottom: px(313),
            };
            FillRect(mem, &ul_rc, ul);
            let _ = DeleteObject(HGDIOBJ(ul.0));
        }
    }

    // ---- 提示行 ----
    with_font(mem, px(13), false, || {
        let color = if hint_ok { rgb(0x68, 0x68, 0x68) } else { rgb(0xC4, 0x2B, 0x1C) };
        text_at(mem, px(20), px(332), color, &hint);
    });

    let _ = BitBlt(hdc_win, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
    SelectObject(mem, old_bmp);
    let _ = DeleteObject(HGDIOBJ(bmp.0));
    let _ = DeleteDC(mem);
    let _ = EndPaint(hwnd, &ps);
}

// ---------- 窗口 ----------

/// 把窗口强行提到前台。
///
/// `SetForegroundWindow` 对非前台进程会被系统拒绝（防焦点窃取）。
/// 标准绕法：先把自己和当前前台线程的输入队列挂在一起，借它的资格调，
/// 调完立刻脱钩。这是「独立进程被拉起后也要能马上收键」的关键一步。
unsafe fn force_foreground(hwnd: HWND) {
    let fg = GetForegroundWindow();
    if fg.0.is_null() || fg == hwnd {
        let _ = SetForegroundWindow(hwnd);
        return;
    }
    let fg_tid = GetWindowThreadProcessId(fg, None);
    let my_tid = GetCurrentThreadId();
    if fg_tid != 0 && fg_tid != my_tid {
        let _ = AttachThreadInput(my_tid, fg_tid, true);
        let _ = SetForegroundWindow(hwnd);
        let _ = AttachThreadInput(my_tid, fg_tid, false);
    } else {
        let _ = SetForegroundWindow(hwnd);
    }
    let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
}

/// 放到光标所在显示器的中间偏上（比屏幕正中更贴近视线）。
unsafe fn place_centered(hwnd: HWND, w: i32, h: i32) {
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let (mut left, mut top, mut right, mut bottom) = (0, 0, 0, 0);
    if GetMonitorInfoW(mon, &mut mi).as_bool() {
        left = mi.rcWork.left;
        top = mi.rcWork.top;
        right = mi.rcWork.right;
        bottom = mi.rcWork.bottom;
    } else {
        right = GetSystemMetrics(SM_CXSCREEN);
        bottom = GetSystemMetrics(SM_CYSCREEN);
    }
    let x = left + (right - left - w) / 2;
    let y = top + (bottom - top - h) / 3;
    let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOZORDER);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => {
            // **摘掉输入法上下文**，拿原始 WM_CHAR。
            //
            // 这一步在内置输入方案里是必须的：不摘，字母会被系统输入法先吃掉
            // （本机那个输入法就是五笔98自己，它会试图把窗口当成编辑区接管），
            // 我们就收不到干净的编码字母了。中文由我们自己问引擎生成。
            let old = ImmAssociateContext(hwnd, HIMC::default());
            let _ = old;

            let dpi = {
                let d = GetDpiForWindow(hwnd);
                if d == 0 { 96 } else { d }
            };
            let scale = dpi as f32 / 96.0;
            ST.with(|s| s.borrow_mut().scale = scale);

            // 圆角窗口（Win11 之外也生效，纯 GDI 方案，不依赖 DWM）
            let (w, h) = ((LW as f32 * scale) as i32, (LH as f32 * scale) as i32);
            let r = (14.0 * scale) as i32;
            let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, r, r);
            SetWindowRgn(hwnd, Some(rgn), true);

            place_centered(hwnd, w, h);
            refresh_candidates();
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1), // 背景自己擦，避免系统先刷一遍造成闪烁
        WM_PAINT => {
            draw(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            // 无边框窗口要能拖：按在标题条上就交给系统的"拖标题"逻辑。
            let y = (lparam.0 as i32) >> 16; // 高 16 位是 y（已带符号）
            let x = (lparam.0 as i32) & 0xFFFF;
            let scale = ST.with(|s| s.borrow().scale);
            let title_h = (TITLE_H as f32 * scale) as i32;
            if y < title_h {
                // 右上角关闭区
                let w = rc_w(hwnd);
                if x > w - (44.0 * scale) as i32 {
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
                let _ = ReleaseCapture();
                let _ = SendMessageW(
                    hwnd,
                    WM_NCLBUTTONDOWN,
                    Some(WPARAM(HTCAPTION as usize)),
                    Some(LPARAM(0)),
                );
            } else {
                // 2026-12-02：点编码行/词条行切换编辑焦点。
                let sy = (y as f32 / scale) as i32;
                let sx = (x as f32 / scale) as i32;
                // 2026-12-04：底部「自动码 jgyt」是用户最想改的地方，但原先它
                // 只是只读展示，点下去反而切到词条焦点、把顶部预填码清空 ——
                // 用户看到的就是「自动码不可更改」。现在点自动码区（x>=330）
                // 直接切到编码行并把 auto_code 填回 code，进入可改状态。
                let auto_code_hit = (284..=318).contains(&sy) && sx >= 320;
                let nf = if auto_code_hit { Some(Focus::AutoCode) }
                         else if (48..=82).contains(&sy) { Some(Focus::Code) }
                         else if (284..=318).contains(&sy) { Some(Focus::Word) }
                         else { None };
                if let Some(f) = nf {
                    ST.with(|s| {
                        let mut s = s.borrow_mut();
                        let prev = s.focus;
                        s.focus = f;
                        if f == Focus::AutoCode {
                            // 点自动码 = 就地进入普通文本编辑：把 auto_code 作为初值放进 code。
                            // 不设 code_autofill（=false）→ 敲字续写、退格逐字删，和编辑框一致；
                            // 自动码是「最终写库的码」不是查询码 —— 清掉候选，
                            // 编辑过程中也绝不能触发候选查询。
                            s.code = s.auto_code.clone();
                            s.code_autofill = false;
                            s.candidates.clear();
                            s.selected = 0;
                        } else if f == Focus::Word && prev == Focus::Code {
                            // 切到词条时清掉查询码；auto_code 展示不受影响。
                            if !s.code_autofill {
                                s.code.clear();
                                s.candidates.clear();
                            }
                        }
                    });
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_CHAR => {
            let ch = char::from_u32(wparam.0 as u32).unwrap_or('\0');
            let guard = SWALLOW_CHAR_VK.with(|g| g.get());
            if trace_enabled() {
                trace_raw(&format!("WM_CHAR ch={ch:?} guard=0x{guard:02X}"));
            }
            // 这个字符是刚被候选消费的那个键派生出来的（数字选候选 / 空格选候选），
            // 不能再落回编辑框，否则词条对了、编码框又被写成「2」。
            if char_is_swallowed(guard) {
                if trace_enabled() { trace_raw("  -> SWALLOWED"); }
                return LRESULT(0);
            }
            if ch.is_ascii_alphanumeric() || ch == '@' || ch == '.' || ch == '_' || ch == '-' {
                // 2026-12-02：按焦点写入。Code=查询码（小写），Word=词条本身（原样）。
                // AutoCode=就在自动码位置改码（复用 code 缓冲，绘制时在该位置显示）。
                let focus = ST.with(|s| s.borrow().focus);
                match focus {
                    Focus::Code | Focus::AutoCode => {
                        ST.with(|s| {
                            let mut guard = s.borrow_mut();
                            let s = &mut *guard;
                            // 预填的自动码：第一下打字就是接管，整段替换而非续写
                            begin_code_edit(&mut s.code, &mut s.code_autofill);
                            s.code.push(ch.to_ascii_lowercase());
                        });
                        if focus == Focus::Code {
                            refresh_candidates();
                        }
                    }
                    Focus::Word => {
                        ST.with(|s| s.borrow_mut().word.push(ch));
                        recompute_code();
                    }
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u32;
            // 上一个键的字符闸门只在同键（自动重复）时保留；换键就作废，
            // 避免误吞后面正常输入的字母。
            SWALLOW_CHAR_VK.with(|g| g.set(advance_swallow_guard(g.get(), vk, false)));
            if trace_enabled() {
                trace_raw(&format!("WM_KEYDOWN vk=0x{vk:02X}"));
            }
            let mut redraw = true;
            match vk {
                0x1B => {
                    // Esc：关窗（有词条在手时先退回到空态，再按一次才关）
                    let (has_code, has_word) = ST.with(|s| {
                        let s = s.borrow();
                        (!s.code.is_empty(), !s.word.is_empty())
                    });
                    if has_code || has_word {
                        ST.with(|s| {
                            let mut s = s.borrow_mut();
                            s.code.clear();
                            s.code_autofill = false;
                            s.candidates.clear();
                            s.word.clear();
                            s.auto_code.clear();
                            s.selected = 0;
                        });
                        LAST_CODE.with(|c| c.borrow_mut().clear());
                        SWALLOW_CHAR_VK.with(|g| g.set(reset_swallow_guard()));
                        let _ = with_engine(|e| e.send(0xFF1B));
                        ST.with(|s| {
                            s.borrow_mut().hint =
                                "敲五笔编码取字 · 数字/空格上屏 · 回车写库（z 开头可拼音反查）".into();
                        });
                    } else {
                        let _ = DestroyWindow(hwnd);
                        return LRESULT(0);
                    }
                }
                0x08 => {
                    // 2026-12-02：按当前焦点删除对应字段的最后一字。
                    let focus = ST.with(|s| s.borrow().focus);
                    match focus {
                        Focus::Code => {
                            ST.with(|s| {
                                let mut guard = s.borrow_mut();
                                let s = &mut *guard;
                                // 查询码：预填自动码第一次退格整段清（整段接管语义）
                                if s.code_autofill {
                                    begin_code_edit(&mut s.code, &mut s.code_autofill);
                                } else {
                                    s.code.pop();
                                }
                            });
                            refresh_candidates();
                        }
                        Focus::AutoCode => {
                            // 自动码是就地编辑的**普通文本域**：退格逐字删。
                            // 用户已经明确点进来改码，不该再套「预填码整段清」语义。
                            ST.with(|s| {
                                let mut guard = s.borrow_mut();
                                let s = &mut *guard;
                                s.code.pop();
                                s.code_autofill = false; // 已接管，之后敲字续写
                            });
                        }
                        Focus::Word => {
                            let trimmed = ST.with(|s| {
                                let mut v: Vec<char> = s.borrow().word.chars().collect();
                                v.pop();
                                v.into_iter().collect::<String>()
                            });
                            ST.with(|s| s.borrow_mut().word = trimmed);
                            recompute_code();
                        }
                    }
                }
                0x20 => {
                    // 空格 = 取第一个候选（追加到词条）
                    let picked = ST.with(|s| s.borrow().candidates.first().cloned());
                    if let Some(c) = picked {
                        pick_candidate(&c);
                    }
                }
                0x0D => {
                    // 回车 = 写库
                    // 2026-12-02：用户手改过编码（code 非空）就用它，否则用自动算的。
                    // 原流程取字后 code 会清空，所以正常路径仍走 auto_code。
                    let (word, code) = ST.with(|s| {
                        let s = s.borrow();
                        let final_code = if !s.code.is_empty() { s.code.clone() } else { s.auto_code.clone() };
                        (s.word.clone(), final_code)
                    });
                    if word.is_empty() || code.is_empty() {
                        ST.with(|s| {
                            let mut s = s.borrow_mut();
                            s.hint = if word.is_empty() {
                                "还没取字：敲五笔码或 z+拼音".into()
                            } else {
                                format!("「{word}」的码没算出来，先取字")
                            };
                            s.hint_ok = false;
                        });
                    } else {
                        let ok = with_engine(|e| e.client.add_word_commit(&word, &code, 100))
                            .unwrap_or(false);
                        ST.with(|s| {
                            let mut s = s.borrow_mut();
                            if ok {
                                // 2026-12-03：重新加回一个被删过的词时，清掉前端隐藏词表，
                                // 否则它会被删词兜底永久挡住、敲码也出不来。
                                if let Ok(appdata) = std::env::var("APPDATA") {
                                    let p = std::path::PathBuf::from(appdata)
                                        .join("Rime").join("weasel_hidden_words.txt");
                                    if let Ok(content) = std::fs::read_to_string(&p) {
                                        let kept: Vec<&str> = content.lines()
                                            .filter(|l| l.trim() != word)
                                            .collect();
                                        let _ = std::fs::write(&p, kept.join("\n") + "\n");
                                    }
                                }
                                // 服务端只在"确实新增"和"本来就有"两种情况下都返回成功，
                                // 前端分不出来，所以这里说"已提交"而不是"已写入"——不撒谎。
                                s.hint = format!("已提交：{word}（{code}）· 敲码可验证");
                                s.hint_ok = true;
                                s.code.clear();
                                s.code_autofill = false;
                                s.candidates.clear();
                                s.word.clear();
                                s.auto_code.clear();
                                s.selected = 0;
                            } else {
                                s.hint = "写库失败：引擎未连接".into();
                                s.hint_ok = false;
                            }
                        });
                        LAST_CODE.with(|c| c.borrow_mut().clear());
                        SWALLOW_CHAR_VK.with(|g| g.set(reset_swallow_guard()));
                        let _ = with_engine(|e| e.send(0xFF1B));
                    }
                }
                0x31..=0x39 => {
                    let idx = candidate_index_for_vk(vk).unwrap_or(usize::MAX);
                    let picked = ST.with(|s| s.borrow().candidates.get(idx).cloned());
                    if let Some(c) = picked {
                        pick_candidate(&c);
                        // 数字已用于取候选：挡住 TranslateMessage 随后投递的同键 WM_CHAR。
                        // 用 VK 而不是"吞一次"，按住数字自动重复时才不会第二次写码。
                        SWALLOW_CHAR_VK.with(|g| g.set(advance_swallow_guard(g.get(), vk, true)));
                        if trace_enabled() {
                            trace_raw("  -> digit picked candidate; guard set");
                        }
                    }
                }
                _ => redraw = false,
            }
            if redraw {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_KEYUP => {
            let vk = wparam.0 as u32;
            SWALLOW_CHAR_VK.with(|g| g.set(release_swallow_guard(g.get(), vk)));
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            // 失焦时不一定收得到 KEYUP，别把闸门永久留在开的状态。
            SWALLOW_CHAR_VK.with(|g| g.set(reset_swallow_guard()));
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            SWALLOW_CHAR_VK.with(|g| g.set(reset_swallow_guard()));
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 控制台自检：不弹窗，只把「连服务端 → 发编码 → 拿候选」跑一遍。
fn selftest() {
    // 可选：`--selftest <编码>`，不给就默认 khlg。
    let code = std::env::args()
        .skip_while(|a| a != "--selftest")
        .nth(1)
        .unwrap_or_else(|| "khlg".to_string());
    println!("[1] 尝试连接服务端…（测试编码 {code}）");
    match Engine::open() {
        Some(eng) => {
            println!("[2] 连接成功 sid={}", eng.client.session_id);
            let mut last = Vec::new();
            for ch in code.chars() {
                let (cands, commit) = eng.send(ch as u32);
                println!("[3] 键 {:?} → {} 个候选 commit={:?}", ch, cands.len(), commit);
                for (i, c) in cands.iter().take(6).enumerate() {
                    println!("      {}. {}", i + 1, c);
                }
                if !cands.is_empty() {
                    last = cands;
                }
            }
            if last.is_empty() {
                println!("[4] ✗ 链路通但拿不到候选");
            } else {
                println!("[4] ✓ 真候选：{}", last.join(" / "));
            }
        }
        None => println!("[2] ✗ 连接失败（服务端没起来 / 管道名不对）"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--selftest") {
        selftest();
        return;
    }

    // 被 Ctrl+= 拉起时带预填：`--word 中国 --code khlg`。
    // 用户按 Ctrl+= 的本意就是"给刚打的词加编码"，所以词条和编码都替他填好，
    // 回车即写库；想换词就直接敲字母，窗口会清掉预填重来。
    let mut pre_word = String::new();
    let mut pre_code = String::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--word" if i + 1 < args.len() => {
                pre_word = args[i + 1].clone();
                i += 2;
            }
            "--code" if i + 1 < args.len() => {
                pre_code = args[i + 1].clone();
                i += 2;
            }
            _ => i += 1,
        }
    }
    if !pre_word.is_empty() || !pre_code.is_empty() {
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.word = pre_word.clone();
            s.code = pre_code.clone();
            // 带进来的是自动码，标记成"未接管"：第一次在编码行打字/退格会整段替换。
            s.code_autofill = !pre_code.is_empty();
            if !pre_word.is_empty() {
                s.hint = if pre_code.is_empty() {
                    format!("已带入「{pre_word}」· 回车写库 · 敲字母可重选")
                } else {
                    format!("已带入「{pre_word}」· 点编码行可直接改码 · 回车写库")
                };
            }
        });
    }

    unsafe {
        // 按显示器独立 DPI：不声明的话系统会把窗口整体拉伸，
        // 720 逻辑变 1080 物理，字全是糊的（实测过）。
        let _ = SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        let inst = GetModuleHandleW(None).unwrap();
        let cls = w!("WeaselAddWordGui");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: inst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
            lpszClassName: cls,
            ..Default::default()
        };
        RegisterClassW(&wc);

        let scale = 1.0f32; // 真实缩放等窗口建好拿到 DPI 再算
        let w = (LW as f32 * scale) as i32;
        let h = (LH as f32 * scale) as i32;

        let hwnd_res = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cls,
            w!("五笔98 · 加词"),
            WS_POPUP | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            w,
            h,
            None,
            None,
            Some(inst.into()),
            None,
        );
        let hwnd = match hwnd_res {
            Ok(h) => h,
            Err(e) => {
                println!("CreateWindowExW 失败: {e:?}");
                return;
            }
        };
        let _ = SetWindowTextW(hwnd, w!("五笔98 · 加词"));
        let _ = ShowWindow(hwnd, SW_SHOW);
        force_foreground(hwnd);
        let _ = UpdateWindow(hwnd);

        // 第一个字母进来之前先连引擎，省得第一下按键有 3 秒延迟。
        // 连不上也无所谓：窗口照常可用，只是状态灯是红的。
        with_engine(|_| ());

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ctrl+= 带进来的自动码：第一次动手整段替换（不是续写）。
    #[test]
    fn autofill_code_is_replaced_on_first_keystroke() {
        let mut code = "khlg".to_string();
        let mut autofill = true;
        begin_code_edit(&mut code, &mut autofill);
        assert!(code.is_empty(), "自动码应在第一次编辑时清空");
        assert!(!autofill, "清空后即视为用户接管");
        code.push('k');
        assert_eq!(code, "k", "新敲的码应成为唯一内容");
        // 之后继续打字是正常追加
        code.push('h');
        assert_eq!(code, "kh");
    }

    /// 用户已经在改的码不能被再次清掉。
    #[test]
    fn manual_code_survives_further_edits() {
        let mut code = "khl".to_string();
        let mut autofill = false;
        begin_code_edit(&mut code, &mut autofill);
        assert_eq!(code, "khl");
        assert!(!autofill);
    }

    /// 空码 + autofill 标记的场景不能凭空产生内容。
    #[test]
    fn empty_autofill_code_stays_empty() {
        let mut code = String::new();
        let mut autofill = true;
        begin_code_edit(&mut code, &mut autofill);
        assert!(code.is_empty());
        assert!(!autofill);
    }

    /// 数字选候选后，TranslateMessage 派生出来的 WM_CHAR 必须被吞掉。
    #[test]
    fn digit_pick_swallows_following_char_until_keyup() {
        assert_eq!(candidate_index_for_vk(0x31), Some(0));
        assert_eq!(candidate_index_for_vk(0x39), Some(8));
        assert_eq!(candidate_index_for_vk(0x30), None); // 0 不参与选候选
        assert_eq!(candidate_index_for_vk(0x41), None);

        let mut guard = 0u32;
        guard = advance_swallow_guard(guard, 0x32, true);
        assert_eq!(guard, 0x32);
        assert!(char_is_swallowed(guard), "数字 2 选候选后其 WM_CHAR 应被吞");

        // 按住自动重复：同键 WM_KEYDOWN 不能解除闸门。
        guard = advance_swallow_guard(guard, 0x32, false);
        assert!(char_is_swallowed(guard));

        guard = release_swallow_guard(guard, 0x32);
        assert_eq!(guard, 0, "抬键后恢复正常输入");
        assert!(!char_is_swallowed(guard));
    }

    /// 换成别的键时旧闸门必须立刻作废，否则会误吞下一个字母。
    #[test]
    fn stale_digit_guard_is_released_by_another_key() {
        let guard = advance_swallow_guard(0x32, 0x41, false);
        assert_eq!(guard, 0);
        assert!(!char_is_swallowed(guard));
    }

    /// 回车写库 / Esc 清空 / 失焦时闸门必须整体归零，避免下次输入残留。
    #[test]
    fn enter_and_escape_clear_guard() {
        assert_eq!(reset_swallow_guard(), 0);
        assert_eq!(release_swallow_guard(0x32, 0x1B), 0x32); // 异键抬键不动闸门
    }
}
