//! 1.0.0 真实 IPC A/B 证据固化为 golden 测试。
//!
//! 证据来源：`WeaselServer.exe` 旧 `3eb98ecc` / 新 `c4887826`，
//! 独立目录启动 + `Client::connect()` 真实命名管道，逐键送 `\ 1 2 3 4 ;`。
//! 旧版 `;` → `；`；新版 `;` → 「壹仟贰佰叁拾肆元整」。

use weasel_server_rs::keys::KeyEvent;
use weasel_server_rs::{default_session, Decision, KeyContext, SessionState};

fn press(s: &mut SessionState, kc: u32) -> Decision {
    s.process_key(KeyEvent::press(kc), KeyContext::default())
}

fn committed(d: Decision) -> String {
    match d {
        Decision::Handled {
            forced_commit: Some(t),
            ..
        } => t,
        other => panic!("expected commit decision, got {other:?}"),
    }
}

fn type_1234(s: &mut SessionState) {
    press(s, 0x5C); // '\'
    for c in [b'1', b'2', b'3', b'4'] {
        press(s, c as u32);
    }
}

#[test]
fn golden_semicolon_selects_second_candidate() {
    let mut s = default_session();
    type_1234(&mut s);
    assert_eq!(committed(press(&mut s, b';' as u32)), "壹仟贰佰叁拾肆元整");
}

#[test]
fn golden_apostrophe_selects_third_candidate() {
    let mut s = default_session();
    type_1234(&mut s);
    assert_eq!(committed(press(&mut s, b'\'' as u32)), "一千二百三十四");
}

#[test]
fn golden_comma_selects_fourth_candidate() {
    let mut s = default_session();
    type_1234(&mut s);
    assert_eq!(committed(press(&mut s, b',' as u32)), "1234");
}

#[test]
fn golden_space_uses_display_highlight() {
    let mut s = default_session();
    press(&mut s, 0x5C);
    for c in [b'1', b'2', b'3', b'4'] {
        press(&mut s, c as u32);
    }
    let d = s.process_key(
        KeyEvent::press(0x20),
        KeyContext {
            composition_empty: false,
            highlight: 1,
        },
    );
    assert_eq!(committed(d), "壹仟贰佰叁拾肆元整");
}

#[test]
fn period_and_slash_keep_their_original_meaning() {
    // C++ 数字模式「其它键退出」，该键本身继续走正常链路。
    for kc in [b'.' as u32, b'/' as u32] {
        let mut s = default_session();
        type_1234(&mut s);
        assert_eq!(press(&mut s, kc), Decision::PassToEngine);
        assert!(!s.num.active);
    }
}

#[test]
fn backspace_removes_one_digit_not_all() {
    let mut s = default_session();
    type_1234(&mut s);
    let d = press(&mut s, 0x08);
    assert_eq!(d, Decision::Handled { clear_composition: false, refresh_ui: true, forced_commit: None, switch_schema: false });
    assert_eq!(s.num.buf, "123");
    let d = press(&mut s, b',' as u32);
    assert_eq!(committed(d), "123");
}

#[test]
fn escape_cancels_without_commit() {
    let mut s = default_session();
    type_1234(&mut s);
    press(&mut s, 0x1B);
    assert!(!s.num.active);
    assert!(s.num.buf.is_empty());
    assert_eq!(press(&mut s, b';' as u32), Decision::PassToEngine);
}

#[test]
fn key_release_never_changes_state() {
    let mut s = default_session();
    type_1234(&mut s);
    let d = s.process_key(KeyEvent::release(b';' as u32), KeyContext::default());
    assert_eq!(d, Decision::PassToEngine);
    assert!(s.num.active);
    assert_eq!(s.num.buf, "1234");
}
