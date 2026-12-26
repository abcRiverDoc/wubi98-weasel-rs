//! `gear/simplifier.cc`：把候选文本用 OpenCC 转换（简繁 / 繁简 / 地域变体）。
//!
//! 与原版一致：
//! * `opencc_config` 默认 `t2s.json`（繁 → 简）；可显式指定（如 `t2tw.json`）。
//! * `option_name` 决定**何时生效**：配了就只在对应开关打开时转换；不配则恒生效。
//! * 只动候选 `text`，不动 `comment` / `preedit`（原版 `tips` 提示变体暂未实现）。

use std::path::Path;

use crate::dict::opencc::Opencc;
use crate::engine::gear::translation::{ConvertTranslation, Translation};
use crate::engine::candidate::Candidate;
use crate::engine::context::Context;
use crate::engine::gear::filter::Filter;
use crate::engine::segmentation::Segment;

/// 简繁转换过滤器（对照 C++ `Simplifier`）。
pub struct Simplifier {
    /// 装配期只记参数，**真正读 `.ocd2` 推迟到第一次转换**。
    ///
    /// C++ 的 `Simplifier` 也是这样：`Initialize()` 里才 `opencc_.reset(new OpenCC(...))`，
    /// 而且 `Apply` 的第一道闸（开关关着就返回）在加载之前。早先 Rust 版在装配期
    /// 无条件加载，实测 `simplifier` 一项就 +3.6 MB —— 五笔方案默认用简体，
    /// 那 3.6 MB 是纯浪费。
    opencc: std::sync::OnceLock<Opencc>,
    opencc_dir: std::path::PathBuf,
    /// 其余候选目录（`data_roots` 里除第一个之外的 `<root>/opencc`）。
    ///
    /// 为什么需要：全新安装的机器上，`opencc/` 只可能落在**安装目录**（共享数据），
    /// 而 `<user>/build/opencc` 是不存在的。早先按 root 循环调 [`Self::new`]，
    /// 但 `new` 恒返回 `Some`（装配期不读文件），循环第一个 root 就 return，
    /// 共享目录永远轮不到 —— 简繁开关静默失效。现在一次性收全部目录，
    /// 由 [`Self::opencc`] 首次转换时依次 `load_first`，仍是懒加载（不会提前吃 3.6 MB）。
    extra_dirs: Vec<std::path::PathBuf>,
    config_name: String,
    /// 加载失败后不再反复重试（每键都试一次会刷日志、也浪费时间）。
    opencc_failed: std::sync::atomic::AtomicBool,
    option_name: Option<String>,
}

impl Simplifier {
    /// `opencc_dir` 通常是 `<shared_data>/opencc`（生产里等于 `build_dir.parent()/opencc`）。
    ///
    /// 2026-11-05：给定的目录里没有数据时，再按 [`crate::dict::opencc::search_dirs`]
    /// 找一遍（发布版安装目录 / 用户目录 / 源码树）。早先只认调用方给的那一个目录，
    /// 一旦 `data_roots` 里缺共享目录，`zh_trad` 这类开关就会**静默失效** ——
    /// 用户看到的是"繁体选项没反应"，日志里什么都没有。
    pub fn new(
        opencc_dir: &Path,
        config_name: &str,
        option_name: Option<String>,
    ) -> Option<Self> {
        Some(Self {
            opencc: std::sync::OnceLock::new(),
            opencc_dir: opencc_dir.to_path_buf(),
            extra_dirs: Vec::new(),
            config_name: config_name.to_string(),
            opencc_failed: std::sync::atomic::AtomicBool::new(false),
            option_name,
        })
    }

    /// 一次传多个候选目录（`<root>/opencc` 的列表，按优先级排列）。
    ///
    /// 与 [`Self::new`] 的唯一差别是**不丢目录**：`dirs[0]` 当主目录，
    /// 其余进 `extra_dirs`，首次转换时依次尝试。空列表返回 `None`。
    pub fn new_with_roots(
        dirs: &[std::path::PathBuf],
        config_name: &str,
        option_name: Option<String>,
    ) -> Option<Self> {
        let mut it = dirs.iter();
        let first = it.next()?.to_path_buf();
        Some(Self {
            opencc: std::sync::OnceLock::new(),
            opencc_dir: first,
            extra_dirs: it.cloned().collect(),
            config_name: config_name.to_string(),
            opencc_failed: std::sync::atomic::AtomicBool::new(false),
            option_name,
        })
    }

    /// 首次转换时才真正加载（懒加载）。失败只记一次。
    fn opencc(&self) -> Option<&Opencc> {
        use std::sync::atomic::Ordering;
        if let Some(o) = self.opencc.get() {
            return Some(o);
        }
        if self.opencc_failed.load(Ordering::Relaxed) {
            return None;
        }
        let cfg = self.opencc_dir.join(&self.config_name);
        let loaded = Opencc::load(&cfg).ok().or_else(|| {
            // 主目录没有 → 依次试其余 data_roots（全新安装时 `opencc/` 通常只在安装目录）
            self.extra_dirs
                .iter()
                .find_map(|dir| Opencc::load(&dir.join(&self.config_name)).ok())
        }).or_else(|| {
            crate::dict::opencc::load_first(
                &crate::dict::opencc::search_dirs(),
                &self.config_name,
            )
        });
        match loaded {
            Some(o) => {
                let _ = self.opencc.set(o);
                self.opencc.get()
            }
            None => {
                self.opencc_failed.store(true, Ordering::Relaxed);
                eprintln!(
                    "[simplifier] 找不到 OpenCC 配置 {}（已搜索 {:?}）",
                    self.config_name, self.opencc_dir
                );
                None
            }
        }
    }
}

impl Filter for Simplifier {
    fn applies_to_segment(&self, ctx: &Context, _segment: &Segment) -> bool {
        match &self.option_name {
            // 没配开关 → 恒生效
            None => true,
            // 配了开关 → 只在开关打开时生效
            Some(name) => ctx.get_option(name),
        }
    }

    fn apply(
        &mut self,
        ctx: &Context,
        translation: Box<dyn Translation>,
        _candidates: &mut Vec<Candidate>,
    ) -> Box<dyn Translation> {
        // C++ `Simplifier::Apply` 第一道闸:开关关 ⇒ 整个过滤器不转换。
        // 双变体设计(2026-10-27)下这闸是**正确性**依赖:繁体模式里
        // trad 翻译器已经输出繁体,若 t2s 过滤器仍无脑转换会把繁体打回简体。
        if let Some(name) = &self.option_name
            && !ctx.get_option(name)
        {
            return translation;
        }
        // 开关已开，这里才真正加载 OpenCC（懒加载的落点）。
        let Some(opencc) = self.opencc().cloned() else {
            return translation;
        };
        Box::new(ConvertTranslation::new(translation, opencc))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::context::Context;
    use crate::engine::gear::translation::{drain, VecTranslation};

    /// 数据目录改为多根搜索；找不到时跳过（不再硬编码仓库兄弟目录）。
    fn opencc_dir() -> Option<std::path::PathBuf> {
        crate::dict::opencc::search_dirs().into_iter().next()
    }

    macro_rules! need_dir {
        () => {
            match opencc_dir() {
                Some(d) => d,
                None => {
                    eprintln!("[skip] 未找到 OpenCC 数据目录（可设 RIME_OPENCC_DIR）");
                    return;
                }
            }
        };
    }

    fn cand(text: &str) -> Candidate {
        Candidate::new("script", 0, text.len(), text.to_string(), 1.0)
    }

    /// 懒化后滤镜是"包装流"（不再原地转换列表）⇒ 测试把包装后的流物化再断言。
    fn converted(s: &mut Simplifier, ctx: &Context, items: Vec<Candidate>) -> Vec<Candidate> {
        let mut materialized = Vec::new();
        let stream = s.apply(ctx, Box::new(VecTranslation::new(items)), &mut materialized);
        drain(stream)
    }

    #[test]
    fn always_on_converts_text() {
        let dir = need_dir!();
        let mut s = Simplifier::new(&dir, "s2t.json", None).expect("加载 s2t");
        let out = converted(&mut s, &Context::new(), vec![cand("汉语")]);
        assert_eq!(out[0].text, "漢語");
    }

    #[test]
    fn t2s_converts_text() {
        let dir = need_dir!();
        let mut s = Simplifier::new(&dir, "t2s.json", None).expect("加载 t2s");
        let out = converted(&mut s, &Context::new(), vec![cand("漢語")]);
        assert_eq!(out[0].text, "汉语");
    }

    #[test]
    fn gated_by_option() {
        let dir = need_dir!();
        let mut s = Simplifier::new(&dir, "t2s.json", Some("zh_simp".to_string()))
            .expect("加载 t2s");
        let seg = Segment::new(0, 0);

        // 开关关着 → applies_to_segment 返回 false，apply 不会被调用，文本不变
        let ctx = Context::new();
        assert!(!s.applies_to_segment(&ctx, &seg), "zh_simp 关着不应套用");
        let off = if s.applies_to_segment(&ctx, &seg) {
            converted(&mut s, &ctx, vec![cand("漢語")])
        } else {
            vec![cand("漢語")]
        };
        assert_eq!(off[0].text, "漢語", "zh_simp 关着应原样");

        // 开关开着 → applies_to_segment 返回 true，apply 转换
        let mut ctx2 = Context::new();
        ctx2.set_option("zh_simp", true);
        assert!(s.applies_to_segment(&ctx2, &seg), "zh_simp 开着应套用");
        let on = converted(&mut s, &ctx2, vec![cand("漢語")]);
        assert_eq!(on[0].text, "汉语");
    }

    #[test]
    fn applies_to_segment_reflects_option() {
        let dir = need_dir!();
        let mut s = Simplifier::new(&dir, "t2s.json", Some("zh_simp".to_string()))
            .expect("加载 t2s");
        let seg = Segment::new(0, 0);
        assert!(!s.applies_to_segment(&Context::new(), &seg), "关着不该套用");
        let mut ctx = Context::new();
        ctx.set_option("zh_simp", true);
        assert!(s.applies_to_segment(&ctx, &seg), "开着该套用");
    }
}
