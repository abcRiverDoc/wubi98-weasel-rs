//! 每键延迟基准：分段量化各环节开销。
//!
//! 分三段测，定位瓶颈在哪：
//!   A. 纯 IPC（process_key）
//!   B. + 一次 decode_response
//!   C. + 4 次 log_line（模拟热路径现状）
//!
//! ```text
//! cargo run --release --bin bench_key          # 默认 200 键
//! cargo run --release --bin bench_key 500
//! ```

use std::time::Instant;

fn stats(name: &str, mut samples: Vec<u64>) {
    samples.sort_unstable();
    let avg = samples.iter().sum::<u64>() / samples.len() as u64;
    let p50 = samples[samples.len() / 2];
    let p95 = samples[samples.len() * 95 / 100];
    let p99 = samples[samples.len() * 99 / 100];
    println!(
        "  {name:<28} 平均 {:>7.1}μs  P50 {:>7.1}μs  P95 {:>7.1}μs  P99 {:>7.1}μs",
        avg as f64 / 1000.0,
        p50 as f64 / 1000.0,
        p95 as f64 / 1000.0,
        p99 as f64 / 1000.0
    );
}

/// 复刻 `com::log_line` 的实现（每键 4 次就是 4 组 open/write/close）。
fn log_line_like(msg: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("weasel_bench_probe.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{msg}");
    }
}

fn main() {
    let n: usize = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(200);

    let mut client = match weasel_tsf_rs::client::Client::connect() {
        Ok(c) => c,
        Err(e) => {
            println!("连服务端失败: {e}");
            std::process::exit(1);
        }
    };
    if !client.echo() || !client.start_session() {
        println!("会话建立失败");
        std::process::exit(2);
    }
    println!("=== 每键延迟分段基准 (n={n}, sid={}) ===\n", client.session_id);

    for _ in 0..20 {
        let _ = client.process_key(0x6b);
    }

    // ---- A. 纯 IPC ----
    let mut a = Vec::with_capacity(n);
    for _ in 0..n {
        let t = Instant::now();
        let (_h, _r) = client.process_key(0x6b);
        a.push(t.elapsed().as_nanos() as u64);
    }
    stats("A. 纯 IPC", a.clone());

    // ---- B. + 一次 decode ----
    let mut b = Vec::with_capacity(n);
    for _ in 0..n {
        let t = Instant::now();
        let (_h, r) = client.process_key(0x6b);
        let _s = weasel_tsf_rs::client::decode_response(&r);
        b.push(t.elapsed().as_nanos() as u64);
    }
    stats("B. +1 次 decode", b.clone());

    // ---- C. + 4 次 log_line ----
    let mut c = Vec::with_capacity(n);
    for _ in 0..n {
        let t = Instant::now();
        let (_h, r) = client.process_key(0x6b);
        let s = weasel_tsf_rs::client::decode_response(&r);
        log_line_like(&format!("key vk=0x6b resp_len={}", r.len()));
        log_line_like(&format!("resp keys {:?}", s.len()));
        log_line_like("commit none");
        log_line_like("done");
        c.push(t.elapsed().as_nanos() as u64);
    }
    stats("C. +4 次 log_line(旧:每次IO)", c.clone());

    // ---- D. 新行为：开关闸门（零系统调用）----
    use std::sync::OnceLock;
    static GATE: OnceLock<bool> = OnceLock::new();
    let _ = GATE.get_or_init(|| std::env::var_os("WEASEL_RS_DEBUG").is_some());
    let mut d = Vec::with_capacity(n);
    for _ in 0..n {
        let t = Instant::now();
        let (_h, r) = client.process_key(0x6b);
        let s2 = weasel_tsf_rs::client::decode_response(&r);
        // 4 次闸门检查，全都不写
        for _ in 0..4 {
            if !*GATE.get().unwrap_or(&false) {
                continue;
            }
            log_line_like(&format!("{s2}"));
        }
        d.push(t.elapsed().as_nanos() as u64);
    }
    stats("D. +4 次 log_line(新:闸门)", d.clone());

    client.end_session();
    let _ = std::fs::remove_file(std::env::temp_dir().join("weasel_bench_probe.log"));

    println!();
    let a_avg = a.iter().sum::<u64>() / a.len() as u64;
    let b_avg = b.iter().sum::<u64>() / b.len() as u64;
    let c_avg = c.iter().sum::<u64>() / c.len() as u64;
    let d_avg = d.iter().sum::<u64>() / d.len() as u64;
    println!("  decode 开销        {:>6.1} μs", (b_avg as f64 - a_avg as f64) / 1000.0);
    println!("  4×log_line(旧)     {:>6.1} μs", (c_avg - b_avg) as f64 / 1000.0);
    println!("  4×log_line(新)     {:>6.1} μs", (d_avg as f64 - b_avg as f64) / 1000.0);
    println!();
    println!("  端到端：旧 {:.0}μs → 新 {:.0}μs（-{:.0}%）",
        c_avg as f64/1000.0, d_avg as f64/1000.0,
        (1.0 - d_avg as f64 / c_avg as f64) * 100.0);
    println!("  目标 < 1000 μs（参照 moqi 730μs）");
}
