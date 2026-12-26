//! 按「文件路径 + (长度, mtime)」缓存**解析后**的派生结构。
//!
//! # 为什么需要
//!
//! 把 `.table.bin` / `.prism.bin` 的字节换成 mmap 之后，原始字节确实只剩一份了。
//! 但真正占内存的是**从字节里解析出来的结构**：
//!
//! * `Table::load()` 会把 marisa 镜像解成 [`crate::dict::string_table::StringTable`]；
//! * `Prism::load()` 会把 `u32` 数组拷成 [`crate::dict::darts::DoubleArray`]。
//!
//! 而同一个词典在装配期会被打开多次 —— 实测 98 五笔方案里
//! `pinyin_simp/pinyin_simp` **2 次**、`wubi98_ci.extended` **4 次**。
//! 每次都要重解析一遍，于是私有提交内存 64 MB、选方案 80 ms。
//!
//! C++ 没这个问题：它把 `MappedFile` 当基类，派生结构里只存**指向映射区的指针**。
//! Rust 这边解析结果是有所有权的值，只能在**缓存层**做到等价效果。
//!
//! # 语义
//!
//! * 类型安全：同一路径可能被不同类型缓存（`.table.bin` → StringTable、
//!   `.prism.bin` → DoubleArray），所以按 `TypeId` 区分槽位。
//! * 钉住：最近用过的 `RIME_CACHE_PIN`（默认 16）条路径以强引用留在缓存里，
//!   越界的老路径降级为 `Weak`，无人用即回收 —— 内存仍有上界。
//! * 文件不存在（构建中途的内存镜像）→ 不缓存，直接构建，行为与之前一致。
//! * mtime 变化（重新部署）→ 视为新文件，旧条目在下一次清理时丢掉。

use std::any::{Any, TypeId};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::UNIX_EPOCH;

/// 一个缓存槽：同一条路径上可能挂多种派生结构。
///
/// 2026-11-26：从「只有 Weak」扩成「可钉住」——
/// 见 [`shared`] 的注释与 [`PIN_CAP`]。
struct Entry {
    stamp: (u64, u64),
    type_id: TypeId,
    slot: Slot,
}

/// 槽位强度。
///
/// * `Pinned`：**强引用**，会话销毁后仍活着（切程序回来直接命中）；
/// * `Weak`：**弱引用**，无人持有即回收（旧行为，用于被淘汰的老路径）。
enum Slot {
    Pinned(Arc<dyn Any + Send + Sync>),
    Weak(Weak<dyn Any + Send + Sync>),
}

impl Slot {
    fn get(&self) -> Option<Arc<dyn Any + Send + Sync>> {
        match self {
            Slot::Pinned(arc) => Some(arc.clone()),
            Slot::Weak(weak) => weak.upgrade(),
        }
    }

    fn is_alive(&self) -> bool {
        match self {
            Slot::Pinned(_) => true,
            Slot::Weak(weak) => weak.strong_count() > 0,
        }
    }
}

/// 保留多少个「路径」的派生结构（一个路径可能挂 table 与 prism 两种槽）。
///
/// 默认 16 条：一个形码方案装配期大约碰 8~10 条（主词典 + 反查 + 三个扩展 + 各自 prism），
/// 16 条够放下「当前方案 + 上一个方案」，再多就要开始占内存了。
/// `RIME_CACHE_PIN=0` 可关掉钉住（退回纯 Weak，用于 A/B 对比）。
fn pin_cap() -> usize {
    static CAP: OnceLock<usize> = OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("RIME_CACHE_PIN")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(16)
    })
}

/// 钉住开关的「暂停计数」。
///
/// 部署/编译期间必须暂停钉住：编译会在同一个进程里**重写** `*.table.bin` 等产物，
/// 而 Windows 不允许覆盖还开着映射视图的文件（os error 1224）。
/// 钉住只对**运行时读取**有意义，编译期一律走弱引用，退出时自动恢复。
static PIN_PAUSES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn pin_paused() -> bool {
    PIN_PAUSES.load(std::sync::atomic::Ordering::Relaxed) > 0
}

/// 作用域守卫：构造时暂停钉住，析构时恢复（可嵌套，用计数而不是布尔）。
pub struct PinPause(());

impl PinPause {
    pub fn new() -> Self {
        PIN_PAUSES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        PinPause(())
    }
}

impl Default for PinPause {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PinPause {
    fn drop(&mut self) {
        PIN_PAUSES.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

struct Cache {
    map: HashMap<PathBuf, Vec<Entry>>,
    /// 被钉住的路径，按首次钉住的顺序（FIFO 淘汰，不做 LRU：16 条的规模不值当）。
    pinned: VecDeque<PathBuf>,
}

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(Cache {
            map: HashMap::new(),
            pinned: VecDeque::new(),
        })
    })
}

fn stamp_of(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        // 2026-11-26：秒级精度在「钉住」之后会出事 —— 重新部署/重编译若在同一秒内
        // 完成且产物长度不变，旧条目会被误判为仍然有效。改用纳秒。
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    Some((meta.len(), mtime))
}

/// 丢掉某路径上的全部缓存（**包括钉住的强引用**）。
///
/// 写前必须调用。Windows 上只要还有一个打开的映射视图，就不能就地重写同一文件；
/// 钉住的槽位会让 `MappedFile::save` 的 `fs::write` 直接失败（共享冲突）。
/// 编译期「重建同一个 table.bin」正是这种场景 —— 所以写入方要主动让缓存失效。
pub fn forget(path: &Path) {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Ok(mut guard) = cache().lock() {
        guard.map.remove(&key);
        guard.pinned.retain(|p| p != &key);
    }
}

/// 取或建：同一文件上的同类型派生结构全进程只构建一次。
///
/// `build` 返回 `None` 表示解析失败 —— 失败结果**不缓存**，下次仍会重试
/// （坏文件不该被永久记住，重新部署后可能就好了）。
///
/// # 钉住（2026-11-26）
///
/// 原先所有槽位都是 `Weak`：谁都不持有就回收。设计初衷是「切方案后旧词典不钉死内存」，
/// 但实测发现它让**切程序**每次都重新解析一遍 —— 因为一次切程序就是
/// `create_session` → `select_schema` → 离开时 `destroy_session`，
/// 会话一销毁，最后一个 `Arc` 落地，缓存当场失效。
///
/// 现在改成：最近用过的 [`pin_cap`] 条路径以**强引用**留在缓存里，越界的老路径降级为 `Weak`。
/// 于是「切程序回来」不再付解析账，同时内存仍有上界（不会无限涨）。
pub fn shared<T>(path: &Path, build: impl FnOnce() -> Option<T>) -> Option<Arc<T>>
where
    T: Any + Send + Sync,
{
    let Some(stamp) = stamp_of(path) else {
        // 文件还不在磁盘上（build 期间的纯内存镜像）：不缓存。
        return build().map(Arc::new);
    };
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let want = TypeId::of::<T>();

    if let Ok(guard) = cache().lock()
        && let Some(slots) = guard.map.get(&key)
        && let Some(entry) = slots
            .iter()
            .find(|e| e.type_id == want && e.stamp == stamp)
        && let Some(any) = entry.slot.get()
        && let Ok(hit) = any.downcast::<T>()
    {
        if std::env::var_os("LRN_MEM").is_some() {
            eprintln!("[mem/cache] HIT  {}", key.display());
        }
        return Some(hit);
    }
    if std::env::var_os("LRN_MEM").is_some() {
        eprintln!("[mem/cache] MISS {}", key.display());
    }

    let built = Arc::new(build()?);
    let erased: Arc<dyn Any + Send + Sync> = built.clone();
    // 编译期（`PinPause` 生效时）一律不钉住，避免产物被映射视图占住而无法重写。
    let cap = if pin_paused() { 0 } else { pin_cap() };
    if let Ok(mut guard) = cache().lock() {
        // 顺手回收没人持有的弱槽（钉住的槽 `is_alive()` 恒 true，不会被清掉）。
        for slots in guard.map.values_mut() {
            slots.retain(|e| e.slot.is_alive());
        }
        guard.map.retain(|_, slots| !slots.is_empty());

        {
            let slots = guard.map.entry(key.clone()).or_default();
            slots.retain(|e| !(e.type_id == want && e.stamp == stamp));
            slots.push(Entry {
                stamp,
                type_id: want,
                slot: if cap == 0 {
                    Slot::Weak(Arc::downgrade(&erased))
                } else {
                    Slot::Pinned(erased.clone())
                },
            });
        }

        if cap > 0 {
            if !guard.pinned.contains(&key) {
                guard.pinned.push_back(key);
            }
            // 越界：最老的路径降级为弱引用（仍活着就继续用，没人用就自然回收）。
            while guard.pinned.len() > cap {
                let Some(old) = guard.pinned.pop_front() else {
                    break;
                };
                if let Some(entries) = guard.map.get_mut(&old) {
                    for entry in entries.iter_mut() {
                        if let Slot::Pinned(arc) = &entry.slot {
                            entry.slot = Slot::Weak(Arc::downgrade(arc));
                        }
                    }
                }
            }
        }
    }
    Some(built)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_file_is_built_once() {
        let path = std::env::temp_dir().join(format!("lrn_shared_{}.bin", std::process::id()));
        std::fs::write(&path, b"payload").unwrap();

        let mut calls = 0;
        let a = shared(&path, || {
            calls += 1;
            Some(1234usize)
        })
        .unwrap();
        let b = shared(&path, || {
            calls += 1;
            Some(1234usize)
        })
        .unwrap();
        assert_eq!(calls, 1, "第二次应命中缓存");
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(*a, 1234);

        drop(a);
        drop(b);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn different_types_get_separate_slots() {
        let path = std::env::temp_dir().join(format!("lrn_shared2_{}.bin", std::process::id()));
        std::fs::write(&path, b"payload").unwrap();
        let a = shared(&path, || Some(1u32)).unwrap();
        let b = shared(&path, || Some(String::from("x"))).unwrap();
        assert_eq!(*a, 1);
        assert_eq!(*b, "x");
        drop(a);
        drop(b);
        let _ = std::fs::remove_file(&path);
    }

    /// 2026-11-26 行为变更的护栏：条目被钉住后，**所有持有者释放**（= 会话销毁）
    /// 再取同一文件，不能重新构建 —— 这正是「切程序不再重解析」的实现前提。
    #[test]
    fn pinned_entry_survives_when_holders_drop() {
        let path = std::env::temp_dir().join(format!("lrn_shared_pin_{}.bin", std::process::id()));
        std::fs::write(&path, b"payload").unwrap();
        let mut calls = 0;
        let first = shared(&path, || {
            calls += 1;
            Some(7usize)
        })
        .unwrap();
        drop(first);
        let second = shared(&path, || {
            calls += 1;
            Some(7usize)
        })
        .unwrap();
        assert_eq!(calls, 1, "钉住的条目在无人持有时仍应存活（否则切会话会重解析）");
        assert_eq!(*second, 7);
        drop(second);
        let _ = std::fs::remove_file(&path);
    }

    /// 钉住不能变成「永不失效」：文件变了（重新部署重写产物）必须重建。
    #[test]
    fn pinned_entry_still_rebuilds_after_file_change() {
        let path = std::env::temp_dir().join(format!("lrn_shared_pin2_{}.bin", std::process::id()));
        std::fs::write(&path, b"a").unwrap();
        assert_eq!(*shared(&path, || Some(1u32)).unwrap(), 1);
        std::fs::write(&path, b"changed-and-longer").unwrap();
        assert_eq!(
            *shared(&path, || Some(2u32)).unwrap(),
            2,
            "文件变了必须重建，钉住不等于冻结"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn missing_file_is_not_cached() {
        let bogus = Path::new("Z:/definitely/not/here/x.bin");
        let v = shared(bogus, || Some(7u8));
        assert_eq!(v.map(|a| *a), Some(7));
    }
}
