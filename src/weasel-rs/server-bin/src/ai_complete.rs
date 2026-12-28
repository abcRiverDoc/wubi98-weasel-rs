//! AI 整句补全（B 方案）：只在候选区显示，绝不自动上屏。
//!
//! 硬约束：
//! * 只连 127.0.0.1 的本地推理服务，不发起任何外网请求；
//! * 模型未启动 / 超时 / 输出不合法时静默降级，不影响打字；
//! * 虚拟候选 token 用 `\x01AIC|` 开头，和命令直通车 token 严格区分；
//! * 只有数字键路径经 `select_candidate` 消费该 token，空格/回车不消费。

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const AI_TOKEN_PREFIX: &str = "\x01AIC|";
pub const AI_COMMENT: &str = "AI补全";
/// fix48 快通道：本地零延迟联想行的注释（与模型结果区分，用户一眼能看出是哪一路）。
pub const LOCAL_COMMENT: &str = "联想";
pub const AI_POLL_MAGIC: u32 = 0x41494331; // "AIC1"，借用 Echo 命令，不改 IPC 枚举

pub fn is_ai_token(s: &str) -> bool {
    s.starts_with(AI_TOKEN_PREFIX)
}

pub fn ai_token(text: &str) -> String {
    format!("{AI_TOKEN_PREFIX}{text}")
}

pub fn text_from_token(s: &str) -> &str {
    s.strip_prefix(AI_TOKEN_PREFIX).unwrap_or("")
}

/// 2026-12-21 用户定案：AI 续写要看「前面已经上屏的内容」，而不是只盯当前首候选。
/// 一次「轮」以句末标点上屏为界：句子说完（。！？；…）就清空历史，开启下一轮。
/// 句中停顿（逗号/顿号）不清空——它们还在同一句里，续写应当带着这段前文。
/// 返回 true 表示这段上屏文本触发了「新一轮」。
pub fn is_sentence_end(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c,
            '。' | '！' | '？' | '；' | '…' | '!' | '?' | ';'
        )
    })
}

/// 前文历史最多取末尾 N 个字符，避免 prompt 过长撑爆 1024 上下文。
pub const HISTORY_LIMIT: usize = 80;

pub fn push_history(history: &mut String, committed: &str) {
    if committed.is_empty() {
        return;
    }
    if is_sentence_end(committed) {
        // 句末标点上屏：上一轮结束，历史清零，下一轮从空白前文重新开始。
        history.clear();
        return;
    }
    history.push_str(committed);
    if history.chars().count() > HISTORY_LIMIT {
        let drop = history.chars().count() - HISTORY_LIMIT;
        let rest: String = history.chars().skip(drop).collect();
        *history = rest;
    }
}

/// 续写 prompt：已上屏前文 + 当前编码 + 当前多条原生候选。
/// `top` 传候选前 3 条——只看首候选命中率低，多条候选给出用户可能的多种意图。
/// 2026-12-21 fix23：明确告知模型「前文已在屏幕上、绝不能复述」，从源头减少重复。
pub fn build_prompt(history: &str, preedit: &str, top: &[String]) -> String {
    build_prompt_with_context(history, preedit, top, "", "")
}

/// 2026-12-22：日期/节日 + 场景词是**软上下文**，借鉴青简「当前输入优先，
/// 不强行套用场景」与薄荷 shijian.lua「环境即触发」的思路——只作为参考背景
/// 附在 prompt 尾部，模型能自然融入就融入，否则按前文续写，绝不硬套。
pub fn build_prompt_with_context(
    history: &str,
    preedit: &str,
    top: &[String],
    time_ctx: &str,
    scenarios: &str,
) -> String {
    // 2026-12-25 fix46：Qwen4（35B-A3B，专家在 CPU）上 prompt eval 约 19ms/token，
    // 用户消息每多 10 个 token 就多约 0.2s 等待。系统提示词已承载全部指令且被
    // 前缀缓存命中，用户消息只保留必要信息，文案压缩到原来的约 2/3
    // （实测 105→70 token，单次补全 2.08s→1.79s，输出仍为 3 条干净短句）。
    // fix50b：系统提示词里已经写明「严禁复述前文/候选/编码」「3 条不同措辞」「每条
    // ≤12 字」「不要编号/解释/引号」，用户消息里重复这些括号说明纯属预填充开销。
    // 实测 82→56 字符后首 token 1690→1196ms、单次补全 2162→1774ms，且 3 条输出
    // 仍全部贴合节日语境、无编号无复述（更激进的紧凑/去编码档会出现编号和语义泛化，
    // 故不取）。注意：只精简标签与尾指令，前文/编码/候选/时间/场景五个语义字段全保留；
    // `build_time_context_at()` 输出含「（仅参考）」是 local_assoc 软上下文契约，不动它。
    let hist = if history.is_empty() { "无" } else { history };
    let tops = if top.is_empty() { "无".to_string() } else { top.join("、") };
    let mut p = format!("前文：{}\n编码：{}\n候选：{}\n", hist, preedit, tops);
    if !time_ctx.is_empty() {
        p.push_str(time_ctx);
        p.push('\n');
    }
    if !scenarios.is_empty() {
        p.push_str(&format!("用户常用场景（仅参考风格，别硬套）：{}\n", scenarios));
    }
    p.push_str("续写：");
    p
}

/// 当前时间背景（本地日期/星期/时段 + 临近公历节日），只做软上下文。
/// 用系统时间现算，不写死任何时间戳。中国用户固定 UTC+8（本机时区），
/// 时区偏移可经 WEASEL_AI_TZ_HOURS 覆盖。
pub fn build_time_context() -> String {
    build_time_context_at(local_now())
}

/// 供单测注入的纯函数：epoch 秒 + 东八区偏移 → 中文时间背景串。
pub fn build_time_context_at(now_epoch: u64) -> String {
    let offset_h: i64 = std::env::var("WEASEL_AI_TZ_HOURS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(8);
    let secs = (now_epoch as i64 + offset_h * 3600).max(0) as u64;
    let days = (secs / 86400) as i64;
    let sod = secs % 86400;
    let hour = (sod / 3600) as u32;

    // days since 1970-01-01 → 公历 y/m/d（Howard Hinnant 的 civil_from_days 算法）。
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = if m <= 2 { y + 1 } else { y };

    let weekdays = ["日", "一", "二", "三", "四", "五", "六"];
    let weekday = weekdays[((days + 4).rem_euclid(7)) as usize];
    let period = match hour {
        0..=5 => "深夜",
        6..=8 => "清晨",
        9..=11 => "上午",
        12..=13 => "中午",
        14..=17 => "下午",
        18..=20 => "傍晚",
        _ => "晚上",
    };

    // 公历固定节日（月，日，名）。农历节日（春节/中秋）需农历库，不在本地推理范围，跳过。
    const FESTIVALS: &[(u32, u32, &str)] = &[
        (1, 1, "元旦"), (2, 14, "情人节"), (3, 8, "妇女节"), (3, 12, "植树节"),
        (4, 1, "愚人节"), (5, 1, "劳动节"), (5, 4, "青年节"), (6, 1, "儿童节"),
        (7, 1, "建党节"), (8, 1, "建军节"), (9, 10, "教师节"), (10, 1, "国庆节"),
        (12, 24, "平安夜"), (12, 25, "圣诞节"),
    ];
    let today = (m as u32, d as u32);
    let mut best: Option<(i64, &str)> = None;
    for &(fm, fd, name) in FESTIVALS {
        // 只算同年的「距今天数」（含当天，30 天内算临近）。
        let delta = festival_delta(year, today, fm, fd);
        if (0..=30).contains(&delta) && best.map(|(b, _)| delta < b).unwrap_or(true) {
            best = Some((delta, name));
        }
    }
    // 2026-12-25 fix46：紧凑时间背景（「时间：12月25日 周五 深夜，今天是圣诞节（仅参考）」）。
    // 日期/星期/时段/节日信息全保留，去掉冗长修饰语，省下约 25 个 token 的逐 token 预填充。
    let mut out = format!("时间：{}月{}日 周{} {}", m, d, weekday, period);
    if let Some((days_to, name)) = best {
        if days_to == 0 {
            out.push_str(&format!("，今天是{}", name));
        } else {
            out.push_str(&format!("，{}天后{}", days_to, name));
        }
    }
    out.push_str("（仅参考）");
    out
}

/// 同年内节日距今天的天数（今天=0，未来为正，已过为负）。
fn festival_delta(year: i64, today: (u32, u32), fm: u32, fd: u32) -> i64 {
    let leap = |y: i64| y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let mdays = |y: i64, m: u32| -> u32 {
        match m {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 => if leap(y) { 29 } else { 28 },
            _ => 30,
        }
    };
    let ordinal = |m: u32, d: u32| -> i64 {
        let mut n = d as i64;
        for mm in 1..m { n += mdays(year, mm) as i64; }
        n
    };
    ordinal(fm, fd) - ordinal(today.0, today.1)
}

fn local_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 2026-12-21 fix23：模型常把「已上屏前文」原样复述到续写开头，
/// 造成「明天上午」+「明天上午放假吧」=「明天上午明天上午放假吧」。
/// 裁掉「前文后缀 == 续写前缀」的最长公共重叠；只裁 >=2 个汉字，
/// 单字重叠可能是自然接续（前文末字「上」+续写「上海」），不能误伤。
/// 纯复述（续写完全落在前文末尾里）返回 None 丢弃该条。
pub fn dedup_against_history(text: &str, history: &str) -> Option<String> {
    if history.is_empty() {
        return Some(text.to_string());
    }
    // 归一化：history 里可能有空格/标点等分隔噪声（如上屏裸字母得到 "A A A "），
    // 续写文本已过 sanitize 是紧凑的。比较前去掉两者的空白与标点，避免噪声挡住匹配。
    let keep = |c: char| c.is_alphanumeric() || ('\u{4e00}'..='\u{9fff}').contains(&c);
    let tc: Vec<char> = text.chars().filter(|c| keep(*c)).collect();
    let hc: Vec<char> = history.chars().filter(|c| keep(*c)).collect();
    if tc.is_empty() || hc.is_empty() {
        return Some(text.to_string());
    }
    // 最长 k：history 的后 k 个字符 == text 的前 k 个字符。
    let mut best = 0usize;
    let max = hc.len().min(tc.len());
    for k in (1..=max).rev() {
        if hc[hc.len() - k..] == tc[..k] {
            best = k;
            break;
        }
    }
    let cjk = |s: &[char]| s.iter().filter(|c| ('\u{4e00}'..='\u{9fff}').contains(c)).count();
    if best >= 2 {
        let rest: Vec<char> = tc[best..].to_vec();
        if cjk(&rest) >= 2 {
            return Some(rest.iter().collect());
        }
        return None;
    }
    // 无公共前缀，但续写整个就是前文末尾的一部分 → 纯复述，丢弃。
    if hc.ends_with(&tc) && cjk(&tc) >= 2 {
        return None;
    }
    Some(tc.iter().collect())
}

/// fix75：把「当前即将上屏的首选候选」并入续写上文。
///
/// 用户报障：候选与补全适配度不高；个别时候首个候选与补全内容本是连续的，
/// 但首选上屏后补全行又消失。根因是 prompt 把 `top[0]` 与其余候选并列，
/// 模型不知道「首选就是用户下一步要上屏的字」，且本地联想只按 history 触发。
/// 组字态下把 `history + top[0]` 作为有效上文、其余候选作为参考，生成与联想
/// 都明确紧接首选续写；签名仍用原始字段，不改变去重/节拍语义。
pub fn effective_context(history: &str, top: &[String], composing: bool) -> (String, Vec<String>) {
    if composing {
        if let Some(first) = top.first().filter(|s| !s.is_empty()) {
            let base = history.trim_end();
            let mut h = base.to_string();
            if !base.ends_with(first.as_str()) {
                h.push_str(first);
            }
            return (h, top.iter().skip(1).cloned().collect());
        }
    }
    (history.to_string(), top.to_vec())
}

/// fix75：首选候选上屏后，把仍贴合新前文的补全行结转为「上屏后语句提示」。
/// 裁掉可能复述的新前文，过滤碎片，保持原有顺序。
pub fn carry_over_texts(prev: &[String], new_history: &str) -> Vec<String> {
    let mut out = Vec::new();
    for t in prev {
        if let Some(s) = dedup_against_history(t, new_history).filter(|s| s.chars().count() >= 2) {
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }
    out
}

/// 签名必须纳入前文，否则同一编码在不同上下文里会复用上一轮的旧补全。
pub fn build_signature(history: &str, preedit: &str, top: &[String]) -> String {
    format!("{}|{}|{}", history, preedit, top.join("/"))
}

/// 2026-12-22：翻页/移动高亮后，晚到的 AI 结果不得插入（借鉴青简 revision 机制）。
/// `page_key` 是本轮候选页的标识：只要引擎候选页变了（翻页/重查），签名里的 page_key
/// 就变了，晚到的旧结果 take 时比不上新签名，自然丢弃。
pub fn build_signature_with_page(history: &str, preedit: &str, top: &[String], page_key: &str) -> String {
    format!("{}|{}|{}|{}", history, preedit, top.join("/"), page_key)
}

#[derive(Clone, Debug)]
pub struct AiCompletion {
    /// 模型一次给出的 2~3 条候选（至少 1 条）。
    pub texts: Vec<String>,
    /// 与 `texts` 一一对应的虚拟提交 token（`\x01AIC|...`）。
    pub tokens: Vec<String>,
    pub session: u32,
    pub signature: String,
    pub created: Instant,
    /// 请求序号：单调递增。`append_ai_candidate` 只接受序号 >= 上次已消费序号的结果，
    /// 防止晚到的旧请求覆盖刚到的新结果（翻页后旧结果不插入）。
    pub seq: u64,
    /// fix48：true = 本地零延迟联想（快通道），false = 模型结果（慢通道）。
    /// 仅影响候选行注释，不影响上屏 token 机制。
    pub instant: bool,
}

/// fix49：按 `(session, signature, text)` 摘掉用户删过的显示行，
/// `texts` / `tokens` 下标必须同步裁，否则上屏 token 会与屏幕文本错位。
fn scrub_completion(c: &mut AiCompletion, blocked: &[(u32, String, String)]) {
    if blocked.is_empty() {
        return;
    }
    let keep: Vec<usize> = (0..c.texts.len())
        .filter(|&i| {
            !blocked.iter().any(|(s, sig, t)| {
                *s == c.session && sig == &c.signature && t == &c.texts[i]
            })
        })
        .collect();
    c.texts = keep.iter().map(|&i| c.texts[i].clone()).collect();
    c.tokens = keep
        .iter()
        .map(|&i| c.tokens.get(i).cloned().unwrap_or_default())
        .collect();
}

/// fix63（2026-12-26 用户：「ai 候选变化太快，没看清楚就变动到下一个了」）：
/// AI 行显示稳定器的门槛常量。
///  * `AI_STABLE_MIN_MS`：任何显示内容一旦「上屏/定稿」，至少这么长时间内不允许被
///    别的候选替换（防「刚看清就变」）；之后若仍是同一批文本则允许「只增不换」。
///  * `AI_STABLE_CAP_MS`：同一批文本的「只增不换」最多放宽到这么长时间，超过就
///    正常允许整体替换（避免一个旧结果把新结果永远挡住）。
pub(crate) const AI_STABLE_MIN_MS: u128 = 900;
pub(crate) const AI_STABLE_CAP_MS: u128 = 1500;

/// fix82（用户 2026-12-28：「ai 候选变化太快，还没选中就变化走了」）：
/// 用户交互保护窗口 —— 自最后一次真实按键起这么多毫秒内，**禁止整体替换**
/// 已经显示出来的 AI 行（防止「刚看清/正要按数字键，结果被新一批顶掉」）。
///
/// 为什么旧 fix63 挡不住：稳定期是从「上次显示时刻」起算的 900ms，而模型结果
/// 本身要 1~2 秒才到，到的时候稳定期早过了 → 直接换批 → 用户按不下手。
/// 现在加一层「以用户最后按键为基准」的窗口：人还在看/还在选，就不换。
pub(crate) const AI_USER_HOLD_MS: u128 = 3000;

/// fix63：显示稳定器（每个会话各自一份，只影响「显示」不影响缓存/上屏）。
/// 判定：给定旧文本集合与候选新文本集合，在「最近一次定稿」之后的时间窗内，
/// 若新集合不是旧集合的超集（即会让已显示的行变掉/消失），就**暂缓**显示新集合。
/// 纯函数便于单测。
pub(crate) fn ai_display_allowed(
    prev: &[String],
    next: &[String],
    last_change_ms: u128,
    count_changed_ms: u128,
) -> bool {
    ai_display_allowed_with_user(prev, next, last_change_ms, count_changed_ms, u128::MAX)
}

/// fix82：带「用户最后输入时刻」的稳定器（`user_input_ms` = 距最后一次用户按键的毫秒）。
///
/// 在 fix63 的基础上多一条**交互保护**：用户刚按过键（还在看候选/准备选）时，
/// 不允许把已显示的 AI 行整体换掉 —— 否则就会出现「还没选中就变化走了」。
///  `user_input_ms = u128::MAX` 表示没按过键（沿用旧语义，便于旧单测与首显场景）。
pub(crate) fn ai_display_allowed_with_user(
    prev: &[String],
    next: &[String],
    last_change_ms: u128,
    count_changed_ms: u128,
    user_input_ms: u128,
) -> bool {
    if next == prev {
        return true;
    }
    // 首次显示（还没显示过任何 AI 行）—— 直接放行，不受稳定期约束。
    if prev.is_empty() {
        return true;
    }
    // 交互保护：用户最近按过键 → 不换（只允许同批只增，且到 CAP 放行）。
    let user_holding = user_input_ms < AI_USER_HOLD_MS;
    // 同批文本的「只增不换」：新集合是旧集合的超集（只多出不改掉的）。
    let superset = prev.iter().all(|x| next.iter().any(|y| y == x));
    if superset {
        if user_holding {
            return count_changed_ms >= AI_STABLE_CAP_MS;
        }
        return count_changed_ms >= AI_STABLE_CAP_MS;
    }
    // 会让已显示的行变掉/消失：用户还在交互窗口内就不许换。
    if user_holding {
        return false;
    }
    // 否则走旧口径：必须过了最短稳定期。
    last_change_ms >= AI_STABLE_MIN_MS
}

/// fix50：流式线程与 `AiRuntime::set_partial` 共用的写入口。
/// 只认当前签名/会话，抬过失效水位的旧请求不得写回；用户删过的单行不复活。
fn write_partial_slot(
    slot: &Arc<Mutex<Option<AiCompletion>>>,
    suppressed: &Arc<Mutex<Vec<(u32, String, String)>>>,
    min_seq: &Arc<AtomicU64>,
    session: u32,
    signature: &str,
    texts: Vec<String>,
    seq: u64,
) {
    if texts.is_empty() || signature.is_empty() || seq <= min_seq.load(Ordering::SeqCst) {
        return;
    }
    let blocked = suppressed.lock().map(|g| g.clone()).unwrap_or_default();
    let texts: Vec<String> = texts
        .into_iter()
        .filter(|t| {
            !blocked
                .iter()
                .any(|(s, sig, b)| *s == session && sig == signature && b == t)
        })
        .collect();
    if texts.is_empty() {
        return;
    }
    let tokens = texts.iter().map(|t| ai_token(t)).collect();
    let c = AiCompletion {
        texts,
        tokens,
        session,
        signature: signature.to_string(),
        created: Instant::now(),
        seq,
        instant: false,
    };
    if let Ok(mut g) = slot.lock() {
        *g = Some(c);
    }
}

pub struct AiRuntime {
    enabled: bool,
    port: u16,
    endpoint_host: String,
    bin: String,
    model: String,
    /// 额外 llama-server 启动参数（配置 `model_args`；为空则按模型名自动选择：
    /// Qwen4-35B-A3B 系列追加 engram 放 CPU/懒加载/专家卸载/关思考）。2026-12-24 fix45。
    model_args: Vec<String>,
    /// 两次请求最小间隔（借鉴青简 min_interval_ms，默认 3000ms）：
    /// 用户连续打字时每 200ms 轮询会命中，但不能每个字都唤醒本地模型。
    min_interval: Duration,
    /// 用户常用场景（青简式软上下文，默认空=不发送）。
    scenarios: String,
    in_flight: Arc<AtomicBool>,
    latest: Arc<Mutex<Option<AiCompletion>>>,
    /// fix48 快通道：本地确定性联想结果（由管道主线程在签名变化时同步写入，零 I/O）。
    /// 模型结果到达写入 `latest` 后，`take_display` 优先取 `latest`，联想行自动被替换。
    instant: Arc<Mutex<Option<AiCompletion>>>,
    /// fix50 流式增量：模型每生成完一行就写一次，显示层无需等 3 条全部解码完。
    /// 非消费型槽（读 clone），完成后由 `latest` 接管并清空。
    partial: Arc<Mutex<Option<AiCompletion>>>,
    /// 是否启用快通道（配置 `instant_assoc`，默认 true）。
    instant_enabled: bool,
    /// fix49：用户按 Ctrl+Shift+数字 删掉的「联想/AI补全」显示行，按
    /// `(session, signature, text)` 记住；同一签名内不再重建这一行。
    /// 只作用于显示层，不写覆盖库、不碰原生候选。签名一变即自然失效。
    suppressed: Arc<Mutex<Vec<(u32, String, String)>>>,
    /// 同一签名失败后的冷却（2026-12-19）：模型偶尔返回空内容时，旧逻辑每 200ms
    /// 轮询都重发一次，把模型打满反而让正常补全变慢/超时。15 秒内不重试同一签名。
    last_failed: Arc<Mutex<Option<(String, Instant)>>>,
    /// 上次真正发出请求的时刻（用于 min_interval 节流）。
    last_request: Arc<Mutex<Option<Instant>>>,
    /// 单调递增请求序号（晚到结果校验用）。
    seq: AtomicU64,
    /// 失效水位：seq <= 该值的结果一律拒绝（用户翻页/移动高亮/继续打字后，
    /// 在途的旧请求结果即使晚到也不得插入）。
    /// fix50：改为 Arc 以便流式请求线程共享失效水位（旧请求晚到增量不得复活）。
    min_seq: Arc<AtomicU64>,
    /// 本地 llama-server 是否就绪（/health 通过）。2026-12-23 后台预热用：
    /// 未就绪时不发请求、不写失败冷却，避免首句撞上 9B 模型冷加载。
    /// 2026-12-23 fix31：探测/拉起一律由 prewarm 后台线程独占，
    /// 主线程只读这个原子量，绝不在管道主循环里做带超时的 socket 探测。
    ready: Arc<AtomicBool>,
    prewarm_started: AtomicBool,
}

impl Default for AiRuntime {
    fn default() -> Self {
        Self::from_env()
    }
}

/// 2026-12-22 防呆：覆盖安装（无 AI 版 RMDir / 含 AI 版模型未更新不含 GGUF）
/// 可能删掉模型却残留 `ai_complete.json::enabled=true`，导致服务端反复 spawn
/// 失败的 llama-server、每次请求 3s 超时，表现为「AI 候选突然消失」。
/// 启动前校验 bin/model 文件真实存在；`WEASEL_AI_ALLOW_MISSING_FILES=1`
/// 仅供外部 mock 服务的影子探针使用。
pub fn ai_files_ready(bin: &str, model: &str, allow_missing: bool) -> bool {
    if allow_missing {
        return !bin.is_empty() && !model.is_empty();
    }
    if bin.is_empty() || model.is_empty() {
        return false;
    }
    let mp = std::path::Path::new(model);
    if !mp.is_file() {
        return false;
    }
    // 分片模型（-00001-of-00002.gguf）必须同时存在第 2 片（Qwen4 的 engram 表），
    // 否则 llama-server 启动会失败并反复超时。
    if let Some(name) = mp.file_name().and_then(|n| n.to_str()) {
        if let Some(prefix) = name.strip_suffix("-00001-of-00002.gguf") {
            let second = mp.with_file_name(format!("{prefix}-00002-of-00002.gguf"));
            if !second.is_file() {
                return false;
            }
        }
    }
    std::path::Path::new(bin).is_file()
}

/// 运行时附加给 llama-server 的启动参数。
///
/// * 配置了 `model_args` → 原样使用（便于试不同量化/显存档，不用改代码）；
/// * 否则模型名含 `qwen4`（Qwen4-35B-A3B 系列）→ 默认：engram 查表放 CPU 懒加载、
///   前 24 层专家放 CPU（12GB 显存约束）、关闭思考模式；IQ1/IQ2 小量化再加
///   Unsloth 推荐的防循环采样参数；
/// * 其它模型（现用 Qwen3.5-9B）→ 不追加，保持原行为。
pub fn effective_model_args(model: &str, cfg: &[String]) -> Vec<String> {
    if !cfg.is_empty() {
        return cfg.to_vec();
    }
    let low = model.to_ascii_lowercase();
    if low.contains("qwen4") {
        let mut v: Vec<String> = vec![
            "--load-mode", "mmap",
            "--lazy-mode", "on",
            "-ot", "per_layer_token_embd=CPU",
            "--n-cpu-moe", "24",
            "--reasoning", "off",
        ]
        .into_iter()
        .map(|s| s.to_string())
        .collect();
        if low.contains("iq1") || low.contains("iq2") {
            v.extend(["--min-p", "0.01", "--presence-penalty", "1.5"].into_iter().map(|s| s.to_string()));
        }
        v
    } else {
        Vec::new()
    }
}

impl AiRuntime {
    pub fn from_env() -> Self {
        // 配置文件：%APPDATA%\Rime\ai_complete.json
        // { "enabled": true, "port": 18080, "bin": "...", "model": "..." }
        let mut enabled = true;
        let mut port = 18080u16;
        let mut bin = String::new();
        let mut model = String::new();
        // 2026-12-25 fix50：原 3000ms 节流让「打几个字停一下看 AI 候选」的第二次
        // 停顿完全不发新请求（签名已变、旧结果被 take 拒绝），表现为 AI 行迟迟不来。
        // 实测稳态单次推理 0.6~2.3s，600ms 足以挡住连续打字每 200ms 轮询的打满，
        // 又不会把正常停顿卡住一个完整推理周期。
        let mut min_interval = Duration::from_millis(600);
        let mut scenarios = String::new();
        let mut model_args: Vec<String> = Vec::new();
        // fix48：零延迟本地联想（快通道）开关，默认开。
        let mut instant_assoc = true;
        if let Ok(appdata) = std::env::var("APPDATA") {
            let path = std::path::Path::new(&appdata).join("Rime").join("ai_complete.json");
            if let Ok(s) = std::fs::read_to_string(path) {
                if let Ok(v) = serde_json::from_str::<Value>(&s) {
                    if let Some(b) = v.get("enabled").and_then(|x| x.as_bool()) {
                        enabled = b;
                    }
                    if let Some(p) = v.get("port").and_then(|x| x.as_u64()) {
                        port = p as u16;
                    }
                    bin = v.get("bin").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    model = v.get("model").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    // 2026-12-22：min_interval_ms 默认 3000，0 表示不节流。
                    if let Some(m) = v.get("min_interval_ms").and_then(|x| x.as_u64()) {
                        min_interval = Duration::from_millis(m);
                    }
                    scenarios = v
                        .get("scenarios")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if let Some(arr) = v.get("model_args").and_then(|x| x.as_array()) {
                        model_args = arr
                            .iter()
                            .filter_map(|x| x.as_str().map(|s| s.to_string()))
                            .collect();
                    }
                    if let Some(b) = v.get("instant_assoc").and_then(|x| x.as_bool()) {
                        instant_assoc = b;
                    }
                }
            }
        }
        if let Ok(v) = std::env::var("WEASEL_AI_MIN_INTERVAL_MS") {
            if let Ok(m) = v.parse::<u64>() {
                min_interval = Duration::from_millis(m);
            }
        }
        if let Ok(v) = std::env::var("WEASEL_AI_SCENARIOS") {
            scenarios = v.trim().to_string();
        }
        if let Some(v) = std::env::var_os("WEASEL_AI_COMPLETE") {
            enabled = v != "0" && v != "false";
        }
        if let Ok(v) = std::env::var("WEASEL_AI_INSTANT_ASSOC") {
            instant_assoc = v != "0" && !v.eq_ignore_ascii_case("false");
        }
        if let Ok(v) = std::env::var("WEASEL_AI_PORT") {
            if let Ok(p) = v.parse() {
                port = p;
            }
        }
        if let Ok(v) = std::env::var("WEASEL_AI_BIN") {
            bin = v;
        }
        if let Ok(v) = std::env::var("WEASEL_AI_MODEL") {
            model = v;
        }
        let allow_missing = std::env::var("WEASEL_AI_ALLOW_MISSING_FILES")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let files_ok = ai_files_ready(&bin, &model, allow_missing);
        if !files_ok {
            log(&format!(
                "AI disabled: bin/model file missing (bin='{bin}', model='{model}')"
            ));
        }
        Self {
            enabled: files_ok && enabled,
            port,
            endpoint_host: "127.0.0.1".to_string(),
            bin,
            model,
            model_args,
            min_interval,
            scenarios,
            in_flight: Arc::new(AtomicBool::new(false)),
            latest: Arc::new(Mutex::new(None)),
            instant: Arc::new(Mutex::new(None)),
            partial: Arc::new(Mutex::new(None)),
            instant_enabled: instant_assoc,
            suppressed: Arc::new(Mutex::new(Vec::new())),
            last_failed: Arc::new(Mutex::new(None)),
            last_request: Arc::new(Mutex::new(None)),
            seq: AtomicU64::new(0),
            min_seq: Arc::new(AtomicU64::new(0)),
            ready: Arc::new(AtomicBool::new(false)),
            prewarm_started: AtomicBool::new(false),
        }
    }

    pub fn scenarios(&self) -> &str {
        &self.scenarios
    }

    /// 用户翻页/移动高亮/继续打字后调用：把在途请求标记为过期。
    /// seq <= 当前水位的结果晚到时 take() 会拒绝，绝不插入到用户正在看的候选页。
    pub fn invalidate_pending(&self) {
        let cur = self.seq.load(Ordering::SeqCst);
        self.min_seq.store(cur, Ordering::SeqCst);
        self.clear();
    }

    pub fn clear(&self) {
        if let Ok(mut g) = self.latest.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.instant.lock() {
            *g = None;
        }
        // fix50：翻页/继续打字抬水位后，旧流式请求的增量行也不得留在显示层。
        if let Ok(mut g) = self.partial.lock() {
            *g = None;
        }
    }

    /// fix49：把用户删掉的那条显示行从当前签名里摘掉，只影响这一路结果。
    /// 不写覆盖库、不消费请求序号、不改原生候选，因此一次删除只会少一行。
    pub fn suppress_text(&self, session: u32, signature: &str, text: &str) {
        if signature.is_empty() || text.is_empty() {
            return;
        }
        let mut blocked: Vec<(u32, String, String)> = Vec::new();
        if let Ok(mut g) = self.suppressed.lock() {
            // 只保留当前会话 + 当前签名：上下文一变，上一轮的压制自动失效。
            g.retain(|(s, sig, _)| *s == session && sig == signature);
            if !g.iter().any(|(_, _, t)| t == text) {
                g.push((session, signature.to_string(), text.to_string()));
            }
            blocked = g.clone();
        }
        for slot in [&self.latest, &self.instant, &self.partial] {
            if let Ok(mut g) = slot.lock() {
                if let Some(c) = g.as_mut() {
                    scrub_completion(c, &blocked);
                }
            }
        }
    }

    fn is_suppressed(&self, session: u32, signature: &str, text: &str) -> bool {
        self.suppressed
            .lock()
            .map(|g| {
                g.iter()
                    .any(|(s, sig, t)| *s == session && sig == signature && t == text)
            })
            .unwrap_or(false)
    }

    /// fix48 快通道：由管道主线程同步写入本地联想结果（零 I/O、零模型调用）。
    /// `seq` 取当前序号 +1 但不递增计数器：它必须大于 `min_seq`（翻页失效水位），
    /// 且随后真实请求的 seq 会更大，`take_display` 优先取模型结果自动替换联想行。
    pub fn set_instant(&self, session: u32, signature: String, texts: Vec<String>) {
        // fix49：被用户单独删掉的联想行不得在同一次组合里被重建回来。
        let texts: Vec<String> = texts
            .into_iter()
            .filter(|t| !self.is_suppressed(session, &signature, t))
            .collect();
        if !self.enabled || !self.instant_enabled || texts.is_empty() {
            if let Ok(mut g) = self.instant.lock() {
                *g = None;
            }
            return;
        }
        let tokens = texts.iter().map(|t| ai_token(t)).collect();
        let c = AiCompletion {
            texts,
            tokens,
            session,
            signature,
            created: Instant::now(),
            seq: self.seq.load(Ordering::SeqCst) + 1,
            instant: true,
        };
        if let Ok(mut g) = self.instant.lock() {
            *g = Some(c);
        }
    }

    /// fix50：流式增量行写入。模型每生成完一条合法续写就调用一次，
    /// 候选窗在「前缀缓存命中后约 0.2s + 第一行解码」即可看到 AI 补全，
    /// 不必等 3 条全部解码（原来整体 read_to_end 才一次性插入）。
    /// 写前校验失效水位：翻页/继续打字后旧请求的晚到增量不得复活。
    pub fn set_partial(&self, session: u32, signature: &str, texts: Vec<String>, seq: u64) {
        write_partial_slot(
            &self.partial,
            &self.suppressed,
            &self.min_seq,
            session,
            signature,
            texts,
            seq,
        );
    }

    /// 显示用取结果：模型完整结果优先，其次流式增量，最后本地联想（快通道）。
    /// 注意：`take()` 仍只取模型结果，供 `ai_poll_response` 判断是否要发请求，
    /// 否则联想/增量行会被误判成「已有结果」而把真实请求吞掉。
    pub fn take_display(&self, session: u32, signature: &str) -> Option<AiCompletion> {
        let mut c = if let Some(c) = self.take(session, signature) {
            c
        } else if let Some(c) = self.partial_result(session, signature) {
            c
        } else {
            if !self.instant_enabled {
                return None;
            }
            let g = self.instant.lock().ok()?;
            let c = g.as_ref()?;
            if c.session != session || c.signature != signature {
                return None;
            }
            if c.created.elapsed() > Duration::from_secs(30) {
                return None;
            }
            if c.seq <= self.min_seq.load(Ordering::SeqCst) {
                return None;
            }
            c.clone()
        };
        // fix49：模型结果晚到时也要遵守用户刚做的单行删除。
        if let Ok(g) = self.suppressed.lock() {
            scrub_completion(&mut c, &g);
        }
        if c.texts.is_empty() {
            return None;
        }
        Some(c)
    }

    /// fix50：读流式增量（非消费型），与 `take` 同口径校验签名/会话/时效/水位。
    fn partial_result(&self, session: u32, signature: &str) -> Option<AiCompletion> {
        let g = self.partial.lock().ok()?;
        let c = g.as_ref()?;
        if c.session != session || c.signature != signature {
            return None;
        }
        if c.seq <= self.min_seq.load(Ordering::SeqCst) {
            return None;
        }
        if c.created.elapsed() > Duration::from_secs(30) {
            return None;
        }
        Some(c.clone())
    }

    /// 取当前签名对应的补全；过期、会话不符或已被失效水位淘汰时返回 None。
    pub fn take(&self, session: u32, signature: &str) -> Option<AiCompletion> {
        let g = self.latest.lock().ok()?;
        let c = g.as_ref()?;
        if c.session != session || c.signature != signature {
            return None;
        }
        // 2026-12-22：翻页/移动高亮后 invalidate_pending() 抬高了水位，
        // 旧请求的结果即使晚到也不得插入（借鉴青简 revision 校验）。
        if c.seq <= self.min_seq.load(Ordering::SeqCst) {
            return None;
        }
        if c.created.elapsed() > Duration::from_secs(30) {
            return None;
        }
        Some(c.clone())
    }

    pub fn busy(&self) -> bool {
        self.in_flight.load(Ordering::Relaxed)
    }

    /// 后台预热（借鉴 Suzu/WindInput 的冷管线后台预热、rime-llm-rerank 的预解码）：
    /// 服务端一启动就拉起本地 llama-server 并轮询 /health，不等用户第一句话。
    /// 9B GGUF 首次加载需十几秒；若等首条请求才 spawn，会撞上 post_chat 的
    /// 读超时并写 15s 失败冷却，表现为「第一次 AI 候选特别慢」。
    /// 2026-12-23 fix31：这里同时是**唯一的 spawn 与 /health 探测入口**；
    /// 原 `ensure_server_started()` 与主线程 `request()` 里的健康探测已移除，
    /// 避免预热超时/推理服务挂掉后每 200ms 轮询阻塞管道主线程最多 700ms。
    /// 非阻塞：立即返回，加载在独立线程里进行。
    pub fn prewarm(&self) {
        if !self.enabled || self.prewarm_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let bin = self.bin.clone();
        let model = self.model.clone();
        let model_args = self.model_args.clone();
        let port = self.port;
        let ready = Arc::clone(&self.ready);
        std::thread::spawn(move || {
            let t0 = Instant::now();
            if health_ok(port) && !running_model_matches(port, &model) {
                // fix45：端口上的旧 llama-server 跑的是别的模型（如升级前 Qwen3.5），
                // 不能复用；结束旧进程后按新配置重新拉起。
                log("AI prewarm: existing llama-server serves different model, restarting");
                kill_llama_server_processes();
                for _ in 0..20 {
                    if !health_ok(port) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
            if health_ok(port) {
                ready.store(true, Ordering::SeqCst);
                log(&format!("AI prewarm ready in {}ms (already running)", t0.elapsed().as_millis()));
                return;
            }
            if bin.is_empty() || model.is_empty() {
                log("AI prewarm skipped: runtime not configured");
                return;
            }
            spawn_llama_server(&bin, &model, port, &model_args);
            for _ in 0..240 {
                if health_ok(port) {
                    // 2026-12-24 fix45：健康检查通过只是模型加载完；Qwen4 的 engram 表
                    // 懒加载自 SSD，首条真实请求会花 20s+ 预热页面/系统提示前缀缓存并
                    // 撞 12s 读超时。这里在后台用**同一系统提示词**发一条短预热请求
                    // （超时 120s），预热完成才置 ready，用户首条补全即可 1~2s 返回。
                    // fix46：预热提示词必须走真实构建函数（同一套紧凑头部/时间/尾指令），
                    // 否则用户首条真实请求的 token 行是冷的（实测首条 6.05s vs 热态 1.81s）。
                    let warm_prompt = build_prompt_with_context(
                        "今天天气",
                        "tq",
                        &["天气".to_string(), "提起".to_string()],
                        &build_time_context(),
                        "",
                    );
                    let warm = post_chat_with_timeout("127.0.0.1", port, &warm_prompt, 120);
                    match &warm {
                        Ok(_) => log(&format!(
                            "AI prewarm warmup ok in {}ms",
                            t0.elapsed().as_millis()
                        )),
                        Err(e) => log(&format!("AI prewarm warmup failed: {e}")),
                    }
                    ready.store(true, Ordering::SeqCst);
                    log(&format!("AI prewarm ready in {}ms", t0.elapsed().as_millis()));
                    return;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            log("AI prewarm timed out waiting for /health; background health watch active");
            // 超时后不重复 spawn（尊重用户手动结束推理服务），只后台轻量探活；
            // 若外部把推理服务拉起来，下一次轮询立即恢复 AI，主线程始终零阻塞。
            loop {
                std::thread::sleep(Duration::from_secs(2));
                if health_ok(port) {
                    ready.store(true, Ordering::SeqCst);
                    log("AI runtime recovered (/health ok)");
                    return;
                }
            }
        });
    }

    /// 空闲后发起一次请求；重复调用会被 in_flight 吞掉。
    pub fn request(&self, session: u32, signature: String, prompt: String, history: String, top: Vec<String>) {
        if !self.enabled || signature.is_empty() || prompt.is_empty() {
            return;
        }
        // 2026-12-23 fix31：预热未完成时直接返回，不更新 last_request / in_flight /
        // last_failed，也不在主线程探测 /health —— 探测与拉起全部由 prewarm 后台线程
        // 独占，避免推理服务未就绪时每 200ms 轮询都把管道主循环卡住最多 700ms。
        if !self.ready.load(Ordering::SeqCst) {
            return;
        }
        if let Ok(g) = self.last_failed.lock() {
            if let Some((sig, at)) = g.as_ref() {
                if sig == &signature && at.elapsed() < Duration::from_secs(15) {
                    return;
                }
            }
        }
        // 2026-12-22：最短请求间隔——连续打字时每 200ms 轮询都会命中，
        // 但不能每个字都唤醒本地 9B 模型（载入/推理开销大、会卡顿）。
        if !self.min_interval.is_zero() {
            if let Ok(g) = self.last_request.lock() {
                if let Some(at) = g.as_ref() {
                    if at.elapsed() < self.min_interval {
                        return;
                    }
                }
            }
        }
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        if let Ok(mut g) = self.last_request.lock() {
            *g = Some(Instant::now());
        }
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let port = self.port;
        let host = self.endpoint_host.clone();
        let in_flight = self.in_flight.clone();
        let latest = self.latest.clone();
        let last_failed = self.last_failed.clone();
        let partial = self.partial.clone();
        let suppressed = self.suppressed.clone();
        let min_seq = self.min_seq.clone();
        let sig_for_fail = signature.clone();
        let sig_for_partial = signature.clone();
        std::thread::spawn(move || {
            // fix46：记录单次补全耗时，便于用户按 weasel_ai.log 核对「AI 候选出现时间」。
            let t_start = Instant::now();
            // 第143次：分阶段计时（纯日志，不参与判定）
            let mut ttfb_ms: Option<u128> = None;
            let mut parse_ms: Option<u128> = None;
            let mut commit_ms: Option<u128> = None;
            let mut final_cands = 0usize;
            let mut outcome: &str;
            let prompt_chars = prompt.chars().count();
            // 失败分支会把 sig_for_fail move 进 last_failed，日志单独留一份末段签名。
            let sig_for_log = sig_for_fail.clone();
            // fix50：边解码边放行。第一行合法续写完就写 partial，显示层当帧可插入；
            // 后续行增量追加（1→2→3 条），不再等 read_to_end 一次性出 3 条。
            let mut acc = String::new();
            let mut shown: Vec<String> = Vec::new();
            let mut first_line_ms: Option<u128> = None;
            let hist_for_stream = history.clone();
            let top_for_stream = top.clone();
            let result = post_chat_stream(&host, port, &prompt, |delta| {
                if ttfb_ms.is_none() {
                    ttfb_ms = Some(t_start.elapsed().as_millis());
                }
                acc.push_str(delta);
                let mut dirty = false;
                while let Some(pos) = acc.find('\n') {
                    let line: String = acc.drain(..=pos).collect();
                    let line = line.trim_end_matches('\n').trim().to_string();
                    if shown.len() >= 3 {
                        break;
                    }
                    if let Some(t) = accept_stream_line(&line, &hist_for_stream, &top_for_stream) {
                        if !shown.contains(&t) {
                            shown.push(t);
                            dirty = true;
                        }
                    }
                }
                if dirty {
                    if first_line_ms.is_none() {
                        first_line_ms = Some(t_start.elapsed().as_millis());
                        log(&format!("stream first line in {}ms", first_line_ms.unwrap()));
                    }
                    write_partial_slot(
                        &partial,
                        &suppressed,
                        &min_seq,
                        session,
                        &sig_for_partial,
                        shown.clone(),
                        seq,
                    );
                }
            });
            let mut ok = false;
            match result {
                Ok(raw) => {
                    let texts = parse_completions_with_context(&raw, &history, &top);
                    parse_ms = Some(t_start.elapsed().as_millis());
                    final_cands = texts.len();
                    if texts.is_empty() {
                        outcome = "rejected";
                        log(&format!("rejected raw={raw:?} in {}ms", t_start.elapsed().as_millis()));
                    } else {
                        ok = true;
                        outcome = "ok";
                        log(&format!(
                            "completions={texts:?} in {}ms (first line {:?}ms)",
                            t_start.elapsed().as_millis(),
                            first_line_ms
                        ));
                        let tokens = texts.iter().map(|t| ai_token(t)).collect();
                        // 先写完整结果再清增量：take_display 优先 latest，中间不会出现空帧。
                        if let Ok(mut g) = latest.lock() {
                            *g = Some(AiCompletion {
                                tokens,
                                texts,
                                session,
                                signature,
                                created: Instant::now(),
                                seq,
                                instant: false,
                            });
                        }
                        commit_ms = Some(t_start.elapsed().as_millis());
                    }
                }
                Err(e) => {
                    outcome = "failed";
                    log(&format!("request failed after {}ms: {e}", t_start.elapsed().as_millis()));
                }
            }
            if let Ok(mut g) = partial.lock() {
                *g = None;
            }
            if let Ok(mut g) = last_failed.lock() {
                if ok {
                    *g = None;
                } else {
                    *g = Some((sig_for_fail, Instant::now()));
                }
            }
            log(&ai_phase_summary(
                &sig_for_log,
                prompt_chars,
                ttfb_ms,
                first_line_ms,
                parse_ms,
                commit_ms,
                t_start.elapsed().as_millis(),
                shown.len(),
                final_cands,
                outcome,
            ));
            in_flight.store(false, Ordering::SeqCst);
        });
    }

}

/// 拉起本地 llama-server（fix31 起唯一由 prewarm 后台线程调用）。
fn spawn_llama_server(bin: &str, model: &str, port: u16, model_args: &[String]) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let port_s = port.to_string();
        let extra = effective_model_args(model, model_args);
        let mut args: Vec<String> = vec![
            "-m".into(),
            model.to_string(),
            "--host".into(),
            "127.0.0.1".into(),
            "--port".into(),
            port_s,
            "-ngl".into(),
            "99".into(),
            "-c".into(),
            "1024".into(),
            // 888-fix15：Qwen3.5(qwen35 架构)官方要求 --jinja 才用模型内置 chat
            // template；不加会套错模板、续写不跟随指令。对旧 Qwen3 模型无负面影响。
            "--jinja".into(),
        ];
        args.extend(extra);
        match std::process::Command::new(bin)
            .args(&args)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
        {
            Ok(_) => log(&format!("local llama-server spawned args={args:?}")),
            Err(e) => log(&format!("spawn failed: {e}")),
        }
    }
    #[cfg(not(windows))]
    let _ = (bin, model, port, model_args);
}

/// 结束本机所有 llama-server.exe 进程（只在本产品端口上跑着别的模型时调用；
/// 用 ToolHelp 快照 + TerminateProcess，不借助 shell）。
#[cfg(windows)]
fn kill_llama_server_processes() {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return;
        };
        let mut pe = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut pe).is_ok() {
            loop {
                let len = pe
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(pe.szExeFile.len());
                let name = String::from_utf16_lossy(&pe.szExeFile[..len]);
                if name.eq_ignore_ascii_case("llama-server.exe") {
                    if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pe.th32ProcessID) {
                        let _ = TerminateProcess(h, 1);
                        let _ = CloseHandle(h);
                    }
                }
                if Process32NextW(snap, &mut pe).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
}

#[cfg(not(windows))]
fn kill_llama_server_processes() {}

/// 读取现有 llama-server 的 `/props` 中的模型路径（1.5s 连接 / 2s 读超时，非热路径）。
fn running_model_name(port: u16) -> Option<String> {
    use std::io::{Read, Write};
    let mut stream = TcpStream::connect_timeout(
        &format!("127.0.0.1:{port}").parse().ok()?,
        Duration::from_millis(1500),
    )
    .ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
    stream.set_write_timeout(Some(Duration::from_millis(500))).ok();
    stream
        .write_all(
            format!("GET /props HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .ok()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).ok()?;
    let text = String::from_utf8_lossy(&raw);
    let body = text.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or(&text);
    let v: Value = serde_json::from_str(body).ok()?;
    let path = v.get("model_path").and_then(|x| x.as_str())?;
    Some(basename_lower(path))
}

fn basename_lower(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_ascii_lowercase()
}

/// 端口上的服务是不是在跑配置的模型（模型切换场景：旧 Qwen3.5 仍在 18080 时不能直接复用）。
fn running_model_matches(port: u16, model: &str) -> bool {
    if model.is_empty() {
        return true;
    }
    match running_model_name(port) {
        Some(name) => name == basename_lower(model),
        // 拿不到 /props 时保守认为匹配，保持原有“已就绪则复用”行为。
        None => true,
    }
}

/// `/health` 健康检查：确认模型服务不只是端口在听，而是已加载完成可响应。
fn health_ok(port: u16) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(
        &format!("127.0.0.1:{port}").parse().unwrap(),
        Duration::from_secs(1),
    ) else {
        return false;
    };
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
    stream.set_write_timeout(Some(Duration::from_millis(500))).ok();
    let req = b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    if stream.write_all(req).is_err() {
        return false;
    }
    // 读循环：HTTP 头和体可能分两个 TCP 段到达，单次 read 可能只拿到头。
    let mut buf = [0u8; 1024];
    let mut total = 0usize;
    loop {
        match stream.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => {
                total += n;
                let cur = String::from_utf8_lossy(&buf[..total]);
                if cur.contains("\"ok\"") || cur.contains("\"status\":\"ok\"") || total >= buf.len() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let s = String::from_utf8_lossy(&buf[..total]);
    s.contains("200 OK") && (s.contains("\"ok\"") || s.contains("\"status\":\"ok\""))
}

/// 输入法续写系统提示词（请求与预热共用，保证 prompt 前缀缓存命中）。
const AI_SYSTEM_PROMPT: &str = "你是输入法续写器，只输出紧接在用户已输入内容之后的全新后半句。给出3条不同措辞的简体中文续写，每条单独一行，每条不超过12个汉字；严禁复述或重复用户已上屏的前文、当前候选和编码（那些字已经在屏幕上了），只写新的字；不要编号、不要解释、不要引号、不要输出AI字样。";

/// fix50：同步/流式共用的请求体。系统提示词与用户消息文案保持原样（保护前缀缓存和输出质量），
/// 只把 max_tokens 从 64 收到 48——实测正常输出 11~15 token，48 足够且能挡住模型偶发跑满。
fn chat_body(prompt: &str, stream: bool) -> String {
    json!({
        "model": "local",
        "messages": [
            {"role": "system", "content": AI_SYSTEM_PROMPT},
            {"role": "user", "content": prompt}
        ],
        "temperature": 0.5,
        "max_tokens": 48,
        "stream": stream,
        // 888-fix15：Qwen3.5(qwen35) 默认开 thinking，token 全耗在 reasoning_content、
        // content 为空。用 OpenAI 兼容字段关掉思考模式，对旧 Qwen3 模型无副作用。
        "chat_template_kwargs": {"enable_thinking": false}
    })
    .to_string()
}

fn chat_request(host: &str, port: u16, body: &str) -> String {
    format!(
        "POST /v1/chat/completions HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}

fn connect_chat(host: &str, port: u16, read_secs: u64) -> Result<TcpStream, String> {
    let stream = TcpStream::connect_timeout(
        &format!("{host}:{port}")
            .parse::<std::net::SocketAddr>()
            .map_err(|e| e.to_string())?,
        Duration::from_secs(3),
    )
    .map_err(|e| e.to_string())?;
    stream.set_read_timeout(Some(Duration::from_secs(read_secs))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(3))).ok();
    Ok(stream)
}

fn post_chat(host: &str, port: u16, prompt: &str) -> Result<String, String> {
    post_chat_with_timeout(host, port, prompt, 12)
}

/// 带自定义读超时的补全请求（预热首次冷加载可能 20s+，不能撞 12s 超时）。
fn post_chat_with_timeout(host: &str, port: u16, prompt: &str, read_secs: u64) -> Result<String, String> {
    let mut stream = connect_chat(host, port, read_secs)?;
    let body = chat_body(prompt, false);
    stream
        .write_all(chat_request(host, port, &body).as_bytes())
        .map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&raw);
    let body = text.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or(&text);
    let v: Value = serde_json::from_str(body).map_err(|e| format!("bad json: {e}"))?;
    v.get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| "no content".to_string())
}

/// 从一段 chunked/SSE 字节里切出完整的 `data: ` 行，返回其中的 delta content。
/// 单独成函数便于单测；`pending` 保存跨 read 边界的半行（中文 UTF-8 不被拆坏）。
/// HTTP chunk 的 hex 长度行可能粘在同一行前部，故用 find 而非 strip_prefix。
fn extract_sse_deltas(chunk: &[u8], pending: &mut Vec<u8>) -> Vec<String> {
    pending.extend_from_slice(chunk);
    let mut out = Vec::new();
    while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
        let line_bytes: Vec<u8> = pending.drain(..=pos).collect();
        let line = String::from_utf8_lossy(&line_bytes);
        let Some(p) = line.find("data: ") else { continue };
        let d = line[p + 6..].trim();
        if d == "[DONE]" || d.is_empty() {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(d) {
            if let Some(c) = v
                .get("choices")
                .and_then(|c| c.get(0))
                .and_then(|c| c.get("delta"))
                .and_then(|x| x.get("content"))
                .and_then(|x| x.as_str())
            {
                if !c.is_empty() {
                    out.push(c.to_string());
                }
            }
        }
    }
    out
}

/// fix50：流式补全。每收到一段 delta 就回调，让候选窗在第一行解码完就显示，
/// 而不是等 read_to_end 拿到全部 3 条（实测稳态首 token 162~212ms vs 整体 1.0~2.3s）。
fn post_chat_stream<F: FnMut(&str)>(
    host: &str,
    port: u16,
    prompt: &str,
    mut on_delta: F,
) -> Result<String, String> {
    let mut stream = connect_chat(host, port, 12)?;
    let body = chat_body(prompt, true);
    stream
        .write_all(chat_request(host, port, &body).as_bytes())
        .map_err(|e| e.to_string())?;
    let mut pending: Vec<u8> = Vec::new();
    let mut full = String::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = stream.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        for delta in extract_sse_deltas(&buf[..n], &mut pending) {
            full.push_str(&delta);
            on_delta(&delta);
        }
    }
    if full.is_empty() {
        Err("no content (stream)".to_string())
    } else {
        Ok(full)
    }
}

/// 输出白名单：只允许简体中文/常用标点，去掉模型爱写的评语和引号。
fn sanitize(raw: &str) -> Option<String> {
    let mut s = raw.trim().replace(['\r', '\n'], "");
    for bad in ["错误", "应为", "输入", "作为AI", "抱歉", "解释"] {
        if s.contains(bad) {
            return None;
        }
    }
    s = s
        .trim_matches(|c: char| {
            matches!(c, '"' | '\'' | '“' | '”' | '《' | '》' | '「' | '」')
        })
        .to_string();
    let mut out = String::new();
    let mut cjk = 0usize;
    for ch in s.chars() {
        let ok = ch.is_alphanumeric() || matches!(ch, '，' | '。' | '！' | '？' | '、' | '；');
        if !ok {
            continue;
        }
        if ('\u{4e00}'..='\u{9fff}').contains(&ch) {
            cjk += 1;
        }
        out.push(ch);
        if out.chars().count() >= 16 {
            break;
        }
    }
    if cjk < 2 || out.is_empty() {
        return None;
    }
    Some(out)
}

/// 把模型输出拆成 2~3 条合法补全（每条单独一行）。支持模型偶尔带的 `1. ` / `- ` 前缀。
/// `history` 为已上屏前文：模型复述出来的重叠前缀会被裁掉，纯复述整条丢弃（fix23）。
fn parse_completions(raw: &str, history: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in raw.lines() {
        let mut l = line.trim();
        if l.is_empty() {
            continue;
        }
        // 去掉行首编号 `1.` `1、` `(1)` `- ` 等
        let digits_end = l
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(l.len());
        if digits_end > 0 {
            let rest = &l[digits_end..];
            if rest
                .chars()
                .next()
                .is_some_and(|c| matches!(c, '.' | '、' | ')' | '）' | ':' | '：'))
            {
                l = rest[rest.chars().next().map(|c| c.len_utf8()).unwrap_or(0)..]
                    .trim_start();
            }
        } else if let Some(rest) = l.strip_prefix("- ").or_else(|| l.strip_prefix("• ")) {
            l = rest.trim();
        }
        if let Some(text) = sanitize(l) {
            if let Some(text) = dedup_against_history(&text, history) {
                if !out.iter().any(|t| t == &text) {
                    out.push(text);
                }
            }
        }
        if out.len() >= 3 {
            break;
        }
    }
    out
}

/// fix48：续写是否以「不能独立收尾的虚词/碎片」结尾。
/// 借鉴 MiniIME 1.62.0 的词库碎片净化 + 18 类词性 PosLm 抑制时间/词性冲突：
/// 本地没有词性模型，用一张极小的虚词表近似「非独立成词碎片」判据。
/// `local_assoc::clean_phrase` 与本函数共用，保证快/慢通道同一套白名单。
pub(crate) fn is_fragment_tail(s: &str) -> bool {
    const BAD_TAIL: &[char] = &[
        '的', '在', '和', '与', '把', '被', '就', '也', '很', '还', '再', '之', '其',
        '而', '且', '或', '但', '从', '对', '给', '让', '向', '于', '以', '为', '将', '更', '最',
        '，', '、',
    ];
    s.chars().last().is_some_and(|c| BAD_TAIL.contains(&c))
}

/// 前文与续写的时间/词性冲突（轻量 PosLm 近似）。
fn time_conflict(history: &str, text: &str) -> bool {
    const PAIRS: &[(&str, &str)] = &[
        ("明天", "昨天"),
        ("今天", "昨天"),
        ("昨天", "明天"),
        ("上午", "下午"),
        ("下午", "上午"),
        ("早上", "晚上"),
        ("去年", "明年"),
        ("明年", "去年"),
    ];
    PAIRS
        .iter()
        .any(|(a, b)| history.contains(a) && text.contains(b))
}

/// 续写里是否又塞进了前文尾部 ≥4 个汉字（整体复述，dedup 只裁前缀重叠）。
fn echo_history(history: &str, text: &str) -> bool {
    let tail: Vec<char> = history
        .chars()
        .rev()
        .take(16)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .filter(|c| c.is_alphanumeric())
        .collect();
    if tail.len() < 4 {
        return false;
    }
    tail.windows(4)
        .any(|w| text.contains(&w.iter().collect::<String>()))
}

/// fix48：模型续写的轻量语法/碎片过滤。过快会把 AI 行变没（用户刚反馈过出现时间），
/// 所以全部被拒时**回落 1 条**最不差的原文，宁可保留也不让候选行消失。
fn refine_completions(texts: Vec<String>, history: &str, top: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rejected: Vec<String> = Vec::new();
    for t in texts {
        let bad = top.iter().any(|c| c == &t)
            || is_fragment_tail(&t)
            || time_conflict(history, &t)
            || echo_history(history, &t);
        if bad {
            rejected.push(t);
        } else {
            out.push(t);
        }
    }
    if out.is_empty() {
        return rejected.into_iter().take(1).collect();
    }
    out
}

/// 带当前候选上下文的解析入口（request 线程用），老 `parse_completions` 保留给单测。
fn parse_completions_with_context(raw: &str, history: &str, top: &[String]) -> Vec<String> {
    refine_completions(parse_completions(raw, history), history, top)
}

/// fix50：流式单行准入。与 `refine_completions` 同一套判据（不回落脏行），
/// 保证增量显示的行与最终完整结果同口径，不会把编号/复述/碎片尾先亮出来再撤掉。
fn accept_stream_line(line: &str, history: &str, top: &[String]) -> Option<String> {
    let t = parse_completions(line, history).into_iter().next()?;
    let bad = top.iter().any(|c| c == &t)
        || is_fragment_tail(&t)
        || time_conflict(history, &t)
        || echo_history(history, &t);
    if bad {
        None
    } else {
        Some(t)
    }
}

fn log(msg: &str) {
    write_temp_log("weasel_ai.log", &format!("{} {}", now_str(), msg));
}

/// 第143次：借鉴外部输入法「候选生成分阶段耗时埋点」的**机制**（只学机制不抄代码），
/// 给本地 AI 候选链路补一条同职责的分阶段汇总，用于在 `weasel_ai.log` 里定位
/// latest/partial/instant 三级回落到底卡在哪一段：
///   ttfb（连接+首字节）→ first_line（首行合法续写，partial 当帧可显示）
///   → parse（完整结果解析）→ commit（写入 latest 槽）→ total
/// 纯日志：不参与任何判定、不改变请求时序；未到达的阶段用 `-` 表示。
fn ai_phase_summary(
    signature: &str,
    prompt_chars: usize,
    ttfb_ms: Option<u128>,
    first_line_ms: Option<u128>,
    parse_ms: Option<u128>,
    commit_ms: Option<u128>,
    total_ms: u128,
    partial_cands: usize,
    final_cands: usize,
    outcome: &str,
) -> String {
    fn ms(v: Option<u128>) -> String {
        v.map(|x| x.to_string()).unwrap_or_else(|| "-".to_string())
    }
    // 签名只留末段，避免把用户已上屏前文完整写进日志。
    let tail = signature.rsplit('|').next().unwrap_or(signature);
    format!(
        "AI Q sig={tail} len={prompt_chars} | ttfb/first-line/parse/commit/total={}/{}/{}/{}/{}ms | cands partial={partial_cands}/final={final_cands} | outcome={outcome}",
        ms(ttfb_ms), ms(first_line_ms), ms(parse_ms), ms(commit_ms), total_ms
    )
}

/// 公共日志写入：追加到 `%TEMP%/<name>`（fix32 从各模块重复实现中抽出；
/// fix79 进一步统一到 `weasel_core::util::write_temp_log`，一处实现全仓复用）。
/// 出错静默忽略（日志失败绝不影响输入法主流程）。
pub(crate) fn write_temp_log(name: &str, msg: &str) {
    weasel_core::util::write_temp_log(name, msg);
}

fn now_str() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_prefix_is_distinct_from_command() {
        let a = ai_token("你好世界");
        assert!(is_ai_token(&a));
        assert!(!command_direct_token(&a));
        assert_eq!(text_from_token(&a), "你好世界");
    }

    fn command_direct_token(s: &str) -> bool {
        s.starts_with("\x01CMD|")
    }

    #[test]
    fn parse_completions_takes_up_to_three_distinct_lines() {
        let v = parse_completions("1. 明天见\n2. 明天再说吧\n- 明天见\n3. 后天见\n4. 多余的一条", "");
        assert_eq!(v, vec!["明天见", "明天再说吧", "后天见"]);
        assert!(parse_completions("", "").is_empty());
        assert!(parse_completions("这是错误的输入，应为测试", "").is_empty());
    }

    #[test]
    fn dedup_strips_echoed_history_prefix_not_natural_single_char() {
        // 用户报的 bug：已上屏「明天上午」，模型复述成「明天上午放假吧」→ 裁成「放假吧」。
        assert_eq!(
            dedup_against_history("明天上午放假吧", "昨天我明天上午"),
            Some("放假吧".to_string())
        );
        // 完整复述整条前文 → 丢弃。
        assert_eq!(dedup_against_history("明天上午", "我明天上午"), None);
        assert_eq!(dedup_against_history("明天上午。", "我明天上午"), None);
        // 单字重叠是自然接续，不能裁：「上」+「上海见」。
        assert_eq!(
            dedup_against_history("上海见", "明天上"),
            Some("上海见".to_string())
        );
        // 无重叠原样保留。
        assert_eq!(
            dedup_against_history("改天再聊", "明天上午"),
            Some("改天再聊".to_string())
        );
        // 空前文不裁。
        assert_eq!(dedup_against_history("明天见", ""), Some("明天见".to_string()));
    }

    #[test]
    fn parse_completions_strips_history_echo() {
        let v = parse_completions("明天上午放假吧\n明天上午去公园\n后天见", "我今天明天上午");
        assert_eq!(v, vec!["放假吧", "去公园", "后天见"]);
    }

    #[test]
    fn sanitize_rejects_teacher_voice_and_accepts_simple_completion() {
        assert!(sanitize("提扫额是错误的输入，应为调整色温").is_none());
        assert_eq!(sanitize("“明天见”").as_deref(), Some("明天见"));
        assert_eq!(sanitize("这个问题我还得再确认一下").as_deref(), Some("这个问题我还得再确认一下"));
    }

    #[test]
    fn sentence_end_starts_new_round_but_comma_does_not() {
        // 句末标点结束一轮；句中逗号/顿号仍属同一句，要带着前文续写。
        assert!(is_sentence_end("我明天去。"));
        assert!(is_sentence_end("真的吗？"));
        assert!(is_sentence_end("好的！"));
        assert!(!is_sentence_end("我今天，"));
        assert!(!is_sentence_end("甲乙、"));
        let mut h = String::new();
        push_history(&mut h, "今天天气不错");
        push_history(&mut h, "我们出去走走");
        assert_eq!(h, "今天天气不错我们出去走走");
        push_history(&mut h, "，"); // 逗号不清空
        assert_eq!(h, "今天天气不错我们出去走走，");
        push_history(&mut h, "好的。"); // 句末清空
        assert!(h.is_empty());
    }

    #[test]
    fn history_is_capped_to_tail() {
        let mut h = String::new();
        for _ in 0..40 {
            push_history(&mut h, "一二三四五");
        }
        assert_eq!(h.chars().count(), HISTORY_LIMIT);
    }

    #[test]
    fn prompt_and_signature_include_history_and_top_candidates() {
        let top = vec!["天气".to_string(), "天气不错".to_string()];
        let p = build_prompt("昨天我去了公园", "tq", &top);
        assert!(p.contains("昨天我去了公园"));
        assert!(p.contains("tq"));
        assert!(p.contains("天气、天气不错"));
        let sig = build_signature("昨天我去了公园", "tq", &top);
        assert!(sig.contains("昨天我去了公园"));
        assert_ne!(sig, build_signature("换个话题", "tq", &top));
    }

    /// fix75：首选候选并入续写上文，模型/联想明确接着「即将上屏」内容写。
    #[test]
    fn fix75_effective_context_merges_first_candidate() {
        let top = vec!["天气".into(), "天气不错".into()];
        let (h, rest) = effective_context("今天", &top, true);
        assert_eq!(h, "今天天气");
        assert_eq!(rest, vec!["天气不错"]);
        // 上屏后（非组字）不重复拼候选。
        let (h2, rest2) = effective_context("今天天气", &top, false);
        assert_eq!(h2, "今天天气");
        assert_eq!(rest2, top);
        // history 尾部已含首选时不重复拼接。
        let (h3, _) = effective_context("今天天气", &top, true);
        assert_eq!(h3, "今天天气");
    }

    /// fix75：首选上屏后结转贴合的续写，裁掉复述前缀与碎片。
    #[test]
    fn fix75_carry_over_keeps_continuation_and_drops_repetition() {
        let prev = vec!["真不错".into(), "今天天气真不错".into(), "啊".into()];
        assert_eq!(carry_over_texts(&prev, "今天天气"), vec!["真不错"]);
    }

    #[test]
    fn prompt_with_context_adds_time_and_scenarios_as_soft_hints() {
        let top = vec!["放假".to_string()];
        let p = build_prompt_with_context("明天", "rq", &top, "时间：12月22日 周二 下午（仅参考）", "IT行业,日常聊天");
        assert!(p.contains("时间：12月22日"));
        assert!(p.contains("IT行业,日常聊天"));
        assert!(p.contains("别硬套"));
        // 软上下文为空时与旧 prompt 完全等价（向后兼容）。
        assert_eq!(
            build_prompt_with_context("明天", "rq", &top, "", ""),
            build_prompt("明天", "rq", &top)
        );
    }

    /// fix46/fix50b：用户消息必须保持紧凑（每多 1 个 token ≈ 多 19ms 预填充等待）。
    /// 守两件事：五个语义字段（前文/编码/候选/时间/尾指令）都在；冗长修饰语没有回流。
    /// fix50b 把系统提示词里已声明过的括号说明从用户消息里去掉，首 token 实测提前约 380ms。
    #[test]
    fn compact_prompt_keeps_fields_and_drops_verbose_phrases() {
        let top = vec!["北京".to_string(), "比较".to_string()];
        let p = build_prompt_with_context("我们明天上午要去", "bj", &top, "时间：12月25日 周五 深夜（仅参考）", "");
        assert!(p.contains("我们明天上午要去"));
        assert!(p.contains("编码：bj"));
        assert!(p.contains("候选：北京、比较"));
        assert!(p.contains("时间：12月25日"));
        assert!(p.ends_with("续写："), "尾指令应精简为续写：{p}");
        for verbose in ["这些字已在屏幕上", "续写里绝对不要重复", "当前输入编码", "只给出紧接其后的全新内容",
                        "已上屏前文（已在屏幕上，勿重复）", "只写后面的全新内容（3条）"] {
            assert!(!p.contains(verbose), "冗长文案回流会拖慢每次补全: {verbose}");
        }
        assert!(p.chars().count() < 90, "紧凑用户消息应 < 90 字符（含 80 字前文上限时另计）");
        // 空前文/空候选也要有占位，不能出现两个连续换行导致字段错位。
        let q = build_prompt("", "wm", &[]);
        assert!(q.contains("前文：无"));
        assert!(q.contains("候选：无"));
        assert!(!q.contains("\n\n"), "空字段不得产生连续换行: {q:?}");
    }

    #[test]
    fn time_context_has_date_weekday_period_and_festival() {
        // 1797940800 = 2026-12-22 20:00 +08（由 `date -u -d '2026-12-22 12:00:00' +%s` 取得）。
        let ctx = build_time_context_at(1797940800);
        assert!(ctx.starts_with("时间：12月22日"), "紧凑格式: {ctx}");
        assert!(ctx.contains("周二"));
        assert!(ctx.contains("仅参考"));
        // 平安夜 12-24 还有 2 天，带天数+节日名。
        assert!(ctx.contains("2天后平安夜"), "节日提示: {ctx}");
        // 当天节日写「今天是…」。
        let xmas = build_time_context_at(1798164000); // 2026-12-25 02:00 +08
        assert!(xmas.contains("12月25日"), "{xmas}");
        assert!(xmas.contains("周五"), "{xmas}");
        assert!(xmas.contains("今天是圣诞节"), "{xmas}");
        assert!(!xmas.contains("仅作表达参考"), "长修饰语不得回流: {xmas}");
    }

    #[test]
    fn invalidate_pending_rejects_late_result() {
        let rt = AiRuntime::default();
        let sig = "前文|qq|候选";
        let seq = rt.seq.fetch_add(1, Ordering::SeqCst) + 1;
        *rt.latest.lock().unwrap() = Some(AiCompletion {
            texts: vec!["放假吧".to_string()],
            tokens: vec![ai_token("放假吧")],
            session: 7,
            signature: sig.to_string(),
            created: Instant::now(),
            seq,
            instant: false,
        });
        // 翻页前：结果可取。
        assert!(rt.take(7, sig).is_some());
        // 用户翻页/移动高亮 → 抬高水位，晚到的旧结果必须被拒。
        rt.invalidate_pending();
        assert!(rt.take(7, sig).is_none());
    }

    #[test]
    fn signature_page_key_distinguishes_pages() {
        let top = vec!["a".to_string()];
        assert_ne!(
            build_signature_with_page("h", "qq", &top, "p1"),
            build_signature_with_page("h", "qq", &top, "p2")
        );
        assert_eq!(
            build_signature_with_page("h", "qq", &top, "p1"),
            build_signature_with_page("h", "qq", &top, "p1")
        );
    }

    #[test]
    fn ai_files_ready_rejects_missing_model() {
        let exe = std::env::current_exe().unwrap().to_string_lossy().to_string();
        let missing = "C:/__wb_test_missing__/Qwen3.5-9B-Q4_K_M.gguf";
        assert!(ai_files_ready(&exe, &exe, false), "文件都存在应启用");
        assert!(
            !ai_files_ready(&exe, missing, false),
            "模型文件被删但配置残留时必须禁用，避免反复超时"
        );
        assert!(!ai_files_ready("", &exe, false), "空 bin 必须禁用");
        assert!(
            ai_files_ready(&exe, missing, true),
            "外部 mock 探针显式允许缺失文件时可启用"
        );
    }

    #[test]
    fn health_ok_requires_200_and_ok_status() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            for response in [
                "HTTP/1.1 200 OK\r\nContent-Length: 15\r\n\r\n{\"status\":\"ok\"}",
                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n",
            ] {
                let (mut s, _) = listener.accept().unwrap();
                let mut req = [0u8; 256];
                let _ = s.read(&mut req);
                let _ = s.write_all(response.as_bytes());
                let _ = s.flush();
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        });
        assert!(health_ok(port), "/health 返回 200 ok 应就绪");
        assert!(!health_ok(port), "/health 返回 503 不得视为就绪");
        h.join().unwrap();
    }

    /// 预热就绪后 request() 立刻放行；未就绪时不消耗 min_interval / 失败冷却。
    #[test]
    fn prewarm_readiness_gates_request() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut s, _) = listener.accept().unwrap();
                let mut req = [0u8; 256];
                let _ = s.read(&mut req);
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 15\r\n\r\n{\"status\":\"ok\"}",
                );
                let _ = s.flush();
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        });
        let mut rt = AiRuntime::default();
        rt.port = port;
        rt.enabled = true;
        // 单测不得拉起真实模型：清掉 from_env 读到的 bin/model，只用本地 mock 端口。
        rt.bin.clear();
        rt.model.clear();
        rt.min_interval = Duration::from_secs(60);
        rt.prewarm();
        // 预热线程将 /health 探活后置 ready=true；下一次 request 不应被 60s 节流挡住。
        for _ in 0..20 {
            if rt.ready.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(rt.ready.load(Ordering::SeqCst), "预热应把 ready 置位");
        rt.request(1, "sig|aaa|".into(), "prompt".into(), String::new(), vec![]);
        assert!(
            rt.last_request.lock().unwrap().is_some(),
            "就绪后 request 应真正发出（不被 min_interval 挡住）"
        );
        h.join().unwrap();
    }

    /// fix31：未就绪时 request() 不得在主线程探测 /health（否则挂起的推理服务
    /// 会用 200ms connect + 500ms read 超时堵住管道主循环）。
    #[test]
    fn request_never_probes_health_on_main_thread() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut rt = AiRuntime::default();
        rt.enabled = true;
        rt.port = port;
        rt.ready.store(false, Ordering::SeqCst);
        let t0 = Instant::now();
        rt.request(1, "sig|aaa|".into(), "prompt".into(), String::new(), vec![]);
        assert!(
            t0.elapsed() < Duration::from_millis(100),
            "未就绪的 request 应立刻返回，实测 {:?}",
            t0.elapsed()
        );
        assert!(rt.last_request.lock().unwrap().is_none());
        drop(listener);
    }

    #[test]
    fn model_basename_compare_for_switch() {
        assert_eq!(super::basename_lower("C:/Users/x/Qwen3.5-9B-Q4_K_M.gguf"), "qwen3.5-9b-q4_k_m.gguf");
        assert_eq!(super::basename_lower(r"E://m//Qwen4-35B-A3B-UD-IQ4_XS-00001-of-00002.gguf"), "qwen4-35b-a3b-ud-iq4_xs-00001-of-00002.gguf");
        // 空 model 不触发“不同模型”重启（单测 mock 场景）
        assert!(super::running_model_matches(1, ""));
    }

    #[test]
    fn qwen4_model_args_auto_and_override() {
        // 非 Qwen4（现用 Qwen3.5-9B）不追加参数，保持原行为
        assert!(super::effective_model_args("C:/x/Qwen3.5-9B-Q4_K_M.gguf", &[]).is_empty());
        // Qwen4 UD-IQ4_XS：engram 放 CPU + 前 24 层专家放 CPU + 关思考
        let a = super::effective_model_args("E:/m/Qwen4-35B-A3B-UD-IQ4_XS-00001-of-00002.gguf", &[]);
        assert!(a.contains(&"--lazy-mode".to_string()));
        assert!(a.contains(&"per_layer_token_embd=CPU".to_string()));
        assert!(a.contains(&"--n-cpu-moe".to_string()));
        assert!(a.contains(&"--reasoning".to_string()));
        assert!(!a.contains(&"--min-p".to_string()), "IQ4 不加防循环采样惩罚");
        // IQ2 小量化附加防循环采样
        let b = super::effective_model_args("D:/m/Qwen4-35B-A3B-UD-IQ2_XXS.gguf", &[]);
        assert!(b.contains(&"--min-p".to_string()));
        assert!(b.contains(&"--presence-penalty".to_string()));
        // 配置 model_args 优先（原样使用）
        let cfg = vec!["--n-cpu-moe".to_string(), "16".to_string()];
        assert_eq!(super::effective_model_args("Qwen4-x.gguf", &cfg), cfg);
        // 模型文件不存在时 ai_files_ready 必须返回 false（防呆：模型被删后别留下 enabled 配置）
        assert!(!super::ai_files_ready("C:/Windows/notepad.exe", "Z:/__nope__/m-00001-of-00002.gguf", false));
    }

    // ==================== fix48：快通道与结果过滤 ====================
    #[test]
    fn instant_fallback_is_replaced_by_model_result() {
        let mut rt = AiRuntime::default();
        rt.enabled = true;
        rt.instant_enabled = true;
        let sig = "前文|qq|候选".to_string();
        rt.set_instant(
            7,
            sig.clone(),
            vec!["天气真不错".to_string(), "有什么安排".to_string()],
        );
        let got = rt.take_display(7, &sig).expect("联想行应立即可取");
        assert!(got.instant);
        assert_eq!(got.texts, vec!["天气真不错", "有什么安排"]);
        // take() 只认模型结果：联想行绝不能被误判成「已有结果」而吞掉真实请求。
        assert!(rt.take(7, &sig).is_none());
        let seq = rt.seq.fetch_add(1, Ordering::SeqCst) + 1;
        *rt.latest.lock().unwrap() = Some(AiCompletion {
            texts: vec!["街上人好多".to_string()],
            tokens: vec![ai_token("街上人好多")],
            session: 7,
            signature: sig.clone(),
            created: Instant::now(),
            seq,
            instant: false,
        });
        let got = rt.take_display(7, &sig).unwrap();
        assert!(!got.instant, "模型结果到达后必须优先替换联想行");
        assert_eq!(got.texts, vec!["街上人好多"]);
        assert!(rt.take_display(8, &sig).is_none(), "会话不符不得回落");
        rt.clear();
        assert!(rt.take_display(7, &sig).is_none(), "clear 应同时清两路");
    }

    #[test]
    fn refine_completions_drops_fragments_duplicates_and_conflicts() {
        let top = vec!["放假".to_string()];
        let texts = vec![
            "放假".to_string(),             // 与当前候选完全相同
            "挺好的".to_string(),           // 碎片收尾
            "昨天再说吧".to_string(),       // 与前文「明天」时间冲突
            "我们明天上午真好".to_string(), // 整体复述前文
            "出去走走吧".to_string(),
        ];
        assert_eq!(
            refine_completions(texts, "我们明天上午", &top),
            vec!["出去走走吧".to_string()]
        );
    }

    #[test]
    fn refine_completions_keeps_one_when_all_rejected() {
        // 全被拒也要留 1 条：宁可保留原文，也不能让 AI 行直接消失。
        let v = parse_completions_with_context("挺好的\n放假", "我们今天", &["放假".to_string()]);
        assert_eq!(v.len(), 1, "{v:?}");
    }

    // ==================== fix49：删除候选按来源隔离 ====================
    #[test]
    fn suppress_text_removes_only_that_display_row() {
        let mut rt = AiRuntime::default();
        rt.enabled = true;
        rt.instant_enabled = true;
        let sig = "前文|dddd|大厦".to_string();
        let texts = vec!["圣诞快乐".to_string(), "记得吃苹果".to_string()];
        rt.set_instant(7, sig.clone(), texts.clone());
        assert_eq!(rt.take_display(7, &sig).unwrap().texts.len(), 2);
        // 用户按 Ctrl+Shift+数字 删掉第 1 条联想行：只少这一条。
        rt.suppress_text(7, &sig, "圣诞快乐");
        let got = rt.take_display(7, &sig).unwrap();
        assert_eq!(got.texts, vec!["记得吃苹果"]);
        assert_eq!(got.tokens, vec![ai_token("记得吃苹果")], "token 必须同步裁");
        // 下一次轮询重建联想行时，被删的那条不能回来。
        rt.set_instant(7, sig.clone(), texts);
        assert_eq!(rt.take_display(7, &sig).unwrap().texts, vec!["记得吃苹果"]);
        // 会话不符的压制不生效；签名变化即失效（新上下文可正常出联想行）。
        let sig2 = "前文|dddd|套套".to_string();
        rt.set_instant(7, sig2.clone(), vec!["圣诞快乐".to_string()]);
        assert_eq!(rt.take_display(7, &sig2).unwrap().texts, vec!["圣诞快乐"]);
    }

    #[test]
    fn suppress_text_also_filters_late_model_result() {
        let mut rt = AiRuntime::default();
        rt.enabled = true;
        rt.instant_enabled = true;
        let sig = "前文|dddd|大厦".to_string();
        rt.suppress_text(7, &sig, "街上人好多");
        let seq = rt.seq.fetch_add(1, Ordering::SeqCst) + 1;
        *rt.latest.lock().unwrap() = Some(AiCompletion {
            texts: vec!["街上人好多".to_string(), "外面好冷不想出门了".to_string()],
            tokens: vec![ai_token("街上人好多"), ai_token("外面好冷不想出门了")],
            session: 7,
            signature: sig.clone(),
            created: Instant::now(),
            seq,
            instant: false,
        });
        let got = rt.take_display(7, &sig).unwrap();
        assert_eq!(got.texts, vec!["外面好冷不想出门了"]);
        assert_eq!(got.tokens, vec![ai_token("外面好冷不想出门了")]);
    }

    // ==================== fix50：流式首条候选 ====================
    #[test]
    fn extract_sse_deltas_handles_chunked_prefix_and_split_utf8() {
        // chunk 的 hex 长度行可能粘在 data 行前部，find("data: ") 必须能取到。
        let line = "data: {\"choices\":[{\"delta\":{\"content\":\"圣诞\"}}]}\n\n";
        let chunk = format!("1a\r\n{line}\r\n");
        let mut pending = Vec::new();
        assert_eq!(extract_sse_deltas(chunk.as_bytes(), &mut pending), vec!["圣诞"]);

        // 中文 UTF-8 被 read 边界切断时，整行凑齐后才解码，不能出现替换字符。
        let full = "data: {\"choices\":[{\"delta\":{\"content\":\"圣诞快乐呀\"}}]}\n";
        let b = full.as_bytes();
        let cut = b.len() - 12;
        let mut pending2 = Vec::new();
        let mut out = extract_sse_deltas(&b[..cut], &mut pending2);
        out.extend(extract_sse_deltas(&b[cut..], &mut pending2));
        assert_eq!(out, vec!["圣诞快乐呀"]);
        assert!(!out[0].contains('\u{fffd}'));
    }

    #[test]
    fn accept_stream_line_uses_same_filters_as_final_result() {
        let top = vec!["大厦".to_string()];
        assert_eq!(accept_stream_line("1. 圣诞快乐呀", "今天", &top), Some("圣诞快乐呀".to_string()));
        // 与当前候选重复 / 虚词碎片尾，与 refine_completions 同口径拒绝，且不回落脏行。
        assert_eq!(accept_stream_line("大厦", "今天", &top), None);
        assert_eq!(accept_stream_line("我们出去的", "今天", &top), None);
    }

    #[test]
    fn partial_shows_before_full_result_without_blocking_new_requests() {
        let mut rt = AiRuntime::default();
        rt.enabled = true;
        rt.instant_enabled = true;
        let sig = "前文|dddd|大厦";
        let seq = rt.seq.fetch_add(1, Ordering::SeqCst) + 1;
        rt.set_partial(7, sig, vec!["圣诞快乐呀".to_string()], seq);
        let got = rt.take_display(7, sig).unwrap();
        assert_eq!(got.texts, vec!["圣诞快乐呀"]);
        assert!(!got.instant, "流式行必须标成 AI补全，不是联想");
        // 增量槽不参与 take()，ai_poll_response 的「是否要发请求」判断不受污染。
        assert!(rt.take(7, sig).is_none());

        // 完整结果到达后优先取完整 3 条。
        *rt.latest.lock().unwrap() = Some(AiCompletion {
            texts: vec!["圣诞快乐呀".to_string(), "天气真冷啊".to_string()],
            tokens: vec![ai_token("圣诞快乐呀"), ai_token("天气真冷啊")],
            session: 7,
            signature: sig.to_string(),
            created: Instant::now(),
            seq,
            instant: false,
        });
        assert_eq!(rt.take_display(7, sig).unwrap().texts.len(), 2);
    }

    #[test]
    fn partial_respects_invalidation_and_single_row_suppression() {
        let mut rt = AiRuntime::default();
        rt.enabled = true;
        let sig = "前文|dddd|大厦";
        let seq = rt.seq.fetch_add(1, Ordering::SeqCst) + 1;
        rt.set_partial(7, sig, vec!["街上人好多".to_string()], seq);
        rt.suppress_text(7, sig, "街上人好多");
        assert!(rt.take_display(7, sig).is_none());

        // 翻页/继续打字抬水位后，旧流式请求的晚到增量不得复活。
        let seq2 = rt.seq.fetch_add(1, Ordering::SeqCst) + 1;
        rt.invalidate_pending();
        write_partial_slot(&rt.partial, &rt.suppressed, &rt.min_seq, 7, sig, vec!["旧结果回来".to_string()], seq);
        assert!(rt.partial_result(7, sig).is_none());
        let seq3 = rt.seq.fetch_add(1, Ordering::SeqCst) + 1;
        rt.set_partial(7, sig, vec!["新结果可见".to_string()], seq3);
        assert_eq!(rt.partial_result(7, sig).unwrap().texts, vec!["新结果可见"]);
        assert!(seq3 > seq2);
    }

    #[test]
    fn ai_phase_summary_covers_all_stages() {
        let s = ai_phase_summary("前文|dddd|大厦", 56, Some(21), Some(160), Some(980),
                                 Some(981), 982, 1, 3, "ok");
        // 签名只留末段，不把已上屏前文写进日志
        assert!(s.starts_with("AI Q sig=大厦 len=56 | "), "{s}");
        assert!(s.contains("ttfb/first-line/parse/commit/total=21/160/980/981/982ms"), "{s}");
        assert!(s.contains("cands partial=1/final=3"), "{s}");
        assert!(s.ends_with("outcome=ok"), "{s}");
        // 未到达的阶段用 -，便于一眼看出卡在哪一段
        let s2 = ai_phase_summary("sig", 10, Some(15), None, None, None, 9000, 0, 0, "failed");
        assert!(s2.contains("=15/-/-/-/9000ms"), "{s2}");
        assert!(s2.ends_with("outcome=failed"), "{s2}");
    }
}