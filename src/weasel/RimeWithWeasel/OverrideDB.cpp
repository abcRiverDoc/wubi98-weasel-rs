#include "stdafx.h"

#include <OverrideDB.h>
#include <WeaselCoreLink.h>
#include <WeaselCoreLinkServer.h>
#include <WeaselUtility.h>

#include <ctime>
#include <set>

#include <Windows.h>

namespace fs = std::filesystem;

// 候选调整的「数据库」层（2026-11-19 完全 Rust 化）。
//
// 历史沿革：这里原本是自包含的 C++ SQLite 实现（546 行），2026-11-19 整块
// 迁到 `weasel_core::override_db`（`rusqlite` + bundled sqlite3）。
//
// **本文件现在是纯转发层**：把调用转成 wire 报文交给 Rust，再把结果解回来。
// 原来的 sqlite 连接、建表、写穿透、旧版 WOVRDB01 导入全部删掉了 ——
// 两套实现并存最容易出的事就是「两边语义悄悄漂移」，比如取码那边
// `emplace`（不覆盖）与 `insert`（覆盖）搞混，取到的码完全不同。
//
// # 降级行为
//
// `weasel_core.dll` 缺失 / ABI 不符 / 导出不全时：
//   Open      → false（库打不开）
//   Put/Remove→ false
//   QuerySchema / AllRecords → 空
//   GetYamlSig→ 0
// 也就是「候选调整功能失效，但输入法照常打字」。这是刻意选择：宁可功能降级，
// 也不要为了兜底再养一份 C++ 实现。

namespace candidate_overrides {

namespace {

// ---- 与 `weasel_core::override_db` 的 wire 约定 ----
// 字段用 \x1f 分隔、记录用 \x1e 分隔：候选文本里不会出现这两个控制字符，
// 比用 \t/\n 安全（词条理论上可能含制表符）。
constexpr char kWireFS = '\x1f';
constexpr char kWireRS = '\x1e';

std::string RecordWire(const Record& r) {
  std::string s;
  s.reserve(r.schema_id.size() + r.text.size() + r.code.size() + 32);
  s += r.schema_id;
  s += kWireFS;
  s += r.text;
  s += kWireFS;
  s += r.code;
  s += kWireFS;
  s += std::to_string(static_cast<int>(r.action));
  s += kWireFS;
  s += std::to_string(r.weight);
  s += kWireFS;
  s += std::to_string(r.ts);
  return s;
}

std::string KeyWire(const std::string& a, const std::string& b,
                    const std::string& c) {
  std::string s = a;
  s += kWireFS;
  s += b;
  s += kWireFS;
  s += c;
  return s;
}

// 解析 wire 列表。任何一行字段数不对就整段判为非法 —— 宁可返回空，
// 也不要拿半份数据去渲染候选（那会让用户看到错误的顺序）。
bool ParseRecordsWire(const std::string& w, std::vector<Record>* out) {
  out->clear();
  if (w.empty())
    return true;
  size_t pos = 0;
  while (pos <= w.size()) {
    size_t rs = w.find(kWireRS, pos);
    std::string line =
        (rs == std::string::npos) ? w.substr(pos) : w.substr(pos, rs - pos);
    pos = (rs == std::string::npos) ? w.size() + 1 : rs + 1;
    if (line.empty())
      continue;
    std::vector<std::string> f;
    size_t p = 0;
    while (true) {
      size_t fsp = line.find(kWireFS, p);
      f.push_back((fsp == std::string::npos) ? line.substr(p)
                                             : line.substr(p, fsp - p));
      if (fsp == std::string::npos)
        break;
      p = fsp + 1;
    }
    if (f.size() != 6)
      return false;
    Record r;
    r.schema_id = f[0];
    r.text = f[1];
    r.code = f[2];
    r.action = static_cast<Action>(std::atoi(f[3].c_str()));
    r.weight = std::atoi(f[4].c_str());
    r.ts = std::strtoll(f[5].c_str(), nullptr, 10);
    out->push_back(std::move(r));
  }
  return true;
}

}  // namespace

OverrideDB::OverrideDB() = default;
OverrideDB::~OverrideDB() = default;

bool OverrideDB::Open(const std::wstring& path) {
  std::lock_guard<std::mutex> lk(mu_);
  path_ = path;
  return weasel_core_link::OverridesDbOpen(wstring_to_string(path, CP_UTF8));
}

bool OverrideDB::Open(const std::string& utf8_path) {
  std::lock_guard<std::mutex> lk(mu_);
  path_ = u8tow(utf8_path);
  return weasel_core_link::OverridesDbOpen(utf8_path);
}

bool OverrideDB::Put(const Record& r) {
  std::lock_guard<std::mutex> lk(mu_);
  return weasel_core_link::OverridesDbPut(RecordWire(r));
}

bool OverrideDB::Remove(const std::string& schema_id,
                        const std::string& text,
                        const std::string& code) {
  std::lock_guard<std::mutex> lk(mu_);
  bool existed = false;
  if (!weasel_core_link::OverridesDbRemove(KeyWire(schema_id, text, code),
                                           &existed))
    return false;
  return existed;
}

std::vector<Record> OverrideDB::QuerySchema(const std::string& schema_id) const {
  std::lock_guard<std::mutex> lk(mu_);
  std::string wire;
  std::vector<Record> out;
  if (weasel_core_link::OverridesDbQuerySchema(schema_id, &wire))
    ParseRecordsWire(wire, &out);
  return out;
}

bool OverrideDB::HasSchema(const std::string& schema_id) const {
  std::lock_guard<std::mutex> lk(mu_);
  return weasel_core_link::OverridesDbHasSchema(schema_id);
}

bool OverrideDB::SetYamlSig(const std::string& schema_id, uint64_t sig) {
  std::lock_guard<std::mutex> lk(mu_);
  return weasel_core_link::OverridesDbSetSig(schema_id + kWireFS +
                                             std::to_string(sig));
}

uint64_t OverrideDB::GetYamlSig(const std::string& schema_id) const {
  std::lock_guard<std::mutex> lk(mu_);
  uint64_t sig = 0;
  if (!weasel_core_link::OverridesDbGetSig(schema_id, &sig))
    return 0;  // Rust 不可用 → 「没有记录」，与从未记录过等价
  return sig;
}

bool OverrideDB::YamlChanged(const std::string& schema_id,
                             uint64_t current_sig) const {
  return GetYamlSig(schema_id) != current_sig;
}

std::vector<Record> OverrideDB::AllRecords() const {
  std::lock_guard<std::mutex> lk(mu_);
  std::string wire;
  std::vector<Record> out;
  if (weasel_core_link::OverridesDbAll(&wire))
    ParseRecordsWire(wire, &out);
  return out;
}

bool OverrideDB::Save() {
  // Rust 侧是写穿透（每次 Put/Remove 即时落库），没有「攒着等 Save」的语义。
  return true;
}

void OverrideDB::Close() {
  std::lock_guard<std::mutex> lk(mu_);
  weasel_core_link::OverridesDbClose();
}

// FNV-1a 64 位：把整条词典链的「路径 + 大小 + mtime」折叠成一个指纹。
// 只 stat 不读内容，所以即使主码表几十万行也很快。
uint64_t HashYamlChain(const std::vector<std::wstring>& chain) {
  const uint64_t kOffset = 14695981039346656037ULL;
  const uint64_t kPrime = 1099511628211ULL;
  uint64_t h = kOffset;
  auto mix = [&](const void* data, size_t n) {
    const uint8_t* p = static_cast<const uint8_t*>(data);
    for (size_t i = 0; i < n; ++i) {
      h ^= p[i];
      h *= kPrime;
    }
  };
  std::error_code ec;
  for (const std::wstring& f : chain) {
    std::wstring low = f;
    for (wchar_t& c : low)
      if (c >= L'A' && c <= L'Z')
        c = static_cast<wchar_t>(c - L'A' + L'a');
    mix(low.data(), low.size() * sizeof(wchar_t));
    const auto s = fs::file_size(fs::path(f), ec);
    uint64_t sz = ec ? 0 : static_cast<uint64_t>(s);
    mix(&sz, sizeof(sz));
    const auto mt = fs::last_write_time(fs::path(f), ec);
    uint64_t m = ec ? 0
                    : static_cast<uint64_t>(mt.time_since_epoch().count());
    mix(&m, sizeof(m));
  }
  return h;
}

// 进程级单例：渲染层读、候选操作写，都走这一个实例，内部用 mutex 保护并发。
static OverrideDB* g_instance = nullptr;

OverrideDB& OverrideDBInstance() {
  if (!g_instance)
    g_instance = new OverrideDB();
  return *g_instance;
}

}  // namespace candidate_overrides
