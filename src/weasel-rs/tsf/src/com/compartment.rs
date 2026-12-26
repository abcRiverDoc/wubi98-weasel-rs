//! 标准 TSF Compartment（中英模式）双向同步。
//!
//! ## 背景
//!
//! C++ 版里 `CCompartmentEventSink::_Advise` 只有声明没有调用方：
//! 服务端状态变了会写 compartment（单向），但**系统/宿主改了中英（Ctrl+空格 等）
//! 输入法完全不知道** —— 当年「Ctrl+空格 切英文后切不回来」就是这个缺口。
//!
//! fix37 按 ksqsf/weasel-rs `mode_sync` + `input_mode` 的机制补齐双向链路
//! （**只学机制自己实现**）：
//!
//! * **宿主 → 输入法**：`OnChange` 回调里读标准 compartment
//!   （`KEYBOARD_OPENCLOSE` + `KEYBOARD_INPUTMODE_CONVERSION` 的 `NATIVE` 位），
//!   与当前前端状态不一致就记下"待处理宿主模式"；下一次按键最前面由
//!   `com::apply_host_mode` 消费 → `set_ascii` 让引擎跟上。
//!   `OnChange` 里**不做任何 RPC / 不写回**：避免重入 `SetValue` 自激与跨线程借用。
//! * **输入法 → 宿主**：前端每次模式变化都 `publish_ascii_mode` → `write_mode`
//!   把值写回标准 compartment（切英文只清 `NATIVE`、保留全角等其他位；切回中文先
//!   确保键盘打开再置 `NATIVE`）。自身写入会被 `OnChange` 回读，用"期望值窗口"识别
//!   并忽略，避免自己把自己翻回去。
//!
//! `[TF_CONVERSIONMODE_NATIVE]`=0 且键盘开着 = 英文；`OPENCLOSE=0` 也按英文处理
//! （宿主认为输入法已关闭，按键会直通）。

#![allow(non_snake_case)]

use std::sync::atomic::{AtomicI8, AtomicU64, Ordering};

use windows::core::{implement, Interface, Result};
use windows::Win32::UI::TextServices::{
    ITfCompartmentEventSink, ITfCompartmentEventSink_Impl, ITfCompartmentMgr, ITfThreadMgr,
    GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION, GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
};

/// `TF_CONVERSIONMODE_NATIVE`（windows crate 里是 u32 常量；这里按位存 i32）。
const NATIVE_BIT: i32 = 0x0001;

/// 待处理的宿主模式：-1 = 没有；0 = 中文；1 = 英文。
static HOST_MODE_PENDING: AtomicI8 = AtomicI8::new(-1);
/// 最近一次自身写入的目标（-1 = 本宿主周期尚未写过；0 中文；1 英文）。
///
/// fix40 修正：原实现用「800ms 时间窗」判定自身回读，窗口一过，自身写入留下的
/// compartment 值（例如英文态的 `NATIVE` 清零）会被再次回读成「宿主想要英文」，
/// 每键把引擎强行翻回英文 —— 表现为中英锁死英文、圆点长期蓝色（用户反馈
/// 「红点没出现」）。现在改为**值匹配**：只要回读值等于本进程最后一次写入的目标，
/// 无论多久都视为自身回读；只有不同值才当作宿主主动改模式。
/// 新宿主会话（未写过）时的初始 compartment 值不可信（可能是上一个进程留下的），
/// 不据此改引擎，等自身首次写回后恢复同步。
static EXPECT_ASCII: AtomicI8 = AtomicI8::new(-1);

/// 换宿主 / 停用：清掉上一宿主的期望值与待处理模式（避免残留状态影响下一个宿主）。
pub fn reset_sync_state() {
    EXPECT_ASCII.store(-1, Ordering::SeqCst);
    HOST_MODE_PENDING.store(-1, Ordering::SeqCst);
}

/// 由 `(open, conversion)` 推出宿主想要的中英模式：`Some(true)` = 英文，`None` = 读不到。
///
/// * `open == Some(0)`：宿主认为键盘关闭 → 英文（按键直通）；
/// * 否则看 `conversion` 的 `NATIVE` 位：置位 = 中文，清零 = 英文。
pub fn host_ascii(open: Option<i32>, conversion: Option<i32>) -> Option<bool> {
    if open == Some(0) {
        return Some(true);
    }
    conversion.map(|c| (c & NATIVE_BIT) == 0)
}

/// 把当前 conversion 值改成目标模式对应值：切英文清 NATIVE、切中文置 NATIVE，
/// 其余位（全角/半角、符号等）原样保留。返回 `(新值, 是否需要写)`。
pub fn next_conversion(cur: i32, ascii: bool) -> (i32, bool) {
    let want = if ascii { cur & !NATIVE_BIT } else { cur | NATIVE_BIT };
    (want, want != cur)
}

/// 记录"宿主改了模式"（供 `apply_host_mode` 消费）。自身写入的期望值回读直接忽略。
fn record_host_mode(host_ascii: bool) {
    let exp = EXPECT_ASCII.load(Ordering::SeqCst);
    // 本宿主周期尚未写回：初始值不可信（可能是上一个进程留下的英文态），不据此改引擎。
    if exp < 0 {
        return;
    }
    // 回读值等于自身最后一次写入的目标 → 自身 SetValue 触发的 OnChange，忽略（不限时间）。
    if (host_ascii as i8) == exp {
        return;
    }
    // 宿主主动改成了不同模式：清掉期望、记下待处理，让引擎跟上。
    EXPECT_ASCII.store(-1, Ordering::SeqCst);
    HOST_MODE_PENDING.store(host_ascii as i8, Ordering::SeqCst);
}

/// 宿主明确关闭键盘（`OPENCLOSE=0`，如 Ctrl+空格）：无论期望值如何都按宿主意图处理。
fn force_host_mode(host_ascii: bool) {
    EXPECT_ASCII.store(-1, Ordering::SeqCst);
    HOST_MODE_PENDING.store(host_ascii as i8, Ordering::SeqCst);
}

/// 取出待处理的宿主模式（没有返回 None）。
pub fn take_host_mode() -> Option<bool> {
    match HOST_MODE_PENDING.swap(-1, Ordering::SeqCst) {
        1 => Some(true),
        0 => Some(false),
        _ => None,
    }
}

/// 服务端未就绪时把宿主模式放回去，下一次按键再消费。
pub fn restore_host_mode(ascii: bool) {
    HOST_MODE_PENDING.store(ascii as i8, Ordering::SeqCst);
}

/// 读 compartment 的 `VT_I4` 值；类型不对 / 失败返回 None。
unsafe fn read_i32(comp: &windows::Win32::UI::TextServices::ITfCompartment) -> Option<i32> {
    use windows::Win32::System::Variant::{VariantClear, VT_I4};
    let mut cur = comp.GetValue().ok()?;
    let val = {
        let inner = &*cur.Anonymous.Anonymous;
        if inner.vt.0 == VT_I4.0 {
            Some(inner.Anonymous.lVal)
        } else {
            None
        }
    };
    let _ = VariantClear(&mut cur);
    val
}

unsafe fn set_i32(
    comp: &windows::Win32::UI::TextServices::ITfCompartment,
    client_id: u32,
    val: i32,
) -> bool {
    let v = windows::Win32::System::Variant::VARIANT::from(val);
    comp.SetValue(client_id, &v).is_ok()
}

/// 读标准 compartment 当前的 (open, conversion) 原始值。
unsafe fn read_compartments(thread_mgr: &ITfThreadMgr) -> (Option<i32>, Option<i32>) {
    let Some(mgr) = thread_mgr.cast::<ITfCompartmentMgr>().ok() else {
        return (None, None);
    };
    let open = mgr
        .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_OPENCLOSE)
        .ok()
        .and_then(|c| read_i32(&c));
    let conversion = mgr
        .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION)
        .ok()
        .and_then(|c| read_i32(&c));
    (open, conversion)
}

/// 观察到的中英状态：`true` = 英文（`TF_CONVERSIONMODE_NATIVE` 位被清 / 键盘关闭）。
#[implement(ITfCompartmentEventSink)]
pub struct CompartmentSink {
    thread_mgr: ITfThreadMgr,
}

impl CompartmentSink {
    pub fn new(thread_mgr: &ITfThreadMgr) -> Self {
        Self {
            thread_mgr: thread_mgr.clone(),
        }
    }
}

#[allow(non_snake_case)]
impl ITfCompartmentEventSink_Impl for CompartmentSink_Impl {
    fn OnChange(&self, guid: *const windows::core::GUID) -> Result<()> {
        crate::guarded!("Compartment.OnChange", Ok(()), {
            if guid.is_null() {
                return Ok(());
            }
            let changed = unsafe { *guid };
            // fix37：读宿主当前模式并记下（不在回调里做 RPC / 写回）。
            // fix40：区分「宿主明确关键盘」与「conversion 变化」；后者要过滤自身回读
            // 与未写回前的初始值，避免锁死英文。
            let (open, conversion) = unsafe { read_compartments(&self.thread_mgr) };
            if open == Some(0) {
                force_host_mode(true);
                crate::com::log_line(&format!(
                    "Compartment.OnChange guid1=0x{:08x} 宿主关闭键盘 → 英文",
                    changed.data1
                ));
            } else if let Some(c) = conversion {
                let ascii = (c & NATIVE_BIT) == 0;
                record_host_mode(ascii);
                crate::com::log_line(&format!(
                    "Compartment.OnChange guid1=0x{:08x} conv=0x{c:x} host_ascii={ascii}",
                    changed.data1
                ));
            } else {
                crate::com::log_line(&format!(
                    "Compartment.OnChange guid1=0x{:08x} 读不到模式",
                    changed.data1
                ));
            }
            Ok(())
        })
    }
}

/// 订阅标准 compartment 变化（OPENCLOSE + CONVERSION，两个都要）。
pub fn advise(thread_mgr: &ITfThreadMgr) -> bool {
    use windows::Win32::UI::TextServices::ITfSource;
    unsafe {
        let Ok(mgr) = thread_mgr.cast::<ITfCompartmentMgr>() else {
            return false;
        };
        let mut ok_count = 0;
        for guid in [
            GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION,
            GUID_COMPARTMENT_KEYBOARD_OPENCLOSE,
        ] {
            let Ok(comp) = mgr.GetCompartment(&guid) else {
                continue;
            };
            let Ok(source) = comp.cast::<ITfSource>() else {
                continue;
            };
            let sink: ITfCompartmentEventSink = CompartmentSink::new(thread_mgr).into();
            match source.AdviseSink(&ITfCompartmentEventSink::IID, &sink) {
                Ok(cookie) => {
                    crate::com::log_line(&format!(
                        "Compartment advise ok guid1=0x{:08x} cookie={cookie}",
                        guid.data1
                    ));
                    ok_count += 1;
                }
                Err(e) => {
                    crate::com::log_line(&format!("Compartment advise 失败: {e}"));
                }
            }
        }
        ok_count > 0
    }
}

/// 确保「键盘开关隔间」处于打开状态（`GUID_COMPARTMENT_KEYBOARD_OPENCLOSE = 1`）。
///
/// TSF 有这个全局状态：为 0 时系统认为输入法已关闭（相当于英文态），按键直通宿主。
pub fn ensure_keyboard_open(thread_mgr: &ITfThreadMgr, client_id: u32) -> bool {
    unsafe {
        let Ok(mgr) = thread_mgr.cast::<ITfCompartmentMgr>() else {
            crate::com::log_event("键盘隔间: cast ITfCompartmentMgr 失败");
            return false;
        };
        let Ok(comp) = mgr.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_OPENCLOSE) else {
            crate::com::log_event("键盘隔间: GetCompartment 失败");
            return false;
        };
        // 先读，避免无谓写入（写入会触发 OnChange）。
        if read_i32(&comp).is_some_and(|v| v != 0) {
            return true;
        }
        if set_i32(&comp, client_id, 1) {
            crate::com::log_event("键盘隔间: 已打开（SetValue=1）");
            true
        } else {
            crate::com::log_event("键盘隔间: SetValue 失败");
            false
        }
    }
}

/// 把前端当前中英模式写回标准 compartment（fix37：双向同步的"回写"半边）。
///
/// 写英文：只清 `NATIVE`（不关闭键盘，保留宿主开关键盘时的恢复行为）。
/// 写中文：**先**确保键盘打开（`OPENCLOSE=1`），**再**置 `NATIVE` —— 顺序反了
/// 会出现一帧「键盘关 + NATIVE 已置」的中间态被 OnChange 读成英文。
pub fn write_mode(thread_mgr: &ITfThreadMgr, client_id: u32, ascii: bool) {
    // 记录期望值：写下去触发的 OnChange 回读会被 record_host_mode 忽略（值匹配，不限时间）。
    EXPECT_ASCII.store(ascii as i8, Ordering::SeqCst);
    unsafe {
        let Ok(mgr) = thread_mgr.cast::<ITfCompartmentMgr>() else {
            return;
        };
        if !ascii {
            ensure_keyboard_open(thread_mgr, client_id);
        }
        if let Ok(comp) = mgr.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION) {
            let cur = read_i32(&comp).unwrap_or(0);
            let (want, need) = next_conversion(cur, ascii);
            if need {
                if set_i32(&comp, client_id, want) {
                    crate::com::log_line(&format!("隔间回写: conversion 0x{cur:x}→0x{want:x} ascii={ascii}"));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_mode_derivation() {
        // 键盘开着 + NATIVE 置位 = 中文
        assert_eq!(host_ascii(Some(1), Some(1)), Some(false));
        // 键盘开着 + NATIVE 清零 = 英文
        assert_eq!(host_ascii(Some(1), Some(0)), Some(true));
        // 键盘关 = 英文（无论 conversion）
        assert_eq!(host_ascii(Some(0), Some(1)), Some(true));
        assert_eq!(host_ascii(Some(0), None), Some(true));
        // 读不到 conversion 且键盘没关 → 未知
        assert_eq!(host_ascii(None, None), None);
        assert_eq!(host_ascii(Some(1), None), None);
    }

    #[test]
    fn next_conversion_preserves_other_flags() {
        // 切英文只清 NATIVE，全角位保留
        let (v, need) = next_conversion(0x0001 | 0x0008, true);
        assert_eq!(v, 0x0008);
        assert!(need);
        // 已经是英文 → 不需要写
        assert_eq!(next_conversion(0x0008, true), (0x0008, false));
        // 切中文置 NATIVE，全角位保留
        let (v, need) = next_conversion(0x0008, false);
        assert_eq!(v, 0x0009);
        assert!(need);
        // 已经是中文 → 不需要写
        assert_eq!(next_conversion(0x0009, false), (0x0009, false));
    }

    #[test]
    fn pending_host_mode_roundtrip_and_self_write_ignored() {
        // 清空全局状态
        reset_sync_state();
        assert_eq!(take_host_mode(), None);

        // fix40：本宿主周期尚未写回时的初始/外来值不可信 → 不改引擎（修锁死英文）
        record_host_mode(true);
        assert_eq!(take_host_mode(), None);

        // 自身写入英文后的回读 → 忽略（不限时间，原 800ms 窗口已去掉）
        EXPECT_ASCII.store(1, Ordering::SeqCst);
        record_host_mode(true);
        assert_eq!(take_host_mode(), None);

        // 宿主主动改成中文（与期望不同）→ 以宿主为准，并清掉期望
        record_host_mode(false);
        assert_eq!(take_host_mode(), Some(false));
        assert_eq!(EXPECT_ASCII.load(Ordering::SeqCst), -1);

        // 宿主明确关键盘（OPENCLOSE=0）→ 即使没有期望也按宿主意图处理
        reset_sync_state();
        force_host_mode(true);
        assert_eq!(take_host_mode(), Some(true));

        reset_sync_state();
    }

    #[test]
    fn restore_puts_pending_back() {
        HOST_MODE_PENDING.store(-1, Ordering::SeqCst);
        restore_host_mode(true);
        assert_eq!(take_host_mode(), Some(true));
    }
}
