#pragma once

// 候选操作的「持久化层」。
//
// 思路移植自 KyleBing/wubi86-rime-ime-windows：
//   删除候选 = 从码表文件里删掉那一行
//   增加候选 = 往用户侧的码表文件里插一行
//   候选调序 = 改写那一行的 weight 列（Rime 的 sort: by_weight 会按权重降序排）
//
// 与 KyleBing 版最大的三点不同：
//   1) 原版写死「text / code / weight」列序；这里按码表头部 columns: 声明解析，
//      同时也兼容形如 `a	工`（code 在前）这种相反列序的码表。
//   2) 原版只认单一 五笔 方案的固定文件名；这里从当前 schema 出发解析
//      translator/dictionary → import_tables 链，适用任意方案。
//   3) 原版一次性重写整个文件；这里保留原始行镜像，只动目标行，
//      避免 37 万行的主码表被「格式化重写」时丢 stem 列 / 注释 / 分组结构。

#include <cstddef>
#include <filesystem>
#include <memory>
#include <string>
#include <string_view>
#include <vector>

namespace candidate_ops {

// 归一化后的词条三元组。rest 保存第 4 列起的原始内容（stem / 备注等）。
struct Entry {
  std::string text;
  std::string code;
  std::string rest;
  bool has_weight = false;
  int weight = 0;

  bool SamePair(const Entry& o) const {
    return text == o.text && code == o.code;
  }
};

// 码表声明的列顺序；declared=false 时按行内容猜测（见 ParseEntryLine）
struct ColumnMap {
  bool declared = false;
  int text_col = 0;
  int code_col = 1;
  int weight_col = 2;
};

// 一个码表文件解析后的全部内容（行镜像 + 倒排索引）。
//
// 刻意不透明且共享：主码表 37 万行，若每次候选操作都重新读盘 + 逐行切分 +
// 逐行解析，输入法会被同步卡住一两秒。这里解析一次放进缓存，之后按
// (大小, 修改时间) 判断是否需要重建。
//
// 注意：定义在 .cpp 的 candidate_ops 这一层（不能放进匿名命名空间），
// 否则和这里的前置声明是两个不同的类型。
struct DictDocBody;

struct DictDoc {
  std::shared_ptr<const DictDocBody> body;

  bool loaded() const { return body != nullptr; }

  const std::wstring& path() const;
  size_t line_count() const;
  std::string_view line(size_t i) const;        // 不含行尾符
  std::string_view group_of(size_t i) const;   // 该行所处的 "## 分组"
  const std::vector<char>& is_entry() const;   // 每行是否是词条行
  bool crlf() const;                           // 原文件行尾风格
  bool trailing_newline() const;               // 原文件末尾是否有换行
  bool bom() const;                            // 原文件是否带 UTF-8 BOM
  size_t body_start() const;                   // 表体起始行（"..." 之后）
  const ColumnMap& cols() const;
  bool has_groups() const;
};

// 命中：某个文件某一行的某条记录
struct Hit {
  std::wstring file;
  std::string group;
  Entry entry;
  size_t line = 0;
};

enum class OpStatus {
  Ok,
  NotFound,
  ReadFailed,
  WriteFailed,
  NotWritable,
};

// ---- 文件读写 ----

bool LoadDict(const std::wstring& path, DictDoc& doc, std::wstring* err = nullptr);
bool SaveDict(const DictDoc& doc, std::wstring* err = nullptr);

// 把行镜像物化成 std::vector<std::string>（落盘改动前先拷一份出来，
// 别直接改缓存里共享的那份）
std::vector<std::string> MaterializeLines(const DictDoc& doc);

// 把一组行写回文件：保留原文件的行尾风格 / 结尾换行 / BOM，
// 先写 .tmp 再 MoveFileEx 原子替换（写一半断电不会毁掉码表）
bool WriteLines(const std::filesystem::path& p,
                const std::vector<std::string>& lines,
                bool crlf,
                bool trailing_newline,
                bool bom,
                std::wstring* err = nullptr);

// ---- 解析 / 生成 ----

ColumnMap ParseColumns(const std::vector<std::string>& lines, size_t body_start);
bool ParseEntryLine(std::string_view line, const ColumnMap& cols, Entry& out);
std::string ReplaceWeightInLine(std::string_view line,
                               const ColumnMap& cols,
                               int weight);
std::string MakeEntryLine(const Entry& e, const ColumnMap& cols);

// ---- 查询 ----

std::vector<Hit> FindByText(const DictDoc& doc, const std::string& text);
std::vector<Hit> FindByCode(const DictDoc& doc, const std::string& code);
// 按 (词, 码) 精确匹配
std::vector<Hit> FindByTextCode(const DictDoc& doc,
                                const std::string& text,
                                const std::string& code);

// ---- 惰性查询（带缓存，UI 路径请用这组）----
//
// 与上面 LoadDict + FindByXxx 的区别：
//   * 结果按文件缓存，用 (大小, 修改时间) 失效 —— 连着调几次不会重复解析；
//   * 查「词」时逐个文件找，命中就停，不会把所有码表都读一遍；
//   * 只在需要落盘时才真正物化行，平时只留索引。

// 按「词」定位；code 非空时优先挑编码能对上的那几条。
std::vector<Hit> FindWordInChain(const std::vector<std::wstring>& chain,
                                 const std::string& text,
                                 const std::string& code = std::string());
// 按「码」定位，返回该编码下的全部记录（按权重降序）。
std::vector<Hit> FindCodeInChain(const std::vector<std::wstring>& chain,
                                 const std::string& code);
// 改完码表后调用，下次查询会重新解析
void InvalidateDictCache(const std::wstring& dict_file);

// ---- 落盘操作（每个操作都会重新载入目标文件，改动后整体写回）----

OpStatus DeleteHit(const Hit& hit, std::wstring* err = nullptr);
OpStatus SetWeight(const Hit& hit, int weight, std::wstring* err = nullptr);
// group 为空时插到第一个分组 / 文件首
OpStatus InsertEntry(const std::wstring& dict_file,
                     const Entry& e,
                     std::wstring* err = nullptr);

// ---- 方案 → 码表链解析 ----

// 返回该方案实际用到的码表文件（用户目录优先），顺序按 import_tables 递归深度
std::vector<std::wstring> ResolveDictChain(const std::string& schema_id,
                                           std::wstring* err = nullptr);
// 路径是否位于用户数据目录（可写）
bool IsWritablePath(const std::wstring& path);
// 安装目录下的只读码表 → 复制到用户目录后返回新路径；失败返回空串
std::wstring MakeWritableCopy(const std::wstring& path, std::wstring* err = nullptr);

std::vector<std::string> ParseDictionaryNames(const std::wstring& schema_file);
std::vector<std::string> ParseImportTables(const std::wstring& dict_file);

}  // namespace candidate_ops
