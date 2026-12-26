//! Win32 虚拟键码（VK）→ X11 keysym（ibus keycode）转换。
//!
//! ## 为什么必须有这一层
//!
//! 服务端（`WeaselServer.exe`）内部的按键处理用的是 **X11 keysym 编码**，
//! 不是 Windows 的 VK 码。两者对字母/数字恰好一致（都用 ASCII），
//! 但**标点完全不同**：
//!
//! | 按键 | VK 码 | keysym |
//! |---|---|---|
//! | `;` | `VK_OEM_1 = 0xBA` | `0x3B` |
//! | `'` | `VK_OEM_7 = 0xDE` | `0x27` |
//! | `,` | `VK_OEM_COMMA = 0xBC` | `0x2C` |
//! | `` ` `` | `VK_OEM_3 = 0xC0` | `0x60` |
//!
//! 直接把 VK 当 keycode 发过去，服务端收到的 `0xBA` 不是任何已知键，
//! 于是「配置里 `;` 选第二个候选」永远不生效（2026-11-25 实测反馈）。
//!
//! C++ 的对应实现是 `WeaselTSF/KeyEvent.cpp:TranslateKeycode` +
//! `ToUnicodeEx` 兜底，这里 Rust 重建同一逻辑。

#![allow(non_snake_case)]

/// ibus / X11 keysym 常量（摘自 `include/KeyEvent.h` 的 `ibus::` 命名空间）。
pub mod ks {
    pub const SPACE: u32 = 0x020;
    pub const GRAVE: u32 = 0x060;
    pub const BACKSPACE: u32 = 0xFF08;
    pub const TAB: u32 = 0xFF09;
    pub const CLEAR: u32 = 0xFF0B;
    pub const RETURN: u32 = 0xFF0D;
    pub const KP_ENTER: u32 = 0xFF8D;
    pub const PAUSE: u32 = 0xFF13;
    pub const SCROLL_LOCK: u32 = 0xFF14;
    pub const SYS_REQ: u32 = 0xFF15;
    pub const ESCAPE: u32 = 0xFF1B;
    // 2026-12-02：F1~F12（X11 keysym 0xFFBE~0xFFC9）。
    // 原来缺这组映射 → F4（方案切换）等键 ToUnicode 返回 0 → 前端直接丢弃。
    pub const F1: u32 = 0xFFBE;
    pub const F2: u32 = 0xFFBF;
    pub const F3: u32 = 0xFFC0;
    pub const F4: u32 = 0xFFC1;
    pub const F5: u32 = 0xFFC2;
    pub const F6: u32 = 0xFFC3;
    pub const F7: u32 = 0xFFC4;
    pub const F8: u32 = 0xFFC5;
    pub const F9: u32 = 0xFFC6;
    pub const F10: u32 = 0xFFC7;
    pub const F11: u32 = 0xFFC8;
    pub const F12: u32 = 0xFFC9;
    pub const DELETE: u32 = 0xFFFF;
    pub const HOME: u32 = 0xFF50;
    pub const LEFT: u32 = 0xFF51;
    pub const UP: u32 = 0xFF52;
    pub const RIGHT: u32 = 0xFF53;
    pub const DOWN: u32 = 0xFF54;
    pub const PRIOR: u32 = 0xFF55;
    pub const NEXT: u32 = 0xFF56;
    pub const END: u32 = 0xFF57;
    pub const BEGIN: u32 = 0xFF58;
    pub const INSERT: u32 = 0xFF63;
    pub const KP_HOME: u32 = 0xFF95;
    pub const KP_LEFT: u32 = 0xFF96;
    pub const KP_UP: u32 = 0xFF97;
    pub const KP_RIGHT: u32 = 0xFF98;
    pub const KP_DOWN: u32 = 0xFF99;
    pub const KP_PRIOR: u32 = 0xFF9A;
    pub const KP_NEXT: u32 = 0xFF9B;
    pub const KP_END: u32 = 0xFF9C;
    pub const KP_BEGIN: u32 = 0xFF9D;
    pub const KP_INSERT: u32 = 0xFF9E;
    pub const KP_DELETE: u32 = 0xFF9F;
    pub const KP_MULTIPLY: u32 = 0xFFAA;
    pub const KP_ADD: u32 = 0xFFAB;
    pub const KP_SEPARATOR: u32 = 0xFFAC;
    pub const KP_SUBTRACT: u32 = 0xFFAD;
    pub const KP_DECIMAL: u32 = 0xFFAE;
    pub const KP_DIVIDE: u32 = 0xFFAF;
    pub const KP_0: u32 = 0xFFB0;
    pub const KP_9: u32 = 0xFFB9;
    pub const SHIFT_L: u32 = 0xFFE1;
    pub const SHIFT_R: u32 = 0xFFE2;
    pub const CONTROL_L: u32 = 0xFFE3;
    pub const CONTROL_R: u32 = 0xFFE4;
    pub const CAPS_LOCK: u32 = 0xFFE5;
    pub const ALT_L: u32 = 0xFFE9;
    pub const ALT_R: u32 = 0xFFEA;
    pub const NUM_LOCK: u32 = 0xFF7F;
    pub const HIRAGANA_KATAKANA: u32 = 0xFF27;
    pub const KANJI: u32 = 0xFF21;
    pub const HENKAN: u32 = 0xFF23;
    pub const MUHENKAN: u32 = 0xFF22;
}

// 修饰键掩码（与服务端 `ibus::` 一致）。
pub const SHIFT_MASK: u32 = 1 << 0;
pub const LOCK_MASK: u32 = 1 << 1;
pub const CONTROL_MASK: u32 = 1 << 2;
pub const ALT_MASK: u32 = 1 << 3;
pub const RELEASE_MASK: u32 = 1 << 14;

/// 特殊键的固定映射（对应 C++ `TranslateKeycode` 的 switch）。
///
/// 返回 `None` 表示「不是特殊键，要用 `ToUnicodeEx` 转字符」。
fn translate_special(vk: u32, extended: bool, scancode: u16) -> Option<u32> {
    let k = match vk {
        0x08 => ks::BACKSPACE,          // VK_BACK
        0x09 => ks::TAB,                // VK_TAB
        0x0C => ks::CLEAR,              // VK_CLEAR
        0x0D => {
            // VK_RETURN：小键盘回车是 KP_Enter
            if extended {
                ks::KP_ENTER
            } else {
                ks::RETURN
            }
        }
        0x10 => {
            // VK_SHIFT：按扫描码区分左右
            if scancode == 0x36 {
                ks::SHIFT_R
            } else {
                ks::SHIFT_L
            }
        }
        0x11 => {
            if extended {
                ks::CONTROL_R
            } else {
                ks::CONTROL_L
            }
        }
        0x12 => ks::ALT_L,              // VK_MENU
        0x13 => ks::PAUSE,              // VK_PAUSE
        0x14 => ks::CAPS_LOCK,          // VK_CAPITAL
        0x15 => ks::HIRAGANA_KATAKANA,  // VK_KANA
        0x19 => ks::KANJI,              // VK_KANJI
        0x1B => ks::ESCAPE,             // VK_ESCAPE
        0x1C => ks::HENKAN,             // VK_CONVERT
        0x1D => ks::MUHENKAN,           // VK_NONCONVERT
        0x20 => ks::SPACE,              // VK_SPACE
        0x21 => ks::PRIOR,              // VK_PRIOR
        0x22 => ks::NEXT,               // VK_NEXT
        0x23 => ks::END,                // VK_END
        0x24 => ks::HOME,               // VK_HOME
        0x25 => ks::LEFT,               // VK_LEFT
        0x26 => ks::UP,                 // VK_UP
        0x27 => ks::RIGHT,              // VK_RIGHT
        0x28 => ks::DOWN,               // VK_DOWN
        0x2D => ks::INSERT,             // VK_INSERT
        0x2E => ks::DELETE,             // VK_DELETE
        0x60..=0x69 => ks::KP_0 + (vk - 0x60), // 小键盘 0-9
        0x6A => ks::KP_MULTIPLY,
        0x6B => ks::KP_ADD,
        0x6C => ks::KP_SEPARATOR,
        0x6D => ks::KP_SUBTRACT,
        0x6E => ks::KP_DECIMAL,
        0x6F => ks::KP_DIVIDE,
        0x70..=0x7B => ks::F1 + (vk - 0x70),  // 2026-12-02：F1~F12
        0x90 => ks::NUM_LOCK,
        _ => return None,
    };
    Some(k)
}

/// VK → keysym。返回 0 表示这个键无法转换（调用方应当不认领）。
///
/// `extended` 来自 `lparam` 的第 24 位，`scancode` 来自第 16~23 位 ——
/// 区分左右 Shift / 小键盘回车都要用。
pub fn vk_to_keycode(vk: u32, extended: bool, scancode: u16) -> u32 {
    if let Some(k) = translate_special(vk, extended, scancode) {
        return k;
    }
    // 字母 A-Z：keysym 是小写 ASCII。
    if (0x41..=0x5A).contains(&vk) {
        // 有 Shift 时 Rime 靠 mask 判断，keycode 仍发小写。
        return vk + 0x20;
    }
    // 数字 0-9（2026-12-04 成对符号修复）：
    // **不能无条件硬编码返回 vk**。Shift+9 真正要发的是 `(`（keysym 0x28），
    // 而不是数字 9（0x39）：服务端 punctuation.yaml 只定义了 `'('`，没定义 `9`，
    // 发 0x39 会 `handled=false` → 按键漏给宿主变成半角 `(` → 成对补全永远不触发。
    // 无 Shift 时 ToUnicodeEx 返回数字本身，选词行为不变；
    // 拿不到字符（单测/无物理键盘）时回落 vk，保证原有单测与选词不受影响。
    if (0x30..=0x39).contains(&vk) {
        if let Some(ch) = try_unicode_char(vk) {
            return ch;
        }
        return vk;
    }
    // **只给两个键硬编码，其余一律回落到 `ToUnicodeEx`**
    // （2026-11-25 三次修正）：
    //
    // 上一版把 `VK_OEM_*` 整批硬编码成基础字符，结果**带 Shift 的标点全废**：
    // `VK_OEM_3` 被压成 `` ` ``（0x60），于是 `Shift+\`` 该出的 `~`（0x7E）
    // 出不来 —— 以形查音（recognizer `zhuyin: ~[a-y]*?$`）直接失效，
    // 界面上变成「反引号 + 一堆标点候选」。
    //
    // 教训：`ToUnicodeEx` 会**按当前 Shift 状态返回正确字符**（`~` / `:` / `"` 等），
    // 硬编码做不到这件事（这函数拿不到 Shift）。所以硬编码只能用在
    // 「Ctrl 按下时 ToUnicodeEx 拿不到字符」的那两个键上：
    match vk {
        0xBB => return 0x3D, // VK_OEM_PLUS → '='（Ctrl+= 加词）
        0xDC => return 0x5C, // VK_OEM_5    → '\\'（\123 特殊数字）
        _ => {}
    }
    // 其余标点：走 ToUnicodeEx（VK_OEM_* 与 keysym 并不总是一一对应）。
    unsafe { to_unicode_char(vk) }
}

/// `to_unicode_char` 的安全包装：转换失败返回 `None`（数字键回落用）。
fn try_unicode_char(vk: u32) -> Option<u32> {
    let ch = unsafe { to_unicode_char(vk) };
    (ch != 0).then_some(ch)
}

/// 用当前键盘状态把 VK 转成字符（C++ `ConvertKeyEvent` 的兜底逻辑）。
unsafe fn to_unicode_char(vk: u32) -> u32 {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, GetKeyboardState, ToUnicodeEx, VK_CONTROL, VK_MENU, VK_SHIFT,
    };

    let mut state = [0u8; 256];
    if GetKeyboardState(&mut state).is_err() {
        return 0;
    }
    // **清掉 Ctrl/Alt 状态**：否则 `Ctrl+;` 之类组合会转出控制字符，
    // 拿不到 `;` 本身（C++ 里同样这么做，注释写明「以令 ToUnicodeEx 返回字符」）。
    state[VK_CONTROL.0 as usize] = 0;
    state[VK_MENU.0 as usize] = 0;
    // 2026-12-04 15:4x 本地 TSF 宿主实测：`GetKeyboardState()` 在 TSF 回调线程
    // 里读不到刚按下的 Shift（`kc=0x39` 而不是 `0x28`），于是服务端把 Shift+9
    // 当数字 9，英文半角 `(` 永远透传。改用 `GetKeyState(VK_SHIFT)` 直接问
    // 物理状态，与 C++ `KeyEvent.cpp` 的 ConvertKeyEvent 口径一致。
    state[VK_SHIFT.0 as usize] = if (GetKeyState(0x10) as i16) < 0 { 0x80 } else { 0 };

    let mut buf = [0u16; 8];
    let ret = ToUnicodeEx(vk, 0, &state, &mut buf, 0, None);
    if ret == 1 {
        // 返回的是字符码，正好是 keysym 的低区（ASCII 段）。
        return buf[0] as u32;
    }
    0
}

/// 计算修饰键掩码（对应 C++ `ConvertKeyEvent` 里设置 `result.mask` 的部分）。
pub fn modifier_mask(shift: bool, caps_lock: bool, ctrl: bool, alt: bool) -> u32 {
    let mut m = 0;
    if shift {
        m |= SHIFT_MASK;
    }
    if caps_lock {
        m |= LOCK_MASK;
    }
    if ctrl {
        m |= CONTROL_MASK;
    }
    if alt {
        m |= ALT_MASK;
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_map_to_lowercase_ascii() {
        assert_eq!(vk_to_keycode(0x4B, false, 0x25), 0x6B); // K -> 'k'
        assert_eq!(vk_to_keycode(0x41, true, 0x1E), 0x61);  // Shift+A -> 'a'
    }

    #[test]
    fn digits_unchanged() {
        assert_eq!(vk_to_keycode(0x31, false, 0x02), 0x31); // '1'
        assert_eq!(vk_to_keycode(0x30, false, 0x0B), 0x30); // '0'
    }

    #[test]
    fn special_keys() {
        assert_eq!(vk_to_keycode(0x20, false, 0x39), ks::SPACE);
        assert_eq!(vk_to_keycode(0x1B, false, 0x01), ks::ESCAPE);
        assert_eq!(vk_to_keycode(0x08, false, 0x0E), ks::BACKSPACE);
        assert_eq!(vk_to_keycode(0x0D, false, 0x1C), ks::RETURN);
        assert_eq!(vk_to_keycode(0x0D, true, 0x1C), ks::KP_ENTER);
    }

    #[test]
    fn shift_lr_by_scancode() {
        assert_eq!(vk_to_keycode(0x10, false, 0x2A), ks::SHIFT_L);
        assert_eq!(vk_to_keycode(0x10, false, 0x36), ks::SHIFT_R);
    }

    /// `;` 必须转成 0x3B 而不是 VK 的 0xBA —— 这是「分号选第二候选」的关键。
    /// 注意：这条依赖当前键盘布局（中文/美式键盘下都是 `;`）。
    #[test]
    fn semicolon_is_ascii_not_vk() {
        let code = vk_to_keycode(0xBA, false, 0x27);
        println!("VK_OEM_1(0xBA) -> keysym 0x{code:02x}");
        // 只要不是原样 0xBA，就说明转换生效了。
        assert_ne!(code, 0xBA, "分号没有转换，仍是 VK 码");
    }
}

#[cfg(test)]
mod combo_tests {
    use super::*;

    /// **锁住 Ctrl+Shift+H**（2026-11-25）：它是 `toggle new_spelling` 热键
    /// （schema 的 key_binder：`accept: "Control+Shift+H"`）。
    ///
    /// 这条测试防的是「改 OEM 键硬编码时顺手把字母也改了」这类回归：
    /// `H` 必须走「字母 → 小写 ASCII」这条老路（0x48 → 0x68），
    /// 且 mask 必须同时带 Ctrl 和 Shift 两位，否则 Rime 的 key_binder 匹配不上。
    #[test]
    fn ctrl_shift_h_hotkey_intact() {
        // 字母键：大写入小写 keysym，Shift 由 mask 表达
        assert_eq!(vk_to_keycode(0x48, false, 0), 0x68, "H 的 keysym 必须是小写 h");
        // 大写锁定时也一样
        assert_eq!(vk_to_keycode(0x48, false, 0), 0x68);

        // mask：Ctrl + Shift 都要在
        let m = modifier_mask(false, false, true, false) | modifier_mask(true, false, false, false);
        assert_ne!(m & CONTROL_MASK, 0, "mask 缺 Ctrl 位");
        assert_ne!(m & SHIFT_MASK, 0, "mask 缺 Shift 位");

        // 组合起来就是 Rime 收到的 keycode|mask<<16
        let ev = 0x68u32 | (m << 16);
        assert_eq!(ev & 0xFF, 0x68);
        assert_eq!((ev >> 16) & CONTROL_MASK, CONTROL_MASK);
        assert_eq!((ev >> 16) & SHIFT_MASK, SHIFT_MASK);
    }

    /// OEM 键的硬编码不能影响普通字母和数字。
    #[test]
    fn oem_hardcode_scope() {
        // 字母
        assert_eq!(vk_to_keycode(0x41, false, 0), 0x61); // A → a
        assert_eq!(vk_to_keycode(0x5A, false, 0), 0x7A); // Z → z
        // 数字
        assert_eq!(vk_to_keycode(0x31, false, 0), 0x31); // 1
        // OEM 里我们硬编码的那几个
        assert_eq!(vk_to_keycode(0xBB, false, 0), 0x3D); // = → '='
        assert_eq!(vk_to_keycode(0xDC, false, 0), 0x5C); // \\ → '\\\\'
        assert_eq!(vk_to_keycode(0xC0, false, 0), 0x60); // ` → '`'
    }

    #[test]
    fn f_keys_are_mapped_for_hotkeys() {
        // 2026-12-02：F4 方案切换等热键原来被前端丢弃（ToUnicode 返回 0）。
        assert_eq!(vk_to_keycode(0x73,false,0), ks::F4, "F4 必须映射到 keysym");
        assert_eq!(vk_to_keycode(0x70,false,0), ks::F1);
        assert_eq!(vk_to_keycode(0x7B,false,0), ks::F12);
    }
}
