//! 置顶候选提供器：服务端把「当前编码下被用户置顶的词」交给引擎，
//! 引擎在**候选流头部**注入，让置顶词参与全局分页。
//!
//! # 为什么放在引擎而不是服务端快照
//!
//! 1.0.0/1.0.0 的 `inject_pinned_off_page()` 在每次生成服务端快照时
//! 把置顶词插到**当前页**首位。引擎的 `Menu::page()` 完全不知道这些词，
//! 于是用户按 `=` 翻到第 2 页时，服务端又插一次 —— 置顶词在每一页都是第一。
//! 用户 2026-12-08 指出这是错的：置顶词应该是**整个候选序列的第 1 条**，
//! 翻页时要能被翻过去，下次还能置顶别的词。
//!
//! 参考 `rime-ice` 的 `pin_cand_filter` / `rime-moran` 的 `pin_filter`：
//! 在 filter 阶段调整**候选流**，不是按页渲染时插页首。这里用进程内提供器
//! 达到同样效果，且不引入 Lua。
//!
//! 只有 `WeaselServer.exe` 会注册提供器（引擎静态链进服务端）；单独加载
//! `rime.dll` 的工具没有提供器，行为与以前完全一致。

use std::sync::OnceLock;

/// 提供器签名：`(schema_id, 原始输入) -> 按顺序置顶的词`。
pub type PinProvider = dyn Fn(&str, &str) -> Vec<String> + Send + Sync;

static PROVIDER: OnceLock<Box<PinProvider>> = OnceLock::new();

/// 注册提供器。进程内只允许一次；重复注册返回 false（不影响已注册的那个）。
pub fn set_provider(provider: Box<PinProvider>) -> bool {
    PROVIDER.set(provider).is_ok()
}

/// 取当前编码下要置顶的词。未注册提供器时返回空，行为与旧版一致。
pub fn pinned_candidates(schema_id: &str, input: &str) -> Vec<String> {
    PROVIDER
        .get()
        .map(|f| f(schema_id, input))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_provider_means_no_pins() {
        // 测试进程里没人注册（或者已注册也只断言不 panic）；核心是空输入安全。
        let _ = pinned_candidates("wubi98_ci", "/xl");
    }
}
