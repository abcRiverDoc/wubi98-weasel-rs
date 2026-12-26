//! 零延迟本地联想（快通道）。2026-12-25 fix48。
//!
//! 借鉴 jackaltong/offline-Input-Method-Editor（MiniIME 1.62.0）的
//! 「条件 PMI 下一词联想 + `next_phrases.tsv`（791 触发词 / 3805 映射）」机制：
//! 在大模型（Qwen4，实测 1.8~2.9s）返回前，用**确定性、零 I/O、零模型调用**的
//! 本地联想立即填满候选行，掩盖慢通道延迟；模型结果到达后由 `AiRuntime` 覆盖。
//!
//! 只学机制不抄代码：本项目没有 Android 词库 / PosLm / bigram.bgq，
//! 因此用一张内置的「触发词 → 下一短语」小表 + 时间/节日上下文 + 当前候选锚，
//! 配合 `dedup_against_history` 复述裁剪，实现同类「零延迟下一词联想」。
//! 输出永远是**可独立上屏的完整中文短语**（2~12 汉字），不含标点、编号或评语。

use crate::ai_complete::{dedup_against_history, is_fragment_tail};

/// 触发词（已上屏前文尾部，或当前候选锚）→ 紧接其后的全新内容。
/// 表项按触发词长度大致降序，运行时取**最长匹配**；短语不得含触发词本身。
/// 每条 ≤12 汉字，且不包含 AI 会写的编号/引号/解释性文字。
const NEXT_PHRASES: &[(&str, &[&str])] = &[
    ("圣诞节", &["节日快乐", "晚上真热闹", "记得吃苹果"]),
    ("平安夜", &["记得吃苹果", "街上人好多", "早点回家"]),
    ("新年", &["万事如意", "有个好开头", "再立个目标"]),
    ("春节", &["回家看看", "热闹起来了", "好好歇几天"]),
    ("生日", &["快乐呀", "许个愿吧", "一起吃个饭"]),
    ("周末", &["好好休息一下", "去走走吧", "再补个觉"]),
    ("放假", &["终于可以歇歇", "去哪里玩", "把作业带上"]),
    ("考试", &["加油别紧张", "先复习一遍", "仔细看清题目"]),
    ("作业", &["写完了吗", "先放一放", "记得交上去"]),
    ("题目", &["再做一遍", "看清条件", "其实不难"]),
    ("物理", &["公式要记牢", "画个受力图", "这题有意思"]),
    ("数学", &["再验算一下", "换个思路", "步骤写清楚"]),
    ("老师", &["说过这件事", "讲得很清楚", "帮我看看"]),
    ("同学", &["一起讨论下", "也都这么说", "刚好在旁边"]),
    ("学生", &["都挺认真", "先自己想想", "可以多问"]),
    ("天气", &["真不错", "有点冷", "挺适合出门"]),
    ("今天", &["天气真不错", "有什么安排", "就先到这儿"]),
    ("明天", &["再说吧", "记得带伞", "应该会晴"]),
    ("昨天", &["已经说过了", "没来得及", "还挺热闹"]),
    ("现在", &["还来得及", "先别急", "就出发吧"]),
    ("上午", &["刚开完会", "阳光正好", "先把这事办了"]),
    ("下午", &["有空再聊", "去趟实验室", "记得喝水"]),
    ("晚上", &["早点休息", "一起吃个饭", "灯还亮着"]),
    ("最近", &["挺忙的", "状态不错", "一直在忙这个"]),
    ("已经", &["准备好了", "发过去了", "不用再等"]),
    ("正在", &["处理这件事", "往这边赶", "等结果出来"]),
    ("准备", &["明天就出发", "先列个清单", "差不多好了"]),
    ("开始", &["先做第一步", "慢慢来", "别着急"]),
    ("结束", &["可以收工了", "总结一下", "终于轻松了"]),
    ("问题", &["出在这儿", "其实好解决", "再查一遍"]),
    ("方法", &["试过挺管用", "可以换一种", "讲得很清楚"]),
    ("结果", &["比预期好", "出来了", "还要再核对"]),
    ("数据", &["先备份一份", "看起来正常", "再跑一遍"]),
    ("文件", &["已经发过去了", "记得保存", "放在桌面"]),
    ("项目", &["进度还行", "下周再议", "先收个尾"]),
    ("代码", &["跑通了", "再改一处", "记得提交"]),
    ("程序", &["已经能跑了", "还有个小问题", "别急着关"]),
    ("会议", &["改到下午了", "记个要点", "马上开始"]),
    ("报告", &["今晚交上去", "再改一版", "写完发我"]),
    ("时间", &["还来得及", "过得真快", "再等一会儿"]),
    ("地方", &["挺好找的", "就在附近", "下次再去"]),
    ("路上", &["注意安全", "有点堵车", "慢慢开"]),
    ("回家", &["先洗个澡", "路上小心", "记得带钥匙"]),
    ("吃饭", &["一起吧", "别太晚", "先垫一口"]),
    ("睡觉", &["别熬太晚", "早点休息", "手机放远点"]),
    ("工作", &["慢慢来", "今天先到这儿", "别太拼命"]),
    ("学习", &["讲究方法", "一点一点来", "别只顾刷题"]),
    ("谢谢", &["不客气", "应该的", "别客气"]),
    ("你好", &["好久不见", "最近怎么样", "有事吗"]),
    ("恭喜", &["实至名归", "太好了", "替你高兴"]),
    ("加油", &["就快到了", "别放弃", "再坚持一下"]),
    ("辛苦", &["早点休息", "不辛苦", "多亏有你"]),
    ("抱歉", &["没关系", "不用在意", "没事的"]),
    ("其实", &["没那么难", "可以再试试", "我也不知道"]),
    ("觉得", &["还挺合适", "可以再想想", "有点道理"]),
    ("希望", &["一切顺利", "来得及", "别出岔子"]),
    ("如果", &["那就再等等", "先按这个来", "也没关系"]),
    ("因为", &["所以慢了点", "才拖到现在", "要重新排"]),
    ("所以", &["先这样吧", "还得再看看", "不用急"]),
    ("不过", &["也说得通", "先不急", "还有别的办法"]),
    ("但是", &["还是值得试试", "别急着下结论", "先记下来"]),
    ("然后", &["再检查一下", "就差不多了", "就可以收工"]),
    ("一起", &["去看看吧", "把这事定了", "别落下谁"]),
    ("可以", &["先试一试", "慢慢来", "不用勉强"]),
    ("应该", &["差不多了", "再确认一下", "问题不大"]),
    ("需要", &["我来处理", "先列出来", "随时说"]),
    ("记得", &["带上钥匙", "早点休息", "别忘这事"]),
    ("注意", &["别着凉", "脚下看路", "保护好眼睛"]),
    ("听说", &["是真的吗", "还没确认", "挺有意思"]),
    ("好久", &["不见了", "没联系了", "终于又见到"]),
    ("终于", &["可以歇会儿", "弄明白了", "等到这一步"]),
];

/// 节日/时间上下文（来自 `build_time_context()`，形如「时间：12月25日 周五 深夜，今天是圣诞节（仅参考）」）
/// → 一条额外的即时续写。与表项互不冲突，`build_instant_completions` 会去重。
fn festival_phrase(time_ctx: &str) -> Option<&'static str> {
    let pairs: &[(&str, &str)] = &[
        ("今天是圣诞节", "圣诞快乐"),
        ("今天是平安夜", "平安夜快乐"),
        ("今天是元旦", "新年新气象"),
        ("今天是春节", "新春大吉"),
        ("今天是国庆节", "节日快乐"),
        ("今天是元宵节", "记得吃汤圆"),
        ("今天是中秋节", "记得吃月饼"),
        ("今天是教师节", "老师辛苦了"),
    ];
    pairs
        .iter()
        .find(|(k, _)| time_ctx.contains(k))
        .map(|(_, v)| *v)
}

/// 纯中文字符数。
fn cjk_len(s: &str) -> usize {
    s.chars()
        .filter(|c| ('\u{4e00}'..='\u{9fff}').contains(c))
        .count()
}

/// 是否可作为「可独立上屏的中文短语」：只含汉字/常用标点，2~12 汉字，不以标点收尾。
fn clean_phrase(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let mut out = String::new();
    for ch in t.chars() {
        let ok = ('\u{4e00}'..='\u{9fff}').contains(&ch)
            || ch.is_ascii_alphanumeric()
            || matches!(ch, '，' | '。' | '！' | '？' | '、');
        if !ok {
            return None;
        }
        out.push(ch);
    }
    let n = cjk_len(&out);
    if !(3..=12).contains(&n) {
        return None;
    }
    // 不独立成词的碎片/断句尾巴：续写被截断，直接弃掉（借鉴 MiniIME 词库碎片净化）。
    // 白名单与慢通道 refine_completions 共用 ai_complete::is_fragment_tail。
    if is_fragment_tail(&out) {
        return None;
    }
    Some(out)
}

/// 最长触发词匹配（history 尾部优先，其次当前候选锚）。
fn longest_trigger(text: &str) -> Option<(&'static str, &'static [&'static str])> {
    NEXT_PHRASES
        .iter()
        .filter(|(k, _)| text.ends_with(k))
        .max_by_key(|(k, _)| k.chars().count())
        .copied()
}

/// 构造零延迟联想候选（最多 3 条，互不重复，均为完整可上屏短语）。
///
/// * `history`：已上屏前文（尾部触发词 → 输出不含触发词的「下一短语」）
/// * `top`：当前前 3 个原生候选；前文无匹配时，用首个 ≥2 汉字候选作锚，
///   输出「锚词 + 下一短语」（锚词尚未上屏，必须保留）
/// * `time_ctx`：日期/节日软上下文，追加一条对应续写
pub fn build_instant_completions(
    history: &str,
    top: &[String],
    time_ctx: &str,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let push = |s: String, out: &mut Vec<String>| {
        let Some(t) = clean_phrase(&s) else { return };
        // 复述前文裁剪（dedup_against_history 只裁重叠前缀，这里再挡一次整体复述）。
        if history.chars().count() >= 3 {
            let tail: String = history.chars().rev().take(8).collect::<Vec<_>>().into_iter().rev().collect();
            if tail.contains(&t) {
                return;
            }
        }
        let Some(t) = dedup_against_history(&t, history) else { return };
        // 裁掉重叠前缀后可能只剩 1~2 字碎片，必须重新过一遍白名单。
        let Some(t) = clean_phrase(&t) else { return };
        if top.iter().any(|c| c == &t) {
            return;
        }
        if !out.iter().any(|x| x == &t) {
            out.push(t);
        }
    };

    // ① 已上屏前文尾部：触发词已在屏幕上，续写不得含触发词。
    if let Some((_, phrases)) = longest_trigger(history.trim()) {
        for p in phrases {
            if out.len() >= 3 {
                break;
            }
            push((*p).to_string(), &mut out);
        }
    }

    // ② 当前候选锚：候选还没上屏，输出「锚词 + 下一短语」。
    // 锚词只需 2~6 个纯汉字（clean_phrase 要求 >=3 汉字是给**输出短语**用的，
    // 不能拿来筛候选锚，否则「天气」这类二字词永远走不到快通道）。
    if out.is_empty() {
        let anchor_ok = |s: &str| {
            (2..=6).contains(&cjk_len(s))
                && s.chars()
                    .all(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
        };
        if let Some(anchor) = top.iter().find(|c| anchor_ok(c)) {
            if let Some((_, phrases)) = longest_trigger(anchor) {
                for p in phrases {
                    if out.len() >= 3 {
                        break;
                    }
                    push(format!("{anchor}{p}"), &mut out);
                }
            }
        }
    }

    // ③ 节日/时间软上下文：一条短促的节日问候，不强行套用（与表项去重）。
    if out.len() < 3 {
        if let Some(p) = festival_phrase(time_ctx) {
            push(p.to_string(), &mut out);
        }
    }
    out.truncate(3);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_trigger_returns_next_phrase_without_repeating_trigger() {
        let v = build_instant_completions("我们今天", &[], "");
        assert!(!v.is_empty(), "{v:?}");
        assert!(v.iter().all(|t| !t.contains("今天")), "{v:?}");
        assert!(v.len() <= 3);
        assert!(v.iter().all(|t| cjk_len(t) >= 3 && cjk_len(t) <= 12), "{v:?}");
    }

    #[test]
    fn candidate_anchor_keeps_anchor_in_output() {
        let top = vec!["天气".to_string()];
        let v = build_instant_completions("", &top, "");
        assert!(!v.is_empty(), "{v:?}");
        assert!(v.iter().all(|t| t.starts_with("天气")), "{v:?}");
        assert!(v.iter().all(|t| *t != "天气"), "不得复述候选本身: {v:?}");
    }

    #[test]
    fn festival_context_adds_greeting() {
        let v = build_instant_completions(
            "",
            &[],
            "时间：12月25日 周五 深夜，今天是圣诞节（仅参考）",
        );
        assert_eq!(v, vec!["圣诞快乐".to_string()], "{v:?}");
    }

    #[test]
    fn no_trigger_returns_empty() {
        assert!(build_instant_completions("", &[], "").is_empty());
        assert!(build_instant_completions("随便打几个字", &["大".to_string()], "").is_empty());
    }

    #[test]
    fn fragments_and_verbose_phrases_are_rejected() {
        assert!(clean_phrase("挺好的").is_none());
        assert!(clean_phrase("这是一段超过十二个汉字的很长的续写内容肯定不行").is_none());
        assert!(clean_phrase("天气真不错").is_some());
        assert!(clean_phrase("别带编号1. 和引号“").is_none());
    }

    #[test]
    fn outputs_are_distinct_and_history_echo_is_stripped() {
        let v = build_instant_completions("我们今天", &["今天".to_string()], "");
        assert!(v.iter().all(|t| t != "今天"), "{v:?}");
        let mut sorted = v.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), v.len(), "不得出现重复行: {v:?}");
    }
}
