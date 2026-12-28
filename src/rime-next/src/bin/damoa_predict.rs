//! `damoa-predict` —— 五笔98的**本地联想**工具（独立 exe）。
//!
//! 设计目标：上屏后立刻给「下一个词」的建议，**全程本地、零网络**。
//! 这一版只做**字面联想**（按「上一个词的尾字」查以该字开头的词），
//! 不依赖语料统计；同时把**本地模型接口**留在这里，将来接本地 LLM 时
//! 只需要替换 `serve` 里的排序逻辑，索引格式与调用方都不用动。
//!
//! ## 子命令
//!
//! ```text
//! damoa-predict build  <dict.yaml> <out.idx>   从词库生成联想索引
//! damoa-predict lookup <out.idx> <字>          查某个字的联想词（调试用）
//! damoa-predict serve  <out.idx>               本地模型接口（stdio / JSON 行协议）
//! ```
//!
//! ## 索引格式（纯文本，一行一个 key，方便人工检查）
//!
//! ```text
//! # damoa-predict idx v1
//! 你\t你好 你们 你的 ...
//! ```
//!
//! key = 上一个词的**尾字**；value = **以该字开头**的词，按词频降序、空格分隔。
//!
//! ## 为什么按「尾字 → 首字」而不是「词 → 词」
//!
//! 真正的词-词联想（「你好」→「吗」）需要**语料统计二元共现**，
//! 而随包只有词库、没有句子语料。字面联想（「你」→「你好/你们」）不需要语料，
//! 命中率在日常输入里也不低：打完一个词，下一个词多半是「同一字开头」的常用词
//! （「中」→「中国/中心」、「工」→「工作/公司」）。
//!
//! 将来若要升级成语料级联想，**索引格式加一列 `prev_word` 即可**，
//! `lookup`/`serve` 的接口不用改 —— 这是把「模型接口」先留出来的意义。

use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::Path;

/// 每个尾字最多保留多少条联想词。20 条够翻两页，再多人也不会看。
const MAX_PER_KEY: usize = 20;
/// 联想词的长度范围：1 字太碎、6 字以上极少作为「下一个词」。
const MIN_WORD_LEN: usize = 2;
const MAX_WORD_LEN: usize = 4;

/// 明显是专有名词/机构名的词尾 —— 词库里这类词（尤其股票名）词频很高，
/// 但它们几乎不会是用户「打完一个字后想接的词」。
/// 实测未过滤时「中」的前 20 条里有 12 条是「中宝股份」「中纺投资」这种。
const ORG_SUFFIXES: &[&str] = &[
    "股份", "公司", "集团", "大学", "学院", "医院", "银行", "证券", "基金",
    "国际", "科技", "有限", "控股", "投资", "中心", "协会", "研究院", "交易所",
];

/// 联想打分：**字数越短越优先**，再按词频。
///
/// 为什么不用纯词频：词频最高的往往是长专有名词（「中国共产党」501939 分），
/// 而联想场景想要的是「你好/你们/中国/工作」这种 2~3 字的日常词。
/// 每多一个字打 0.55 折，等于把 2 字词的权重大幅提前。
/// 第二个字是这些虚词/代词的词，多半是语料切出来的碎片（「你可以」「中不」「中就」），
/// 不是真词。真词的第二字极少是虚词（「中国」「中心」「工作」都不是）。
const FUNCTION_CHARS: &[char] = &[
    '的', '了', '是', '不', '就', '都', '把', '在', '会', '能', '有', '要', '和', '与', '也',
    '还', '又', '很', '太', '更', '最', '之', '其', '而', '或', '但', '却', '呢', '吗', '吧',
];

fn is_fragment(chars: &[char]) -> bool {
    chars.len() >= 2 && FUNCTION_CHARS.contains(&chars[1])
}

fn score(word: &str, weight: i64) -> f64 {
    let len = word.chars().count() as f64;
    let penalty = 1.0 + (len - 2.0).max(0.0) * 0.55;
    weight as f64 / penalty
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        usage();
        std::process::exit(2);
    }
    let result = match args[0].as_str() {
        "build" => {
            if args.len() < 3 {
                usage();
                std::process::exit(2);
            }
            cmd_build(&args[1], &args[2])
        }
        "lookup" => {
            if args.len() < 3 {
                usage();
                std::process::exit(2);
            }
            cmd_lookup(&args[1], &args[2])
        }
        "serve" => {
            if args.len() < 2 {
                usage();
                std::process::exit(2);
            }
            cmd_serve(&args[1])
        }
        other => {
            eprintln!("未知子命令: {other}");
            usage();
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        eprintln!("[damoa-predict] 出错: {e}");
        std::process::exit(1);
    }
}

fn usage() {
    eprintln!(
        "damoa-predict —— 五笔98本地联想工具\n\
         \n\
         用法:\n\
         \x20 damoa-predict build  <dict.yaml> <out.idx>   从词库生成联想索引\n\
         \x20 damoa-predict lookup <out.idx> <字>          查某个字的联想词\n\
         \x20 damoa-predict serve  <out.idx>               本地模型接口（stdio）\n"
    );
}

// ---------------------------------------------------------------- build

/// 从 `*.dict.yaml` 生成联想索引。
///
/// 只认 `text\tcode\tweight` 三列（本仓库词库都是这个格式），
/// 跳过 `#` 注释、`---`/`...` 之间的元数据、以及列数不足的行。
fn cmd_build(dict_path: &str, out_path: &str) -> io::Result<()> {
    let text = fs::read_to_string(dict_path)?;
    // key = 首字（即「上一个词的尾字」），value = (词, weight)
    let mut groups: HashMap<char, Vec<(String, i64)>> = HashMap::new();
    let mut total = 0usize;
    let mut kept = 0usize;

    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') || line == "---" || line == "..." {
            continue;
        }
        let mut cols = line.split('\t');
        let Some(word) = cols.next() else { continue };
        let _code = cols.next();
        let weight: i64 = cols.next().and_then(|w| w.trim().parse().ok()).unwrap_or(0);
        total += 1;

        let chars: Vec<char> = word.chars().collect();
        if chars.len() < MIN_WORD_LEN || chars.len() > MAX_WORD_LEN {
            continue;
        }
        // 只收纯中文（词库里混着英文/符号词条，联想用不上）
        if !chars.iter().all(|c| ('\u{4e00}'..='\u{9fff}').contains(c)) {
            continue;
        }
        // 排除机构/专有名词（词尾命中黑名单）
        if ORG_SUFFIXES.iter().any(|suf| word.ends_with(suf)) {
            continue;
        }
        // 排除语料碎片（第二字是虚词）
        if is_fragment(&chars) {
            continue;
        }
        let head = chars[0];
        // 已经在同组的重复词不加两遍（词库偶尔同词多码）
        let bucket = groups.entry(head).or_default();
        if bucket.iter().any(|(w, _)| w == word) {
            continue;
        }
        bucket.push((word.to_string(), weight));
        kept += 1;
    }

    // 每组按词频降序、截断
    let mut out = String::with_capacity(kept * 24);
    out.push_str("# damoa-predict idx v1\n");
    out.push_str("# 格式: <尾字>\t<以该字开头的词，按词频降序，空格分隔>\n");
    let mut keys: Vec<char> = groups.keys().copied().collect();
    keys.sort();
    let mut emitted = 0usize;
    for k in keys {
        let bucket = match groups.get_mut(&k) {
            Some(b) => b,
            None => continue,
        };
        bucket.sort_by(|a, b| {
            score(&b.0, b.1)
                .partial_cmp(&score(&a.0, a.1))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        bucket.truncate(MAX_PER_KEY);
        if bucket.is_empty() {
            continue;
        }
        out.push(k);
        out.push('\t');
        for (i, (w, _)) in bucket.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            out.push_str(w);
        }
        out.push('\n');
        emitted += bucket.len();
    }
    if let Some(dir) = Path::new(out_path).parent() {
        if !dir.as_os_str().is_empty() {
            fs::create_dir_all(dir)?;
        }
    }
    fs::write(out_path, out)?;
    println!(
        "[build] 词条 {total} 条 → 收进联想 {kept} 条 / {emitted} 项，覆盖 {} 个尾字 → {out_path}",
        groups.values().filter(|v| !v.is_empty()).count()
    );
    Ok(())
}

// ---------------------------------------------------------------- lookup

fn cmd_lookup(idx_path: &str, key: &str) -> io::Result<()> {
    let map = load_idx(idx_path)?;
    let Some(ch) = key.chars().next() else {
        eprintln!("[lookup] 需要一个字");
        return Ok(());
    };
    match map.get(&ch) {
        Some(words) => {
            println!("{} → {} 条", ch, words.len());
            for (i, w) in words.iter().enumerate() {
                println!("  {:>2}. {}", i + 1, w);
            }
        }
        None => println!("{} → 无联想词", ch),
    }
    Ok(())
}

// ---------------------------------------------------------------- serve

/// 本地模型接口（stdio，一行一个 JSON）。
///
/// 请求：`{"prev":"你好"}`  —— `prev` 是刚上屏的词
/// 应答：`{"cands":["吗","们"],"source":"lexical"}`
///
/// **这是给本地模型预留的入口**：当前 `source` 恒为 `lexical`（字面联想）。
/// 将来接本地 LLM 时，在这一层做重排（把 `cands` 按模型打分排序）或补充生成，
/// 而**索引格式与调用方完全不用改** —— 调用方只认 `cands` 数组。
fn cmd_serve(idx_path: &str) -> io::Result<()> {
    let map = load_idx(idx_path)?;
    eprintln!(
        "[serve] 已加载 {} 个尾字；stdio 就绪（一行一个 JSON 请求）",
        map.len()
    );
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines() {
        let line = line?;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let prev = extract_json_string(line, "prev").unwrap_or_default();
        let cands: Vec<String> = prev
            .chars()
            .last()
            .and_then(|c| map.get(&c))
            .map(|v| v.clone())
            .unwrap_or_default();
        let json = format!(
            "{{\"cands\":[{}],\"source\":\"lexical\"}}",
            cands
                .iter()
                .map(|s| format!("\"{s}\""))
                .collect::<Vec<_>>()
                .join(",")
        );
        writeln!(stdout, "{json}")?;
        stdout.flush()?;
    }
    Ok(())
}

/// 极简 JSON 取值（只处理 `"key":"value"`，不做完整解析 —— 这个工具不引依赖）。
fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let start = json.find(&pat)? + pat.len();
    let rest = &json[start..];
    let colon = rest.find(':')?;
    let after = &rest[colon + 1..];
    let q1 = after.find('"')?;
    let tail = &after[q1 + 1..];
    let q2 = tail.find('"')?;
    Some(tail[..q2].to_string())
}

// ---------------------------------------------------------------- 索引读取

fn load_idx(idx_path: &str) -> io::Result<HashMap<char, Vec<String>>> {
    let text = fs::read_to_string(idx_path)?;
    let mut map = HashMap::new();
    for line in text.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let mut parts = line.splitn(2, '\t');
        let (Some(k), Some(v)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Some(ch) = k.chars().next() else { continue };
        map.insert(ch, v.split(' ').map(str::to_string).collect());
    }
    Ok(map)
}
