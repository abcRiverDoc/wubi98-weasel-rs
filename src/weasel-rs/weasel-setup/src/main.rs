// 发布版必须是 GUI 子系统：安装器 ExecToLog 调用时弹黑控制台会让用户误关/卡死
// （与 WeaselServer.exe 同一教训）。调试版保留控制台看 dry-run 输出。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! 五笔98 · 安装/注册工具（Rust 版，忠实复刻 WeaselSetup.exe）。
//!
//! 与 C++ 完全一致的 CLI（/u /i /s /t /ls /lt /le /eu /du /toggleime /
//! toggleascii /testing /release /userdir:<dir> /?），以及注册表/TSF 写入契约。
//!
//! 额外提供 `--dry-run`（不落盘，打印操作清单）——供无管理员权限时与 C++ 对拍。
//!
//! 设计：plan.rs（纯逻辑，可单测）→ apply.rs（Win32 执行）。
//! 只学 C++ 的机制与参数，不引用其代码。

mod apply;
mod plan;

use plan::{Action, Op};

const USAGE: &str = "\
Usage: WeaselSetup.exe [options]
/? or /help    - Show this help message
/u             - Uninstall Weasel
/i             - Install Weasel
/s             - Install Weasel (Simplified Chinese)
/t             - Install Weasel (Traditional Chinese)
/ls            - Set Weasel language to Simplified Chinese
/lt            - Set Weasel language to Traditional Chinese
/le            - Set Weasel language to English
/eu            - Enable automatic update check
/du            - Disable automatic update check
/toggleime     - Toggle IME on open/close(ctrl+space)
/toggleascii   - Toggle ASCII on open/close(ctrl+space)
/testing       - Set update channel to testing
/release       - Set update channel to release
/userdir:<dir> - Set user directory
";

/// 对齐 C++ RestartAsAdmin：ShellExecuteEx(runas) 并等子进程退出，返回其退出码。
fn restart_as_admin(arg: &str) -> i32 {
    apply::restart_as_admin(arg)
}

fn print_plan(action: &Action, ops: &[Op], hant: bool) {
    println!("=== WeaselSetup dry-run ===");
    println!("action : {action:?}");
    println!("lang   : {}", if hant { "0x0404 (hant)" } else { "0x0804 (hans)" });
    println!("ops    : {}", ops.len());
    for (i, op) in ops.iter().enumerate() {
        println!("  [{:02}] {op}", i + 1);
    }
}

/// 真正执行计划：逐条 apply。
///
/// 对齐 C++ `imesetup.cpp` 的 `retval += func(...)` 语义：单条失败**不中断**，
/// 继续执行剩余操作（尤其 EnableProfile / InstallLayoutOrTip），最后累加返回非 0。
/// 旧实现「遇错即停」在这里造成过实机故障：regsvr32 对系统目录 weasel.dll 失败
/// 后直接返回，导致 EnableProfile 未执行、HKCU 的 TSF Enable 停在 0 → 装完打不了字。
fn run_ops(ops: &[Op], hant: bool) -> i32 {
    let mut rc = 0;
    for op in ops {
        if let Err(e) = apply::apply_op(op, hant) {
            eprintln!("[RustSetup] 失败：{op} -> {e}");
            rc = 1;
        }
    }
    rc
}

fn main() -> std::process::ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let dry_run = argv.iter().any(|a| a == "--dry-run");
    let arg = argv.iter().find(|a| !a.starts_with("--")).map(|s| s.as_str());
    let action = plan::parse_action(arg);

    // 需要提权的动作：uninstall / install*；简单 HKCU 写值与 /? 不需要。
    let needs_admin = matches!(
        action,
        Action::Uninstall | Action::Install { .. } | Action::InstallInteractive | Action::Configure
    );
    // /configure 无参数在 C++ 里也会提权（走到 IsProcAdmin 检查）。
    let elevated = apply::is_admin();
    if needs_admin && !elevated && !dry_run {
        if let Some(a) = arg {
            let code = restart_as_admin(a);
            if code != 0 {
                eprintln!("[RustSetup] 请求提权失败（exit={code}）");
            }
            return std::process::ExitCode::from(code as u8);
        }
    }

    let code: i32 = match action {
        Action::Help => {
            print!("{USAGE}");
            0
        }
        Action::UserDir(_) | Action::SetLanguage(_) | Action::SetUpdates(_)
        | Action::SetToggle(_) | Action::SetChannel(_) => {
            let ops = plan::simple_set_plan(&action);
            if dry_run { print_plan(&action, &ops, false); return std::process::ExitCode::from(0); }
            run_ops(&ops, false)
        }
        Action::Install { hant, silent: _ } => {
            let (inst, log, user) = apply::derived_paths();
            let ops = plan::install_plan(hant, &inst, &log, &user);
            if dry_run { print_plan(&action, &ops, hant); return std::process::ExitCode::from(0); }
            let rc = run_ops(&ops, hant);
            if rc == 0 && elevated {
                eprintln!("[RustSetup] 安装完成。");
            }
            rc
        }
        Action::InstallInteractive => {
            // C++ /i 走 CustomInstall(true)：弹对话框让用户选语言/目录。
            // Rust 版为保证无人值守一致性，采取与 /s 相同的静默安装（简体），
            // 并读取注册表已有 Hant/RimeUserDir 决定语言（与 C++ 默认值一致）。
            let hant = apply::read_hant();
            let (inst, log, user) = apply::derived_paths();
            let ops = plan::install_plan(hant, &inst, &log, &user);
            if dry_run { print_plan(&action, &ops, hant); return std::process::ExitCode::from(0); }
            run_ops(&ops, hant)
        }
        Action::Uninstall => {
            let hant = apply::read_hant();
            let ops = plan::uninstall_plan(hant);
            if dry_run { print_plan(&action, &ops, hant); return std::process::ExitCode::from(0); }
            run_ops(&ops, hant)
        }
        Action::Configure | Action::Unknown(_) => {
            // C++ 无参数走 CustomInstall(false) 弹设置对话框并重启服务端 + 重新部署。
            // 这里保持无 GUI 的等价副作用：写回当前目录与语言，触发一次部署。
            let (inst, log, user) = apply::derived_paths();
            let hant = apply::read_hant();
            let mut ops = plan::simple_set_plan(&Action::UserDir(user.clone()));
            ops.extend(plan::simple_set_plan(&Action::SetLanguage(if hant { "cht" } else { "chs" })));
            let _ = (inst, log);
            if dry_run { print_plan(&action, &ops, hant); return std::process::ExitCode::from(0); }
            run_ops(&ops, hant)
        }
    };
    std::process::ExitCode::from(code as u8)
}
