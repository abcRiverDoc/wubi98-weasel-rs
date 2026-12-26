#include "stdafx.h"

#include <DictEditor.h>
#include <WeaselCoreLink.h>
#include <WeaselCoreLinkServer.h>
#include <WeaselUtility.h>

#include <algorithm>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <map>
#include <mutex>
#include <set>
#include <string>
#include <string_view>
#include <vector>

namespace fs = std::filesystem;

namespace candidate_ops {

// ---------------------------------------------------------------------------
// 码表文件的数据体
// ---------------------------------------------------------------------------
//
// 主码表 37 万行 / 5.8MB。最早的写法是「每次操作都重新读盘 + 逐行切分 +
// 逐行解析」，实测一次删除要 1.4 秒，而且全部同步跑在处理击键的线程上，
// 用户看到的就是输入法卡死。
//
// 现在的做法：
//   * 整个文件读进一个 std::string（data），行只记 (起点, 长度)；
//   * 顺手建一张紧凑的倒排索引：所有「键 → 行号」对按字典序排在一个
//     连续数组里，键用 (blob 起点, 长度) 表示，不额外分配字符串；
//   * 解析结果按文件缓存（强引用 + LRU），用 (大小, 修改时间) 失效。
//
// 这样 37 万行的码表常驻内存约 17MB，单次查询退化成一次二分查找（微秒级），
// 第一次操作要付一次解析钱（约 0.7 秒，且在后台线程上，不卡输入法），
// 之后每次操作基本是瞬时的。

// 倒排索引里的一条：key 是 blob 的一段区间，line 是它在 lines 里的下标
struct KeyRef {
  uint32_t off = 0;
  uint32_t len = 0;
  uint32_t line = 0;
};

// 一张「键 → 行号」的紧凑索引。
// 不用 unordered_map<string, vector<uint32_t>>：那玩意儿每个 key 都要
// 分配节点 + string + vector，37 万个词算下来上百 MB，输入法吃不住。
struct KeyIndex {
  std::string blob;
  std::vector<KeyRef> refs;

  bool empty() const { return refs.empty(); }

  void Add(std::string_view key, uint32_t line) {
    uint32_t off = static_cast<uint32_t>(blob.size());
    blob.append(key.data(), key.size());
    refs.push_back(KeyRef{off, static_cast<uint32_t>(key.size()), line});
  }

  std::string_view KeyText(const KeyRef& r) const {
    return std::string_view(blob).substr(r.off, r.len);
  }

  void Sort() {
    std::sort(refs.begin(), refs.end(),
              [this](const KeyRef& a, const KeyRef& b) {
                return KeyText(a) < KeyText(b);
              });
  }

  // 所有 key == text 的连续区间 [lo, hi)
  void EqualRange(std::string_view text, size_t& lo, size_t& hi) const {
    lo = static_cast<size_t>(
        std::lower_bound(refs.begin(), refs.end(), text,
                         [this](const KeyRef& r, std::string_view v) {
                           return KeyText(r) < v;
                         }) - refs.begin());
    hi = static_cast<size_t>(
        std::upper_bound(refs.begin(), refs.end(), text,
                         [this](std::string_view v, const KeyRef& r) {
                           return v < KeyText(r);
                         }) - refs.begin());
  }
};

struct DictDocBody {
  std::wstring path;
  std::string data;                    // 全文（去掉 BOM），行尾符保留
  std::vector<uint32_t> line_off;      // 每行起点
  std::vector<uint32_t> line_len;      // 每行长度（不含行尾符）
  std::vector<char> is_entry;          // 每行是否是词条行
  std::vector<uint16_t> group_idx;     // 每行所属分组 +1（0 = 无分组）
  std::vector<std::string> group_names;
  bool crlf = true;
  bool trailing_newline = true;
  bool bom = false;
  size_t body_start = 0;
  ColumnMap cols;
  bool has_groups = false;

  KeyIndex by_text;
  KeyIndex by_code;

  size_t count() const { return line_off.size(); }
  std::string_view line(size_t i) const {
    return std::string_view(data).substr(line_off[i], line_len[i]);
  }
  std::string_view group_of(size_t i) const {
    if (i >= group_idx.size() || group_idx[i] == 0)
      return std::string_view();
    const size_t k = static_cast<size_t>(group_idx[i]) - 1;
    return k < group_names.size() ? std::string_view(group_names[k])
                                  : std::string_view();
  }
};

namespace {

std::string_view Trim(std::string_view s) {
  size_t b = 0, e = s.size();
  while (b < e && static_cast<unsigned char>(s[b]) <= ' ')
    ++b;
  while (e > b && static_cast<unsigned char>(s[e - 1]) <= ' ')
    --e;
  return s.substr(b, e - b);
}

std::string TrimStr(std::string_view s) {
  std::string_view t = Trim(s);
  return std::string(t.data(), t.size());
}

bool StartsWith(std::string_view s, const char* prefix) {
  std::string_view p(prefix);
  return s.size() >= p.size() && 0 == s.compare(0, p.size(), p);
}

std::string StripQuotes(std::string_view s) {
  std::string t = TrimStr(s);
  if (t.size() >= 2) {
    char c = t.front();
    if ((c == '"' || c == '\'') && t.back() == c)
    t = t.substr(1, t.size() - 2);
  }
  return t;
}

// 去掉行尾注释。引号里的 '#' 不算注释（码表里偶尔会有）。
std::string StripInlineComment(std::string_view s) {
  char quote = 0;
  for (size_t i = 0; i < s.size(); ++i) {
    char c = s[i];
    if (quote) {
      if (c == quote)
        quote = 0;
    } else if (c == '"' || c == '\'') {
      quote = c;
    } else if (c == '#') {
      return std::string(s.substr(0, i));
    }
  }
  return std::string(s);
}

// 把列表项归一化成裸 id，兼容行内 flow mapping：
//     {schema: wubi98_ci}  ->  wubi98_ci
//     schema: wubi98_ci    ->  wubi98_ci
//     wubi98_ci            ->  wubi98_ci
// 对 columns / import_tables 这类纯标量列表无副作用。
std::string NormalizeListItem(std::string_view raw) {
  std::string s = TrimStr(raw);
  if (s.size() >= 2 && s.front() == '{' && s.back() == '}')
    s = TrimStr(std::string_view(s).substr(1, s.size() - 2));
  // 行内 "schema: xxx"
  const char* kSchema = "schema";
  if (StartsWith(s, kSchema)) {
    std::string rest = TrimStr(std::string_view(s).substr(strlen(kSchema)));
    if (!rest.empty() && rest.front() == ':')
      s = TrimStr(std::string_view(rest).substr(1));
  }
  while (!s.empty() && (s.back() == ',' || s.back() == '}'))
    s.pop_back();
  return StripQuotes(s);
}

bool ContainsNonAscii(std::string_view s) {
  for (unsigned char c : s)
    if (c > 0x7f)
    return true;
  return false;
}

// 编码列通常只包含字母数字
bool IsCodeLike(std::string_view s) {
  if (s.empty())
    return false;
  for (char c : s) {
    if (!((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
          (c >= '0' && c <= '9')))
      return false;
  }
  return true;
}

std::string Lower(std::string_view s) {
  std::string r(s);
  for (char& c : r)
    if (c >= 'A' && c <= 'Z')
    c = static_cast<char>(c - 'A' + 'a');
  return r;
}

std::vector<std::string_view> SplitFields(std::string_view line) {
  std::vector<std::string_view> out;
  if (line.find('\t') != std::string_view::npos) {
    size_t start = 0;
    for (;;) {
      size_t pos = line.find('\t', start);
      if (pos == std::string_view::npos) {
        out.push_back(line.substr(start));
        break;
      }
      out.push_back(line.substr(start, pos - start));
      start = pos + 1;
    }
  } else {
    size_t start = 0;
    for (;;) {
      size_t pos = line.find_first_of(" \t", start);
      if (pos == std::string_view::npos) {
      out.push_back(line.substr(start));
      break;
    }
    if (pos > start)
      out.push_back(line.substr(start, pos - start));
    start = pos + 1;
    }
  }
  return out;
}

std::string JoinTabs(const std::vector<std::string>& parts) {
  std::string out;
  for (size_t i = 0; i < parts.size(); ++i) {
    if (i)
      out += '\t';
    out += parts[i];
  }
  return out;
}

// 把整个文件读进来，切出「行起点 / 行长度」，行尾符仍留在 data 里。
bool ReadLines(const fs::path& p,
               std::string& data,
               std::vector<uint32_t>& off,
               std::vector<uint32_t>& len,
               bool& crlf,
               bool& trailing_newline,
               bool& bom) {
  std::ifstream in(p.c_str(), std::ios::binary);
  if (!in)
    return false;
  data.assign((std::istreambuf_iterator<char>(in)),
              std::istreambuf_iterator<char>());
  bom = false;
  if (data.size() >= 3 && static_cast<unsigned char>(data[0]) == 0xEF &&
    static_cast<unsigned char>(data[1]) == 0xBB &&
    static_cast<unsigned char>(data[2]) == 0xBF) {
      bom = true;
      data.erase(0, 3);
  }

  off.clear();
  len.clear();
  crlf = false;
  trailing_newline = false;

  size_t start = 0;
  for (size_t i = 0; i < data.size(); ++i) {
    if (data[i] != '\n')
      continue;
    size_t end = i;
    if (end > start && data[end - 1] == '\r') {
      --end;
      crlf = true;
    }
    off.push_back(static_cast<uint32_t>(start));
    len.push_back(static_cast<uint32_t>(end - start));
    start = i + 1;
    trailing_newline = true;
  }
  if (start < data.size()) {
    off.push_back(static_cast<uint32_t>(start));
    len.push_back(static_cast<uint32_t>(data.size() - start));
    trailing_newline = false;
  }
  return true;
}

// 只读码表头部：遇到 "..."（正文开始）就停（"..." 本身也会返回）。
// import_tables / columns 都写在头部，为找这两行把 37 万行正文一起读进来太亏。
bool ReadHeaderLines(const fs::path& p,
                     std::vector<std::string>& out,
                     bool& crlf,
                     bool& bom) {
  out.clear();
  std::ifstream in(p.c_str(), std::ios::binary);
  if (!in)
    return false;
  bom = false;
  crlf = false;
  std::string cur;
  for (;;) {
    int c = in.get();
    bool eof = (c == EOF);
    if (eof || c == '\n') {
      if (!cur.empty() && cur.back() == '\r') {
        cur.pop_back();
        crlf = true;
      }
      if (!eof || !cur.empty())
        out.push_back(cur);
      cur.clear();
      if (eof)
        break;
      continue;
    }
    cur.push_back(static_cast<char>(c));
    // BOM 只在文件开头
    if (out.empty() && cur.size() == 3 &&
      static_cast<unsigned char>(cur[0]) == 0xEF &&
      static_cast<unsigned char>(cur[1]) == 0xBB &&
      static_cast<unsigned char>(cur[2]) == 0xBF) {
      bom = true;
      cur.clear();
      continue;
    }
    if (cur == "...") {
      out.push_back(cur);   // 让 FindBodyStart 能定位到它
      break;
    }
  }
  return true;
}


size_t FindBodyStart(const std::vector<std::string>& lines) {
  for (size_t i = 0; i < lines.size(); ++i) {
    if (Trim(lines[i]) == "...")
      return i + 1;
  }
  return 0;
}

std::vector<std::string> ParseYamlList(const std::vector<std::string>& lines,
                                       size_t body_start,
                                       const char* key) {
  std::vector<std::string> out;
  // body_start 是「正文起始行」：码表靠 header 后面的 `...` 定位，返回其下一行。
  // 方案文件（*.schema.yaml）通常**没有** `...`，FindBodyStart 会返回 0；
  // 这时必须扫全文，否则 for 一次都不进 —— 表现就是「方案里没有
  // translator/dictionary 配置」，但文件里明明有。
  const size_t limit = (body_start > 0 && body_start <= lines.size())
                        ? body_start
                        : lines.size();
  for (size_t i = 0; i < limit; ++i) {
    std::string_view t = Trim(lines[i]);
    if (!StartsWith(t, key))
      continue;
    std::string val = StripInlineComment(t.substr(strlen(key)));

    // 写法一：key: [a, b, c]
    if (!val.empty() && val.front() == '[') {
      size_t rb = val.find(']');
      std::string inner =
          (rb == std::string::npos) ? val.substr(1) : val.substr(1, rb - 1);
      size_t start = 0;
      for (;;) {
        size_t pos = inner.find(',', start);
        std::string item = (pos == std::string::npos)
                    ? inner.substr(start)
                    : inner.substr(start, pos - start);
        item = NormalizeListItem(item);
        if (!item.empty())
          out.push_back(item);
        if (pos == std::string::npos)
          break;
        start = pos + 1;
      }
      return out;
    }

    // 写法二：key: value（行内标量）
    //   `dictionary: wubi98_ci.extended` —— 方案里最常见的写法就走这里。
    //   之前漏了这一支，于是明明文件里有配置却报
    //   「方案里没有 translator/dictionary 配置」。
    if (!val.empty()) {
      std::string v = NormalizeListItem(val);
      if (!v.empty())
        out.push_back(v);
      return out;
    }

    // 写法三：key: 下面跟 "- a" / "- b"
    for (size_t j = i + 1; j < limit; ++j) {
      std::string_view t2 = Trim(lines[j]);
      if (t2.empty() || StartsWith(t2, "#"))
        continue;  // 空行 / 注释行跳过
      if (StartsWith(t2, "-")) {
        std::string item =
            NormalizeListItem(StripInlineComment(t2.substr(1)));
        if (!item.empty())
          out.push_back(item);
      } else {
        break;
      }
    }
    return out;
  }
  return out;
}

std::wstring ToLowerPath(std::wstring s) {
  for (wchar_t& c : s) {
    if (c >= L'A' && c <= L'Z')
      c = static_cast<wchar_t>(c - L'A' + L'a');
  }
  return s;
}

std::wstring CacheKey(const std::wstring& path) {
  std::error_code ec;
  return ToLowerPath(fs::weakly_canonical(fs::path(path), ec).wstring());
}

void CollectChain(const std::string& dict_name,
                  int depth,
                  std::vector<std::wstring>& out,
                  std::set<std::wstring>& seen);

}  // namespace

bool WriteLines(const fs::path& p,
                const std::vector<std::string>& lines,
                bool crlf,
                bool trailing_newline,
                bool bom,
                std::wstring* err) {
  std::string eol = crlf ? "\r\n" : "\n";
  std::string data;
  if (bom)
    data += "\xEF\xBB\xBF";
  for (size_t i = 0; i < lines.size(); ++i) {
    data += lines[i];
    if (i + 1 < lines.size())
    data += eol;
    else if (trailing_newline)
    data += eol;
  }
  std::wstring tmp = p.wstring() + L".tmp";
  {
    std::ofstream out(tmp.c_str(), std::ios::binary | std::ios::trunc);
    if (!out) {
      if (err)
        *err = L"写临时文件失败: " + tmp;
      return false;
    }
    out.write(data.data(), static_cast<std::streamsize>(data.size()));
    out.flush();
  }
  if (!MoveFileExW(tmp.c_str(), p.c_str(),
                   MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)) {
    if (err)
      *err = L"替换原文件失败: " + p.wstring();
    DeleteFileW(tmp.c_str());
    return false;
  }
  return true;
}

// ---- DictDoc 访问器 ----

const std::wstring& DictDoc::path() const { return body->path; }
size_t DictDoc::line_count() const { return body->count(); }
std::string_view DictDoc::line(size_t i) const { return body->line(i); }
std::string_view DictDoc::group_of(size_t i) const {
  return body->group_of(i);
}
const std::vector<char>& DictDoc::is_entry() const { return body->is_entry; }
bool DictDoc::crlf() const { return body->crlf; }
bool DictDoc::trailing_newline() const { return body->trailing_newline; }
bool DictDoc::bom() const { return body->bom; }
size_t DictDoc::body_start() const { return body->body_start; }
const ColumnMap& DictDoc::cols() const { return body->cols; }
bool DictDoc::has_groups() const { return body->has_groups; }

namespace {

// ============ 码表解析结果缓存 ============

struct FileStamp {
  uintmax_t size = 0;
  int64_t mtime = 0;
  bool operator==(const FileStamp& o) const {
    return size == o.size && mtime == o.mtime;
  }
};

bool StatFile(const fs::path& p, FileStamp* out) {
  std::error_code ec;
  const uintmax_t s = fs::file_size(p, ec);
  if (ec)
    return false;
  const auto t = fs::last_write_time(p, ec);
  if (ec)
    return false;
  out->size = s;
  out->mtime = static_cast<int64_t>(t.time_since_epoch().count());
  return true;
}

std::mutex& CacheMutex() {
  static std::mutex m;
  return m;
}

// 强引用缓存 + 简单 LRU。
//
// 之前用 weak_ptr 存，结果 DictDoc 一析构（一次操作结束就析构）缓存条目立刻
// 失效，下次查询又得重新解析 37 万行 —— 等于没缓存。所以这里必须存强引用。
// 内存按文件算，主码表约 17MB，所以条数给上限，超出按最久未访问淘汰。
struct CacheEntry {
  FileStamp stamp;
  std::shared_ptr<const DictDocBody> body;
  uint64_t last_used = 0;
};

std::map<std::wstring, CacheEntry>& Cache() {
  static std::map<std::wstring, CacheEntry> m;
  return m;
}

const size_t kMaxCacheEntries = 3;

uint64_t NextTick() {
  static uint64_t t = 0;
  return ++t;
}

// 真正解析一个码表文件：读盘 → 切行 → 逐行解析 → 建索引
std::shared_ptr<const DictDocBody> ParseFile(const std::wstring& path,
                                             std::wstring* err) {
  auto b = std::make_shared<DictDocBody>();
  b->path = path;
  if (!ReadLines(fs::path(path), b->data, b->line_off, b->line_len, b->crlf,
                 b->trailing_newline, b->bom)) {
    if (err)
      *err = L"打不开文件: " + path;
    return nullptr;
  }

  const size_t n = b->count();
  // 头部（到 "..." 为止）行数很少，物化成 vector<string> 交给 ParseColumns
  std::vector<std::string> header;
  b->body_start = 0;
  for (size_t i = 0; i < n; ++i) {
    header.emplace_back(b->line(i));
    if (Trim(b->line(i)) == "...") {
      b->body_start = i + 1;
      break;
    }
  }
  b->cols = ParseColumns(header, header.size());
  b->is_entry.assign(n, 0);
  b->group_idx.assign(n, 0);

  uint16_t cur_group = 0;
  for (size_t i = b->body_start; i < n; ++i) {
    std::string_view t = Trim(b->line(i));
    if (t.empty())
      continue;
    if (StartsWith(t, "##")) {
      b->has_groups = true;
      b->group_names.push_back(TrimStr(t.substr(2)));
      cur_group = static_cast<uint16_t>(b->group_names.size());
      continue;
    }
    if (t[0] == '#')
      continue;
    Entry e;
    if (!ParseEntryLine(b->line(i), b->cols, e))
      continue;
    b->is_entry[i] = 1;
    b->group_idx[i] = cur_group;
    b->by_text.Add(e.text, static_cast<uint32_t>(i));
    b->by_code.Add(e.code, static_cast<uint32_t>(i));
  }
  b->by_text.Sort();
  b->by_code.Sort();
  return b;
}

std::shared_ptr<const DictDocBody> GetBody(const std::wstring& path,
                                          std::wstring* err) {
  const std::wstring key = CacheKey(path);
  FileStamp st;
  if (!StatFile(fs::path(path), &st)) {
    if (err)
      *err = L"打不开文件: " + path;
    return nullptr;
  }
  {
    std::lock_guard<std::mutex> lk(CacheMutex());
    const auto it = Cache().find(key);
    if (it != Cache().end() && it->second.stamp == st && it->second.body) {
      it->second.last_used = NextTick();
      return it->second.body;   // 缓存命中：不再碰磁盘
    }
  }

  auto b = ParseFile(path, err);
  if (!b)
    return nullptr;

  {
    std::lock_guard<std::mutex> lk(CacheMutex());
    CacheEntry e;
    e.stamp = st;
    e.body = b;
    e.last_used = NextTick();
    Cache()[key] = e;
    while (Cache().size() > kMaxCacheEntries) {
      auto victim = Cache().begin();
      for (auto i = Cache().begin(); i != Cache().end(); ++i)
        if (i->second.last_used < victim->second.last_used)
          victim = i;
      Cache().erase(victim);
    }
  }
  return b;
}

std::vector<Hit> ScanByIndex(const DictDocBody& b, std::string_view key,
                            bool by_code, const std::string& text,
                            const std::string& code) {
  std::vector<Hit> out;
  size_t lo = 0, hi = 0;
  const KeyIndex& idx = by_code ? b.by_code : b.by_text;
  if (idx.empty())
    return out;
  idx.EqualRange(key, lo, hi);
  std::vector<uint32_t> lines;
  lines.reserve(hi - lo);
  for (size_t k = lo; k < hi; ++k)
    lines.push_back(idx.refs[k].line);
  std::sort(lines.begin(), lines.end());
  for (uint32_t i : lines) {
    Entry e;
    if (!ParseEntryLine(b.line(i), b.cols, e))
      continue;
    if (!text.empty() && e.text != text)
      continue;
    if (!code.empty() && e.code != code)
      continue;
    Hit h;
    h.file = b.path;
    std::string_view g = b.group_of(i);
    h.group.assign(g.data(), g.size());
    h.entry = e;
    h.line = i;
    out.push_back(h);
  }
  return out;
}

void CollectChain(const std::string& dict_name,
                  int depth,
                  std::vector<std::wstring>& out,
                  std::set<std::wstring>& seen) {
  if (depth > 3 || dict_name.empty())
    return;
  fs::path user_dir = WeaselUserDataPath();
  fs::path shared_dir = WeaselSharedDataPath();
  std::wstring file_name = u8tow(dict_name) + L".dict.yaml";
  // 2026-11-18 修：码表文件同样在子目录里。
  // rime 的布局是 `dict/<名字里的点换成目录>/<名字>.dict.yaml`，例如
  //   wubi98_ci.extended → dict\wubi98_ci\extended\wubi98_ci.extended.dict.yaml
  //   luna_pinyin        → dict\luna_pinyin\luna_pinyin.dict.yaml
  // 原实现只找 `<base>\<name>.dict.yaml`，于是链永远是空的 ——
  // 码表编辑 / 查询功能一调用就弹「没能定位当前方案的码表」。
  std::wstring sub_path = file_name;
  for (wchar_t& c : sub_path) {
    if (c == L'.')
      c = L'\\';
  }
  fs::path target;
  std::vector<fs::path> cands;
  cands.push_back(user_dir / file_name);
  cands.push_back(user_dir / L"dict" / sub_path);
  cands.push_back(shared_dir / file_name);
  cands.push_back(shared_dir / L"dict" / sub_path);
  for (const fs::path& c : cands) {
    std::error_code ec;
    if (fs::exists(c, ec)) {
      target = c;
      break;
    }
  }
  if (target.empty())
    return;
  std::error_code ec;
  std::wstring key = ToLowerPath(fs::weakly_canonical(target, ec).wstring());
  if (seen.count(key))
    return;
  seen.insert(key);
  out.push_back(target.wstring());
  for (const std::string& sub : ParseImportTables(target.wstring()))
    CollectChain(sub, depth + 1, out, seen);
}

}  // namespace

// ---- 列解析 ----

ColumnMap ParseColumns(const std::vector<std::string>& lines,
                       size_t body_start) {
  ColumnMap m;
  std::vector<std::string> names = ParseYamlList(lines, body_start, "columns:");
  std::map<std::string, int> index_by_name;
  for (size_t i = 0; i < names.size(); ++i)
    index_by_name[names[i]] = static_cast<int>(i);
  if (!index_by_name.empty()) {
    m.declared = true;
    auto take = [&](const char* name, int fallback) {
      auto it = index_by_name.find(name);
      return it == index_by_name.end() ? fallback : it->second;
    };
    m.text_col = take("text", 0);
    m.code_col = take("code", 1);
    m.weight_col = take("weight", 2);
  }
  return m;
}

bool ParseEntryLine(std::string_view line,
                    const ColumnMap& cols,
                    Entry& out) {
  std::string_view trimmed = Trim(line);
  if (trimmed.empty() || trimmed[0] == '#')
    return false;
  std::vector<std::string_view> parts = SplitFields(trimmed);
  if (parts.size() < 2)
    return false;

  int text_col = cols.text_col;
  int code_col = cols.code_col;
  int weight_col = cols.weight_col;

  // 未声明 columns 的老码表：靠内容猜。
  // `a	工` 这种「码在前」的写法在五笔码表里很常见，
  // 判断依据是第一列纯字母数字、第二列含非 ASCII。
  bool code_first = false;
  if (!cols.declared)
    code_first = IsCodeLike(parts[0]) && ContainsNonAscii(parts[1]);
  if (!cols.declared && code_first)
    std::swap(text_col, code_col);

  auto at = [&](int idx) -> std::string_view {
    return (idx >= 0 && idx < static_cast<int>(parts.size()))
               ? parts[idx]
               : std::string_view();
  };

  std::string_view tv = at(text_col);
  std::string_view cv = at(code_col);
  if (tv.empty() || cv.empty())
    return false;
  out.text.assign(tv.data(), tv.size());
  out.code = Lower(cv);

  out.has_weight = false;
  out.weight = 0;
  std::string_view w = at(weight_col);
  if (!w.empty()) {
    bool numeric = true;
    size_t start = (w[0] == '-' || w[0] == '+') ? 1 : 0;
    for (size_t i = start; i < w.size(); ++i)
      if (w[i] < '0' || w[i] > '9')
        numeric = false;
    if (numeric) {
      out.has_weight = true;
      out.weight = atoi(std::string(w).c_str());
    }
  }

  // 权重列之后的剩余列原样保留（stem / 备注）
  out.rest.clear();
  size_t next = static_cast<size_t>(weight_col) + 1;
  if (cols.declared || !code_first) {
    std::vector<std::string> tail;
    for (size_t i = next; i < parts.size(); ++i)
      tail.emplace_back(parts[i]);
    out.rest = JoinTabs(tail);
  }
  return true;
}

std::string ReplaceWeightInLine(std::string_view line,
                               const ColumnMap& cols,
                               int weight) {
  std::vector<std::string_view> sv = SplitFields(Trim(line));
  std::vector<std::string> parts;
  parts.reserve(sv.size());
  for (std::string_view s : sv)
    parts.emplace_back(s.data(), s.size());
  size_t need = static_cast<size_t>(cols.weight_col) + 1;
  while (parts.size() < need)
    parts.push_back(std::string());
  parts[cols.weight_col] = std::to_string(weight);
  return JoinTabs(parts);
}

std::string MakeEntryLine(const Entry& e, const ColumnMap& cols) {
  // 注意：函数名加括号 —— windows.h 定义了 max/min 宏，
  // 直接写 std::max(...) 会被宏顶掉，报 C2589 / C2059。
  size_t slots = static_cast<size_t>(
      (std::max)((std::max)(cols.text_col, cols.code_col),
                 cols.weight_col) + 1);
  std::vector<std::string> parts(slots);
  parts[cols.text_col] = e.text;
  parts[cols.code_col] = e.code;
  parts[cols.weight_col] =
      e.has_weight ? std::to_string(e.weight) : std::string();
  if (!e.rest.empty()) {
    // 去掉尾部的空占位，再接上原始尾列
    while (parts.size() > slots)
      parts.pop_back();
    for (std::string_view s : SplitFields(e.rest))
      parts.emplace_back(s.data(), s.size());
  }
  // 权重为空时把尾随的空列去掉，避免写出 "词	码		" 这种多余制表符
  while (parts.size() > 2) {
    size_t last = parts.size() - 1;
    bool all_prev_filled = true;
    for (size_t i = 0; i < last; ++i)
      if (parts[i].empty())
        all_prev_filled = false;
    if (!parts[last].empty() || !all_prev_filled)
      break;
    parts.pop_back();
  }
  return JoinTabs(parts);
}

// ---- 载入 / 保存 ----

bool LoadDict(const std::wstring& path, DictDoc& doc, std::wstring* err) {
  auto b = GetBody(path, err);
  if (!b)
    return false;
  doc.body = b;   // 共享缓存里的解析结果，不拷贝 37 万行
  return true;
}

std::vector<std::string> MaterializeLines(const DictDoc& doc) {
  std::vector<std::string> out;
  if (!doc.loaded())
    return out;
  const DictDocBody& b = *doc.body;
  out.reserve(b.count());
  for (size_t i = 0; i < b.count(); ++i) {
    std::string_view s = b.line(i);
    out.emplace_back(s.data(), s.size());
  }
  return out;
}

bool SaveDict(const DictDoc& doc, std::wstring* err) {
  if (!doc.loaded())
    return false;
  return WriteLines(fs::path(doc.path()), MaterializeLines(doc), doc.crlf(),
                    doc.trailing_newline(), doc.bom(), err);
}

// ---- 查询 ----

// 走倒排索引：二分定位到匹配的行号，只解析这几行。
// 没有索引（老数据）时退回全表扫描，结果一致。
std::vector<Hit> Scan(const DictDoc& doc,
                      const std::string* text,
                      const std::string* code) {
  if (!doc.loaded())
    return std::vector<Hit>();
  const DictDocBody& b = *doc.body;

  if (text && !text->empty() && !b.by_text.empty())
    return ScanByIndex(b, *text, false, *text, std::string());
  if (code && !code->empty() && !b.by_code.empty())
    return ScanByIndex(b, *code, true, std::string(), *code);

  // 无索引可用：全表扫
  std::vector<Hit> out;
  for (size_t i = b.body_start; i < b.count(); ++i) {
    if (i >= b.is_entry.size() || !b.is_entry[i])
      continue;
    Entry e;
    if (!ParseEntryLine(b.line(i), b.cols, e))
      continue;
    if (text && !text->empty() && e.text != *text)
      continue;
    if (code && !code->empty() && e.code != *code)
      continue;
    Hit h;
    h.file = b.path;
    std::string_view g = b.group_of(i);
    h.group.assign(g.data(), g.size());
    h.entry = e;
    h.line = i;
    out.push_back(h);
  }
  return out;
}

std::vector<Hit> FindByText(const DictDoc& doc, const std::string& text) {
  return Scan(doc, &text, nullptr);
}

std::vector<Hit> FindByCode(const DictDoc& doc, const std::string& code) {
  return Scan(doc, nullptr, &code);
}

std::vector<Hit> FindByTextCode(const DictDoc& doc,
                                const std::string& text,
                                const std::string& code) {
  return Scan(doc, &text, &code);
}

// ---- 写操作 ----

// 原始 C++ 实现（2026-11-18 起为回落路径）。
// 保留理由：weasel_core.dll 缺失/版本不符/调用异常时立刻退回，输入法不能因迁移变脆；
// 同时也是 Rust 版的对照基准（行为差异会被 A/B 对比发现）。
// 注意：**不要**把它包进匿名 namespace —— 同一段后面还有 IsWritablePath /
// InsertEntry / ResolveDictChain 等外部可见函数，整段包起来会让它们变成内部链接，
// 表现为一堆 LNK2019。
OpStatus DeleteHitCpp(const Hit& hit, std::wstring* err) {
  if (!IsWritablePath(hit.file)) {
    if (err)
      *err = L"码表不在用户目录，已拒绝写入：" + hit.file;
    return OpStatus::NotWritable;
  }
  DictDoc doc;
  if (!LoadDict(hit.file, doc, err))
    return OpStatus::ReadFailed;
  // 只拷一份行镜像来改，缓存里那份保持不动（否则会把索引写坏）
  std::vector<std::string> lines = MaterializeLines(doc);
  size_t index = hit.line;
  if (index >= lines.size())
    return OpStatus::NotFound;
  Entry probe;
  if (!(index < doc.is_entry().size() && doc.is_entry()[index]) ||
      !ParseEntryLine(lines[index], doc.cols(), probe) ||
      !probe.SamePair(hit.entry)) {
    // 文件可能已被外部修改，重新定位一次
    std::vector<Hit> hits =
        FindByTextCode(doc, hit.entry.text, hit.entry.code);
    if (hits.empty())
      return OpStatus::NotFound;
    index = hits.front().line;
  }
  lines.erase(lines.begin() + static_cast<std::ptrdiff_t>(index));
  if (!WriteLines(fs::path(doc.path()), lines, doc.crlf(),
                  doc.trailing_newline(), doc.bom(), err))
    return OpStatus::WriteFailed;
  InvalidateDictCache(hit.file);
  return OpStatus::Ok;
}

OpStatus SetWeightCpp(const Hit& hit, int weight, std::wstring* err) {
  if (!IsWritablePath(hit.file)) {
    if (err)
      *err = L"码表不在用户目录，已拒绝写入：" + hit.file;
    return OpStatus::NotWritable;
  }
  DictDoc doc;
  if (!LoadDict(hit.file, doc, err))
    return OpStatus::ReadFailed;
  std::vector<std::string> lines = MaterializeLines(doc);
  size_t index = hit.line;
  Entry probe;
  if (index >= lines.size() ||
      !ParseEntryLine(lines[index], doc.cols(), probe) ||
      !probe.SamePair(hit.entry)) {
    std::vector<Hit> hits =
        FindByTextCode(doc, hit.entry.text, hit.entry.code);
    if (hits.empty())
      return OpStatus::NotFound;
    index = hits.front().line;
  }
  if (index >= lines.size())
    return OpStatus::NotFound;
  lines[index] = ReplaceWeightInLine(lines[index], doc.cols(), weight);
  if (!WriteLines(fs::path(doc.path()), lines, doc.crlf(),
                  doc.trailing_newline(), doc.bom(), err))
    return OpStatus::WriteFailed;
  InvalidateDictCache(hit.file);
  return OpStatus::Ok;
}

OpStatus InsertEntry(const std::wstring& dict_file,
                     const Entry& e,
                     std::wstring* err) {
  if (!IsWritablePath(dict_file)) {
    if (err)
      *err = L"码表不在用户目录，已拒绝写入：" + dict_file;
    return OpStatus::NotWritable;
  }
  DictDoc doc;
  if (!LoadDict(dict_file, doc, err))
    return OpStatus::ReadFailed;

  std::string new_line = MakeEntryLine(e, doc.cols());
  std::vector<std::string> lines = MaterializeLines(doc);
  const size_t kNone = static_cast<size_t>(-1);
  size_t insert_at = kNone;
  size_t group_heading = kNone;
  size_t last_entry = kNone;
  bool in_first_group = false;
  const size_t bs = doc.body_start();

  for (size_t i = bs; i < lines.size(); ++i) {
    std::string_view t = Trim(lines[i]);
    if (StartsWith(t, "##")) {
      if (in_first_group)
        break;  // 只在第一个分组里插入
      in_first_group = true;
      group_heading = i;
      continue;
    }
    if (i >= doc.is_entry().size() || !doc.is_entry()[i])
      continue;
    Entry cur;
    if (!ParseEntryLine(lines[i], doc.cols(), cur))
      continue;
    if (e.code < cur.code) {
      insert_at = i;
      break;
    }
    last_entry = i;
  }

  if (insert_at == kNone) {
    if (last_entry != kNone)
      insert_at = last_entry + 1;
    else if (group_heading != kNone)
      insert_at = group_heading + 1;
    else
      insert_at = lines.size();
  }

  lines.insert(lines.begin() + static_cast<std::ptrdiff_t>(insert_at),
               new_line);
  if (!WriteLines(fs::path(doc.path()), lines, doc.crlf(),
                  doc.trailing_newline(), doc.bom(), err))
    return OpStatus::WriteFailed;
  InvalidateDictCache(dict_file);
  return OpStatus::Ok;
}

// ---- 方案 → 码表链 ----

std::vector<std::string> ParseDictionaryNames(const std::wstring& schema_file) {
  std::vector<std::string> out;
  std::vector<std::string> lines;
  bool crlf = false, bom = false;
  if (!ReadHeaderLines(fs::path(schema_file), lines, crlf, bom))
    return out;
  size_t body_start = FindBodyStart(lines);
  std::vector<std::string> from_key =
      ParseYamlList(lines, body_start, "dictionary:");
  std::set<std::string> seen;
  for (const std::string& name : from_key) {
    std::string n = StripQuotes(name);
    size_t hash = n.find('#');
    if (hash != std::string::npos)
      n = TrimStr(n.substr(0, hash));
    if (n.empty() || seen.count(n))
      continue;
    seen.insert(n);
    out.push_back(n);
  }
  return out;
}

std::vector<std::string> ParseImportTables(const std::wstring& dict_file) {
  std::vector<std::string> lines;
  bool crlf = false, bom = false;
  // 只读头部：import_tables 在 "..." 之前，没必要把 37 万行正文也读进来
  if (!ReadHeaderLines(fs::path(dict_file), lines, crlf, bom))
    return {};
  return ParseYamlList(lines, lines.size(), "import_tables:");
}

std::vector<std::wstring> ResolveDictChainCpp(const std::string& schema_id,
                                              std::wstring* err) {
  std::vector<std::wstring> out;
  if (schema_id.empty())
    return out;
  fs::path user_dir = WeaselUserDataPath();
  fs::path shared_dir = WeaselSharedDataPath();
  std::wstring name = u8tow(schema_id) + L".schema.yaml";
  std::wstring id_w = u8tow(schema_id);
  // 2026-11-18 修：方案文件不只在用户目录根下。
  // 本项目的实际布局是 `%APPDATA%\Rime\schema\<id>\<id>.schema.yaml`
  // （随包部署就是这样放的），而原实现只找 `%APPDATA%\Rime\<id>.schema.yaml`，
  // 结果 ResolveDictChain 一直返回空 —— 码表编辑 / 查询功能直接弹
  // 「没能定位当前方案的码表」。（调序不受影响，它走覆盖库不走码表。）
  std::vector<fs::path> candidates;
  candidates.push_back(user_dir / name);
  candidates.push_back(user_dir / L"schema" / id_w / name);
  candidates.push_back(shared_dir / name);
  candidates.push_back(shared_dir / L"schema" / id_w / name);
  fs::path schema;
  for (const fs::path& c : candidates) {
    std::error_code ec;
    if (fs::exists(c, ec)) {
      schema = c;
      break;
    }
  }
  if (schema.empty()) {
    if (err)
      *err = L"找不到方案文件：" + (user_dir / name).wstring();
    return out;
  }
  std::vector<std::string> dict_names = ParseDictionaryNames(schema.wstring());
  if (dict_names.empty() && err)
    *err = L"方案里没有 translator/dictionary 配置：" + schema.wstring();

  std::set<std::wstring> seen;
  for (const std::string& n : dict_names)
    CollectChain(n, 0, out, seen);
  return out;
}

// 新入口（2026-11-18）：优先走 Rust，不可用或解析失败回落 C++。
//
// 迁移此函数时发现两侧原来都只在「用户目录根」下找方案与码表文件，
// 而本项目实际布局是 `schema/<id>/<id>.schema.yaml` 与
// `dict/<名字里的点换成目录>/<name>.dict.yaml` —— 结果链永远为空，
// 码表编辑一调用就弹「没能定位当前方案的码表」。现在两套实现都用同一套
// 候选路径（顺序也一致），谁先跑都能找到。
std::vector<std::wstring> ResolveDictChain(const std::string& schema_id,
                                          std::wstring* err) {
  std::vector<std::wstring> out;
  if (schema_id.empty())
    return out;

  if (weasel_core_link::Available()) {
    std::vector<std::string> chain;
    if (weasel_core_link::ResolveDictChain(
            schema_id, wtou8(WeaselUserDataPath().wstring()),
            wtou8(WeaselSharedDataPath().wstring()), &chain)) {
      if (!chain.empty()) {
        out.reserve(chain.size());
        for (const std::string& p : chain)
          out.push_back(u8tow(p));
        return out;
      }
      // Rust 明确给出空链：说明确实没有可用的码表，不必再跑一遍 C++。
      // （两边路径规则已对齐，重复尝试只会让错误信息更含糊。）
      if (err)
        *err = L"方案里没有可用的码表（Rust 解析为空）";
      return out;
    }
  }
  return ResolveDictChainCpp(schema_id, err);
}

bool IsWritablePath(const std::wstring& path) {
  std::error_code ec;
  std::wstring user =
      ToLowerPath(fs::weakly_canonical(WeaselUserDataPath(), ec).wstring());
  std::wstring target = ToLowerPath(fs::weakly_canonical(fs::path(path), ec).wstring());
  if (target.size() < user.size())
    return false;
  return 0 == target.compare(0, user.size(), user);
}

// ---------------------------------------------------------------------------
// 新入口：优先走 Rust（weasel_core.dll），不可用或失败则回落 C++ 实现。
//
// 迁移策略与 ApplyOverrides 一致 —— 先并行实现并验证（Rust 版已用 91 万行真实
// 码表副本做过端到端验证：删除后其余字节逐字节不变、改权重不动别列、追加幂等），
// 运行时再兜一层回落。输入法的底线是「永远能写、写不坏」。
// ---------------------------------------------------------------------------
OpStatus DeleteHit(const Hit& hit, std::wstring* err) {
  if (weasel_core_link::Available()) {
    int status = -1;
    std::string err_utf8;
    if (weasel_core_link::DictDelete(wtou8(hit.file), static_cast<int>(hit.line),
                                     hit.entry.text, hit.entry.code,
                                     wtou8(WeaselUserDataPath().wstring()),
                                     &status, &err_utf8)) {
      // Rust 给出了明确结论就采信它（含 NotWritable / NotFound），
      // 避免两边判断标准不同导致「一边说不能写、一边硬去写」。
      if (err)
        *err = u8tow(err_utf8);
      if (status == 0) {
        InvalidateDictCache(hit.file);
        return OpStatus::Ok;
      }
      return static_cast<OpStatus>(status);
    }
  }
  return DeleteHitCpp(hit, err);
}

OpStatus SetWeight(const Hit& hit, int weight, std::wstring* err) {
  if (weasel_core_link::Available()) {
    int status = -1;
    std::string err_utf8;
    if (weasel_core_link::DictSetWeight(wtou8(hit.file),
                                        static_cast<int>(hit.line),
                                        hit.entry.text, hit.entry.code, weight,
                                        wtou8(WeaselUserDataPath().wstring()),
                                        &status, &err_utf8)) {
      if (err)
        *err = u8tow(err_utf8);
      if (status == 0) {
        InvalidateDictCache(hit.file);
        return OpStatus::Ok;
      }
      return static_cast<OpStatus>(status);
    }
  }
  return SetWeightCpp(hit, weight, err);
}

// ---- 惰性链式查询（不一次把所有码表都读进来）----

std::vector<Hit> FindWordInChainCpp(const std::vector<std::wstring>& chain,
                                    const std::string& text,
                                    const std::string& code) {
  std::vector<std::vector<Hit>> by_score(3);
  for (const std::wstring& f : chain) {
    DictDoc doc;
    if (!LoadDict(f, doc, nullptr))
      continue;
    for (const Hit& h : FindByText(doc, text)) {
      int score = 2;
      if (!code.empty()) {
        if (h.entry.code == code)
          score = 0;
        else if (h.entry.code.size() > code.size() &&
                 0 == h.entry.code.compare(0, code.size(), code))
          score = 1;
      }
      by_score[score].push_back(h);
    }
    // chain 是按「离方案由近到远」排的：方案 translator/dictionary 直接引用的
    // 那本在最前，后面是它 import_tables 进来的基础码表。在某个文件里已经找到
    // 编码完全一致的记录，就认定是它，不再往下读更大的基础码表 —— 这才是
    // 「不要把所有码表都参与进来」的关键：平时删改的多半是用户自己那本小码表，
    // 37 万行的主码表根本不必碰。
    if (!by_score[0].empty())
      break;
  }
  for (size_t s = 0; s < by_score.size(); ++s)
    if (!by_score[s].empty())
      return by_score[s];
  return std::vector<Hit>();
}

std::vector<Hit> FindCodeInChainCpp(const std::vector<std::wstring>& chain,
                                    const std::string& code) {
  std::vector<Hit> all;
  for (const std::wstring& f : chain) {
    DictDoc doc;
    if (!LoadDict(f, doc, nullptr))
      continue;
    for (const Hit& h : FindByCode(doc, code))
      all.push_back(h);
  }
  std::stable_sort(all.begin(), all.end(),
                   [](const Hit& a, const Hit& b) {
                     return a.entry.weight > b.entry.weight;
                   });
  return all;
}

// ---------------------------------------------------------------------------
// 新入口（2026-11-18）：优先走 Rust，不可用回落 C++。
//
// 迁移要点：Rust 版保留了原实现最关键的那条优化 —— 「在某个文件里找到编码
// 完全一致的记录就停止继续读后面的文件」。链是按「离方案由近到远」排的，
// 用户平时改的是前面那本小码表，不该为了查一条记录去碰后面 37 万行的主码表。
// ---------------------------------------------------------------------------
namespace {

// 解析 Rust 返回的 Hit 报文：每行一条，字段用 '\x1f' 分隔。
// 字段顺序：line, has_weight, weight, group, text, code, rest, file
bool ParseHits(const std::string& wire, std::vector<Hit>* out) {
  out->clear();
  size_t pos = 0;
  const char kSep = '\x1f';
  while (pos < wire.size()) {
    const size_t nl = wire.find('\n', pos);
    std::string line =
        (nl == std::string::npos) ? wire.substr(pos) : wire.substr(pos, nl - pos);
    pos = (nl == std::string::npos) ? wire.size() : nl + 1;
    if (line.empty())
      continue;

    std::vector<std::string> f;
    size_t start = 0;
    for (;;) {
      const size_t sp = line.find(kSep, start);
      if (sp == std::string::npos) {
        f.push_back(line.substr(start));
        break;
      }
      f.push_back(line.substr(start, sp - start));
      start = sp + 1;
    }
    if (f.size() < 8)
      continue;  // 坏行跳过，不让一条脏数据毁掉整次查询

    Hit h;
    h.line = static_cast<size_t>(atoi(f[0].c_str()));
    h.entry.has_weight = (f[1] == "1");
    h.entry.weight = atoi(f[2].c_str());
    h.group = f[3];
    h.entry.text = f[4];
    h.entry.code = f[5];
    h.entry.rest = f[6];
    h.file = u8tow(f[7]);
    out->push_back(std::move(h));
  }
  return true;
}

std::string ChainToWire(const std::vector<std::wstring>& chain) {
  std::string out;
  for (const std::wstring& p : chain) {
    out += wtou8(p);
    out += '\n';
  }
  return out;
}

}  // namespace

std::vector<Hit> FindWordInChain(const std::vector<std::wstring>& chain,
                                 const std::string& text,
                                 const std::string& code) {
  if (weasel_core_link::Available() && !chain.empty()) {
    std::string wire;
    if (weasel_core_link::FindWordInChain(ChainToWire(chain), text, code, &wire)) {
      std::vector<Hit> hits;
      ParseHits(wire, &hits);
      // Rust 明确返回「没找到」时直接采信：两边评分规则已对齐，
      // 再跑一遍 C++ 只会白读一遍大码表。
      return hits;
    }
  }
  return FindWordInChainCpp(chain, text, code);
}

std::vector<Hit> FindCodeInChain(const std::vector<std::wstring>& chain,
                                 const std::string& code) {
  if (weasel_core_link::Available() && !chain.empty()) {
    std::string wire;
    if (weasel_core_link::FindCodeInChain(ChainToWire(chain), code, &wire)) {
      std::vector<Hit> hits;
      ParseHits(wire, &hits);
      return hits;
    }
  }
  return FindCodeInChainCpp(chain, code);
}

void InvalidateDictCache(const std::wstring& dict_file) {
  const std::wstring key = CacheKey(dict_file);
  std::lock_guard<std::mutex> lk(CacheMutex());
  Cache().erase(key);
}

std::wstring MakeWritableCopy(const std::wstring& path, std::wstring* err) {
  fs::path src(path);
  fs::path dest = WeaselUserDataPath() / src.filename();
  if (fs::exists(dest))
    return dest.wstring();
  std::error_code ec;
  if (!fs::exists(WeaselUserDataPath()))
    fs::create_directories(WeaselUserDataPath(), ec);
  fs::copy_file(src, dest, fs::copy_options::overwrite_existing, ec);
  if (ec) {
    if (err)
      *err = L"复制到用户目录失败：" + dest.wstring() + L"（" +
           u8tow(ec.message()) + L"）";
    return std::wstring();
  }
  return dest.wstring();
}

}  // namespace candidate_ops
