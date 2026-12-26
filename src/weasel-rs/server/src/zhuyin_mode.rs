//! `~` 以形查音模式：C++ `RimeWithWeasel.cpp` 第 572–634 行的等价移植。
//!
//! 抬键必须放行（否则按下刚置的标记会被同一颗键的抬起清掉，
//! 实测 122 ms 后就「装了没反应」）。

use crate::keys::{KeyEvent, KEY_BACKSPACE, KEY_RETURN, KEY_SPACE};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZhuyinOutcome {
    PassThrough,
    /// 刚进入以形查音：调用方清 composition 并吞键。
    Enter,
    /// 空组合时空格/回车：把 `~` 当普通字符上屏。
    CommitTilde,
    /// 吞键，但不上屏。
    Consumed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZhuyinMode {
    pub active: bool,
    pub hotkey: u32,
}

impl ZhuyinMode {
    pub fn new(hotkey: u32) -> Self {
        Self {
            active: false,
            hotkey,
        }
    }

    fn is_code(key: &KeyEvent) -> bool {
        matches!(key.ascii(), Some(b'a'..=b'z' | b'A'..=b'Z'))
            || key.keycode == KEY_BACKSPACE
    }

    /// `composition_empty` 由调用方从 Rime context 取；影子内核不依赖引擎。
    pub fn process(&mut self, key: KeyEvent, composition_empty: bool) -> ZhuyinOutcome {
        if key.is_release() {
            return ZhuyinOutcome::PassThrough;
        }

        if key.is_zhuyin_hotkey(self.hotkey) {
            self.active = true;
            return ZhuyinOutcome::Enter;
        }

        if !self.active {
            return ZhuyinOutcome::PassThrough;
        }

        if (key.keycode == KEY_SPACE || key.keycode == KEY_RETURN) && composition_empty {
            self.active = false;
            return ZhuyinOutcome::CommitTilde;
        }

        // 任何非编码键结束这一段，但该键本身仍交给后面正常处理。
        if !Self::is_code(&key) {
            self.active = false;
        }
        ZhuyinOutcome::PassThrough
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::KEY_TILDE_CHAR;

    #[test]
    fn hotkey_enter_and_release_is_ignored() {
        let mut mode = ZhuyinMode::new(KEY_TILDE_CHAR);
        assert_eq!(
            mode.process(KeyEvent::release(0x7E), true),
            ZhuyinOutcome::PassThrough
        );
        assert_eq!(
            mode.process(KeyEvent::press(0x7E), true),
            ZhuyinOutcome::Enter
        );
        assert!(mode.active);
        // C++ 认为 0xC0 也是同一个热键；但只认按下。
        let mut mode = ZhuyinMode::new(KEY_TILDE_CHAR);
        assert_eq!(
            mode.process(KeyEvent::press(0xC0), true),
            ZhuyinOutcome::Enter
        );
    }

    #[test]
    fn code_keys_keep_mode_non_code_keys_exit() {
        let mut mode = ZhuyinMode::new(KEY_TILDE_CHAR);
        let _ = mode.process(KeyEvent::press(0x7E), true);
        assert_eq!(
            mode.process(KeyEvent::press(b'k' as u32), true),
            ZhuyinOutcome::PassThrough
        );
        assert!(mode.active);
        assert_eq!(
            mode.process(KeyEvent::press(b'1' as u32), true),
            ZhuyinOutcome::PassThrough
        );
        assert!(!mode.active);
    }

    #[test]
    fn empty_composition_space_commits_tilde() {
        let mut mode = ZhuyinMode::new(KEY_TILDE_CHAR);
        let _ = mode.process(KeyEvent::press(0x7E), true);
        assert_eq!(
            mode.process(KeyEvent::press(KEY_SPACE), true),
            ZhuyinOutcome::CommitTilde
        );
        assert!(!mode.active);

        let mut mode = ZhuyinMode::new(KEY_TILDE_CHAR);
        let _ = mode.process(KeyEvent::press(0x7E), false);
        assert_eq!(
            mode.process(KeyEvent::press(KEY_SPACE), false),
            ZhuyinOutcome::PassThrough
        );
    }
}
