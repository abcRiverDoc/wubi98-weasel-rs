//! `src/rime/schema.{h,cc}`：方案（包装编译后的 Config 树）。
//!
//! 运行时只读：引擎从方案里读 `engine/processors`、`engine/translators`、以及
//! `translator/<ns>` 下的 `dictionary` / `prism` / `packs` 等，决定加载哪个词典、怎么组字。

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::load_file;

/// 方案（对照 C++ `Schema`）。
pub struct Schema {
    pub schema_id: String,
    pub schema_name: String,
    /// 编译后的配置树（`build/<系列>/<id>.schema.yaml`）。
    pub config: Value,
    /// `menu/page_size`（C++ `Schema::page_size`）。
    pub page_size: usize,
    /// `menu/alternative_select_keys`（C++ `Schema::select_keys`）。
    pub select_keys: String,
    /// `menu/page_down_cycle`（C++ `Schema::page_down_cycle`）：
    /// 末页再下翻时是否回到第一页。
    pub page_down_cycle: bool,
}

// ---------------------------------------------------------------------------
// 方案配置缓存（`Schema::open_cached` 用）
// ---------------------------------------------------------------------------

/// 缓存上限：方案配置树只有几十~几百 KB，留 8 个足够覆盖常用方案，
/// 最坏情况也就 1~2 MB 常驻 —— 与词典缓存那种几十 MB 的量级完全不同。
const SCHEMA_CACHE_CAP: usize = 8;

struct CachedSchema {
    stamp: (u64, u64),
    schema: std::sync::Arc<Schema>,
}

#[derive(Default)]
struct SchemaCache {
    map: std::collections::HashMap<PathBuf, CachedSchema>,
    /// 插入顺序（简单的 FIFO 淘汰，不做 LRU：8 个方案的实际命中顺序不需要那么讲究）。
    order: std::collections::VecDeque<PathBuf>,
}

impl SchemaCache {
    fn insert(&mut self, path: PathBuf, stamp: (u64, u64), schema: std::sync::Arc<Schema>) {
        if self
            .map
            .insert(path.clone(), CachedSchema { stamp, schema })
            .is_none()
        {
            self.order.push_back(path);
        }
        while self.order.len() > SCHEMA_CACHE_CAP {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
    }
}

fn schema_cache() -> &'static std::sync::Mutex<SchemaCache> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<SchemaCache>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(SchemaCache::default()))
}

/// 与 `dict::shared_cache` 同一条失效判据：`(长度, mtime)`。
fn file_stamp(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos() as u64;
    Some((meta.len(), mtime))
}

impl Schema {
    /// 在 `build_dir` 下定位并加载方案。先试 rime 的扁平布局 `build/<id>.schema.yaml`，
    /// 再试系列子目录（`id` 中 `.` → `/`），最后退化为递归搜索。
    pub fn open(build_dir: &Path, schema_id: &str) -> Option<Schema> {
        let series_path = schema_id.replace('.', "/");
        let candidates = [
            // rime 真实布局：扁平 `build/<id>.schema.yaml`
            build_dir.join(format!("{schema_id}.schema.yaml")),
            // 系列子目录：`build/<系列>/<id>.schema.yaml`
            build_dir.join(&series_path).join(format!("{schema_id}.schema.yaml")),
            build_dir.join(schema_id).join(format!("{schema_id}.schema.yaml")),
        ];
        for path in candidates {
            if let Some(s) = Self::from_file(&path, schema_id) {
                return Some(s);
            }
        }
        // 退化：递归找第一个 `<schema_id>.schema.yaml`
        if let Some(found) = find_schema_file(build_dir, schema_id) {
            return Self::from_file(&found, schema_id);
        }
        None
    }

    /// 定位 `build/<...>/<id>.schema.yaml`（`open` / `open_cached` 共用）。
    fn locate(build_dir: &Path, schema_id: &str) -> Option<PathBuf> {
        let series_path = schema_id.replace('.', "/");
        let candidates = [
            // rime 真实布局：扁平 `build/<id>.schema.yaml`
            build_dir.join(format!("{schema_id}.schema.yaml")),
            // 系列子目录：`build/<系列>/<id>.schema.yaml`
            build_dir.join(&series_path).join(format!("{schema_id}.schema.yaml")),
            build_dir.join(schema_id).join(format!("{schema_id}.schema.yaml")),
        ];
        for path in candidates {
            if path.is_file() {
                return Some(path);
            }
        }
        // 退化：递归找第一个 `<schema_id>.schema.yaml`
        find_schema_file(build_dir, schema_id)
    }

    /// **带进程级缓存的** [`Self::open`]（2026-11-26，方案装配提速）。
    ///
    /// # 为什么
    ///
    /// `RIME_PROF_SESSION` 实测：一次「选方案」30~50 ms 里，`Schema` 的 YAML 解析占
    /// 8~13 ms（22~27%）。而方案配置在两次部署之间是**完全不变**的，
    /// 每次切程序（`create_session` + `select_schema`）都重解析一遍纯属浪费。
    ///
    /// 与 `dict::shared_cache` 的区别：那里用 `Weak` 是为了「切方案后旧词典能被回收」；
    /// 方案配置树只有几十~几百 KB，值得**强引用**留着（上限 [`SCHEMA_CACHE_CAP`] 个），
    /// 否则会话一销毁就又得重解析 —— 这正是 `shared_cache` 在切程序场景下收益减半的原因。
    ///
    /// 失效判据与 `shared_cache` 一致：`(文件长度, mtime)`。重新部署会重写
    /// `build/<id>.schema.yaml`，时间戳一变即视为新方案。
    pub fn open_cached(build_dir: &Path, schema_id: &str) -> Option<std::sync::Arc<Schema>> {
        let path = Self::locate(build_dir, schema_id)?;
        let stamp = file_stamp(&path)?;
        if let Ok(guard) = schema_cache().lock()
            && let Some(entry) = guard.map.get(&path)
            && entry.stamp == stamp
        {
            return Some(entry.schema.clone());
        }
        let schema = std::sync::Arc::new(Self::from_file(&path, schema_id)?);
        if let Ok(mut guard) = schema_cache().lock() {
            guard.insert(path, stamp, schema.clone());
        }
        Some(schema)
    }

    fn from_file(path: &Path, schema_id: &str) -> Option<Schema> {
        let config = load_file(path).ok()?;
        let schema_name = config
            .pointer("/schema/name")
            .and_then(|v| v.as_str())
            .unwrap_or(schema_id)
            .to_string();
        let page_size = config
            .pointer("/menu/page_size")
            .and_then(|v| v.as_i64())
            .filter(|n| *n > 0)
            .map_or(5, |n| n as usize);
        let select_keys = config
            .pointer("/menu/alternative_select_keys")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let page_down_cycle = config
            .pointer("/menu/page_down_cycle")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        Some(Schema {
            schema_id: schema_id.to_string(),
            schema_name,
            config,
            page_size,
            select_keys,
            page_down_cycle,
        })
    }

    /// 测试专用：空的方案对象（无配置树）。
    #[cfg(test)]
    pub fn empty_for_test() -> Schema {
        Schema {
            schema_id: String::new(),
            schema_name: String::new(),
            config: serde_json::Value::Object(serde_json::Map::new()),
            page_size: 5,
            select_keys: String::new(),
            page_down_cycle: false,
        }
    }

    /// 测试专用：给定配置树构造方案对象（给组件单测喂真实的 `switches` / `key_binder`）。
    #[cfg(test)]
    pub fn from_config_for_test(config: serde_json::Value) -> Schema {
        let page_size = config
            .pointer("/menu/page_size")
            .and_then(|v| v.as_i64())
            .unwrap_or(5) as usize;
        Schema {
            schema_id: String::new(),
            schema_name: String::new(),
            config,
            page_size,
            select_keys: String::new(),
            page_down_cycle: false,
        }
    }

    pub fn get_string(&self, path: &str) -> Option<String> {
        self.config.pointer(path).and_then(|v| v.as_str()).map(str::to_string)
    }

    /// `engine/translators` 列表（命名空间列表，如 `["translator", "history_translator"]`）。
    pub fn translator_namespaces(&self) -> Vec<String> {
        self.config
            .pointer("/engine/translators")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 第一个 translator 的 `dictionary` / `prism` 名（MVP 只接一个拼音/形码 translator）。
    ///
    /// librime 把 `script_translator` 的配置放在顶层 `translator:` 命名空间（不是
    /// `translator/script_translator/`），所以先逐个试每个 `engine/translators` 命名空间，
    /// 找不到 `dict` 时退回顶层 `/translator/`。正式键是单数 `dict`（2026-10-28 20:5x 起；
    /// **不再认** `dictionary`）。
    pub fn first_translator_dict(&self) -> Option<(String, String)> {
        // 先试每个命名空间，再退回顶层默认命名空间
        let mut namespaces = self.translator_namespaces();
        namespaces.push(String::new()); // 顶层 `translator:`
        for ns in &namespaces {
            let base = if ns.is_empty() {
                "translator".to_string()
            } else {
                format!("translator/{ns}")
            };
            if let Some(dict) = self.get_string(&format!("/{base}/dict")) {
                let prism = self
                    .get_string(&format!("/{base}/prism"))
                    .unwrap_or_else(|| dict.clone());
                return Some((dict, prism));
            }
        }
        None
    }

    /// schema 列表里点名的依赖方案（用于 "next 替换" 时列出可切换方案）。
    pub fn schema_list(&self) -> Vec<(String, String)> {
        self.config
            .pointer("/schema/list")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| {
                        let id = v.get("schema").and_then(|x| x.as_str())?;
                        let name = v.get("name").and_then(|x| x.as_str()).unwrap_or(id);
                        Some((id.to_string(), name.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn find_schema_file(dir: &Path, schema_id: &str) -> Option<PathBuf> {
    let target = format!("{schema_id}.schema.yaml");
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().and_then(|n| n.to_str()) == Some(&target) {
                return Some(path);
            }
        }
    }
    None
}

#[cfg(test)]
mod schema_cache_tests {
    use super::*;

    /// 用逐行拼接构造 YAML，避免在源码里写转义序列（便于人工核对）。
    fn yaml(lines: &[&str]) -> String {
        let mut text = String::new();
        for line in lines {
            text.push_str(line);
            text.push(char::from(10));
        }
        text
    }

    /// 同一个 `build/<id>.schema.yaml` 反复 `open_cached` 必须复用同一个 `Arc`；
    /// 文件内容一变（重新部署会重写它）必须立即失效。
    ///
    /// 这条测试守两件事：缓存确实命中（提速的前提），以及部署后绝不返回旧配置
    /// （后者比提速更重要）。
    #[test]
    fn open_cached_reuses_arc_and_invalidates_on_change() {
        let dir = std::env::temp_dir().join(format!(
            "rime-schema-cache-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("demo.schema.yaml");
        std::fs::write(&path, yaml(&["schema:", "  name: 甲", "menu:", "  page_size: 7"]))
            .expect("write");

        let first = Schema::open_cached(&dir, "demo").expect("首次加载");
        assert_eq!(first.schema_name, "甲");
        assert_eq!(first.page_size, 7);

        let second = Schema::open_cached(&dir, "demo").expect("再次加载");
        assert!(
            std::sync::Arc::ptr_eq(&first, &second),
            "同一份未改动文件必须复用同一个 Arc（缓存命中）"
        );

        // 重新部署场景：文件被重写。故意让内容长度也不同，
        // 不依赖 mtime 粒度（同一毫秒内写入时 mtime 可能一样）。
        std::fs::write(
            &path,
            yaml(&[
                "schema:",
                "  name: 乙",
                "menu:",
                "  page_size: 9",
                "# redeployed",
            ]),
        )
        .expect("rewrite");

        let third = Schema::open_cached(&dir, "demo").expect("改动后加载");
        assert_eq!(third.schema_name, "乙", "文件变了必须重新解析，不能返回旧配置");
        assert_eq!(third.page_size, 9);
        assert!(
            !std::sync::Arc::ptr_eq(&first, &third),
            "改动后应当是新的 Arc"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
