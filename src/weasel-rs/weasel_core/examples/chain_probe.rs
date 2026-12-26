//! 用真实方案验证码表链解析。
//!
//! 运行：
//!   cargo run --release --example chain_probe -- [schema_id]

use std::path::PathBuf;

use weasel_core::schema_chain::resolve_dict_chain;

fn main() {
    let schema = std::env::args().nth(1).unwrap_or_else(|| "wubi98_ci".to_string());
    let user_dir = PathBuf::from(r"C:\Users\daomao\AppData\Roaming\Rime");
    let shared_dir = PathBuf::from(r"C:\Program Files\Rime\weasel-1.0.0\data");

    println!("schema_id = {schema}");
    println!("用户目录 = {}", user_dir.display());
    println!("共享目录 = {}", shared_dir.display());
    println!();

    match resolve_dict_chain(&schema, &user_dir, &shared_dir) {
        Ok(chain) => {
            println!("链长度 = {}", chain.len());
            for (i, p) in chain.iter().enumerate() {
                let exists = p.is_file();
                let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                println!(
                    "  [{i}] {} {} ({} 字节)",
                    if exists { "OK " } else { "MISS" },
                    p.display(),
                    size
                );
            }
            if chain.is_empty() {
                println!("⚠ 链为空 —— 方案里可能没有 dictionary 声明，或文件都不在预期目录");
            }
        }
        Err(e) => {
            println!("解析失败: {e}");
            std::process::exit(1);
        }
    }
}
