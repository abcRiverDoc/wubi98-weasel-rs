//! 五笔98 · 词典反查与码表处理工具
//!
//! 纯 Rust、零外部依赖（std only），用于替代原先 4 个各 ~12MB 的
//! `WeaselDictManager.exe` / `WeaselDictQuery.exe` / `WeaselMakeDict.exe` /
//! `WeaselDictExport.exe`。
//!
//! 设计要点：
//! 1. **不依赖字体**。98 五笔的码表把"字根"写进了私用区（PUA），
//!    365 个 plane-15 码位（U+F0000..U+F016C）占全部 PUA 出现量的 99.8%。
//!    这些字形只有 98WB 系列字体才有，缺字体就渲染成豆腐块。
//!    本工具用一张可编辑的映射表（`pua_map.tsv`）把它们还原成真 Unicode，
//!    于是任何字体都能显示；映射不到的码位显式标成 `◻`,不再产出生僻字形。
//! 2. **码表格式宽容**。Rime 的 `*.dict.yaml` 有两种条目形态：
//!      - 普通词典：`字条<TAB>编码[<TAB>权重]`
//!      - 反查词典：`字条<TAB>[※根1※根2※...,※编码※,※GBK※]`
//!    解析时统一抽象成「字条 + 若干分段」，取值时按语义取（编码段 / 拆解段）。
//! 3. **头部原样保留**。`...` 之前的 YAML 头部（name / version / sort /
//!    columns / import_tables 等）逐行写回，保证产物仍能被 librime 部署。

use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

// ───────────────────────────── 小工具 ─────────────────────────────

fn read_text(p: &Path) -> Result<String, String> {
    let raw = fs::read(p).map_err(|e| format!("读取失败 {}: {e}", p.display()))?;
    // 码表有 UTF-8 也有 UTF-16LE（官方 Unicode 版就是 UTF-16），这里都认。
    if raw.len() >= 2 && raw[0] == 0xFF && raw[1] == 0xFE {
        return Ok(decode_utf16le(&raw[2..]));
    }
    if raw.len() >= 2 && raw[0] == 0xFE && raw[1] == 0xFF {
        return Ok(decode_utf16be(&raw[2..]));
    }
    match String::from_utf8(raw) {
        Ok(s) => Ok(s),
        Err(e) => {
            let b = e.into_bytes();
            // 无 BOM 的 UTF-16LE：ASCII 后面必然跟 0x00，用这个特征判定。
            if b.len() > 4 && b[1] == 0 && b[3] == 0 {
                Ok(decode_utf16le(&b))
            } else {
                Err("既不是 UTF-8 也不是 UTF-16".into())
            }
        }
    }
}

fn decode_utf16le(b: &[u8]) -> String {
    let u: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16_lossy(&u)
}

fn decode_utf16be(b: &[u8]) -> String {
    let u: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
    String::from_utf16_lossy(&u)
}

fn is_pua(c: char) -> bool {
    let o = c as u32;
    (0xE000..=0xF8FF).contains(&o) || (0xF0000..=0xFFFFD).contains(&o) || (0x100000..=0x10FFFD).contains(&o)
}

fn pua_name(c: char) -> String {
    format!("U+{:04X}", c as u32)
}

// ───────────────────────────── 词典模型 ─────────────────────────────

/// 码表里的一条。`cells` 是 `<TAB>` 切开后的全部列。
#[derive(Clone, Debug)]
struct Entry {
    text: String,
    cells: Vec<String>,
}

/// 反查值 `[※根1※根2※,※编码※,※GBK※]` 解析后的语义视图。
#[derive(Clone, Debug, Default)]
struct ReverseValue {
    /// 拆解出来的字根序列（去掉 ※ 分隔符后按字符取）
    roots: Vec<char>,
    /// 五笔编码（如 `wth`）
    code: String,
    /// 字符集标记（GBK / GB2312 / …）
    charset: String,
}

struct Dict {
    /// `...` 之前的头部行（含 `...` 本身）
    header: Vec<String>,
    entries: Vec<Entry>,
    /// 是否检测到反查格式
    reverse: bool,
}

impl Dict {
    fn parse(text: &str) -> Dict {
        let mut header = Vec::new();
        let mut entries = Vec::new();
        let mut in_body = false;
        for line in text.lines() {
            if !in_body {
                header.push(line.to_string());
                if line.trim_end() == "..." {
                    in_body = true;
                }
                continue;
            }
            let t = line.trim_end_matches(['\r']);
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            let cells: Vec<String> = t.split('\t').map(|s| s.to_string()).collect();
            let text_col = cells.first().cloned().unwrap_or_default();
            entries.push(Entry { text: text_col, cells });
        }
        let reverse = entries
            .iter()
            .take(2000)
            .any(|e| e.cells.iter().skip(1).any(|c| c.contains('※') && c.starts_with('[')));
        Dict { header, entries, reverse }
    }

    /// 取某条目的反查语义视图。
    fn reverse_view(&self, e: &Entry) -> Option<ReverseValue> {
        let raw = e.cells.get(1)?;
        if !raw.starts_with('[') {
            return None;
        }
        let inner = raw.trim_start_matches('[').trim_end_matches(']');
        // 顶层按 `,` 切段；段内用 ※ 包住每个字根。
        let groups: Vec<&str> = inner.split(',').collect();
        let mut out = ReverseValue::default();
        for (i, g) in groups.iter().enumerate() {
            let cleaned: String = g.chars().filter(|c| *c != '※').collect();
            if cleaned.is_empty() {
                continue;
            }
            let all_alpha = cleaned.chars().all(|c| c.is_ascii_lowercase());
            if i == 0 {
                out.roots = cleaned.chars().collect();
            } else if all_alpha && out.code.is_empty() {
                out.code = cleaned;
            } else {
                out.charset = cleaned;
            }
        }
        Some(out)
    }

    /// 普通词典的编码（第 2 列，多个编码用空格分隔）。
    fn plain_code(e: &Entry) -> Option<&str> {
        e.cells.get(1).map(|s| s.as_str()).filter(|s| !s.starts_with('['))
    }

    fn write(&self, out: &Path) -> Result<(), String> {
        let mut s = String::with_capacity(1 << 22);
        for h in &self.header {
            s.push_str(h);
            s.push('\n');
        }
        for e in &self.entries {
            s.push_str(&e.cells.join("\t"));
            s.push('\n');
        }
        fs::write(out, s).map_err(|e| format!("写出失败 {}: {e}", out.display()))
    }
}

// ───────────────────────────── PUA 映射表 ─────────────────────────────

#[derive(Default)]
struct PuaMap {
    m: HashMap<char, char>,
}

impl PuaMap {
    /// 行格式：`U+F0086<TAB>工<TAB>U+5DE5<TAB>0.0120`（最后一列是匹配距离，可省）
    fn load(p: &Path) -> Result<PuaMap, String> {
        let text = read_text(p)?;
        let mut m = HashMap::new();
        for (n, line) in text.lines().enumerate() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            let f: Vec<&str> = l.split('\t').collect();
            if f.len() < 2 {
                continue;
            }
            let from = parse_cp(f[0]).ok_or_else(|| format!("{}:{} 码位无法解析: {}", p.display(), n + 1, f[0]))?;
            let to = f[1].chars().next().ok_or_else(|| format!("{}:{} 目标为空", p.display(), n + 1))?;
            m.insert(from, to);
        }
        Ok(PuaMap { m })
    }

    fn get(&self, c: char) -> Option<char> {
        self.m.get(&c).copied()
    }

    fn apply(&self, s: &str) -> (String, usize) {
        let mut out = String::with_capacity(s.len());
        let mut hit = 0;
        for c in s.chars() {
            match self.get(c) {
                Some(r) => {
                    out.push(r);
                    hit += 1;
                }
                None => out.push(c),
            }
        }
        (out, hit)
    }

    /// 显示用：映射到的写真字；映射不到且仍是 PUA 的，退成 `◻`，
    /// 这样即使没有任何 98WB 字体也不会出现豆腐块或乱码。
    fn display(&self, c: char) -> char {
        if let Some(r) = self.get(c) {
            r
        } else if is_pua(c) {
            '◻'
        } else {
            c
        }
    }
}

fn parse_cp(s: &str) -> Option<char> {
    let s = s.trim();
    let hex = if let Some(r) = s.strip_prefix("U+").or_else(|| s.strip_prefix("u+")) {
        r
    } else if let Some(r) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        r
    } else if s.chars().next()?.is_ascii_hexdigit() && s.len() >= 4 {
        s
    } else {
        // 直接给了字符本身
        return s.chars().next();
    };
    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
}

// ───────────────────────────── 子命令 ─────────────────────────────

fn usage() {
    eprintln!(
        r#"五笔98 · 词典工具  (damao {ver})
      一个程序顶原来四个（WeaselDictQuery / DictExport / MakeDict / DictManager）

用法:
  damao                                不带参数 → 交互菜单（双击即用）
  damao stat       <dict.yaml>         统计词条 / 编码 / PUA 分布        〔原 DictManager〕
  damao pua-scan   <dict.yaml>         列出 PUA 码位及出现次数            〔原 DictManager〕
  damao pua-apply  <in.yaml> <map.tsv> <out.yaml> [--fill ◻]
                                       把 PUA 换成真 Unicode；--fill 把
                                       未映射的拆解位补成占位符（零字体依赖）〔原 DictManager〕
  damao dedupe     <in.yaml> <out.yaml> 去掉重复字条（保留首条）          〔原 DictManager〕
  damao export     <dict.yaml> <out.tsv> 导出为 TSV（字条/编码/拆解）     〔原 DictExport〕
  damao import     <in.tsv> <out.yaml> --name N --schema S
                                       从 TSV 生成 Rime 词典             〔原 MakeDict〕
  damao query      <dict.yaml> <字或编码> [--map M] [--limit N]
                                       双向反查，拆解不依赖字体          〔原 DictQuery〕

别名（读起来更顺）: check=stat  make=import  lookup=query

右键菜单:
  damao --install-menu                 加入「右键 .yaml → 五笔98」（HKCU，免管理员）
  damao --uninstall-menu               移除
  damao menu <文件>                     针对单个文件的菜单（菜单里「更多操作…」调它）
  --pause                             跑完停一下，不关窗口（右键调用时自动带上）

说明:
  · 反查词典的 `[※根※根,※编码※,※GBK※]` 会被解成「拆解 / 编码 / 字符集」三段。
  · pua-scan / query 会把私用区码位按映射表还原；未收录的显示为 ◻。
  · 映射表格式: `U+F0086<TAB>工<TAB>U+5DE5`，可自行增补。"#,
        ver = env!("CARGO_PKG_VERSION")
    );
}

/// 交互模式：双击 exe 进来就是这套菜单，不用记子命令。
///
/// 命令行模式仍然完整保留 —— 脚本/crontab 里照旧 `damao query dict.yaml wth`。
fn interactive() -> ExitCode {
    println!("五笔98 · 词典工具  v{}", env!("CARGO_PKG_VERSION"));
    println!("一个程序顶原来四个：查询 / 导出 / 造表 / 管理\n");
    menu_loop()
}

/// 文件菜单：右键「词典文件 → 五笔98」调进来，直接针对这个文件操作。
fn file_menu(file: &str) -> ExitCode {
    println!("五笔98 · 词典工具  v{}", env!("CARGO_PKG_VERSION"));
    println!("文件: {file}\n");
    loop {
        println!("──────────────────────────────────────────────");
        println!("  1  词库体检     词条数 / 编码数 / 私用区统计");
        println!("  2  查字 / 查码  交互输入，逐条查");
        println!("  3  导出 TSV     转成可编辑表格");
        println!("  4  去重         留下每条的第一次出现");
        println!("  5  私用区扫描   看有哪些 PUA 码位");
        println!("  6  私用区替换   换成真 Unicode（需映射表）");
        println!("  0  退出");
        print!("请选择> ");
        let _ = io::stdout().flush();
        let Some(sel) = read_line() else { return ExitCode::SUCCESS };
        let r = match sel.trim() {
            "0" | "q" | "quit" | "exit" | "" => break,
            "1" => cmd_stat(&[file.to_string()]),
            "2" => {
                let key = ask("字 或 编码（空行返回）> ");
                if key.is_empty() {
                    Ok(())
                } else {
                    cmd_query(&[file.to_string(), key])
                }
            }
            "3" => {
                let out = ask("导出到（TSV 路径）> ");
                cmd_export(&[file.to_string(), out])
            }
            "4" => {
                let out = ask("输出去重后（路径）> ");
                cmd_dedupe(&[file.to_string(), out])
            }
            "5" => {
                let map = ask("映射表（可留空）> ");
                if map.is_empty() {
                    cmd_pua_scan(&[file.to_string()])
                } else {
                    cmd_pua_scan(&[file.to_string(), "--map".into(), map])
                }
            }
            "6" => {
                let map = ask("映射表 TSV> ");
                let out = ask("输出到> ");
                cmd_pua_apply(&[file.to_string(), map, out])
            }
            other => {
                println!("没有这一项：{other}");
                Ok(())
            }
        };
        if let Err(e) = r {
            println!("出错: {e}");
        }
        println!();
    }
    ExitCode::SUCCESS
}

fn menu_loop() -> ExitCode {
    loop {
        println!("──────────────────────────────────────────────");
        println!("  1  查字 / 查码             查「这个字怎么打」「这个码有哪些字」");
        println!("  2  导出 TSV                词典 → 可编辑表格");
        println!("  3  从 TSV 造词库            表格 → Rime 词典");
        println!("  4  词库体检                词条数 / 编码数 / 私用区统计");
        println!("  5  去重                    留下每条的第一次出现");
        println!("  6  私用区（PUA）处理        扫出私用区，或换成真 Unicode");
        println!("  0  退出");
        print!("请选择> ");
        let _ = io::stdout().flush();
        let Some(sel) = read_line() else { break };

        let r = match sel.trim() {
            "0" | "q" | "quit" | "exit" | "" => break,
            "1" => {
                let dict = ask("词典文件（把文件拖进来也行）> ");
                let key = ask("字 或 编码> ");
                cmd_query(&[dict, key])
            }
            "2" => {
                let dict = ask("词典文件> ");
                let out = ask("导出到（TSV 路径）> ");
                cmd_export(&[dict, out])
            }
            "3" => {
                let tsv = ask("TSV 文件> ");
                let out = ask("生成到（.dict.yaml 路径）> ");
                let name = ask("词库名（name:，如 wubi98_extra）> ");
                cmd_import(&[tsv, out, "--name".into(), name])
            }
            "4" => {
                let dict = ask("词典文件> ");
                cmd_stat(&[dict])
            }
            "5" => {
                let inp = ask("输入词典> ");
                let out = ask("输出去重后（路径）> ");
                cmd_dedupe(&[inp, out])
            }
            "6" => {
                println!("  a) 只扫描，看有哪些私用区码位");
                println!("  b) 批量换成真 Unicode（需要映射表）");
                let sub = ask("选择 a/b> ");
                match sub.trim() {
                    "a" | "A" => {
                        let dict = ask("词典文件> ");
                        let map = ask("映射表（可留空）> ");
                        if map.is_empty() {
                            cmd_pua_scan(&[dict])
                        } else {
                            cmd_pua_scan(&[dict, "--map".into(), map])
                        }
                    }
                    _ => {
                        let inp = ask("输入词典> ");
                        let map = ask("映射表 TSV> ");
                        let out = ask("输出到> ");
                        cmd_pua_apply(&[inp, map, out])
                    }
                }
            }
            other => {
                println!("没有这一项：{other}");
                Ok(())
            }
        };
        if let Err(e) = r {
            println!("出错: {e}");
        }
        println!();
    }
    ExitCode::SUCCESS
}

/// 读一行；EOF 返回 None。
fn read_line() -> Option<String> {
    let mut s = String::new();
    match io::stdin().read_line(&mut s) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(s.trim_end_matches(['\r', '\n']).to_string()),
    }
}

/// 提问并清洗答案：拖拽文件进控制台会带一层引号，顺手剥掉。
fn ask(prompt: &str) -> String {
    print!("{prompt}");
    let _ = io::stdout().flush();
    let s = read_line().unwrap_or_default();
    let t = s.trim();
    let t = t.strip_prefix('"').and_then(|x| x.strip_suffix('"')).unwrap_or(t);
    let t = t.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')).unwrap_or(t);
    t.trim().to_string()
}

/// 资源管理器右键菜单注册（当前用户 HKEY_CURRENT_USER，不需要管理员）。
///
/// 挂在 `SystemFileAssociations\.yaml` 下，所以 `.dict.yaml` / `.schema.yaml`
/// 都会出现「五笔98」级联菜单，不影响 .yaml 的默认打开方式。
///
/// 直接调 advapi32 的注册表 API，**不调用 reg.exe** —— 一是少一个外部进程，
/// 二是不少安全策略会把 reg.exe 拉黑（本机就是如此），走 API 才稳定。
mod shell_menu {
    use std::os::raw::c_void;
    use std::path::Path;

    type Hkey = *mut c_void;
    const HKCU: Hkey = 0x8000_0001usize as Hkey;
    const KEY_ALL_ACCESS: u32 = 0xF003F;
    const REG_SZ: u32 = 1;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegCreateKeyExW(
            hkey: Hkey,
            sub_key: *const u16,
            reserved: u32,
            class: *const u16,
            options: u32,
            sam: u32,
            sa: *const c_void,
            result: *mut Hkey,
            disposition: *mut u32,
        ) -> i32;
        fn RegSetValueExW(
            hkey: Hkey,
            name: *const u16,
            reserved: u32,
            ty: u32,
            data: *const u8,
            cb: u32,
        ) -> i32;
        fn RegCloseKey(hkey: Hkey) -> i32;
        fn RegDeleteTreeW(hkey: Hkey, sub_key: *const u16) -> i32;
        fn RegDeleteValueW(hkey: Hkey, name: *const u16) -> i32;
    }

    const VERB: &str = "DamaoDict";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 键路径不含根：根固定是 HKCU。
    fn subkey(sub: &str) -> String {
        if sub.is_empty() {
            format!(r"Software\Classes\SystemFileAssociations\.yaml\shell\{VERB}")
        } else {
            // 微软推荐的静态级联菜单：父项默认值为空 + ExtendedSubCommandsKey\shell\<谓词>。
            format!(
                r"Software\Classes\SystemFileAssociations\.yaml\shell\{VERB}\ExtendedSubCommandsKey\shell\{sub}"
            )
        }
    }

    fn set_sz(key: &str, name: &str, value: &str) -> Result<(), String> {
        let key_w = wide(key);
        let mut hk: Hkey = std::ptr::null_mut();
        let mut disp = 0u32;
        let rc = unsafe {
            RegCreateKeyExW(
                HKCU,
                key_w.as_ptr(),
                0,
                std::ptr::null(),
                0,
                KEY_ALL_ACCESS,
                std::ptr::null(),
                &mut hk,
                &mut disp,
            )
        };
        if rc != 0 {
            return Err(format!("创建键失败（{key}）rc={rc}"));
        }
        let name_w = wide(name);
        let data: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes =
            unsafe { std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2) };
        let rc = unsafe {
            RegSetValueExW(
                hk,
                name_w.as_ptr(),
                0,
                REG_SZ,
                bytes.as_ptr(),
                bytes.len() as u32,
            )
        };
        unsafe { RegCloseKey(hk) };
        if rc != 0 {
            return Err(format!("写入值失败（{key}\\{name}）rc={rc}"));
        }
        Ok(())
    }

    fn drop_sz(key: &str, name: &str) {
        let key_w = wide(key);
        let mut hk: Hkey = std::ptr::null_mut();
        if unsafe {
            RegCreateKeyExW(
                HKCU,
                key_w.as_ptr(),
                0,
                std::ptr::null(),
                0,
                KEY_ALL_ACCESS,
                std::ptr::null(),
                &mut hk,
                &mut 0u32,
            )
        } != 0
        {
            return;
        }
        let n = wide(name);
        unsafe {
            RegDeleteValueW(hk, n.as_ptr());
            RegCloseKey(hk);
        }
    }

    pub fn install(exe: &Path) -> Result<(), String> {
        let exe_s = exe.display().to_string();
        let base = subkey("");

        // 清掉旧版本留下的非标准写法，避免菜单重复或互相干扰。
        let old_shell = wide(&format!(r"{base}\shell"));
        unsafe { RegDeleteTreeW(HKCU, old_shell.as_ptr()) };
        drop_sz(&base, "SubCommands");

        set_sz(&base, "MUIVerb", "五笔98")?;
        set_sz(&base, "Icon", &exe_s)?;

        // 只有「不需要额外输入」的操作能直接挂菜单；要填路径的走「更多操作…」。
        let items: [(&str, &str, &str); 3] = [
            ("check", "词库体检", "stat"),
            ("pua", "私用区扫描", "pua-scan"),
            ("more", "更多操作…", "menu"),
        ];
        for (sub, label, cmd) in items {
            let k = subkey(sub);
            set_sz(&k, "MUIVerb", label)?;
            let command = format!("\"{exe_s}\" {cmd} --pause \"%1\"");
            set_sz(&format!("{k}\\command"), "", &command)?;
        }
        Ok(())
    }

    pub fn uninstall() -> Result<(), String> {
        let k = wide(&subkey(""));
        let rc = unsafe { RegDeleteTreeW(HKCU, k.as_ptr()) };
        // 2 = ERROR_FILE_NOT_FOUND，本来就没有也算移除成功
        if rc != 0 && rc != 2 {
            return Err(format!("删除键失败 rc={rc}"));
        }
        Ok(())
    }
}

fn main() -> ExitCode {
    let raw: Vec<String> = env::args().skip(1).collect();
    let pause_after = raw.iter().any(|s| s == "--pause");
    let want_install = raw.iter().any(|s| s == "--install-menu");
    let want_uninstall = raw.iter().any(|s| s == "--uninstall-menu");
    let a: Vec<String> = raw
        .iter()
        .filter(|s| !matches!(s.as_str(), "--pause" | "--install-menu" | "--uninstall-menu"))
        .cloned()
        .collect();

    let code = run(&a, want_install, want_uninstall);

    if pause_after {
        print!("\n按回车关闭…");
        let _ = io::stdout().flush();
        let mut sink = String::new();
        let _ = io::stdin().read_line(&mut sink);
    }
    code
}

fn run(a: &[String], want_install: bool, want_uninstall: bool) -> ExitCode {
    if want_install || want_uninstall {
        let exe = match env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("拿不到自身路径: {e}");
                return ExitCode::FAILURE;
            }
        };
        let r = if want_install {
            shell_menu::install(&exe)
        } else {
            shell_menu::uninstall()
        };
        return match r {
            Ok(()) => {
                if want_install {
                    println!("已加入右键菜单：右键任意 .yaml / .dict.yaml → 「五笔98」");
                    println!("注册位置: HKCU\\Software\\Classes\\SystemFileAssociations\\.yaml\\shell\\DamaoDict");
                } else {
                    println!("已从右键菜单移除。");
                }
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("注册表操作失败: {e}");
                ExitCode::FAILURE
            }
        };
    }

    if a.is_empty() {
        // 双击进来：走菜单，结束后停一下，否则窗口一闪就没了
        let code = interactive();
        print!("按回车关闭…");
        let _ = io::stdout().flush();
        let mut sink = String::new();
        let _ = io::stdin().read_line(&mut sink);
        return code;
    }
    if a[0] == "-h" || a[0] == "--help" || a[0] == "help" {
        usage();
        return ExitCode::SUCCESS;
    }
    if a[0] == "menu" {
        return match a.get(1) {
            Some(f) => file_menu(f),
            None => interactive(),
        };
    }
    let r = match a[0].as_str() {
        "stat" | "check" => cmd_stat(&a[1..]),
        "pua-scan" => cmd_pua_scan(&a[1..]),
        "pua-apply" => cmd_pua_apply(&a[1..]),
        "export" => cmd_export(&a[1..]),
        "import" | "make" => cmd_import(&a[1..]),
        "query" | "lookup" => cmd_query(&a[1..]),
        "dedupe" => cmd_dedupe(&a[1..]),
        other => Err(format!("未知子命令: {other}（用 --help 看用法）")),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("错误: {e}");
            ExitCode::FAILURE
        }
    }
}

fn flag(args: &[String], name: &str) -> Option<String> {
    let i = args.iter().position(|s| s == name)?;
    args.get(i + 1).cloned()
}

fn cmd_stat(args: &[String]) -> Result<(), String> {
    let p = need(args, 0, "<dict.yaml>")?;
    let d = Dict::parse(&read_text(Path::new(&p))?);
    let mut pua: BTreeMap<char, usize> = BTreeMap::new();
    let mut codes: HashMap<String, usize> = HashMap::new();
    for e in &d.entries {
        for c in e.cells.iter().flat_map(|c| c.chars()) {
            if is_pua(c) {
                *pua.entry(c).or_insert(0) += 1;
            }
        }
        let code = if d.reverse {
            d.reverse_view(e).map(|v| v.code).unwrap_or_default()
        } else {
            Dict::plain_code(e).unwrap_or("").to_string()
        };
        if !code.is_empty() {
            *codes.entry(code.split_whitespace().next().unwrap_or("").to_string()).or_insert(0) += 1;
        }
    }
    let p15 = pua.keys().filter(|c| (**c as u32) >= 0x10000).count();
    let bmp = pua.len() - p15;
    println!("文件      : {}", p);
    println!("格式      : {}", if d.reverse { "反查词典 [※…※,※code※,※GBK※]" } else { "普通词典 字条<TAB>编码" });
    println!("头部行数  : {}", d.header.len());
    println!("词条数    : {}", d.entries.len());
    println!("不同编码  : {}", codes.len());
    println!("PUA 码位  : {} 个（BMP {} / Plane-15 {}），合计出现 {} 次",
        pua.len(), bmp, p15, pua.values().sum::<usize>());
    if pua.is_empty() {
        println!("结论      : 全部是真 Unicode，不依赖任何字体。");
    } else {
        println!("结论      : 需 {} 个私用区字形，缺 98WB 字体时会显示异常。", pua.len());
    }
    Ok(())
}

fn cmd_pua_scan(args: &[String]) -> Result<(), String> {
    let p = need(args, 0, "<dict.yaml>")?;
    let mp = flag(args, "--map").map(PathBuf::from);
    let map = match &mp {
        Some(m) => PuaMap::load(m)?,
        None => PuaMap::default(),
    };
    let d = Dict::parse(&read_text(Path::new(&p))?);
    let mut cnt: BTreeMap<char, usize> = BTreeMap::new();
    for e in &d.entries {
        for c in e.cells.iter().flat_map(|c| c.chars()) {
            if is_pua(c) {
                *cnt.entry(c).or_insert(0) += 1;
            }
        }
    }
    println!("码位\t次数\t映射\t说明");
    for (c, n) in &cnt {
        match map.get(*c) {
            Some(r) => println!("{}\t{}\t{}\t已映射", pua_name(*c), n, r),
            None => println!("{}\t{}\t-\t未映射", pua_name(*c), n),
        }
    }
    println!("\n合计 {} 个码位 / {} 次出现", cnt.len(), cnt.values().sum::<usize>());
    Ok(())
}

fn cmd_pua_apply(args: &[String]) -> Result<(), String> {
    let inp = need(args, 0, "<in.yaml>")?;
    let mapp = need(args, 1, "<map.tsv>")?;
    let outp = need(args, 2, "<out.yaml>")?;
    let map = PuaMap::load(Path::new(&mapp))?;
    // `--fill ◻`：把映射不到的私用区码位统一换成占位符，做到"零字体依赖"。
    // 只作用于第 2 列及以后（拆解 / 注解），**绝不动第 1 列字条** ——
    // 字条是要上屏的正文，换成占位符等于把那条词打残。
    let fill: Option<char> = match flag(args, "--fill") {
        Some(s) => Some(s.chars().next().ok_or("--fill 需要一个字符")?),
        None => None,
    };
    let mut d = Dict::parse(&read_text(Path::new(&inp))?);
    let mut touched = 0usize;
    let mut chars = 0usize;
    let mut filled = 0usize;
    for e in d.entries.iter_mut() {
        for cell in e.cells.iter_mut() {
            let (s, n) = map.apply(cell);
            if n > 0 {
                *cell = s;
                chars += n;
                touched += 1;
            }
        }
        if let Some(f) = fill {
            for (i, cell) in e.cells.iter_mut().enumerate() {
                if i == 0 {
                    continue; // 字条保持原样
                }
                if !cell.chars().any(is_pua) {
                    continue;
                }
                let mut s = String::with_capacity(cell.len());
                for c in cell.chars() {
                    if is_pua(c) {
                        s.push(f);
                        filled += 1;
                    } else {
                        s.push(c);
                    }
                }
                *cell = s;
            }
        }
    }
    d.write(Path::new(&outp))?;
    println!("已替换 {chars} 个字符 / 涉及 {touched} 个字段");
    if fill.is_some() {
        println!("占位符补位 {filled} 处（仅拆解/注解列，字条未动）");
    }
    println!("输出: {outp}");
    let left_comment: usize = d
        .entries
        .iter()
        .flat_map(|e| e.cells.iter().skip(1))
        .flat_map(|c| c.chars())
        .filter(|c| is_pua(*c))
        .count();
    let left_text = d
        .entries
        .iter()
        .filter(|e| e.cells.first().map(|t| t.chars().any(is_pua)).unwrap_or(false))
        .count();
    println!("拆解/注解列残留 PUA: {left_comment} 处");
    println!("字条本身含 PUA: {left_text} 条（这些是 Unicode 未收录的字，需字体才能显示）");
    Ok(())
}

fn cmd_export(args: &[String]) -> Result<(), String> {
    let p = need(args, 0, "<dict.yaml>")?;
    let outp = need(args, 1, "<out.tsv>")?;
    let mp = flag(args, "--map").map(PathBuf::from);
    let map = match &mp {
        Some(m) => PuaMap::load(m)?,
        None => PuaMap::default(),
    };
    let d = Dict::parse(&read_text(Path::new(&p))?);
    let mut s = String::with_capacity(1 << 23);
    let _ = writeln!(s, "# 字条\t编码\t拆解\t字符集\t权重");
    for e in &d.entries {
        let (text, _) = map.apply(&e.text);
        if d.reverse {
            if let Some(v) = d.reverse_view(e) {
                let roots: String = v.roots.iter().map(|c| map.display(*c)).collect();
                let _ = writeln!(s, "{}\t{}\t{}\t{}\t", text, v.code, roots, v.charset);
                continue;
            }
        }
        let code = Dict::plain_code(e).unwrap_or("");
        let weight = e.cells.get(2).cloned().unwrap_or_default();
        let _ = writeln!(s, "{}\t{}\t\t{}\t{}", text, code, "", weight);
    }
    fs::write(&outp, s).map_err(|e| format!("写出失败 {outp}: {e}"))?;
    println!("导出 {} 条 -> {outp}", d.entries.len());
    Ok(())
}

fn cmd_import(args: &[String]) -> Result<(), String> {
    let inp = need(args, 0, "<in.tsv>")?;
    let outp = need(args, 1, "<out.yaml>")?;
    let name = flag(args, "--name").unwrap_or_else(|| "damao_import".into());
    let schema = flag(args, "--schema").unwrap_or_else(|| name.clone());
    let text = read_text(Path::new(&inp))?;
    let mut body = String::with_capacity(text.len());
    let mut n = 0usize;
    let mut skipped_empty = 0usize;
    let mut skipped_malformed = 0usize;
    for line in text.lines() {
        let l = line.trim_end();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = l.split('\t').collect();
        if f.len() < 2 {
            skipped_malformed += 1;
            continue;
        }
        if f[1].is_empty() {
            // 反查伪词典里有一批条目只有拆解、没有编码；Rime 词典不能入空码，
            // 这里必须显式报数，不能静默丢。
            skipped_empty += 1;
            continue;
        }
        if f[0].is_empty() {
            skipped_malformed += 1;
            continue;
        }
        let (w, c) = (f[0], f[1]);
        match f.get(4).and_then(|s| s.parse::<f64>().ok()) {
            Some(wt) => {
                let _ = writeln!(body, "{w}\t{c}\t{wt}");
            }
            None => {
                let _ = writeln!(body, "{w}\t{c}");
            }
        }
        n += 1;
    }
    let head = format!(
        "# Rime dictionary, generated by damao-tools\n#\n---\nname: {name}\nversion: \"1.0\"\nsort: by_weight\nuse_preset_vocabulary: false\ncolumns:\n  - text\n  - code\n  - weight\n...\n"
    );
    let mut s = head;
    s.push_str(&body);
    fs::write(&outp, s).map_err(|e| format!("写出失败 {outp}: {e}"))?;
    println!("生成 {outp}: {n} 条（schema 提示: {schema}）");
    if skipped_empty > 0 {
        println!("跳过 {skipped_empty} 条空编码（原词典只有拆解、没有编码，无法入 Rime 词典）");
    }
    if skipped_malformed > 0 {
        println!("跳过 {skipped_malformed} 条格式不完整（缺字条或字段）");
    }
    Ok(())
}

fn cmd_query(args: &[String]) -> Result<(), String> {
    let p = need(args, 0, "<dict.yaml>")?;
    let key = need(args, 1, "<字或编码>")?;
    let mp = flag(args, "--map").map(PathBuf::from);
    let limit = flag(args, "--limit").and_then(|s| s.parse::<usize>().ok()).unwrap_or(20);
    let map = match &mp {
        Some(m) => PuaMap::load(m)?,
        None => PuaMap::default(),
    };
    let d = Dict::parse(&read_text(Path::new(&p))?);

    let by_code = key.chars().all(|c| c.is_ascii_alphabetic());
    let mut hits = 0usize;
    if by_code {
        println!("编码 → 字   ({key})");
        println!("{:<8} {:<10} {}", "字条", "拆解", "备注");
        for e in &d.entries {
            let code = if d.reverse {
                d.reverse_view(e).map(|v| v.code).unwrap_or_default()
            } else {
                Dict::plain_code(e).unwrap_or("").split_whitespace().next().unwrap_or("").to_string()
            };
            if code != key {
                continue;
            }
            let text: String = e.text.chars().map(|c| map.display(c)).collect();
            let roots = if d.reverse {
                d.reverse_view(e).map(|v| v.roots.iter().map(|c| map.display(*c)).collect::<String>()).unwrap_or_default()
            } else {
                String::new()
            };
            println!("{:<8} {:<10} {}", text, roots, if d.reverse { "反查" } else { "" });
            hits += 1;
            if hits >= limit {
                break;
            }
        }
    } else {
        let target = key.chars().next().unwrap();
        println!("字 → 编码/拆解   ({target})");
        println!("{:<10} {:<10} {}", "编码", "拆解", "字符集");
        for e in &d.entries {
            let first = e.text.chars().next().unwrap_or('\0');
            if first != target {
                continue;
            }
            if d.reverse {
                if let Some(v) = d.reverse_view(e) {
                    let roots: String = v.roots.iter().map(|c| map.display(*c)).collect();
                    println!("{:<10} {:<10} {}", v.code, roots, v.charset);
                }
            } else if let Some(c) = Dict::plain_code(e) {
                println!("{:<10} {:<10} {}", c, "", "");
            }
            hits += 1;
            if hits >= limit {
                break;
            }
        }
    }
    if hits == 0 {
        println!("（无结果）");
    } else {
        println!("\n共 {hits} 条{}", if hits >= limit { "（已截断）" } else { "" });
    }
    Ok(())
}

fn cmd_dedupe(args: &[String]) -> Result<(), String> {
    let inp = need(args, 0, "<in.yaml>")?;
    let outp = need(args, 1, "<out.yaml>")?;
    let mut d = Dict::parse(&read_text(Path::new(&inp))?);
    let before = d.entries.len();
    let mut seen: HashMap<String, ()> = HashMap::new();
    d.entries.retain(|e| seen.insert(e.text.clone(), ()).is_none());
    d.write(Path::new(&outp))?;
    println!("去重 {} -> {} 条（删除 {}），输出 {outp}", before, d.entries.len(), before - d.entries.len());
    Ok(())
}

fn need(args: &[String], i: usize, what: &str) -> Result<String, String> {
    args.get(i).cloned().ok_or_else(|| format!("缺少参数 {what}"))
}

// ───────────────────────────── 测试 ─────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_reverse_value() {
        let src = "---\nname: t\n...\n⺅\t[※\u{f0125}※\u{f010b}※\u{f00ba}※※,※wth※,※GBK※]\n";
        let d = Dict::parse(src);
        assert!(d.reverse);
        assert_eq!(d.entries.len(), 1);
        let v = d.reverse_view(&d.entries[0]).unwrap();
        assert_eq!(v.code, "wth");
        assert_eq!(v.charset, "GBK");
        assert_eq!(v.roots.len(), 3);
        assert_eq!(v.roots[0], '\u{f0125}');
    }

    #[test]
    fn parse_plain_entry() {
        let src = "---\n...\n好\tha vb\n";
        let d = Dict::parse(src);
        assert!(!d.reverse);
        assert_eq!(Dict::plain_code(&d.entries[0]).unwrap(), "ha vb");
    }

    #[test]
    fn pua_ranges() {
        assert!(is_pua('\u{E400}'));
        assert!(is_pua('\u{F0086}'));
        assert!(!is_pua('工'));
        assert!(!is_pua('A'));
    }

    #[test]
    fn map_display() {
        let mut mp = PuaMap::default();
        mp.m.insert('\u{F0086}', '工');
        assert_eq!(mp.display('\u{F0086}'), '工');
        assert_eq!(mp.display('\u{F0999}'), '◻');
        assert_eq!(mp.display('工'), '工');
    }

    #[test]
    fn codepoint_parse() {
        assert_eq!(parse_cp("U+F0086"), Some('\u{F0086}'));
        assert_eq!(parse_cp("0xf0086"), Some('\u{F0086}'));
        assert_eq!(parse_cp("工"), Some('工'));
    }
}
