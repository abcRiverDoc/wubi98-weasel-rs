//! 语言栏按钮：在任务栏语言区显示「中 / 英」。
//!
//! 最小实现：**只负责显示**，点击切换留到后面（`OnClick` 空实现），
//! 这样即使没写完也不会因为用户点它而崩宿主。
//!
//! ## 两个接口都要实现
//!
//! `ITfLangBarItemButton` **继承** `ITfLangBarItem`：
//! * `ITfLangBarItem`：`GetInfo` / `GetStatus` / `Show` / `GetTooltipString`
//! * `ITfLangBarItemButton`：`GetText` / `GetIcon` / `OnClick` / `InitMenu` / `OnMenuSelect`
//!
//! 所以 `#[implement]` 里要同时列两个接口，漏一个就编不过。

#![allow(non_snake_case)]

use windows::core::{implement, BSTR, Interface, Result};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::TextServices::{
    GUID_LBI_INPUTMODE, ITfLangBarItem, ITfLangBarItemButton, ITfLangBarItemButton_Impl,
    ITfLangBarItem_Impl, ITfMenu, TF_LANGBARITEMINFO, TF_LBI_STYLE_BTN_BUTTON,
    TF_LBI_STYLE_BTN_MENU, TF_LBI_STYLE_SHOWNINTRAY, TfLBIClick,
};

/// 语言栏按钮 GUID：**必须用系统标准的 `GUID_LBI_INPUTMODE`**。
///
/// 2026-11-24 实测：用自己编的 GUID 时 `AddItem` 返回 false，按钮不显示。
/// C++ `WeaselTSF/LanguageBar.cpp:371` 用的就是 `GUID_LBI_INPUTMODE` ——
/// 系统只对标准“输入模式”GUID 显示语言栏按钮。
pub const GUID_LANGBAR_ITEM: windows::core::GUID = GUID_LBI_INPUTMODE;

pub const DESCRIPTION: &str = "五笔98（Rust 测试）";

#[implement(ITfLangBarItem, ITfLangBarItemButton)]
pub struct LangBarButton {
    /// 当前方案，用于显示「五 / 拼 / 英」。
    /// 0 = 五笔，1 = 拼音，2 = 英文。由 `TextService` 在每次按键后更新。
    mode: std::sync::Arc<std::sync::atomic::AtomicU8>,
}

/// 方案码 -> 语言栏文字。
pub const MODE_WUBI: u8 = 0;
pub const MODE_PINYIN: u8 = 1;
pub const MODE_ASCII: u8 = 2;

impl LangBarButton {
    pub fn new(mode: std::sync::Arc<std::sync::atomic::AtomicU8>) -> Self {
        Self { mode }
    }
}

#[allow(non_snake_case)]
impl ITfLangBarItem_Impl for LangBarButton_Impl {
    /// `GetInfo` 是**出参**形式：系统给一块结构，我们往里填。
    fn GetInfo(&self, pinfo: *mut TF_LANGBARITEMINFO) -> Result<()> {
        crate::guarded!("langbar.GetInfo", Ok(()), {
        if pinfo.is_null() {
            return Ok(());
        }
        unsafe {
            let info = &mut *pinfo;
            info.clsidService = super::CLSID_WEASEL_RS;
            info.guidItem = GUID_LANGBAR_ITEM;
            // 与 C++ `LanguageBar.cpp:105` 一致：按钮 + 菜单 + 显示在托盘。
            // 之前只写了 BTN_BUTTON，按钮不显示。
            info.dwStyle = TF_LBI_STYLE_BTN_BUTTON
                | TF_LBI_STYLE_BTN_MENU
                | TF_LBI_STYLE_SHOWNINTRAY;
            info.ulSort = 1;
            for slot in info.szDescription.iter_mut() {
                *slot = 0;
            }
            for (dst, src) in info
                .szDescription
                .iter_mut()
                .zip(DESCRIPTION.encode_utf16().take(31))
            {
                *dst = src;
            }
        }
        Ok(())
    }
        )
    }

    /// 状态位：HIDDEN(1) / DISABLED(2) / BUSY(4)。恒为「可见且可用」。
    fn GetStatus(&self) -> Result<u32> {
        crate::guarded!("langbar.GetStatus", Ok(0), {
        Ok(0)
    }
        )
    }

    fn Show(&self, _fshow: windows::core::BOOL) -> Result<()> {
        crate::guarded!("langbar.Show", Ok(()), {
        Ok(())
    }
        )
    }

    fn GetTooltipString(&self) -> Result<BSTR> {
        crate::guarded!("langbar.GetTooltipString", Ok(BSTR::from("")), {
        Ok(BSTR::from(""))
    }
        )
    }
}

#[allow(non_snake_case)]
impl ITfLangBarItemButton_Impl for LangBarButton_Impl {
    /// 语言栏文字：当前方案（五 / 拼 / 英）。
    ///
    /// C++ 版是用图标表示方案（`_style.current_zhung_icon`），
    /// 这里改成文字 —— 更直白，也不用随包带一堆图标资源。
    fn GetText(&self) -> Result<BSTR> {
        crate::guarded!("langbar.GetText", Ok(BSTR::from("五")), {
        use std::sync::atomic::Ordering;
        let text = match self.mode.load(Ordering::Relaxed) {
            MODE_ASCII => "英",
            MODE_PINYIN => "拼",
            _ => "五",
        };
        Ok(BSTR::from(text))
    }
        )
    }

    /// 图标：2026-12-24 用户定案，状态栏/语言栏图标统一用内嵌的机械螃蟹图
    /// （与托盘图标同源，`com/icon.rs` 生成 HICON）。文字（五/拼/英）仍保留在
    /// `GetText`，支持图标的宿主优先显示图标。
    fn GetIcon(&self) -> Result<windows::Win32::UI::WindowsAndMessaging::HICON> {
        crate::guarded!("langbar.GetIcon", Ok(windows::Win32::UI::WindowsAndMessaging::HICON::default()), {
        Ok(crate::com::icon::crab_hicon())
    }
        )
    }

    /// 点击：**本阶段故意不做任何事**。切中英要靠 Compartment，
    /// 那是下一步；这里乱写会把输入法状态搅乱。
    fn OnClick(&self, _click: TfLBIClick, _pt: &POINT, _prc: *const RECT) -> Result<()> {
        crate::guarded!("langbar.OnClick", Ok(()), {
        Ok(())
    }
        )
    }

    /// 右键菜单（左键单击触发 OnClick，右键走这里）。暂不做菜单。
    fn InitMenu(&self, _pmenu: windows::core::Ref<'_, ITfMenu>) -> Result<()> {
        crate::guarded!("langbar.InitMenu", Ok(()), {
        Ok(())
    }
        )
    }

    /// 菜单项被选中。没有菜单，所以不会有调用。
    fn OnMenuSelect(&self, _wid: u32) -> Result<()> {
        crate::guarded!("langbar.OnMenuSelect", Ok(()), {
        Ok(())
    }
        )
    }
}

/// 把按钮挂到语言栏上。返回是否成功。
pub fn add_to_langbar(
    thread_mgr: &windows::Win32::UI::TextServices::ITfThreadMgr,
    mode: std::sync::Arc<std::sync::atomic::AtomicU8>,
) -> bool {
    use windows::Win32::UI::TextServices::ITfLangBarItemMgr;
    unsafe {
        let mgr = match thread_mgr.cast::<ITfLangBarItemMgr>() {
            Ok(m) => m,
            Err(e) => {
                crate::com::log_line(&format!("langbar: cast ITfLangBarItemMgr 失败 {e}"));
                return false;
            }
        };
        let button: ITfLangBarItemButton = LangBarButton::new(mode).into();
        let item = match button.cast::<ITfLangBarItem>() {
            Ok(i) => i,
            Err(e) => {
                crate::com::log_line(&format!("langbar: cast ITfLangBarItem 失败 {e}"));
                return false;
            }
        };
        match mgr.AddItem(&item) {
            Ok(()) => {
                crate::com::log_line("langbar: AddItem 成功");
                true
            }
            Err(e) => {
                // 2026-11-24：之前只记 `langbar add = false`，
                // 分不清是 cast 失败还是 AddItem 失败。现在记 hr。
                crate::com::log_line(&format!("langbar: AddItem 失败 {e}"));
                false
            }
        }
    }
}
