//! 输入速度统计（候选窗顶部那一栏）。
//!
//! 只做一件事：记下最近 30 秒内的按键时间戳，算「键/分」。
//!
//! 为什么不用「字/分」：上屏的"字"取决于候选长度，短词与长词混在一起，
//! 每分钟字数会随词长剧烈跳动；按键速率才是稳定的输入强度指标。
//! 真要显示字/分，把 `COMMITS` 也记下来按同样窗口算即可。

use std::cell::RefCell;
use std::collections::VecDeque;

const WINDOW_SECS: f64 = 30.0;

thread_local! {
    static KEYS: RefCell<VecDeque<f64>> = const { RefCell::new(VecDeque::new()) };
    static COMMITS: RefCell<VecDeque<f64>> = const { RefCell::new(VecDeque::new()) };
}

fn now() -> f64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn push(q: &RefCell<VecDeque<f64>>, t: f64) {
    if let Ok(mut q) = q.try_borrow_mut() {
        q.push_back(t);
        while let Some(&head) = q.front() {
            if t - head > WINDOW_SECS {
                q.pop_front();
            } else {
                break;
            }
        }
    }
}

/// 收到一个被本输入法接管的按键。
pub fn record_key() {
    let t = now();
    KEYS.with(|q| push(q, t));
}

/// 上屏一次。
pub fn record_commit() {
    let t = now();
    COMMITS.with(|q| push(q, t));
}

/// 顶部栏要显示的文字：**瞬时速度** + **平均速度**，单位统一用「字/分」。
///
/// 2026-11-26 用户反馈「速度显示只有一个数字在变，应该显示瞬时速度与平均速度」：
/// 原来只有一个 30 秒窗口的均值，数字变化很迟钝（窗口里攒着旧数据），
/// 看着像"卡住了"。现在拆开：
///   · 瞬时 = 最近 5 秒的上屏数折算成每分钟 —— 打字时立刻跳，停手就掉
///   · 平均 = 30 秒窗口 —— 反映这一段的整体手速
/// 单位统一成「字/分」，不再混「键/分」。
pub fn hud_text() -> String {
    let t = now();
    // 瞬时：最近 3 秒（原 5 秒）—— 用户 2026-11-26「把速度那个变灵敏一些」。
    // 窗口越短，数字跟着手速跳得越快；3 秒是「能看清又够灵敏」的下限。
    let instant = COMMITS.with(|q| match q.try_borrow() {
        Ok(q) => {
            let n = q.iter().filter(|&&ts| t - ts <= 3.0).count();
            (n as f64 * 60.0 / 3.0) as usize
        }
        Err(_) => 0,
    });
    // 平均：**最近 15 秒**（原 30 秒）。
    // 用户反馈「另一项没有任何变动」—— 30 秒窗口被旧数据拖住，要打很久才动。
    // 改成 15 秒后，它跟着这一小段的手速走，能看到起伏。
    let avg = COMMITS.with(|q| match q.try_borrow() {
        Ok(q) => {
            let n = q.iter().filter(|&&ts| t - ts <= 15.0).count();
            (n as f64 * 60.0 / 15.0) as usize
        }
        Err(_) => 0,
    });
    // 2026-11-28 22:17 用户「合并单位显示、不要太长」：
    //   原「当前 42 · 平均 28 字/分」18 字太长；改为「42/28 字/分」
    //   （斜杠前=瞬时、后=平均，单位只写一次），短一半且含义不变。
    format!("{instant}/{avg} 字/分")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-11-28 用户「合并单位、不要太长」：hud 文本必须短、单位只出现一次。
    #[test]
    fn hud_text_is_compact_with_single_unit() {
        let text = hud_text();
        assert!(text.contains('/'), "瞬时/平均应用斜杠分隔: {text}");
        assert_eq!(text.matches("字/分").count(), 1, "单位只能出现一次: {text}");
        assert!(!text.contains("当前"), "不要再写「当前」前缀: {text}");
        assert!(!text.contains("平均"), "不要再写「平均」前缀: {text}");
        assert!(text.len() <= 12, "hud 文本要短: {text}");
    }
}
