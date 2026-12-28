//! fix68~73 帧策略纯逻辑（第 159 次专题调研落地，只学机制自己实现）。
//!
//! 借鉴来源（GPL-3.0 / BSD-3，仅机制）：
//! * `rime/weasel` #2041 `style/candidate_delay`：形码盲打时首显延迟、显示后即时更新；
//! * `rime/weasel` #2037 + `ksqsf/weasel-rs` `004eedbe`：会话归属原子隐藏 + 异步回调 generation 校验；
//! * `ksqsf/weasel-rs` `ebed7cc1`：composition 队列剩余槽位不足时丢弃字母 auto-repeat；
//! * `rime/weasel` #2024：跨 DPI 多屏逻辑/物理坐标一致性。
//!
//! 全部判定集中在纯函数与小状态机里，便于单测与回归；默认行为与旧版一致
//! （`candidate_delay=0`、repeat 限流可关、force_external 默认关）。

/// fix68：候选首显延迟状态机（#2041 机制）。
///
/// 规则：
/// 1. 窗口尚未显示时，按键序号变化 → 重新开始计时（`delay_ms`）；
/// 2. 只有连续 `delay_ms` 无新按键才首显，避免快速盲打时每键闪一下；
/// 3. 首显之后同一会话内所有帧立即放行（显示后即时更新）；
/// 4. 上屏 / 取消 / 隐藏 / 空候选一律 `cancel()`，下一次重新计时。
#[derive(Debug, Clone)]
pub struct CandidateDelay {
    delay_ms: u64,
    key_seq: u64,
    shown: bool,
    pending_seq: Option<u64>,
    pending_since_ms: u64,
}

impl CandidateDelay {
    pub const fn new(delay_ms: u64) -> Self {
        Self {
            delay_ms,
            key_seq: 0,
            shown: false,
            pending_seq: None,
            pending_since_ms: 0,
        }
    }

    /// 配置热更新（weasel.yaml 改动后 1 秒内生效）。
    pub fn set_delay_ms(&mut self, ms: u64) {
        self.delay_ms = ms.min(2000);
    }

    pub fn delay_ms(&self) -> u64 {
        self.delay_ms
    }

    pub fn is_shown(&self) -> bool {
        self.shown
    }

    /// 每次真实按键响应调用一次；`key_seq` 递增保证「相同预览文本也能重新计时」。
    pub fn note_key(&mut self, key_seq: u64, now_ms: u64) {
        self.key_seq = key_seq;
        if !self.shown && self.pending_seq != Some(key_seq) {
            self.pending_seq = Some(key_seq);
            self.pending_since_ms = now_ms;
        }
    }

    /// 评估一帧是否允许显示。`has_cands=false` 视为取消。
    pub fn allow_show(&mut self, now_ms: u64, has_cands: bool) -> bool {
        if !has_cands {
            self.cancel();
            return false;
        }
        if self.shown || self.delay_ms == 0 {
            self.shown = true;
            self.pending_seq = None;
            return true;
        }
        if self.pending_seq != Some(self.key_seq) {
            self.pending_seq = Some(self.key_seq);
            self.pending_since_ms = now_ms;
            return false;
        }
        let waited = now_ms.saturating_sub(self.pending_since_ms);
        if waited >= self.delay_ms {
            self.shown = true;
            self.pending_seq = None;
            true
        } else {
            false
        }
    }

    /// 上屏 / 取消 / 隐藏：清掉「已显示」与待决计时。
    pub fn cancel(&mut self) {
        self.shown = false;
        self.pending_seq = None;
        self.pending_since_ms = 0;
    }
}

/// fix69：会话归属原子隐藏与异步 generation 校验（#2037 / `004eedbe` 机制）。
///
/// 写锁内隐藏时核对 `active_session`，并递增 `generation`；
/// 任何携带旧 `session` 或旧 `generation` 的异步帧一律拒绝，
/// 从时间闸升级为结构性归属校验。
#[derive(Debug, Clone, Copy)]
pub struct SessionGuard {
    session: u32,
    generation: u32,
}

impl SessionGuard {
    pub const fn new(session: u32) -> Self {
        Self { session, generation: 0 }
    }

    pub fn session(&self) -> u32 {
        self.session
    }

    pub fn generation(&self) -> u32 {
        self.generation
    }

    pub fn set_session(&mut self, session: u32) {
        if self.session != session {
            self.session = session;
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// 必须与候选发布在**同一写锁**内调用；返回递增后的 generation。
    pub fn hide_in_lock(&mut self, session: u32) -> u32 {
        if self.session == session {
            self.generation = self.generation.wrapping_add(1);
        }
        self.generation
    }

    /// 异步回调 / 渲染帧准入：会话相同且 generation 不小于当前值。
    pub fn accept(&self, frame_session: u32, frame_generation: u32) -> bool {
        frame_session == self.session
            && frame_generation.wrapping_sub(self.generation) < 0x8000_0000
    }
}

/// fix70：长按字母 auto-repeat 限流（`ebed7cc1` 机制，五笔 4 码槽位）。
pub const KF_REPEAT: isize = 0x4000_0000;

pub fn is_key_repeat(lparam: isize) -> bool {
    (lparam & KF_REPEAT) != 0
}

/// 是否丢弃本次按键。
///
/// `slots_left = max_slots.saturating_sub(code_len)`，当 `slots_left <= reserve`
/// 时丢弃字母自动重复，给本键释放和选字预留槽位。只针对字母 repeat，
/// 不影响首次按下、数字键、方向键、BackSpace/Esc 与组合热键。
pub fn should_drop_letter_repeat(
    is_repeat: bool,
    composing: bool,
    code_len: usize,
    max_slots: usize,
    reserve: usize,
    is_ascii_letter: bool,
) -> bool {
    if !is_repeat || !composing || !is_ascii_letter {
        return false;
    }
    max_slots.saturating_sub(code_len) <= reserve
}

/// fix72：DPI 逻辑/物理坐标一致性（#2024 机制）。
pub fn effective_dpi(raw: u32) -> f32 {
    if raw >= 48 && raw <= 480 {
        raw as f32
    } else {
        96.0
    }
}

pub fn physical_from_logical(v: i32, dpi: u32) -> i32 {
    let d = effective_dpi(dpi);
    ((v as f32 * d / 96.0).round()) as i32
}

pub fn logical_from_physical(v: i32, dpi: u32) -> i32 {
    let d = effective_dpi(dpi);
    ((v as f32 * 96.0 / d).round()) as i32
}

#[cfg(test)]
mod frame_policy_tests {
    use super::*;

    #[test]
    fn fix68_candidate_delay_first_show_then_immediate() {
        let mut g = CandidateDelay::new(120);
        // 快速连打 3 键：每次按键序号变化都重新计时，不首显
        g.note_key(1, 1000);
        assert!(!g.allow_show(1050, true));
        g.note_key(2, 1080);
        assert!(!g.allow_show(1180, true)); // 距第 2 键仅 100ms
        g.note_key(3, 1190);
        assert!(!g.allow_show(1300, true)); // 距第 3 键仅 110ms
        assert!(g.allow_show(1310, true), "停顿 120ms 后首显");
        // 首显之后即时更新，不再等待
        assert!(g.allow_show(1311, true));
        assert!(g.allow_show(1312, true));
        // 空候选/隐藏 → 取消，下一次重新计时
        assert!(!g.allow_show(1313, false));
        assert!(!g.is_shown());
        g.note_key(4, 1400);
        assert!(!g.allow_show(1500, true));
        assert!(g.allow_show(1520, true));
    }

    #[test]
    fn fix68_candidate_delay_zero_is_passthrough() {
        let mut g = CandidateDelay::new(0);
        g.note_key(1, 1000);
        assert!(g.allow_show(1000, true));
        assert!(g.allow_show(1001, true));
    }

    #[test]
    fn fix69_session_guard_rejects_stale_callbacks() {
        let mut g = SessionGuard::new(7);
        assert!(g.accept(7, 0));
        assert!(!g.accept(8, 0), "跨会话必须拒绝");
        let gen = g.hide_in_lock(7);
        assert_eq!(gen, 1);
        assert!(!g.accept(7, 0), "隐藏前的旧 generation 必须拒绝");
        assert!(g.accept(7, 1));
        // 前端代际领先（说明跳过了一帧）时接受最新帧；回绕到旧代际必须拒绝
        assert!(g.accept(7, 2));
        assert!(!g.accept(7, u32::MAX));
        // 隐藏时传入别的 session：不得污染当前会话 generation
        assert_eq!(g.hide_in_lock(99), 1);
        assert!(g.accept(7, 1));
        g.set_session(9);
        assert_eq!(g.generation(), 2);
        assert!(!g.accept(7, 1));
        assert!(g.accept(9, 2));
    }

    #[test]
    fn fix70_auto_repeat_reserves_three_slots() {
        // 五笔 4 码、预留 3 格：已输入 1 码及以上时长按字母 repeat 丢弃
        assert!(should_drop_letter_repeat(true, true, 1, 4, 3, true));
        assert!(should_drop_letter_repeat(true, true, 4, 4, 3, true));
        assert!(!should_drop_letter_repeat(true, true, 0, 4, 3, true));
        // 非 repeat / 非组字 / 非字母 一律放行
        assert!(!should_drop_letter_repeat(false, true, 2, 4, 3, true));
        assert!(!should_drop_letter_repeat(true, false, 2, 4, 3, true));
        assert!(!should_drop_letter_repeat(true, true, 2, 4, 3, false));
        assert!(is_key_repeat(KF_REPEAT | 0x41));
        assert!(!is_key_repeat(0x41));
    }

    #[test]
    fn fix72_dpi_coordinates_roundtrip() {
        assert_eq!(effective_dpi(0), 96.0);
        assert_eq!(effective_dpi(144), 144.0);
        assert_eq!(physical_from_logical(100, 96), 100);
        assert_eq!(physical_from_logical(100, 144), 150);
        assert_eq!(logical_from_physical(150, 144), 100);
        assert_eq!(logical_from_physical(100, 120), 80);
    }
}
