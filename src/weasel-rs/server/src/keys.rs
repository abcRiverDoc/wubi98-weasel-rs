//! 服务端 KeyEvent 常量与判定。
//!
//! 与 C++ `src/weasel/include/KeyEvent.h` 逐项对齐（ibus 兼容的 16 位 mask）：
//! 前端把 `keycode:16 | mask:16` 打包成一个 DWORD 送进 IPC，本 crate 只收
//! 解包后的两个字段，便于纯单元测试（不依赖 Windows）。

/// 抬键标志。C++ `ibus::RELEASE_MASK = 1 << 14`。
pub const RELEASE_MASK: u32 = 1 << 14;
pub const SHIFT_MASK: u32 = 1 << 0;
pub const LOCK_MASK: u32 = 1 << 1;
pub const CONTROL_MASK: u32 = 1 << 2;
pub const ALT_MASK: u32 = 1 << 3;

/// C++ `ibus::F4` 是 X11 keysym 值，不是 VK（前端 keysym.rs 用同一套）。
pub const F4: u32 = 0xFFC1;

pub const KEY_BACKSPACE: u32 = 0x08;
pub const KEY_RETURN: u32 = 0x0D;
pub const KEY_ESC: u32 = 0x1B;
pub const KEY_SPACE: u32 = 0x20;
/// `~` 的两种来源：字符码与 VK_OEM_3。
pub const KEY_TILDE_CHAR: u32 = 0x7E;
pub const KEY_OEM_3: u32 = 0xC0;
/// `\` 的两种来源：字符码与 VK_OEM_5。
pub const KEY_BACKSLASH_CHAR: u32 = 0x5C;
pub const KEY_OEM_5: u32 = 0xDC;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    pub keycode: u32,
    pub mask: u32,
}

impl KeyEvent {
    pub fn new(keycode: u32, mask: u32) -> Self {
        Self { keycode, mask }
    }

    pub fn press(keycode: u32) -> Self {
        Self::new(keycode, 0)
    }

    pub fn release(keycode: u32) -> Self {
        Self::new(keycode, RELEASE_MASK)
    }

    pub fn is_release(&self) -> bool {
        self.mask & RELEASE_MASK != 0
    }

    /// C++ 里 keycode 对普通按键就是字符码；数字/ASCII 判定统一走这里。
    pub fn ascii(&self) -> Option<u8> {
        if self.keycode <= 0x7F {
            Some(self.keycode as u8)
        } else {
            None
        }
    }

    pub fn is_digit(&self) -> bool {
        matches!(self.ascii(), Some(b'0'..=b'9'))
    }

    /// `~` 以形查音热键：默认认 0x7E / 0xC0，与 C++ `ZhuyinHotkey()` 默认一致。
    pub fn is_zhuyin_hotkey(&self, configured: u32) -> bool {
        if configured == KEY_TILDE_CHAR {
            self.keycode == KEY_TILDE_CHAR || self.keycode == KEY_OEM_3
        } else {
            self.keycode == configured
        }
    }

    /// `\` 大写数字引导：字符码 0x5C 或 VK_OEM_5(0xDC)。
    pub fn is_num_hotkey(&self) -> bool {
        self.keycode == KEY_BACKSLASH_CHAR || self.keycode == KEY_OEM_5
    }

    /// 方案切换：F4（无修饰）或 Ctrl+Shift+M（无 Alt）。
    pub fn is_schema_switch(&self) -> bool {
        if self.is_release() {
            return false;
        }
        let hit_f4 = self.keycode == F4
            && (self.mask & (CONTROL_MASK | SHIFT_MASK | ALT_MASK)) == 0;
        let hit_ctrl_shift_m = matches!(self.ascii(), Some(b'm' | b'M'))
            && (self.mask & CONTROL_MASK != 0)
            && (self.mask & SHIFT_MASK != 0)
            && (self.mask & ALT_MASK == 0);
        hit_f4 || hit_ctrl_shift_m
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_mask_is_bit_14() {
        assert_eq!(RELEASE_MASK, 1 << 14);
        assert!(KeyEvent::release(b'A' as u32).is_release());
        assert!(!KeyEvent::press(b'A' as u32).is_release());
    }

    #[test]
    fn hotkeys_accept_both_keysym_sources() {
        assert!(KeyEvent::press(0x7E).is_zhuyin_hotkey(0x7E));
        assert!(KeyEvent::press(0xC0).is_zhuyin_hotkey(0x7E));
        assert!(!KeyEvent::press(0xC0).is_zhuyin_hotkey(b'u' as u32));
        assert!(KeyEvent::press(0x5C).is_num_hotkey());
        assert!(KeyEvent::press(0xDC).is_num_hotkey());
    }

    #[test]
    fn schema_switch_matches_cpp_rule() {
        assert!(KeyEvent::press(F4).is_schema_switch());
        assert!(!KeyEvent::new(F4, CONTROL_MASK).is_schema_switch());
        assert!(KeyEvent::new(b'M' as u32, CONTROL_MASK | SHIFT_MASK).is_schema_switch());
        assert!(!KeyEvent::new(b'M' as u32, CONTROL_MASK | SHIFT_MASK | ALT_MASK).is_schema_switch());
        assert!(!KeyEvent::new(b'M' as u32, SHIFT_MASK).is_schema_switch());
    }
}
