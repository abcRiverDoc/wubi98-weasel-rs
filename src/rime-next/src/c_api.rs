//! `src/rime_api.h` + `rime_api.cc`：对外 ABI 边界。
//!
//! 这是 `librime-next` 作为 **rime.dll 替代品** 的对外契约。结构体（`RimeApi` / `RimeTraits` /
//! `RimeContext` / …）的字段顺序与 `src/rime/rime_api.h` **逐字对齐**（含 `data_size` 偏移约定），
//! 这样现有前端（如 Weasel）无需改头即可链接。
//!
//! 本文件只做「C 边界 ↔ 内部 `Session`」的翻译；真正的组字逻辑在 `engine` 模块。

#![allow(non_snake_case, dead_code)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::os::raw::c_double;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::engine::key_event::KeyEvent;
use crate::engine::session::Session;
use crate::lever::deployer::Deployer;

// fix86：公开给 Rust 版 weasel_deploy 使用（设置对话框 / 词典管理复用同一张 levers 表）。
// `pub use levers::*;` 会因模块私有而报错，故用 `pub use self::levers` 的等效写法。
/// Minimal `levers` module backing WeaselDeployer's settings dialog.
/// Kept as a child module so it can reuse the private helpers below.
#[path = "c_api_levers.rs"]
pub mod levers;

type Bool = c_int;
type RimeSessionId = usize;

// ----------------------------------------------------------------- 全局状态

struct Global {
    shared_data_dir: String,
    user_data_dir: String,
    /// 程序文件夹（安装目录）。运行期可经 `set_program_dir` 注入/覆盖，
    /// 缺省在 `deployer_initialize` 时由 `shared_data_dir` 的父目录推出。
    program_dir: String,
    prebuilt_data_dir: String,
    staging_dir: String,
    sessions: HashMap<RimeSessionId, Session>,
    next_id: RimeSessionId,
    /// 部署器（C++ `Service::instance().deployer()`）。`deployer_initialize` 建它，
    /// `deploy` / `prebuild` / `deploy_schema` … 用它。
    deployer: Option<Deployer>,
}

impl Global {
    fn build_dir(&self) -> PathBuf {
        if !self.staging_dir.is_empty() {
            return PathBuf::from(&self.staging_dir);
        }
        // 真实 build 恒在**用户目录**下（`<user>/build`，见 rime_layout 契约），
        // 那里才有部署产出的 .table.bin / .prism.bin。
        //
        // 2026-11-06 修：WeaselServer::_Setup() 会传
        //   `prebuilt_data_dir = <install>\data`（指向**共享数据根**，不是 build 目录，
        //   里面没有 data/build、也没有任何 .bin）。旧实现直接把它当成 build 目录，
        //   Engine::create_with_roots 找不到词典 ⇒ engine=None ⇒
        //   `Session::process_key` 对所有按键返回 false ⇒ WeaselTSF 把字母透传，
        //   表现就是"打字出来是英文字母"。
        //
        // 因此只要 `<user>/build` 存在就无条件优先用它；prebuilt_data_dir 仅在
        // 用户目录尚未部署时作为回退，且要落到它下面的 `build` 子目录。
        let user_build = PathBuf::from(&self.user_data_dir).join("build");
        if !self.user_data_dir.is_empty() && user_build.is_dir() {
            return user_build;
        }
        if !self.prebuilt_data_dir.is_empty() {
            let root = PathBuf::from(&self.prebuilt_data_dir);
            let nested = root.join("build");
            return if nested.is_dir() { nested } else { root };
        }
        user_build
    }

    /// 数据根列表，按 C++ `ResourceResolver` 的顺序：**用户目录优先、共享目录其次**。
    ///
    /// `simplifier`（`opencc/`）与 `script_translator`（`model/*.gram`）靠它找外部数据 ——
    /// 两者不一定在同一个根下：出厂布局里 `model/` 跟用户目录走、`opencc/` 在共享目录。
    fn data_roots(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = Vec::new();
        // 2026-11-06 修：部署产物（`<user>/build`）必须排在**最前**。
        // 之前只有 [user, shared]，而用户根目录下没有 default.yaml，
        // 于是 Engine 的 Switcher 读到的是安装目录那份只有拼音方案的
        // default.yaml → 方案选单里没有五笔、「标准98五笔」切不过去。
        // 与 config_file_candidates 的顺序保持一致：build → user → shared。
        let build = self.build_dir();
        if build.is_dir() {
            roots.push(build);
        }
        for dir in [&self.user_data_dir, &self.shared_data_dir] {
            if dir.is_empty() {
                continue;
            }
            let path = PathBuf::from(dir);
            if !roots.contains(&path) {
                roots.push(path);
            }
        }
        // 2026-11-06：借鉴 RustTerm-Egui「持久化主路径失败 → 回退 exe 旁 data\」。
        // 宿主偶尔只传一个 traits 目录，或用户目录还没部署出来；上面一个根都推不进
        // roots 时，Engine::create_with_roots 会拿到空列表 ⇒ engine=None ⇒
        // Session::process_key 对每次按键返回 false ⇒ WeaselTSF 把字母原样透传，
        // 现象就是用户报的「打出来是字母」。这里补一个 exe 同目录的 data\ 兜底根，
        // 只在真正退化时启用，并且写 trace 日志（不静默吞掉降级）。
        if roots.is_empty() {
            if let Ok(exe) = std::env::current_exe()
                && let Some(dir) = exe.parent()
            {
                let fallback = dir.join("data");
                if fallback.is_dir() {
                    trace(&format!(
                        "[roots] no traits data root; falling back to exe-side {}",
                        fallback.display()
                    ));
                    roots.push(fallback);
                } else {
                    trace("[roots] no traits data root and exe-side data\\ is missing");
                }
            } else {
                trace("[roots] no traits data root and current_exe() is unavailable");
            }
        }
        roots
    }
}

fn global() -> &'static Mutex<Global> {
    static G: OnceLock<Mutex<Global>> = OnceLock::new();
    G.get_or_init(|| {
        Mutex::new(Global {
            shared_data_dir: String::new(),
            user_data_dir: String::new(),
            program_dir: String::new(),
            prebuilt_data_dir: String::new(),
            staging_dir: String::new(),
            sessions: HashMap::new(),
            next_id: 1,
            deployer: None,
        })
    })
}

// ----------------------------------------------------------------- C 结构体（repr(C)，顺序对齐 rime_api.h）

#[repr(C)]
pub struct RimeTraits {
    pub data_size: c_int,
    pub shared_data_dir: *const c_char,
    pub user_data_dir: *const c_char,
    pub distribution_name: *const c_char,
    pub distribution_code_name: *const c_char,
    pub distribution_version: *const c_char,
    pub app_name: *const c_char,
    pub modules: *const *const c_char,
    pub min_log_level: c_int,
    pub log_dir: *const c_char,
    pub prebuilt_data_dir: *const c_char,
    pub staging_dir: *const c_char,
}

#[repr(C)]
pub struct RimeComposition {
    pub length: c_int,
    pub cursor_pos: c_int,
    pub sel_start: c_int,
    pub sel_end: c_int,
    pub preedit: *mut c_char,
}

#[repr(C)]
pub struct RimeCandidate {
    pub text: *mut c_char,
    pub comment: *mut c_char,
    pub reserved: *mut c_void,
}

#[repr(C)]
pub struct RimeMenu {
    pub page_size: c_int,
    pub page_no: c_int,
    pub is_last_page: Bool,
    pub highlighted_candidate_index: c_int,
    pub num_candidates: c_int,
    pub candidates: *mut RimeCandidate,
    pub select_keys: *mut c_char,
}

#[repr(C)]
pub struct RimeCommit {
    pub data_size: c_int,
    pub text: *mut c_char,
}

#[repr(C)]
pub struct RimeContext {
    pub data_size: c_int,
    pub composition: RimeComposition,
    pub menu: RimeMenu,
    pub commit_text_preview: *mut c_char,
    pub select_labels: *mut *mut c_char,
}

#[repr(C)]
pub struct RimeStatus {
    pub data_size: c_int,
    pub schema_id: *mut c_char,
    pub schema_name: *mut c_char,
    pub is_disabled: Bool,
    pub is_composing: Bool,
    pub is_ascii_mode: Bool,
    pub is_full_shape: Bool,
    pub is_simplified: Bool,
    pub is_traditional: Bool,
    pub is_ascii_punct: Bool,
}

#[repr(C)]
pub struct RimeCandidatePreview {
    pub data_size: c_int,
    pub text_before_selection: *mut c_char,
    pub selected_text: *mut c_char,
    pub text_after_selection: *mut c_char,
}

#[repr(C)]
pub struct RimeSchemaListItem {
    pub schema_id: *mut c_char,
    pub name: *mut c_char,
    pub reserved: *mut c_void,
}

#[repr(C)]
pub struct RimeSchemaList {
    pub size: usize,
    pub list: *mut RimeSchemaListItem,
}

#[repr(C)]
pub struct RimeCandidateListIterator {
    pub ptr: *mut c_void,
    pub index: c_int,
    pub candidate: RimeCandidate,
}

#[repr(C)]
pub struct RimeStringSlice {
    pub str: *const c_char,
    pub length: usize,
}

#[repr(C)]
pub struct RimeCustomApi {
    pub data_size: c_int,
}

#[repr(C)]
pub struct RimeModule {
    pub data_size: c_int,
    pub module_name: *const c_char,
    pub initialize: Option<unsafe extern "C" fn()>,
    pub finalize: Option<unsafe extern "C" fn()>,
    pub get_api: Option<unsafe extern "C" fn() -> *mut RimeCustomApi>,
}

type RimeNotificationHandler =
    Option<unsafe extern "C" fn(*mut c_void, RimeSessionId, *const c_char, *const c_char)>;

// ----------------------------------------------------------------- RimeApi 结构体（字段顺序对齐 rime_api.h）

#[repr(C)]
pub struct RimeApi {
    pub data_size: c_int,
    pub setup: Option<unsafe extern "C" fn(*mut RimeTraits)>,
    pub set_notification_handler:
        Option<unsafe extern "C" fn(RimeNotificationHandler, *mut c_void)>,
    pub initialize: Option<unsafe extern "C" fn(*mut RimeTraits)>,
    pub finalize: Option<unsafe extern "C" fn()>,
    pub start_maintenance: Option<unsafe extern "C" fn(Bool) -> Bool>,
    pub is_maintenance_mode: Option<unsafe extern "C" fn() -> Bool>,
    pub join_maintenance_thread: Option<unsafe extern "C" fn()>,
    pub deployer_initialize: Option<unsafe extern "C" fn(*mut RimeTraits)>,
    pub prebuild: Option<unsafe extern "C" fn() -> Bool>,
    pub deploy: Option<unsafe extern "C" fn() -> Bool>,
    pub deploy_schema: Option<unsafe extern "C" fn(*const c_char) -> Bool>,
    pub deploy_config_file: Option<unsafe extern "C" fn(*const c_char, *const c_char) -> Bool>,
    pub sync_user_data: Option<unsafe extern "C" fn() -> Bool>,
    pub create_session: Option<unsafe extern "C" fn() -> RimeSessionId>,
    pub find_session: Option<unsafe extern "C" fn(RimeSessionId) -> Bool>,
    pub destroy_session: Option<unsafe extern "C" fn(RimeSessionId) -> Bool>,
    pub cleanup_stale_sessions: Option<unsafe extern "C" fn()>,
    pub cleanup_all_sessions: Option<unsafe extern "C" fn()>,
    pub process_key: Option<unsafe extern "C" fn(RimeSessionId, c_int, c_int) -> Bool>,
    pub commit_composition: Option<unsafe extern "C" fn(RimeSessionId) -> Bool>,
    pub clear_composition: Option<unsafe extern "C" fn(RimeSessionId)>,
    pub get_commit: Option<unsafe extern "C" fn(RimeSessionId, *mut RimeCommit) -> Bool>,
    pub free_commit: Option<unsafe extern "C" fn(*mut RimeCommit)>,
    pub get_context: Option<unsafe extern "C" fn(RimeSessionId, *mut RimeContext) -> Bool>,
    pub free_context: Option<unsafe extern "C" fn(*mut RimeContext)>,
    pub get_status: Option<unsafe extern "C" fn(RimeSessionId, *mut RimeStatus) -> Bool>,
    pub free_status: Option<unsafe extern "C" fn(*mut RimeStatus)>,
    pub set_option: Option<unsafe extern "C" fn(RimeSessionId, *const c_char, Bool)>,
    pub get_option: Option<unsafe extern "C" fn(RimeSessionId, *const c_char) -> Bool>,
    pub set_property: Option<unsafe extern "C" fn(RimeSessionId, *const c_char, *const c_char)>,
    pub get_property:
        Option<unsafe extern "C" fn(RimeSessionId, *const c_char, *mut c_char, usize) -> Bool>,
    pub get_schema_list: Option<unsafe extern "C" fn(*mut RimeSchemaList) -> Bool>,
    pub free_schema_list: Option<unsafe extern "C" fn(*mut RimeSchemaList)>,
    pub get_current_schema:
        Option<unsafe extern "C" fn(RimeSessionId, *mut c_char, usize) -> Bool>,
    pub select_schema: Option<unsafe extern "C" fn(RimeSessionId, *const c_char) -> Bool>,
    pub schema_open: Option<unsafe extern "C" fn(*const c_char, *mut RimeConfig) -> Bool>,
    pub config_open: Option<unsafe extern "C" fn(*const c_char, *mut RimeConfig) -> Bool>,
    pub config_close: Option<unsafe extern "C" fn(*mut RimeConfig)>,
    pub config_get_bool: Option<unsafe extern "C" fn(*mut RimeConfig, *const c_char, *mut Bool) -> Bool>,
    pub config_get_int: Option<unsafe extern "C" fn(*mut RimeConfig, *const c_char, *mut c_int) -> Bool>,
    pub config_get_double:
        Option<unsafe extern "C" fn(*mut RimeConfig, *const c_char, *mut c_double) -> Bool>,
    pub config_get_string:
        Option<unsafe extern "C" fn(*mut RimeConfig, *const c_char, *mut c_char, usize) -> Bool>,
    pub config_get_cstring:
        Option<unsafe extern "C" fn(*mut RimeConfig, *const c_char) -> *const c_char>,
    pub config_update_signature:
        Option<unsafe extern "C" fn(*mut RimeConfig, *const c_char) -> Bool>,
    pub config_begin_map:
        Option<unsafe extern "C" fn(*mut RimeConfigIterator, *mut RimeConfig, *const c_char) -> Bool>,
    pub config_next: Option<unsafe extern "C" fn(*mut RimeConfigIterator) -> Bool>,
    pub config_end: Option<unsafe extern "C" fn(*mut RimeConfigIterator)>,
    pub simulate_key_sequence:
        Option<unsafe extern "C" fn(RimeSessionId, *const c_char) -> Bool>,
    pub register_module: Option<unsafe extern "C" fn(*mut RimeModule) -> Bool>,
    pub find_module: Option<unsafe extern "C" fn(*const c_char) -> *mut RimeModule>,
    pub run_task: Option<unsafe extern "C" fn(*const c_char) -> Bool>,
    pub get_shared_data_dir: Option<unsafe extern "C" fn() -> *const c_char>,
    pub get_user_data_dir: Option<unsafe extern "C" fn() -> *const c_char>,
    pub get_sync_dir: Option<unsafe extern "C" fn() -> *const c_char>,
    pub get_user_id: Option<unsafe extern "C" fn() -> *const c_char>,
    pub get_user_data_sync_dir: Option<unsafe extern "C" fn(*mut c_char, usize)>,
    pub config_init: Option<unsafe extern "C" fn(*mut RimeConfig) -> Bool>,
    pub config_load_string: Option<unsafe extern "C" fn(*mut RimeConfig, *const c_char) -> Bool>,
    pub config_set_bool: Option<unsafe extern "C" fn(*mut RimeConfig, *const c_char, Bool) -> Bool>,
    pub config_set_int: Option<unsafe extern "C" fn(*mut RimeConfig, *const c_char, c_int) -> Bool>,
    pub config_set_double:
        Option<unsafe extern "C" fn(*mut RimeConfig, *const c_char, c_double) -> Bool>,
    pub config_set_string:
        Option<unsafe extern "C" fn(*mut RimeConfig, *const c_char, *const c_char) -> Bool>,
    pub config_get_item:
        Option<unsafe extern "C" fn(*mut RimeConfig, *const c_char, *mut RimeConfig) -> Bool>,
    pub config_set_item:
        Option<unsafe extern "C" fn(*mut RimeConfig, *const c_char, *mut RimeConfig) -> Bool>,
    pub config_clear: Option<unsafe extern "C" fn(*mut RimeConfig, *const c_char) -> Bool>,
    pub config_create_list: Option<unsafe extern "C" fn(*mut RimeConfig, *const c_char) -> Bool>,
    pub config_create_map: Option<unsafe extern "C" fn(*mut RimeConfig, *const c_char) -> Bool>,
    pub config_list_size: Option<unsafe extern "C" fn(*mut RimeConfig, *const c_char) -> usize>,
    pub config_begin_list:
        Option<unsafe extern "C" fn(*mut RimeConfigIterator, *mut RimeConfig, *const c_char) -> Bool>,
    pub get_input: Option<unsafe extern "C" fn(RimeSessionId) -> *const c_char>,
    pub get_caret_pos: Option<unsafe extern "C" fn(RimeSessionId) -> usize>,
    pub select_candidate: Option<unsafe extern "C" fn(RimeSessionId, usize) -> Bool>,
    pub get_version: Option<unsafe extern "C" fn() -> *const c_char>,
    pub set_caret_pos: Option<unsafe extern "C" fn(RimeSessionId, usize)>,
    pub select_candidate_on_current_page: Option<unsafe extern "C" fn(RimeSessionId, usize) -> Bool>,
    /// Ctrl+Alt+数字全局置顶：按**全局**候选序号取文本（不受分页和候选预算影响）。
    /// `buf` 为 UTF-8，含结尾 NUL；成功返回 1。
    pub candidate_text_at_index: Option<
        unsafe extern "C" fn(RimeSessionId, usize, *mut c_char, usize) -> Bool,
    >,
    pub candidate_list_begin:
        Option<unsafe extern "C" fn(RimeSessionId, *mut RimeCandidateListIterator) -> Bool>,
    pub candidate_list_next: Option<unsafe extern "C" fn(*mut RimeCandidateListIterator) -> Bool>,
    pub candidate_list_end: Option<unsafe extern "C" fn(*mut RimeCandidateListIterator)>,
    pub user_config_open: Option<unsafe extern "C" fn(*const c_char, *mut RimeConfig) -> Bool>,
    pub candidate_list_from_index:
        Option<unsafe extern "C" fn(RimeSessionId, *mut RimeCandidateListIterator, c_int) -> Bool>,
    pub get_prebuilt_data_dir: Option<unsafe extern "C" fn() -> *const c_char>,
    pub get_staging_dir: Option<unsafe extern "C" fn() -> *const c_char>,
    pub commit_proto: Option<unsafe extern "C" fn(RimeSessionId, *mut c_void)>,
    pub context_proto: Option<unsafe extern "C" fn(RimeSessionId, *mut c_void)>,
    pub status_proto: Option<unsafe extern "C" fn(RimeSessionId, *mut c_void)>,
    pub get_state_label:
        Option<unsafe extern "C" fn(RimeSessionId, *const c_char, Bool) -> *const c_char>,
    pub delete_candidate: Option<unsafe extern "C" fn(RimeSessionId, usize) -> Bool>,
    pub delete_candidate_on_current_page: Option<unsafe extern "C" fn(RimeSessionId, usize) -> Bool>,
    pub get_state_label_abbreviated: Option<
        unsafe extern "C" fn(RimeSessionId, *const c_char, Bool, Bool) -> RimeStringSlice,
    >,
    pub set_input: Option<unsafe extern "C" fn(RimeSessionId, *const c_char)>,
    pub get_shared_data_dir_s: Option<unsafe extern "C" fn(*mut c_char, usize)>,
    pub get_user_data_dir_s: Option<unsafe extern "C" fn(*mut c_char, usize)>,
    pub get_prebuilt_data_dir_s: Option<unsafe extern "C" fn(*mut c_char, usize)>,
    pub get_staging_dir_s: Option<unsafe extern "C" fn(*mut c_char, usize)>,
    pub get_sync_dir_s: Option<unsafe extern "C" fn(*mut c_char, usize)>,
    pub highlight_candidate: Option<unsafe extern "C" fn(RimeSessionId, usize) -> Bool>,
    pub highlight_candidate_on_current_page: Option<unsafe extern "C" fn(RimeSessionId, usize) -> Bool>,
    pub change_page: Option<unsafe extern "C" fn(RimeSessionId, Bool) -> Bool>,
    pub get_candidate_preview:
        Option<unsafe extern "C" fn(RimeSessionId, *mut RimeCandidatePreview) -> Bool>,
    pub free_candidate_preview: Option<unsafe extern "C" fn(*mut RimeCandidatePreview)>,
    // ---- 三个根目录的 get/set（2026-10-25 增补，DLL 尾部扩展）。
    //      **必须置于 RimeApi 末位**：否则会挤占 `get_candidate_preview` /
    //      `free_candidate_preview` 这两位 C++ 原生函数的偏移，宿主按 C++ rime_api.h
    //      编译时调用它们会落到错误的函数指针上。
    /// 程序文件夹（`program_dir`）。返回内部静态副本，调用方不应释放/改写。
    pub get_program_dir: Option<unsafe extern "C" fn() -> *const c_char>,
    /// 程序文件夹（带缓冲区的线程安全版本）。
    pub get_program_dir_s: Option<unsafe extern "C" fn(*mut c_char, usize)>,
    /// 设置程序文件夹（运行期覆盖，部署时 `layout()` 会用到）。
    pub set_program_dir: Option<unsafe extern "C" fn(*const c_char)>,
    /// 设置共享数据目录（= `shared_data_dir`，即 `Rime-Next` 数据目录）。
    pub set_shared_data_dir: Option<unsafe extern "C" fn(*const c_char)>,
    /// 设置用户数据目录（= `user_data_dir`）。
    pub set_user_data_dir: Option<unsafe extern "C" fn(*const c_char)>,
}

#[repr(C)]
pub struct RimeConfig {
    pub ptr: *mut c_void,
}

#[repr(C)]
pub struct RimeConfigIterator {
    pub list: *mut c_void,
    pub map: *mut c_void,
    pub index: c_int,
    pub key: *const c_char,
    pub path: *const c_char,
}

// ----------------------------------------------------------------- 辅助

unsafe fn cstr_dup(s: &str) -> *mut c_char {
    CString::new(s).map(|c| c.into_raw()).unwrap_or(std::ptr::null_mut())
}

// D：select_labels 的 1..9 是固定的 10 个短字符串。进程生命周期内只分配
// 一次，get_context 不再每键做 9 次 malloc；free_context 必须跳过这些
// 静态指针，否则会对同一块内存重复 from_raw（双重释放）。
// 指针只在初始化时写入一次，之后全程只读，随 cdylib 一起退出。
struct LabelPool([*mut c_char; 10]);
unsafe impl Send for LabelPool {}
unsafe impl Sync for LabelPool {}
static LABEL_POOL: std::sync::OnceLock<LabelPool> =
    std::sync::OnceLock::new();
const LABEL_TEXT: [&str; 10] =
    ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];

unsafe fn static_label(i: usize) -> *mut c_char {
    LABEL_POOL
        .get_or_init(|| {
            LabelPool(std::array::from_fn(|k| unsafe {
                cstr_dup(LABEL_TEXT[k])
            }))
        })
        .0[i]
}

fn is_static_label(p: *mut c_char) -> bool {
    LABEL_POOL.get().map_or(false, |pool| pool.0.contains(&p))
}

unsafe fn cstr_free(p: *mut c_char) { unsafe {
    if !p.is_null() {
        drop(CString::from_raw(p));
    }
}}

/// 把 C 侧 `const char*` 读成 Rust `String`。
///
/// 2026-11-28 整合自 E:\bf（参考项目）：宿主未必传 UTF-8。Windows 上 C 前端
/// 的 `char** argv`（MSVC 本地代码页）会把中文路径编成 GBK/CP936 字节；原实现
/// 无条件 `to_str()`（强制 UTF-8）遇到这些字节返回 None，user_data_dir 落成空串。
/// 改为 UTF-8 优先、失败回退 CP_ACP：纯 ASCII/UTF-8 行为完全不变，
/// 只有非法 UTF-8 才走 MultiByteToWideChar 回退（kernel32，无新依赖）。
fn read_cstr(p: *const c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let bytes = unsafe { CStr::from_ptr(p) }.to_bytes();
    if let Ok(s) = std::str::from_utf8(bytes) {
        return Some(s.to_string());
    }
    #[cfg(windows)]
    {
        return ansi_bytes_to_utf8(bytes);
    }
    #[cfg(not(windows))]
    {
        Some(String::from_utf8_lossy(bytes).into_owned())
    }
}

#[cfg(windows)]
fn ansi_bytes_to_utf8(bytes: &[u8]) -> Option<String> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MultiByteToWideChar(
            code_page: u32,
            flags: u32,
            multi_byte_str: *const u8,
            cb_multi_byte: i32,
            wide_char_str: *mut u16,
            cch_wide_char: i32,
        ) -> i32;
    }
    const CP_ACP: u32 = 0;
    let len = bytes.len();
    unsafe {
        let needed =
            MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len as i32, std::ptr::null_mut(), 0);
        if needed <= 0 {
            return Some(String::from_utf8_lossy(bytes).into_owned());
        }
        let mut wide: Vec<u16> = vec![0u16; needed as usize];
        let written =
            MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), len as i32, wide.as_mut_ptr(), needed);
        if written <= 0 {
            return Some(String::from_utf8_lossy(bytes).into_owned());
        }
        wide.truncate(written as usize);
        Some(String::from_utf16_lossy(&wide))
    }
}

// ----------------------------------------------------------------- 核心实现

/// 把 `RimeTraits` 里的目录落到全局。
///
/// ⚠️ 必须在 **setup** 就落地，不能只在 initialize 里做。Weasel 的调用顺序是
/// `setup(&traits)` → `initialize(NULL)`：initialize 收到的是 NULL，若只在那里读，
/// 全局路径永远是空串，`build_dir()` 会退化成相对路径 `build`，
/// 于是 config_open、词库、部署**全都找不到东西** —— 服务不崩也什么都不能用。
/// （bench 传的是 `initialize(&traits)`，所以一直没暴露。）
fn store_traits(t: &RimeTraits) {
    let mut g = global().lock().unwrap();
    {
        if !t.shared_data_dir.is_null() {
            g.shared_data_dir = read_cstr(t.shared_data_dir).unwrap_or_default();
        }
        if !t.user_data_dir.is_null() {
            g.user_data_dir = read_cstr(t.user_data_dir).unwrap_or_default();
        }
        if !t.prebuilt_data_dir.is_null() {
            g.prebuilt_data_dir = read_cstr(t.prebuilt_data_dir).unwrap_or_default();
        }
        if !t.staging_dir.is_null() {
            g.staging_dir = read_cstr(t.staging_dir).unwrap_or_default();
        }
    }
}

// ---------------------------------------------------------------- 追踪
//
// 2026-11-06：用户反馈"打字没效果"，但从外部只能看到 WeaselServer 起来了、
// 管道能连、TSF 前端也加载了 —— 分不清是"按键没进来"还是"进来了没处理"。
// 这条 trace 把引擎侧收到的东西写进 `%TEMP%\rime_next_trace.log`，
// 一眼就能看出卡在哪一步。文件超过 256 KB 就自我停写，不会无限增长。
/// 进程级 trace 开关，默认关闭。
///
/// 历史上 `trace` 是无条件写盘的：`process_key` 前 200 键每键一次
/// `metadata + OpenOptions::open + write + close`，装机后头一两分钟打字
/// 会有可感知的涩感。现在改为 `LRN_TRACE=1` 才写，默认零 IO。
fn trace_on() -> bool {
    // 同 `crate::dbg_on`：用无锁三态而不是 OnceLock，避免初始化等待。
    use std::sync::atomic::{AtomicU8, Ordering};
    static STATE: AtomicU8 = AtomicU8::new(0);
    match STATE.load(Ordering::Relaxed) {
        2 => true,
        1 => false,
        _ => {
            let on = std::env::var_os("LRN_TRACE").is_some();
            STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        }
    }
}

fn trace(msg: &str) {
    if !trace_on() {
        return;
    }
    use std::io::Write;
    let path = std::env::temp_dir().join("rime_next_trace.log");
    if let Ok(meta) = std::fs::metadata(&path)
        && meta.len() > 256 * 1024
    {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "{msg}");
    }
}

unsafe extern "C" fn rime_setup(traits: *mut RimeTraits) {
    if traits.is_null() {
        trace("setup(NULL)");
        return;
    }
    let t = unsafe { &*traits };
    trace(&format!(
        "setup shared={:?} user={:?}",
        read_cstr(t.shared_data_dir).unwrap_or_default(),
        read_cstr(t.user_data_dir).unwrap_or_default()
    ));
    store_traits(t);
}

unsafe extern "C" fn rime_initialize(traits: *mut RimeTraits) {
    if !traits.is_null() {
        store_traits(unsafe { &*traits });
    }
    let (u, sh, b) = {
        let g = global().lock().unwrap();
        (g.user_data_dir.clone(), g.shared_data_dir.clone(), g.build_dir())
    };
    trace(&format!("initialize user={u:?} shared={sh:?} build={b:?}"));
}

unsafe extern "C" fn rime_finalize() {
    global().lock().unwrap().sessions.clear();
}

unsafe extern "C" fn rime_set_notification_handler(
    _handler: RimeNotificationHandler,
    _ctx: *mut c_void,
) {
    // MVP：通知回调暂不转发
}

// ----------------------------------------------------------------- 部署（deployer）

/// `RimeDeployerInitialize(traits)`（C++ `rime_api_impl.h:107`）。
///
/// 等价于 C++ 的 `SetupDeployer(traits)`：把 traits 里的目录/版本字段搬进 `Deployer`。
/// `prebuilt_data_dir` / `staging_dir` 缺省分别是 `<shared>/build` 与 `<user>/build`。
unsafe extern "C" fn rime_deployer_initialize(traits: *mut RimeTraits) { unsafe {
    let mut g = global().lock().unwrap();
    let mut d = Deployer::new();
    if traits.is_null() {
        // Upstream librime: NULL means "reuse the traits stored by RimeSetup()".
        // WeaselDeployer::Configurator::Initialize() calls exactly this, so the
        // old early-return left `g.deployer == None` forever: rime->deploy()
        // and deploy_config_file("weasel.yaml", ...) both silently returned 0
        // and "Input method settings -> OK" never rebuilt build/weasel.yaml.
        // 2026-11-08: honour the documented NULL semantics.
        d.shared_data_dir = PathBuf::from(&g.shared_data_dir);
        d.user_data_dir = PathBuf::from(&g.user_data_dir);
    } else {
        let t = &*traits;
        if let Some(v) = read_cstr(t.shared_data_dir) {
            d.shared_data_dir = PathBuf::from(v);
        }
        if let Some(v) = read_cstr(t.user_data_dir) {
            d.user_data_dir = PathBuf::from(v);
        }
        if let Some(v) = read_cstr(t.distribution_name) {
            d.distribution_name = v;
        }
        if let Some(v) = read_cstr(t.distribution_code_name) {
            d.distribution_code_name = v;
        }
        if let Some(v) = read_cstr(t.distribution_version) {
            d.distribution_version = v;
        }
        if let Some(v) = read_cstr(t.app_name) {
            d.app_name = v;
        }
        if let Some(v) = read_cstr(t.log_dir) {
            d.log_dir = PathBuf::from(v);
        }
    }
    // 2026-10-25 硬规则（执行点在注入侧；`Deployer::layout()` 忠实反映字段）：
    // * 出厂预编译（prebuilt）取消——程序文件夹禁止任何 build，prebuilt **恒空**，
    //   无视 `RimeTraits` 传入值；
    // * **build 只存在于用户文件夹**——不论宿主传什么 staging_dir，都强制为
    //   `<user_data_dir>/build`。要沙箱化部署的调用方（测试）可在
    //   `deployer_initialize` 之后直接改 `Deployer.staging_dir` 字段。
    d.prebuilt_data_dir = PathBuf::new();
    d.staging_dir = d.user_data_dir.join("build");
    d.sync_dir = d.user_data_dir.join(crate::lever::paths::SYNC_DIR);
    // 程序文件夹（`PROGRAM_DIR`）= 共享数据目录（被宿主经 API 设成 `Rime-Next` 数据目录）
    // 的父目录；无父目录时退回共享数据目录自身。宿主也可用 `RimeTraits` 之外的 setter 显式覆盖。
    d.program_dir = d
        .shared_data_dir
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| d.shared_data_dir.clone());
    g.deployer = Some(d);
}}

/// `RimeDeployWorkspace()`（C++ `rime_api_impl.h:118`）。
///
/// `installation_update && workspace_update && user_dict_upgrade && cleanup_trash`
/// —— **短路**语义：前一步失败后面根本不跑。
unsafe extern "C" fn rime_deploy() -> Bool {
    let mut g = global().lock().unwrap();
    match g.deployer.as_mut() {
        Some(d) => d.deploy_workspace() as Bool,
        None => 0,
    }
}

/// `RimePrebuildAllSchemas()`。
unsafe extern "C" fn rime_prebuild() -> Bool {
    let mut g = global().lock().unwrap();
    match g.deployer.as_mut() {
        Some(d) => d.prebuild_all_schemas() as Bool,
        None => 0,
    }
}

/// `RimeDeploySchema(schema_file)`。
unsafe extern "C" fn rime_deploy_schema(schema_file: *const c_char) -> Bool {
    let Some(path) = read_cstr(schema_file) else {
        return 0;
    };
    let mut g = global().lock().unwrap();
    match g.deployer.as_mut() {
        Some(d) => d.deploy_schema(path) as Bool,
        None => 0,
    }
}

/// `RimeDeployConfigFile(file_name, version_key)`。
unsafe extern "C" fn rime_deploy_config_file(
    file_name: *const c_char,
    version_key: *const c_char,
) -> Bool {
    let (Some(name), Some(key)) = (read_cstr(file_name), read_cstr(version_key)) else {
        return 0;
    };
    let mut g = global().lock().unwrap();
    match g.deployer.as_mut() {
        Some(d) => d.deploy_config_file(&name, &key) as Bool,
        None => 0,
    }
}

/// `RimeSyncUserData()`。
unsafe extern "C" fn rime_sync_user_data() -> Bool {
    let mut g = global().lock().unwrap();
    match g.deployer.as_mut() {
        Some(d) => d.sync_user_data() as Bool,
        None => 0,
    }
}

/// `RimeStartMaintenance(full_check)`。
///
/// **返回值语义**：C++ 侧把 `true` 理解为"已经启动了一个异步维护线程，
/// 调用方要 `join_maintenance_thread()` 等待"。WeaselServer::Initialize()
/// 一旦看到 true 就置 `m_disabled = true`，之后 `FindSession()` 恒返回 0，
/// 客户端 `Echo()` 失败 → 前端把每个按键都透传（打字出来是字母）。
///
/// 我们的部署是**同步**跑完的，没有后台线程，因此无论 deployer 内部
/// 是否真做了工作，这里都必须返回 `false`。
/// 启动维护（部署）。**2026-11-12 修正返回值**。
///
/// 旧实现无论成败都返回 0（= false），而 WeaselDeployer 里是这样用的：
///   if (!rime->start_maintenance(TRUE)) { LOG(ERROR) ...; return 1; }
/// 于是**每次部署都被判定为失败**，安装器记录 deploy_rc=1，并弹「部署未完成」；
/// 更糟的是它让「部署失败」这条错误路径变成常态，真正的失败反而看不出来。
///
/// 现在如实向上传递：[`Deployer::start_maintenance`] 是同步执行的
/// （跑完才返回），所以返回 true 时词库确实已经编译完。
unsafe extern "C" fn rime_start_maintenance(full_check: Bool) -> Bool {
    let mut g = global().lock().unwrap();
    match g.deployer.as_mut() {
        Some(d) => d.start_maintenance(full_check != 0) as Bool,
        None => 0,
    }
}

/// `RimeIsMaintenanceMode()`。
unsafe extern "C" fn rime_is_maintenance_mode() -> Bool {
    let g = global().lock().unwrap();
    match g.deployer.as_ref() {
        Some(d) => d.is_maintenance_mode() as Bool,
        None => 0,
    }
}

/// `RimeJoinMaintenanceThread()` —— 我们的部署是同步执行的，没有工作线程可 join。
unsafe extern "C" fn rime_join_maintenance_thread() {}

unsafe extern "C" fn rime_create_session() -> RimeSessionId {
    let mut g = global().lock().unwrap();
    let id = g.next_id;
    g.next_id += 1;
    let build_dir = g.build_dir();
    let roots = g.data_roots();
    // 2026-11-07 性能：建会话只登记装配参数，不碰磁盘/词典/组件。
    // 2026-11-08 二轮：连「挑默认方案」的 user.yaml 读取 + 三目录 × 三文件
    // 扫描也推迟到首次真正使用引擎。宿主（Weasel / rime_bench）几乎总是
    // 紧接 `select_schema` 覆盖掉这个 id，原来那份解析结果 100% 被丢弃；
    // 实测建会话 2.36 ms（C++ 1.19 ms）里绝大部分是这些白读的 yaml。
    // 不调 select 的宿主路径不变：ensure_engine() 里仍走同一个
    // default_schema_from_dirs()，候选/当前方案语义完全一致。
    let b = build_dir.clone();
    let u = g.user_data_dir.clone();
    let s = g.shared_data_dir.clone();
    let session = Session::create_deferred(
        &build_dir,
        Box::new(move || default_schema_from_dirs(&b, &u, &s)),
        &roots,
    );
    let n = g.sessions.len();
    g.sessions.insert(id, session);
    drop(g);
    trace(&format!("create_session id={id} deferred 现有会话={}", n + 1));
    id
}

/// `<user>/schema/schema.yaml` 的相对路径（点名制方案清单，取代已废弃的 `schema.toml`）。
fn crate_schema_manifest_rel() -> std::path::PathBuf {
    std::path::PathBuf::from(crate::lever::paths::SCHEMA_DIR)
        .join(crate::lever::paths::SCHEMA_MANIFEST)
}

/// 官方 librime 会在 `user.yaml` 里记 `var/previously_selected_schema`，
/// 下次启动恢复到上次用的方案（Weasel 的「默认输入方案」就是它）。
fn previously_selected_schema(user_dir: &str) -> Option<String> {
    if user_dir.is_empty() {
        return None;
    }
    let text = std::fs::read_to_string(PathBuf::from(user_dir).join("user.yaml")).ok()?;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('#') {
            continue;
        }
        if let Some(rest) = t.strip_prefix("previously_selected_schema:") {
            let id = rest.trim().trim_matches(['"', '\''].as_ref()).trim();
            if !id.is_empty() {
                return Some(id.to_string());
            }
        }
    }
    None
}

/// 纯路径参数版本，便于 `create_session` 把整段解析装进惰性闭包。
fn default_schema_from_dirs(build: &Path, user_dir: &str, shared_dir: &str) -> String {
    // ① 上次选中的方案（用户要的「默认方案」）——只在该方案确实已部署时采用，
    //    否则装配失败会得到 engine=None，按键又不吞了。
    if let Some(id) = previously_selected_schema(user_dir) {
        let schema_file = build.join(format!("{id}.schema.yaml"));
        if schema_file.is_file() {
            return id;
        }
    }
    // ② build → user → shared 里的 schema/schema.yaml（点名制）/ default.yaml 第一条。
    //    顺序必须和 data_roots / config_file_candidates 一致，不能让出厂的
    //    luna_pinyin 抢在用户部署的清单前面。
    let mut dirs: Vec<String> = Vec::new();
    if build.is_dir() {
        dirs.push(build.to_string_lossy().to_string());
    }
    dirs.push(user_dir.to_string());
    dirs.push(shared_dir.to_string());
    for dir in dirs.iter().filter(|d| !d.is_empty()) {
        let manifest = crate_schema_manifest_rel();
        for name in [manifest.as_path(), Path::new("default.yaml"), Path::new("schema/default.yaml")] {
            let p = PathBuf::from(dir).join(name);
            if let Ok(text) = std::fs::read_to_string(&p) {
                if let Some(id) = extract_first_schema_id(&text) {
                    return id;
                }
            }
        }
    }
    "luna_pinyin".to_string()
}

/// 从 `schema/schema.yaml` 的 `active:` / `schemas:`，或 `default.yaml` 的 `schema_list` 取方案 id。
///
/// 顺序：**`active:` 优先**（那是"当前方案"，新会话一建出来就该是它），
/// 没有 `active` 才退到清单第一条（首次运行、还没定过当前方案时）。
///
/// ⚠️ 2026-10-29：原来只看清单第一条，而 `schema.yaml` 的清单是按 id 排序的
/// （第一条是 `cangjie.5`），于是每个新会话先落在**仓颉**上；靠 Engine 侧再
/// `select_schema(active)` 纠正 —— 而那条路当时又是坏的（见 `Engine/src/librime/api.rs`
/// 漏装 `select_schema`），结果"设置里选的方案不生效"。两道修一起才对。
fn extract_first_schema_id(text: &str) -> Option<String> {
    // ① `active: <id>`（schema.yaml 的当前方案）
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("active:") {
            let id = rest.trim().trim_matches(['"', '\''].as_ref()).trim();
            if !id.is_empty() {
                return Some(id.to_string());
            }
        }
    }
    // ② 清单第一条：`schema_list:` 后的 `- schema: xxx` 或 `schemas:` 后的 `- xxx`
    let mut lines = text.lines().peekable();
    let mut in_list = false;
    for line in lines.by_ref() {
        let trimmed = line.trim();
        if trimmed.starts_with("schema_list:") || trimmed.starts_with("schemas:") {
            in_list = true;
            continue;
        }
        if in_list {
            if trimmed.starts_with('-') {
                // `- schema: xxx` 或 `- xxx`
                let body = trimmed.trim_start_matches('-').trim();
                if let Some(rest) = body.strip_prefix("schema:") {
                    return Some(rest.trim().to_string());
                }
                if !body.is_empty() && !body.contains(':') {
                    return Some(body.to_string());
                }
            } else if !trimmed.starts_with('-') && !trimmed.is_empty() {
                break;
            }
        }
    }
    None
}

unsafe extern "C" fn rime_find_session(id: RimeSessionId) -> Bool {
    global().lock().unwrap().sessions.contains_key(&id) as Bool
}

unsafe extern "C" fn rime_destroy_session(id: RimeSessionId) -> Bool {
    global().lock().unwrap().sessions.remove(&id).is_some() as Bool
}

/// 回收死会话（**2026-11-12 从空实现补上**）。
///
/// 为什么必须有：宿主每开一个应用建一个会话，关掉应用时并不保证调用
/// destroy_session —— 现场日志是「1216 次创建 / 0 次销毁 / 峰值 322 个会话」。
/// 会话只增不减，新应用再建会话就抢不到位置，用户表现为
/// 「已经开着的程序能打字，新开的程序死活打不了」。
///
/// 策略：空闲超过 10 分钟的会话视为死会话回收；同时设 96 个硬上限，
/// 超了按最久未用淘汰。10 分钟远大于人的输入停顿，不会误杀正在用的会话
/// （而且宿主重新聚焦窗口时本来就会重新 create_session）。
unsafe extern "C" fn rime_cleanup_stale_sessions() {
    const IDLE_LIMIT_MS: u64 = 10 * 60 * 1000;
    const MAX_SESSIONS: usize = 96;
    let mut g = global().lock().unwrap();
    let before = g.sessions.len();
    if before == 0 {
        return;
    }
    g.sessions.retain(|_, s| s.idle_ms() < IDLE_LIMIT_MS);
    if g.sessions.len() > MAX_SESSIONS {
        let mut ages: Vec<(u64, RimeSessionId)> = g
            .sessions
            .iter()
            .map(|(id, s)| (s.idle_ms(), *id))
            .collect();
        ages.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, id) in ages.into_iter().take(g.sessions.len() - MAX_SESSIONS) {
            g.sessions.remove(&id);
        }
    }
    let after = g.sessions.len();
    if after != before {
        eprintln!("[session] cleanup: {before} -> {after}");
    }
}
unsafe extern "C" fn rime_cleanup_all_sessions() {
    global().lock().unwrap().sessions.clear();
}

unsafe extern "C" fn rime_process_key(id: RimeSessionId, keycode: c_int, mask: c_int) -> Bool {
    let mut g = global().lock().unwrap();
    let ok = if let Some(s) = g.sessions.get_mut(&id) {
        s.process_key(keycode as u32, mask as u32) as Bool
    } else {
        0
    };
    drop(g);
    // 只在前 200 次按键且 LRN_TRACE=1 时记录。`format!` 必须在开关判断之后求值，
    // 否则「日志关了」只是少了写盘，字符串拼接仍每键发生。
    static KEYS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if trace_on() {
        let n = KEYS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if n < 200 {
            trace(&format!(
                "process_key #{n} id={id} code=0x{keycode:04x} mask=0x{mask:04x} -> {ok}"
            ));
        }
    }
    ok
}

unsafe extern "C" fn rime_commit_composition(id: RimeSessionId) -> Bool {
    let mut g = global().lock().unwrap();
    if let Some(s) = g.sessions.get_mut(&id) {
        s.commit_composition() as Bool
    } else {
        0
    }
}

unsafe extern "C" fn rime_clear_composition(id: RimeSessionId) {
    if let Some(s) = global().lock().unwrap().sessions.get_mut(&id) {
        s.clear_composition();
    }
}

unsafe extern "C" fn rime_get_commit(id: RimeSessionId, commit: *mut RimeCommit) -> Bool { unsafe {
    if commit.is_null() {
        return 0;
    }
    let mut g = global().lock().unwrap();
    if let Some(s) = g.sessions.get_mut(&id) {
        if let Some(text) = s.take_commit() {
            // 同 context：只在调用方没填版本时兜底，不覆盖已有值。
            if (*commit).data_size == 0 {
                (*commit).data_size =
                    (std::mem::size_of::<RimeCommit>() - std::mem::size_of::<c_int>()) as c_int;
            }
            (*commit).text = cstr_dup(&text);
            return 1;
        }
    }
    0
}}

unsafe extern "C" fn rime_free_commit(commit: *mut RimeCommit) { unsafe {
    if commit.is_null() {
        return;
    }
    cstr_free((*commit).text);
    (*commit).text = std::ptr::null_mut();
}}

unsafe extern "C" fn rime_get_context(id: RimeSessionId, ctx: *mut RimeContext) -> Bool { unsafe {
    if ctx.is_null() {
        return 0;
    }
    let g = global().lock().unwrap();
    let Some(session) = g.sessions.get(&id) else {
        return 0;
    };
    let Some(context) = session.context() else {
        return 0;
    };
    let comp = &context.composition;
    let mut preedit = context.get_preedit();
    if crate::dbg_on() {
        eprintln!(
            "[dbg_ctx] input={:?} page_size={} segs={}",
            context.input,
            context.page_size,
            comp.segmentation.segments.len()
        );
        for (i, s) in comp.segmentation.segments.iter().enumerate() {
            eprintln!(
                "[dbg_ctx]   seg[{i}] {}:{} tags={:?} prompt={:?} menu={}",
                s.start,
                s.end,
                s.tags,
                s.prompt,
                s.menu.is_some()
            );
        }
    }
    // C++ 的 preedit 会带 translator/segmentor 写入的 prompt（例如 helper.lua
    // 的「简要说明」）。Composition::get_prompt 只看最后一段；当写 prompt 的段
    // 不是最后一段时，这里从最后一个非空、非 phony 段补回来。
    if let Some(prompt) = comp
        .segmentation
        .segments
        .iter()
        .rev()
        .find(|s| !s.prompt.is_empty() && !s.tags.iter().any(|t| t == "phony"))
        .map(|s| s.prompt.clone())
    {
        if !preedit.text.contains(&prompt) {
            preedit.text.push_str(&prompt);
        }
    }
    // 客户端通常用 RIME_STRUCT() 自己填好 data_size（版本号），用
    // RIME_STRUCT_HAS_MEMBER 判断字段存不存在。这里**只在它没填时兜底**，
    // 绝不能无条件覆盖：旧版客户端会填一个更小的值，强行放大等于允许它
    // 读到自己结构体之外的字段，是越界读。
    if (*ctx).data_size == 0 {
        (*ctx).data_size =
            (std::mem::size_of::<RimeContext>() - std::mem::size_of::<c_int>()) as c_int;
    }
    (*ctx).composition.length = preedit.text.len() as c_int;
    (*ctx).composition.cursor_pos = preedit.caret_pos as c_int;
    (*ctx).composition.sel_start = preedit.sel_start as c_int;
    (*ctx).composition.sel_end = preedit.sel_end as c_int;
    (*ctx).composition.preedit = cstr_dup(&preedit.text);

    // 菜单：取当前活动段（最后一个已装配 menu 的段）。
    // 反查 affix_segmentor 会先切一个 phony 前缀段，再切真正出候选的码段；
    // 以前固定取 segments.first() 会拿到前缀段的空 menu，导致 zni 明明有
    // 32 条词条却对外显示 n=0。
    let menu = comp
        .segmentation
        .segments
        .iter()
        .rev()
        .find_map(|s| s.menu.as_ref());
    if crate::dbg_on() {
        if let Some(m) = menu {
            for i in 0..12 {
                let Some(c) = m.candidate_at(i) else { break };
                eprintln!(
                    "[dbg_cand] {:?} kind={} q={} comment={:?}",
                    c.text, c.kind, c.quality, c.comment
                );
            }
        }
    }
    // 1.0.0：置顶词注入**候选流头部**，而不是服务端每次渲染时插当前页首。
    // 这样它由 `Menu::page()` 按全量序列正常分页：首页第一、翻页翻过去、
    // 下次置顶别的词时旧词按权重退到后面。空列表也要调用一次，用于撤销
    // 已删除的置顶记录（否则旧注入会残留在本轮组合里）。
    if let Some(m) = menu {
        let schema_id = session.schema_id().unwrap_or("");
        let pins = crate::pin::pinned_candidates(schema_id, &context.input);
        m.apply_pins(pins);
    }
    // 翻页：**必须按高亮所在的页号取页**，不能永远取第 0 页。
    // 2026-10-31 修：以前写死 `m.page(page_size, 0)`，逗号/句号（
    // `key_binder` 的 `send: Page_Up/Page_Down`）把高亮移到第 6 条后，
    // 导出的仍是前 5 条 ⇒ 用户看到的就是"翻页没反应"。
    let page_size_units = context.page_size.max(1) as usize;
    let page_no = (context.highlight_index() / page_size_units) as usize;
    let mut is_last_flag: i32 = 1;
    let (cands, page_size, highlight, num) = if let Some(m) = menu {
        let (page, is_last) = m.page(context.page_size, page_no);
        is_last_flag = i32::from(is_last);
        let n = page.len();
        let mut buf: Vec<RimeCandidate> = Vec::with_capacity(n);
        for c in &page {
            buf.push(RimeCandidate {
                text: cstr_dup(&c.text),
                comment: cstr_dup(&c.comment),
                reserved: std::ptr::null_mut(),
            });
        }
        let raw = if n > 0 {
            Box::into_raw(buf.into_boxed_slice()) as *mut RimeCandidate
        } else {
            std::ptr::null_mut()
        };
        (
            raw,
            context.page_size as c_int,
            // 页内下标（渲染器按"本页第几条"用）
            (context.highlight_index() % page_size_units) as c_int,
            n as c_int,
        )
    } else {
        (std::ptr::null_mut(), context.page_size as c_int, 0, 0)
    };
    (*ctx).menu.candidates = cands;
    (*ctx).menu.num_candidates = num;
    (*ctx).menu.page_size = page_size;
    (*ctx).menu.page_no = page_no as c_int;
    (*ctx).menu.is_last_page = is_last_flag as c_int;
    (*ctx).menu.highlighted_candidate_index = highlight;
    (*ctx).menu.select_keys = cstr_dup("123456789");
    (*ctx).commit_text_preview = std::ptr::null_mut();
    // 官方 librime 会为每个候选提供 select_labels。Weasel 前端
    // `_GetCandidateInfo` 用「它是否为 NULL」决定按**显示位置**还是按
    // **RIME 原始序号 ri** 从 select_keys 取号。以前这里恒为 NULL ⇒ 走后者；
    // 删除/调序后 ri 跳号，屏幕序号就变成 1,3,4… 或 3,1,2（2026-11-06
    // 用户实测「删除后新的候选序号有问题」）。补齐该字段即回到正确的
    // (i+1)%10 分支；内容与 select_keys 一致，也兼容其它宿主读取值。
    if num > 0 {
        // select_labels 绝不能改回 NULL（label_probe 有 NON-NULL 硬断言）。
        // 索引 k 等价于原来的 ((i+1)%10).to_string()，语义逐字不变；
        // 现在改为进程级静态池，每键省掉 9 次 malloc。
        let mut labels: Vec<*mut c_char> = Vec::with_capacity(num as usize);
        for i in 0..num as usize {
            labels.push(static_label((i + 1) % 10));
        }
        (*ctx).select_labels = Box::into_raw(labels.into_boxed_slice()) as *mut *mut c_char;
    } else {
        (*ctx).select_labels = std::ptr::null_mut();
    }
    1
}}

unsafe extern "C" fn rime_free_context(ctx: *mut RimeContext) { unsafe {
    if ctx.is_null() {
        return;
    }
    cstr_free((*ctx).composition.preedit);
    (*ctx).composition.preedit = std::ptr::null_mut();
    cstr_free((*ctx).menu.select_keys);
    (*ctx).menu.select_keys = std::ptr::null_mut();
    let n = (*ctx).menu.num_candidates as usize;
    if !(*ctx).select_labels.is_null() && n > 0 {
        let labels: &mut [*mut c_char] =
            std::slice::from_raw_parts_mut((*ctx).select_labels, n);
        for label in labels.iter_mut() {
            // 静态池的指针归进程所有，不能 cstr_free（否则双重释放）。
            if !is_static_label(*label) {
                cstr_free(*label);
            }
            *label = std::ptr::null_mut();
        }
        drop(Box::from_raw(labels as *mut [*mut c_char]));
        (*ctx).select_labels = std::ptr::null_mut();
    }
    if !(*ctx).menu.candidates.is_null() && n > 0 {
        let arr = std::slice::from_raw_parts_mut((*ctx).menu.candidates, n);
        for c in arr.iter_mut() {
            cstr_free(c.text);
            cstr_free(c.comment);
        }
        // `get_context` 分配的是 `Box<[RimeCandidate]>`（boxed slice），
        // `into_raw` 后强转成 thin `*mut RimeCandidate` 会丢掉长度。这里必须用
        // 带长度的 fat pointer 重建，否则 `Box::from_raw` 只释放 1 个元素大小，
        // 与分配不符（堆记账错误 + 其余 n-1 个槽位永久泄漏）。
        drop(Box::from_raw(arr as *mut [RimeCandidate]));
        (*ctx).menu.candidates = std::ptr::null_mut();
    }
    cstr_free((*ctx).commit_text_preview);
}}

unsafe extern "C" fn rime_get_status(id: RimeSessionId, status: *mut RimeStatus) -> Bool { unsafe {
    if status.is_null() {
        return 0;
    }
    let g = global().lock().unwrap();
    let Some(session) = g.sessions.get(&id) else {
        return 0;
    };
    let schema_id = session.schema_id().unwrap_or("").to_string();
    let schema_name = schema_name_for(session).unwrap_or_default();
    // 同 context：只在调用方没填版本时兜底，不覆盖已有值。
    if (*status).data_size == 0 {
        (*status).data_size =
            (std::mem::size_of::<RimeStatus>() - std::mem::size_of::<c_int>()) as c_int;
    }
    (*status).schema_id = cstr_dup(&schema_id);
    (*status).schema_name = cstr_dup(&schema_name);
    (*status).is_disabled = 0;
    (*status).is_composing = session
        .context()
        .map(|c| c.is_composing())
        .unwrap_or(false) as Bool;
    // 2026-11-29 08:47 修复「Shift 切英文失效」根因：
    //   原来这里硬编码 0 —— 引擎切换成功、但 RimeStatus 永远报告中文态，
    //   前端响应里 status.ascii_mode 恒为 0，语言栏/ASCII_NOW 同步不到英文。
    //   实机诊断：IPC 发 Shift down/up 后 action=commit（引擎确实翻转），
    //   但 status.ascii_mode 仍为 0，正是本行谎报。改为读真实 option。
    (*status).is_ascii_mode = session
        .context()
        .map(|c| c.get_option("ascii_mode"))
        .unwrap_or(false) as Bool;
    (*status).is_full_shape = 0;
    (*status).is_simplified = 1;
    (*status).is_traditional = 0;
    (*status).is_ascii_punct = 0;
    1
}}

fn schema_name_for(session: &Session) -> Option<String> {
    session
        .engine_ref()
        .map(|e| e.schema_name().to_string())
}

unsafe extern "C" fn rime_free_status(status: *mut RimeStatus) { unsafe {
    if status.is_null() {
        return;
    }
    cstr_free((*status).schema_id);
    cstr_free((*status).schema_name);
}}

unsafe extern "C" fn rime_set_option(id: RimeSessionId, option: *const c_char, value: Bool) {
    let Some(name) = read_cstr(option) else { return };
    if let Some(s) = global().lock().unwrap().sessions.get_mut(&id) {
        match s.engine_mut() {
            // 走引擎:开关变化立即重算组件条件(C++ OnOptionUpdate 语义)
            Some(engine) => engine.set_option(&name, value != 0),
            None => {
                if let Some(c) = s.context_mut() {
                    c.set_option(&name, value != 0);
                }
            }
        }
    }
}

unsafe extern "C" fn rime_get_option(id: RimeSessionId, option: *const c_char) -> Bool {
    let Some(name) = read_cstr(option) else { return 0 };
    if let Some(s) = global().lock().unwrap().sessions.get(&id) {
        s.context()
            .map(|c| c.get_option(&name) as Bool)
            .unwrap_or(0)
    } else {
        0
    }
}

unsafe extern "C" fn rime_set_property(id: RimeSessionId, prop: *const c_char, value: *const c_char) {
    let (Some(p), Some(v)) = (read_cstr(prop), read_cstr(value)) else {
        return;
    };
    if let Some(s) = global().lock().unwrap().sessions.get_mut(&id) {
        if let Some(c) = s.context_mut() {
            c.set_property(&p, &v);
        }
    }
}

unsafe extern "C" fn rime_get_property(
    id: RimeSessionId,
    prop: *const c_char,
    buffer: *mut c_char,
    buffer_size: usize,
) -> Bool {
    let Some(p) = read_cstr(prop) else { return 0 };
    if buffer.is_null() || buffer_size == 0 {
        return 0;
    }
    if let Some(s) = global().lock().unwrap().sessions.get(&id) {
        if let Some(v) = s.context().and_then(|c| c.properties.get(&p)).cloned() {
            let bytes = v.as_bytes();
            let n = bytes.len().min(buffer_size - 1);
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer as *mut u8, n);
                *buffer.add(n) = 0;
            }
            return 1;
        }
    }
    0
}

unsafe extern "C" fn rime_get_schema_list(list: *mut RimeSchemaList) -> Bool { unsafe {
    if list.is_null() {
        return 0;
    }
    let g = global().lock().unwrap();
    let items = collect_schema_list(&g);
    let n = items.len();
    let mut buf: Vec<RimeSchemaListItem> = Vec::with_capacity(n);
    for (id, name) in items {
        buf.push(RimeSchemaListItem {
            schema_id: cstr_dup(&id),
            name: cstr_dup(&name),
            reserved: std::ptr::null_mut(),
        });
    }
    (*list).size = n;
    (*list).list = if n > 0 {
        Box::into_raw(buf.into_boxed_slice()) as *mut RimeSchemaListItem
    } else {
        std::ptr::null_mut()
    };
    1
}}

fn collect_schema_list(g: &Global) -> Vec<(String, String)> {
    let mut out = Vec::new();
    // A `patch/schema_list` REPLACES the whole list (Rime CustomizationGuide),
    // so the user's selection must win over any packaged default.yaml.
    // Without this the engine kept returning the six Weasel built-ins from an
    // old installed shared data dir, even though the settings dialog showed
    // the user's own schemas. parse_schema_list now understands the
    // "- {schema: id}" spelling used by the patch.
    if !g.user_data_dir.is_empty() {
        let patch = PathBuf::from(&g.user_data_dir).join("default.custom.yaml");
        if let Ok(text) = std::fs::read_to_string(&patch) {
            let mut one = Vec::new();
            parse_schema_list(&text, &mut one);
            if !one.is_empty() {
                return one;
            }
        }
    }
    // 2026-11-06 修：必须包含 `<user>/build`，且排在 shared 之前。
    // 旧版只扫 [shared, user]，用户根目录没有 default.yaml 时，
    // `get_schema_list` 只返回出厂的 luna_pinyin → 方案选单里根本没有五笔/标准98五笔。
    let mut dirs: Vec<String> = Vec::new();
    let build = g.build_dir();
    if build.is_dir() {
        dirs.push(build.to_string_lossy().to_string());
    }
    dirs.push(g.user_data_dir.clone());
    dirs.push(g.shared_data_dir.clone());
    for dir in dirs.iter().filter(|d| !d.is_empty()) {
        let manifest = crate_schema_manifest_rel();
        for name in [manifest.as_path(), Path::new("default.yaml"), Path::new("schema/default.yaml")] {
            let p = PathBuf::from(&dir).join(name);
            if let Ok(text) = std::fs::read_to_string(&p) {
                let mut one = Vec::new();
                parse_schema_list(&text, &mut one);
                // 2026-11-06 二修：清单是「覆盖」语义，不是「累加」。
                // 以前把 build / user / shared 三个 default.yaml 全并起来，
                // 用户的 6 个方案后面又跟了出厂的 6 个（共 12 项），方案选单
                // 里出现一堆根本没启用的 luna_pinyin / bopomofo / cangjie5。
                if !one.is_empty() {
                    return one;
                }
            }
        }
    }
    out.push(("luna_pinyin".to_string(), "Luna Pinyin".to_string()));
    out
}

fn parse_schema_list(text: &str, out: &mut Vec<(String, String)>) {
    // Rime writes a schema list item in three different spellings:
    //   - {schema: wubi98_ci}     hand-written default.custom.yaml patch
    //   - schema: wubi98_ci       source default.yaml
    //   -\n    schema: wubi98_ci  compiled build/default.yaml
    // The old parser only handled the second form and broke on the first
    // non-dash line, so selected_schemas() always fell back to ALL
    // available schemas: every built-in looked "selected" and unchecking
    // one appeared not to save.
    fn push(out: &mut Vec<(String, String)>, id: &str) {
        let id = id.trim().trim_matches('"').trim_matches('\'').to_string();
        // 2026-12-05 用户实测「Ctrl+Shift+M 切换时伪方案也参与循环」。
        // 根因：本函数此前只去重、不过滤；get_schema_list 读用户 default.custom.yaml
        // 命中后立刻 return，于是 build/default.yaml 里的 wb_spelling 原样进入方案
        // 选单 / 切换链。wb_spelling 是字根注解用的伪方案（name「伪方案」，不能打字），
        // 只留在 schema/schema.yaml 供反查词库编译，绝不出现在任何可选方案列表。
        // 在 push() 集中过滤，覆盖 collect_schema_list 的全部 return 路径
        // （用户 patch / build / shared），与 c_api_levers、schema_list_translator 口径一致。
        if id.is_empty() || id == "wb_spelling" || out.iter().any(|(i, _)| i == &id) {
            return;
        }
        out.push((id.clone(), id));
    }
    let mut in_list = false;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("schema_list:") || t.starts_with("schemas:") {
            in_list = true;
            continue;
        }
        if !in_list {
            continue;
        }
        if t.starts_with('-') {
            let body = t.trim_start_matches('-').trim();
            if body.is_empty() {
                continue; // compiled form: dash on its own line
            }
            let inner = body
                .strip_prefix('{')
                .and_then(|x| x.strip_suffix('}'))
                .unwrap_or(body)
                .trim();
            if let Some(rest) = inner.strip_prefix("schema:") {
                push(out, rest);
            } else if !inner.contains(':') {
                push(out, inner);
            }
            continue;
        }
        if let Some(rest) = t.strip_prefix("schema:") {
            push(out, rest); // compiled form: indented `schema: id`
            continue;
        }
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        break;
    }
}

unsafe extern "C" fn rime_free_schema_list(list: *mut RimeSchemaList) { unsafe {
    if list.is_null() {
        return;
    }
    let n = (*list).size;
    if !(*list).list.is_null() && n > 0 {
        let arr = std::slice::from_raw_parts_mut((*list).list, n);
        for it in arr.iter_mut() {
            cstr_free(it.schema_id);
            cstr_free(it.name);
        }
        drop(Box::from_raw((*list).list as *mut RimeSchemaListItem));
        (*list).list = std::ptr::null_mut();
    }
    (*list).size = 0;
}}

// ---------------------------------------------------------------- 配置 API
//
// 为什么必须有：Weasel 的外壳（WeaselServer / WeaselDeployer / WeaselSetup）用
// RimeConfig 读 `<user_dir>/*.yaml` —— 候选窗样式（`style/*`）、热键、方案列表，
// 而且发生在 create_session **之前**。早先这些槽位是 `None`，WeaselServer 一调
// 就跳到空指针：`%TEMP%\rime.weasel\WeaselServer.exe.*.dmp` 里是
// `0xC0000005`、访问地址 `0x0`，进程起来即退（用户看到"程序未启动、打字没效果"）。
//
// 这里用 serde_norway 把 YAML 读成 `serde_json::Value`，按 Rime 的 `/a/b/c`
// 路径取值。不追求覆盖 RimeConfig 的全部语义（写回、signature），只保证
// **读路径完整且指针永不为 NULL**。

struct ConfigBox {
    /// 直接存 YAML 的 Value，不转 serde_json：`weasel.yaml` 里有非字符串键
    /// （数字键、`0.5` 之类），转 JSON 会整份失败，导致 config_open 恒为假。
    value: serde_norway::Value,
    /// `config_get_cstring` 返回的指针必须长期有效，这里缓存住。
    cache: std::collections::HashMap<String, std::ffi::CString>,
}

struct ConfigIterBox {
    keys: Vec<String>,
    index: usize,
    cur_key: std::ffi::CString,
    cur_path: std::ffi::CString,
    prefix: String,
}

unsafe fn config_box<'a>(cfg: *mut RimeConfig) -> Option<&'a mut ConfigBox> {
    if cfg.is_null() {
        return None;
    }
    let p = unsafe { (*cfg).ptr } as *mut ConfigBox;
    if p.is_null() {
        None
    } else {
        Some(unsafe { &mut *p })
    }
}

/// Rime 的路径是 `/a/b/c`，也接受 `a/b/c`；`reference` 里的 `.` 等价于 `/` 的旧写法这里不处理。
/// 按 Rime 的路径写法写值（`a/b/c`、列表用 `@N`）。
///
/// 2026-11-12：`rime_config_set_*` 原来是四个恒返回 0 的桩，
/// 于是任何"改设置"的调用都静默失败。这里补上真正的写入，
/// 至少保证同一进程内 set 之后 get 能读到新值。
/// 注意：本端口没有 `config_save` 槽位，写不回磁盘（见 README 的已知限制）。
fn config_set_path(v: &mut serde_norway::Value, path: &str, new: serde_norway::Value) -> bool {
    let segs: Vec<&str> = path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    if segs.is_empty() {
        *v = new;
        return true;
    }
    let mut cur = v;
    for (i, seg) in segs.iter().enumerate() {
        let last = i + 1 == segs.len();
        if let Some(num) = seg.strip_prefix('@') {
            let Ok(idx) = num.parse::<usize>() else { return false };
            let Some(seq) = cur.as_sequence_mut() else { return false };
            if idx >= seq.len() {
                return false;
            }
            if last {
                seq[idx] = new;
                return true;
            }
            cur = &mut seq[idx];
        } else {
            let Some(map) = cur.as_mapping_mut() else { return false };
            let key = serde_norway::Value::String((*seg).to_string());
            if last {
                map.insert(key, new);
                return true;
            }
            let Some(next) = map.get_mut(&key) else { return false };
            cur = next;
        }
    }
    false
}

fn config_lookup<'a>(
    v: &'a serde_norway::Value,
    path: &str,
) -> Option<&'a serde_norway::Value> {
    let mut cur = v;
    for seg in path.trim_matches('/').split('/').filter(|s| !s.is_empty()) {
        // Rime 的列表下标写法是 `@N`（如 `show_notifications/@0`）。
        // `config_begin_list` 产出的 iter.path 就是这种形式，取值时必须能解析。
        if let Some(num) = seg.strip_prefix('@') {
            let idx: usize = num.parse().ok()?;
            cur = cur.as_sequence()?.get(idx)?;
        } else {
            cur = cur.get(seg)?;
        }
    }
    Some(cur)
}

/// 候选文件：`build/<name>.yaml` → `<user>/<name>.yaml` → `<shared>/<name>.yaml`
/// → 三处的 `<name>/<name>.yaml`（分类目录布局）。
fn config_file_candidates(name: &str, g: &Global) -> Vec<PathBuf> {
    let file = if name.ends_with(".yaml") {
        name.to_string()
    } else {
        format!("{name}.yaml")
    };
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        if !out.contains(&p) {
            out.push(p);
        }
    };
    for root in [
        g.build_dir(),
        PathBuf::from(&g.user_data_dir),
        PathBuf::from(&g.shared_data_dir),
    ] {
        if root.as_os_str().is_empty() {
            continue;
        }
        push(root.join(&file));
        if let Some(stem) = file.strip_suffix(".yaml") {
            push(root.join(stem).join(&file));
        }
        // 2026-11-23：补上方案编译产物的真实布局。
        //
        // `rime_schema_open(id)` 会把 id 拼成 `<id>.schema` 再调 config_open，而
        // 编译产物实际在 `<root>/build/<id>/<id>.schema.yaml`。缺这一条候选，
        // `schema_open` 对任何已部署方案都会**恒失败**，服务端
        // `_LoadSchemaSpecificSettings` 首行就 return —— 表现是：
        //   * 方案 yaml 明明写了 `icon: "icons/wubi.ico"`，托盘却一直是内置「中」；
        //   * 字体 / 配色 / 每方案样式全部悄悄走默认值，没人报错。
        // 这条也与 librime 的 build 目录布局一致。
        if let Some(stem) = file.strip_suffix(".schema.yaml") {
            push(root.join("build").join(stem).join(&file));
        }
    }
    out
}

unsafe extern "C" fn rime_config_open(name: *const c_char, out: *mut RimeConfig) -> Bool {
    let Some(name) = read_cstr(name) else { return 0 };
    if out.is_null() {
        return 0;
    }
    let cands = {
        let g = global().lock().unwrap();
        config_file_candidates(&name, &g)
    };
    if crate::dbg_on() {
        eprintln!("[config] open {name:?} 候选 {:?}", cands);
    }
    let Some(text) = cands.iter().find_map(|p| std::fs::read_to_string(p).ok()) else {
        if crate::dbg_on() {
            eprintln!("[config] open {name:?} 失败：所有候选都读不到");
        }
        return 0;
    };
    let value = match serde_norway::from_str::<serde_norway::Value>(&text) {
        Ok(v) => v,
        Err(e) => {
            if crate::dbg_on() {
                eprintln!("[config] open {name:?} YAML 解析失败：{e}");
            }
            return 0;
        }
    };
    let boxed = Box::into_raw(Box::new(ConfigBox {
        value,
        cache: Default::default(),
    }));
    unsafe { (*out).ptr = boxed as *mut c_void };
    1
}

unsafe extern "C" fn rime_config_close(cfg: *mut RimeConfig) {
    if cfg.is_null() {
        return;
    }
    let p = unsafe { (*cfg).ptr } as *mut ConfigBox;
    if !p.is_null() {
        unsafe {
            (*cfg).ptr = std::ptr::null_mut();
            drop(Box::from_raw(p));
        }
    }
}

unsafe extern "C" fn rime_config_get_bool(
    cfg: *mut RimeConfig,
    path: *const c_char,
    out: *mut Bool,
) -> Bool {
    let Some(path) = read_cstr(path) else { return 0 };
    if out.is_null() {
        return 0;
    }
    let Some(c) = (unsafe { config_box(cfg) }) else { return 0 };
    match config_lookup(&c.value, &path).and_then(serde_norway::Value::as_bool) {
        Some(v) => {
            unsafe { *out = v as Bool };
            1
        }
        None => 0,
    }
}

unsafe extern "C" fn rime_config_get_int(
    cfg: *mut RimeConfig,
    path: *const c_char,
    out: *mut c_int,
) -> Bool {
    let Some(path) = read_cstr(path) else { return 0 };
    if out.is_null() {
        return 0;
    }
    let Some(c) = (unsafe { config_box(cfg) }) else { return 0 };
    match config_lookup(&c.value, &path).and_then(serde_norway::Value::as_i64) {
        Some(v) => {
            unsafe { *out = v as c_int };
            1
        }
        None => 0,
    }
}

unsafe extern "C" fn rime_config_get_double(
    cfg: *mut RimeConfig,
    path: *const c_char,
    out: *mut c_double,
) -> Bool {
    let Some(path) = read_cstr(path) else { return 0 };
    if out.is_null() {
        return 0;
    }
    let Some(c) = (unsafe { config_box(cfg) }) else { return 0 };
    match config_lookup(&c.value, &path).and_then(serde_norway::Value::as_f64) {
        Some(v) => {
            unsafe { *out = v };
            1
        }
        None => 0,
    }
}

unsafe extern "C" fn rime_config_get_string(
    cfg: *mut RimeConfig,
    path: *const c_char,
    buffer: *mut c_char,
    buffer_size: usize,
) -> Bool {
    let Some(path) = read_cstr(path) else { return 0 };
    if buffer.is_null() || buffer_size == 0 {
        return 0;
    }
    let Some(c) = (unsafe { config_box(cfg) }) else { return 0 };
    let Some(v) = config_lookup(&c.value, &path) else {
        return 0;
    };
    let text = match v {
        serde_norway::Value::String(s) => s.clone(),
        serde_norway::Value::Number(n) => n.to_string(),
        serde_norway::Value::Bool(b) => b.to_string(),
        _ => return 0,
    };
    let bytes = text.as_bytes();
    let n = bytes.len().min(buffer_size - 1);
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer as *mut u8, n);
        *buffer.add(n) = 0;
    }
    1
}

unsafe extern "C" fn rime_config_get_cstring(
    cfg: *mut RimeConfig,
    path: *const c_char,
) -> *const c_char {
    let Some(path) = read_cstr(path) else {
        return std::ptr::null();
    };
    let Some(c) = (unsafe { config_box(cfg) }) else {
        return std::ptr::null();
    };
    if let Some(hit) = c.cache.get(&path) {
        return hit.as_ptr();
    }
    let Some(v) = config_lookup(&c.value, &path) else {
        return std::ptr::null();
    };
    let text = match v {
        serde_norway::Value::String(s) => s.clone(),
        serde_norway::Value::Number(n) => n.to_string(),
        serde_norway::Value::Bool(b) => b.to_string(),
        _ => return std::ptr::null(),
    };
    match std::ffi::CString::new(text) {
        Ok(cs) => {
            let ptr = cs.as_ptr();
            c.cache.insert(path, cs);
            ptr
        }
        Err(_) => std::ptr::null(),
    }
}

/// 配置签名只用于缓存失效判断；这里没有缓存层，直接返回成功。
unsafe extern "C" fn rime_config_update_signature(_cfg: *mut RimeConfig, _path: *const c_char) -> Bool {
    1
}

unsafe extern "C" fn rime_config_begin_map(
    iter: *mut RimeConfigIterator,
    cfg: *mut RimeConfig,
    path: *const c_char,
) -> Bool {
    if iter.is_null() {
        return 0;
    }
    let prefix = read_cstr(path).unwrap_or_default();
    let Some(c) = (unsafe { config_box(cfg) }) else { return 0 };
    let Some(serde_norway::Value::Mapping(map)) = config_lookup(&c.value, &prefix) else {
        return 0;
    };
    let keys: Vec<String> = map
        .keys()
        .filter_map(|k| k.as_str().map(str::to_string))
        .collect();
    let boxed = Box::into_raw(Box::new(ConfigIterBox {
        keys,
        // usize::MAX 是「尚未开始」哨兵：config_next 用 wrapping_add(1) 从 0 起步。
        // 旧版这里写 0，导致第一次 next 直接跳到 keys[1]，`style/*` 的首键永远读不到。
        index: usize::MAX,
        cur_key: Default::default(),
        cur_path: Default::default(),
        prefix,
    }));
    unsafe {
        (*iter).map = boxed as *mut c_void;
        (*iter).list = std::ptr::null_mut();
        (*iter).index = -1;
        (*iter).key = std::ptr::null();
        (*iter).path = std::ptr::null();
    }
    1
}

/// `config_begin_list`：迭代 YAML 序列，产出 `prefix/@0`、`prefix/@1` …。
///
/// ⚠️ 这个槽位**绝不能是 NULL**。WeaselServer 的
/// `RimeWithWeaselHandler::_UpdateShowNotifications()` 在 `weasel.yaml` 没写
/// `show_notifications`（或写成列表）时，会经 `ForEachRimeList` **不判空直接调用**它。
/// 2026-11-06 实测：槽位为 NULL → `call [rax+0x228]` 跳到地址 0，
/// `0xC0000005 @ 0x0`，服务每次启动必崩。
unsafe extern "C" fn rime_config_begin_list(
    iter: *mut RimeConfigIterator,
    cfg: *mut RimeConfig,
    path: *const c_char,
) -> Bool {
    if iter.is_null() {
        return 0;
    }
    let prefix = read_cstr(path).unwrap_or_default();
    let Some(c) = (unsafe { config_box(cfg) }) else {
        return 0;
    };
    let Some(serde_norway::Value::Sequence(seq)) = config_lookup(&c.value, &prefix) else {
        return 0;
    };
    let keys: Vec<String> = (0..seq.len()).map(|i| format!("@{i}")).collect();
    let boxed = Box::into_raw(Box::new(ConfigIterBox {
        keys,
        index: usize::MAX,
        cur_key: Default::default(),
        cur_path: Default::default(),
        prefix,
    }));
    unsafe {
        (*iter).map = boxed as *mut c_void;
        (*iter).list = std::ptr::null_mut();
        (*iter).index = -1;
        (*iter).key = std::ptr::null();
        (*iter).path = std::ptr::null();
    }
    1
}

unsafe extern "C" fn rime_config_list_size(
    cfg: *mut RimeConfig,
    key: *const c_char,
) -> usize {
    let Some(key) = read_cstr(key) else { return 0 };
    let Some(c) = (unsafe { config_box(cfg) }) else {
        return 0;
    };
    config_lookup(&c.value, &key)
        .and_then(serde_norway::Value::as_sequence)
        .map_or(0, |s| s.len())
}

unsafe extern "C" fn rime_config_next(iter: *mut RimeConfigIterator) -> Bool {
    if iter.is_null() {
        return 0;
    }
    let p = unsafe { (*iter).map } as *mut ConfigIterBox;
    if p.is_null() {
        return 0;
    }
    let b = unsafe { &mut *p };
    let next = b.index.wrapping_add(1);
    if next >= b.keys.len() {
        return 0;
    }
    b.index = next;
    let key = b.keys[b.index].clone();
    let full = if b.prefix.is_empty() {
        key.clone()
    } else {
        format!("{}/{}", b.prefix.trim_matches('/'), key)
    };
    b.cur_key = std::ffi::CString::new(key).unwrap_or_default();
    b.cur_path = std::ffi::CString::new(full).unwrap_or_default();
    unsafe {
        (*iter).index = b.index as c_int;
        (*iter).key = b.cur_key.as_ptr();
        (*iter).path = b.cur_path.as_ptr();
    }
    1
}

unsafe extern "C" fn rime_config_end(iter: *mut RimeConfigIterator) {
    if iter.is_null() {
        return;
    }
    let p = unsafe { (*iter).map } as *mut ConfigIterBox;
    if !p.is_null() {
        unsafe {
            (*iter).map = std::ptr::null_mut();
            drop(Box::from_raw(p));
        }
    }
}

/// `RimeSchemaOpen`：Weasel 用它读方案的 `name` / `schema_id` 做列表展示。
/// 实现成"打开 `<id>.schema.yaml`"即可，读不到就返回失败（不崩）。
unsafe extern "C" fn rime_schema_open(id: *const c_char, out: *mut RimeConfig) -> Bool {
    let Some(id) = read_cstr(id) else { return 0 };
    let Ok(name) = std::ffi::CString::new(format!("{id}.schema")) else {
        return 0;
    };
    unsafe { rime_config_open(name.as_ptr(), out) }
}

// ----------------------------------------------------------------- ABI 完整性兜底桩
//
// 2026-11-06 血泪教训：`RimeApi` 里只要留一个 NULL 槽位，宿主就可能**不判空直接
// call**。librime 的约定是「可选函数为 null 即未实现、调用前应判空」，但 Weasel
// 并非处处遵守：`RimeWithWeasel.cpp` 的 `ForEachRimeList` 直接
// `rime_api->config_begin_list(...)`，而 weasel.yaml 默认没配 `show_notifications`，
// 于是服务每次启动都跳到地址 0（0xC0000005 @ 0x0）。
//
// 因此：**所有槽位一律挂函数指针**，能力未实现的用「返回假值」的安全桩表达，
// 由宿主自己走 fallback。发布自检也会扫描整张表，杜绝再流出带 NULL 的 DLL。

unsafe extern "C" fn rime_register_module(_module: *mut RimeModule) -> Bool {
    0
}

unsafe extern "C" fn rime_find_module(name: *const c_char) -> *mut RimeModule {
    // 2026-11-06：WeaselDeployer 的「输入法设定」第一件事就是 find_module("levers")，
    // 拿不到就直接 `return 1`（连窗口都不创建）。以前这里恒返回 NULL，导致设定打不开。
    // 现在挂一个最小 levers：方案清单可列出、可勾选保存，其余能力安全打桩。
    levers::find_module(name)
}

unsafe extern "C" fn rime_run_task(_task: *const c_char) -> Bool {
    0
}

unsafe extern "C" fn rime_config_init(out: *mut RimeConfig) -> Bool {
    if out.is_null() {
        return 0;
    }
    let boxed = Box::into_raw(Box::new(ConfigBox {
        value: serde_norway::Value::Mapping(Default::default()),
        cache: Default::default(),
    }));
    unsafe { (*out).ptr = boxed as *mut c_void };
    1
}

unsafe extern "C" fn rime_config_load_string(
    out: *mut RimeConfig,
    yaml: *const c_char,
) -> Bool {
    let Some(text) = read_cstr(yaml) else { return 0 };
    if out.is_null() {
        return 0;
    }
    let Ok(value) = serde_norway::from_str::<serde_norway::Value>(&text) else {
        return 0;
    };
    if !unsafe { (*out).ptr }.is_null() {
        unsafe { rime_config_close(out) };
    }
    let boxed = Box::into_raw(Box::new(ConfigBox {
        value,
        cache: Default::default(),
    }));
    unsafe { (*out).ptr = boxed as *mut c_void };
    1
}

// 写回类操作目前不支持：统一返回「失败」，宿主会走默认值/跳过，不会崩。
unsafe extern "C" fn rime_config_set_bool(
    cfg: *mut RimeConfig, key: *const c_char, value: Bool,
) -> Bool {
    let (Some(key), Some(c)) = (read_cstr(key), (unsafe { config_box(cfg) })) else { return 0 };
    if config_set_path(&mut c.value, &key, serde_norway::Value::Bool(value != 0)) {
        1
    } else {
        0
    }
}
unsafe extern "C" fn rime_config_set_int(
    cfg: *mut RimeConfig, key: *const c_char, value: c_int,
) -> Bool {
    let (Some(key), Some(c)) = (read_cstr(key), (unsafe { config_box(cfg) })) else { return 0 };
    if config_set_path(&mut c.value, &key, serde_norway::Value::Number((value as i64).into())) {
        1
    } else {
        0
    }
}
unsafe extern "C" fn rime_config_set_double(
    cfg: *mut RimeConfig, key: *const c_char, value: c_double,
) -> Bool {
    let (Some(key), Some(c)) = (read_cstr(key), (unsafe { config_box(cfg) })) else { return 0 };
    // serde_norway::Number 没有 from_f64；用 f64 直接构造 Value。
    if !value.is_finite() {
        return 0;
    }
    if config_set_path(&mut c.value, &key, serde_norway::Value::from(value)) {
        1
    } else {
        0
    }
}
unsafe extern "C" fn rime_config_set_string(
    cfg: *mut RimeConfig, key: *const c_char, value: *const c_char,
) -> Bool {
    let (Some(key), Some(val), Some(c)) =
        (read_cstr(key), read_cstr(value), (unsafe { config_box(cfg) }))
    else {
        return 0;
    };
    if config_set_path(&mut c.value, &key, serde_norway::Value::String(val)) {
        1
    } else {
        0
    }
}
unsafe extern "C" fn rime_config_get_item(
    _cfg: *mut RimeConfig, _key: *const c_char, _out: *mut RimeConfig,
) -> Bool { 0 }
unsafe extern "C" fn rime_config_set_item(
    _cfg: *mut RimeConfig, _key: *const c_char, _value: *mut RimeConfig,
) -> Bool { 0 }
unsafe extern "C" fn rime_config_clear(
    _cfg: *mut RimeConfig, _key: *const c_char,
) -> Bool { 0 }
unsafe extern "C" fn rime_config_create_list(
    _cfg: *mut RimeConfig, _key: *const c_char,
) -> Bool { 0 }
unsafe extern "C" fn rime_config_create_map(
    _cfg: *mut RimeConfig, _key: *const c_char,
) -> Bool { 0 }

/// `user_config_open` 读的是用户目录里的 `user.yaml` / `installation.yaml`，
/// `rime_config_open` 的候选路径已经覆盖用户目录，直接转发即可。
unsafe extern "C" fn rime_user_config_open(
    id: *const c_char,
    out: *mut RimeConfig,
) -> Bool {
    unsafe { rime_config_open(id, out) }
}

// capnproto 系列已废弃，宿主不会真正使用；给空实现防止误调用崩进程。
unsafe extern "C" fn rime_commit_proto(_id: RimeSessionId, _builder: *mut c_void) {}
unsafe extern "C" fn rime_context_proto(_id: RimeSessionId, _builder: *mut c_void) {}
unsafe extern "C" fn rime_status_proto(_id: RimeSessionId, _builder: *mut c_void) {}

unsafe extern "C" fn rime_get_state_label_abbreviated(
    _id: RimeSessionId,
    _option: *const c_char,
    _state: Bool,
    _abbreviated: Bool,
) -> RimeStringSlice {
    // 返回空串而不是 NULL，调用方 strcmp / 取 length 都安全。
    RimeStringSlice {
        str: EMPTY_CSTR.as_ptr() as *const c_char,
        length: 0,
    }
}

unsafe extern "C" fn rime_get_candidate_preview(
    _id: RimeSessionId,
    out: *mut RimeCandidatePreview,
) -> Bool {
    if !out.is_null() {
        unsafe {
            (*out).data_size = std::mem::size_of::<RimeCandidatePreview>() as c_int
                - std::mem::size_of::<c_int>() as c_int;
        }
    }
    0
}

unsafe extern "C" fn rime_free_candidate_preview(_p: *mut RimeCandidatePreview) {}

static EMPTY_CSTR: &[u8] = b"\0";

unsafe extern "C" fn rime_get_state_label(
    _id: RimeSessionId,
    _schema_id: *const c_char,
    _abbrev: Bool,
) -> *const c_char {
    // Weasel 用它显示状态栏文字；返回空串比返回 NULL 安全（调用方会 strcmp）。
    // 真正要显示"方案名"时应该查 schema list，这里先保证不崩、不返回 NULL。
    EMPTY_CSTR.as_ptr() as *const c_char
}

unsafe extern "C" fn rime_get_current_schema(
    id: RimeSessionId,
    buffer: *mut c_char,
    buffer_size: usize,
) -> Bool {
    if buffer.is_null() || buffer_size == 0 {
        return 0;
    }
    let g = global().lock().unwrap();
    let Some(s) = g.sessions.get(&id) else { return 0 };
    let sid = s.schema_id().unwrap_or("");
    let bytes = sid.as_bytes();
    let n = bytes.len().min(buffer_size - 1);
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer as *mut u8, n);
        *buffer.add(n) = 0;
    }
    1
}

unsafe extern "C" fn rime_select_schema(id: RimeSessionId, schema_id: *const c_char) -> Bool {
    let Some(sid) = read_cstr(schema_id) else { return 0 };
    let mut g = global().lock().unwrap();
    let build_dir = g.build_dir();
    let roots = g.data_roots();
    if let Some(s) = g.sessions.get_mut(&id) {
        let fresh = Session::create_with_roots(&build_dir, &sid, &roots);
        // 方案文件缺失/编译产物不全时 `Session` 的 engine 是 None。这里**不能**直接换掉
        // 原会话：换了之后这个会话对任何按键都返回"没吃掉、没候选"，用户看到的就是
        // "输入法突然哑了"（2026-10-29 的教训：选择必须是原子的"成功才换"）。
        if !fresh.has_engine() {
            return 0;
        }
        *s = fresh;
        1
    } else {
        0
    }
}

unsafe extern "C" fn rime_get_input(id: RimeSessionId) -> *const c_char {
    let g = global().lock().unwrap();
    let Some(s) = g.sessions.get(&id) else {
        return std::ptr::null();
    };
    let input = s.context().map(|c| c.input.clone()).unwrap_or_default();
    // 注意：返回内部字符串的静态副本（调用方用完即弃，MVP 简单 leak 一帧不现实，
    // 这里用 thread-local 缓存避免泄漏）
    INPUT_CACHE.with(|c| {
        let mut slot = c.borrow_mut();
        *slot = CString::new(input).unwrap_or_default();
        slot.as_ptr()
    })
}

thread_local! {
    static INPUT_CACHE: std::cell::RefCell<CString> = std::cell::RefCell::new(CString::default());
}

unsafe extern "C" fn rime_get_caret_pos(id: RimeSessionId) -> usize {
    let g = global().lock().unwrap();
    g.sessions
        .get(&id)
        .and_then(|s| s.context())
        .map(|c| c.caret_pos)
        .unwrap_or(0)
}

unsafe extern "C" fn rime_set_caret_pos(id: RimeSessionId, pos: usize) {
    if let Some(s) = global().lock().unwrap().sessions.get_mut(&id) {
        if let Some(c) = s.context_mut() {
            c.caret_pos = pos.min(c.input.len());
        }
    }
}

unsafe extern "C" fn rime_select_candidate(id: RimeSessionId, index: usize) -> Bool {
    let mut g = global().lock().unwrap();
    if let Some(s) = g.sessions.get_mut(&id) {
        // 走 `Session::choose`：它除了选中候选，还负责把 `context.commit_text` 搬到会话的
        // 提交通道（否则 `rime_get_commit` 永远取不到），并在「只确认前缀」时重排组合。
        return s.choose(index).is_some() as Bool;
    }
    0
}

/// `_on_current_page` 系列 API 的入参是**页内下标**；引擎内部的
/// `selected_index` / `choose()` 用**全局下标**。
///
/// 2026-12-08 修复：以前把页内下标直接转发给全局接口，导致在第 2/3 页
/// 按 Ctrl+数字调序或数字选词时，服务端把全局高亮拉回第 1 页，候选窗
/// 从 5 条突然变回 10 条、上屏的也不是屏幕上看到的那条。
fn page_index_to_global(page_size: usize, highlight: usize, index: usize) -> usize {
    let page_size = page_size.max(1);
    let page_no = highlight / page_size;
    page_no * page_size + index.min(page_size - 1)
}

unsafe fn on_current_page_global_index(id: RimeSessionId, index: usize) -> usize {
    let g = global().lock().unwrap();
    let Some(s) = g.sessions.get(&id) else {
        return index;
    };
    let Some(c) = s.context() else {
        return index;
    };
    let page_size = c.page_size.max(1) as usize;
    let highlight = c.highlight_index();
    page_index_to_global(page_size, highlight, index)
}

unsafe extern "C" fn rime_select_candidate_on_current_page(id: RimeSessionId, index: usize) -> Bool { unsafe {
    // 页内下标 → 全局下标后再走 `s.choose()`（它内部按全局 selected_index 工作）。
    let global_index = on_current_page_global_index(id, index);
    rime_select_candidate(id, global_index)
}}

unsafe extern "C" fn rime_change_page(id: RimeSessionId, backward: Bool) -> Bool {
    let mut g = global().lock().unwrap();
    if let Some(s) = g.sessions.get_mut(&id) {
        if let Some(c) = s.context_mut() {
            let delta = if backward != 0 {
                -(c.page_size as isize)
            } else {
                c.page_size as isize
            };
            c.move_highlight(delta);
            return 1;
        }
    }
    0
}

unsafe extern "C" fn rime_delete_candidate(_id: RimeSessionId, _index: usize) -> Bool {
    0
}
unsafe extern "C" fn rime_delete_candidate_on_current_page(_id: RimeSessionId, _index: usize) -> Bool {
    0
}

unsafe extern "C" fn rime_highlight_candidate(id: RimeSessionId, index: usize) -> Bool {
    let mut g = global().lock().unwrap();
    if let Some(s) = g.sessions.get_mut(&id) {
        if let Some(c) = s.context_mut() {
            let idx = index.min(c.menu_candidate_count().saturating_sub(1));
            c.highlight(idx);
            return 1;
        }
    }
    0
}
unsafe extern "C" fn rime_highlight_candidate_on_current_page(
    id: RimeSessionId,
    index: usize,
) -> Bool { unsafe {
    // 同上：`highlight_candidate_on_current_page` 入参是页内下标，
    // `rime_highlight_candidate` 内部按全局 selected_index 处理。
    let global_index = on_current_page_global_index(id, index);
    rime_highlight_candidate(id, global_index)
}}

unsafe extern "C" fn rime_candidate_list_begin(
    id: RimeSessionId,
    iter: *mut RimeCandidateListIterator,
) -> Bool { unsafe {
    if iter.is_null() {
        return 0;
    }
    let mut g = global().lock().unwrap();
    let Some(s) = g.sessions.get_mut(&id) else {
        return 0;
    };
    (*iter).index = 0;
    let count = s
        .engine_mut()
        .and_then(|e| e.context.composition.segmentation.segments.first().map(|seg| seg.menu.as_ref().map(|m| m.candidate_count()).unwrap_or(0)))
        .unwrap_or(0);
    if count == 0 {
        return 0;
    }
    let _ = count;
    (*iter).index = 0;
    1
}}

unsafe extern "C" fn rime_candidate_list_next(iter: *mut RimeCandidateListIterator) -> Bool { unsafe {
    if iter.is_null() {
        return 0;
    }
    (*iter).index += 1;
    1
}}

unsafe extern "C" fn rime_candidate_list_end(_iter: *mut RimeCandidateListIterator) {}

unsafe extern "C" fn rime_candidate_list_from_index(
    _id: RimeSessionId,
    _iter: *mut RimeCandidateListIterator,
    _index: c_int,
) -> Bool {
    0
}

/// 服务端 Ctrl+Alt+数字用：按**全局**序号取候选文本。
///
/// 与 `rime_*_on_current_page` 不同，这里不做页内→全局换算：入参本身就是
/// `Menu` 的全局下标。走 `candidate_at_unbounded()`，避免 12ms 前瞻预算把
/// 第 11 条以后的候选截断（1.0.0 踩过同一个坑）。
unsafe extern "C" fn rime_candidate_text_at_index(
    id: RimeSessionId,
    index: usize,
    buf: *mut c_char,
    cap: usize,
) -> Bool { unsafe {
    if buf.is_null() || cap < 2 {
        return 0;
    }
    let g = global().lock().unwrap();
    let Some(s) = g.sessions.get(&id) else {
        return 0;
    };
    let Some(c) = s.context() else {
        return 0;
    };
    let Some(seg) = c.composition.back() else {
        return 0;
    };
    let Some(menu) = seg.menu.as_ref() else {
        return 0;
    };
    let Some(cand) = menu.candidate_at_unbounded(index) else {
        return 0;
    };
    let bytes = cand.text.as_bytes();
    if bytes.len() + 1 > cap {
        return 0;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr() as *const c_char, buf, bytes.len());
    *buf.add(bytes.len()) = 0;
    1
}}

unsafe extern "C" fn rime_simulate_key_sequence(id: RimeSessionId, sequence: *const c_char) -> Bool {
    let Some(seq) = read_cstr(sequence) else { return 0 };
    let mut ok = true;
    for token in seq.split_whitespace() {
        match KeyEvent::parse(token) {
            Some(key) => {
                let mut g = global().lock().unwrap();
                if let Some(s) = g.sessions.get_mut(&id) {
                    if !s.process_key(key.keycode, key.modifier) {
                        ok = false;
                    }
                }
            }
            None => ok = false,
        }
    }
    ok as Bool
}

unsafe extern "C" fn rime_get_version() -> *const c_char {
    b"librime-next 0.1.0\0".as_ptr() as *const c_char
}

unsafe extern "C" fn rime_set_input(id: RimeSessionId, input: *const c_char) {
    let Some(text) = read_cstr(input) else { return };
    // 两段分开借用：先改 input，再重算组合（共用同一 session 的两次可变借用不可重叠）
    {
        let mut g = global().lock().unwrap();
        if let Some(sess) = g.sessions.get_mut(&id) {
            if let Some(c) = sess.context_mut() {
                c.set_input(&text);
            }
        }
    }
    {
        let mut g = global().lock().unwrap();
        if let Some(sess) = g.sessions.get_mut(&id) {
            if let Some(e) = sess.engine_mut() {
                e.compose();
            }
        }
    }
}

// `dir: &str` 在 ABI 上不是 C 兼容的（实参是两个机器字），但 copy_dir 只在本文件内部
// 以 Rust 调用约定使用，从不跨 FFI 边界交给 C 侧，所以显式放行而不是改签名。
#[allow(improper_ctypes_definitions)]
unsafe extern "C" fn copy_dir(out: *mut c_char, buffer_size: usize, dir: &str) { unsafe {
    if out.is_null() || buffer_size == 0 {
        return;
    }
    let bytes = dir.as_bytes();
    let n = bytes.len().min(buffer_size - 1);
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), out as *mut u8, n);
    *out.add(n) = 0;
}}

unsafe extern "C" fn rime_get_shared_data_dir_s(out: *mut c_char, n: usize) { unsafe {
    let g = global().lock().unwrap();
    copy_dir(out, n, &g.shared_data_dir);
}}
unsafe extern "C" fn rime_get_user_data_dir_s(out: *mut c_char, n: usize) { unsafe {
    let g = global().lock().unwrap();
    copy_dir(out, n, &g.user_data_dir);
}}
unsafe extern "C" fn rime_get_prebuilt_data_dir_s(out: *mut c_char, n: usize) { unsafe {
    let g = global().lock().unwrap();
    copy_dir(out, n, &g.prebuilt_data_dir);
}}
unsafe extern "C" fn rime_get_staging_dir_s(out: *mut c_char, n: usize) { unsafe {
    let g = global().lock().unwrap();
    copy_dir(out, n, &g.staging_dir);
}}
unsafe extern "C" fn rime_get_sync_dir_s(out: *mut c_char, n: usize) { unsafe {
    copy_dir(out, n, "");
}}
unsafe extern "C" fn rime_get_user_id() -> *const c_char {
    b"librime-next\0".as_ptr() as *const c_char
}
unsafe extern "C" fn rime_get_shared_data_dir() -> *const c_char {
    b"\0".as_ptr() as *const c_char
}
unsafe extern "C" fn rime_get_user_data_dir() -> *const c_char {
    b"\0".as_ptr() as *const c_char
}
unsafe extern "C" fn rime_get_sync_dir() -> *const c_char {
    b"\0".as_ptr() as *const c_char
}
unsafe extern "C" fn rime_get_prebuilt_data_dir() -> *const c_char {
    b"\0".as_ptr() as *const c_char
}
unsafe extern "C" fn rime_get_staging_dir() -> *const c_char {
    b"\0".as_ptr() as *const c_char
}
unsafe extern "C" fn rime_get_user_data_sync_dir(_out: *mut c_char, _n: usize) {}

// ----------------------------------------------------------------- 三个根目录的 get/set
//
// 三个路径（程序文件夹 / 共享数据目录 / 用户数据目录）各自有 get + set：
// - `get_*_s(out, n)`：线程安全地把路径拷进调用方缓冲区（标准做法，无泄漏）。
// - `get_*()`：返回线程本地缓冲区的指针，调用方应在下次调用前用完（同 librime 的
//   `get_user_data_dir` 约定：返回内部缓冲、可覆盖、不可 free）。
// - `set_*`：运行期注入/覆盖，同时写进 `Global` 与已存在的 `Deployer`，使后续 `deploy()`
//   经 `layout()` 读到最新路径（2026-10-25：部署强制走用户文件夹，但根可由宿主经 API 设）。

thread_local! {
    static PROGRAM_DIR_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "C" fn rime_get_program_dir() -> *const c_char {
    let g = global().lock().unwrap();
    PROGRAM_DIR_BUF.with(|b| {
        let mut buf = b.borrow_mut();
        buf.clear();
        buf.extend_from_slice(g.program_dir.as_bytes());
        buf.push(0);
        buf.as_ptr() as *const c_char
    })
}

unsafe extern "C" fn rime_get_program_dir_s(out: *mut c_char, n: usize) { unsafe {
    let g = global().lock().unwrap();
    copy_dir(out, n, &g.program_dir);
}}

unsafe extern "C" fn rime_set_program_dir(dir: *const c_char) {
    if let Some(s) = read_cstr(dir) {
        let mut g = global().lock().unwrap();
        g.program_dir = s.clone();
        if let Some(d) = g.deployer.as_mut() {
            d.set_program_dir(PathBuf::from(s));
        }
    }
}

unsafe extern "C" fn rime_set_shared_data_dir(dir: *const c_char) {
    if let Some(s) = read_cstr(dir) {
        let mut g = global().lock().unwrap();
        g.shared_data_dir = s.clone();
        if let Some(d) = g.deployer.as_mut() {
            d.set_shared_data_dir(PathBuf::from(s));
        }
    }
}

unsafe extern "C" fn rime_set_user_data_dir(dir: *const c_char) {
    if let Some(s) = read_cstr(dir) {
        let user = PathBuf::from(&s);
        // build 只存在于用户文件夹（2026-10-25 硬规则）：用户目录变更 ⇒ staging 重算
        let staging = user.join("build");
        let mut g = global().lock().unwrap();
        g.user_data_dir = s.clone();
        g.staging_dir = staging.to_string_lossy().to_string();
        if let Some(d) = g.deployer.as_mut() {
            d.set_user_data_dir(user);
            d.staging_dir = staging;
        }
    }
}

// 其余函数：安全打桩（MVP 暂不实现 deploy / config 读写 / proto）
unsafe extern "C" fn stub_false() -> Bool {
    0
}
unsafe extern "C" fn stub_true() -> Bool {
    1
}

// ----------------------------------------------------------------- RimeApi 单例

fn build_api() -> RimeApi {
    RimeApi {
        data_size: std::mem::size_of::<RimeApi>() as c_int - std::mem::size_of::<c_int>() as c_int,
        setup: Some(rime_setup),
        set_notification_handler: Some(rime_set_notification_handler),
        initialize: Some(rime_initialize),
        finalize: Some(rime_finalize),
        // —— 全表禁止出现 None ——
        // 早先按「rime 约定：可选函数为 null 即未实现，前端会判空」留了一批 None，
        // 结果 Weasel 的 ForEachRimeList 不判空直接 call 了 config_begin_list，
        // 服务每次启动都 0xC0000005 @ 0x0。未实现的能力一律挂安全桩返回假值。
        start_maintenance: Some(rime_start_maintenance),
        is_maintenance_mode: Some(rime_is_maintenance_mode),
        join_maintenance_thread: Some(rime_join_maintenance_thread),
        deployer_initialize: Some(rime_deployer_initialize),
        prebuild: Some(rime_prebuild),
        deploy: Some(rime_deploy),
        deploy_schema: Some(rime_deploy_schema),
        deploy_config_file: Some(rime_deploy_config_file),
        sync_user_data: Some(rime_sync_user_data),
        create_session: Some(rime_create_session),
        find_session: Some(rime_find_session),
        destroy_session: Some(rime_destroy_session),
        cleanup_stale_sessions: Some(rime_cleanup_stale_sessions),
        cleanup_all_sessions: Some(rime_cleanup_all_sessions),
        process_key: Some(rime_process_key),
        commit_composition: Some(rime_commit_composition),
        clear_composition: Some(rime_clear_composition),
        get_commit: Some(rime_get_commit),
        free_commit: Some(rime_free_commit),
        get_context: Some(rime_get_context),
        free_context: Some(rime_free_context),
        get_status: Some(rime_get_status),
        free_status: Some(rime_free_status),
        set_option: Some(rime_set_option),
        get_option: Some(rime_get_option),
        set_property: Some(rime_set_property),
        get_property: Some(rime_get_property),
        get_schema_list: Some(rime_get_schema_list),
        free_schema_list: Some(rime_free_schema_list),
        get_current_schema: Some(rime_get_current_schema),
        select_schema: Some(rime_select_schema),
        schema_open: Some(rime_schema_open),
        config_open: Some(rime_config_open),
        config_close: Some(rime_config_close),
        config_get_bool: Some(rime_config_get_bool),
        config_get_int: Some(rime_config_get_int),
        config_get_double: Some(rime_config_get_double),
        config_get_string: Some(rime_config_get_string),
        config_get_cstring: Some(rime_config_get_cstring),
        config_update_signature: Some(rime_config_update_signature),
        config_begin_map: Some(rime_config_begin_map),
        config_next: Some(rime_config_next),
        config_end: Some(rime_config_end),
        simulate_key_sequence: Some(rime_simulate_key_sequence),
        register_module: Some(rime_register_module),
        find_module: Some(rime_find_module),
        run_task: Some(rime_run_task),
        get_shared_data_dir: Some(rime_get_shared_data_dir),
        get_user_data_dir: Some(rime_get_user_data_dir),
        get_sync_dir: Some(rime_get_sync_dir),
        get_user_id: Some(rime_get_user_id),
        get_user_data_sync_dir: Some(rime_get_user_data_sync_dir),
        config_init: Some(rime_config_init),
        config_load_string: Some(rime_config_load_string),
        config_set_bool: Some(rime_config_set_bool),
        config_set_int: Some(rime_config_set_int),
        config_set_double: Some(rime_config_set_double),
        config_set_string: Some(rime_config_set_string),
        config_get_item: Some(rime_config_get_item),
        config_set_item: Some(rime_config_set_item),
        config_clear: Some(rime_config_clear),
        config_create_list: Some(rime_config_create_list),
        config_create_map: Some(rime_config_create_map),
        config_list_size: Some(rime_config_list_size),
        config_begin_list: Some(rime_config_begin_list),
        get_input: Some(rime_get_input),
        get_caret_pos: Some(rime_get_caret_pos),
        select_candidate: Some(rime_select_candidate),
        get_version: Some(rime_get_version),
        set_caret_pos: Some(rime_set_caret_pos),
        select_candidate_on_current_page: Some(rime_select_candidate_on_current_page),
        candidate_text_at_index: Some(rime_candidate_text_at_index),
        candidate_list_begin: Some(rime_candidate_list_begin),
        candidate_list_next: Some(rime_candidate_list_next),
        candidate_list_end: Some(rime_candidate_list_end),
        user_config_open: Some(rime_user_config_open),
        candidate_list_from_index: Some(rime_candidate_list_from_index),
        get_prebuilt_data_dir: Some(rime_get_prebuilt_data_dir),
        get_staging_dir: Some(rime_get_staging_dir),
        commit_proto: Some(rime_commit_proto),
        context_proto: Some(rime_context_proto),
        status_proto: Some(rime_status_proto),
        get_state_label: Some(rime_get_state_label),
        delete_candidate: Some(rime_delete_candidate),
        delete_candidate_on_current_page: Some(rime_delete_candidate_on_current_page),
        get_state_label_abbreviated: Some(rime_get_state_label_abbreviated),
        set_input: Some(rime_set_input),
        get_shared_data_dir_s: Some(rime_get_shared_data_dir_s),
        get_user_data_dir_s: Some(rime_get_user_data_dir_s),
        get_prebuilt_data_dir_s: Some(rime_get_prebuilt_data_dir_s),
        get_staging_dir_s: Some(rime_get_staging_dir_s),
        get_sync_dir_s: Some(rime_get_sync_dir_s),
        highlight_candidate: Some(rime_highlight_candidate),
        highlight_candidate_on_current_page: Some(rime_highlight_candidate_on_current_page),
        change_page: Some(rime_change_page),
        get_program_dir: Some(rime_get_program_dir),
        get_program_dir_s: Some(rime_get_program_dir_s),
        set_program_dir: Some(rime_set_program_dir),
        set_shared_data_dir: Some(rime_set_shared_data_dir),
        set_user_data_dir: Some(rime_set_user_data_dir),
        get_candidate_preview: Some(rime_get_candidate_preview),
        free_candidate_preview: Some(rime_free_candidate_preview),
    }
}

/// 对外 ABI 单例。`RimeApi` 只含函数指针与裸指针，故 `Sync`；用 `OnceLock` 取代
/// `static mut`（edition 2024 已禁止对 `static mut` 取引用）。
static RIME_API: OnceLock<RimeApi> = OnceLock::new();

/// 2026-11-16：98WB-0 字根字体只在**本进程**私有加载，不写系统字体目录。
///
/// 注释里的字根是私用区码位，只有 98WB-0 有字形；用户要求「不安装、直接显示」。
/// `AddFontResourceExW(..., FR_PRIVATE, ...)` 正好满足：注册到当前进程，
/// 进程退出即失效，不污染系统。
#[cfg(windows)]
fn ensure_private_radical_font() {
    use std::os::windows::ffi::OsStrExt;
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        #[link(name = "gdi32")]
        unsafe extern "system" {
            fn AddFontResourceExW(
                name: *const u16,
                fl: u32,
                pdv: *mut c_void,
            ) -> c_int;
        }
        const FR_PRIVATE: u32 = 0x10;
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let Some(dir) = exe.parent() else { return };
        let path = dir.join("data").join("fonts").join("98WB-0.otf");
        if !path.is_file() {
            return;
        }
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let added = unsafe { AddFontResourceExW(wide.as_ptr(), FR_PRIVATE, std::ptr::null_mut()) };
        if crate::dbg_on() {
            eprintln!("[font] private 98WB-0 added={added} path={}", path.display());
        }
    });
}

/// 对外入口：`RimeApi* rime_get_api()`。
#[unsafe(no_mangle)]
pub extern "C" fn rime_get_api() -> *const RimeApi {
    #[cfg(windows)]
    ensure_private_radical_font();
    RIME_API.get_or_init(build_api) as *const RimeApi
}

// ------------------------------------------------- 以形查音（`~` 前缀）
//
// 为什么放在引擎里而不是服务端的 translator：Rime 的 `affix_segmentor` +
// `table_translator` 组合实测只能查单字（`~khl` → 盅），4 码词组恒为 0
// （`~khlg` → 中国查不到），穷举五种配置改法无效。这里改为自己读词库、
// 自建前缀索引、自拼拼音，行为完全可控。
//
// 数据源由调用方传绝对路径（服务端在启动时调一次 `rime_zhuyin_load`）：
//   * `<Rime>/dict/wubi98_ci/wubi98_ci.dict.yaml`（五笔词表，37 万条）
//   * `<Rime>/dict/luna_pinyin/luna_pinyin.dict.yaml`（拼音表，6.5 万条）

/// 加载以形查音索引。入参是 **Rime 用户目录**（如 `%APPDATA%\Rime`），
/// 三个词库的相对位置由 Rust 自己拼 —— C++ 不需要知道文件布局。
/// 返回条目数，0 = 失败（文件缺失/格式错）。幂等。
#[unsafe(no_mangle)]
pub extern "C" fn rime_zhuyin_load(user_dir: *const c_char) -> u32 {
    let Some(dir) = read_cstr(user_dir) else {
        return 0;
    };
    crate::zhuyin::load(&dir).map(|n| n as u32).unwrap_or(0)
}

/// 已加载条目数（0 = 未加载）。
#[unsafe(no_mangle)]
pub extern "C" fn rime_zhuyin_size() -> u32 {
    crate::zhuyin::size() as u32
}

/// 查询：入参是**已剥掉 `~`** 的编码前缀。
///
/// 返回行式文本，每行 `文本\t拼音`（拼音可能为空）；无命中返回空串。
/// 返回的串需调用方用 [`rime_zhuyin_free`] 释放。
#[unsafe(no_mangle)]
pub extern "C" fn rime_zhuyin_lookup(code: *const c_char) -> *mut c_char {
    let Some(code) = read_cstr(code) else {
        return std::ptr::null_mut();
    };
    let hits = crate::zhuyin::lookup(&code);
    let mut out = String::with_capacity(hits.len() * 24);
    for h in hits {
        out.push_str(&h.text);
        out.push('\t');
        out.push_str(&h.pinyin);
        out.push('\n');
    }
    match CString::new(out) {
        Ok(c) => c.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// 释放 [`rime_zhuyin_lookup`] 返回的字符串。
#[unsafe(no_mangle)]
pub extern "C" fn rime_zhuyin_free(p: *mut c_char) {
    if p.is_null() {
        return;
    }
    // SAFETY: 指针只能来自上面的 `CString::into_raw`。
    unsafe { drop(CString::from_raw(p)); }
}

// ----------------------------------------------------------------- 宿主路径冒烟测试
//
// 这条测试刻意走和宿主（`Engine/src/librime/mod.rs` 的 `Librime::load`）**完全一致**的
// 调用序列：`rime_initialize`（只传 shared/user，staging_dir = null）→ `rime_create_session`
// → 逐个 `rime_process_key` → `rime_get_context` 读候选。
//
// 之前的 `repro_real_luna_pinyin` 直接 `Session::create_with_roots` 绕过了 C-API 全局态，
// 因此没暴露 `build_dir()` 在 staging_dir 为空时回退到 `shared_data_dir/build`（程序目录，
// 那里没有 .bin）的 bug。这条测试能直接复现宿主线上行为。


// ===========================================================================
// 2026-12-06 R1/R5 落地：Rust 纯逻辑经 C ABI 导出，供 C++ 服务端动态调用。
// 设计：C++ 用 GetProcAddress 取函数，成功走 Rust（已 golden 验证），
//       取不到 / 返回空则回退原 C++ 分支 —— 零功能风险、不新增 DLL。
// 字符串统一用 rime_rust_free 释放（CString::into_raw / from_raw 配对）。
// ===========================================================================

/// `\` 大写数字：输入数字串，返回 4 行候选（换行分隔）：
/// 壹… / 壹…元整 / 小写 / 原样。对应 C++ `_BuildNumCandidates()`。
#[unsafe(no_mangle)]
pub extern "C" fn rime_num_candidates(buf: *const c_char) -> *mut c_char {
    let Some(s) = read_cstr(buf) else {
        return std::ptr::null_mut();
    };
    let v = weasel_server_rs::digits::num_candidates(&s);
    if v.is_empty() {
        return std::ptr::null_mut();
    }
    match CString::new(v.join("\n")) {
        Ok(c) => c.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// 五笔98 口诀：输入键字符（大小写皆可），返回 `区位|口诀`（如 `11|王旁青头五夫一`）。
/// 无此键返回空串。对应 C++ `Wubi98MnemonicOf()`。
#[unsafe(no_mangle)]
pub extern "C" fn rime_wubi98_mnemonic(key: *const c_char) -> *mut c_char {
    let Some(s) = read_cstr(key) else {
        return std::ptr::null_mut();
    };
    let ch = s.chars().next().unwrap_or('\0');
    let out = match radical_keyboard::mnemonic_of(ch) {
        Some(m) => format!("{}|{}", m.area, m.text),
        None => String::new(),
    };
    match CString::new(out) {
        Ok(c) => c.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// 五笔98 拆分结果文本：输入词条，返回 `BuildWubiSplitAnalysis` 文本（可能为空）。
/// 对应 C++ `BuildWubiSplitAnalysis()`。
#[unsafe(no_mangle)]
pub extern "C" fn rime_wubi_split_analysis(word: *const c_char) -> *mut c_char {
    let Some(s) = read_cstr(word) else {
        return std::ptr::null_mut();
    };
    let out = radical_keyboard::build_split_analysis(&s);
    match CString::new(out) {
        Ok(c) => c.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// 词语整词编码：输入词条，按五笔98词组规则从单字全码拼出码
/// （如「可能」→ `skce`、`教师`→`ftjg`）。对应 z 键反查/候选注释的 code 库结果。
/// 供 C++ 两个反查框显示；单字或无法拼出时返回空串。
#[unsafe(no_mangle)]
pub extern "C" fn rime_phrase_code(word: *const c_char) -> *mut c_char {
    let Some(s) = read_cstr(word) else {
        return std::ptr::null_mut();
    };
    let out = radical_keyboard::phrase_code(&s).unwrap_or_default();
    match CString::new(out) {
        Ok(c) => c.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// 词语拼音（z 键反查同源）：逐字取带调读音，`'` 标音节边界。
/// 如「可能」→ `kě'néng`。供反查框整词编码行「整词 可能 = skce kě'néng」显示。
/// 需先调 `rime_zhuyin_load` 加载拼音索引；未加载/缺读音返回空串。
#[unsafe(no_mangle)]
pub extern "C" fn rime_phrase_pinyin(word: *const c_char) -> *mut c_char {
    let Some(s) = read_cstr(word) else {
        return std::ptr::null_mut();
    };
    let out = crate::zhuyin::phrase_pinyin(&s);
    match CString::new(out) {
        Ok(c) => c.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// 释放上面函数返回的 C 字符串。
#[unsafe(no_mangle)]
pub extern "C" fn rime_rust_free(p: *mut c_char) {
    if p.is_null() {
        return;
    }
    unsafe { drop(CString::from_raw(p)); }
}

#[cfg(test)]
mod host_smoke {
    use super::*;
    use std::ffi::{CStr, CString};

    #[test]
    fn on_current_page_index_maps_to_global_selected_index() {
        // 2026-12-08 回归：第 3 页（highlight=24, page_size=10）的页内第 5 条
        // 必须是全局 24，不能当全局 4 —— 否则会跳回第 1 页并把 ε 上屏。
        assert_eq!(page_index_to_global(10, 4, 4), 4);
        assert_eq!(page_index_to_global(10, 14, 4), 14);
        assert_eq!(page_index_to_global(10, 24, 4), 24);
        assert_eq!(page_index_to_global(10, 20, 0), 20);
        // 页内下标按 page_size 封顶；末页实际只有 5 条时，调用方只会传 0..4，
        // 因此 24+4=24（正好是末页最后一条），不会越到下一页。
        assert_eq!(page_index_to_global(10, 24, 4), 24);
        assert_eq!(page_index_to_global(10, 24, 9), 29);
        assert_eq!(page_index_to_global(0, 0, 3), 0, "无效页大小按 1 处理");
    }

    /// 2026-12-05 用户实测「Ctrl+Shift+M 切换时伪方案也参与循环」：
    /// get_schema_list 读用户 default.custom.yaml 命中后立刻 return，
    /// 于是 build/default.yaml 里的 wb_spelling 原样进了方案列表。
    /// 伪方案只留 schema/schema.yaml 供反查词库编译，绝不出现在任何可选列表。
    #[test]
    fn parse_schema_list_filters_pseudo_schema_everywhere() {
        // 用户 patch 形式（1.0.0 的真实 bug：这一条命中后直接 return）
        let patch = "patch:\n  schema_list:\n    - {schema: wubi98_ci}\n    - {schema: wb_spelling}\n    - {schema: luna_pinyin}\n    - {schema: easy_en}\n";
        let mut v = Vec::new();
        parse_schema_list(patch, &mut v);
        let ids: Vec<&str> = v.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["wubi98_ci", "luna_pinyin", "easy_en"]);

        // build/default.yaml 编译形式（`-\n  schema: xxx`）
        let compiled = "schema_list:\n  -\n    schema: wubi98_ci\n  -\n    schema: wb_spelling\n  -\n    schema: luna_pinyin\n";
        let mut v = Vec::new();
        parse_schema_list(compiled, &mut v);
        let ids: Vec<&str> = v.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["wubi98_ci", "luna_pinyin"]);

        // 三种方案书写混排也不能漏
        let mixed = "schema_list:\n  - wubi98_ci\n  - {schema: wb_spelling}\n  - schema: easy_en\n";
        let mut v = Vec::new();
        parse_schema_list(mixed, &mut v);
        assert!(!v.iter().any(|(id, _)| id == "wb_spelling"));
    }

    /// 新会话的初始方案：`active:` 优先，其次清单第一条。
    ///
    /// 真机后果（2026-10-29）：只看清单第一条时，`schema.yaml` 排第一的 `cangjie.5`
    /// 会成为每个新会话的起始方案 —— 表现是"刚开一个输入框，打拼音出来的是仓颉码"。
    #[test]
    fn active_schema_wins_for_initial_session() {
        let manifest = "# 方案信息\nactive: pinyin.luna\nschemas:\n  - cangjie.5\n  - pinyin.luna\n";
        assert_eq!(extract_first_schema_id(manifest).as_deref(), Some("pinyin.luna"));

        // 没有 active：退到清单第一条（首次运行）
        let no_active = "schemas:\n  - cangjie.5\n  - stroke\n";
        assert_eq!(extract_first_schema_id(no_active).as_deref(), Some("cangjie.5"));

        // default.yaml 的写法（`- schema: xxx`）
        let deployed = "schema_list:\n  - schema: zhuyin\n  - schema: stroke\n";
        assert_eq!(extract_first_schema_id(deployed).as_deref(), Some("zhuyin"));

        // 注释里的 active 不算数
        let commented = "# active: stroke\nschemas:\n  - pinyin.terra\n";
        assert_eq!(extract_first_schema_id(commented).as_deref(), Some("pinyin.terra"));
    }

    /// 宿主机上有没有按新键（`translator/dict`）部署的产物。
    ///
    /// 2026-10-28 20:5x 起词库键只认 `dict`、去掉 `dictionary` 兼容层，所以
    /// **旧部署产物**（`build/**/*.schema.yaml` 里还是 `dictionary:`）读不出词库。
    /// 这种情况下跳过冒烟，免得把"没重新部署"误报成代码回归。
    fn host_has_dict_keyed_build(user_dir: &str) -> bool {
        let build = std::path::Path::new(user_dir).join("build");
        let mut stack = vec![build];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".schema.yaml"))
                {
                    if let Ok(text) = std::fs::read_to_string(&path) {
                        if text.contains("\n  dict:") {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    fn copy_dir_contents(src: &std::path::Path, dst: &std::path::Path) {
        std::fs::create_dir_all(dst).unwrap();
        for entry in std::fs::read_dir(src).unwrap().flatten() {
            let to = dst.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_dir_contents(&entry.path(), &to);
            } else {
                let _ = std::fs::copy(entry.path(), to);
            }
        }
    }

    #[test]
    fn host_path_typing_nihao_yields_candidates() {
        // 沙箱隔离:真机 UserDb 里学过的词(如「你和傲」)会优先顶到候选第一位,
        // 污染本测试的「你好」断言。用临时目录装 build 产物(不含 userdb),
        // 测的是同一条部署代码路径,但不带用户学习数据。
        let appdata = std::env::var("APPDATA").unwrap_or_default();
        let real_user = format!("{appdata}/Rime-Next");
        if !host_has_dict_keyed_build(&real_user) {
            eprintln!(
                "跳过：%APPDATA%\\Rime-Next\\build 里没有 `dict:` 的新产物（重新部署后再测；\
                 旧产物的 dictionary: 已不兼容）"
            );
            return;
        }
        // 沙箱:拷 build\ 和 schema\ 到临时目录,不带 userdb\ 和 installation.yaml
        let sandbox = std::env::temp_dir().join(format!("host-smoke-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&sandbox);
        std::fs::create_dir_all(sandbox.join("build")).unwrap();
        // 拷 build 产物
        let src_build = format!("{real_user}/build");
        copy_dir_contents(std::path::Path::new(&src_build), &sandbox.join("build"));
        // 拷 schema 源(reload 用)
        let src_schema = format!("{real_user}/schema");
        copy_dir_contents(std::path::Path::new(&src_schema), &sandbox.join("schema"));
        let shared = CString::new("C:/Program Files/Rime-Next/Weasel-Next-0.18.4/data").unwrap();
        let user = CString::new(sandbox.to_string_lossy().as_bytes()).unwrap();
        let app = CString::new("rime.weasel-next").unwrap();

        let mut traits = RimeTraits {
            data_size: std::mem::size_of::<RimeTraits>() as c_int,
            shared_data_dir: shared.as_ptr(),
            user_data_dir: user.as_ptr(),
            distribution_name: std::ptr::null(),
            distribution_code_name: std::ptr::null(),
            distribution_version: std::ptr::null(),
            app_name: app.as_ptr(),
            modules: std::ptr::null(),
            min_log_level: 0,
            log_dir: std::ptr::null(),
            prebuilt_data_dir: std::ptr::null(),
            staging_dir: std::ptr::null(),
        };

        unsafe {
            rime_initialize(&mut traits);
            let id = rime_create_session();
            assert!(id != 0, "宿主路径下应创建出会话");
            for ch in "nihao".chars() {
                let consumed = rime_process_key(id, ch as c_int, 0);
                assert!(consumed != 0, "按键 {ch} 应被消费");
            }
            let mut ctx: RimeContext = std::mem::zeroed();
            let ok = rime_get_context(id, &mut ctx);
            assert!(ok != 0, "应能取得上下文");
            let n = ctx.menu.num_candidates as usize;
            let mut texts = Vec::new();
            if n > 0 && !ctx.menu.candidates.is_null() {
                let arr = std::slice::from_raw_parts(ctx.menu.candidates, n);
                for c in arr {
                    if !c.text.is_null() {
                        texts.push(CStr::from_ptr(c.text).to_string_lossy().into_owned());
                    }
                }
            }
            rime_free_context(&mut ctx);
            eprintln!("HOST-PATH candidates (n={n}): {texts:?}");
            assert!(
                !texts.is_empty(),
                "宿主路径下应产出候选；若为空，多半是 build_dir 解析到了程序目录（那里没有 .bin）"
            );
            assert!(
                texts.iter().any(|t| t.contains("你好")),
                "nihao 应能在候选里拿到「你好」，实得 {texts:?}"
            );
        }
    }

}
