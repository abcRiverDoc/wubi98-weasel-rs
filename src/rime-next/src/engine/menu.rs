//! `src/rime/menu.{h,cc}` 全量移植:**懒式**候选菜单(甲-1 懒化管线,2026-10-28)。
//!
//! # 语义(与 C++ 逐条对齐)
//!
//! * `candidates` 只存**已物化前缀**;
//! * `result` 是流式翻译(经滤镜链包装),`prepare(k)` 只取到第 k 条;
//! * `candidate_at(index)` 内部先 `prepare(index+1)`;
//! * `add_filter` 把 `result` 换成滤镜包装(`filter->Apply(result_, &candidates_)`)。
//!
//! # 内部可变性
//!
//! `result`/`candidates` 用 `RefCell` 包——所有方法 `&self` 即可。
//! 单线程场景(Global Mutex 保证),RefCell 安全。
//! 这样 Context 的不可变引用也能调 prepare/page/candidate_at,不再需要
//! `&mut` 贯穿整个调用链。

use crate::engine::candidate::Candidate;
use crate::engine::context::Context;
use crate::engine::gear::filter::Filter;
use crate::engine::gear::translation::{MergedTranslation, Translation};
use std::cell::{Cell, RefCell};

/// 懒式候选菜单(对照 C++ `Menu`)。
pub struct Menu {
    /// 滤镜链包装后的流式翻译(`result_`)。
    result: RefCell<Option<Box<dyn Translation>>>,
    /// 已物化前缀(`candidates_`)。
    candidates: RefCell<Vec<Candidate>>,
    /// **候选查询预算的起点**（2026-11-27 17:00）。
    ///
    /// 来源：tsight.io《i6000 字键量级输入法》讲「扫描预算 + 有界候选收集 +
    /// 查询截止时间」—— 极端输入（超长编码、超大词库）下不要无限搜，
    /// 到时间就交已有结果，宁可少几条也不能让界面卡住。
    /// 只借鉴思路，实现是本项目自己的。
    budget_start: Cell<Option<std::time::Instant>>,

    /// 用户置顶词（按权重降序），由 `rime_get_context()` 每次刷新。
    ///
    /// 1.0.0 定案：**只记录文本，不改 `candidates`**。显示顺序由
    /// [`Self::display_order`] 从真实候选重排得出——每个词始终只有一份，
    /// 不会像 1.0.0 那样「造假候选 + 跳过原始流」导致重复与删除误伤。
    pins: RefCell<Vec<String>>,
}

/// 置顶重排时的预物化上限：翻页之外的置顶词也要能被提到首页。
/// 只对「有置顶记录」的编码生效，正常输入不受影响。
const PIN_PREPARE_CAP: usize = 128;

/// 候选查询预算（微秒）。`DAMAO_CAND_BUDGET_MS` 可覆盖；`0` 表示不限制。
///
/// 缺省 12 ms：一帧 60fps 是 16.7 ms，留余量给后面的渲染与上屏。
/// 只在"搜索会很久"的极端输入下才会触发；正常输入远到不了这个值。
fn candidate_budget() -> Option<u64> {
    use std::sync::OnceLock;
    static MS: OnceLock<u64> = OnceLock::new();
    let ms = *MS.get_or_init(|| {
        std::env::var("DAMAO_CAND_BUDGET_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(12)
    });
    if ms == 0 {
        None
    } else {
        Some(ms * 1000)
    }
}

/// 预算触发的日志：**每个进程只记一次**（避免长输入时刷屏）。
fn note_budget_hit(got: usize, elapsed_us: u64) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static ONCE: AtomicBool = AtomicBool::new(false);
    if ONCE.swap(true, Ordering::Relaxed) {
        return;
    }
    if crate::dbg_on() {
        eprintln!(
            "[cand_budget] 候选查询超出预算，提前返回 {got} 条（耗时 {elapsed_us}us）。\
             关闭：DAMAO_CAND_BUDGET_MS=0"
        );
    }
}

impl Default for Menu {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for Menu {
    fn clone(&self) -> Self {
        // 懒流不可复制——备份场景(如 speller 的 previous_segment)只需要
        // 已物化前缀,后续 growth 丢失可接受(那是 auto_select 的短暂备份)。
        Self {
            result: RefCell::new(None),
            candidates: RefCell::new(self.candidates.borrow().clone()),
            budget_start: Cell::new(None),
            pins: RefCell::new(self.pins.borrow().clone()),
        }
    }
}

impl std::fmt::Debug for Menu {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Menu")
            .field("prepared", &self.candidates.borrow().len())
            .finish()
    }
}

impl Menu {
    pub fn new() -> Self {
        Self {
            result: RefCell::new(None),
            candidates: RefCell::new(Vec::new()),
            budget_start: Cell::new(None),
            pins: RefCell::new(Vec::new()),
        }
    }

    /// 设置置顶词（幂等；同一组合内可反复调用）。
    ///
    /// 1.0.0：对齐 `rime-ice` 的 `pin_cand_filter`——置顶只是**提升已有候选
    /// 的顺序，不创造新候选**。这里只记录要置顶的文本，真正重排发生在
    /// [`Self::display_order()`]；`candidates` 里始终是来自翻译流的真实候选，
    /// 所以每个词只有一份，Delete/Add/Reorder 也只需在服务端处理一次。
    pub fn apply_pins(&self, texts: Vec<String>) {
        let mut clean: Vec<String> = Vec::with_capacity(texts.len());
        for t in texts {
            if t.is_empty() || clean.contains(&t) {
                continue;
            }
            clean.push(t);
        }
        if *self.pins.borrow() == clean {
            return;
        }
        *self.pins.borrow_mut() = clean;
    }

    /// 置顶后的**显示顺序**：把 pin 文本对应的真实候选按 pin 顺序提到前面，
    /// 其余保持翻译流原序。
    ///
    /// * 只在 `pins` 非空时再做一次 O(n·m) 的重排（n=已物化候选、m=置顶词，
    ///   都很小）；无置顶时直接返回克隆，零额外分配。
    /// * 置顶词若还没物化（在页外），由调用方先 `prepare_inner(PIN_PREPARE_CAP,
    ///   None)` 补齐——所以这里找不到就跳过，绝不凭空造候选。
    /// * 天然去重：每个原始候选最多被提到前面一次，不会像 1.0.0 那样
    ///   出现「同名候选两份 → 删一个两个全没」。
    pub fn display_order(&self) -> Vec<Candidate> {
        let raw = self.candidates.borrow();
        let pins = self.pins.borrow();
        if pins.is_empty() || raw.is_empty() {
            return raw.clone();
        }
        let mut out: Vec<Candidate> = Vec::with_capacity(raw.len());
        for p in pins.iter() {
            if let Some(pos) = raw.iter().position(|c| &c.text == p) {
                out.push(raw[pos].clone());
            }
        }
        let pinned: Vec<&String> = pins.iter().collect();
        for c in raw.iter() {
            if !pinned.iter().any(|p| *p == &c.text) {
                out.push(c.clone());
            }
        }
        out
    }

    /// `Menu::AddTranslation`:并入一个翻译器输出(多个时 MergedTranslation
    /// 归并,按候选质量降序)。
    pub fn add_translation(&self, translation: Box<dyn Translation>) {
        let mut result = self.result.borrow_mut();
        match result.take() {
            None => *result = Some(translation),
            Some(existing) => {
                *result = Some(Box::new(MergedTranslation::new(vec![existing, translation])));
            }
        }
    }

    /// `Menu::AddFilter`:把 `result` 换成滤镜包装(C++ 同名)。
    pub fn add_filter(&self, ctx: &Context, filter: &mut dyn Filter) {
        // 先把 result 取出来、**结束这次借用**，再调 filter。
        // 原来的 `if let Some(result) = self.result.borrow_mut().take()` 里，那个
        // `RefMut` 临时值会活到整个 if-let 结束（Rust 临时作用域规则），于是下面
        // 第 3 行再 borrow_mut 就 panic "RefCell already borrowed"。
        // 2026-10-31 实测：double_pinyin.flypy 一 compose 就崩；live 的 dll 是旧代码
        // 所以没暴露，重新编就会复现。
        let taken = { self.result.borrow_mut().take() };
        if let Some(result) = taken {
            let mut candidates = self.candidates.borrow_mut();
            let wrapped = filter.apply(ctx, result, &mut candidates);
            *self.result.borrow_mut() = Some(wrapped);
        }
    }

    /// `Menu::Prepare(requested)`:把已物化前缀补到至少 `requested` 条
    /// (或流穷尽)。返回物化后的条数。
    ///
    /// 这是**后台探测**入口（`candidate_at(page_size)` 判断有没有下一页），
    /// 受 `DAMAO_CAND_BUDGET_MS` 时间预算约束。
    pub fn prepare(&self, requested: usize) -> usize {
        self.prepare_inner(requested, candidate_budget())
    }

    /// 真正的物化实现。`budget_us = None` 表示不受时间预算约束，
    /// 但仍严格只取到 `requested` 条，不会无限扫描。
    fn prepare_inner(&self, requested: usize, budget_us: Option<u64>) -> usize {
        let mut candidates = self.candidates.borrow_mut();
        // 计时从**本菜单第一次取候选**开始：一次按键 → 一次菜单生命周期。
        if self.budget_start.get().is_none() {
            self.budget_start.set(Some(std::time::Instant::now()));
        }
        while candidates.len() < requested {
            // 预算到期就收手（至少留 1 条，避免"什么都没出"）。
            if candidates.len() >= 1 {
                if let (Some(budget), Some(t0)) = (budget_us, self.budget_start.get()) {
                    let elapsed = t0.elapsed().as_micros() as u64;
                    if elapsed >= budget {
                        note_budget_hit(candidates.len(), elapsed);
                        break;
                    }
                }
            }
            // `peek` 不消费、`next` 才前进：只 peek 会把同一条候选反复压进来
            // （2026-10-31 实测：打 nihao 出 8 条一模一样的「你好」）。
            let peeked = {
                let mut result = self.result.borrow_mut();
                result.as_mut().and_then(|r| r.peek())
            };
            match peeked {
                Some(c) => {
                    // peek 不动流，next 才前进；所有真实候选都保留，
                    // 置顶只影响显示顺序（display_order），不丢任何候选。
                    if let Some(result) = self.result.borrow_mut().as_mut() {
                        result.next();
                    }
                    candidates.push(c);
                }
                None => break,
            }
        }
        candidates.len()
    }

    /// `Menu::GetCandidateAt(index)`:内部 `Prepare(index+1)`,返回克隆。
    pub fn candidate_at(&self, index: usize) -> Option<Candidate> {
        self.prepare(index + 1);
        if self.pins.borrow().is_empty() {
            return self.candidates.borrow().get(index).cloned();
        }
        self.prepare_inner(PIN_PREPARE_CAP, None);
        self.display_order().get(index).cloned()
    }

    /// 不受候选预算限制的按全局序号取词（Ctrl+Alt+数字置顶用）。
    ///
    /// 2026-12-08：`candidate_at()` 走带 12ms 预算的 `prepare()`，跨页取第
    /// 11 条以后可能在预算处截断；这里复用 `prepare_inner(..., None)`，
    /// 与 `page()` 同一口径。只取一条，不物化整表。
    pub fn candidate_at_unbounded(&self, index: usize) -> Option<Candidate> {
        self.prepare_inner(index + 1, None);
        if self.pins.borrow().is_empty() {
            return self.candidates.borrow().get(index).cloned();
        }
        self.prepare_inner(PIN_PREPARE_CAP, None);
        self.display_order().get(index).cloned()
    }

    /// 已物化条数(懒式下这不是全量——需要全量先 `prepare(usize::MAX)`)。
    pub fn candidate_count(&self) -> usize {
        self.candidates.borrow().len()
    }

    /// `Menu::empty()`:物化为空且流已穷尽。
    pub fn is_empty(&self) -> bool {
        if !self.candidates.borrow().is_empty() {
            return false;
        }
        self.result
            .borrow_mut()
            .as_mut()
            .map_or(true, |r| r.peek().is_none())
    }

    /// `Menu::CreatePage(page_size, page_no)` 内联版:按需 Prepare 到页尾,
    /// 切片返回;`is_last_page` = 流已穷尽且取到最后一条。
    ///
    /// **2026-12-08 修**：这里绝不能走 `prepare()` 的时间预算。
    /// 实机 `/xl` 按 `=` 时，`key_binder` 的预算探测只物化到第 11 条 `λ`
    /// 就到期；若页面渲染也受同一预算约束，`page(1)` 只能切出 `[10..11]`
    /// 一条候选 —— 用户看到的就是「翻页后只剩一个 λ / 共十一个候选」。
    /// 页面是用户明确请求的可见内容，必须补齐整页；预算只用于后台探测。
    /// 仍然只取 `end` 条（一页），不会无限扫描。
    pub fn page(&self, page_size: usize, page_no: usize) -> (Vec<Candidate>, bool) {
        if page_size == 0 {
            return (Vec::new(), true);
        }
        // 有置顶词时：先无预算补齐到 PIN_PREPARE_CAP，让页外置顶词（实测
        // /xl 的 ω 在全局第 22 位）也能被 display_order 提到第一页；
        // 无置顶词时维持原来的「只取一页」口径，不影响正常输入性能。
        if !self.pins.borrow().is_empty() {
            self.prepare_inner(PIN_PREPARE_CAP, None);
        }
        let end = page_size * (page_no + 1);
        let count = self.prepare_inner(end, None);
        let start = page_size * page_no;
        let ordered = self.display_order();
        if start >= ordered.len() {
            return (Vec::new(), true);
        }
        let end = end.min(ordered.len());
        let is_last = self.prepare_inner(count + 1, None) == count;
        (ordered[start..end].to_vec(), is_last)
    }

    /// 已物化前缀的只读快照。
    pub fn materialized(&self) -> Vec<Candidate> {
        self.candidates.borrow().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::gear::translation::VecTranslation;
    use std::time::Duration;

    /// 每条候选都慢一点，用来模拟实机里预算探测提前收手的情况。
    struct SlowTranslation {
        inner: VecTranslation,
    }

    impl SlowTranslation {
        fn new(n: usize) -> Self {
            let items = (0..n)
                .map(|i| Candidate::new("test", 0, 1, format!("c{i}"), i as f64))
                .collect();
            Self {
                inner: VecTranslation::new(items),
            }
        }
    }

    impl Translation for SlowTranslation {
        fn peek(&mut self) -> Option<Candidate> {
            std::thread::sleep(Duration::from_micros(400));
            self.inner.peek()
        }

        fn next(&mut self) {
            self.inner.next();
        }
    }

    /// 回归：预算探测只物化出 1 条后，用户按翻页键仍必须看到满页。
    /// 实机 `/xl` 只出 11 个候选就是这里被预算截断造成的。
    #[test]
    fn page_render_ignores_budget_after_lookahead_truncated() {
        let menu = Menu::new();
        menu.add_translation(Box::new(SlowTranslation::new(24)));

        // 模拟 key_binder 的 candidate_at(page_size) 预算探测：
        // 1us 预算 → 物化第 1 条后就停。
        let n = menu.prepare_inner(11, Some(1));
        assert_eq!(n, 1, "预算探测应只物化 1 条");

        // 页面渲染必须无视预算，补齐第二页 10/10 条。
        let (page, is_last) = menu.page(10, 1);
        assert_eq!(page.len(), 10, "第二页必须满 10 条，不能再只出一个");
        assert_eq!(page[0].text, "c10");
        assert_eq!(page[9].text, "c19");
        assert!(!is_last, "后面还有 c20..c23");
    }

    fn raw_menu(n: usize) -> Menu {
        let items = (0..n)
            .map(|i| Candidate::new("test", 0, 3, format!("c{i}"), i as f64))
            .collect();
        let menu = Menu::new();
        menu.add_translation(Box::new(VecTranslation::new(items)));
        menu
    }

    /// 1.0.0 回归：置顶词属于**全量序列**，第 1 页有它、第 2 页翻过去；
    /// 且每个词只有一份真实候选（1.0.0 造的假候选会导致重复 + 删除误伤）。
    #[test]
    fn pins_are_in_full_sequence_not_reinserted_on_every_page() {
        let menu = raw_menu(24);
        menu.apply_pins(vec!["c20".into(), "c21".into()]);

        let (p1, _) = menu.page(10, 0);
        let texts: Vec<&str> = p1.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(
            texts,
            vec!["c20", "c21", "c0", "c1", "c2", "c3", "c4", "c5", "c6", "c7"]
        );

        let (p2, _) = menu.page(10, 1);
        let texts: Vec<&str> = p2.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts[0], "c8", "第二页不能再把置顶词插到首位");
        assert!(!texts.contains(&"c20") && !texts.contains(&"c21"), "置顶词不能重复出现");

        // 全量候选里每个文本恰好一份 —— 删除按 text 过滤时不会「删一个没两个」。
        let all = menu.display_order();
        for t in ["c20", "c21", "c0"] {
            assert_eq!(all.iter().filter(|c| c.text == t).count(), 1, "{t} 必须只有一份");
        }
        assert_eq!(all.len(), 24, "置顶不能改变候选总数");

        // 幂等：同一组置顶词反复刷新结果不变。
        let before = menu.display_order();
        menu.apply_pins(vec!["c20".into(), "c21".into()]);
        assert_eq!(menu.display_order(), before);
    }

    /// 再置顶别的词时，新词上位、旧词退到后面；撤销置顶（如被删除）后
    /// 候选总数与顺序恢复，不会凭空少词。
    #[test]
    fn newer_pin_takes_over_and_unpin_restores() {
        let menu = raw_menu(24);
        menu.apply_pins(vec!["c20".into()]);
        let (p1, _) = menu.page(10, 0);
        assert_eq!(p1[0].text, "c20");

        menu.apply_pins(vec!["c21".into(), "c20".into()]);
        let (p1, _) = menu.page(10, 0);
        assert_eq!(p1[0].text, "c21");
        assert_eq!(p1[1].text, "c20");

        // 撤销置顶（Delete 后 provider 不再返回）→ 回到翻译流原序，且不丢词。
        menu.apply_pins(vec![]);
        let (p1, _) = menu.page(10, 0);
        assert_eq!(p1[0].text, "c0");
        assert_eq!(menu.display_order().len(), 24);
    }
}
