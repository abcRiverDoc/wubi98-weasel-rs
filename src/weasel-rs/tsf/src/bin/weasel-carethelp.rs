//! weasel-carethelp.exe —— MSAA 取点辅助进程（fix33）。
//!
//! 由 TSF 前端按需拉起（`caret_helper::ensure_helper`），无窗口无界面。
//! 主循环：等命名共享内存里的取点请求 → `AccessibleObjectFromWindow(OBJID_CARET)`
//! → `accLocation` → 写回结果。2 秒无请求或请求方进程退出则自退。
//!
//! 只做这一件事：把「可能阻塞/有崩溃风险的跨进程 MSAA 调用」隔离在独立进程里。

fn main() {
    if let Some(arg) = std::env::args().nth(1) {
        if arg == "--version" {
            println!("weasel-carethelp 1.0");
            return;
        }
    }
    weasel_tsf_rs::caret_helper::run_helper_main();
}
