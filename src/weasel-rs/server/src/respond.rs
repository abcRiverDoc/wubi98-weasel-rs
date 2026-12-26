//! 服务端 → TSF 前端的行式响应协议（R3）。
//!
//! 逐字段对齐 C++ `RimeWithWeasel.cpp::_Respond()`（1.0.0）。
//! golden 样本由 `examples/r3_capture.rs` 从真实服务端采集，见
//! `r3_response_golden.txt`。
//!
//! 协议：UTF-16LE 文本，每行 `key=value`，末尾单独一行 `.`。
//! 响应前 4 字节是 BOOL（handled），本模块只负责后面的正文。

/// 转义：统一复用 `weasel_core::ipc_wire::escape`（fix32 去重，规则一致：
/// `\`→`\\`、换行→`\n`、制表→`\t`、末尾孤立 `\` 丢弃）。
pub fn escape(s: &str) -> String {
    weasel_core::ipc_wire::escape(s)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub ascii_mode: bool,
    pub composing: bool,
    pub disabled: bool,
    pub full_shape: bool,
    pub schema_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Context {
    /// 预编辑串，None = 不输出 ctx 段（如提交后）。
    pub preedit: Option<String>,
    pub caret_pos: usize,
    pub pubsel_start: usize,
    pub pubsel_end: usize,
    /// boost 序列化的候选二进制文本；None = 不输出 ctx.cand。
    pub candidates: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Response {
    pub commit: Option<String>,
    pub status: Option<Status>,
    pub context: Option<Context>,
    pub inline_preedit: Option<bool>,
}

impl Response {
    /// 生成响应正文（UTF-8 字符串；调用方编码成 UTF-16LE 写管道）。
    /// 字段顺序与 C++ `_Respond` 完全一致：commit → status → ctx → config → `.`。
    pub fn to_text(&self) -> String {
        let mut actions: Vec<&str> = Vec::with_capacity(4);
        let mut lines: Vec<String> = Vec::with_capacity(16);

        if let Some(commit) = &self.commit {
            actions.push("commit");
            lines.push(format!("commit={}", escape(commit)));
        }
        if let Some(st) = &self.status {
            actions.push("status");
            lines.push(format!("status.ascii_mode={}", bool_num(st.ascii_mode)));
            lines.push(format!("status.composing={}", bool_num(st.composing)));
            lines.push(format!("status.disabled={}", bool_num(st.disabled)));
            lines.push(format!("status.full_shape={}", bool_num(st.full_shape)));
            lines.push(format!("status.schema_id={}", escape(&st.schema_id)));
        }
        if let Some(ctx) = &self.context {
            actions.push("ctx");
            lines.push(format!(
                "ctx.preedit={}",
                escape(ctx.preedit.as_deref().unwrap_or(""))
            ));
            lines.push(format!(
                "ctx.preedit.cursor={},{},{}",
                ctx.caret_pos, ctx.pubsel_start, ctx.pubsel_end
            ));
            if let Some(cand) = &ctx.candidates {
                lines.push(format!("ctx.cand={cand}"));
            }
        }
        if let Some(on) = self.inline_preedit {
            actions.push("config");
            lines.push(format!("config.inline_preedit={}", bool_num(on)));
        }

        let mut out = format!("action={}\n", actions.join(","));
        for line in lines {
            out.push_str(&line);
            out.push('\n');
        }
        out.push('.');
        out
    }

    /// 编码成管道正文（UTF-16LE，不含前 4 字节 BOOL）。
    pub fn to_pipe_bytes(&self) -> Vec<u8> {
        let text = self.to_text();
        let mut out = Vec::with_capacity(text.len() * 2);
        for u in text.encode_utf16() {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out
    }
}

fn bool_num(v: bool) -> u8 {
    if v { 1 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// golden 取自 r3_response_golden.txt「五笔 khlg + 空格」第 1 键。
    #[test]
    fn golden_khlg_first_key() {
        let r = Response {
            commit: None,
            status: Some(Status {
                ascii_mode: false,
                composing: true,
                disabled: false,
                full_shape: false,
                schema_id: "wubi98_ci".into(),
            }),
            context: Some(Context {
                preedit: Some("k".into()),
                caret_pos: 0,
                pubsel_start: 1,
                pubsel_end: 1,
                candidates: Some("BOOST_PLACEHOLDER".into()),
            }),
            inline_preedit: Some(true),
        };
        let text = r.to_text();
        assert!(text.starts_with("action=status,ctx,config\n"));
        assert!(text.contains("status.composing=1\n"));
        assert!(text.contains("ctx.preedit=k\n"));
        assert!(text.contains("ctx.preedit.cursor=0,1,1\n"));
        assert!(text.contains("config.inline_preedit=1\n"));
        assert!(text.ends_with("\n."));
    }

    /// golden 取自「五笔 khlg + 空格」第 5 键（上屏后无 ctx 段）。
    #[test]
    fn golden_commit_drops_context() {
        let r = Response {
            commit: Some("中国".into()),
            status: Some(Status {
                ascii_mode: false,
                composing: false,
                disabled: false,
                full_shape: false,
                schema_id: "wubi98_ci".into(),
            }),
            context: None,
            inline_preedit: Some(true),
        };
        let text = r.to_text();
        assert_eq!(
            text,
            "action=commit,status,config\ncommit=中国\nstatus.ascii_mode=0\nstatus.composing=0\nstatus.disabled=0\nstatus.full_shape=0\nstatus.schema_id=wubi98_ci\nconfig.inline_preedit=1\n."
        );
    }

    /// golden 取自「大写数字 \1234 ;」第 6 键（forced_commit）。
    #[test]
    fn golden_forced_commit_num() {
        let r = Response {
            commit: Some("壹仟贰佰叁拾肆元整".into()),
            status: Some(Status {
                ascii_mode: false,
                composing: false,
                disabled: false,
                full_shape: false,
                schema_id: "wubi98_ci".into(),
            }),
            context: None,
            inline_preedit: Some(true),
        };
        assert!(r.to_text().contains("commit=壹仟贰佰叁拾肆元整\n"));
    }

    #[test]
    fn escape_matches_cpp() {
        assert_eq!(escape("a\\b\nc\td"), "a\\\\b\\nc\\td");
    }

    #[test]
    fn pipe_bytes_are_utf16le() {
        let r = Response {
            commit: Some("中".into()),
            ..Default::default()
        };
        let bytes = r.to_pipe_bytes();
        // "action=commit\ncommit=中\n."
        let text = String::from_utf16_lossy(
            &bytes
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect::<Vec<_>>(),
        );
        assert_eq!(text, r.to_text());
    }
}
