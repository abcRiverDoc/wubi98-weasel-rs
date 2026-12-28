//! `gear/key_binder.cc` 移植：按键 → 动作（翻页 / 开关 / 切方案 / 转发按键）。
//!
//! 配置形式（`key_binder/bindings`）：
//!
//! ```yaml
//! key_binder:
//!   bindings:
//!     - { when: paging, accept: minus, send: Page_Up }
//!     - { when: has_menu, accept: period, send: Page_Down }
//!     - { when: always, accept: Control+shift+4, toggle: ascii_punct }
//!     - { when: always, accept: Control+0, select: .next }
//! ```
//!
//! # 两个容易读错的点
//!
//! 1. **`when` 是"当前处于哪些状态"，不是"优先级"**。同一按键可以绑多条，C++ 把
//!    它们按 `whence` 升序排（Predicting < Paging < HasMenu < Composing < Always），
//!    取**第一条状态成立**的。所以 predicting 的绑定最优先。
//! 2. 翻页键会触发一个补丁版特有的补偿（[`KeyBinder::reinterpret_paging_key`]）：
//!    敲网址时 `.` 会被判成 Page_Down，后面紧跟字母则把 `.` 追补回输入串。

use crate::engine::context::Context;
use crate::engine::gear::processor::{ProcessResult, Processor};
use crate::engine::key_event::KeyEvent;
use crate::engine::switches::{SwitchOption, SwitchType, Switches};
use crate::engine::Engine;

/// C++ `KeyBindingCondition`（顺序即优先级，数值小的先看）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum KeyBindingCondition {
    Never = 0,
    WhenPredicting = 1,
    WhenPaging = 2,
    WhenHasMenu = 3,
    WhenComposing = 4,
    Always = 5,
}

impl KeyBindingCondition {
    fn translate(name: &str) -> Self {
        match name {
            "predicting" => KeyBindingCondition::WhenPredicting,
            "paging" => KeyBindingCondition::WhenPaging,
            "has_menu" => KeyBindingCondition::WhenHasMenu,
            "composing" => KeyBindingCondition::WhenComposing,
            "always" => KeyBindingCondition::Always,
            _ => KeyBindingCondition::Never,
        }
    }
}

/// 一条绑定要执行的动作（C++ 里是 `std::function` + `KeySequence target` 二选一）。
#[derive(Clone, Debug)]
enum KeyBindingAction {
    /// `send:` / `send_sequence:` —— 把别的按键塞回处理器链。
    Send(Vec<KeyEvent>),
    /// `toggle:` / `set_option:` / `unset_option:`
    ToggleOption(String),
    SetOption(String),
    UnsetOption(String),
    /// `select: <schema_id>`（`.next` 表示下一个方案）
    SelectSchema(String),
}

#[derive(Clone, Debug)]
struct KeyBinding {
    whence: KeyBindingCondition,
    action: KeyBindingAction,
}

impl KeyBinding {
    /// `KeyBinding::operator<`：只看 `whence`（决定插入位置）。
    fn target_keycodes(&self) -> &[KeyEvent] {
        match &self.action {
            KeyBindingAction::Send(keys) => keys,
            _ => &[],
        }
    }
}

pub struct KeyBinder {
    /// 按键 → 该键上的绑定列表（**已按 whence 升序**）。
    bindings: Vec<(KeyEvent, Vec<KeyBinding>)>,
    /// C++ `redirecting_`：正在转发按键时不再接受新绑定，防递归。
    redirecting: bool,
    /// 上一次触发翻页的键码（补丁补偿逻辑用）。
    last_paging_key: u32,
    /// 连续翻页次数（补丁补偿逻辑用）。
    paging_keystroke_count: usize,
}

const XK_PAGE_UP: u32 = 0xff55;
const XK_PAGE_DOWN: u32 = 0xff56;
const XK_KP_PAGE_UP: u32 = 0xffb8;
const XK_KP_PAGE_DOWN: u32 = 0xffb9;

/// 纯判定：符号段首次翻页要不要放行 `when: paging` 的绑定。
///
/// - 只有 `punct` 段才例外，普通五笔候选仍由 selector 自己打 paging；
/// - 已经打过 paging 的不用再补；
/// - 候选数没超过一页时不能放行，否则翻页键会被误吞。
#[inline]
fn symbol_paging_needed(is_punct: bool, already_paging: bool, has_next_page: bool) -> bool {
    is_punct && !already_paging && has_next_page
}

/// 符号段内置翻页键 → 目标 keysym。
/// 只允许 `-`(0x2d)=上页、`=`(0x3d)=下页，与 default.yaml 的
/// `paging_with_minus_equal` 一致。`.`/`,`/`[`/`]` 绝不能进这里：
/// 本方案把 comma/period/slash 绑成第 4/5/6 候选上屏键，误吞会毁掉中文选字。
#[inline]
fn symbol_builtin_page(keycode: u32) -> Option<u32> {
    match keycode {
        x if x == b'=' as u32 => Some(XK_PAGE_DOWN),
        x if x == b'-' as u32 => Some(XK_PAGE_UP),
        _ => None,
    }
}

fn is_paging_keycode(keycode: u32) -> bool {
    matches!(
        keycode,
        XK_PAGE_DOWN | XK_KP_PAGE_DOWN | XK_PAGE_UP | XK_KP_PAGE_UP
    )
}

/// 判断绑定键与事件键是否同一条。
///
/// 2026-11-16：除精确相等外，Shift 按下时对 ASCII 字母做大小写归一。
/// 方案里写 `Control+Shift+P`（解析成大写 0x50），而前端可能送小写 0x70 +
/// Shift；不归一的话所有 Ctrl+Shift+字母 热键都会静默失效。
fn same_binding_key(bound: &KeyEvent, key: &KeyEvent) -> bool {
    // fix32：绑定键与事件键的“同一条”等价于 (keycode, modifier) 精确相等，
    // 不再用 KeyEvent::repr() 拼字符串比较（原实现每键对 25 条绑定各做两次
    // String 分配；KeyEvent 是 Copy，直接比字段零分配）。
    if bound.keycode == key.keycode && bound.modifier == key.modifier {
        return true;
    }
    if !key.shift() {
        return false;
    }
    let code = key.keycode;
    let alt = if (u32::from(b'A')..=u32::from(b'Z')).contains(&code) {
        code + 32
    } else if (u32::from(b'a')..=u32::from(b'z')).contains(&code) {
        code - 32
    } else {
        return false;
    };
    bound.keycode == alt && bound.modifier == key.modifier
}

impl KeyBinder {
    pub fn new(config: &serde_json::Value) -> Self {
        let mut binder = KeyBinder {
            bindings: Vec::new(),
            redirecting: false,
            last_paging_key: 0,
            paging_keystroke_count: 0,
        };
        binder.load_bindings(config);
        binder
    }

    /// C++ `LoadConfig` + `KeyBindings::LoadBindings`。
    fn load_bindings(&mut self, config: &serde_json::Value) {
        let Some(list) = config
            .pointer("/key_binder/bindings")
            .and_then(serde_json::Value::as_array)
        else {
            return;
        };
        for (index, item) in list.iter().enumerate() {
            let Some(whence) = item.get("when").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let Some(pattern) = item.get("accept").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let condition = KeyBindingCondition::translate(whence);
            if condition == KeyBindingCondition::Never {
                continue;
            }
            let Some(key) = KeyEvent::parse(pattern) else {
                eprintln!("[key_binder] invalid key binding #{index}, accept: '{pattern}'");
                continue;
            };
            // 原生方案里 `send: 4` / `send: 5` 是数字（第 4/5 候选选择键），
            // YAML 解析后是 JSON number，不是 string；按字符串只读会漏掉整条绑定。
            let send_target = item.get("send").and_then(|v| {
                if let Some(s) = v.as_str() {
                    Some(s.to_string())
                } else {
                    v.as_i64().map(|n| n.to_string())
                }
            });
            let action = if let Some(target) = send_target {
                match KeyEvent::parse(&target) {
                    Some(k) => KeyBindingAction::Send(vec![k]),
                    None => {
                        eprintln!("[key_binder] invalid send #{index}: '{target}'");
                        continue;
                    }
                }
            } else if let Some(target) = item.get("send_sequence").and_then(|v| v.as_str()) {
                KeyBindingAction::Send(KeyEvent::parse_sequence(target))
            } else if let Some(option) = item.get("toggle").and_then(|v| v.as_str()) {
                KeyBindingAction::ToggleOption(option.to_string())
            } else if let Some(option) = item.get("set_option").and_then(|v| v.as_str()) {
                KeyBindingAction::SetOption(option.to_string())
            } else if let Some(option) = item.get("unset_option").and_then(|v| v.as_str()) {
                KeyBindingAction::UnsetOption(option.to_string())
            } else if let Some(schema) = item.get("select").and_then(|v| v.as_str()) {
                KeyBindingAction::SelectSchema(schema.to_string())
            } else {
                eprintln!(
                    "[key_binder] invalid key binding #{index}, accept: '{pattern}', when: '{whence}'"
                );
                continue;
            };
            self.bind(key, KeyBinding { whence: condition, action });
        }
    }

    /// C++ `KeyBindings::Bind`：按 `whence` 升序插入（同键多条绑定时的查找顺序）。
    fn bind(&mut self, key: KeyEvent, binding: KeyBinding) {
        if let Some((_, list)) = self.bindings.iter_mut().find(|(k, _)| k == &key) {
            let pos = list
                .iter()
                .position(|b| b.whence > binding.whence)
                .unwrap_or(list.len());
            list.insert(pos, binding);
        } else {
            self.bindings.push((key, vec![binding]));
        }
    }

    /// 符号候选例外：符号组（`/xl` 这类）一次只出一页 10 个，但 Rime 的
    /// `paging` 标签要等 selector 翻过一次页才会打上 —— 于是 `when: paging`
    /// 的翻页绑定在**第一次**想翻页时失效。这里给符号段补上 WhenPaging 条件。
    /// 普通候选不受影响（它们靠 selector 自己打 paging）。
    ///
    /// 只对"末段是 punct 段且候选确实超过一页"放行。翻页键固定 `-`/`=`
    /// （见 process_key_event 的 builtin_page），绝不占用 `,`/`.` —— 后者是
    /// 本方案的第 4/5 候选上屏键。
    fn symbol_menu_needs_paging(ctx: &Context) -> bool {
        let Some(last) = ctx.composition.segmentation.segments.last() else {
            return false;
        };
        if !last.has_tag("punct") || last.has_tag("paging") {
            return false;
        }
        // `menu_candidate_count()` 是"已物化"条数，恰好等于 page_size 时
        // 并不代表没有后续页（懒式菜单）。预取第 page_size+1 条来判。
        let page_size = ctx.page_size.max(1);
        let has_next = last
            .menu
            .as_ref()
            .map_or(false, |m| m.candidate_at(page_size).is_some());
        symbol_paging_needed(true, false, has_next)
    }

    /// C++ `KeyBindingConditions`：算出"当前处于哪些状态"。
    fn current_conditions(ctx: &Context) -> Vec<KeyBindingCondition> {
        let mut v = vec![KeyBindingCondition::Always];
        if ctx.is_composing() {
            v.push(KeyBindingCondition::WhenComposing);
        }
        if ctx.has_menu() && !ctx.get_option("ascii_mode") {
            v.push(KeyBindingCondition::WhenHasMenu);
        }
        if let Some(last) = ctx.composition.segmentation.segments.last() {
            if last.has_tag("paging") || Self::symbol_menu_needs_paging(ctx) {
                v.push(KeyBindingCondition::WhenPaging);
            }
            if last.has_tag("prediction") {
                v.push(KeyBindingCondition::WhenPredicting);
            }
        }
        v
    }

    /// 补丁版特有（`key_binder.cc` 尾部）：`.` 被判成翻页后紧跟字母 → 是敲网址，
    /// 把 `.` 追补回输入串。
    fn reinterpret_paging_key(&mut self, engine: &mut Engine, key: &KeyEvent) -> bool {
        if key.release() || key.modifier != 0 {
            return false;
        }
        let ch = key.keycode;
        if self.paging_keystroke_count == 1
            && self.last_paging_key == b'.' as u32
            && (ch as u8).is_ascii_alphabetic()
        {
            let input = engine.context.input.clone();
            if !input.is_empty() && !input.ends_with('.') {
                engine.context.push_input_ch('.');
                self.last_paging_key = 0;
                self.paging_keystroke_count = 0;
                return true;
            }
        }
        false
    }
}

impl Processor for KeyBinder {
    fn process_key_event(&mut self, engine: &mut Engine, key: &KeyEvent) -> ProcessResult {
        // `replaying_synthetic`：C++ 在同步递归转发时 `redirecting_` 全程为 true，
        // 排队重放实现必须靠 Engine 上的这个阶段标志补上，否则标准98五笔方案里的
        // `{send: space, accept: space, when: has_menu}` 会把空格无限转发下去
        // （2026-11-06 实测 100% CPU + 全局锁不释放 → 候选上不了屏、输入法卡死）。
        if self.redirecting || engine.replaying_synthetic || self.bindings.is_empty() {
            return ProcessResult::Noop;
        }
        // 符号候选翻页例外（2026-12-08 修订）：符号组一次只显示 page_size 个，
        // Rime 的 `paging` 标签要等 selector 翻过一次页才打上，导致首次翻页的
        // `when: paging` 绑定失效。这里在符号段且确有后续页时内置翻页。
        //
        // **2026-12-08 13:20 决定性修正**：翻页键必须是 `-`/`=`，与本方案
        // `default.yaml: paging_with_minus_equal` 完全一致。绝不能拦 `.`/`,`：
        // 方案里 `comma→send 4`、`period→send 5`、`slash→send 6` 是**选候选键**，
        // 上一版把 `.`/`,` 当翻页，直接毁掉第 4/5 候选上屏 → 中文打不出来。
        // `=`(0x3d)=下页、`-`(0x2d)=上页；普通候选不进这个分支，行为完全不变。
        if !key.release() && key.modifier == 0 {
            let builtin_page = symbol_builtin_page(key.keycode);
            if let Some(target) = builtin_page {
                let sym_page = engine
                    .context
                    .composition
                    .segmentation
                    .segments
                    .last()
                    .map_or(false, |s| {
                        s.has_tag("punct")
                            && s.menu.as_ref().map_or(false, |m| {
                                m.candidate_at(engine.context.page_size.max(1)).is_some()
                            })
                    });
                if sym_page {
                    engine.enqueue_synthetic_key(KeyEvent::new(target, 0));
                    self.last_paging_key = key.keycode;
                    self.paging_keystroke_count += 1;
                    return ProcessResult::Accepted;
                }
            }
        }
        if self.reinterpret_paging_key(engine, key) {
            return ProcessResult::Noop;
        }
        let Some(matched_idx) = self
            .bindings
            .iter()
            .position(|(k, _)| same_binding_key(k, key))
        else {
            if !key.release() {
                self.last_paging_key = 0;
                self.paging_keystroke_count = 0;
            }
            return ProcessResult::Noop;
        };
        // fix32：只按下标 + 命中的 binding 的 Copy 值（whence/action 先算好）带出借用，
        // 不再 clone 整份绑定列表；查找与匹配同走一次借用。
        let conditions = KeyBinder::current_conditions(&engine.context);
        let (is_paging, action) = {
            let list = &self.bindings[matched_idx].1;
            let mut picked: Option<(bool, KeyBindingAction)> = None;
            for binding in list {
                if !conditions.contains(&binding.whence) {
                    continue;
                }
                picked = Some((
                    binding
                        .target_keycodes()
                        .iter()
                        .any(|k| is_paging_keycode(k.keycode)),
                    binding.action.clone(),
                ));
                break;
            }
            match picked {
                Some(p) => p,
                None => {
                    if !key.release() {
                        self.last_paging_key = 0;
                        self.paging_keystroke_count = 0;
                    }
                    return ProcessResult::Noop;
                }
            }
        };
        if is_paging {
            self.last_paging_key = key.keycode;
            self.paging_keystroke_count += 1;
        } else {
            self.last_paging_key = 0;
            self.paging_keystroke_count = 0;
        }
        perform_action(self, engine, &action);
        ProcessResult::Accepted
    }
}

fn perform_action(binder: &mut KeyBinder, engine: &mut Engine, action: &KeyBindingAction) {
    match action {
        KeyBindingAction::Send(keys) => {
            binder.redirecting = true;
            for k in keys.iter().copied() {
                engine.enqueue_synthetic_key(k);
            }
            binder.redirecting = false;
        }
        KeyBindingAction::ToggleOption(option) => toggle_option(engine, option),
        KeyBindingAction::SetOption(option) => set_option(engine, option),
        KeyBindingAction::UnsetOption(option) => unset_option(engine, option),
        KeyBindingAction::SelectSchema(schema) => select_schema(engine, schema),
    }
}

fn perform_binding(binder: &mut KeyBinder, engine: &mut Engine, binding: &KeyBinding) {
    perform_action(binder, engine, &binding.action);
}

/// C++ `radio_select_option`：单选组里只让目标为 1，其余一律置 0。
fn radio_select_option(engine: &mut Engine, the_option: &SwitchOption) {
    for (index, name) in the_option.group.iter().enumerate() {
        let value = index == the_option.option_index;
        if engine.context.get_option(name) != value {
            // 必须走引擎级 `set_option`：它会刷新组件条件并重算未确认组合。
            // 直接改 context 只会把开关翻过去，候选列表仍是旧的。
            engine.set_option(name, value);
        }
    }
}

fn is_switch_index(option: &str) -> bool {
    option.starts_with('@')
}

fn switch_by_index(switches: &Switches, option: &str) -> SwitchOption {
    option[1..]
        .parse::<usize>()
        .ok()
        .map_or_else(SwitchOption::none, |index| switches.by_index(index))
}

/// C++ `toggle_option`。
fn toggle_option(engine: &mut Engine, option: &str) {
    let switches = Switches::new(&engine.schema.config);
    let the_option = if is_switch_index(option) {
        switch_by_index(&switches, option)
    } else {
        switches.option_by_name(option)
    };
    if !the_option.is_found() {
        let name = option.to_string();
        let value = !engine.context.get_option(&name);
        engine.set_option(&name, value);
        return;
    }
    if the_option.kind == SwitchType::RadioGroup {
        // 先找组内当前选中的那一项（可能一个都没选 —— C++ 视为非法状态）
        let selected_index = the_option
            .group
            .iter()
            .position(|name| engine.context.get_option(name));
        match selected_index {
            Some(index) => {
                let current = SwitchOption {
                    option_index: index,
                    option_name: the_option.group[index].clone(),
                    ..the_option.clone()
                };
                let next = switches.cycle(&current);
                if next.is_found() {
                    radio_select_option(engine, &next);
                }
            }
            // 非法状态（谁都没选）：直接选中本次指定的那一项
            None => radio_select_option(engine, &the_option),
        }
    } else {
        let value = !engine.context.get_option(&the_option.option_name);
        engine.set_option(&the_option.option_name, value);
    }
}

/// C++ `set_option`。
fn set_option(engine: &mut Engine, option: &str) {
    let switches = Switches::new(&engine.schema.config);
    let the_option = switches.option_by_name(option);
    if the_option.is_found() && the_option.kind == SwitchType::RadioGroup {
        radio_select_option(engine, &the_option);
    } else {
        engine.set_option(option, true);
    }
}

/// C++ `unset_option`。
fn unset_option(engine: &mut Engine, option: &str) {
    let switches = Switches::new(&engine.schema.config);
    let the_option = switches.option_by_name(option);
    if the_option.is_found() && the_option.kind == SwitchType::RadioGroup {
        if engine.context.get_option(option) {
            let default_option = switches.reset(&the_option);
            if default_option.is_found() {
                radio_select_option(engine, &default_option);
            }
        }
    } else {
        engine.set_option(option, false);
    }
}

/// C++ `select_schema`（`key_binder.cc:148-160`）。
///
/// `.next` 不是方案 id，而是"清单里的下一个"：C++ 临时建一个 `Switcher`
/// 调 `SelectNextSchema()`（`key_binder.cc:155`），走的是方案菜单的第 2 条。
///
/// 两条分支都**只登记**不直接切 —— `key_binder` 自己就在 `processors` 链里，
/// 同步 `apply_schema` 会被遍历结束时的列表归位覆盖掉（见 `Engine::request_schema`）。
fn select_schema(engine: &mut Engine, schema: &str) {
    if schema == ".next" {
        if let Some(next) = engine.next_schema_id() {
            engine.request_schema(next);
        }
        return;
    }
    engine.request_schema(schema.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::key_event::{K_CONTROL_MASK, K_SHIFT_MASK};
    use serde_json::json;

    /// 翻页键只能是 `-`/`=`：选候选键 `.`/`,`/`[`/`]` 绝不能被内置翻页吞掉。
    /// 2026-12-08 回归：上一版误把 `.`/`,` 当翻页，毁掉第 4/5 候选上屏。
    #[test]
    fn symbol_builtin_page_only_minus_equal() {
        assert_eq!(symbol_builtin_page(b'=' as u32), Some(XK_PAGE_DOWN));
        assert_eq!(symbol_builtin_page(b'-' as u32), Some(XK_PAGE_UP));
        // 选候选键 / 普通字符一律不拦截
        for ch in [b'.', b',', b'[', b']', b'/', b';', b'\'', b'a'] {
            assert_eq!(symbol_builtin_page(ch as u32), None, ".{} 不能当翻页", ch as char);
        }
    }

    /// 符号候选分页例外：只给超一页的 punct 段补 paging 条件。
    #[test]
    fn symbol_paging_only_for_multipage_punct_segment() {
        // /xl 有 24 个候选，page_size=10：首次按 = 就该能翻页
        assert!(symbol_paging_needed(true, false, true));
        // 一页装得下：不能抢 - / =（更不能抢选候选的 , / .）
        assert!(!symbol_paging_needed(true, false, false));
        // 普通五笔候选即使超页也不走这条例外
        assert!(!symbol_paging_needed(false, false, true));
        // 已打过 paging 由原逻辑负责，不重复补
        assert!(!symbol_paging_needed(true, true, true));
    }

    fn engine_with_config(config: serde_json::Value) -> Engine {
        let mut engine = Engine::empty_for_test();
        engine.schema = std::sync::Arc::new(crate::engine::schema::Schema::from_config_for_test(config));
        engine
    }

    fn base_config() -> serde_json::Value {
        json!({
            "switches": [
                { "name": "ascii_mode", "reset": 0 },
                { "options": ["zh_simp", "zh_trad"], "reset": 0 },
                { "name": "full_shape" }
            ],
            "key_binder": {
                "bindings": [
                    { "when": "always", "accept": "Control+period", "toggle": "full_shape" },
                    { "when": "has_menu", "accept": "minus", "send": "Page_Up" },
                    { "when": "always", "accept": "Control+minus", "toggle": "@1" }
                ]
            }
        })
    }

    #[test]
    fn toggle_flips_a_plain_option() {
        let mut engine = engine_with_config(base_config());
        let mut binder = KeyBinder::new(&engine.schema.config);
        let key = KeyEvent::parse("Control+period").unwrap();
        assert_eq!(key.keycode, b'.' as u32);
        assert_eq!(key.modifier & K_CONTROL_MASK, K_CONTROL_MASK);

        assert!(!engine.context.get_option("full_shape"));
        assert_eq!(
            binder.process_key_event(&mut engine, &key),
            ProcessResult::Accepted
        );
        assert!(engine.context.get_option("full_shape"));
    }

    #[test]
    fn toggle_cycles_a_radio_group() {
        let mut engine = engine_with_config(base_config());
        let mut binder = KeyBinder::new(&engine.schema.config);
        let key = KeyEvent::parse("Control+minus").unwrap();
        binder.process_key_event(&mut engine, &key);
        assert!(engine.context.get_option("zh_simp"), "第一项应被选中");
        binder.process_key_event(&mut engine, &key);
        assert!(engine.context.get_option("zh_trad"), "应切到第二项");
        assert!(!engine.context.get_option("zh_simp"), "单选组应互斥");
    }

    #[test]
    fn bindings_are_checked_in_condition_order() {
        // 同一个键绑两条不同 when：按 Predicting < Paging < HasMenu < Composing < Always
        let config = json!({
            "key_binder": {
                "bindings": [
                    { "when": "always", "accept": "F1", "set_option": "loose" },
                    { "when": "composing", "accept": "F1", "set_option": "tight" }
                ]
            }
        });
        let mut engine = engine_with_config(config);
        let mut binder = KeyBinder::new(&engine.schema.config);
        let key = KeyEvent::parse("F1").unwrap();
        // 空输入 → 只有 always 成立
        binder.process_key_event(&mut engine, &key);
        assert!(engine.context.get_option("loose"));
        assert!(!engine.context.get_option("tight"));

        // 进入组字态 → composing 优先（它排在 always 前面）
        engine.context.push_input_str("abc");
        engine.set_option("loose", false);
        let mut binder = KeyBinder::new(&engine.schema.config);
        binder.process_key_event(&mut engine, &key);
        assert!(engine.context.get_option("tight"), "composing 绑定应优先");
        assert!(!engine.context.get_option("loose"));
    }

    #[test]
    fn unbound_key_is_noop() {
        let mut engine = engine_with_config(base_config());
        let mut binder = KeyBinder::new(&engine.schema.config);
        let key = KeyEvent::parse("F12").unwrap();
        assert_eq!(
            binder.process_key_event(&mut engine, &key),
            ProcessResult::Noop
        );
    }

    /// fix32：绑定键匹配改 (keycode, modifier) 字段比较后的等价性与 Shift 字母归一。
    #[test]
    fn same_binding_key_matches_fields_and_shift_case_fold() {
        // 精确相等
        let bound = KeyEvent::new(b'p' as u32, K_CONTROL_MASK | K_SHIFT_MASK);
        assert!(same_binding_key(&bound, &bound));
        // Ctrl+Shift+P（大写绑定）应匹配小写 p + Shift 的事件（大小写归一）
        let upper = KeyEvent::new(b'P' as u32, K_CONTROL_MASK | K_SHIFT_MASK);
        let lower = KeyEvent::new(b'p' as u32, K_CONTROL_MASK | K_SHIFT_MASK);
        assert!(same_binding_key(&upper, &lower));
        assert!(same_binding_key(&lower, &upper));
        // 无 Shift 不归一
        assert!(!same_binding_key(&upper, &KeyEvent::new(b'p' as u32, K_CONTROL_MASK)));
        // 不同修饰位不同键
        assert!(!same_binding_key(&bound, &KeyEvent::new(b'p' as u32, K_CONTROL_MASK)));
        assert!(!same_binding_key(&bound, &KeyEvent::new(b'q' as u32, K_CONTROL_MASK | K_SHIFT_MASK)));
    }
}
