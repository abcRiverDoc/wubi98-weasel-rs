//! 服务端会话管理：每个前端连接一个会话，内含 Rust 决策内核 + Rime 引擎会话。
//!
//! 与 C++ `SessionStatusMap` 对齐：`ipc_id`（管道会话号）→ RimeSessionId + 样式/状态。
//! 这里额外持有 [`SessionState`]（R1 决策内核），让 `~`/`\`/F4 的决策真正由 Rust 接管。

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::fs;
use std::os::raw::{c_char, c_int};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use librime_next::c_api::{RimeApi, RimeCommit, RimeContext, RimeStatus};
use weasel_core::overrides::{apply_overrides, CandView};
use weasel_core::override_db;
use weasel_server_rs::digits::num_candidates;
use weasel_server_rs::keys::KeyEvent as DecideKeyEvent;
use weasel_server_rs::{Decision, KeyContext, SessionState};

use crate::ai_complete::{self, AiRuntime, AI_COMMENT, LOCAL_COMMENT};
use crate::ipc::utf16le_to_string;

/// Bool 兼容：RimeApi 用的是 `i32` 风格 Bool（0/1）。
const TRUE: i32 = 1;

/// fix49：最终显示快照里一行候选的来源。原生 Rime 候选、本地联想/AI 补全、
/// 命令直通车、覆盖库新增词（虚拟候选）可能同屏出现；删除/调序必须按来源处理，
/// 不能一律当成原生候选写覆盖库。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DisplayRowKind {
    Native,
    AiAssoc,
    Command,
    Virtual,
}

fn temp_path(name: &str) -> Option<PathBuf> {
    let dir = std::env::var("TEMP")
        .or_else(|_| std::env::var("TMP"))
        .unwrap_or_else(|_| r"C:\Windows\Temp".to_string());
    Some(PathBuf::from(dir).join(name))
}

/// 覆盖库路径。默认 `%APPDATA%\Rime\candidate_overrides.db`；
/// `WEASEL_OVERRIDE_DB` 非空时优先，供隔离探针复验而不碰用户真实库
/// （与 `weasel_core` 的 `dict_cli` 口径一致）。
fn override_db_path() -> String {
    if let Ok(p) = std::env::var("WEASEL_OVERRIDE_DB") {
        if !p.is_empty() {
            return p;
        }
    }
    let appdata = std::env::var("APPDATA").unwrap_or_default();
    if appdata.is_empty() {
        "Rime/candidate_overrides.db".to_string()
    } else {
        format!("{appdata}/Rime/candidate_overrides.db")
    }
}

fn wubi_table_path() -> Option<PathBuf> {
    let mut cands = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            cands.push(dir.join("data").join("98单字.txt"));
            cands.push(dir.join("98单字.txt"));
        }
    }
    // 影子服务端运行在 target/release，没有 data 目录；扫描实际安装目录。
    if let Ok(pf) = std::env::var("ProgramFiles") {
        let base = PathBuf::from(pf).join("Rime");
        let mut dirs: Vec<PathBuf> = fs::read_dir(&base)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.is_dir()
                    && p.file_name()
                        .and_then(|s| s.to_str())
                        .map_or(false, |s| s.starts_with("weasel-"))
            })
            .collect();
        dirs.sort();
        for dir in dirs.into_iter().rev() {
            cands.push(dir.join("data").join("98单字.txt"));
            cands.push(dir.join("98单字.txt"));
        }
    }
    cands.into_iter().find(|p| p.exists())
}

fn make_wubi_code_for_word(word: &str) -> String {
    static LOADED: OnceLock<bool> = OnceLock::new();
    let ok = *LOADED.get_or_init(|| {
        let Some(p) = wubi_table_path() else {
            return false;
        };
        weasel_core::wubi::load_table(&p.to_string_lossy()) > 0
    });
    if !ok {
        return String::new();
    }
    weasel_core::wubi::make_code(word)
}

/// 单个会话的 Rust 侧状态。
pub struct Session {
    /// Rime 引擎会话号（由 rime_api.create_session 返回；RimeSessionId = usize）。
    pub rime_id: usize,
    /// R1 决策内核（维护 `\` 数字模式 / `~` 以形查音 / 强制提交状态）。
    pub decide: SessionState,
    /// 前端 client info（用于 app 特定设置），暂存的原始 UTF-16 文本。
    pub client_info: String,
    /// 是否还没同步过样式（首次响应要带完整 style 段）。
    pub style_unsynced: bool,
    /// 显示序号 → Rime 原始序号（覆盖引擎重排后），供选候选翻译。
    pub remap: Vec<i32>,
    /// 虚拟候选（新增词）文本，按显示序号对齐。
    pub virtual_texts: Vec<String>,
    /// 显示高亮序号（覆盖引擎算出的显示位置）。
    pub display_highlight: usize,
    /// 方向键在纯显示层的高亮位置（虚拟候选 ↔ 原生候选之间移动时使用）。
    /// None = 完全由引擎高亮经 remap 推导。
    pub nav_display_highlight: Option<usize>,
    /// Ctrl+数字置顶后的粘性高亮词：对齐 C++ `CandidateOps::SetStickyHighlight`。
    /// 同一轮组合会连续取多次 context，一次性改高亮会被下一次 context 冲掉；
    /// 这里按会话记住「被顶上来的词」，每次生成候选都重新对准它。
    pub sticky_highlight: Option<String>,
}

/// 服务端全局状态：会话表 + RimeApi 函数指针表。
///
/// RimeApi 是进程内 `librime-next` 的（`rime_get_api()` 返回的静态表），
/// 所有调用都在本进程完成，不经过任何 DLL FFI，也没有跨进程状态。
/// 引擎会话是否仍存活（`rime_get_status` 对已回收会话返回 0；成功则立即归还 C 字符串）。
fn rime_session_alive(api: &RimeApi, rid: usize) -> bool {
    if rid == 0 {
        return false;
    }
    let (Some(get_status), Some(free_status)) = (api.get_status, api.free_status) else {
        // 拿不到状态接口时无法判定，保守按存活处理（不重建）。
        return true;
    };
    let mut st = RimeStatus {
        data_size: std::mem::size_of::<RimeStatus>() as c_int,
        schema_id: std::ptr::null_mut(),
        schema_name: std::ptr::null_mut(),
        is_disabled: 0,
        is_composing: 0,
        is_ascii_mode: 0,
        is_full_shape: 0,
        is_simplified: 0,
        is_traditional: 0,
        is_ascii_punct: 0,
    };
    let ok = unsafe { get_status(rid, &mut st) } != 0;
    if ok {
        unsafe { free_status(&mut st) };
    }
    ok
}

pub struct ServerState {
    pub api: &'static RimeApi,
    pub sessions: HashMap<u32, Session>,
    /// 单调递增的 ipc_id（C++ 用 session 内部计数，这里等价）。
    next_id: u32,
    /// 每个会话各自的待强制提交项（虚拟候选 / 命令 token）。
    /// fix46：旧实现是跨会话共享的单个 `forced_commit`，多窗口宿主里 A 会话选中
    /// 虚拟候选后若 B 会话的按键先到 respond_now，就会把 A 的文本提交进 B 的窗口。
    /// 现在按 IPC 会话号隔离，只有本会话能取走/清空；会话销毁时一并清理。
    forced_commits: HashMap<u32, String>,
    /// 以形查音索引是否已加载。
    zhuyin_loaded: bool,
    /// 维护模式标记 + 置位时刻（fix46：安装器异常退出没发 EndMaintenance 时自动过期）。
    in_maintenance: bool,
    maintenance_since: Option<Instant>,
    /// 上次定期会话对账清理的时刻（fix46：TSF 从不发 FocusOut，改由 StartSession 低频兜底）。
    last_cleanup: Option<Instant>,
    /// 最近一次有效会话的托盘状态。C++ `WeaselTrayIconState::From` 会把
    /// 每个会话状态留在 `m_session_status_map`；Rust 的 IPC 会话在 FocusOut
    /// 后会被 EndSession 删除，若没有这份缓存，托盘异步刷新就会读到
    /// 「无会话」并回退成默认猫/中文，表现为 Shift 切英后图标不跟着变。
    last_tray_ascii: bool,
    last_tray_disabled: bool,
    last_tray_schema: String,
    /// 当前方案 id（英文方案 easy_en 要显示「英」图标，与 ascii_mode 无关）。
    last_tray_schema_id: String,
    /// 最近有按键活动的会话 id。多会话宿主（WorkBuddy/Electron 会为每个窗口
    /// 建会话）下，托盘必须跟随「正在打字」的那个会话，不能用 sessions.keys().max()
    /// —— 那会取到别窗口的旧 ascii_mode，表现为 Shift 后图标不变。
    last_active_session: u32,
    /// AI 整句补全运行时（仅本地回环，模型未就绪时静默降级）。
    pub ai: AiRuntime,
    /// 最近一次按键时间，用于判断「打字结束」。
    pub last_key: Instant,
    /// 当前 AI 补全对应的上下文签名（前文|preedit|候选），防止旧补全误上屏。
    pub ai_signature: Option<String>,
    /// fix63：AI 候选显示稳定器。每个会话记录上一次「实际显示出去的 AI 候选文本」
    /// 与其定稿时刻；`ai_poll_response` 用 `ai_display_allowed` 决定是否让新结果
    /// 立刻替换显示（防「变化太快、没看清就变到下一个」）。
    pub ai_shown_texts: HashMap<u32, Vec<String>>,
    /// fix63：上一次「实际换了显示内容」的时刻。
    pub ai_shown_at: HashMap<u32, Instant>,
    /// fix63：同一批文本内「只增不换」的起始时刻（供 CAP 放宽）。
    pub ai_shown_count_at: HashMap<u32, Instant>,
    /// 每个会话「已上屏的前文」，供 AI 续写参考（只取末尾 HISTORY_LIMIT 字）。
    /// 句末标点上屏时清零，开启新一轮。键是 IPC 会话号。
    pub ai_history: HashMap<u32, String>,
    /// fix37：处于隐私输入框（无痕窗口 IS_PRIVATE）的会话。开启后引擎 private_mode
    /// 不学词、不写调序覆盖、不记 AI 历史、不响应 AI 补全；离开或会话销毁时移除。
    private_sessions: HashSet<u32>,
    /// 2026-12-22 借鉴极点五笔「非常用字」：每个会话被压制的候选栈，
    /// 元素为 (text, code, schema_id)。Ctrl+Shift+数字压制时入栈，
    /// Ctrl+Alt+Shift+数字恢复时出栈并清掉覆盖库 Delete 记录（开关键语义）。
    pub suppressed_stack: HashMap<u32, Vec<(String, String, String)>>,
    /// fix31（借鉴 WindInput b54653e0）：切方案/引擎重建后清空组合，
    /// 并通过响应通知 TSF 主动 EndComposition，避免嵌入编码残留在宿主里。
    pub drop_composition: bool,
    /// fix74：陈桥式用户语句库（上屏自动积累 + 关联语句提示，融入 AI 补全快通道）。
    pub sentences: crate::sentence_memory::SentenceMemory,
    /// fix74：当前展示的语句提示整句 = (会话 id, 已上屏前文 + 提示续写)。
    /// 供 `Ctrl+.` 取整句 / `Ctrl+,` 逐字加长 + 空格取前缀，不占符号键。
    pub sentence_hint: Option<(u32, String)>,
    /// fix74：`Ctrl+,` 逐字加长时的当前前缀字数。
    pub sentence_prefix_len: usize,
    /// fix75：上一次展示 AI 行时的原生首选候选（用户即将上屏的内容）与补全文本。
    /// 首选上屏后把仍贴合新前文的续写结转为「上屏后语句提示」，避免补全闪没。
    pub last_top1: HashMap<u32, String>,
    pub last_ai_texts: HashMap<u32, Vec<String>>,
    /// fix75：结转待延续的语句提示，键为 (会话, 新签名)。
    pub ai_carry_over: HashMap<u32, (String, Vec<String>)>,
}

/// C++ `expand_ibus_modifier()` 的等价实现。
///
/// 前端/ibus 把 Release 放在 16 位 mask 的 bit14；librime 的 `KeyEvent`
/// 用 32 位 mask，Release 在 bit30。C++ `RimeWithWeasel.cpp:75` 调用
/// `(m & 0xff) | ((m & 0xff00) << 16)` 做转换。Rust 服务端此前直接把
/// 16 位 mask 交给引擎，keyup 被当成新的 keydown —— 打 d 再打 d 得到 ddd，
/// 同时引发按键丢失与延迟。这里按 C++ 原样转换。
fn expand_ibus_modifier(mask: u16) -> u32 {
    let m = mask as u32;
    (m & 0xff) | ((m & 0xff00) << 16)
}

/// 服务端启动时的会话 ID 起点。
///
/// 2026-12-06 故障：服务端重启后 ID 又从 1 开始，而 TSF 前端的 `echo()`
/// 只检查“该 ID 在当前服务端是否存在”。旧会话 ID 撞上新会话后，按键会
/// 打进别的会话，表现就是候选全错。起点抬到 0x10000 以上并掺入启动时间，
/// 让旧 ID 落空，TSF 自愈逻辑会重新 `start_session()` 拿到正确会话。
fn initial_session_id() -> u32 {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u32)
        .unwrap_or(1);
    ((ms & 0x7fff_ffff) | 0x0001_0000).max(1)
}

/// fix46：维护态超时秒数。部署/更新正常只需几秒；安装器异常退出漏发 EndMaintenance 时，
/// 超过该时长自动认为维护结束，托盘恢复可用（不再永久 disabled）。
const MAINTENANCE_STALE_SECS: u64 = 300;

/// 维护态是否仍然有效（纯函数便于单测）：要求置位、有起始时刻、且未超时。
fn maintenance_still_active(flag: bool, since: Option<Instant>) -> bool {
    flag && since.is_some_and(|t| t.elapsed() < Duration::from_secs(MAINTENANCE_STALE_SECS))
}

/// 压制栈恢复位置：pos==0 → 栈顶（最近压制）；pos==N>0 → 倒数第 N 条；越界返回 None。
/// 抽成纯函数便于单测（极点「Ctrl+Shift+序号」开关语义）。
fn suppressed_restore_index(len: usize, pos: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    if pos == 0 {
        return Some(len - 1);
    }
    // pos==N 表示倒数第 N 条，N 必须 <= len；越界返回 None。
    if pos > len {
        return None;
    }
    Some(len - pos)
}

impl ServerState {
    /// 用进程内引擎的 RimeApi 构造服务端状态，并完成 `setup` + `initialize`。
    pub fn new() -> Option<Self> {
        let api = librime_next::c_api::rime_get_api();
        // SAFETY: rime_get_api 返回进程内静态表，生命周期为 'static。
        let api: &'static RimeApi = unsafe { &*api };
        if api.data_size == 0 {
            return None;
        }
        let mut st = Self {
            api,
            sessions: HashMap::new(),
            next_id: initial_session_id(),
            forced_commits: HashMap::new(),
            zhuyin_loaded: false,
            in_maintenance: false,
            maintenance_since: None,
            last_cleanup: None,
            last_tray_ascii: false,
            last_tray_disabled: false,
            last_tray_schema: String::new(),
            last_tray_schema_id: String::new(),
            last_active_session: 0,
            ai: AiRuntime::from_env(),
            last_key: Instant::now(),
            ai_signature: None,
            ai_shown_texts: HashMap::new(),
            ai_shown_at: HashMap::new(),
            ai_shown_count_at: HashMap::new(),
            ai_history: HashMap::new(),
            private_sessions: HashSet::new(),
            suppressed_stack: HashMap::new(),
            drop_composition: false,
            sentences: crate::sentence_memory::SentenceMemory::new(
                crate::sentence_memory::SentenceMemory::default_path(),
            ),
            sentence_hint: None,
            sentence_prefix_len: 0,
            last_top1: HashMap::new(),
            last_ai_texts: HashMap::new(),
            ai_carry_over: HashMap::new(),
        };
        st.initialize_engine();
        // 以形查音索引：C++ 在首次用到时懒加载；这里在启动时加载一次，
        // 路径口径与 `WeaselUserDataPath()` 一致（%APPDATA%\Rime）。
        {
            let appdata = std::env::var("APPDATA").unwrap_or_default();
            let user_dir = if appdata.is_empty() {
                "Rime".to_string()
            } else {
                format!("{appdata}/Rime")
            };
            if let Ok(c_dir) = CString::new(user_dir.as_str()) {
                st.zhuyin_loaded = librime_next::c_api::rime_zhuyin_load(c_dir.as_ptr()) > 0;
            }
        }
        // 打开候选覆盖库（与 C++ Initialize 里的 OverrideDBInstance().Open 对齐）。
        // WEASEL_OVERRIDE_DB 与 dict_cli 同口径，供隔离探针用独立库复验，
        // 不污染用户真实 candidate_overrides.db。
        override_db::open(&override_db_path());
        Some(st)
    }

    fn initialize_engine(&mut self) {
        let api = self.api;
        let Some(setup) = api.setup else { return };
        let Some(initialize) = api.initialize else { return };

        // traits 全部用 CString 持有到 setup 返回（C++ 也是栈上 string，setup 内拷贝）。
        let appdata = std::env::var("APPDATA").unwrap_or_default();
        let user_dir = if appdata.is_empty() {
            "Rime".to_string()
        } else {
            format!("{appdata}/Rime")
        };
        // 程序数据目录：优先当前 exe 同级 data，退化到已知安装目录。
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
        let c_ver = CString::new("1.0.0").unwrap_or_default();
        let c_app = CString::new("rime.weasel").unwrap_or_default();

        // RimeTraits 默认全 0，逐字段填（顺序对齐 rime_api.h）。
        let mut traits = librime_next::c_api::RimeTraits {
            data_size: std::mem::size_of::<librime_next::c_api::RimeTraits>() as c_int,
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

    /// 新建会话。body 是前端传来的 UTF-16LE client info。
    pub fn add_session(&mut self, body: &[u8]) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let rime_id = self
            .api
            .create_session
            .map(|f| unsafe { f() })
            .unwrap_or(0);
        let client_info = if body.len() >= 12 {
            utf16le_to_string(&body[12..])
        } else {
            String::new()
        };
        self.sessions.insert(
            id,
            Session {
                rime_id,
                decide: weasel_server_rs::default_session(),
                client_info,
                style_unsynced: true,
                remap: Vec::new(),
                virtual_texts: Vec::new(),
                display_highlight: 0,
                nav_display_highlight: None,
                sticky_highlight: None,
            },
        );
        id
    }

    pub fn remove_session(&mut self, id: u32) -> u32 {
        // 会话销毁前把最后状态留在缓存里，供托盘异步刷新继续显示。
        self.remember_tray_snapshot();
        self.private_sessions.remove(&id);
        self.ai_history.remove(&id);
        // fix63：会话销毁时清掉它的 AI 显示稳定器状态，避免 ID 复用串味。
        self.ai_shown_texts.remove(&id);
        self.ai_shown_at.remove(&id);
        self.ai_shown_count_at.remove(&id);
        self.suppressed_stack.remove(&id);
        self.forced_commits.remove(&id);
        if let Some(s) = self.sessions.remove(&id) {
            if let Some(f) = self.api.destroy_session {
                unsafe { f(s.rime_id) };
            }
            1
        } else {
            0
        }
    }

    pub fn find_session(&self, id: u32) -> u32 {
        if self.sessions.contains_key(&id) { 1 } else { 0 }
    }

    /// 取会话的 rime_id（不存在返回 0）。
    pub fn rime_id(&self, id: u32) -> usize {
        self.sessions.get(&id).map(|s| s.rime_id).unwrap_or(0)
    }

    /// 在会话上做一次按键决策；返回 `handled` 与可能的 forced_commit。
    ///
    /// 顺序与 C++ `ProcessKeyEvent` 一致：先 R1 决策内核，认领则不再进 Rime；
    /// 否则把键交给引擎 `process_key`。
    pub fn process_key(&mut self, id: u32, keycode: u16, mask: u16, composition_empty: bool, highlight: usize) -> (bool, Option<String>) {
        let session = match self.sessions.get_mut(&id) {
            Some(s) => s,
            None => return (false, None),
        };
        let dev_key = DecideKeyEvent::new(keycode as u32, mask as u32);
        let decision = session.decide.process_key(
            dev_key,
            KeyContext {
                composition_empty,
                highlight,
            },
        );
        match decision {
            Decision::PassToEngine => {
                let handled = self
                    .api
                    .process_key
                    .map(|f| unsafe {
                        f(
                            session.rime_id,
                            keycode as c_int,
                            expand_ibus_modifier(mask) as c_int,
                        )
                    })
                    .unwrap_or(0)
                    != 0;
                (handled, None)
            }
            Decision::Handled {
                forced_commit,
                clear_composition,
                switch_schema: _,
                ..
            } => {
                if clear_composition {
                    if let Some(f) = self.api.clear_composition {
                        unsafe { f(session.rime_id) };
                    }
                }
                if let Some(text) = forced_commit {
                    // fix46：按会话隔离，避免多窗口宿主里被别的会话的 respond_now 取走。
                    self.set_forced_commit(id, text.clone());
                    return (true, Some(text));
                }
                (true, None)
            }
        }
    }

    /// 读 commit（引擎），返回文本。调用方负责释放（这里立即拷成 Rust String 后 free）。
    pub fn take_commit(&self, id: u32) -> Option<String> {
        let rid = self.rime_id(id);
        if rid == 0 {
            return None;
        }
        let get_commit = self.api.get_commit?;
        let free_commit = self.api.free_commit?;
        let mut commit = RimeCommit {
            data_size: std::mem::size_of::<RimeCommit>() as c_int,
            text: std::ptr::null_mut(),
        };
        let ok = unsafe { get_commit(rid, &mut commit) };
        if ok == 0 || commit.text.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(commit.text) }
            .to_string_lossy()
            .into_owned();
        unsafe { free_commit(&mut commit) };
        if s.is_empty() { None } else { Some(s) }
    }

    /// 把一段实际上屏文本并入该会话的 AI 续写前文。
    /// 句末标点上屏会清零历史并清掉旧 AI 缓存/签名（开启新一轮）。
    pub fn record_ai_history(&mut self, id: u32, committed: &str) {
        if committed.is_empty() || self.is_private(id) {
            return;
        }
        let mut ended = false;
        {
            let h = self.ai_history.entry(id).or_default();
            if crate::ai_complete::is_sentence_end(committed) {
                h.clear();
                ended = true;
            } else {
                h.push_str(committed);
                let n = h.chars().count();
                if n > crate::ai_complete::HISTORY_LIMIT {
                    let rest: String = h.chars().skip(n - crate::ai_complete::HISTORY_LIMIT).collect();
                    *h = rest;
                }
            }
        }
        if ended {
            // 新一轮：作废上一轮的补全与签名，避免旧 AI 行残留到新句。
            self.ai.clear();
            self.ai_signature = None;
        }
    }

    pub fn ai_history_of(&self, id: u32) -> String {
        self.ai_history.get(&id).cloned().unwrap_or_default()
    }

    /// 读 status，返回 (composing, ascii_mode, disabled, full_shape, schema_id)。
    pub fn status(&self, id: u32) -> (bool, bool, bool, bool, String) {
        let rid = self.rime_id(id);
        if rid == 0 {
            return (false, false, false, false, String::new());
        }
        let (Some(get_status), Some(free_status)) = (self.api.get_status, self.api.free_status) else {
            return (false, false, false, false, String::new());
        };
        let mut st = RimeStatus {
            data_size: std::mem::size_of::<RimeStatus>() as c_int,
            schema_id: std::ptr::null_mut(),
            schema_name: std::ptr::null_mut(),
            is_disabled: 0,
            is_composing: 0,
            is_ascii_mode: 0,
            is_full_shape: 0,
            is_simplified: 0,
            is_traditional: 0,
            is_ascii_punct: 0,
        };
        let ok = unsafe { get_status(rid, &mut st) };
        if ok == 0 {
            return (false, false, false, false, String::new());
        }
        let schema = if st.schema_id.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(st.schema_id) }.to_string_lossy().into_owned()
        };
        let r = (
            st.is_composing != 0,
            st.is_ascii_mode != 0,
            st.is_disabled != 0,
            st.is_full_shape != 0,
            schema,
        );
        unsafe { free_status(&mut st) };
        r
    }

    /// 读 context（预编辑 + 候选文本 + 高亮）。返回结构供响应序列化。
    pub fn context(&self, id: u32) -> ContextSnapshot {
        let rid = self.rime_id(id);
        if rid == 0 {
            return ContextSnapshot::default();
        }
        let (Some(get_context), Some(free_context)) = (self.api.get_context, self.api.free_context) else {
            return ContextSnapshot::default();
        };
        let mut ctx = RimeContext {
            data_size: std::mem::size_of::<RimeContext>() as c_int,
            composition: librime_next::c_api::RimeComposition {
                length: 0,
                cursor_pos: 0,
                sel_start: 0,
                sel_end: 0,
                preedit: std::ptr::null_mut(),
            },
            menu: librime_next::c_api::RimeMenu {
                page_size: 0,
                page_no: 0,
                is_last_page: 0,
                highlighted_candidate_index: 0,
                num_candidates: 0,
                candidates: std::ptr::null_mut(),
                select_keys: std::ptr::null_mut(),
            },
            commit_text_preview: std::ptr::null_mut(),
            select_labels: std::ptr::null_mut(),
        };
        let ok = unsafe { get_context(rid, &mut ctx) };
        if ok == 0 {
            return ContextSnapshot::default();
        }
        let preedit = if ctx.composition.preedit.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(ctx.composition.preedit) }
                .to_string_lossy()
                .into_owned()
        };
        let mut candidates = Vec::new();
        let mut comments = Vec::new();
        let mut labels = Vec::new();
        let has_select_labels = !ctx.select_labels.is_null();
        if !ctx.menu.candidates.is_null() {
            for i in 0..ctx.menu.num_candidates.max(0) as usize {
                let cand = unsafe { &*ctx.menu.candidates.add(i) };
                if cand.text.is_null() {
                    continue;
                }
                candidates.push(
                    unsafe { CStr::from_ptr(cand.text) }.to_string_lossy().into_owned(),
                );
                comments.push(if cand.comment.is_null() {
                    String::new()
                } else {
                    unsafe { CStr::from_ptr(cand.comment) }
                        .to_string_lossy()
                        .into_owned()
                });
                // 与 C++ `_GetCandidateInfo()` 一致：有 select_labels 时用显示序号
                // （调序后屏幕序号与 Rime 原始序号不同），否则读 select_keys。
                let fallback = char::from(b'0' + ((i + 1) % 10) as u8).to_string();
                let label = if has_select_labels {
                    fallback
                } else if !ctx.menu.select_keys.is_null() {
                    let key = unsafe { *ctx.menu.select_keys.add(i) } as u8;
                    String::from_utf8_lossy(&[key]).into_owned()
                } else {
                    fallback
                };
                labels.push(label);
            }
        }
        let snap = ContextSnapshot {
            preedit,
            caret_pos: ctx.composition.cursor_pos.max(0) as usize,
            sel_start: ctx.composition.sel_start.max(0) as usize,
            sel_end: ctx.composition.sel_end.max(0) as usize,
            highlighted: ctx.menu.highlighted_candidate_index.max(0) as usize,
            current_page: ctx.menu.page_no,
            total_pages: 0,
            is_last_page: ctx.menu.is_last_page != 0,
            candidates,
            comments,
            labels,
            remap: Vec::new(),
            virtual_texts: Vec::new(),
        };
        unsafe { free_context(&mut ctx) };
        snap
    }

    /// 虚拟候选（C++ `_GetCandidateInfo` 的两个优先分支）：
    /// * `\` 大写数字：数字串 → 4 条候选；
    /// * `~` 以形查音：Rime 本页 0 候选时，用 Rust 索引按编码查字 + 拼音注释。
    ///
    /// 返回 `(候选文本, 注释)`；注释目前只有以形查音有值。
    pub fn virtual_candidates(&self, id: u32, base: &ContextSnapshot) -> Option<(Vec<String>, Vec<String>)> {
        let sess = self.sessions.get(&id)?;
        if sess.decide.num.active && !sess.decide.num.buf.is_empty() {
            let texts = num_candidates(&sess.decide.num.buf);
            if texts.is_empty() {
                return None;
            }
            let comments = vec![String::new(); texts.len()];
            return Some((texts, comments));
        }
        if sess.decide.zhuyin.active {
            let code: String = base
                .preedit
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .flat_map(|c| c.to_lowercase())
                .collect();
            if code.is_empty() {
                return None;
            }
            let c_code = CString::new(code).ok()?;
            let raw = librime_next::c_api::rime_zhuyin_lookup(c_code.as_ptr());
            if raw.is_null() {
                return None;
            }
            let text = unsafe { CStr::from_ptr(raw) }.to_string_lossy().into_owned();
            librime_next::c_api::rime_zhuyin_free(raw);
            let mut texts = Vec::new();
            let mut comments = Vec::new();
            // 与 C++ `_GetCandidateInfo()` 一致：以形查音一页最多 9 条，
            // 再多会把候选窗撑高、字号被压小。
            for line in text.lines().take(9) {
                let (word, pinyin) = line.split_once('\t').unwrap_or((line, ""));
                if word.is_empty() {
                    continue;
                }
                texts.push(word.to_string());
                comments.push(pinyin.to_string());
            }
            if texts.is_empty() {
                return None;
            }
            return Some((texts, comments));
        }
        None
    }

    /// 命令直通车候选：编码精确命中命令表时，显示 label，但虚拟上屏文本是 token。
    /// 888：对齐 C++ `_GetCandidateInfo` 的命令分支，优先级在 `\` / `~` 专用通道之后、
    /// Rime 原生候选之前。
    fn command_candidate(&self, id: u32, base: &ContextSnapshot) -> Option<(String, String)> {
        let sess = self.sessions.get(&id)?;
        if sess.decide.num.active || sess.decide.zhuyin.active {
            return None;
        }
        let code: String = base
            .preedit
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .flat_map(|c| c.to_lowercase())
            .collect();
        if code.is_empty() {
            return None;
        }
        crate::command_direct::match_code(&code)
    }

    /// 把虚拟候选写进快照（label / remap / virtual_texts 与 C++ 一致）。
    fn apply_virtual_snapshot(snap: &mut ContextSnapshot, texts: Vec<String>, comments: Vec<String>) {
        let n = texts.len();
        snap.candidates = texts.clone();
        snap.comments = comments;
        snap.labels = (0..n)
            .map(|i| char::from(b'0' + ((i + 1) % 10) as u8).to_string())
            .collect();
        snap.highlighted = 0;
        snap.current_page = 0;
        snap.total_pages = 0;
        snap.is_last_page = true;
        snap.remap = vec![-1; n];
        snap.virtual_texts = texts;
    }

    /// Ctrl+数字置顶后的粘性高亮：按文本在当前显示顺序里重新定位。
    /// 对齐 C++ `_GetCandidateInfo` 的 `GetStickyHighlight` 段（RimeWithWeasel.cpp:1642）。
    fn sticky_display_index(candidates: &[String], sticky: Option<&String>) -> Option<usize> {
        let sticky = sticky?;
        if sticky.is_empty() {
            return None;
        }
        candidates.iter().position(|t| t == sticky)
    }

    /// 带候选覆盖的 context：把 Rime 原始候选 + 当前方案的覆盖记录喂给 Rust 覆盖引擎
    /// （`apply_overrides`，与 C++ `OverrideEngine.cpp` 优先调的 Rust 实现同源），
    /// 得到重排后的显示顺序 + remap，并存进会话供选候选翻译。
    ///
    /// 等价 C++ `_GetCandidateInfo()` 的覆盖段（RimeWithWeasel.cpp:1586-1676）。
    fn context_with_overrides_inner(&mut self, id: u32) -> ContextSnapshot {
        let mut snap = self.context(id);
        if let Some((texts, comments)) = self.virtual_candidates(id, &snap) {
            let zhuyin_active = self
                .sessions
                .get(&id)
                .map(|x| x.decide.zhuyin.active)
                .unwrap_or(false);
            if zhuyin_active && !snap.preedit.starts_with("〔以形查音〕") {
                snap.preedit = format!("〔以形查音〕{}", snap.preedit);
            }
            Self::apply_virtual_snapshot(&mut snap, texts, comments);
            let sticky = self
                .sessions
                .get(&id)
                .and_then(|s| s.sticky_highlight.as_ref())
                .cloned();
            if let Some(idx) = Self::sticky_display_index(&snap.candidates, sticky.as_ref()) {
                snap.highlighted = idx;
            }
            if let Some(sess) = self.sessions.get_mut(&id) {
                sess.remap = snap.remap.clone();
                sess.virtual_texts = snap.virtual_texts.clone();
                sess.display_highlight = snap.highlighted;
            }
            return snap;
        }
        if snap.candidates.is_empty() {
            return snap;
        }
        // 当前 schema_id（覆盖库按方案分组）。
        let schema_id = self.status(id).4;
        if schema_id.is_empty() {
            return snap;
        }
        // 当前编码：从 preedit 过滤字母/数字（与 C++ 1560-1574 一致）。
        let mut code = String::new();
        for c in snap.preedit.chars() {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_alphanumeric() {
                code.push(c);
            }
        }
        let four_code = is_four_code_wubi(&code);

        // 覆盖记录：override_db::Record → overrides::Record。
        let db_recs = override_db::query_schema(&schema_id);
        let recs: Vec<weasel_core::overrides::Record> = db_recs
            .into_iter()
            .map(|r| r.into_override())
            .collect();
        if recs.is_empty() {
            demote_full_single_after_overrides(&mut snap, four_code);
            return snap;
        }

        // Rime 原始候选 → CandView。
        let page: Vec<CandView> = snap
            .candidates
            .iter()
            .enumerate()
            .map(|(i, t)| CandView {
                text: t.clone(),
                rime_index: i as i32,
            })
            .collect();
        let rime_highlight_before = snap.highlighted;
        let res = apply_overrides(&page, &recs, snap.highlighted as i32, &code);

        // 写回显示顺序：新增词（rime_index<0）文本直接用 ordered[i].text。
        let mut new_cands = Vec::with_capacity(res.ordered.len());
        let mut new_comments = Vec::with_capacity(res.ordered.len());
        let mut new_labels = Vec::with_capacity(res.ordered.len());
        let mut virtual_texts = Vec::with_capacity(res.ordered.len());
        for (display, c) in res.ordered.iter().enumerate() {
            let label = char::from(b'0' + ((display + 1) % 10) as u8).to_string();
            if c.rime_index < 0 {
                new_cands.push(c.text.clone());
                new_comments.push(String::new());
                new_labels.push(label);
                virtual_texts.push(c.text.clone());
            } else {
                let idx = c.rime_index as usize;
                new_cands.push(
                    snap.candidates
                        .get(idx)
                        .cloned()
                        .unwrap_or_else(|| c.text.clone()),
                );
                new_comments.push(snap.comments.get(idx).cloned().unwrap_or_default());
                new_labels.push(label);
                virtual_texts.push(String::new());
            }
        }
        snap.candidates = new_cands;
        snap.comments = new_comments;
        snap.labels = new_labels;
        snap.remap = res.remap;
        snap.virtual_texts = virtual_texts;
        snap.highlighted = res.highlighted.max(0) as usize;

        // 对齐 C++ RimeWithWeasel.cpp:1638：RIME 报高亮第 0 条（刚起手、没按方向键）
        // 时，显示高亮统一给第 0 位，语义上是「当前选中显示第一项」。否则覆盖把首条
        // 换序后（如 scnt：权属↔可能性），按 rime_index==0 找显示位置会得到 1，
        // 空格就提交第二项「可能性」——用户抱怨的「scnt 空格上屏第二个」。
        if !snap.candidates.is_empty() && rime_highlight_before == 0 {
            snap.highlighted = 0;
        }

        // 1.0.0：页外置顶注入已移到引擎候选流头部（见 librime_next::pin），
        // 服务端这里只做页内覆盖重排。置顶词由 Menu::page() 按全量序列分页，
        // 不再每页插一次页首（用户指出「翻页后置顶词还固定在第一」）。

        // C++ `_GetCandidateInfo` 的粘性高亮段：调序后同一轮组合会连续取好几次
        // context，一次性写 RIME 高亮会在下一次 context 被冲掉；这里按文本重新
        // 对准被顶上来的词，避免「这次置顶生效、下一帧高亮又跳回去」。
        let sticky = self
            .sessions
            .get(&id)
            .and_then(|s| s.sticky_highlight.as_ref())
            .cloned();
        if let Some(idx) = Self::sticky_display_index(&snap.candidates, sticky.as_ref()) {
            snap.highlighted = idx;
        }

        // 1.0.0：方向键可能在「虚拟候选（自造词）↔ 原生候选」之间移动。
        // 这类目标没有对应的引擎 rime_index，或映射回同一个引擎序号（加词插
        // 首位时原生首位仍被引擎报为 0），只能记住显示层高亮，重算 context
        // 后再按显示序号落回去；组合清空时由 ProcessKey 清除。
        let nav_override = self
            .sessions
            .get(&id)
            .and_then(|s| s.nav_display_highlight);
        if let Some(idx) = nav_override {
            if idx < snap.candidates.len() {
                snap.highlighted = idx;
            } else if let Some(sess) = self.sessions.get_mut(&id) {
                sess.nav_display_highlight = None;
            }
        }

        // fix34：覆盖层之后终局沉底（防人工置顶单字插回首位），再存会话。
        demote_full_single_after_overrides(&mut snap, four_code);

        // 存进会话，供后续独立命令 select_candidate / highlight_candidate 翻译显示序号。
        if let Some(sess) = self.sessions.get_mut(&id) {
            sess.remap = snap.remap.clone();
            sess.virtual_texts = snap.virtual_texts.clone();
            sess.display_highlight = snap.highlighted;
        }
        snap
    }

    /// 带候选覆盖的 context。
    ///
    /// 2026-12-13 修复：命令直通车**不再整页替换**原生候选。用户把 `qq` 配成
    /// 命令后，`qq` 本身仍是正常五笔编码，原生候选必须照常显示；命令候选
    /// 追加在页尾，默认高亮保持第 0 条原生候选，按方向键/数字键都能选中命令。
    pub fn context_with_overrides(&mut self, id: u32) -> ContextSnapshot {
        let snap = self.context_native_with_overrides(id);
        self.context_with_overrides_from_native(id, snap)
    }

    /// fix31：把「原生快照」到「AI/命令/覆盖后的最终显示快照」拆成独立函数。
    /// `ai_poll_response` 已先取过一次 native 快照算签名，可直接复用它，
    /// 避免一帧内两次完整引擎 get_context（原来每 200ms 轮询都读双份）。
    pub fn context_with_overrides_from_native(
        &mut self,
        id: u32,
        mut snap: ContextSnapshot,
    ) -> ContextSnapshot {
        self.append_ai_candidate(id, &mut snap);
        snap
    }

    /// 只含原生候选 + 命令候选（不含 AI）。AI 轮询计算 signature / prompt 必须用它：
    /// AI 候选插到前三后若再被当成「首候选」，signature 会在 AI 文本与原首候选之间来回跳，
    /// 导致重复请求且 AI 行时有时无。
    pub fn context_native_with_overrides(&mut self, id: u32) -> ContextSnapshot {
        // 方向键可能刚把高亮推到「原生页尾之后」——那正是命令项的位置。
        // inner 在追加前会因为越界清掉 nav_display_highlight，先留一份。
        let nav_before = self.sessions.get(&id).and_then(|s| s.nav_display_highlight);
        let mut snap = self.context_with_overrides_inner(id);
        self.append_command_candidate(id, &mut snap, nav_before);
        snap
    }

    /// 把 AI 整句补全（一次 1~3 条）放进候选区。绝不自动上屏。
    ///
    /// 2026-12-19 用户定案：
    /// * AI 一次给 2~3 条候选（命中率比单条高）；
    /// * 原生候选没满（< 9 个）时追加到空闲数字位；
    /// * 原生候选已满/超过 9 个时，AI 候选延迟后直接显示在前三（挤掉页尾原生，
    ///   总行数仍不超过 10 个数字位；高亮落在第一条原生候选上，空格行为不变）。
    fn append_ai_candidate(&mut self, id: u32, snap: &mut ContextSnapshot) {
        let Some(sig) = self.ai_signature.clone() else { return };
        // fix48：模型结果未到达时回落到本地零延迟联想（快通道）。
        let Some(ai) = self.ai.take_display(id, &sig) else { return };
        let texts: Vec<String> = ai
            .texts
            .iter()
            .filter(|t| !t.is_empty() && !t.contains('\n'))
            .take(3)
            .cloned()
            .collect();
        let tokens: Vec<String> = ai.tokens.iter().take(texts.len()).cloned().collect();
        if texts.is_empty() || tokens.len() != texts.len() {
            return;
        }
        // fix63（用户：「ai 候选变化太快，没看清楚就变动到下一个了」）：
        // 稳定器在这一层把关 —— 若候选新文本会让「已经显示出来的 AI 行」变掉/消失，
        // 且还在最短稳定期内，则本次**不替换显示**（保持上一批，防止闪变）。
        // 允许的情况：同一批文本只增不改（过了 CAP 放宽后）、或已过稳定期。
        {
            let prev = self.ai_shown_texts.get(&id).cloned().unwrap_or_default();
            let last_change = self
                .ai_shown_at
                .get(&id)
                .map(|t| t.elapsed().as_millis())
                .unwrap_or(u128::MAX);
            let count_changed = self
                .ai_shown_count_at
                .get(&id)
                .map(|t| t.elapsed().as_millis())
                .unwrap_or(u128::MAX);
            // fix82：带上「距最后一次用户按键」的毫秒数 → 用户在交互窗口内不换批。
            let user_input_ms = self.last_key.elapsed().as_millis();
            if !self.ai_shown_texts.is_empty()
                && !crate::ai_complete::ai_display_allowed_with_user(
                    &prev,
                    &texts,
                    last_change,
                    count_changed,
                    user_input_ms,
                )
            {
                return;
            }
        }
        // fix75：记下本次展示时的原生首选候选与补全文本，供首选上屏后结转续写。
        self.last_top1
            .insert(id, snap.candidates.first().cloned().unwrap_or_default());
        // 通过了稳定器：记下这次实际显示的文本与定稿时刻（供后续替换判定）。
        // · 文本变了（换批）→ 刷新 ai_shown_at（最短稳定期重新起算）。
        // · 同一批里只增不减（1→2→3 条）→ 不动 ai_shown_at，只让 CAP 到点后放行。
        {
            let changed = self.ai_shown_texts.get(&id).map(|p| p != &texts).unwrap_or(true);
            self.ai_shown_texts.insert(id, texts.clone());
            self.last_ai_texts.insert(id, texts.clone());
            if changed {
                self.ai_shown_at.insert(id, Instant::now());
                self.ai_shown_count_at.remove(&id);
            } else if !self.ai_shown_count_at.contains_key(&id) {
                self.ai_shown_count_at.insert(id, Instant::now());
            }
        }
        // 快/慢通道用不同注释，用户能一眼看出是「联想」还是「AI补全」。
        let comment = if ai.instant { LOCAL_COMMENT } else { AI_COMMENT }.to_string();
        const CAP: usize = 10;
        let n_ai = texts.len();
        let native = snap.candidates.len();

        if native >= 9 {
            // 满页：AI 放前三，原生保留前 CAP-n_ai 条；标签按显示顺序重排。
            let keep_native = CAP.saturating_sub(n_ai).min(native);
            let mut new_cands: Vec<String> = Vec::with_capacity(n_ai + keep_native);
            let mut new_comments: Vec<String> = Vec::with_capacity(n_ai + keep_native);
            let mut new_labels: Vec<String> = Vec::with_capacity(n_ai + keep_native);
            let mut new_vt: Vec<String> = Vec::with_capacity(n_ai + keep_native);
            let mut new_remap: Vec<i32> = Vec::with_capacity(n_ai + keep_native);
            for i in 0..n_ai {
                let display = new_cands.len();
                new_cands.push(texts[i].clone());
                new_comments.push(comment.clone());
                new_labels.push(((display + 1) % 10).to_string());
                new_vt.push(tokens[i].clone());
                new_remap.push(-1);
            }
            for j in 0..keep_native {
                let display = new_cands.len();
                new_cands.push(snap.candidates[j].clone());
                new_comments.push(snap.comments.get(j).cloned().unwrap_or_default());
                new_labels.push(((display + 1) % 10).to_string());
                new_vt.push(snap.virtual_texts.get(j).cloned().unwrap_or_default());
                new_remap.push(snap.remap.get(j).copied().unwrap_or(j as i32));
            }
            snap.candidates = new_cands;
            snap.comments = new_comments;
            snap.labels = new_labels;
            snap.virtual_texts = new_vt;
            snap.remap = new_remap;
            // 高亮落在第一条原生候选（显示序号 n_ai），空格上屏与屏幕一致；AI 行只能数字键上屏。
            snap.highlighted = n_ai;
            if let Some(sess) = self.sessions.get_mut(&id) {
                sess.remap = snap.remap.clone();
                sess.virtual_texts = snap.virtual_texts.clone();
                sess.display_highlight = snap.highlighted;
            }
            return;
        }

        // 未满：追加到空闲数字位（最多补满 10 位）。
        let free = CAP.saturating_sub(native);
        let take = n_ai.min(free);
        if take == 0 {
            return;
        }
        for i in 0..take {
            let idx = snap.candidates.len();
            snap.candidates.push(texts[i].clone());
            snap.comments.push(comment.clone());
            snap.labels.push(((idx + 1) % 10).to_string());
            while snap.virtual_texts.len() < idx {
                snap.virtual_texts.push(String::new());
            }
            while snap.remap.len() < idx {
                snap.remap.push(snap.remap.len() as i32);
            }
            snap.virtual_texts.push(tokens[i].clone());
            snap.remap.push(-1);
        }
        if let Some(sess) = self.sessions.get_mut(&id) {
            sess.remap = snap.remap.clone();
            sess.virtual_texts = snap.virtual_texts.clone();
            sess.display_highlight = snap.highlighted;
        }
    }

    /// 把命中编码的命令候选追加到页尾，保留全部原生候选与覆盖重排结果。
    fn append_command_candidate(&mut self, id: u32, snap: &mut ContextSnapshot, nav_before: Option<usize>) {
        let Some((label, token)) = self.command_candidate(id, snap) else { return };
        let idx = snap.candidates.len();
        snap.candidates.push(label);
        snap.comments.push("命令".to_string());
        snap.labels.push(char::from(b'0' + ((idx + 1) % 10) as u8).to_string());
        // 原生候选没有虚拟文本/remap 时补齐等长，保证按显示序号能定位到命令项。
        while snap.virtual_texts.len() < idx {
            snap.virtual_texts.push(String::new());
        }
        while snap.remap.len() < idx {
            snap.remap.push(snap.remap.len() as i32);
        }
        snap.virtual_texts.push(token);
        snap.remap.push(-1);
        if let Some(sess) = self.sessions.get_mut(&id) {
            if nav_before == Some(idx) {
                snap.highlighted = idx;
                sess.nav_display_highlight = Some(idx);
            }
            sess.remap = snap.remap.clone();
            sess.virtual_texts = snap.virtual_texts.clone();
            sess.display_highlight = snap.highlighted;
        }
    }

    /// 方案切换：读当前方案，选下一个，调 select_schema。返回是否成功。
    pub fn switch_schema(&mut self, id: u32) -> bool {
        let rid = self.rime_id(id);
        if rid == 0 {
            return false;
        }
        let (Some(get_list), Some(free_list)) = (self.api.get_schema_list, self.api.free_schema_list) else {
            return false;
        };
        let (Some(get_cur), Some(select)) = (self.api.get_current_schema, self.api.select_schema) else {
            return false;
        };
        let mut list = librime_next::c_api::RimeSchemaList {
            size: 0,
            list: std::ptr::null_mut(),
        };
        let ok = unsafe { get_list(&mut list) };
        if ok == 0 || list.size == 0 || list.list.is_null() {
            return false;
        }
        let mut cur = [0u8; 256];
        unsafe { get_cur(rid, cur.as_mut_ptr() as *mut c_char, cur.len() - 1) };
        let cur_s = unsafe { CStr::from_ptr(cur.as_ptr() as *const c_char) }
            .to_string_lossy()
            .into_owned();
        let mut target: Option<String> = None;
        for i in 0..list.size {
            let item = unsafe { &*list.list.add(i) };
            if item.schema_id.is_null() {
                continue;
            }
            let sid = unsafe { CStr::from_ptr(item.schema_id) }.to_string_lossy().into_owned();
            // 伪方案 wb_spelling 不参与循环（与 C++ 过滤口径一致）。
            if sid == "wb_spelling" {
                continue;
            }
            if sid == cur_s {
                // 下一个非伪方案。
                for j in i + 1..list.size {
                    let n = unsafe { &*list.list.add(j) };
                    if n.schema_id.is_null() { continue; }
                    let ns = unsafe { CStr::from_ptr(n.schema_id) }.to_string_lossy().into_owned();
                    if ns != "wb_spelling" {
                        target = Some(ns);
                        break;
                    }
                }
                if target.is_none() {
                    // 回绕到第一个非伪方案。
                    for j in 0..list.size {
                        let n = unsafe { &*list.list.add(j) };
                        if n.schema_id.is_null() { continue; }
                        let ns = unsafe { CStr::from_ptr(n.schema_id) }.to_string_lossy().into_owned();
                        if ns != "wb_spelling" {
                            target = Some(ns);
                            break;
                        }
                    }
                }
                break;
            }
        }
        let result = match target {
            Some(t) => {
                let c = CString::new(t.as_str()).unwrap_or_default();
                let ok = unsafe { select(rid, c.as_ptr()) != 0 };
                if ok {
                    // 2026-12-07 微信宿主实测：用户切方案后托盘一直显示猫。
                    // 根因：select_schema 只切当前会话，而托盘 tray_snapshot()
                    // 取的是 sessions 里 id 最大的那个会话（未必是用户正在打的
                    // 微信会话），且微信会话切完常被 EndSession 删除 → 缓存回退
                    // 成旧方案。方案是全局概念，这里把所有会话都切到同一方案，
                    // 并立即把新方案写进托盘缓存，保证异步刷新读到正确状态。
                    let all_rids: Vec<usize> =
                        self.sessions.values().map(|s| s.rime_id).collect();
                    for &other in &all_rids {
                        if other == rid || other == 0 {
                            continue;
                        }
                        unsafe { select(other, c.as_ptr()) };
                    }
                    // 2026-12-23 fix31（借鉴 WindInput b54653e0）：切方案会重建
                    // 组合管线，进行中的编码必须丢弃并通知宿主收掉组合，
                    // 否则候选窗消失但嵌入的编码还留在应用里。
                    let clear = self.api.clear_composition;
                    for &other in &all_rids {
                        if other != 0 {
                            if let Some(clear) = clear {
                                unsafe { clear(other) };
                            }
                        }
                    }
                    self.drop_composition = true;
                    // 立即同步托盘缓存（不等异步 PostMessage）。
                    if let Some((ascii, disabled, schema, schema_id)) =
                        self.capture_tray_state(id)
                    {
                        self.last_tray_ascii = ascii;
                        self.last_tray_disabled = disabled;
                        self.last_tray_schema = schema;
                        self.last_tray_schema_id = schema_id;
                    }
                }
                ok
            }
            None => false,
        };
        unsafe { free_list(&mut list) };
        result
    }

    /// 提交当前组合（引擎 commit_composition），返回是否成功。
    pub fn commit_composition(&self, id: u32) -> bool {
        let rid = self.rime_id(id);
        if rid == 0 {
            return false;
        }
        self.api
            .commit_composition
            .map(|f| unsafe { f(rid) } != 0)
            .unwrap_or(false)
    }

    /// 清空组合。
    pub fn clear_composition(&self, id: u32) {
        let rid = self.rime_id(id);
        if rid != 0 {
            if let Some(f) = self.api.clear_composition {
                unsafe { f(rid) };
            }
        }
    }

    /// 选当前页第 index 个候选（index 是**显示序号**，经 remap 翻成 Rime 序号）。
    /// 新增词（remap = -1）直接把文本塞进 forced_commit 上屏。
    pub fn select_candidate(&mut self, id: u32, index: usize) -> bool {
        let rid = self.rime_id(id);
        if rid == 0 {
            return false;
        }
        let (remap, virtual_texts) = match self.sessions.get(&id) {
            Some(s) => (s.remap.clone(), s.virtual_texts.clone()),
            None => return false,
        };
        // remap 非空时按显示序号翻译；空 = 恒等（无覆盖）。
        let rime_index: i32 = remap.get(index).copied().unwrap_or(index as i32);
        if rime_index < 0 {
            // 虚拟候选：清组合 + forced_commit 文本（C++ _CommitVirtualText）。
            if let Some(text) = virtual_texts.get(index).filter(|t| !t.is_empty()) {
                self.set_forced_commit(id, text.clone());
                if let Some(f) = self.api.clear_composition {
                    unsafe { f(rid) };
                }
                return true;
            }
            return false;
        }
        self.api
            .select_candidate_on_current_page
            .map(|f| unsafe { f(rid, rime_index as usize) } != 0)
            .unwrap_or(false)
    }

    /// 高亮当前页第 index 个候选（同样经 remap 翻译）。
    pub fn highlight_candidate(&self, id: u32, index: usize) -> bool {
        let rid = self.rime_id(id);
        if rid == 0 {
            return false;
        }
        let rime_index = self
            .sessions
            .get(&id)
            .and_then(|s| s.remap.get(index).copied())
            .unwrap_or(index as i32);
        if rime_index < 0 {
            return false;
        }
        self.api
            .highlight_candidate_on_current_page
            .map(|f| unsafe { f(rid, rime_index as usize) } != 0)
            .unwrap_or(false)
    }

    /// 翻页。backward=true 向前。
    pub fn change_page(&self, id: u32, backward: bool) -> bool {
        let rid = self.rime_id(id);
        if rid == 0 {
            return false;
        }
        self.api
            .change_page
            .map(|f| unsafe { f(rid, if backward { 1 } else { 0 }) } != 0)
            .unwrap_or(false)
    }

    /// 空格/回车：屏幕上高亮的是「新增词」（虚拟候选，rime_index=-1）时，
    /// 直接返回它对应的文本交给前端 forced_commit。
    ///
    /// 对齐 C++ `RimeWithWeasel.cpp:907-925`：新增词不在 RIME 里，空格若交给
    /// 引擎就会提交同位置的真实候选（看到「实机」却上屏「裸机」）。
    /// 这条必须在 remap 对齐之前判断——虚拟项的 remap 是 -1，对齐会跳过，
    /// 于是静默落到引擎，正是用户说的「个别地方空格上屏第二候选」。
    pub fn virtual_commit_for_space(&self, id: u32) -> Option<String> {
        let sess = self.sessions.get(&id)?;
        let idx = sess.display_highlight;
        sess.virtual_texts
            .get(idx)
            .filter(|t| !t.is_empty() && !ai_complete::is_ai_token(t))
            .cloned()
    }

    /// 空格/回车前：把引擎高亮对齐到「屏幕上看到的那一条」。
    ///
    /// 2026-12-06 修复（调序显示成功但上屏仍是原第一位）：调序只改了渲染层的
    /// 顺序与 remap，librime 内部高亮仍停在原始候选；空格交给引擎就会提交
    /// 原始第一位，出现「看到的和上屏的不是同一个」。对齐 C++ `RimeWithWeasel.cpp`
    /// 空格分支（约 909-960 行）：屏幕高亮位置经 remap 翻成 RIME 序号，若与引擎
    /// 当前高亮不同就先 select_candidate_on_current_page(target)。
    ///
    /// 返回 true 表示已经把引擎高亮改到目标（调用方应立刻 _Respond + 消费按键），
    /// false 表示无需动作（保持交给引擎，避免无谓重绘）。
    pub fn align_highlight_for_space(&self, id: u32, rime_highlight: usize) -> bool {
        let rid = self.rime_id(id);
        if rid == 0 {
            return false;
        }
        let target = self
            .sessions
            .get(&id)
            .and_then(|s| s.remap.get(s.display_highlight).copied())
            .unwrap_or(-1);
        if target < 0 || target as usize == rime_highlight {
            return false;
        }
        self.api
            .select_candidate_on_current_page
            .map(|f| unsafe { f(rid, target as usize) } != 0)
            .unwrap_or(false)
    }

    /// FocusOut：清理过期会话（与 C++ QingjianKeepAlive 之后的 cleanup 一致）。
    ///
    /// fix39（自稳定）：引擎会按「空闲 >10 分钟 / 超过 96 个上限」回收 rime 会话，
    /// 但 `sessions` 里的 ipc 会话还留着旧 `rime_id` —— 之后该会话的按键会静默失声
    /// （`process_key` 对已回收的引擎会话返回 0，且 TSF 端的 echo 仍然通不会重连）。
    /// 回收后逐个核对仍在册的 ipc 会话：引擎会话已经没了就在地重建一个新的 rime 会话，
    /// 让两边的会话表重新对齐。
    pub fn cleanup_stale_sessions(&mut self) {
        if let Some(f) = self.api.cleanup_stale_sessions {
            unsafe { f() };
        }
        let mut revived = 0usize;
        for s in self.sessions.values_mut() {
            if !rime_session_alive(self.api, s.rime_id) {
                let new_id = self
                    .api
                    .create_session
                    .map(|f| unsafe { f() })
                    .unwrap_or(0);
                if new_id != 0 {
                    s.rime_id = new_id;
                    revived += 1;
                }
            }
        }
        if revived > 0 {
            eprintln!("[session] cleanup: 重建被引擎回收的会话 {revived} 个");
        }
        // 防御性清理：会话已不在册的残留按会话状态（避免 id 回收后串到新会话）。
        let live: std::collections::HashSet<u32> = self.sessions.keys().copied().collect();
        self.private_sessions.retain(|id| live.contains(id));
        self.ai_history.retain(|id, _| live.contains(id));
        self.suppressed_stack.retain(|id, _| live.contains(id));
    }

    /// 把候选文本持久化成 Reorder 记录（Ctrl+数字 / Ctrl+Alt+数字共用）。
    ///
    /// 只写覆盖数据库，不碰 yaml、不触发重新部署。权重必须高于该方案现有
    /// 全部 Reorder 记录，否则渲染层按 weight 排序时「顶到第一位」不生效。
    /// 排序记录走 `override_db::reorder_code()` 独立键，不能覆盖同
    /// (方案,词,编码) 下的 Add 记录（否则加词后一调序，加的词就没了）。
    fn persist_reorder(&self, id: u32, text: &str) -> bool {
        // fix37：隐私输入框不学习用户词（不写调序覆盖记录）。
        if self.is_private(id) {
            return false;
        }
        let snap = self.context(id);
        let schema_id = self.status(id).4;
        if schema_id.is_empty() {
            return false;
        }
        let max_weight = override_db::query_schema(&schema_id)
            .iter()
            .filter(|r| r.action == override_db::Action::Reorder)
            .map(|r| r.weight)
            .max()
            .unwrap_or(0);
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        override_db::put(&override_db::Record {
            schema_id,
            text: text.to_string(),
            code: override_db::reorder_code(&snap.preedit),
            action: override_db::Action::Reorder,
            weight: max_weight.saturating_add(1000),
            ts,
        })
    }

    /// Ctrl+数字：把屏幕上第 `pos` 个候选顶到最前。
    ///
    /// 页内位置经 1.0.0 的 `page_index_to_global()` 修正后，调用方给出的
    /// `pos` 对应显示顺序第 `pos` 条；这里从带覆盖的 snapshot 取文本，再走
    /// 公共持久化逻辑。
    pub fn reorder_candidate(&mut self, id: u32, pos: usize) -> bool {
        if pos == 0 || self.rime_id(id) == 0 {
            return false;
        }
        let snap = self.context_with_overrides(id);
        let Some(text) = snap.candidates.get(pos - 1).cloned() else {
            return false;
        };
        // fix49：联想/AI 行与命令项不是词库词条，别把它们的文本写成 Reorder 记录。
        if matches!(
            Self::display_row_kind(&snap, pos),
            DisplayRowKind::AiAssoc | DisplayRowKind::Command
        ) {
            eprintln!("[RustServer] reorder: pos={pos} 非词条来源，跳过");
            return false;
        }
        // 被顶上来那条在 RIME 原始候选里的序号（显示序号经 remap 翻译）。
        // 对齐 C++ CandidateOps.cpp:2697：调序后必须把 RIME 内部高亮也移到
        // 这条，否则空格/回车走的还是引擎原高亮 → 「看到的和上屏的不是同一个」。
        let word_rime_index = if snap.remap.is_empty() {
            (pos - 1) as i32
        } else {
            snap.remap
                .get(pos - 1)
                .copied()
                .unwrap_or((pos - 1) as i32)
        };
        let ok = self.persist_reorder(id, &text);
        if ok {
            if word_rime_index >= 0 {
                let rid = self.rime_id(id);
                if let Some(f) = self.api.highlight_candidate_on_current_page {
                    unsafe { f(rid, word_rime_index as usize) };
                }
            }
            // 对齐 C++ SetStickyHighlight：粘性标记让本轮组合后续每次 context
            // 都对准这条，而不是只在 Ctrl+数字这一帧显示置顶。
            if let Some(sess) = self.sessions.get_mut(&id) {
                sess.sticky_highlight = Some(text);
                sess.display_highlight = 0;
            }
        }
        ok
    }

    /// Ctrl+Alt+数字：把**当前页可见的第 `pos` 个**候选顶到最前（0 = 第 10 个）。
    ///
    /// 2026-12-08 修正：旧实现按**全局下标** `candidate_text_at_index(pos-1)`
    /// 取词，与用户操作错位 —— 用户先翻到 ω 那页、按它**在当前页的标号**，
    /// 结果取到全局同序号的 η（实测 21:08:07 把 η 写进了 `/xl` 的 Reorder）。
    /// 现在改为取「当前显示顺序第 pos 个」，与用户眼睛看到的一致：
    /// `context_with_overrides()` 已含页外置顶注入 + remap 重排，取它的第
    /// `pos-1` 条就是屏幕上那个位置的词。写 Reorder 后由 1.0.0 的引擎侧
    /// 置顶提供器（`librime_next::pin`）注入候选流头部，再打时自然在首页。
    ///
    /// 这里不再用 `candidate_text_at_index` / `highlight_candidate`（全局），
    /// 高亮交给 sticky_highlight 按文本对准，避免全局/页内序号混淆。
    pub fn reorder_global_candidate(&mut self, id: u32, pos: usize) -> bool {
        if pos == 0 || self.rime_id(id) == 0 {
            return false;
        }
        let snap = self.context_with_overrides(id);
        let Some(text) = snap.candidates.get(pos - 1).cloned() else {
            eprintln!("[RustServer] global reorder: no candidate at current-page pos={pos}");
            return false;
        };
        if text.is_empty() {
            return false;
        }
        // fix49：联想/AI 行与命令项不是词库词条。
        if matches!(
            Self::display_row_kind(&snap, pos),
            DisplayRowKind::AiAssoc | DisplayRowKind::Command
        ) {
            eprintln!("[RustServer] global reorder: pos={pos} 非词条来源，跳过");
            return false;
        }
        let ok = self.persist_reorder(id, &text);
        eprintln!("[RustServer] global reorder: pos={pos} text={text} ok={ok}");
        if ok {
            if let Some(sess) = self.sessions.get_mut(&id) {
                sess.sticky_highlight = Some(text);
                sess.display_highlight = 0;
            }
        }
        ok
    }

    /// 结束组合或用户自己按方向键换候选时，清掉调序粘性高亮。
    /// 对齐 C++ `RimeWithWeasel.cpp:846-858` 的 ClearStickyHighlight。
    pub fn clear_sticky_highlight(&mut self, id: u32) {
        if let Some(sess) = self.sessions.get_mut(&id) {
            sess.sticky_highlight = None;
        }
    }

    /// fix49：最终显示快照里混着 4 类不同来源的行，热键操作必须先认来源。
    /// `pos` 是**显示序号**（1 起），删/调序都按这个序号定位。
    fn display_row_kind(snap: &ContextSnapshot, pos: usize) -> DisplayRowKind {
        let idx = pos - 1;
        let comment = snap.comments.get(idx).map(String::as_str).unwrap_or("");
        if comment == LOCAL_COMMENT || comment == AI_COMMENT {
            return DisplayRowKind::AiAssoc;
        }
        if comment == "命令" {
            return DisplayRowKind::Command;
        }
        let remap = snap.remap.get(idx).copied();
        let virtual_text = snap
            .virtual_texts
            .get(idx)
            .map(String::as_str)
            .unwrap_or("");
        if remap == Some(-1) || !virtual_text.is_empty() {
            return DisplayRowKind::Virtual;
        }
        DisplayRowKind::Native
    }

    /// 当前编码（与 `context_with_overrides_inner` 里喂给 `apply_overrides`
    /// 的 code 完全一致）：只留小写字母/数字，避免 Delete 记录写成带引导符的
    /// preedit 后在覆盖引擎里匹配不上。
    fn override_code(preedit: &str) -> String {
        let mut code = String::new();
        for c in preedit.chars() {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_alphanumeric() {
                code.push(c);
            }
        }
        code
    }

    /// Ctrl+Shift+数字：删除屏幕上第 `pos` 个候选（覆盖库标记 Delete）。
    ///
    /// fix49：只让这一行消失。原生候选走覆盖库 Delete；联想/AI 行走显示层压制；
    /// 虚拟新增词直接删它的 Add 记录；命令候选不进覆盖库。
    /// 以前不分来源，把联想行的文本也写成 Delete，既删不掉这一行又污染库，
    /// 再叠加签名漂移，才会出现「删一个、几个一起没」。
    pub fn delete_candidate_at(&mut self, id: u32, pos: usize) -> bool {
        if pos == 0 || self.rime_id(id) == 0 {
            eprintln!("[RustServer] delete: bad pos={pos} rid={}", self.rime_id(id));
            return false;
        }
        let snap = self.context_with_overrides(id);
        let Some(text) = snap.candidates.get(pos - 1).cloned() else {
            eprintln!("[RustServer] delete: pos={pos} out of range cands={:?}", snap.candidates);
            return false;
        };
        let schema_id = self.status(id).4;
        if schema_id.is_empty() {
            eprintln!("[RustServer] delete: empty schema");
            return false;
        }
        let code = Self::override_code(&snap.preedit);
        let kind = Self::display_row_kind(&snap, pos);
        eprintln!("[RustServer] delete: pos={pos} text={text} kind={kind:?} code={code}");

        // 非原生行：绝不写 Action::Delete，只摘掉这一行。
        match kind {
            DisplayRowKind::AiAssoc => {
                let sig = self.ai_signature.clone().unwrap_or_default();
                self.ai.suppress_text(id, &sig, &text);
                return true;
            }
            DisplayRowKind::Command => {
                eprintln!("[RustServer] delete: 命令候选不进覆盖库");
                return false;
            }
            DisplayRowKind::Virtual => {
                // 当前显示出来的 Add 词，其 Add 记录的 code 必等于当前编码。
                return override_db::remove(&schema_id, &text, &code);
            }
            DisplayRowKind::Native => {}
        }

        let ok = override_db::put(&override_db::Record {
            schema_id: schema_id.clone(),
            text: text.clone(),
            code: code.clone(),
            action: override_db::Action::Delete,
            weight: 0,
            ts: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0),
        });
        // 2026-12-22：压制成功即入栈（极点「非常用字」机制），供一键恢复。
        if ok {
            let stack = self.suppressed_stack.entry(id).or_default();
            // 同一 text 重复压制只保留最新一条，避免栈无限膨胀。
            stack.retain(|(t, _, _)| t != &text);
            stack.push((text.clone(), code.clone(), schema_id.clone()));
        }
        eprintln!("[RustServer] delete: pos={pos} text={text} schema={schema_id} ok={ok}");
        ok
    }

    /// 恢复最近一次（或指定序号）被压制的候选：清掉其覆盖库 Delete 记录，
    /// 让词重新出现在候选里。对应极点「Ctrl+Shift+序号」开关的切回方向。
    ///
    /// `pos`：0 = 恢复栈顶最近压制；N>0 = 恢复栈中倒数第 N 条。
    pub fn restore_suppressed(&mut self, id: u32, pos: usize) -> bool {
        let Some(stack) = self.suppressed_stack.get_mut(&id) else {
            return false;
        };
        if stack.is_empty() {
            return false;
        }
        let Some(idx) = suppressed_restore_index(stack.len(), pos) else {
            return false;
        };
        let (text, code, schema_id) = stack.remove(idx);
        // 清掉该方案的 Delete 记录（可能同 text 有多条不同 code，全清）。
        let mut removed = false;
        for r in override_db::query_schema(&schema_id) {
            if r.action == override_db::Action::Delete && r.text == text {
                removed |= override_db::remove(&schema_id, &text, &r.code);
            }
        }
        eprintln!(
            "[RustServer] restore suppressed: text={text} schema={schema_id} ok={removed}"
        );
        removed
    }

    /// 加词对话框回传：读 `%TEMP%\weasel_addword.txt`（`词条\t编码` UTF-8），
    /// 写候选覆盖库并清掉该词的删除记录。对应 C++ `AddWordCommit()`。
    pub fn add_word_commit(&self, id: u32, weight: i32) -> bool {
        if self.rime_id(id) == 0 {
            eprintln!("[RustServer] addword: 会话 {id} 无引擎");
            return false;
        }
        let Some(path) = temp_path("weasel_addword.txt") else {
            return false;
        };
        let Ok(raw) = fs::read(&path) else {
            eprintln!("[RustServer] addword: 读不到 {}", path.display());
            return false;
        };
        let _ = fs::remove_file(&path);
        let raw = String::from_utf8_lossy(&raw);
        let Some((word, code)) = raw.split_once('\t') else {
            eprintln!("[RustServer] addword: 文件无 TAB 分隔");
            return false;
        };
        let word = word.trim();
        let code = code.trim().to_ascii_lowercase();
        if word.is_empty() || code.is_empty() {
            return false;
        }
        let schema_id = self.status(id).4;
        if schema_id.is_empty() {
            eprintln!("[RustServer] addword: schema_id 为空");
            return false;
        }
        eprintln!("[RustServer] addword: word={word} code={code} schema={schema_id}");
        // C++ ApplyAddWordResult：先清掉同一词的删除记录（让词恢复显示）。
        for r in override_db::query_schema(&schema_id) {
            if r.action == override_db::Action::Delete && r.text == word {
                let _ = override_db::remove(&schema_id, &word, &r.code);
            }
        }
        // 同一 (方案, 词, 编码) 已有 Add 记录时视为成功，避免重复候选。
        if override_db::query_schema(&schema_id).iter().any(|r| {
            r.action == override_db::Action::Add && r.text == word && r.code == code
        }) {
            return true;
        }
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let ok = override_db::put(&override_db::Record {
            schema_id,
            text: word.to_string(),
            code,
            action: override_db::Action::Add,
            weight,
            ts,
        });
        eprintln!("[RustServer] addword: put ok={ok}");
        ok
    }

    /// 加词框实时重算编码：读 `%TEMP%\weasel_wubi_in.txt`，写
    /// `%TEMP%\weasel_wubi_out.txt`。对应 C++ `MakeWubiCode()`。
    pub fn make_wubi_code(&self, _id: u32) -> bool {
        let (Some(in_path), Some(out_path)) = (
            temp_path("weasel_wubi_in.txt"),
            temp_path("weasel_wubi_out.txt"),
        ) else {
            return false;
        };
        let Ok(raw) = fs::read(&in_path) else {
            return false;
        };
        let _ = fs::remove_file(&in_path);
        let word = String::from_utf8_lossy(&raw);
        let code = make_wubi_code_for_word(&word);
        fs::write(&out_path, code.as_bytes()).is_ok()
    }

    pub fn set_maintenance(&mut self, on: bool) {
        self.in_maintenance = on;
        self.maintenance_since = if on { Some(Instant::now()) } else { None };
    }

    /// fix46：维护态自带过期时间——安装器/部署器被强杀没来得及发 EndMaintenance 时，
    /// 托盘不会永远停在「维护中（禁用）」。超过 [`MAINTENANCE_STALE_SECS`] 视为已结束。
    pub fn is_maintenance(&self) -> bool {
        maintenance_still_active(self.in_maintenance, self.maintenance_since)
    }

    /// 记录某会话的待强制提交文本（虚拟候选 / 命令 token）。
    pub fn set_forced_commit(&mut self, id: u32, text: String) {
        self.forced_commits.insert(id, text);
    }

    /// 查看（不消费）某会话的待强制提交文本。
    pub fn peek_forced_commit(&self, id: u32) -> Option<&str> {
        self.forced_commits.get(&id).map(|s| s.as_str())
    }

    /// 取走某会话的待强制提交文本（只取一次；别的会话取不到）。
    pub fn take_forced_commit(&mut self, id: u32) -> Option<String> {
        self.forced_commits.remove(&id)
    }

    pub fn clear_forced_commit(&mut self, id: u32) {
        self.forced_commits.remove(&id);
    }

    /// fix46：TSF 从不发 FocusOut，宿主崩溃/强杀遗留的 rime 会话只能等引擎 10 分钟空闲回收。
    /// 在 StartSession 时低频（≥120s）做一次对账清理，让两边会话表不至于长期漂移。
    pub fn maybe_cleanup_stale_sessions(&mut self) {
        const INTERVAL: Duration = Duration::from_secs(120);
        if self
            .last_cleanup
            .map_or(true, |t| t.elapsed() >= INTERVAL)
        {
            self.last_cleanup = Some(Instant::now());
            self.cleanup_stale_sessions();
        }
    }

    /// fix37：隐私输入框开关。开启后把引擎选项 `private_mode` 置位
    /// （引擎 `apply_commit` 见该选项跳过学词），并让服务端跳过调序覆盖 / AI 历史 / AI 补全。
    pub fn set_private_mode(&mut self, id: u32, on: bool) -> bool {
        if on {
            self.private_sessions.insert(id);
        } else {
            self.private_sessions.remove(&id);
        }
        let rid = self.rime_id(id);
        if rid != 0 {
            if let Some(set_option) = self.api.set_option {
                unsafe {
                    set_option(rid, c"private_mode".as_ptr(), if on { TRUE } else { 0 });
                }
            }
        }
        on
    }

    /// 该会话是否处于隐私输入框。
    pub fn is_private(&self, id: u32) -> bool {
        self.private_sessions.contains(&id)
    }

    /// fix63：清掉某会话的 AI 显示稳定器（符号/英文/隐私/闲置等「结束本轮」场景）。
    /// 之后的新 AI 候选不再受旧「已显示文本」的最短稳定期约束。
    pub fn reset_ai_stability(&mut self, id: u32) {
        self.ai_shown_texts.remove(&id);
        self.ai_shown_at.remove(&id);
        self.ai_shown_count_at.remove(&id);
    }

    /// 托盘/语言栏 ID_WEASELTRAY_ENABLE_ASCII / DISABLE_ASCII：
    /// 等价 C++ `RequestHandler::SetOption(session_id, "ascii_mode", val)`。
    pub fn set_ascii_mode(&self, id: u32, on: bool) -> bool {
        let rid = self.rime_id(id);
        let Some(set_option) = self.api.set_option else {
            return false;
        };
        if rid == 0 {
            return false;
        }
        unsafe {
            set_option(rid, c"ascii_mode".as_ptr(), if on { TRUE } else { 0 });
        }
        true
    }

    /// 从最近会话直接取一次 Rime 状态；不写缓存。
    fn capture_tray_state(&self, id: u32) -> Option<(bool, bool, String, String)> {
        let rid = self.rime_id(id);
        if rid == 0 {
            return None;
        }
        let (Some(get_status), Some(free_status)) = (self.api.get_status, self.api.free_status)
        else {
            return None;
        };
        let mut st = RimeStatus {
            data_size: std::mem::size_of::<RimeStatus>() as c_int,
            schema_id: std::ptr::null_mut(),
            schema_name: std::ptr::null_mut(),
            is_disabled: 0,
            is_composing: 0,
            is_ascii_mode: 0,
            is_full_shape: 0,
            is_simplified: 0,
            is_traditional: 0,
            is_ascii_punct: 0,
        };
        if unsafe { get_status(rid, &mut st) } == 0 {
            return None;
        }
        let name = if st.schema_name.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(st.schema_name) }
                .to_string_lossy()
                .into_owned()
        };
        let schema_id = if st.schema_id.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(st.schema_id) }
                .to_string_lossy()
                .into_owned()
        };
        let r = (
            st.is_ascii_mode != 0,
            st.is_disabled != 0,
            name,
            schema_id,
        );
        unsafe { free_status(&mut st) };
        Some(r)
    }

    /// 在响应/会话销毁前同步记下托盘状态。
    ///
    /// 托盘刷新是 PostMessage 异步的；如果等刷新时才读会话，TSF 可能已经
    /// EndSession，快照会回退成默认值，用户看到的就是「Shift 后猫不变」。
    /// 记录最近活动的会话 id（按键/set_ascii 时调用），供托盘快照优先取用。
    pub fn mark_active_session(&mut self, id: u32) {
        if id != 0 {
            self.last_active_session = id;
        }
    }

    /// 取托盘应跟踪的会话 id：优先最近活动会话，失效时回退最大 id。
    fn tray_session_id(&self) -> u32 {
        if self.last_active_session != 0 && self.sessions.contains_key(&self.last_active_session) {
            self.last_active_session
        } else {
            self.sessions.keys().copied().max().unwrap_or(0)
        }
    }

    pub fn remember_tray_snapshot(&mut self) {
        let id = self.tray_session_id();
        if let Some((ascii, disabled, schema, schema_id)) = self.capture_tray_state(id) {
            self.last_tray_ascii = ascii;
            self.last_tray_disabled = disabled;
            self.last_tray_schema = schema;
            self.last_tray_schema_id = schema_id;
        }
    }

    /// 托盘图标状态快照（优先最近会话，无会话时用最后一次有效状态），
    /// 对齐 C++ `m_session_status_map` 的持久语义。
    /// 返回 (ascii_mode, disabled, schema_name, display_tray_icon, schema_id)。
    /// schema_id 放在末位，保证已有单测的 `.0`/`.2` 索引不变。
    pub fn tray_snapshot(&mut self) -> (bool, bool, String, bool, String) {
        let id = self.tray_session_id();
        let maint = self.is_maintenance();
        if let Some((ascii, disabled, schema, schema_id)) = self.capture_tray_state(id) {
            self.last_tray_ascii = ascii;
            self.last_tray_disabled = disabled;
            self.last_tray_schema = schema.clone();
            self.last_tray_schema_id = schema_id.clone();
            return (
                ascii,
                disabled || maint,
                schema,
                display_tray_icon(),
                schema_id,
            );
        }
        (
            self.last_tray_ascii,
            self.last_tray_disabled || maint,
            self.last_tray_schema.clone(),
            display_tray_icon(),
            self.last_tray_schema_id.clone(),
        )
    }
}

/// 读 weasel.yaml 的 `display_tray_icon:`（build 目录优先，缺省 true）。
fn display_tray_icon() -> bool {
    let appdata = std::env::var("APPDATA").unwrap_or_default();
    if appdata.is_empty() {
        return true;
    }
    for rel in ["build/weasel.yaml", "weasel.yaml"] {
        let path = std::path::Path::new(&appdata).join("Rime").join(rel);
        let Ok(text) = fs::read_to_string(&path) else { continue };
        for line in text.lines() {
            let line = line.trim();
            if let Some(v) = line.strip_prefix("display_tray_icon:") {
                return !v.trim().eq_ignore_ascii_case("false");
            }
        }
    }
    true
}

/// 四码定长五笔输入（排除 z 拼音反查）。
fn is_four_code_wubi(code: &str) -> bool {
    let c = code.trim();
    c.len() == 4 && !c.starts_with('z') && c.bytes().all(|b| b.is_ascii_lowercase())
}

/// 是否单个 CJK 汉字（基本区 / Ext-A / Ext-B+）。
fn is_cjk_single_text(s: &str) -> bool {
    let mut it = s.chars();
    matches!(it.next(), Some(c) if
        matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x20000..=0x2FA1F))
        && it.next().is_none()
}

/// fix34：覆盖层（apply_overrides / 人工置顶）之后的四码单字沉底。
///
/// 2026-12-24 实测 `dddd`：引擎的 `NativeDemoteFullSingle` 已把「大」沉底，
/// 但覆盖库里用户手动置顶的单字记录（`大` / `\x01reorder|d`）在服务端
/// `apply_overrides` 把它重新插回第 1 位，导致「所有四码都没生效」。
/// 这里在覆盖重排之后做终局兜底：四码定长输入下所有 CJK 单字一律沉到词组之后，
/// 覆盖库记录本身不删除（1~3 码输入下人工置顶继续生效）。
/// 同步重排 comments / labels / virtual_texts / remap。
///
/// **fix56（2026-12-25 用户反馈「dddd 时小狗不在第一候选上 / 空格上屏的是第六候选」）**：
/// 原实现让高亮「跟随原候选文本」（`hl_text`），沉底把单字挪走后高亮跟着跑到末尾
/// （`dddd` 实测 `highlighted=5`，「大」在第 6 位）→ 小狗画在选中球（第 6 个）上、
/// 空格上屏「大」。用户定案：沉底后**高亮必须归 0**（指向新的第一候选），
/// 空格上屏第一候选、小狗也在第一候选上。覆盖层若把某词插回第 1 位又因沉底挪走，
/// 这里不再跟随旧文本，统一回到新首候选。
fn demote_full_single_after_overrides(snap: &mut ContextSnapshot, four_code: bool) {
    if !four_code || snap.candidates.len() < 2 {
        return;
    }
    let n = snap.candidates.len();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&i| is_cjk_single_text(&snap.candidates[i]));
    let ordered = |v: &[String]| -> Vec<String> {
        if v.len() == n {
            order.iter().map(|&i| v[i].clone()).collect()
        } else {
            v.to_vec()
        }
    };
    snap.candidates = ordered(&snap.candidates);
    snap.comments = ordered(&snap.comments);
    // labels 是按显示位置编号（1..n），保持原序，不随候选重排。
    snap.virtual_texts = ordered(&snap.virtual_texts);
    if snap.remap.len() == n {
        let old = snap.remap.clone();
        snap.remap = order.iter().map(|&i| old[i]).collect();
    }
    // fix56：高亮归 0（新的第一候选）。屏幕高亮 = 空格上屏（align_highlight_for_space
    // 走 remap[display_highlight]），两者仍然一致，只是不再指到被沉底的旧首字。
    snap.highlighted = 0;
}

/// context 快照（已拷成 Rust 拥有的数据，引擎指针已释放）。
#[derive(Clone, Debug, Default)]
pub struct ContextSnapshot {
    pub preedit: String,
    pub caret_pos: usize,
    pub sel_start: usize,
    pub sel_end: usize,
    pub highlighted: usize,
    pub current_page: i32,
    pub total_pages: i32,
    pub is_last_page: bool,
    pub candidates: Vec<String>,
    pub comments: Vec<String>,
    pub labels: Vec<String>,
    /// 显示序号 → Rime 原始序号（覆盖引擎重排后）。空 = 恒等。
    pub remap: Vec<i32>,
    /// 虚拟候选（新增词）文本，按显示序号对齐；空串 = 真实候选。
    pub virtual_texts: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bool_const_is_one() {
        assert_eq!(TRUE, 1);
    }

    /// fix46：维护态必须带过期时间，安装器被强杀漏发 EndMaintenance 后不会永久卡在禁用态。
    #[test]
    fn maintenance_state_auto_expires() {
        assert!(!maintenance_still_active(false, Some(Instant::now())));
        assert!(!maintenance_still_active(true, None), "缺起点视为已过期");
        assert!(maintenance_still_active(true, Some(Instant::now())), "刚进入维护应生效");
        if let Some(old) = Instant::now().checked_sub(Duration::from_secs(MAINTENANCE_STALE_SECS + 1)) {
            assert!(!maintenance_still_active(true, Some(old)), "超过超时阈值应视为结束");
        }
    }

    #[test]
    fn expand_ibus_modifier_maps_release_bit() {
        // 前端 ibus mask bit14 (0x4000) -> librime KeyEvent bit30 (0x40000000)
        assert_eq!(expand_ibus_modifier(0x4000), 1 << 30);
        // 低 8 位修饰键原样保留；Shift+Ctrl+Release 也要正确搬移。
        assert_eq!(expand_ibus_modifier(0x4005), (1 << 30) | 0x05);
        assert_eq!(expand_ibus_modifier(0x0000), 0);
    }

    #[test]
    fn initial_session_id_avoids_legacy_small_ids() {
        // 旧服务端/旧 TSF 会话 ID 都是 1..N；新起点必须与之隔离，
        // 否则 echo() 误判存活，按键串到别的会话。
        assert!(initial_session_id() >= 0x0001_0000);
    }

    #[test]
    fn suppressed_restore_index_picks_stack_top_and_bounds() {
        // 极点「非常用字」开关：0 = 最近一次压制（栈顶），N = 倒数第 N 条。
        assert_eq!(suppressed_restore_index(3, 0), Some(2));
        assert_eq!(suppressed_restore_index(3, 1), Some(2));
        assert_eq!(suppressed_restore_index(3, 2), Some(1));
        assert_eq!(suppressed_restore_index(3, 3), Some(0));
        assert_eq!(suppressed_restore_index(3, 4), None);
        assert_eq!(suppressed_restore_index(0, 0), None);
    }

    #[test]
    fn tray_tracks_last_active_session_not_max_id() {
        // 2026-12-07：WorkBuddy 多会话宿主里，Shift 后托盘不变英的根因是
        // tray_snapshot 取 sessions.keys().max()，读到了别的窗口会话的旧状态。
        // 必须跟随最近有按键活动的会话。
        let mut st = ServerState::new().expect("engine init");
        let mk = |rid: usize| Session {
            rime_id: rid,
            decide: weasel_server_rs::default_session(),
            client_info: String::new(),
            style_unsynced: false,
            remap: vec![],
            virtual_texts: vec![],
            display_highlight: 0,
            nav_display_highlight: None,
            sticky_highlight: None,
        };
        st.sessions.insert(100, mk(0));
        st.sessions.insert(200, mk(0));
        assert_eq!(st.tray_session_id(), 200, "未标记时退化为最大 id");
        st.mark_active_session(100);
        assert_eq!(st.tray_session_id(), 100, "应跟随活动会话，而非最大 id");
        // 活动会话被 EndSession 删除后回退最大 id，不悬空。
        st.sessions.remove(&100);
        assert_eq!(st.tray_session_id(), 200, "活动会话失效后回退");
    }

    #[test]
    fn virtual_commit_for_space_returns_displayed_add_word() {
        // 新增词是虚拟候选（rime_index=-1），空格必须提交显示位置那条，
        // 不能交给 RIME 提交同位置真实候选。
        // 回归场景：awsk 显示「共速」但旧代码上屏「荷」、uvrq 显示「新建的」
        // 却上屏「美好的」。
        let mut st = ServerState::new().expect("engine init");
        let id = st.next_id;
        st.sessions.insert(
            id,
            Session {
                rime_id: 0,
                decide: weasel_server_rs::default_session(),
                client_info: String::new(),
                style_unsynced: false,
                remap: vec![-1; 3],
                virtual_texts: vec!["共速".into(), "荷".into(), "花束".into()],
                display_highlight: 0,
                nav_display_highlight: None,
                sticky_highlight: None,
            },
        );
        assert_eq!(
            st.virtual_commit_for_space(id),
            Some("共速".to_string()),
            "display pos 0 must commit the virtual Add word"
        );
        if let Some(s) = st.sessions.get_mut(&id) {
            s.display_highlight = 2;
        }
        assert_eq!(st.virtual_commit_for_space(id), Some("花束".to_string()));
        if let Some(s) = st.sessions.get_mut(&id) {
            s.display_highlight = 9;
        }
        assert_eq!(st.virtual_commit_for_space(id), None, "out of range");
    }

    #[test]
    fn sticky_highlight_relocates_promoted_word_after_context_refresh() {
        // 回归：Ctrl+数字把第 4 个词顶到首位，但同一轮组合还会连续取多次
        // context；没有粘性高亮时，后续 context 会让高亮跳回引擎原位，
        // 用户看到的就是「只在本次显示置顶」。
        let cands = vec!["被顶上来的".to_string(), "原第一位".to_string()];
        assert_eq!(
            ServerState::sticky_display_index(&cands, Some(&"被顶上来的".to_string())),
            Some(0)
        );
        assert_eq!(
            ServerState::sticky_display_index(&cands, Some(&"原第一位".to_string())),
            Some(1)
        );
        // 词被删掉 / 没粘性标记时不改动高亮。
        assert_eq!(
            ServerState::sticky_display_index(&cands, Some(&"已删除".to_string())),
            None
        );
        assert_eq!(ServerState::sticky_display_index(&cands, None), None);
    }

    #[test]
    fn wubi_table_resolves_installed_dir() {
        let Some(p) = wubi_table_path() else {
            eprintln!("wubi table not found; skip");
            return;
        };
        let n = weasel_core::wubi::load_table(&p.to_string_lossy());
        assert!(n > 0, "table empty: {}", p.display());
        assert_eq!(weasel_core::wubi::make_code("中国"), "khlg");
        assert_eq!(make_wubi_code_for_word("中国"), "khlg");
    }

    /// 2026-12-13 回归：用户把 `qq` / `ojs` 配成命令后，原生候选必须照常显示；
    /// 命令只追加到页尾，默认仍高亮第 0 条原生候选，空格不会误执行命令。
    #[test]
    fn command_candidate_appends_without_hiding_native_candidates() {
        crate::command_direct::use_test_builtins();
        let mut st = ServerState::new().expect("engine init");
        let id = st.next_id;
        st.sessions.insert(id, Session {
            rime_id: 0,
            decide: weasel_server_rs::default_session(),
            client_info: String::new(),
            style_unsynced: false,
            remap: vec![],
            virtual_texts: vec![],
            display_highlight: 0,
            nav_display_highlight: None,
            sticky_highlight: None,
        });
        let mut snap = ContextSnapshot {
            preedit: "oav".into(),
            caret_pos: 3,
            sel_start: 0,
            sel_end: 3,
            highlighted: 0,
            current_page: 0,
            total_pages: 0,
            is_last_page: true,
            candidates: vec!["原生甲".into(), "原生乙".into()],
            comments: vec![String::new(), String::new()],
            labels: vec!["1".into(), "2".into()],
            remap: vec![],
            virtual_texts: vec![],
        };
        st.append_command_candidate(id, &mut snap, None);
        assert_eq!(snap.candidates, vec!["原生甲", "原生乙", "打开程序目录"]);
        assert_eq!(snap.labels, vec!["1", "2", "3"]);
        assert_eq!(snap.remap, vec![0, 1, -1]);
        assert_eq!(snap.virtual_texts, vec!["", "", "\u{1}CMD|0"]);
        assert_eq!(snap.highlighted, 0, "默认高亮不能被命令抢走");
        // 方向键真正移到页尾命令项时，高亮才落到它上面（用未追加过的快照）。
        let mut snap2 = ContextSnapshot {
            preedit: "oav".into(),
            candidates: vec!["原生甲".into(), "原生乙".into()],
            comments: vec![String::new(), String::new()],
            labels: vec!["1".into(), "2".into()],
            ..snap.clone()
        };
        st.append_command_candidate(id, &mut snap2, Some(2));
        assert_eq!(snap2.highlighted, 2);
    }

    #[test]
    fn demote_after_overrides_keeps_highlight_and_remap_aligned() {
        // 模拟 dddd：人工置顶把「大」插回第 1 位，终局沉底应把它移到词组之后，
        // 且高亮跟随「大」、remap 与候选同步重排。
        let mut snap = ContextSnapshot {
            preedit: "dddd".into(),
            highlighted: 0,
            candidates: vec!["大".into(), "大厦".into(), "套套".into(), "硕大".into()],
            comments: vec!["".into(), "".into(), "".into(), "".into()],
            labels: vec!["1".into(), "2".into(), "3".into(), "4".into()],
            remap: vec![9, 0, 1, 2],
            virtual_texts: vec!["".into(), "".into(), "".into(), "".into()],
            ..Default::default()
        };
        demote_full_single_after_overrides(&mut snap, true);
        assert_eq!(snap.candidates, vec!["大厦", "套套", "硕大", "大"]);
        assert_eq!(snap.remap, vec![0, 1, 2, 9]);
        assert_eq!(snap.labels, vec!["1", "2", "3", "4"]);
        // fix56：沉底后高亮归 0（新的第一候选），不再跟随被挪走的旧首字「大」，
        // 否则小狗跑到第 6 个候选上、空格上屏「大」而不是看着的「大厦」。
        assert_eq!(snap.highlighted, 0, "沉底后高亮必须归 0（新第一候选）");
        // 非四码透传
        let before = snap.candidates.clone();
        demote_full_single_after_overrides(&mut snap, false);
        assert_eq!(snap.candidates, before);
    }
}
