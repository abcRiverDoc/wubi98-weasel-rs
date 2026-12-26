//! 服务端响应序列化：逐字段对齐 C++ `RimeWithWeasel.cpp::_Respond()`（1.0.0）。
//!
//! C++ 把响应拆成两次 `eat()` 写管道：
//!   1. header：`action=commit,status,ctx,config\n`（`actions` 逗号拼接）
//!   2. body：逐行 `key=value`，末行 `.`
//! 前端 `ResponseParser::Feed` 是流式逐行解析，所以分两次写 / 一次写等价。
//! 这里生成完整的「header + body」字符串，调用方编码成 UTF-16LE 一次写出。
//!
//! 字段来源全部来自 [`crate::session`] 已拷贝的 Rust 数据（不含引擎裸指针）。

use weasel_server_rs::cand_ser::{serialize_candidate_info, CandidateInfo, CandText};
use weasel_server_rs::respond::escape;

use crate::session::ContextSnapshot;

/// 构造一次响应正文（header + body，UTF-8，换行 `\n`）。
///
/// 参数含义与 C++ `_Respond` 的各个 `actions.push_back` 一一对应。
pub fn build_response(
    commit: Option<&str>,
    status: Option<(bool, bool, bool, bool, &str)>, // composing, ascii, disabled, full_shape, schema_id
    ctx: Option<&ContextSnapshot>,
    forced_commit: Option<&str>,
    inline_preedit: bool,
    style_unsynced: bool,
) -> String {
    let mut actions: Vec<&str> = Vec::with_capacity(6);
    let mut body = String::with_capacity(512);

    // commit：引擎 commit 优先，forced_commit 兜底（与 C++ 一致：已有 commit 就不再插 forced）。
    if let Some(c) = commit {
        actions.push("commit");
        body.push_str("commit=");
        body.push_str(&escape(c));
        body.push('\n');
    }
    if let Some(fc) = forced_commit {
        let has_commit = actions.first() == Some(&"commit");
        if !has_commit {
            actions.insert(0, "commit");
            body.insert_str(0, &format!("commit={}\n", escape(fc)));
        }
    }

    // status。
    if let Some((composing, ascii, disabled, full_shape, schema_id)) = status {
        actions.push("status");
        body.push_str(&format!("status.ascii_mode={}\n", b(ascii)));
        body.push_str(&format!("status.composing={}\n", b(composing)));
        body.push_str(&format!("status.disabled={}\n", b(disabled)));
        body.push_str(&format!("status.full_shape={}\n", b(full_shape)));
        body.push_str(&format!("status.schema_id={}\n", escape(schema_id)));
    }

    // ctx：预编辑 / 光标 / 候选。
    if let Some(c) = ctx {
        let has_cand = !c.candidates.is_empty();
        // 只有 composing（或强制候选）时才出预编辑段；与 C++ is_composing 判据一致，
        // 由调用方确保只在该出的时候传 Some。
        actions.push("ctx");
        body.push_str("ctx.preedit=");
        body.push_str(&escape(&c.preedit));
        body.push('\n');
        body.push_str(&format!(
            "ctx.preedit.cursor={},{},{}\n",
            c.sel_start, c.sel_end, c.caret_pos
        ));
        if has_cand {
            let to_texts = |v: &Vec<String>| -> Vec<CandText> {
                v.iter().map(|t| CandText { text: t.clone() }).collect()
            };
            let info = CandidateInfo {
                current_page: c.current_page,
                total_pages: c.total_pages,
                highlighted: c.highlighted as i32,
                is_last_page: c.is_last_page,
                candies: to_texts(&c.candidates),
                comments: to_texts(&c.comments),
                labels: to_texts(&c.labels),
            };
            body.push_str("ctx.cand=");
            body.push_str(&serialize_candidate_info(&info));
            body.push('\n');
        }
    }

    // config（恒出）。
    actions.push("config");
    body.push_str(&format!("config.inline_preedit={}\n", b(inline_preedit)));

    // style：首次同步时带（这里发一个最小可用 style，前端解析器能读；
    // 完整 UIStyle 序列化是后续阶段，当前默认样式不影响输入功能）。
    if style_unsynced {
        actions.push("style");
        // 前端 style.rs 对未知/缺省字段走默认值，给空 archive 头即可。
        body.push_str("style=22 serialization::archive 20 0 0 0 0 0 0\n");
    }

    // header（先 action 行，再 body，末行 .）。
    let mut out = if actions.is_empty() {
        String::from("action=noop\n")
    } else {
        format!("action={}\n", actions.join(","))
    };
    out.push_str(&body);
    out.push_str(".\n");
    out
}

fn b(v: bool) -> u8 {
    if v { 1 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_response_matches_cpp_shape() {
        let r = build_response(
            Some("中国"),
            Some((false, false, false, false, "wubi98_ci")),
            None,
            None,
            true,
            false,
        );
        assert!(r.starts_with("action=commit,status,config\n"));
        assert!(r.contains("commit=中国\n"));
        assert!(r.contains("status.composing=0\n"));
        assert!(r.contains("status.schema_id=wubi98_ci\n"));
        assert!(r.ends_with(".\n"));
    }

    #[test]
    fn forced_commit_inserts_commit_action() {
        let r = build_response(
            None,
            Some((false, false, false, false, "wubi98_ci")),
            None,
            Some("壹仟贰佰叁拾肆元整"),
            true,
            false,
        );
        assert!(r.starts_with("action=commit,status,config\n"));
        assert!(r.contains("commit=壹仟贰佰叁拾肆元整\n"));
    }

    #[test]
    fn ctx_serializes_candidates() {
        let ctx = ContextSnapshot {
            preedit: "khlg".into(),
            caret_pos: 4,
            sel_start: 4,
            sel_end: 4,
            highlighted: 0,
            candidates: vec!["中国".into(), "跑车".into()],
            comments: vec![String::new(), String::new()],
            labels: vec!["1".into(), "2".into()],
            ..Default::default()
        };
        let r = build_response(
            None,
            Some((true, false, false, false, "wubi98_ci")),
            Some(&ctx),
            None,
            true,
            false,
        );
        assert!(r.contains("action=status,ctx,config\n"));
        assert!(r.contains("ctx.preedit=khlg\n"));
        assert!(r.contains("ctx.cand="));
        assert!(r.contains("中国"));
    }

    #[test]
    fn commit_drops_forced_duplicate() {
        let r = build_response(
            Some("中国"),
            None,
            None,
            Some("不该出现"),
            true,
            false,
        );
        assert!(!r.contains("不该出现"));
        assert_eq!(r.matches("commit=").count(), 1);
    }
}
