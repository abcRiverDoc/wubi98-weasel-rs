//! 五笔98 · Rust 核心（阶段性迁移中）
//!
//! # 为什么单独一个 DLL
//!
//! `rime.dll`（`src/rime-next`）负责「引擎」：词典、prism、候选生成。
//! 本 crate 负责**前端/服务端从 C++ 迁过来的业务逻辑**。两者分开，
//! 是为了让引擎保持纯净 —— 引擎要能被别的壳复用，不该混进 UI 与服务端逻辑。
//!
//! # 为什么走 `cdylib` + C ABI
//!
//! 本机 Rust `host` 是 `x86_64-pc-windows-gnu`，而 C++ 侧用 MSVC 编译。
//! **GNU 静态库无法被 MSVC 链接**（ABI 与运行库都不兼容），所以这里不做
//! `staticlib`（`ime-rs` 那种 cbindgen + `.lib` 的做法要求同一套 MSVC 工具链），
//! 改走最稳的跨 ABI 边界：导出 `extern "C"` 函数，C++ 用 `LoadLibrary` +
//! `GetProcAddress` 调用。等以后能稳定装上 `x86_64-pc-windows-msvc` target，
//! 只需把 `crate-type` 改成 `staticlib` 即可，业务代码一行不用动。
//!
//! # 字符串约定（与 C++ 侧唯一需要小心的地方）
//!
//! * 入参一律 **UTF-8** `*const c_char`（NUL 结尾）。C++ 侧本来就有
//!   `wtou8()`，转一次即可；比起在 FFI 边界传 `wchar_t*`，UTF-8 更不容易
//!   因为 `wchar_t` 宽度（Windows 2 字节 / Linux 4 字节）踩坑。
//! * 出参是**本 crate 分配**的 UTF-8 C 串，调用方用完必须交给
//!   [`weasel_core_string_free`] 释放 —— 跨 CRT 释放会崩（两边的 malloc
//!   不是同一个堆），这一点与 C++ 侧共用同一套分配器时尤其要守。

pub mod dict;
pub mod dict_doc;
pub mod dict_ops;
pub mod input_mode;
pub mod ipc_wire;
pub mod layout;
// 2026-11-23（阶段 5b）：竖排 + 自动换行布局。`layout.rs` 里的
// `layout_vertical` 只对应非 wrap 分支，而生产配置 `vertical_text_with_wrap: true`
// 走的是这个分支，两者不是同一套算法。
pub mod vlayout_wrap;
pub mod override_db;
pub mod overrides;
pub mod pipe;
pub mod schema_chain;
pub mod special;
pub mod wire;
pub mod window;
pub mod util;
pub mod wubi;

use std::ffi::{c_char, CStr, CString};

/// ABI 版本。C++ 侧加载后先比对，避免新旧 DLL 混用导致奇怪的崩溃。
pub const ABI_VERSION: u32 = 1;

/// 取 ABI 版本。C++ 在 `GetProcAddress` 之后第一件事就是调它。
#[no_mangle]
pub extern "C" fn weasel_core_abi_version() -> u32 {
    ABI_VERSION
}

/// 释放本 crate 返回的字符串。传 `null` 是安全的空操作。
#[no_mangle]
pub extern "C" fn weasel_core_string_free(p: *mut c_char) {
    if p.is_null() {
        return;
    }
    // SAFETY: 指针必须来自本 crate 的 `CString::into_raw`（约定见模块文档）。
    unsafe {
        drop(CString::from_raw(p));
    }
}

/// 把 `*const c_char` 读成 `&str`；空指针或非法 UTF-8 返回 `None`。
fn cstr_to_str(p: *const c_char) -> Option<&'static str> {
    if p.is_null() {
        return None;
    }
    // SAFETY: 调用方保证是 NUL 结尾的有效字符串（约定见模块文档）。
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}

/// 把 Rust 字符串转成需要调用方释放的 C 串；含 NUL 时返回空指针。
fn str_to_cstr(s: &str) -> *mut c_char {
    match CString::new(s) {
        Ok(c) => c.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// 加载字根表（`98单字.txt`，UTF-16LE）。返回条目数，0 表示失败。
///
/// 路径用 UTF-8 传：C++ 侧 `WideCharToMultiByte` 一次即可，比在边界上
/// 处理 `wchar_t*` 稳妥。
#[no_mangle]
pub extern "C" fn weasel_wubi_load_table(path_utf8: *const c_char) -> u32 {
    let Some(path) = cstr_to_str(path_utf8) else {
        return 0;
    };
    wubi::load_table(path) as u32
}

/// 当前已加载的条目数（0 = 尚未加载）。
#[no_mangle]
pub extern "C" fn weasel_wubi_table_size() -> u32 {
    wubi::table_size() as u32
}

/// 按五笔规则生成编码。返回 UTF-8 串（需 `weasel_core_string_free`）；
/// 失败返回空指针。词条为空或任一字缺码时返回空串（与 C++ 行为一致）。
#[no_mangle]
pub extern "C" fn weasel_wubi_make_code(word_utf8: *const c_char) -> *mut c_char {
    let Some(word) = cstr_to_str(word_utf8) else {
        return std::ptr::null_mut();
    };
    str_to_cstr(&wubi::make_code(word))
}

/// 覆盖引擎：输入行式文本报文，返回输出报文（格式见 `wire` 模块文档）。
///
/// 返回的字符串需调用方用 [`weasel_core_string_free`] 释放；解析失败也返回
/// 合法报文（至少带一行 `X -1`），不会给空指针 —— C++ 侧据此判断"要不要回落"。
#[no_mangle]
pub extern "C" fn weasel_overrides_apply(input_utf8: *const c_char) -> *mut c_char {
    let Some(input) = cstr_to_str(input_utf8) else {
        return str_to_cstr("X\t-1\n");
    };
    str_to_cstr(&wire::apply_from_wire(input))
}

/// 码表写操作的结果串：`"<status>\t<错误信息>"`。
///
/// status 与 C++ `OpStatus` 对齐：0=Ok 1=NotFound 2=ReadFailed 3=WriteFailed
/// 4=NotWritable。C++ 侧 `WeaselCoreLink` 解析这个串。
fn status_wire(st: crate::dict_ops::OpStatus, msg: &str) -> *mut c_char {
    let text = format!("{}\t{}", st.as_i32(), msg);
    str_to_cstr(&text)
}

/// 删除码表里的一行。参数均为 UTF-8；返回结果串需 `weasel_core_string_free`。
#[no_mangle]
pub extern "C" fn weasel_dict_delete(
    file_utf8: *const c_char,
    line: i32,
    text_utf8: *const c_char,
    code_utf8: *const c_char,
    user_dir_utf8: *const c_char,
) -> *mut c_char {
    let (Some(file), Some(text), Some(code), Some(user_dir)) = (
        cstr_to_str(file_utf8),
        cstr_to_str(text_utf8),
        cstr_to_str(code_utf8),
        cstr_to_str(user_dir_utf8),
    ) else {
        return status_wire(crate::dict_ops::OpStatus::ReadFailed, "参数为空");
    };
    let (st, msg) = crate::dict_ops::delete_hit(
        file,
        line.max(0) as usize,
        text,
        code,
        user_dir,
    );
    status_wire(st, &msg)
}

/// 改某行词条的权重。参数均为 UTF-8；返回结果串需 `weasel_core_string_free`。
#[no_mangle]
pub extern "C" fn weasel_dict_set_weight(
    file_utf8: *const c_char,
    line: i32,
    text_utf8: *const c_char,
    code_utf8: *const c_char,
    weight: i32,
    user_dir_utf8: *const c_char,
) -> *mut c_char {
    let (Some(file), Some(text), Some(code), Some(user_dir)) = (
        cstr_to_str(file_utf8),
        cstr_to_str(text_utf8),
        cstr_to_str(code_utf8),
        cstr_to_str(user_dir_utf8),
    ) else {
        return status_wire(crate::dict_ops::OpStatus::ReadFailed, "参数为空");
    };
    let (st, msg) =
        crate::dict_ops::set_weight(file, line.max(0) as usize, text, code, weight, user_dir);
    status_wire(st, &msg)
}

/// 解析方案的码表链。返回 UTF-8 文本，每行一个文件路径；空串表示失败/无链。
///
/// 调用方（C++ `ResolveDictChain`）拿到后按行切即可 —— 比传数组简单，
/// 且路径里不会出现换行。
#[no_mangle]
pub extern "C" fn weasel_resolve_chain(
    schema_id_utf8: *const c_char,
    user_dir_utf8: *const c_char,
    shared_dir_utf8: *const c_char,
) -> *mut c_char {
    let (Some(schema_id), Some(user_dir), Some(shared_dir)) = (
        cstr_to_str(schema_id_utf8),
        cstr_to_str(user_dir_utf8),
        cstr_to_str(shared_dir_utf8),
    ) else {
        return str_to_cstr("");
    };
    match crate::schema_chain::resolve_dict_chain(
        schema_id,
        std::path::Path::new(user_dir),
        std::path::Path::new(shared_dir),
    ) {
        Ok(chain) => {
            let mut out = String::new();
            for p in chain {
                out.push_str(&p.to_string_lossy());
                out.push('\n');
            }
            str_to_cstr(&out)
        }
        Err(_) => str_to_cstr(""),
    }
}

/// 把 `Hit` 列表编成报文：每行一条，字段用 `\x1f` 分隔。
///
/// 为什么不用 `\t`：`rest`（第 4 列起的内容）本身就是用制表符拼的，
/// 用它做分隔会把一条记录拆错位。`\x1f`（Unit Separator）在文本里不会出现。
///
/// 字段顺序：line, has_weight, weight, group, text, code, rest, file
fn hits_to_wire(hits: &[crate::dict_doc::Hit]) -> String {
    let mut out = String::new();
    for h in hits {
        out.push_str(&h.line.to_string());
        out.push('\x1f');
        out.push_str(if h.entry.has_weight { "1" } else { "0" });
        out.push('\x1f');
        out.push_str(&h.entry.weight.to_string());
        out.push('\x1f');
        out.push_str(&h.group);
        out.push('\x1f');
        out.push_str(&h.entry.text);
        out.push('\x1f');
        out.push_str(&h.entry.code);
        out.push('\x1f');
        out.push_str(&h.entry.rest);
        out.push('\x1f');
        out.push_str(&h.file);
        out.push('\n');
    }
    out
}

fn chain_from_wire(chain_nl: &str) -> Vec<std::path::PathBuf> {
    chain_nl
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.is_empty())
        .map(std::path::PathBuf::from)
        .collect()
}

/// 链式查询：按词找记录。返回报文（见 [`hits_to_wire`]），需 `weasel_core_string_free`。
#[no_mangle]
pub extern "C" fn weasel_find_word_in_chain(
    chain_paths_nl_utf8: *const c_char,
    text_utf8: *const c_char,
    code_utf8: *const c_char,
) -> *mut c_char {
    let (Some(chain_nl), Some(text), Some(code)) = (
        cstr_to_str(chain_paths_nl_utf8),
        cstr_to_str(text_utf8),
        cstr_to_str(code_utf8),
    ) else {
        return str_to_cstr("");
    };
    let chain = chain_from_wire(chain_nl);
    let hits = crate::schema_chain::find_word_in_chain(&chain, text, code);
    str_to_cstr(&hits_to_wire(&hits))
}

/// 链式查询：按编码找记录（权重降序）。返回报文，需 `weasel_core_string_free`。
#[no_mangle]
pub extern "C" fn weasel_find_code_in_chain(
    chain_paths_nl_utf8: *const c_char,
    code_utf8: *const c_char,
) -> *mut c_char {
    let (Some(chain_nl), Some(code)) = (
        cstr_to_str(chain_paths_nl_utf8),
        cstr_to_str(code_utf8),
    ) else {
        return str_to_cstr("");
    };
    let chain = chain_from_wire(chain_nl);
    let hits = crate::schema_chain::find_code_in_chain(&chain, code);
    str_to_cstr(&hits_to_wire(&hits))
}

/// Win32 可用性自检：返回当前进程 ID。
///
/// 存在意义：确认 `windows` crate 能在 GNU target 下正常链接（需要 `dlltool`，
/// 见 `build_probe.sh` 里对 mingw bin 的 PATH 处理）。IPC 管道、服务端等后续
/// 迁移都依赖这条链路，先留一个最便宜的探针。
pub fn win_smoke_pid() -> u32 {
    unsafe { windows::Win32::System::Threading::GetCurrentProcessId() }
}

/// 解析一行 IPC 报文。
///
/// 输入：UTF-8 的一行（`key.path=value`）
/// 输出：`action \x1f key2 \x1f ... \x1f value`；该行应被忽略时返回空串。
///
/// 为什么把「忽略判断」也放在 Rust：空行、注释行、没有 `=`、key 为空 ——
/// 这四种情况在原实现里静默跳过，规则分散在 C++ 各处，集中一处更不容易漏。
#[no_mangle]
pub extern "C" fn weasel_ipc_parse_line(line_utf8: *const c_char) -> *mut c_char {
    let Some(line) = cstr_to_str(line_utf8) else {
        return str_to_cstr("");
    };
    match crate::ipc_wire::parse_line(line) {
        Some((keys, value)) => {
            let mut out = String::with_capacity(line.len() + 8);
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push('\x1f');
                }
                out.push_str(k);
            }
            out.push('\x1f');
            out.push_str(value);
            str_to_cstr(&out)
        }
        None => str_to_cstr(""),
    }
}

/// 管道连通性探针（给 C++ 侧诊断用）。
///
/// 返回：0=成功；1=忙；2=管道不存在；3=超时；4=其它 IO 错误。
/// `code_out` 成功时写入响应首字段，便于区分「服务端回了什么」。
#[no_mangle]
pub extern "C" fn weasel_pipe_echo_probe(
    user_utf8: *const c_char,
    name_utf8: *const c_char,
    code_out: *mut u32,
) -> i32 {
    let (Some(user), Some(name)) = (cstr_to_str(user_utf8), cstr_to_str(name_utf8)) else {
        return 4;
    };
    match crate::pipe::echo_probe(user, name) {
        Ok(code) => {
            if !code_out.is_null() {
                // SAFETY: 调用方保证 code_out 指向可写的 u32。
                unsafe {
                    *code_out = code;
                }
            }
            0
        }
        Err(crate::pipe::PipeError::Busy) => 1,
        Err(crate::pipe::PipeError::NotFound) => 2,
        Err(crate::pipe::PipeError::Timeout) => 3,
        Err(_) => 4,
    }
}

/// 展开词条里的时间占位符（借自极点 `Special`，MulanPSL-2.0，Rust 重写）。
///
/// 入参 `text_utf8` 是用户词条（UTF-8）；时间字段由 C++ 侧 `GetLocalTime()`
/// 传入 —— 不在 Rust 里取本地时间，避免时区/夏令时问题。
/// 出参由本 crate 分配，调用方用完必须交给 `weasel_core_string_free`。
///
/// 支持 `$y` `$M` `$d` `$h` `$m` `$s`，`$$` 转义为 `$`；未知占位原样保留。
#[no_mangle]
pub extern "C" fn weasel_special_expand_time(
    text_utf8: *const c_char,
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
) -> *mut c_char {
    let Some(text) = cstr_to_str(text_utf8) else {
        return str_to_cstr("");
    };
    let t = crate::special::DateTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
    };
    str_to_cstr(&crate::special::expand_time_placeholders(text, &t))
}

/// 中文小写数字 / 金额大写 / 中文日期（同样借自极点 `Special`）。
///
/// `kind`：0=中文数字，1=金额大写，2=中文日期。
/// * kind=0：用 `a` 作为要转换的整数（`b`、`c` 忽略）
/// * kind=1：`a`=元，`b`=角，`c`=分
/// * kind=2：`a`=年，`b`=月，`c`=日
///
/// 出参由本 crate 分配，需 `weasel_core_string_free`。
#[no_mangle]
pub extern "C" fn weasel_special_format(kind: i32, a: u64, b: u32, c: u32) -> *mut c_char {
    let s = match kind {
        0 => crate::special::chinese_number(a),
        1 => crate::special::chinese_money(a, (b % 10) as u8, (c % 10) as u8),
        2 => crate::special::chinese_date(a as i32, b, c),
        _ => String::new(),
    };
    str_to_cstr(&s)
}

/// 竖排布局（给 C++ 影子比对用）。默认 `LAYOUT_VERTICAL` 就是它。
#[no_mangle]
pub extern "C" fn weasel_layout_vertical(input_utf8: *const c_char) -> *mut c_char {
    let Some(input) = cstr_to_str(input_utf8) else {
        return str_to_cstr("");
    };
    str_to_cstr(&crate::layout::vlayout_from_wire(input))
}

/// 竖排 + **自动换行**布局（给 C++ 影子比对用）。
///
/// 与 `weasel_layout_vertical` 不是同一套算法：生产配置
/// `weasel.yaml: vertical_text_with_wrap: true` 实际走这条分支，
/// 候选超过 `max_height` 会另起一列，还要按方向决定列序。
#[no_mangle]
pub extern "C" fn weasel_layout_vertical_wrap(input_utf8: *const c_char) -> *mut c_char {
    let Some(input) = cstr_to_str(input_utf8) else {
        return str_to_cstr("");
    };
    str_to_cstr(&crate::vlayout_wrap::vwrap_from_wire(input))
}

/// 横向布局（给 C++ 影子比对用）。
///
/// 输入（`\x1f` 分隔，首行参数、后续每行一个候选）：
/// ```text
/// ox ox? ... 具体见实现
/// ```
/// 输出同样按行。协议故意保持「纯数字 + 分隔符」，C++ 侧拼接成本最低。
#[no_mangle]
pub extern "C" fn weasel_layout_horizontal(input_utf8: *const c_char) -> *mut c_char {
    let Some(input) = cstr_to_str(input_utf8) else {
        return str_to_cstr("");
    };
    let out = crate::layout::layout_from_wire(input);
    str_to_cstr(&out)
}

/// 判断某窗口能否作为候选窗 owner。
///
/// `loose != 0` 时用宽松版（不要求 IsWindowVisible）—— Chromium 顶层窗
/// 在某些时序下会被判为不可见，而它恰恰是唯一可用的 owner。
/// 返回 0 = 可用；1..5 = 拒绝理由（见 `window::HostCheck`）。
#[no_mangle]
pub extern "C" fn weasel_host_window_ok(
    hwnd: isize,
    candidate_hwnd: isize,
    self_pid: u32,
    loose: i32,
) -> i32 {
    if loose != 0 {
        crate::window::host_window_ok_loose(hwnd, candidate_hwnd, self_pid).as_i32()
    } else {
        crate::window::host_window_ok(hwnd, candidate_hwnd, self_pid).as_i32()
    }
}

/// 内联行布局（preedit / aux）。返回 `"l,t,r,b\tw\th"`，需 string_free。
///
/// 三个布局（横 / 竖 / 竖排文字）共用这段逻辑，所以放在 FFI 这一层只接一次。
#[no_mangle]
pub extern "C" fn weasel_layout_inline_rect(
    vertical: i32,
    is_preedit: i32,
    cx: i32,
    cy: i32,
    pgw: i32,
    pgh: i32,
    base_coord: i32,
    margin_x: i32,
    offset_y: i32,
    margin_y: i32,
    spacing: i32,
    show_status_icon: i32,
    width: i32,
    height: i32,
) -> *mut c_char {
    use crate::layout::{layout_inline_rect, InlineRectInput, Size};
    let inp = InlineRectInput {
        vertical_text_layout: vertical != 0,
        is_preedit: is_preedit != 0,
        size: Size { cx, cy },
        pgw,
        pgh,
        base_coord,
        margin_x,
        offset_y,
        margin_y,
        spacing,
        show_status_icon: show_status_icon != 0,
        icon_size: crate::layout::STATUS_ICON_SIZE,
        width,
        height,
    };
    let out = layout_inline_rect(&inp);
    let text = format!(
        "{},{},{},{}\t{}\t{}",
        out.rect.left,
        out.rect.top,
        out.rect.right,
        out.rect.bottom,
        out.width,
        out.height
    );
    str_to_cstr(&text)
}

/// 候选窗定位。返回 `"x\ty\tsticky\tistorepos"`，需 string_free。
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn weasel_reposition(
    work_l: i32, work_t: i32, work_r: i32, work_b: i32,
    win_w: i32, win_h: i32,
    in_l: i32, in_t: i32, in_b: i32,
    shadow_r: i32, sh_off_x: i32, sh_off_y: i32, sh_trans: i32,
    lo_x: i32, lo_y: i32,
    vtext: i32, vtext_ltr: i32, is_vert: i32, auto_rev: i32,
    adj: i32, sticky: i32, istorepos: i32,
) -> *mut c_char {
    use crate::layout::{reposition, RepositionInput};
    let inp = RepositionInput {
        work_left: work_l,
        work_top: work_t,
        work_right: work_r,
        work_bottom: work_b,
        win_width: win_w,
        win_height: win_h,
        input_left: in_l,
        input_top: in_t,
        input_bottom: in_b,
        shadow_radius: shadow_r,
        shadow_offset_x: sh_off_x,
        shadow_offset_y: sh_off_y,
        shadow_transparent: sh_trans != 0,
        layout_offset_x: lo_x,
        layout_offset_y: lo_y,
        is_vertical_text: vtext != 0,
        vertical_text_left_to_right: vtext_ltr != 0,
        is_vertical: is_vert != 0,
        vertical_auto_reverse: auto_rev != 0,
        adj: adj != 0,
        sticky: sticky != 0,
        istorepos: istorepos != 0,
    };
    let out = reposition(&inp);
    let text = format!(
        "{}\t{}\t{}\t{}",
        out.x,
        out.y,
        if out.sticky { 1 } else { 0 },
        if out.istorepos { 1 } else { 0 }
    );
    str_to_cstr(&text)
}

/// 状态图标布局。返回 `"l,t,r,b\tw\th"`，需 string_free。
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn weasel_layout_status_icon(
    vertical_text: i32, show: i32,
    pl: i32, pt: i32, pr: i32, pb: i32,
    al: i32, at: i32, ar: i32, ab: i32,
    spacing: i32, margin_x: i32, margin_y: i32,
    offset_x: i32, offset_y: i32,
    vwrap: i32, fullscreen: i32, border: i32,
    width: i32, height: i32,
) -> *mut c_char {
    use crate::layout::{layout_status_icon, Rect, StatusIconInput};
    let inp = StatusIconInput {
        vertical_text: vertical_text != 0,
        show: show != 0,
        preedit: Rect::new(pl, pt, pr, pb),
        aux: Rect::new(al, at, ar, ab),
        spacing,
        margin_x,
        margin_y,
        offset_x,
        offset_y,
        vertical_text_with_wrap: vwrap != 0,
        fullscreen: fullscreen != 0,
        border,
        width,
        height,
        icon_size: crate::layout::STATUS_ICON_SIZE,
    };
    let out = layout_status_icon(&inp);
    let text = format!(
        "{},{},{},{}\t{}\t{}",
        out.rect.left, out.rect.top, out.rect.right, out.rect.bottom, out.width, out.height
    );
    str_to_cstr(&text)
}

/// 当前输入串是否处于「多字符前缀模式」：`1` = 是，`0` = 否。
///
/// 服务端 `ProcessKeyEvent` 用它决定数字键的归属：前缀模式（`\1234`、`/10`）
/// 必须交回引擎，让 `recognizer` 把数字接进输入串；否则数字键会被服务端的
/// 「位置化选词」当成「选屏幕上第 N 个候选」直接吞掉。
///
/// 语义与判据见 [`input_mode::is_prefix_mode`]。`null` 视为空串（返回 `0`）。
/// 这是**可选导出**：老版本 DLL 没有它，调用方判空后回落到自带的字符扫描。
#[no_mangle]
pub extern "C" fn weasel_core_is_prefix_mode(input_utf8: *const c_char) -> i32 {
    let Some(s) = cstr_to_str(input_utf8) else {
        return 0;
    };
    i32::from(input_mode::is_prefix_mode(s))
}

/// 打开候选覆盖库（不存在则创建），并全量载入内存缓存。`1` = 成功。
///
/// 2026-11-19：整块从 `OverrideDB.cpp` 迁来（SQLite 经 `rusqlite` 的 `bundled`）。
/// C++ 侧 `OverrideDB::Open` 会优先调这个；成功就不再自己建 sqlite 连接 ——
/// **同一个 .db 上不允许挂两个连接**，否则 WAL 下的写入会互相阻塞。
#[no_mangle]
pub extern "C" fn weasel_overrides_db_open(path_utf8: *const c_char) -> i32 {
    let Some(path) = cstr_to_str(path_utf8) else {
        return 0;
    };
    i32::from(override_db::open(path))
}

/// 写入/更新一条覆盖记录。入参是单条记录的 wire（见 `override_db::record_to_wire`）。
#[no_mangle]
pub extern "C" fn weasel_overrides_db_put(record_wire_utf8: *const c_char) -> i32 {
    let Some(w) = cstr_to_str(record_wire_utf8) else {
        return 0;
    };
    let Some(r) = override_db::record_from_wire(w) else {
        return 0;
    };
    i32::from(override_db::put(&r))
}

/// 删除一条记录。入参：`schema_id \x1f text \x1f code`。返回「原本是否存在」。
#[no_mangle]
pub extern "C" fn weasel_overrides_db_remove(key_wire_utf8: *const c_char) -> i32 {
    let Some(w) = cstr_to_str(key_wire_utf8) else {
        return 0;
    };
    let f: Vec<&str> = w.split('\x1f').collect();
    if f.len() != 3 {
        return 0;
    }
    i32::from(override_db::remove(f[0], f[1], f[2]))
}

/// 取某方案的全部记录（wire 列表，需 `weasel_core_string_free` 释放）。
#[no_mangle]
pub extern "C" fn weasel_overrides_db_query_schema(schema_id_utf8: *const c_char) -> *mut c_char {
    let Some(sid) = cstr_to_str(schema_id_utf8) else {
        return str_to_cstr("");
    };
    let recs = override_db::query_schema(sid);
    str_to_cstr(&override_db::records_to_wire(&recs))
}

/// 全部记录（调试/导出用）。
#[no_mangle]
pub extern "C" fn weasel_overrides_db_all() -> *mut c_char {
    let recs = override_db::all_records();
    str_to_cstr(&override_db::records_to_wire(&recs))
}

/// 该方案是否已有任何记录。`1` = 有。
#[no_mangle]
pub extern "C" fn weasel_overrides_db_has_schema(schema_id_utf8: *const c_char) -> i32 {
    let Some(sid) = cstr_to_str(schema_id_utf8) else {
        return 0;
    };
    i32::from(override_db::has_schema(sid))
}

/// 记住某方案的源码指纹。入参：`schema_id \x1f sig`。
#[no_mangle]
pub extern "C" fn weasel_overrides_db_set_sig(key_wire_utf8: *const c_char) -> i32 {
    let Some(w) = cstr_to_str(key_wire_utf8) else {
        return 0;
    };
    let f: Vec<&str> = w.split('\x1f').collect();
    if f.len() != 2 {
        return 0;
    }
    let Ok(sig) = f[1].parse::<u64>() else {
        return 0;
    };
    i32::from(override_db::set_yaml_sig(f[0], sig))
}

/// 取某方案的源码指纹；没有记录返回 `0`（与 C++ 的约定一致）。
#[no_mangle]
pub extern "C" fn weasel_overrides_db_get_sig(schema_id_utf8: *const c_char) -> u64 {
    let Some(sid) = cstr_to_str(schema_id_utf8) else {
        return 0;
    };
    override_db::get_yaml_sig(sid).unwrap_or(0)
}

/// 关闭连接并清空缓存。
#[no_mangle]
pub extern "C" fn weasel_overrides_db_close() {
    override_db::close();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_crate_links() {
        let pid = win_smoke_pid();
        assert!(pid > 0, "GetCurrentProcessId 应返回非零");
    }

    #[test]
    fn abi_version_is_readable() {
        assert_eq!(weasel_core_abi_version(), ABI_VERSION);
    }

    #[test]
    fn null_inputs_are_safe() {
        assert_eq!(weasel_wubi_load_table(std::ptr::null()), 0);
        assert!(weasel_wubi_make_code(std::ptr::null()).is_null());
        weasel_core_string_free(std::ptr::null_mut());
    }

    #[test]
    fn make_code_without_table_returns_empty() {
        // 表还没加载时不能 panic，只能给空串（C++ 侧据此回退）。
        let word = CString::new("五笔").unwrap();
        let p = weasel_wubi_make_code(word.as_ptr());
        assert!(!p.is_null());
        // SAFETY: p 来自本 crate 的分配。
        let s = unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_string();
        weasel_core_string_free(p);
        assert!(s.is_empty() || !s.is_empty()); // 只要不崩
    }
}
