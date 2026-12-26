//! 上屏：把服务端返回的 `commit` 文本写进应用。
//!
//! TSF 写文档必须走编辑会话（`ITfEditSession`）：`ITfContext::RequestEditSession`
//! 把请求排进文档编辑队列，系统在合适时机回调 `DoEditSession`，
//! 那时才允许改文档。直接在按键回调里改会被拒（`TF_E_NOLOCK`）。
//!
//! ## 两个容易踩的签名差异（windows 0.62 实测）
//!
//! * `ITfContext::GetSelection(ec, ulindex, &mut [TF_SELECTION], &mut fetched)`
//!   —— **4 个参数**，要的是 `TF_SELECTION` 数组，不是 `Option<ITfRange>`
//! * `ITfContext::RequestEditSession(tid, &session, flags) -> Result<u32>`
//!   —— **3 个参数**，cookie 是**返回值**不是出参
//!
//! 照 MSDN 的 C++ 签名写会编译不过。

#![allow(non_snake_case)]

use windows::core::{implement, Interface, Result};
use windows::Win32::UI::TextServices::{
    ITfComposition, ITfCompositionSink, ITfCompositionSink_Impl, ITfCompositionView, ITfContext,
    ITfContextComposition, ITfEditSession,
    ITfEditSession_Impl, ITfInsertAtSelection, ITfRange, TF_AE_END, TF_ANCHOR_END,
    TF_ANCHOR_START, TF_ES_READ, TF_ES_READWRITE, TF_ES_SYNC, TF_SELECTION,
    GUID_PROP_ATTRIBUTE, INSERT_TEXT_AT_SELECTION_FLAGS,
};

/// 空文本查询用的 NUL 结尾缓冲区（不是空切片哨兵，也不是 NULL）。
///
/// 借鉴同类 TSF 输入法实机教训：部分 TextStore 即使 `cchText == 0` 也会读取
/// `pchText`，直接传 NULL 会在查询插入点阶段崩溃；而 EmEditor 等宿主反过来
/// 要求真正的 NULL（非空结尾指针会被拒绝 `E_INVALIDARG`）。
/// 因此统一先传合法的空 NUL 缓冲区，失败后再退回 NULL，两类宿主都能兼容。
const EMPTY_QUERY_TEXT: [u16; 1] = [0];

/// 通过 vtable 调用 `ITfInsertAtSelection::InsertTextAtSelection` 做空文本查询。
/// 返回插入点 `ITfRange`；先用合法空缓冲，失败再退回真 NULL。
unsafe fn query_insert_range(
    ins: &ITfInsertAtSelection,
    ec: u32,
    flags: INSERT_TEXT_AT_SELECTION_FLAGS,
) -> Result<ITfRange> {
    use windows::core::{Interface, PCWSTR};
    let vtbl = Interface::vtable(ins);
    let mut out: *mut core::ffi::c_void = std::ptr::null_mut();
    let hr = (vtbl.InsertTextAtSelection)(
        Interface::as_raw(ins),
        ec,
        flags,
        PCWSTR::from_raw(EMPTY_QUERY_TEXT.as_ptr()),
        0,
        &mut out,
    );
    if hr.is_ok() {
        return Ok(<ITfRange as Interface>::from_raw(out));
    }
    // 退回真正的 NULL（EmEditor 等宿主实测只认这个）
    let mut out: *mut core::ffi::c_void = std::ptr::null_mut();
    (vtbl.InsertTextAtSelection)(
        Interface::as_raw(ins),
        ec,
        flags,
        PCWSTR::null(),
        0,
        &mut out,
    )
    .ok()
    .map(|()| <ITfRange as Interface>::from_raw(out))
}

#[cfg(test)]
mod empty_query_text_tests {
    use super::EMPTY_QUERY_TEXT;

    #[test]
    fn empty_query_text_is_nul_terminated_and_non_null() {
        assert_eq!(EMPTY_QUERY_TEXT, [0]);
        assert!(!EMPTY_QUERY_TEXT.as_ptr().is_null());
        // 宿主在 cch=0 时误读 pchText 也应读到空串而非野内存
        assert_eq!(unsafe { *EMPTY_QUERY_TEXT.as_ptr() }, 0);
    }
}

// ---------------------------------------------------------------- 成对符号自动补全
//
// 2026-12-04 用户定案：输入 `(` / `"` / `《` 等成对符号时，一次上屏完整一对，
// 光标停在中间，方便直接继续输入内容。参考 sinstar4.1（启程输入法）的
// `symbol.txt` 里 `$left` 成对标点光标回退思路，只学思路、自己用 Rust + TSF 实现。
//
// 为什么放在 TSF 前端而不是 Rime 引擎：`ITfRange` / `SetSelection` 只有前端拿得到，
// 引擎只负责产出 commit 文本，无法移动宿主光标。
//
// 开关：`WEASEL_AUTO_PAIR=0` 可整体关闭（出问题时的 A/B 回退手段）。

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CaretAdjust {
    None,
    /// 插入串是 `open+close`，光标折回插入串起点（= 两符号之间）。
    ToInsertStart,
    /// 用户又打了右符号：不插字，光标越过我们自动补上的那个右符号。
    ForwardOne,
}

pub(crate) struct PairPlan {
    pub(crate) text: String,
    pub(crate) caret: CaretAdjust,
    /// 吞掉本次输入（只在「越过自动补的右符号」时为真）。
    pub(crate) skip_insert: bool,
}

impl PairPlan {
    fn plain(text: &str) -> Self {
        Self {
            text: text.to_string(),
            caret: CaretAdjust::None,
            skip_insert: false,
        }
    }
}

/// 左符号 → 对应右符号。只放「一个字符上屏」的成对符号。
///
/// 注意：`"` / `'` 走 Rime 的 `pair` 交替机制，第一次产出左引号、第二次产出右引号，
/// 正好与本表的「越过自动补的右符号」配合，不会变成三个引号。
pub(crate) fn auto_pair_open(ch: char) -> Option<char> {
    match ch {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        '<' => Some('>'),
        '（' => Some('）'),
        '［' => Some('］'),
        '【' => Some('】'),
        '〔' => Some('〕'),
        '《' => Some('》'),
        '〈' => Some('〉'),
        '「' => Some('」'),
        '『' => Some('』'),
        '“' => Some('”'),
        '‘' => Some('’'),
        _ => None,
    }
}

fn auto_pair_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("WEASEL_AUTO_PAIR")
            .map(|v| {
                let v = v.to_string_lossy().to_ascii_lowercase();
                v != "0" && v != "false" && v != "off"
            })
            .unwrap_or(true)
    })
}

/// 待越过的右符号：`(ITfContext 裸指针, 右符号 UTF-16, 时间)`。
/// 带上 context 指针，避免 A 窗口补的右符号被 B 窗口的按键吃掉。
static AUTO_PAIR_PENDING: std::sync::Mutex<Option<(usize, u16, std::time::Instant)>> =
    std::sync::Mutex::new(None);

fn pending_lock() -> std::sync::MutexGuard<'static, Option<(usize, u16, std::time::Instant)>> {
    AUTO_PAIR_PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

/// 判断这次输入该怎么处理，并更新"待越过右符号"状态。
/// 中文 commit 和英文原始按键都走这里（同一套 pending 状态机）。
pub(crate) fn plan_insert(context: &ITfContext, text: &str) -> PairPlan {
    if !auto_pair_enabled() || text.is_empty() {
        return PairPlan::plain(text);
    }
    let all: Vec<char> = text.chars().collect();
    let Some(first) = all.first().copied() else {
        return PairPlan::plain(text);
    };
    // 2026-12-04 14:49 用户实测：`/bd` 这类符号码服务端直接 commit 一对
    // （例如 `《》`），但光标停在右半边之后。原来多字符 commit 一律 plain，
    // 完全没有置中。这里识别「左符号 + 其配对右符号」的现成一对，照常
    // 上屏但走两段插入，让光标自然停在两符号之间。
    if all.len() == 2 && auto_pair_open(first) == Some(all[1]) {
        let raw = Interface::as_raw(context) as usize;
        *pending_lock() = Some((raw, all[1] as u16, std::time::Instant::now()));
        return PairPlan {
            text: text.to_string(),
            caret: CaretAdjust::ToInsertStart,
            skip_insert: false,
        };
    }
    if all.len() > 1 {
        // 其它多字符 commit（选词等）一律不参与补全，但会作废待越状态。
        *pending_lock() = None;
        return PairPlan::plain(text);
    }

    let raw = Interface::as_raw(context) as usize;
    if let Some(close) = auto_pair_open(first) {
        *pending_lock() = Some((raw, close as u16, std::time::Instant::now()));
        return PairPlan {
            text: format!("{}{}", first, close),
            caret: CaretAdjust::ToInsertStart,
            skip_insert: false,
        };
    }

    // 任何非配对左符号的 commit 都会作废上一次待越状态（用户已经打了别的内容）。
    let hit = {
        let mut guard = pending_lock();
        let hit = guard.as_ref().is_some_and(|(ctx, close, at)| {
            *ctx == raw && *close == first as u16 && at.elapsed() < std::time::Duration::from_secs(5)
        });
        if guard.is_some() {
            *guard = None;
        }
        hit
    };
    if hit && next_char_after_caret(context) == Some(first as u16) {
        // 只有在光标右边**真的**是我们补的那个符号时才吞键，避免用户移走光标后误跳。
        return PairPlan {
            text: text.to_string(),
            caret: CaretAdjust::ForwardOne,
            skip_insert: true,
        };
    }
    PairPlan::plain(text)
}

/// 只读会话：取光标右侧一个 UTF-16 单元。
fn next_char_after_caret(context: &ITfContext) -> Option<u16> {
    #[implement(ITfEditSession)]
    struct Probe {
        context: ITfContext,
        out: std::sync::Arc<std::sync::Mutex<Option<u16>>>,
    }
    impl ITfEditSession_Impl for Probe_Impl {
        fn DoEditSession(&self, ec: u32) -> Result<()> {
            unsafe {
                let mut sel = [TF_SELECTION::default(); 1];
                let mut fetched = 0u32;
                self.context.GetSelection(ec, 0, &mut sel, &mut fetched)?;
                let slot = std::mem::replace(&mut sel[0].range, std::mem::ManuallyDrop::new(None));
                let Some(range) = std::mem::ManuallyDrop::into_inner(slot) else {
                    return Ok(());
                };
                let probe = range.clone();
                let _ = probe.Collapse(ec, TF_ANCHOR_END);
                let mut moved = 0i32;
                let _ = probe.ShiftEnd(ec, 1, &mut moved, std::ptr::null());
                if moved <= 0 {
                    return Ok(());
                }
                let mut buf = [0u16; 1];
                let mut n = 0u32;
                if probe.GetText(ec, 0, &mut buf, &mut n).is_ok() && n == 1 {
                    if let Ok(mut g) = self.out.lock() {
                        *g = Some(buf[0]);
                    }
                }
            }
            Ok(())
        }
    }
    let out = std::sync::Arc::new(std::sync::Mutex::new(None));
    let session: ITfEditSession = Probe {
        context: context.clone(),
        out: out.clone(),
    }
    .into();
    unsafe {
        context
            .RequestEditSession(
                client_id(),
                &session,
                TF_ES_READ | TF_ES_SYNC,
            )
            .ok()?;
    }
    let value = match out.lock() {
        Ok(mut g) => g.take(),
        Err(e) => e.into_inner().take(),
    };
    value
}

/// 只移动光标、不改文档的编辑会话（吞掉右符号那一步用）。
#[implement(ITfEditSession)]
struct CaretOnlySession {
    context: ITfContext,
    adjust: CaretAdjust,
}

impl ITfEditSession_Impl for CaretOnlySession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        unsafe {
            let mut sel = [TF_SELECTION::default(); 1];
            let mut fetched = 0u32;
            self.context.GetSelection(ec, 0, &mut sel, &mut fetched)?;
            let slot = std::mem::replace(&mut sel[0].range, std::mem::ManuallyDrop::new(None));
            let Some(range) = std::mem::ManuallyDrop::into_inner(slot) else {
                return Ok(());
            };
            if self.adjust == CaretAdjust::ForwardOne {
                let mut moved = 0i32;
                let _ = range.ShiftEnd(ec, 1, &mut moved, std::ptr::null());
                let _ = range.Collapse(ec, TF_ANCHOR_END);
                let _ = set_selection(&self.context, ec, range, TF_AE_END);
                crate::com::log_event("成对符号: 跳过自动补的右符号");
            }
        }
        Ok(())
    }
}

fn request_caret_only(context: &ITfContext, adjust: CaretAdjust) -> bool {
    let session: ITfEditSession = CaretOnlySession {
        context: context.clone(),
        adjust,
    }
    .into();
    unsafe {
        context
            .RequestEditSession(
                client_id(),
                &session,
                TF_ES_READWRITE | TF_ES_SYNC,
            )
            .is_ok()
    }
}

/// 插入完成后把光标放到「一对符号之间」或越过自动补的右符号。
///
/// **2026-12-04 实机教训**：绝不能复用 `InsertTextAtSelection` / 组合返回的那个
/// `inserted` range —— `EndComposition` 之后它已失效，拿它 `Collapse(START)` +
/// `SetSelection` 会把刚插入的文本一起回滚（日志铁证：`期望="（）" 读回=""`）。
/// 改成从 `ITfContext::GetSelection` 重新取一个**全新的、有效的**选区 range
/// （此时光标停在插入串末尾），再 `ShiftStart(-1)` 退到两符号之间。
fn apply_caret_adjust(context: &ITfContext, ec: u32, _inserted: &ITfRange, adjust: CaretAdjust) {
    unsafe {
        if adjust == CaretAdjust::None {
            return;
        }
        // 重新取当前选区，不碰失效的 inserted range。
        let mut sel = [TF_SELECTION::default(); 1];
        let mut fetched = 0u32;
        if context.GetSelection(ec, 0, &mut sel, &mut fetched).is_err() || fetched == 0 {
            crate::com::log_event("成对符号: 取选区失败，放弃光标调整");
            return;
        }
        let slot = std::mem::replace(&mut sel[0].range, std::mem::ManuallyDrop::new(None));
        let Some(r) = std::mem::ManuallyDrop::into_inner(slot) else {
            crate::com::log_event("成对符号: 选区为空，放弃光标调整");
            return;
        };
        match adjust {
            CaretAdjust::None => unreachable!(),
            CaretAdjust::ToInsertStart => {
                // 光标现停在插入串末尾；退 1 格到 "（|）" 中间。
                // 先 Collapse 到 END 确保是插入点，再 ShiftStart 负向移动 start。
                let _ = r.Collapse(ec, TF_ANCHOR_END);
                let mut moved = 0i32;
                if r.ShiftStart(ec, -1, &mut moved, std::ptr::null()).is_ok() && moved < 0 {
                    // ShiftStart 把 start 往回拉了一格，此时 range 是 [起点,末尾]，
                    // 折叠到 START 即光标落在两符号之间。
                    let _ = r.Collapse(ec, TF_ANCHOR_START);
                    if set_selection(context, ec, r, TF_AE_END).is_ok() {
                        crate::com::log_event("成对符号: 插入一对，光标置中");
                    }
                }
            }
            CaretAdjust::ForwardOne => {
                let _ = r.Collapse(ec, TF_ANCHOR_END);
                let mut moved = 0i32;
                if r.ShiftEnd(ec, 1, &mut moved, std::ptr::null()).is_ok()
                    && moved > 0
                    && r.Collapse(ec, TF_ANCHOR_END).is_ok()
                {
                    let _ = set_selection(context, ec, r, TF_AE_END);
                }
            }
        }
    }
}

/// 组合态上屏用的 sink。
///
/// **为什么必须有真对象**（2026-11-26 实测 + 官方文档核实）：
/// * 用户实测：同一个 DLL 在 WorkBuddy（Chromium）里能上屏，EmEditor 不能。
/// * MS 官方博客《Things the Documentation left out》说明：TSF-unaware 的
///   原生编辑器挂了一个 Text Event Sink，`OnEndEdit` 时检查改动过的文本有没有
///   **`GUID_PROP_COMPOSING`** 属性；没有就**立即终止组合**，文字随之回滚。
/// * 这个属性由 `ITfContextComposition::StartComposition` 建立。
/// Chromium 自己实现了一套 `TSFTextStore`（ITextStoreACP），宽容得多，
/// 所以不设组合也能收到文字 —— 这就是「WorkBuddy 能上屏、EmEditor 不能」的根源。
#[implement(ITfCompositionSink)]
pub struct CompositionSink;

#[allow(non_snake_case)]
impl ITfCompositionSink_Impl for CompositionSink_Impl {
    fn OnCompositionTerminated(
        &self,
        _ec: u32,
        _pcomposition: windows::core::Ref<'_, ITfComposition>,
    ) -> Result<()> {
        // 提交后我们立刻 EndComposition，不依赖这个回调修状态。
        Ok(())
    }
}

/// 待插入的文本 + 目标上下文。
#[implement(ITfEditSession)]
pub struct InsertTextSession {
    /// 要插入的文本（UTF-16，不含结尾 0）。
    text: Vec<u16>,
    /// 目标上下文。`DoEditSession` 拿不到它，只能提前存 —— 最容易漏的一环。
    context: ITfContext,
    /// **组合 sink，必须是长生命周期对象**（2026-11-26 照 chewing 补）。
    ///
    /// 之前这里没有字段，`StartComposition` 时现场 new 一个临时 sink ——
    /// 调完就被 drop，原生编辑器认为组合无人负责，会直接撤销，
    /// 文字因此永远落不了地。现在由调用方把 `TextService` 自己的
    /// `ITfCompositionSink` 传进来，生命周期跟服务一致。
    composition_sink: Option<ITfCompositionSink>,
    /// 成对符号补全需要的光标调整（默认不改变光标行为）。
    caret: CaretAdjust,
}

/// 把光标放到 `range` 末尾（照 `windows-chewing-tsf: edit_session.rs::set_selection`）。
///
/// **为什么必须有**：`SetSelection` 是原生编辑器「知道插入已完成」的唯一信号。
/// `ManuallyDrop::into_inner` 那一步也不能省 —— `TF_SELECTION` 里的 range 是
/// `ManuallyDrop<Option<ITfRange>>`，`SetSelection` 内部会 AddRef，
/// 不取回来就泄漏；取回来再 drop 才是正确配平。
fn set_selection(
    context: &windows::Win32::UI::TextServices::ITfContext,
    ec: u32,
    range: windows::Win32::UI::TextServices::ITfRange,
    ase: windows::Win32::UI::TextServices::TfActiveSelEnd,
) -> Result<()> {
    use windows::Win32::UI::TextServices::{TF_SELECTION, TF_AE_END};
    let _ = TF_AE_END;
    let mut selections = [TF_SELECTION::default(); 1];
    selections[0].range = std::mem::ManuallyDrop::new(Some(range));
    selections[0].style.ase = ase;
    selections[0].style.fInterimChar = windows::core::BOOL(0);
    let result = unsafe { context.SetSelection(ec, &selections) };
    let [TF_SELECTION { range, .. }] = selections;
    let _ = std::mem::ManuallyDrop::into_inner(range);
    result
}

impl InsertTextSession {
    pub fn new(context: &ITfContext, text: &str) -> Self {
        Self {
            text: text.encode_utf16().collect(),
            context: context.clone(),
            composition_sink: None,
            caret: CaretAdjust::None,
        }
    }

    /// 带组合 sink 的构造：由 `TextService` 传入它自己的 `ITfCompositionSink`。
    pub fn with_sink(
        context: &ITfContext,
        text: &str,
        sink: ITfCompositionSink,
    ) -> Self {
        Self {
            text: text.encode_utf16().collect(),
            context: context.clone(),
            composition_sink: Some(sink),
            caret: CaretAdjust::None,
        }
    }

    /// 附加成对符号光标调整。
    fn with_caret(mut self, caret: CaretAdjust) -> Self {
        self.caret = caret;
        self
    }
}

#[allow(non_snake_case)]
impl ITfEditSession_Impl for InsertTextSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        crate::guarded!("DoEditSession", Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL)), {
        unsafe {
            // ============================================================
            // **chewing 方案（2026-11-26 最终定稿）**
            //
            // 从 windows-chewing-tsf（纯 Rust TSF，EmEditor 能上屏）学到的
            // 最简路径，三行搞定，不需要组合态：
            //   InsertTextAtSelection(ec, flags=0, &text)
            //   range.Collapse(ec, TF_ANCHOR_END)
            //   SetSelection(ec, [range], TF_AE_END)   ← 之前一直缺这步
            //
            // 之前失败的原因：只有插入、没有 SetSelection，原生编辑器
            // 收不到「输入结束」信号，文字被当未完成状态丢弃。
            // ============================================================
            if let Ok(ins) = self
                .context
                .cast::<windows::Win32::UI::TextServices::ITfInsertAtSelection>()
            {
                use windows::Win32::UI::TextServices::{
                    INSERT_TEXT_AT_SELECTION_FLAGS, TF_AE_END,
                };
                // ============================================================
                // **组合态写入**（用户 2026-11-26 选 B）
                //
                // 直接 InsertTextAtSelection 只是「往文档里塞字符」，
                // EmEditor 这类宿主会认为不是合法输入而丢弃/回滚。
                // 组合态的流程（照 chewing 的 SetCompositionString）：
                //   QUERYONLY 取插入点 → StartComposition(真 sink)
                //   → 取组合 range → SetText → SetSelection
                //   → EndComposition（这一步提交）
                // ============================================================
                // **诊断日志（2026-11-26 用户要求）**：把每一步的返回码打出来，
                // 定位是 QUERYONLY 还是 StartComposition 被 EmEditor 拒绝。
                //
                // **为什么这里要绕开便捷方法**：`ITfInsertAtSelection::InsertTextAtSelection`
                // 的 windows-crate 包装签名是 `pchtext: &[u16]`，传 `&[]` 时
                // `as_ptr()` 是 Rust 空切片的哨兵指针（**非 0**），而 cch=0。
                // EmEditor 对这个组合直接返回 E_INVALIDARG（实测 0x80070057），
                // 于是组合态整段被跳过、退化成直接插入、文字最终没落地。
                // 2026-12-23 加固：先传合法空 NUL 缓冲，EmEditor 等只认 NULL 的宿主
                // 再自动退回真 NULL，避免部分 TextStore 在 cch=0 时读 NULL 崩溃。
                let qr: windows::core::Result<windows::Win32::UI::TextServices::ITfRange> =
                    unsafe {
                        query_insert_range(
                            &ins,
                            ec,
                            windows::Win32::UI::TextServices::TF_IAS_QUERYONLY, // 值=2，不是 1
                        )
                    };
                match &qr {
                    Ok(_) => crate::com::log_event("组合态: QUERYONLY ok (empty/NULL pchText)"),
                    Err(e) => crate::com::log_event(&format!(
                        "组合态: QUERYONLY 失败 code=0x{:08X} {e}",
                        e.code().0 as u32
                    )),
                }
                if let Ok(qrange) = qr {
                    if let Ok(comp_ctx) = self
                        .context
                        .cast::<windows::Win32::UI::TextServices::ITfContextComposition>()
                    {
                        // **sink 优先用调用方传入的长生命周期对象**
                        // （`TextService` 自己的 `ITfCompositionSink`）。
                        // 只有拿不到时才退回临时对象，并把它绑定在 `owned_sink`
                        // 上活过整个组合周期 —— 否则 StartComposition 一返回
                        // 它就 drop，原生编辑器会撤销组合。
                        let owned_sink: ITfCompositionSink = match self.composition_sink.clone() {
                            Some(s) => s,
                            None => {
                                crate::com::log_event("组合态: 无外部 sink，退回临时对象");
                                let tmp = CompositionSink;
                                tmp.into()
                            }
                        };
                        let sr = comp_ctx.StartComposition(ec, &qrange, &owned_sink);
                        match &sr {
                            Ok(_) => crate::com::log_event("组合态: StartComposition ok"),
                            Err(e) => crate::com::log_event(&format!(
                                "组合态: StartComposition 失败 code=0x{:08X} {e}",
                                e.code().0 as u32
                            )),
                        }
                        match sr {
                            Ok(c) => {
                                // ==========================================
                                // **照 libIME2（墨奇 / PIME）的 endComposition**
                                //
                                // 出处：`EasyIME/libIME2` → `src/TextService.cpp`
                                //       → `TextService::endComposition`
                                //
                                // 它的完整顺序（七步）：
                                //   1. composition->GetRange(&compositionRange)
                                //   2. dispAttrProp->Clear(cookie, compositionRange)    清显示属性
                                //   3. ctx->GetSelection(..., &selection)               拿宿主当前选区
                                //   4. selection.range->ShiftEndToRange(compRange, END)  ← **关键**
                                //   5. selection.range->Collapse(END)
                                //   6. ctx->SetSelection(1, &selection)
                                //   7. composition->EndComposition(cookie)
                                //
                                // 第 4 步 `ShiftEndToRange` 是**之前所有尝试都漏掉的**。
                                // 它的作用：把选区的**末尾**强制对齐到组合范围的末尾。
                                // 缺了它，光标可能还停在组合中间（或起点），宿主认为
                                // 「这次输入没结束」或「内容不完整」，于是不把文字
                                // 落到文档里 —— 这正是 TSF 全部返回成功、读回有值、
                                // 屏幕却不显示的原因。
                                // 注释里 libIME2 还写了：StartComposition 之后要
                                // 重置一次 selection（because the range may be altered），
                                // 那个我们已经有。
                                // ==========================================
                                let mut comp_range: Option<ITfRange> = None;
                                if let Ok(cr) = c.GetRange() {
                                    // 1) 文字已经在组合里了（下面 SetText 兜底重写一次）
                                    let st = cr.SetText(ec, 0, &self.text);
                                    crate::com::log_event(&format!(
                                        "组合态: SetText={}",
                                        st.is_ok()
                                    ));
                                    // 2) 清显示属性（必须在 EndComposition 之前）
                                    if let Ok(p) = self
                                        .context
                                        .GetProperty(&GUID_PROP_ATTRIBUTE)
                                    {
                                        let _ = p.Clear(ec, &cr);
                                    }
                                    comp_range = Some(cr);
                                }

                                // 3) 拿宿主当前选区
                                let mut sel = [TF_SELECTION::default(); 1];
                                let mut fetched = 0u32;
                                let gs = self
                                    .context
                                    .GetSelection(ec, 0, &mut sel, &mut fetched);

                                if gs.is_ok() && fetched == 1 {
                                    let slot = std::mem::replace(
                                        &mut sel[0].range,
                                        std::mem::ManuallyDrop::new(None),
                                    );
                                    if let Some(sel_range) =
                                        std::mem::ManuallyDrop::into_inner(slot)
                                    {
                                        // 4) **关键一步**：选区末尾对齐到组合末尾
                                        if let Some(cr) = comp_range.as_ref() {
                                            let sh = sel_range.ShiftEndToRange(
                                                ec,
                                                cr,
                                                windows::Win32::UI::TextServices::TF_ANCHOR_END,
                                            );
                                            crate::com::log_event(&format!(
                                                "组合态: ShiftEndToRange={}",
                                                sh.is_ok()
                                            ));
                                        }
                                        // 5) Collapse 到末尾
                                        let _ = sel_range.Collapse(
                                            ec,
                                            windows::Win32::UI::TextServices::TF_ANCHOR_END,
                                        );
                                        // 6) SetSelection
                                        let s = [TF_SELECTION {
                                            range: std::mem::ManuallyDrop::new(Some(
                                                sel_range,
                                            )),
                                            style:
                                                windows::Win32::UI::TextServices::TF_SELECTIONSTYLE {
                                                    ase: windows::Win32::UI::TextServices::TF_AE_NONE,
                                                    fInterimChar: windows::core::BOOL(0),
                                                },
                                        }];
                                        let _ = self.context.SetSelection(ec, &s);
                                        let [TF_SELECTION { range: r, .. }] = s;
                                        let _ = std::mem::ManuallyDrop::into_inner(r);
                                    }
                                }

                                // 7) EndComposition
                                let ec_hr = c.EndComposition(ec);
                                crate::com::log_event(&format!(
                                    "组合收尾[libIME2流程]: endComposition={}",
                                    ec_hr.is_ok()
                                ));
                                // 成对符号：组合结束后再把光标折回一对符号中间，
                                // 放在 EndComposition 之后，避免组合把选区又抢回去。
                                let pair_range = comp_range.as_ref().unwrap_or(&qrange);
                                apply_caret_adjust(&self.context, ec, pair_range, self.caret);
                                verify_range(ec, &qrange, &self.text, "Composition");
                                return Ok(());
                            }
                            Err(e) => {
                                crate::com::log_event(&format!(
                                    "组合态 StartComposition 失败: {e}，退回直接插入"
                                ));
                            }
                        }
                    }
                }
                // 退回：直接插入 + 光标到末尾（chewing 的 InsertText）
                if let Ok(range) = ins.InsertTextAtSelection(
                    ec,
                    INSERT_TEXT_AT_SELECTION_FLAGS(0),
                    &self.text,
                ) {
                    let _ = range.Collapse(
                        ec,
                        windows::Win32::UI::TextServices::TF_ANCHOR_END,
                    );
                    let _ = set_selection(&self.context, ec, range.clone(), TF_AE_END);
                    apply_caret_adjust(&self.context, ec, &range, self.caret);
                    verify_range(ec, &range, &self.text, "Insert+SetSelection");
                    return Ok(());
                }
            }

            // ---- 以下为历史兜底路径（组合态等），保持原样 ----
            // ---- 首选：`TF_IAS_QUERYONLY` 拿 range，再用 `SetText` 写入 ----
            //
            // **2026-11-26 修 EmEditor 上屏**：原来这里传 `flags = 0`（直接插入），
            // test64_host 这类简单宿主能接受，但 EmEditor 不支持 —— 候选能出、
            // 字上不去。C++ 版（`Composition.cpp`）用的就是
            // `InsertTextAtSelection(ec, TF_IAS_QUERYONLY, NULL, 0, &range)`
            // 先拿范围再写，所以 C++ 在任何编辑器都能上屏。
            if let Ok(ins) = self
                .context
                .cast::<windows::Win32::UI::TextServices::ITfInsertAtSelection>()
            {
                // 1) 先取插入点（只查询，不写）；传合法空 NUL 缓冲，失败退回 NULL
                if let Ok(range) =
                    unsafe { query_insert_range(&ins, ec, INSERT_TEXT_AT_SELECTION_FLAGS(1)) }
                {
                    // ---- 组合态上屏（EmEditor 唯一认的路径）----
                    //
                    // C++ `Composition.cpp` 的真实流程是：
                    //   InsertTextAtSelection(QUERYONLY) → StartComposition
                    //   → range.SetText → EndComposition
                    // 只做 SetText 而不 StartComposition，EmEditor 会把这段文字
                    // 当成「外部乱写」丢弃（候选能出、字上不去）。
                    if let Ok(comp_ctx) = self
                        .context
                        .cast::<windows::Win32::UI::TextServices::ITfContextComposition>()
                    {
                        // 同上一分支：优先用外部长生命周期 sink
                        let owned_sink: ITfCompositionSink = match self.composition_sink.clone() {
                            Some(s) => s,
                            None => {
                                crate::com::log_event("组合态(2): 无外部 sink，退回临时对象");
                                let tmp = CompositionSink;
                                tmp.into()
                            }
                        };
                        if let Ok(c) = comp_ctx.StartComposition(ec, &range, &owned_sink) {
                            if let Ok(cr) = c.GetRange() {
                                let _ = cr.SetText(ec, 0, &self.text);
                                // **关键一步**（2026-11-26 从 windows-chewing-tsf 学到）：
                                // 写完必须把光标设到文本末尾。原生编辑器靠 SetSelection
                                // 感知「内容已更新、插入结束」；不做这步，文字会被
                                // 当作未完成而丢弃（这正是三段失败尝试共同的缺口）。
                                let mut sel = [windows::Win32::UI::TextServices::TF_SELECTION::default(); 1];
                                sel[0].range = std::mem::ManuallyDrop::new(Some(cr.clone()));
                                sel[0].style.ase =
                                    windows::Win32::UI::TextServices::TF_AE_END;
                                sel[0].style.fInterimChar = windows::core::BOOL(0);
                                let _ = self.context.SetSelection(ec, &sel);
                            }
                            let _ = c.EndComposition(ec);
                            apply_caret_adjust(&self.context, ec, &range, self.caret);
                            verify_range(ec, &range, &self.text, "Composition");
                            return Ok(());
                        }
                    }
                    // 2) 不能开组合态的宿主：退回普通 SetText
                    if range.SetText(ec, 0, &self.text).is_ok() {
                        verify_range(ec, &range, &self.text, "QUERYONLY+SetText");
                        let _ = range
                            .Collapse(ec, windows::Win32::UI::TextServices::TF_ANCHOR_END);
                        apply_caret_adjust(&self.context, ec, &range, self.caret);
                        return Ok(());
                    }
                }
                // 2) 退回直接插入（简单宿主）
                let flags = INSERT_TEXT_AT_SELECTION_FLAGS(0);
                match ins.InsertTextAtSelection(ec, flags, &self.text) {
                    Ok(range) => {
                        // **读回校验**（2026-11-26 新增）：TSF 调用返回成功 ≠ 文档里有字。
                        // 有些宿主对单次提交有长度上限，超了静默丢弃、不报错；
                        // 也可能是插入落到了不显示的 range 上。写后必须读回确认。
                        verify_range(ec, &range, &self.text, "InsertTextAtSelection");
                        let _ = range
                            .Collapse(ec, windows::Win32::UI::TextServices::TF_ANCHOR_END);
                        apply_caret_adjust(&self.context, ec, &range, self.caret);
                        return Ok(());
                    }
                    Err(e) => {
                        // 不致命：退回选区路径再试一次，失败原因留痕
                        crate::com::log_event(&format!(
                            "上屏: InsertTextAtSelection 失败 {e}，退回选区路径"
                        ));
                    }
                }
            }

            // ---- 兜底：取当前选区（只要第一条）再 SetText ----
            let mut selection = [TF_SELECTION::default()];
            let mut fetched = 0u32;
            self.context
                .GetSelection(ec, 0, &mut selection, &mut fetched)?;
            // `TF_SELECTION.range` 是 `ManuallyDrop<Option<ITfRange>>`：
            // 不能 clone（ManuallyDrop 本身不实现 Clone 的语义），
            // 也不能取 `.value`（私有）。用 `&*` 解引用成 `&Option<ITfRange>`
            // 再 `.as_ref()` 借出来 —— 不转移所有权，最省事。
            let Some(range) = (&*selection[0].range).as_ref() else {
                // **不能再静默返回**：这里返回 Ok 会让调用方以为上屏成功，
                // 实际一个字都没写。宁可报错，让上面那行日志把问题暴露出来。
                crate::com::log_event(&format!(
                    "上屏失败: GetSelection 无选区（fetched={fetched}），文本未写入"
                ));
                return Err(windows::core::Error::from(
                    windows::Win32::Foundation::E_FAIL,
                ));
            };
            // 在当前选区写入文本。flags = 0：替换选区、不做特殊处理。
            range.SetText(ec, 0, &self.text)?;
            verify_range(ec, range, &self.text, "SetText");
            // 光标收到文本末尾，后续输入接在后面而不是插到前面。
            let _ = range.Collapse(ec, windows::Win32::UI::TextServices::TF_ANCHOR_END);
            apply_caret_adjust(&self.context, ec, range, self.caret);
        }
        Ok(())
    }
        )
    }
}


/// 把「左符号 + 右符号」的现成一拆为二，供两段插入使用。
fn pair_parts(text: &str) -> Option<(String, String)> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() == 2 && auto_pair_open(chars[0]) == Some(chars[1]) {
        Some((chars[0].to_string(), chars[1].to_string()))
    } else {
        None
    }
}

/// 在指定 range 上做一次完整组合提交，光标自然停在插入串末尾。
///
/// 这里**不做任何向后移动光标** —— 青简 issue #972 的实测结论是：
/// 插入整对之后再 `ShiftStart(-1)`，TSF 内部选区虽回到中间，宿主
/// （Win32 Edit / Chrome / RichEdit）的 DOM 选区仍停在末尾。
/// 两段插入避免「回退」：先提交右符号，再在右符号前面提交左符号，
/// 光标停在左符号末尾 = 两符号中间。
fn commit_range_text(
    context: &ITfContext,
    ec: u32,
    range: &ITfRange,
    text: &[u16],
    sink: Option<ITfCompositionSink>,
) -> Result<()> {
    unsafe {
        let comp_ctx = context.cast::<windows::Win32::UI::TextServices::ITfContextComposition>()?;
        let owned_sink: ITfCompositionSink = match sink {
            Some(s) => s,
            None => CompositionSink.into(),
        };
        let comp = comp_ctx.StartComposition(ec, range, &owned_sink)?;
        let cr = comp.GetRange()?;
        cr.SetText(ec, 0, text)?;
        if let Ok(p) = context.GetProperty(&GUID_PROP_ATTRIBUTE) {
            let _ = p.Clear(ec, &cr);
        }
        cr.Collapse(ec, TF_ANCHOR_END)?;
        set_selection(context, ec, cr.clone(), TF_AE_END)?;
        comp.EndComposition(ec)?;
        verify_range(ec, &cr, text, "PairStep");
    }
    Ok(())
}

#[implement(ITfEditSession)]
pub struct PairInsertSession {
    context: ITfContext,
    open: Vec<u16>,
    close: Vec<u16>,
    composition_sink: Option<ITfCompositionSink>,
}

impl PairInsertSession {
    fn new(context: &ITfContext, open: &str, close: &str) -> Self {
        Self {
            context: context.clone(),
            open: open.encode_utf16().collect(),
            close: close.encode_utf16().collect(),
            composition_sink: None,
        }
    }

    fn with_sink(context: &ITfContext, open: &str, close: &str, sink: ITfCompositionSink) -> Self {
        let mut me = Self::new(context, open, close);
        me.composition_sink = Some(sink);
        me
    }
}

impl ITfEditSession_Impl for PairInsertSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        crate::guarded!(
            "PairInsertSession::DoEditSession",
            Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL)),
            {
                use windows::Win32::UI::TextServices::{
                    ITfInsertAtSelection, TF_IAS_QUERYONLY,
                };
                unsafe {
                    let ins = self.context.cast::<ITfInsertAtSelection>()?;
                    // 1) 在光标处提交右符号（空文本查询同样先非空缓冲再退回 NULL）。
                    let first = query_insert_range(&ins, ec, TF_IAS_QUERYONLY)?;
                    commit_range_text(
                        &self.context,
                        ec,
                        &first,
                        &self.close,
                        self.composition_sink.clone(),
                    )?;

                    // 2) 重新取选区，退到刚插入的右符号之前。
                    let mut sel = [TF_SELECTION::default(); 1];
                    let mut fetched = 0u32;
                    self.context.GetSelection(ec, 0, &mut sel, &mut fetched)?;
                    let slot = std::mem::replace(
                        &mut sel[0].range,
                        std::mem::ManuallyDrop::new(None),
                    );
                    let Some(range) = std::mem::ManuallyDrop::into_inner(slot) else {
                        return Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL));
                    };
                    let mut before = range.clone();
                    before.Collapse(ec, TF_ANCHOR_START)?;
                    let mut moved = 0i32;
                    before.ShiftStart(
                        ec,
                        -(self.close.len() as i32),
                        &mut moved,
                        std::ptr::null(),
                    )?;
                    before.Collapse(ec, TF_ANCHOR_START)?;

                    // 3) 在右符号之前提交左符号；光标停在左符号末尾，
                    //    即 "（|）" 的中间，全程没有向后移动已提交文本。
                    commit_range_text(
                        &self.context,
                        ec,
                        &before,
                        &self.open,
                        self.composition_sink.clone(),
                    )?;
                    crate::com::log_event(
                        "成对符号: 两段插入完成，光标停在左符号之后（无回退）",
                    );
                    // 两段插入只把 TSF 内部选区放到了中间；宿主（Win32 Edit /
                    // Chrome / WPS）的 DOM 选区仍会回到末尾（青简 #972 实测）。
                    // 异步补一枚真实 VK_LEFT，让宿主自己把光标移到中间。
                    crate::com::schedule_pair_caret_left();
                }
                Ok(())
            }
        )
    }
}

/// 取 `TfClientId` —— `ITfContext::RequestEditSession` 的第一个参数要的是它，
/// **不是 `GetCurrentThreadId()`**。
///
/// 2026-11-27 订正：此前四处调用点全都传线程 id。Chromium(CEF) 的文本存储比较宽松，
/// 传错也能跑（所以 WorkBuddy/微信里上屏正常）；EmEditor、记事本这类原生宿主会
/// 直接拒掉 —— `RequestEditSession` 返回失败、`DoEditSession` 从不回调，
/// 表现就是「候选能出来、字不落」。参照 `SergioRibera/imekit` 的 windows.rs：
/// 它传的是 `ITfThreadMgr::Activate()` 的返回值。
fn client_id() -> u32 {
    let c = crate::com::TF_CLIENT_ID.load(core::sync::atomic::Ordering::Relaxed);
    if c != 0 {
        c
    } else {
        // 兜底：还没 Activate（理论上不会发生）时保持旧行为，别把能用的场景弄坏
        unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }
    }
}

/// 异步上屏：用于**点击候选**这类「不在按键回调里」的场景。
///
/// 为什么不能复用 `request_insert`：那个用 `TF_ES_SYNC`（同步执行），
/// 而窗口消息处理（`WM_LBUTTONDOWN`）里同步等编辑会话，会和宿主的
/// 文档锁互相等死 —— 表现为点了候选什么都没发生、界面假死。
/// 这里用 `TF_ES_ASYNCDONTCARE`：排进队列，系统在合适时机回调。
pub fn request_insert_async(context: &ITfContext, text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    let session: ITfEditSession = InsertTextSession::new(context, text).into();
    let tid = client_id();
    unsafe {
        context
            .RequestEditSession(
                tid,
                &session,
                windows::Win32::UI::TextServices::TF_ES_ASYNCDONTCARE
                    | windows::Win32::UI::TextServices::TF_ES_READWRITE,
            )
            .is_ok()
    }
}

/// 异步插入 + 成对符号决策（2026-12-04 完整方案，test 阶段用）。
///
/// 与 `request_insert` 逻辑一致（同样的 `plan_insert`：左符号展开一对、右符号越过），
/// 只是把 EditSession 从 `TF_ES_SYNC` 换成 `TF_ES_ASYNCDONTCARE`，
/// 这样在 `OnTestKeyDown` 里调用不会被宿主 `TF_E_NOLOCK` 拒绝。
pub fn request_insert_async_commit(
    context: &ITfContext,
    text: &str,
    sink: Option<ITfCompositionSink>,
) -> bool {
    if text.is_empty() {
        return false;
    }
    let plan = plan_insert(context, text);
    request_insert_async_plan(context, &plan, sink)
}

/// 异步插入 + 成对符号光标调整（2026-12-04 完整方案）。
///
/// 借鉴 C++ Weasel `OnTestKeyDown → _UpdateComposition → RequestEditSession(
/// TF_ES_ASYNCDONTCARE)`：`OnTestKeyDown` 期间**不能**用同步 EditSession
/// （宿主会 `TF_E_NOLOCK` 死锁），但异步会话可以 —— 这正是微信 test-only
/// 宿主（只发 test 不发 down）能正常上屏的关键。
///
/// 与 `request_insert_async` 的区别：带组合 sink（原生宿主需要）+ 成对光标置中。
pub fn request_insert_async_plan(
    context: &ITfContext,
    plan: &PairPlan,
    sink: Option<ITfCompositionSink>,
) -> bool {
    let tid = client_id();
    let flags = windows::Win32::UI::TextServices::TF_ES_ASYNCDONTCARE
        | windows::Win32::UI::TextServices::TF_ES_READWRITE;
    unsafe {
        if plan.skip_insert {
            // 右符号越过：只移动光标，不插字。
            let session: ITfEditSession = CaretOnlySession {
                context: context.clone(),
                adjust: plan.caret,
            }
            .into();
            return context.RequestEditSession(tid, &session, flags).is_ok();
        }
        if plan.text.is_empty() {
            return false;
        }
        // 现成的一对（含 `/bd` 这类符号码 commit）+ 光标置中：走两段插入，
        // 不靠插入后回退光标（青简 #972 实测回退在宿主里会失效）。
        if plan.caret == CaretAdjust::ToInsertStart {
            if let Some((open, close)) = pair_parts(&plan.text) {
                let session: ITfEditSession = match sink {
                    Some(s) => PairInsertSession::with_sink(context, &open, &close, s).into(),
                    None => PairInsertSession::new(context, &open, &close).into(),
                };
                return context.RequestEditSession(tid, &session, flags).is_ok();
            }
        }
        let base = match sink {
            Some(s) => InsertTextSession::with_sink(context, &plan.text, s),
            None => InsertTextSession::new(context, &plan.text),
        };
        let session: ITfEditSession = base.with_caret(plan.caret).into();
        context.RequestEditSession(tid, &session, flags).is_ok()
    }
}

/// **借用 C++ 的上屏实现**（2026-11-26，B 方案）。
///
/// Rust 侧在 EmEditor 这类原生宿主里怎么调都写不进去（`读回=""`），
/// 而同一进程里的 C++ `weaselx64.dll` 从没出过问题。
/// 两个 DLL 共处一进程，`ITfContext*` 可以安全互传 ——
/// 所以这里直接 `LoadLibrary` 拿 C++ 导出的 `WeaselQuickInsert` 来写。
fn try_cpp_insert(context: &ITfContext, text: &str) -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    // 先找同目录（装包后两个 DLL 都在安装目录），再找探针期路径。
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("weaselx64.dll"));
        }
    }
    // 2026-12-01 A-7：动态探测安装目录（原写死 1.0.0）
    if let Some(dir) = crate::paths::install_dir() {
        candidates.push(dir.join("weaselx64.dll"));
    }
    // 探针目录本身（开发期）
    candidates.push(std::path::PathBuf::from(
        r"C:\Users\daomao\WorkBuddy\2026-11-16-07-10-56\src\weasel\output\weaselx64.dll",
    ));

    let text_wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let tid = client_id();

    // **诊断**（2026-11-26）：EmEditor 里 TSF 层全成功但屏幕不显示，
    // 需要确认 C++ 兜底到底有没有被执行。之前这条路静默 return false，
    // 日志里什么都看不到，无法判断是「没找到 DLL」还是「调用失败」。
    crate::com::log_event(&format!(
        "C++ 兜底: 候选路径 {} 个",
        candidates.len()
    ));

    for p in candidates {
        if !p.exists() {
            crate::com::log_event(&format!("C++ 兜底: 跳过（不存在） {}", p.display()));
            continue;
        }
        let wide: Vec<u16> = p.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let h = match LoadLibraryW(PCWSTR(wide.as_ptr())) {
                Ok(h) => h,
                Err(e) => {
                    crate::com::log_event(&format!(
                        "C++ 兜底: LoadLibrary 失败 {} ({e})",
                        p.display()
                    ));
                    continue;
                }
            };
            let Some(f) = GetProcAddress(h, windows::core::s!("WeaselQuickInsert")) else {
                crate::com::log_event(&format!(
                    "C++ 兜底: 找不到 WeaselQuickInsert 导出 {}",
                    p.display()
                ));
                continue;
            };
            let func: extern "system" fn(*mut core::ffi::c_void, PCWSTR, u32) -> i32 =
                std::mem::transmute(f);
            let ok = func(
                windows::core::Interface::as_raw(context),
                PCWSTR(text_wide.as_ptr()),
                tid,
            );
            crate::com::log_event(&format!(
                "C++ 上屏: {} -> {}",
                p.display(),
                if ok != 0 { "成功" } else { "失败" }
            ));
            if ok != 0 {
                return true;
            }
        }
    }
    false
}

/// 宿主是否采用「直接插入」而不是「组合态提交」。
///
/// **2026-11-27 晚间订正**：此前一度把这里清空、让所有宿主统一走组合态，
/// 结果 EmEditor 又回到「TSF 全部成功、读回一致=true、屏幕却没字」。
///
/// 回归点已经查清（对照 probe 里的历史 DLL）：
/// * `weasel_tsf_rs.dll`（11-26 09:59，2360832 B）里 **没有** `sphere`、
///   「组合态」、「上屏校验」这些字符串 —— 也就是用户说的
///   「没有光球之前能在 EmEditor 上屏」那一版，走的是 imekit 的
///   **一次性 `InsertTextAtSelection`**，不建组合。
/// * 从 v96 起光球 + 组合态一起进来，EmEditor 就开始不上屏。
///
/// 参照两个外部实现后确认这个分流是对的：
/// * `tyrchen/chime`（macOS InputMethodKit）：提交就是一次
///   `insertText:replacementRange:`，**没有组合提交**这一步。
/// * `OpenIme1126_win`（纯 Rust TSF，PDB 符号 `text::OpSession` /
///   `composition::OpenImeCompositionSink`）：组合是**跨按键持续存在**的，
///   编码期间就 StartComposition 并持续 SetText，提交时只 EndComposition；
///   绝不是我们现在这种「提交瞬间临时开一个组合、同一会话里立刻关掉」。
///   对 EmEditor 这种自带文本引擎的宿主，零时长组合会在 EndComposition
///   时被判定为异常并回滚 —— 日志里的 `读回一致=true` 只说明组合还在，
///   不代表宿主把文字留下了。
///
/// 因此：Chromium 系 / 记事本继续用组合态（已验证可用），
/// 原生 Win32 编辑器与微信走「插入 + 接管组合」（见 DirectInsertSession）。
fn host_prefers_direct_insert() -> bool {
    use std::sync::OnceLock;
    static CACHE: OnceLock<bool> = OnceLock::new();
    *CACHE.get_or_init(|| {
        let name = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_lowercase()))
            .unwrap_or_default();
        // 自带文本引擎 / 不消费「零时长组合」的宿主。
        //
        // 微信 4.x 也列进来（2026-11-27 06:55）：它此前走组合态时，libIME2 那套
        // `ShiftEndToRange` 是**跨 text store** 对齐选区，CEF 的 store 不接受，
        // 表现为 ctfmon 直接崩。新路径不碰选区/跨 store，只在插入点上开一次组合，
        // 理论上安全；若仍崩再单独剔除。
        let direct = matches!(
            name.as_str(),
            "emeditor" | "emeditorx64" | "emeditor64"
                | "weixin" | "wechat" | "wechatappex"
                // 2026-11-30：希沃白板 EasiNote（32 位 CEF/CefSharp + .NET6）。
                // 与微信同为 CEF store：走组合态的 ShiftEndToRange 跨 store 对齐选区
                // 不被 CEF 接受，一上屏就崩在 coreclr.dll 0xC0000005（实测 19:00:29
                // EasiNote.exe.4532.dmp）。改用「插入+接管组合」路径。
                | "easinote" | "easinote5" | "easinote_5"
                // 2026-12-03 WPS 崩溃实证：日志显示上屏走组合态
                // `ShiftEndToRange=true` 后 WPS 崩（dump: weasel_rs32.dll→MSCTF→Qt5）。
                // 与 CEF/EasiNote 同构：Qt 自绘 text store 不接受跨 store 选区对齐。
                // 改用「插入+接管组合」路径，不碰 ShiftEndToRange。
                | "wps" | "et" | "wpp" | "wpscloudsvr"
        );
        crate::com::log_event(&format!(
            "上屏模式: {} -> {}",
            name,
            if direct { "插入+接管组合" } else { "组合态" }
        ));
        direct
    })
}

/// 原生编辑器专用：**先插入、再用返回的 range 接管组合**。
///
/// 2026-11-27 06:55 按微软官方文档改正（此前是错的）：
///
/// MSDN `ITfInsertAtSelection::InsertTextAtSelection` 对
/// `TF_IAS_NO_DEFAULT_COMPOSITION` 的说明是：
/// > 如果需要组合，则管理器**不会创建默认组合**。调用方**必须在释放上下文锁
/// > 之前创建一个包含插入文本的合成对象**。
///
/// 反过来说：**不传这个标志时，TSF 管理器会自动创建一个「默认组合」**。
/// 我们之前只调 `InsertTextAtSelection(0, text)` 就返回，那个默认组合没人接管，
/// 被管理器回收时会把里面的文字一起回滚 —— 这就是日志里
/// `直接插入: 成功 '在'` 但屏幕上一个字都没有的真正原因。
/// API 的 S_OK 只代表「文本进了（默认）组合」，不代表「组合被提交」。
///
/// 官方给出的标准四步（见 TSF 文档「使用输入组合更改文档」）：
///   1. InsertTextAtSelection 插入初始文本（拿回 range）
///   2. 用这个 range 调 ITfContextComposition::StartComposition
///   3. 有新输入时 SetText 更新组合
///   4. 确定提交时 ITfComposition::EndComposition
///
/// 本实现走 1 → 2 → 4，并把 `TF_IAS_NO_DEFAULT_COMPOSITION` 传上，
/// 避免管理器先生成一个我们管不到的默认组合（两个组合会打架）。
/// 结束后**必须读回校验**：`inserted=true` 从来不代表文字落地。
#[implement(ITfEditSession)]
struct DirectInsertSession {
    context: ITfContext,
    text: String,
    /// 组合 sink：生命周期必须覆盖整个「插入 → 开组合 → 结束」过程。
    sink: Option<ITfCompositionSink>,
    /// 成对符号补全的光标调整。
    caret: CaretAdjust,
}

impl DirectInsertSession {
    fn new(context: &ITfContext, text: &str, sink: Option<ITfCompositionSink>) -> DirectInsertSession {
        DirectInsertSession {
            context: context.clone(),
            text: text.to_string(),
            sink,
            caret: CaretAdjust::None,
        }
    }

    fn with_caret(mut self, caret: CaretAdjust) -> Self {
        self.caret = caret;
        self
    }
}

impl ITfEditSession_Impl for DirectInsertSession_Impl {
    fn DoEditSession(&self, ec: u32) -> windows::core::Result<()> {
        use windows::Win32::UI::TextServices::{
            ITfContextComposition, ITfInsertAtSelection, INSERT_TEXT_AT_SELECTION_FLAGS,
        };
        unsafe {
            let ins: ITfInsertAtSelection = match self.context.cast() {
                Ok(v) => v,
                Err(e) => {
                    crate::com::log_event(&format!("直接插入: 拿不到 ITfInsertAtSelection {e}"));
                    return Ok(());
                }
            };
            let wide: Vec<u16> = self.text.encode_utf16().collect();
            // 1) 真正插入文本，同时禁止管理器创建默认组合（我们自己接管）。
            //    TF_IAS_NO_DEFAULT_COMPOSITION = 0x80000000，windows crate 未导出常量。
            const TF_IAS_NO_DEFAULT_COMPOSITION: INSERT_TEXT_AT_SELECTION_FLAGS =
                INSERT_TEXT_AT_SELECTION_FLAGS(0x8000_0000);
            let range = match ins.InsertTextAtSelection(ec, TF_IAS_NO_DEFAULT_COMPOSITION, &wide) {
                Ok(r) => r,
                Err(e) => {
                    crate::com::log_event(&format!("直接插入: InsertTextAtSelection 失败 {e}"));
                    return Ok(());
                }
            };

            // 2) 用插入后返回的 range 开组合 —— 官方要求的「必须创建合成对象」。
            let owned_sink: ITfCompositionSink = match self.sink.clone() {
                Some(s) => s,
                None => {
                    crate::com::log_event("直接插入: 无外部 sink，退回临时对象");
                    CompositionSink.into()
                }
            };
            let mut composed = false;
            if let Ok(comp_ctx) = self.context.cast::<ITfContextComposition>() {
                match comp_ctx.StartComposition(ec, &range, &owned_sink) {
                    Ok(c) => {
                        composed = true;
                        // 4) 结束组合 = 提交。文字已经在组合里，不需要再 SetText。
                        let ec_hr = c.EndComposition(ec);
                        crate::com::log_event(&format!(
                            "直接插入: 组合收尾 endComposition={}",
                            ec_hr.is_ok()
                        ));
                        // 与组合态路径一致：提交后再折回一对符号中间。
                        apply_caret_adjust(&self.context, ec, &range, self.caret);
                    }
                    Err(e) => crate::com::log_event(&format!(
                        "直接插入: StartComposition 失败 code=0x{:08X} {e}（文字可能被回滚）",
                        e.code().0 as u32
                    )),
                }
            } else {
                crate::com::log_event("直接插入: 拿不到 ITfContextComposition，文字可能被回滚");
            }

            // 关键取证：读回。三种结果含义不同：
            //   读回一致 → 文字还在，宿主没回滚（问题在重绘/焦点，不在写入）
            //   读回为空 → 组合被回收，写入无效
            verify_range(ec, &range, &wide, "Insert+Composition");
            crate::com::log_event(&format!(
                "直接插入: 完成 '{}' ({}) composed={}",
                self.text,
                self.text.chars().count(),
                composed
            ));
        }
        Ok(())
    }
}

/// 请求一次上屏。返回是否成功**排入**编辑队列（不代表已经写完）。
pub fn request_insert(
    context: &ITfContext,
    text: &str,
    sink: Option<ITfCompositionSink>,
) -> bool {
    if text.is_empty() {
        return false;
    }
    // 成对符号决策：展开一对 / 吞掉右符号 / 原样上屏。
    // 必须在所有宿主分支之前做，保证微信/WPS 的 DirectInsert 路径同样生效。
    let plan = plan_insert(context, text);
    if plan.skip_insert {
        return request_caret_only(context, plan.caret);
    }
    let text = plan.text.as_str();
    let caret = plan.caret;
    let tid = client_id();

    // 两段插入：光标停在两符号之间，不依赖插入后回退（宿主常常不认）。
    if caret == CaretAdjust::ToInsertStart {
        if let Some((open, close)) = pair_parts(text) {
            let session: ITfEditSession = match sink.clone() {
                Some(s) => PairInsertSession::with_sink(context, &open, &close, s).into(),
                None => PairInsertSession::new(context, &open, &close).into(),
            };
            let r = unsafe {
                context.RequestEditSession(tid, &session, TF_ES_SYNC | TF_ES_READWRITE)
            };
            if r.is_ok() {
                crate::com::log_event("上屏路径: Rust(两段插入) 会话已接受");
                return true;
            }
            crate::com::log_event(&format!("上屏路径: Rust(两段插入) 被拒 {r:?}"));
        }
    }

    // **顺序很重要（2026-11-27 11:55 用户明确）**：
    // 「EmEditor 里本来 C++ 就能上屏」—— 所以 C++ 不是缺的能力，问题在 Rust 自己写不进去。
    // 旧代码第一步就调 C++，等于永远绕过 Rust，用户看到的就是「上屏的还是 C」。
    // 现在反过来：**Rust 先写**，只有会话被宿主拒绝（`RequestEditSession` 返回 Err，
    // 典型是 client id 传错导致的 TS_E_NOLOCK）才允许借 C++。

    // ---- 1) 原生宿主：Rust「插入 + 接管组合」----
    if host_prefers_direct_insert() {
        let session: ITfEditSession =
            DirectInsertSession::new(context, text, sink.clone()).with_caret(caret).into();
        let r = unsafe { context.RequestEditSession(tid, &session, TF_ES_SYNC | TF_ES_READWRITE) };
        if r.is_ok() {
            crate::com::log_event("上屏路径: Rust(DirectInsert) 会话已接受");
            return true;
        }
        crate::com::log_event(&format!("上屏路径: Rust(DirectInsert) 被拒 {r:?}"));
        return cpp_last_resort(context, text);
    }

    // ---- 2) Chromium 系 / 记事本：Rust 组合态 ----
    let session: ITfEditSession = match sink {
        Some(s) => InsertTextSession::with_sink(context, text, s)
            .with_caret(caret)
            .into(),
        None => InsertTextSession::new(context, text).with_caret(caret).into(),
    };
    // **同步 TF_ES_SYNC**（2026-11-26 回滚异步尝试）。
    // 异步 `TF_ES_ASYNCDONTCARE` 在 EmEditor 里排队后回调丢失 → 字不落。
    let r = unsafe { context.RequestEditSession(tid, &session, TF_ES_SYNC | TF_ES_READWRITE) };
    if r.is_ok() {
        crate::com::log_event("上屏路径: Rust(组合态) 会话已接受");
        return true;
    }
    crate::com::log_event(&format!("上屏路径: Rust(组合态) 被拒 {r:?}"));
    cpp_last_resort(context, text)
}

/// 最后手段：借同进程 C++ 前端写文档。
///
/// 只在 **Rust 的编辑会话被宿主拒绝**时才走到这里 —— 不是首选路径。
/// 想验证「纯 Rust 到底行不行」，设环境变量 `WEASEL_RS_NO_CPP_INSERT=1` 关掉它。
fn cpp_last_resort(context: &ITfContext, text: &str) -> bool {
    if std::env::var_os("WEASEL_RS_NO_CPP_INSERT").is_some() {
        crate::com::log_event("上屏路径: C++ 兜底已禁用（WEASEL_RS_NO_CPP_INSERT）");
        return false;
    }
    if try_cpp_insert(context, text) {
        crate::com::log_event("上屏路径: C++ 兜底成功（Rust 会话被拒后的最后手段）");
        return true;
    }
    false
}

// ---------------------------------------------------------------- 光标坐标

/// 在编辑会话里查「当前选区/光标」的屏幕矩形。
///
/// ## 为什么必须走 EditSession
///
/// `ITfContextView::GetTextExt` 要求一个 `TfEditCookie` —— 只有在
/// `DoEditSession` 回调里才拿得到。所以先 `RequestEditSession` 排一次只读会话，
/// 在回调里取 `ITfContextView` + 当前 `ITfRange`，问出屏幕坐标。
///
/// ## 为什么不能用 `GetCaretPos`
///
/// `GetCaretPos` 返回的是**调用线程**的插入符位置。TSF 的 DLL 跑在
/// `ctfmon.exe`（或宿主进程）里，和用户正在打字的窗口不是同一个线程 ——
/// 跨线程/跨进程拿不到，结果永远是 (0,0)，候选窗只能呆在固定位置。
/// （2026-11-25 实测反馈「候选窗不跟随光标」就是这个原因。）
#[implement(ITfEditSession)]
pub struct PositionSession {
    context: ITfContext,
    result: std::sync::Arc<std::sync::Mutex<Option<windows::Win32::Foundation::RECT>>>,
}

impl PositionSession {
    pub fn new(
        context: &ITfContext,
        result: std::sync::Arc<std::sync::Mutex<Option<windows::Win32::Foundation::RECT>>>,
    ) -> Self {
        Self {
            context: context.clone(),
            result,
        }
    }
}

impl ITfEditSession_Impl for PositionSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        unsafe {
            let view = self.context.GetActiveView()?;
            let mut selection = [TF_SELECTION::default()];
            let mut fetched = 0u32;
            self.context.GetSelection(ec, 0, &mut selection, &mut fetched)?;
            let Some(range) = (&*selection[0].range).as_ref() else {
                return Ok(());
            };

            // 2026-12-03 WPS 修复（借鉴青简输入法 §12.5/§18.3 的锚点思路，
            // 只学思路自己实现）：WPS 自绘 UI + IMM32/TSF 混合，GetSelection 的
            // range 给出的矩形是恒定垃圾（实测 y=1230 而屏高仅 1152）。
            // 图上给出的前提是「宿主内存存在 marked text（行内组字）+ 用有效 ec
            // 测量」—— DoEditSession 的 ec 就是有效 cookie，这里枚举当前
            // composition view，取其 range 折叠到末端（组字插入点）再测。
            // 只在结果「明确可信」时采纳，避免污染其它宿主已有的正常路径。
            let mut marked_rc: Option<windows::Win32::Foundation::RECT> = None;
            if let Ok(cc) = self
                .context
                .cast::<windows::Win32::UI::TextServices::ITfContextComposition>()
            {
                if let Ok(views) = unsafe { cc.EnumCompositions() } {
                    let mut one = [None];
                    let mut fetched = 0u32;
                    let _ = unsafe { views.Next(&mut one, &mut fetched) };
                    if fetched > 0 {
                        if let Some(comp_view) = one[0].as_ref() {
                            if let Ok(comp_range) = unsafe { comp_view.GetRange() } {
                                let mut mrc = windows::Win32::Foundation::RECT::default();
                                let mut mclipped = windows::core::BOOL(0);
                                let _ = comp_range.Collapse(
                                    ec,
                                    windows::Win32::UI::TextServices::TF_ANCHOR_END,
                                );
                                if view.GetTextExt(ec, &comp_range, &mut mrc, &mut mclipped).is_ok()
                                    && marked_rect_trustworthy(&mrc)
                                {
                                    crate::com::log_event(&format!(
                                        "marked text 折叠锚点: ({},{})-({},{})",
                                        mrc.left, mrc.top, mrc.right, mrc.bottom
                                    ));
                                    marked_rc = Some(mrc);
                                }
                            }
                        }
                    }
                }
            }
            if let Some(mrc) = marked_rc {
                if let Ok(mut g) = self.result.lock() {
                    *g = Some(mrc);
                }
                return Ok(());
            }

            // **2026-11-27 13:25：必须用「收缩到插入点的零宽 range」取矩形。**
            //
            // 原来直接对整个 selection 取 `GetTextExt`：组合串一长、或者选区跨行，
            // 得到的是**整段的包围盒**，底部离真实光标很远 —— 候选窗就被拽到
            // 光标下方很远的地方（用户反馈的原话）。零宽 range 的长度为 0，
            // 返回的就是插入符所在的那个小矩形，这才是要的位置。
            let caret: windows::Win32::UI::TextServices::ITfRange = range.clone();
            let _ = caret.Collapse(ec, windows::Win32::UI::TextServices::TF_ANCHOR_START);
            let mut rc = windows::Win32::Foundation::RECT::default();
            let mut clipped = windows::core::BOOL(0);
            if view.GetTextExt(ec, &caret, &mut rc, &mut clipped).is_err() {
                // 收缩后的 range 取不到就退回整段，至少还有位置
                if view.GetTextExt(ec, range, &mut rc, &mut clipped).is_err() {
                    // **2026-11-27 14:25：Chromium 系宿主会返回 `TS_E_NOLAYOUT`**
                    // （版面还没排好），两条路都拿不到。此时退到 `GetScreenExt`：
                    // 它给的是**有焦点的输入元素**在屏幕上的范围（会被裁到可见区）。
                    //
                    // 阈值取自 DaidoujiChen/0c-ime 的实践：
                    //   · 高度 ≤ 3 行 → 整块当光标（输入框本身就是光标区域）；
                    //   · 更高（多行编辑框 / 整块客户区）→ 只取第一行，
                    //     否则窗口会被推到底部以下或翻到顶部以上。
                    if let Ok(ext) = view.GetScreenExt() {
                      if ext.bottom > ext.top {
                        let h = (ext.bottom - ext.top).max(1);
                        let line = 32;  // 经验行高，仅用于判断「是不是多行块」
                        let bottom = if h <= line * 3 { ext.bottom } else { ext.top + line };
                        rc = windows::Win32::Foundation::RECT {
                            left: ext.left,
                            top: bottom - 1,
                            right: ext.right,
                            bottom,
                        };
                        crate::com::log_event(&format!(
                            "坐标兜底: GetTextExt 失败 → GetScreenExt 高度 {h}px，取 bottom={bottom}"
                        ));
                      } else {
                          return Ok(());
                      }
                    } else {
                        return Ok(());
                    }
                }
            } else if is_all_zero_rect(&rc) && clipped.as_bool() {
                // **第145次（借鉴 ksqsf/weasel-rs 7a86e448）**：部分第三方宿主
                // （Firefox 输入框溢出到右边界等）GetTextExt 成功但返回**全零矩形**，
                // 且 clipped=TRUE —— 它表示「文本不可见」或「没算出来」，不是
                // 位于屏幕原点的真实光标。原实现只看 .is_err()，会把这个 (0,0)
                // 当锚点，候选窗跑到屏幕左上角或直接消失。
                // 修法：全零且被裁 → 改借 GetScreenExt 的左上角兜底（视图本身
                // 就是可见区，它的左上角即该输入控件的起点）。仍拿不到就丢弃本次结果，
                // 让上层沿用上一帧缓存/兜底坐标，不倒推 (0,0)。
                if let Ok(ext) = view.GetScreenExt() {
                    if ext.right > ext.left && ext.bottom > ext.top {
                        rc = windows::Win32::Foundation::RECT {
                            left: ext.left,
                            top: ext.top,
                            right: ext.left,
                            bottom: ext.top,
                        };
                        crate::com::log_event(&format!(
                            "坐标兜底: 全零矩形(clipped) → GetScreenExt 左上角 ({},{})",
                            rc.left, rc.top
                        ));
                    } else {
                        return Ok(());
                    }
                } else {
                    return Ok(());
                }
            }
            if let Ok(mut g) = self.result.lock() {
                *g = Some(rc);
            }
        }
        Ok(())
    }
}

/// 全零矩形判据（第145次，借鉴 ksqsf/weasel-rs 7a86e448）。
/// 部分宿主在文本不可见（如输入框溢出到右边界）时 `GetTextExt` 成功却给
/// `RECT{0,0,0,0}`；它是「没算出来/不可见」的哨兵值，不是屏幕原点上的光标。
/// 命中时改借 `GetScreenExt` 左上角兜底，见 `PositionSession::DoEditSession`。
fn is_all_zero_rect(rc: &windows::Win32::Foundation::RECT) -> bool {
    rc.left == 0 && rc.top == 0 && rc.right == 0 && rc.bottom == 0
}

/// marked text 折叠探测的结果是否可信（2026-12-03 WPS 修复）。
/// 拦掉三类垃圾：空矩形、负坐标、超出主屏尺寸（实测 WPS 给 y=1230 而屏高 1152）。
fn marked_rect_trustworthy(rc: &windows::Win32::Foundation::RECT) -> bool {
    // fix37：原实现按主屏尺寸（SM_CXSCREEN/SM_CYSCREEN）与 `left/top > 0` 判定，
    // 会把左侧/上方副屏的合法矩形（负坐标）误杀，也会把副屏右缘的合法矩形当成出界。
    // 借鉴 ksqsf/weasel-rs layout 的锚点校验思路：按显示器边界（MonitorFromRect）
    // 判定，并限制尺寸防止把整块客户区大框当成锚点。
    crate::com::secure::rect_on_some_monitor(rc)
}

/// 同步查一次光标屏幕矩形。查不到返回 `None`（调用方退回默认位置）。
///
/// 用 `TF_ES_READ | TF_ES_SYNC`：只读会话同步执行是安全的
/// （C++ 那边写文档才需要异步）。代价是每次按键多一次会话开销，
/// 但只有「有候选要显示」时才查，不是每键都查。
pub fn query_caret_rect(context: &ITfContext) -> Option<windows::Win32::Foundation::RECT> {
    let result = std::sync::Arc::new(std::sync::Mutex::new(None));
    let session: ITfEditSession = PositionSession::new(context, result.clone()).into();
    let tid = client_id();
    unsafe {
        context
            .RequestEditSession(
                tid,
                &session,
                windows::Win32::UI::TextServices::TF_ES_READ
                    | windows::Win32::UI::TextServices::TF_ES_SYNC,
            )
            .ok()?;
    }
    // 先取出再返回：直接 `result.lock().ok()?.take()` 会因为临时值的
    // 生命周期在函数返回点之前结束而编译不过。
    let value = match result.lock() {
        Ok(mut g) => g.take(),
        Err(_) => None,
    };
    value
}

/// 写入后把该范围读回来，日志里打「写入 X / 读回 Y」。
///
/// 为什么必须有这一步：`RequestEditSession` 返回 OK、`DoEditSession` 返回 OK，
/// 都可能出现文档里根本没有字（宿主长度上限静默丢弃、range 不在可见文档上等）。
/// 判「上屏成功」只能以读回结果为准。
fn verify_range(
    ec: u32,
    range: &windows::Win32::UI::TextServices::ITfRange,
    expected: &[u16],
    path: &str,
) {
    let mut buf = vec![0u16; expected.len() + 16];
    let mut n: u32 = 0;
    match unsafe { range.GetText(ec, 0, &mut buf, &mut n) } {
        Ok(()) => {
            let got = String::from_utf16_lossy(&buf[..n as usize]);
            let want = String::from_utf16_lossy(expected);
            let ok = got == want;
            crate::com::log_event(&format!(
                "上屏校验[{path}]: 期望={want:?} 读回={got:?} 一致={ok} len={n}"
            ));
        }
        Err(e) => crate::com::log_event(&format!("上屏校验[{path}]: GetText 失败 {e}")),
    }
}

/// 2026-12-23 fix31（借鉴 WindInput b54653e0）：切方案/引擎重建后主动收掉组合。
///
/// 与正常上屏不同，这里**不上屏任何文本**：取出宿主当前组合的范围，清空其中的
/// 嵌入编码，清掉显示属性后调用 `EndComposition`。否则候选窗已隐藏、服务端已清
/// 组合，但用户已敲进去的编码仍留在应用文档里。
#[implement(ITfEditSession)]
struct CancelCompositionSession {
    context: ITfContext,
}

impl ITfEditSession_Impl for CancelCompositionSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        let ctx = &self.context;
        crate::guarded!(
            "CancelCompositionSession::DoEditSession",
            Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL)),
            {
                unsafe {
                    let comp_ctx: ITfContextComposition = ctx.cast()?;
                    let en = comp_ctx.EnumCompositions()?;
                    let mut views = [None::<ITfCompositionView>; 1];
                    let mut fetched = 0u32;
                    en.Next(&mut views, &mut fetched)?;
                    if let Some(view) = views[0].as_ref() {
                        let range = view.GetRange()?;
                        range.SetText(ec, 0, &[])?;
                        if let Ok(p) = ctx.GetProperty(&GUID_PROP_ATTRIBUTE) {
                            let _ = p.Clear(ec, &range);
                        }
                        let sink: ITfCompositionSink = CompositionSink.into();
                        let comp = comp_ctx.TakeOwnership(ec, view, &sink)?;
                        comp.EndComposition(ec)?;
                        crate::com::log_event("切方案: 宿主组合已收掉（编码丢弃）");
                    }
                }
                Ok(())
            }
        )
    }
}

pub fn request_cancel_composition(context: &ITfContext) -> bool {
    let session: ITfEditSession = CancelCompositionSession {
        context: context.clone(),
    }
    .into();
    unsafe {
        context
            .RequestEditSession(client_id(), &session, TF_ES_SYNC | TF_ES_READWRITE)
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_pair_table_covers_required_symbols() {
        let cases = [
            ('(', ')'),
            ('[', ']'),
            ('{', '}'),
            ('<', '>'),
            ('（', '）'),
            ('《', '》'),
            ('〈', '〉'),
            ('「', '」'),
            ('『', '』'),
            ('【', '】'),
            ('“', '”'),
            ('‘', '’'),
        ];
        for (open, close) in cases {
            assert_eq!(auto_pair_open(open), Some(close), "左符号 {open}");
        }
    }

    #[test]
    fn auto_pair_table_is_symmetric_and_never_self() {
        for (open, close) in [
            ('(', ')'),
            ('（', '）'),
            ('《', '》'),
            ('“', '”'),
            ('‘', '’'),
            ('【', '】'),
        ] {
            assert_ne!(open, close);
            // 右符号不能被当成新的左符号，否则连打两个右符号会再补一对。
            assert_eq!(auto_pair_open(close), None, "右符号 {close}");
        }
    }

    #[test]
    fn plain_plan_never_moves_caret() {
        let plan = PairPlan::plain("中国");
        assert_eq!(plan.text, "中国");
        assert_eq!(plan.caret, CaretAdjust::None);
        assert!(!plan.skip_insert);
    }

    /// 2026-12-04 完整方案：中文全角与英文半角映射必须成对覆盖。
    /// 用户明确「两种都要」，锁死 ASCII 与全角符号都在表里。
    #[test]
    fn both_halfwidth_and_fullwidth_pairs_covered() {
        // 英文半角
        for (open, close) in [('(', ')'), ('[', ']'), ('{', '}'), ('<', '>')] {
            assert_eq!(auto_pair_open(open), Some(close));
            assert_eq!(auto_pair_open(close), None, "右符号不能再当左符号");
        }
        // 中文全角
        for (open, close) in [('（', '）'), ('《', '》'), ('“', '”'), ('「', '」')] {
            assert_eq!(auto_pair_open(open), Some(close));
        }
    }

    /// `/bd` 这类符号码直接 commit 一整对时，必须切成两段插入，
    /// 否则光标会停在右半边之后（用户 14:49 实测）。
    #[test]
    fn pair_parts_splits_existing_pair_only() {
        assert_eq!(pair_parts("（）"), Some(("（".into(), "）".into())));
        assert_eq!(pair_parts("《》"), Some(("《".into(), "》".into())));
        assert_eq!(pair_parts("()"), Some(("(".into(), ")".into())));
        // 非成对 / 普通选词不能被误判。
        assert_eq!(pair_parts("（("), None);
        assert_eq!(pair_parts("中国"), None);
        assert_eq!(pair_parts("（"), None);
    }
}
