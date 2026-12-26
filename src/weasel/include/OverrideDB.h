#pragma once

// 候选调整的「数据库」持久化层（自包含嵌入式库，无需外部依赖）。
//
// 取代原来直接改 .dict.yaml 源码的做法：
//   * 日常调整（删 / 调序 / 增）只写这个库，毫秒级，不触发重编译；
//   * 改源码 yaml 才会触发「重新部署成数据库」（把 yaml 灌进来比对）；
//   * 库与 yaml 不一致时由调用方弹确认框让用户拍板。
//
// 存储为二进制库文件（candidate_overrides.db，位于用户目录），
// 不是 yaml，符合「词库改成数据库形式」的诉求。

#include <cstdint>
#include <mutex>
#include <string>
#include <vector>

namespace candidate_overrides {

}  // namespace candidate_overrides

// 前向声明 SQLite 句柄，避免把 sqlite3.h 暴露给所有包含本头的地方。
struct sqlite3;

namespace candidate_overrides {

// 调整动作
enum class Action : int {
  Delete = 0,   // 删除候选
  Reorder = 1,  // 调序（按 weight 越大越靠前）
  Add = 2,      // 新增候选
  // 固定位次：weight 存目标显示位置（1 起，例如 5 = 第 5 位）。
  // 目前由 AI 候选使用 —— 它写进码表时权重给得很高，会挤到最前面，
  // 用一条 Pin 记录把它压回「第 4 个候选之后」。
  // 手动删除 / 调序同一条词会按 (schema_id,text,code) 覆盖掉这条记录，
  // 所以人工操作天然优先于 Pin。
  Pin = 3,
};

// 一条覆盖记录。key = (schema_id, text, code)
struct Record {
  std::string schema_id;
  std::string text;
  std::string code;
  Action action = Action::Delete;
  int weight = 0;
  int64_t ts = 0;  // 创建/更新时间（epoch 秒）
};

// 每个方案记录一份「源码 yaml 指纹」，用于快速判断源码是否变动过。
struct SchemaSig {
  std::string schema_id;
  uint64_t yaml_sig = 0;  // yaml 词典链的内容指纹
  int64_t ts = 0;
};

class OverrideDB {
 public:
  OverrideDB();
  ~OverrideDB();

  // 打开（不存在则创建空库）。返回是否成功。
  bool Open(const std::wstring& path);
  bool Open(const std::string& utf8_path);

  // 写入/更新一条记录（同 key 覆盖）。
  bool Put(const Record& r);
  // 删除一条记录（按 schema_id + text + code，不限 action）。
  bool Remove(const std::string& schema_id,
              const std::string& text,
              const std::string& code);
  // 取某方案的全部记录。
  std::vector<Record> QuerySchema(const std::string& schema_id) const;
  // 是否存在某方案的记录。
  bool HasSchema(const std::string& schema_id) const;

  // 源码指纹
  bool SetYamlSig(const std::string& schema_id, uint64_t sig);
  uint64_t GetYamlSig(const std::string& schema_id) const;
  // 源码是否自上次记录后变动过
  bool YamlChanged(const std::string& schema_id, uint64_t current_sig) const;

  // 持久化到磁盘。Rust 侧是写穿透（每次 Put/Remove 即时落库），
  // 保留此接口只为调用方兼容，实际是空操作。
  bool Save();
  void Close();

  // 当前全部记录（供调试/导出）。
  std::vector<Record> AllRecords() const;

 private:
  mutable std::mutex mu_;
  std::wstring path_;
  // 2026-11-19：**实现已整块迁到 Rust**（`weasel_core::override_db`）。
  // 本对象不再持有 sqlite 连接、内存缓存与脏标志 —— 那套 C++ 实现在迁移时
  // 直接删除了，理由见 OverrideDB.cpp 顶部注释（两套实现并存必然漂移）。
};

// 计算一串「文件路径 + 大小 + 修改时间」的指纹（用于判断源码 yaml 是否变动）。
uint64_t HashYamlChain(const std::vector<std::wstring>& dict_chain);

// 进程级单例：渲染层读取、候选操作写入，统一走这一个实例。
OverrideDB& OverrideDBInstance();

}  // namespace candidate_overrides
