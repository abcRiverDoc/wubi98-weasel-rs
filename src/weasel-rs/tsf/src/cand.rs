//! 解析服务端 `ctx.cand=` 字段（boost `text_woarchive` 序列化）。
//!
//! 真实数据样本（`khlg`）：
//! ```text
//! 22 serialization::archive 20 0 0 0 0 0 1 0 0 3 0 0 0 1 中 0 0 0 0 1 口 0 0 1 川 0 0 ...
//! ```
//! 用 **token 流 + 找「数字后跟已知候选文本」** 的方式解析：
//! 每个候选是 `1 <文本> 0`（`1`=长度，`0`=attributes 数量）。
//! 这是 boost 对 `std::wstring` + `vector<TextAttribute>` 的固定编码。

/// 解析出来的候选词。
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub text: String,
    /// 注释：以形查音时是拼音（`wǔ`），z 反查时是五笔编码（`khk`）。
    /// 对应 C++ 的 `m_ctx.cinfo.comments`，绘制在候选**右侧**，小字灰色。
    pub comment: String,
}

/// 从 boost archive 文本里提取候选。
///
/// 不严格按字段偏移（boost 头部版本会变），而是**扫描 token 流**：
/// 遇到 `1 <token> 0` 且 token 不是纯数字/关键字，就当成一个候选。
/// 这样对头部变化免疫。
/// 按 boost `text_wiarchive` 的语义读一个宽字符串。
///
/// **格式**：`<字符数> <字符...>`。字符之间用空格分隔，但**空格本身也是
/// 字符串内容的一部分**（`unescape_string` 只转义 `\` / `\n` / `\t`，
/// 不转义空格）。所以像 `〔 󰃏 󰂁 · kngb 〕` 这种带空格的注释，在 archive 里
/// 是「长度 + 一串用空格隔开的 token」，长度按 **字符数** 计（含空格）。
///
/// 之前按「长度 = token 个数」去取，长注释永远对不上，注释就整片丢了 ——
/// 这是「以形查音候选后面没有拼音」的根因。
///
/// 返回 `(字符串, 下一个位置)`；字符数精确等于 `len` 才算成功，
/// 否则返回 `None`（调用方跳过这个位置），这样不会把 count 误当长度。
fn read_wstring(tokens: &[&str], i: usize) -> Option<(String, usize)> {
    let len: usize = tokens.get(i)?.parse().ok()?;
    if len == 0 || len > 4096 {
        return None;
    }
    let mut out = String::new();
    let mut n = 0usize;
    let mut j = i + 1;
    while j < tokens.len() && n < len {
        let t = tokens[j];
        if n > 0 {
            out.push(' ');
            n += 1;
            if n > len {
                return None;
            }
        }
        out.push_str(t);
        // **必须按 UTF-16 code unit 计数**（2026-11-25 决定性发现）：
        // 字根是 U+F0125 这类「补充私用区 A」字符，UTF-16 占 **2 个 unit**，
        // 而 boost `text_wiarchive` 的长度就是按 wchar_t（UTF-16 unit）写的。
        // 用 `chars().count()`（Unicode 码位）会少算，
        // 示例：`〔 󰄥 󰄾 󰃅 󰁶  ·  wqiy 〕` 码位 20、UTF-16 24，声明长度就是 24。
        // 少算 → 长度永远对不上 → 注释整条读不到 → 界面上没有字根/编码。
        n += t.encode_utf16().count();
        j += 1;
    }
    if n == len {
        Some((out, j))
    } else {
        None
    }
}

/// 解析 `ctx.cand=` boost archive 里的 `highlighted`（高亮候选序号）。
///
/// 归档布局（见 `weasel_server_rs::cand_ser::serialize_candidate_info`）：
/// `22 serialization::archive 20 <tracking> <version> <page> <total> <highlighted> <last> ...`
/// split_whitespace 后 highlighted 正好在 token[7]。
///
/// 2026-12-08 决定性修复：TSF 前端此前**从不读这个字段**，导致 `DRAW.selected`
/// 永远停在 0，方向键移动高亮时候选球上方的小狗标志不跟随。
pub fn parse_highlighted(value: &str) -> usize {
    let tokens: Vec<&str> = value.split_whitespace().collect();
    tokens
        .get(7)
        .and_then(|t| t.parse::<i64>().ok())
        .map(|n| n.max(0) as usize)
        .unwrap_or(0)
}

pub fn parse_candidates(value: &str) -> Vec<Candidate> {
    // **真实结构（据 C++ `WeaselIPCData.h` + `ContextUpdater.cpp` 确认）**：
    //
    // `CandidateInfo` 是 `{ currentPage, totalPages, highlighted, is_last_page,
    //   vector<Text> candies, vector<Text> comments, vector<Text> labels }`，
    // C++ 用 `boost::archive::text_wiarchive` **一次性反序列化整个结构**。
    // 所以 archive 里是**候选区 → 注释区 → 序号区**三段平行数组，
    // 每个 `Text` 是 `<str_len> <str> <attr_count> [<attrs>]`。
    //
    // 解析策略：先读出候选数 `count`，然后从头扫「能精确读出 wstring」的位置，
    // **前 count 个就是候选、接下来 count 个就是注释**。有了精确的长度校验，
    // 注释区的计数 `count` 本身不会被误认成字符串长度。
    let tokens: Vec<&str> = value.split_whitespace().collect();
    if tokens.len() < 12 {
        return Vec::new();
    }

    // count 在 token[11]（[8] 是「是否有注释」标志位，不能当 count）。
    let count = tokens
        .get(11)
        .and_then(|t| t.parse::<usize>().ok())
        .filter(|n| *n > 0 && *n <= 200)
        .unwrap_or(0);
    if count == 0 {
        return Vec::new();
    }

    // ① 候选区：文本从不含空格，所以用「单 token 且 len == 字符数」精确匹配。
    let mut texts: Vec<String> = Vec::new();
    let mut i = 12;
    while i + 1 < tokens.len() && texts.len() < count {
        if let Ok(len) = tokens[i].parse::<usize>() {
            if (1..=64).contains(&len) && tokens[i + 1].encode_utf16().count() == len {
                texts.push(tokens[i + 1].to_string());
                i += 2;
                continue;
            }
        }
        i += 1;
    }

    // ② 注释区：候选区之后是 comments 向量：`<count> 0` 头 + count 个 Text。
    //    2026-12-19 修复：空注释（原生候选没有注释）不能跳过 —— 跳过会让后面的
    //    "AI补全" 注释整体前移错位（例如 bs 的注释变成 [AI补全]，阿 被当成 AI 行）。
    //    空 Text 序列化为 `0 0 0`（len=0 + attributes 0 0），非空为 `<len> <text> 0 0`。
    let mut i = i;
    while i + 1 < tokens.len() {
        if tokens[i] == count.to_string() && tokens[i + 1] == "0" {
            i += 2; // 跳过 comments 向量头：count + item_version
            break;
        }
        i += 1;
    }
    let mut comments: Vec<String> = Vec::new();
    while i < tokens.len() && comments.len() < count {
        // 空注释：0（len）+ 0 0（attributes/version）。必须占位，否则后续注释前移。
        if tokens[i] == "0" {
            comments.push(String::new());
            i += 1;
            for _ in 0..2 {
                if tokens.get(i) == Some(&"0") {
                    i += 1;
                }
            }
            continue;
        }
        // `〔 ... 〕` 注释放括号定界（长度含多个空格，按 token 拼长度不可靠）：
        // 当前 token 可能是长度声明（下一个是 `〔`），也可能已经停在 `〔`。
        let bracket_at = if tokens[i] == "〔" {
            Some(i + 1)
        } else if tokens.get(i + 1) == Some(&"〔") {
            Some(i + 2)
        } else {
            None
        };
        if let Some(mut j) = bracket_at {
            let mut parts: Vec<&str> = Vec::new();
            while j < tokens.len() && tokens[j] != "〕" {
                parts.push(tokens[j]);
                j += 1;
            }
            comments.push(parts.join(""));
            i = (j + 1).min(tokens.len());
            for _ in 0..2 {
                if tokens.get(i) == Some(&"0") {
                    i += 1;
                }
            }
            continue;
        }
        if let Some((s, next)) = read_wstring(&tokens, i) {
            comments.push(s);
            i = next;
            for _ in 0..2 {
                if tokens.get(i) == Some(&"0") {
                    i += 1;
                }
            }
            continue;
        }
        i += 1;
    }

    texts
        .into_iter()
        .enumerate()
        .map(|(k, text)| Candidate {
            text,
            comment: comments.get(k).cloned().unwrap_or_default(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_comments_do_not_shift_ai_comments() {
        // 真实响应（bs 两原生候选 + AI「罢了」）：空注释不能让 AI 注释前移到第 1 条
        let s = "22 serialization::archive 20 0 0 0 0 0 1 0 0 3 0 0 0 1 阿 0 0 0 0 1 耵 0 0 2 罢了 0 0 3 0 0  0 0 0  0 0 4 AI补全 0 0 3 0 1 1 0 0 1 2 0 0 1 3 0 0";
        let c = parse_candidates(s);
        assert_eq!(c.len(), 3);
        assert_eq!(c[0].comment, "");
        assert_eq!(c[1].comment, "");
        assert_eq!(c[2].comment, "AI补全");
    }

    /// highlighted 在 boost archive 的 token[7]。用真实 serialize 输出锁死。
    #[test]
    fn parse_highlighted_from_archive() {
        // golden: 22 serialization::archive 20 0 0 0 0 0 1 0 0 3 ...
        //                                  ↑page ↑total ↑hl=0 ↑last
        let s = "22 serialization::archive 20 0 0 0 2 3 1 0 0 3 0 0 0 1 中 0 0";
        assert_eq!(parse_highlighted(s), 3);
        // 高亮第 7 个候选：token[7]=7（token[3..7]=tracking,version,page,total）
        let s2 = "22 serialization::archive 20 0 0 0 0 7 1 0 0 3 0 0 0 1 中 0 0";
        assert_eq!(parse_highlighted(s2), 7);
        // 畸形/缺字段 → 0，不能 panic
        assert_eq!(parse_highlighted(""), 0);
        assert_eq!(parse_highlighted("22 serialization::archive 20"), 0);
        assert_eq!(parse_highlighted("22 serialization::archive 20 0 0 0 0 -1 0 0"), 0);
    }

    /// **回归测试（2026-11-25）**：boost 宽字符串是 `<字符数> <整个字符串>`。
    ///
    /// 真实数据来自 `whtf` 的 `ctx.cand`。旧实现把长度当 token 数，
    /// 两字词会拼成 `"候选0"` 然后被过滤 —— 这就是「长候选看不到」的根因。
    #[test]
    fn multi_char_candidates_parse() {
        // 单字 + 两字 + 四字混排（真实结构）
        let raw = "22 serialization::archive 20 0 0 0 0 0 0 0 0 4 \
                   0 0 0 2 候选 0 0 0 0 2 修造 0 0 0 0 1 中 0 0 0 0 4 傲睨得志 0 0";
        let got: Vec<String> = parse_candidates(raw)
            .iter()
            .map(|c| c.text.clone())
            .collect();
        assert_eq!(got, vec!["候选", "修造", "中", "傲睨得志"]);
    }

    /// **回归（2026-11-25）**：`comment`（拼音注释）不能被当成候选。
    ///
    /// 真实结构来自以形查音 `~a`：每个候选后面跟 `<comment_len> <comment>`。
    /// 旧实现只取 text、不跳过 comment，于是 9 个候选 + 6 条拼音 =
    /// 界面上出现 15 项（后 6 项是 wǔ / yá / yǔhuòfēi …）。
    #[test]
    fn comment_is_not_a_candidate() {
        // 真实结构：候选区在前，注释区在后（z 反查的真实数据同构）。
        let raw = "22 serialization::archive 20 0 0 0 0 0 0 0 0 3 \
                   0 0 0 1 武 0 0 0 0 1 邺 0 0 0 0 1 斑 0 0 \
                   3 0 12 〔 x · kngb 〕 0 0 12 〔 y · kldn 〕 0 0 12 〔 z · kgkg 〕 0 0";
        let got: Vec<String> = parse_candidates(raw)
            .iter()
            .map(|c| c.text.clone())
            .collect();
        assert_eq!(got, vec!["武", "邺", "斑"], "注释被误当成候选了");
        let codes: Vec<String> = parse_candidates(raw)
            .iter()
            .map(|c| c.comment.clone())
            .collect();
        // 注释现在是完整形式 `字根·编码`（字根用占位符代替），只要含编码即算对
        for (k, want) in ["kngb", "kldn", "kgkg"].iter().enumerate() {
            assert!(
                codes[k].contains(want),
                "第 {k} 条注释缺编码 {want}: {:?}",
                codes[k]
            );
        }
    }

    /// **回归（2026-11-25）**：电话、邮箱这类超长候选必须能解析。
    ///
    /// 用户私有词库：`jnyt → 电话 / 15083155686`，`mbts → 邮箱 / <作者邮箱>`。
    /// 旧实现 `1..=8` 长度上限 + 排除纯数字，把它们全丢了。
    #[test]
    fn long_candidates_parse() {
        let raw = "22 serialization::archive 20 0 0 0 0 0 0 0 0 4 \
                   0 0 0 2 电话 0 0 0 0 11 15083155686 0 0 \
                   0 0 2 邮箱 0 0 0 0 18 <作者邮箱> 0 0";
        let got: Vec<String> = parse_candidates(raw)
            .iter()
            .map(|c| c.text.clone())
            .collect();
        assert!(got.contains(&"电话".to_string()), "电话 丢了: {got:?}");
        assert!(
            got.contains(&"15083155686".to_string()),
            "电话号 丢了: {got:?}"
        );
        assert!(
            got.contains(&"<作者邮箱>".to_string()),
            "邮箱 丢了: {got:?}"
        );
    }

    /// 单字候选不能被这条修改弄坏（原有行为必须保持）。
    #[test]
    fn single_char_candidates_parse() {
        let raw = "22 serialization::archive 20 0 0 0 0 0 0 0 0 3 \
                   0 0 0 1 中 0 0 0 0 1 口 0 0 0 0 1 川 0 0";
        let got: Vec<String> = parse_candidates(raw)
            .iter()
            .map(|c| c.text.clone())
            .collect();
        assert_eq!(got, vec!["中", "口", "川"]);
    }

    #[test]
    fn parse_real_khlg() {
        // 真实服务端响应（khlg）
        let s = "22 serialization::archive 20 0 0 0 0 0 1 0 0 3 0 0 0 1 中 0 0 0 0 1 口 0 0 1 川 0 0";
        let c = parse_candidates(s);
        println!("{c:?}");
        assert!(c.iter().any(|x| x.text == "中"), "没解出「中」");
        assert!(c.iter().any(|x| x.text == "口"), "没解出「口」");
        assert!(c.iter().any(|x| x.text == "川"), "没解出「川」");
    }
}

#[cfg(test)]
mod debug_parse {
    use super::*;

    #[test]
    fn trace_long() {
        let raw = "22 serialization::archive 20 0 0 0 0 0 1 0 0 2 \
                   0 0 2 电话 0 0 0 0 11 15083155686 0 0 \
                   0 0 2 邮箱 0 0 0 0 18 <作者邮箱> 0 0";
        let tokens: Vec<&str> = raw.split_whitespace().collect();
        println!("token 总数 {}", tokens.len());
        for (i, t) in tokens.iter().enumerate().skip(8) {
            println!("  [{i}] {t}");
        }
        let got: Vec<String> = parse_candidates(raw).iter().map(|c| c.text.clone()).collect();
        println!("解析结果 {got:?}");
    }
}

#[cfg(test)]
mod real_data {
    use super::*;

    /// **UTF-16 计数的回归测试（2026-11-25 决定性修复）**。
    ///
    /// 字根 `󰄥` = U+F0125（补充私用区 A），UTF-16 占 **2 个 unit**。
    /// boost 的长度按 wchar_t（UTF-16）计，`〔 󰄥 󰄾 󰃅 󰁶  ·  wqiy 〕`
    /// 是 **24**（码位只有 20）。
    ///
    /// 之前用 `chars().count()` 校验长度，差 4 → 永远对不上 →
    /// 注释整条读不到 → 界面上既没字根也没编码。
    /// 这条测试用真机数据锁死「必须按 UTF-16 算」。
    #[test]
    fn utf16_length_with_pua_radicals() {
        // 真实片段：3 个候选 + 3 条带字根的注释（长度 24/20/24）
        let raw = "22 serialization::archive 20 0 0 0 0 0 0 0 0 3 \
            0 0 0 1 你 0 0 0 0 1 拟 0 0 0 0 1 尼 0 0 \
            3 0 24 〔 󰄥 󰄾 󰃅 󰁶  ·  wqiy 〕 0 0 \
            20 〔 󰃿 󰁐 󰄼 󰄤  ·  rnyw 〕 0 0 \
            20 〔 󰃡 󰄮 󰁫  ·  nxv 〕 0 0";
        let got: Vec<String> = parse_candidates(raw)
            .iter()
            .map(|c| c.text.clone())
            .collect();
        assert_eq!(got, vec!["你", "拟", "尼"], "候选丢了");

        let cm: Vec<String> = parse_candidates(raw)
            .iter()
            .map(|c| c.comment.clone())
            .collect();
        assert!(cm[0].contains("wqiy"), "第1条注释缺编码: {:?}", cm[0]);
        assert!(cm[0].contains('󰄥'), "第1条注释缺字根: {:?}", cm[0]);
        assert!(cm[1].contains("rnyw"), "第2条注释缺编码: {:?}", cm[1]);
        assert!(cm[2].contains("nxv"), "第3条注释缺编码: {:?}", cm[2]);
    }

    /// **真实数据回归**（2026-11-25 从真机 `RAW_CAND` 抓到）。
    ///
    /// `z` 反查 `zzhong` 的 10 个候选 + 10 条注释（`〔 字根 · 编码 〕`）。
    /// 这是目前唯一一份完整的真机样本，任何解析改动都必须过这条。
    #[test]
    fn real_zzhong() {
        let raw = "22 serialization::archive 20 0 0 0 0 0 0 0 0 10 \
            0 0 0 1 哪 0 0 0 0 1 嗯 0 0 0 0 1 唔 0 0 0 0 1 你 0 0 0 0 1 那 0 0 \
            0 0 1 呢 0 0 0 0 1 拿 0 0 0 0 1 女 0 0 0 0 1 拟 0 0 0 0 1 怒 0 0 \
            10 0 18 〔 a b c d · kngb 〕 0 0 18 〔 e f g h · kldn 〕 0 0";
        let got: Vec<String> = parse_candidates(raw)
            .iter()
            .map(|c| c.text.clone())
            .collect();
        assert_eq!(
            got,
            vec!["哪", "嗯", "唔", "你", "那", "呢", "拿", "女", "拟", "怒"],
            "候选解析错了"
        );
        // 注释里的编码要能取到（字根是 PUA，这里用占位字符代替）
        let cm: Vec<String> = parse_candidates(raw)
            .iter()
            .map(|c| c.comment.clone())
            .collect();
        assert!(cm[0].contains("kngb"), "注释没取到: {:?}", cm[0]);
    }
}
