//! 宿主会话运行时 —— 会话/焦点/修饰键状态（2026-12-01，P1 第一步）
//!
//! 借鉴 MSIME `input-runtime` 的分层思路：宿主层（com/mod.rs）只做事件翻译与上屏，
//! 「当前会话状态」集中在这里管理。第一步先把修饰键跟踪抽出来——这两天
//! 加词失效（`Ctrl+=` 读不到修饰键）正是这块逻辑分散导致的。
//!
//! 设计要点（保留原有实测验证过的行为，不重写）：
//! - `GetKeyState`/`GetAsyncKeyState` 在部分宿主（CEF/EmEditor）的 test 阶段读不到 → 自跟踪；
//! - 自跟踪会残留（宿主吞 keyup，如微信）→ 每键独立时间戳 + 800ms 新鲜度；
//! - `ctrl_trusted()` 三态判定：新鲜按下=true / 从未按过=退回物理状态 / 陈旧残留=false。
//!
//! 纯状态逻辑，可单测（修饰键位与时间戳）。

// 修饰键位
pub const MOD_CTRL: u32 = 1 << 0;
pub const MOD_SHIFT: u32 = 1 << 1;
pub const MOD_ALT: u32 = 1 << 2;
/// 修饰键「新鲜度」上限：超过此时长无本键事件，视为残留、不再认（毫秒）。
pub const MOD_FRESH_MS: u128 = 800;

use std::cell::Cell;
use std::time::Instant;

thread_local! {
    /// 自跟踪的修饰键状态（从事件流记账，不依赖宿主的系统状态查询）。
    static TRACKED_MODS: Cell<u32> = const { Cell::new(0) };
    /// 每键独立时间戳：Shift 事件不刷新 Ctrl 的新鲜度，避免残留状态被"带新"。
    static CTRL_AT: Cell<Option<Instant>> = const { Cell::new(None) };
    static SHIFT_AT: Cell<Option<Instant>> = const { Cell::new(None) };
    static ALT_AT: Cell<Option<Instant>> = const { Cell::new(None) };
    /// Shift 按住期间是否伴随了其它按键（2026-12-04 成对符号修复）。
    /// 例：Shift+9 打 `(` 时 Shift 是**修饰键**，抬起时不能再当「单按 Shift 切英文」。
    static SHIFT_COMBO_AT: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// 标记「Shift 正被当作修饰键组合使用」（在带 Shift 的非 Shift 键按下时调用）。
pub fn mark_shift_combo() {
    SHIFT_COMBO_AT.with(|c| c.set(Some(Instant::now())));
}

/// Shift 抬起时判断：最近是否把 Shift 当修饰键用过。
/// 新鲜窗口与修饰键一致（800ms 内），超时视为独立的单按 Shift。
pub fn shift_was_modifier() -> bool {
    SHIFT_COMBO_AT.with(|c| match c.get() {
        Some(t) => t.elapsed().as_millis() < MOD_FRESH_MS,
        None => false,
    })
}

/// 清除组合标记（Shift 抬起处理后调用，避免影响下一次独立 Shift）。
pub fn clear_shift_combo() {
    SHIFT_COMBO_AT.with(|c| c.set(None));
}

/// 用按键事件更新自跟踪的修饰键状态（只刷新该键自己的时间戳）。
pub fn track_modifier(vk: u32, down: bool) {
    let bit = match vk {
        0x11 => MOD_CTRL,
        0x10 => MOD_SHIFT,
        0x12 => MOD_ALT,
        _ => return,
    };
    TRACKED_MODS.with(|c| {
        let v = c.get();
        c.set(if down { v | bit } else { v & !bit });
    });
    let now = Some(Instant::now());
    match vk {
        0x11 => CTRL_AT.with(|c| c.set(now)),
        0x10 => SHIFT_AT.with(|c| c.set(now)),
        0x12 => ALT_AT.with(|c| c.set(now)),
        _ => {}
    }
}

/// 判断某个修饰键的「新鲜度」：最近是否有**该键自己**的事件刷新。
/// 从未有过事件（None）视为新鲜——让自跟踪位在首次使用前有效。
fn mod_fresh(bit: u32) -> bool {
    let cell = if bit == MOD_CTRL {
        &CTRL_AT
    } else if bit == MOD_SHIFT {
        &SHIFT_AT
    } else {
        &ALT_AT
    };
    cell.with(|c| match c.get() {
        Some(t) => t.elapsed().as_millis() < MOD_FRESH_MS,
        None => true,
    })
}

/// 判断修饰键是否「可信地按下」：自跟踪位置位**且**状态还新鲜。
/// 真实组合键里 Ctrl/Shift 的 down 都在几百毫秒内；宿主吞掉的残留状态
/// 不会再有事件 → mod_fresh() 为 false，被挡掉。
pub fn tracked(bit: u32) -> bool {
    let on = TRACKED_MODS.with(|c| c.get() & bit) != 0;
    on && mod_fresh(bit)
}

/// 只读自跟踪位（不做新鲜度判定）——用于诊断日志。
pub fn tracked_raw(bit: u32) -> bool {
    TRACKED_MODS.with(|c| c.get() & bit) != 0
}

/// 清掉一个修饰键的跟踪（宿主切换/失焦时用）。
pub fn clear(bit: u32) {
    TRACKED_MODS.with(|c| {
        let v = c.get();
        c.set(v & !bit);
    });
    let cell = if bit == MOD_CTRL {
        &CTRL_AT
    } else if bit == MOD_SHIFT {
        &SHIFT_AT
    } else {
        &ALT_AT
    };
    cell.with(|c| c.set(None));
}

/// 物理按键状态（GetKeyState + GetAsyncKeyState 双来源）。
fn physical_down(vk: i32) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetKeyState};
    let q = (unsafe { GetKeyState(vk) } as i16) < 0;
    let a = (unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000) != 0;
    q || a
}

/// Ctrl 的「可信按下」判定，供热键用：
/// - 自跟踪新鲜按下 → 可信；
/// - 自跟踪位为 0（宿主从不给 Ctrl 事件）→ 退回物理状态兜底；
/// - 自跟踪位为 1 但已陈旧 → keyup 被吞的残留，绝不认（微信 bug 核心）。
pub fn ctrl_trusted() -> bool {
    if tracked_raw(MOD_CTRL) {
        return mod_fresh(MOD_CTRL);
    }
    physical_down(0x11)
}

/// Ctrl 是否处于物理按下状态（自跟踪无关）。
pub fn ctrl_down() -> bool {
    physical_down(0x11)
}

/// Shift 是否处于物理按下状态。
pub fn shift_down() -> bool {
    physical_down(0x10)
}

/// 组装发给服务端的修饰键 mask（2026-12-01 A-4：keydown/keyup 统一入口）。
///
/// 借鉴 WindInput「State 唯一真相源」：修饰键 mask 的组装收敛到这里，
/// 不再在 keydown/keyup 两处各写一遍（此前已出现行为漂移：
/// keyup 额外给 Shift 事件补 shift 位、两处都强清 ctrl）。
///
/// - `vk` = 当前事件的虚拟键；`down` = true 表示 keydown。
/// - Shift 事件（vk=0x10）：强制清 ctrl（微信宿主 keyup 被吞会残留），
///   keyup 时额外补 shift 位（宿主抬键瞬间读不到）。
pub fn modifier_mask_for(vk: u32, down: bool) -> u32 {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
    let key_down = |v: i32| -> bool { (unsafe { GetKeyState(v) } as i16) < 0 };
    let shift = key_down(0x10);
    let caps = (unsafe { GetKeyState(0x14) } as u16) & 1 != 0;
    let ctrl = ctrl_trusted();
    let alt = key_down(0x12);
    let mut mask = crate::keysym::modifier_mask(shift, caps, ctrl, alt);
    if vk == 0x10 {
        // 微信里 Ctrl 的 keyup 被吞 → 发给服务端的 Shift 事件带 ctrl 位
        // 会让引擎 switch_key:Shift_L 匹配不上 → 切英文失效。任何情况下都清掉。
        mask &= !crate::keysym::CONTROL_MASK;
        if !down {
            // 抬键瞬间宿主队列状态可能已清，补回 shift 位保证 RELEASE 语义完整
            mask |= crate::keysym::SHIFT_MASK;
        }
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shift_combo_marker() {
        // 单测在同一线程跑，测试之间必须清干净，避免互相污染。
        clear_shift_combo();
        assert!(!shift_was_modifier(), "初始不应有组合标记");
        mark_shift_combo();
        assert!(shift_was_modifier(), "Shift+其它键按下后应标记为组合");
        clear_shift_combo();
        assert!(!shift_was_modifier(), "Shift 抬起处理后应清除，不影响下一次单按");
    }

    #[test]
    fn track_and_tracked() {
        clear(MOD_CTRL);
        track_modifier(0x11, true);
        assert!(tracked(MOD_CTRL));
        assert!(tracked_raw(MOD_CTRL));
        track_modifier(0x11, false);
        assert!(!tracked(MOD_CTRL));
        assert!(!tracked_raw(MOD_CTRL));
    }

    #[test]
    fn per_key_independent_timestamps() {
        clear(MOD_CTRL);
        clear(MOD_SHIFT);
        track_modifier(0x11, true);
        track_modifier(0x10, true);
        track_modifier(0x10, false); // Shift 抬起不该影响 Ctrl
        assert!(tracked(MOD_CTRL));
        assert!(!tracked(MOD_SHIFT));
        clear(MOD_CTRL);
        clear(MOD_SHIFT);
    }

    #[test]
    fn stale_modifier_rejected() {
        clear(MOD_CTRL);
        track_modifier(0x11, true);
        // 人为把时间戳推到超时之前
        CTRL_AT.with(|c| c.set(Some(Instant::now() - std::time::Duration::from_millis(MOD_FRESH_MS as u64 + 100))));
        assert!(!tracked(MOD_CTRL), "陈旧残留必须被拒绝");
        assert!(tracked_raw(MOD_CTRL), "原始位仍在（供诊断）");
        clear(MOD_CTRL);
    }
}
