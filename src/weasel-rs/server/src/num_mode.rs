//! `\` 大写数字模式：C++ `RimeWithWeasel.cpp` 第 636–730 行的等价移植。
//!
//! 关键口径（1.0.0 实机 A/B 定案）：
//! * 数字键在本层就被吃掉，**不进 Rime**；schema 的 key_binder 绑定
//!   （`semicolon→send 2`）在数字模式里无效。
//! * 标点选候选 `;`→2 / `'`→3 / `,`→4，走 forced_commit。
//! * `.` `/` 保持原义（第 5/6 候选不存在），落到「其它键退出」。

use crate::digits::num_candidates;
use crate::keys::{KeyEvent, KEY_BACKSPACE, KEY_ESC, KEY_RETURN, KEY_SPACE};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NumOutcome {
    /// 本模式不认领，交给后面的正常链路（引擎/热键等）。
    PassThrough,
    /// 刚进入数字模式：调用方应清掉 Rime composition 并刷新 UI。
    Enter,
    /// 已吞掉按键（数字累积 / 退格 / Esc），调用方刷新 UI 即可。
    Consumed,
    /// 选候选上屏，调用方把文本写入 forced_commit 并刷新 UI。
    Commit(String),
    /// `\` 后紧跟字母：由大写数字切到以形查音。
    /// 调用方应激活 zhuyin 并让当前字母继续进引擎形成 preedit。
    /// （用户 12-07 定案：`\` 跟数字→大写，跟字母→以形查音。）
    ZhuyinAfterBackslash,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NumMode {
    pub active: bool,
    pub buf: String,
}

impl NumMode {
    pub fn reset(&mut self) {
        self.active = false;
        self.buf.clear();
    }

    pub fn candidates(&self) -> Vec<String> {
        num_candidates(&self.buf)
    }

    /// `highlight` 是当前显示的高亮序号（C++ `m_display_highlight[session_id]`）。
    pub fn process(&mut self, key: KeyEvent, highlight: usize) -> NumOutcome {
        if key.is_release() {
            return NumOutcome::PassThrough;
        }

        if !self.active {
            // fix31：Ctrl+\ 是 GB2312 字符集切换热键（schema key_binder 绑定），
            // 不能当「`\` 大写数字引导」吃掉——否则服务端会先清组合并返回 Handled，
            // 引擎 key_binder 收不到这个键，Ctrl+\ 第一次只清组合、之后再按也只
            // 命中数字模式，表现为「反斜杠热键时灵时不灵」。
            let ctrl_only = (key.mask & (crate::keys::CONTROL_MASK | crate::keys::ALT_MASK | crate::keys::SHIFT_MASK))
                == crate::keys::CONTROL_MASK;
            if key.is_num_hotkey() && !ctrl_only {
                self.active = true;
                self.buf.clear();
                return NumOutcome::Enter;
            }
            return NumOutcome::PassThrough;
        }

        let kc = key.keycode;
        if key.is_digit() {
            if self.buf.len() < 12 {
                self.buf.push(kc as u8 as char);
            }
            return NumOutcome::Consumed;
        }

        if kc == KEY_BACKSPACE {
            self.buf.pop();
            if self.buf.is_empty() {
                self.reset();
            }
            return NumOutcome::Consumed;
        }

        if kc == KEY_ESC {
            self.reset();
            return NumOutcome::Consumed;
        }

        if kc == KEY_SPACE || kc == KEY_RETURN {
            let text = self.candidates().get(highlight).cloned();
            self.reset();
            return match text {
                Some(t) => NumOutcome::Commit(t),
                None => NumOutcome::Consumed,
            };
        }

        // `;` / `'` / `,` 按显示位置选候选（1-based 的第 2/3/4 个）。
        let display_idx = match kc {
            x if x == b';' as u32 => Some(1usize),
            x if x == b'\'' as u32 => Some(2usize),
            x if x == b',' as u32 => Some(3usize),
            _ => None,
        };
        if let Some(idx) = display_idx {
            if let Some(text) = self.candidates().get(idx).cloned() {
                self.reset();
                return NumOutcome::Commit(text);
            }
            // 候选不存在时 C++ 会落到「其它键退出」并放行该键。
            self.reset();
            return NumOutcome::PassThrough;
        }

        // `\` + 字母：切到以形查音。当前字母本身要继续进引擎形成 preedit，
        // 因此这里只做模式切换信号，不吞键（由 session.rs 激活 zhuyin 后 PassToEngine）。
        if matches!(key.ascii(), Some(b'a'..=b'z' | b'A'..=b'Z')) {
            self.reset();
            return NumOutcome::ZhuyinAfterBackslash;
        }

        // 其它键（标点/小数点/斜杠）：退出数字模式，交给正常链路。
        self.reset();
        NumOutcome::PassThrough
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(mode: &mut NumMode, keys: &[u32]) {
        for &kc in keys {
            let _ = mode.process(KeyEvent::press(kc), 0);
        }
    }

    #[test]
    fn enters_on_backslash_variants_only_on_press() {
        let mut mode = NumMode::default();
        assert_eq!(mode.process(KeyEvent::press(0x5C), 0), NumOutcome::Enter);
        assert!(mode.active);
        let mut mode = NumMode::default();
        assert_eq!(mode.process(KeyEvent::press(0xDC), 0), NumOutcome::Enter);
        let mut mode = NumMode::default();
        assert_eq!(
            mode.process(KeyEvent::release(0x5C), 0),
            NumOutcome::PassThrough
        );
        assert!(!mode.active);
    }

    /// fix31：Ctrl+\ 是 GB2312 切换热键，不能被当成「`\` 大写数字」引导键吃掉；
    /// 纯 `\`（无 Ctrl）仍照常进入数字模式。
    #[test]
    fn ctrl_backslash_is_not_num_hotkey() {
        let ctrl = crate::keys::CONTROL_MASK;
        let mut mode = NumMode::default();
        assert_eq!(
            mode.process(KeyEvent::new(0x5C, ctrl), 0),
            NumOutcome::PassThrough
        );
        assert!(!mode.active, "Ctrl+\\ 不得进入大写数字模式");
        assert_eq!(
            mode.process(KeyEvent::new(0x5C, 0), 0),
            NumOutcome::Enter
        );
        assert!(mode.active);
    }

    #[test]
    fn digits_are_eaten_and_do_not_reach_engine() {
        let mut mode = NumMode::default();
        feed(&mut mode, &[0x5C, b'1' as u32, b'2' as u32]);
        assert_eq!(mode.buf, "12");
        for kc in [b'1' as u32, b'2' as u32, b'3' as u32] {
            assert_eq!(
                NumMode::default().process(KeyEvent::press(kc), 0),
                NumOutcome::PassThrough
            );
        }
    }

    #[test]
    fn bound_limit_is_12_digits() {
        let mut mode = NumMode::default();
        feed(&mut mode, &[0x5C]);
        for _ in 0..20 {
            let _ = mode.process(KeyEvent::press(b'9' as u32), 0);
        }
        assert_eq!(mode.buf.len(), 12);
    }

    /// 用户 12-07 定案：`\` 后跟数字仍走大写数字，跟字母切到以形查音。
    #[test]
    fn backslash_digit_stays_num_letter_switches_zhuyin() {
        // 数字：仍在数字模式内累积，被吃掉。
        let mut mode = NumMode::default();
        assert_eq!(mode.process(KeyEvent::press(0x5C), 0), NumOutcome::Enter);
        assert_eq!(
            mode.process(KeyEvent::press(b'1' as u32), 0),
            NumOutcome::Consumed
        );
        assert!(mode.active);
        assert_eq!(mode.buf, "1");

        // 小写字母：切以形查音，数字模式复位。
        let mut mode = NumMode::default();
        assert_eq!(mode.process(KeyEvent::press(0x5C), 0), NumOutcome::Enter);
        assert_eq!(
            mode.process(KeyEvent::press(b'n' as u32), 0),
            NumOutcome::ZhuyinAfterBackslash
        );
        assert!(!mode.active);
        assert!(mode.buf.is_empty());

        // 大写字母（Shift+字母）同样触发。
        let mut mode = NumMode::default();
        assert_eq!(mode.process(KeyEvent::press(0xDC), 0), NumOutcome::Enter);
        assert_eq!(
            mode.process(KeyEvent::press(b'N' as u32), 0),
            NumOutcome::ZhuyinAfterBackslash
        );
        assert!(!mode.active);

        // 数字后接字母：也切以形查音（丢弃数字缓冲）。
        let mut mode = NumMode::default();
        feed(&mut mode, &[0x5C, b'1' as u32, b'2' as u32]);
        assert_eq!(
            mode.process(KeyEvent::press(b'a' as u32), 0),
            NumOutcome::ZhuyinAfterBackslash
        );
        assert!(!mode.active);
        assert!(mode.buf.is_empty());
    }

    #[test]
    fn non_letter_non_digit_after_backslash_passes_through() {
        for kc in [b';' as u32, b'.' as u32, b'/' as u32, KEY_SPACE] {
            let mut mode = NumMode::default();
            feed(&mut mode, &[0x5C]);
            // 标点/小数点在数字模式下有自己的选候选语义，这里只确认不会
            // 误触发以形查音（要么 Commit，要么 PassThrough，都不是切模式信号）。
            let out = mode.process(KeyEvent::press(kc), 0);
            assert_ne!(out, NumOutcome::ZhuyinAfterBackslash, "kc=0x{kc:x}");
        }
    }
}
