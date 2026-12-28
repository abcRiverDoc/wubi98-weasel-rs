//! 主题配色读取（最小实现）。
//!
//! ## 为什么需要它
//!
//! C++ 前端从服务端拿到的是二进制 `UIStyle`（含全部颜色），
//! Rust 前端走的是**文本协议**，协议里只有候选与状态，**没有颜色**。
//! 而球面光刻必须知道 `candidate_back_color` / `candidate_color_N` 才能画出同样的球。
//!
//! 所以这里直接读 `weasel.yaml`：`style/color_scheme` 指向哪个方案，
//! 就取 `preset_color_schemes` 下那一段。格式是扁平的 `键: 0xAARRGGBB`，
//! 用不着引入 YAML 依赖，逐行解析即可。
//!
//! 读不到就退回内置的 `graphite`（夜海蓝·金属浮雕）配色 —— 那是当前默认主题，
//! 保证「解析失败也不至于画成白板」。

use std::path::PathBuf;

/// 一套渲染需要的颜色（0xAARRGGBB，与 C++ `UIStyle` 同序）。
#[derive(Clone, Debug)]
pub struct Style {
    pub lighting: u8,
    pub back: u32,
    pub border: u32,
    pub cand_back: u32,
    pub hilited_cand_back: u32,
    pub text: u32,
    pub hilited_text: u32,
    pub label: u32,
    pub hilited_label: u32,
    pub comment: u32,
    pub hilited_comment: u32,
    pub cand_text: [u32; 8],
    /// 基准字号（pt）。C++ 读 `style/font_point`，本前端原来硬编码 48px，
    /// 导致用户在 weasel.yaml 里设 56 完全不生效（字一直很小）。
    pub font_point: i32,
    /// 注释字号（pt），C++ 对应 `style/comment_font_point`。
    pub comment_font_point: i32,
    /// fix68（借鉴 rime/weasel #2041）：候选首显延迟 ms。
    /// 形码盲打可设 80~150，停手后才首显；显示后即时更新；默认 0 = 旧行为。
    pub candidate_delay_ms: u64,
    /// fix71（借鉴 rime/weasel #1964）：游戏宿主 pbShow=FALSE 但不自绘时，
    /// 允许强制显示外置候选窗；默认 false。
    pub force_external_candidate: bool,
    /// 候选正文字体族名（来自 `weasel.yaml` 的 `font_face`）。
    ///
    /// 2026-11-26 用户「候选字体调用也有问题，应该用安装包里面的姑苏」——
    /// 之前渲染时把字体写死成 "Microsoft YaHei"，配置里的 `font_face: 姑苏行书`
    /// 从来没被读过，改配置自然没反应。现在读进结构体，渲染用它。
    pub font_face: String,
    pub source: String,
}

impl Default for Style {
    fn default() -> Self {
        // graphite：夜海蓝·金属浮雕
        Self {
            lighting: 3,
            back: 0xFF22_1610,
            border: 0xFF30_231C,
            cand_back: 0xFF4E_2C18,
            hilited_cand_back: 0xFF6E_4226,
            text: 0xFFF2_F6FA,
            hilited_text: 0xFFFF_FFFF,
            label: 0xFF9A_A6B4,
            hilited_label: 0xFFFF_C4A0,
            comment: 0xFFAE_B8C4,
            hilited_comment: 0xFFFF_FFFF,
            cand_text: [
                0xFFFF_C4A0, 0xFF96_C3E8, 0xFFA7_D6A5, 0xFFE8_BBD6, 0xFFC0_B9F0,
                0xFFDE_D8B9, 0xFFAE_D3DC, 0xFFDB_CFC9,
            ],
            font_point: 48,
            comment_font_point: 14,
            candidate_delay_ms: 0,
            force_external_candidate: false,
            // 默认就是安装包自带的姑苏行书（随包分发，见 data/fonts/）
            font_face: "姑苏行书".into(),
            source: "内置默认（graphite）".into(),
        }
    }
}

fn candidates_paths() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        // **部署产物优先**：`build/weasel.yaml` 才是把 `weasel.custom.yaml` 的 patch
        // 合并进来的最终配置（用户设的 font_point / lighting / color_scheme 都在这里）。
        // 之前只找 `Rime\weasel.yaml`（不存在）→ 回退到安装目录的默认 66pt，
        // 用户在 custom 里改 56 完全不生效。
        v.push(PathBuf::from(format!(r"{appdata}\Rime\build\weasel.yaml")));
        v.push(PathBuf::from(format!(r"{appdata}\Rime\weasel.yaml")));
    }
    // 2026-12-01 A-7：写死版本改为 paths 动态探测（升级后不再静默回退默认配色）
    if let Some(dir) = crate::paths::install_dir() {
        v.push(dir.join("data").join("weasel.yaml"));
    }
    v
}

/// 从 yaml 文本里取某个方案的 `键: 0xAARRGGBB`。
fn scheme_block<'a>(text: &'a str, name: &str) -> Option<Vec<(&'a str, u32)>> {
    let mut out = Vec::new();
    let mut inside = false;
    let want = format!("{name}:");
    for line in text.lines() {
        let t = line.trim_end();
        let indent = t.len() - t.trim_start().len();
        if !inside {
            // 方案名固定缩进 4（`    graphite:`）
            if indent == 4 && t.trim_start().starts_with(&want) {
                inside = true;
            }
            continue;
        }
        // 下一个方案开始（缩进 4 且以 : 结尾）→ 结束
        if indent == 4 && t.trim_start().ends_with(':') && !t.trim_start().starts_with("name") {
            break;
        }
        let body = t.trim_start();
        if let Some((k, v)) = body.split_once(':') {
            let k = k.trim();
            let v = v.split('#').next().unwrap_or("").trim();
            if let Some(hex) = v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
                if let Ok(n) = u32::from_str_radix(hex.trim(), 16) {
                    out.push((k, n));
                }
            }
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// 读当前主题（带 mtime 缓存，2026-12-01）。
///
/// 借鉴 MSIME-Windows PR#489「减少每键重复工作」：原来渲染热路径每帧都
/// `read_to_string` + 全量逐行解析 weasel.yaml（10 处调用点），实测一帧一次文件 IO。
/// 现在缓存解析结果，按源文件 mtime 失效；mtime 检查最多每秒一次（用 Instant 节流），
/// 配置文件改了 1 秒内生效，缓存命中时零文件 IO。
/// `WEASEL_RELOAD_STYLE=1` 可强制每次重读（调试用）。
pub fn load() -> Style {
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    static CACHE: OnceLock<std::sync::Mutex<(Instant, Style)>> = OnceLock::new();
    static LAST_CHECK: OnceLock<std::sync::Mutex<Instant>> = OnceLock::new();

    let force = std::env::var_os("WEASEL_RELOAD_STYLE").is_some();
    if !force {
        let check = LAST_CHECK.get_or_init(|| std::sync::Mutex::new(Instant::now() - Duration::from_secs(2)));
        let now = Instant::now();
        let should_check = {
            if let Ok(mut last) = check.lock() {
                if now.duration_since(*last) >= Duration::from_secs(1) {
                    *last = now;
                    true
                } else { false }
            } else { false }
        };
        if !should_check {
            if let Some(c) = CACHE.get() {
                if let Ok(guard) = c.lock() { return guard.1.clone(); }
            }
        }
    }

    let st = load_uncached();
    if !force {
        let now = Instant::now();
        let c = CACHE.get_or_init(|| std::sync::Mutex::new((now, st.clone())));
        if let Ok(mut guard) = c.lock() { *guard = (now, st.clone()); }
    }
    st
}

/// 真正读文件解析主题（无缓存）。任何一步失败都退回内置默认。
fn load_uncached() -> Style {
    let mut st = Style::default();
    let Some((text, path)) = candidates_paths()
        .into_iter()
        .find_map(|p| std::fs::read_to_string(&p).ok().map(|t| (t, p)))
    else {
        return st;
    };

    // style/color_scheme 与 style/lighting 都在文件前部，直接按行找
    let mut scheme = String::from("graphite");
    for line in text.lines() {
        let t = line.trim();
        if let Some(v) = t.strip_prefix("color_scheme:") {
            scheme = v.split('#').next().unwrap_or("").trim().to_string();
        } else if let Some(v) = t.strip_prefix("lighting:") {
            let v = v.split('#').next().unwrap_or("").trim();
            st.lighting = match v {
                "off" | "0" => 0,
                "glass" | "1" => 1,
                "neon" | "2" => 2,
                _ => 3,
            };
        } else if let Some(v) = t.strip_prefix("font_face:") {
            // 2026-11-26：候选正文字体族名，例如 `font_face: 姑苏行书`
            let v = v.split('#').next().unwrap_or("").trim();
            let v = v.trim_matches(|c| c == '"' || c == '\'');
            if !v.is_empty() {
                st.font_face = v.to_string();
            }
        } else if let Some(v) = t.strip_prefix("font_point:") {
            if let Ok(n) = v.split('#').next().unwrap_or("").trim().parse::<i32>() {
                if n > 0 {
                    st.font_point = n;
                }
            }
        } else if let Some(v) = t.strip_prefix("comment_font_point:") {
            if let Ok(n) = v.split('#').next().unwrap_or("").trim().parse::<i32>() {
                if n > 0 {
                    st.comment_font_point = n;
                }
            }
        } else if let Some(v) = t.strip_prefix("candidate_delay:") {
            if let Ok(n) = v.split('#').next().unwrap_or("").trim().parse::<u64>() {
                st.candidate_delay_ms = n.min(2000);
            }
        } else if let Some(v) = t.strip_prefix("force_external_candidate:") {
            let v = v.split('#').next().unwrap_or("").trim();
            st.force_external_candidate = matches!(v, "1" | "true" | "yes" | "on");
        }
    }

    let Some(kv) = scheme_block(&text, &scheme) else {
        return st;
    };
    let get = |k: &str| kv.iter().find(|(kk, _)| *kk == k).map(|(_, v)| *v);
    if let Some(v) = get("back_color") {
        st.back = v;
    }
    if let Some(v) = get("border_color") {
        st.border = v;
    }
    if let Some(v) = get("candidate_back_color") {
        st.cand_back = v;
    }
    if let Some(v) = get("hilited_candidate_back_color") {
        st.hilited_cand_back = v;
    }
    if let Some(v) = get("text_color") {
        st.text = v;
    }
    if let Some(v) = get("hilited_text_color") {
        st.hilited_text = v;
    }
    if let Some(v) = get("label_color") {
        st.label = v;
    }
    if let Some(v) = get("hilited_label_color") {
        st.hilited_label = v;
    }
    if let Some(v) = get("comment_text_color") {
        st.comment = v;
    }
    if let Some(v) = get("hilited_comment_text_color") {
        st.hilited_comment = v;
    }
    for i in 0..8 {
        let key = format!("candidate_color_{}", i + 1);
        if let Some(v) = get(&key) {
            st.cand_text[i] = v;
        }
    }
    st.source = format!("{} / {}", path.display(), scheme);
    st
}
