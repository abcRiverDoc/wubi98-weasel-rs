//! 统一小工具（2026-12-28 fix79）
//!
//! 背景：`wide()` 在全仓 13 个 crate 里各写一份、日志写 `%TEMP%` 的
//! `OpenOptions::append` 三行样板也在 6 个 crate 里重复、`now_ms()` 同样到处抄。
//! 这些是纯粹的「可重复 → 统一」项，收拢到这里一份，各 crate 引用即可。
//!
//! 原则：只放**无业务语义**的纯工具（字符串/时间/日志），不引入任何依赖，
//! 不碰宿主状态与全局变量。

use std::io::Write;

/// UTF-8 字符串 → NUL 结尾的 UTF-16（Win32 `W` 系列 API 的通用入参）。
///
/// 与全仓各处手写的 `.encode_utf16().chain(once(0)).collect()` 完全等价。
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 当前 Unix 毫秒（`SystemTime::now()` 距 UNIX_EPOCH 的毫秒数，失败为 0）。
///
/// 全仓 `now_ms()` / `now_unix_ms()` / `now_unix_ms2()` 的统一口径。
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 追加一行到 `%TEMP%\<name>`（换行符 `\n`）。
///
/// 进包后不能依赖开发机路径；日志失败静默忽略，绝不影响主流程。
/// 全仓「`OpenOptions::new().create(true).append(true).open(...)` + writeln」样板统一走这里。
pub fn write_temp_log(name: &str, msg: &str) {
    let path = std::env::temp_dir().join(name);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{}", msg);
    }
}

/// 同一份写日志但自动加时间戳（`<unix_ms> <msg>`）。给需要时间列的日志用。
pub fn write_temp_log_ts(name: &str, msg: &str) {
    write_temp_log(name, &format!("{} {}", now_ms(), msg));
}

/// 安装目录定位（fix79 统一）：
/// 1. `WEASEL_ROOT` 环境变量（调试/测试）；
/// 2. 当前 exe/模块所在目录（装了 WeaselServer.exe 才算安装根）；
/// 3. 扫描 `%ProgramFiles%\Rime\weasel-*` 含 WeaselServer.exe 的最新目录。
///
/// 与 `tsf/src/paths.rs` 的 `install_dir()` 同口径；tsf 内保留原函数名做薄包装。
pub fn install_dir() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;

    if let Ok(p) = std::env::var("WEASEL_ROOT") {
        let pb = PathBuf::from(&p);
        if pb.is_dir() {
            return Some(pb);
        }
    }

    /// 当前进程 exe 所在目录。
    fn self_dir() -> Option<PathBuf> {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
    }

    /// 在所有 `weasel-*` 目录里找含 `file` 的最新一个。
    fn find_in_installed(file: &str) -> Option<PathBuf> {
        let base = std::env::var("ProgramFiles").ok().map(|p| PathBuf::from(p).join("Rime"))?;
        if !base.is_dir() {
            return None;
        }
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&base)
            .ok()?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.is_dir()
                    && p.file_name()
                        .and_then(|s| s.to_str())
                        .map_or(false, |s| s.starts_with("weasel-"))
            })
            .collect();
        dirs.sort();
        dirs.into_iter()
            .rev()
            .find_map(|d| {
                let c = d.join(file);
                c.exists().then_some(c)
            })
    }

    self_dir()
        .filter(|d| d.join("WeaselServer.exe").exists())
        .or_else(|| find_in_installed("WeaselServer.exe").and_then(|p| p.parent().map(|d| d.to_path_buf())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_dir_respects_env_override() {
        let p = std::env::temp_dir().join("weasel_util_root_test");
        let _ = std::fs::create_dir_all(&p);
        std::env::set_var("WEASEL_ROOT", &p);
        let got = install_dir();
        std::env::remove_var("WEASEL_ROOT");
        assert_eq!(got, Some(p.clone()));
        let _ = std::fs::remove_dir_all(&p);
    }

    #[test]
    fn wide_is_nul_terminated_utf16() {
        let v = wide("ab中");
        assert_eq!(v.last(), Some(&0u16));
        assert_eq!(&v[..3], &['a' as u16, 'b' as u16, '中' as u16]);
        assert_eq!(wide(""), vec![0u16]);
    }

    #[test]
    fn now_ms_is_positive() {
        assert!(now_ms() > 1_600_000_000_000, "now_ms 应是 2020 年之后的毫秒");
    }

    #[test]
    fn write_temp_log_appends_and_is_silent_on_bad_path() {
        let name = format!("weasel_util_test_{}.log", std::process::id());
        let p = std::env::temp_dir().join(&name);
        let _ = std::fs::remove_file(&p);
        write_temp_log(&name, "line1");
        write_temp_log(&name, "line2");
        let got = std::fs::read_to_string(&p).unwrap();
        assert!(got.contains("line1"));
        assert!(got.contains("line2"));
        let _ = std::fs::remove_file(&p);
        // 不存在的目录不能 panic
        write_temp_log("no_such_dir_zzz\\x.log", "x");
    }
}
