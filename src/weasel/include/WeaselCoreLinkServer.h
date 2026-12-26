#pragma once

// 服务端专用的 Rust 桥接声明（2026-11-19 从 WeaselCoreLink.h 拆出）。
//
// # 为什么要拆
//
// `WeaselCoreLink.h` 是**前后端共用**的头：`weaselx64.dll`（TSF 前端）和
// `WeaselServer.exe`（服务端）都 include 它。
//
// 而构建门禁的时间链规则是「产物必须新于它依赖的所有源码」，前端产物的依赖
// 目录里含 `src/weasel/include` —— 于是**每加一个服务端专用接口，前端 DLL
// 就被判定为「过期」而必须重编**。这已经连续踩了三轮（判据、五笔取码、
// 覆盖库），每次都要多花 5 分钟编译 + 让用户重启一次宿主进程。
//
// 现在把「前端压根不用的声明」挪到本头，并把它加进 `check_core_files.py`
// 的 `SERVER_ONLY_HEADERS`（算前端时间链时排除）。
// 之后改服务端接口就只重编服务端，前端 DLL 哈希保持不变。
//
// # 边界怎么定的
//
// 用 `grep -rho "weasel_core_link::[A-Za-z_]*"` 分别统计
// `WeaselTSF`/`WeaselUI`/`WeaselIPC`（前端）与
// `RimeWithWeasel`/`WeaselServer`/`WeaselIPCServer`（服务端）的调用：
// 前端只用到 8 个（布局/窗口类），其余 13 个全在服务端。
//
// # 使用约定
//
// 服务端的 .cpp **两个头都要 include**：公共头给 `Available()` 等，
// 本头给业务接口。前端只 include 公共头。

#include <cstdint>
#include <string>
#include <vector>

namespace weasel_core_link {

// ---- 候选覆盖库（2026-11-19 从 OverrideDB.cpp 迁来，rusqlite bundled）----
//
// ⚠️ 同一个 .db 文件上不能同时挂两个 sqlite 连接：`OverridesDbOpen` 成功时，
// C++ 侧**必须**放弃自己的 `sqlite3*`，否则两边 WAL 写入会互相阻塞。
bool OverridesDbOpen(const std::string& path_utf8);
bool OverridesDbPut(const std::string& record_wire);
bool OverridesDbRemove(const std::string& key_wire, bool* existed_out);
bool OverridesDbQuerySchema(const std::string& schema_id, std::string* wire_out);
bool OverridesDbAll(std::string* wire_out);
bool OverridesDbHasSchema(const std::string& schema_id);
bool OverridesDbSetSig(const std::string& key_wire);
bool OverridesDbGetSig(const std::string& schema_id, uint64_t* sig_out);
void OverridesDbClose();

// ---- 覆盖引擎（候选删除/调序/新增的顺序重排）----
// 渲染层每出一页候选都会调，只被服务端使用。
bool ApplyOverrides(const std::string& input_wire, std::string* output_wire);

// ---- 词典写操作与链解析 ----
bool DictDelete(const std::string& file_utf8,
                int line,
                const std::string& text_utf8,
                const std::string& code_utf8,
                const std::string& user_dir_utf8,
                int* status_out,
                std::string* err_utf8);

bool DictSetWeight(const std::string& file_utf8,
                   int line,
                   const std::string& text_utf8,
                   const std::string& code_utf8,
                   int weight,
                   const std::string& user_dir_utf8,
                   int* status_out,
                   std::string* err_utf8);

bool ResolveDictChain(const std::string& schema_id_utf8,
                      const std::string& user_dir_utf8,
                      const std::string& shared_dir_utf8,
                      std::vector<std::string>* chain_out);

bool FindWordInChain(const std::string& chain_utf8,
                     const std::string& word_utf8,
                     const std::string& user_dir_utf8,
                     std::string* out_wire);

bool FindCodeInChain(const std::string& chain_utf8,
                     const std::string& code_utf8,
                     std::string* out_wire);

// ---- 词条时间占位展开（借自极点 Special，Rust 重写）----
// 时间字段由调用方用 GetLocalTime() 提供（不在 Rust 里取本地时间）。
bool SpecialExpandTime(const std::string& text_utf8,
                       int year,
                       int month,
                       int day,
                       int hour,
                       int minute,
                       int second,
                       std::string* expanded);

// ---- 五笔字码表（98单字.txt）----
bool WubiLoadTable(const std::string& path_utf8);
unsigned WubiTableSize();
bool WubiMakeCode(const std::string& word_utf8, std::string* out_utf8);

// ---- 输入串是否「多字符前缀模式」（`\1234`、`/10`）----
// 服务端据此决定数字键归属：前缀模式必须交回引擎，否则会被「位置化选词」
// 当成「选第 N 个候选」吞掉。
bool IsPrefixMode(const std::string& input_utf8);

// 已加载的 DLL 路径（服务端诊断用；前端不需要）。
std::wstring LoadedPath();

}  // namespace weasel_core_link
