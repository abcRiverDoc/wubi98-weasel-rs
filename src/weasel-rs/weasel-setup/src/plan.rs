//! 纯计划层：把 CLI 参数翻译成「将要执行的操作清单」。
//!
//! 故意与 Win32 调用分离，目的是：
//! 1. 无管理员权限也能单测（当前会话 ADMIN=NO，真实 install/uninstall 提权不了）；
//! 2. `--dry-run` 打印的清单可与 C++ WeaselSetup 的源码契约逐行对拍；
//! 3. 注册表路径/值/类型全部集中在此，改动一眼可见、可回退。

use std::fmt;

/// 注册表根键（对齐 C++ HKEY_*）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Root {
    Hkcu,
    Hklm,
}

impl fmt::Display for Root {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Root::Hkcu => "HKCU",
            Root::Hklm => "HKLM",
        })
    }
}

/// 注册表值类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueKind {
    Sz,
    Dword,
}

impl fmt::Display for ValueKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ValueKind::Sz => "REG_SZ",
            ValueKind::Dword => "REG_DWORD",
        })
    }
}

/// 一条可执行操作（dry-run 与真实执行共用同一份计划）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// 写注册表值。
    RegSet {
        root: Root,
        path: &'static str,
        name: &'static str,
        kind: ValueKind,
        value: String,
        wow64_64: bool,
    },
    /// 删除注册表键（含子键）。
    RegDeleteTree {
        root: Root,
        path: String,
        wow64_64: bool,
    },
    /// 复制 DLL 到系统目录（install_ime_file）。
    CopyDll {
        src_name: &'static str,
        dest_name: &'static str,
        wow64: bool,
    },
    /// regsvr32 /s [/u] "path" 注册/注销 TSF DLL。
    Regsvr {
        path_kind: DllKind,
        unregister: bool,
        wow64: bool,
    },
    /// ITfInputProcessorProfiles enable / remove language profile。
    EnableProfile {
        enable: bool,
        hant: bool,
    },
    /// input.dll!InstallLayoutOrTip。
    InstallLayoutOrTip {
        hant: bool,
        uninstall: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DllKind {
    SystemWeasel,   // System32\weasel.dll（32 位进程视图）
    SystemWeasel64, // System32\weaselx64.dll（64 位）
    InstWeaselR64,  // <installdir>\weaselx64_rs.dll
    InstWeaselR32,  // <installdir>\weasel_rs32.dll
}

impl fmt::Display for Op {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Op::RegSet { root, path, name, kind, value, wow64_64 } => write!(
                f,
                "REG_SET   {root}\\{path}[{name}] = {value} ({kind}{})",
                if *wow64_64 { ", 64-view" } else { "" }
            ),
            Op::RegDeleteTree { root, path, wow64_64 } => write!(
                f,
                "REG_DEL   {root}\\{path}{}",
                if *wow64_64 { " (64-view)" } else { "" }
            ),
            Op::CopyDll { src_name, dest_name, wow64 } => {
                write!(f, "COPY_DLL  {src_name} -> System32\\{dest_name}{}", if *wow64 { " (wow64)" } else { "" })
            }
            Op::Regsvr { path_kind, unregister, wow64 } => write!(
                f,
                "REGSVR32  {} \"{:?}\"{}",
                if *unregister { "/u /s" } else { "/s" },
                path_kind,
                if *wow64 { " (wow64)" } else { "" }
            ),
            Op::EnableProfile { enable, hant } => write!(
                f,
                "PROFILE   {} lang=0x{:04X}",
                if *enable { "ENABLE" } else { "REMOVE" },
                if *hant { 0x0404 } else { 0x0804 }
            ),
            Op::InstallLayoutOrTip { hant, uninstall } => write!(
                f,
                "ILOT      {} 0x{:04X}:{{A3F4CDED}}{{3D02CAB6}}",
                if *uninstall { "UNINSTALL" } else { "INSTALL" },
                if *hant { 0x0404 } else { 0x0804 }
            ),
        }
    }
}

impl fmt::Display for DllKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            DllKind::SystemWeasel => "System32\\weasel.dll",
            DllKind::SystemWeasel64 => "System32\\weaselx64.dll",
            DllKind::InstWeaselR64 => "<installdir>\\weaselx64_rs.dll",
            DllKind::InstWeaselR32 => "<installdir>\\weasel_rs32.dll",
        })
    }
}

/// 产品固定 GUID（与 weaselx64_rs.dll / NSIS 脚本保持一致）。
#[allow(dead_code)]
pub const CLSID_TS: &str = "{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}";
#[allow(dead_code)]
pub const GUID_PROFILE: &str = "{3D02CAB6-2B8E-4781-BA20-1C9267529467}";
#[allow(dead_code)]
pub const WEASEL_REG_KEY: &str = "Software\\Rime\\Weasel";
#[allow(dead_code)]
pub const WEASEL_UPDATES_KEY: &str = "Software\\Rime\\Weasel\\Updates";
#[allow(dead_code)]
pub const WER_KEY: &str =
    "SOFTWARE\\Microsoft\\Windows\\Windows Error Reporting\\LocalDumps\\WeaselServer.exe";

/// 参数解析结果（对齐 WeaselSetup.cpp::Run 的全部分支）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Help,
    Uninstall,
    UserDir(String),
    SetLanguage(&'static str),
    SetUpdates(&'static str),
    SetToggle(&'static str),
    SetChannel(&'static str),
    /// /i 交互安装（非 silent）— C++ 走 CustomInstall(true) 弹对话框。
    InstallInteractive,
    /// /s 简体静默安装 / /t 繁体静默安装。
    Install { hant: bool, silent: bool },
    /// 无参数：CustomInstall(false) 弹配置对话框（修改已装实例）。
    Configure,
    /// 无法识别的参数：C++ 落到 CustomInstall(false)（弹对话框）。
    Unknown(String),
}

/// 逐字复刻 C++ `Run()` 的参数分派优先级（顺序不可交换）。
pub fn parse_action(arg: Option<&str>) -> Action {
    let Some(a) = arg else { return Action::Configure };
    match a {
        "/?" | "/help" => Action::Help,
        "/u" => Action::Uninstall,
        "/ls" => Action::SetLanguage("chs"),
        "/lt" => Action::SetLanguage("cht"),
        "/le" => Action::SetLanguage("eng"),
        "/eu" => Action::SetUpdates("1"),
        "/du" => Action::SetUpdates("0"),
        "/toggleime" => Action::SetToggle("yes"),
        "/toggleascii" => Action::SetToggle("no"),
        "/testing" => Action::SetChannel("testing"),
        "/release" => Action::SetChannel("release"),
        "/s" => Action::Install { hant: false, silent: true },
        "/t" => Action::Install { hant: true, silent: true },
        "/i" => Action::InstallInteractive,
        _ => {
            if let Some(rest) = a.strip_prefix("/userdir:") {
                Action::UserDir(rest.to_string())
            } else {
                Action::Unknown(a.to_string())
            }
        }
    }
}

/// 生成 `install()` 的操作清单（对齐 imesetup.cpp::install + install_ime_file）。
///
/// C++ 在 NSIS 场景实际只传 `/s` `/t`（old_ime_support=false），所以这里不生成
/// .ime 注册链；保留 `hant` 以区分语言 Profile。
pub fn install_plan(hant: bool, inst_dir: &str, log_dir: &str, user_dir: &str) -> Vec<Op> {
    let mut v = Vec::new();

    // install_ime_file(".dll")：32 位 + 64 位两份，各自 copy + regsvr32 + enable_profile
    v.push(Op::CopyDll { src_name: "weasel.dll", dest_name: "weasel.dll", wow64: false });
    v.push(Op::Regsvr { path_kind: DllKind::SystemWeasel, unregister: false, wow64: false });
    v.push(Op::EnableProfile { enable: true, hant });

    // is_wow64() 分支：64 位样例机恒真（64 位系统 + 32 位进程）。
    v.push(Op::CopyDll { src_name: "weaselx64.dll", dest_name: "weaselx64.dll", wow64: true });
    v.push(Op::Regsvr { path_kind: DllKind::SystemWeasel64, unregister: false, wow64: true });
    v.push(Op::EnableProfile { enable: true, hant });

    // install() 尾部注册表写入
    v.push(Op::RegSet {
        root: Root::Hklm,
        path: WEASEL_REG_KEY,
        name: "WeaselRoot",
        kind: ValueKind::Sz,
        value: inst_dir.to_string(),
        wow64_64: false,
    });
    v.push(Op::RegSet {
        root: Root::Hklm,
        path: WEASEL_REG_KEY,
        name: "ServerExecutable",
        kind: ValueKind::Sz,
        value: "WeaselServer.exe".into(),
        wow64_64: false,
    });

    // InstallLayoutOrTip（固定 PSZTITLE）
    v.push(Op::InstallLayoutOrTip { hant, uninstall: false });

    // WER LocalDumps（4 项，HKLM，64 视图）
    v.push(Op::RegSet { root: Root::Hklm, path: WER_KEY, name: "DumpFolder", kind: ValueKind::Sz, value: log_dir.to_string(), wow64_64: true });
    v.push(Op::RegSet { root: Root::Hklm, path: WER_KEY, name: "DumpType", kind: ValueKind::Dword, value: "0".into(), wow64_64: true });
    v.push(Op::RegSet { root: Root::Hklm, path: WER_KEY, name: "CustomDumpFlags", kind: ValueKind::Dword, value: "0".into(), wow64_64: true });
    v.push(Op::RegSet { root: Root::Hklm, path: WER_KEY, name: "DumpCount", kind: ValueKind::Dword, value: "10".into(), wow64_64: true });

    // CustomInstall 的 HKCU 写入（/s /t 静默路径也走这里）
    v.push(Op::RegSet { root: Root::Hkcu, path: WEASEL_REG_KEY, name: "RimeUserDir", kind: ValueKind::Sz, value: user_dir.to_string(), wow64_64: false });
    v.push(Op::RegSet { root: Root::Hkcu, path: WEASEL_REG_KEY, name: "Hant", kind: ValueKind::Dword, value: if hant { "1" } else { "0" }.into(), wow64_64: false });

    v
}

/// 生成 `uninstall()` 的操作清单（对齐 imesetup.cpp::uninstall）。
pub fn uninstall_plan(hant: bool) -> Vec<Op> {
    let mut v = Vec::new();
    v.push(Op::InstallLayoutOrTip { hant, uninstall: true });
    v.push(Op::Regsvr { path_kind: DllKind::SystemWeasel, unregister: true, wow64: false });
    v.push(Op::EnableProfile { enable: false, hant });
    v.push(Op::Regsvr { path_kind: DllKind::SystemWeasel64, unregister: true, wow64: true });
    v.push(Op::EnableProfile { enable: false, hant });
    v.push(Op::RegDeleteTree { root: Root::Hklm, path: WEASEL_REG_KEY.into(), wow64_64: false });
    v.push(Op::RegDeleteTree { root: Root::Hklm, path: "Software\\Rime".into(), wow64_64: false });
    v.push(Op::RegDeleteTree { root: Root::Hklm, path: WER_KEY.into(), wow64_64: true });
    v
}

/// 生成简单 HKCU 写值的操作清单（对应 /ls /lt /le /eu /du /toggle* /testing /release /userdir）。
pub fn simple_set_plan(action: &Action) -> Vec<Op> {
    match action {
        Action::SetLanguage(v) => vec![Op::RegSet {
            root: Root::Hkcu, path: WEASEL_REG_KEY, name: "Language",
            kind: ValueKind::Sz, value: (*v).into(), wow64_64: false,
        }],
        Action::SetUpdates(v) => vec![Op::RegSet {
            root: Root::Hkcu, path: WEASEL_UPDATES_KEY, name: "CheckForUpdates",
            kind: ValueKind::Sz, value: (*v).into(), wow64_64: false,
        }],
        Action::SetToggle(v) => vec![Op::RegSet {
            root: Root::Hkcu, path: WEASEL_REG_KEY, name: "ToggleImeOnOpenClose",
            kind: ValueKind::Sz, value: (*v).into(), wow64_64: false,
        }],
        Action::SetChannel(v) => vec![Op::RegSet {
            root: Root::Hkcu, path: WEASEL_REG_KEY, name: "UpdateChannel",
            kind: ValueKind::Sz, value: (*v).into(), wow64_64: false,
        }],
        Action::UserDir(v) => vec![Op::RegSet {
            root: Root::Hkcu, path: WEASEL_REG_KEY, name: "RimeUserDir",
            kind: ValueKind::Sz, value: v.clone(), wow64_64: false,
        }],
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_all_args_exact() {
        assert_eq!(parse_action(None), Action::Configure);
        assert_eq!(parse_action(Some("/?")), Action::Help);
        assert_eq!(parse_action(Some("/help")), Action::Help);
        assert_eq!(parse_action(Some("/u")), Action::Uninstall);
        assert_eq!(parse_action(Some("/ls")), Action::SetLanguage("chs"));
        assert_eq!(parse_action(Some("/lt")), Action::SetLanguage("cht"));
        assert_eq!(parse_action(Some("/le")), Action::SetLanguage("eng"));
        assert_eq!(parse_action(Some("/eu")), Action::SetUpdates("1"));
        assert_eq!(parse_action(Some("/du")), Action::SetUpdates("0"));
        assert_eq!(parse_action(Some("/toggleime")), Action::SetToggle("yes"));
        assert_eq!(parse_action(Some("/toggleascii")), Action::SetToggle("no"));
        assert_eq!(parse_action(Some("/testing")), Action::SetChannel("testing"));
        assert_eq!(parse_action(Some("/release")), Action::SetChannel("release"));
        assert_eq!(parse_action(Some("/s")), Action::Install { hant: false, silent: true });
        assert_eq!(parse_action(Some("/t")), Action::Install { hant: true, silent: true });
        assert_eq!(parse_action(Some("/i")), Action::InstallInteractive);
        assert_eq!(parse_action(Some("/userdir:D:\\Rime")), Action::UserDir("D:\\Rime".into()));
        assert_eq!(parse_action(Some("/bogus")), Action::Unknown("/bogus".into()));
    }

    #[test]
    fn install_contract_hans() {
        let p = install_plan(false, "C:\\Program Files\\Rime\\weasel", "C:\\Program Files\\Rime\\weasel\\log", "%APPDATA%\\Rime");
        assert_eq!(p.len(), 15, "C++ 契约：2*(copy+regsvr+profile)=6 + 2 HKLM + 1 ILOT + 4 WER + 2 HKCU");
        assert!(p.iter().any(|o| matches!(o, Op::InstallLayoutOrTip { hant: false, uninstall: false })));
        assert!(p.iter().any(|o| matches!(o, Op::RegSet { name: "WeaselRoot", .. })));
        assert!(p.iter().any(|o| matches!(o, Op::RegSet { name: "Hant", value, .. } if value == "0")));
    }

    #[test]
    fn install_contract_hant() {
        let p = install_plan(true, "D:\\w", "D:\\w\\log", "D:\\u");
        assert!(p.iter().any(|o| matches!(o, Op::InstallLayoutOrTip { hant: true, uninstall: false })));
        assert!(p.iter().any(|o| matches!(o, Op::RegSet { name: "Hant", value, .. } if value == "1")));
        assert!(p.iter().any(|o| matches!(o, Op::EnableProfile { hant: true, .. })));
    }

    #[test]
    fn uninstall_contract() {
        let p = uninstall_plan(false);
        assert_eq!(p.len(), 8);
        assert_eq!(p.iter().filter(|o| matches!(o, Op::Regsvr { unregister: true, .. })).count(), 2);
        assert_eq!(p.iter().filter(|o| matches!(o, Op::EnableProfile { enable: false, .. })).count(), 2);
        assert_eq!(p.iter().filter(|o| matches!(o, Op::RegDeleteTree { .. })).count(), 3);
        assert!(p.iter().any(|o| matches!(o, Op::InstallLayoutOrTip { uninstall: true, .. })));
    }

    #[test]
    fn simple_sets_target_correct_keys() {
        assert_eq!(simple_set_plan(&Action::SetLanguage("chs"))[0].to_string(),
            "REG_SET   HKCU\\Software\\Rime\\Weasel[Language] = chs (REG_SZ)");
        assert_eq!(simple_set_plan(&Action::SetUpdates("0"))[0].to_string(),
            "REG_SET   HKCU\\Software\\Rime\\Weasel\\Updates[CheckForUpdates] = 0 (REG_SZ)");
        assert_eq!(simple_set_plan(&Action::SetToggle("no"))[0].to_string(),
            "REG_SET   HKCU\\Software\\Rime\\Weasel[ToggleImeOnOpenClose] = no (REG_SZ)");
    }
}
