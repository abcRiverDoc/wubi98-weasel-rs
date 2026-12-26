//! 对**真实运行中的** WeaselServer 做一次管道连通性验证。
//!
//! 运行：
//!   cargo run --release --example pipe_probe
//!
//! 它做的是：连上 `\\.\pipe\<用户名>\WeaselNamedPipe`，
//! 发一个 `WEASEL_IPC_ECHO`，读回响应首字段。
//!
//! Echo 是无副作用命令（服务端只回显命令号），不会干扰正在使用的输入法。

use weasel_core::pipe::{echo_probe, pipe_path};

fn main() {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "daomao".to_string());
    let name = "WeaselNamedPipe";

    println!("管道: {}", pipe_path(&user, name));
    match echo_probe(&user, name) {
        Ok(code) => {
            println!("✅ 连通成功，响应首字段 = 0x{code:04X}");
            if code == 0x8001 {
                println!("   与 WEASEL_IPC_ECHO 一致 —— Rust 管道能跟真实服务端完成请求-响应");
            } else {
                println!("   ⚠ 不是 ECHO 回显（可能是别的响应），但通信本身是通的");
            }
        }
        Err(e) => {
            println!("❌ 失败: {e}");
            println!("   若服务端没在跑，先启动 WeaselServer.exe 再试");
            std::process::exit(1);
        }
    }
}
