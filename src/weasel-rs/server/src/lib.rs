//! 五笔98 · Rust 服务端决策内核（R1-R3 已并轨到正式路径）
//!
//! # 状态（2026-12-06 更新）
//!
//! 把 `WeaselServer.exe` 里「引擎之前」的按键裁决从 C++ 抽成可单测的纯 Rust。
//! **本 crate 现已进包并启用**：`server-bin`（产物 `WeaselServer.exe`，
//! 1.0.0 起默认接管正式管道 `WeaselNamedPipe`）直接依赖本 crate：
//! * `keys::KeyEvent` → 方案切换热键（Ctrl+Shift+M / F4）；
//! * `session::SessionState::process_key` → `\` 大写数字、`~` 以形查音裁决；
//! * `digits::num_candidates` → 大写数字候选；
//! * `cand_ser::serialize_candidate_info` → 候选响应协议序列化。
//!
//! 已无独立「影子实现」需并轨——唯一保留的 `/shadow` 只是管道名
//! `WeaselNamedPipeRS`（开发 A/B 对拍用），决策代码与正式路径完全同一份。
//! 1.0.0 快照是历史回退基线。
//!
//! # 等价性纪律
//!
//! 逐行对齐 `src/weasel/RimeWithWeasel/RimeWithWeasel.cpp`（1.0.0）：
//! * 保留既有"怪"行为（如 100000 → 「一十万」），不趁移植改算法；
//! * 每条口径都有 golden 测试，输入取自真实 IPC A/B 证据；
//! * 迁移范围外的分支明确列在 [`session`] 顶注，避免误以为已全量覆盖。

pub mod cand_ser;
pub mod digits;
pub mod keys;
pub mod num_mode;
pub mod respond;
pub mod session;
pub mod zhuyin_mode;

pub use keys::KeyEvent;
pub use respond::{Context, Response, Status};
pub use session::{default_session, Decision, KeyContext, SessionState};
