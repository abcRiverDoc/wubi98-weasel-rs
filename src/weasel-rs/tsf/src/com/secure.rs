//! 密码 / 隐私输入框探测（2026-12-24 fix37，借鉴 ksqsf/weasel-rs `secure_input` 机制，
//! **只学机制自己实现**）。
//!
//! ## 为什么需要
//!
//! 此前整个前端没有任何 InputScope 处理：在密码框里照样组字、弹候选、记打字统计、
//! 走 AI 补全、写覆盖库学习。既是功能不对（密码框里不该弹中文候选），也是隐私缺口。
//!
//! ## 三种判定
//!
//! * [`SECURE`]：密码 / PIN 输入范围（`IS_PASSWORD` / `IS_NUMERIC_PASSWORD` /
//!   `IS_NUMERIC_PIN` / `IS_ALPHANUMERIC_PIN(_SET)`），或宿主在该 context 禁用了 TIP
//!   （`GUID_COMPARTMENT_KEYBOARD_DISABLED` / `GUID_COMPARTMENT_EMPTYCONTEXT`）
//!   → 按键全部直通宿主：不组字、不出候选、不记统计、不调 AI、不写覆盖库。
//! * [`PRIVATE`]：应用要求不记录输入内容（如浏览器无痕窗口的 `IS_PRIVATE` 输入框）
//!   → 输入法照常工作，但通知服务端开启 `private_mode`：引擎不学词、服务端不写调序
//!   覆盖记录、不记 AI 历史。
//! * [`NORMAL`] / [`UNAVAILABLE`]：普通输入框 / 读不到（按普通处理，绝不让输入法整体失效）。
//!
//! ## 探测方式
//!
//! 只读同步编辑会话（`TF_ES_READ | TF_ES_SYNC`）：取当前选区 range → 读
//! `GUID_PROP_INPUTSCOPE` 属性 → `ITfInputScope::GetInputScopes`。结果按 context 指针
//! 缓存 500ms（同 context 切隐私模式/显示密码后最多 0.5s 生效），切焦点、停用时清空。

#![allow(non_snake_case)]

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use windows::core::{implement, GUID, Interface, Result};
use windows::Win32::Foundation::RECT;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::{VariantClear, VARIANT, VT_I4, VT_UNKNOWN};
use windows::Win32::UI::TextServices::{
    InputScope, ITfCompartmentMgr, ITfContext, ITfEditSession, ITfEditSession_Impl, ITfInputScope,
    ITfRange, TF_ES_READ, TF_ES_SYNC, TF_SELECTION, GUID_COMPARTMENT_EMPTYCONTEXT,
    GUID_COMPARTMENT_KEYBOARD_DISABLED, GUID_PROP_INPUTSCOPE, IS_ALPHANUMERIC_PIN,
    IS_ALPHANUMERIC_PIN_SET, IS_NUMERIC_PASSWORD, IS_NUMERIC_PIN, IS_PASSWORD, IS_PRIVATE,
};

/// 读不到 InputScope（未提供 / 尚未就绪 / 读写失败）：按普通输入框处理。
pub const UNAVAILABLE: u8 = 0;
/// 普通输入框。
pub const NORMAL: u8 = 1;
/// 密码 / PIN 框，或宿主在该 context 禁用 TIP：按键直通。
pub const SECURE: u8 = 2;
/// 要求不记录输入内容的输入框（如无痕窗口）：照常输入但不学习。
pub const PRIVATE: u8 = 3;

/// 探测结果缓存时长（毫秒）。
const CACHE_TTL_MS: u128 = 500;
/// 输入范围数组上限，超过视为宿主返回异常。
const MAX_INPUT_SCOPES: u32 = 64;

/// 当前焦点是否处于隐私输入框（供 AI 轮询线程 / 统计共用）。
static PRIVATE_NOW: AtomicBool = AtomicBool::new(false);

/// 当前是否隐私输入框（不含"读不到"的保守处理；读不到不拦截输入法）。
pub fn is_private_now() -> bool {
    PRIVATE_NOW.load(Ordering::Relaxed)
}

/// 由按键回调按最新探测结果更新（进入/离开隐私框时切换）。
pub fn set_private_now(on: bool) {
    PRIVATE_NOW.store(on, Ordering::Relaxed);
}

thread_local! {
    /// (context 指针, 探测时刻, 判定结果)。仅本线程（TSF 回调线程）使用。
    static CACHE: RefCell<Option<(isize, std::time::Instant, u8)>> = const { RefCell::new(None) };
}

/// 切焦点 / 停用时清空缓存：下一个输入框重新探测。
pub fn reset() {
    CACHE.with(|c| *c.borrow_mut() = None);
}

/// 探测当前 context 的输入框类型（带 500ms 缓存）。`None` 按 UNAVAILABLE 处理。
pub fn field_kind(ctx: Option<&ITfContext>) -> u8 {
    let Some(ctx) = ctx else {
        return UNAVAILABLE;
    };
    let key = Interface::as_raw(ctx) as isize;
    let now = std::time::Instant::now();
    let cached = CACHE.with(|c| *c.borrow());
    if let Some((k, t, kind)) = cached {
        if k == key && now.duration_since(t).as_millis() < CACHE_TTL_MS {
            return kind;
        }
    }
    let kind = probe(ctx);
    CACHE.with(|c| *c.borrow_mut() = Some((key, now, kind)));
    kind
}

fn probe(ctx: &ITfContext) -> u8 {
    // ① 宿主在该 context 明确禁用键盘 TIP（KEYBOARD_DISABLED / EMPTYCONTEXT）→ 直通。
    if context_flag(ctx, &GUID_COMPARTMENT_KEYBOARD_DISABLED)
        || context_flag(ctx, &GUID_COMPARTMENT_EMPTYCONTEXT)
    {
        return SECURE;
    }
    // ② 只读编辑会话里读 InputScope。
    query_input_scope(ctx).unwrap_or(UNAVAILABLE)
}

/// 读 context 级 TSF compartment 的布尔值；缺失 / 格式异常按未设置（false）处理。
fn context_flag(ctx: &ITfContext, guid: &GUID) -> bool {
    unsafe {
        let Ok(mgr) = ctx.cast::<ITfCompartmentMgr>() else {
            return false;
        };
        let Ok(comp) = mgr.GetCompartment(guid) else {
            return false;
        };
        let Ok(mut value) = comp.GetValue() else {
            return false;
        };
        let on = {
            let inner = &*value.Anonymous.Anonymous;
            inner.vt == VT_I4 && inner.Anonymous.lVal != 0
        };
        let _ = VariantClear(&mut value);
        on
    }
}

/// 只读探测会话：把判定结果写进 `result`。
#[implement(ITfEditSession)]
struct ScopeSession {
    context: ITfContext,
    result: Arc<Mutex<Option<u8>>>,
}

#[allow(non_snake_case)]
impl ITfEditSession_Impl for ScopeSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        crate::guarded!("secure.DoEditSession", Ok(()), {
            let kind = read_scope_with_cookie(&self.context, ec);
            if let Ok(mut g) = self.result.lock() {
                *g = kind;
            }
            Ok(())
        })
    }
}

/// 同步只读探测一次。查询失败 / 宿主不提供 InputScope 返回 None。
fn query_input_scope(ctx: &ITfContext) -> Option<u8> {
    let result = Arc::new(Mutex::new(None));
    let session: ITfEditSession = ScopeSession {
        context: ctx.clone(),
        result: result.clone(),
    }
    .into();
    let tid = crate::com::TF_CLIENT_ID.load(Ordering::Relaxed);
    if tid == 0 {
        return None;
    }
    let hr = unsafe { ctx.RequestEditSession(tid, &session, TF_ES_READ | TF_ES_SYNC) };
    if hr.is_err() {
        return None;
    }
    let value = match result.lock() {
        Ok(mut g) => g.take(),
        Err(_) => None,
    };
    value
}

fn read_scope_with_cookie(ctx: &ITfContext, ec: u32) -> Option<u8> {
    unsafe {
        let mut sel = [TF_SELECTION::default()];
        let mut fetched = 0u32;
        if ctx.GetSelection(ec, 0, &mut sel, &mut fetched).is_err() || fetched == 0 {
            return None;
        }
        let range: ITfRange = {
            let inner = &*sel[0].range;
            inner.clone()?
        };
        let prop = ctx.GetAppProperty(&GUID_PROP_INPUTSCOPE).ok()?;
        let mut value: VARIANT = prop.GetValue(ec, &range).ok()?;
        let unknown: Option<windows::core::IUnknown> = {
            let inner = &*value.Anonymous.Anonymous;
            if inner.vt == VT_UNKNOWN {
                (*inner.Anonymous.punkVal).clone()
            } else {
                None
            }
        };
        let _ = VariantClear(&mut value);
        let Some(unknown) = unknown else {
            return Some(UNAVAILABLE);
        };
        let Ok(scope) = unknown.cast::<ITfInputScope>() else {
            return Some(UNAVAILABLE);
        };
        let mut ptr: *mut InputScope = std::ptr::null_mut();
        let mut count = 0u32;
        let get = scope.GetInputScopes(&mut ptr, &mut count);
        if get.is_err() {
            if !ptr.is_null() {
                CoTaskMemFree(Some(ptr as *const core::ffi::c_void));
            }
            return Some(UNAVAILABLE);
        }
        let kind = if count > MAX_INPUT_SCOPES || (count != 0 && ptr.is_null()) {
            UNAVAILABLE
        } else if count == 0 {
            NORMAL
        } else {
            let values = std::slice::from_raw_parts(ptr, count as usize);
            classify(values)
        };
        if !ptr.is_null() {
            CoTaskMemFree(Some(ptr as *const core::ffi::c_void));
        }
        Some(kind)
    }
}

/// 只认密码 / PIN 类输入范围；无痕等隐私范围不算密码，只标记为 PRIVATE。
fn classify(values: &[InputScope]) -> u8 {
    if values.iter().any(|v| {
        matches!(
            *v,
            IS_PASSWORD | IS_NUMERIC_PASSWORD | IS_NUMERIC_PIN | IS_ALPHANUMERIC_PIN | IS_ALPHANUMERIC_PIN_SET
        )
    }) {
        SECURE
    } else if values.contains(&IS_PRIVATE) {
        PRIVATE
    } else {
        NORMAL
    }
}

/// 屏幕矩形是否可信：任意一块显示器内、尺寸合理（防止把整屏大框当锚点）。
/// 2026-12-24 fix37：原 `marked_rect_trustworthy` 只按主屏尺寸判断，会把
/// 左侧/上方副屏（负坐标）或副屏右缘的合法矩形误杀；改为按显示器边界判定。
pub fn rect_on_some_monitor(rc: &RECT) -> bool {
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONULL,
    };
    if rc.right <= rc.left || rc.bottom <= rc.top {
        return false;
    }
    let w = (rc.right - rc.left) as i64;
    let h = (rc.bottom - rc.top) as i64;
    // 单个字符/一行的锚点不可能超过 4 屏宽高（防整块客户区大框）。
    if w > 8192 || h > 4096 {
        return false;
    }
    unsafe {
        let mon = MonitorFromRect(rc, MONITOR_DEFAULTTONULL);
        if mon.0.is_null() {
            return false;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(mon, &mut info).as_bool()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_scopes_are_secure() {
        for s in [
            IS_PASSWORD,
            IS_NUMERIC_PASSWORD,
            IS_NUMERIC_PIN,
            IS_ALPHANUMERIC_PIN,
            IS_ALPHANUMERIC_PIN_SET,
        ] {
            assert_eq!(classify(&[s]), SECURE, "scope {:?}", s);
            assert_eq!(classify(&[IS_DEFAULT_SCOPE, s]), SECURE);
        }
    }

    #[test]
    fn private_scope_is_private_not_secure() {
        assert_eq!(classify(&[IS_PRIVATE]), PRIVATE);
        assert_eq!(classify(&[IS_DEFAULT_SCOPE, IS_PRIVATE]), PRIVATE);
        // 同时是密码 + 隐私 → 直通优先
        assert_eq!(classify(&[IS_PASSWORD, IS_PRIVATE]), SECURE);
    }

    #[test]
    fn normal_scope_is_normal() {
        assert_eq!(classify(&[IS_DEFAULT_SCOPE]), NORMAL);
        assert_eq!(classify(&[IS_EMAIL_SMTPEMAILADDRESS]), NORMAL);
        assert_eq!(classify(&[]), NORMAL);
    }

    #[test]
    fn private_flag_roundtrip() {
        set_private_now(true);
        assert!(is_private_now());
        set_private_now(false);
        assert!(!is_private_now());
    }

    #[test]
    fn rect_validation_rejects_garbage() {
        // 空矩形 / 负宽高
        assert!(!rect_on_some_monitor(&RECT { left: 10, top: 10, right: 10, bottom: 20 }));
        // 超大框（整块客户区）
        assert!(!rect_on_some_monitor(&RECT { left: 0, top: 0, right: 9000, bottom: 10 }));
        // 正常一行字高矩形在 0,0 屏上必然落在某块显示器内
        assert!(rect_on_some_monitor(&RECT { left: 100, top: 100, right: 108, bottom: 120 }));
    }

    const IS_DEFAULT_SCOPE: InputScope = InputScope(0);
    const IS_EMAIL_SMTPEMAILADDRESS: InputScope = InputScope(5);
}
