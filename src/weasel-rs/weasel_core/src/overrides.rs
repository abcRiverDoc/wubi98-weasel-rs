//! 候选覆盖引擎（迁自 `src/weasel/RimeWithWeasel/OverrideEngine.cpp`）。
//!
//! # 它解决什么问题
//!
//! 删除 / 调序**不碰 yaml、不触发重新编译**：只在服务端生成候选列表时，
//! 在这一层过滤与重排，并产出「显示序号 → RIME 原始序号」的映射。
//! 选词 / 高亮时按映射翻译回去，保证「按数字键提交的，就是你屏幕上看到的那个」。
//!
//! # 与 C++ 的逐条对应
//!
//! | C++ | 这里 |
//! |---|---|
//! | `std::unordered_set<std::string> deleted` | `HashSet<&str>` |
//! | `std::unordered_map<..> weight / pinned` | `HashMap<&str, i32>` |
//! | `std::stable_sort` | `slice::sort_by`（同为稳定排序） |
//! | `res.remap[显示序号] = rime_index` | 同名字段 |
//!
//! 顺序与分支完全按 C++ 原样保留（过滤 → 调序 → 钉位 → 追加新增词 → 生成映射），
//! 因为这几步之间存在明确依赖：先过滤再排序（否则权重表里可能有已删词的条目）、
//! 钉位必须在排序之后（钉的是「最终显示位置」）。
//!
//! # 三条不能动的铁律
//!
//! 1. **绝不挪动 RIME 当前高亮的那条。** 空格提交的是 RIME 自己的高亮项，
//!    而高亮只能在 handle_key 里通过 API 改。渲染层一旦把它挪走，屏幕上高亮 A、
//!    空格却上屏 B，用户会认为输入法坏了。宁可放弃这次钉位。
//! 2. **虚拟候选（新增词）的 `rime_index` 必须是 -1。** 它不存在于 RIME 里，
//!    选中时由服务端直接把文本提交给前端，不能走 RIME 的候选机制。
//! 3. **`remap` 为空表示「无覆盖，按恒等处理」。** 调用方据此走零开销快路径。

use std::collections::{HashMap, HashSet};

/// 覆盖动作 re-export 自 `override_db`（fix31：同一个 crate 里不再有两份
/// 同义枚举，避免 `session.rs` 每键手工做 Action 转换）。
pub use crate::override_db::Action;

impl Action {
    pub fn from_i32(v: i32) -> Option<Action> {
        match v {
            0 => Some(Action::Delete),
            1 => Some(Action::Reorder),
            2 => Some(Action::Add),
            3 => Some(Action::Pin),
            _ => None,
        }
    }
}

/// 数据库里的一条覆盖记录（只带引擎需要的字段；`schema_id`/`ts` 由 DB 层管）。
#[derive(Debug, Clone)]
pub struct Record {
    pub text: String,
    pub code: String,
    pub action: Action,
    pub weight: i32,
}

/// 当前页里 RIME 给出的一条候选，带它在 RIME 菜单里的原始序号。
#[derive(Debug, Clone)]
pub struct CandView {
    pub text: String,
    pub rime_index: i32,
}

#[derive(Debug, Clone, Default)]
pub struct ApplyResult {
    /// 重排 / 过滤后的显示顺序。
    pub ordered: Vec<CandView>,
    /// `remap[显示序号] = RIME 原始序号`；空 = 无覆盖，按恒等处理。
    pub remap: Vec<i32>,
    /// 高亮候选在新显示顺序里的序号（被删则 -1）。
    pub highlighted: i32,
}

/// 把覆盖记录套用到当前页候选上。
///
/// * `page` —— 当前页候选（已是 RIME 顺序）
/// * `recs` —— 该方案的覆盖记录（删 / 调序 / 钉位 / 新增）
/// * `highlighted_rime_index` —— RIME 报上来的高亮序号
/// * `code` —— 当前编码；非空时把 `Action::Add` 且编码匹配的词追加到最前
pub fn apply_overrides(
    page: &[CandView],
    recs: &[Record],
    highlighted_rime_index: i32,
    code: &str,
) -> ApplyResult {
    let mut res = ApplyResult {
        highlighted: highlighted_rime_index,
        ..Default::default()
    };

    // 没有覆盖记录：原样返回，remap 留空（调用方走恒等快路径，零开销）。
    if recs.is_empty() {
        res.ordered = page.to_vec();
        return res;
    }

    // 按 text 维度收拢覆盖意图：删除 = 集合；调序 = 权重表（同 text 取最后一条，
    // 与 C++ 的 `weight[r.text] = r.weight` 覆盖语义一致）；
    // 固定位次 = 目标位置表。
    // fix49：删除记录带 code，只过滤**当前编码**下被删的同文本候选。
    // 旧实现按 text 全局过滤，候选页混着不同来源/编码时会出现
    // 「删一个、几行一起没」；空 code 视为历史全编码记录，保持通配。
    let mut deleted: HashSet<(&str, &str)> = HashSet::new();
    let mut weight: HashMap<&str, i32> = HashMap::new();
    let mut pinned: HashMap<&str, i32> = HashMap::new();
    for r in recs {
        match r.action {
            Action::Delete => {
                deleted.insert((r.text.as_str(), r.code.as_str()));
            }
            Action::Reorder => {
                weight.insert(r.text.as_str(), r.weight);
            }
            Action::Pin => {
                if r.weight > 0 {
                    pinned.insert(r.text.as_str(), r.weight);
                }
            }
            Action::Add => {}
        }
    }
    // 同一条词既有「调序」又有「固定位次」时，人工调序优先 —— 用户刚亲手把它
    // 顶到第一位，就别再被 AI 的第 5 位规则拽回去。
    pinned.retain(|text, _| !weight.contains_key(text));

    // 1) 过滤被删候选（同编码才生效；空 code = 全编码通配）
    let is_deleted = |text: &str| {
        deleted
            .iter()
            .any(|&(t, c)| t == text && (c.is_empty() || c == code))
    };
    let mut kept: Vec<CandView> = page
        .iter()
        .filter(|c| !is_deleted(c.text.as_str()))
        .cloned()
        .collect();

    // 2) 稳定排序：权重降序；权重相同保持原始（rime）顺序。
    //    调序时写入的权重是「越大越靠前」，与 C++ 一致。
    kept.sort_by(|a, b| {
        let wa = *weight.get(a.text.as_str()).unwrap_or(&0);
        let wb = *weight.get(b.text.as_str()).unwrap_or(&0);
        if wa != wb {
            wb.cmp(&wa) // 降序
        } else {
            a.rime_index.cmp(&b.rime_index)
        }
    });

    // 3) 固定位次：按目标位置升序落位（先占位者先坐，后来的顺延）。
    if !pinned.is_empty() {
        // 这里 clone 文本而不是借 &str：下面要对 kept 做 remove/insert，
        // 若继续借用 kept 里的字符串会与可变借用冲突（编译期就拦住）。
        let mut wanted: Vec<(i32, String)> = Vec::with_capacity(pinned.len());
        for c in &kept {
            if let Some(&pos) = pinned.get(c.text.as_str()) {
                wanted.push((pos, c.text.clone()));
            }
        }
        wanted.sort_by(|a, b| a.0.cmp(&b.0));

        for (pos, text) in wanted {
            let Some(from) = kept.iter().position(|c| c.text == text) else {
                // 不在本页（比如候选太多被挤到后面）就跳过，绝不凭空造候选 ——
                // 凭空造出来的项没法通过 RIME 提交。
                continue;
            };
            // 铁律 1：绝不挪动 RIME 当前高亮的那条。
            if kept[from].rime_index == highlighted_rime_index {
                continue;
            }
            let to = if pos > 0 {
                let t = (pos - 1) as usize;
                t.min(kept.len().saturating_sub(1))
            } else {
                0
            };
            if from == to {
                continue;
            }
            let v = kept.remove(from);
            kept.insert(to, v);
        }
    }

    // 4) 追加「新增词」（Action::Add）：不在码表里，只能由渲染层凭空显示，
    //    所以 rime_index 标 -1（铁律 2）。
    //
    //    2026-12-06 修复（fifd 调序 / 加词后删除再调序失效）：
    //    旧实现把新增词无条件插到第一位，无论 Reorder 权重多大都压不过它——
    //    fifd 下用户加的词「赵洪运明天来不」永远第一，Ctrl+2 把「老少无欺」
    //    顶到第一虽写入了权重（实测 +1000），屏幕上却毫无变化，用户认定
    //    「调序失效」。C++ 原版 OverrideEngine.cpp 同构，一并修。
    //
    //    现在改为按权重分派：被 Ctrl+数字 调过序的词（时间戳级大权重）排在
    //    新增词之前；未调序的新增词仍排在所有未调序码表候选之前，
    //    保持「加完立刻空格上屏」的体验。
    if !code.is_empty() {
        let mut present: HashSet<String> = kept.iter().map(|c| c.text.clone()).collect();
        let mut adds: Vec<CandView> = Vec::new();
        for r in recs {
            if r.action != Action::Add || r.code != code {
                continue;
            }
            if is_deleted(r.text.as_str()) {
                continue;
            }
            // 码表里已有同名词就不重复显示（insert 返回 false 表示已存在）。
            if !present.insert(r.text.clone()) {
                continue;
            }
            adds.push(CandView {
                text: r.text.clone(),
                rime_index: -1,
            });
        }

        if !adds.is_empty() {
            // kept 已在第 2 步按权重降序排好：有 Reorder 记录的在前，其余在后。
            // boundary 就是这两组的分界；新增词按「是否也被调过序」分派到两侧。
            let boundary = kept
                .iter()
                .position(|c| !weight.contains_key(c.text.as_str()))
                .unwrap_or(kept.len());
            let mut head: Vec<CandView> = kept[..boundary].to_vec();
            let tail: Vec<CandView> = kept[boundary..].to_vec();
            let mut adds_normal: Vec<CandView> = Vec::with_capacity(adds.len());
            for v in adds {
                if let Some(&wv) = weight.get(v.text.as_str()) {
                    // 新增词本身也被调过序：按权重降序插入头部（稳定插入，
                    // 同权重时排在其后，与第 2 步 stable 语义一致）。
                    let at = head
                        .iter()
                        .position(|c| {
                            weight
                                .get(c.text.as_str())
                                .map_or(true, |&cw| cw < wv)
                        })
                        .unwrap_or(head.len());
                    head.insert(at, v);
                } else {
                    // 普通新增词：保持 recs 顺序，统一放到尾部组的最前面。
                    adds_normal.push(v);
                }
            }
            let mut merged = head;
            merged.extend(adds_normal);
            merged.extend(tail);
            kept = merged;
        }
    }

    // 5) 生成 remap 与高亮
    res.remap = kept.iter().map(|c| c.rime_index).collect();
    res.highlighted = -1;
    for (i, c) in kept.iter().enumerate() {
        if c.rime_index == highlighted_rime_index {
            res.highlighted = i as i32;
            break;
        }
    }
    res.ordered = kept;
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(text: &str, idx: i32) -> CandView {
        CandView {
            text: text.to_string(),
            rime_index: idx,
        }
    }

    fn page() -> Vec<CandView> {
        vec![cand("甲", 0), cand("乙", 1), cand("丙", 2)]
    }

    fn rec(text: &str, action: Action, weight: i32, code: &str) -> Record {
        Record {
            text: text.to_string(),
            code: code.to_string(),
            action,
            weight,
        }
    }

    #[test]
    fn no_records_returns_page_untouched_and_empty_remap() {
        let r = apply_overrides(&page(), &[], 1, "");
        assert_eq!(r.ordered.len(), 3);
        assert!(r.remap.is_empty(), "无覆盖时 remap 必须为空（恒等快路径）");
        assert_eq!(r.highlighted, 1);
    }

    #[test]
    fn delete_filters_and_rebuilds_remap() {
        let recs = [rec("乙", Action::Delete, 0, "")];
        let r = apply_overrides(&page(), &recs, 0, "");
        assert_eq!(
            r.ordered.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            vec!["甲", "丙"]
        );
        assert_eq!(r.remap, vec![0, 2], "remap 要跳过被删的 RIME 序号 1");
        assert_eq!(r.highlighted, 0);
    }

    #[test]
    fn reorder_puts_heavier_first_but_keeps_original_order_when_equal() {
        let recs = [
            rec("丙", Action::Reorder, 100, ""),
            rec("甲", Action::Reorder, 50, ""),
        ];
        let r = apply_overrides(&page(), &recs, 0, "");
        assert_eq!(
            r.ordered.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            vec!["丙", "甲", "乙"],
            "权重大的在前；乙无权重按原序垫底"
        );
        assert_eq!(r.remap, vec![2, 0, 1]);
    }

    #[test]
    fn pin_moves_to_target_position() {
        // 把「丙」钉到第 1 位
        let recs = [rec("丙", Action::Pin, 1, "")];
        let r = apply_overrides(&page(), &recs, 0, "");
        assert_eq!(
            r.ordered.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            vec!["丙", "甲", "乙"]
        );
        assert_eq!(r.remap, vec![2, 0, 1]);
    }

    #[test]
    fn pin_never_moves_the_rime_highlighted_candidate() {
        // 高亮的是「丙」（rime_index=2），即使有 Pin 记录也不许挪 ——
        // 否则空格提交的和屏幕高亮的就不是同一个了。
        let recs = [rec("丙", Action::Pin, 1, "")];
        let r = apply_overrides(&page(), &recs, 2, "");
        assert_eq!(
            r.ordered.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            vec!["甲", "乙", "丙"],
            "高亮项必须原地不动"
        );
        assert_eq!(r.highlighted, 2);
    }

    #[test]
    fn manual_reorder_wins_over_ai_pin() {
        // 同一条词同时有 Reorder 和 Pin：人工调序优先，Pin 被丢弃。
        let recs = [
            rec("丙", Action::Pin, 1, ""),
            rec("丙", Action::Reorder, 10, ""),
        ];
        let r = apply_overrides(&page(), &recs, 0, "");
        assert_eq!(
            r.ordered.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            vec!["丙", "甲", "乙"],
            "按 Reorder 排到第一，而不是被 Pin 的行为干扰"
        );
    }

    #[test]
    fn add_appends_virtual_candidate_with_minus_one_index() {
        let recs = [rec("新词", Action::Add, 0, "abc")];
        let r = apply_overrides(&page(), &recs, 0, "abc");
        assert_eq!(r.ordered[0].text, "新词", "新增词默认放第一位");
        assert_eq!(r.ordered[0].rime_index, -1, "虚拟候选必须是 -1");
        assert_eq!(r.remap[0], -1);
        assert_eq!(r.highlighted, 1, "原高亮的甲被挤到第 2 位");
    }

    #[test]
    fn add_ignored_when_code_mismatch() {
        let recs = [rec("新词", Action::Add, 0, "abc")];
        let r = apply_overrides(&page(), &recs, 0, "xyz");
        assert_eq!(r.ordered.len(), 3, "编码不匹配不该追加");
    }

    #[test]
    fn add_ignored_when_word_already_present() {
        let recs = [rec("甲", Action::Add, 0, "abc")];
        let r = apply_overrides(&page(), &recs, 0, "abc");
        assert_eq!(r.ordered.len(), 3, "码表已有同名词，不重复显示");
    }

    #[test]
    fn add_skipped_when_deleted() {
        let recs = [
            rec("新词", Action::Add, 0, "abc"),
            rec("新词", Action::Delete, 0, ""),
        ];
        let r = apply_overrides(&page(), &recs, 0, "abc");
        assert_eq!(r.ordered.len(), 3, "被删的词即使有 Add 记录也不显示");
    }

    #[test]
    fn reordered_add_goes_before_normal_add() {
        let recs = [
            rec("新一", Action::Add, 0, "abc"),
            rec("新二", Action::Add, 0, "abc"),
            rec("新二", Action::Reorder, 99, ""),
        ];
        let r = apply_overrides(&page(), &recs, 0, "abc");
        assert_eq!(r.ordered[0].text, "新二", "被调过序的新增词排最前");
        assert_eq!(r.ordered[1].text, "新一");
    }

    #[test]
    fn added_word_does_not_beat_higher_weight_reorder() {
        // fifd 回归：用户加的词（Add w=100）不能再无条件顶到第一位，
        // 被 Ctrl+2 调过序的候选（w=9999）必须排在它前面。
        let recs = [
            rec("新词", Action::Add, 100, "abc"),
            rec("甲", Action::Reorder, 9999, ""),
        ];
        let r = apply_overrides(&page(), &recs, 0, "abc");
        assert_eq!(
            r.ordered.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            vec!["甲", "新词", "乙", "丙"],
            "调序权重高于新增词时，调序词必须在前"
        );
    }

    #[test]
    fn add_then_delete_then_reorder_keeps_reorder_effective() {
        // 加词 → 删除该词 → 再调序别的候选，调序仍须生效（删除只影响被删词）。
        let recs = [
            rec("新词", Action::Add, 100, "abc"),
            rec("新词", Action::Delete, 0, ""),
            rec("丙", Action::Reorder, 9999, ""),
        ];
        let r = apply_overrides(&page(), &recs, 0, "abc");
        assert_eq!(
            r.ordered.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            vec!["丙", "甲", "乙"],
            "被删的新增词不显示，其余候选按调序权重排"
        );
    }

    #[test]
    fn added_word_still_first_without_reorder() {
        // 保住体验：只有新增词、没有调序时，新增词仍在第一位（加完直接空格上屏）。
        let recs = [rec("新词", Action::Add, 0, "abc")];
        let r = apply_overrides(&page(), &recs, 0, "abc");
        assert_eq!(r.ordered[0].text, "新词");
    }

    #[test]
    fn added_word_survives_reorder_to_top() {
        // 1.0.0 回归：加词(fifd) → 对这条虚拟候选 Ctrl+1 置顶。
        // 修复前 Reorder 与 Add 同主键，Add 被覆盖 → 词从候选页消失。
        // 修复后两条记录共存：Add 仍注入虚拟候选，Reorder 把它排到第一位，
        // 且 rime_index 保持 -1（空格由服务端直接提交虚拟文本）。
        let word = "新词";
        let recs = [
            rec(word, Action::Add, 7, "fifd"),
            rec(word, Action::Reorder, 9007, "\u{0001}reorder|fifd"),
        ];
        let r = apply_overrides(&page(), &recs, 0, "fifd");
        assert_eq!(r.ordered[0].text, word, "加的词必须还在");
        assert_eq!(r.ordered[0].rime_index, -1, "仍是虚拟候选");
        assert_eq!(r.remap[0], -1);
        assert_eq!(r.ordered.len(), 4);
    }

    #[test]
    fn empty_page_is_safe() {
        let r = apply_overrides(&[], &[rec("甲", Action::Delete, 0, "")], 0, "");
        assert!(r.ordered.is_empty());
        assert_eq!(r.highlighted, -1);
    }

    // ---- fix49：Delete 按编码生效，杜绝跨编码/跨来源连带删除 ----

    #[test]
    fn delete_only_applies_to_matching_code() {
        // 在 dddd 下删了「甲」，换到别的编码时「甲」必须还在。
        let recs = [rec("甲", Action::Delete, 0, "dddd")];
        let other = apply_overrides(&page(), &recs, 0, "wm");
        assert_eq!(other.ordered.len(), 3, "别的编码不该被连带删掉");
        assert_eq!(other.ordered[0].text, "甲");
        let same = apply_overrides(&page(), &recs, 0, "dddd");
        assert_eq!(same.ordered.len(), 2, "当前编码必须删掉");
        assert_eq!(same.ordered[0].text, "乙");
    }

    #[test]
    fn empty_delete_code_is_global_wildcard() {
        // 历史记录 code 为空，保持 C++ 同源的全编码语义。
        let recs = [rec("甲", Action::Delete, 0, "")];
        assert_eq!(apply_overrides(&page(), &recs, 0, "xyz").ordered.len(), 2);
    }

    #[test]
    fn delete_skips_add_only_for_its_own_code() {
        let recs = [
            rec("新词", Action::Add, 0, "abc"),
            rec("新词", Action::Delete, 0, "xyz"),
        ];
        let r = apply_overrides(&page(), &recs, 0, "abc");
        assert_eq!(r.ordered[0].text, "新词", "别的编码的删除不该压掉新增词");
    }
}
