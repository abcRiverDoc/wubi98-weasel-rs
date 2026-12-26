//! R2 影子双跑探针（只在 PowerShell 下运行；Git Bash 看不到命名管道）。
//!
//! 做法：
//! 1. 用真实 IPC 客户端连运行中的 C++ `WeaselServer.exe`，逐键送预设脚本；
//! 2. 同一串按键同步喂给 Rust 决策内核 `SessionState`；
//! 3. 比对 R1 覆盖范围内的 `handled` / `commit`，输出逐键 diff 报告。
//!
//! **不参与真实输出**：探针自己开独立会话，不改注册表、不换方案、不上屏到宿主。
//! 范围外分支（普通五笔候选、标点、翻页等由 Rime 引擎决定）只记录不判失败。

use weasel_core::pipe::PipeClient;
use weasel_server_rs::keys::{KeyEvent, RELEASE_MASK};
use weasel_server_rs::{default_session, Decision, KeyContext, SessionState};

const IPC_ECHO: u32 = 0x8001;
const IPC_START_SESSION: u32 = 0x8002;
const IPC_END_SESSION: u32 = 0x8003;
const IPC_PROCESS_KEY: u32 = 0x8004;
const PIPE_NAME: &str = "WeaselNamedPipe";

struct RealClient {
    pipe: PipeClient,
    sid: u32,
}

impl RealClient {
    fn connect() -> Result<Self, String> {
        let user = std::env::var("USERNAME").unwrap_or_default();
        if user.is_empty() {
            return Err("USERNAME 为空".into());
        }
        let pipe = PipeClient::connect(&user, PIPE_NAME).map_err(|e| format!("{e:?}"))?;
        Ok(Self { pipe, sid: 0 })
    }

    fn transact(&self, msg: u32, wp: u32, lp: u32) -> Result<Vec<u8>, String> {
        let mut buf = [0u8; 12];
        buf[0..4].copy_from_slice(&msg.to_le_bytes());
        buf[4..8].copy_from_slice(&wp.to_le_bytes());
        buf[8..12].copy_from_slice(&lp.to_le_bytes());
        self.pipe.write(&buf).map_err(|e| format!("write: {e:?}"))?;
        self.pipe.read(8192).map_err(|e| format!("read: {e:?}"))
    }

    fn start_session(&mut self) -> Result<(), String> {
        let r = self.transact(IPC_START_SESSION, 0, 0)?;
        if r.len() < 4 {
            return Err("START_SESSION 响应太短".into());
        }
        self.sid = u32::from_le_bytes([r[0], r[1], r[2], r[3]]);
        if self.sid == 0 {
            return Err("session id = 0".into());
        }
        Ok(())
    }

    fn end_session(&mut self) {
        if self.sid != 0 {
            let _ = self.transact(IPC_END_SESSION, 0, self.sid);
            self.sid = 0;
        }
    }

    /// `keycode | (mask << 16)`，与 TSF 前端编码一致。
    fn key(&self, keycode: u32, mask: u32) -> (bool, String) {
        let ev = keycode | ((mask & 0xFFFF) << 16);
        match self.transact(IPC_PROCESS_KEY, ev, self.sid) {
            Ok(r) if r.len() >= 4 => {
                let handled = u32::from_le_bytes([r[0], r[1], r[2], r[3]]) != 0;
                let units: Vec<u16> = r[4..]
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                (handled, String::from_utf16_lossy(&units))
            }
            _ => (false, String::new()),
        }
    }
}

fn commit_of(text: &str) -> Option<String> {
    text.lines()
        .find_map(|l| l.strip_prefix("commit="))
        .map(str::to_string)
}

fn preedit_of(text: &str) -> String {
    text.lines()
        .find_map(|l| l.strip_prefix("ctx.preedit="))
        .unwrap_or("")
        .to_string()
}

#[derive(Clone, Copy)]
struct Step {
    keycode: u32,
    mask: u32,
    highlight: usize,
}

impl Step {
    fn press(kc: u32) -> Self {
        Self {
            keycode: kc,
            mask: 0,
            highlight: 0,
        }
    }
}

struct Case {
    name: &'static str,
    steps: Vec<Step>,
    /// R1 内核在本用例最后一步应给出的 commit；None 表示不应 commit。
    expected_rust_commit: Option<&'static str>,
}

fn cases() -> Vec<Case> {
    let backslash = Step::press(0x5C);
    let digits = |s: &[u8]| s.iter().map(|&b| Step::press(b as u32)).collect::<Vec<_>>();
    let mut c = Vec::new();

    for (name, key, want) in [
        (
            "大写数字 ; 选第2候选",
            b';',
            "壹仟贰佰叁拾肆元整",
        ),
        ("大写数字 ' 选第3候选", b'\'', "一千二百三十四"),
        ("大写数字 , 选第4候选", b',', "1234"),
    ] {
        let mut steps = vec![backslash];
        steps.extend(digits(b"1234"));
        steps.push(Step::press(key as u32));
        c.push(Case {
            name,
            steps,
            expected_rust_commit: Some(want),
        });
    }

    // 注意：真实 IPC 探针无法设置 C++ 服务端的 m_display_highlight，
    // 服务端按 session 查不到就回退 idx=0。所以这里必须用默认高亮 0，
    // 与内核传 KeyContext.highlight=0 对齐；highlight=1 的选候选逻辑
    // 由 tests/golden_01783.rs::golden_space_uses_display_highlight 单测覆盖。
    let mut steps = vec![backslash];
    steps.extend(digits(b"1234"));
    steps.push(Step::press(0x20));
    c.push(Case {
        name: "大写数字 空格选当前高亮（探针默认 idx=0）",
        steps,
        expected_rust_commit: Some("壹仟贰佰叁拾肆"),
    });

    let mut steps = vec![backslash];
    steps.extend(digits(b"1234"));
    steps.push(Step::press(0x08));
    steps.push(Step::press(b',' as u32));
    c.push(Case {
        name: "大写数字 退格一位后 , 选原样",
        steps,
        expected_rust_commit: Some("123"),
    });

    let mut steps = vec![backslash];
    steps.extend(digits(b"1234"));
    steps.push(Step::press(0x1B));
    steps.push(Step::press(b';' as u32));
    c.push(Case {
        name: "Esc 取消后 ; 走引擎（范围外）",
        steps,
        expected_rust_commit: None,
    });

    let mut steps = vec![backslash];
    steps.extend(digits(b"1234"));
    steps.push(Step::press(b'.' as u32));
    c.push(Case {
        name: "小数点退出数字模式（范围外）",
        steps,
        expected_rust_commit: None,
    });

    c.push(Case {
        name: "~ 空组合空格上屏波浪号",
        steps: vec![Step::press(0x7E), Step::press(0x20)],
        expected_rust_commit: Some("~"),
    });

    // 抬键不应改变状态：数字模式中途来一次 ; 抬键，随后 , 仍应选第4候选。
    let mut steps = vec![backslash];
    steps.extend(digits(b"1234"));
    steps.push(Step {
        keycode: b';' as u32,
        mask: RELEASE_MASK,
        highlight: 0,
    });
    steps.push(Step::press(b',' as u32));
    c.push(Case {
        name: "抬键不改变数字模式状态",
        steps,
        expected_rust_commit: Some("1234"),
    });

    // 边界：超过 12 位不再累积，C++ 与 Rust 都只保留前 12 位。
    let mut steps = vec![backslash];
    steps.extend(digits(b"123456789012345"));
    steps.push(Step::press(b',' as u32));
    c.push(Case {
        name: "数字串超过12位只取前12位",
        steps,
        expected_rust_commit: Some("123456789012"),
    });

    // 全零：DigitsToChinese 返回「零」，原样候选仍是 "0000"。
    let mut steps = vec![backslash];
    steps.extend(digits(b"0000"));
    steps.push(Step::press(b',' as u32));
    c.push(Case {
        name: "全零数字串选原样候选",
        steps,
        expected_rust_commit: Some("0000"),
    });

    // 连续退格到空后数字模式自动退出，后续标点走引擎。
    let mut steps = vec![backslash];
    steps.extend(digits(b"12"));
    steps.push(Step::press(0x08));
    steps.push(Step::press(0x08));
    steps.push(Step::press(b',' as u32));
    c.push(Case {
        name: "退格到空后退出数字模式（范围外）",
        steps,
        expected_rust_commit: None,
    });

    // `~` 后输入编码，再按数字（非编码键）退出以形查音，数字走引擎。
    c.push(Case {
        name: "~ 后数字退出以形查音（范围外）",
        steps: vec![
            Step::press(0x7E),
            Step::press(b'k' as u32),
            Step::press(b'1' as u32),
        ],
        expected_rust_commit: None,
    });

    c
}

fn main() {
    let mut real = match RealClient::connect() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("连不上服务端：{e}");
            eprintln!("请用 PowerShell 运行（Git Bash 看不到命名管道），并确认 WeaselServer.exe 在跑。");
            std::process::exit(2);
        }
    };

    let echo = real
        .transact(IPC_ECHO, 0, 0)
        .map(|r| !r.is_empty())
        .unwrap_or(false);
    println!("ECHO = {echo}");
    if !echo {
        std::process::exit(2);
    }

    let mut pass = 0usize;
    let mut fail = 0usize;
    let mut skipped = 0usize;

    for case in cases() {
        real.start_session().expect("开会话失败");
        let mut rust: SessionState = default_session();
        let mut last_real = (false, String::new());
        let mut last_decision = Decision::PassToEngine;
        let mut per_step = Vec::new();

        for step in &case.steps {
            last_real = real.key(step.keycode, step.mask);
            last_decision = rust.process_key(
                KeyEvent::new(step.keycode, step.mask),
                KeyContext {
                    composition_empty: true,
                    highlight: step.highlight,
                },
            );
            per_step.push(format!(
                "0x{:02X}{} rust={:?}",
                step.keycode,
                if step.mask & RELEASE_MASK != 0 {
                    "^up"
                } else {
                    ""
                },
                last_decision
            ));
        }
        real.end_session();

        let real_commit = commit_of(&last_real.1);
        let rust_commit = match &last_decision {
            Decision::Handled { forced_commit, .. } => forced_commit.clone(),
            Decision::PassToEngine => None,
        };

        println!("\n[{}] {}", if pass + fail == 0 { "CASE" } else { "CASE" }, case.name);
        for s in &per_step {
            println!("    {s}");
        }
        println!(
            "  C++ : handled={} commit={:?} preedit={:?}",
            last_real.0,
            real_commit,
            preedit_of(&last_real.1)
        );
        println!(
            "  Rust: decision={:?} commit={:?}",
            last_decision, rust_commit
        );

        // 判定只覆盖 R1 范围：内核认领的键必须 handled / commit 一致；
        // 内核放行给引擎的键只记录，不判失败（引擎行为是 R3 范围）。
        let in_scope = !matches!(last_decision, Decision::PassToEngine);
        if !in_scope {
            println!("  => SKIP（交给 Rime 引擎，R1 不覆盖）");
            skipped += 1;
            continue;
        }

        let want = case.expected_rust_commit.map(str::to_string);
        let commit_ok = rust_commit == want;
        let handled_ok = last_real.0;
        if commit_ok && handled_ok && real_commit == rust_commit {
            println!("  => PASS");
            pass += 1;
        } else {
            println!(
                "  => FAIL: expected rust_commit={want:?}, got={rust_commit:?}, real_handled={}, real_commit={real_commit:?}",
                last_real.0
            );
            fail += 1;
        }
    }

    println!(
        "\n==== 影子双跑结果: PASS={pass} FAIL={fail} SKIP={skipped} ===="
    );
    if fail > 0 {
        std::process::exit(1);
    }
}
