//! 命令直通车（Rust 服务端实现）。
//!
//! 实装进程是 `WeaselServer.exe`（server-bin），所以功能必须落在这里；
//! C++ `CandidateOps.cpp` 的同名实现只作为旧构建链参考，不进 888 包。
//!
//! 启用开关：优先 `%APPDATA%\Rime\weasel.custom.yaml`，其次 Rime 编译产物
//! `%APPDATA%\Rime\build\weasel.yaml`，再其次程序目录 `data/weasel.yaml`；
//! 全都没有声明时默认开启，保证新电脑装完不用改任何配置就能用。
//! 用户命令：`%APPDATA%\Rime\command_direct.txt`，
//! 格式 `编码<TAB>说明<TAB>fg|bg|X|x<TAB>程序或路径[|参数]`。
//! 命令候选在服务端虚拟候选层生成，选中后执行命令，文本绝不上屏。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
use windows::core::{PCWSTR, PWSTR};
#[cfg(windows)]
use windows::Win32::Foundation::HWND;
#[cfg(windows)]
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
#[cfg(windows)]
use windows::Win32::UI::Shell::{
    ShellExecuteW, SHBrowseForFolderW, SHGetPathFromIDListW, BROWSEINFOW,
    BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS,
};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const TOKEN_PREFIX: &str = "\x01CMD|";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug)]
struct Entry {
    code: String,
    label: String,
    target: String,
    foreground: bool,
}

struct Cache {
    at: Option<Instant>,
    entries: Vec<Entry>,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache {
    at: None,
    entries: Vec::new(),
});

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn log(msg: &str) {
    crate::ai_complete::write_temp_log("weasel_command_direct.log", msg);
}

fn user_dir() -> PathBuf {
    let appdata = std::env::var("APPDATA").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(appdata).join("Rime")
}

/// 从一段 YAML 文本里读 command_direct/enabled（不存在该段返回 None）。
/// 2026-12-13 修复：原先只读 `%APPDATA%\Rime\weasel.yaml`，但 Rime 把发行版
/// 配置编译到 `%APPDATA%\Rime\build\weasel.yaml`，用户目录通常**没有** weasel.yaml
/// （只有 weasel.custom.yaml 覆盖）→ enabled() 恒为 false → 命令直通车永不生效。
/// C++ 版走 rime_get_api()->config_open("weasel") 读的是编译配置，故 C++ 版正常。
fn yaml_bool(v: &str) -> bool {
    let v = v.split('#').next().unwrap_or("").trim().trim_matches(['"', '\'']);
    v == "true" || v == "True" || v == "TRUE" || v == "1" || v == "yes"
}

fn parse_enabled(text: &str) -> Option<bool> {
    let mut in_section = false;
    for line in text.lines() {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let s = trimmed.trim();
        if let Some(rest) = s.strip_prefix("command_direct:") {
            in_section = true;
            // 支持单行写法：`command_direct: {enabled: false}`。
            if let Some(v) = rest.trim_start().split('}').next().and_then(|x| x.strip_prefix('{')).and_then(|x| x.split_once("enabled:").map(|p| p.1)) {
                return Some(yaml_bool(v));
            }
            continue;
        }
        if in_section {
            if s.is_empty() || s.starts_with('#') {
                continue;
            }
            // 顶格的新顶层键（Rime 编译产物里的段只有 2 空格缩进）。
            if !trimmed.starts_with(' ') && !s.starts_with("enabled:") {
                in_section = false;
                continue;
            }
            if let Some(v) = s.strip_prefix("enabled:") {
                return Some(yaml_bool(v));
            }
        }
    }
    None
}

/// 可注入路径的实现，便于对「全新机器、用户目录没有 weasel.yaml」做回归测试。
fn enabled_from(ud: &Path, exe_dir: Option<&Path>) -> bool {
    // 优先级：用户覆盖 > Rime 编译产物 > 用户目录发行副本 > 程序目录发行副本。
    let mut candidates: Vec<PathBuf> = vec![
        ud.join("weasel.custom.yaml"),
        ud.join("build").join("weasel.yaml"),
        ud.join("weasel.yaml"),
    ];
    if let Some(dir) = exe_dir {
        candidates.push(dir.join("data").join("weasel.yaml"));
    }
    for path in candidates {
        if let Ok(text) = fs::read_to_string(&path) {
            if let Some(v) = parse_enabled(&text) {
                return v;
            }
        }
    }
    // 2026-12-13：新机刚装完、Rime 还没 deploy 时上面文件可能都不存在。
    // 发行版默认就是开启，所以「无声明」按开启处理，绝不让功能静默失效。
    true
}

fn enabled() -> bool {
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf()));
    enabled_from(&user_dir(), exe_dir.as_deref())
}

fn builtins() -> Vec<Entry> {
    vec![
        Entry { code: "oav".into(), label: "打开程序目录".into(), target: "@shared".into(), foreground: true },
        Entry { code: "ocm".into(), label: "打开终端".into(), target: "@terminal".into(), foreground: true },
        Entry { code: "odn".into(), label: "文件管理器".into(), target: "explorer.exe".into(), foreground: true },
        Entry { code: "ogj".into(), label: "打开用户目录".into(), target: "@user".into(), foreground: true },
        Entry { code: "ojs".into(), label: "打开计算器".into(), target: "calc.exe".into(), foreground: false },
        // 888-fix3：dcge = 打开包内 YAML 编辑器（Ferrite MIT，只保留 YAML 编辑能力），
        // 默认编辑用户 weasel.custom.yaml；Live Pipeline 已在 portable/config.json 关闭。
        Entry { code: "dcge".into(), label: "编辑码表YAML".into(), target: "@editor".into(), foreground: true },
    ]
}

fn parse_line(line: &str) -> Option<Entry> {
    let s = line.trim_end_matches(['\r', '\n']);
    let t = s.trim();
    if t.is_empty() || t.starts_with('#') {
        return None;
    }
    let f: Vec<&str> = s.split('\t').collect();
    if f.len() < 4 {
        return None;
    }
    let code = f[0].trim().to_ascii_lowercase();
    if code.is_empty() || code.len() > 16 || !code.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let label = f[1].trim().to_string();
    let target = f[3].trim().to_string();
    if label.is_empty() || target.is_empty() {
        return None;
    }
    let foreground = match f[2].trim() {
        "fg" | "foreground" | "X" => true,
        "bg" | "background" | "x" => false,
        _ => return None,
    };
    Some(Entry { code, label, target, foreground })
}

fn load_entries_from(ud: &Path, exe_dir: Option<&Path>) -> Vec<Entry> {
    if !enabled_from(ud, exe_dir) {
        return Vec::new();
    }
    let mut out = builtins();
    if let Ok(text) = fs::read_to_string(ud.join("command_direct.txt")) {
        for line in text.lines() {
            let Some(e) = parse_line(line) else { continue };
            if let Some(old) = out.iter_mut().find(|x| x.code == e.code) {
                *old = e;
            } else {
                out.push(e);
            }
        }
    }
    out
}

fn load_entries() -> Vec<Entry> {
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf()));
    load_entries_from(&user_dir(), exe_dir.as_deref())
}

fn entries() -> Vec<Entry> {
    let mut cache = lock(&CACHE);
    let now = Instant::now();
    if cache.at.map_or(true, |t| now.duration_since(t) > Duration::from_secs(1)) {
        cache.entries = load_entries();
        cache.at = Some(now);
    }
    cache.entries.clone()
}

fn make_token(index: usize) -> String {
    format!("{}{}", TOKEN_PREFIX, index)
}

pub fn is_token(text: &str) -> bool {
    text.strip_prefix(TOKEN_PREFIX)
        .and_then(|s| s.parse::<usize>().ok())
        .is_some()
}

/// 命中精确编码时返回 (候选显示文字, 上屏拦截 token)。
pub fn match_code(code: &str) -> Option<(String, String)> {
    let code = code.to_ascii_lowercase();
    entries()
        .iter()
        .position(|e| e.code == code)
        .map(|i| (entries()[i].label.clone(), make_token(i)))
}

fn expand_env(s: &str) -> String {
    let mut out = s.to_string();
    for (k, v) in [("%APPDATA%", std::env::var("APPDATA")),
                  ("%TEMP%", std::env::var("TEMP")),
                  ("%LOCALAPPDATA%", std::env::var("LOCALAPPDATA"))] {
        if let Ok(v) = v {
            out = out.replace(k, &v);
        }
    }
    out
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn dict_path_file() -> PathBuf {
    user_dir().join("dcge_dict_path.txt")
}

fn has_yaml(p: &Path) -> bool {
    if !p.is_dir() {
        return false;
    }
    fs::read_dir(p)
        .ok()
        .map(|it| {
            it.filter_map(Result::ok).any(|e| {
                e.path()
                    .extension()
                    .and_then(|x| x.to_str())
                    .map(|x| x.eq_ignore_ascii_case("yaml") || x.eq_ignore_ascii_case("yml"))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

/// 新机口径：依次试用户记忆路径 → %APPDATA%\Rime\dict\wubi98_ci → 程序目录相对路径。
fn resolve_dict_yaml_dir(exe_dir: Option<&Path>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(text) = fs::read_to_string(dict_path_file()) {
        let t = text.trim();
        if !t.is_empty() {
            candidates.push(PathBuf::from(t));
        }
    }
    candidates.push(user_dir().join("dict/wubi98_ci"));
    if let Some(d) = exe_dir {
        candidates.push(d.join("dict/wubi98_ci"));
        candidates.push(d.join("payload/userdir/dict/wubi98_ci"));
        candidates.push(d.join("../dict/wubi98_ci"));
    }
    candidates.into_iter().find(|p| has_yaml(p))
}

#[cfg(windows)]
fn pick_dict_yaml_dir() -> Option<PathBuf> {
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let title: Vec<u16> = "请选择 wubi98_ci 码表目录（以后 dcge 默认打开这里）\0"
        .encode_utf16().collect();
    let mut display = [0u16; 260];
    let mut path = [0u16; 260];
    let bi = BROWSEINFOW {
        hwndOwner: HWND(std::ptr::null_mut()),
        pidlRoot: std::ptr::null_mut(),
        pszDisplayName: PWSTR(display.as_mut_ptr()),
        lpszTitle: PCWSTR(title.as_ptr()),
        ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
        lpfn: None,
        lParam: windows::Win32::Foundation::LPARAM(0),
        iImage: 0,
    };
    let pidl = unsafe { SHBrowseForFolderW(&bi) };
    let chosen = if pidl.is_null() {
        None
    } else {
        let ok = unsafe { SHGetPathFromIDListW(pidl, &mut path) }.as_bool();
        unsafe { CoTaskMemFree(Some(pidl as *const std::ffi::c_void)) };
        if ok {
            let end = path.iter().position(|&c| c == 0).unwrap_or(path.len());
            Some(PathBuf::from(String::from_utf16_lossy(&path[..end])))
        } else {
            None
        }
    };
    if hr.0 == 0 {
        unsafe { CoUninitialize() };
    }
    chosen
}

fn dict_yaml_args(exe_dir: Option<&Path>) -> Vec<String> {
    let dir = match resolve_dict_yaml_dir(exe_dir) {
        Some(d) => d,
        None => {
            #[cfg(windows)]
            {
                if let Some(d) = pick_dict_yaml_dir() {
                    let _ = fs::write(dict_path_file(), d.to_string_lossy().as_bytes());
                    log(&format!("命令直通车: dcge 记住码表目录 {}", d.display()));
                    d
                } else {
                    return Vec::new();
                }
            }
            #[cfg(not(windows))]
            return Vec::new();
        }
    };
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|x| x.to_str())
                .map(|x| x.eq_ignore_ascii_case("yaml") || x.eq_ignore_ascii_case("yml"))
                .unwrap_or(false)
        })
        .collect();
    files.sort();
    if files.is_empty() {
        vec![dir.to_string_lossy().into_owned()]
    } else {
        files.into_iter().map(|p| p.to_string_lossy().into_owned()).collect()
    }
}

fn run_entry(e: &Entry) {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let (target, params) = match e.target.split_once('|') {
        Some((a, b)) => (a.trim().to_string(), expand_env(b.trim())),
        None => (e.target.trim().to_string(), String::new()),
    };
    let mut editor_args: Vec<String> = Vec::new();
    let app = match target.as_str() {
        // 包内 YAML 编辑器：Ferrite（MIT）便携版，默认打开 wubi98_ci 码表目录里的 yaml。
        "@editor" => {
            editor_args = dict_yaml_args(exe_dir.as_deref());
            exe_dir
            .as_ref()
            .map(|d| d.join("dcge.exe").to_string_lossy().into_owned())
            .unwrap_or_else(|| "dcge.exe".to_string())
        }
        "@shared" | "@user" => {
            // 对齐 C++：@shared = WeaselSharedDataPath().parent_path() = 程序安装目录；
            // @user = WeaselUserDataPath() = %APPDATA%\Rime。
            let root = if target == "@shared" {
                std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                    .unwrap_or_else(user_dir)
            } else {
                user_dir()
            };
            let _ = Command::new("explorer.exe").arg(root).spawn();
            log(&format!("命令直通车: {} -> explorer 目录", e.code));
            return;
        }
        "@terminal" => "cmd.exe".to_string(),
        _ => expand_env(&target),
    };

    let is_url = app.starts_with("http://")
        || app.starts_with("https://")
        || app.starts_with("mailto:")
        || app.starts_with("file://");
    let is_dir = PathBuf::from(&app).is_dir();
    if is_url || is_dir {
        let _ = Command::new("explorer.exe").arg(&app).spawn();
        log(&format!("命令直通车: {} -> explorer {}", e.code, app));
        return;
    }

    // 前台命令（尤其 QQNT 这类单实例 GUI）必须用 ShellExecuteW(SW_SHOWNORMAL)，
    // 让 Windows 走 Shell 激活已有窗口；直接 Command::spawn() 只拿到 pid，
    // 已有实例时窗口不会到前台，用户会觉得「命令没生效」。
    // @editor 要走多参数命令行（多个 yaml 作为多标签），保留 Command 路径。
    #[cfg(windows)]
    if e.foreground && target != "@editor" {
        let op = wide("open");
        let file = wide(&app);
        let par = wide(&params);
        let dir = wide("");
        let rc = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(op.as_ptr()),
                PCWSTR(file.as_ptr()),
                PCWSTR(par.as_ptr()),
                PCWSTR(dir.as_ptr()),
                SW_SHOWNORMAL,
            )
        };
        let code = rc.0 as isize;
        if code > 32 {
            log(&format!("命令直通车: {} -> ShellExecute ok fg=1 target={}", e.code, app));
        } else {
            log(&format!("命令直通车: {} -> ShellExecute 失败 code={} target={}", e.code, code, app));
        }
        return;
    }

    let mut cmd = Command::new(&app);
    if target == "@editor" {
        cmd.args(&editor_args);
    } else if !params.is_empty() {
        cmd.arg(&params);
    }
    #[cfg(windows)]
    if !e.foreground {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    match cmd.spawn() {
        Ok(child) => log(&format!(
            "命令直通车: {} -> pid={} fg={} target={}",
            e.code, child.id(), e.foreground, app
        )),
        Err(err) => log(&format!(
            "命令直通车: {} 启动失败 err={} target={}",
            e.code, err, app
        )),
    }
}

pub fn execute_token(text: &str) -> bool {
    let Some(index) = text.strip_prefix(TOKEN_PREFIX).and_then(|s| s.parse::<usize>().ok()) else {
        return false;
    };
    let all = entries();
    match all.get(index) {
        Some(e) => {
            log(&format!("命令直通车: 执行 code={} label={}", e.code, e.label));
            run_entry(e);
        }
        None => log(&format!("命令直通车: token 下标越界 index={}", index)),
    }
    true
}

/// 仅供同 crate 的会话测试使用：钉住缓存为内置命令，避免测试间受用户配置影响。
#[cfg(test)]
pub fn use_test_builtins() {
    let mut c = lock(&CACHE);
    c.entries = builtins();
    c.at = Some(Instant::now() + Duration::from_secs(3600));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_line_formats() {
        let e = parse_line("js2\t计算器\tbg\tcalc.exe").unwrap();
        assert_eq!(e.code, "js2");
        assert_eq!(e.label, "计算器");
        assert!(!e.foreground);
        let e = parse_line("odn\t文件管理器\tX\texplorer.exe").unwrap();
        assert!(e.foreground);
        assert!(parse_line("bad line").is_none());
    }

    #[test]
    fn dcge_builtin_and_env_expansion() {
        use_test_builtins();
        let all = builtins();
        let e = all.iter().find(|x| x.code == "dcge").expect("dcge builtin");
        assert_eq!(e.label, "编辑码表YAML");
        assert_eq!(e.target, "@editor");
        assert!(match_code("dcge").is_some());
        assert!(expand_env("%APPDATA%\\Rime").ends_with("Rime"));
    }

    #[test]
    fn token_roundtrip() {
        let t = make_token(17);
        assert!(is_token(&t));
        assert_eq!(t.strip_prefix(TOKEN_PREFIX).unwrap(), "17");
        assert!(!is_token("正常候选"));
    }

    /// 2026-12-13 回归：Rime 编译后的 build/weasel.yaml 里 command_direct 段
    /// 前面有 2 空格缩进，且 enabled 行也带缩进——必须能读到 true。
    #[test]
    fn parse_enabled_compiled_build_yaml() {
        let compiled = "# rime compiled\r\n  command_direct:\r\n    enabled: true\r\n  __build_info:\r\n    rime_version: 1.17.0\r\n";
        assert_eq!(parse_enabled(compiled), Some(true));
    }

    #[test]
    fn parse_enabled_false_and_absent() {
        assert_eq!(parse_enabled("command_direct:\n  enabled: false\n"), Some(false));
        assert_eq!(parse_enabled("other:\n  enabled: true\n"), None);
        assert_eq!(parse_enabled("patch:\n  command_direct:\n    enabled: false\n"), Some(false));
        assert_eq!(parse_enabled("command_direct: {enabled: false}\n"), Some(false));
        assert_eq!(parse_enabled("command_direct:\n  enabled: true # keep\n"), Some(true));
    }

    static TEMP_SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("weasel_cd_{}_{}_{}", tag, std::process::id(), n));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// 全新电脑：用户目录没有任何 yaml，只有安装器补的 command_direct.txt；
    /// 程序目录 data/weasel.yaml 带开关，必须能直接命中内置命令。
    #[test]
    fn fresh_install_without_user_yaml_works() {
        let ud = temp_dir("fresh");
        let exe = temp_dir("fresh_exe");
        write(&ud.join("command_direct.txt"), "js2\t计算器\tbg\tcalc.exe\n");
        write(&exe.join("data/weasel.yaml"), "command_direct:\n  enabled: true\n");
        assert!(enabled_from(&ud, Some(&exe)));
        let all = load_entries_from(&ud, Some(&exe));
        assert!(all.iter().any(|e| e.code == "oav" && e.foreground));
        assert!(all.iter().any(|e| e.code == "js2" && !e.foreground));
        fs::remove_dir_all(ud).unwrap();
        fs::remove_dir_all(exe).unwrap();
    }

    /// 连程序目录配置、build 配置都还没生成（刚装完尚未 deploy）也要默认可用。
    #[test]
    fn fresh_install_with_no_yaml_at_all_defaults_on() {
        let ud = temp_dir("bare");
        assert!(enabled_from(&ud, None));
        assert_eq!(load_entries_from(&ud, None).len(), builtins().len());
        fs::remove_dir_all(ud).unwrap();
    }

    /// 用户明确关闭时必须关闭；自定义覆盖优先于编译产物。
    #[test]
    fn user_custom_can_disable_command_direct() {
        let ud = temp_dir("off");
        let exe = temp_dir("off_exe");
        write(&ud.join("weasel.custom.yaml"), "patch:\n  command_direct:\n    enabled: false\n");
        write(&ud.join("build/weasel.yaml"), "command_direct:\n  enabled: true\n");
        write(&exe.join("data/weasel.yaml"), "command_direct:\n  enabled: true\n");
        assert!(!enabled_from(&ud, Some(&exe)));
        assert!(load_entries_from(&ud, Some(&exe)).is_empty());
        fs::remove_dir_all(ud).unwrap();
        fs::remove_dir_all(exe).unwrap();
    }

    /// Rime deploy 生成的 build/weasel.yaml 才是真正生效的配置。
    #[test]
    fn compiled_build_yaml_enables_entries() {
        let ud = temp_dir("build");
        write(&ud.join("weasel.custom.yaml"), "");
        write(&ud.join("build/weasel.yaml"), "# rime compiled\r\n  command_direct:\r\n    enabled: true\r\n  __build_info:\r\n    rime_version: 1.17.0\r\n");
        let all = load_entries_from(&ud, None);
        assert_eq!(all.len(), builtins().len());
        fs::remove_dir_all(ud).unwrap();
    }
}
