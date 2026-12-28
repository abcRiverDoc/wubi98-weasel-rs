//! UILess 宿主候选列表 UIElement（2026-12-24 fix37，借鉴 ksqsf/weasel-rs
//! `candidate_list` 机制，**只学机制自己实现**）。
//!
//! 全屏游戏、部分 UWP / 现代应用属于 UILess 宿主：它们通过
//! `ITfUIElementMgr::BeginUIElement` 返回 `*pbShow = FALSE`（或随后调
//! `ITfUIElement::Show(FALSE)`）要求输入法**不弹外置候选窗**，改由宿主自己从
//! `ITfCandidateListUIElement` 读取候选来绘制。
//!
//! 此前我们对外只暴露外置候选窗（candhost64），这类宿主里候选窗要么被全屏盖住、
//! 要么看不见。现在每次候选变化：
//!
//! * 调 `BeginUIElement` 登记候选列表；`*pbShow == FALSE` → 隐藏外置候选窗；
//! * 已有列表 → 更新候选/高亮后 `UpdateUIElement`；
//! * 候选清空 / 停用 → `EndUIElement`。
//!
//! 宿主不支持 / `BeginUIElement` 失败时自动退化为今天的行为（照常显示外置候选窗），
//! 任何失败都不影响输入。列表固定只报告一页（服务端只下发当前页候选）。

#![allow(non_snake_case)]

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::com::log_line;
use windows::core::{implement, BSTR, GUID, Interface, Result};
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_NOTIMPL, S_FALSE};
use windows::Win32::UI::TextServices::{
    ITfCandidateListUIElement, ITfCandidateListUIElement_Impl, ITfContext, ITfDocumentMgr,
    ITfThreadMgr, ITfUIElement, ITfUIElementMgr, ITfUIElement_Impl, TF_CLUIE_COUNT,
    TF_CLUIE_CURRENTPAGE, TF_CLUIE_DOCUMENTMGR, TF_CLUIE_PAGEINDEX, TF_CLUIE_SELECTION,
    TF_CLUIE_STRING,
};

/// 候选列表 UIElement 的 GUID（自定义，系统只要求 GetGUID 返回稳定值）。
const GUID_CANDIDATE_LIST: GUID = GUID::from_u128(0x9E2B7A40_5C1D_4F6A_8B3E_2F7C1A6D9B04);

#[derive(Clone, PartialEq)]
struct PageData {
    texts: Vec<String>,
    selected: u32,
}

/// 候选列表对象与前端共享的状态。
struct Shared {
    page: Mutex<PageData>,
    /// 宿主是否要求隐藏外置候选窗（BeginUIElement 返回 FALSE 或 Show(FALSE)）。
    host_hides: AtomicBool,
    shown: AtomicBool,
    doc: Mutex<Option<ITfDocumentMgr>>,
}

impl Shared {
    fn page(&self) -> std::sync::MutexGuard<'_, PageData> {
        self.page.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// 当前已登记到宿主的候选列表。
struct Published {
    id: u32,
    manager: ITfUIElementMgr,
    shared: Arc<Shared>,
}

thread_local! {
    /// 只在本线程（TSF 回调线程 / STA）使用。
    static CURRENT: RefCell<Option<Published>> = const { RefCell::new(None) };
}

#[implement(ITfUIElement, ITfCandidateListUIElement, Agile = false)]
struct CandidateList {
    shared: Arc<Shared>,
}

impl ITfUIElement_Impl for CandidateList_Impl {
    fn GetDescription(&self) -> Result<BSTR> {
        crate::guarded!("uielement.GetDescription", Ok(BSTR::from("五笔98候选列表")), {
            Ok(BSTR::from("五笔98候选列表"))
        })
    }

    fn GetGUID(&self) -> Result<GUID> {
        Ok(GUID_CANDIDATE_LIST)
    }

    fn Show(&self, bshow: windows::core::BOOL) -> Result<()> {
        crate::guarded!("uielement.Show", Ok(()), {
            let on = bshow.as_bool();
            self.shared.shown.store(on, Ordering::Release);
            // 宿主要求隐藏/显示候选列表 = 要求隐藏/显示外置候选窗。
            self.shared.host_hides.store(!on, Ordering::Release);
            Ok(())
        })
    }

    fn IsShown(&self) -> Result<windows::core::BOOL> {
        Ok(self.shared.shown.load(Ordering::Acquire).into())
    }
}

impl ITfCandidateListUIElement_Impl for CandidateList_Impl {
    fn GetUpdatedFlags(&self) -> Result<u32> {
        Ok(TF_CLUIE_DOCUMENTMGR
            | TF_CLUIE_COUNT
            | TF_CLUIE_SELECTION
            | TF_CLUIE_STRING
            | TF_CLUIE_PAGEINDEX
            | TF_CLUIE_CURRENTPAGE)
    }

    fn GetDocumentMgr(&self) -> Result<ITfDocumentMgr> {
        let doc = self.shared.doc.lock().unwrap_or_else(|e| e.into_inner()).clone();
        doc.ok_or_else(|| windows::core::Error::from(E_FAIL))
    }

    fn GetCount(&self) -> Result<u32> {
        Ok(self.shared.page().texts.len() as u32)
    }

    fn GetSelection(&self) -> Result<u32> {
        let page = self.shared.page();
        if page.texts.is_empty() {
            // TSF 约定：没有选中项返回 S_FALSE。
            return Err(windows::core::Error::from(S_FALSE));
        }
        Ok(page.selected.min(page.texts.len().saturating_sub(1) as u32))
    }

    fn GetString(&self, uindex: u32) -> Result<BSTR> {
        let page = self.shared.page();
        page.texts
            .get(uindex as usize)
            .map(|s| BSTR::from(s.as_str()))
            .ok_or_else(|| windows::core::Error::from(E_INVALIDARG))
    }

    /// 服务端只下发当前页候选：永远只有一页。
    fn GetPageIndex(&self, pindex: *mut u32, usize: u32, pupagecnt: *mut u32) -> Result<()> {
        crate::guarded!("uielement.GetPageIndex", Ok(()), {
            if pupagecnt.is_null() {
                return Err(windows::core::Error::from(E_INVALIDARG));
            }
            unsafe {
                *pupagecnt = 1;
                if !pindex.is_null() && usize > 0 {
                    *pindex = 0;
                }
            }
            Ok(())
        })
    }

    fn SetPageIndex(&self, _pindex: *const u32, _upagecnt: u32) -> Result<()> {
        Err(windows::core::Error::from(E_NOTIMPL))
    }

    fn GetCurrentPage(&self) -> Result<u32> {
        Ok(0)
    }
}

/// fix71：游戏/全屏宿主 `BeginUIElement` 返回 `pbShow=FALSE` 却不自绘时的兜底开关。
/// 默认关闭；`WEASEL_UIELEMENT_FORCE_EXTERNAL=1` 或 weasel.yaml
/// `style/force_external_candidate: 1` 打开。
pub fn force_external_enabled() -> bool {
    let env_on = std::env::var("WEASEL_UIELEMENT_FORCE_EXTERNAL")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    env_on || crate::style::load().force_external_candidate
}

/// 同步候选列表到宿主 UIElement。返回 `true` = 照常显示外置候选窗；
/// `false` = 宿主明确要求自绘，外置候选窗应隐藏。
///
/// 宿主不支持或出错时一律返回 `true`（保持原有外置候选窗行为）。
pub fn publish(
    thread_mgr: &ITfThreadMgr,
    ctx: Option<&ITfContext>,
    texts: &[String],
    selected: usize,
) -> bool {
    let page = PageData {
        texts: texts.to_vec(),
        selected: selected as u32,
    };
    let doc = ctx.and_then(|c| unsafe { c.GetDocumentMgr().ok() });
    let mut show_external = true;
    CURRENT.with(|cur| {
        let mut cur = cur.borrow_mut();
        if let Some(p) = cur.as_ref() {
            let mut paged = p.shared.page();
            let changed = *paged != page;
            if changed {
                *paged = page;
            }
            drop(paged);
            if let Some(doc) = doc {
                *p.shared.doc.lock().unwrap_or_else(|e| e.into_inner()) = Some(doc);
            }
            if changed {
                if unsafe { p.manager.UpdateUIElement(p.id) }.is_err() {
                    // 更新失败不致命：下一次候选变化会再试；宿主若已丢弃该列表，
                    // 重建交给 EndUIElement（见 clear）后的下一次 Begin。
                }
            }
            let host_hides = p.shared.host_hides.load(Ordering::Acquire);
            show_external = !host_hides || force_external_enabled();
            if host_hides && show_external {
                log_line("UIElement: 宿主自绘但 force_external 已开 → 仍显示外置候选窗");
            }
            return;
        }
        let Ok(manager) = thread_mgr.cast::<ITfUIElementMgr>() else {
            return; // 宿主不支持 UIElement → 保持外置候选窗
        };
        let shared = Arc::new(Shared {
            page: Mutex::new(page),
            host_hides: AtomicBool::new(false),
            shown: AtomicBool::new(true),
            doc: Mutex::new(doc),
        });
        let element: ITfUIElement = CandidateList {
            shared: shared.clone(),
        }
        .into();
        let mut show = windows::core::BOOL(1);
        let mut id = 0u32;
        match unsafe { manager.BeginUIElement(&element, &mut show, &mut id) } {
            Ok(()) => {
                let host_hides = !show.as_bool();
                shared.host_hides.store(host_hides, Ordering::Release);
                shared.shown.store(!host_hides, Ordering::Release);
                show_external = !host_hides || force_external_enabled();
                if host_hides && show_external {
                    log_line("UIElement: BeginUIElement pbShow=FALSE，force_external 已开 → 外置候选窗照常显示");
                }
                log_line(&format!(
                    "UIElement: BeginUIElement ok id={id} pbShow={} → 外置候选窗{}",
                    show.as_bool(),
                    if host_hides { "隐藏（宿主自绘）" } else { "照常显示" }
                ));
                *cur = Some(Published {
                    id,
                    manager,
                    shared,
                });
            }
            Err(e) => {
                // 宿主拒绝（如递归调用 E_UNEXPECTED）→ 本次退化为外置候选窗。
                log_line(&format!("UIElement: BeginUIElement 失败 {e} → 继续用外置候选窗"));
            }
        }
    });
    show_external
}

/// 候选清空 / 停用：结束已登记的候选列表。
pub fn clear() {
    CURRENT.with(|cur| {
        if let Some(p) = cur.borrow_mut().take() {
            p.shared.host_hides.store(false, Ordering::Release);
            p.shared.shown.store(false, Ordering::Release);
            let _ = unsafe { p.manager.EndUIElement(p.id) };
        }
    });
}
