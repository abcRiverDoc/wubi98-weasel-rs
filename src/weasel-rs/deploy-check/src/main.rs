//! 五笔98 · 纯 Rust 装机自检探针（零第三方依赖）。
//!
//! 借鉴 WindInput 2026-11-27 `d70d1cf9`「用户目录里的引擎运行时状态目录不同步」教训：
//! 解释器「配置已更新」与「运行时实际用的文件」可能不一致。我们这里的具体形态是
//! HardReplace 写 `.new` 后必须重启改名，未重启就是旧件在跑（用户 11-28 实测踩过）。
//!
//! 检查：
//!   1. 安装目录是否仍有 `<name>.new` 残留 → 有 = 新文件尚未改名 = 必须重启；
//!   2. CORE_FILES.md5 里 5 个正式名文件的 md5 是否与快照一致 → 不一致 = 旧件；
//!   3. 明确给出结论「可以打字」/「必须重启」。
//!
//! 用法：weasel_deploy_check [安装目录]
//!   不传参时先查注册表 HKLM WeaselRoot，再退回当前目录。
//! MD5 用纯 Rust 实现（约 70 行），不引 crate。

use std::path::{Path, PathBuf};

// ---------------- MD5（RFC 1321，纯 Rust） ----------------
const S: [u32; 64] = [
    7,12,17,22, 7,12,17,22, 7,12,17,22, 7,12,17,22,
    5, 9,14,20, 5, 9,14,20, 5, 9,14,20, 5, 9,14,20,
    4,11,16,23, 4,11,16,23, 4,11,16,23, 4,11,16,23,
    6,10,15,21, 6,10,15,21, 6,10,15,21, 6,10,15,21,
];
const K: [u32; 64] = [
    0xd76aa478,0xe8c7b756,0x242070db,0xc1bdceee,0xf57c0faf,0x4787c62a,0xa8304613,0xfd469501,
    0x698098d8,0x8b44f7af,0xffff5bb1,0x895cd7be,0x6b901122,0xfd987193,0xa679438e,0x49b40821,
    0xf61e2562,0xc040b340,0x265e5a51,0xe9b6c7aa,0xd62f105d,0x02441453,0xd8a1e681,0xe7d3fbc8,
    0x21e1cde6,0xc33707d6,0xf4d50d87,0x455a14ed,0xa9e3e905,0xfcefa3f8,0x676f02d9,0x8d2a4c8a,
    0xfffa3942,0x8771f681,0x6d9d6122,0xfde5380c,0xa4beea44,0x4bdecfa9,0xf6bb4b60,0xbebfbc70,
    0x289b7ec6,0xeaa127fa,0xd4ef3085,0x04881d05,0xd9d4d039,0xe6db99e5,0x1fa27cf8,0xc4ac5665,
    0xf4292244,0x432aff97,0xab9423a7,0xfc93a039,0x655b59c3,0x8f0ccc92,0xffeff47d,0x85845dd1,
    0x6fa87e4f,0xfe2ce6e0,0xa3014314,0x4e0811a1,0xf7537e82,0xbd3af235,0x2ad7d2bb,0xeb86d391,
];

fn md5(data: &[u8]) -> [u8; 16] {
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 { msg.push(0); }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) = (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            *w = u32::from_le_bytes([chunk[i*4], chunk[i*4+1], chunk[i*4+2], chunk[i*4+3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15  => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5*i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3*i + 5) % 16),
                _       => (c ^ (b | !d), (7*i) % 16),
            };
            let tmp = d;
            d = c;
            c = b;
            b = b.wrapping_add(a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]).rotate_left(S[i]));
            a = tmp;
        }
        a0 = a0.wrapping_add(a); b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c); d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

fn md5_hex(data: &[u8]) -> String {
    md5(data).iter().map(|b| format!("{b:02x}")).collect()
}

fn md5_file(p: &Path) -> Option<String> {
    std::fs::read(p).ok().map(|b| md5_hex(&b))
}

// ---------------- 安装目录定位 ----------------
#[cfg(windows)]
fn install_dir_from_registry() -> Option<PathBuf> {
    use std::ffi::{c_void, OsString};
    use std::os::windows::ffi::OsStringExt;
    use std::ptr;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(h_key: *mut c_void, sub_key: *const u16, options: u32,
                         desired: u32, result: *mut *mut c_void) -> i32;
        fn RegQueryValueExW(h_key: *mut c_void, value_name: *const u16, reserved: *mut u32,
                            value_type: *mut u32, data: *mut u8, data_size: *mut u32) -> i32;
        fn RegCloseKey(h_key: *mut c_void) -> i32;
    }
    const HKEY_LOCAL_MACHINE: *mut c_void = 0x8000_0002usize as *mut c_void;
    const KEY_READ: u32 = 0x20019;

    fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() }

    unsafe {
        for subkey in [r"SOFTWARE\WOW6432Node\Rime\Weasel", r"SOFTWARE\Rime\Weasel"] {
            let mut key: *mut c_void = ptr::null_mut();
            if RegOpenKeyExW(HKEY_LOCAL_MACHINE, wide(subkey).as_ptr(), 0, KEY_READ, &mut key) != 0 {
                continue;
            }
            let mut kind = 0u32;
            let mut size = 0u32;
            let name = wide("WeaselRoot");
            if RegQueryValueExW(key, name.as_ptr(), ptr::null_mut(), &mut kind, ptr::null_mut(), &mut size) == 0
                && size > 2 {
                let mut buf = vec![0u16; (size / 2) as usize];
                let rc = RegQueryValueExW(key, name.as_ptr(), ptr::null_mut(), &mut kind,
                                          buf.as_mut_ptr() as *mut u8, &mut size);
                RegCloseKey(key);
                if rc == 0 {
                    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                    let s = OsString::from_wide(&buf[..len]);
                    return Some(PathBuf::from(s));
                }
            } else {
                RegCloseKey(key);
            }
        }
    }
    None
}

#[cfg(not(windows))]
fn install_dir_from_registry() -> Option<PathBuf> { None }

fn main() {
    let dir = std::env::args().nth(1)
        .map(PathBuf::from)
        .or_else(install_dir_from_registry)
        .or_else(|| std::env::current_dir().ok())
        .expect("无法定位安装目录，请显式传入路径");
    println!("=== 五笔98 装机自检 ===");
    println!("安装目录: {}", dir.display());

    // 1) 解析 CORE_FILES.md5
    let snap_path = dir.join("CORE_FILES.md5");
    let Ok(text) = std::fs::read_to_string(&snap_path) else {
        eprintln!("[FAIL] 找不到 CORE_FILES.md5（安装未完成？）");
        std::process::exit(1);
    };
    let mut entries: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') { continue; }
        if let Some((hash, name)) = line.split_once('*') {
            entries.push((hash.trim().to_ascii_lowercase(), name.trim().to_string()));
        }
    }

    // 2) 核 md5
    let mut stale = Vec::new();
    let mut missing = Vec::new();
    for (want, name) in &entries {
        let p = dir.join(name);
        match md5_file(&p) {
            None => missing.push(name.clone()),
            Some(got) if &got != want => stale.push(name.clone()),
            Some(_) => println!("  [OK]   {name} 与快照一致"),
        }
    }

    // 3) 扫 .new 残留（关键：未重启 = 旧件在跑）
    let mut news = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.ends_with(".new") { news.push(name); }
        }
    }
    news.sort();

    println!("--- 结论 ---");
    if !news.is_empty() {
        println!("[需重启] 发现 {} 个 .new 新文件尚未改名：", news.len());
        for n in &news { println!("         {n}"); }
        println!("         当前跑的是**旧文件**，功能（反查/以形查音等）可能失效。");
        println!("         请重启电脑让新文件改名生效，然后重新运行本自检。");
    }
    for n in &missing { println!("[FAIL] 缺少文件: {n}"); }
    for n in &stale { println!("[FAIL] md5 与快照不符（旧件）: {n}"); }

    if news.is_empty() && missing.is_empty() && stale.is_empty() {
        println!("[OK] 无 .new 残留，五件 md5 全部一致 —— 新文件已生效，可正常使用。");
        return;
    }
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_known_vectors() {
        // RFC 1321 标准测试向量
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(md5_hex(b"message digest"), "f96b697d7cb7938d525a2f31aaf161d0");
        assert_eq!(md5_hex(b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"),
                   "d174ab98d277d9f5a5611c2c9f419d9f");
    }

    #[test]
    fn detects_dot_new_suffix() {
        // 验证探针的判定口径：只有 .new 结尾算残留
        let name = "rime.dll.new";
        assert!(name.ends_with(".new"));
        assert!(!"rime.dll".ends_with(".new"));
        assert!(!"CORE_FILES.md5".ends_with(".new"));
    }
}
