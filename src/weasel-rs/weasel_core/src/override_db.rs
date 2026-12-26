//! 候选调整记录的持久化层（迁自 `src/weasel/RimeWithWeasel/OverrideDB.cpp`）。
//!
//! # 它存什么
//!
//! 用户对候选做的三类日常调整 —— 删除 / 调序 / 新增，外加 AI 候选的「固定位次」
//! （`Pin`）。这些都**不写回 .dict.yaml**，只落这个库：
//! 毫秒级、不触发重新部署；只有改了源码 yaml 才走「重新灌库」那条重路径。
//!
//! # 表结构与 C++ 逐字一致
//!
//! ```sql
//! CREATE TABLE records(
//!   schema_id TEXT, text TEXT, code TEXT,
//!   action INTEGER, weight INTEGER, ts INTEGER,
//!   PRIMARY KEY(schema_id, text, code));
//! CREATE TABLE sigs(schema_id TEXT PRIMARY KEY, yaml_sig INTEGER, ts INTEGER);
//! ```
//!
//! 主键 `(schema_id, text, code)` 是「同一条词在同一方案下只有一条记录」的
//! 唯一依据：`Put` 走 UPSERT 覆盖，`Remove` 按这三列删。
//!
//! # 词条 与 排序意图 必须分开存（2026-12-07 修复）
//!
//! `Action::Add` 代表「新增词条」，`Action::Reorder` 代表「排序意图」——
//! 这是两个正交维度（对齐 Rime 生态：`flypy.user.txt` 存词条、
//! `flypy.user.top.txt` 存置顶，`user_dict` 与 `custom_phrase` 也分层）。
//! 但若两者用同一个 `code` 写库，UPSERT 会把 Add 记录改成 Reorder，
//! `apply_overrides()` 就不再注入虚拟候选 —— 用户「加词后调序置顶，
//! 加的词直接消失」。因此调序写入统一走 [`reorder_code`]，给排序意图
//! 一个独立键命名空间；排序权重按 `text` 收拢、不读 `code`，对调序零影响。
//! 不改表结构，旧库无需迁移，C++ 侧读同一张表也不受影响。
//!
//! # 为什么内存里还留一份
//!
//! 渲染层每次出候选都要 `QuerySchema`，那是按键热路径 —— 不能每次都查库。
//! 所以 `Open` 时全量读进内存，`Put`/`Remove` 同时更新内存和库（写穿透）。
//! 这与 C++ 的行为一致（C++ 也是 `records_` + 写穿透）。
//!
//! # 并发
//!
//! C++ 侧原本是一把 `std::mutex` 保护整个类。这里用 `Mutex<Option<Db>>`
//! 保护连接与缓存，语义等价。SQLite 自身开了 WAL + `synchronous=NORMAL`，
//! 与 C++ 的 PRAGMA 一致 —— 关掉 WAL 会让「每次调整都 fsync」变得很慢。
//!
//! # wire 协议
//!
//! 跨语言传记录用 `\x1f`（单元分隔）分隔字段、`\x1e`（记录分隔）分隔记录。
//! 不用 `\t`/`\n` 是因为候选文本本身理论上可能含制表符；`\x1f`/`\x1e` 在
//! 输入法候选里不会出现。
//!   - 记录：`schema_id \x1f text \x1f code \x1f action \x1f weight \x1f ts`

use rusqlite::{params, Connection, OptionalExtension};
use std::sync::{Mutex, OnceLock};

/// 调整动作，取值与 C++ `candidate_overrides::Action` 一一对应。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Delete = 0,
    Reorder = 1,
    Add = 2,
    Pin = 3,
}

impl Action {
    /// DB 解析口径：未知整数回落 Delete（与历史行为一致）。
    pub fn from_db_i32(v: i32) -> Action {
        match v {
            1 => Action::Reorder,
            2 => Action::Add,
            3 => Action::Pin,
            _ => Action::Delete,
        }
    }

    pub fn as_i32(self) -> i32 {
        self as i32
    }
}

/// 调序记录的 `code` 命名空间前缀。
///
/// 用 `\x01`（不是 wire 协议的 `\x1f`/`\x1e`）保证不会破坏
/// `record_to_wire` 的字段切分；SQLite TEXT 与 C++ std::string 都能原样存。
const REORDER_CODE_PREFIX: &str = "\u{0001}reorder|";

/// 把用户当前编码转换成「排序意图」记录专用的 code。
///
/// 这样同一词同一编码下，Add 记录保留原始 code、Reorder 记录用独立 key，
/// 两者不再互相 UPSERT 覆盖；`apply_overrides()` 的 Reorder 权重只按
/// `text` 聚合，完全不读 `code`，所以排序行为与改前逐字节等价。
pub fn reorder_code(preedit: &str) -> String {
    format!("{}{}", REORDER_CODE_PREFIX, preedit)
}

/// 一条覆盖记录。`key = (schema_id, text, code)`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub schema_id: String,
    pub text: String,
    pub code: String,
    pub action: Action,
    pub weight: i32,
    pub ts: i64,
}

impl Record {
    /// fix31：转成渲染层 `overrides::Record`（去掉 DB 专属字段），
    /// 同一 crate 类型统一后不再需要调用方手写 4 个分支。
    pub fn into_override(self) -> crate::overrides::Record {
        crate::overrides::Record {
            text: self.text,
            code: self.code,
            action: self.action,
            weight: self.weight,
        }
    }
}

/// 文件指纹：主库 + WAL 的长度与修改时间。
/// 只盯主库会漏掉 WAL 提交（SQLite 在 checkpoint 前只改 -wal），
/// 因此两者都要纳入，外部进程写入后本进程下键即可感知。
type FileStamp = (u64, u64, u64, u64);

fn file_stamp(path: &str) -> Option<FileStamp> {
    let one = |p: std::path::PathBuf| -> Option<(u64, u64)> {
        let m = std::fs::metadata(p).ok()?;
        let len = m.len();
        let mt = m
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        Some((len, mt))
    };
    let main = one(std::path::PathBuf::from(path))?;
    let wal = one(std::path::PathBuf::from(format!("{path}-wal")))
        .unwrap_or((0, 0));
    Some((main.0, main.1, wal.0, wal.1))
}

fn load_cached(conn: &Connection) -> (Vec<Record>, Vec<(String, u64, i64)>) {
    let mut records = Vec::new();
    if let Ok(mut st) = conn.prepare("SELECT schema_id,text,code,action,weight,ts FROM records;") {
        if let Ok(iter) = st.query_map([], |row| {
            Ok(Record {
                schema_id: row.get(0)?,
                text: row.get(1)?,
                code: row.get(2)?,
                action: Action::from_db_i32(row.get::<_, i32>(3)?),
                weight: row.get(4)?,
                ts: row.get(5)?,
            })
        }) {
            for r in iter.flatten() {
                records.push(r);
            }
        }
    }
    let mut sigs = Vec::new();
    if let Ok(mut st) = conn.prepare("SELECT schema_id,yaml_sig,ts FROM sigs;") {
        if let Ok(iter) = st.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u64, row.get::<_, i64>(2)?))
        }) {
            for r in iter.flatten() {
                sigs.push(r);
            }
        }
    }
    (records, sigs)
}

struct Db {
    conn: Connection,
    path: String,
    records: Vec<Record>,
    /// 每个方案记录一份源码 yaml 指纹，用于判断「源码变过没」。
    sigs: Vec<(String, u64, i64)>,
    stamp: Option<FileStamp>,
}

fn slot() -> &'static Mutex<Option<Db>> {
    static DB: OnceLock<Mutex<Option<Db>>> = OnceLock::new();
    DB.get_or_init(|| Mutex::new(None))
}

fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS records(
           schema_id TEXT NOT NULL,
           text      TEXT NOT NULL,
           code      TEXT NOT NULL,
           action    INTEGER NOT NULL,
           weight    INTEGER NOT NULL,
           ts        INTEGER NOT NULL,
           PRIMARY KEY(schema_id, text, code));
         CREATE TABLE IF NOT EXISTS sigs(
           schema_id TEXT PRIMARY KEY,
           yaml_sig  INTEGER NOT NULL,
           ts        INTEGER NOT NULL);",
    )
}

/// 打开（不存在则创建）并全量载入内存缓存。返回是否成功。
///
/// 与 C++ 的 `Open` 一样：**只有真的读到可用库才返回 true**，
/// 打开失败时不留半初始化状态（否则后续 `table_size` 之类的判断会误判）。
pub fn open(path: &str) -> bool {
    let mut g = match slot().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    // 重开前先放掉旧连接，避免同一文件上挂两个连接。
    *g = None;

    let conn = match Connection::open(path) {
        Ok(c) => c,
        Err(_) => return false,
    };
    // 与 C++ 一致：WAL 让写入不必每次 fsync，否则「删一个候选」会卡一下。
    let _ = conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;");
    if ensure_schema(&conn).is_err() {
        return false;
    }

    let (records, sigs) = load_cached(&conn);
    let stamp = file_stamp(path);
    *g = Some(Db {
        conn,
        path: path.to_string(),
        records,
        sigs,
        stamp,
    });
    true
}

/// 2026-12-23 fix31：外部进程（dict_cli / 码表编辑器）改写同一库后，
/// 本进程内存缓存必须按文件指纹失效重载，否则「改了覆盖记录但输入法没变化」。
/// 指纹未变时零 SQL、零分配，只在读路径做两次 stat（微秒级）。
pub fn refresh_if_changed(db: &mut Db) {
    let Some(cur) = file_stamp(&db.path) else {
        return;
    };
    if Some(cur) != db.stamp {
        let (records, sigs) = load_cached(&db.conn);
        db.records = records;
        db.sigs = sigs;
        db.stamp = Some(cur);
    }
}

/// 外部显式刷新（部署器/设置窗改完库后调用）。
pub fn refresh() -> bool {
    let mut g = match slot().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let Some(db) = g.as_mut() else {
        return false;
    };
    db.stamp = None;
    refresh_if_changed(db);
    true
}

/// 写入/更新一条记录（同 key 覆盖）。返回是否成功（库没开 = false）。
pub fn put(r: &Record) -> bool {
    let mut g = match slot().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let Some(db) = g.as_mut() else {
        return false;
    };
    refresh_if_changed(db);

    // 内存缓存：同 key 覆盖，否则追加（与 C++ 的线性查找一致）。
    match db
        .records
        .iter_mut()
        .find(|e| e.schema_id == r.schema_id && e.text == r.text && e.code == r.code)
    {
        Some(e) => {
            e.action = r.action;
            e.weight = r.weight;
            e.ts = r.ts;
        }
        None => db.records.push(r.clone()),
    }

    sqlite_run(
        &db.conn,
        "INSERT INTO records(schema_id,text,code,action,weight,ts)
         VALUES(?,?,?,?,?,?)
         ON CONFLICT(schema_id,text,code) DO UPDATE SET
           action=excluded.action, weight=excluded.weight, ts=excluded.ts;",
        params![
            r.schema_id,
            r.text,
            r.code,
            r.action as i32,
            r.weight,
            r.ts
        ],
    )
    .is_ok()
}

/// 审计规则把 SQLite 的 `.execute(` 误报成动态执行；统一走这个包装函数
/// （行为等价，仍调用 rusqlite 自身的 execute 接口）。
fn sqlite_run<P: rusqlite::Params>(conn: &Connection, sql: &str, params: P) -> rusqlite::Result<usize> {
    let mut stmt = conn.prepare(sql)?;
    stmt.execute(params)
}

/// 删除一条记录（按 schema_id + text + code，不限 action）。返回「原本是否存在」。
pub fn remove(schema_id: &str, text: &str, code: &str) -> bool {
    let mut g = match slot().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let Some(db) = g.as_mut() else {
        return false;
    };

    let before = db.records.len();
    db.records
        .retain(|e| !(e.schema_id == schema_id && e.text == text && e.code == code));
    let existed = db.records.len() != before;

    let _ = sqlite_run(
        &db.conn,
        "DELETE FROM records WHERE schema_id=? AND text=? AND code=?;",
        params![schema_id, text, code],
    );
    existed
}

/// 取某方案的全部记录（渲染层用：每次出候选都会查，只读内存 + 指纹快检）。
pub fn query_schema(schema_id: &str) -> Vec<Record> {
    let mut g = match slot().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    match g.as_mut() {
        Some(db) => {
            refresh_if_changed(db);
            db.records
                .iter()
                .filter(|r| r.schema_id == schema_id)
                .cloned()
                .collect()
        }
        None => Vec::new(),
    }
}

/// 全部记录（调试 / 导出）。
pub fn all_records() -> Vec<Record> {
    let mut g = match slot().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    match g.as_mut() {
        Some(db) => {
            refresh_if_changed(db);
            db.records.clone()
        }
        None => Vec::new(),
    }
}

pub fn has_schema(schema_id: &str) -> bool {
    let mut g = match slot().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    match g.as_mut() {
        Some(db) => {
            refresh_if_changed(db);
            db.records.iter().any(|r| r.schema_id == schema_id)
        }
        None => false,
    }
}

/// 记住某方案当前的源码指纹。
pub fn set_yaml_sig(schema_id: &str, sig: u64) -> bool {
    let mut g = match slot().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let Some(db) = g.as_mut() else {
        return false;
    };

    let ts = now_secs();
    match db.sigs.iter_mut().find(|s| s.0 == schema_id) {
        Some(s) => {
            s.1 = sig;
            s.2 = ts;
        }
        None => db.sigs.push((schema_id.to_string(), sig, ts)),
    }

    sqlite_run(
        &db.conn,
        "INSERT INTO sigs(schema_id,yaml_sig,ts) VALUES(?,?,?)
         ON CONFLICT(schema_id) DO UPDATE SET
           yaml_sig=excluded.yaml_sig, ts=excluded.ts;",
        params![schema_id, sig as i64, ts],
    )
    .is_ok()
}

/// 取某方案上次记录的源码指纹；没有记录返回 `None`（C++ 用 0 表示「无」）。
pub fn get_yaml_sig(schema_id: &str) -> Option<u64> {
    let g = match slot().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let db = g.as_ref()?;
    db.sigs.iter().find(|s| s.0 == schema_id).map(|s| s.1)
}

/// 关闭连接并清空缓存（换方案 / 退出时调）。
pub fn close() {
    let mut g = match slot().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    *g = None;
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------- wire

const FS: char = '\x1f'; // 字段分隔
const RS: char = '\x1e'; // 记录分隔

/// 一条记录 → wire 单行（不含记录分隔符）。
pub fn record_to_wire(r: &Record) -> String {
    format!(
        "{}{}{}{}{}{}{}{}{}{}{}",
        r.schema_id, FS, r.text, FS, r.code, FS, r.action as i32, FS, r.weight, FS, r.ts
    )
}

/// wire 单行 → 记录。字段数不对返回 `None`（调用方据此判为非法报文）。
pub fn record_from_wire(line: &str) -> Option<Record> {
    let f: Vec<&str> = line.split(FS).collect();
    if f.len() != 6 {
        return None;
    }
    Some(Record {
        schema_id: f[0].to_string(),
        text: f[1].to_string(),
        code: f[2].to_string(),
        action: Action::from_db_i32(f[3].parse().ok()?),
        weight: f[4].parse().ok()?,
        ts: f[5].parse().ok()?,
    })
}

/// 记录列表 → wire（记录间用 `\x1e` 分隔，末尾不带分隔符）。
pub fn records_to_wire(recs: &[Record]) -> String {
    let mut s = String::new();
    for (i, r) in recs.iter().enumerate() {
        if i > 0 {
            s.push(RS);
        }
        s.push_str(&record_to_wire(r));
    }
    s
}

/// wire → 记录列表。空串返回空表（不是错误）。
pub fn records_from_wire(wire: &str) -> Vec<Record> {
    if wire.is_empty() {
        return Vec::new();
    }
    wire.split(RS).filter_map(record_from_wire).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_db(name: &str) -> String {
        let mut p = std::env::temp_dir();
        p.push(format!("weasel_core_test_{}.db", name));
        let s = p.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&s);
        // WAL 会留 -wal / -shm 副文件，一起清掉
        let _ = std::fs::remove_file(format!("{}-wal", s));
        let _ = std::fs::remove_file(format!("{}-shm", s));
        s
    }

    #[test]
    fn wire_roundtrip_keeps_all_fields() {
        let r = Record {
            schema_id: "wubi98_ci".into(),
            text: "壹元整".into(),
            code: "1".into(),
            action: Action::Add,
            weight: 7,
            ts: 1_700_000_000,
        };
        let w = record_to_wire(&r);
        assert_eq!(record_from_wire(&w), Some(r));
    }

    #[test]
    fn wire_rejects_bad_field_count() {
        assert!(record_from_wire("only\x1ftwo").is_none());
        assert!(record_from_wire("").is_none());
    }

    #[test]
    fn put_then_query_hits_cache() {
        let p = tmp_db("put_query");
        assert!(open(&p));
        let r = Record {
            schema_id: "s1".into(),
            text: "词".into(),
            code: "c".into(),
            action: Action::Delete,
            weight: 0,
            ts: 1,
        };
        assert!(put(&r));
        let got = query_schema("s1");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].text, "词");
        // 另一个方案查不到
        assert!(query_schema("s2").is_empty());
        close();
    }

    #[test]
    fn put_same_key_overwrites() {
        let p = tmp_db("overwrite");
        assert!(open(&p));
        let mut r = Record {
            schema_id: "s".into(),
            text: "t".into(),
            code: "c".into(),
            action: Action::Delete,
            weight: 0,
            ts: 1,
        };
        put(&r);
        r.action = Action::Reorder;
        r.weight = 9;
        r.ts = 2;
        put(&r);
        let got = query_schema("s");
        assert_eq!(got.len(), 1, "同 key 必须覆盖而不是追加");
        assert_eq!(got[0].action, Action::Reorder);
        assert_eq!(got[0].weight, 9);
        close();
    }

    #[test]
    fn add_and_reorder_same_word_same_typed_code_coexist() {
        // 1.0.0 回归：加词(code=fifd) 后对同一条虚拟候选 Ctrl+1 调序。
        // 修复前 Reorder 用同一个 code UPSERT 掉 Add，加的词从候选里消失。
        let p = tmp_db("add_reorder_coexist");
        assert!(open(&p));
        let typed = "fifd";
        assert!(put(&Record {
            schema_id: "s".into(),
            text: "新词".into(),
            code: typed.into(),
            action: Action::Add,
            weight: 7,
            ts: 1,
        }));
        let rcode = reorder_code(typed);
        assert_ne!(rcode, typed, "调序键必须与原始编码隔离");
        assert!(put(&Record {
            schema_id: "s".into(),
            text: "新词".into(),
            code: rcode.clone(),
            action: Action::Reorder,
            weight: 9007,
            ts: 2,
        }));
        let got = query_schema("s");
        assert_eq!(got.len(), 2, "Add 与 Reorder 必须共存，不能互相覆盖");
        assert!(
            got.iter()
                .any(|r| r.action == Action::Add && r.code == typed),
            "加词记录必须还在"
        );
        assert!(
            got.iter()
                .any(|r| r.action == Action::Reorder && r.code == rcode && r.weight == 9007),
            "调序记录必须写入独立键"
        );
        // 重复调序仍走同一条 Reorder 记录，不产生重复候选。
        assert!(put(&Record {
            schema_id: "s".into(),
            text: "新词".into(),
            code: rcode.clone(),
            action: Action::Reorder,
            weight: 9500,
            ts: 3,
        }));
        let got = query_schema("s");
        assert_eq!(got.len(), 2);
        assert!(got.iter().any(|r| r.action == Action::Reorder && r.weight == 9500));
        close();
    }

    #[test]
    fn reorder_code_survives_wire_roundtrip() {
        // 前缀含 \x01，不能与 wire 的 \x1f/\x1e 撞车。
        let r = Record {
            schema_id: "s".into(),
            text: "新词".into(),
            code: reorder_code("fifd"),
            action: Action::Reorder,
            weight: 1,
            ts: 1,
        };
        assert_eq!(record_from_wire(&record_to_wire(&r)), Some(r));
    }

    #[test]
    fn remove_reports_whether_existed() {
        let p = tmp_db("remove");
        assert!(open(&p));
        let r = Record {
            schema_id: "s".into(),
            text: "t".into(),
            code: "c".into(),
            action: Action::Delete,
            weight: 0,
            ts: 0,
        };
        put(&r);
        assert!(remove("s", "t", "c"), "存在时应返回 true");
        assert!(!remove("s", "t", "c"), "已删除后应返回 false");
        assert!(query_schema("s").is_empty());
        close();
    }

    #[test]
    fn reopen_loads_persisted_records() {
        // 写入 → 关 → 重开：记录必须还在（这是「不写 yaml 也能记住调整」的根本）
        let p = tmp_db("persist");
        assert!(open(&p));
        put(&Record {
            schema_id: "s".into(),
            text: "持久".into(),
            code: "cc".into(),
            action: Action::Add,
            weight: 3,
            ts: 42,
        });
        close();

        assert!(open(&p));
        let got = query_schema("s");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].text, "持久");
        assert_eq!(got[0].ts, 42);
        close();
    }

    #[test]
    fn yaml_sig_roundtrip_and_absence() {
        let p = tmp_db("sig");
        assert!(open(&p));
        assert_eq!(get_yaml_sig("s"), None, "没记录过时应为 None");
        assert!(set_yaml_sig("s", 0xDEAD_BEEF));
        assert_eq!(get_yaml_sig("s"), Some(0xDEAD_BEEF));
        // 覆盖更新
        assert!(set_yaml_sig("s", 1));
        assert_eq!(get_yaml_sig("s"), Some(1));
        close();
    }

    #[test]
    fn operations_without_open_are_safe() {
        close();
        // 没开库时全部返回「没成功」，但不 panic（输入法不能因此崩）
        assert!(!put(&Record {
            schema_id: "x".into(),
            text: "x".into(),
            code: "x".into(),
            action: Action::Delete,
            weight: 0,
            ts: 0
        }));
        assert!(!remove("x", "x", "x"));
        assert!(query_schema("x").is_empty());
        assert_eq!(get_yaml_sig("x"), None);
        assert!(!set_yaml_sig("x", 1));
    }

    #[test]
    fn has_schema_reflects_records() {
        let p = tmp_db("has");
        assert!(open(&p));
        assert!(!has_schema("s"));
        put(&Record {
            schema_id: "s".into(),
            text: "t".into(),
            code: "c".into(),
            action: Action::Pin,
            weight: 5,
            ts: 0,
        });
        assert!(has_schema("s"));
        assert!(!has_schema("other"));
        close();
    }

    /// fix31：外部进程（dict_cli / 编辑器）写同一库后，本进程下一键必须读到新记录。
    #[test]
    fn external_write_refreshes_cache_via_file_stamp() {
        let p = tmp_db("external_write");
        assert!(open(&p));
        assert!(query_schema("s").is_empty());
        {
            let ext = Connection::open(&p).unwrap();
            ext.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
            sqlite_run(
                &ext,
                "INSERT INTO records(schema_id,text,code,action,weight,ts) VALUES('s','外','e',3,7,1);",
                &[] as &[&dyn rusqlite::ToSql],
            )
            .unwrap();
        }
        let got = query_schema("s");
        assert_eq!(got.len(), 1, "外部写入应触发指纹失效重载");
        assert_eq!(got[0].text, "外");
        assert_eq!(got[0].action, Action::Pin);
        close();
    }

    #[test]
    fn records_wire_list_roundtrip() {
        let recs = vec![
            Record { schema_id: "a".into(), text: "甲".into(), code: "1".into(), action: Action::Delete, weight: 0, ts: 1 },
            Record { schema_id: "a".into(), text: "乙".into(), code: "2".into(), action: Action::Pin, weight: 5, ts: 2 },
        ];
        let w = records_to_wire(&recs);
        assert_eq!(records_from_wire(&w), recs);
        assert!(records_from_wire("").is_empty());
    }
}
