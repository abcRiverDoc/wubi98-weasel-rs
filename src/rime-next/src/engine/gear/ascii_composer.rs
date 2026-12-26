//! `src/rime/gear/ascii_composer.cc`：中西文切换处理器。
//!
//! 对照组是**装机在跑的那份**（`/c/code/librime`，含 weasel 补丁的
//! inline uppercase / inline keypad）。主干行为：
//!
//! * **单击** Shift / Ctrl / Alt / Super（500ms 内抬起）切换 `ascii_mode`；
//! * CapsLock 也可作切换键（`ascii_composer/switch_key/Caps_Lock`）；
//! * **纯西文态且没在组字** ⇒ `Rejected`，让前端把按键直接上屏（这是"中文输入法里打英文"的手感）；
//! * 西文态组字时空格 / 回车 ⇒ 结算上屏并自动回到中文态；
//! * 中文态下敲**大写字母** ⇒ 进入临时西文（`inline_uppercase`），即"打 N 再打 ihuan"；
//! * `raw_keys_` 记账跟随 FS BackSpace / Escape 出栈。
//!
//! 未移植：`inline_keypad`（小键盘输入）——需要区分小键盘 keysym 与独立记账，
//! 当前宿主不提交这类键；留待补上时一并做。

use serde_json::Value;
use std::time::{Duration, Instant};

use crate::engine::gear::key_binding::KeyBindingMap;
use crate::engine::gear::processor::{ProcessResult, Processor};
use crate::engine::key_event::{
    KeyEvent, K_LOCK_MASK, XK_BACKSPACE, XK_ESCAPE, XK_KP_ENTER, XK_RETURN, XK_SPACE,
};

/// 单击修饰键的判定窗口（C++ `std::chrono::milliseconds(500)`）。
const TOGGLE_WINDOW: Duration = Duration::from_millis(500);

/// C++ `AsciiModeSwitchStyle`。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SwitchStyle {
    /// `toggle`
    Toggle,
    /// `inline_ascii`
    InlineAscii,
    /// `commit_text`
    CommitText,
    /// `commit_code`
    CommitCode,
    /// `clear`
    Clear,
    /// `noop`
    Noop,
}

impl SwitchStyle {
    fn parse(s: &str) -> Option<SwitchStyle> {
        Some(match s {
            "toggle" => SwitchStyle::Toggle,
            "inline_ascii" => SwitchStyle::InlineAscii,
            "commit_text" => SwitchStyle::CommitText,
            "commit_code" => SwitchStyle::CommitCode,
            "clear" => SwitchStyle::Clear,
            "noop" => SwitchStyle::Noop,
            _ => return None,
        })
    }
}

pub struct AsciiComposer {
    keymap: KeyBindingMap,
    switch_key: std::collections::HashMap<u32, SwitchStyle>,
    inline_uppercase: bool,
    /// C++ `good_old_caps_lock_`：true = 老式 CapsLock（仅大写字母，不切中英）；
    /// false = 现代 CapsLock（按 `switch_key/Caps_Lock` 切换 ascii_mode，Windows 中文输入法通行做法）。
    /// 2026-12-24 fix36 前此项从未读取（配置是死配置），导致 CapsLock 亮仍打中文。
    good_old_caps_lock: bool,
    /// Shift / Ctrl / Alt / Super / Caps_Lock 是否被单独按下（单击判定用）。
    modifier_down: Option<u32>,
    toggle_deadline: Option<Instant>,
    /// C++ `raw_keys_`：物理按键记账（大写字母判定 / `commit_code` 用）。
    raw_keys: String,
    is_inline_ascii: bool,
}

impl AsciiComposer {
    pub fn new(config: &Value) -> Self {
        let mut c = AsciiComposer {
            keymap: KeyBindingMap::new(),
            switch_key: std::collections::HashMap::new(),
            inline_uppercase: true,
            good_old_caps_lock: true,
            modifier_down: None,
            toggle_deadline: None,
            raw_keys: String::new(),
            is_inline_ascii: false,
        };
        c.load_config(config);
        c
    }

    /// `AsciiComposer::LoadConfig`：`ascii_composer/bindings` + `switch_key` + 开关。
    fn load_config(&mut self, config: &Value) {
        self.keymap.load_config(config, "ascii_composer");
        if let Some(table) = config
            .pointer("/ascii_composer/switch_key")
            .and_then(|v| v.as_object())
        {
            for (repr, value) in table {
                let Some(name) = value.as_str() else { continue };
                let Some(style) = SwitchStyle::parse(name) else {
                    continue;
                };
                // 2026-11-16：noop 也要存表。若跳过，release 分支的
                // `unwrap_or(Toggle)` 会把显式 noop 误当成 toggle，语义与配置不符。
                // switch_ascii_mode 的 Noop 分支会在最前面 return，绝不提交/翻转。
                match KeyEvent::parse(repr) {
                    Some(ke) if ke.modifier == 0 => {
                        self.switch_key.insert(ke.keycode, style);
                    }
                    _ => {
                        eprintln!("[ascii_composer] invalid switch key: '{repr}'");
                    }
                }
            }
        }
        if let Some(v) = config
            .pointer("/ascii_composer/inline_uppercase")
            .and_then(|v| v.as_bool())
        {
            self.inline_uppercase = v;
        }
        // fix36：读取 good_old_caps_lock（此前是死配置）。
        // false 时 Caps_Lock 纳入单击修饰键状态机，抬起按 switch_key/Caps_Lock 切 ascii_mode。
        if let Some(v) = config
            .pointer("/ascii_composer/good_old_caps_lock")
            .and_then(|v| v.as_bool())
        {
            self.good_old_caps_lock = v;
        }
        // 默认：Shift 作切换键（commit_code 改成 toggle 由方案配，缺省同 C++ 缺省 toggle）
        if self.switch_key.is_empty() {
            self.switch_key
                .insert(modifier_keysym(true), SwitchStyle::Toggle);
        }
    }

    fn reset_modifier_state(&mut self) {
        self.modifier_down = None;
        self.toggle_deadline = None;
    }

    /// C++ `SwitchAsciiMode`：切换后按 style 处理 pending 的组合。
    fn switch_ascii_mode(&mut self, ctx: &mut crate::engine::context::Context, style: SwitchStyle) {
        // `noop` 是「什么都不做」：不切模式、不提交。
        // 原实现仍会翻转 ascii_mode（只是不提交），配置成 noop 的键会变成
        // 隐形的中英切换键 —— 与用户/方案作者的预期相反。
        if style == SwitchStyle::Noop {
            return;
        }
        let mode = !ctx.get_option("ascii_mode");
        ctx.set_option("ascii_mode", mode);
        if style == SwitchStyle::Clear {
            ctx.clear();
            // 2026-11-17：ctx 已清空，物理记账必须同步归零。
            // 否则 raw_keys 会跨会话累积，下次 Shift 把历次输入一起上屏（「一大串字母」）。
            self.raw_keys.clear();
            self.is_inline_ascii = false;
            return;
        }
        if style == SwitchStyle::CommitText {
            let text = ctx.get_commit_text();
            ctx.commit_direct(text);
            ctx.clear();
            self.raw_keys.clear();
            self.is_inline_ascii = false;
            return;
        }
        if style == SwitchStyle::CommitCode {
            let code = self.raw_keys.clone();
            // C++ `kAsciiModeSwitchCommitCode` 走的是 `engine_->CommitText(...)`
            // （`ascii_composer.cc:436`）—— 要进提交历史，所以用 `commit_raw_text`
            if code.is_empty() {
                let text = ctx.get_commit_text();
                ctx.commit_raw_text(text);
            } else {
                ctx.commit_raw_text(code);
            }
            ctx.clear();
            // 2026-11-17 关键修复：提交后清账。
            // 不清的话 raw_keys 会累积（打 jofi → Shift 提交 jofi → 打 nihao →
            // raw_keys="jofinihao" → 再按 Shift 就上屏一大串）——正是用户反馈的现象。
            self.raw_keys.clear();
            self.is_inline_ascii = false;
            return;
        }
        // Toggle / InlineAscii：保留组合继续编辑（InlineAscii 的 inline 记账另有天地，
        // 这里按 Toggle 处理——中文态打英文的场景不会走到 inline_ascii 配置）。
        let _ = mode;
    }

    fn toggle_with_key(&mut self, ctx: &mut crate::engine::context::Context, keycode: u32) {
        let style = self
            .switch_key
            .get(&keycode)
            .copied()
            .unwrap_or(SwitchStyle::Toggle);
        self.switch_ascii_mode(ctx, style);
        self.reset_modifier_state();
    }

    /// 是否进入了临时西文（inline ascii，由大写字母触发）。
    pub fn is_inline_ascii(&self) -> bool {
        self.is_inline_ascii
    }
}

fn modifier_keysym(_shift: bool) -> u32 {
    // `XK_Shift_L`：C++ 里 ` tog uge KeyEvent::Parse("Shift_L") 取得；这里直接写常量，
    // 值与 X11 keysym 一致（见 `KEY_NAME_TABLE`）。
    crate::engine::key_event::keycode_by_name("Shift_L").unwrap_or(0xffe1)
}

impl Processor for AsciiComposer {
    fn process_key_event(
        &mut self,
        engine: &mut crate::engine::Engine,
        key: &KeyEvent,
    ) -> ProcessResult {
        let ctx = &mut engine.context;
        let ascii_mode = ctx.get_option("ascii_mode");
        let ch = key.keycode;

        // 2026-11-17 修复「Shift 上屏很长字母串」：
        // raw_keys 在第 9 步对每个可打印键 push，但只有 Clear/CommitText/
        // CommitCode 三个分支会清。中文输入用空格选词上屏，走的是引擎的普通
        // commit，**不经过** ascii_composer —— 于是上一轮的 "jofi" 会一直留着，
        // 再打 "nihao" 就变成 "jofinihao"，按 Shift 一次性全提交（用户看到的长串）。
        // 正解：按键按下时若「当前没有组合」(= 上一轮已上屏/已取消)，先清账。
        // 注意只在按下判断：抬起时组合仍在（is_composing=true），必须保留
        // raw_keys 交给下面的 CommitCode 提交。
        if !key.release() && !ctx.is_composing() && !self.raw_keys.is_empty() {
            self.raw_keys.clear();
            self.is_inline_ascii = false;
        }

        // 1. 释放：判断是不是"单击"修饰键
        if key.release() {
            if let Some(code) = self.modifier_down {
                // 2026-11-17 修复「Shift 不切换」：
                // 原先还要求 within_window（按下后 500ms 内抬起）。但宿主长按 Shift
                // 会触发 auto-repeat（OnKeyDown 重复几十次），抬起时早已超时，切换
                // 逻辑不执行 —— 表现就是「按 Shift 没反应」。
                // 语义上不需要时间窗口：`modifier_down` 在任何实体键按下时都会被
                // reset_modifier_state() 清掉（见下面第 3 步），所以"抬起时仍然匹配"
                // 本身就等价于"这一下只按了修饰键、没按别的"，按多久都算单击。
                if ch == code {
                    // 2026-11-17 用户定案：单击 Shift = 上屏当前已输入的英文字母 + 切英文。
                    // 即按配置走（commit_code 会提交 raw_keys 并翻转 ascii_mode）；
                    // 配置为 noop 时 switch_ascii_mode 首行即返回，绝不提交/翻转。
                    let style = self
                        .switch_key
                        .get(&ch)
                        .copied()
                        .unwrap_or(SwitchStyle::Toggle);
                    self.switch_ascii_mode(ctx, style);
                }
                self.reset_modifier_state();
            }
            return ProcessResult::Noop;
        }

        // 2. 多修饰键互斥保护
        let modifier_count =
            u32::from(key.shift()) + u32::from(key.ctrl()) + u32::from(key.alt());
        if modifier_count > 1 {
            self.reset_modifier_state();
            return ProcessResult::Noop;
        }

        // 3. 修饰键按下：记录以便抬起时按 switch_key 切换中英。
        // fix36：good_old_caps_lock=false 时 Caps_Lock(0xffe5) 纳入单击状态机，
        // 于是 `switch_key/Caps_Lock: clear` 生效 —— 按下 CapsLock 亮即切英文大写，
        // 再按灭回中文；true 时 CapsLock 仍按老式语义（仅大写，不切模式），
        // 由下面的 K_LOCK_MASK 分支直出 ASCII。
        if self.is_switch_modifier(ch) {
            if self.modifier_down.is_none() {
                self.modifier_down = Some(ch);
                self.toggle_deadline = Some(Instant::now() + TOGGLE_WINDOW);
            }
            return ProcessResult::Noop;
        }

        // 任何常规实体键按下 ⇒ 解除单击修饰键的武装
        self.reset_modifier_state();

        // 4. 自定义 bindings（`ascii_composer/bindings`：commit_raw_input 等）
        if let Some(action) = self.keymap.get(key) {
            let action = action.to_string();
            match action.as_str() {
                "commit_raw_input" => {
                    let text = if self.raw_keys.is_empty() {
                        ctx.input.clone()
                    } else {
                        self.raw_keys.clone()
                    };
                    self.commit_and_reset(ctx, text);
                    return ProcessResult::Accepted;
                }
                "commit_raw_input_with_space" => {
                    let mut text = if self.raw_keys.is_empty() {
                        ctx.input.clone()
                    } else {
                        self.raw_keys.clone()
                    };
                    text.push(' ');
                    self.commit_and_reset(ctx, text);
                    return ProcessResult::Accepted;
                }
                other => {
                    eprintln!("[ascii_composer] unknown action: '{other}'");
                }
            }
        }

        // 5. 未截留的 Ctrl / Alt / Super 组合键放行给操作系统
        if key.ctrl() || key.alt() {
            return ProcessResult::Noop;
        }

        // 6. 西文态组字时的结算：空格 / 回车上屏并回中文态
        if ascii_mode && ctx.is_composing() {
            if ch == XK_SPACE && key.modifier == 0 {
                let text = format!("{} ", self.raw_keys);
                self.commit_and_reset(ctx, text);
                return ProcessResult::Accepted;
            }
            if (ch == XK_RETURN || ch == XK_KP_ENTER) && key.modifier == 0 {
                let text = self.raw_keys.clone();
                self.commit_and_reset(ctx, text);
                return ProcessResult::Accepted;
            }
        }

        let print_ch = key.printable_char();

        // 7. 中文态遇大写字母 ⇒ 进入临时西文
        if self.inline_uppercase
            && !ascii_mode
            && print_ch.map_or(false, |c| c.is_ascii_uppercase())
        {
            self.enter_inline_ascii(ctx, print_ch.expect("checked above"));
            return ProcessResult::Accepted;
        }

        // 8. 纯西文态且无输入 ⇒ 直通操作系统
        if ascii_mode && !ctx.is_composing() {
            return ProcessResult::Rejected;
        }

        // 8.5 CapsLock 亮着时敲字母：直接输出大写 ASCII，绝不让中文候选出现。
        // fix36：原实现放在第 9 步之后，而第 9 步对可打印字母 `return Noop`
        // 提前返回，导致这一段永远不可达 —— CapsLock 亮着仍能打中文。
        if key.modifier & K_LOCK_MASK != 0 {
            if let Some(c) = print_ch.filter(|c| c.is_ascii_alphabetic()) {
                ctx.commit_raw_text(c.to_ascii_uppercase().to_string());
                return ProcessResult::Accepted;
            }
        }

        // 9. 物理按键记账
        if let Some(c) = print_ch.filter(|c| (0x20..=0x7e).contains(&(*c as u32))) {
            self.raw_keys.push(c);
            if ascii_mode && ctx.is_composing() {
                ctx.push_input_ch(c);
                return ProcessResult::Accepted;
            }
            return ProcessResult::Noop;
        }

        // 10. 退格 / Escape 清账
        if ch == XK_BACKSPACE {
            self.raw_keys.pop();
            self.is_inline_ascii = false;
            return ProcessResult::Noop;
        }
        if ch == XK_ESCAPE {
            self.raw_keys.clear();
            self.is_inline_ascii = false;
            return ProcessResult::Noop;
        }

        ProcessResult::Noop
    }
}

impl AsciiComposer {
    /// 单击切换键集合。fix36：good_old_caps_lock=false 时纳入 Caps_Lock。
    fn is_switch_modifier(&self, ch: u32) -> bool {
        matches!(
            ch,
            0xffe1 | 0xffe2 | 0xffe3 | 0xffe4 | 0xffe9 | 0xffea | 0xffeb | 0xffec
        ) || (!self.good_old_caps_lock && ch == 0xffe5)
    }
}

impl AsciiComposer {
    /// C++ `CommitAndReset`。
    fn commit_and_reset(&mut self, ctx: &mut crate::engine::context::Context, text: String) {
        self.is_inline_ascii = false;
        // `CommitAndReset` 用 `engine_->CommitText(text)`（`ascii_composer.cc:89`），
        // 与裸 `sink()` 的差别就是会记一条 `raw` 进提交历史
        ctx.commit_raw_text(text);
        ctx.clear();
        self.raw_keys.clear();
        self.reset_modifier_state();
        if ctx.get_option("ascii_mode") {
            ctx.set_option("ascii_mode", false);
        }
    }

    /// C++ `EnterInlineAsciiWithChar`：中文态敲大写字母 ⇒ 临时西文。
    fn enter_inline_ascii(&mut self, ctx: &mut crate::engine::context::Context, ch: char) {
        self.raw_keys.push(ch);
        ctx.clear_non_confirmed_composition();
        let keys = self.raw_keys.clone();
        ctx.set_input(&keys);
        ctx.set_option("ascii_mode", true);
        self.is_inline_ascii = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::context::Context;
    use serde_json::json;

    fn engine_with(input: &str, ascii_mode: bool) -> crate::engine::Engine {
        let mut e = crate::engine::Engine::empty_for_test();
        e.context.input = input.to_string();
        e.context.caret_pos = input.len();
        e.context.set_option("ascii_mode", ascii_mode);
        e
    }

    #[test]
    fn chinese_mode_passes_letters_downstream() {
        let mut composer = AsciiComposer::new(&json!({}));
        let mut engine = engine_with("", false);
        assert_eq!(
            composer.process_key_event(&mut engine, &KeyEvent::new(b'n' as u32, 0)),
            ProcessResult::Noop
        );
        // 记账留下了物理按键
        assert_eq!(composer.raw_keys, "n");
    }

    #[test]
    fn ascii_mode_passthrough_when_idle() {
        // 西文态且空闲 ⇒ 直通（ C++ 第 9 步 `kRejected` ），连 raw_keys_ 都不记
        let mut composer = AsciiComposer::new(&json!({}));
        let mut engine = engine_with("", true);
        assert_eq!(
            composer.process_key_event(&mut engine, &KeyEvent::new(b'a' as u32, 0)),
            ProcessResult::Rejected
        );
        assert_eq!(composer.raw_keys, "");
    }

    #[test]
    fn inline_ascii_return_commits_raw_keys_and_returns_to_chinese() {
        // 中文态敲大写字母进入临时西文，再敲小写、回车结算 —— C++ `CommitAndReset`
        let mut composer = AsciiComposer::new(&json!({}));
        let mut engine = engine_with("", false);
        composer.process_key_event(&mut engine, &KeyEvent::new(b'H' as u32, 0));
        assert_eq!(engine.context.input, "H");
        assert_eq!(
            composer.process_key_event(&mut engine, &KeyEvent::new(b'i' as u32, 0)),
            ProcessResult::Accepted
        );
        assert_eq!(engine.context.input, "Hi");
        assert_eq!(
            composer.process_key_event(&mut engine, &KeyEvent::new(XK_RETURN, 0)),
            ProcessResult::Accepted
        );
        assert_eq!(engine.context.commit_text, Some("Hi".to_string()));
        assert!(!engine.context.get_option("ascii_mode"));
        assert!(engine.context.input.is_empty());
    }

    #[test]
    fn uppercase_enters_inline_ascii() {
        let mut composer = AsciiComposer::new(&json!({}));
        let mut engine = engine_with("", false);
        assert_eq!(
            composer.process_key_event(&mut engine, &KeyEvent::new(b'N' as u32, 0)),
            ProcessResult::Accepted
        );
        assert!(engine.context.get_option("ascii_mode"));
        assert_eq!(engine.context.input, "N");
        // 继续敲小写字母：西文态组字时推入上下文
        assert_eq!(
            composer.process_key_event(&mut engine, &KeyEvent::new(b'i' as u32, 0)),
            ProcessResult::Accepted
        );
        assert_eq!(engine.context.input, "Ni");
    }

    #[test]
    fn backspace_pops_raw_keys() {
        let mut composer = AsciiComposer::new(&json!({}));
        let mut engine = engine_with("", false);
        composer.process_key_event(&mut engine, &KeyEvent::new(b'n' as u32, 0));
        assert_eq!(composer.raw_keys, "n");
        composer.process_key_event(&mut engine, &KeyEvent::new(XK_BACKSPACE, 0));
        assert_eq!(composer.raw_keys, "");
    }

    #[test]
    fn shift_single_click_does_not_commit_when_composing() {
        // 2026-11-17 语义变更：默认（未配置 switch_key）仍是 Toggle，
        // 组合中单击 Shift 只切模式、不提交原文；上屏行为由 commit_code 配置决定。
        let mut composer = AsciiComposer::new(&json!({}));
        let mut engine = engine_with("whtf", false);
        let shift_down = KeyEvent::new(modifier_keysym(true), 0);
        let shift_up = KeyEvent::new(modifier_keysym(true), crate::engine::key_event::K_RELEASE_MASK);
        composer.process_key_event(&mut engine, &shift_down);
        composer.process_key_event(&mut engine, &shift_up);
        assert_eq!(engine.context.input, "whtf", "Toggle 不得清空输入缓冲");
        assert_eq!(engine.context.commit_text, None, "Toggle 不得提交原文");
    }

    #[test]
    fn commit_code_shift_commits_raw_keys_once_then_clears() {
        // 2026-11-17 用户定案：Shift 配成 commit_code 时，
        // 单击一次 = 提交当前已输入的字母 + 切英文，且 raw_keys 必须清账。
        // 不清账的旧 bug：打 jofi → Shift 提交 jofi → 打 nihao → 再 Shift
        // 会提交 "jofinihao"（「上屏一大串」）。
        let cfg = json!({"ascii_composer": {"switch_key": {
            "Shift_L": "commit_code", "Shift_R": "commit_code"
        }}});
        let mut composer = AsciiComposer::new(&cfg);
        let mut engine = engine_with("jofi", false);
        // 模拟「已经敲了 jofi」：raw_keys 由按键累积，这里直接置入记账。
        composer.raw_keys = "jofi".to_string();
        let shift_down = KeyEvent::new(modifier_keysym(true), 0);
        let shift_up = KeyEvent::new(modifier_keysym(true), crate::engine::key_event::K_RELEASE_MASK);

        composer.process_key_event(&mut engine, &shift_down);
        composer.process_key_event(&mut engine, &shift_up);
        assert!(engine.context.get_option("ascii_mode"), "commit_code 应切到英文");
        assert_eq!(
            engine.context.commit_text.as_deref(),
            Some("jofi"),
            "应提交当前已输入的字母"
        );
        assert!(composer.raw_keys.is_empty(), "提交后 raw_keys 必须清账");

        // 第二轮：换一段输入，验证不会把上一轮累积进来
        engine.context.input = "nihao".to_string();
        engine.context.commit_text = None;
        composer.raw_keys = "nihao".to_string();
        composer.process_key_event(&mut engine, &shift_down);
        composer.process_key_event(&mut engine, &shift_up);
        assert_eq!(
            engine.context.commit_text.as_deref(),
            Some("nihao"),
            "第二次必须只提交 nihao，不能是 jofinihao"
        );
    }

    #[test]
    fn shift_single_click_toggles_ascii_mode() {
        let mut composer = AsciiComposer::new(&json!({}));
        let mut engine = engine_with("", false);
        let shift_down = KeyEvent::new(modifier_keysym(true), 0);
        let shift_up = KeyEvent::new(modifier_keysym(true), crate::engine::key_event::K_RELEASE_MASK);
        assert_eq!(
            composer.process_key_event(&mut engine, &shift_down),
            ProcessResult::Noop
        );
        composer.process_key_event(&mut engine, &shift_up);
        assert!(engine.context.get_option("ascii_mode"));
        // meta single click again → back to chinese
        composer.process_key_event(&mut engine, &shift_down);
        composer.process_key_event(&mut engine, &shift_up);
        assert!(!engine.context.get_option("ascii_mode"));
    }

    #[test]
    fn explicit_noop_shift_never_toggles_mode() {
        // 2026-11-16 配置统一：default.yaml 的 Shift_L|R=noop。
        // 显式 noop 必须真的不切中英——既不能整串上屏，也不能翻转 ascii_mode。
        // （回归：load_config 曾跳过 noop，使 release 分支 fallback 到 Toggle。）
        let cfg = json!({"ascii_composer": {"switch_key": {
            "Shift_L": "noop", "Shift_R": "noop"
        }}});
        let mut composer = AsciiComposer::new(&cfg);
        let mut engine = engine_with("", false);
        let shift_down = KeyEvent::new(modifier_keysym(true), 0);
        let shift_up = KeyEvent::new(modifier_keysym(true), crate::engine::key_event::K_RELEASE_MASK);
        composer.process_key_event(&mut engine, &shift_down);
        composer.process_key_event(&mut engine, &shift_up);
        assert!(!engine.context.get_option("ascii_mode"), "noop Shift must not toggle ascii_mode");
        assert_eq!(engine.context.commit_text, None, "noop Shift must not commit anything");
    }

    #[test]
    fn noop_table_not_empty_so_no_toggle_fallback() {
        // noop 存表后，switch_key 不应为空（否则会触发默认 Toggle 注入）。
        let cfg = json!({"ascii_composer": {"switch_key": {"Shift_L": "noop"}}});
        let composer = AsciiComposer::new(&cfg);
        assert!(!composer.switch_key.is_empty());
    }

    #[test]
    fn context_is_untouched_by_plain_construction() {
        // 构造器不得动 context（C++ 里 LoadConfig 只读配置）
        let mut c = Context::new();
        let _ = AsciiComposer::new(&json!({"ascii_composer": {"inline_uppercase": false}}));
        c.input = "x".to_string();
        assert_eq!(c.input, "x");
    }

    /// 2026-11-29 实机诊断：真实序列「敲 k → Shift down → Shift up」后 ascii 是否翻转。
    /// 实机 IPC 诊断显示 commit_code 执行了(action=commit)但 ascii 仍为 0，
    /// 这条测试用于区分「引擎 bug」与「服务端传递 bug」。
    #[test]
    fn diag_real_key_then_shift_toggle() {
        let cfg = json!({"ascii_composer": {"switch_key": {
            "Shift_L": "commit_code", "Shift_R": "commit_code"
        }}});
        let mut composer = AsciiComposer::new(&cfg);
        let mut engine = engine_with("", false);

        // 1) 真实字母 k 按下（走完整 composer，让 raw_keys 按真实路径累积）
        let k = KeyEvent::new(107, 0);
        let r1 = composer.process_key_event(&mut engine, &k);
        eprintln!("[DIAG] k down result={r1:?} raw_keys={:?} ascii={}", composer.raw_keys, engine.context.get_option("ascii_mode"));

        // 2) Shift down
        let sd = KeyEvent::new(modifier_keysym(true), 0);
        let r2 = composer.process_key_event(&mut engine, &sd);
        eprintln!("[DIAG] Shift down result={r2:?} modifier_down={:?} ascii={}", composer.modifier_down, engine.context.get_option("ascii_mode"));

        // 3) Shift up（带 release）
        let su = KeyEvent::new(modifier_keysym(true), crate::engine::key_event::K_RELEASE_MASK);
        let r3 = composer.process_key_event(&mut engine, &su);
        eprintln!("[DIAG] Shift up result={r3:?} raw_keys={:?} ascii={} commit={:?}", composer.raw_keys, engine.context.get_option("ascii_mode"), engine.context.commit_text);

        assert!(engine.context.get_option("ascii_mode"), "真实序列后 ascii 应翻到英文");
    }

    /// fix36：good_old_caps_lock=false 时 Caps_Lock 单击切换 ascii_mode
    /// （Windows 中文输入法通行做法：亮=英文大写，灭=中文）。
    #[test]
    fn caps_lock_modern_toggles_ascii_mode() {
        let cfg = json!({"ascii_composer": {
            "good_old_caps_lock": false,
            "switch_key": {"Caps_Lock": "clear"}
        }});
        let mut composer = AsciiComposer::new(&cfg);
        let mut engine = engine_with("", false);
        let down = KeyEvent::new(0xffe5, 0);
        let up = KeyEvent::new(0xffe5, crate::engine::key_event::K_RELEASE_MASK);
        assert_eq!(composer.process_key_event(&mut engine, &down), ProcessResult::Noop);
        assert!(!engine.context.get_option("ascii_mode"));
        composer.process_key_event(&mut engine, &up);
        assert!(engine.context.get_option("ascii_mode"), "CapsLock 按下后应切英文");
        composer.process_key_event(&mut engine, &down);
        composer.process_key_event(&mut engine, &up);
        assert!(!engine.context.get_option("ascii_mode"), "再按一次应回中文");
    }

    /// fix36：CapsLock 亮着时敲字母必须直出大写 ASCII，不能进入中文组合。
    #[test]
    fn caps_lock_on_letter_commits_ascii_directly() {
        let cfg = json!({"ascii_composer": {"good_old_caps_lock": true}});
        let mut composer = AsciiComposer::new(&cfg);
        let mut engine = engine_with("", false);
        let r = composer.process_key_event(
            &mut engine,
            &KeyEvent::new(b'd' as u32, K_LOCK_MASK),
        );
        assert_eq!(r, ProcessResult::Accepted);
        assert!(engine.context.commit_text.as_deref().unwrap_or("").contains("D"));
        assert!(engine.context.input.is_empty(), "不得进入中文组合");
    }
}
