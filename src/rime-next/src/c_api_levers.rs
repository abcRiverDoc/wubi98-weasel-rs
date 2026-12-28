//! Minimal `levers` module for WeaselDeployer's "Input method settings" dialog.
//!
//! WeaselDeployer's `Configurator::Run()` bails out with `return 1` (no window at
//! all) when `rime_get_api()->find_module("levers")` is NULL. Upstream librime
//! ships a full `RimeLeversApi`; we only implement what the two dialogs actually
//! call, and stub the rest with safe no-ops. Layout is byte-for-byte the C struct
//! in `rime_levers_api.h`: `int data_size` + implicit padding + 33 fn pointers.
//!
//! Declared from c_api.rs with `#[path] mod levers;` so `super::*` reaches the
//! private helpers (cstr_dup, global, collect/parse_schema_list, ...).
use super::*;
use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------- ABI table

const SLOT_COUNT: usize = 32;

/// fix86：公开给 Rust 版 weasel_deploy（设置对话框共用同一张表）。
/// 字段顺序与 `rime_levers_api.h` 一致：data_size + 4 字节对齐 + 32 个函数指针。
#[repr(C)]
pub struct LeversApi {
    pub data_size: c_int,
    pub _pad: c_int,
    pub slots: [*const c_void; SLOT_COUNT],
}

/// 句柄类型别名（与 C 侧 `RimeCustomSettings*` / `RimeSwitcherSettings*` 等价）。
pub type LeversSettingsHandle = *mut c_void;

/// Build the table in the exact field order of `rime_levers_api.h`.
fn build_levers_api() -> LeversApi {
    let mut slots = [std::ptr::null() as *const c_void; SLOT_COUNT];
    let fns: [usize; SLOT_COUNT] = [
        lev_custom_settings_init as *const () as usize,
        lev_custom_settings_destroy as *const () as usize,
        lev_load_settings as *const () as usize,
        lev_save_settings as *const () as usize,
        lev_customize_bool as *const () as usize,
        lev_customize_int as *const () as usize,
        lev_customize_double as *const () as usize,
        lev_customize_string as *const () as usize,
        lev_is_first_run as *const () as usize,
        lev_settings_is_modified as *const () as usize,
        lev_settings_get_config as *const () as usize,
        lev_switcher_settings_init as *const () as usize,
        lev_get_available_schema_list as *const () as usize,
        lev_get_selected_schema_list as *const () as usize,
        lev_schema_list_destroy as *const () as usize,
        lev_get_schema_id as *const () as usize,
        lev_get_schema_name as *const () as usize,
        lev_get_schema_version as *const () as usize,
        lev_get_schema_author as *const () as usize,
        lev_get_schema_description as *const () as usize,
        lev_get_schema_file_path as *const () as usize,
        lev_select_schemas as *const () as usize,
        lev_get_hotkeys as *const () as usize,
        lev_set_hotkeys as *const () as usize,
        lev_user_dict_iterator_init as *const () as usize,
        lev_user_dict_iterator_destroy as *const () as usize,
        lev_next_user_dict as *const () as usize,
        lev_backup_user_dict as *const () as usize,
        lev_restore_user_dict as *const () as usize,
        lev_export_user_dict as *const () as usize,
        lev_import_user_dict as *const () as usize,
        lev_customize_item as *const () as usize,
    ];
    for (i, f) in fns.iter().enumerate() {
        slots[i] = *f as *const c_void;
    }
    LeversApi {
        data_size: (std::mem::size_of::<LeversApi>() - std::mem::size_of::<c_int>()) as c_int,
        _pad: 0,
        slots,
    }
}

/// Returned by `find_module("levers")` -- deliberately leaked: the host keeps
/// the pointer for the process lifetime and never releases modules.
pub(super) fn find_module(name: *const c_char) -> *mut RimeModule {
    let n = read_cstr(name).unwrap_or_default();
    if n != "levers" {
        return std::ptr::null_mut();
    }
    let m = Box::new(RimeModule {
        data_size: (std::mem::size_of::<RimeModule>() - std::mem::size_of::<c_int>()) as c_int,
        module_name: b"levers\0".as_ptr() as *const c_char,
        initialize: Some(lev_noop),
        finalize: Some(lev_noop),
        get_api: Some(lev_get_api),
    });
    Box::into_raw(m)
}

unsafe extern "C" fn lev_noop() {}

unsafe extern "C" fn lev_get_api() -> *mut RimeCustomApi {
    let api: &'static mut LeversApi = Box::leak(Box::new(build_levers_api()));
    api as *mut LeversApi as *mut RimeCustomApi
}

// ---------------------------------------------------------------- settings object

struct Settings {
    config_id: String,
    hotkeys: CString,
    modified: bool,
    /// `customize_*` calls are accumulated here and committed by
    /// `save_settings`. Key is the Rime config path (e.g.
    /// `style/color_scheme`), value is a ready-to-emit YAML scalar.
    patches: BTreeMap<String, String>,
}

/// Opaque detail attached to `RimeSchemaListItem::reserved`. The dialog stores
/// this pointer as item data and reads it later via get_schema_id/name, so it
/// must outlive the list (intentionally leaked, same as upstream's schema info).
struct SchemaInfo {
    id: CString,
    name: CString,
    file_path: CString,
}

fn settings_ptr(p: *mut c_void) -> Option<&'static mut Settings> {
    if p.is_null() {
        None
    } else {
        Some(unsafe { &mut *(p as *mut Settings) })
    }
}

unsafe extern "C" fn lev_custom_settings_init(
    config_id: *const c_char,
    _generator_id: *const c_char,
) -> *mut c_void {
    let id = read_cstr(config_id).unwrap_or_else(|| "default".to_string());
    let s = Box::new(Settings {
        config_id: id,
        hotkeys: CString::new("Control+grave, F4").unwrap_or_default(),
        modified: false,
        patches: BTreeMap::new(),
    });
    Box::into_raw(s) as *mut c_void
}

unsafe extern "C" fn lev_custom_settings_destroy(p: *mut c_void) { unsafe {
    if !p.is_null() {
        drop(Box::from_raw(p as *mut Settings));
    }
}}

unsafe extern "C" fn lev_switcher_settings_init() -> *mut c_void { unsafe {
    lev_custom_settings_init(
        b"default\0".as_ptr() as *const c_char,
        b"Rime::SwitcherSettings\0".as_ptr() as *const c_char,
    )
}}

unsafe extern "C" fn lev_load_settings(p: *mut c_void) -> Bool {
    if let Some(s) = settings_ptr(p) {
        s.modified = false;
        s.patches.clear();
        1
    } else {
        0
    }
}

/// Commit the pending `customize_*` edits into `<user>/<config_id>.custom.yaml`.
///
/// Before this fix (2026-11-08) `save_settings` just cleared `modified` and
/// returned true, so `Configurator::Run()` marked `reconfigured`, ran
/// `rime->deploy()` + `deploy_config_file("weasel.yaml", ...)` -- but the
/// compiled source was unchanged, so "Input method settings -> OK" produced
/// no visible change. That is exactly the user-reported "save does nothing".
///
/// Contract (from the RustTerm-Egui / 青简 review):
///  * TEXT-level merge, not YAML re-serialisation: comments, ordering, quoted
///    keys and CRLF/BOM survive; keys the user never touched are preserved.
///  * One-generation `.bak` BEFORE any write.
///  * A failed write returns 0 -- never silently switch to another path
///    (RustTerm-Egui's fallback-to-data-dir is an explicit ANTI-pattern here).
fn persist_patches(path: &Path, patches: &BTreeMap<String, String>) -> std::io::Result<()> {
    let raw = match fs::read(path) {
        Ok(v) => v,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    let (bom, body) = if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        (true, String::from_utf8_lossy(&raw[3..]).into_owned())
    } else {
        (false, String::from_utf8_lossy(&raw).into_owned())
    };
    let crlf = body.contains("\r\n");
    let merged = merge_patch_text(&body.replace("\r\n", "\n"), patches);
    let mut out = if crlf { merged.replace('\n', "\r\n") } else { merged };
    if bom {
        out.insert(0, '\u{feff}');
    }

    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let bak = path.with_file_name(format!("{name}.bak"));
    let tmp = path.with_file_name(format!("{name}.tmp"));
    if !raw.is_empty() {
        fs::write(&bak, &raw)?;
    }
    fs::write(&tmp, out.as_bytes())?;
    // std::fs::rename uses MoveFileExW(MOVEFILE_REPLACE_EXISTING) on Windows.
    match fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Double-quoted YAML scalar. Numeric/bool values are emitted bare by their
/// own customize_* wrappers so `config_get_int` keeps working.
fn yaml_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Key of a `patch:` line, supporting `"quoted"`, `'quoted'` and bare keys.
fn patch_line_key(line: &str) -> Option<(String, usize)> {
    // Returns (key, byte index just after the ':' in the ORIGINAL line).
    let t = line.trim_start();
    let prefix = line.len() - t.len();
    if t.starts_with('"') || t.starts_with('\'') {
        let q = t.as_bytes()[0] as char;
        let close = 1 + t[1..].find(q)?;
        let key = t[1..close].to_string();
        let after = &t[close + 1..];
        let spaces = after.len() - after.trim_start().len();
        let colon = close + 1 + spaces;
        if t.as_bytes().get(colon) != Some(&b':') {
            return None;
        }
        Some((key, prefix + colon + 1))
    } else {
        let colon = t.find(':')?;
        let key = t[..colon].trim().to_string();
        Some((key, prefix + colon + 1))
    }
}

/// Insert/replace flat `patch:` entries in place, preserving every unrelated
/// line verbatim. New entries go to the END of the patch section so they win
/// over an earlier nested block for the same prefix (config compiler applies
/// patches in map order).
fn merge_patch_text(original: &str, patches: &BTreeMap<String, String>) -> String {
    let mut lines: Vec<String> = original
        .trim_end_matches('\n')
        .split('\n')
        .map(|s| s.to_string())
        .collect();
    if lines.is_empty() {
        lines.push(String::new());
    }

    let patch_idx = lines.iter().position(|l| {
        let t = l.trim();
        t == "patch:" || t.starts_with("patch: ")
    });
    let p = match patch_idx {
        Some(i) => i,
        None => {
            while lines.last().is_some_and(|l| l.trim().is_empty()) {
                lines.pop();
            }
            lines.push("patch:".to_string());
            lines.len() - 1
        }
    };

    // End of the patch section: first subsequent column-0 key.
    let mut end = lines.len();
    for j in p + 1..lines.len() {
        let l = &lines[j];
        if l.trim().is_empty() || l.trim_start().starts_with('#') {
            continue;
        }
        if l.len() == l.trim_start().len() {
            end = j;
            break;
        }
    }

    let mut additions: Vec<String> = Vec::new();
    for (key, value) in patches {
        let mut found: Option<(usize, String)> = None;
        for j in p + 1..end {
            if let Some((k, value_pos)) = patch_line_key(&lines[j]) {
                if k == *key {
                    found = Some((j, lines[j][value_pos.min(lines[j].len())..].to_string()));
                    break;
                }
            }
        }
        let quoted = yaml_quote(key);
        match found {
            Some((j, rest)) => {
                let comment = rest.find('#').map(|i| rest[i..].to_string());
                let mut new_line = format!("  {quoted}: {value}");
                if let Some(c) = comment {
                    new_line.push(' ');
                    new_line.push_str(c.trim_end());
                }
                let indent = lines[j].len() - lines[j].trim_start().len();
                // A former nested block value must not be left dangling.
                let mut k = j + 1;
                while k < end {
                    let l = &lines[k];
                    if !l.trim().is_empty() && (l.len() - l.trim_start().len()) <= indent {
                        break;
                    }
                    if !l.trim().is_empty() {
                        lines.remove(k);
                        end -= 1;
                        continue;
                    }
                    k += 1;
                }
                lines[j] = new_line;
            }
            None => additions.push(format!("  {quoted}: {value}")),
        }
    }
    for (i, line) in additions.iter().enumerate() {
        let at = (end + i).min(lines.len());
        lines.insert(at, line.clone());
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

unsafe extern "C" fn lev_save_settings(p: *mut c_void) -> Bool {
    let Some(s) = settings_ptr(p) else { return 0 };
    if s.patches.is_empty() {
        s.modified = false;
        return 1;
    }
    let user_dir = {
        let g = global().lock().unwrap();
        PathBuf::from(&g.user_data_dir)
    };
    if user_dir.as_os_str().is_empty() {
        trace("[levers] save_settings: user_data_dir is empty");
        return 0;
    }
    let path = user_dir.join(format!("{}.custom.yaml", s.config_id));
    match persist_patches(&path, &s.patches) {
        Ok(()) => {
            s.patches.clear();
            s.modified = false;
            // Configurator marks `reconfigured` and runs UpdateWorkspace(),
            // which recompiles build/weasel.yaml from the now-changed source.
            1
        }
        Err(e) => {
            trace(&format!("[levers] save {}: {e}", path.display()));
            0
        }
    }
}

unsafe extern "C" fn lev_is_first_run(_p: *mut c_void) -> Bool {
    0
}
unsafe extern "C" fn lev_settings_is_modified(p: *mut c_void) -> Bool {
    settings_ptr(p).map_or(0, |s| s.modified as Bool)
}

unsafe extern "C" fn lev_settings_get_config(p: *mut c_void, out: *mut RimeConfig) -> Bool {
    let Some(s) = settings_ptr(p) else { return 0 };
    let id = match CString::new(s.config_id.as_str()) {
        Ok(c) => c,
        Err(_) => return 0,
    };
    unsafe { rime_config_open(id.as_ptr(), out) }
}

// customize_* -- UI style settings calls these. Record key -> YAML scalar and
// commit in save_settings(). Bare scalars for bool/int/double so the frontend's
// config_get_int / config_get_bool keep working; quoted for strings.
unsafe fn lev_record(p: *mut c_void, k: *const c_char, value: &str) -> Bool {
    let Some(key) = read_cstr(k) else { return 0 };
    let Some(s) = settings_ptr(p) else { return 0 };
    s.modified = true;
    s.patches.insert(key, value.to_string());
    1
}
unsafe extern "C" fn lev_customize_bool(p: *mut c_void, k: *const c_char, v: Bool) -> Bool {
    unsafe { lev_record(p, k, if v != 0 { "true" } else { "false" }) }
}
unsafe extern "C" fn lev_customize_int(p: *mut c_void, k: *const c_char, v: c_int) -> Bool {
    unsafe { lev_record(p, k, &v.to_string()) }
}
unsafe extern "C" fn lev_customize_double(p: *mut c_void, k: *const c_char, v: c_double) -> Bool {
    unsafe { lev_record(p, k, &format!("{v}")) }
}
unsafe extern "C" fn lev_customize_string(
    p: *mut c_void,
    k: *const c_char,
    v: *const c_char,
) -> Bool {
    let Some(value) = read_cstr(v) else { return 0 };
    unsafe { lev_record(p, k, &yaml_quote(&value)) }
}
// customize_item carries a whole RimeConfig subtree; none of the shipped
// dialogs call it. Keep the previous accept-only behaviour rather than emit a
// bogus scalar that could clobber a user's nested patch.
unsafe extern "C" fn lev_customize_item(
    p: *mut c_void,
    _k: *const c_char,
    _v: *mut RimeConfig,
) -> Bool {
    if let Some(s) = settings_ptr(p) {
        s.modified = true;
        1
    } else {
        0
    }
}

// ---------------------------------------------------------------- schema lists

fn schema_name_from_file(p: &std::path::Path) -> Option<String> {
    // Text scan instead of a Value::pointer() call: serde_norway's Value has no
    // pointer() helper. We only need the `name:` inside the top-level `schema:`
    // mapping, and must stop at the next top-level key.
    let text = fs::read_to_string(p).ok()?;
    let mut in_schema = false;
    for line in text.lines() {
        let t = line.trim();
        if t == "schema:" {
            in_schema = true;
            continue;
        }
        if in_schema {
            if let Some(rest) = t.strip_prefix("name:") {
                let v = rest.trim().trim_matches('"').trim_matches('\'');
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            } else if !t.is_empty()
                && !t.starts_with('#')
                && !line.starts_with(' ')
                && !line.starts_with('\t')
            {
                break;
            }
        }
    }
    None
}

/// Schema ids that really ship as source files in the shared (installed)
/// or user data root. Compiled leftovers in <user>/build (luna_pinyin,
/// bopomofo, cangjie5, ...) are deliberately NOT offered: only this
/// package's schemas belong in the official installer.
/// 收集一个根目录下实际存在的 schema 源文件 id。
///
/// 本项目（Weasel-Next 打包）的 schema 源文件按 **子目录** 布局存放：
///   `<root>/schema/<id>/<id>.schema.yaml`   ← 用户目录（部署器写入）
///   `<root>/<id>/<id>.schema.yaml`          ← build 目录
/// 而标准 librime 是平铺的 `<root>/<id>.schema.yaml`。
/// 2026-12-05：原实现只扫平铺顶层，导致方案选单设定窗口拿到空列表——
/// 本机 build/ 与 schema/ 全是子目录布局，顶层一个 .schema.yaml 都没有。
/// 这里同时兼容三种布局；`build` 由调用方按需要传入（默认不扫，避免把
/// 编译残留的历史方案 wubi98_U/dz/zj 等误列为可选项）。
fn collect_schema_ids_in(root: &Path) -> std::collections::BTreeSet<String> {
    let mut ids = std::collections::BTreeSet::new();
    let mut consider = |id: &str| {
        // 2026-12-05：wb_spelling 是本项目专用于字根注解的伪方案（name=「伪方案」，
        // 描述写明"不能打字，不要选我"），留在 schema.yaml 供反查词库编译，
        // 但不在方案选单设定窗口里给用户选。其余三类照旧过滤副本/残留。
        if !id.is_empty()
            && id != "wb_spelling"
            && !id.contains('副')
            && !id.contains("copy")
        {
            ids.insert(id.to_string());
        }
    };
    if let Ok(rd) = fs::read_dir(root) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if let Some(id) = name.strip_suffix(".schema.yaml") {
                consider(id);
            }
        }
    }
    // 子目录布局：<root>/<id>/<id>.schema.yaml 与 <root>/schema/<id>/<id>.schema.yaml
    for sub in [root.to_path_buf(), root.join("schema")] {
        if let Ok(rd) = fs::read_dir(&sub) {
            for e in rd.flatten() {
                if !e.path().is_dir() {
                    continue;
                }
                let dir_name = e.file_name().to_string_lossy().to_string();
                if let Some(n) = schema_name_from_file(&e.path().join(format!("{dir_name}.schema.yaml"))) {
                    // 用目录名做 id，并确认文件可读（上面已确认）；name 仅用于过滤空文件。
                    if !n.is_empty() {
                        consider(&dir_name);
                    }
                }
            }
        }
    }
    ids
}

fn schema_source_ids() -> std::collections::BTreeSet<String> {
    let (user_dir, shared_dir) = {
        let g = global().lock().unwrap();
        (PathBuf::from(&g.user_data_dir), PathBuf::from(&g.shared_data_dir))
    };
    let mut ids = std::collections::BTreeSet::new();
    // 只认用户目录与共享（安装）目录里实际安装的方案；build 目录仅由
    // schema_display_name 用于取显示名，不作为"可用方案"来源（否则编译残留会混进来）。
    for dir in [&shared_dir, &user_dir] {
        ids.extend(collect_schema_ids_in(dir));
    }
    ids
}

fn schema_display_name(build: &Path, user: &Path, shared: &Path, id: &str) -> String {
    let file = format!("{id}.schema.yaml");
    for dir in [build, user, shared] {
        // 平铺布局
        if let Some(n) = schema_name_from_file(&dir.join(&file)) {
            return n;
        }
        // 子目录布局：<dir>/<id>/<id>.schema.yaml 与 <dir>/schema/<id>/<id>.schema.yaml
        for candidate in [dir.join(id).join(&file), dir.join("schema").join(id).join(&file)] {
            if let Some(n) = schema_name_from_file(&candidate) {
                return n;
            }
        }
    }
    id.to_string()
}

/// All schemas that actually ship as source files, sorted by id.
fn available_schemas() -> Vec<(String, String)> {
    let (build, user, shared) = {
        let g = global().lock().unwrap();
        (
            g.build_dir(),
            PathBuf::from(&g.user_data_dir),
            PathBuf::from(&g.shared_data_dir),
        )
    };
    schema_source_ids()
        .into_iter()
        .map(|id| {
            let display = schema_display_name(&build, &user, &shared, &id);
            (id, display)
        })
        .collect()
}

/// Currently enabled schemas. The user's default.custom.yaml patch is
/// authoritative (a schema_list patch replaces the whole list), and it is
/// read BEFORE the compiled build/default.yaml which can be stale right
/// after a settings save.
fn selected_schemas() -> Vec<(String, String)> {
    let (build, user, shared) = {
        let g = global().lock().unwrap();
        (
            g.build_dir(),
            PathBuf::from(&g.user_data_dir),
            PathBuf::from(&g.shared_data_dir),
        )
    };
    let candidates = [
        user.join("default.custom.yaml"),
        build.join("default.yaml"),
        user.join("default.yaml"),
        shared.join("default.yaml"),
    ];
    let whitelist = schema_source_ids();
    for p in candidates {
        if let Ok(text) = fs::read_to_string(&p) {
            let mut v = Vec::new();
            parse_schema_list(&text, &mut v);
            v.retain(|(id, _)| whitelist.contains(id));
            if !v.is_empty() {
                for (id, name) in v.iter_mut() {
                    *name = schema_display_name(&build, &user, &shared, id);
                }
                return v;
            }
        }
    }
    available_schemas()
}

fn fill_schema_list(out: *mut RimeSchemaList, items: &[(String, String)]) -> Bool {
    if out.is_null() {
        return 0;
    }
    let mut buf: Vec<RimeSchemaListItem> = Vec::with_capacity(items.len());
    for (id, name) in items {
        let info = Box::new(SchemaInfo {
            id: CString::new(id.as_str()).unwrap_or_default(),
            name: CString::new(name.as_str()).unwrap_or_default(),
            file_path: CString::new(format!("{id}.schema.yaml")).unwrap_or_default(),
        });
        buf.push(RimeSchemaListItem {
            schema_id: unsafe { cstr_dup(id) },
            name: unsafe { cstr_dup(name) },
            reserved: Box::into_raw(info) as *mut c_void,
        });
    }
    let n = buf.len();
    unsafe {
        (*out).size = n;
        (*out).list = if n > 0 {
            Box::into_raw(buf.into_boxed_slice()) as *mut RimeSchemaListItem
        } else {
            std::ptr::null_mut()
        };
    }
    1
}

unsafe extern "C" fn lev_get_available_schema_list(
    _p: *mut c_void,
    out: *mut RimeSchemaList,
) -> Bool {
    fill_schema_list(out, &available_schemas())
}

unsafe extern "C" fn lev_get_selected_schema_list(
    _p: *mut c_void,
    out: *mut RimeSchemaList,
) -> Bool {
    fill_schema_list(out, &selected_schemas())
}

/// Deliberately a no-op: the dialog keeps `RimeSchemaInfo*` pointers as item
/// data after Populate() returns, so freeing them here would dangle. A few KB
/// per dialog open is acceptable for a settings tool.
unsafe extern "C" fn lev_schema_list_destroy(_list: *mut RimeSchemaList) {}

fn info_ptr(p: *mut c_void) -> Option<&'static SchemaInfo> {
    if p.is_null() {
        None
    } else {
        Some(unsafe { &*(p as *const SchemaInfo) })
    }
}

unsafe extern "C" fn lev_get_schema_id(p: *mut c_void) -> *const c_char {
    info_ptr(p).map_or(EMPTY_CSTR.as_ptr() as *const c_char, |i| i.id.as_ptr())
}
unsafe extern "C" fn lev_get_schema_name(p: *mut c_void) -> *const c_char {
    info_ptr(p).map_or(EMPTY_CSTR.as_ptr() as *const c_char, |i| i.name.as_ptr())
}
unsafe extern "C" fn lev_get_schema_file_path(p: *mut c_void) -> *const c_char {
    info_ptr(p).map_or(EMPTY_CSTR.as_ptr() as *const c_char, |i| i.file_path.as_ptr())
}
unsafe extern "C" fn lev_get_schema_version(_p: *mut c_void) -> *const c_char {
    EMPTY_CSTR.as_ptr() as *const c_char
}
unsafe extern "C" fn lev_get_schema_author(_p: *mut c_void) -> *const c_char {
    EMPTY_CSTR.as_ptr() as *const c_char
}
unsafe extern "C" fn lev_get_schema_description(_p: *mut c_void) -> *const c_char {
    EMPTY_CSTR.as_ptr() as *const c_char
}

/// Rewrite `schema_list:` inside default.custom.yaml while keeping every other
/// patch the user may have made.
fn rewrite_schema_list(ids: &[String]) -> std::io::Result<()> {
    let g = global().lock().unwrap();
    let user_dir = std::path::PathBuf::from(&g.user_data_dir);
    drop(g);
    let path = user_dir.join("default.custom.yaml");
    let original = fs::read_to_string(&path).unwrap_or_default();

    let mut out: Vec<String> = Vec::new();
    let mut in_list = false;
    let mut replaced = false;
    let mut wrote_items = false;
    for line in original.lines() {
        let t = line.trim_start();
        if t.starts_with("schema_list:") {
            in_list = true;
            replaced = true;
            out.push(line.to_string());
            let indent = &line[..line.len() - t.len()];
            for id in ids {
                out.push(format!("{indent}  - {{schema: {id}}}"));
            }
            wrote_items = true;
            continue;
        }
        if in_list {
            if t.starts_with('-') {
                continue; // drop old list items
            }
            if t.is_empty() {
                continue;
            }
            in_list = false;
        }
        out.push(line.to_string());
    }
    let _ = wrote_items;
    if !replaced {
        out.push("patch:".to_string());
        out.push("  schema_list:".to_string());
        for id in ids {
            out.push(format!("    - {{schema: {id}}}"));
        }
    }
    // Borrowed from RustTerm-Egui's persistence rule: never silently swallow a
    // failed write, and keep a one-generation backup of the user's config first.
    if !original.is_empty() {
        let _ = fs::write(user_dir.join("default.custom.yaml.bak"), &original);
    }
    fs::write(&path, out.join("\n") + "\n")
}

/// Replace ONLY the top-level `schema_list:` block of a compiled
/// `build/default.yaml`, keeping every other compiled section verbatim
/// (switcher / punctuator / key_binder / ascii_composer / ...).
///
/// Emits the same two-line-per-item spelling the real Rime deployer writes, so
/// `parse_schema_list()` and any C++/YAML reader see an ordinary compiled file.
fn replace_compiled_schema_block(text: &str, ids: &[String]) -> String {
    let sep = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out: Vec<String> = Vec::new();
    let mut in_list = false;
    let mut replaced = false;
    for line in text.lines() {
        let t = line.trim_start();
        // Top-level keys are unindented; nested `schema_list:` (if any) is not
        // the list that drives the schema menu.
        let top_level = !line.is_empty() && !line.starts_with(' ') && !line.starts_with('\t');
        if top_level && t.starts_with("schema_list:") {
            out.push(line.to_string());
            for id in ids {
                out.push("  -".to_string());
                out.push(format!("    schema: {id}"));
            }
            in_list = true;
            replaced = true;
            continue;
        }
        if in_list {
            if top_level {
                in_list = false; // next section starts: fall through and keep it
            } else {
                continue; // drop the old list items
            }
        }
        out.push(line.to_string());
    }
    if !replaced {
        let mut block = vec!["schema_list:".to_string()];
        for id in ids {
            block.push("  -".to_string());
            block.push(format!("    schema: {id}"));
        }
        block.extend(out);
        out = block;
    }
    out.join(sep) + sep
}

/// Keep the compiled config in sync with the authoritative patch.
///
/// `rim_deploy_config_file("default.yaml")` regenerates the compiled file from
/// the PACKAGED source and does NOT apply `<user>/default.custom.yaml`, so on
/// its own the dialog / engine / F4 switcher would keep reading the stale
/// 8-schema factory list. Borrowed from RustTerm-Egui: keep a one-generation
/// backup, write via `.tmp` + atomic rename, and never swallow an IO failure.
fn overwrite_compiled_schema_list(ids: &[String]) -> std::io::Result<()> {
    let compiled = {
        let g = global().lock().unwrap();
        g.build_dir().join("default.yaml")
    };
    let original = fs::read_to_string(&compiled).unwrap_or_default();
    let text = replace_compiled_schema_block(&original, ids);
    if let Some(parent) = compiled.parent() {
        fs::create_dir_all(parent)?;
    }
    if !original.is_empty() {
        let bak = compiled.with_extension("yaml.bak");
        let _ = fs::write(&bak, &original);
    }
    let tmp = compiled.with_extension("yaml.tmp");
    fs::write(&tmp, text)?;
    fs::rename(&tmp, &compiled)?;
    Ok(())
}

unsafe extern "C" fn lev_select_schemas(
    p: *mut c_void,
    ids: *const *const c_char,
    count: c_int,
) -> Bool { unsafe {
    if ids.is_null() || count <= 0 {
        return 0;
    }
    let mut picked: Vec<String> = Vec::new();
    for i in 0..count {
        if let Some(id) = read_cstr(*ids.add(i as usize)) {
            picked.push(id);
        }
    }
    if picked.is_empty() {
        return 0;
    }
    if let Some(s) = settings_ptr(p) {
        s.modified = true;
    }
    // A failed config write must not be reported as success: the host would
    // mark the dialog "reconfigured", deploy nothing, and the user's choice
    // would silently vanish. Borrowed from RustTerm-Egui's persistence rule.
    if let Err(e) = rewrite_schema_list(&picked) {
        trace(&format!("[levers] write default.custom.yaml failed: {e}"));
        return 0;
    }

    // Rime CustomizationGuide: a list patch REPLACES the whole list AND
    // requires a redeploy before it is visible. Recompile build/default.yaml
    // right here; otherwise the settings dialog keeps reading the old
    // compiled list on the next open ("uncheck a schema never saves").
    // No global lock is held at this point (both helpers lock it themselves).
    {
        let f = CString::new("default.yaml").unwrap_or_default();
        let k = CString::new("").unwrap_or_default();
        rime_deployer_initialize(std::ptr::null_mut());
        let ok = rime_deploy_config_file(f.as_ptr(), k.as_ptr());
        trace(&format!("[levers] redeploy default.yaml: {ok}"));
    }
    // deploy_config_file() regenerates build/default.yaml from the packaged
    // default.yaml but does NOT apply default.custom.yaml patches. Rewrite only
    // its schema_list block so the compiled file agrees with the authoritative
    // patch and with every reader (engine, settings dialog, F4 switcher).
    if let Err(e) = overwrite_compiled_schema_list(&picked) {
        trace(&format!("[levers] rewrite compiled default.yaml failed: {e}"));
        return 0;
    }
    // Verify the whole chain actually persisted instead of reporting success
    // on a stale compiled list (the original "uncheck never saves" symptom).
    {
        let compiled = {
            let g = global().lock().unwrap();
            g.build_dir().join("default.yaml")
        };
        match fs::read_to_string(&compiled) {
            Ok(text) => {
                let mut v = Vec::new();
                parse_schema_list(&text, &mut v);
                let ids: Vec<String> = v.into_iter().map(|(i, _)| i).collect();
                if ids != picked {
                    trace(&format!("[levers] compiled mismatch: {ids:?} != {picked:?}"));
                    return 0;
                }
            }
            Err(e) => {
                trace(&format!("[levers] cannot read compiled default.yaml: {e}"));
                return 0;
            }
        }
    }

    // Make the change visible immediately: switch every live session to the
    // first selected schema. Must happen outside the global lock because
    // rime_select_schema() takes that lock itself.
    let first = picked[0].clone();
    let sessions = {
        let g = global().lock().unwrap();
        g.sessions.keys().copied().collect::<Vec<_>>()
    };
    if let Ok(c) = CString::new(first) {
        for sid in sessions {
            rime_select_schema(sid, c.as_ptr());
        }
    }
    1
}}

unsafe extern "C" fn lev_get_hotkeys(p: *mut c_void) -> *const c_char {
    settings_ptr(p).map_or(b"Control+grave, F4\0".as_ptr() as *const c_char, |s| {
        s.hotkeys.as_ptr()
    })
}
unsafe extern "C" fn lev_set_hotkeys(p: *mut c_void, v: *const c_char) -> Bool {
    if let (Some(s), Some(v)) = (settings_ptr(p), read_cstr(v)) {
        s.hotkeys = CString::new(v).unwrap_or_default();
        s.modified = true;
        1
    } else {
        0
    }
}

// ---------------------------------------------------------------- user-dict stubs
unsafe extern "C" fn lev_false_ptr(_p: *mut c_void) -> Bool {
    0
}
unsafe extern "C" fn lev_void_ptr(_p: *mut c_void) {}
unsafe extern "C" fn lev_null_ptr(_p: *mut c_void) -> *const c_char {
    std::ptr::null()
}
unsafe extern "C" fn lev_false_cstr(_p: *const c_char) -> Bool {
    0
}
unsafe extern "C" fn lev_zero_cstrs(_a: *const c_char, _b: *const c_char) -> c_int {
    0
}
unsafe extern "C" fn lev_user_dict_iterator_init(p: *mut c_void) -> Bool { unsafe {
    lev_false_ptr(p)
}}
unsafe extern "C" fn lev_user_dict_iterator_destroy(p: *mut c_void) { unsafe {
    lev_void_ptr(p)
}}
unsafe extern "C" fn lev_next_user_dict(p: *mut c_void) -> *const c_char { unsafe {
    lev_null_ptr(p)
}}
unsafe extern "C" fn lev_backup_user_dict(p: *const c_char) -> Bool { unsafe {
    lev_false_cstr(p)
}}
unsafe extern "C" fn lev_restore_user_dict(p: *const c_char) -> Bool { unsafe {
    lev_false_cstr(p)
}}
unsafe extern "C" fn lev_export_user_dict(a: *const c_char, b: *const c_char) -> c_int { unsafe {
    lev_zero_cstrs(a, b)
}}
unsafe extern "C" fn lev_import_user_dict(a: *const c_char, b: *const c_char) -> c_int { unsafe {
    lev_zero_cstrs(a, b)
}}

// ---------------------------------------------------------------- tests
#[cfg(test)]
mod tests {
    use super::*;

    fn patches(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    const SAMPLE: &str = "customization:\n  generator: \"Weasel::UIStyleSettings\"\n  rime_version: 1.17.0\npatch:\n  \"preset_color_schemes/graphite\":\n    name: 石墨灰\n    back_color: 0xFF262626\n  \"style/color_scheme\": graphite\n  \"style/lighting\": glass # keep weak 3D\n  \"style/layout/round_corner\": 8\n  \"style/my_custom_key\": keep-me\n";

    #[test]
    fn merge_replaces_in_place_and_keeps_every_other_line() {
        let out = merge_patch_text(
            SAMPLE,
            &patches(&[
                ("style/color_scheme", "\"round_colorful\""),
                ("style/layout/round_corner", "60"),
            ]),
        );
        assert!(out.contains("\"style/color_scheme\": \"round_colorful\""), "{out}");
        assert!(out.contains("\"style/layout/round_corner\": 60"), "{out}");
        assert!(out.contains("\"style/lighting\": glass # keep weak 3D"), "{out}");
        assert!(out.contains("\"style/my_custom_key\": keep-me"), "{out}");
        assert!(out.contains("    back_color: 0xFF262626"), "{out}");
        assert!(out.contains("    name: 石墨灰"), "{out}");
        assert!(!out.contains("\"style/color_scheme\": graphite"), "{out}");
    }

    #[test]
    fn merge_appends_new_keys_at_end_of_patch_section() {
        let out = merge_patch_text(
            SAMPLE,
            &patches(&[(
                "preset_color_schemes/graphite/back_color",
                "\"0xFF333333\"",
            )]),
        );
        let idx = out
            .find("\"preset_color_schemes/graphite/back_color\": \"0xFF333333\"")
            .expect("new key appended");
        let nested = out.find("\"preset_color_schemes/graphite\":").unwrap();
        assert!(idx > nested, "flat override must come AFTER the nested block");
        assert!(out.contains("\"style/my_custom_key\": keep-me"));
    }

    #[test]
    fn merge_creates_patch_section_when_missing() {
        let out = merge_patch_text("customization:\n  generator: weasel\n", &patches(&[("style/lighting", "\"off\"")]));
        assert!(out.contains("patch:\n"), "{out}");
        assert!(out.contains("  \"style/lighting\": \"off\""), "{out}");
    }

    #[test]
    fn persist_keeps_bom_crlf_and_writes_one_generation_backup() {
        let dir = std::env::temp_dir().join(format!("lrn_levers_bom_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("weasel.custom.yaml");
        let body = SAMPLE.replace('\n', "\r\n");
        let original = format!("\u{feff}{body}");
        fs::write(&path, original.as_bytes()).unwrap();

        persist_patches(&path, &patches(&[("style/color_scheme", "\"bamboo\"")])).unwrap();

        let got = fs::read(&path).unwrap();
        assert!(got.starts_with(&[0xEF, 0xBB, 0xBF]), "BOM lost");
        let text = String::from_utf8(got).unwrap();
        assert!(text.contains("\r\n"), "CRLF lost");
        assert!(text.contains("\"style/color_scheme\": \"bamboo\""), "{text}");
        assert!(text.contains("\"style/my_custom_key\": keep-me"), "{text}");
        assert_eq!(fs::read(dir.join("weasel.custom.yaml.bak")).unwrap(), original.as_bytes());
        assert!(!dir.join("weasel.custom.yaml.tmp").exists(), "tmp not renamed");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn yaml_quote_escapes_quotes_and_backslashes() {
        assert_eq!(yaml_quote("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(yaml_quote(""), "\"\"");
        assert_eq!(yaml_quote("0xFFFFC4A0"), "\"0xFFFFC4A0\"");
    }

    #[test]
    #[test]
    fn parse_schema_list_handles_all_rime_spellings() {
        let patch = "patch:\n  schema_list:\n    - {schema: wubi98_ci}\n    - {schema: easy_en}\n\"menu/page_size\": 9\n";
        let mut v = Vec::new();
        parse_schema_list(patch, &mut v);
        assert_eq!(
            v,
            vec![(
                "wubi98_ci".to_string(),
                "wubi98_ci".to_string()
            ), (
                "easy_en".to_string(),
                "easy_en".to_string()
            )]
        );
        let compiled = "schema_list:\n  -\n    schema: luna_pinyin\n  -\n    schema: bopomofo\nswitcher:\n";
        let mut v = Vec::new();
        parse_schema_list(compiled, &mut v);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].0, "luna_pinyin");
        assert_eq!(v[1].0, "bopomofo");
        let bare = "schema_list:\n  - schema: wubi98_U\n  - schema: emoji\n";
        let mut v = Vec::new();
        parse_schema_list(bare, &mut v);
        assert_eq!(v.len(), 2);
        assert_eq!(v[1].0, "emoji");
    }
    fn patch_line_key_handles_quoted_bare_and_nested() {
        assert_eq!(
            patch_line_key("  \"style/lighting\": glass # comment").unwrap().0,
            "style/lighting"
        );
        let (k, pos) = patch_line_key("  'style/x': 8").unwrap();
        assert_eq!(k, "style/x");
        assert_eq!(&"  'style/x': 8"[pos..], " 8");
        assert_eq!(patch_line_key("    name: 石墨灰").unwrap().0, "name");
    }

    #[test]
    fn compiled_schema_block_rewrite_keeps_every_other_section() {
        let text = "config_version: 0.50\nschema_list:\n  -\n    schema: wubi98_ci\n  -\n    schema: luna_pinyin\nswitcher:\n  caption: menu\n  hotkeys:\n    - F4\nkey_binder:\n  bindings:\n    -\n      {when: composing, accept: Up, send: Up}\n";
        let ids = vec!["wubi98_ci".to_string(), "easy_en".to_string()];
        let out = replace_compiled_schema_block(text, &ids);
        assert!(out.contains("config_version: 0.50"), "{out}");
        assert!(out.contains("switcher:\n  caption: menu\n  hotkeys:\n    - F4"), "{out}");
        assert!(out.contains("key_binder:\n  bindings:\n    -"), "{out}");
        assert!(!out.contains("luna_pinyin"), "{out}");
        let mut v = Vec::new();
        parse_schema_list(&out, &mut v);
        let got: Vec<String> = v.into_iter().map(|(i, _)| i).collect();
        assert_eq!(got, ids, "{out}");
    }

    #[test]
    fn compiled_schema_block_rewrite_handles_missing_block_and_crlf() {
        let ids = vec!["emoji".to_string()];
        let out = replace_compiled_schema_block("config_version: 1\r\nmenu:\r\n  page_size: 5\r\n", &ids);
        assert!(out.starts_with("schema_list:\r\n  -\r\n    schema: emoji\r\n"), "{out:?}");
        assert!(out.ends_with("  page_size: 5\r\n"), "{out:?}");
        let mut v = Vec::new();
        parse_schema_list(&out, &mut v);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].0, "emoji");
    }

    #[test]
    fn collect_schema_ids_supports_nested_layouts() {
        // 复现 2026-12-05 方案选单空白：schema 源文件全在 schema/<id>/ 子目录。
        let root = std::env::temp_dir().join(format!("lrn_schema_ids_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        // 布局一：用户目录 schema/<id>/<id>.schema.yaml
        let nested = root.join("schema").join("wubi98_ci");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("wubi98_ci.schema.yaml"), "schema:\n  name: 标准98五笔\n").unwrap();
        // 布局二：<root>/<id>/<id>.schema.yaml（build 根的直接子目录即 id）
        let flat_nested = root.join("easy_en");
        fs::create_dir_all(&flat_nested).unwrap();
        fs::write(flat_nested.join("easy_en.schema.yaml"), "schema:\n  name: English\n").unwrap();
        // 布局三：平铺 <root>/<id>.schema.yaml
        fs::write(root.join("luna_pinyin.schema.yaml"), "schema:\n  name: 拼音\n").unwrap();
        // 伪方案 wb_spelling：文件在，但不能出现在可选列表里。
        let pseudo = root.join("schema").join("wb_spelling");
        fs::create_dir_all(&pseudo).unwrap();
        fs::write(pseudo.join("wb_spelling.schema.yaml"), "schema:\n  name: 伪方案\n").unwrap();

        let ids = collect_schema_ids_in(&root);
        assert!(ids.contains("wubi98_ci"), "子目录 schema/<id>/ 未识别: {ids:?}");
        assert!(ids.contains("easy_en"), "子目录 <id>/ 未识别: {ids:?}");
        assert!(ids.contains("luna_pinyin"), "平铺未识别: {ids:?}");
        assert!(!ids.contains("wb_spelling"), "伪方案不该出现在方案选单: {ids:?}");

        let name = schema_display_name(&root.join("build"), &root, &root, "wubi98_ci");
        assert_eq!(name, "标准98五笔", "子目录显示名读取失败: {name}");
        let _ = fs::remove_dir_all(&root);
    }
}
