//! `ctx.cand=` 的 boost `text_woarchive` 序列化。
//!
//! 不是近似格式，而是按 C++ `weasel::CandidateInfo` 的真实 boost 归档逐 token
//! 复刻（用 MSVC + Boost 1.90 独立复刻程序与 `r3_cand_golden.txt` 对拍确认）。
//!
//! 归档布局（token 序列）：
//! ```text
//! 22 serialization::archive 20
//! <CandidateInfo class tracking> <CandidateInfo class version>
//! <currentPage> <totalPages> <highlighted> <is_last_page>
//! <vector<Text> class tracking> <vector<Text> class version>
//! <candies.count> <candies.item_version>
//! [<Text>]...
//! <comments.count> <comments.item_version>
//! [<Text>]...
//! <labels.count> <labels.item_version>
//! [<Text>]...
//! ```
//!
//! `Text` 首次出现时额外写 `tracking/version` 两个 0；`Text` 内的
//! `vector<TextAttribute>` 首次出现时额外写 `tracking/version` 两个 0。
//! 候选链路里 `attributes` 恒为空，因此本模块只生成空属性区。
//!
//! 字符串长度口径是 **UTF-16 code unit**（代理对字根 U+F0xxx 长度为 2）。

/// 一条候选/注释/序号文本。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandText {
    pub text: String,
}

/// 与 C++ `weasel::CandidateInfo` 对应的完整快照。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CandidateInfo {
    pub current_page: i32,
    pub total_pages: i32,
    pub highlighted: i32,
    pub is_last_page: bool,
    pub candies: Vec<CandText>,
    pub comments: Vec<CandText>,
    pub labels: Vec<CandText>,
}

struct ClassState {
    text_seen: bool,
    attr_vec_seen: bool,
}

/// 完整 `CandidateInfo` 归档，可与 C++ golden 逐字节对拍。
pub fn serialize_candidate_info(s: &CandidateInfo) -> String {
    let mut out = String::from("22 serialization::archive 20 0 0 ");
    out.push_str(&s.current_page.to_string());
    out.push(' ');
    out.push_str(&s.total_pages.to_string());
    out.push(' ');
    out.push_str(&s.highlighted.to_string());
    out.push(' ');
    out.push_str(if s.is_last_page { "1 " } else { "0 " });
    // vector<Text> class-info：text archive 不写 optional class id，只写 tracking/version。
    out.push_str("0 0 ");

    let mut seen = ClassState {
        text_seen: false,
        attr_vec_seen: false,
    };
    push_text_vector(&mut out, &s.candies, &mut seen);
    push_text_vector(&mut out, &s.comments, &mut seen);
    push_text_vector(&mut out, &s.labels, &mut seen);
    // 真实 golden 末尾无多余空格。
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

fn push_text_vector(out: &mut String, texts: &[CandText], seen: &mut ClassState) {
    out.push_str(&texts.len().to_string());
    out.push_str(" 0 "); // item_version
    for t in texts {
        push_text(out, t, seen);
    }
}

fn push_text(out: &mut String, t: &CandText, seen: &mut ClassState) {
    if !seen.text_seen {
        // Text class-info：tracking=0, version=0。
        out.push_str("0 0 ");
        seen.text_seen = true;
    }
    out.push_str(&t.text.encode_utf16().count().to_string());
    out.push(' ');
    if t.text.is_empty() {
        // boost text_woarchive 对空 wstring 仍会 newtoken()，留下第二个空格；
        // 少一个空格在真实响应里就是每注释少 2 字节。
        out.push(' ');
    } else {
        out.push_str(&t.text);
        out.push(' ');
    }
    if !seen.attr_vec_seen {
        // vector<TextAttribute> class-info（首次出现的属性向量）。
        out.push_str("0 0 ");
        seen.attr_vec_seen = true;
    }
    out.push_str("0 0 "); // attributes.count + item_version
}

/// 兼容 R3 旧调用：只带候选文本，注释/序号留空。
pub fn serialize_candidate_prefix(candies: &[CandText]) -> String {
    let info = CandidateInfo {
        candies: candies.to_vec(),
        ..Default::default()
    };
    serialize_candidate_info(&info)
}

pub fn serialize_candidates(candies: &[CandText]) -> String {
    serialize_candidate_prefix(candies)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(v: &[&str]) -> Vec<CandText> {
        v.iter().map(|s| CandText { text: (*s).into() }).collect()
    }

    #[test]
    fn golden_three_candidates() {
        let got = serialize_candidate_info(&CandidateInfo {
            is_last_page: true,
            candies: texts(&["中", "口", "川"]),
            comments: texts(&["", "", ""]),
            labels: texts(&["1", "2", "3"]),
            ..Default::default()
        });
        assert_eq!(
            got,
            "22 serialization::archive 20 0 0 0 0 0 1 0 0 3 0 0 0 1 中 0 0 0 0 1 口 0 0 1 川 0 0 3 0 0  0 0 0  0 0 0  0 0 3 0 1 1 0 0 1 2 0 0 1 3 0 0"
        );
    }

    #[test]
    fn golden_single_candidate() {
        let got = serialize_candidate_info(&CandidateInfo {
            is_last_page: true,
            candies: texts(&["串"]),
            comments: texts(&[""]),
            labels: texts(&["1"]),
            ..Default::default()
        });
        assert_eq!(
            got,
            "22 serialization::archive 20 0 0 0 0 0 1 0 0 1 0 0 0 1 串 0 0 0 0 1 0 0  0 0 1 0 1 1 0 0"
        );
    }

    #[test]
    fn golden_two_candidates() {
        let got = serialize_candidate_info(&CandidateInfo {
            candies: texts(&["口占", "噪点"]),
            comments: texts(&["", ""]),
            labels: texts(&["1", "2"]),
            ..Default::default()
        });
        assert_eq!(
            got,
            "22 serialization::archive 20 0 0 0 0 0 0 0 0 2 0 0 0 2 口占 0 0 0 0 2 噪点 0 0 2 0 0  0 0 0  0 0 2 0 1 1 0 0 1 2 0 0"
        );
    }

    #[test]
    fn golden_num4() {
        let got = serialize_candidate_info(&CandidateInfo {
            is_last_page: true,
            candies: texts(&["壹", "壹元整", "一", "1"]),
            comments: texts(&["", "", "", ""]),
            labels: texts(&["1", "2", "3", "4"]),
            ..Default::default()
        });
        assert_eq!(
            got,
            "22 serialization::archive 20 0 0 0 0 0 1 0 0 4 0 0 0 1 壹 0 0 0 0 3 壹元整 0 0 1 一 0 0 1 1 0 0 4 0 0  0 0 0  0 0 0  0 0 0  0 0 4 0 1 1 0 0 1 2 0 0 1 3 0 0 1 4 0 0"
        );
    }

    #[test]
    fn utf16_length_for_sip_pua() {
        let got = serialize_candidate_info(&CandidateInfo {
            candies: texts(&["\u{F0125}"]),
            comments: texts(&[""]),
            labels: texts(&["1"]),
            ..Default::default()
        });
        assert!(got.contains("0 2 \u{F0125} 0 0"));
    }
}
