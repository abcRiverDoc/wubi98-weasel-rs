//! `src/rime/`（顶层胶水）：`Session`（c_api 每会话一个，持有引擎 + 提交通道）。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::OnceLock;

use crate::engine::context::{Context, SelectResult};
use crate::engine::key_event::KeyEvent;
use crate::engine::runtime::Engine;

/// 延迟装配参数：`create_session` 时只登记，首次真正用到引擎时才装配。
///
/// 这是 2026-11-07 的性能修复：此前 `rime_create_session` 会对默认方案做一次
/// **完整的 Engine 装配**（读 schema.yaml、开词典、构造全部组件），而宿主紧接着
/// 调用 `select_schema` 又完整装配一次 —— 在 wubi 场景里第一次装配的拼音方案
/// 会被立刻丢弃（纯浪费），在 luna 场景里同一方案被装配两遍。把装配推迟到
/// 第一次真正使用（`process_key` / `get_context` / `get_status` …），
/// `select_schema` 仍能原子地换成目标方案，最终行为完全不变。
/// 惰性「挑默认方案」闭包。`create_session` 热路径不再读 user.yaml / 扫
/// 三份 default.yaml；只有宿主没有紧接 `select_schema`、真的第一次用到引擎
/// 时才解析。语义与原来完全一致（仍是同一个 `default_schema_id` 逻辑）。
pub type SchemaResolver = Box<dyn Fn() -> String + Send + Sync + 'static>;

struct DeferredInit {
    build_dir: PathBuf,
    resolve_schema: SchemaResolver,
    data_roots: Vec<PathBuf>,
}

/// 装配失败后的退避参数（2026-11-12 定案）。
///
/// 旧实现把 `None` 写进 `OnceLock`：一次装配失败，该会话此后永远拿不到引擎。
/// 新机刚装完时 WeaselServer 还没就绪，首个会话装配失败 → 这个会话永久报废，
/// 宿主却持续 `create_session`，于是日志里出现成百上千条 `deferred`、
/// 会话数一路涨而 0 次销毁，用户表现为"装完打不了字，过一会儿又好了"。
///
/// 现在失败只记时间戳与次数，退避窗口过后允许重建；成功后仍然写进
/// `OnceLock`，热路径（每次按键）依旧是一次原子读，零锁零分配。
const RETRY_BACKOFF_START_MS: u64 = 500;
const RETRY_BACKOFF_MAX_MS: u64 = 30_000;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 一个输入会话（对照 C++ `Session`）。持有 `Engine`，并缓存待提交文本。
///
/// `engine` 用 `OnceLock<Option<Engine>>`：只缓存**成功**的装配结果。
/// 装配失败不写死，记 `last_fail_ms` / `fail_streak`，按指数退避重试
/// （见 [`Self::ensure_engine`]）。
pub struct Session {
    engine: OnceLock<Option<Engine>>,
    deferred: Option<DeferredInit>,
    commit_text: Option<String>,
    /// 上次装配失败的时刻（毫秒，0 = 从未失败）。
    last_fail_ms: AtomicU64,
    /// 连续失败次数，用于指数退避。
    fail_streak: AtomicU32,
    /// 最后一次被使用的时间（毫秒，UNIX 纪元）。
    ///
    /// 2026-11-12：会话回收靠它。宿主（WeaselServer）每开一个应用就建一个会话，
    /// 关掉应用却不保证调用 destroy_session —— 实测一台机器上 1216 次创建、
    /// 0 次销毁。会话越积越多，新应用再建会话就抢不到资源，
    /// 用户看到的就是「新开的程序里打不了字」。
    last_active_ms: AtomicU64,
}

impl Session {
    pub fn create(build_dir: &Path, schema_id: &str) -> Session {
        Self::create_with_roots(build_dir, schema_id, &[])
    }

    /// [`Self::create`] 的带数据根版本：`data_roots` 按"用户目录优先、共享目录其次"传入，
    /// 供 `simplifier`（opencc）与 `script_translator`（`.gram`）找外部数据。
    ///
    /// 立即尝试装配（`select_schema` 需要「成功才换」的原子语义，它在替换前就要
    /// 检查 `engine` 是否装配成功）。**失败不写死**：参数留在 `deferred` 里，
    /// 退避窗口过后还能重建。
    pub fn create_with_roots(
        build_dir: &Path,
        schema_id: &str,
        data_roots: &[std::path::PathBuf],
    ) -> Session {
        let sid = schema_id.to_string();
        let session = Session {
            engine: OnceLock::new(),
            deferred: Some(DeferredInit {
                build_dir: build_dir.to_path_buf(),
                resolve_schema: Box::new(move || sid.clone()),
                data_roots: data_roots.to_vec(),
            }),
            commit_text: None,
            last_fail_ms: AtomicU64::new(0),
            fail_streak: AtomicU32::new(0),
            last_active_ms: AtomicU64::new(now_ms()),
        };
        let _ = session.ensure_engine();
        session
    }

    /// 延迟装配版本：`create_session` 专用。只登记参数，不碰磁盘、不构造组件，
    /// 因此 `create_session` 从「几十~上百 ms」降到一次 HashMap 插入。
    pub fn create_deferred(
        build_dir: &Path,
        resolve_schema: SchemaResolver,
        data_roots: &[std::path::PathBuf],
    ) -> Session {
        Session {
            engine: OnceLock::new(),
            deferred: Some(DeferredInit {
                build_dir: build_dir.to_path_buf(),
                resolve_schema,
                data_roots: data_roots.to_vec(),
            }),
            commit_text: None,
            last_fail_ms: AtomicU64::new(0),
            fail_streak: AtomicU32::new(0),
            last_active_ms: AtomicU64::new(now_ms()),
        }
    }

    /// 记一次「这个会话还活着」。
    fn touch(&self) {
        self.last_active_ms.store(now_ms(), Ordering::Relaxed);
    }

    /// 空闲了多久（毫秒）。
    pub fn idle_ms(&self) -> u64 {
        now_ms().saturating_sub(self.last_active_ms.load(Ordering::Relaxed))
    }

    /// 触发惰性装配（幂等），返回引擎引用；装配失败返回 `None`。
    ///
    /// 成功后写进 `OnceLock`，之后 `get()` 直接命中（热路径零锁）。
    /// 失败**不写死**：记时间戳 + 次数，按指数退避（500 ms 起，封顶 30 s）
    /// 允许后续重建 —— 服务未就绪时首装配失败不会再让会话永久报废。
    fn ensure_engine(&self) -> Option<&Engine> {
        if let Some(slot) = self.engine.get() {
            return slot.as_ref();
        }
        let last = self.last_fail_ms.load(Ordering::Relaxed);
        if last != 0 {
            // 第 1 次失败后等 500 ms 就重试，之后 1 s / 2 s / 4 s… 封顶 30 s。
            let streak = self
                .fail_streak
                .load(Ordering::Relaxed)
                .saturating_sub(1)
                .min(6);
            let backoff = (RETRY_BACKOFF_START_MS << streak).min(RETRY_BACKOFF_MAX_MS);
            if now_ms().saturating_sub(last) < backoff {
                return None; // 仍在退避窗口内
            }
        }
        let built = match self.deferred.as_ref() {
            Some(init) => {
                let schema_id = (init.resolve_schema)();
                Engine::create_with_roots(&init.build_dir, &schema_id, &init.data_roots)
            }
            None => None,
        };
        match built {
            Some(engine) => {
                let _ = self.engine.set(Some(engine));
                self.fail_streak.store(0, Ordering::Relaxed);
                self.engine.get().and_then(|e| e.as_ref())
            }
            None => {
                self.last_fail_ms.store(now_ms(), Ordering::Relaxed);
                self.fail_streak.fetch_add(1, Ordering::Relaxed);
                eprintln!(
                    "[session] 引擎装配失败，按退避重试（起点 {RETRY_BACKOFF_START_MS} ms，\
                     封顶 {RETRY_BACKOFF_MAX_MS} ms）"
                );
                None
            }
        }
    }

    /// 触发惰性装配后取可变引用。
    fn engine_mut_inner(&mut self) -> Option<&mut Engine> {
        let _ = self.ensure_engine();
        self.engine.get_mut()?.as_mut()
    }

    /// 只读引擎引用（供 c_api 读 `schema_name` 等）。
    pub fn engine_ref(&self) -> Option<&Engine> {
        self.ensure_engine()
    }

    /// 装配是否成功（`select_schema` 在替换会话前检查）。
    pub fn has_engine(&self) -> bool {
        self.ensure_engine().is_some()
    }

    /// 处理一次按键（keycode + mask）。返回是否被消费；待提交文本经 `take_commit` 取走。
    pub fn process_key(&mut self, keycode: u32, mask: u32) -> bool {
        self.touch();
        let key = KeyEvent::new(keycode, mask);
        let Some(engine) = self.engine_mut_inner() else {
            return false;
        };
        let handled = engine.process_key(&key);
        if let Some(t) = engine.context.commit_text.take() {
            self.commit_text = Some(t);
        }
        handled
    }

    pub fn commit_composition(&mut self) -> bool {
        self.touch();
        let Some(engine) = self.engine_mut_inner() else {
            return false;
        };
        let ok = engine.context.commit_composition();
        // `commit_composition` 走的是 `Context::select`，绕过了 `process_key`，
        // 所以学词得在这儿补一次。
        engine.apply_commit();
        if let Some(t) = engine.context.commit_text.take() {
            self.commit_text = Some(t);
        }
        ok
    }

    pub fn clear_composition(&mut self) {
        if let Some(engine) = self.engine_mut_inner() {
            engine.context.clear();
        }
    }

    /// 取走待提交文本（消费一次）。
    pub fn take_commit(&mut self) -> Option<String> {
        self.commit_text.take()
    }

    /// 选择第 `idx` 个候选，并在「只确认前缀」时重排组合 —— 等价于 speller 的数字键路径
    /// （`gears/speller.cc` 里 `XK_1..XK_9` 命中 `Context::ConfirmCurrentSelection` 后，
    /// 若未整段提交则重新 `Engine::Compose`）。返回选择结果，待提交文本经 [`Self::take_commit`]。
    ///
    /// 与直接调 `context().select(idx)` 的区别：这里把 speller 的「续组字 → 重算菜单」补上，
    /// 因此逐音节确认（`你` → 剩 `hao` → `好`）能端到端跑通，且不受数字键 0..8 的范围限制。
    pub fn choose(&mut self, idx: usize) -> Option<SelectResult> {
        self.touch();
        let Some(engine) = self.engine_mut_inner() else {
            return None;
        };
        let result = engine.context.select(idx);
        // `select` 可能直接提交（整段覆盖 / 逐段确认完毕），学词要跟上
        engine.apply_commit();
        if matches!(result, Some(SelectResult::Continued)) {
            engine.context.highlight(0);
            engine.compose();
        }
        if let Some(t) = engine.context.commit_text.take() {
            self.commit_text = Some(t);
        }
        result
    }

    pub fn context(&self) -> Option<&Context> {
        self.touch();
        self.ensure_engine().map(|e| &e.context)
    }

    pub fn context_mut(&mut self) -> Option<&mut Context> {
        self.engine_mut_inner().map(|e| &mut e.context)
    }

    pub fn engine_mut(&mut self) -> Option<&mut Engine> {
        self.engine_mut_inner()
    }

    pub fn schema_id(&self) -> Option<&str> {
        self.touch();
        self.ensure_engine().map(|e| e.schema_id())
    }

    /// 仅测试用：观察退避重试是否真的发生。
    #[cfg(test)]
    fn fail_streak(&self) -> u32 {
        self.fail_streak.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-11-12 新机故障的回归：装配失败**不得**让会话永久报废。
    ///
    /// 用不存在的 build 目录制造"必然失败"，验证：
    /// 1) 第一次失败后 `fail_streak` 记 1；
    /// 2) 退避窗口内再调用**不再尝试**（streak 不变，避免热路径反复撞盘）；
    /// 3) 窗口过后**会再试**（streak 变 2）—— 这正是旧实现缺少的能力。
    #[test]
    fn session_retries_after_assembly_failure() {
        let bogus = std::env::temp_dir().join("lrn_no_such_build_dir_20261112");
        let session = Session::create(&bogus, "wubi98_ci");
        assert!(session.engine_ref().is_none(), "不存在的 build 目录必须装配失败");
        assert_eq!(session.fail_streak(), 1, "首次失败应记一次");

        // 退避窗口内：不再尝试
        assert!(session.engine_ref().is_none());
        assert_eq!(session.fail_streak(), 1, "窗口内不应重复尝试");

        // 窗口过后：允许重试（这里仍会失败，但证明"会再试"而不是永久放弃）
        std::thread::sleep(std::time::Duration::from_millis(RETRY_BACKOFF_START_MS + 120));
        assert!(session.engine_ref().is_none());
        assert_eq!(session.fail_streak(), 2, "退避窗口过后必须重试");
    }
}
