//! 独立验证程序：模拟 TSF 宿主加载 `weaselx64_rs.dll` 并灌按键。
//!
//! ## 为什么需要它
//!
//! 真机装包要先注销，反馈周期是几分钟。这个程序把同一套 COM 链路
//! （`DllGetClassObject` → `CreateInstance` → `Activate` → `OnTestKeyDown`/`OnKeyDown`）
//! 在**独立进程**里跑一遍，几秒出结果 —— 而且**崩了也不会影响系统输入法**。
//!
//! ## 用法
//!
//! ```text
//! cargo run --release --bin verify_host -- <dll路径>
//! ```
//!
//! 退出码 0 = 全部通过；非 0 = 具体哪步失败（见打印）。

#![allow(non_snake_case)]

use std::ffi::c_void;

use windows::core::{GUID, Interface, PCWSTR};
use windows::Win32::Foundation::{LPARAM, S_OK, WPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::TextServices::{
    ITfKeyEventSink, ITfTextInputProcessor, ITfThreadMgr, CLSID_TF_ThreadMgr,
};

/// 与 DLL 里一致的 CLSID（{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}）。
const CLSID_WEASEL: GUID = GUID::from_u128(0xA3F4CDED_B1E9_41EE_9CA6_7B4D0DE6CB0A);

type DllGetClassObjectFn =
    unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> windows::core::HRESULT;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn main() {
    // `--tsv` 模式：只输出 TSV，供 C++/Rust 双版本对拍用
    // （对应 rust-anything 的「Record → Check」：录制原版行为、逐条比对）。
    let args: Vec<String> = std::env::args().collect();
    let tsv = args.iter().any(|a| a == "--tsv");

    let dll_path = args.get(1).cloned().unwrap_or_else(|| {
        r"C:\Users\daomao\Desktop\五笔98-最新\02-免重装部署\weaselx64_rs.dll".to_string()
    });
    if !tsv {
        println!("=== 验证目标: {dll_path} ===");
    }

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        // ---- 1. LoadLibrary ----
        let w = wide(&dll_path);
        let hmod = match LoadLibraryW(PCWSTR(w.as_ptr())) {
            Ok(h) => {
                if !tsv { println!("[1/5] LoadLibrary 成功"); }
                h
            }
            Err(e) => {
                println!("[1/5] LoadLibrary 失败: {e}");
                std::process::exit(1);
            }
        };

        // ---- 2. DllGetClassObject ----
        let proc = GetProcAddress(hmod, windows::core::s!("DllGetClassObject"));
        let Some(proc) = proc else {
            println!("[2/5] 找不到 DllGetClassObject");
            std::process::exit(2);
        };
        let get_class: DllGetClassObjectFn = std::mem::transmute(proc);

        let mut factory_ptr: *mut c_void = std::ptr::null_mut();
        let hr = get_class(
            &CLSID_WEASEL,
            &windows::Win32::System::Com::IClassFactory::IID,
            &mut factory_ptr,
        );
        if hr != S_OK || factory_ptr.is_null() {
            println!("[2/5] DllGetClassObject 失败: {hr:?}");
            std::process::exit(3);
        }
        println!("[2/5] DllGetClassObject 成功");

        // ---- 3. CreateInstance ----
        let factory = windows::Win32::System::Com::IClassFactory::from_raw(factory_ptr);
        let ts: ITfTextInputProcessor = match factory.CreateInstance(None) {
            Ok(t) => t,
            Err(e) => {
                println!("[3/5] CreateInstance 失败: {e}");
                std::process::exit(4);
            }
        };
        if !tsv { println!("[3/5] CreateInstance 成功"); }

        // ---- 4. Activate（真实 ITfThreadMgr）----
        let mgr: ITfThreadMgr = match CoCreateInstance(&CLSID_TF_ThreadMgr, None, CLSCTX_INPROC_SERVER)
        {
            Ok(m) => m,
            Err(e) => {
                println!("[4/5] 创建 ITfThreadMgr 失败: {e}（可能导致看不出问题）");
                std::process::exit(5);
            }
        };
        // **必须用 `ITfThreadMgr::Activate` 拿真正的 TfClientId**。
        // 用 `GetCurrentThreadId` 冒充会得到 `E_INVALIDARG (0x80070057)` ——
        // 这正是之前验证程序「看起来失败」的原因，不是 DLL 的问题。
        let tid: u32 = match mgr.Activate() {
            Ok(t) => t,
            Err(e) => {
                println!("[4/5] ITfThreadMgr::Activate 失败: {e}");
                std::process::exit(5);
            }
        };
        if !tsv { println!("  (TfClientId = {tid})"); }
        match ts.Activate(&mgr, tid) {
            Ok(()) => println!("[4/5] Activate 成功 (tid={tid})"),
            Err(e) => {
                println!("[4/5] Activate 返回错误: {e}（不致命，继续）");
            }
        }

        // ---- 5. 灌按键压力测试 ----
        let sink: ITfKeyEventSink = match ts.cast() {
            Ok(s) => s,
            Err(e) => {
                println!("[5/5] cast ITfKeyEventSink 失败: {e}");
                std::process::exit(6);
            }
        };

        // 覆盖：字母 k/h/l/g、空格、退格、数字 1、回车、标点
        // 可用第二个参数指定字母序列（如 `zzhong`），否则用默认序列。
        // 取第一个不是选项（不以 `--` 开头）、也不是 DLL 路径的参数作为序列。
        let custom: Option<Vec<u32>> = args
            .iter()
            .skip(2)
            .find(|a| !a.starts_with("--"))
            .map(|seq| {
                seq.chars()
                    .filter(|c| c.is_ascii_alphabetic())
                    .map(|c| (c.to_ascii_uppercase() as u32) & 0xFF)
                    .collect()
            });
        let keys_vec: Vec<u32> = custom.unwrap_or_else(|| vec![
            0x4B, 0x48, 0x4C, 0x47, // khlg
            0x20, // 空格
            0x08, // 退格
            0x31, 0x32, // 数字
            0x0D, // 回车
            0x1B, // Esc
            0xBA, 0xDE, // 标点
            0x41, // A
        ]);
        let keys: &[u32] = &keys_vec;
        let mut eaten = 0;
        for (i, &vk) in keys.iter().enumerate() {
            let wparam = WPARAM(vk as usize);
            let test = sink.OnTestKeyDown(None, wparam, LPARAM(0));
            let down = sink.OnKeyDown(None, wparam, LPARAM(0));
            let up = sink.OnKeyUp(None, wparam, LPARAM(0));
            let t = match test {
                Ok(b) => if b.as_bool() { "T" } else { "F" },
                Err(_) => "E",
            };
            let d = match down {
                Ok(b) => if b.as_bool() { "T" } else { "F" },
                Err(_) => "E",
            };
            let u = match up {
                Ok(b) => if b.as_bool() { "T" } else { "F" },
                Err(_) => "E",
            };
            if d == "T" {
                eaten += 1;
            }
            if tsv {
                println!("key\t0x{vk:02X}\t{t}\t{d}\t{u}");
            } else {
                println!("  key[{i}] vk=0x{vk:02X}  test={t} down={d} up={u}");
            }
        }
        if tsv {
            println!("eaten\t{eaten}\t{}", keys.len());
        } else {
            println!("[5/5] 按键灌入完成：{eaten}/{} 个被认领", keys.len());
        }

        // ---- 5b. 二分诊断：直接用这个 sink 注册按键通道 ----
        // 如果这里成功，说明 DLL 内部的 sink_slot 注入有问题；
        // 如果这里也失败，说明是我们自建的 ThreadMgr 环境限制（真机可能不同）。
        unsafe {
            use windows::Win32::UI::TextServices::ITfKeystrokeMgr;
            match mgr.cast::<ITfKeystrokeMgr>() {
                Ok(ks) => {
                    let _ = ks.UnadviseKeyEventSink(tid);
                    match ks.AdviseKeyEventSink(tid, &sink, true) {
                        Ok(()) => {
                            println!("[5b] 直接 AdviseKeyEventSink 成功 ← 说明接口没问题");
                            let _ = ks.UnadviseKeyEventSink(tid);
                        }
                        Err(e) => println!("[5b] 直接 AdviseKeyEventSink 失败: {e} ← 环境限制"),
                    }
                }
                Err(e) => println!("[5b] cast ITfKeystrokeMgr 失败: {e}"),
            }
        }

        // ---- 6. 端到端延迟（含 COM 边界 + 候选窗 + 解析）----
        let mut samples = Vec::with_capacity(200);
        for _ in 0..20 {
            let _ = sink.OnKeyDown(None, WPARAM(0x4B), LPARAM(0));
            let _ = sink.OnKeyUp(None, WPARAM(0x4B), LPARAM(0));
        }
        for _ in 0..200 {
            let t = std::time::Instant::now();
            let _ = sink.OnKeyDown(None, WPARAM(0x4B), LPARAM(0));
            samples.push(t.elapsed().as_nanos() as u64);
        }
        samples.sort_unstable();
        let avg = samples.iter().sum::<u64>() / samples.len() as u64;
        let p50 = samples[samples.len() / 2];
        let p99 = samples[samples.len() * 99 / 100];
        println!(
            "[6] 端到端 OnKeyDown: 平均 {:.1}μs  P50 {:.1}μs  P99 {:.1}μs  （目标<1000μs）",
            avg as f64 / 1000.0,
            p50 as f64 / 1000.0,
            p99 as f64 / 1000.0
        );

        // ---- 收尾 ----
        let _ = ts.Deactivate();
        println!("=== 全部通过（进程没崩）===");
    }
}
