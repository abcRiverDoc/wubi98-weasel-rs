//! 统一资源定位（2026-12-01）
//!
//! 背景：连续三天踩同一个坑——各种资源路径写死版本目录（`weasel-1.0.0`），
//! 升级到 1.0.0/1.0.0/1.0.0 后全部失效：加词窗起不来、服务端找不到、
//! 版本显示错。借鉴 MSIME `client-core` 的"资源定位统一管"思路，把散落在
//! com/mod.rs 各处的探测收拢到这里。
//!
//! 原则：
//! 1. **不写死版本号**——扫描 `ProgramFiles\Rime\weasel-*` 取含目标文件的最新目录；
//! 2. **优先本 DLL 目录**（正常安装场景最快最准）；
//! 3. **环境变量可覆盖**（WEASEL_ROOT / WEASEL_ADDWORD_GUI 便于调试与测试）。
//!
//! 纯逻辑、不依赖宿主状态，可单元测试。

use std::path::{Path, PathBuf};

/// 安装根目录（ProgramFiles\Rime）。
fn rime_base() -> Option<PathBuf> {
    if let Ok(pf) = std::env::var("ProgramFiles") {
        let p = PathBuf::from(pf).join("Rime");
        if p.is_dir() {
            return Some(p);
        }
    }
    None
}

/// 当前 DLL / 宿主所在目录。
fn self_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
}

/// 在所有 `weasel-*` 目录中，找含 `file` 的最新一个（版本号字符串升序）。
fn find_in_installed(file: &str) -> Option<PathBuf> {
    let base = rime_base()?;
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
    for dir in dirs.into_iter().rev() {
        let candidate = dir.join(file);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

/// 通用定位：优先 env 覆盖 → 自身目录 → 扫描安装目录。
fn locate(env_key: &str, file: &str) -> Option<PathBuf> {
    if let Ok(p) = std::env::var(env_key) {
        let pb = PathBuf::from(&p);
        if pb.exists() {
            return Some(pb);
        }
    }
    if let Some(dir) = self_dir() {
        let candidate = dir.join(file);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    find_in_installed(file)
}

/// 定位 `WeaselServer.exe`。
pub fn server_exe() -> Option<PathBuf> {
    locate("WEASEL_SERVER", "WeaselServer.exe")
}

/// 定位 `addword_gui.exe`（加词浮层）。
pub fn addword_gui() -> Option<PathBuf> {
    locate("WEASEL_ADDWORD_GUI", "addword_gui.exe")
        .or_else(|| {
            // 历史兼容：LOCALAPPDATA\Rime 下可能有一份用户放的工具
            std::env::var("LOCALAPPDATA").ok().map(|p| {
                PathBuf::from(p).join("Rime").join("addword_gui.exe")
            }).filter(|p| p.exists())
        })
}

/// 定位候选渲染器 `candhost64.exe`。
pub fn candhost_exe() -> Option<PathBuf> {
    locate("WEASEL_CANDHOST", "candhost64.exe")
}

/// 定位 MSAA 取点辅助进程 `weasel-carethelp.exe`（fix33）。
pub fn carethelp_exe() -> Option<PathBuf> {
    locate("WEASEL_CARETHELP", "weasel-carethelp.exe")
}

/// 当前安装目录（供日志/诊断用）。
pub fn install_dir() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("WEASEL_ROOT") {
        let pb = PathBuf::from(&p);
        if pb.is_dir() {
            return Some(pb);
        }
    }
    self_dir()
        .filter(|d| d.join("WeaselServer.exe").exists())
        .or_else(|| find_in_installed("WeaselServer.exe").and_then(|p| p.parent().map(|d| d.to_path_buf())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locate_uses_env_override() {
        // 用一个必定存在的临时文件验证 env 优先
        let p = std::env::temp_dir().join("weasel_paths_test_marker.txt");
        std::fs::write(&p, b"ok").unwrap();
        std::env::set_var("WEASEL_TEST_MARKER", &p);
        let got = locate("WEASEL_TEST_MARKER", "weasel_paths_test_marker.txt");
        assert_eq!(got, Some(p.clone()));
        std::env::remove_var("WEASEL_TEST_MARKER");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn locate_returns_none_for_missing_file() {
        // 不存在的 env 与文件时不应 panic
        std::env::remove_var("WEASEL_TEST_MISSING");
        let got = locate("WEASEL_TEST_MISSING", "__definitely_missing__.exe");
        // 自身目录和安装目录都不可能有这个文件
        assert!(got.is_none());
    }
}
