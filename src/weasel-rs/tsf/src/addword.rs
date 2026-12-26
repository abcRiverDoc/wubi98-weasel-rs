//! 加词弹窗。
//!
//! # ⚠️ 实验分支 · 未验证 · 不要直接启用（2026-11-26 归档）
//!
//! 本文件的「TSF 让位」方案（`set_handover`）**在本机实测不成立**，原因不是实现错误，
//! 而是环境约束：`Get-WinUserLanguageList` 显示系统只装了 **1 个输入法，就是五笔98自己**。
//! `Deactivate()` 之后没有第二个中文 IME 可以接手，词条框里打出来的只能是英文字母。
//! **跨进程弹窗同样无解** —— 新进程一样找不到中文输入法。
//!
//! 要在弹窗里让用户直接输入中文，只剩「弹窗内置输入」一条路：
//! 自己把编码变成汉字（走服务端 `process_key` 拿候选、自己画候选条）。
//! 详见 `docs/更新必查项目清单.md` 的 `4s` 第九之三、九之四两节。
//!
//! 保留本文件的原因：所有 `Deactivate`/`Activate` 的坑、以及"必须在 PostMessage
//! 里让位、不能在按键回调里让位"的经验，对以后做独立进程方案仍然有效。
//!
//! ## 为什么由前端弹、而且词条只读
//!
//! C++ 注释（`CandidateOps.cpp:4005`）记了原因：
//!
//! > 旧做法在服务端进程里 RunDialog 弹窗，用 `future.wait_for(10min)` 同步阻塞了
//! > 处理按键的线程；用户在框里打中文时按键要经 前端→IPC→服务端 才能出字，
//! > 而服务端正卡着等弹窗返回 —— 中文永远打不进去（死锁）。
//! > 现在服务端只登记默认值，随 UI 响应带给前端（`ctx.addword`），
//! > 由前端在宿主进程弹窗（输入法天然可用），填完回传 ADD_WORD_COMMIT。
//!
//! 我们这里多一层风险：TSF DLL 就在宿主进程里。弹窗时若允许用户在 EDIT 里
//! 打中文，按键会重新进到 `OnKeyDown`（而我们正在模态循环里）—— 重入自己。
//! 所以**词条设为只读**（它就是用户刚打的那个词，取当前高亮候选），
//! 只让改编码和权重：编码是 ASCII、权重是数字，都不会唤起输入法。
//!
//! ## 协议
//!
//! ```text
//! 服务端 → 前端   ctx.addword=1|词条|编码|权重
//! 前端   → 服务端 写 %TEMP%\weasel_addword.txt（UTF-8，"词条\t编码"）
//!                 + ADD_WORD_COMMIT(wParam = 权重)
//! ```
//!
//! `ADD_WORD_COMMIT = 0x8011`（`WeaselIPC.h` 枚举，从 `WM_APP+1` 起第 17 个）。

use std::cell::RefCell;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsChild, IsWindow};
use windows::Win32::Foundation::HINSTANCE;
use windows::Win32::UI::WindowsAndMessaging::*;

/// `WEASEL_IPC_ADD_WORD_COMMIT` 的枚举值（2026-12-01 A-8：统一从 client.rs 引入）。
pub use crate::client::WEASEL_IPC_ADD_WORD_COMMIT;

/// 服务端登记的一条加词请求。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AddWordRequest {
    pub word: String,
    pub code: String,
    pub weight: u32,
}

/// 解析 `ctx.addword=1|词条|编码|权重`。
pub fn parse(value: &str) -> Option<AddWordRequest> {
    let v = value
        .strip_prefix("ctx.addword=")
        .unwrap_or(value);
    let parts: Vec<&str> = v.split('|').collect();
    if parts.len() < 4 || parts[0] != "1" {
        return None;
    }
    // **词条允许为空**（2026-11-25 实测）：服务端的 `DoAdd` 用「候选快照」
    // 当默认词条，而按 Ctrl+= 时快照经常是空的（组字已结束 / 候选窗已隐藏），
    // 于是 `ctx.addword=1|||100`。以前这里要求非空就直接返回 None，
    // 结果窗口永远不弹。词条本来就该由用户自己填，空着正好。
    let word = parts[1].trim().to_string();
    Some(AddWordRequest {
        word,
        code: parts[2].trim().to_string(),
        weight: parts[3].trim().parse().unwrap_or(100),
    })
}

// 控件句柄 + 结果，放在 thread_local：窗口过程是 C ABI 回调，拿不到闭包。
thread_local! {
    static DLG: RefCell<Option<DlgState>> = const { RefCell::new(None) };
    /// 用户点了「确定」后暂存的结果。**由调用方在下一次按键时取走**并发送
    /// `ADD_WORD_COMMIT` —— 窗口过程里拿不到 IPC client，不能当场发。
    static PENDING_RESULT: RefCell<Option<(String, String, u32)>> = const { RefCell::new(None) };
    /// TSF 线程管理器（AddRef 过的克隆）。加词窗拿到焦点时用它把 TSF
    /// **临时让给系统输入法**，见 `WM_APP_TSF_HANDOVER` 的说明。
    static MGR: RefCell<Option<windows::Win32::UI::TextServices::ITfThreadMgr>> =
        const { RefCell::new(None) };
}

/// 自定义消息：加词窗拿到焦点后再做 TSF 交接。
///
/// **为什么不在 `show()` 里直接 Deactivate**：`show()` 是从 `OnKeyDown`
/// 里调的，此时我们还在 TSF 的按键回调栈上，当场 Deactivate 等于在自己
/// 回调里拆自己的连接。改成 PostMessage，等回调返回、窗口消息循环再处理。
const WM_APP_TSF_HANDOVER: u32 = 0x8000 + 0x51;
// 交接状态，避免重复 Deactivate / Activate 打日志刷屏。
thread_local! {
    static HANDED_OVER: RefCell<bool> = const { RefCell::new(false) };
}

/// 登记线程管理器（由 `run_addword_dialog_direct` 在弹窗前调用）。
pub fn set_thread_mgr(mgr: Option<windows::Win32::UI::TextServices::ITfThreadMgr>) {
    MGR.with(|m| *m.borrow_mut() = mgr);
}

/// 把 TSF 让出去 / 收回来。
///
/// ## 为什么必须让
///
/// `ITfKeyEventSink` 对**整个线程**生效，而加词窗就在这个线程里。只要我们还
/// 是活动输入法，词条框里的每个键都会先经过我们 —— 要么被当五笔编码吃掉
/// （用户看到「敲了没反应」），要么放行后 EDIT 仍然拿不到中文（我们没有
/// IMM32 侧的转换器，放行只是把键交回去）。
///
/// 所以正解是**让位**：`ITfThreadMgr::Deactivate()` 让该线程退回系统默认输入法
/// （微软拼音等），EDIT 就能正常打中文；窗口失焦或关闭时 `Activate()` 收回。
///
/// C++ 版没这一步，是因为它跑的是自己的模态消息循环，宿主消息泵被挡住，
/// 按键根本到不了 TSF —— 属于"顺带让位"。Rust 版是非阻塞设计，必须显式做。
fn set_handover(on: bool) {
    let already = HANDED_OVER.with(|h| {
        let mut b = h.borrow_mut();
        let was = *b;
        *b = on;
        was
    });
    if already == on {
        return;
    }
    let mgr = MGR.with(|m| m.borrow().clone());
    let Some(mgr) = mgr else { return };
    unsafe {
        if on {
            match mgr.Deactivate() {
                Ok(()) => crate::com::log_event("加词窗: TSF 已让位（系统输入法接管词条框）"),
                Err(e) => crate::com::log_event(&format!("加词窗: Deactivate 失败 {e}")),
            }
        } else {
            match mgr.Activate() {
                Ok(client_id) => {
                    crate::com::log_event(&format!("加词窗: TSF 已收回 client={client_id}"))
                }
                Err(e) => crate::com::log_event(&format!("加词窗: Activate 失败 {e}")),
            }
        }
    }
}

struct DlgState {
    hwnd: HWND,
    edit_word: HWND,
    edit_code: HWND,
    edit_weight: HWND,
    result: Option<(String, String, u32)>,
    word: String,
}

const ID_WORD_EDIT: usize = 1000;
const ID_OK: usize = 1001;
const ID_CANCEL: usize = 1002;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = wp.0 & 0xFFFF;
            let notify = (wp.0 >> 16) & 0xFFFF;
            // 词条改动 → 编码实时重算（对应 C++ 的 MAKE_WUBI_CODE）
            if id == ID_WORD_EDIT && notify == EN_CHANGE as usize {
                DLG.with(|d| {
                    if let Some(st) = d.borrow().as_ref() {
                        let mut buf = [0u16; 256];
                        let n = GetWindowTextW(st.edit_word, &mut buf);
                        let word = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
                        let word = word.trim();
                        if word.is_empty() {
                            return;
                        }
                        let code = crate::radical::make_wubi_code(word);
                        if !code.is_empty() {
                            let cw = wide(&code);
                            let _ = SetWindowTextW(st.edit_code, PCWSTR(cw.as_ptr()));
                        }
                    }
                });
            }
            if id == ID_OK {
                DLG.with(|d| {
                    if let Some(st) = d.borrow().as_ref() {
                        let mut bufw = [0u16; 256];
                        let nw = GetWindowTextW(st.edit_word, &mut bufw);
                        let word = String::from_utf16_lossy(&bufw[..nw.max(0) as usize])
                            .trim()
                            .to_string();
                        let mut buf = [0u16; 256];
                        let n = GetWindowTextW(st.edit_code, &mut buf);
                        let code = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
                        let mut buf2 = [0u16; 32];
                        let n2 = GetWindowTextW(st.edit_weight, &mut buf2);
                        let wtext = String::from_utf16_lossy(&buf2[..n2.max(0) as usize]);
                        let weight: u32 = wtext.trim().parse().unwrap_or(100);
                        let final_word = if word.is_empty() { st.word.clone() } else { word };
                        PENDING_RESULT.with(|p| {
                            *p.borrow_mut() =
                                Some((final_word, code.trim().to_string(), weight));
                        });
                    }
                });
                let _ = DestroyWindow(hwnd);
            } else if id == ID_CANCEL {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        // 拿到焦点 → 把 TSF 让给系统输入法，词条框里才能打中文
        WM_APP_TSF_HANDOVER => {
            set_handover(true);
            LRESULT(0)
        }
        // 焦点在窗口内外来回切时跟随切换：离开就收回（否则别的程序也打不了中文）
        WM_ACTIVATE => {
            let active = (wp.0 & 0xFFFF) as u32;  // 0 = WA_INACTIVE
            set_handover(active != 0);
            LRESULT(0)
        }
        WM_DESTROY => {
            // 兜底收回：窗口以任何方式销毁（确定/取消/Alt+F4/宿主退出）都要还原
            set_handover(false);
            // **绝不能调 `PostQuitMessage`**：我们没有自己的消息循环，
            // 这个调用会把 `WM_QUIT` 丢进**宿主线程**的队列 —— 宿主应用
            // （记事本、浏览器…）会直接退出/停止响应，表现为「整个输入法
            // 在所有程序里都打不了中文」。这是 2026-11-25 的严重事故。
            //
            // 正确做法：只清掉自己的状态。
            DLG.with(|d| *d.borrow_mut() = None);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// 弹出加词窗口（**非阻塞**）。
///
/// ## 为什么不能在这里开消息循环
///
/// 这个函数是在 TSF 的 `OnKeyDown` 回调里被调的，而 `OnKeyDown` 跑在
/// **宿主进程的输入处理线程**上。上一版在这里用
/// `while GetMessageW(...)` 做模态循环，结果宿主线程被我们卡住，
/// 键盘消息无法派发到我们刚创建的窗口 —— 用户看到的现象就是
/// **「窗口出来了，但敲什么都没反应」**。
///
/// 正确做法：`CreateWindowExW` 之后**立刻返回**，消息交给宿主已有的
/// 消息泵派发（我们是宿主进程里的 DLL，消息循环是宿主在跑）。
/// 用户点「确定」→ 窗口过程把结果塞进 `PENDING_RESULT`，
/// 由调用方在下一次按键时取走并发送 `ADD_WORD_COMMIT`。
pub fn show(req: &AddWordRequest, parent: HWND) {
    unsafe {
        let cls_name = wide("WeaselRsAddWord");
        let hinst: HINSTANCE = GetModuleHandleW(PCWSTR::null())
            .map(|m| HINSTANCE(m.0))
            .unwrap_or_default();

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: PCWSTR(cls_name.as_ptr()),
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(
                (windows::Win32::Graphics::Gdi::COLOR_WINDOW.0 + 1) as *mut core::ffi::c_void,
            ),
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);

        // **同一时间只允许一个加词窗**（2026-11-25 修）：
        // 之前这里「提到前台」之后忘了 `return`，于是每按一次 Ctrl+= 就多
        // 建一个窗口 —— 实测日志里连开 3 个、都没关，堆在屏幕上。
        // 后来按 Ctrl+= 时输入被最上面那个窗口吃掉，表现为「候选能出、
        // 但上不了屏」。
        let existing = DLG.with(|d| {
            d.borrow()
                .as_ref()
                .map(|st| st.hwnd)
                .filter(|h| !h.is_invalid() && unsafe { IsWindow(Some(*h)).as_bool() })
        });
        if let Some(h) = existing {
            let _ = SetForegroundWindow(h);
            let _ = SetFocus(Some(h));
            crate::com::log_event("加词窗: 已存在，提到前台（不重复创建）");
            return;
        }

        DLG.with(|d| {
            *d.borrow_mut() = Some(DlgState {
                hwnd: HWND::default(),
                edit_word: HWND::default(),
                edit_code: HWND::default(),
                edit_weight: HWND::default(),
                result: None,
                word: req.word.clone(),
            })
        });

        let title = wide("加词");
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_DLGMODALFRAME,
            PCWSTR(cls_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            380,
            230,
            Some(parent),
            None,
            Some(hinst),
            None,
        )
        .unwrap_or_default();
        if hwnd.is_invalid() {
            crate::com::log_event("加词窗: CreateWindowExW 失败");
            DLG.with(|d| *d.borrow_mut() = None);
            return;
        }

        let mk = |class: &str, text: &str, style: WINDOW_STYLE, x: i32, y: i32, w: i32, h: i32, id: usize| {
            let c = wide(class);
            let t = wide(text);
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(c.as_ptr()),
                PCWSTR(t.as_ptr()),
                style,
                x,
                y,
                w,
                h,
                Some(hwnd),
                Some(HMENU(id as *mut core::ffi::c_void)),
                Some(hinst),
                None,
            )
            .unwrap_or_default()
        };

        mk("STATIC", "词条", WS_CHILD | WS_VISIBLE, 20, 22, 80, 20, 0);
        // 回退到普通 EDIT：RICHEDIT50W + msftedit.dll 会让 ctfmon 崩溃
        // （Unknown Hard Error），2026-11-25 实测。
        let e_word = mk(
            "EDIT",
            &req.word,
            WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            100, 18, 250, 24, ID_WORD_EDIT,
        );

        mk("STATIC", "编码", WS_CHILD | WS_VISIBLE, 20, 62, 80, 20, 0);
        let code_init = if req.code.is_empty() {
            crate::radical::make_wubi_code(&req.word)
        } else {
            req.code.clone()
        };
        let e_code = mk(
            "EDIT",
            &code_init,
            WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            100, 58, 250, 24, 0,
        );

        mk("STATIC", "权重", WS_CHILD | WS_VISIBLE, 20, 102, 80, 20, 0);
        let e_weight = mk(
            "EDIT",
            &req.weight.to_string(),
            WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_NUMBER as u32),
            100, 98, 100, 24, 0,
        );

        mk("BUTTON", "确定", WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
           180, 145, 80, 28, ID_OK);
        mk("BUTTON", "取消", WS_CHILD | WS_VISIBLE, 270, 145, 80, 28, ID_CANCEL);

        DLG.with(|d| {
            if let Some(st) = d.borrow_mut().as_mut() {
                st.hwnd = hwnd;
                st.edit_word = e_word;
                st.edit_code = e_code;
                st.edit_weight = e_weight;
            }
        });

        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(e_word));
        // 让位动作延后到消息循环里做：此刻我们仍在 TSF 的按键回调栈上。
        let _ = PostMessageW(Some(hwnd), WM_APP_TSF_HANDOVER, WPARAM(0), LPARAM(0));
        crate::com::log_event(&format!(
            "加词窗: 已创建(非阻塞) hwnd={:?} 词条框={:?}",
            hwnd, e_word
        ));
    }
}

/// 加词窗是否正在前台（含其子控件）。
///
/// ## 为什么要这个判断
///
/// TSF 的 `ITfKeyEventSink` 对**整个线程**生效 —— 我们自己弹出的窗口也在
/// 拦截范围内。用户在词条框里打字时，按键会先进 `OnTestKeyDown`，
/// 被 `dispatch_key` 当五笔编码吃掉，**永远到不了 EDIT 控件**。
/// 这就是「窗口看得见、敲什么都没反应」的真正原因（模态循环只是表象，
/// 上一轮改成非阻塞也没用）。
///
/// 所以窗口在前台时必须**整体放行**：`OnTestKeyDown`/`OnKeyDown` 直接
/// 返回 false，让 EDIT 用 IMM32 自己处理（中文也能正常输入）。
pub fn is_dialog_active() -> bool {
    DLG.with(|d| {
        let b = d.borrow();
        let Some(st) = b.as_ref() else { return false };
        if st.hwnd.is_invalid() {
            return false;
        }
        unsafe {
            // **必须先确认窗口还活着**：窗口销毁后 DLG 里可能留着旧句柄，
            // 而句柄会被系统复用 —— 不加这道检查会把「别的程序的前台窗口」
            // 误判成我们的加词窗，于是整个输入法对所有按键都放行（罢工）。
            if !IsWindow(Some(st.hwnd)).as_bool() {
                return false;
            }
            let fg = GetForegroundWindow();
            if fg == st.hwnd {
                return true;
            }
            IsChild(st.hwnd, fg).as_bool()
        }
    })
}

/// 取走用户确认的加词结果（由调用方在下一次按键时发送 IPC）。
pub fn take_result() -> Option<(String, String, u32)> {
    PENDING_RESULT.with(|p| p.borrow_mut().take())
}

/// 写 `%TEMP%\weasel_addword.txt`（UTF-8，`词条\t编码`）。服务端从这里读。
pub fn write_result(word: &str, code: &str) -> bool {
    let Ok(tmp) = std::env::var("TEMP") else {
        return false;
    };
    let path = std::path::Path::new(&tmp).join("weasel_addword.txt");
    std::fs::write(&path, format!("{word}\t{code}")).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_request() {
        let r = parse("ctx.addword=1|你好|wqvb|100").expect("应能解析");
        assert_eq!(r.word, "你好");
        assert_eq!(r.code, "wqvb");
        assert_eq!(r.weight, 100);
    }

    #[test]
    fn reject_inactive() {
        assert!(parse("ctx.addword=0|你好|wqvb|100").is_none());
        assert!(parse("ctx.addword=").is_none());
        assert!(parse("garbage").is_none());
    }

    /// 词条为空也要能弹窗（服务端候选快照为空时的常见情况）
    #[test]
    fn allow_empty_word() {
        let r = parse("ctx.addword=1|||100").expect("空词条也应弹窗，让用户自己填");
        assert_eq!(r.word, "");
        assert_eq!(r.weight, 100);
    }
}
