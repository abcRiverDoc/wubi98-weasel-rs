// 发布版必须是 Windows GUI 子系统：否则双击自启/安装器调用都会弹黑色控制台，
// 用户关掉它就把正式管道一起关掉 → 「装完不能打字」。调试版保留控制台看日志。
// 借鉴：RFC 1665 / Rust `windows_subsystem` 属性（release-only 的标准做法）。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! 五笔98 Rust 服务端进程（完整替换 C++ WeaselServer.exe）。
//!
//! # 架构（与行业同类项目 WindInput / MSIME / openime 一致）
//!
//! ```text
//! TSF 前端 DLL ──Named Pipe──> WeaselServer.exe (本进程, Rust)
//!                                  ├─ 管道主循环 + 18 命令分发
//!                                  ├─ 会话管理 (ipc_id → Rime 会话)
//!                                  ├─ R1 决策内核 (~ / \ / F4)  ← Rust 实际接管
//!                                  ├─ librime-next 引擎 (进程内)
//!                                  └─ 响应协议 (行式 + boost 候选)
//! 候选渲染 ──> candhost64.exe (独立进程, 已是 Rust)
//! ```
//!
//! # 管道选择（2026-12-06 定案）
//!
//! 默认接管正式管道 `WeaselNamedPipe`（自启项无需带参数即可打字）。
//! 只有显式 `/shadow` 才进影子管道 `WeaselNamedPipeRS`，供开发 A/B 对拍；
//! `/live` 保留为兼容旧调用方式，两者同时出现时 live 优先。
//!
//! `/q` 与 `/quit` 是**控制动词**，不是启动模式：
//! 连上已运行的服务发一条 `ShutdownServer` 后立刻退出，绝不新建服务端。
//! 对齐 C++ `WeaselServer.cpp` 的 `if (quit) { client.ShutdownServer(); return 0; }`。
//! 旧 Rust 版把 `/quit` 当普通启动 → NSIS `ExecWait` 卡死 + 弹影子黑窗，已修。

mod ai_complete;
mod command_direct;
mod ipc;
mod local_assoc;
mod respond;
mod sentence_memory;
mod session;
mod tray;

#[allow(unused_imports)]
use ipc::{Cmd, KeyEvent, PipeMessage, WM_APP};
use session::{ContextSnapshot, ServerState};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(windows)]
use weasel_core::pipe::PipeServer;

/// 正式管道名（与 C++ `WEASEL_IPC_PIPE_NAME` 一致）。
const PIPE_NAME_LIVE: &str = "WeaselNamedPipe";
/// 影子管道名（仅显式 `/shadow` 使用，供开发 A/B；不碰真实服务端）。
const PIPE_NAME_SHADOW: &str = "WeaselNamedPipeRS";
/// TSF/ibus 16 位 mask 的抬键位；引擎侧是 bit30（见 session::expand_ibus_modifier）。
const TSF_RELEASE_MASK: u16 = 1 << 14;
/// ibus 修饰位（低 8 位直接传给 librime，见 session::expand_ibus_modifier）。
const TSF_CONTROL_MASK: u16 = 1 << 2;
const TSF_SHIFT_MASK: u16 = 1 << 0;
/// TSF/ibus Alt 位（与 `tsf::keysym::ALT_MASK`、`server::keys::ALT_MASK` 对齐）。
/// 2026-12-08：Ctrl+Alt+数字走全局候选序号置顶。
const TSF_ALT_MASK: u16 = 1 << 3;

/// fix59/61：AI 候选「闲置超时」窗口（用户反馈：输入停止一段时间后 AI 应该停止联想；
/// fix61 明确为「输入停止 3 秒以上没有反应时也应该停止联想」）。
/// 上屏后的整句提示沿用 fix58 语义，但只保留在最后一次键输入的 `AI_IDLE_TIMEOUT_MS`
/// 以内；超时后不再显示 AI/联想行，也不再继续向模型请求下一句。
/// 输入中（有编码/preedit）属于正在打字，不受此窗口限制。
const AI_IDLE_TIMEOUT_MS: u128 = 3_000;

/// fix61：符号/标点键 —— 输入阶段出现符号视为本轮（上屏后）AI 联想已结束。
/// 字母/数字/退格/功能键不算；`; , . / ' [ ] \ - = ~ 等 ASCII 半角符号与全角标点都算。
fn is_symbol_key(keycode: u16) -> bool {
    matches!(
        keycode,
        0x20 // 空格（组合态里也是上屏）
            | 0x21..=0x2F // ! " # $ % & ' ( ) * + , - . /
            | 0x3A..=0x40 // : ; < = > ? @
            | 0x5B..=0x60 // [ \ ] ^ _ `
            | 0x7B..=0x7E // { | } ~
            | 0x3000..=0x303F // CJK 标点（。、《》等）
            | 0xFF00..=0xFF20 // 全角符号
    )
}

/// fix59：当前会话是否处于「英文态」。英文态不应出 AI 候选（用户反馈：
/// 「切换到英文状态时，ai候选自动消失」）。来源：Rime ascii_mode 或方案 id 含 en。
fn ai_ascii_blocked(status: &(bool, bool, bool, bool, String)) -> bool {
    status.1 || status.4.to_ascii_lowercase().contains("en")
}

/// fix59：上屏后（preedit 空）的 AI/联想行是否已超过闲置窗口。
fn ai_idle_expired(idle_ms: u128) -> bool {
    idle_ms >= AI_IDLE_TIMEOUT_MS
}

/// 清掉某会话的 AI 显示/在途状态（英态、闲置超时、隐私框、句末标点等场景共用）。
fn clear_ai_state(s: &mut ServerState) {
    s.ai.invalidate_pending();
    s.ai_signature = None;
}

/// fix59：从显示快照里剔除 AI/联想行，并修正高亮（回退到第一条原生候选）。
fn strip_ai_rows(ctx: &mut ContextSnapshot) {
    let is_ai = |i: usize, comments: &[String]| {
        comments
            .get(i)
            .is_some_and(|c| c == ai_complete::AI_COMMENT || c == ai_complete::LOCAL_COMMENT)
    };
    if !(0..ctx.comments.len()).any(|i| is_ai(i, &ctx.comments)) {
        return;
    }
    let mut i = 0usize;
    let mut removed_before_hl = 0usize;
    while i < ctx.candidates.len() {
        if is_ai(i, &ctx.comments) {
            if i < ctx.highlighted {
                removed_before_hl += 1;
            }
            ctx.candidates.remove(i);
            if i < ctx.comments.len() {
                ctx.comments.remove(i);
            }
            if i < ctx.labels.len() {
                ctx.labels.remove(i);
            }
            if i < ctx.virtual_texts.len() {
                ctx.virtual_texts.remove(i);
            }
            if i < ctx.remap.len() {
                ctx.remap.remove(i);
            }
        } else {
            i += 1;
        }
    }
    ctx.highlighted = if ctx.highlighted >= ctx.candidates.len() {
        0
    } else {
        ctx.highlighted.saturating_sub(removed_before_hl)
    };
}

/// Ctrl+数字 / Ctrl+Shift+数字：还原成第几个候选。Ctrl+0 视作第 10 个。
///
/// 2026-12-07 修「删词功能失效」：TSF 侧 `keysym::vk_to_keycode` 用
/// `ToUnicodeEx` 按当前 Shift 取字符，按住 Shift 时主键盘数字键拿到的是
/// `)!@#$%^&*(` 而不是 `'0'..'9'`（C++ `CandidateOps.cpp::DigitFromKeycode`
/// 的注释写死了同一个坑）。旧版只认 0x30..=0x39 → `Ctrl+Shift+数字`
/// 在进引擎前整条分支落空，删词永久失效；前端的 hidden_words 兜底只在
/// down 阶段生效且进程内临时，微信这类只派发 test-key 的宿主救不回来。
/// 这里同时接受 Shift 后的那排符号，与 C++ 判据一致。
fn digit_slot(keycode: u16) -> Option<usize> {
    if (0x30..=0x39).contains(&keycode) {
        return Some((keycode - 0x30) as usize);
    }
    const SHIFTED: [u8; 10] = [b')', b'!', b'@', b'#', b'$', b'%', b'^', b'&', b'*', b'('];
    SHIFTED.iter().position(|&c| c as u16 == keycode)
}

/// keycode 是 Shift 后的符号形态（说明组合键里确实按着 Shift）。
/// 即使某个宿主漏传 shift mask，也按删词处理，绝不误当成调序。
fn is_shifted_digit(keycode: u16) -> bool {
    digit_slot(keycode).is_some() && !(0x30..=0x39).contains(&keycode)
}

/// Ctrl+Shift+R：恢复最近一次被压制的候选（非常用字开关）。
/// 2026-12-22 用户嫌 Ctrl+Alt+Shift+数字太长，改成两键组合；
/// 四键旧组合保留为兼容别名。带 Shift 时 ToUnicodeEx 常给大写 'R'(0x52)，
/// 个别宿主若漏传 shift mask，也用大写形态兜底判定。
fn is_restore_suppressed_key(keycode: u16, mask: u16) -> bool {
    let is_r = keycode == b'R' as u16 || keycode == b'r' as u16;
    let ctrl = (mask & TSF_CONTROL_MASK) != 0;
    let shift = keycode == b'R' as u16 || (mask & TSF_SHIFT_MASK) != 0;
    let alt = (mask & TSF_ALT_MASK) != 0;
    is_r && ctrl && shift && !alt
}

/// Alt+Shift+数字：恢复压制（0=栈顶，N=倒数第 N 条）。
/// 不带 Ctrl（Ctrl+Alt+Shift+数字 是服务端兼容别名，在 Ctrl 分支里处理）。
fn alt_shift_digit_slot(keycode: u16, mask: u16) -> Option<usize> {
    if (mask & TSF_CONTROL_MASK) != 0 || (mask & TSF_ALT_MASK) == 0 {
        return None;
    }
    let shift = is_shifted_digit(keycode) || (mask & TSF_SHIFT_MASK) != 0;
    if !shift {
        return None;
    }
    digit_slot(keycode)
}

/// 组合中无修饰键时，数字/标点选第 N 个候选（display 序号，0 基）。
/// 必须与 C++ RimeWithWeasel.cpp `ProcessKeyEvent` 的 display 口径逐项一致：
///   `1..9`→0..8, `0`→9, `;`→1, `'`→2, `,`→3。
/// 2026-12-13 修复：旧版漏了 `,`→3，导致用户「用 , 上屏第 4 候选命令直通车」
/// 落空——按键漏到引擎当普通标点处理，token 永不进 respond_now 执行。
fn candidate_display_slot(keycode: u16) -> Option<usize> {
    match keycode {
        0x31..=0x39 => Some((keycode - 0x31) as usize),
        0x30 => Some(9),
        0x3B => Some(1), // ;
        0x27 => Some(2), // '
        0x2C => Some(3), // , —— 第 4 候选（命令直通车常在此位）
        _ => None,
    }
}

/// 拉起词典反查（优先 Rust dict_query.exe，回退 C++ WeaselDictQuery.exe）。
///
/// 复用旧 C++ 服务端那套已验证的对话框：多词典勾选 / 拖动排序 / 字号 /
/// 窗口位置记忆 / Freewb 私有库解码 / 字根拆分置顶 / 导入词典。
/// 独立进程是为了不阻塞 Rust 服务端的管道主循环。
#[cfg(windows)]
fn spawn_dict_query(word: &str) {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::System::Threading::{
        CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
    };

    // fix85：优先 Rust 版 dict_query.exe，不存在（旧版安装）才回退 C++ WeaselDictQuery.exe。
    let dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let exe = dir
        .as_ref()
        .map(|d| d.join("dict_query.exe"))
        .filter(|p| p.exists())
        .or_else(|| {
            dir.as_ref()
                .map(|d| d.join("WeaselDictQuery.exe"))
                .filter(|p| p.exists())
        });
    let Some(exe) = exe else {
        eprintln!("[RustServer] Ctrl+/ 找不到 dict_query.exe");
        return;
    };
    let mut exe_w: Vec<u16> = exe.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // fix87：dict_query.exe 现在带 GUI（无参或 --gui 都开窗口）；旧 C++ 版用位置参数。
    // 统一传 `--gui "word"`（Rust 版认；老 C++ 版会忽略未知参数，行为不变）。
    let mut cmd: Vec<u16> = format!("\"{}\" --gui \"{}\"", exe.display(), word.replace('"', ""))
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let mut si = STARTUPINFOW::default();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi = PROCESS_INFORMATION::default();
        // 不加 CREATE_NO_WINDOW：词典对话框必须可见。flags=0 即默认创建方式。
        let ok = CreateProcessW(
            windows::core::PCWSTR(exe_w.as_mut_ptr()),
            Some(windows::core::PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            PROCESS_CREATION_FLAGS(0),
            None,
            None,
            &si,
            &mut pi,
        );
        if ok.is_ok() {
            let _ = windows::Win32::Foundation::CloseHandle(pi.hThread);
            let _ = windows::Win32::Foundation::CloseHandle(pi.hProcess);
        } else {
            eprintln!("[RustServer] 拉起词典对话框失败: {ok:?}");
        }
    }
}

/// 只有修饰键的抬键才必须送到引擎（Shift 单击切中英文靠它）。
/// 普通字母/数字/标点的抬键若进引擎，会被 librime-next 当成新的 keydown，
/// 于是打 d 再打 d 得到 ddd。
fn is_modifier_keycode(k: u16) -> bool {
    matches!(
        k,
        0xffe1 | 0xffe2 // Shift_L / Shift_R
            | 0xffe3 | 0xffe4 // Control_L / Control_R
            | 0xffe5 // Caps_Lock
            | 0xffe9 | 0xffea // Alt_L / Alt_R
    )
}

/// C++ 只认精确匹配的小写 `/q` `/quit`；这里放宽大小写，仍然不会误吃启动参数。
fn is_quit_arg(a: &str) -> bool {
    a.eq_ignore_ascii_case("/q") || a.eq_ignore_ascii_case("/quit")
}

#[cfg(windows)]
fn signal_quit(user: &str) {
    use weasel_core::pipe::PipeClient;

    // 完整的 PipeMessage { msg, wParam, lParam }，12 字节小端，与 C++ Client 一致。
    let mut req = [0u8; 12];
    req[0..4].copy_from_slice(&(Cmd::ShutdownServer as u32).to_le_bytes());

    // 先正式管道、再影子管道：安装器要能停掉 1.0.0/89 留下的影子服务端。
    // 只 write、不 read —— 旧服务端即使不回包也不会让 NSIS ExecWait 卡死。
    for name in [PIPE_NAME_LIVE, PIPE_NAME_SHADOW] {
        match PipeClient::connect(user, name) {
            Ok(client) => {
                let _ = client.write(&req);
                return;
            }
            Err(e) => eprintln!("[RustServer] quit: {name} 不可达 ({e})"),
        }
    }
}

/// 声明进程为 Per-Monitor DPI-Aware V2。
///
/// 2026-12-06 用户「托盘猫太不清楚」根因之一：进程若不声明 DPI 感知，
/// 系统按 96 DPI 画 16px 图标再拉伸到 125%/150% 显示（本机 AppliedDPI=120），
/// 汉字笔画被双线性插值糊掉。声明后 `GetSystemMetrics(SM_CXSMICON)` 返回
/// 真实尺寸（如 20），`make_glyph_icon` 按该尺寸 + 4× 超采样绘制，不再被拉伸。
/// 托盘无自绘主窗口，菜单用 GetCursorPos 物理坐标，改 DPI 感知不影响其它链路。
#[cfg(windows)]
fn enable_dpi_awareness() {
    use windows::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    unsafe {
        // 返回 Err 表示系统太老不支持 V2，静默忽略（旧系统上 16px 仍可用）。
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// 1.0.0：把覆盖库里的 Reorder 记录注册给引擎，让置顶词进入**候选流头部**。
///
/// 引擎按 `(方案, 原始输入)` 回调这里，权重降序返回要置顶的词。原始输入与原样
/// preedit 都试一遍（`/xl` 存的是带引导符的原串，普通五笔存的是字母串）。
/// 只读内存缓存，不在每键走磁盘。
fn install_pin_provider() {
    use std::collections::HashSet;
    use weasel_core::override_db::{self, Action};

    let ok = librime_next::pin::set_provider(Box::new(|schema_id, input| {
        if schema_id.is_empty() || input.is_empty() {
            return Vec::new();
        }
        let alnum: String = input
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        let mut codes = vec![input.to_string()];
        if !alnum.is_empty() && alnum != input {
            codes.push(alnum);
        }
        let recs = override_db::query_schema(schema_id);
        // 1.0.0：被用户删除的词即使还留着 Reorder 记录也不能再置顶，
        // 否则「引擎把词顶回来、服务端 Delete 又删掉」会打架，表现为候选
        // 重复、删一个两个一起没。Delete 优先于 Reorder。
        // fix49：Delete 记录带 code，只压制当前编码下的置顶；别的编码里
        // 同名词不该被连带压掉（空 code 视为历史全编码记录，保持通配）。
        let deleted: HashSet<String> = recs
            .iter()
            .filter(|r| {
                r.action == Action::Delete
                    && (r.code.is_empty() || codes.iter().any(|c| r.code == *c))
            })
            .map(|r| r.text.clone())
            .collect();
        let mut pins: Vec<(String, i32)> = recs
            .into_iter()
            .filter(|r| {
                r.action == Action::Reorder
                    && !deleted.contains(&r.text)
                    && codes
                        .iter()
                        .any(|c| r.code == override_db::reorder_code(c))
            })
            .map(|r| (r.text, r.weight))
            .collect();
        // 最新置顶的权重最高；同文本只注入一次。
        pins.sort_by(|a, b| b.1.cmp(&a.1));
        let mut seen = HashSet::new();
        pins.into_iter()
            .filter_map(|(text, _)| {
                if text.is_empty() || !seen.insert(text.clone()) {
                    None
                } else {
                    Some(text)
                }
            })
            .collect()
    }));
    if !ok {
        eprintln!("[RustServer] pin provider 已注册，忽略重复注册");
    }
}

fn main() {
    #[cfg(windows)]
    enable_dpi_awareness();

    install_pin_provider();

    let args: Vec<String> = std::env::args().collect();
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "weasel".to_string());

    // 控制动词必须最先处理：绝不能因为 /quit 走到下面的建管道/启托盘路径。
    if args.iter().any(|a| is_quit_arg(a)) {
        #[cfg(windows)]
        signal_quit(&user);
        #[cfg(not(windows))]
        let _ = &user;
        return;
    }
    // 2026-12-06 定案：默认必须接管正式管道。
    // 旧版只有显式 `/live` 才接管，安装后的自启项无参数 → 进入影子管道，
    // 用户打不了字。现在默认 live，仅显式 `/shadow` 才进影子；`/live`
    // 保留为兼容旧调用方式（两者同时出现时 live 优先）。
    let force_live = args.iter().any(|a| a == "/live");
    let shadow = !force_live && args.iter().any(|a| a == "/shadow");
    let live = !shadow;
    let pipe_name = if shadow { PIPE_NAME_SHADOW } else { PIPE_NAME_LIVE };

    // 单实例保护：自启项（无参数）和 NSIS 的 `/live` 会先后拉起同一个 exe，
    // 旧版两个进程都注册托盘图标 → 用户截图里的「状态栏两个」。
    // C++ 是发现旧服务就关掉重开；这里更保守：已有实例就直接退出，
    // 避免把用户正在用的会话/候选一起干掉。
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
        use windows::Win32::System::Threading::CreateMutexW;
        let name = format!(
            "Local\\WeaselServer_{}_{}",
            user,
            if shadow { "shadow" } else { "live" }
        );
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let m = unsafe {
            CreateMutexW(
                None,
                true,
                windows::core::PCWSTR(wide.as_ptr()),
            )
        };
        match m {
            Ok(h) => {
                if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                    unsafe { let _ = CloseHandle(h); }
                    eprintln!("[RustServer] 已有实例在运行，本进程退出（避免双托盘图标）");
                    return;
                }
                // 句柄故意不关闭：进程存活期间一直持有互斥量。
            }
            Err(e) => eprintln!("[RustServer] 单实例互斥量创建失败: {e:?}"),
        }
    }

    eprintln!(
        "[RustServer] starting: pipe=\\\\.\\pipe\\{user}\\{pipe_name} live={live}"
    );

    let state = match ServerState::new() {
        Some(s) => Arc::new(Mutex::new(s)),
        None => {
            eprintln!("[RustServer] failed to initialize engine");
            std::process::exit(1);
        }
    };

    // 2026-12-23：启动即后台预热本地 llama-server，不等第一句话才加载 9B 模型。
    // 只在实际 live 服务（非影子 A/B 探针）时预热，避免探针误拉起本机模型。
    if live || std::env::var_os("WEASEL_AI_PREWARM_SHADOW").is_some() {
        if let Ok(mut s) = state.lock() {
            s.ai.prewarm();
        }
    }

    #[cfg(windows)]
    {
        // 托盘 UI：正式接管时注册图标；仅影子模式默认不注册，
        // 避免开发 A/B 抢走用户正在用的托盘。/tray 可强制影子模式显示。
        let global_shutdown = Arc::new(AtomicBool::new(false));
        let tray_on = live || args.iter().any(|a| a == "/tray");
        match tray::spawn(Arc::clone(&state), Arc::clone(&global_shutdown), tray_on) {
            Ok(Some(handle)) => {
                tray::install_handle(handle);
                eprintln!("[RustServer] tray enabled");
            }
            Ok(None) => eprintln!("[RustServer] tray disabled (shadow mode)"),
            Err(e) => eprintln!("[RustServer] tray spawn failed: {e}"),
        }
        if let Err(e) = run_pipe_loop(&user, pipe_name, state, global_shutdown) {
            eprintln!("[RustServer] pipe loop error: {e}");
            std::process::exit(1);
        }
        eprintln!("[RustServer] pipe loop exited (tray quit)");
    }
    #[cfg(not(windows))]
    {
        eprintln!("[RustServer] 仅支持 Windows");
    }
}

#[cfg(windows)]
fn run_pipe_loop(
    user: &str,
    name: &str,
    state: Arc<Mutex<ServerState>>,
    global_shutdown: Arc<AtomicBool>,
) -> io::Result<()> {
    // 每条连接一个线程，循环处理请求（与 C++ _ProcessPipeThread 一致）。
    // PipeServer 实例本身由线程持有；每次 accept 新建一个实例。
    loop {
        if global_shutdown.load(Ordering::SeqCst) {
            break;
        }
        let server = match PipeServer::create(user, name, 64 * 1024) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[RustServer] CreateNamedPipe failed: {e:?}");
                return Err(io::Error::new(io::ErrorKind::Other, format!("{e:?}")));
            }
        };
        if !server.accept() {
            eprintln!("[RustServer] accept failed, retry");
            continue;
        }
        let st = Arc::clone(&state);
        let gs = Arc::clone(&global_shutdown);
        std::thread::spawn(move || {
            serve_connection(server, st, gs);
        });
    }
    Ok(())
}

#[cfg(windows)]
fn serve_connection(
    server: PipeServer,
    state: Arc<Mutex<ServerState>>,
    global_shutdown: Arc<AtomicBool>,
) {
    let mut shutdown = false;
    loop {
        let req = server.read(64 * 1024);
        if req.is_empty() {
            // 客户端断开 / 管道错误，结束本连接。
            break;
        }
        let Some(msg) = PipeMessage::from_bytes(&req) else {
            continue;
        };
        let Some(cmd) = Cmd::from_u32(msg.msg) else {
            // 未知命令：回 0，body 空。
            let resp = 0u32.to_le_bytes();
            let _ = server.write(&resp);
            continue;
        };

        let (result, body) = dispatch(cmd, &msg, &req, &state, &mut shutdown, &global_shutdown);

        // 响应：4 字节 DWORD result + UTF-16LE body。
        let mut out = Vec::with_capacity(4 + body.len() * 2);
        out.extend_from_slice(&result.to_le_bytes());
        out.extend_from_slice(&ipc::string_to_utf16le(&body));
        let _ = server.write(&out);

        if shutdown {
            break;
        }
    }
    server.disconnect();
}

/// AI 补全轮询：只在打字停顿后请求，且只返回候选/状态，绝不带 commit。
fn ai_poll_response(s: &mut ServerState, id: u32) -> (u32, String) {
    // fix37：隐私输入框不响应 AI 补全（不把内容送进本地模型）。
    if s.is_private(id) {
        return (1, String::new());
    }
    // 用不含 AI 的原生快照算签名/提示词：AI 候选（尤其满页插到前三时）不能影响签名，
    // 否则下一轮 poll 的 first 变成 AI 文本 → 签名漂移 → 重复请求 / AI 行闪烁。
    let snap = s.context_native_with_overrides(id);
    let first = snap.candidates.first().cloned().unwrap_or_default();
    // 2026-12-21：prompt 还要看「前面已上屏的内容」和当前多条候选，
    // 不再只盯首候选；签名同步纳入前文，保证上下文变了就重新请求。
    let history = s.ai_history_of(id);
    let top: Vec<String> = snap.candidates.iter().take(3).cloned().collect();
    let signature = ai_complete::build_signature(&history, &snap.preedit, &top);
    let idle_ms = s.last_key.elapsed().as_millis();
    // fix59（用户反馈 2026-12-26）：
    //  ①「切换到英文状态时，ai候选自动消失」—— 英文态一律不出 AI 候选（也不请求下一句）；
    //  ②「现在 ai 候选一直显示、反复出现不合理；输入停止一段时间后，ai 应该停止联想」——
    //    上屏后的整句提示保留，但只留到最后一次键输入的 AI_IDLE_TIMEOUT_MS 以内；
    //    超时后清掉 AI 结果并停止请求（输入中有编码的状态不受此窗口限制）。
    let status0 = s.status(id);
    let ascii_now = ai_ascii_blocked(&status0);
    let idle_out = ai_idle_expired(idle_ms);
    if ascii_now || (snap.preedit.is_empty() && idle_out) {
        if s.ai_signature.is_some() || !history.is_empty() {
            eprintln!(
                "[RustServer] fix59 清 AI 显示: ascii={ascii_now} preedit_empty={} idle={idle_ms}ms",
                snap.preedit.is_empty()
            );
        }
        s.ai.invalidate_pending();
        s.ai_signature = None;
        s.reset_ai_stability(id);
    }
    // 2026-12-23：停键等待 350ms → 250ms（青简默认 300ms），首条 AI 候选更早出现；
    // fix50：再降到 150ms。实测流式首条只需前缀缓存命中后约 0.2s，停键门槛已从
    // 「主要延迟」退为「防抖」；min_interval 600ms 仍挡住连续打字打满模型。
    // fix58（2026-12-26 用户「语句提示」需求）：原来只在「输入中」（preedit 非空）
    // 才请求续写。陈桥式语句提示的关键是**上屏后也提示下一句** —— 此时 preedit 为空、
    // 候选为空，只有 history（已上屏前文）非空。这里放宽：preedit 非空 **或** history
    // 非空都请求；signature 已含 history，上屏后新前文 → 新签名 → 重新请求。
    let has_ctx = !snap.preedit.is_empty() || !history.is_empty();
    // 上屏后（preedit 空）的整句提示只在闲置窗口内请求；输入中有编码不受限。
    let idle_ok = !snap.preedit.is_empty() || !ai_idle_expired(idle_ms);
    if has_ctx && !ascii_now && idle_ok && signature != "||" && idle_ms >= 150 {
        // 2026-12-22：日期/节日 + 场景词作为软上下文进 prompt（青简式「当前
        // 输入优先、不强套场景」；薄荷式「环境即触发」）。默认关闭场景词时
        // 只有日期背景，用户可配 ai_complete.json 的 scenarios。
        let time_ctx = ai_complete::build_time_context();
        // fix49：显示签名必须与快通道签名一致。原来 `ai_signature` 只在真正发出
        // 请求时更新；用户删掉首候选后 top 变化 → 本轮 signature 变化 →
        // set_instant 写的是新签名，append_ai_candidate 却还拿旧签名去取，
        // 联想行整块消失，表现成「删一个候选、几个一起没」。
        // 现在无条件对齐，旧模型结果因签名不符被 take 拒绝，联想行按新上下文重建。
        // fix60（用户反馈 2026-12-26：「ai 候选数字键不上屏，只能看不能上屏；一直联想下去」）：
        // 根因——fix59 给数字键选 AI 行加了 `s.ai.take(id, &sig)` 预算检，但 take 是
        // **消耗性**的（会把 latest 置 None）。poll 每 200ms 跑一次、显示层又靠
        // `take_display` 取行，于是「数字键按下的那一刻 take 已把结果吃掉」→
        // 预检返回 None → 不上屏；结果又被 poll 重新写回 → 一直联想下去。
        // 修法：数字键不再用 take 做预检（直接 select_candidate，由最终 forced_commit
        // 走 is_ai_token 统一转文本上屏）；这里只保留「写入快照/快通道 + 发起请求」。
        s.ai_signature = Some(signature.clone());
        // fix48 快通道：先同步写入本地零延迟联想行（无 I/O、无模型调用），
        // 用户的候选窗在停键 250ms 后立刻有「联想」行，模型结果到达后自动替换。
        // 注意：set_instant 不消耗请求序号、不置 busy，故不会阻止下面的真实请求。
        // fix74：陈桥式用户语句库优先——曾输入过的整句按已上屏前文给出「后续语句」，
        // 与固定短语表合并去重后走同一套 AI 补全快通道（数字键上屏 / 稳定器 /
        // 500ms 节拍 / 英文态与闲置过滤全部自动复用，零新增按键冲突）。
        // fix75：把「即将上屏的首选候选」并入续写上文，模型与本地联想都明确
        // 接着它写，而不是把 top[0] 当成普通备选 —— 提高候选与补全适配度。
        let (ctx_history, ctx_top) =
            ai_complete::effective_context(&history, &top, !snap.preedit.is_empty());
        let mut instant = local_assoc::build_instant_completions(&ctx_history, &ctx_top, &time_ctx);
        let mut merged = s.sentences.build_hints(&ctx_history, &ctx_top, 3);
        for p in instant.drain(..) {
            if !merged.contains(&p) {
                merged.push(p);
            }
        }
        // fix75：首选上屏后结转的续写优先保留，避免「第一个候选上屏后补全又没了」。
        let carried = s
            .ai_carry_over
            .get(&id)
            .filter(|(sig, _)| sig == &signature)
            .map(|(_, texts)| texts.clone())
            .unwrap_or_default();
        for p in carried {
            if !merged.contains(&p) {
                merged.push(p);
            }
        }
        merged.truncate(3);
        // 记下当前提示对应的完整整句，供 Ctrl+. 取整句 / Ctrl+, 逐字加长。
        s.sentence_hint = merged
            .first()
            .map(|rest| (id, format!("{}{}", ctx_history.trim_end(), rest)));
        s.sentence_prefix_len = 0;
        s.ai.set_instant(id, signature.clone(), merged);
        if !s.ai.busy() {
            let scenarios = s.ai.scenarios().to_string();
            let prompt = ai_complete::build_prompt_with_context(
                &ctx_history,
                &snap.preedit,
                &ctx_top,
                &time_ctx,
                &scenarios,
            );
            // 传入 ctx_history 供解析端裁掉模型复述的重叠前缀（fix23）；
            // ctx_top 供 refine_completions 过滤与候选重复/碎片/时间冲突（fix48）。
            s.ai.request(id, signature, prompt, ctx_history, ctx_top);
        }
    }
    let _ = first;
    let status = s.status(id);
    // fix31：复用上面已取到的原生快照，避免同一帧再走一次完整引擎 get_context。
    let mut ctx = s.context_with_overrides_from_native(id, snap);
    // fix59：英文态 / 上屏后闲置超时 → 显示层同样剔除 AI/联想行（上面已经
    // invalidate_pending 清掉结果，这里兜住 race：本拍 take_display 刚拿到旧结果）。
    let ai_off = ascii_now
        || (ctx.preedit.is_empty() && ai_idle_expired(s.last_key.elapsed().as_millis()));
    if ai_off {
        strip_ai_rows(&mut ctx);
        if let Some(sess) = s.sessions.get_mut(&id) {
            sess.remap.clear();
            sess.virtual_texts.clear();
        }
    }
    // fix58：上屏后（preedit 空）只要候选里有 AI/联想行，也算 composing——提示行
    // 要随候选窗显示；全空才清空。否则上屏后语句提示永远被清掉。
    let has_ai_row = ctx
        .comments
        .iter()
        .any(|c| c == ai_complete::AI_COMMENT || c == ai_complete::LOCAL_COMMENT);
    let composing = status.0 || !ctx.preedit.is_empty() || !ctx.candidates.is_empty() || has_ai_row;
    if !composing {
        ctx.preedit.clear();
        ctx.candidates.clear();
        ctx.comments.clear();
        ctx.labels.clear();
    }
    let body = respond::build_response(
        None,
        Some((composing, status.1, status.2, status.3, status.4.as_str())),
        Some(&ctx),
        None,
        true,
        false,
    );
    (1, body)
}

/// 分发一条命令，返回 (DWORD result, 响应 body 字符串)。
fn dispatch(
    cmd: Cmd,
    msg: &PipeMessage,
    raw: &[u8],
    state: &Arc<Mutex<ServerState>>,
    shutdown: &mut bool,
    global_shutdown: &AtomicBool,
) -> (u32, String) {
    use Cmd::*;
    match cmd {
        Echo => {
            let mut s = state.lock().unwrap();
            // AI 补全轮询借用 ECHO 命令 + 魔数 wParam，不改 C++ IPC 枚举。
            if msg.w_param == ai_complete::AI_POLL_MAGIC {
                return ai_poll_response(&mut s, msg.l_param);
            }
            (s.find_session(msg.l_param), String::new())
        }
        StartSession => {
            let mut s = state.lock().unwrap();
            // fix46：TSF 从不发 FocusOut（宿主崩溃/强杀后的遗留会话无人回收），
            // 在新建会话前低频（≥120s）做一次对账清理，避免 ipc 会话与引擎会话表漂移。
            s.maybe_cleanup_stale_sessions();
            let id = s.add_session(raw);
            if id != 0 {
                // C++ AddSession 会通过 eat 回一条带 status/style 的初始响应，
                // 前端 StartSession 只读 4 字节 session_id，body 由后续 GetResponseData 读。
                let r = make_status_body(&s, id);
                // style 已在本条响应发出，清标记，避免首个 ProcessKey 重复发。
                if let Some(x) = s.sessions.get_mut(&id) {
                    x.style_unsynced = false;
                }
                // 新会话建立后立刻把方案名送进托盘缓存并刷新，
                // 避免托盘线程先于首键读到空会话而停在默认 tooltip。
                s.remember_tray_snapshot();
                tray::request_refresh();
                (id, r)
            } else {
                (0, String::new())
            }
        }
        EndSession => {
            let mut s = state.lock().unwrap();
            (s.remove_session(msg.l_param), String::new())
        }
        ProcessKey => {
            let ev = KeyEvent::from_wparam(msg.w_param);
            let id = msg.l_param;
            let mut s = state.lock().unwrap();
            // AI 补全行只在停顿后出现；任何非数字键立刻作废并继续五笔输入。
            let key_is_release = (ev.mask & TSF_RELEASE_MASK) != 0;
            if !key_is_release {
                // fix61：只有「按下」刷新最后输入时刻 —— 抬键是宿主自动回的，
                // 不能拿它当「用户还在输入」（否则闲置超时会被抬键无限刷新）。
                s.last_key = std::time::Instant::now();
            }
            let is_digit = (0x30..=0x39).contains(&ev.keycode)
                || (0x60..=0x69).contains(&ev.keycode);
            if !is_digit {
                // 2026-12-22：翻页/移动高亮/任意非数字键后，作废在途 AI 请求，
                // 晚到的旧结果不得插入到用户正在看的候选页（青简 revision 机制）。
                s.ai.invalidate_pending();
                s.ai_signature = None;
            }
            // fix61（用户 2026-12-26）：「出现符号的时候 本轮 ai 联想应该结束」。
            // 输入中出现符号（含空格/全角标点）→ 结束本轮上屏后联想：清掉签名与在途
            // 请求，之后的 poll 不再续写；要重新联想需等下次真实键入（last_key 刷新）。
            if !key_is_release && is_symbol_key(ev.keycode) {
                s.ai.invalidate_pending();
                s.ai_signature = None;
                s.reset_ai_stability(id);
            }

            // 普通键抬键绝不能进引擎：librime-next 目前没有像 C++ ConcreteEngine
            // 那样在处理器链前统一过滤 release，非修饰键会被当成新的 keydown，
            // 造成「按 d 再按 d → ddd」、丢键和延迟。修饰键抬键仍需送出（Shift）。
            if (ev.mask & TSF_RELEASE_MASK) != 0 && !is_modifier_keycode(ev.keycode) {
                return (0, String::new());
            }

            // Alt+Shift+数字：恢复被压制候选（用户 2026-12-22 定案新增的备用键）。
            if let Some(d) = alt_shift_digit_slot(ev.keycode, ev.mask) {
                let ok = s.restore_suppressed(id, d as usize);
                eprintln!("[RustServer] Alt+Shift+{d} → 恢复压制 ok={ok} kc=0x{:02x} mask=0x{:04x}",
                    ev.keycode, ev.mask);
                return (1, respond_now(&mut s, id, None));
            }

            // C++ 的 Ctrl 系列热键原本在 RimeWithWeasel/CandidateOps 里处理；
            // Rust 服务端接管后这些键会原样进 librime → 全部「按了没反应」。
            // 这里按 C++ HandleKey 的口径在进引擎之前认领。
            if (ev.mask & TSF_CONTROL_MASK) != 0 && (ev.mask & TSF_RELEASE_MASK) == 0 {
                // fix74：陈桥「提示语句」取整句 / 逐字加长，语义对齐陈桥句号键与逗号键，
                // 但改用 Ctrl 修饰且仅在语句提示行可见时认领 —— 不抢占中文标点与符号上屏，
                // 无提示时 `Ctrl+.` 仍归引擎的简繁标点开关。
                if let Some((sid, whole)) = s.sentence_hint.clone() {
                    if sid == id {
                        if ev.keycode == 0xBE {
                            s.sentence_hint = None;
                            s.sentence_prefix_len = 0;
                            return (1, respond_now(&mut s, id, Some(&whole)));
                        }
                        if ev.keycode == 0xBC {
                            let n = s.sentence_prefix_len + 1;
                            if let Some(ch) = whole.chars().nth(n - 1) {
                                s.sentence_prefix_len = n;
                                if n >= whole.chars().count() {
                                    s.sentence_hint = None;
                                    s.sentence_prefix_len = 0;
                                }
                                return (1, respond_now(&mut s, id, Some(&ch.to_string())));
                            }
                        }
                    }
                }
                // Ctrl+Shift+M / F4：方案切换（不能依赖引擎 handled，否则永远切不动）
                if weasel_server_rs::keys::KeyEvent::new(ev.keycode as u32, ev.mask as u32)
                    .is_schema_switch()
                {
                    let _ = s.switch_schema(id);
                    // C++ OnUpdateUI 会 RequestRefresh()；热键分支是提前 return，
                    // 原来漏了这一步 → 托盘字形/tooltip 一直停在旧方案。
                    tray::request_refresh();
                    return (1, respond_now(&mut s, id, None));
                }
                // Ctrl+/ （Ctrl+? 同键加 Shift）→ 词典反查。
                // 拉起独立 WeaselDictQuery.exe 复用旧版完整对话框，不阻塞管道主循环。
                if ev.keycode == 0x2F || ev.keycode == 0x3F {
                    let snap = s.context(id);
                    let word = snap
                        .candidates
                        .get(snap.highlighted)
                        .cloned()
                        .filter(|w| !w.is_empty())
                        .unwrap_or_else(|| snap.preedit.clone());
                    drop(snap);
                    if !word.is_empty() {
                        #[cfg(windows)]
                        spawn_dict_query(&word);
                        #[cfg(not(windows))]
                        let _ = word;
                        return (1, String::new());
                    }
                }
                // Ctrl+Alt+数字：全局第 N 个候选置顶（0=第 10 个，保持不变）。
                // Ctrl+数字：当前可见页第 N 个；Ctrl+Shift+数字：压制（非常用）。
                // Ctrl+Shift+R：恢复最近一次压制（连续按按压制顺序往回恢复）。
                // Ctrl+Alt+Shift+数字：旧版恢复别名，兼容保留。
                if is_restore_suppressed_key(ev.keycode, ev.mask) {
                    let ok = s.restore_suppressed(id, 0);
                    eprintln!("[RustServer] Ctrl+Shift+R → 恢复压制 ok={ok} kc=0x{:02x} mask=0x{:04x}",
                        ev.keycode, ev.mask);
                    return (1, respond_now(&mut s, id, None));
                }
                if let Some(d) = digit_slot(ev.keycode) {
                    let pos = if d == 0 { 10 } else { d };
                    let alt = (ev.mask & TSF_ALT_MASK) != 0;
                    let shift = is_shifted_digit(ev.keycode)
                        || (ev.mask & TSF_SHIFT_MASK) != 0;
                    eprintln!("[RustServer] ctrl-digit: kc=0x{:02x} mask=0x{:04x} pos={pos} shifted={} alt={}",
                        ev.keycode, ev.mask, shift, alt);
                    // 符号形态（$/#/…）必然带 Shift；数字形态再看 mask。
                    let ok = if alt && shift {
                        // 2026-12-22：Ctrl+Alt+Shift+数字 = 恢复被压制候选。
                        // d==0 → 恢复栈顶最近一次；d==N → 恢复倒数第 N 条。
                        s.restore_suppressed(id, d as usize)
                    } else if alt {
                        s.reorder_global_candidate(id, pos)
                    } else if shift {
                        s.delete_candidate_at(id, pos)
                    } else {
                        s.reorder_candidate(id, pos)
                    };
                    if ok {
                        // ClaimShortcut：抬键由下面的 release 短路吞掉，不进引擎。
                        return (1, respond_now(&mut s, id, None));
                    }
                }
            }

            // composition_empty 从原始 context 读；highlight 用会话里存的显示高亮
            // （覆盖引擎算过），与 C++ m_display_highlight 对齐。
            let (composition_empty, highlight, base_ctx) = {
                let snap = s.context(id);
                let empty = snap.preedit.is_empty();
                let hl = s
                    .sessions
                    .get(&id)
                    .map(|x| x.display_highlight)
                    .unwrap_or(snap.highlighted);
                (empty, hl, snap)
            };

            // 组合结束（空格上屏 / Esc / 重打）后，显示层的高亮覆盖必须失效，
            // 否则下一次输入会把上一次方向键停的位置带过去。
            if composition_empty {
                if let Some(sess) = s.sessions.get_mut(&id) {
                    sess.nav_display_highlight = None;
                }
            }

            // C++ `RimeWithWeasel.cpp:846-858`：组合结束、或用户自己按方向键
            // 换候选时，清掉「调序粘住的高亮」。否则 Ctrl+数字置顶后，用户
            // 按方向键想自己选别的候选，高亮还会被粘回置顶词。
            // 前端把方向键转成 X11 keysym（Down=0xFF54/Up=0xFF52/...），
            // 不是 Win32 VK。
            // 1.0.0：绝不能认 VK 0x25/0x26/0x27/0x28/0x21/0x22 ——
            // 这些数值在 keysym 体系里是合法可打印字符 `% & ' ( ! "`：
            // `'`(0x27) 是第三候选选择键、`(`(0x28, Shift+9) 是成对符号，
            // 认成导航键会把它们吞掉（用户实测「按 ' 只移动光标、上不了第三候选」）。
            // 两个前端（Rust/C++ TSF）都经 vk_to_keycode 转成 keysym，只认 keysym 不会漏。
            let nav_key = matches!(
                ev.keycode,
                0xFF50 | 0xFF51 | 0xFF52 | 0xFF53 | 0xFF54 | 0xFF55 | 0xFF56 | 0xFF57
            );
            if composition_empty || nav_key {
                s.clear_sticky_highlight(id);
            }

            // 2026-12-06 修复：调序显示成功但上屏仍是原第一位。
            // 对齐 C++ `RimeWithWeasel.cpp`（约 875-960 行）：渲染层做过删/调序/
            // 虚拟候选（remap 非空）时，数字键选词与空格提交必须按「屏幕看到的
            // 那一条」翻译回 RIME 序号，否则提交的还是引擎原始高亮项。
            // 无覆盖时 remap 为空 → 完全跳过，普通输入零回归。
            let no_mod = ev.mask == 0 && (ev.mask & TSF_RELEASE_MASK) == 0;
            let has_remap = s.sessions.get(&id).map_or(false, |x| !x.remap.is_empty());
            // fix58（语句提示）：上屏后（composition_empty=true）候选区只剩 AI/联想行，
            // 数字键也要能像输入中一样选它上屏 —— 走 select_candidate 的虚拟候选
            // （remap=-1 + virtual_texts=token → forced_commit）。只在「有 AI 行」时
            // 放行，普通非组合按键（直接打字母）不受影响。
            let has_ai_row = s.sessions.get(&id).map_or(false, |x| !x.remap.is_empty())
                && s.context_with_overrides(id)
                    .comments
                    .iter()
                    .any(|c| c == ai_complete::AI_COMMENT || c == ai_complete::LOCAL_COMMENT);
            if no_mod && composition_empty && has_ai_row {
                if let Some(d) = candidate_display_slot(ev.keycode) {
                    // fix60：**不要**在这里用消耗性的 s.ai.take 做「预检」——
                    // take 会把 latest 置 None，数字键按下瞬间结果已被吃掉，
                    // 预检必然返回 None，导致「只能看不能上屏」（用户 2026-12-26 实测）。
                    // 直接 select_candidate：命中虚拟候选（remap=-1 + virtual_texts=token）
                    // 后由 respond_now 的 forced_commit 统一按 is_ai_token 转文本上屏。
                    if s.select_candidate(id, d) {
                        // fix63：选中 AI 行上屏 = 本轮联想结束，清稳定器让下一轮重新起算。
                        s.reset_ai_stability(id);
                        return (1, respond_now(&mut s, id, None));
                    }
                }
            }
            if no_mod && !composition_empty && has_remap {
                // 2026-12-09 修复：方向键也必须按「屏幕看到的顺序」移动。
                // faib 这类裸码 Reorder 只在服务端 apply_overrides 里换序，
                // 引擎内部仍按原始 rime_index 走；旧逻辑只翻译数字/空格，
                // 于是 Down/Up 按原始序列跳，高亮小狗会跳过屏幕上的第 3 项。
                // 这里用会话里保存的 display_highlight 算目标显示下标，
                // 再交给 highlight_candidate() 经 remap 翻回引擎序号。
                // Left/Right 与 Up/Down 同义：方案 key_binder 本来就把它们
                // 在 has_menu 时重定向到 Up/Down。
                // 只认 X11 keysym。VK 0x25/0x26/0x27/0x28 == 字符 `% & ' (`，
                // 前端发来的 `'`(0x27) 必须落到下面的数字键分支选第三候选，
                // `(`(0x28) 必须落到引擎做成对符号，绝不能在这里当方向键吞掉。
                let nav_delta = match ev.keycode {
                    0xFF51 | 0xFF52 => Some(-1isize), // Left / Up
                    0xFF53 | 0xFF54 => Some(1isize),  // Right / Down
                    _ => None,
                };
                if let Some(delta) = nav_delta {
                    let count = s.sessions.get(&id).map_or(0, |x| x.remap.len());
                    if count > 0 {
                        let target = (highlight as isize + delta)
                            .clamp(0, count as isize - 1)
                            .max(0) as usize;
                        let target_engine = s
                            .sessions
                            .get(&id)
                            .and_then(|x| x.remap.get(target).copied())
                            .unwrap_or(-1);
                        // 注意：rime_highlight_candidate() 无论是否真的移动都返回 1，
                        // 不能用返回值判断。只有目标引擎序号存在且不同于当前
                        // 引擎高亮时，才真的调用引擎；其余情况（虚拟候选、或加词
                        // 插首位后原生首位与高亮同为 0）只记显示层高亮。
                        if target_engine >= 0 && target_engine as usize != base_ctx.highlighted {
                            let _ = s.highlight_candidate(id, target);
                            if let Some(sess) = s.sessions.get_mut(&id) {
                                sess.nav_display_highlight = None;
                            }
                        } else if let Some(sess) = s.sessions.get_mut(&id) {
                            sess.nav_display_highlight = Some(target);
                        }
                    }
                    return (1, respond_now(&mut s, id, None));
                }
                // 数字键 1-9 / 0 / ; / ' / , → 屏幕序号（对齐 C++ display 口径）。
                let display = candidate_display_slot(ev.keycode);
                if let Some(d) = display {
                    if s.select_candidate(id, d) {
                        return (1, respond_now(&mut s, id, None));
                    }
                }
                // 空格/回车：先处理虚拟候选（新增词，rime_index=-1），再对齐引擎高亮。
                // C++ oracle RimeWithWeasel.cpp:907-925：新增词不在 RIME 里，
                // 空格必须直接 forced_commit 显示那条，否则提交同位置真实候选
                // （pusw 看到「实机」却上屏「裸机」、usqn 看到「新包」上屏「美术馆」）。
                // 这条必须在 align 之前：虚拟项 remap=-1 会被 align 跳过而静默落引擎。
                if ev.keycode == 32 || ev.keycode == 13 {
                    if let Some(text) = s.virtual_commit_for_space(id) {
                        s.clear_composition(id);
                        return (1, respond_now(&mut s, id, Some(text.as_str())));
                    }
                    if s.align_highlight_for_space(id, base_ctx.highlighted) {
                        return (1, respond_now(&mut s, id, None));
                    }
                }
            }

            // `~` 以形查音：编码由 Rime 组合，候选 0 条时虚拟索引补上；
            // 空格/回车必须直接上屏高亮虚拟项，不能交给 Rime（否则只出字母）。
            let mut virtual_forced: Option<String> = None;
            if !composition_empty && (ev.keycode == 32 || ev.keycode == 13) {
                let zhuyin_active = s
                    .sessions
                    .get(&id)
                    .map(|x| x.decide.zhuyin.active)
                    .unwrap_or(false);
                if zhuyin_active {
                    if let Some((texts, _)) = s.virtual_candidates(id, &base_ctx) {
                        virtual_forced = texts.get(highlight).cloned();
                        if virtual_forced.is_some() {
                            if let Some(sess) = s.sessions.get_mut(&id) {
                                sess.decide.zhuyin.active = false;
                            }
                            s.clear_composition(id);
                        }
                    }
                }
            }

            let zhuyin_was_active = s
                .sessions
                .get(&id)
                .map(|x| x.decide.zhuyin.active)
                .unwrap_or(false);

            let (handled, forced) = if let Some(text) = virtual_forced {
                (true, Some(text))
            } else {
                s.process_key(id, ev.keycode, ev.mask, composition_empty, highlight)
            };

            // 方案切换已在上面「进引擎之前」统一认领，这里不再重复触发。
            // C++ `~` 进入分支只 return TRUE，不 _Respond：管道只回 4 字节。
            let zhuyin_enter = handled
                && !zhuyin_was_active
                && (ev.keycode == 0x7E || ev.keycode == 0xC0);
            let body = if zhuyin_enter {
                String::new()
            } else {
                respond_now(&mut s, id, forced.as_deref())
            };
            // C++ m_handler->OnUpdateUI → tray_icon.RequestRefresh()。
            // 2026-12-06：Shift/Caps 切换中英文是在抬键时由 librime 的
            // ascii_composer 完成的，此时引擎常返回 handled=0 —— 只按 handled
            // 刷新会导致「按了 Shift 但托盘还是猫」。修饰键（无论 handled）
            // 一律触发刷新；refresh 内部按 glyph/tip 去重，无谓刷新不换图标。
            if handled || is_modifier_keycode(ev.keycode) {
                tray::request_refresh();
            }
            (if handled { 1 } else { 0 }, body)
        }
        ShutdownServer => {
            *shutdown = true;
            (0, String::new())
        }
        // C++ ServerImpl::On* 口径（逐条对齐实测 A/B）：
        // - CommitComposition/ClearComposition/SelectCandidate/FocusIn：只操作本地
        //   m_ui，不调 eat → 管道只回 4 字节 result=0，无 body。
        // - HighlightCandidate/ChangePage：调 _Respond(eat) 发 body，但 On* 硬编码 return 0。
        CommitComposition => {
            let s = state.lock().unwrap();
            s.commit_composition(msg.l_param);
            (0, String::new())
        }
        ClearComposition => {
            let s = state.lock().unwrap();
            s.clear_composition(msg.l_param);
            (0, String::new())
        }
        SelectCandidate => {
            let mut s = state.lock().unwrap();
            // 2026-12-13 修复：符号键/鼠标选词走本 IPC 分支（前端 UI callback →
            // SelectCandidateOnCurrentPage），而数字键走 ProcessKey 分支。
            // 旧实现只调 select_candidate 把虚拟 token 塞进 forced_commit 就返回
            // 空 body，从不调用 respond_now —— token 拦截/执行只在 respond_now
            // 里做，于是「qq 第 4 候选命令直通车，数字键能跑、符号键不能跑」。
            // 更要命的是残留的 forced_commit 会被下一次按键的 respond_now 取走，
            // 造成「qq 老是被无故打开」。所以进来先丢弃上一次残留。
            // 对齐 C++ RimeWithWeasel.cpp::SelectCandidateOnCurrentPage：
            // remap[index]<0 时 _CommitVirtualText + _Respond + _UpdateUI。
            s.clear_forced_commit(msg.l_param);
            let hit = s.select_candidate(msg.l_param, msg.w_param as usize);
            let token_now = s
                .peek_forced_commit(msg.l_param)
                .is_some_and(command_direct::is_token);
            if hit && token_now {
                // 这里必须消费：respond_now 取走本会话的 forced_commit 并拦截执行 token。
                let body = respond_now(&mut s, msg.l_param, None);
                (0, body)
            } else {
                // 原生候选：select_candidate 已让引擎提交；清掉可能残留的虚拟项。
                s.clear_forced_commit(msg.l_param);
                (0, String::new())
            }
        }
        HighlightCandidate => {
            let mut s = state.lock().unwrap();
            let _ = s.highlight_candidate(msg.l_param, msg.w_param as usize);
            let body = respond_now(&mut s, msg.l_param, None);
            (0, body)
        }
        ChangePage => {
            let mut s = state.lock().unwrap();
            let _ = s.change_page(msg.l_param, msg.w_param != 0);
            let body = respond_now(&mut s, msg.l_param, None);
            (0, body)
        }
        FocusIn => {
            (0, String::new())
        }
        FocusOut => {
            let mut s = state.lock().unwrap();
            s.cleanup_stale_sessions();
            (0, String::new())
        }
        AddWordCommit => {
            let s = state.lock().unwrap();
            let _ = s.add_word_commit(msg.l_param, msg.w_param as i32);
            (0, String::new())
        }
        MakeWubiCode => {
            let s = state.lock().unwrap();
            let _ = s.make_wubi_code(msg.l_param);
            (0, String::new())
        }
        SetPrivate => {
            let mut s = state.lock().unwrap();
            s.set_private_mode(msg.l_param, msg.w_param != 0);
            // fix59：进入隐私框立刻清掉 AI 候选/在途请求（原有逻辑只在 poll 时跳过，
            // 已显示的 AI 行残留在候选窗）。离开隐私框不主动恢复，等下次键入再触发。
            if msg.w_param != 0 {
                clear_ai_state(&mut s);
                s.reset_ai_stability(msg.l_param);
            }
            (0, String::new())
        }
        UpdateInputPos => {
            // 候选窗位置由前端自己维护，服务端只回应 0。
            (0, String::new())
        }
        TrayCommand => {
            // C++ ClientImpl::TrayCommand(menuId, sessionId) → ServerImpl::OnCommand。
            // wParam=菜单 ID，lParam=会话 ID；ENABLE/DISABLE_ASCII 要写回 Rime option。
            let quit = tray::menu_id_to_action(msg.w_param)
                .map(|a| {
                    #[cfg(windows)]
                    {
                        tray::execute_action(a, state, msg.l_param)
                    }
                    #[cfg(not(windows))]
                    {
                        let _ = (a, state, msg.l_param);
                        false
                    }
                })
                .unwrap_or(false);
            // 2026-12-07：Shift 切英（前端 set_ascii → 本命令）后必须立刻把新状态
            // 写进托盘缓存并标记活动会话，否则异步刷新读到的是旧 ascii_mode ——
            // 微信里后续按键会顺带刷新掩盖此问题，WorkBuddy 里 Shift 后不再按键
            // 就停在旧图标（猫不变英）。
            {
                let mut s = state.lock().unwrap();
                // fix59：切英文（托盘菜单 / Shift 切英 / CapsLock）→ 立刻清掉 AI 候选与在途请求，
                // 避免英文态候选窗还挂着「AI补全/联想」行。
                if msg.w_param == 40013 {
                    clear_ai_state(&mut s);
                    s.reset_ai_stability(msg.l_param);
                }
                s.mark_active_session(msg.l_param);
                s.remember_tray_snapshot();
            }
            if quit {
                global_shutdown.store(true, Ordering::SeqCst);
                *shutdown = true;
            }
            tray::request_refresh();
            (0, String::new())
        }
        StartMaintenance => {
            state.lock().unwrap().set_maintenance(true);
            tray::request_refresh();
            (0, String::new())
        }
        EndMaintenance => {
            state.lock().unwrap().set_maintenance(false);
            tray::request_refresh();
            (0, String::new())
        }
    }
}

/// 生成一条完整响应（等价于 C++ `_Respond(ipc_id, eat)`）。
/// 读引擎 commit/status/context，按行式协议拼 body。
fn respond_now(s: &mut ServerState, id: u32, forced: Option<&str>) -> String {
    // 多会话宿主（WorkBuddy/Electron）下，托盘要跟随正在打字的会话。
    s.mark_active_session(id);
    let mut forced_owned = forced.map(str::to_string);

    // 强制提交优先于引擎 commit。
    if forced_owned.is_none() {
        forced_owned = s.take_commit(id);
    }

    // 托盘刷新异步进行；先把这一帧状态写进缓存，避免 EndSession 后回落默认。
    s.remember_tray_snapshot();
    let status = s.status(id);
    let mut ctx_snap = s.context_with_overrides(id);
    // C++ 在 `\` / `~` 虚拟模式下即使 preedit 为空也报 composing=1，
    // 前端据此出 ctx 段并显示候选窗。
    let virtual_mode = s
        .sessions
        .get(&id)
        .map(|x| x.decide.num.active || x.decide.zhuyin.active)
        .unwrap_or(false);
    // fix59：英文态（或已超闲置窗口的纯上屏后提示）不显示 AI/联想行 —
    // respond_now 同样可能读到 append_ai_candidate 刚写入的 AI 候选（Shift 切英
    // 的响应就是走 respond_now 返回的），这里过滤掉，避免切英文后候选窗还留着 AI 行。
    let ai_blocked = ai_ascii_blocked(&status)
        || (ctx_snap.preedit.is_empty()
            && ai_idle_expired(s.last_key.elapsed().as_millis()));
    if ai_blocked {
        strip_ai_rows(&mut ctx_snap);
        // 显示层已剔除 AI 行：会话里的 remap/virtual_texts 也必须与显示对齐，
        // 否则数字键仍会按旧 remap 选到已被移除的 AI 槽。
        if let Some(sess) = s.sessions.get_mut(&id) {
            sess.remap = ctx_snap.remap.clone();
            sess.virtual_texts = ctx_snap.virtual_texts.clone();
            sess.display_highlight = ctx_snap.highlighted;
        }
    }
    let mut composing = status.0
        || !ctx_snap.preedit.is_empty()
        || !ctx_snap.candidates.is_empty()
        || virtual_mode;
    let mut st = (composing, status.1, status.2, status.3, status.4.as_str());
    let mut ctx = if composing || !ctx_snap.candidates.is_empty() {
        Some(&ctx_snap)
    } else {
        None
    };

    // fix46：forced_commit 按会话保存（取代 C++ 的全局 m_forced_commit），
    // 只取当前会话自己的那一项，取走一次；别的会话无法消费。
    let global_forced = s.take_forced_commit(id);
    let mut commit_value: Option<String> = forced_owned.clone().or(global_forced);

    // 命令直通车：虚拟候选上屏的是不可见 token。执行对应命令后绝不把 token
    // 当文本送给前端上屏（对齐 C++ `_CommitVirtualText` 的 ExecuteToken 拦截）。
    // 放在所有 forced_commit 来源之后，是唯一的提交拦截闸口。
    if let Some(text) = commit_value.clone() {
        if ai_complete::is_ai_token(&text) {
            // AI 补全行只允许数字键选中；这里把它换成真实文本上屏，不执行任何命令。
            commit_value = Some(ai_complete::text_from_token(&text).to_string());
            s.ai.clear();
            s.ai_signature = None;
            ctx_snap.preedit.clear();
            ctx_snap.candidates.clear();
            ctx_snap.comments.clear();
            ctx_snap.labels.clear();
            ctx_snap.remap.clear();
            ctx_snap.virtual_texts.clear();
            ctx = Some(&ctx_snap);
            composing = false;
            st.0 = false;
            if let Some(sess) = s.sessions.get_mut(&id) {
                sess.remap.clear();
                sess.virtual_texts.clear();
                sess.display_highlight = 0;
                sess.nav_display_highlight = None;
                sess.sticky_highlight = None;
            }
            s.reset_ai_stability(id);
        } else if command_direct::is_token(&text) {
            command_direct::execute_token(&text);
            commit_value = None;
            // 命令候选只是执行载体，不能继续留在候选窗里（否则像没上屏）。
            // 必须发一条**显式空 ctx**让前端关窗；只把 ctx 设为 None 时，
            // 前端收不到 ctx 动作，会继续显示上一帧的命令候选。
            ctx_snap.preedit.clear();
            ctx_snap.candidates.clear();
            ctx_snap.comments.clear();
            ctx_snap.labels.clear();
            ctx_snap.remap.clear();
            ctx_snap.virtual_texts.clear();
            ctx = Some(&ctx_snap);
            composing = false;
            st.0 = false;
            if let Some(sess) = s.sessions.get_mut(&id) {
                sess.remap.clear();
                sess.virtual_texts.clear();
                sess.display_highlight = 0;
                sess.nav_display_highlight = None;
                sess.sticky_highlight = None;
            }
        }
    }

    // 2026-12-21：把真正上屏的文本并入 AI 续写前文。命令直通车 token 已在上面
    // 置 None（不上屏），所以这里拿到的都是真实可见文本；AI 候选上屏解析后的
    // 文本同样记入，下一轮即可接着用户刚选的内容续写。句末标点会开启新一轮。
    if let Some(text) = commit_value.as_deref() {
        let prev_top1 = s.last_top1.get(&id).cloned().unwrap_or_default();
        let prev_ai = s.last_ai_texts.get(&id).cloned().unwrap_or_default();
        s.record_ai_history(id, text);
        // fix75：上屏的正是刚展示的首选候选时，把与它连续的补全行结转为
        // 「上屏后语句提示」，不让补全因签名变化而闪没；句末标点不开新一轮。
        if !prev_top1.is_empty()
            && text == prev_top1
            && !prev_ai.is_empty()
            && !ai_complete::is_sentence_end(text)
        {
            let new_hist = s.ai_history_of(id);
            let carried = ai_complete::carry_over_texts(&prev_ai, &new_hist);
            if !carried.is_empty() {
                let sig = ai_complete::build_signature(&new_hist, "", &[]);
                s.ai.set_instant(id, sig.clone(), carried.clone());
                s.ai_carry_over.insert(id, (sig, carried));
            }
        } else {
            s.ai_carry_over.remove(&id);
        }
        s.last_top1.remove(&id);
        s.last_ai_texts.remove(&id);
        // fix74：真实上屏文本自动积累进陈桥式用户语句库（隐私会话不学习）。
        if !s.is_private(id) {
            s.sentences.ingest(text);
            s.sentences.save();
        }
        s.sentence_hint = None;
        s.sentence_prefix_len = 0;
    }

    let unsynced = s.sessions.get(&id).map(|x| x.style_unsynced).unwrap_or(false);
    if unsynced {
        if let Some(x) = s.sessions.get_mut(&id) {
            x.style_unsynced = false;
        }
    }

    let mut body =
        respond::build_response(commit_value.as_deref(), Some(st), ctx, None, true, unsynced);
    // fix31：切方案后要求 TSF 主动收掉宿主里的组合，丢弃嵌入编码。
    if s.drop_composition {
        s.drop_composition = false;
        append_drop_composition(&mut body);
    }
    drop(ctx_snap);
    body
}

fn append_drop_composition(body: &mut String) {
    if body.ends_with(".\n") {
        body.insert_str(body.len() - 2, "ctx.drop_composition=1\n");
    }
}

/// START_SESSION 的初始 body：带 status + config（让前端知道当前状态）。
fn make_status_body(s: &ServerState, id: u32) -> String {
    let status = s.status(id);
    let unsynced = s.sessions.get(&id).map(|x| x.style_unsynced).unwrap_or(false);
    if unsynced {
        if let Some(x) = s.sessions.get(&id) {
            let _ = x; // 只读借用；实际清标记在首次 ProcessKey 完成
        }
    }
    respond::build_response(
        None,
        Some((status.0, status.1, status.2, status.3, status.4.as_str())),
        None::<&ContextSnapshot>,
        None,
        true,
        unsynced,
    )
}

#[cfg(test)]
mod tests {
    /// fix63：稳定器纯函数 —— 未过最短稳定期 + 会变掉已显示的行 → 暂缓；
    /// 同一批只增（1→2 条）在 CAP 到点后放行；过了稳定期可换批。
    #[test]
    fn fix63_ai_display_stabilizer() {
        use crate::ai_complete::{ai_display_allowed, AI_STABLE_CAP_MS, AI_STABLE_MIN_MS};
        let a = vec!["天气真不错".to_string()];
        let ab = vec!["天气真不错".to_string(), "有什么安排".to_string()];
        let b = vec!["完全不同的候选".to_string()];
        // 刚定稿（0ms）：换批被拒；同批只增但未到 CAP 也被拒。
        assert!(!ai_display_allowed(&a, &b, 0, 0), "0ms 换批应暂缓");
        assert!(!ai_display_allowed(&a, &ab, 0, 0), "0ms 只增未到 CAP 应暂缓");
        // 过了最短稳定期（>=MIN）：换批放行。
        assert!(ai_display_allowed(&a, &b, AI_STABLE_MIN_MS, 0));
        // 同批只增：到 CAP 放行。
        assert!(ai_display_allowed(&a, &ab, 0, AI_STABLE_CAP_MS));
        // 相同文本永远放行。
        assert!(ai_display_allowed(&a, &a, 0, 0));
        // 空旧集（首次显示）放行。
        let empty: Vec<String> = Vec::new();
        assert!(ai_display_allowed(&empty, &a, 0, 0));

        // fix82（用户：「ai 候选变化太快，还没选中就变化走了」）：
        // 用户刚按过键（在交互窗口 AI_USER_HOLD_MS 内）→ 不许换批，哪怕已过旧稳定期。
        use crate::ai_complete::{ai_display_allowed_with_user, AI_USER_HOLD_MS};
        assert!(
            !ai_display_allowed_with_user(&a, &b, 5000, 0, 500),
            "用户 500ms 前刚按键：换批必须暂缓"
        );
        assert!(
            !ai_display_allowed_with_user(&a, &b, 5000, 0, AI_USER_HOLD_MS - 1),
            "仍在交互窗口内：换批必须暂缓"
        );
        assert!(
            ai_display_allowed_with_user(&a, &b, 5000, 0, AI_USER_HOLD_MS + 1),
            "过了交互窗口、且过了稳定期：放行"
        );
        assert!(
            !ai_display_allowed_with_user(&a, &b, 0, 0, AI_USER_HOLD_MS + 1),
            "过了交互窗口但未过最短稳定期：仍暂缓"
        );
        // 同批只增在 CAP 到点后、交互窗口内也放行（不阻挡「1→2→3 条」的正常增长）。
        assert!(ai_display_allowed_with_user(&a, &ab, 0, AI_STABLE_CAP_MS, 100));
    }

    /// fix61：符号键判据（标点/空格算，字母数字退格不算）。
    #[test]
    fn fix61_symbol_key_predicate() {
        for k in [0x20u16, 0x2C, 0x2E, 0x3B, 0x21, 0x3F, 0x3002, 0xFF0C] {
            assert!(is_symbol_key(k), "0x{k:02x} 应算符号键");
        }
        for k in [b'a' as u16, b'D' as u16, b'1' as u16, 0x08, 0x0D, 0x1B, 0x10] {
            assert!(!is_symbol_key(k), "0x{k:02x} 不应算符号键");
        }
    }

    use super::*;

    #[test]
    fn cmd_values_are_stable() {
        assert_eq!(Cmd::Echo as u32, WM_APP + 1);
        assert_eq!(Cmd::MakeWubiCode as u32, WM_APP + 18);
    }

    /// 回归：符号键/鼠标选词走 SelectCandidate IPC，必须把虚拟命令 token
    /// 当作 forced_commit 消费掉（respond_now 里拦截执行），否则会出现
    /// 「数字键能跑、符号键不跑」+「qq 下次按键被无故打开」两个现象。
    #[test]
    fn select_candidate_ipc_must_drain_command_token() {
        // token 形如 "\x01CMD|<index>"，由服务端内部命令表索引，符号键与数字键共用。
        let token = "\x01CMD|7".to_string();
        assert!(command_direct::is_token(&token));

        let mut st = ServerState::new().expect("engine init");
        let id = st.add_session(&[]);
        {
            let sess = st.sessions.get_mut(&id).expect("session exists");
            sess.remap = vec![0, 1, 2, -1];
            sess.virtual_texts = vec![
                String::new(),
                String::new(),
                String::new(),
                token.clone(),
            ];
            sess.display_highlight = 3;
        }
        // 上一次残留必须先清掉，防止「无故打开」。
        st.set_forced_commit(id, "STALE".into());
        st.clear_forced_commit(id);
        let hit = st.select_candidate(id, 3);
        assert!(hit, "虚拟候选必须命中");
        assert_eq!(st.peek_forced_commit(id), Some(token.as_str()));
        assert!(
            st.peek_forced_commit(id).is_some_and(command_direct::is_token),
            "命中后 forced_commit 必须是可执行 token，交给 respond_now 消费"
        );
        // respond_now 取走一次；下一次按键不能再取到同一个 token。
        let drained = st.take_forced_commit(id);
        assert_eq!(drained.as_deref(), Some(token.as_str()));
        assert_eq!(st.take_forced_commit(id), None, "token 只能消费一次");
    }

    /// fix46：forced_commit 必须按会话隔离——多窗口宿主里 A 窗口选中虚拟候选项，
    /// 不能被 B 窗口的下一次按键 respond_now 取走（那会把 A 的文本提交进 B）。
    #[test]
    fn forced_commit_is_isolated_per_session() {
        let mut st = ServerState::new().expect("engine init");
        let a = st.add_session(&[]);
        let b = st.add_session(&[]);
        assert_ne!(a, b);
        st.set_forced_commit(a, "甲的文本".into());
        assert_eq!(st.take_forced_commit(b), None, "别的会话不得取走");
        assert_eq!(st.peek_forced_commit(a), Some("甲的文本"), "未被消费前仍在");
        assert_eq!(st.take_forced_commit(a), Some("甲的文本".into()));
        assert_eq!(st.peek_forced_commit(a), None, "取走后不再存在");
        // 会话销毁时残留也要清掉，避免 id 复用串到新会话。
        st.set_forced_commit(a, "残留".into());
        st.remove_session(a);
        assert_eq!(st.peek_forced_commit(a), None);
    }

    #[test]
    fn release_guard_only_exempts_modifiers() {
        assert_eq!(TSF_RELEASE_MASK, 1 << 14);
        assert!(is_modifier_keycode(0xffe1)); // Shift_L
        assert!(is_modifier_keycode(0xffe3)); // Control_L
        assert!(!is_modifier_keycode(0x0064)); // d
        assert!(!is_modifier_keycode(0x0020)); // space
    }

    #[test]
    fn quit_args_are_control_verbs_not_start_modes() {
        assert!(is_quit_arg("/quit"));
        assert!(is_quit_arg("/q"));
        assert!(is_quit_arg("/QUIT"));
        assert!(!is_quit_arg("/live"));
        assert!(!is_quit_arg("/shadow"));
        assert!(!is_quit_arg("/tray"));
        // 关闭命令必须与 C++ Client::ShutdownServer 的Wire号一致。
        assert_eq!(Cmd::ShutdownServer as u32, WM_APP + 5);
    }

    #[test]
    fn ctrl_digit_hotkey_slots_match_cpp() {
        assert_eq!(digit_slot(b'0' as u16), Some(0)); // C++ 把 0 当第 10 个
        assert_eq!(digit_slot(b'9' as u16), Some(9));
        assert_eq!(digit_slot(b'a' as u16), None);
        assert_eq!(TSF_CONTROL_MASK, 1 << 2);
        assert_eq!(TSF_SHIFT_MASK, 1 << 0);
        assert_eq!(TSF_ALT_MASK, 1 << 3);
    }

    /// 2026-12-07 删词失效回归：按住 Shift 时 ToUnicodeEx 把数字键转成符号，
    /// `Ctrl+Shift+4` 实际收到 `$`(0x24)。旧版 digit_slot 不认 → 删词整体失效。
    #[test]
    fn shifted_digit_slots_match_cpp() {
        let shifted = [b')', b'!', b'@', b'#', b'$', b'%', b'^', b'&', b'*', b'('];
        for (i, kc) in shifted.iter().enumerate() {
            assert_eq!(digit_slot(*kc as u16), Some(i), "Shift+{i} -> {kc}");
            assert!(is_shifted_digit(*kc as u16), "{kc} 必须判为带 Shift");
        }
        // 数字形态不能靠符号判据误判成删词；调序仍走 mask。
        for kc in b'0'..=b'9' {
            assert!(!is_shifted_digit(kc as u16), "裸数字 {kc} 不应判为 Shift");
        }
        assert_eq!(digit_slot(b'$' as u16), Some(4)); // Ctrl+Shift+4 删第 4 个
        assert_eq!(digit_slot(b')' as u16), Some(0)); // Shift+0 → pos 10（第 10 个）
        assert_eq!(digit_slot(b'(' as u16), Some(9)); // Shift+9 → pos 9
    }

    /// Ctrl+Shift+R 恢复压制热键边界：只认 R，且必须有 Ctrl+Shift、不能带 Alt。
    #[test]
    fn restore_suppressed_hotkey_matches_ctrl_shift_r_only() {
        let ctrl_shift = TSF_CONTROL_MASK | TSF_SHIFT_MASK;
        assert!(is_restore_suppressed_key(b'R' as u16, ctrl_shift));
        assert!(is_restore_suppressed_key(b'r' as u16, ctrl_shift));
        // 宿主漏传 shift mask 时，大写 R 自身仍能证明按过 Shift。
        assert!(is_restore_suppressed_key(b'R' as u16, TSF_CONTROL_MASK));
        assert!(!is_restore_suppressed_key(b'r' as u16, TSF_CONTROL_MASK));
        assert!(!is_restore_suppressed_key(b'R' as u16, ctrl_shift | TSF_ALT_MASK));
        assert!(!is_restore_suppressed_key(b'P' as u16, ctrl_shift));
        assert!(!is_restore_suppressed_key(b'R' as u16, TSF_SHIFT_MASK));
    }

    /// Alt+Shift+数字恢复压制：只认数字形态，带 Ctrl 的四键别名走另一分支。
    #[test]
    fn alt_shift_digit_slot_matches_restore_only() {
        let alt_shift = TSF_ALT_MASK | TSF_SHIFT_MASK;
        assert_eq!(alt_shift_digit_slot(b'0' as u16, alt_shift), Some(0));
        assert_eq!(alt_shift_digit_slot(b'9' as u16, alt_shift), Some(9));
        assert_eq!(alt_shift_digit_slot(b'$' as u16, alt_shift), Some(4));
        assert_eq!(alt_shift_digit_slot(b'7' as u16, TSF_ALT_MASK), None);
        assert_eq!(alt_shift_digit_slot(b'7' as u16, TSF_SHIFT_MASK), None);
        assert_eq!(alt_shift_digit_slot(b'7' as u16, alt_shift | TSF_CONTROL_MASK), None);
        assert_eq!(alt_shift_digit_slot(b'A' as u16, alt_shift), None);
    }

    /// fix31：切方案的收组合标记必须插在终止行 `.` 之前。
    #[test]
    fn append_drop_composition_before_terminator() {
        let mut body = String::from("action=status,config\nstatus.composing=0\n.\n");
        append_drop_composition(&mut body);
        assert!(body.contains("ctx.drop_composition=1\n"));
        assert!(body.ends_with(".\n"));
        let pos = body.find("ctx.drop_composition=1\n").unwrap();
        assert!(pos < body.len() - 2, "必须插在终止行之前");
    }

    /// 2026-12-13 回归：组合中标点选候选必须与 C++ display 口径一致，
    /// 尤其 `,`→3（第 4 候选）——命令直通车常追加在此位，漏了就永远不执行。
    #[test]
    fn candidate_display_slots_match_cpp_including_comma() {
        assert_eq!(candidate_display_slot(b'1' as u16), Some(0));
        assert_eq!(candidate_display_slot(b'9' as u16), Some(8));
        assert_eq!(candidate_display_slot(b'0' as u16), Some(9));
        assert_eq!(candidate_display_slot(b';' as u16), Some(1));
        assert_eq!(candidate_display_slot(b'\'' as u16), Some(2));
        assert_eq!(candidate_display_slot(b',' as u16), Some(3)); // 第 4 候选
        assert_eq!(candidate_display_slot(b'.' as u16), None);    // C++ 未映射
        assert_eq!(candidate_display_slot(b'/' as u16), None);
    }

    /// 实机配置诊断：把真实 k → ShiftDown → ShiftUp 走完整 ServerState，
    /// 区分「引擎处理器链没装 ascii_composer」与「IPC mask 传递错」。
    #[test]
    #[ignore = "diagnostic: requires installed Rime user config"]
    fn diag_shift_toggles_ascii_through_server_state() {
        let mut s = ServerState::new().expect("ServerState::new");
        let id = s.add_session(&[]);
        let r_k = s.process_key(id, b'k' as u16, 0, true, 0);
        eprintln!("[DIAG] k handled={r_k:?} status={:?}", s.status(id));
        let r_down = s.process_key(id, 0xffe1, TSF_SHIFT_MASK, false, 0);
        eprintln!("[DIAG] ShiftDown handled={r_down:?} status={:?}", s.status(id));
        let up_mask = TSF_SHIFT_MASK | TSF_RELEASE_MASK;
        let r_up = s.process_key(id, 0xffe1, up_mask, false, 0);
        let st = s.status(id);
        eprintln!("[DIAG] ShiftUp handled={r_up:?} status={st:?}");
        eprintln!("[DIAG] tray_snapshot={:?}", s.tray_snapshot());
        assert!(st.1, "Shift 单击后 ascii_mode 必须为 1");
        // EndSession 后托盘异步刷新仍须保留最后一次状态。
        s.remember_tray_snapshot();
        s.remove_session(id);
        let after = s.tray_snapshot();
        eprintln!("[DIAG] tray_snapshot_after_end={after:?}");
        assert!(after.0, "会话结束后托盘仍应显示英文态");
        assert_eq!(after.2, "貓", "会话结束后托盘仍应显示当前方案");
    }

    /// fix59：英文态判据（Rime ascii_mode 或英文方案）不得出 AI 候选。
    #[test]
    fn fix59_ascii_blocks_ai() {
        assert!(ai_ascii_blocked(&(false, true, false, false, "wubi98".into())));
        assert!(ai_ascii_blocked(&(false, false, false, false, "easy_en".into())));
        assert!(ai_ascii_blocked(&(false, false, false, false, "pinyin_en".into())));
        assert!(!ai_ascii_blocked(&(true, false, false, false, "luna_pinyin_simp".into())));
        assert!(!ai_ascii_blocked(&(false, false, false, false, "wubi98_ci".into())));
    }

    /// fix59：上屏后（preedit 空）AI 提示只在闲置窗口内；15 秒后应停联。
    #[test]
    fn fix59_idle_timeout_stops_suggest() {
        // fix61：窗口由 15s 收紧到 3s（用户：输入停止 3 秒以上没有反应时停止联想）。
        assert!(!ai_idle_expired(0));
        assert!(!ai_idle_expired(2_999));
        assert!(ai_idle_expired(3_000));
        assert!(ai_idle_expired(60_000));
    }

    /// fix59：strip_ai_rows 应剔除 AI/联想行、保留原生候选，高亮夹回合法位置。
    #[test]
    fn fix59_strip_ai_rows_removes_ai_and_fixes_highlight() {
        let mut ctx = ContextSnapshot {
            preedit: "wygd".into(),
            candidates: vec!["今天".into(), "天气".into(), "天天".into()],
            comments: vec!["".into(), ai_complete::AI_COMMENT.into(), ai_complete::LOCAL_COMMENT.into()],
            labels: vec!["1".into(), "2".into(), "3".into()],
            virtual_texts: vec!["".into(), "tok1".into(), "tok2".into()],
            remap: vec![0, -1, -1],
            highlighted: 0,
            ..Default::default()
        };
        strip_ai_rows(&mut ctx);
        assert_eq!(ctx.candidates, vec!["今天".to_string()]);
        assert_eq!(ctx.comments, vec!["".to_string()]);
        assert_eq!(ctx.remap, vec![0]);
        assert_eq!(ctx.highlighted, 0);
    }

    /// fix59：AI 行在首位时，高亮落在第一条原生候选（显示下标 n_ai）——
    /// 剔除后高亮应回到 0（原来 1 越界）。
    #[test]
    fn fix59_strip_ai_rows_clamps_highlight_when_ai_first() {
        let mut ctx = ContextSnapshot {
            preedit: "wygd".into(),
            candidates: vec![
                "天气真不错".into(),
                "今天".into(),
                "天气".into(),
            ],
            comments: vec![ai_complete::LOCAL_COMMENT.into(), "".into(), "".into()],
            labels: vec!["1".into(), "2".into(), "3".into()],
            virtual_texts: vec!["tok".into(), "".into(), "".into()],
            remap: vec![-1, 0, 1],
            highlighted: 1,
            ..Default::default()
        };
        strip_ai_rows(&mut ctx);
        assert_eq!(ctx.candidates, vec!["今天".to_string(), "天气".to_string()]);
        assert_eq!(ctx.highlighted, 0, "AI 在首位、原高亮=1（首原生）→ 剔除后回到 0");
    }
}
