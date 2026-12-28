//! 五笔98 TSF 文本服务（Rust 版）。
//!
//! # 架构总览
//!
//! 本 crate 是 **TSF 文本服务 DLL**（进程内 COM 组件）。宿主程序（Chromium 系、
//! 记事本等）启动时按 `HKCU\Software\Classes\CLSID\{A3F4CDED-...}\InprocServer32`
//! 加载它。与 C++ 版 `weaselx64.dll` **并存**，靠注册表指向哪个来切换。
//!
//! ## 分层
//!
//! ```text
//! 宿主程序（WorkBuddy / 记事本 / VSCode ...）
//!   │  键盘事件 + TSF 上下文
//!   ▼
//! com/mod.rs             ← TSF 层：激活、按键、语言栏、隔间
//!   ├─ com/edit.rs         ← 上屏（组合态 / 直接插入）
//!   ├─ com/compartment.rs  ← 中英切换隔间
//!   └─ com/langbar.rs      ← 语言栏
//!   │  IPC（命名管道 JSON）
//!   ▼
//! client.rs              ← 与 WeaselServer.exe 通信，收发候选
//!   ├─ cand.rs             ← 候选数据结构
//!   ├─ keysym.rs           ← 虚拟键 → Rime keysym
//!   └─ radical.rs          ← 字根字体与显示
//!
//! candidate_window.rs    ← 候选窗（分层窗口）
//!   ├─ sphere.rs           ← 球体渲染 + 画布混合（R,G,B,A 非预乘存储）
//!   ├─ d2d.rs              ← Direct2D 渲染路径（备用）
//!   └─ style.rs            ← 读取 weasel.yaml 的配色/字体
//!
//! stats.rs               ← 打字速度统计（候选窗顶栏）
//! addword.rs             ← 用户造词
//! guard.rs               ← 单例/互斥保护
//! ```
//!
//! ## 渲染路径（2026-12-01 更正，改视觉必读）
//!
//! **当前生效的是独立进程渲染**：`candhost64.exe`（源码 `probe/_gputest/weasel_gpu.cpp`
//! + `candhost_main.cpp`），由 `candhost.rs::ensure_started()` 拉起，
//! 球坐标经共享内存传给渲染进程。**改候选显示必须改 weasel_gpu.cpp 并重编 candhost64.exe**，
//! 改这里的 Rust 渲染源码不生效。
//!
//! 回退链（按优先级）：candhost 独立进程 → 进程内 DComp/D2D → GDI。
//! 开关：`WEASEL_CAND_HOST=0` 禁用独立进程；`WEASEL_NO_GPU=1` 走纯 Rust GDI。
//! **不存在 `WEASEL_NO_D2D` 这个变量**（旧注释错误，已更正）。
//!
//! `sphere.rs` 的 `SPHERE_GAP` 决定球间距（渲染进程直接用 Rust 传来的坐标）。
//! 纯 Rust 渲染源码（`candidate_window.rs`/`dcomp.rs`/`sphere.rs`）是保留的备用路线，不要删。
//!
//! ## 关键实现约束（踩过的坑）
//!
//! * `UpdateLayeredWindow` 传 `AC_SRC_ALPHA` 时，像素**必须是预乘 alpha**。
//!   `sphere::Canvas` 内部按非预乘存 `RGBA`，导出时 `to_bgra()` 负责预乘。
//!   漏了这步，半透明边缘会被 DWM 画成一圈亮边。
//! * 球外任何"投影/光晕"如果贴图边界小于模糊半径，模糊核被截断 → 边缘变直，
//!   看起来是个方框。
//! * 上屏走 TSF 组合态时，**只做 `GetRange().SetText()` + `EndComposition()`**。
//!   额外的 `Clear`/`ShiftStart`/`ShiftEnd`/`SetSelection` 会让部分宿主
//!   （EmEditor）判定为异常组合并丢弃内容。
//!
//! ## 已知限制
//!
//! | 宿主 | 上屏 | 说明 |
//! |---|---|---|
//! | Chromium 系（WorkBuddy/VSCode/浏览器） | 可用 | 组合态 |
//! | 记事本等标准 Win32 | 可用 | 组合态 |
//! | EmEditor | 不可用 | 自带文本引擎，TSF 全部成功但界面不更新 |
//! | 微信 4.x（CEF） | 不可用 | 同上 |
//!
//! EmEditor / 微信用 C++ 前端（`weaselx64.dll`），候选窗为传统样式。
//!
//! ## 交付与切换
//!
//! 产物 `weasel_tsf_rs.dll` 放 `probe/_rust_frontend/`，切换靠改注册表
//! `InprocServer32` 的值。**改完必须重启宿主程序**（TSF 在进程启动时加载）。
//!
//! 接管范围由 `%LOCALAPPDATA%\Rime\weasel_rs_hosts.txt` 控制：进程名小写、
//! 每行一个、**不能带 BOM**（带 BOM 会让第一行匹配失败）。

#![allow(non_snake_case)]

#[cfg(windows)]
pub mod cand;
pub mod candhost;
pub mod caret_helper;
pub mod dot_hint;
pub mod guard;
pub mod d2d;
pub mod dcomp;
pub mod dcomp_literal;
pub mod style;
pub mod stats;
pub mod sphere;
pub mod radical;
pub mod addword;
pub mod paths;
pub mod host_runtime;  // P1: 会话/焦点/修饰键运行时
pub mod keysym;
#[cfg(windows)]
pub mod candidate_window;
pub mod client;
pub mod frame_policy;
#[cfg(windows)]
mod com;

/// **调试导出**（2026-11-27 15:50）：在"TSF 未激活"的情况下跑品红探针。
/// 外部程序 LoadLibrary + GetProcAddress("ImeGpuProbe") 后调用即可。
#[no_mangle]
pub extern "system" fn ImeGpuProbe(_flags: u32, _log_path: *const u16) -> i32 {
    if candidate_window::probe_magenta("export") {
        1
    } else {
        0
    }
}
