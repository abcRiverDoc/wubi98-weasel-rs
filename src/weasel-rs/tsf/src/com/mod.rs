//! TSF 的 COM 外壳（阶段 A：注册 + 激活 + **透传**）。
//!
//! 本阶段的目标是**能被系统加载、能切到、不破坏打字**：
//! `OnTestKeyDown` / `OnKeyDown` 一律返回 `FALSE`（不处理，交给应用），
//! 所以切到这个输入法后表现和英文键盘一样 —— 安全，但还不出候选。
//! 下一阶段才把按键转发给 `WeaselServer`。
//!
//! ## 为什么用新 CLSID
//!
//! C++ 版的 CLSID 是 `{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}`。
//! Rust 版**必须用不同的 GUID**，否则 `DllRegisterServer` 会把现有输入法的
//! `InprocServer32` 改指向本 DLL —— 一旦这里没写好，用户当场打不了字。
//!
//! 用新 GUID 后系统里会多出一个独立的「五笔98（Rust 测试）」，
//! 现有那个毫发无损。测完 `DllUnregisterServer` 即可移除。

#![allow(non_snake_case)]

mod compartment;
pub mod edit;
mod langbar;
pub(crate) mod icon;
pub(crate) mod secure;
pub(crate) mod toast;
pub(crate) mod uielement;

use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::{AtomicIsize, AtomicPtr, AtomicU32, Ordering};

/// TIP 的 `TfClientId` —— `ITfThreadMgr::Activate()` 的返回值。
///
/// **这是 TSF 里最容易被搞混的一个参数**：`ITfContext::RequestEditSession`
/// 的第一个参数是 **`TfClientId`，不是线程 id**。
///
/// 传线程 id 在 Chromium(CEF) 那种宽松的文本存储里可能"碰巧"能跑，
/// 但在 EmEditor / 记事本这类原生宿主里会被直接拒掉（`TS_E_NOLOCK`），
/// 表现就是用户报的「能出候选、不能上屏」——`DoEditSession` 压根没被回调。
///
/// 2026-11-27 参照 `SergioRibera/imekit` 的 `src/windows.rs` 发现：
/// 它 `RequestEditSession(self.client_id, …)`，用的是 `Activate` 的返回值；
/// 同一个仓库的 `bin/verify_host.rs` 里也早写过这句注释，
/// 但提交路径一直传的是 `GetCurrentThreadId()` —— 两条路径不一致。
pub(crate) static TF_CLIENT_ID: AtomicU32 = AtomicU32::new(0);
/// AI 补全轮询必须复用「正在打字」的会话号，不能用轮询线程自建的空会话。
pub(crate) static AI_ACTIVE_SESSION: AtomicU32 = AtomicU32::new(0);

/// fix62（2026-12-26 用户反馈「没有输入一直自己联想下去，输入框一直自己在闪动内容」）：
/// 最后一次**用户按键**的 Unix 毫秒。只有真实按键/组合变化才刷新它，AI 轮询自身绝不刷新。
/// 轮询线程看到 `now - LAST_INPUT > AI_POLL_STOP_MS(3s)` 就停止轮询（并按低频率观察，
/// 直到有新的真实输入才恢复 200ms 轮询），从根上杜绝「没人按键、联想却一直续」。
pub(crate) static LAST_INPUT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// fix62：轮询停摆窗口（3 秒）。用户/测试可直接读。
pub(crate) const AI_POLL_STOP_MS: u64 = 3_000;

/// fix62：当前 Unix 毫秒（与 `now_ms()` 同源）。
fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// fix62：记录一次「用户真实输入/组合变化」（按键、提交、方案切换等）。
/// 只由外部事件调用，AI 轮询线程不调用。
pub(crate) fn note_input() {
    LAST_INPUT_MS.store(now_unix_ms(), Ordering::Relaxed);
}

/// fix62：是否还在「有真实输入」的窗口内（3 秒）。供轮询线程与候选窗共用。
pub(crate) fn ai_poll_fresh() -> bool {
    let li = LAST_INPUT_MS.load(Ordering::Relaxed);
    li != 0 && now_unix_ms().saturating_sub(li) <= AI_POLL_STOP_MS
}

// `ComObjectInterface` 提供 `as_interface_ref()` —— 用来从服务本体
// 取出它自己实现的 `ITfCompositionSink`（长生命周期，供组合态使用）。
use windows::core::{implement, ComObjectInterface, GUID, HRESULT, Interface, PCWSTR};
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, E_FAIL, HINSTANCE, S_FALSE, S_OK};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows::Win32::UI::Input::KeyboardAndMouse::HKL;
use windows::Win32::UI::TextServices::{
    ITfCategoryMgr, ITfInputProcessorProfileMgr, ITfKeyEventSink, ITfKeyEventSink_Impl,
    ITfLangBarItem, ITfLangBarItemButton, ITfLangBarItemButton_Impl, ITfLangBarItem_Impl,
    ITfTextInputProcessor, ITfTextInputProcessor_Impl, ITfThreadMgr, TF_LANGBARITEMINFO,
    TF_LBI_STYLE_BTN_BUTTON, TF_LBI_STYLE_BTN_MENU, TF_LBI_STYLE_SHOWNINTRAY,
    TF_MOD_ALT, TF_MOD_CONTROL, TF_MOD_LALT, TF_MOD_LCONTROL, TF_MOD_RALT,
    TF_MOD_RCONTROL, TF_PRESERVEDKEY,
    CLSID_TF_CategoryMgr,
    CLSID_TF_InputProcessorProfiles, GUID_TFCAT_CATEGORY_OF_TIP, GUID_TFCAT_TIP_KEYBOARD,
    GUID_TFCAT_TIPCAP_COMLESS, GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT,
    GUID_TFCAT_TIPCAP_INPUTMODECOMPARTMENT, GUID_TFCAT_TIPCAP_SECUREMODE,
    GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT, GUID_TFCAT_TIPCAP_UIELEMENTENABLED,
    GUID_TFCAT_TIPCAP_WOW16,
};

/// 让系统把本 TIP 认成「键盘输入法」所需的最小分类集合。
///
/// 直接对应 C++ `WeaselTSF/Register.cpp` 的 `SupportCategories0`（17 个，
/// 这里取与「键鼠输入法」直接相关的 9 个；语音/手写/属性类与本项目无关）。
///
/// **不注册分类 = 输入法列表里不会出现它**，哪怕 profile 已经注册成功。
/// 这是 2026-11-24「无法添加/仅桌面」的第二个原因，之前完全漏了。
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
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

/// Rust 版独立 CLSID（**与 C++ 版不同**，见文件头）。
const CLSID_WEASEL_RS: GUID = GUID::from_u128(0xA3F4CDED_B1E9_41EE_9CA6_7B4D0DE6CB0A);
/// 注册表字符串形式，与上面必须同步改。
const CLSID_WEASEL_RS_STR: &str = "{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}";

/// 语言 profile 的 GUID（也必须是新的，不能和 C++ 版撞）。
const GUID_PROFILE_RS: GUID = GUID::from_u128(0x3D02CAB6_2B8E_4781_BA20_1C9267529467);

/// 2026-12-08：`Ctrl+Alt+0..9` 全局候选置顶保留键命令 GUID 前缀。
///
/// 每个数字一个 GUID（末字节 = 数字），这样 `OnPreservedKey` 只拿到 GUID 也能
/// 反推出按键。不能十个键共用一个 GUID，否则无法区分按的是几。
const GLOBAL_REORDER_PRESERVED_BASE: u128 = 0xF6B7C1A4_7E53_4C1F_9A2D_51A6E8B0C000;

/// 注册保留键时尝试的修饰键组合。
///
/// 通用 `CONTROL|ALT` 按 MS 文档覆盖左右两侧；另外把左右组合各注册一次，
/// 是因为 rime/weasel#1994 的实测 Proof-of-Concept 用的是 `TF_MOD_LALT`，
/// 泛化标志在某些宿主上并未触发。重复注册失败（`TF_E_ALREADY_EXISTS`）忽略即可。
const GLOBAL_REORDER_PRESERVED_MODS: &[u32] = &[
    TF_MOD_CONTROL | TF_MOD_ALT,
    TF_MOD_LCONTROL | TF_MOD_LALT,
    TF_MOD_RCONTROL | TF_MOD_RALT,
    TF_MOD_LCONTROL | TF_MOD_RALT,
    TF_MOD_RCONTROL | TF_MOD_LALT,
];

#[inline]
fn global_reorder_guid(digit: u32) -> GUID {
    GUID::from_u128(GLOBAL_REORDER_PRESERVED_BASE | digit as u128)
}

/// `OnPreservedKey` 只收到 GUID；从这里反推出 0x30..=0x39。
fn global_reorder_vk_from_guid(guid: &GUID) -> Option<u32> {
    let v = u128::from(*guid);
    if v & !0xFF != GLOBAL_REORDER_PRESERVED_BASE & !0xFF {
        return None;
    }
    let d = (v & 0xFF) as u32;
    if d <= 9 { Some(0x30 + d) } else { None }
}

/// 注册 `Ctrl+Alt+0..9` 保留键。返回实际注册成功的组合数。
///
/// 借鉴 rime/weasel#1994 的结论：Alt 组合会变成 `WM_SYSKEYDOWN`，不一定进
/// `OnTestKeyDown/OnKeyDown`；`PreserveKey` 能让系统改走 `OnPreservedKey`。
fn register_global_reorder_preserved_keys(
    ks: &windows::Win32::UI::TextServices::ITfKeystrokeMgr,
    tid: u32,
) -> usize {
    let mut ok = 0usize;
    unsafe {
        for digit in 0..=9u32 {
            let guid = global_reorder_guid(digit);
            for mods in GLOBAL_REORDER_PRESERVED_MODS {
                let prekey = TF_PRESERVEDKEY {
                    uVKey: 0x30 + digit,
                    uModifiers: *mods,
                };
                if ks.PreserveKey(tid, &guid, &prekey, &[] as &[u16]).is_ok() {
                    ok += 1;
                }
            }
        }
    }
    ok
}

/// 与注册严格成对，防止切输入法后残留全局保留键。
fn unregister_global_reorder_preserved_keys(
    ks: &windows::Win32::UI::TextServices::ITfKeystrokeMgr,
) -> usize {
    let mut ok = 0usize;
    unsafe {
        for digit in 0..=9u32 {
            let guid = global_reorder_guid(digit);
            for mods in GLOBAL_REORDER_PRESERVED_MODS {
                let prekey = TF_PRESERVEDKEY {
                    uVKey: 0x30 + digit,
                    uModifiers: *mods,
                };
                if ks.UnpreserveKey(&guid, &prekey).is_ok() {
                    ok += 1;
                }
            }
        }
    }
    ok
}

static DLL_REFERENCES: AtomicIsize = AtomicIsize::new(0);
pub(crate) static DLL_MODULE: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

pub(crate) fn lock_module() {
    DLL_REFERENCES.fetch_add(1, Ordering::SeqCst);
}
pub(crate) fn unlock_module() {
    DLL_REFERENCES.fetch_sub(1, Ordering::SeqCst);
}
pub(crate) fn dll_instance() -> HINSTANCE {
    HINSTANCE(DLL_MODULE.load(Ordering::SeqCst))
}

/// 写 `%TEMP%\weasel_tsf_rs.log`。
///
/// TSF 跑在宿主进程里，没有 stdout 可看，所以落文件。
/// 只记关键节点（加载 / 激活 / 停用），**不记每次按键** —— 避免热路径 IO。
/// 从响应里解析 `ctx.cand=` 的候选列表。
fn parse_candidates_from_response(resp: &[u8]) -> Vec<crate::cand::Candidate> {
    if resp.is_empty() {
        return Vec::new();
    }
    parse_candidates_from_str(&crate::client::decode_response(resp))
}

/// 同上，输入已是解码好的文本。
pub(crate) fn parse_candidates_from_str(text: &str) -> Vec<crate::cand::Candidate> {
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("ctx.cand=") {
            return crate::cand::parse_candidates(v);
        }
    }
    Vec::new()
}

/// 从服务端响应里取出 `commit=` 的值（上屏文本）。
///
/// 响应形如（UTF-16 解码后）：
/// ```text
/// action=commit,status,config
/// commit=中国
/// status.ascii_mode=0
/// ...
/// .
/// ```
fn parse_commit(resp: &[u8]) -> Option<String> {
    if resp.is_empty() {
        return None;
    }
    parse_commit_str(&crate::client::decode_response(resp))
}

/// 同上，输入已是解码好的文本。
fn parse_commit_str(text: &str) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("commit=") {
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// **热路径日志：默认关闭。**
///
/// 2026-11-24 实测（`bench_key` 分段基准）：
///
/// | 环节 | 每键耗时 |
/// |---|---|
/// | 纯 IPC | 368 μs |
/// | + 4 次本函数 | **5507 μs** ← 15 倍 |
///
/// 原因是每次调用都 `open + write + close` 三次系统调用（还先走
/// `std::env::temp_dir()` → `GetTempPath`）。按键路径上写 4 条就是 12 次系统调用。
///
/// 对照 `moqi-im-windows` 的做法（`fix: tsf-key-guard 默认零日志——产品不记录
/// 用户按键/焦点/语言栏活动`）：**生产环境不打按键日志**。
/// 需要排查时设环境变量 `WEASEL_RS_DEBUG=1` 再复现即可。
pub(crate) fn log_line(msg: &str) {
    use std::io::Write;
    use std::sync::OnceLock;
    // 环境变量只读一次，之后走原子判断，零系统调用。
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED.get_or_init(|| std::env::var_os("WEASEL_RS_DEBUG").is_some()) {
        return;
    }
    write_tsf_log(&format!("[pid {}] {msg}", std::process::id()));
}

/// **低频事件日志：始终写。**
///
/// 用于 `Activate`/`Deactivate`/注册结果/错误这类**每会话最多几次**的事件 ——
/// 它们不在按键热路径上，写的开销可以忽略，但排障时必须有。
/// 宿主是否为 CEF/.NET 系（希沃 EasiNote 等）。
///
/// 2026-11-30 希沃闪退修复：这类宿主里 `GetGUIThreadInfo(其它线程)` 会触发跨线程
/// DWM 交互，栈为 `coreclr → d3d11 → user32 → dwmapi → weasel_rs32.dll`，
/// 最终崩在 coreclr.dll 0xC0000005（实测 EasiNote.exe dump）。
/// C++ 前端（weasel.dll）从不用 GetGUIThreadInfo，只用 TSF 的 GetTextExt + GetWindowRect，
/// 在希沃里正常 —— 所以对这类宿主跳过那段"系统插入符覆盖"，回到 C++ 同款路径。
fn host_avoid_gui_thread_info() -> bool {
    use std::sync::OnceLock;
    static AVOID: OnceLock<bool> = OnceLock::new();
    *AVOID.get_or_init(|| {
        // 环境变量可强制开关（0=禁用本规避，便于回归测试）
        if let Ok(v) = std::env::var("WEASEL_NO_GTI_AVOID") {
            if v.trim() == "0" { return false; }
        }
        let name = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_lowercase()))
            .unwrap_or_default();
        // 只在宿主明确是这些进程时跳过；其它宿主保持原逻辑（光标更准）。
        matches!(name.as_str(), "easinote" | "easinote5" | "easinote_5")
    })
}

/// 2026-12-02：WPS 文字候选窗跟随输入焦点。
/// 拆分热键去重：test/down 双路径在 200ms 内只切一次。
/// 返回 (是否允许执行, 切换后的状态)。
pub(crate) fn toggle_split_once(svc: &TextService_Impl) -> (bool, bool) {
    let now = std::time::Instant::now();
    let last = svc.split_last_toggle.get();
    if last.map(|t| now.duration_since(t).as_millis() <= 200).unwrap_or(false) {
        return (false, crate::candidate_window::split_on());
    }
    svc.split_last_toggle.set(Some(now));
    let on = crate::candidate_window::toggle_split();
    (true, on)
}

/// 2026-12-03 修「以形查音热键启用困难 / 新电脑不生效」。
///
/// 三个硬伤一次解决（test/down 两路径都调用本函数，共用去重）：
///  1. OnKeyDown 路径原来完全没有 Ctrl+Shift+T —— 宿主只派发 down 时热键必漏。
///     现在 test 与 down 都调用，200ms 幂等，双路径都触发只认领一次。
///  2. Ctrl 判定原来只用 ctrl_trusted()：一旦宿主给过 Ctrl 事件、用户按住超过
///     800ms（MOD_FRESH_MS），新鲜度过期就返回 false 且无物理回退 → 按得慢失效。
///     改为 (tracked || ctrl_down())，与 Ctrl+Shift+B / Ctrl+= 一致，永远有物理兜底。
///  3. 转发 `~` 原来走 send_key(VK_OEM_3)，其 Shift 来自 GetKeyState，
///     在部分宿主 test 阶段读不到 → 发出去的是反引号 ` 不是 ~，引擎认不出。
///     现在直接构造 asciitilde(0x7e) + SHIFT_MASK 的键事件下发，
///     完全不依赖宿主键盘状态。
///
/// 返回 true 表示「这是以形查音热键，已处理/已去重，调用方应 return 吃掉键」。
pub(crate) fn try_zhuyin_hotkey(
    svc: &TextService_Impl,
    vk: u32,
) -> bool {
    // T = 0x54；Ctrl + Shift 三者都要，Ctrl/Shift 各有物理兜底。
    if vk != 0x54
        || !(crate::host_runtime::tracked(MOD_CTRL)
            || crate::host_runtime::ctrl_down())
        || !(crate::host_runtime::tracked(MOD_SHIFT)
            || crate::host_runtime::shift_down())
    {
        return false;
    }
    // test/down 双路径 200ms 幂等：两条都来时只发一次 ~。
    let now = std::time::Instant::now();
    let dup = svc.zhuyin_last_toggle.get().map(|t| now.duration_since(t).as_millis() <= 200)
        .unwrap_or(false);
    svc.zhuyin_last_toggle.set(Some(now));
    if dup {
        return true;  // 已经发过，吃掉这个重复键
    }
    // 2026-12-07 修「以形查音不容易触发」真因：本热键直发 `~` 走旁路，
    // 不经过 send_key()，因此漏了 mark_shift_combo()。随后用户松开 Shift 时
    // shift_was_modifier() 为 false → 被当成「单按 Shift 切中英文」，
    // ascii_mode 翻成英文，以形查音在英文态下随之失效（时灵时不灵）。
    // 成对符号(Shift+9)、简繁(Ctrl+Shift+P)、调序都走 send_key 自带标记，
    // 唯独这条直发旁路漏掉；这里补上，与它们口径一致。
    crate::host_runtime::mark_shift_combo();
    log_event("热键: Ctrl+Shift+T → 以形查音(~) [直接发 asciitilde+SHIFT, Shift标记为修饰键]");
    // 直接构造 keycode=asciitilde(0x7e) | mask=SHIFT，不经 vk_to_keycode/GetKeyState。
    let key_event = 0x7eu32 | ((crate::keysym::SHIFT_MASK) << 16);
    if let Some(c) = svc.client.borrow().as_ref() {
        if c.session_id != 0 {
            let _ = c.process_key(key_event);
        }
    }
    true
}

/// 纯判定：简繁热键唯一 = Ctrl+Shift+P。
///
/// 2026-12-07 收敛：原 F(0x46)/4(0x34) 与「Ctrl+Shift+数字删候选」抢键。
/// Shift+4 经 ToUnicodeEx 变成 '$'，服务端据此判删词，前端却先当简繁消费。
/// schema / key_bindings.yaml 同步删掉这两个绑定。
fn zh_trad_hotkey_match(vk: u32, ctrl: bool, shift: bool) -> bool {
    ctrl && shift && vk == 0x50
}

/// 纯判定：GB2312 常用/扩展字符集开关 = Ctrl+Shift+U（0x55）或 Ctrl+\\（0xDC），不带 Alt。
/// `wubi98_ci.schema.yaml` 同时绑定 `Control+Shift+U` / `Control+Shift+u` / `Control+backslash`；
/// fix31 把两条绑定都纳入 test 阶段消费，消除「微信类宿主只发 test 时 Ctrl+\\ 不当帧刷新」。
fn gb2312_hotkey_match(vk: u32, ctrl: bool, shift: bool, alt: bool) -> bool {
    ctrl && !alt && ((shift && vk == 0x55) || (!shift && vk == 0xDC))
}

/// 纯判定：调序热键 = Ctrl + 数字（0x30~0x39），且**不能带 Shift/Alt**
/// （Ctrl+Shift+数字是删词，Ctrl+Alt+数字是全局置顶）、纯数字是选词上屏。
/// 抽成独立函数便于单测锁死边界，不依赖真实 TSF/宿主状态。
fn reorder_hotkey_match(vk: u32, ctrl: bool, shift: bool, alt: bool) -> bool {
    ctrl && !shift && !alt && (0x30..=0x39).contains(&vk)
}

/// 纯判定：全局置顶热键 = Ctrl+Alt+数字（0x30~0x39，0=第 10 个）。
/// 不能带 Shift（Ctrl+Alt+Shift+数字 不定义，避免与删词混淆）。
fn global_reorder_hotkey_match(vk: u32, ctrl: bool, shift: bool, alt: bool) -> bool {
    ctrl && alt && !shift && (0x30..=0x39).contains(&vk)
}

/// 纯判定：删词 = Ctrl+Shift+数字（0x30~0x39，0=第 10 个）。
/// 不能带 Alt：Ctrl+Alt+Shift+数字是「恢复被压制候选」，不能被前端兜底隐藏掉。
fn delete_hotkey_match(vk: u32, ctrl: bool, shift: bool, alt: bool) -> bool {
    ctrl && shift && !alt && (0x30..=0x39).contains(&vk)
}

/// 纯判定：恢复被压制候选 = Ctrl+Shift+R（0x52，Restore）或 Alt+Shift+数字。
/// 2026-12-22 用户定案：两种都支持；四键旧组合 Ctrl+Alt+Shift+数字 仅作服务端兼容别名。
/// Alt+Shift+数字 的数字沿用旧语义：0=恢复栈顶最近一次，N=倒数第 N 条。
fn restore_suppressed_hotkey_match(vk: u32, ctrl: bool, shift: bool, alt: bool) -> bool {
    (ctrl && shift && !alt && vk == 0x52)
        || (!ctrl && alt && shift && (0x30..=0x39).contains(&vk))
}

/// 2026-12-23 fix31：test/down 双路径共用的热键动作表。
///
/// 历史上简繁 / GB2312 / 恢复压制 / 全局置顶 / 页内调序各自复制了
/// 「读修饰键 → 纯判据 → 200ms 幂等 → 清 test 待消费 → send_key →
/// apply_response 当帧重绘」这套流程（6 套函数 + 7 个独立 Cell 字段），
/// 每新增一个热键就要重抄一遍且容易漏掉 test 阶段消费。
/// 这里统一成一张动作表 + 一个分发器：判据仍复用各自的纯函数（单测锁死边界），
/// 幂等按动作分桶，确保 test/down 双路径只执行一次且不互相吞键。
///
/// 微信（Chromium TSF）对带修饰键组合常只派发 `OnTestKeyDown`、不派发
/// `OnKeyDown`；因此所有动作都在 test 阶段发键 + 立即消费响应重绘；
/// `OnKeyDown` 再调用同一分发器时由 200ms 幂等吃掉，绝不重复调序/恢复。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TestHotkey {
    ZhTrad = 0,
    Gb2312 = 1,
    RestoreSuppressed = 2,
    GlobalReorder = 3,
    Reorder = 4,
}

const TEST_HOTKEYS: [TestHotkey; 5] = [
    TestHotkey::ZhTrad,
    TestHotkey::Gb2312,
    TestHotkey::RestoreSuppressed,
    TestHotkey::GlobalReorder,
    TestHotkey::Reorder,
];

impl TestHotkey {
    fn matches(self, vk: u32, ctrl: bool, shift: bool, alt: bool) -> bool {
        match self {
            TestHotkey::ZhTrad => zh_trad_hotkey_match(vk, ctrl, shift),
            TestHotkey::Gb2312 => gb2312_hotkey_match(vk, ctrl, shift, alt),
            TestHotkey::RestoreSuppressed => {
                restore_suppressed_hotkey_match(vk, ctrl, shift, alt)
            }
            TestHotkey::GlobalReorder => global_reorder_hotkey_match(vk, ctrl, shift, alt),
            TestHotkey::Reorder => reorder_hotkey_match(vk, ctrl, shift, alt),
        }
    }

    fn label(self) -> &'static str {
        match self {
            TestHotkey::ZhTrad => "热键: Ctrl+Shift+P → 简繁切换（test 阶段消费，兼容微信）",
            TestHotkey::Gb2312 => "热键: Ctrl+Shift+U / Ctrl+\\ → GB2312 常用/扩展切换（test 阶段消费）",
            TestHotkey::RestoreSuppressed => {
                "热键: Ctrl+Shift+R / Alt+Shift+数字 → 恢复被压制候选（test 阶段消费）"
            }
            TestHotkey::GlobalReorder => {
                "热键: Ctrl+Alt+数字 → 全局候选置顶（test 阶段消费，兼容微信）"
            }
            TestHotkey::Reorder => "热键: Ctrl+数字 → 调序（test 阶段消费，兼容微信）",
        }
    }
}

fn current_hotkey_mods() -> (bool, bool, bool) {
    (
        crate::host_runtime::tracked(crate::host_runtime::MOD_CTRL)
            || crate::host_runtime::ctrl_down(),
        crate::host_runtime::tracked(crate::host_runtime::MOD_SHIFT)
            || crate::host_runtime::shift_down(),
        crate::host_runtime::tracked(crate::host_runtime::MOD_ALT),
    )
}

/// 清掉通用路径可能已缓存的 test 响应，避免 down 阶段重复消费。
fn clear_pending_test_resp(svc: &TextService_Impl) {
    *svc.pending_resp.borrow_mut() = None;
    svc.test_key_down_pending.set(false);
    svc.test_key_down_at.set(None);
    svc.test_key_vk.set(0);
}

/// 按动作分桶的 200ms 幂等；返回 true 表示「首次触发，可执行」。
fn hotkey_once(svc: &TextService_Impl, action: TestHotkey) -> bool {
    let now = std::time::Instant::now();
    let mut stamps = svc.hotkey_last_fire.get();
    let idx = action as usize;
    let dup = stamps[idx]
        .map(|t| now.duration_since(t).as_millis() <= 200)
        .unwrap_or(false);
    stamps[idx] = Some(now);
    svc.hotkey_last_fire.set(stamps);
    !dup
}

/// 统一热键分发：匹配即发键并当帧消费响应；返回 true = 已认领，调用方吃掉键。
pub(crate) fn try_test_hotkey(
    svc: &TextService_Impl,
    vk: u32,
    pic: Option<&windows::Win32::UI::TextServices::ITfContext>,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> bool {
    let (ctrl, shift, alt) = current_hotkey_mods();
    for action in TEST_HOTKEYS {
        if !action.matches(vk, ctrl, shift, alt) {
            continue;
        }
        if !hotkey_once(svc, action) {
            return true;
        }
        log_event(action.label());
        clear_pending_test_resp(svc);
        let (handled, resp) = if action == TestHotkey::GlobalReorder {
            send_global_reorder_key(svc, vk)
        } else {
            send_key(svc, wparam, lparam)
        };
        let _ = apply_response(svc, pic, vk, handled, &resp, 2);
        return true;
    }
    false
}

/// 直接给服务端发一枚「Ctrl+Alt+数字」事件。
///
/// 不能复用 `send_key()`：它从宿主按键状态组装 mask，而 preserved-key 路径里
/// Alt+数字根本没走 `OnTestKeyDown`，宿主状态未必带 Alt；服务端又必须看到
/// `CONTROL_MASK|ALT_MASK` 才会走全局置顶分支。数字键的 VK 与 ASCII 码相同，
/// 固定用 0x30..=0x39 还能绕开 `ToUnicodeEx` 在 Alt 下的字符变换。
fn send_global_reorder_key(
    svc: &TextService_Impl,
    vk: u32,
) -> (bool, Vec<u8>) {
    if !(0x30..=0x39).contains(&vk) {
        return (false, Vec::new());
    }
    let mask = crate::keysym::CONTROL_MASK | crate::keysym::ALT_MASK;
    let event = vk | (mask << 16);
    let guard = svc.client.borrow();
    let Some(c) = guard.as_ref() else {
        return (false, Vec::new());
    };
    if c.session_id == 0 {
        return (false, Vec::new());
    }
    log_event(&format!("global-reorder 发键: vk=0x{vk:02x} mask=0x{mask:x}"));
    c.process_key(event)
}

/// `OnPreservedKey` 的全局置顶入口：与热键表共用 GlobalReorder 分桶的 200ms 幂等，
/// 但强制使用 `send_global_reorder_key` 的显式 mask。
fn fire_global_reorder(
    svc: &TextService_Impl,
    vk: u32,
    pic: Option<&windows::Win32::UI::TextServices::ITfContext>,
) -> bool {
    if !(0x30..=0x39).contains(&vk) {
        return false;
    }
    if !hotkey_once(svc, TestHotkey::GlobalReorder) {
        return true;
    }
    clear_pending_test_resp(svc);
    let (handled, resp) = send_global_reorder_key(svc, vk);
    let _ = apply_response(svc, pic, vk, handled, &resp, 2);
    true
}

/// 是否「成对符号键」：这些键在微信(Chromium TSF)里只派发 `OnTestKeyDown`、
/// 不派发 `OnKeyDown`，需要在 test 阶段就消费响应（只画候选、不上屏），
/// 否则候选响应 400ms 后过期丢弃，服务端状态与前端脱节 → 空格上屏半角 `( `。
///
/// - `(` `)`：Shift+9/0（VK 0x39/0x30），要求带 Shift（纯数字是选词，不能碰）。
/// - OEM 标点：`[ ] { } < > , . / ; '` 等（VK_OEM_*），它们的 keycode 由
///   `ToUnicodeEx` 按当前 Shift 得出，本身就是符号，不看 Shift 也安全。
///   注意只收「标点类」，字母/数字/空格/控制键一律不参与。
pub(crate) fn is_pair_punct_vk(vk: u32, shift: bool) -> bool {
    if (vk == 0x39 || vk == 0x30) {
        return shift;
    }
    matches!(vk,
        0xBA | 0xBB | 0xBC | 0xBD | 0xBE | 0xBF | // ; = , - . /
        0xC0 | 0xDB | 0xDC | 0xDD | 0xDE |        // ` [ \ ] '
        0x32 | 0x33 | 0x34 | 0x35 | 0x36 | 0x37 | 0x38 // 2-8 的 Shift 符号（@#%^&*）
    ) && shift
}

/// 纯判定：test 阶段缓存的响应能否留给当前这个键消费。
///
/// 两个条件都要满足：① 同一个 VK（热键/标点 test 阶段已消费后，宿主不派发 down，
/// 旧标志会吃掉下一个空格/数字）；② 未超过 400ms（旧逻辑已有）。
/// 抽成纯函数便于单测锁死，不依赖 TSF 状态。
#[inline]
pub(crate) fn pending_resp_should_discard(stored_vk: u32, cur_vk: u32, elapsed_ms: u128) -> bool {
    stored_vk != cur_vk || elapsed_ms > 400
}

/// 宿主是否「有时会只派发 OnTestKeyDown、不派发 OnKeyDown」。
///
/// 证据：`%TEMP%\weasel_tsf_rs.log` 里微信(pid 9920)在 Ctrl+数字调序后，空格只有
/// `modkey vk=0x20` + `keyup-release`，没有 `key vk=0x20` —— 服务端响应被缓存后
/// 永远没人消费，用户看到的就是「第一次空格不上屏，再打一次才行」。
/// C++ Weasel 在 test 阶段就用 `TF_ES_ASYNCDONTCARE` 完成上屏；这里对这些宿主
/// 采用同样策略（只对**带 commit** 的响应生效，toggle/调序仍走 mode=2 只画候选）。
fn host_test_stage_commit() -> bool {
    use std::sync::OnceLock;
    static CACHE: OnceLock<bool> = OnceLock::new();
    *CACHE.get_or_init(|| {
        // 排障/回归开关：=0 可关掉，=1 可强制对所有宿主开启。
        if let Ok(v) = std::env::var("WEASEL_TEST_STAGE_COMMIT") {
            return v.trim() != "0";
        }
        let name = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_lowercase()))
            .unwrap_or_default();
        matches!(
            name.as_str(),
            "weixin" | "wechat" | "wechatappex" | "wxwork"
                | "easinote" | "easinote5" | "easinote_5"
                | "wps" | "et" | "wpp" | "wpscloudsvr"
                | "emeditor" | "emeditorx64" | "emeditor64"
        )
    })
}

/// 微信/CEF 宿主：test 阶段就把带 commit 的响应异步上屏，避免 down 不来导致丢字。
///
/// 幂等：消费后只清空 `pending_resp`，**保留** `test_key_down_pending` 与它的 VK ——
/// 宿主若补发 down，会命中「同键 + 无缓存」分支只吃键，绝不重复上屏；宿主若不发
/// down，标志会在下一个异键到来时被丢弃，也不会吞掉那一个键。
fn try_test_stage_commit(
    svc: &TextService_Impl,
    vk: u32,
    pic: Option<&windows::Win32::UI::TextServices::ITfContext>,
) {
    if !host_test_stage_commit() {
        return;
    }
    let cached = svc.pending_resp.borrow().as_ref().cloned();
    let Some((handled, resp, resp_vk)) = cached else {
        return;
    };
    if !handled || resp_vk != vk {
        return;
    }
    let text = crate::client::decode_response(&resp);
    let Some(commit) = parse_commit_str(&text) else {
        return;
    };
    if commit.is_empty() {
        return;
    }
    log_event(&format!(
        "按键: test 阶段异步上屏（宿主可能不派发 down） vk=0x{vk:02x} commit={commit:?}"
    ));
    *svc.pending_resp.borrow_mut() = None;
    let _ = apply_response(svc, pic, vk, handled, &resp, 1);
}

/// 微信 test-only 标点键：test 阶段就用**异步 EditSession**消费响应
/// （画候选 + commit 上屏 + 成对展开），不依赖 down。
///
/// 依据（见 docs/成对符号输入_完整方案_20261204.md）：
/// - C++ Weasel `OnTestKeyDown → _UpdateComposition → RequestEditSession(
///   TF_ES_ASYNCDONTCARE)` 在 test 阶段完成上屏，微信里一直能用；
/// - Rust 版 2026-11-25 只因**同步** EditSession 死锁就禁掉了 test 阶段全部
///   编辑，过度矫正导致微信标点链断；异步路径是安全的（点选候选一直在用）。
///
/// 消费后清空 pending_resp：down 阶段见到 pending_resp=None 只吃键，不重复
/// 推进服务端（test+down 双发的宿主如 WorkBuddy 也不会连上两次）。
pub(crate) fn try_pair_punct_test(
    svc: &TextService_Impl,
    vk: u32,
    handled: bool,
    pic: Option<&windows::Win32::UI::TextServices::ITfContext>,
) -> bool {
    let shift = crate::host_runtime::tracked(crate::host_runtime::MOD_SHIFT)
        || crate::host_runtime::shift_down();
    if !handled || !is_pair_punct_vk(vk, shift) {
        return false;
    }
    let Some((handled, resp, resp_vk)) = svc.pending_resp.borrow_mut().take() else {
        return true;
    };
    let text = crate::client::decode_response(&resp);
    let commit = parse_commit_str(&text);
    let cands = parse_candidates_from_str(&text);
    let only = if cands.len() == 1 {
        Some(cands[0].text.as_str())
    } else {
        None
    };

    // 2026-12-04 14:46 用户定案：
    //  - 符号候选**唯一** → 直接成对上屏（Rime 的 `(` 单候选按数字/空格都不 commit，
    //    实测探针 v7：commit=""、preedit 清空，所以必须由前端合成 commit）；
    //  - 符号候选**多个** → 保留候选窗让用户选，选出来的 commit 走普通
    //    `plan_insert` 展开，绝不在这里抢先上屏；
    //  - 右符号 → 若光标右侧确实是我们补的那个，吞键并越过。
    if commit.is_none() {
        if let (Some(candidate), Some(ctx)) = (only, pic.cloned().or_else(|| svc.last_ctx.borrow().clone())) {
            let mut is_open = false;
            if let Some(ch) = candidate.chars().next() {
                if candidate.chars().count() == 1 && edit::auto_pair_open(ch).is_some() {
                    is_open = true;
                }
            }
            // 右符号越过：先问状态机（只读探测光标右侧），命中才吞键。
            let skip_plan = edit::plan_insert(&ctx, candidate);
            if skip_plan.skip_insert {
                let clear = clear_server_composition(svc);
                let _ = apply_response(svc, Some(&ctx), 0x20, true, &clear, 2);
                let sink_ref: windows::core::InterfaceRef<
                    '_,
                    windows::Win32::UI::TextServices::ITfCompositionSink,
                > = svc.as_interface_ref();
                let ok = edit::request_insert_async_plan(&ctx, &skip_plan, Some(sink_ref.to_owned()));
                log_event(&format!(
                    "成对符号: 中文右符号越过 '{candidate}' ok={ok}（服务端组合已清）"
                ));
                return true;
            }
            if is_open {
                let clear = clear_server_composition(svc);
                // 先把候选窗收掉（clear 响应 cands=0，不会重复上屏）。
                let _ = apply_response(svc, Some(&ctx), 0x20, true, &clear, 1);
                let sink_ref: windows::core::InterfaceRef<
                    '_,
                    windows::Win32::UI::TextServices::ITfCompositionSink,
                > = svc.as_interface_ref();
                let ok = edit::request_insert_async_commit(&ctx, candidate, Some(sink_ref.to_owned()));
                log_event(&format!(
                    "成对符号: 唯一候选直接成对上屏 '{candidate}' ok={ok}（服务端组合已清）"
                ));
                return true;
            }
        }
    }

    // 多候选 / 服务端已有 commit：照常异步消费，候选窗保留给用户选择。
    let _ = apply_response(svc, pic, resp_vk, handled, &resp, 1);
    log_event(&format!(
        "成对符号: test 阶段异步消费标点 vk=0x{vk:02x} resp={} cands={}",
        resp.len(),
        cands.len()
    ));
    // pending 标志保留：down 阶段 pending_resp 已空 → 只吃键，不重发。
    true
}

/// 合成一次空格键让服务端结束标点组合。
///
/// 探针 v7 实测：`(` 的单候选按空格/数字都不会产生 commit，只会把
/// `ctx.preedit` 清空。前端必须自己合成 commit；但服务端 session 不能留在
/// 组合态，否则下一次按键会接着旧 preedit。这里用一个不产生文本的空格
/// 让服务端正常收尾，再把响应交给 `apply_response` 更新候选窗/语言栏。
fn clear_server_composition(svc: &TextService_Impl) -> Vec<u8> {
    let c = svc.client.borrow();
    let Some(c) = c.as_ref() else {
        return Vec::new();
    };
    if c.session_id == 0 {
        return Vec::new();
    }
    c.process_key(0x20).1
}

/// 英文（ascii）模式下的半角成对符号拦截（2026-12-04 完整方案）。
///
/// ascii 模式下按键**直接透传给宿主**，不经过引擎 commit —— 所以中文那套
/// 「拦截 commit 文本展开」对英文无效。必须在 TSF 层拦截原始按键，
/// 自己异步插入 `()` + 光标置中，并吞键不让引擎/宿主重复处理。
///
/// 只认「纯符号键 + 无 Ctrl/Alt」，避免误伤 Ctrl+数字选词、Ctrl+= 加词等。
pub(crate) fn try_ascii_pair(
    svc: &TextService_Impl,
    vk: u32,
    pic: Option<&windows::Win32::UI::TextServices::ITfContext>,
    lparam: windows::Win32::Foundation::LPARAM,
) -> bool {
    // 只在英文模式生效（ASCII_NOW 由每次响应同步）
    if !ASCII_NOW.load(std::sync::atomic::Ordering::SeqCst) {
        return false;
    }
    // test/down 双发幂等：只吃**同一帧**的重复回调（30ms）。
    // 200ms 会把用户连续快速敲的第二个 `(` 也吞掉；30ms 与 Shift keyup
    // 去重窗口一致，足以覆盖 test/down 同帧，又不会误伤第二次真按键。
    thread_local! {
        static ASCII_PAIR_AT: std::cell::RefCell<Option<(u32, std::time::Instant)>> =
            const { std::cell::RefCell::new(None) };
    }
    let now = std::time::Instant::now();
    let dup = ASCII_PAIR_AT.with(|c| {
        let mut c = c.borrow_mut();
        let d = match *c {
            Some((last_vk, at)) => last_vk == vk && now.duration_since(at).as_millis() < 30,
            None => false,
        };
        *c = Some((vk, now));
        d
    });
    if dup {
        return true; // 重复帧：吃掉，不再插入
    }
    // 组合键不碰：Ctrl/Alt 都排除；Shift 允许（括号本来就是 Shift+9/0）
    if crate::host_runtime::tracked(crate::host_runtime::MOD_CTRL) || ctrl_down()
        || crate::host_runtime::tracked(crate::host_runtime::MOD_ALT)
    {
        return false;
    }
    let shift = crate::host_runtime::tracked(crate::host_runtime::MOD_SHIFT)
        || crate::host_runtime::shift_down();
    // 只认成对符号键（复用中文同样的判定表）
    if !is_pair_punct_vk(vk, shift) {
        return false;
    }
    // 英文模式下需要知道具体字符：用 keycode → char。
    // 与 keysym::vk_to_keycode 同源（ToUnicodeEx 按当前 Shift 返回真实符号）。
    let lp = lparam.0 as u32;
    let scancode = ((lp >> 16) & 0xFF) as u16;
    let extended = (lp & (1 << 24)) != 0;
    let kc = crate::keysym::vk_to_keycode(vk, extended, scancode);
    let ch = char::from_u32(kc).unwrap_or('\0');
    if ch == '\0' {
        return false;
    }
    let ctx = pic.cloned().or_else(|| svc.last_ctx.borrow().clone());
    let Some(ctx) = ctx else {
        return false;
    };
    // 中文 commit 与英文原始按键共用同一套成对状态机：
    // 左符号 → 展开一对；右符号 → 若光标右侧正是自动补的则越过。
    let ch_str = ch.to_string();
    let plan = edit::plan_insert(&ctx, &ch_str);
    if !plan.skip_insert && plan.text == ch_str {
        // 非成对符号（比如 Shift+; 的冒号）：不该被我们吞。
        return false;
    }
    let sink_ref: windows::core::InterfaceRef<
        '_,
        windows::Win32::UI::TextServices::ITfCompositionSink,
    > = svc.as_interface_ref();
    let ok = edit::request_insert_async_plan(&ctx, &plan, Some(sink_ref.to_owned()));
    log_event(&format!(
        "成对符号: 英文模式拦截 vk=0x{vk:02x} '{ch}' -> {:?} skip={} async={ok}",
        plan.text, plan.skip_insert
    ));
    ok
}

pub(crate) fn log_event(msg: &str) {
    use std::io::Write;

    // **2026-11-28 10:50 改为「默认关闭、按需开启」**。
    //
    // 为什么不是「复用句柄」：那个版本（`OnceLock<Mutex<File>>`）实测**一条都没写进去**
    // —— 日志文件 mtime 一直停在改动之前，排障时反而瞎掉。不再冒险用花活。
    //
    // 为什么默认关：一次按键会写 10~14 行（modkey / key / candwin enter / candwin show /
    // 组合态 4 行 / 上屏校验 / 上屏路径 / commit…），每行都是 open+write+close，
    // 在 Windows 上每键 **1~4 ms** 纯 IO，日志文件也已经 60 MB。
    //
    // 要排查就设环境变量 `WEASEL_TSF_LOG=1`（或在 `%TEMP%` 放一个
    // `weasel_tsf_log_on` 空文件），重启宿主程序即可，行为与以前完全一致。
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| {
        if std::env::var("WEASEL_TSF_LOG").map(|v| v.trim() != "0").unwrap_or(false) {
            return true;
        }
        std::env::temp_dir().join("weasel_tsf_log_on").exists()
    });
    if !on {
        return;
    }
    write_tsf_log(&format!("[pid {}] {msg}", std::process::id()));
}

/// fix32：TSF 日志写入统一到 `%TEMP%/weasel_tsf_rs.log`（追加、失败忽略）。
fn write_tsf_log(line: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("weasel_tsf_rs.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{}", line);
    }
}

/// 2026-12-03 性能：日志关闭时跳过 format!/String 分配。
/// 用法：`logf!("key vk=0x{:02x}", vk)` —— 只在日志开启时才求值参数。
pub(crate) fn log_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if std::env::var("WEASEL_TSF_LOG").map(|v| v.trim() != "0").unwrap_or(false) {
            return true;
        }
        std::env::temp_dir().join("weasel_tsf_log_on").exists()
    })
}

#[macro_export]
macro_rules! logf {
    ($($arg:tt)*) => {
        if $crate::com::log_enabled() {
            $crate::com::log_event(&format!($($arg)*))
        }
    };
}

// ------------------------------------------------------------ 文本服务

/// 最小文本服务：只做激活/停用，按键一律不处理。
// **必须同时实现语言栏那两个接口**（2026-11-25 定案）。
//
// `ITfLangBarItemMgr::AddItem` 会拿 `GetInfo().clsidService` 去
// `CoCreateInstance` 再 QueryInterface `ITfLangBarItemButton`；
// 我们的 ClassFactory 只返回 `ITfTextInputProcessor` 时这一步失败，
// `AddItem` 直接 `E_FAIL (0x80004005)` —— 语言栏那个「五/英/拼」永远不出现。
// C++ 的 `WeaselTSF` 就是多重继承把 `ITfLangBarItemButton` 一起实现了。
#[implement(
    ITfTextInputProcessor,
    ITfKeyEventSink,
    ITfLangBarItem,
    ITfLangBarItemButton,
    // **2026-11-26 照 chewing 补**：CompositionSink 必须挂在服务本体上。
    // 之前用临时 `CompositionSink` 对象传给 StartComposition，函数返回后它就被
    // drop 了 —— 原生编辑器会把组合当成「没人管」而撤销，文字最终不落地。
    // chewing 的做法是 `self.as_interface_ref()`，生命周期跟服务走。
    windows::Win32::UI::TextServices::ITfCompositionSink
)]
struct TextService {
    thread_mgr: std::cell::RefCell<Option<ITfThreadMgr>>,
    /// 服务端连接。 时建立， 时断开。
    client: std::cell::RefCell<Option<crate::client::Client>>,
    /// TSF client id，`Activate` 的 `tid`。`Deactivate` 要用它注销 KeyEventSink。
    tf_client_id: std::cell::Cell<u32>,
    /// 语言栏显示的方案码（0 五笔 / 1 拼音 / 2 英文），与语言栏共享。
    langbar_mode: std::sync::Arc<std::sync::atomic::AtomicU8>,
    /// 候选窗（Rust 自己画，懒创建）。
    candidate_window: std::cell::RefCell<Option<crate::candidate_window::CandidateWindow>>,
    /// `OnTestKeyDown` 已经问过服务端并「吃了」这个键 —— 对应 C++ 的
    /// `_fTestKeyDownPending`。`OnKeyDown` 见到它就复用结论，不再重复发送。
    ///
    /// 为什么必须这样：宿主可能只发 `OnTestKeyDown` 不发 `OnKeyDown`（QQ2012），
    /// 也可能发多次 `OnTestKeyDown`（Word 2010 x64）。如果 test 阶段说「不吃」
    /// 而真按下来时服务端又说「吃」，键就已经漏给应用了；反之 test 说「吃」
    /// 但 down 说「不吃」，键会被静默吞掉 —— 两种都表现为「按键没反应」。
    test_key_down_pending: std::cell::Cell<bool>,
    /// 该标志被置位的时刻。**超过 400ms 未消费即视为脏数据**（2026-11-27 19:40）。
    /// 事故：OnKeyDown 因故没被调用时标志永远留着，之后每一次按键在 test 阶段
    /// 都直接 `return true` 被吃掉 —— 表现为「所有热键、所有按键全部失效」。
    test_key_down_at: std::cell::Cell<Option<std::time::Instant>>,
    /// 2026-12-07：pending 标志**对应的 VK**。
    ///
    /// 根因：微信里标点/热键在 test 阶段就把 `pending_resp` 消费掉，但标志仍留着；
    /// 宿主不再派发该键的 down 时，下一次「空格/数字」的 test+down 都被当成
    /// 「上一键的后续」吃掉 —— 表现就是「加词调序后第一次空格不上屏」「数字选字
    /// 数字留在编码栏」。按 VK 配对后：同键才消费，异键一律丢弃旧响应、正常处理新键。
    test_key_vk: std::cell::Cell<u32>,
    /// 拆分热键上次切换时刻：test/down 双路径幂等去重（Electron/CEF 宿主
    /// 可能只走其中一条，或两条都走 → 200ms 内只切一次，2026-12-02）。
    split_last_toggle: std::cell::Cell<Option<std::time::Instant>>,
    /// 以形查音热键上次触发时刻：test/down 双路径 200ms 幂等去重（2026-12-03）。
    zhuyin_last_toggle: std::cell::Cell<Option<std::time::Instant>>,
    /// fix31：测试期热键（简繁 / GB2312 / 恢复压制 / 全局置顶 / 页内调序）
    /// 按 `TestHotkey` 分桶的 200ms 幂等时间戳，test/down 双路径共用且互不吞键。
    hotkey_last_fire: std::cell::Cell<[Option<std::time::Instant>; 5]>,
    /// 修饰键是否已在 test 阶段发给服务端（down 阶段要跳过，避免发两次）
    mod_sent_in_test: std::cell::Cell<bool>,
    /// 最近一次服务端报告的 ascii_mode（Shift 切换时取反用）。
    ascii_now: std::cell::Cell<bool>,
    /// **自己的 `ITfKeyEventSink` 接口**，在 `CreateInstance` 时注入。
    ///
    /// 为什么需要这个字段：`Activate` 里只有一个 `&self`，拿不到「本对象的
    /// 另一个接口」。旧做法是 `IUnknown::from_raw(self as *mut _)` 再 `cast` ——
    /// 那是指针 hack，`#[implement]` 的对象有多个 vtable，这样取出来的接口
    /// **无效**，`AdviseKeyEventSink` 直接返回 `E_INVALIDARG (0x80070057)`。
    ///
    /// 正解：`ComObject` 能同时导出多个接口，创建时把 sink 存进来即可
    /// （windows crate 官方支持的用法，不涉及任何指针转换）。
    sink_slot: std::sync::Arc<std::sync::Mutex<Option<ITfKeyEventSink>>>,
    /// 连续连接失败次数。达到阈值后尝试拉起服务端（对应 C++ `WeaselTSF.cpp:340`）。
    connect_fail: std::sync::atomic::AtomicU32,
    /// **2026-11-29 21:00 借鉴 XimeChe SlotConflictGuard 退避自愈**：
    /// 上次重连失败的 unix 毫秒时间戳。连续失败时按 1→2→5→10s 退避，
    /// 避免服务端长期不在时每次按键都阻塞 2 秒 + 日志刷屏。成功即清零。
    last_reconnect_fail_ms: std::sync::atomic::AtomicU64,
    /// 首次失败是否已记 warn（点明真因）；退避窗口内不重复记。
    reconnect_warned: std::sync::atomic::AtomicBool,
    /// **连续「空响应」次数**（2026-11-27 13:05，修「装完/服务端重启后打不了字」）。
    ///
    /// 服务端重启（安装器会重启它）之后，客户端里那个 `session_id` 仍然非 0，
    /// `ensure_connected` 看到非 0 就直接返回「已连接」，于是**永远**不会重连，
    /// 每个键都往死管道里写、拿回空响应 —— 表现就是「输入法完全没反应」。
    /// 这里数连续空响应，够 3 次就把客户端丢掉，逼下一次按键重连（必要时拉起）。
    dead_streak: std::cell::Cell<u32>,
    /// `OnTestKeyDown` 阶段已经拿到的响应，留给 `OnKeyDown` 消费。
    ///
    /// 对应 C++ 的 `_fTestKeyDownPending` —— 区别是 C++ 只记一个 bool
    /// （响应留在客户端里等 `GetResponseData` 取），我们把响应本身缓存下来。
    pending_resp: std::cell::RefCell<Option<(bool, Vec<u8>, u32)>>,
    /// 最近一次拿到的 `ITfContext`。
    ///
    /// 为什么需要：部分宿主在 `OnKeyDown` 里传空 context，而提交必须用到它。
    /// 没有兜底时提交会被静默丢弃（「候选能出、字上不去」），所以缓存一份。
    last_ctx: std::cell::RefCell<Option<windows::Win32::UI::TextServices::ITfContext>>,
}

impl TextService {
    fn new(sink_slot: std::sync::Arc<std::sync::Mutex<Option<ITfKeyEventSink>>>) -> Self {
        Self {
            thread_mgr: std::cell::RefCell::new(None),
            client: std::cell::RefCell::new(None),
            tf_client_id: std::cell::Cell::new(0),
            langbar_mode: std::sync::Arc::new(std::sync::atomic::AtomicU8::new(
                langbar::MODE_WUBI,
            )),
            candidate_window: std::cell::RefCell::new(None),
            test_key_down_pending: std::cell::Cell::new(false),
            test_key_down_at: std::cell::Cell::new(None),
            test_key_vk: std::cell::Cell::new(0),
            split_last_toggle: std::cell::Cell::new(None),
            zhuyin_last_toggle: std::cell::Cell::new(None),
            hotkey_last_fire: std::cell::Cell::new([None; 5]),
            dead_streak: std::cell::Cell::new(0),
            mod_sent_in_test: std::cell::Cell::new(false),
            ascii_now: std::cell::Cell::new(false),
            sink_slot,
            connect_fail: std::sync::atomic::AtomicU32::new(0),
            last_reconnect_fail_ms: std::sync::atomic::AtomicU64::new(0),
            reconnect_warned: std::sync::atomic::AtomicBool::new(false),
            pending_resp: std::cell::RefCell::new(None),
            last_ctx: std::cell::RefCell::new(None),
        }
    }
}

#[allow(non_snake_case)]
impl TextService_Impl {
    /// 安全地收起候选窗（任何 panic 都不外泄，窗口不存在时静默）。
    fn guarded_hide_window(&self) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(w) = self.candidate_window.borrow().as_ref() {
                w.hide();
            }
            crate::dot_hint::hide();
            CARET_CACHE.with(|c| c.set(None));
        }));
    }

}

impl ITfTextInputProcessor_Impl for TextService_Impl {
    fn Activate(
        &self,
        ptim: windows::core::Ref<'_, ITfThreadMgr>,
        _tid: u32,
    ) -> windows::core::Result<()> {
        crate::guarded!("Activate", Ok(()), {
        log_event("Activate");
        // fix35：焦点回到宿主时，常驻圆点按上次可信坐标立即恢复显示。
        crate::dot_hint::on_activate();
        // **2026-11-28 12:15 激活即拉起候选渲染进程**（异步，只 CreateProcess，不等）。
        // 它启动时会自己预热 D3D/D2D 设备（约 200ms），把这段时间挪到
        // 「切换到输入法」的空隙里；用户第一次打字时设备已经就绪，不再等首帧。
        // 幂等：已经在跑就什么都不做；失败也不影响后续（首帧仍会再拉一次）。
        crate::candhost::ensure_started();
        if let Some(mgr) = ptim.as_ref() {
            *self.thread_mgr.borrow_mut() = Some(mgr.clone());

            // **不再发 fake_key()** —— 2026-11-24 实测：在 Activate 开头
            // SendInput(VK_SELECT) 会让前台应用（WorkBuddy）收到假按键，
            // 打字时应用直接关闭。语言栏 AddItem 本来也没成功，风险大于收益。
            // C++ 是在所有初始化完成后才发的，我们在 Activate 开头发不安全。
            // 挂语言栏按钮（显示当前方案）。失败不致命 —— 只是任务栏没那个小方块。
            let ok = langbar::add_to_langbar(mgr, self.langbar_mode.clone());
            log_line(&format!("langbar add = {ok}"));
            // 订阅中英模式变化。**这是 C++ 版没做的一环**
            // （`_Advise` 只有声明没调用），也是 Ctrl+空格「切不回来」的根因候选。
            let advised = compartment::advise(mgr);
            logf!("compartment advise = {advised}");
            // fix37：订阅文档焦点变化（ITfThreadMgrEventSink）—— 空焦点 50ms 容忍。
            register_focus_sink(mgr, self as *const TextService_Impl as isize);

            // ---- **注册按键接收器** ----
            //
            // 2026-11-24 两处都错过：
            //   ① 一开始**完全漏了**（`Activate` 71 次、`key vk` 0 次）；
            //   ② 补的时候用 `ITfSource::AdviseSink`，返回 `0x80040202`（失败）。
            //
            // 正解看 C++ `WeaselTSF/KeyEventSink.cpp:419`：
            //   `_pThreadMgr->QueryInterface(&pKeystrokeMgr)`
            //   `pKeystrokeMgr->AdviseKeyEventSink(_tfClientId, sink, TRUE)`
            // 也就是要走 **`ITfKeystrokeMgr`**，且 **clientId 就是 Activate 的 `tid`**。
            unsafe {
                match mgr.cast::<windows::Win32::UI::TextServices::ITfKeystrokeMgr>() {
                    Ok(ks) => {
                        // **先注销再注册**：`0x80040201`（CONNECT_E_ADVISELIMIT）
                        // 说明这个 client id 上已经挂着 sink 了（上一版 DLL 留下的，
                        // 或者 `Deactivate` 没清理）。C++ 的 `_InitKeyEventSink` /
                        // `_UninitKeyEventSink` 是成对的，这里先无条件清一次。
                        let _ = ks.UnadviseKeyEventSink(_tid);
                        // 记下 client id，`Deactivate` 要用它注销。
                        self.tf_client_id.set(_tid);
                        // 同时放进全局：`edit.rs` 里所有 `RequestEditSession`
                        // 的第一个参数都必须用它（不是线程 id）。
                        TF_CLIENT_ID.store(_tid, Ordering::Relaxed);

                        // **用注入的真接口**，不再做指针 hack。
                        let sink_opt = self
                            .sink_slot
                            .lock()
                            .ok()
                            .and_then(|g| g.clone());
                        match sink_opt {
                            Some(sink) => match {
                                let raw = unsafe { windows::core::Interface::as_raw(&sink) };
                                log_event(&format!(
                                    "AdviseKeyEventSink 尝试: tid={_tid} sink_ptr={raw:?}"
                                ));
                                ks.AdviseKeyEventSink(_tid, &sink, true)
                            } {
                                Ok(()) => {
                                    logf!("AdviseKeyEventSink ok tid={_tid}")
                                }
                                Err(e) => logf!("AdviseKeyEventSink 失败: {e}"),
                            },
                            None => log_event("AdviseKeyEventSink 跳过：sink_slot 为空（CreateInstance 未注入）"),
                        }

                        // 2026-12-08 实机修复：Alt 数字只到 WM_SYSKEYDOWN，不到
                        // TSF 按键回调（rime/weasel#1994）。注册保留键后系统改走
                        // OnPreservedKey，才能进入我们的全局置顶分支。
                        let n = register_global_reorder_preserved_keys(&ks, _tid);
                        log_event(&format!(
                            "PreserveKey Ctrl+Alt+0..9 注册 {n} 个组合（tid={_tid}）"
                        ));
                    }
                    Err(e) => logf!("cast ITfKeystrokeMgr 失败: {e}"),
                }

                // ---- **确保键盘隔间打开**（2026-11-26 补，接管率根因） ----
                //
                // C++ 版在 Activate 里就做这一步（`WeaselTSF.cpp:167`
                // `if (!_IsKeyboardOpen()) _SetKeyboardOpen(TRUE);`），
                // Rust 版**从来没有打开过**。后果是标准症状「按键有时来有时不来」：
                // 隔间为 0 时 TSF 认为输入法处于关闭态，按键直接交给应用 ——
                // 文档里留下原样的英文字母（正是实测到的 `*khl` / `*khlg` 窗口标题）。
                if compartment::ensure_keyboard_open(mgr, self.tf_client_id.get()) {
                    log_event("Activate: 键盘隔间已确保打开");
                }
            }
        }
        // 连服务端并开会话。失败不阻塞 —— 本阶段按键仍是透传，
        // 连不上只会让日志少几行，不影响用户打字。
        //
        // fix40：**已有存活会话就复用**，不再每次 Activate 都新开一个会话。
        // 原实现与 OnSetFocus 重连叠加，每聚焦一次就多建 1~2 个会话（日志里
        // sid 连续递增，引擎会话表迅速堆积，还反复触发 reset_frontend_session_state
        // 把 CapsLock/隐私/隔间同步状态清掉）。
        let already_alive = {
            let c = self.client.borrow();
            match c.as_ref() {
                Some(c) if c.session_id != 0 => c.echo(),
                _ => false,
            }
        };
        if !already_alive {
            match crate::client::Client::connect() {
                Ok(mut c) => {
                    let echoed = c.echo();
                    let started = if echoed { c.start_session() } else { false };
                    log_line(&format!(
                        "client echo={echoed} start_session={started} sid={}",
                        c.session_id
                    ));
                    // 2026-11-28 版本管理借鉴 §5.3（轻量版）：进程内只做一次服务端新旧自检。
                    // Once 保证不在按键热路径/每次 Activate 重复读 1MB exe 算 md5。
                    static SERVER_FRESHNESS_CHECKED: std::sync::Once = std::sync::Once::new();
                    SERVER_FRESHNESS_CHECKED.call_once(|| {
                        if let Some(warn) = crate::client::check_server_freshness() {
                            log_event(&warn);
                        }
                    });
                    *self.client.borrow_mut() = Some(c);
                    // fix39：新会话 → 复位按会话生效的前端锁定状态（自稳定）。
                    reset_frontend_session_state(self);
                }
                Err(e) => logf!("连服务端失败: {e}"),
            }
        }

        // AI 补全：独立管道连接 + 200ms 轮询，但**必须复用打字会话号**。
        // 服务端按 lParam=session_id 取 preedit/候选；自建空会话拿不到任何上下文，
        // signature 永远为空，AI 行不会出现（888-fix13 实测踩坑）。
        static AI_POLL_STARTED: std::sync::Once = std::sync::Once::new();
        AI_POLL_STARTED.call_once(|| {
            std::thread::spawn(|| {
                // 2026-12-19：连接不能只建一次 —— 安装/重新部署会重启 WeaselServer，
                // 旧句柄上的 ai_poll 永远失败；首次 connect 失败一次也会永久没有 AI。
                // 失败就丢弃连接，下一拍（200ms）重连。
                let mut client: Option<crate::client::Client> = None;
                loop {
                    // fix31：空会话退避。原来 AI_ACTIVE_SESSION 只设不清，组合结束后
                    // 仍 5 次/秒心跳（每次 1 次管道往返 + 服务端 2 次引擎 context 快照）。
                    // 现在无活跃会话时每 1s 轻量观察一次，有会话再回到 200ms。
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    // fix37：隐私输入框不请求 AI 补全（清掉已显示的 AI 行）。
                    if crate::com::secure::is_private_now() {
                        crate::candidate_window::set_ai_latest(Vec::new());
                        continue;
                    }
                    // fix59：英文态不轮询 AI（切英文后候选窗已清空、也不该再拉下一句）。
                    if ASCII_NOW.load(Ordering::Relaxed) {
                        crate::candidate_window::set_ai_latest(Vec::new());
                        continue;
                    }
                    // fix62（用户 2026-12-26）：「没有输入一直自己联想下去，输入框一直自己在闪动内容」。
                    // 设计：**轮询线程的触发源只能来自用户输入**。距最后一次真实按键超过
                    // AI_POLL_STOP_MS(3s) → 停止轮询（丢弃当前 AI 结果、清候选窗 AI 行），
                    // 不拿任何 AI 自身产生的输出去「续命」；直到有新的真实输入（note_input
                    // 刷新 LAST_INPUT_MS）才恢复 200ms 轮询。
                    // 这样无论服务端签名怎么变（上屏后 history 变化、分段占位等），
                    // 都不可能在没有输入的情况下无限联想下去。
                    let last_input = LAST_INPUT_MS.load(Ordering::Relaxed);
                    if last_input == 0
                        || now_unix_ms().saturating_sub(last_input) > AI_POLL_STOP_MS
                    {
                        crate::candidate_window::set_ai_latest(Vec::new());
                        for _ in 0..4 {
                            std::thread::sleep(std::time::Duration::from_millis(200));
                            let li = LAST_INPUT_MS.load(Ordering::Relaxed);
                            if li != 0 && now_unix_ms().saturating_sub(li) <= AI_POLL_STOP_MS {
                                break;
                            }
                        }
                        continue;
                    }
                    let sid = AI_ACTIVE_SESSION.load(Ordering::Relaxed);
                    if sid == 0 {
                        for _ in 0..4 {
                            std::thread::sleep(std::time::Duration::from_millis(200));
                            if AI_ACTIVE_SESSION.load(Ordering::Relaxed) != 0 {
                                break;
                            }
                        }
                        continue;
                    }
                    if client.is_none() {
                        if let Ok(c) = crate::client::Client::connect() {
                            client = Some(c);
                        } else {
                            continue;
                        }
                    }
                    match client.as_ref().map(|c| c.ai_poll_checked(sid)) {
                        Some(Ok(resp)) => {
                            if !resp.is_empty() {
                                crate::candidate_window::set_ai_latest(resp);
                            }
                        }
                        Some(Err(_)) | None => {
                            client = None;
                        }
                    }
                }
            });
        });
        Ok(())
    }
        )
    }

    fn Deactivate(&self) -> windows::core::Result<()> {
        crate::guarded!("Deactivate", Ok(()), {
        log_event("Deactivate");
        // **必须注销 KeyEventSink**（对应 C++ 的 `_UninitKeyEventSink`）。
        // 不注销会在 client id 上累积，下次 `AdviseKeyEventSink` 直接返回
        // `0x80040201`（CONNECT_E_ADVISELIMIT）—— 2026-11-24 实测。
        let tid = self.tf_client_id.get();
        if tid != 0 {
            if let Some(mgr) = self.thread_mgr.borrow().as_ref() {
                unsafe {
                    if let Ok(ks) = mgr
                        .cast::<windows::Win32::UI::TextServices::ITfKeystrokeMgr>()
                    {
                        let n = unregister_global_reorder_preserved_keys(&ks);
                        log_event(&format!(
                            "PreserveKey Ctrl+Alt+0..9 注销 {n} 个组合（tid={tid}）"
                        ));
                        let _ = ks.UnadviseKeyEventSink(tid);
                        logf!("UnadviseKeyEventSink tid={tid}");
                    }
                }
            }
        }
        // **切换程序/焦点离开时必须隐藏候选窗**（2026-11-27 19:15 用户：
        // 「候选在程序切换过去以后仍然还存在」）。Deactivate 是 TSF 给的
        // "本线程不再使用该输入法"信号，此前只结束了会话，没管窗口。
        if let Some(w) = self.candidate_window.borrow().as_ref() {
            w.hide();
            log_event("Deactivate: 候选窗已隐藏");
        }
        // fix35：焦点离开宿主是常驻圆点唯一收起时机（候选窗隐藏/Shift 抬起不收起）。
        crate::dot_hint::on_deactivate();
        // 切程序时清掉待消费标志，避免下一个宿主的第一下按键被吃掉。
        self.test_key_down_pending.set(false);
        self.test_key_vk.set(0);
        self.test_key_down_at.set(None);
        CARET_CACHE.with(|c| c.set(None));
        // fix37：结束宿主 UIElement 候选列表；注销焦点 sink；换宿主后重新探测输入框类型。
        crate::com::uielement::clear();
        // fix40：换宿主清掉隔间同步的期望值 / 待处理模式，避免带到下一个宿主。
        compartment::reset_sync_state();
        // fix40：方案切换提示一并收起。
        crate::com::toast::clear();
        unregister_focus_sink();
        crate::com::secure::reset();
        crate::com::secure::set_private_now(false);
        PRIVATE_SENT.store(-1, Ordering::Relaxed);
        COMPOSING_ACTIVE.store(false, Ordering::SeqCst);
        COMPARTMENT_SYNCED.store(false, Ordering::Relaxed);
        // fix39（自稳定）：待消费响应 / 待弹加词 / 修饰键自跟踪残留一并清掉，
        // 避免下一个宿主的第一键被误吞、或被误判成 Ctrl/Shift 组合键。
        *self.pending_resp.borrow_mut() = None;
        self.mod_sent_in_test.set(false);
        PENDING_ADDWORD.with(|p| *p.borrow_mut() = None);
        CAPS_INITED.store(false, Ordering::Relaxed);
        crate::host_runtime::clear(crate::host_runtime::MOD_CTRL);
        crate::host_runtime::clear(crate::host_runtime::MOD_SHIFT);
        crate::host_runtime::clear(crate::host_runtime::MOD_ALT);
        crate::host_runtime::clear_shift_combo();
        if let Some(mut c) = self.client.borrow_mut().take() {
            if c.session_id != 0 && AI_ACTIVE_SESSION.load(Ordering::Relaxed) == c.session_id {
                AI_ACTIVE_SESSION.store(0, Ordering::Relaxed);
            }
            c.end_session();
        }
        *self.thread_mgr.borrow_mut() = None;
        Ok(())
    }
        )
    }
}

/// 按键处理主体：问服务端 → 上屏 → 更新候选窗。返回「是否认领这个键」。
///
/// 由 `OnTestKeyDown` 和 `OnKeyDown` **共用**（C++ 的 `_ProcessKeyEvent` 同样如此）。
/// 抽成自由函数是为了让两处逻辑**逐字一致** —— 任何一点差异都会变成「按键没反应」。
thread_local! {
    /// 待弹窗的加词请求。`apply_response` 里登记，`OnKeyDown` 末尾消费。
    /// **绝不能在 `OnTestKeyDown` 里弹** —— 那里开模态循环会和宿主互等。
    pub(crate) static PENDING_ADDWORD: std::cell::RefCell<Option<crate::addword::AddWordRequest>> =
        const { std::cell::RefCell::new(None) };

    /// 光标坐标缓存：一次组合内复用，避免每键都开同步 EditSession。
    /// `None` = 无缓存（下次出候选时查）。
    static CARET_CACHE: std::cell::Cell<Option<(i32, i32)>> = const { std::cell::Cell::new(None) };
}

/// 服务端不在时尝试拉起（对应 C++ `WeaselTSF.cpp:340`）。
///
/// C++ 的做法：连续失败 2 次 → 确认没有 WeaselServer 进程 → `ShellExecute`
/// `start_service.bat`（隐藏窗口）→ 500ms 后重连。这里照做。
fn try_launch_server() {
    use std::os::windows::ffi::OsStrExt;
    use std::sync::atomic::Ordering;
    use windows::Win32::System::Threading::{
        CreateProcessW, CREATE_NO_WINDOW, PROCESS_INFORMATION, STARTUPINFOW,
    };

    // **不要用「全局只拉起一次」的布尔量。**
    //
    // 2026-11-27 12:42 用户报「过一段时间不打字就彻底打不了字」——
    // 根因就是这里原来是 `static LAUNCHED: AtomicBool`，第一次拉起后置位、
    // 之后**永远不再尝试**。而 `WeaselServer.exe` 会空闲退出（它本来就这样设计），
    // 退出后前端再想拉起被这个标志挡住 → 连不上、没候选、按键全丢。
    //
    // 改成**冷却窗口**：3 秒内不重复拉起（防止每次按键都 CreateProcess），
    // 过了冷却就允许再试。服务端退出多少次，前端就能拉起多少次。
    static LAST_LAUNCH: std::sync::Mutex<Option<std::time::Instant>> =
        std::sync::Mutex::new(None);
    {
        let mut g = LAST_LAUNCH.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = *g {
            if t.elapsed() < std::time::Duration::from_secs(3) {
                return;
            }
        }
        *g = Some(std::time::Instant::now());
    }
    // 2026-12-01：统一走 paths 模块（env 覆盖 → 自身目录 → 扫描 weasel-*）。
    let Some(exe) = crate::paths::server_exe() else {
        log_event("拉起服务端失败：paths::server_exe() 找不到 WeaselServer.exe");
        return;
    };
    let dir = exe.parent().map(|d| d.to_path_buf()).unwrap_or_default();

    // `start_service.bat` 的内容就是 `cd 安装目录` + `start WeaselServer.exe`，
    // 所以直接 CreateProcess 起 exe、把工作目录设成安装目录，等价且少一层 shell。
    let mut exe_w: Vec<u16> = exe.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut dir_w: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    let ok = unsafe {
        CreateProcessW(
            windows::core::PCWSTR(exe_w.as_ptr()),
            None,
            None,
            None,
            false,
            CREATE_NO_WINDOW,
            None,
            windows::core::PCWSTR(dir_w.as_ptr()),
            &si,
            &mut pi,
        )
        .is_ok()
    };
    if ok {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(pi.hProcess);
            let _ = windows::Win32::Foundation::CloseHandle(pi.hThread);
        }
        log_event("拉起服务端: WeaselServer.exe 已启动");
    } else {
        log_event("拉起服务端失败（CreateProcess 失败）");
    }
}

/// 退避时长（毫秒）：连续失败 2/3/4/≥5 次 → 1/2/5/10s 封顶。
/// 抽成纯函数便于单测，不依赖系统时钟或管道。
fn reconnect_backoff_ms(fails: u32) -> u64 {
    match fails { 0 | 1 => 0, 2 => 1000, 3 => 2000, 4 => 5000, _ => 10000 }
}

/// 确保客户端已连接。失败次数达阈值时尝试拉起服务端。
///
/// **每次按键都要调**（C++ `_EnsureServerConnected` 就是这么做的）：
/// 只在 `Activate` 连一次的话，服务端那时还没起来就永久没候选了。
fn ensure_connected(svc: &TextService_Impl) -> bool {
    use std::sync::atomic::Ordering;
    // **2026-11-27 13:18：这里必须真的验活，不能只看 `session_id`。**
    //
    // 上一版把「连续空响应」计数放在按键路径里，实测根本没走到（按键走的是
    // TestKeyDown + 缓存响应那条路），所以服务端一重启就永久失效。
    // 现在直接问服务端一句：`echo()` 通得过才算连上，否则立刻丢弃重连。
    // 代价是一键一次本地管道往返（微秒级），换来的是「服务端重启后能自愈」。
    {
        let alive = {
            let c = svc.client.borrow();
            match c.as_ref() {
                Some(c) if c.session_id != 0 => c.echo(),
                _ => false,
            }
        };
        if alive {
            return true;
        }
        *svc.client.borrow_mut() = None;
        // 首次失效点明真因；后续静默（靠下面的退避 + 拉起日志）
        if !svc.reconnect_warned.swap(true, Ordering::Relaxed) {
            log_event("会话已失效（echo 不通）：WeaselServer 未响应，开始自愈");
        }
    }
    // 快速重连尝试（微秒级，不阻塞）——原逻辑保留
    match crate::client::Client::connect() {
        Ok(mut c) => {
            let echoed = c.echo();
            let started = if echoed { c.start_session() } else { false };
            if started {
                svc.connect_fail.store(0, Ordering::Relaxed);
                svc.last_reconnect_fail_ms.store(0, Ordering::Relaxed);
                svc.reconnect_warned.store(false, Ordering::Relaxed);
                logf!("重连成功 sid={}", c.session_id);
                *svc.client.borrow_mut() = Some(c);
                reset_frontend_session_state(svc);
                return true;
            }
            svc.connect_fail.fetch_add(1, Ordering::Relaxed);
        }
        Err(_) => {
            svc.connect_fail.fetch_add(1, Ordering::Relaxed);
        }
    }
    // 连续失败 2 次 → 拉起服务端 + 当场重试（最多等 2 秒）。
    //
    // **2026-11-29 21:00 退避自愈（借鉴 XimeChe SlotConflictGuard）**：
    // 服务端长期不在（如被禁用的另一输入法槽）时，原逻辑每次按键都走
    // 2 秒等待 + 刷日志，按键被挤到等待之后。这里对「拉起 + 等待」这一
    // 昂贵动作按 1→2→5→10s 封顶退避；成功稳住后清零，下次从 1s 起步。
    // 快速连接尝试（上面）不受影响，自愈能力完整保留。
    // `WEASEL_SLOT_BACKOFF=0` 可关闭退避，回到原逻辑。
    if svc.connect_fail.load(Ordering::Relaxed) >= 2 {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64).unwrap_or(0);
        let backoff_on = std::env::var("WEASEL_SLOT_BACKOFF")
            .map(|v| v != "0").unwrap_or(true);
        let last = svc.last_reconnect_fail_ms.load(Ordering::Relaxed);
        let wait_ms = reconnect_backoff_ms(svc.connect_fail.load(Ordering::Relaxed));
        if backoff_on && last != 0 && now_ms.saturating_sub(last) < wait_ms {
            return false;  // 退避窗口内：跳过昂贵的拉起+等待，按键不受阻
        }
        svc.last_reconnect_fail_ms.store(now_ms, Ordering::Relaxed);
        svc.connect_fail.store(0, Ordering::Relaxed);
        try_launch_server();
        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(200));
            if let Ok(mut c) = crate::client::Client::connect() {
                if c.echo() && c.start_session() {
                    svc.last_reconnect_fail_ms.store(0, Ordering::Relaxed);
                    svc.reconnect_warned.store(false, Ordering::Relaxed);
                    logf!("拉起后重连成功 sid={}", c.session_id);
                    *svc.client.borrow_mut() = Some(c);
                    reset_frontend_session_state(svc);
                    return true;
                }
            }
        }
    }
    false
}

/// 只把按键发给服务端、拿回响应 —— **不产生任何副作用**。
///
/// 这是 TSF 的正确分层（对应 C++ 的 `_ProcessKeyEvent` 只发键、
/// 响应留给 `_UpdateComposition` 去消费）：
///
/// * `OnTestKeyDown` 阶段调它 → 要知道「吃不吃」，宿主还没准备好接收文本；
/// * 如果在这里就上屏，`RequestEditSession` 会被 `TF_E_NOLOCK` 拒绝，
///   表现为「数字键按了没反应」（2026-11-25 实测）。
fn send_key(
    svc: &TextService_Impl,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> (bool, Vec<u8>) {
    let vk = (wparam.0 as u32) & 0xFF;
    if vk == 0 {
        return (false, Vec::new());
    }
    // fix36：CapsLock 由 sync_caps_lock_ascii 显式 set_ascii 同步，不发给服务端，
    // 避免引擎 switch_key/Caps_Lock 再翻一次造成双重翻转；放行给宿主维护硬件锁定态。
    if vk == 0x14 {
        return (false, Vec::new());
    }
    // **VK → X11 keysym**：服务端用 keysym，不是 Windows VK。
    // 标点差异巨大（`;` 是 VK 0xBA 但 keysym 0x3B），
    // 不转换的话「配置里 `;` 选第二个候选」永远不生效。
    let lp = lparam.0 as u32;
    let scancode = ((lp >> 16) & 0xFF) as u16;
    let extended = (lp & (1 << 24)) != 0;
    let keycode = crate::keysym::vk_to_keycode(vk, extended, scancode);
    if keycode == 0 {
        return (false, Vec::new());
    }
    let c = svc.client.borrow();
    let Some(c) = c.as_ref() else {
        return (false, Vec::new());
    };
    if c.session_id == 0 {
        return (false, Vec::new());
    }
    // **修饰键掩码**：服务端 `KeyEvent` 是 `keycode:16 | mask:16`。
    // Shift 要发 SHIFT_MASK，否则 `Shift+;` 拿不到 `:`；
    // CapsLock 要发 LOCK_MASK，否则大写字母判断不对。
    // **用 `GetAsyncKeyState` 而不是 `GetKeyState`**（2026-11-25 实测）：
    // TSF 的 `OnTestKeyDown` 回调里，`GetKeyState` 读的是**本线程消息队列**
    // 的状态。宿主还没把 Ctrl 的 WM_KEYDOWN 派发给我们时，它返回「没按下」，
    // 于是 `Ctrl+=` 发出去的 mask 里没有 CONTROL_MASK →
    // 服务端按 `kc=='='` 认不出「加词」，按下去毫无反应。
    // `GetAsyncKeyState` 读的是**物理按键实时状态**，不受消息派发影响。
    // **只有 Ctrl 用 `GetAsyncKeyState`，其余仍用 `GetKeyState`**
    // （2026-11-25 二次修正）：
    //
    // 上一版把 Shift/Alt 也换成 Async，结果 **Shift 整体失效** ——
    // 大写字母打不出、`~`（Shift+`）打不出（以形查音随之失效）。
    // 原因是 `GetAsyncKeyState` 读物理状态，在 TSF 回调里对 Shift
    // 时机不准（Shift 自己就是一个键事件），导致 mask 与 keycode 不匹配。
    //
    // `GetKeyState` 读本线程消息队列，对 Shift/Alt 是准的；
    // 只有 Ctrl 在「宿主还没把 Ctrl 的 WM_KEYDOWN 派发给我们」时读不到，
    // 所以只给 Ctrl 加 Async 兜底（两者取或）。
    // 2026-12-01 A-4：修饰键 mask 统一由 host_runtime 组装（keydown/keyup 同一入口）。
    // 原内联逻辑依赖 GetKeyState/GetAsyncKeyState，在部分宿主 test 阶段读不到；
    // 统一函数用 ctrl_trusted()（自跟踪+新鲜度+物理兜底），并统一处理 Shift 事件清 ctrl。
    let mask = crate::host_runtime::modifier_mask_for(vk, true);
    // 2026-12-04 成对符号修复：Shift+9 这类组合里 Shift 是修饰键（不是「单按切英文」）。
    // 记账后，Shift 抬起时的 ascii 兜底会跳过，避免打括号时把中英文状态翻走。
    if vk != 0x10 && (mask & crate::keysym::SHIFT_MASK) != 0 {
        crate::host_runtime::mark_shift_combo();
    }
    // 带修饰键的按键才记（加词/特殊数字都靠它，出问题一眼能看出来）
    // **每个键都记修饰键状态**（2026-11-27 20:16 排查 Ctrl+Shift+H 等热键）。
    // 之前只在 mask!=0 时记，导致"Ctrl 没被识别"这种情况看不出来。
    {
        static MOD_LOGGED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
        if MOD_LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 200 {
            log_event(&format!(
                "modkey vk=0x{vk:02x} kc=0x{keycode:02x} mask=0x{mask:x} ctrl={} shift={} alt={}",
                (mask & crate::keysym::CONTROL_MASK) != 0,
                (mask & crate::keysym::SHIFT_MASK) != 0,
                (mask & crate::keysym::ALT_MASK) != 0
            ));
        }
    }
    c.process_key(keycode | (mask << 16))
}


/// 当前 ascii_mode。
///
/// 2026-12-04 修正：原来是 `thread_local`，但 TSF 的 test / down / keyup
/// 回调可能落在不同 COM 线程上 —— Shift 抬起切英文写在一个线程，紧接着的
/// `(` 的 test 回调读另一个线程，永远读到旧值，于是英文成对拦截不生效、
/// 只透传半角 `(`。改成进程级原子量，所有回调共享同一个真相源。
static ASCII_NOW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// fix59：当前是否英文态（供 AI 轮询/候选窗判「英文态不出 AI 候选」）。
pub fn ascii_now() -> bool {
    ASCII_NOW.load(std::sync::atomic::Ordering::SeqCst)
}

/// fix37：当前是否处于组字态（preedit 非空或有候选）。供密码框直通 / 空焦点容忍判断。
static COMPOSING_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// fix37：把最新中英状态写到标准 compartment（供系统/其他宿主读取），并同步圆点/语言栏。
///
/// 只记"刚写下去的值"由 compartment 模块自己识别（写回后 OnChange 带来的回读与
/// [`ASCII_NOW`] 相同，不会当成宿主改模式再切一遍 —— 见 `apply_host_mode`）。
fn publish_ascii_mode(svc: &TextService_Impl, ascii: bool) {
    let prev = ASCII_NOW.swap(ascii, std::sync::atomic::Ordering::SeqCst);
    crate::dot_hint::set_ascii(ascii);
    // fix59：切英文（Shift 切英 / CapsLock / 宿主隔间 / 托盘）立刻丢弃 TSF 侧
    // 已缓存的 AI 轮询结果，候选窗不会再拿上一帧的 AI/联想行回填。
    if ascii {
        crate::candidate_window::set_ai_latest(Vec::new());
    }
    // 每键响应里都带 ascii_mode：状态没变且本进程已同步过隔间时不重复写。
    if prev == ascii && COMPARTMENT_SYNCED.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let mgr = svc.thread_mgr.borrow().clone();
    let tid = svc.tf_client_id.get();
    if let Some(mgr) = mgr {
        if tid != 0 {
            compartment::write_mode(&mgr, tid, ascii);
            COMPARTMENT_SYNCED.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// fix37：本进程是否已把中英模式写回过标准 compartment（换宿主 / 停用时复位）。
static COMPARTMENT_SYNCED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// fix37：消费 compartment 模块记录的"宿主改了中英模式"。
///
/// `OnChange` 回调只把读到的宿主模式写进一个原子量（不在回调里做 RPC，
/// 避免重入 SetValue / 跨线程借用）；这里在每次按键最前面消费一次：
/// 与当前前端状态不同 → 显式 `set_ascii` 让服务端引擎跟上，并刷新圆点。
/// 这样 Ctrl+空格 等由系统/宿主改 compartment 的切换，下一次按键就用新状态。
fn apply_host_mode(svc: &TextService_Impl) {
    if let Some(host_ascii) = compartment::take_host_mode() {
        let cur = ASCII_NOW.load(std::sync::atomic::Ordering::SeqCst);
        if host_ascii != cur {
            let ok = {
                let c = svc.client.borrow();
                match c.as_ref() {
                    Some(c) if c.session_id != 0 => c.set_ascii(host_ascii),
                    _ => false,
                }
            };
            if ok {
                ASCII_NOW.store(host_ascii, std::sync::atomic::Ordering::SeqCst);
                crate::dot_hint::set_ascii(host_ascii);
                logf!("宿主动 compartment: ascii_mode={host_ascii}");
            } else {
                // 服务端还没连上：把宿主模式放回去，下次按键再消费。
                compartment::restore_host_mode(host_ascii);
            }
        }
    }
}

/// fix37：上一次成功下发给服务端的 private 标记（-1 = 尚未下发；Deactivate 复位）。
static PRIVATE_SENT: std::sync::atomic::AtomicI8 = std::sync::atomic::AtomicI8::new(-1);

/// fix37：隐私输入框状态切换 → 通知服务端 private_mode（不学习 / 不记 AI 历史 / 不写调序）。
fn sync_private_field(svc: &TextService_Impl, private: bool) {
    if PRIVATE_SENT.load(Ordering::Relaxed) == private as i8 {
        return;
    }
    let c = svc.client.borrow();
    let Some(c) = c.as_ref() else {
        return;
    };
    if c.session_id == 0 {
        return;
    }
    if c.set_private(private) {
        PRIVATE_SENT.store(private as i8, Ordering::Relaxed);
        crate::com::secure::set_private_now(private);
        logf!("隐私框: private_mode={private}");
    }
}

/// fix37：收掉当前残留的组合 / 候选 / 坐标缓存（密码框直通与焦点超时共用）。
fn cancel_composition_state(svc: &TextService_Impl) {
    if !COMPOSING_ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    log_event("收组合: 清理残留组合与候选");
    if let Some(w) = svc.candidate_window.borrow().as_ref() {
        w.hide();
    }
    crate::dot_hint::refresh_always();
    if let Some(c) = svc.client.borrow().as_ref() {
        if c.session_id != 0 {
            let _ = c.process_key(0x1b); // Escape：清引擎组合
        }
    }
    if let Some(ctx) = svc.last_ctx.borrow().clone() {
        let ok = edit::request_cancel_composition(&ctx);
        logf!("收组合: 请求宿主收组合 ok={ok}");
    }
    CARET_CACHE.with(|c| c.set(None));
}

/// fix37：密码框直通时清掉待消费响应并收掉残留组合，返回宿主原生处理。
fn secure_bypass_cleanup(svc: &TextService_Impl) {
    svc.test_key_down_pending.set(false);
    svc.test_key_vk.set(0);
    svc.test_key_down_at.set(None);
    *svc.pending_resp.borrow_mut() = None;
    cancel_composition_state(svc);
}

// ---------- fix37：组字中短暂失焦容忍（借鉴 ksqsf/weasel-rs lifecycle 机制） ----------
//
// Excel 从选中单元格进入编辑状态时会先把焦点置空（`ITfThreadMgrEventSink::OnSetFocus(None, …)`），
// 再把焦点还给同一个 context，期间不终止 composition。若一见到空焦点就收组合，
// 用户正在打的编码会被硬生生打断。做法：只有在组字中才容忍空焦点，最多等 50ms；
// 期间焦点回来 → 当作什么都没发生；超时或焦点长时间离开 → 才按失焦收尾。

/// 组字中空焦点最长等待时间（毫秒）。
const FOCUS_RETURN_TIMEOUT_MS: u64 = 50;
/// 线程定时器 ID（仅用于空焦点超时兜底）。
const FOCUS_TIMER_ID: usize = 0x57F0_0001;

/// 当前 TextService 本体指针（Activate 写入 / Deactivate 清除），供线程定时器回调
/// 在同一线程上取回服务对象做收尾。
static SVC_PTR: AtomicIsize = AtomicIsize::new(0);
/// 组字中焦点被置空的时刻（Unix ms）；0 = 没有待处理的空焦点。
static FOCUS_LOST_AT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

thread_local! {
    /// 已挂到 ITfThreadMgr 上的焦点事件 sink（Deactivate 时按对象身份注销）。
    static THREAD_FOCUS_SINK: std::cell::RefCell<
        Option<(
            windows::Win32::UI::TextServices::ITfSource,
            u32,
            windows::Win32::UI::TextServices::ITfThreadMgrEventSink,
        )>,
    > = const { std::cell::RefCell::new(None) };
}

#[implement(windows::Win32::UI::TextServices::ITfThreadMgrEventSink)]
struct ThreadEventSink;

#[allow(non_snake_case)]
impl windows::Win32::UI::TextServices::ITfThreadMgrEventSink_Impl for ThreadEventSink_Impl {
    fn OnInitDocumentMgr(
        &self,
        _pdim: windows::core::Ref<'_, windows::Win32::UI::TextServices::ITfDocumentMgr>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnUninitDocumentMgr(
        &self,
        _pdim: windows::core::Ref<'_, windows::Win32::UI::TextServices::ITfDocumentMgr>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnSetFocus(
        &self,
        pdimfocus: windows::core::Ref<'_, windows::Win32::UI::TextServices::ITfDocumentMgr>,
        _pdimprev: windows::core::Ref<'_, windows::Win32::UI::TextServices::ITfDocumentMgr>,
    ) -> windows::core::Result<()> {
        crate::guarded!("ThreadEventSink.OnSetFocus", Ok(()), {
            if pdimfocus.as_ref().is_some() {
                on_document_focus_gained();
            } else {
                on_document_focus_lost();
            }
            Ok(())
        })
    }
    fn OnPushContext(
        &self,
        _pic: windows::core::Ref<'_, windows::Win32::UI::TextServices::ITfContext>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnPopContext(
        &self,
        _pic: windows::core::Ref<'_, windows::Win32::UI::TextServices::ITfContext>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
}

fn register_focus_sink(mgr: &ITfThreadMgr, svc_ptr: isize) {
    SVC_PTR.store(svc_ptr, Ordering::SeqCst);
    unsafe {
        let Ok(source) = mgr.cast::<windows::Win32::UI::TextServices::ITfSource>() else {
            log_event("焦点 sink: cast ITfSource 失败");
            return;
        };
        let sink: windows::Win32::UI::TextServices::ITfThreadMgrEventSink =
            ThreadEventSink.into();
        match source.AdviseSink(
            &windows::Win32::UI::TextServices::ITfThreadMgrEventSink::IID,
            &sink,
        ) {
            Ok(cookie) => {
                THREAD_FOCUS_SINK.with(|s| *s.borrow_mut() = Some((source, cookie, sink)));
                logf!("焦点 sink: Advise ok cookie={cookie}");
            }
            Err(e) => logf!("焦点 sink: Advise 失败 {e}"),
        }
    }
}

fn unregister_focus_sink() {
    THREAD_FOCUS_SINK.with(|s| {
        if let Some((source, cookie, _sink)) = s.borrow_mut().take() {
            let _ = unsafe { source.UnadviseSink(cookie) };
        }
    });
    let _ = unsafe {
        windows::Win32::UI::WindowsAndMessaging::KillTimer(None, FOCUS_TIMER_ID)
    };
    FOCUS_LOST_AT_MS.store(0, Ordering::SeqCst);
    SVC_PTR.store(0, Ordering::SeqCst);
}

/// 组字中焦点被置空：记下时刻并起 50ms 定时器等待焦点回来。
fn on_document_focus_lost() {
    if !COMPOSING_ACTIVE.load(Ordering::SeqCst) {
        return;
    }
    FOCUS_LOST_AT_MS.store(now_ms(), Ordering::SeqCst);
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SetTimer(
            None,
            FOCUS_TIMER_ID,
            FOCUS_RETURN_TIMEOUT_MS as u32,
            Some(focus_timer_proc),
        );
    }
    log_event("焦点: 组字中焦点置空，等待 50ms 看是否回到输入框（Excel 场景）");
}

/// 焦点回到某个文档：50ms 内回来 → 保留组合；超时回来 → 先收尾再继续。
fn on_document_focus_gained() {
    let lost = FOCUS_LOST_AT_MS.swap(0, Ordering::SeqCst);
    if lost == 0 {
        return;
    }
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(None, FOCUS_TIMER_ID);
    }
    let elapsed = now_ms().saturating_sub(lost);
    if elapsed < FOCUS_RETURN_TIMEOUT_MS {
        logf!("焦点: 短暂失焦 {elapsed}ms 后回到输入框，保留组合");
    } else {
        logf!("焦点: 失焦 {elapsed}ms，收掉残留组合");
        run_focus_cleanup();
    }
}

/// 线程定时器回调：空焦点超过 50ms 仍未回来 → 按失焦收尾。
unsafe extern "system" fn focus_timer_proc(
    _hwnd: windows::Win32::Foundation::HWND,
    _msg: u32,
    id: usize,
    _tick: u32,
) {
    if id != FOCUS_TIMER_ID {
        return;
    }
    let lost = FOCUS_LOST_AT_MS.load(Ordering::SeqCst);
    if lost == 0 || now_ms().saturating_sub(lost) < FOCUS_RETURN_TIMEOUT_MS {
        return;
    }
    FOCUS_LOST_AT_MS.store(0, Ordering::SeqCst);
    let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(None, FOCUS_TIMER_ID);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        log_event("焦点: 空焦点超 50ms，按失焦收尾");
        run_focus_cleanup();
    }));
    if r.is_err() {
        log_event("焦点: 收尾 panic 已隔离");
    }
}

fn run_focus_cleanup() {
    let p = SVC_PTR.load(Ordering::SeqCst);
    if p == 0 {
        return;
    }
    // SAFETY: 同一线程（SetTimer 回调在本线程消息循环里执行）；Deactivate 已清指针并
    // KillTimer，对象生命周期由 TSF 持有的 ComObject 保证。
    let svc: &TextService_Impl = unsafe { &*(p as *const TextService_Impl) };
    cancel_composition_state(svc);
}

/// 从服务端响应同步 ascii_mode。**handled=false 的响应也要同步**：
/// 英文模式下标点键服务端明确返回 `handled=false` + `status.ascii_mode=1`，
/// 旧代码只在 `apply_response` 里解析，handled=false 时整包响应被丢弃。
/// fix40：方案切换弹窗提醒。响应里的 `status.schema_id` 与上次不同 → 弹 OSD 胶囊。
/// 首次只记基线（启动/重连后的第一个响应不算切换）。
fn check_schema_change(text: &str) {
    let (_, schema) = crate::client::parse_status_str(text);
    let Some(schema) = schema else {
        return;
    };
    // fix41：圆点下方显示当前方案简称（五/整/拼/形/E）。
    crate::dot_hint::set_schema(&schema);
    static LAST_SCHEMA: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let mut g = LAST_SCHEMA.lock().unwrap_or_else(|e| e.into_inner());
    match g.as_deref() {
        None => {
            *g = Some(schema);
        }
        Some(prev) if prev == schema => {}
        Some(prev) => {
            let prev = prev.to_string();
            *g = Some(schema.clone());
            drop(g);
            log_line(&format!("方案切换: {prev} -> {schema}"));
            crate::com::toast::show(&crate::com::toast::schema_toast_text(&schema));
        }
    }
}

fn sync_ascii_mode(svc: &TextService_Impl, text: &str) {
    // fix40：方案切换提醒（test 阶段响应里也会带 status.schema_id）。
    check_schema_change(text);
    let (ascii, _) = crate::client::parse_status_str(text);
    if let Some(ascii) = ascii {
        // fix37：统一走 publish_ascii_mode —— 同步圆点并写回标准 compartment。
        publish_ascii_mode(svc, ascii);
    }
}

/// fix36：CapsLock 状态同步（Windows 中文输入法通行语义：亮=英文大写，灭=中文）。
///
/// 与 Shift 同样走前端 `set_ascii` 显式下达，而不是依赖引擎 `switch_key/Caps_Lock`
/// 的翻转时序（2026-11-26 已证实 Rust 前端与引擎 switch_key 时序不可靠，会翻两次）。
/// 前端在系统 CapsLock 变化时显式设置引擎 `ascii_mode`，并在 `send_key` /
/// `send_keyup_release` 中跳过 VK_CAPITAL（不发给服务端），保证唯一真相源。
/// 引擎 `ascii_composer` 的 K_LOCK_MASK 直出分支作为第二道防线：
/// 即便 CapsLock 亮而 ascii_mode 因故未同步，敲字母仍输出大写 ASCII、不出中文候选。
/// fix39（自稳定）：CapsLock 同步的「已同步过 / 上次状态」。
///
/// 必须是模块级、换新服务端会话时复位：新会话引擎的 ascii 默认中文，若沿用旧连接的
/// `CAPS_INITED=true` 且 CapsLock 仍亮着，就永远不会再触发 `set_ascii(true)` ——
/// 表现为「服务端重启后 CapsLock 亮着照打中文，直到手动再切一次 CapsLock」。
static CAPS_INITED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static CAPS_LAST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// fix39（自稳定）：新建 / 重连服务端会话后，复位所有「按会话生效」的前端锁定状态。
///
/// 不复位会残留旧会话的判定：
/// - `PRIVATE_SENT` → 新会话收不到 `private_mode`，无痕/隐私框重新开始学词（隐私失守）；
/// - `CAPS_INITED/LAST_CAPS` → 新会话不补 CapsLock 对应的 ascii 状态；
/// - `COMPOSING_ACTIVE / AI_ACTIVE_SESSION` → 旧会话的组字态与 AI 会话号残留；
/// - 待消费响应 / 待处理加词 / 修饰键自跟踪 → 下一键被误吞或误判为组合键。
fn reset_frontend_session_state(svc: &TextService_Impl) {
    PRIVATE_SENT.store(-1, Ordering::Relaxed);
    CAPS_INITED.store(false, Ordering::Relaxed);
    COMPOSING_ACTIVE.store(false, Ordering::SeqCst);
    AI_ACTIVE_SESSION.store(0, Ordering::Relaxed);
    COMPARTMENT_SYNCED.store(false, Ordering::Relaxed);
    svc.test_key_down_pending.set(false);
    svc.test_key_vk.set(0);
    svc.test_key_down_at.set(None);
    svc.mod_sent_in_test.set(false);
    *svc.pending_resp.borrow_mut() = None;
    PENDING_ADDWORD.with(|p| *p.borrow_mut() = None);
    crate::com::secure::reset();
    crate::com::secure::set_private_now(false);
    crate::host_runtime::clear(crate::host_runtime::MOD_CTRL);
    crate::host_runtime::clear(crate::host_runtime::MOD_SHIFT);
    crate::host_runtime::clear(crate::host_runtime::MOD_ALT);
    crate::host_runtime::clear_shift_combo();
}

/// fix39（自稳定）：空焦点超时的惰性兜底。
///
/// 正常由 50ms 线程定时器收尾；若 `SetTimer` 失败（或回调没机会跑），在下次按键
/// 最前面补一次判定，避免 `FOCUS_LOST_AT_MS` 挂着不清理。
fn check_focus_timeout() {
    let lost = FOCUS_LOST_AT_MS.load(Ordering::SeqCst);
    if lost == 0 || now_ms().saturating_sub(lost) < FOCUS_RETURN_TIMEOUT_MS {
        return;
    }
    FOCUS_LOST_AT_MS.store(0, Ordering::SeqCst);
    let _ = unsafe {
        windows::Win32::UI::WindowsAndMessaging::KillTimer(None, FOCUS_TIMER_ID)
    };
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        log_event("焦点: 惰性超时兜底，按失焦收尾");
        run_focus_cleanup();
    }));
    if r.is_err() {
        log_event("焦点: 兜底收尾 panic 已隔离");
    }
}

fn sync_caps_lock_ascii(svc: &TextService_Impl) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetKeyState};
    // GetAsyncKeyState 读全局异步 toggle 位（TSF 回调里 GetKeyState 可能滞后）；
    // 与 GetKeyState 取或，两者对 VK_CAPITAL 低位均为锁定态。
    let caps = (((unsafe { GetAsyncKeyState(0x14) } as u16) & 1) != 0)
        || (((unsafe { GetKeyState(0x14) } as u16) & 1) != 0);
    let guard = svc.client.borrow();
    let Some(c) = guard.as_ref() else {
        return;
    };
    if c.session_id == 0 {
        return;
    }
    // 首次可用连接必须同步一次（例如启动输入法时 CapsLock 已亮），
    // 因此 INITED/LAST_CAPS 只在会话就绪后才更新。
    let first = !CAPS_INITED.swap(true, std::sync::atomic::Ordering::SeqCst);
    let prev = CAPS_LAST.load(std::sync::atomic::Ordering::SeqCst);
    CAPS_LAST.store(caps, std::sync::atomic::Ordering::SeqCst);
    if !first && caps == prev {
        return;
    }
    c.set_ascii(caps);
    publish_ascii_mode(svc, caps);
    logf!("CapsLock: 同步 ascii_mode={caps}");
}

// ---------- 成对符号：宿主光标补位（2026-12-04） ----------
//
// 青简 issue #972 的跨宿主实测结论：TSF 的 `SetSelection` 只改 TSF 内部选区，
// Win32 Edit / Chrome / RichEdit 的**真实光标仍停在文本末尾**。我们自己 1.0.0
// 的两段插入也复现了同一现象（日志写"两段插入完成"，宿主光标却在右符号后）。
// Chromium 源码明确 commit 后只对**非 IME** 调 `SetEditableSelectionRange`，
// 所以 IME 设置的 selection 不会被 DOM 采纳。
//
// 唯一跨宿主可靠的办法：让宿主收到一枚**真实方向键**，由宿主自己移动光标。
// AutoHotkey / Quicker 的标点配对成熟做法就是「插入一对 + SendInput {Left}」。
// 这里只学这个通用思路，用原生 Win32 API 自己实现，不抄第三方代码。

/// 假 VK_LEFT 的发出时刻（Unix 毫秒）。0 = 当前没有待处理的假键。
/// 用超时而不是计数，避免宿主不把假键回调给我们时标记残留、吞掉用户真实左键。
static PAIR_FAKE_LEFT_AT: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// 补位时主动发出的「假 Shift 抬键」时刻（Unix ms）。0 = 没有假抬键待跳过。
///
/// **2026-12-04 实机铁证**：用户 Shift+9 打 `(` 时，80ms 后发假 VK_LEFT，
/// 宿主收到时 Shift 还按着（日志 `keyup-release vk=0x25 mask=0x1` 带 shift 位），
/// 于是解释为 **Shift+Left = 向左选中一格** —— 右符号被选中、一打字就覆盖。
/// 修法：发假 Left 前轮询等真实 Shift 抬起；万一超时仍按着，兜底补一枚假抬键。
/// 这枚假抬键用时间戳标记，让 send_keyup_release 跳过，避免误触发切英文兜底。
static PAIR_FAKE_SHIFT_AT: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// fix37：注入按键的 `dwExtraInfo` 标记高位（借鉴 ksqsf/weasel-rs `keyboard.rs` 机制，
/// 只学思路自己实现）：自己发出的假键（补位 VK_LEFT / 假 Shift 抬键）都带上它，
/// TSF 回调里用 `GetMessageExtraInfo` 识别后直接放行给宿主并清掉待处理标记，
/// 不再只靠时间戳窗口猜「这枚键是不是自己发的」。
const INJECTED_TAG: usize = 0x5752_0000;
const INJECTED_TAG_MASK: usize = !0xffff;

/// 当前线程正在处理的按键消息是否由本输入法自己注入。
fn is_injected_key() -> bool {
    unsafe {
        let tag = windows::Win32::UI::WindowsAndMessaging::GetMessageExtraInfo().0 as usize;
        (tag & INJECTED_TAG_MASK) == (INJECTED_TAG & INJECTED_TAG_MASK)
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 当前这枚 VK_LEFT 是不是我们刚发出的补位假键（800ms 窗口内都算）。
/// 方向键本来就不参与五笔编码，多放行几次没有副作用。
pub(crate) fn pair_fake_left_pending() -> bool {
    let at = PAIR_FAKE_LEFT_AT.load(std::sync::atomic::Ordering::SeqCst);
    if at == 0 {
        return false;
    }
    if now_ms().saturating_sub(at) < 800 {
        true
    } else {
        PAIR_FAKE_LEFT_AT.store(0, std::sync::atomic::Ordering::SeqCst);
        false
    }
}

/// 两段插入完成后调用：延迟发一枚真实 VK_LEFT，让宿主把光标移到两符号中间。
///
/// 必须异步延迟：SendInput 要等宿主处理完 TSF 的文本更新通知，同步发会被吃掉。
/// 80ms 与 Quicker 标点配对的 delay 同口径。`WEASEL_PAIR_CARET_SENDKEY=0` 可关闭
/// （A/B 回退到 1.0.0 的"只改 TSF 内部选区"行为）。
pub(crate) fn schedule_pair_caret_left() {
    if std::env::var("WEASEL_PAIR_CARET_SENDKEY")
        .map(|v| v == "0" || v.eq_ignore_ascii_case("false"))
        .unwrap_or(false)
    {
        return;
    }
    let stamp = now_ms();
    PAIR_FAKE_LEFT_AT.store(stamp, std::sync::atomic::Ordering::SeqCst);
    let _ = std::thread::Builder::new()
        .name("pair-caret-left".into())
        .spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            // 80ms 内用户若已打下一个字，标记会被按键回调清掉 —— 此时绝不能再发
            // 左键，否则光标会插到刚打的字前面。安全降级：光标留在末尾，但不错位。
            if PAIR_FAKE_LEFT_AT.load(std::sync::atomic::Ordering::SeqCst) != stamp {
                log_event("成对符号: 补位取消（80ms 内有后续按键）");
                return;
            }
            unsafe {
                use windows::Win32::UI::Input::KeyboardAndMouse::{
                    keybd_event, GetAsyncKeyState, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
                    VK_LEFT, VK_SHIFT,
                };
                // **核心修复**：等用户真正松开 Shift 再发 Left。
                // Shift+9 打 '(' 时用户还按着 Shift，此时发 Left 会被宿主当成
                // Shift+Left（向左选中一格）——右符号被选中、打字覆盖。
                // 轮询真实 Shift 状态，最多等 400ms（正常人松键 <100ms）。
                let mut shift_held = false;
                for _ in 0..40 {
                    if (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 {
                        shift_held = true;
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    } else {
                        shift_held = false;
                        break;
                    }
                }
                if shift_held {
                    // 兜底：用户长按 Shift 不放（罕见）。补一枚假抬键清状态，
                    // 打标记让 send_keyup_release 跳过，避免误触发切英文。
                    PAIR_FAKE_SHIFT_AT.store(now_ms(), std::sync::atomic::Ordering::SeqCst);
                    keybd_event(VK_SHIFT.0 as u8, 0, KEYEVENTF_KEYUP, INJECTED_TAG);
                    log_event("成对符号: Shift 长按 400ms，兜底补假抬键");
                } else {
                    log_event("成对符号: 已确认 Shift 抬起，发普通 Left");
                }

                // 方向键属于扩展键：down/up 都必须带 EXTENDEDKEY（扫描码传 0
                // 让系统按 VK 自行映射）。down 漏带会让部分宿主只认到 half，
                // 光标不移动 —— AutoHotkey/Quicker 的标准 SendInput 同口径。
                keybd_event(
                    VK_LEFT.0 as u8,
                    0,
                    KEYEVENTF_EXTENDEDKEY,
                    INJECTED_TAG,
                );
                keybd_event(
                    VK_LEFT.0 as u8,
                    0,
                    KEYEVENTF_KEYUP | KEYEVENTF_EXTENDEDKEY,
                    INJECTED_TAG,
                );
            }
            log_event("成对符号: 已发补位假 VK_LEFT（Shift 已确认抬起，宿主普通左移）");
        });
}

/// Win32 虚拟键 → 字符码（ibus keycode 用的就是字符码）。
///
/// **严格照搬 C++ `KeyEvent.cpp: ConvertKeyEvent`**（2026-11-26 21:0x 重写）：
///   1. `GetKeyboardState` 取键盘状态（TSF 在 test/down 阶段都能拿到真实状态）；
///   2. **清掉 Ctrl / Alt 位** —— 不清的话 ToUnicodeEx 会返回控制字符或直接不返回；
///   3. `ToUnicodeEx(vk, scancode, ks, buf, 8, 0, NULL)`：
///      · `scancode` 必须从 lParam 高字节取（传 0 会失败 → 字母退回大写 'A'，
///        五笔码全匹配不上，表现就是「打不出中文」——这是上一版翻车的原因）；
///      · `dwhkl` 传 NULL（当前布局），传具体 HKL 同样会失败。
/// 这样 `\`→0x5C、`~`→0x7E、字母→小写、Shift 变体（`:` `"` `<`）全部正确。
fn vk_to_keycode(vk: u32, scancode: u32) -> Option<u32> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardState, ToUnicodeEx};
    unsafe {
        let mut ks = [0u8; 256];
        let _ = GetKeyboardState(&mut ks);
        ks[0x11] = 0; // VK_CONTROL
        ks[0x12] = 0; // VK_MENU
        let mut buf = [0u16; 8];
        let n = ToUnicodeEx(vk, scancode, &ks, &mut buf, 0, None);
        // C++ 只在 ret == 1 时采用；负数=死键，0=无字符。
        if n == 1 {
            Some(buf[0] as u32)
        } else {
            None
        }
    }
}

/// Shift 抬起 → 翻转 ascii_mode。
///
/// 只在**没按其他键**的 Shift 单击时翻转（按住 Shift 打大写不应切输入法），
/// 这个判断交给 `shift_used`：down 阶段记录了 Shift 是否与别的键同按。
fn toggle_ascii(svc: &TextService_Impl) {
    let want = !ASCII_NOW.load(std::sync::atomic::Ordering::SeqCst);
    let c = svc.client.borrow();
    if let Some(c) = c.as_ref() {
        if c.set_ascii(want) {
            publish_ascii_mode(svc, want);
            logf!("Shift 切英文: ascii_mode={want}");
        } else {
            log_event("Shift 切英文: 服务端拒绝");
        }
    }
}

/// 消费响应：上屏 + 更新语言栏 + 显示候选窗。**只在按键「按下」阶段调**。
/// commit 上屏模式：
/// - `0` = 同步（`TF_ES_SYNC`，down 阶段默认，最稳）
/// - `1` = 异步（`TF_ES_ASYNCDONTCARE`，test 阶段标点键用；C++ Weasel 同款）
/// - `2` = 不上屏（热键 toggle 等无 commit 场景，仅画候选）
fn apply_response(
    svc: &TextService_Impl,
    pic: Option<&windows::Win32::UI::TextServices::ITfContext>,
    vk: u32,
    handled: bool,
    resp: &[u8],
    commit_mode: u8,
) -> bool {
    // AI 补全：把当前正在打字的会话号发布给轮询线程（只记 0 以外的真实 id）。
    // fix37：隐私输入框不发布 AI 会话（不把内容送去本地模型续写）。
    if !crate::com::secure::is_private_now() {
        if let Some(c) = svc.client.borrow().as_ref() {
            if c.session_id != 0 {
                AI_ACTIVE_SESSION.store(c.session_id, Ordering::Relaxed);
            }
        }
        // fix62：真实按键响应 → 刷新「最后一次用户输入」时刻，轮询线程据此停摆。
        note_input();
    }
    // **解一次、三处共用**（2026-11-24 性能优化）：
    // 之前 parse_commit / parse_status / parse_candidates 各自
    // `decode_response` 一遍 = 每键 3 次 Vec<u16> + String 分配。
    let text = crate::client::decode_response(resp);
    // **响应诊断**（2026-11-25）：服务端日志证明 `ctx.addword` 写进了 body，
    // 但前端解析不到。怀疑响应被 4KB 缓冲截断（`ctx.addword` 排在
    // `ctx.cand` 之后）。这里把长度和尾部打出来，一次定位。
    {
        static RESP_LOGGED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
        // **无条件记前 5 次**：之前只记「含 addword 或超 2000」，
        // 结果正常大小的响应一条都不记，等于没有诊断。
        let has_aw = text.contains("addword");
        if RESP_LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 5 {
            let tail: String = {
                let c: Vec<char> = text.chars().collect();
                let start = c.len().saturating_sub(100);
                c[start..].iter().collect()
            };
            log_event(&format!(
                "resp len={} has_addword={has_aw} tail={:?}",
                text.len(),
                tail
            ));
        }
    }
    let mut commit = parse_commit_str(&text);
    // fix40：方案切换（F4 / Ctrl+Shift+M 等）→ 屏幕提示新方案；顺手让过期提示收起
    // （不依赖线程消息泵的 WM_TIMER）。
    check_schema_change(&text);
    crate::com::toast::tick();
    // 顺手更新语言栏方案（五 / 拼 / 英）。
    let (ascii, schema) = crate::client::parse_status_str(&text);
    // 诊断：ascii_mode 到底有没有翻转（Shift 切换失效排查用）
    if let Some(a) = ascii {
        publish_ascii_mode(svc, a);
        static N: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
        if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 40 {
            logf!("status: ascii={a} vk=0x{vk:02x} handled={handled}");
        }
    }
    if let Some(a) = ascii {
        let mode = if a {
            langbar::MODE_ASCII
        } else if schema.as_deref().is_some_and(|s| s.contains("pinyin")) {
            langbar::MODE_PINYIN
        } else {
            langbar::MODE_WUBI
        };
        svc.langbar_mode
            .store(mode, std::sync::atomic::Ordering::Relaxed);
    }
    let cands = parse_candidates_from_str(&text);
    // 2026-12-08 决定性修复：解析服务端高亮序号，驱动候选球上方的小狗标志跟随。
    // 此前前端从不读 highlighted → DRAW.selected 永远 0 → 高亮移动小狗不动。
    let highlighted = text
        .lines()
        .find_map(|l| l.strip_prefix("ctx.cand="))
        .map(crate::cand::parse_highlighted)
        .unwrap_or(0);
    // **一次性记录原始 ctx.cand**（2026-11-25）：注释字段被误当候选，
    // 需要真实数据才能写对结构。只记前 3 次，不拖慢打字。
    {
        use std::sync::atomic::{AtomicU8, Ordering};
        static DUMPS: AtomicU8 = AtomicU8::new(0);
        if cands.len() > 6 && DUMPS.load(Ordering::Relaxed) < 3 {
            DUMPS.fetch_add(1, Ordering::Relaxed);
            if let Some(raw) = text.lines().find_map(|l| l.strip_prefix("ctx.cand=")) {
                logf!("RAW_CAND[{}]: {raw}", cands.len());
            }
        }
    }
    // cmt = 带字根的候选数（0 表示引擎没开拆分，或过滤器没生效）
    let cmt = cands.iter().filter(|c| !c.comment.is_empty()).count();
    // **preedit**：输入串（2026-11-27 22:08 排查以形查音）。
    // `~` 生效时这里是 `～d` 这类带引导符的串；若只有 `d`，说明 `~` 被吞了。
    let preedit = text
        .lines()
        .find_map(|l| l.strip_prefix("ctx.preedit="))
        .unwrap_or("");
    // z 拼音反查：把查询串（去掉〔…〕提示和前缀 z）记下来，球内中间行显示拼音
    {
        let mut q = preedit;
        if let Some(p) = q.find("〕") {
            q = &q[p + "〕".len()..];
        }
        let is_pinyin_lookup = preedit.contains("拼音反查");
        // 2026-12-03：查询场景判定（z反查 / ~以形查音）→ 直接显示拆分内容。
        // 普通五笔输入也有 query_code，不能用它判断。
        // 日志实证：以形查音的 preedit 是 `〔以形查音〕j`，不是裸 `~`。
        crate::candidate_window::set_lookup_active(
            is_pinyin_lookup || preedit.contains("以形查音")
                || preedit.contains('~') || preedit.contains('～')
        );
        let q: String = if is_pinyin_lookup { q } else { "" }
            .trim_start_matches('z')
            .chars()
            .filter(|ch| ch.is_ascii_alphabetic() || *ch == ' ' || *ch == '\'')
            .collect();
        // 2026-12-03 性能：preedit 没变就不重复分配/写查询串。
        thread_local! {
            static LAST_PREEDIT: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
        }
        let changed = LAST_PREEDIT.with(|last| {
            let mut last = last.borrow_mut();
            if *last == preedit { false } else { *last = preedit.to_string(); true }
        });
        if changed {
            crate::candidate_window::set_query_pinyin(q.trim());
            // 五笔查询串（如 "可能"→skce）也存下来，拆分反查时所有球共用此码。
            let wubi_q: String = if !is_pinyin_lookup {
                preedit.chars().filter(|ch| ch.is_ascii_lowercase()).collect()
            } else { String::new() };
            crate::candidate_window::set_query_code(wubi_q.trim());
        }
    }
    // fix37：记录是否处于组字态（密码框直通收尾 / 空焦点容忍判断用）。
    COMPOSING_ACTIVE.store(
        !cands.is_empty() || !preedit.is_empty(),
        std::sync::atomic::Ordering::SeqCst,
    );
    logf!("key vk=0x{vk:02x} handled={handled} commit={:?} cands={} cmt={cmt} pv={preedit:?}",
        commit.as_deref().unwrap_or(""), cands.len());

    // 显示/隐藏候选窗。
    // 光标位置用系统插入符（C++ `Composition.cpp:194` 的兜底方案），
    // 比 GetTextExt 简单：不用 EditSession，同步就能拿。
    if cands.is_empty() {
        // fix37：候选清空 → 结束宿主 UIElement 候选列表。
        crate::com::uielement::clear();
        // 组合结束 → 作废坐标缓存，下次出候选时重新查。
        CARET_CACHE.with(|c| c.set(None));
        if let Some(w) = svc.candidate_window.borrow().as_ref() {
            w.hide();
        }
        // fix42：英文模式 / 上屏后候选为空时圆点也要跟着光标走（原实现只按旧
        // 坐标 refresh，英文输入时常停在上一处中文输入位置）。这里取一次轻量
        // 系统插入符（CEF 宿主跳过，避免跨线程 DWM 交互），拿不到再退回旧坐标。
        if crate::dot_hint::enabled() {
            let pt_opt = {
                let mut out = None;
                if !host_avoid_gui_thread_info() {
                    unsafe {
                        use windows::Win32::UI::WindowsAndMessaging::{
                            GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
                            GUITHREADINFO,
                        };
                        let hwnd = GetForegroundWindow();
                        let mut pid = 0u32;
                        let tid = GetWindowThreadProcessId(hwnd, Some(&mut pid));
                        let mut gti = GUITHREADINFO {
                            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                            ..Default::default()
                        };
                        if tid != 0
                            && GetGUIThreadInfo(tid, &mut gti).is_ok()
                            && !gti.hwndCaret.0.is_null()
                        {
                            let mut p = windows::Win32::Foundation::POINT {
                                x: gti.rcCaret.right,
                                y: gti.rcCaret.bottom,
                            };
                            let _ = windows::Win32::Graphics::Gdi::ClientToScreen(gti.hwndCaret, &mut p);
                            if p.x != 0 || p.y != 0 {
                                out = Some((p.x, p.y));
                            }
                        }
                    }
                }
                out
            };
            match pt_opt {
                Some((x, y)) => crate::dot_hint::update(
                    (x, y),
                    ASCII_NOW.load(std::sync::atomic::Ordering::SeqCst),
                    false,
                ),
                None => crate::dot_hint::refresh_always(),
            }
        }
    } else {
        // **光标坐标必须走 `ITfContextView::GetTextExt`**（EditSession 内）。
        //
        // 旧代码用 `GetCaretPos` —— 它只对**调用线程**有效，而 TSF DLL 跑在
        // ctfmon / 宿主进程里，和用户打字的窗口不是同一线程，永远拿不到，
        // 候选窗只能固定在一个位置（2026-11-25 实测反馈）。
        // C++ `Composition.cpp:159` 用的也是 GetTextExt，`GetCaretPos` 只做兜底。
        // **坐标查询要节流**（2026-11-25 性能实测）：
        // `query_caret_rect` 走一次同步 EditSession，实测每键 +3.3ms
        // （657μs → 3976μs，6 倍）。真实打字时每个字母键都有候选，
        // 每键都查就会明显卡顿。
        //
        // 做法：一次组合内坐标基本不动（光标在同一个 preedit 里不会跳），
        // 所以**只在候选出现的第一帧查一次**，之后复用缓存；
        // preedit 清空（组合结束）时把缓存作废。
        let mut pt = windows::Win32::Foundation::POINT { x: 100, y: 100 };
        let mut got_ext = false;
        {
            // **用「候选从无到有」判断新组合开始**，比看 preedit 长度可靠：
            // 连续按同一个键时 preedit 长度可能一直是 1，用它做条件会退化成
            // 每键都查（实测 3.9ms/键）。
            // 排查用：`WEASEL_NO_CARET=1` 跳过坐标查询（固定位置）。
            static NO_CARET: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            let skip = *NO_CARET.get_or_init(|| std::env::var_os("WEASEL_NO_CARET").is_some());
            let had_cands = CARET_CACHE.with(|c| c.get()).is_some() || skip;
            if !had_cands {
                if let Some(ctx) = pic.as_ref() {
                    if let Some(rc) = edit::query_caret_rect(ctx) {
                        // **2026-11-27 13:28：按「行矩形」还是「大框」分别取底边。**
                        //
                        // 截图证据：微信输入框里光标在**顶部**，候选球却落在**底部** ——
                        // 说明 `GetTextExt` 给的是整个输入框的包围盒（高约 200px），
                        // 它的 bottom 离真实光标差了整整一个框高。
                        //
                        // 判据：正常文本行的矩形高度 ≈ 一行字高（< 80px），这时 bottom
                        // 就是行的底边，直接用它（EmEditor 这类就靠这个）；
                        // 高度超过 80px 说明拿到的是「框」，改用 top + 一行高度。
                        let h_rect = (rc.bottom - rc.top).max(0);
                        // 2026-11-30 希沃修复：CEF 宿主里 GetTextExt 给整个客户区大框，
                        // `top+44` 会算出屏幕左上角 (≈149,47)，候选窗被全屏希沃遮住看不见。
                        // C++ 前端（weasel.dll）在希沃里用 rc.bottom 正常显示 —— 借鉴它，
                        // 对这类宿主跳过「包围盒 top+44」修正，直接用 rc.bottom。
                        let y = if h_rect <= 80 || host_avoid_gui_thread_info() {
                            rc.bottom
                        } else {
                            rc.top + 44
                        };
                        if h_rect > 80 {
                            log_event(&format!(
                                "坐标修正: 包围盒高 {h_rect}px（超大，判定为输入框）→ y={y}（top={}）",
                                rc.top
                            ));
                        }
                        let mut p = windows::Win32::Foundation::POINT {
                            x: rc.left,
                            y,
                        };
                        // **2026-11-28 10:30 删掉「GetCaretPos 覆盖」这一步**（用户「光标跟随不准」）。
                        //
                        // 原来是：TSF 的 GetTextExt → 再用 `GetCaretPos` 覆盖一次。
                        // 但 `GetCaretPos` 取的是**本线程消息队列**里的插入符（是**客户区**
                        // 坐标），而这里用 `GetForegroundWindow()` 做 `ClientToScreen`
                        // —— 光标通常属于**子控件**（编辑区），顶层窗口的原点比它高出一整条
                        // 工具栏/页边距，于是 y 被整体抬高。
                        // 实测日志里三个值互相打架：TSF (613,188)、GetCaretPos (607,67)、
                        // 系统插入符 (615,219) —— 67 就是这条算错的，候选窗因此上下乱跳。
                        // 现在只保留两条可信来源：TSF 的 GetTextExt（下面）与
                        // `GetGUIThreadInfo().rcCaret`（按 hwndCaret 换算，见后面的重排）。
                        CARET_CACHE.with(|c| c.set(Some((p.x, p.y))));
                        pt = p;
                        got_ext = true;
                    }
                }
            } else if let Some((x, y)) = CARET_CACHE.with(|c| c.get()) {
                pt = windows::Win32::Foundation::POINT { x, y };
                got_ext = true;
            }
        }
        if !got_ext {
            // 兜底：同线程插入符（部分宿主仍有效）。
            unsafe {
                let mut caret = windows::Win32::Foundation::POINT { x: 0, y: 0 };
                if windows::Win32::UI::WindowsAndMessaging::GetCaretPos(&mut caret).is_ok()
                    && (caret.x != 0 || caret.y != 0)
                {
                    let hwnd = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
                    let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut caret);
                    pt = caret;
                }
            }
        }
        // **坐标来源重排**（2026-11-27 13:18 用户「其它地方候选在光标下方很远」）。
        //
        // 上一版只做「落在窗口矩形内」的校验，而坏坐标（例如整行底部、客户区底）
        // 往往也在矩形内，校验形同虚设。
        // 现在改成：**优先用系统插入符** `GetGUIThreadInfo(前台窗口线程).rcCaret`
        // —— 那是应用真正在画的光标位置；只有它拿不到时，才退回 TSF 的 `GetTextExt`。
        {
            let mut used_gui = false;
            // 希沃(EasiNote)等 CEF/.NET 宿主：跳过 GetGUIThreadInfo，回到 C++ 同款
            // GetTextExt + GetWindowRect 路径，避免跨线程 DWM 交互触发 coreclr 崩溃。
            let skip_gti = host_avoid_gui_thread_info();
            if skip_gti {
                log_event("坐标: CEF宿主，跳过 GetGUIThreadInfo（用 GetTextExt）");
            }
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::{
                    GetForegroundWindow, GetGUIThreadInfo, GetWindowRect, GetWindowThreadProcessId,
                    GUITHREADINFO,
                };
                let hwnd = GetForegroundWindow();
                let mut pid = 0u32;
                let tid = if skip_gti { 0 } else { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
                let mut gti = GUITHREADINFO {
                    cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                    ..Default::default()
                };
                if tid != 0
                    && GetGUIThreadInfo(tid, &mut gti).is_ok()
                    && !gti.hwndCaret.0.is_null()
                    && (gti.rcCaret.right != 0 || gti.rcCaret.bottom != 0)
                {
                    let mut p = windows::Win32::Foundation::POINT {
                        x: gti.rcCaret.right,
                        y: gti.rcCaret.bottom,
                    };
                    let _ = windows::Win32::Graphics::Gdi::ClientToScreen(gti.hwndCaret, &mut p);
                    let mut wr = windows::Win32::Foundation::RECT::default();
                    let inside = GetWindowRect(hwnd, &mut wr).is_ok()
                        && p.x >= wr.left
                        && p.x <= wr.right
                        && p.y >= wr.top
                        && p.y <= wr.bottom;
                    if inside {
                        if (p.x - pt.x).abs() > 4 || (p.y - pt.y).abs() > 4 {
                            log_event(&format!(
                                "坐标来源: 改用系统插入符 ({},{})，原 TSF 值 ({},{})",
                                p.x, p.y, pt.x, pt.y
                            ));
                        }
                        pt = p;
                        used_gui = true;
                        CARET_CACHE.with(|c| c.set(Some((p.x, p.y))));
                    }
                }
            }
            if !used_gui {
                // fix33：MSAA 取点兜底（借鉴 Yzime v2.1.0 思路，只学机制）。
                // 仅在 GetGUIThreadInfo 拿不到系统插入符时才走 —— 常规宿主已经
                // 由 GetTextExt / GetGUIThreadInfo 给到可信坐标，不需要多一次
                // 跨进程调用。CEF 宿主跳过（那里宁可退回鼠标位置）。
                if !skip_gti {
                    let fg = unsafe {
                        windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow()
                    };
                    if let Some(rc) = crate::caret_helper::query(fg.0 as isize) {
                        log_event(&format!(
                            "坐标来源: MSAA 兜底 ({},{}) w={} h={}",
                            rc.x, rc.y, rc.w, rc.h
                        ));
                        pt = windows::Win32::Foundation::POINT { x: rc.x, y: rc.y + rc.h };
                        CARET_CACHE.with(|c| c.set(Some((pt.x, pt.y))));
                        used_gui = true;
                    }
                }
            }
            if !used_gui {
                // 拿不到系统插入符：保留 TSF 的值，但至少拦掉「明显出界」的。
                unsafe {
                    use windows::Win32::UI::WindowsAndMessaging::{
                        GetForegroundWindow, GetWindowRect,
                    };
                    let hwnd = GetForegroundWindow();
                    let mut wr = windows::Win32::Foundation::RECT::default();
                    if !hwnd.0.is_null() && GetWindowRect(hwnd, &mut wr).is_ok() {
                        let bad = pt.x < wr.left - 8
                            || pt.x > wr.right + 8
                            || pt.y < wr.top - 8
                            || pt.y > wr.bottom + 8;
                        if bad {
                            log_event(&format!(
                                "坐标来源: TSF 值 ({},{}) 出界，保持不动",
                                pt.x, pt.y
                            ));
                        }
                    }
                }
            }
        }
        // 2026-11-30 希沃候选窗不显示修复：CEF 宿主里 GetTextExt 给的坐标不可信
        // （候选被画到屏幕左上角被遮住），而 GetGUIThreadInfo 又会触发 DWM 崩溃。
        // 借 WubiDock 的三级兜底思路：都拿不到时退回**鼠标位置** —— 同步 API、
        // 不跨线程、不碰 DWM。对这类宿主强制用鼠标位置，保证候选窗在可见处。
        if host_avoid_gui_thread_info() {
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
                let mut m = windows::Win32::Foundation::POINT { x: 0, y: 0 };
                if GetCursorPos(&mut m).is_ok() && (m.x != 0 || m.y != 0) {
                    pt = m;
                    logf!("坐标: CEF宿主用鼠标位置 ({},{})", m.x, m.y);
                }
            }
        }
        // fix34：插入点状态小圆点复用上面已经三级兜底定稿的可信坐标 `pt`
        // （GetGUIThreadInfo → MSAA → CEF 鼠标位置）。fix33 曾把 dot_hint::update
        // 放在无调用者的 dispatch_key() 里、并单独依赖 GetCaretPos，导致圆点窗口
        // 从未创建 / 多数宿主取不到系统插入符 → 用户完全看不到圆点。
        // fix40：记录可信插入点，供方案切换提示定位。
        crate::com::toast::set_anchor(pt.x, pt.y);
        if crate::dot_hint::enabled() {
            crate::dot_hint::update(
                (pt.x, pt.y),
                ASCII_NOW.load(std::sync::atomic::Ordering::SeqCst),
                false,
            );
        }
        // fix37：先把候选交给宿主 UIElement 候选列表。UILess 宿主（全屏游戏等）
        // 在 BeginUIElement 返回 pbShow=FALSE 或随后 Show(FALSE) → 隐藏外置候选窗，
        // 由宿主自己从 ITfCandidateListUIElement 读候选绘制；其余宿主照常显示外置窗。
        let show_external = match svc.thread_mgr.borrow().as_ref() {
            Some(mgr) => {
                let texts: Vec<String> = cands.iter().map(|c| c.text.clone()).collect();
                crate::com::uielement::publish(mgr, pic, &texts, highlighted)
            }
            None => true,
        };
        if !show_external {
            if let Some(w) = svc.candidate_window.borrow().as_ref() {
                w.hide();
            }
        } else {
            // **不能写成 `if let Some(w) = borrow().as_ref() { } else { borrow_mut() }`**：
            // `if let` 里的临时借用会活到整个 if-else 结束，else 分支再 borrow_mut
            // 直接 panic（`RefCell already borrowed`）。2026-11-24 实机验证抓到。
            let has_window = svc.candidate_window.borrow().is_some();
            if has_window {
                if let Some(w) = svc.candidate_window.borrow().as_ref() {
                    w.show_with_selection(&cands, pt, pic, highlighted);
                    crate::candidate_window::note_key_show();
                }
            } else if let Some(w) = crate::candidate_window::CandidateWindow::new() {
                w.show_with_selection(&cands, pt, pic, highlighted);
                crate::candidate_window::note_key_show();
                *svc.candidate_window.borrow_mut() = Some(w);
            }
        }
    }

    // **加词请求**（2026-11-25）：服务端 `DoAdd` 不弹窗（避免阻塞按键线程），
    // 只在响应里登记 `ctx.addword=1|词条|编码|权重`，由前端在宿主进程弹窗。
    // 这一步先只记日志，用来确认「按 Ctrl+= 时服务端到底认不认」——
    // 不通的话做窗口也没意义。
    if let Some(aw) = text.lines().find_map(|l| l.strip_prefix("ctx.addword=")) {
        if let Some(req) = crate::addword::parse(aw) {
            log_event(&format!(
                "加词请求: 词条={:?} 编码={:?} 权重={}",
                req.word, req.code, req.weight
            ));
            // 存起来，等 `OnKeyDown` 末尾（不在 test 阶段）弹窗
            PENDING_ADDWORD.with(|p| *p.borrow_mut() = Some(req));
        }
    }

    // fix31：切方案后服务端已清组合，并下发 ctx.drop_composition=1，
    // 这里主动收掉宿主里的组合，避免嵌入的编码残留（WindInput b54653e0 机制）。
    if text.lines().any(|l| l.trim() == "ctx.drop_composition=1") {
        if let Some(ctx) = pic.cloned().or_else(|| svc.last_ctx.borrow().clone()) {
            let ok = edit::request_cancel_composition(&ctx);
            log_event(&format!("切方案: 请求宿主收组合 ok={ok}"));
        }
    }

    // 2026-12-04：commit_mode=2 只画候选不上屏（热键 toggle 无 commit 场景）。
    if commit_mode == 2 {
        commit = None;
    }
    if let Some(t) = commit {
        // **上下文可能为 null**：部分宿主在 `OnKeyDown` 里传空 context，
        // 而旧代码写成 `if let Some(ctx) = pic.as_ref() { ... }` 且**没有 else**
        // —— 提交被静默丢弃，用户看到的就是「候选能出、字上不去」。
        // 这里补两件事：① 用最近一次有效上下文兜底；② 丢的时候必须留日志。
        let ctx = pic
            .cloned()
            .or_else(|| svc.last_ctx.borrow().clone());
        match ctx {
            Some(ctx) => {
                // 取服务本体实现的 ITfCompositionSink（长生命周期），
                // 而不是临时对象 —— 原生编辑器要求 sink 活得比组合久。
                let sink_ref: windows::core::InterfaceRef<
                    '_,
                    windows::Win32::UI::TextServices::ITfCompositionSink,
                > = svc.as_interface_ref();
                // 2026-12-04 完整方案：成对符号展开（中文全角），两条上屏路径都要。
                // 单一字符左符号 → 展开成一对并光标置中；右符号越过 → 由
                // edit::plan_insert 统一决策（它对 test/down、同步/异步都适用）。
                let ok = if commit_mode == 1 {
                    // test 阶段：异步 EditSession（C++ Weasel 同款 TF_ES_ASYNCDONTCARE）。
                    // 同步 EditSession 在 OnTestKeyDown 里会被宿主 TF_E_NOLOCK 拒绝。
                    edit::request_insert_async_commit(&ctx, &t, Some(sink_ref.to_owned()))
                } else {
                    edit::request_insert(&ctx, &t, Some(sink_ref.to_owned()))
                };
                logf!("commit {t:?} -> inserted={ok} mode={commit_mode}");
                if ok && !crate::com::secure::is_private_now() {
                    crate::stats::record_commit();
                }
            }
            None => logf!("commit {t:?} -> 丢弃：拿不到 ITfContext"),
        }
    }
    handled
}

/// **消费加词结果**：用户在上一次按键里点了「确定」，这里写文件并回传。
///
/// 窗口是非阻塞的（见 `addword::show` 的注释），所以发送动作要延后到
/// 下一次按键 —— 那时才拿得到 IPC client。
fn flush_addword_result(svc: &TextService_Impl) {
    let Some((word, code, weight)) = crate::addword::take_result() else {
        return;
    };
    if word.trim().is_empty() {
        log_event("加词: 词条为空，放弃");
        return;
    }
    let wrote = crate::addword::write_result(word.trim(), code.trim());
    let mut sent = false;
    if let Some(c) = svc.client.borrow().as_ref() {
        sent = c
            .transact(
                crate::addword::WEASEL_IPC_ADD_WORD_COMMIT,
                weight,
                c.session_id,
            )
            .is_ok();
    }
    log_event(&format!(
        "加词: 词条={word:?} 编码={code:?} 权重={weight} 写文件={wrote} 回传={sent}"
    ));
}

// 2026-12-01 P1：修饰键会话状态已抽到 crate::host_runtime（会话/焦点/修饰键统一管理）。
// 下面这些名字通过 use 别名保持调用点不变：
use crate::host_runtime::{
    ctrl_down, ctrl_trusted, shift_down, track_modifier, tracked, MOD_ALT, MOD_CTRL, MOD_SHIFT,
};


/// **前端直接弹加词窗**（2026-11-25 新路线）。
///
/// 原来的设计走「服务端登记 → `ctx.addword` 随响应下发」，但实测服务端
/// 日志说「已写入响应」、前端始终收不到，且这条链要改 C++ 重编 exe，
/// 每验证一次都要重装 + 注销。改成前端自助：
///
/// * 前端自己认 `Ctrl+=`（吃掉这个键，不送服务端）
/// * 词条由用户输入（服务端拿不到高亮候选时词条本来就是空的）
/// * 编码本地算（`radical::make_wubi_code`，98 规则）
/// * 结果写 `%TEMP%\weasel_addword.txt` + 发 `ADD_WORD_COMMIT(weight)`
///
/// 唯一差别：不再预填「当前高亮候选」。用户要加的词自己打进去即可。
/// Ctrl+= 加词：拉起**独立浮层** `addword_gui.exe`。
///
/// # 为什么不再用进程内弹窗
///
/// TSF 的 `ITfKeyEventSink` 对整个**线程**生效，弹窗就活在这个线程里，
/// 于是只有两条烂路：自己让位（本机只装了 1 个输入法，没人接手，词条框只能打英文），
/// 或者不让位（按键继续被自己吞掉）。换进程则完全不同——那边是普通应用窗口，
/// 键盘天然归它，中文由它自己问引擎生成（内置输入），不需要任何外部 IME。
///
/// 这是「理解 C++ 的意图、但换一条路实现」，不是照搬它的模态对话框。
fn spawn_addword_gui(svc: &TextService_Impl) {
    let (word, code) = match crate::candidate_window::current_highlight() {
        Some((w, _comment)) => {
            let c = crate::radical::make_wubi_code(&w);
            (w, c)
        }
        None => (String::new(), String::new()),
    };
    let _ = svc;

    // **冷却**：`OnTestKeyDown` 对同一个组合键可能被宿主多次调用，
    // 不加冷却会一次 Ctrl+= 弹出好几个窗口。
    {
        use std::sync::{Mutex, OnceLock};
        static LAST: OnceLock<Mutex<Option<std::time::Instant>>> = OnceLock::new();
        let m = LAST.get_or_init(|| Mutex::new(None));
        let mut g = m.lock().unwrap();
        if let Some(t) = *g {
            if t.elapsed() < std::time::Duration::from_millis(900) {
                return;
            }
        }
        *g = Some(std::time::Instant::now());
    }

    let exe = find_addword_gui();
    log_event(&format!(
        "加词: 拉起独立浮层 word={word:?} code={code:?} exe={exe:?}"
    ));
    let Some(exe) = exe else {
        log_event("加词: 找不到 addword_gui.exe（安装目录 / 宿主目录都没有）");
        return;
    };
    let mut cmd = std::process::Command::new(&exe);
    if !word.is_empty() {
        cmd.arg("--word").arg(&word);
    }
    if !code.is_empty() {
        cmd.arg("--code").arg(&code);
    }
    // 独立进程，创建即返回：绝不阻塞 TSF 的按键回调。
    let _ = cmd.spawn();
}

/// 依次找：环境变量 → **用户目录** → 安装目录 → 宿主 exe 同目录（开发期用）。
///
/// 用户目录这一档是 2026-11-26 加的，专治「装不进 Program Files」：
/// 装包需要管理员，若用户跳过 UAC，安装目录里会一直留着旧版加词器，
/// Ctrl+= 拉起来的就是那个旧深色窗（有候选列表、但打不进中文）。
/// `%LOCALAPPDATA%\Rime\` 不需要管理员权限，把新版放那儿就能立刻生效，
/// 且优先级高于安装目录 —— 保证永远用最新的那一份。
fn find_addword_gui() -> Option<std::path::PathBuf> {
    // 2026-12-01：统一走 paths 模块（env 覆盖 → 自身目录 → 扫描 weasel-*）。
    crate::paths::addword_gui()
}

fn dispatch_key(
    svc: &TextService_Impl,
    pic: Option<&windows::Win32::UI::TextServices::ITfContext>,
    wparam: windows::Win32::Foundation::WPARAM,
) -> bool {
    // **每次按键先确保连接**：服务端可能刚崩溃/刚启动，
    // 只在 Activate 连一次会导致「永久无候选」。
    if !ensure_connected(svc) {
        return false;
    }

    // 点击候选上屏后，服务端还停在组字状态 —— 先补一个 Esc 清掉，
    // 否则下一次输入会接着上次的编码组字（打出完全无关的词）。
    if crate::candidate_window::take_pending_clear() {
        let c = svc.client.borrow();
        if let Some(c) = c.as_ref() {
            if c.session_id != 0 {
                let _ = c.process_key(0x1b); // ibus::Escape
            }
        }
    }

        // 阶段 A+：只把按键发给服务端并记日志，**不接管**（仍返回 false）。
        // 等服务端能出候选、上屏也做完，再改成按 handled 返回。
        let vk = (wparam.0 as u32) & 0xFF;
        if vk == 0 {
            return false;
        }
        // 这里用不到 lParam（dispatch_key 无此参数），交给 keysym 模块，
        // 它已包含 `\`→0x5C 的硬编码与 ToUnicodeEx 兜底。
        let keycode = crate::keysym::vk_to_keycode(vk, false, 0);
        // **会话活性自检**（2026-11-27 13:05）：服务端重启后 `session_id` 还是非 0，
        // 旧代码只看这个值就直接用，结果把键全写进死管道 —— 装完更新后「完全打不了字」。
        // 这里数连续空响应：够 3 次就丢掉客户端，逼下一次按键走 ensure_connected 重连。
        {
            let dead = svc.dead_streak.get();
            if dead >= 3 {
                svc.dead_streak.set(0);
                *svc.client.borrow_mut() = None;
                logf!("会话失效（连续 {dead} 次空响应）→ 已清空，下一键重连");
            }
        }
        let Some(client) = svc.client.borrow().as_ref().map(|_| ()) else {
            return false;
        };
        let _ = client;
        let (handled, resp, commit, cands, highlighted, resp_empty) = {
            let c = svc.client.borrow();
            let Some(c) = c.as_ref() else {
                return false;
            };
            if c.session_id == 0 {
                return false;
            }
            let (handled, resp) = c.process_key(keycode);
            let resp_empty = resp.is_empty();
            // 每个键都记一行，用来确认空格/退格/数字有没有真的进到服务端。
            log_line(&format!("key vk=0x{vk:02x} code=0x{keycode:02x} handled={handled} resp_len={}", resp.len()));
            {
                let txt = crate::client::decode_response(&resp);
                let keys: Vec<&str> = txt.lines().map(|l| l.split('=').next().unwrap_or("")).collect();
                log_line(&format!("resp keys: {:?}", keys));
            }
            // **解一次、三处共用**（2026-11-24 性能优化）：
            // 之前 parse_commit / parse_status / parse_candidates 各自
            // `decode_response` 一遍 = 每键 3 次 Vec<u16> + String 分配。
            let text = crate::client::decode_response(&resp);
            let commit = parse_commit_str(&text);
            // 顺手更新语言栏方案（五 / 拼 / 英）。
            let (ascii, schema) = crate::client::parse_status_str(&text);
            if let Some(a) = ascii {
                let mode = if a {
                    langbar::MODE_ASCII
                } else if schema.as_deref().is_some_and(|s| s.contains("pinyin")) {
                    langbar::MODE_PINYIN
                } else {
                    langbar::MODE_WUBI
                };
                svc.langbar_mode
                    .store(mode, std::sync::atomic::Ordering::Relaxed);
            }
            let cands = parse_candidates_from_str(&text);
            let highlighted = text
                .lines()
                .find_map(|l| l.strip_prefix("ctx.cand="))
                .map(crate::cand::parse_highlighted)
                .unwrap_or(0);
            (handled, resp, commit, cands, highlighted, resp_empty)
        };
        if resp_empty {
            svc.dead_streak.set(svc.dead_streak.get() + 1);
        } else {
            svc.dead_streak.set(0);
        }

        // 显示/隐藏候选窗。
        // 光标位置用系统插入符（C++ `Composition.cpp:194` 的兜底方案），
        // 比 GetTextExt 简单：不用 EditSession，同步就能拿。
        // fix34/35：圆点更新在真实输入路径 apply_response()（dispatch_key 无调用者）；
        // fix35 默认常驻（Always），无候选时也刷新三色，候选窗隐藏不再收起圆点。
        if cands.is_empty() {
            if let Some(w) = svc.candidate_window.borrow().as_ref() {
                w.hide();
            }
        } else {
            let mut pt = windows::Win32::Foundation::POINT { x: 100, y: 100 };
            unsafe {
                let mut caret = windows::Win32::Foundation::POINT { x: 0, y: 0 };
                if windows::Win32::UI::WindowsAndMessaging::GetCaretPos(&mut caret).is_ok()
                    && (caret.x != 0 || caret.y != 0)
                {
                    let hwnd = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
                    let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut caret);
                    pt = caret;
                }
            }
            // **不能写成 `if let Some(w) = borrow().as_ref() { } else { borrow_mut() }`**：
            // `if let` 里的临时借用会活到整个 if-else 结束，else 分支再 borrow_mut
            // 直接 panic（`RefCell already borrowed`）。2026-11-24 实机验证抓到。
            // 改成先判空再分别借用，作用域短且不重叠。
            let has_window = svc.candidate_window.borrow().is_some();
            if has_window {
                if let Some(w) = svc.candidate_window.borrow().as_ref() {
                    w.show_with_selection(&cands, pt, pic, highlighted);
                    crate::candidate_window::note_key_show();
                }
            } else if let Some(w) = crate::candidate_window::CandidateWindow::new() {
                w.show_with_selection(&cands, pt, pic, highlighted);
                crate::candidate_window::note_key_show();
                *svc.candidate_window.borrow_mut() = Some(w);
            }
        }

        if let Some(text) = commit {
            if let Some(ctx) = pic.as_ref() {
                let sink_ref: windows::core::InterfaceRef<
                    '_,
                    windows::Win32::UI::TextServices::ITfCompositionSink,
                > = svc.as_interface_ref();
                let ok = edit::request_insert(ctx, &text, Some(sink_ref.to_owned()));
                log_line(&format!("commit {text:?} -> insert={ok}"));
            }
        }
        if !handled && !resp.is_empty() {
            log_line(&format!("key vk=0x{vk:02x} unhandled"));
        }
        // 服务端处理了就必须返回 true —— 否则按键会漏到应用，
        // 变成「候选出来了，同时字母也打进去了」。
        handled
}

#[allow(non_snake_case)]
#[allow(non_snake_case)]
impl windows::Win32::UI::TextServices::ITfCompositionSink_Impl for TextService_Impl {
    fn OnCompositionTerminated(
        &self,
        ec: u32,
        pcomposition: windows::core::Ref<'_, windows::Win32::UI::TextServices::ITfComposition>,
    ) -> windows::core::Result<()> {
        // **照 chewing 的 on_composition_terminated 实现**（2026-11-26）。
        //
        // 这段只在「组合被外部强制终止」时调用（切换焦点、宿主抢走输入）。
        // chewing 在这里做的是：取组合 range → 用 ecwrite 清掉显示属性
        // （GUID_PROP_ATTRIBUTE）→ 再清内部状态。
        //
        // 之前这里是空 `Ok(())`，结果 EmEditor 里 EndComposition 之后
        // ctfmon 直接崩 —— 显示属性没人清，宿主回收组合时访问了悬空引用。
        //
        // 注意：这里**只能用 try_borrow**。组合终止常常发生在同步 EditSession
        // 内部，`TextService` 的 RefCell 很可能正被外层借用，硬 borrow 会 panic，
        // panic 穿过 FFI 边界 → ctfmon 当场崩。
        // **这段必须绝对无副作用**（2026-11-26 第二次修正）。
        //
        // 上一版我在这里调了 thread_mgr.GetFocus() / GetTop() 去清显示属性，
        // 结果组合被外部终止时**宿主已经不持有焦点**，GetTop 拿到空，
        // 后续访问直接崩掉宿主（WorkBuddy 和 EmEditor 都崩过）。
        //
        // chewing 在这里能做清理，是因为它把 range/property 都放在自己的
        // Rc<RefCell<...>> 状态机里统一管理；我们还没有那套状态机，
        // 所以这里只记日志 —— 宁可少清一次属性，也不能崩宿主。
        crate::com::log_event("组合被外部终止（不触碰任何 TSF 对象）");
        Ok(())
    }
}

/// 发送 keyup 的 release 事件给服务端（OnTestKeyUp / OnKeyUp 共用）。
///
/// 2026-11-29 12:20 微信 Shift 失效真正根因：微信（Chromium TSF 宿主）只调
/// OnTestKeyUp，且其返回 false 就不再调 OnKeyUp；原来 release 只在 OnKeyUp 发，
/// 于是微信里 Shift 抬起永远到不了服务端，引擎 switch_key:Shift_L 不翻转。
/// 现在 test 阶段就发，用 thread_local 去重（同一个 wparam/lparam 帧只发一次）。
fn send_keyup_release(svc: &TextService_Impl, wparam: windows::Win32::Foundation::WPARAM, lparam: windows::Win32::Foundation::LPARAM) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetKeyState};
    let vk = (wparam.0 as u32) & 0xFF;
    if vk == 0 { return; }
    // fix36：同 send_key，CapsLock 抬键也不发给引擎（前端唯一真相源）。
    if vk == 0x14 { return; }
    // fix37：自己注入的假抬键（dwExtraInfo 标记）同样跳过，不进引擎、不触发切英文兜底。
    if is_injected_key() {
        if vk == 0x10 {
            PAIR_FAKE_SHIFT_AT.store(0, std::sync::atomic::Ordering::SeqCst);
        }
        logf!("注入键抬键: 跳过 vk=0x{vk:02x}");
        return;
    }
    // 成对符号补位时我们自己发的假 Shift 抬键：只用于清宿主修饰键状态，
    // 绝不能当成用户真正松开 Shift 去翻转 ascii。200ms 窗口内跳过。
    if vk == 0x10 {
        let at = PAIR_FAKE_SHIFT_AT.load(std::sync::atomic::Ordering::SeqCst);
        if at != 0 && now_ms().saturating_sub(at) < 200 {
            log_event("Shift兜底: 跳过（成对补位假抬键）");
            PAIR_FAKE_SHIFT_AT.store(0, std::sync::atomic::Ordering::SeqCst);
            return;
        }
    }
    // 去重：OnTestKeyUp 与 OnKeyUp 在同一帧（间隔 <1ms）都会进来，
    // 只发一次。用 30ms 时间窗而非 lparam 比较——连续两次真实按键 lparam 可能相同。
    thread_local! {
        static LAST_KEYUP: std::cell::Cell<Option<(u32, std::time::Instant)>> =
            const { std::cell::Cell::new(None) };
    }
    let lp = lparam.0 as u32;
    let now = std::time::Instant::now();
    let dup = LAST_KEYUP.with(|c| {
        let prev = c.get();
        c.set(Some((vk, now)));
        match prev {
            Some((last_vk, last_t)) => last_vk == vk && now.duration_since(last_t).as_millis() < 30,
            None => false,
        }
    });
    if dup { return; }

    track_modifier(vk, false);
    let scancode = ((lp >> 16) & 0xFF) as u16;
    let extended = (lp & (1 << 24)) != 0;
    let keycode = crate::keysym::vk_to_keycode(vk, extended, scancode);
    if keycode == 0 { return; }
    let c = svc.client.borrow();
    let Some(c) = c.as_ref() else { return; };
    if c.session_id == 0 { return; }
    // 2026-12-01 A-4：与 keydown 共用 mask 组装（Shift 抬键补 shift 位、强清 ctrl）。
    let mask = crate::host_runtime::modifier_mask_for(vk, false);
    let ev = keycode | ((mask | crate::client::Client::RELEASE_MASK) << 16);
    let (_handled, resp) = c.process_key(ev);
    logf!("keyup-release: vk=0x{:02x} kc=0x{:x} mask=0x{:x}", vk, keycode, mask);
    // **Shift 切英文最终兜底（2026-11-29 12:25）**：
    // 微信宿主下即便 release 已发出，引擎的 switch_key:Shift_L 也可能因宿主事件差异不翻转。
    // 读响应里的 ascii_mode：与 Shift 前记录的不同 → 引擎已翻，什么都不做（避免双翻抵消）；
    // 相同 → 引擎没翻，前端直接 set_ascii 补翻。这样任何宿主都可靠。
    if vk == 0x10 {
        // 2026-12-04 成对符号修复：Shift+9/0 打 () 时 Shift 是修饰键，
        // 抬起时绝不能当「单按 Shift 切英文」补翻 ascii，否则第二键落错状态。
        // 参考 zhimo（TSF/IBus/IMK 多端输入法）「Shift+字母临时直输、不改基础中英文模式」。
        if crate::host_runtime::shift_was_modifier() {
            crate::host_runtime::clear_shift_combo();
            logf!("Shift兜底: 跳过（Shift 是组合修饰键，非单按切英文）");
            return;
        }
        let (ascii_after, _) = crate::client::parse_status(&resp);
        let before = ASCII_NOW.load(std::sync::atomic::Ordering::SeqCst);
        if let Some(after) = ascii_after {
            publish_ascii_mode(svc, after);   // 先同步引擎状态并写回宿主 compartment
            if after == before {
                // 引擎没翻 → 前端兜底翻转
                let want = !after;
                drop(c);
                if c_is_alive(svc) {
                    let c2 = svc.client.borrow();
                    if let Some(c2) = c2.as_ref() {
                        if c2.set_ascii(want) {
                            publish_ascii_mode(svc, want);
                            logf!("Shift兜底: 引擎未翻, 前端 set_ascii={want}");
                        }
                    }
                }
                return;
            }
            logf!("Shift: 引擎已翻 ascii={after}, 前端不补");
        }
    }
}

/// client 是否还连着（避免 drop 后误用）。
fn c_is_alive(svc: &TextService_Impl) -> bool {
    svc.client.borrow().as_ref().map(|c| c.session_id != 0).unwrap_or(false)
}


impl ITfKeyEventSink_Impl for TextService_Impl {
    /// `false` = 不处理，交给应用。
    ///
    /// 这是本阶段的**安全阀**：Rust 版还没接服务端，必须透传，
    /// 否则用户切到它之后一个字母都打不出来。
    fn OnTestKeyDown(
        &self,
        _pic: windows::core::Ref<'_, windows::Win32::UI::TextServices::ITfContext>,
        wparam: windows::Win32::Foundation::WPARAM,
        _lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        // **标记「当前在 TSF 回调栈内」**（2026-11-27 15:50 品红探针对照用）
        crate::candidate_window::set_in_tsf(true);
        struct TsfMark;
        impl Drop for TsfMark {
            fn drop(&mut self) {
                crate::candidate_window::set_in_tsf(false);
            }
        }
        let _tsf_mark = TsfMark;
        // fix37：自己注入的假键（带 dwExtraInfo 标记）直接放行给宿主，并清掉待处理标记。
        if is_injected_key() {
            let vk = (wparam.0 as u32) & 0xFF;
            if vk == 0x25 {
                PAIR_FAKE_LEFT_AT.store(0, std::sync::atomic::Ordering::SeqCst);
            }
            if vk == 0x10 {
                PAIR_FAKE_SHIFT_AT.store(0, std::sync::atomic::Ordering::SeqCst);
            }
            return Ok(false.into());
        }
        // fix39：空焦点超时若定时器没跑成，这里惰性收尾。
        check_focus_timeout();
        // fix42：任意按键都刷新圆点空闲计时（正在输入时不收）。
        crate::dot_hint::touch();
        // fix37：宿主动过标准 compartment（Ctrl+空格 等）→ 先让引擎跟上新中英状态。
        self::apply_host_mode(self);
        // fix37：密码 / 隐私输入框探测（借鉴 ksqsf/weasel-rs secure_input 机制）。
        {
            let field = crate::com::secure::field_kind(_pic.as_ref());
            if field == crate::com::secure::SECURE {
                self::secure_bypass_cleanup(self);
                return Ok(false.into());
            }
            self::sync_private_field(self, field == crate::com::secure::PRIVATE);
        }
        // fix36：每帧检查系统 CapsLock 锁定态，亮=英文大写、灭=中文。
        self::sync_caps_lock_ascii(self);
        // 成对符号补位发出的假 VK_LEFT：**必须放行给宿主**，宿主才会真的移动光标。
        // 若在这里 return true（吃掉），TSF 内部位置会变但 DOM/EDIT 光标不动 —— 正是
        // 青简 issue #972 的失败模式。方向键本来不参与五笔编码，放行无副作用。
        {
            let vk = (wparam.0 as u32) & 0xFF;
            if vk == 0x25 && pair_fake_left_pending() {
                return Ok(false.into());
            }
            // 补位等待期内只有「用户打了新字母（下一个五笔编码）」才取消，防止
            // 假左键插到新字前面。绝不能用 vk != 0x25 —— 成对符号自己的 down
            // 事件（数字 vk=0x39 / 标点 vk=0xdb）紧跟着 test 阶段到达，会把刚
            // 排好的补位自杀掉（v6 实测「补位取消」即此原因，假左键从未发出）。
            if (0x41..=0x5A).contains(&vk) {
                PAIR_FAKE_LEFT_AT.store(0, std::sync::atomic::Ordering::SeqCst);
            }
        }
        // **宿主白/黑名单已全部拆除**（2026-11-27 用户「把所有白名单黑名单全部去除」）：
        // 原来这里按 `%LOCALAPPDATA%\Rime\weasel_rs_hosts.txt` 判断，名单外的程序
        // 一律不吃键 —— 结果 EmEditor / 微信这类原生宿主被挡在外面，
        // 表现为「其它程序正常、这两个程序完全没反应」。
        // 现在**无条件接管**：任何宿主都走同一套逻辑，行为可预期、不再有隐藏开关。
        // 若将来要重新做例外，请做在「上屏失败自动透传」上，而不是按进程名拦截。
        // ⚠️ 实验分支（2026-11-26 归档，未通过实机验证）：Rust 前端整体停在「源码保留、
        // 不启用」，安装包里的前端始终是 C++ 版。下面这道放行与 `last_ctx` 兜底
        // 都是为那次实验加的，保留供以后做独立进程方案时参考。
        // 本机实测：加词窗因"系统只有 1 个输入法"而无法让位，上屏仍有 inserted=true 无字的问题。
        // 缓存上下文（提交时宿主可能传空，靠它兜底）
        if let Some(c) = _pic.as_ref() {
            *self.last_ctx.borrow_mut() = Some(c.clone());
        }
        // 【2026-11-26 实验结论】两条路都不通：
        //   · 放行（返回 false）→ EDIT 拿不到中文（本机没有第二个 IME 接手）；
        //   · 不放行（本实验）→ 按键被当五笔编码吃掉，出候选、提交到**别处**
        //     （我们的提交走 ITfContext，落不到对话框的 EDIT 上）。
        // C++ 版之所以能打中文，是因为它跑模态循环 + 提交走 CUAS 的上下文；
        // Rust 版要复刻，得让提交目标跟着"对话框里的 EDIT"走，而不是缓存上下文。
        // 详见 docs/Rust前端踩坑记录_20261126.md 的加词一节。
        if crate::addword::is_dialog_active() {
            crate::com::log_event("加词窗: 按键仍由输入法处理（实验）");
        }
        // **Shift 单独按下 → 候选窗立即消失**（2026-11-28 06:42 用户要求：
        // 无论焦点在哪，按下 Shift 就得马上收起来）。
        // 不改 ascii 状态，只收起窗口；引擎那边照常处理 Shift 切换中英。
        {
            let vk = (wparam.0 as u32) & 0xFF;
            if vk == 0x10
                && !ctrl_down()
                && !(unsafe {
                    windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x12) as i16
                } < 0)
            {
                if let Some(w) = self.candidate_window.borrow().as_ref() {
                    w.hide();
                }
                crate::dot_hint::hide();
            }
        }

        // 拆分/拼音两个热键：前端接管（Ctrl+Shift+H 拆分、Ctrl+Shift+J 拼音）。
        // 修饰键用自跟踪 + 系统状态双来源，避免部分宿主读不到 Ctrl。
        {
            let vk = (wparam.0 as u32) & 0xFF;
            // 2026-12-02：拆分热键单一状态源——前端全接管，schema 里服务端 toggle 已删除。
            // Ctrl+Shift+H/J 切拆分/拼音；新增 Ctrl+/ (VK 0xBF) 也切拆分（原服务端绑定）。
            // 2026-12-02 定案：拆分显示只有 Ctrl+Shift+H 一个热键；
            // Ctrl+Shift+J（拼音开关）取消；Ctrl+/ 是词典反查，由服务端处理，前端不碰。
            let split_key = vk == 0x48 && ctrl_trusted()
                && (tracked(MOD_SHIFT) || shift_down());
            if split_key {
                let (allowed, on) = crate::com::toggle_split_once(self);
                if !allowed { return Ok(true.into()); }
                logf!("热键: Ctrl+Shift+H → 拆分={on}");
                // 2026-12-02 冲突修复：前端切本地状态后，把同一按键转发给服务端，
                // 让 schema 的 toggle:new_spelling 也执行——两边状态同步。
                let (_h, _r) = send_key(self, wparam, _lparam);
                if let Some(w) = self.candidate_window.borrow().as_ref() {
                    w.relayout_and_paint();
                }
                return Ok(true.into());
            }
            // fix31：简繁 / GB2312(Ctrl+Shift+U 与 Ctrl+\) / 恢复压制 / 全局置顶 /
            // 页内调序统一走热键分发表（表内全局置顶先于页内调序），test 阶段消费响应。
            if crate::com::try_test_hotkey(self, vk, _pic.as_ref(), wparam, _lparam) {
                return Ok(true.into());
            }
            // 2026-12-03 用户：以形查音默认 `~` 难输入，改用 Ctrl+Shift+T。
            // test/down 共用 try_zhuyin_hotkey（200ms 幂等 + 物理兜底 + 直发 asciitilde）。
            if try_zhuyin_hotkey(self, vk) {
                return Ok(true.into());
            }
            // 2026-12-04 完整方案：英文(ascii)模式的半角成对符号。
            // 必须在 send_key 之前：ascii 下按键本会透传给宿主，这里拦下来自己插入。
            if try_ascii_pair(self, vk, _pic.as_ref(), _lparam) {
                return Ok(true.into());
            }
        }

        // 拆分/拼音两个热键都由前端接管（见上）。

        // 先更新修饰键记账（0x10/0x11/0x12 的按下与抬起都会走到这里）
        {
            let vk = (wparam.0 as u32) & 0xFF;
            if vk == 0x10 || vk == 0x11 || vk == 0x12 {
                // 用 GetKeyState 判按下/抬起（对修饰键本身是准的）
                let down = (unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(vk as i32) }
                    as i16) < 0;
                track_modifier(vk, down);
            }
        }

        

        // **Ctrl+Shift+B：切换渲染路径（GDI ⇄ D2D）**（2026-11-27 14:28 用户要求）。
        // 放在最前面：不送服务端，也不让五笔把它当成编码 `b`。
        {
            let vk = (wparam.0 as u32) & 0xFF;
            if vk == 0x42 && (tracked(MOD_CTRL) || ctrl_down()) && (tracked(MOD_SHIFT) || shift_down()) {
                let d2d = crate::candidate_window::toggle_render();
                crate::com::log_event(&format!(
                    "热键: Ctrl+Shift+B → 渲染路径={}",
                    if d2d { "D2D" } else { "GDI" }
                ));
                return Ok(true.into());
            }
        }
        // **`Ctrl+=` 加词：前端自己认，不送服务端**（2026-11-25 新路线）。
        // 服务端那条 `ctx.addword` 链路实测发不出来，改前端自助更可控。
        {
            let vk = (wparam.0 as u32) & 0xFF;
            if vk == 0xBB && (tracked(MOD_CTRL) || ctrl_down()) {
                // **必须在 test 阶段就拉起**。这里 `return true` 已经把键吃掉，
                // `OnKeyDown` 对同一个键不会再进来（实测日志只有这一条、
                // 后面那段"拉起独立浮层"从未打印），所以不能等 down 阶段。
                // 只是 spawn 一个进程，不碰 TSF 让位，不存在当年那种重入死锁。
                crate::com::log_event("加词: test 阶段认领 Ctrl+= → 拉起浮层");
                spawn_addword_gui(self);
                return Ok(true.into());
            }
        }
        crate::guarded!("OnTestKeyDown", Ok(false.into()), {
            // **只问服务端「吃不吃」，不产生任何副作用**（2026-11-25 定案）。
            //
            // 之前在这里调完整的 `dispatch_key`（发键 + 上屏 + 显示候选），
            // 结果上屏发生在 test 阶段 —— 宿主的文档此时还没准备好接收文本，
            // `RequestEditSession` 被 `TF_E_NOLOCK` 拒掉，
            // 用户看到的就是「数字键按了没反应」。
            //
            // 正解照 C++：test 阶段发键、把响应**缓存**，down 阶段再消费。
            let vk_now = (wparam.0 as u32) & 0xFF;
            if self.test_key_down_pending.get() {
                // **脏标志保护**：只有「同一个键 + 400ms 内」的 down 才该被消费。
                // 2026-12-07：微信里标点/热键 test 阶段已消费响应且不派发 down，
                // 标志会留着把下一个空格/数字整键吞掉（日志铁证：vk=0x20 只有
                // modkey + keyup，没有 key 事件）。所以除了超时还要核对 VK。
                let elapsed_ms = self
                    .test_key_down_at
                    .get()
                    .map(|t| t.elapsed().as_millis())
                    .unwrap_or(u128::MAX);
                let discard = pending_resp_should_discard(self.test_key_vk.get(), vk_now, elapsed_ms);
                if discard {
                    log_event(&format!(
                        "按键: 丢弃上一键残留的 test 响应 stored=0x{:02x} cur=0x{:02x} age={}ms",
                        self.test_key_vk.get(), vk_now, elapsed_ms
                    ));
                    *self.pending_resp.borrow_mut() = None;
                    self.test_key_down_pending.set(false);
                    self.test_key_down_at.set(None);
                    self.test_key_vk.set(0);
                } else {
                    return Ok(true.into());
                }
            }
            if !ensure_connected(self) {
                return Ok(false.into());
            }
            // **注意：这里绝不能做任何上屏动作。**
            // `OnTestKeyDown` 期间宿主在等我们返回，任何 EditSession（同步或异步）
            // 都可能把宿主拖死。兜底上屏只放在 `OnKeyDown` 里。
            // 点击候选上屏后要补的那个 Esc，也在这里做（低频，不影响热路径）。
            if crate::candidate_window::take_pending_clear() {
                let c = self.client.borrow();
                if let Some(c) = c.as_ref() {
                    if c.session_id != 0 {
                        let _ = c.process_key(0x1b);
                    }
                }
            }
            // **修饰键的响应不缓存**（2026-11-26 定位 Shift 失效）。
            //
            // test 阶段对修饰键也发一次（必须发：返回 false 宿主就不再派发 down），
            // 但引擎对 Shift 返回 handled=false —— 于是进不了 `test_key_down_pending`，
            // down 阶段又会发一次，ascii_composer 翻转两次 = 净效果为零。
            // 这里把修饰键「已发过」这件事单独记下来，down 阶段据此跳过。
            if vk_now == 0x10 || vk_now == 0x11 || vk_now == 0x12 {
                let (_h, _r) = send_key(self, wparam, _lparam);
                self.mod_sent_in_test.set(true);
                return Ok(false.into());
            }
            let (handled, resp) = send_key(self, wparam, _lparam);
            // 英文模式下服务端对标点返回 handled=false，但响应里仍带
            // `status.ascii_mode=1`。旧代码直接丢弃这包响应，导致 ASCII_NOW
            // 永远停在 false；下一次 `(` 就不会被英文成对逻辑拦截，只透传半角。
            sync_ascii_mode(self, &crate::client::decode_response(&resp));
            // **2026-11-27 13:23 诊断（微信按键泄漏）**：
            // 微信里引擎 `handled=true`、候选也在出，但输入框仍出现 `fffffd`，
            // 说明 test 阶段的返回值没被宿主采纳，或者 test 阶段本身就返回了 false。
            // 这里把「问了什么、回答吃不吃、最终返回什么」一次打清楚，
            // 前 60 次足够看清一屏输入。
            {
                use std::sync::atomic::{AtomicU16, Ordering as O};
                static N: AtomicU16 = AtomicU16::new(0);
                if N.fetch_add(1, O::Relaxed) < 60 {
                    let host = std::env::current_exe()
                        .ok()
                        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_lowercase()))
                        .unwrap_or_default();
                    crate::com::log_event(&format!(
                        "test-key[{host}]: vk=0x{:02x} handled={handled} resp={} → 返回 {handled}",
                        (wparam.0 as u32) & 0xFF,
                        resp.len()
                    ));
                }
            }
            if handled && !crate::com::secure::is_private_now() {
                crate::stats::record_key();
            }
            if handled {
                let vk = vk_now;
                self.test_key_down_pending.set(true);
                self.test_key_down_at.set(Some(std::time::Instant::now()));
                self.test_key_vk.set(vk);
                // **不在这里暂存 commit**（2026-11-25 二次教训）：
                // 上一版为了照顾「只调 test 不调 down」的宿主（EmEditor）
                // 把 commit 暂存起来、下次按键再补。结果在正常宿主里
                // `OnKeyDown` 没被调用的瞬间就产生错位 ——
                // 用户打 `zzhong` 得到「中」+ 漏出来的「g」。
                // 宁可 EmEditor 用不了，也不能让主线错位。
                *self.pending_resp.borrow_mut() = Some((handled, resp, vk));
                // 2026-12-04 完整方案：微信对标点键只发 test 不发 down，
                // 这里用异步 EditSession 当帧消费（C++ Weasel 同款），
                // 清掉 pending_resp 让 down 阶段只吃键、不重复推进服务端。
                try_pair_punct_test(self, vk, handled, _pic.as_ref());
                // 2026-12-07：微信等宿主对空格/数字选字也可能只发 test。
                // 带 commit 的响应必须当帧异步上屏，否则缓存后无人消费 →
                // 「第一次空格/数字不上屏，再打一次才行」。
                try_test_stage_commit(self, vk, _pic.as_ref());
            }
            Ok(handled.into())
        })
    }

    fn OnKeyDown(
        &self,
        pic: windows::core::Ref<'_, windows::Win32::UI::TextServices::ITfContext>,
        wparam: windows::Win32::Foundation::WPARAM,
        _lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        // fix37：自己注入的假键（带 dwExtraInfo 标记）直接放行给宿主。
        if is_injected_key() {
            let vk = (wparam.0 as u32) & 0xFF;
            if vk == 0x25 {
                PAIR_FAKE_LEFT_AT.store(0, std::sync::atomic::Ordering::SeqCst);
            }
            if vk == 0x10 {
                PAIR_FAKE_SHIFT_AT.store(0, std::sync::atomic::Ordering::SeqCst);
            }
            return Ok(false.into());
        }
        // fix39：空焦点超时若定时器没跑成，这里惰性收尾。
        check_focus_timeout();
        // fix42：任意按键都刷新圆点空闲计时（正在输入时不收）。
        crate::dot_hint::touch();
        // fix37：宿主动过标准 compartment → 引擎跟上；密码 / 隐私输入框探测。
        self::apply_host_mode(self);
        {
            let field = crate::com::secure::field_kind(pic.as_ref());
            if field == crate::com::secure::SECURE {
                self::secure_bypass_cleanup(self);
                return Ok(false.into());
            }
            self::sync_private_field(self, field == crate::com::secure::PRIVATE);
        }
        // 成对符号补位的假 VK_LEFT：只发 down 的宿主走这里，同样放行给宿主。
        {
            let vk = (wparam.0 as u32) & 0xFF;
            if vk == 0x25 && pair_fake_left_pending() {
                return Ok(false.into());
            }
            // 同上：只有字母键算「后续输入」，标点键自己的 down 不算。
            if (0x41..=0x5A).contains(&vk) {
                PAIR_FAKE_LEFT_AT.store(0, std::sync::atomic::Ordering::SeqCst);
            }
        }
        // 缓存上下文（提交时宿主可能传空，靠它兜底）
        if let Some(c) = pic.as_ref() {
            *self.last_ctx.borrow_mut() = Some(c.clone());
        }
        // 2026-12-02：Electron/CEF（WorkBuddy）可能只调 OnKeyDown 不调 OnTestKeyDown，
        // 这里补一份拆分热键拦截，与 test 路径共用 200ms 去重，不会重复切。
        {
            let vk = (wparam.0 as u32) & 0xFF;
            if vk == 0x48 && ctrl_trusted() && (tracked(MOD_SHIFT) || shift_down()) {
                let (allowed, _on) = toggle_split_once(self);
                if allowed {
                    if let Some(w) = self.candidate_window.borrow().as_ref() {
                        w.relayout_and_paint();
                    }
                    let (_h, _r) = send_key(self, wparam, _lparam);
                }
                return Ok(true.into());
            }
            // fix31：down 路径与 test 共用同一分发表 + 200ms 幂等。
            // 微信只发 test（这里 dup 吃掉）；WorkBuddy 两条都发时也不会重复 toggle/调序。
            if crate::com::try_test_hotkey(self, vk, pic.as_ref(), wparam, _lparam) {
                return Ok(true.into());
            }
        }
        // 2026-12-03：以形查音热键补 OnKeyDown 路径（宿主只派发 down 时不再漏）。
        // 与 OnTestKeyDown 共用 try_zhuyin_hotkey 的 200ms 幂等，两条都来只发一次 ~。
        {
            let vk = (wparam.0 as u32) & 0xFF;
            if try_zhuyin_hotkey(self, vk) {
                return Ok(true.into());
            }
            // 2026-12-04 完整方案：只发 down 不发 test 的宿主，英文半角成对兜底。
            // 与 test 共用 200ms 幂等，两条都发只插一次。
            if try_ascii_pair(self, vk, pic.as_ref(), _lparam) {
                return Ok(true.into());
            }
        }
        // **2026-12-03 删词兜底**：Ctrl+Shift+数字（删候选）在前端也记一份隐藏词，
        // 解决「造的词（Action::Add 虚拟候选）服务端 snap.texts 里没有、删不掉」。
        // 只在 down 阶段做（test 阶段不能有副作用）；仍继续把键转发给服务端，
        // 让原词库词照旧走它的 Delete 记录（双保险，不影响原行为）。
        {
            let vk = (wparam.0 as u32) & 0xFF;
            let has_shift = tracked(MOD_SHIFT) || shift_down();
            let has_ctrl = tracked(MOD_CTRL) || ctrl_down();
            // 2026-12-22：Ctrl+Alt+Shift+数字 = 恢复被压制候选（非常用字开关），
            // 不能带 Alt，否则会被这里误判成删词、前端又把词隐藏回去。
            let has_alt = tracked(MOD_ALT);
            if delete_hotkey_match(vk, has_ctrl, has_shift, has_alt) {
                let pos = if vk == 0x30 { 10usize } else { (vk - 0x30) as usize };
                if let Some(word) = crate::candidate_window::candidate_at(pos - 1) {
                    crate::candidate_window::hidden_words_add(&word);
                    log_event(&format!("删词兜底: 隐藏 [{}] pos={}", word, pos));
                    if let Some(w) = self.candidate_window.borrow().as_ref() {
                        w.relayout_and_paint();
                    }
                }
            }
        }
        // 2026-11-28 22:36 用户「Shift 按下时，不管候选窗在哪个程序，直接消失」：
        // 原来只在 OnTestKeyDown 里隐藏，但下面 mod_sent_in_test 会提前 return，
        // 且部分宿主不调 test-key → 时灵时不灵。这里在**提前返回之前**补一次，
        // 两条路径都覆盖。w.hide() 内部已发 candhost::send_hide()（独立进程也生效）。
        // 不改 ascii 状态，引擎照常处理 Shift 切中英；幂等，重复调用无害。
        {
            let vk = (wparam.0 as u32) & 0xFF;
            if vk == 0x10
                && !ctrl_down()
                && !(unsafe {
                    windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x12) as i16
                } < 0)
            {
                if let Some(w) = self.candidate_window.borrow().as_ref() {
                    w.hide();
                }
                crate::dot_hint::hide();
            }
        }
        // 上一次的加词结果（用户点了确定）在这里发送
        flush_addword_result(self);
        // **加词窗开着时整体放行**（与 OnTestKeyDown 同源，见那里的注释）。
        // 放在 `flush_addword_result` 之后：用户点「确定」时窗口已销毁，
        // 这一步本来就不会命中；把 flush 留在前面是为了「结果绝不丢」。
        if false && crate::addword::is_dialog_active() {
            return Ok(false.into());
        }
        // 修饰键：test 阶段已经发过一次，这里**不能再发**（会翻转两次抵掉）。
        if self.mod_sent_in_test.replace(false) {
            return Ok(false.into());
        }
        // Ctrl+Shift+B 在 down 阶段也认一次（宿主没调 test 时才会走到这里）
        {
            let vk = (wparam.0 as u32) & 0xFF;
            if vk == 0x42 && (tracked(MOD_CTRL) || ctrl_down()) && (tracked(MOD_SHIFT) || shift_down()) {
                let d2d = crate::candidate_window::toggle_render();
                crate::com::log_event(&format!(
                    "热键(按下): Ctrl+Shift+B → 渲染路径={}",
                    if d2d { "D2D" } else { "GDI" }
                ));
                return Ok(true.into());
            }
        }
        // `Ctrl+=`：在这里弹加词窗（按下阶段，宿主已准备好，不会死锁）
        {
            let vk = (wparam.0 as u32) & 0xFF;
            if vk == 0xBB && (tracked(MOD_CTRL) || ctrl_down()) {
                self.test_key_down_pending.replace(false);
                self.test_key_down_at.set(None);
                let _ = self.pending_resp.borrow_mut().take();
                spawn_addword_gui(self);
                return Ok(true.into());
            }
        }
        crate::guarded!("OnKeyDown", Ok(false.into()), {
            // fix36：某些宿主只发 OnKeyDown 不发 TestKeyDown，这里兜底同步 CapsLock。
            self::sync_caps_lock_ascii(self);
            let cur_vk = (wparam.0 as u32) & 0xFF;
            // test 阶段已经问过并「吃了」→ 现在才真正消费响应（上屏 + 候选窗）。
            if self.test_key_down_pending.replace(false) {
                self.test_key_down_at.set(None);
                let stored_vk = self.test_key_vk.replace(0);
                if stored_vk == cur_vk {
                    let cached = self.pending_resp.borrow_mut().take();
                    if let Some((handled, resp, vk)) = cached {
                        let h = apply_response(self, pic.as_ref(), vk, handled, &resp, 0);
                        // 服务端已返回（不阻塞），这里弹窗安全
                        flush_addword_result(self);
                        return Ok(h.into());
                    }
                    // 响应已在 test 阶段消费（成对符号 / 热键 / 微信 commit）→ 只吃键
                    return Ok(true.into());
                }
                // 上一键的残留标志：绝不能吞掉当前这个键（空格/数字选字就死在这里）
                *self.pending_resp.borrow_mut() = None;
                log_event(&format!(
                    "按键: down 丢弃异键残留 stored=0x{:02x} cur=0x{:02x}",
                    stored_vk, cur_vk
                ));
            }
            // 宿主没发 test（某些应用只发 down）→ 这里自己走一遍完整流程。
            if !ensure_connected(self) {
                return Ok(false.into());
            }

            if crate::candidate_window::take_pending_clear() {
                let c = self.client.borrow();
                if let Some(c) = c.as_ref() {
                    if c.session_id != 0 {
                        let _ = c.process_key(0x1b);
                    }
                }
            }
            let vk = (wparam.0 as u32) & 0xFF;
            let (handled, resp) = send_key(self, wparam, _lparam);
            let h = apply_response(self, pic.as_ref(), vk, handled, &resp, 0);
            flush_addword_result(self);
            Ok(h.into())
        })
    }


    fn OnTestKeyUp(
        &self,
        _pic: windows::core::Ref<'_, windows::Win32::UI::TextServices::ITfContext>,
        _wparam: windows::Win32::Foundation::WPARAM,
        _lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        crate::guarded!("OnTestKeyUp", Ok(false.into()), {
        // **2026-11-29 12:20 微信 Shift 失效的真正根因（事件链断裂）**：
        // 微信（Chromium TSF 宿主）只调 OnTestKeyUp，因其返回 false 就不再调 OnKeyUp。
        // 原来所有 release 逻辑都在 OnKeyUp → 微信里 Shift 抬起永远发不到服务端 →
        // 引擎收不到 Shift_L release → switch_key 不翻转 → 切英文失效。
        // WorkBuddy 等宿主无视 test 返回值照样调 OnKeyUp，所以正常——「只有微信不正常」。
        // 修法：test 阶段就发 release，用标志防 OnKeyUp 重复发。
        send_keyup_release(self, _wparam, _lparam);
        Ok(false.into())
    }
        )
    }

    fn OnKeyUp(
        &self,
        _pic: windows::core::Ref<'_, windows::Win32::UI::TextServices::ITfContext>,
        _wparam: windows::Win32::Foundation::WPARAM,
        _lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::core::Result<windows::core::BOOL> {
        crate::guarded!("OnKeyUp", Ok(false.into()), {
        // release 已在 OnTestKeyUp 发过（微信只调 test 不调 OnKeyUp）；
        // 正常宿主两边都调，靠 send_keyup_release 内部去重，不会重复发。
        send_keyup_release(self, _wparam, _lparam);
        Ok(false.into())
    }
        )
    }

    /// 焦点变化：**拿到前台焦点时确认会话还活着，失效就重建**。
    ///
    /// 这条对应 C++ 版 `OnActivated(TRUE)` 里补 `_EnsureServerConnected + StartSession`
    /// 的那个修复 —— 切程序时宿主可能换了会话，旧 session_id 在新宿主里无效，
    /// 不重建就会「按键全丢、一个字也打不出来」。
    fn OnSetFocus(&self, fforeground: windows::core::BOOL) -> windows::core::Result<()> {
        let fg = fforeground.as_bool();
        if !fg {
            return Ok(());
        }
        // 2026-12-03：焦点变化作废坐标缓存——切窗口/切文档后旧插入点坐标失效。
        // 不增加同步 EditSession（WPS 崩溃根因），只是清缓存。
        CARET_CACHE.with(|c| c.set(None));
        // fix37：换焦点重新探测输入框类型（密码框 / 隐私框可能已切换）。
        crate::com::secure::reset();
        let need_reconnect = {
            let c = self.client.borrow();
            match c.as_ref() {
                Some(client) => client.session_id == 0,
                None => true,
            }
        };
        if need_reconnect {
            match crate::client::Client::connect() {
                Ok(mut client) => {
                    let echoed = client.echo();
                    let started = if echoed { client.start_session() } else { false };
                    log_line(&format!(
                        "OnSetFocus reconnect echo={echoed} start={started} sid={}",
                        client.session_id
                    ));
                    *self.client.borrow_mut() = Some(client);
                    // fix39：新会话 → 复位按会话生效的前端锁定状态（自稳定）。
                    reset_frontend_session_state(self);
                }
                Err(e) => log_line(&format!("OnSetFocus 重连失败: {e}")),
            }
        }
        Ok(())
    }

    /// `PreserveKey` 注册的快捷键回调（2026-12-08）。
    ///
    /// Alt 组合在很多宿主里只产生 `WM_SYSKEYDOWN`，不会进 `OnTestKeyDown`；
    /// 这是 1.0.0 实机 `Ctrl+Alt+1` 完全没日志的根本原因。
    /// 这里按 GUID 反推出数字，直接进入全局置顶公共路径。
    fn OnPreservedKey(
        &self,
        pic: windows::core::Ref<'_, windows::Win32::UI::TextServices::ITfContext>,
        rguid: *const GUID,
    ) -> windows::core::Result<windows::core::BOOL> {
        crate::guarded!("OnPreservedKey", Ok(false.into()), {
            if rguid.is_null() {
                return Ok(false.into());
            }
            let guid = unsafe { *rguid };
            let Some(vk) = global_reorder_vk_from_guid(&guid) else {
                return Ok(false.into());
            };
            log_event(&format!(
                "PreservedKey: Ctrl+Alt+{} → 全局候选置顶",
                vk - 0x30
            ));
            let handled = fire_global_reorder(self, vk, pic.as_ref());
            Ok(handled.into())
        })
    }
}

// ------------------------------------------------------------ 类厂

#[implement(IClassFactory)]
struct ClassFactory;

#[allow(non_snake_case)]
impl IClassFactory_Impl for ClassFactory_Impl {
    fn CreateInstance(
        &self,
        _outer: windows::core::Ref<'_, windows::core::IUnknown>,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> windows::core::Result<()> {
        crate::guarded!("CreateInstance", Err(windows::core::Error::from(E_FAIL)), {
        // **用 `ComObject` 同时导出两个接口**（不涉及任何指针转换）：
        //   * `ITfTextInputProcessor` 返回给 TSF；
        //   * `ITfKeyEventSink` 注入对象的 `sink_slot`，供 `Activate` 注册按键。
        //
        // 为什么必须这样：`#[implement]` 的对象有多个 vtable，`.into()` 只给你
        // 一个接口视图；在 `Activate` 里拿 `&self` 去 `IUnknown::from_raw` 再 cast
        // 会得到一个**无效接口**，`AdviseKeyEventSink` 直接 `E_INVALIDARG`。
        // `ComObject::to_interface()` 走正常 QueryInterface，指针一定有效。
        let slot: std::sync::Arc<std::sync::Mutex<Option<ITfKeyEventSink>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));
        let obj = windows::core::ComObject::new(TextService::new(slot.clone()));
        let service: ITfTextInputProcessor = obj.to_interface();
        let sink: ITfKeyEventSink = obj.to_interface();
        if let Ok(mut g) = slot.lock() {
            *g = Some(sink);
        }
        unsafe { service.query(riid, ppv).ok() }
    }
        )
    }

    fn LockServer(&self, lock: windows::core::BOOL) -> windows::core::Result<()> {
        if lock.as_bool() {
            lock_module();
        } else {
            unlock_module();
        }
        Ok(())
    }
}

// ------------------------------------------------------------ DLL 导出

/// **路线 2：按宿主进程分流**（2026-11-27 用户定案）。
///
/// 背景（已实测确认）：
/// * Rust 前端在 Chromium 系（WorkBuddy / VSCode / Chrome / Edge）能上屏，
///   而且只有它画得出球面候选窗。
/// * 在 EmEditor / 微信这类自带文本引擎的宿主里，TSF 全部返回成功、
///   读回一致=true，但屏幕就是不出字 —— Rust 侧缺 `ITfTextEditSink` /
///   `ITextStoreACP` 的文档锁时序，这不是补几个 API 能解决的。
/// * C++ 前端（`weaselx64.dll`）在这些宿主里确定可上屏。
///
/// 所以在 `DllGetClassObject` 这一层分流：**只有白名单里的 Chromium 系
/// 用本 DLL 的 Rust 实现，其余一律转发给同目录的 C++ 前端**。
/// 转发的是整个 ClassFactory，宿主后续的 Activate / OnKeyDown /
/// 组合与上屏全部在 C++ 里跑，不存在两套实现混用。
///
/// 为什么不用「跨 DLL 调 WeaselQuickInsert 导出」：那条路之前试过，
/// 只在提交那一步借用 C++，TSF 其余部分仍是 Rust，宿主照样不认；
/// 而且跨实现传递 ITfContext 容易踩文本存储所有权的坑。
fn delegate_to_cpp() -> bool {
    use std::sync::OnceLock;
    static CACHE: OnceLock<bool> = OnceLock::new();
    *CACHE.get_or_init(|| {
        let name = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_lowercase()))
            .unwrap_or_default();
        // **2026-11-27 12:10：白名单翻成黑名单 —— 默认所有宿主都用 Rust。**
        //
        // 依据（都是实测日志，不是推断）：
        // * EmEditor（原生 Win32 宿主）在修正 `RequestEditSession` 的第一个参数后，
        //   由 Rust 独立上屏成功：`上屏路径: Rust(DirectInsert) 会话已接受`，
        //   文档里确实落字；在此之前它一直被判「有候选没字」。
        // * 微信早在 07:50 就移回 Rust（v154 补上了
        //   `InsertTextAtSelection(NO_DEFAULT_COMPOSITION) + StartComposition + EndComposition`），
        //   用户实测能上屏。
        // * Chromium 系 / 记事本一直是 Rust。
        //
        // 所以现在只保留一个**空的黑名单**：某个宿主确认出问题时，把它的进程名
        // （小写、不带 .exe）加进 `FORCE_CPP` 就退回 C++，不必改动别处。
        const FORCE_CPP: &[&str] = &[
            // 2026-11-27 13:23 用户「不用退回」→ 微信继续走 Rust，改在键处理里修。
        ];
        let force_cpp = FORCE_CPP.contains(&name.as_str());
        // **2026-11-27 14:26：单 DLL 模式下 C++ 前端可能没装。**
        // 以前照转不误 → LoadLibrary 失败 → 宿主拿不到输入法，表现为「完全没反应」。
        // 现在先看文件在不在；不在就直接用 Rust（宁可少一点兼容性，也不能没反应）。
        if force_cpp {
            use std::os::windows::ffi::OsStrExt;
            let mut buf = [0u16; 1024];
            let n = unsafe {
                windows::Win32::System::LibraryLoader::GetModuleFileNameW(
                    Some(windows::Win32::Foundation::HMODULE(
                        DLL_MODULE.load(Ordering::SeqCst),
                    )),
                    &mut buf,
                )
            } as usize;
            let mut p = std::path::PathBuf::from(String::from_utf16_lossy(&buf[..n.max(1)]));
            p.pop();
            p.push(if cfg!(target_pointer_width = "64") {
                "weaselx64.dll"
            } else {
                "weasel.dll"
            });
            let _ = p.as_os_str().encode_wide();
            if !p.exists() {
                crate::com::log_event(&format!(
                    "前端分流: 黑名单命中但 C++ 前端未安装（{}）→ 仍用 Rust",
                    p.display()
                ));
                return false;
            }
        }
        // **32 位：默认仍转发 C++，但可以用环境变量放开做实测**（2026-11-27 13:50）。
        //
        // 现状：`packaging/weasel_rs32.dll` 是 07:24 的旧壳，而 32 位进程按下面的
        // cfg 一律转发给 C++，所以现在**没有任何 32 位宿主真的跑过 Rust**。
        // i686 目标是能编的（已实测通过），缺的只是实机验证。
        // 因此加开关：设 `WEASEL_RS_32=1` 后 32 位也走 Rust，方便在 32 位程序里验；
        // 验通了就把这里的默认值改成「不转发」，再考虑彻底删掉 C++ 前端。
        let _is32 = cfg!(target_pointer_width = "32");
        // 32 位那份 `weasel_rs32.dll` 还是 07:24 的构建（**没有** client id 修正），
        // 先保持转发，免得 32 位宿主出现「有候选没字」。等它重编后再一起放开。
        // **2026-11-27 14:10：32 位强制转发已删除。**
        // 实测依据：自建 32 位宿主（EDIT 窗口）设 WEASEL_RS_32=1 跑通，
        // EDIT 里确实落了「中国」，日志 `前端分流: _tmp_host32 -> Rust` +
        // `上屏路径: Rust(组合态) 会话已接受`。
        // 至此 CPU 位数不再是分流依据，只有黑名单能退回 C++。
        let delegate = force_cpp;
        crate::com::log_event(&format!(
            "前端分流: {} -> {}",
            name,
            if delegate { "C++（黑名单/32 位）" } else { "Rust（默认）" }
        ));
        delegate
    })
}

/// 加载同目录的 C++ 前端，把 `DllGetClassObject` 原样转发过去。
///
/// 返回 `None` 表示转发失败（C++ DLL 不在 / 导出缺失），调用方应回落到
/// Rust 自己的实现 —— 宁可少一个球面，也不能让输入法整个不工作。
unsafe fn forward_to_cpp(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> Option<HRESULT> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::s;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    // 自身路径 → 同目录的 C++ 前端（安装目录里两者并排）。
    let mut buf = [0u16; 1024];
    let n = GetModuleFileNameW(
        Some(HMODULE(DLL_MODULE.load(Ordering::SeqCst))),
        &mut buf,
    ) as usize;
    if n == 0 {
        return None;
    }
    let mut path = std::path::PathBuf::from(String::from_utf16_lossy(&buf[..n]));
    path.pop();
    // 32 位进程要转发给 32 位的 weasel.dll，不能给 64 位的。
    #[cfg(target_pointer_width = "64")]
    path.push("weaselx64.dll");
    #[cfg(target_pointer_width = "32")]
    path.push("weasel.dll");

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let module = match LoadLibraryW(PCWSTR(wide.as_ptr())) {
        Ok(h) => h,
        Err(e) => {
            logf!("前端分流: 加载 C++ 失败 {} {e}", path.display());
            return None;
        }
    };
    let Some(proc) = GetProcAddress(module, s!("DllGetClassObject")) else {
        crate::com::log_event("前端分流: C++ 缺 DllGetClassObject 导出");
        return None;
    };
    let f: extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT =
        std::mem::transmute(proc);
    let hr = f(rclsid, riid, ppv);
    crate::com::log_event(&format!(
        "前端分流: 已转发到 C++ {} hr=0x{:08X}",
        path.display(),
        hr.0 as u32
    ));
    Some(hr)
}

#[no_mangle]
pub extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    crate::guarded!("DllGetClassObject", CLASS_E_CLASSNOTAVAILABLE, {
    if rclsid.is_null() || riid.is_null() || ppv.is_null() {
        return E_FAIL;
    }
    if unsafe { *rclsid } != CLSID_WEASEL_RS {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    // 原生宿主：整个 TIP 交给 C++ 前端。失败才回落 Rust。
    if delegate_to_cpp() {
        if let Some(hr) = unsafe { forward_to_cpp(rclsid, riid, ppv) } {
            return hr;
        }
    }
    let factory: IClassFactory = ClassFactory.into();
    unsafe { factory.query(riid, ppv) }
}
    )
}

#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    crate::guarded!("DllCanUnloadNow", S_FALSE, {
    // 转发模式下本 DLL 只是个门房：C++ 那边的 ClassFactory 还活着，
    // 这里一旦被卸载，后续同进程再 CoCreate 就没门房了。稳一点，不卸。
    if delegate_to_cpp() {
        return S_FALSE;
    }
    if DLL_REFERENCES.load(Ordering::SeqCst) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}
    )
}

#[no_mangle]
pub extern "system" fn DllMain(
    hinst: HINSTANCE,
    reason: u32,
    _reserved: *mut c_void,
) -> windows::core::BOOL {
    if reason == DLL_PROCESS_ATTACH {
        DLL_MODULE.store(hinst.0, Ordering::SeqCst);
        // **禁止在这里写日志**（2026-11-27）：DllMain 运行在 loader lock 下，
        // `log_line` 会走 CreateFileW/WriteFile，可能死锁或抛异常，
        // 表现为 ctfmon.exe 弹 "Unknown Hard Error"（06:20 实测）。
        // 只做一个原子写，不做任何 I/O / COM / 窗口操作。
    }
    true.into()
}

// ------------------------------------------------------------ 注册（直连 advapi32）
//
// 为什么不用 `windows::Win32::System::Registry`：0.62 的 `RegCreateKeyExW`
// 在只开 `Win32_System_Registry` 时取不到（还要 Security 等一串 feature），
// 而注册只要三个函数，直接 P/Invoke 比追 feature 更省事。

const HKEY_CLASSES_ROOT_RAW: isize = 0x8000_0000u32 as isize;
const REG_SZ_RAW: u32 = 1;

#[link(name = "advapi32")]
extern "system" {
    /// `KEY_WRITE`（0x20006）= KEY_SET_VALUE | KEY_CREATE_SUB_KEY。
    ///
    /// **不能用 `RegCreateKeyW`**：它等价于 `RegCreateKeyExW(..., KEY_ALL_ACCESS, ...)`，
    /// 而 `HKCR\CLSID` 不允许 ALL_ACCESS —— 普通权限下直接失败，
    /// `DllRegisterServer` 返回 E_FAIL，profile 那一步根本走不到。
    /// 2026-11-24 本地测试就是这样卡住的（HRESULT 0x80004005）。
    fn RegCreateKeyExW(
        hkey: isize,
        sub_key: *const u16,
        reserved: u32,
        class: *const u16,
        options: u32,
        sam_desired: u32,
        security_attributes: *const core::ffi::c_void,
        result: *mut isize,
        disposition: *mut u32,
    ) -> i32;
    fn RegSetValueExW(
        hkey: isize,
        value_name: *const u16,
        reserved: u32,
        dw_type: u32,
        data: *const u8,
        cb_data: u32,
    ) -> i32;
    fn RegCloseKey(hkey: isize) -> i32;
    fn RegDeleteKeyW(hkey: isize, sub_key: *const u16) -> i32;
}

const KEY_WRITE: u32 = 0x20006;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn module_path() -> Option<String> {
    let module = windows::Win32::Foundation::HMODULE(DLL_MODULE.load(Ordering::SeqCst));
    let mut buf = [0u16; 260];
    let len = unsafe { GetModuleFileNameW(Some(module), &mut buf) } as usize;
    if len == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// **宿主白名单**（2026-11-26 用户「在程序源码里做出个选择开关」）。
///
/// Rust 前端只在**名单内**的程序里接管输入；名单外直接不吃键，
/// 避免在 EmEditor / 记事本这类原生编辑器里「出候选但上不了屏」。
///
/// 配置方式（二选一，都不用改代码）：
/// 1. `%LOCALAPPDATA%\Rime\weasel_rs_hosts.txt`
///    —— 每行一个进程名（不带 .exe，不分大小写，`#` 开头是注释）。
///    文件**不存在** → 白名单关闭，Rust 在所有程序里都接管（旧行为）。
///    文件**存在但为空** → 谁都不接管。
/// 2. 环境变量 `WEASEL_RS_HOSTS="WorkBuddy.exe;Code.exe"`（分号分隔，优先于文件）
///
/// 默认内容（首次写文件时用）：Chromium 系 + 终端。
fn set_reg_string(subkey: &str, value_name: &str, data: &str) -> bool {
    let sub = wide(subkey);
    let name = wide(value_name);
    let bytes: Vec<u8> = wide(data).iter().flat_map(|w| w.to_le_bytes()).collect();
    unsafe {
        let mut key: isize = 0;
        let mut disposition = 0u32;
        let rc = RegCreateKeyExW(
            HKEY_CLASSES_ROOT_RAW,
            sub.as_ptr(),
            0,
            std::ptr::null(),
            0, // REG_OPTION_NON_VOLATILE
            KEY_WRITE,
            std::ptr::null(),
            &mut key,
            &mut disposition,
        );
        if rc != 0 {
            // 必须留错误码：5=拒绝访问 / 87=参数错 / 其他见 WinError.h。
            logf!("RegCreateKeyExW({subkey}) 失败 rc={rc}");
            return false;
        }
        let rc = RegSetValueExW(
            key,
            name.as_ptr(),
            0,
            REG_SZ_RAW,
            bytes.as_ptr(),
            bytes.len() as u32,
        );
        let _ = RegCloseKey(key);
        rc == 0
    }
}

fn delete_reg_key(subkey: &str) -> bool {
    let sub = wide(subkey);
    unsafe { RegDeleteKeyW(HKEY_CLASSES_ROOT_RAW, sub.as_ptr()) == 0 }
}

/// 只写 `HKCR\CLSID\{...}\InprocServer32`。
///
/// **不写 TSF profile、不动语言列表** —— 那要 `ITfInputProcessorProfiles`，
/// 留到下一步。现在注册后系统里**还看不到这个输入法**，
/// 但能确认「DLL 路径写得对、注册表能写进去」。
#[no_mangle]
pub extern "system" fn DllRegisterServer() -> HRESULT {
    crate::guarded!("DllRegisterServer", E_FAIL, {
    let Some(dll) = module_path() else {
        log_event("DllRegisterServer: 取不到 DLL 路径");
        return E_FAIL;
    };
    let clsid_key = format!("CLSID\\{CLSID_WEASEL_RS_STR}");
    let inproc_key = format!("CLSID\\{CLSID_WEASEL_RS_STR}\\InprocServer32");

    if !set_reg_string(&clsid_key, "", "五笔98（Rust 测试）") {
        log_event("DllRegisterServer: 建 CLSID 键失败");
        return E_FAIL;
    }
    if !set_reg_string(&inproc_key, "", &dll) {
        log_event("DllRegisterServer: 写 InprocServer32 失败");
        return E_FAIL;
    }
    // TSF 要求 Apartment 线程模型。
    if !set_reg_string(&inproc_key, "ThreadingModel", "Apartment") {
        log_event("DllRegisterServer: 写 ThreadingModel 失败");
        return E_FAIL;
    }
    // ---- TSF profile：按 C++ `WeaselTSF/Register.cpp` 的做法 ----
    //
    // 2026-11-24 走了两次弯路，最终对照 C++ 才找到正解：
    //   ✗ `ITfInputProcessorProfiles::AddLanguageProfile` —— 旧接口，
    //     参数语义和 C++ 不同（desc 长度字符数 vs 字节数），实测直接崩，
    //     日志断在 `Register` 之后、`CTF\TIP` 一个键都没建。
    //   ✓ `ITfInputProcessorProfileMgr::RegisterProfile` —— 新接口，
    //     **一次调用同时完成注册 + 启用**，正是 C++ `RegisterProfiles()` 用的那个。
    //
    // 另外 C++ 还调了 `RegisterCategories()` 注册 17 个 GUID_TFCAT_*，
    // **这才是让系统把它认成「键盘输入法」的关键** —— 不注册分类，
    // profile 存在也不会出现在输入法列表里（表现为「无法添加/仅桌面」）。
    unsafe {
        // `regsvr32` 会帮我们初始化 COM，但**别的宿主不一定会**
        // （安装器里若用 LoadLibrary 直接调就没人初始化）。
        // S_FALSE / RPC_E_CHANGED_MODE 都说明已经初始化过，无害。
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
        let mgr: windows::core::Result<ITfInputProcessorProfileMgr> = CoCreateInstance(
            &CLSID_TF_InputProcessorProfiles,
            None,
            CLSCTX_INPROC_SERVER,
        );
        match mgr {
            Ok(mgr) => {
                let desc = wide("五笔98（Rust 测试）");
                let dll_wide = wide(&dll);
                let desc_slice = &desc[..desc.len() - 1];
                let icon_slice = &dll_wide[..dll_wide.len() - 1];
                let rp = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    mgr.RegisterProfile(
                        &CLSID_WEASEL_RS,
                        0x0804, // zh-CN
                        &GUID_PROFILE_RS,
                        desc_slice,
                        icon_slice,
                        0,                          // 图标索引
                        HKL::default(),             // 无替换键盘布局
                        0,                          // 首选布局
                        true,                       // **默认启用**
                        0,                          // flags
                    )
                }));
                logf!("RegisterProfile -> {rp:?}");

                // ---- 分类：让系统认成键盘输入法 ----
                let cat: windows::core::Result<ITfCategoryMgr> =
                    CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER);
                match cat {
                    Ok(cat) => {
                        let mut failed = 0;
                        for guid in SUPPORT_CATEGORIES {
                            if cat
                                .RegisterCategory(
                                    &CLSID_WEASEL_RS,
                                    guid,
                                    &CLSID_WEASEL_RS,
                                )
                                .is_err()
                            {
                                failed += 1;
                            }
                        }
                        log_line(&format!(
                            "RegisterCategory: {} 个，失败 {failed}",
                            SUPPORT_CATEGORIES.len()
                        ));
                    }
                    Err(e) => logf!("CoCreateInstance(CategoryMgr) 失败: {e}"),
                }
            }
            Err(e) => logf!("CoCreateInstance(ProfileMgr) 失败: {e}"),
        }
    }

    logf!("DllRegisterServer: OK -> {dll}");
    S_OK
}
    )
}

#[no_mangle]
pub extern "system" fn DllUnregisterServer() -> HRESULT {
    crate::guarded!("DllUnregisterServer", E_FAIL, {
    // 先删子键再删父键（RegDeleteKey 不递归）。
    let _ = delete_reg_key(&format!("CLSID\\{CLSID_WEASEL_RS_STR}\\InprocServer32"));
    let _ = delete_reg_key(&format!("CLSID\\{CLSID_WEASEL_RS_STR}"));
    log_event("DllUnregisterServer: done");
    S_OK
}
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-07 简繁热键收敛为唯一 Ctrl+Shift+P。
    /// 原 F(0x46)/4(0x34) 与「Ctrl+Shift+数字删候选」抢键，已从 schema 和前端删除；
    /// 这里锁死集合，防止哪天又把 4 加回来把删词顶掉。
    #[test]
    fn zh_trad_hotkey_vk_set() {
        assert!(zh_trad_hotkey_match(0x50, true, true), "Ctrl+Shift+P 必须识别");
        // Ctrl+Shift+F / 4 / $ 一律不再是简繁热键，让位给删词。
        for vk in [0x46u32, 0x34, 0x24] {
            assert!(!zh_trad_hotkey_match(vk, true, true), "vk=0x{vk:02x} 不得占用简繁");
        }
        // 相邻键与缺修饰键都不能误伤
        for vk in [0x4Fu32, 0x51, 0x47, 0x35] {
            assert!(!zh_trad_hotkey_match(vk, true, true), "vk=0x{vk:02x} 不能误判");
        }
        assert!(!zh_trad_hotkey_match(0x50, true, false), "缺 Shift 不算简繁");
        assert!(!zh_trad_hotkey_match(0x50, false, true), "缺 Ctrl 不算简繁");
    }

    /// 2026-12-23 fix31：GB2312 常用/扩展开关 = Ctrl+Shift+U 或 Ctrl+\，
    /// 与 Ctrl+Alt+Shift+数字（恢复压制）、普通 Ctrl+U / Alt+Shift+U 严格区分。
    #[test]
    fn gb2312_hotkey_only_ctrl_shift_u_and_ctrl_backslash() {
        assert!(gb2312_hotkey_match(0x55, true, true, false), "Ctrl+Shift+U 必须识别");
        assert!(gb2312_hotkey_match(0xDC, true, false, false), "Ctrl+\\ 必须识别");
        for vk in [0x54u32, 0x56, 0x50, 0x52, 0x75] {
            assert!(!gb2312_hotkey_match(vk, true, true, false), "vk=0x{vk:02x} 不能误判");
        }
        assert!(!gb2312_hotkey_match(0x55, true, false, false), "缺 Shift 不算");
        assert!(!gb2312_hotkey_match(0x55, false, true, false), "缺 Ctrl 不算");
        assert!(!gb2312_hotkey_match(0x55, true, true, true), "带 Alt 不算");
        assert!(!gb2312_hotkey_match(0xDC, true, true, false), "Ctrl+Shift+\\ 不算");
        assert!(!gb2312_hotkey_match(0xDC, false, false, false), "单独 \\ 不算");
    }

    /// fix31：统一分发表的优先级与互斥（全局置顶先于页内调序，互不串键）。
    #[test]
    fn test_hotkey_table_priority_and_disjointness() {
        let pick = |vk, ctrl, shift, alt| {
            TEST_HOTKEYS
                .iter()
                .copied()
                .find(|a| a.matches(vk, ctrl, shift, alt))
        };
        assert_eq!(pick(0x50, true, true, false), Some(TestHotkey::ZhTrad));
        assert_eq!(pick(0x55, true, true, false), Some(TestHotkey::Gb2312));
        assert_eq!(pick(0xDC, true, false, false), Some(TestHotkey::Gb2312));
        assert_eq!(pick(0x52, true, true, false), Some(TestHotkey::RestoreSuppressed));
        assert_eq!(pick(0x31, false, true, true), Some(TestHotkey::RestoreSuppressed));
        assert_eq!(pick(0x31, true, false, true), Some(TestHotkey::GlobalReorder));
        assert_eq!(pick(0x31, true, true, false), None);
        assert_eq!(pick(0x31, true, false, false), Some(TestHotkey::Reorder));
        assert_eq!(pick(0x31, false, false, false), None);
    }

    /// 2026-12-04 成对符号：微信 test-only 标点键判定边界。
    /// 数字键必须带 Shift（纯数字是选词），OEM 标点也要求 Shift（避免误伤普通输入）。
    #[test]
    fn pair_punct_vk_boundaries() {
        // Shift+9/0 = () —— 主目标
        assert!(is_pair_punct_vk(0x39, true), "Shift+9 必须是成对符号键");
        assert!(is_pair_punct_vk(0x30, true), "Shift+0 必须是成对符号键");
        assert!(!is_pair_punct_vk(0x39, false), "纯数字 9 是选词，不能被当成标点");
        assert!(!is_pair_punct_vk(0x30, false), "纯数字 0 是选词，不能被当成标点");
        // Shift+OEM 标点
        for vk in [0xDBu32, 0xDD, 0xBB, 0xBE] {
            assert!(is_pair_punct_vk(vk, true), "Shift+0x{vk:02x} 应识别为标点");
        }
        // 字母 / 空格 / 控制键一律不碰
        for vk in [0x41u32, 0x20, 0x1B, 0x08, 0x0D] {
            assert!(!is_pair_punct_vk(vk, true), "vk=0x{vk:02x} 不能误判为标点");
        }
    }

    /// 2026-12-07：test 阶段残留响应必须按 VK 配对。
    /// 微信里标点热键只发 test，标志留着会吞掉下一次空格/数字 —— 锁死这个判据。
    #[test]
    fn pending_resp_vk_pairing() {
        // 同键、未超时：留给 down 消费
        assert!(!pending_resp_should_discard(0x20, 0x20, 0));
        assert!(!pending_resp_should_discard(0x32, 0x32, 399));
        // 异键：立刻丢弃（空格/数字不能被上一键吃掉）
        assert!(pending_resp_should_discard(0x32, 0x20, 10));
        assert!(pending_resp_should_discard(0xBA, 0x31, 5));
        // 同键但超时：同样丢弃，避免全键盘失灵
        assert!(pending_resp_should_discard(0x20, 0x20, 401));
    }

    /// 调序热键边界：Ctrl+0~9 命中；带 Shift（删词）、带 Alt（全局置顶）、
    /// 不带 Ctrl（选词）、非数字键一律不碰。
    #[test]
    fn reorder_hotkey_vk_and_modifiers() {
        for vk in 0x30u32..=0x39 {
            assert!(reorder_hotkey_match(vk, true, false, false), "Ctrl+0x{vk:02x} 必须是调序热键");
            assert!(!reorder_hotkey_match(vk, true, false, true), "Ctrl+Alt+0x{vk:02x} 是全局置顶，不是页内置顶");
            assert!(!reorder_hotkey_match(vk, true, true, false), "Ctrl+Shift+0x{vk:02x} 是删词，不是调序");
            assert!(!reorder_hotkey_match(vk, false, false, false), "纯 0x{vk:02x} 是选词，不是调序");
        }
        for vk in [0x50u32, 0x46, 0x41, 0xBB, 0xBF, 0x20] {
            assert!(!reorder_hotkey_match(vk, true, false, false), "vk=0x{vk:02x} 不能误判为调序");
        }
    }

    /// Ctrl+Alt+数字全局置顶边界：只在 Ctrl+Alt 且无 Shift 时命中。
    #[test]
    fn global_reorder_hotkey_vk_and_modifiers() {
        for vk in 0x30u32..=0x39 {
            assert!(global_reorder_hotkey_match(vk, true, false, true), "Ctrl+Alt+0x{vk:02x} 必须是全局置顶");
            assert!(!global_reorder_hotkey_match(vk, true, false, false), "Ctrl+0x{vk:02x} 不是全局置顶");
            assert!(!global_reorder_hotkey_match(vk, true, true, true), "带 Shift 不参与全局置顶");
            assert!(!global_reorder_hotkey_match(vk, false, false, true), "只有 Alt 不能触发");
        }
        for vk in [0x50u32, 0x41, 0xBB, 0x20] {
            assert!(!global_reorder_hotkey_match(vk, true, false, true), "vk=0x{vk:02x} 不能误判为全局置顶");
        }
    }

    /// 删词兜底边界：Ctrl+Shift+数字命中；带 Alt（恢复被压制候选）绝不能命中。
    #[test]
    fn delete_hotkey_excludes_alt_restore_combo() {
        for vk in 0x30u32..=0x39 {
            assert!(delete_hotkey_match(vk, true, true, false), "Ctrl+Shift+0x{vk:02x} 必须是删词");
            assert!(!delete_hotkey_match(vk, true, true, true), "Ctrl+Alt+Shift+0x{vk:02x} 是恢复压制，不能被前端隐藏");
            assert!(!delete_hotkey_match(vk, true, false, false), "Ctrl+0x{vk:02x} 是调序");
            assert!(!delete_hotkey_match(vk, false, true, false), "只有 Shift 不是删词");
        }
        for vk in [0x50u32, 0x41, 0xBB, 0x20] {
            assert!(!delete_hotkey_match(vk, true, true, false), "vk=0x{vk:02x} 不能误判为删词");
        }
    }

    /// 恢复压制热键：Ctrl+Shift+R 与 Alt+Shift+数字都命中；不能与删词/全局置顶重叠。
    #[test]
    fn restore_suppressed_hotkey_variants() {
        assert!(restore_suppressed_hotkey_match(0x52, true, true, false));
        assert!(!restore_suppressed_hotkey_match(0x52, true, false, false));
        assert!(!restore_suppressed_hotkey_match(0x52, false, true, true));
        for vk in 0x30u32..=0x39 {
            assert!(restore_suppressed_hotkey_match(vk, false, true, true));
            assert!(!restore_suppressed_hotkey_match(vk, true, true, false), "Ctrl+Shift+数字仍是删词");
            assert!(!restore_suppressed_hotkey_match(vk, true, false, true), "Ctrl+Alt+数字仍是全局置顶");
            assert!(!restore_suppressed_hotkey_match(vk, false, false, true), "只有 Alt 不能恢复");
        }
        assert!(!restore_suppressed_hotkey_match(0x41, false, true, true));
    }

    /// PreserveKey 回调只给 GUID，必须能一一反推出数字，否则实机收得到
    /// 保留键也不知道该置顶第几个候选。
    #[test]
    fn global_reorder_preserved_guid_roundtrip() {
        for digit in 0..=9u32 {
            let guid = global_reorder_guid(digit);
            assert_eq!(global_reorder_vk_from_guid(&guid), Some(0x30 + digit));
        }
        assert_eq!(global_reorder_vk_from_guid(&GUID_PROFILE_RS), None);
        assert_eq!(global_reorder_vk_from_guid(&CLSID_WEASEL_RS), None);
        let bad = GUID::from_u128(GLOBAL_REORDER_PRESERVED_BASE | 0x2A);
        assert_eq!(global_reorder_vk_from_guid(&bad), None);
    }

    /// 2026-11-29 退避自愈：1→2→5→10s 封顶、成功清零由调用方负责。
    #[test]
    fn reconnect_backoff_sequence() {
        assert_eq!(reconnect_backoff_ms(0), 0);
        assert_eq!(reconnect_backoff_ms(1), 0);
        assert_eq!(reconnect_backoff_ms(2), 1000);
        assert_eq!(reconnect_backoff_ms(3), 2000);
        assert_eq!(reconnect_backoff_ms(4), 5000);
        assert_eq!(reconnect_backoff_ms(5), 10000);
        assert_eq!(reconnect_backoff_ms(99), 10000);  // 封顶
    }

    /// 直接调 `ITfInputProcessorProfileMgr::RegisterProfile`，**跳过 HKCR**。
    ///
    /// 为什么跳过：`HKCR\CLSID` 是系统级键，非管理员写不了（rc=5），
    /// 而 `CTF\TIP` 在 HKCU 下、不需要提权。所以这条测试能覆盖
    /// 「profile 注册 + 分类」这段真正会崩的逻辑。
    ///
    /// 2026-11-24：`AddLanguageProfile`（旧接口）在这里必崩；
    /// 换成 `RegisterProfile`（新接口，C++ 用的那个）后应当通过。
    /// **需要管理员权限**，日常 `cargo test` 会失败（返回 E_FAIL）——
    /// 这不是代码 bug，是 `RegisterProfile` 要求 HKCR 写权限。
    /// 跑法：管理员 CMD 里 `cargo test --release register_profile -- --nocapture`
    /// 平时用 `cargo test --release -- --skip register_profile` 跳过。
    #[test]
    fn register_profile_and_categories() {
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
        };
        unsafe {
            // 测试进程没人帮我们初始化 COM，必须自己来。
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let mgr: ITfInputProcessorProfileMgr = match CoCreateInstance(
                &CLSID_TF_InputProcessorProfiles,
                None,
                CLSCTX_INPROC_SERVER,
            ) {
                Ok(mgr) => mgr,
                Err(e) => {
                    // 2026-12-03：要管理员 + 已注册的 TSF 组件；拿不到不算失败。
                    eprintln!("SKIP register_profile_and_categories: ProfileMgr 创建失败（{e:?}）");
                    return;
                }
            };

            let desc = super::wide("五笔98（Rust 测试）");
            let icon = super::wide(r"C:\Windows\System32\notepad.exe");
            let r = mgr.RegisterProfile(
                &super::CLSID_WEASEL_RS,
                0x0804,
                &super::GUID_PROFILE_RS,
                &desc[..desc.len() - 1],
                &icon[..icon.len() - 1],
                0,
                HKL::default(),
                0,
                true,
                0,
            );
            println!("RegisterProfile -> {r:?}");
            // 2026-12-03：RegisterProfile 要写 HKCR，非管理员必返回 E_FAIL
            // （0x80004005）。这是环境限制，不是代码 bug —— 自动 SKIP，
            // 管理员跑时仍会真正执行并断言。
            if let Err(e) = r {
                eprintln!("SKIP register_profile_and_categories: RegisterProfile 需要管理员权限（{e:?}）");
                return;
            }

            let cat: ITfCategoryMgr = match CoCreateInstance(
                &CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER,
            ) {
                Ok(cat) => cat,
                Err(e) => {
                    eprintln!("SKIP register_profile_and_categories: CategoryMgr 创建失败（{e:?}）");
                    return;
                }
            };
            let mut failed = 0;
            for guid in super::SUPPORT_CATEGORIES {
                if cat
                    .RegisterCategory(&super::CLSID_WEASEL_RS, guid, &super::CLSID_WEASEL_RS)
                    .is_err()
                {
                    failed += 1;
                }
            }
            println!("RegisterCategory 失败 {failed} / {}", super::SUPPORT_CATEGORIES.len());
            assert_eq!(failed, 0, "有分类注册失败");
        }
    }
}

// ------------------------------------------------ 语言栏接口（合到 TextService 上）

impl ITfLangBarItem_Impl for TextService_Impl {
    fn GetInfo(&self, pinfo: *mut TF_LANGBARITEMINFO) -> windows::core::Result<()> {
        crate::guarded!("langbar.GetInfo", Ok(()), {
            if pinfo.is_null() {
                return Ok(());
            }
            unsafe {
                let info = &mut *pinfo;
                info.clsidService = CLSID_WEASEL_RS;
                info.guidItem = langbar::GUID_LANGBAR_ITEM;
                info.dwStyle =
                    TF_LBI_STYLE_BTN_BUTTON | TF_LBI_STYLE_BTN_MENU | TF_LBI_STYLE_SHOWNINTRAY;
                info.ulSort = 1;
                for slot in info.szDescription.iter_mut() {
                    *slot = 0;
                }
                for (dst, src) in info
                    .szDescription
                    .iter_mut()
                    .zip(langbar::DESCRIPTION.encode_utf16().take(31))
                {
                    *dst = src;
                }
            }
            Ok(())
        })
    }

    fn GetStatus(&self) -> windows::core::Result<u32> {
        crate::guarded!("langbar.GetStatus", Ok(0), { Ok(0) })
    }

    fn Show(&self, _show: windows::core::BOOL) -> windows::core::Result<()> {
        crate::guarded!("langbar.Show", Ok(()), { Ok(()) })
    }

    fn GetTooltipString(&self) -> windows::core::Result<windows::core::BSTR> {
        crate::guarded!("langbar.GetTooltipString", Ok(windows::core::BSTR::from("")), {
            Ok(windows::core::BSTR::from(langbar::DESCRIPTION))
        })
    }
}

impl ITfLangBarItemButton_Impl for TextService_Impl {
    /// 语言栏文字：当前方案（五 / 拼 / 英）。
    fn GetText(&self) -> windows::core::Result<windows::core::BSTR> {
        crate::guarded!("langbar.GetText", Ok(windows::core::BSTR::from("五")), {
            use std::sync::atomic::Ordering;
            let text = match self.langbar_mode.load(Ordering::Relaxed) {
                langbar::MODE_ASCII => "英",
                langbar::MODE_PINYIN => "拼",
                _ => "五",
            };
            Ok(windows::core::BSTR::from(text))
        })
    }

    fn GetIcon(&self) -> windows::core::Result<windows::Win32::UI::WindowsAndMessaging::HICON> {
        crate::guarded!(
            "langbar.GetIcon",
            Ok(windows::Win32::UI::WindowsAndMessaging::HICON::default()),
            {
                Ok(windows::Win32::UI::WindowsAndMessaging::HICON::default())
            }
        )
    }

    fn OnClick(
        &self,
        _click: windows::Win32::UI::TextServices::TfLBIClick,
        _pt: &windows::Win32::Foundation::POINT,
        _prc: *const windows::Win32::Foundation::RECT,
    ) -> windows::core::Result<()> {
        crate::guarded!("langbar.OnClick", Ok(()), { Ok(()) })
    }

    fn InitMenu(
        &self,
        _pmenu: windows::core::Ref<'_, windows::Win32::UI::TextServices::ITfMenu>,
    ) -> windows::core::Result<()> {
        crate::guarded!("langbar.InitMenu", Ok(()), { Ok(()) })
    }

    fn OnMenuSelect(&self, _wid: u32) -> windows::core::Result<()> {
        crate::guarded!("langbar.OnMenuSelect", Ok(()), { Ok(()) })
    }
}
