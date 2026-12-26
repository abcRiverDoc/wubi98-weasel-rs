//! COM 边界的 panic 防线。
//!
//! ## 为什么必须有这个
//!
//! `windows` crate 的 `#[implement]` 生成的 vtable thunk **不会**捕获 Rust panic。
//! 一旦某个 COM 方法 panic（`.unwrap()` 失败、数组越界、`Mutex` 中毒…），
//! 栈展开会直接穿过 FFI 边界 —— 在 Windows 上这等于 **abort 宿主进程**。
//!
//! 表现就是：**在哪个程序里打字，那个程序直接退出**（2026-11-24 实机事故）。
//!
//! 成熟实现都做了这件事（`0c-ime` 的 README 明确写「漏掉一個就等於讓 panic
//! 終止宿主應用程式」，`chewing/windows-chewing-tsf` 同样如此）。
//!
//! ## 用法
//!
//! ```ignore
//! fn OnKeyDown(&self, ...) -> Result<BOOL> {
//!     guarded!("OnKeyDown", Ok(FALSE.into()), {
//!         // 方法本体
//!     })
//! }
//! ```
//!
//! ## fallback 的选取原则
//!
//! * **按键方法**（`OnTestKeyDown`/`OnKeyDown`）→ `Ok(FALSE)`：不吃键，透传给应用。
//!   宁可这个字没打出来，也不能把用户的按键吞掉。
//! * **读方法**（`GetInfo`/`GetStatus`/`GetText`…）→ 安全默认值，让系统继续跑。
//! * **写方法**（`DoEditSession`）→ `Err(E_FAIL)`，由 TSF 决定怎么处理。
//! * **生命周期**（`Activate`/`Deactivate`/`DllMain`）→ `Ok(())`/`S_OK`，
//!   不能让一次异常导致输入法整体不可用。

/// 把 panic 拦在 COM 边界内。
///
/// 第一个参数是方法名（写日志用），第二个是 panic 时的返回值。
#[macro_export]
macro_rules! guarded {
    ($tag:expr, $fallback:expr, $body:block) => {{
        match ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| $body)) {
            ::core::result::Result::Ok(v) => v,
            ::core::result::Result::Err(_) => {
                $crate::guard::log_panic($tag);
                $fallback
            }
        }
    }};
}

/// 记录一次被拦下的 panic。
///
/// **不能用 `com::log_line`**：那个函数自己可能 panic（它在 panic 展开期间被调用），
/// 而且它依赖 `OnceLock` 初始化，重入会死锁。这里用最原始的方式直接追加一行。
pub fn log_panic(tag: &str) {
    use std::io::Write;
    // 用临时目录下的独立文件，避免和主日志抢锁。
    let path = std::env::temp_dir().join("weasel_tsf_rs_panic.log");
    let line = format!(
        "[{}] PANIC caught at {tag}\n",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    );
    // 写失败就算了 —— 记日志本身绝不能引发第二次 panic。
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn guarded_catches_panic() {
        let v: i32 = crate::guarded!("test", -1, {
            panic!("boom");
        });
        assert_eq!(v, -1, "panic 没被拦下");
    }

    #[test]
    fn guarded_passes_value() {
        let v: i32 = crate::guarded!("test", -1, { 42 });
        assert_eq!(v, 42);
    }
}
