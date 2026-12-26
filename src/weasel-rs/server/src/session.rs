//! 会话级按键裁决：把 C++ `ProcessKeyEvent()` 里「引擎之前」的分支集中成
//! 一个可单测的纯函数。R1 范围（与 1.0.0 行为等价）：
//!
//! 1. `~` 以形查音
//! 2. `\` 大写数字（含 `;` `'` `,` 选候选）
//! 3. F4 / Ctrl+Shift+M 方案切换
//!
//! 范围外（仍留在 C++，后续阶段迁移）：位置化选候选、TempKey 修饰键重排、
//! 加词、内联 preedit、候选页翻页、候选窗 UI 更新、Ctrl+/ 反查字根键盘。

use crate::keys::{KeyEvent, KEY_TILDE_CHAR};
use crate::num_mode::{NumMode, NumOutcome};
use crate::zhuyin_mode::{ZhuyinMode, ZhuyinOutcome};

#[derive(Clone, Copy, Debug, Default)]
pub struct KeyContext {
    /// Rime composition 是否为空（`~` + 空格上屏 `~` 的判据）。
    pub composition_empty: bool,
    /// 当前显示高亮序号，对应 C++ `m_display_highlight[session_id]`。
    pub highlight: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// 交给 Rime 引擎及后续处理器。
    PassToEngine,
    /// 本层认领。`forced_commit` 对应 C++ `m_forced_commit`。
    Handled {
        clear_composition: bool,
        refresh_ui: bool,
        forced_commit: Option<String>,
        switch_schema: bool,
    },
}

#[derive(Clone, Debug, Default)]
pub struct SessionState {
    pub num: NumMode,
    pub zhuyin: ZhuyinMode,
    pub forced_commit: Option<String>,
}

impl SessionState {
    pub fn new(zhuyin_hotkey: u32) -> Self {
        Self {
            num: NumMode::default(),
            zhuyin: ZhuyinMode::new(zhuyin_hotkey),
            forced_commit: None,
        }
    }

    pub fn take_forced_commit(&mut self) -> Option<String> {
        self.forced_commit.take()
    }

    pub fn process_key(&mut self, key: KeyEvent, ctx: KeyContext) -> Decision {
        // C++ 顺序：`~` 块在 `\` 块之前。
        match self.zhuyin.process(key, ctx.composition_empty) {
            ZhuyinOutcome::Enter => {
                return Decision::Handled {
                    clear_composition: true,
                    refresh_ui: true,
                    forced_commit: None,
                    switch_schema: false,
                }
            }
            ZhuyinOutcome::CommitTilde => {
                self.forced_commit = Some("~".to_string());
                return Decision::Handled {
                    clear_composition: false,
                    refresh_ui: true,
                    forced_commit: Some("~".to_string()),
                    switch_schema: false,
                };
            }
            ZhuyinOutcome::Consumed => {
                return Decision::Handled {
                    clear_composition: false,
                    refresh_ui: true,
                    forced_commit: None,
                    switch_schema: false,
                }
            }
            ZhuyinOutcome::PassThrough => {}
        }

        match self.num.process(key, ctx.highlight) {
            NumOutcome::Enter => {
                return Decision::Handled {
                    clear_composition: true,
                    refresh_ui: true,
                    forced_commit: None,
                    switch_schema: false,
                }
            }
            NumOutcome::Consumed => {
                return Decision::Handled {
                    clear_composition: false,
                    refresh_ui: true,
                    forced_commit: None,
                    switch_schema: false,
                }
            }
            NumOutcome::Commit(text) => {
                self.forced_commit = Some(text.clone());
                return Decision::Handled {
                    clear_composition: false,
                    refresh_ui: true,
                    forced_commit: Some(text),
                    switch_schema: false,
                };
            }
            NumOutcome::ZhuyinAfterBackslash => {
                // `\` + 字母：从大写数字切到以形查音。
                // 当前字母不吞，继续进引擎形成 preedit；virtual_candidates
                // 只需 zhuyin.active=true 即会用这串字母调 rime_zhuyin_lookup。
                self.num.reset();
                self.zhuyin.active = true;
                return Decision::PassToEngine;
            }
            NumOutcome::PassThrough => {}
        }

        if key.is_schema_switch() {
            return Decision::Handled {
                clear_composition: false,
                refresh_ui: true,
                forced_commit: None,
                switch_schema: true,
            };
        }

        Decision::PassToEngine
    }
}

/// 默认热键与 C++ `ZhuyinHotkey()` 默认值一致。
pub fn default_session() -> SessionState {
    SessionState::new(KEY_TILDE_CHAR)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{F4, CONTROL_MASK, SHIFT_MASK};

    fn commit_of(d: Decision) -> Option<String> {
        match d {
            Decision::Handled { forced_commit, .. } => forced_commit,
            Decision::PassToEngine => None,
        }
    }

    #[test]
    fn ordinary_letter_passes_to_engine() {
        let mut s = default_session();
        assert_eq!(
            s.process_key(KeyEvent::press(b'a' as u32), KeyContext::default()),
            Decision::PassToEngine
        );
    }

    #[test]
    fn schema_switch_is_decided_server_side() {
        let mut s = default_session();
        let d = s.process_key(KeyEvent::press(F4), KeyContext::default());
        assert_eq!(
            d,
            Decision::Handled {
                clear_composition: false,
                refresh_ui: true,
                forced_commit: None,
                switch_schema: true
            }
        );
        let mut s = default_session();
        let d = s.process_key(
            KeyEvent::new(b'M' as u32, CONTROL_MASK | SHIFT_MASK),
            KeyContext::default(),
        );
        assert_eq!(
            d,
            Decision::Handled {
                clear_composition: false,
                refresh_ui: true,
                forced_commit: None,
                switch_schema: true
            }
        );
    }

    #[test]
    fn forced_commit_is_takeable_once() {
        let mut s = default_session();
        let _ = s.process_key(KeyEvent::press(0x5C), KeyContext::default());
        let _ = s.process_key(KeyEvent::press(b'1' as u32), KeyContext::default());
        let d = s.process_key(KeyEvent::press(b';' as u32), KeyContext::default());
        assert_eq!(commit_of(d).as_deref(), Some("壹元整"));
        assert_eq!(s.take_forced_commit().as_deref(), Some("壹元整"));
        assert_eq!(s.take_forced_commit(), None);
    }

    /// `\` + 字母：激活以形查音，当前字母继续进引擎形成 preedit；
    /// 后续编码字母维持 active，非编码键结束。
    #[test]
    fn backslash_letter_enters_zhuyin_and_letter_goes_to_engine() {
        let mut s = default_session();
        assert!(!s.zhuyin.active);
        // `\` 进入数字模式。
        assert_eq!(
            s.process_key(KeyEvent::press(0x5C), KeyContext::default()),
            Decision::Handled { clear_composition: true, refresh_ui: true, forced_commit: None, switch_schema: false }
        );
        assert!(s.num.active);
        // `\` + n：切以形查音，n 放行到引擎。
        assert_eq!(
            s.process_key(KeyEvent::press(b'n' as u32), KeyContext::default()),
            Decision::PassToEngine
        );
        assert!(s.zhuyin.active, "以形查音必须已激活");
        assert!(!s.num.active, "数字模式必须已退出");
        // 后续编码字母保持 active 并进引擎。
        for c in [b'i', b'h', b'a', b'o'] {
            assert_eq!(
                s.process_key(KeyEvent::press(c as u32), KeyContext::default()),
                Decision::PassToEngine
            );
            assert!(s.zhuyin.active, "编码字母 {c} 后仍应在以形查音态");
        }
        // 非编码键结束以形查音。
        let _ = s.process_key(KeyEvent::press(b'1' as u32), KeyContext::default());
        assert!(!s.zhuyin.active);
    }

    /// `\` + 数字仍是大写数字，不得切到以形查音。
    #[test]
    fn backslash_digit_never_enters_zhuyin() {
        let mut s = default_session();
        let _ = s.process_key(KeyEvent::press(0x5C), KeyContext::default());
        let d = s.process_key(KeyEvent::press(b'8' as u32), KeyContext::default());
        assert_eq!(
            d,
            Decision::Handled { clear_composition: false, refresh_ui: true, forced_commit: None, switch_schema: false }
        );
        assert!(!s.zhuyin.active);
        assert!(s.num.active);
        assert_eq!(s.num.buf, "8");
    }
}
