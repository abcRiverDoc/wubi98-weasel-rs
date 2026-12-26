//! `librime-next` —— librime 的 Rust 替代品。
//!
//! ## 为什么这样分模块
//!
//! 目录结构**刻意和 C++ 的 `librime/src/rime/` 一一对应**，这样两边可以逐文件对照着读，
//! 移植进度也能按目录说清楚（"哪个目录换完了"）。
//!
//! | C++ 目录 | 行数 | Rust 模块 | 状态 | 依赖 | 可验证方式 |
//! |---|---|---|---|---|---|
//! | `src/rime/config/` | 2,516 | [`config`] | **已移植** | 只有 YAML | 产物 `build/<方案>.schema.yaml` 可逐份对拍 |
//! | `src/rime/algo/` | 1,829 | [`algo`] | **已移植** | 无（纯算法） | C++ 测试逐条对拍 + 真实方案样例 |
//! | `src/rime/dict/` | 7,372 | [`dict`] | **已移植** | leveldb / marisa | `.bin` 读侧 + 编译链 231 测试全过 |
//! | `src/rime/lever/` | 1,968 | [`lever`] | **已移植** | config + dict | 部署任务序列对拍，440s 测试通过 |
//! | `src/rime/gear/` | 9,560 | [`engine::gear`] | **已移植** | engine + dict | 组件名 **35/35 全覆盖**（含并击输入两套实现）；出厂 124 个方案引用的组件 472/472 |
//! | `src/rime/`（顶层） | ~1,700 | [`engine`] | **已移植（MVP）** | 全部 | `RimeSetup→ProcessKey→GetContext→Select→Commit` 端到端 |
//! | `src/rime_api.{h,cc}` | — | [`c_api`] | **已移植（MVP）** | engine | `rime_get_api()` 导出 `RimeApi`，字段逐字对齐 |
//!
//! ## 为什么从 `config` 开始
//!
//! 换掉它**不需要碰 C++、不需要重编 rime.dll**：接缝是**文件**而不是函数。
//!
//! ```text
//! 输入：schema/<方案>/<方案>.schema.yaml（＋ default.yaml 与各预设）
//!   ↓  ← 这一层换成 Rust
//! 输出：build/<方案>/<方案>.schema.yaml
//!   ↓
//! 引擎照旧读产物、照旧用同一份 rime.dll
//! ```
//!
//! 而且 30 份现成的编译产物已经备份成夹具（`fixture/build-20261023/`），每一步都能对拍。

pub mod algo;
pub mod c_api;
pub mod config;
pub mod dict;
pub mod engine;
pub mod lever;
/// 置顶候选提供器（服务端注册、引擎消费；让置顶词参与全量分页）。
pub mod pin;
pub mod zhuyin;

/// 读一份 YAML 成树。
///
/// **实现已归位到 config 层**（[`config::load::load_file`]）：块标量、Rime 词典的
/// `...` 约定都是配置层的私有知识，不属于 crate 顶层。这里只保留一层 re-export，
/// 免得外部调用点（`example/algo_real.rs` 等）跟着改。
pub use config::load::load_file;

/// 诊断开关 `LRN_DEBUG` 的进程内一次性缓存。
///
/// 原来各调用点直接写 `std::env::var_os("LRN_DEBUG")`，其中 6 处位于
/// 「每键 × 每候选」的热循环里（`reverse_lookup_filter` 的过滤闭包、
/// `translate_segments` 的段循环、`speller` 的字母键分支）。
/// `GetEnvironmentVariableW` 内部要取 PEB 锁并做 UTF-16 转换，实测每键累计
/// 11~20 次、约 2~6 μs，而且**随候选数线性放大** —— 一个纯诊断开关不该有
/// 这种成本。这里与 `LRN_PROF` / `LRN_PROF2` / `LRN_PROF3` 保持同一语义：
/// 进程内读一次。
///
/// 与 C++ 侧的对应：`WEASEL_CAND_DBG` 也是「读一次存 static」的写法
/// （`CandidateOps.cpp` 的 `cand_dbg`），行为一致。
///
/// 2026-11-23 踩坑：最初写成 `OnceLock::get_or_init(|| std::env::var_os(...))`，
/// 随后用 sed 批量替换「所有 `std::env::var_os("LRN_DEBUG").is_some()`」时，
/// **把本函数自己的闭包也替换成了 `crate::dbg_on()`**，于是
/// `get_or_init` 在初始化时递归调用自己 → 永久死锁：`reverse_lookup_filter`
/// 的 6 项单测卡在首个用例、CPU 接近 0，单线程也一样。
/// 现在改成无锁三态（0 未读 / 1 关 / 2 开），既没有初始化等待，也不会递归。
/// 批量替换后必须回读被改函数的定义体，这条教训与「别只写不接线」同级。
pub(crate) fn dbg_on() -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    static STATE: AtomicU8 = AtomicU8::new(0);
    match STATE.load(Ordering::Relaxed) {
        2 => true,
        1 => false,
        _ => {
            let on = std::env::var_os("LRN_DEBUG").is_some();
            STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        }
    }
}
