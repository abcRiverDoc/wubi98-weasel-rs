#include "stdafx.h"

#include <WeaselCoreLink.h>
#include <WeaselCoreLinkServer.h>

#include <windows.h>

#include <cstdlib>
#include <cstdio>

namespace weasel_core_link {
namespace {

// 与 src/weasel-rs/weasel_core/src/lib.rs 的 ABI_VERSION 对应。
// 两边任一改动都要同时改，否则这里会拒绝加载（宁可走 C++ 老路，也不能
// 让新旧 DLL 混着跑出诡异结果）。
constexpr uint32_t kExpectAbi = 1;

using FnAbiVersion = uint32_t (*)();
using FnStringFree = void (*)(char*);
using FnApply = char* (*)(const char*);
using FnDictDelete = char* (*)(const char*, int, const char*, const char*, const char*);
using FnDictSetWeight = char* (*)(const char*, int, const char*, const char*, int, const char*);
using FnResolveChain = char* (*)(const char*, const char*, const char*);
using FnFindWord = char* (*)(const char*, const char*, const char*);
using FnFindCode = char* (*)(const char*, const char*);
using FnParseIpcLine = char* (*)(const char*);
using FnLayoutH = char* (*)(const char*);
using FnHostOk = int (*)(long long, long long, unsigned long, int);
using FnLayoutV = char* (*)(const char*);
using FnLayoutInline = char* (*)(int, int, int, int, int, int, int, int, int, int, int, int, int, int);
using FnReposition = char* (*)(int, int, int, int, int, int, int, int, int, int, int, int, int, int, int, int, int, int, int, int, int, int);
using FnStatusIcon = char* (*)(int, int, int, int, int, int, int, int, int, int, int, int, int, int, int, int, int, int, int, int);
// 时间占位展开：text_utf8, year, month, day, hour, minute, second
using FnExpandTime = char* (*)(const char*, int, int, int, int, int, int);
// 输入串是否多字符前缀模式（2026-11-19）：input_utf8 -> 1/0
using FnPrefixMode = int (*)(const char*);
// 五笔字码表（2026-11-19）：加载 / 条目数 / 取码
using FnWubiLoad = unsigned (*)(const char*);
using FnWubiSize = unsigned (*)();
using FnWubiMakeCode = char* (*)(const char*);
// 候选覆盖库（2026-11-19）
using FnDbOpen = int (*)(const char*);
using FnDbPut = int (*)(const char*);
using FnDbRemove = int (*)(const char*);
using FnDbQuery = char* (*)(const char*);
using FnDbAll = char* (*)();
using FnDbHas = int (*)(const char*);
using FnDbSetSig = int (*)(const char*);
using FnDbGetSig = unsigned long long (*)(const char*);
using FnDbClose = void (*)();

struct Api {
  HMODULE mod = nullptr;
  FnAbiVersion abi_version = nullptr;
  FnStringFree string_free = nullptr;
  FnApply apply = nullptr;
  FnDictDelete dict_delete = nullptr;
  FnDictSetWeight dict_set_weight = nullptr;
  FnResolveChain resolve_chain = nullptr;
  FnFindWord find_word = nullptr;
  FnFindCode find_code = nullptr;
  FnParseIpcLine parse_ipc_line = nullptr;
  FnLayoutH layout_h = nullptr;
  FnHostOk host_ok = nullptr;
  FnLayoutV layout_v = nullptr;
  // 2026-11-23（5b）：竖排 + 自动换行。与 layout_v 是两个不同算法，
  // 生产配置 vertical_text_with_wrap=true 走这个。
  FnLayoutV layout_vw = nullptr;
  FnLayoutInline layout_inline = nullptr;
  FnReposition reposition = nullptr;
  FnStatusIcon status_icon = nullptr;
  FnExpandTime expand_time = nullptr;
  FnPrefixMode prefix_mode = nullptr;
  FnWubiLoad wubi_load = nullptr;
  FnWubiSize wubi_size = nullptr;
  FnWubiMakeCode wubi_make_code = nullptr;
  FnDbOpen db_open = nullptr;
  FnDbPut db_put = nullptr;
  FnDbRemove db_remove = nullptr;
  FnDbQuery db_query = nullptr;
  FnDbAll db_all = nullptr;
  FnDbHas db_has = nullptr;
  FnDbSetSig db_set_sig = nullptr;
  FnDbGetSig db_get_sig = nullptr;
  FnDbClose db_close = nullptr;
  std::wstring path;
  bool usable = false;
  bool tried = false;
};

Api& GetApi() {
  static Api api;
  return api;
}

// 取**本模块**（也就是这个 .cpp 编进去的那个 exe 或 dll）所在目录。
//
// 2026-11-18 修：原来用 `GetModuleFileNameW(nullptr, ...)`，那是取「宿主进程的
// exe」。服务端里没问题（exe 目录就是安装目录），但前端 weaselx64.dll 是被
// **注入到宿主**（WorkBuddy.exe / explorer.exe）里的 —— 拿到的会是宿主的目录，
// 于是永远找不到 weasel_core.dll。实测：WorkBuddy 进程只加载了 weaselx64.dll，
// weasel_core.dll 一次都没被加载过，前端所有 Rust 调用全部静默回落到 C++。
//
// 正确做法：用本模块内一个函数的地址反查自己的 HINSTANCE。
std::wstring ModuleDir() {
  HMODULE hmod = nullptr;
  if (!::GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
                                GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                            reinterpret_cast<LPCWSTR>(&ModuleDir), &hmod))
    return std::wstring();
  wchar_t buf[MAX_PATH] = {0};
  DWORD n = ::GetModuleFileNameW(hmod, buf, MAX_PATH);
  if (n == 0 || n >= MAX_PATH)
    return std::wstring();
  std::wstring s(buf, n);
  const size_t slash = s.find_last_of(L'\\');
  return (slash == std::wstring::npos) ? std::wstring() : s.substr(0, slash);
}

void TryLoad(Api& api) {
  api.tried = true;
  const std::wstring dir = ModuleDir();
  if (dir.empty())
    return;
  const std::wstring path = dir + L"\\weasel_core.dll";

  // LOAD_WITH_ALTERED_SEARCH_PATH：用 DLL 自己的目录找依赖，
  // 不受宿主进程当前目录影响（宿主可能是任意应用）。
  api.mod = ::LoadLibraryExW(path.c_str(), nullptr,
                             LOAD_WITH_ALTERED_SEARCH_PATH);
  if (!api.mod)
    return;
  api.path = path;

  api.abi_version =
      reinterpret_cast<FnAbiVersion>(::GetProcAddress(api.mod, "weasel_core_abi_version"));
  api.string_free =
      reinterpret_cast<FnStringFree>(::GetProcAddress(api.mod, "weasel_core_string_free"));
  api.apply =
      reinterpret_cast<FnApply>(::GetProcAddress(api.mod, "weasel_overrides_apply"));
  api.dict_delete = reinterpret_cast<FnDictDelete>(
      ::GetProcAddress(api.mod, "weasel_dict_delete"));
  api.dict_set_weight = reinterpret_cast<FnDictSetWeight>(
      ::GetProcAddress(api.mod, "weasel_dict_set_weight"));
  api.resolve_chain = reinterpret_cast<FnResolveChain>(
      ::GetProcAddress(api.mod, "weasel_resolve_chain"));
  api.find_word = reinterpret_cast<FnFindWord>(
      ::GetProcAddress(api.mod, "weasel_find_word_in_chain"));
  api.find_code = reinterpret_cast<FnFindCode>(
      ::GetProcAddress(api.mod, "weasel_find_code_in_chain"));
  api.parse_ipc_line = reinterpret_cast<FnParseIpcLine>(
      ::GetProcAddress(api.mod, "weasel_ipc_parse_line"));
  api.layout_h = reinterpret_cast<FnLayoutH>(
      ::GetProcAddress(api.mod, "weasel_layout_horizontal"));
  api.host_ok = reinterpret_cast<FnHostOk>(
      ::GetProcAddress(api.mod, "weasel_host_window_ok"));
  api.layout_v = reinterpret_cast<FnLayoutV>(
      ::GetProcAddress(api.mod, "weasel_layout_vertical"));
  api.layout_vw = reinterpret_cast<FnLayoutV>(
      ::GetProcAddress(api.mod, "weasel_layout_vertical_wrap"));
  api.layout_inline = reinterpret_cast<FnLayoutInline>(
      ::GetProcAddress(api.mod, "weasel_layout_inline_rect"));
  api.reposition = reinterpret_cast<FnReposition>(
      ::GetProcAddress(api.mod, "weasel_reposition"));
  api.status_icon = reinterpret_cast<FnStatusIcon>(
      ::GetProcAddress(api.mod, "weasel_layout_status_icon"));
  // 可选导出：老 DLL 没有它也不影响其它功能（调用处判空后回落）。
  api.expand_time = reinterpret_cast<FnExpandTime>(
      ::GetProcAddress(api.mod, "weasel_special_expand_time"));
  // 可选导出（2026-11-19）：老 DLL 没有就走 C++ 内联扫描。
  api.prefix_mode = reinterpret_cast<FnPrefixMode>(
      ::GetProcAddress(api.mod, "weasel_core_is_prefix_mode"));
  // 可选导出（2026-11-19）：老 DLL 没有就回落 C++ 自己读 98单字.txt。
  api.wubi_load = reinterpret_cast<FnWubiLoad>(
      ::GetProcAddress(api.mod, "weasel_wubi_load_table"));
  api.wubi_size = reinterpret_cast<FnWubiSize>(
      ::GetProcAddress(api.mod, "weasel_wubi_table_size"));
  api.wubi_make_code = reinterpret_cast<FnWubiMakeCode>(
      ::GetProcAddress(api.mod, "weasel_wubi_make_code"));
  // 候选覆盖库（2026-11-19）：整组可选，任一缺失就整体回落 C++ sqlite。
  api.db_open = reinterpret_cast<FnDbOpen>(
      ::GetProcAddress(api.mod, "weasel_overrides_db_open"));
  api.db_put = reinterpret_cast<FnDbPut>(
      ::GetProcAddress(api.mod, "weasel_overrides_db_put"));
  api.db_remove = reinterpret_cast<FnDbRemove>(
      ::GetProcAddress(api.mod, "weasel_overrides_db_remove"));
  api.db_query = reinterpret_cast<FnDbQuery>(
      ::GetProcAddress(api.mod, "weasel_overrides_db_query_schema"));
  api.db_all = reinterpret_cast<FnDbAll>(
      ::GetProcAddress(api.mod, "weasel_overrides_db_all"));
  api.db_has = reinterpret_cast<FnDbHas>(
      ::GetProcAddress(api.mod, "weasel_overrides_db_has_schema"));
  api.db_set_sig = reinterpret_cast<FnDbSetSig>(
      ::GetProcAddress(api.mod, "weasel_overrides_db_set_sig"));
  api.db_get_sig = reinterpret_cast<FnDbGetSig>(
      ::GetProcAddress(api.mod, "weasel_overrides_db_get_sig"));
  api.db_close = reinterpret_cast<FnDbClose>(
      ::GetProcAddress(api.mod, "weasel_overrides_db_close"));

  if (!api.abi_version || !api.string_free || !api.apply) {
    ::FreeLibrary(api.mod);
    api.mod = nullptr;
    return;
  }
  // ABI 不符直接放弃：说明 dll 与这版 exe 不是同批编译的。
  if (api.abi_version() != kExpectAbi) {
    ::FreeLibrary(api.mod);
    api.mod = nullptr;
    api.apply = nullptr;
    api.string_free = nullptr;
    return;
  }
  api.usable = true;
}

}  // namespace

bool Available() {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  return api.usable;
}

std::wstring LoadedPath() {
  Api& api = GetApi();
  return api.usable ? api.path : std::wstring();
}

namespace {

// 解析 Rust 返回的 "<status>\t<msg>"。
bool ParseStatus(const char* out, int* status_out, std::string* err_utf8) {
  if (!out)
    return false;
  const std::string s(out);
  const size_t tab = s.find('\t');
  const std::string st = (tab == std::string::npos) ? s : s.substr(0, tab);
  if (st.empty())
    return false;
  const int v = atoi(st.c_str());
  if (v < 0 || v > 4)
    return false;
  if (status_out)
    *status_out = v;
  if (err_utf8)
    *err_utf8 = (tab == std::string::npos) ? std::string() : s.substr(tab + 1);
  return true;
}

}  // namespace

namespace {

// MSVC 的 C2712：函数里如果有需要析构的局部对象（std::string 等），
// 就不能用 __try/__except。所以把「受保护的裸调用」单独放进一个小函数。
char* SafeCallResolveChain(FnResolveChain fn, const char* a, const char* b,
                           const char* c) {
  __try {
    return fn(a, b, c);
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return nullptr;
  }
}

}  // namespace

namespace {

char* SafeCallLayoutH(FnLayoutH fn, const char* a) {
  __try {
    return fn(a);
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return nullptr;
  }
}

}  // namespace

namespace {

char* SafeCallLayoutV(FnLayoutV fn, const char* a) {
  __try {
    return fn(a);
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return nullptr;
  }
}

}  // namespace

namespace {

char* SafeCallLayoutInline(FnLayoutInline fn, int a, int b, int c, int d, int e,
                          int f, int g, int h, int i, int j, int k, int l,
                          int m, int n) {
  __try {
    return fn(a, b, c, d, e, f, g, h, i, j, k, l, m, n);
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return nullptr;
  }
}

}  // namespace

bool LayoutStatusIcon(int vertical_text, int show, int pl, int pt, int pr,
                      int pb, int al, int at, int ar, int ab, int spacing,
                      int margin_x, int margin_y, int offset_x, int offset_y,
                      int vwrap, int fullscreen, int border, int width,
                      int height, long* l, long* t, long* r, long* b,
                      int* new_w, int* new_h) {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  if (!api.usable || !api.status_icon)
    return false;
  char* p = nullptr;
  __try {
    p = api.status_icon(vertical_text, show, pl, pt, pr, pb, al, at, ar, ab,
                        spacing, margin_x, margin_y, offset_x, offset_y, vwrap,
                        fullscreen, border, width, height);
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return false;
  }
  if (!p)
    return false;
  int a = 0, bb = 0, c = 0, d = 0, ww = 0, hh = 0;
  const int n = std::sscanf(p, "%d,%d,%d,%d\t%d\t%d", &a, &bb, &c, &d, &ww, &hh);
  api.string_free(p);
  if (n != 6)
    return false;
  if (l) *l = a;
  if (t) *t = bb;
  if (r) *r = c;
  if (b) *b = d;
  if (new_w) *new_w = ww;
  if (new_h) *new_h = hh;
  return true;
}

// 展开词条里的时间占位符（借自极点 Special，MulanPSL-2.0，Rust 重写）。
// 老 DLL 没有这个导出时返回 false，调用方保留原文即可。
bool SpecialExpandTime(const std::string& text_utf8, int year, int month,
                       int day, int hour, int minute, int second,
                       std::string* expanded) {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  if (!api.usable || !api.expand_time || !expanded)
    return false;
  char* p = nullptr;
  __try {
    p = api.expand_time(text_utf8.c_str(), year, month, day, hour, minute,
                        second);
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return false;
  }
  if (!p)
    return false;
  *expanded = p;
  api.string_free(p);
  return true;
}

bool Reposition(int work_l, int work_t, int work_r, int work_b, int win_w,
                int win_h, int in_l, int in_t, int in_b, int shadow_r,
                int sh_off_x, int sh_off_y, int sh_trans, int lo_x, int lo_y,
                int vtext, int vtext_ltr, int is_vert, int auto_rev, int adj,
                int sticky, int istorepos, int* x, int* y, int* out_sticky,
                int* out_istorepos) {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  if (!api.usable || !api.reposition)
    return false;
  char* p = nullptr;
  __try {
    p = api.reposition(work_l, work_t, work_r, work_b, win_w, win_h, in_l, in_t,
                       in_b, shadow_r, sh_off_x, sh_off_y, sh_trans, lo_x, lo_y,
                       vtext, vtext_ltr, is_vert, auto_rev, adj, sticky,
                       istorepos);
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return false;
  }
  if (!p)
    return false;
  int a = 0, b = 0, c = 0, d = 0;
  const int n = std::sscanf(p, "%d\t%d\t%d\t%d", &a, &b, &c, &d);
  api.string_free(p);
  if (n != 4)
    return false;
  if (x) *x = a;
  if (y) *y = b;
  if (out_sticky) *out_sticky = c;
  if (out_istorepos) *out_istorepos = d;
  return true;
}

bool LayoutInlineRect(int vertical, int is_preedit, int cx, int cy, int pgw,
                      int pgh, int base_coord, int margin_x, int offset_y,
                      int margin_y, int spacing, int show_status_icon,
                      int width, int height, long* l, long* t, long* r,
                      long* b, int* new_w, int* new_h) {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  if (!api.usable || !api.layout_inline)
    return false;
  char* p = SafeCallLayoutInline(api.layout_inline, vertical, is_preedit, cx, cy,
                                 pgw, pgh, base_coord, margin_x, offset_y,
                                 margin_y, spacing, show_status_icon, width,
                                 height);
  if (!p)
    return false;
  // 格式："l,t,r,b\tw\th"
  int a = 0, bb = 0, cc = 0, dd = 0, ww = 0, hh = 0;
  const int n = std::sscanf(p, "%d,%d,%d,%d\t%d\t%d", &a, &bb, &cc, &dd, &ww, &hh);
  api.string_free(p);
  if (n != 6)
    return false;
  if (l) *l = a;
  if (t) *t = bb;
  if (r) *r = cc;
  if (b) *b = dd;
  if (new_w) *new_w = ww;
  if (new_h) *new_h = hh;
  return true;
}

bool LayoutVertical(const std::string& input_wire, std::string* output_wire) {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  if (!api.usable || !api.layout_v)
    return false;
  char* p = SafeCallLayoutV(api.layout_v, input_wire.c_str());
  if (!p)
    return false;
  if (output_wire)
    output_wire->assign(p);
  api.string_free(p);
  return true;
}

bool LayoutVerticalWrap(const std::string& input_wire,
                        std::string* output_wire) {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  if (!api.usable || !api.layout_vw)
    return false;
  char* p = SafeCallLayoutV(api.layout_vw, input_wire.c_str());
  if (!p)
    return false;
  if (output_wire)
    output_wire->assign(p);
  api.string_free(p);
  return true;
}

int HostWindowOk(long long hwnd, long long candidate_hwnd, unsigned long self_pid,
                 int loose) {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  if (!api.usable || !api.host_ok)
    return -1;  // Rust 不可用，调用方按本地逻辑处理
  return api.host_ok(hwnd, candidate_hwnd, self_pid, loose);
}

bool LayoutHorizontal(const std::string& input_wire, std::string* output_wire) {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  if (!api.usable || !api.layout_h)
    return false;
  char* p = SafeCallLayoutH(api.layout_h, input_wire.c_str());
  if (!p)
    return false;
  if (output_wire)
    output_wire->assign(p);
  api.string_free(p);
  return true;
}

namespace {

char* SafeCallParseIpcLine(FnParseIpcLine fn, const char* a) {
  __try {
    return fn(a);
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return nullptr;
  }
}

}  // namespace

bool ParseIpcLine(const std::string& line_utf8, std::string* out) {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  if (!api.usable || !api.parse_ipc_line)
    return false;
  char* p = SafeCallParseIpcLine(api.parse_ipc_line, line_utf8.c_str());
  if (!p)
    return false;
  if (out)
    out->assign(p);
  api.string_free(p);
  return true;
}

namespace {

// 同样是 C2712 的规避：受保护的裸调用单独成函数。
char* SafeCallFindWord(FnFindWord fn, const char* a, const char* b,
                       const char* c) {
  __try {
    return fn(a, b, c);
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return nullptr;
  }
}

char* SafeCallFindCode(FnFindCode fn, const char* a, const char* b) {
  __try {
    return fn(a, b);
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return nullptr;
  }
}

}  // namespace

bool FindWordInChain(const std::string& chain_utf8,
                     const std::string& text_utf8,
                     const std::string& code_utf8,
                     std::string* hits_out) {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  if (!api.usable || !api.find_word)
    return false;
  char* out = SafeCallFindWord(api.find_word, chain_utf8.c_str(),
                               text_utf8.c_str(), code_utf8.c_str());
  if (!out)
    return false;
  if (hits_out)
    hits_out->assign(out);
  api.string_free(out);
  return true;
}

bool FindCodeInChain(const std::string& chain_utf8,
                     const std::string& code_utf8,
                     std::string* hits_out) {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  if (!api.usable || !api.find_code)
    return false;
  char* out = SafeCallFindCode(api.find_code, chain_utf8.c_str(), code_utf8.c_str());
  if (!out)
    return false;
  if (hits_out)
    hits_out->assign(out);
  api.string_free(out);
  return true;
}

bool ResolveDictChain(const std::string& schema_id_utf8,
                      const std::string& user_dir_utf8,
                      const std::string& shared_dir_utf8,
                      std::vector<std::string>* chain_out) {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  if (!api.usable || !api.resolve_chain)
    return false;

  char* out = SafeCallResolveChain(api.resolve_chain, schema_id_utf8.c_str(),
                                   user_dir_utf8.c_str(),
                                   shared_dir_utf8.c_str());
  if (!out)
    return false;

  if (chain_out) {
    chain_out->clear();
    std::string s(out);
    size_t pos = 0;
    while (pos < s.size()) {
      const size_t nl = s.find('\n', pos);
      const std::string line =
          (nl == std::string::npos) ? s.substr(pos) : s.substr(pos, nl - pos);
      if (!line.empty())
        chain_out->push_back(line);
      if (nl == std::string::npos)
        break;
      pos = nl + 1;
    }
  }
  api.string_free(out);
  return true;
}

bool DictDelete(const std::string& file_utf8,
                int line,
                const std::string& text_utf8,
                const std::string& code_utf8,
                const std::string& user_dir_utf8,
                int* status_out,
                std::string* err_utf8) {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  if (!api.usable || !api.dict_delete)
    return false;

  char* out = nullptr;
  __try {
    out = api.dict_delete(file_utf8.c_str(), line, text_utf8.c_str(),
                          code_utf8.c_str(), user_dir_utf8.c_str());
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return false;
  }
  if (!out)
    return false;
  const bool ok = ParseStatus(out, status_out, err_utf8);
  api.string_free(out);
  return ok;
}

bool DictSetWeight(const std::string& file_utf8,
                   int line,
                   const std::string& text_utf8,
                   const std::string& code_utf8,
                   int weight,
                   const std::string& user_dir_utf8,
                   int* status_out,
                   std::string* err_utf8) {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  if (!api.usable || !api.dict_set_weight)
    return false;

  char* out = nullptr;
  __try {
    out = api.dict_set_weight(file_utf8.c_str(), line, text_utf8.c_str(),
                              code_utf8.c_str(), weight, user_dir_utf8.c_str());
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return false;
  }
  if (!out)
    return false;
  const bool ok = ParseStatus(out, status_out, err_utf8);
  api.string_free(out);
  return ok;
}

bool ApplyOverrides(const std::string& input_wire, std::string* output_wire) {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  if (!api.usable || !api.apply)
    return false;

  char* out = nullptr;
  // SEH：Rust 侧 panic 会 abort 进程，但边界内仍可能因 OOM/句柄异常抛结构异常。
  // 输入法服务端不能因为一次候选排序的异常就整个挂掉，所以这里兜一层。
  __try {
    out = api.apply(input_wire.c_str());
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return false;
  }
  if (!out)
    return false;

  if (output_wire)
    output_wire->assign(out);
  api.string_free(out);  // 必须由 DLL 自己释放（两边 CRT 堆不同）
  return true;
}

bool IsPrefixMode(const std::string& input_utf8) {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  // 不可用 / 老 DLL 没有该导出 → 返回 false 让调用方走内联扫描。
  // 语义上这里不能猜「是前缀模式」：猜错会让数字键全部绕过位置化选词，
  // 用户在纯字母组字下按数字选词会失效。
  if (!api.usable || !api.prefix_mode)
    return false;

  int r = 0;
  __try {
    r = api.prefix_mode(input_utf8.c_str());
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return false;
  }
  return r != 0;
}

bool WubiLoadTable(const std::string& path_utf8) {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  if (!api.usable || !api.wubi_load || !api.wubi_size)
    return false;
  unsigned n = 0;
  __try {
    n = api.wubi_load(path_utf8.c_str());
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return false;
  }
  return n > 0 || api.wubi_size() > 0;
}

unsigned WubiTableSize() {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  if (!api.usable || !api.wubi_size)
    return 0;
  unsigned n = 0;
  __try {
    n = api.wubi_size();
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return 0;
  }
  return n;
}

bool WubiMakeCode(const std::string& word_utf8, std::string* out_utf8) {
  Api& api = GetApi();
  if (!api.tried)
    TryLoad(api);
  if (!api.usable || !api.wubi_make_code)
    return false;

  char* out = nullptr;
  __try {
    out = api.wubi_make_code(word_utf8.c_str());
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return false;
  }
  if (!out)
    return false;  // 空指针 = 入参非法，当作不可用让调用方回落

  if (out_utf8)
    out_utf8->assign(out);
  api.string_free(out);  // 必须由 DLL 自己释放（两边 CRT 堆不同）
  return true;
}

// ---------------------------------------------------------------- 覆盖库
//
// 整组实现放在 Rust（`weasel_core::override_db`）。这里只做三件事：
// 判可用、转字符串、异常兜底。任何一环不满足就返回 false 让调用方回落 C++。

namespace {
// 组内任一导出缺失即视为整组不可用 —— 部分可用比完全不可用更危险
// （比如能开会话但不能写，会造成「调整看起来成功了、其实没落库」）。
bool DbReady(Api& api) {
  if (!api.tried)
    TryLoad(api);
  return api.usable && api.db_open && api.db_put && api.db_remove &&
         api.db_query && api.db_all && api.db_has && api.db_set_sig &&
         api.db_get_sig && api.db_close;
}
}  // namespace

bool OverridesDbOpen(const std::string& path_utf8) {
  Api& api = GetApi();
  if (!DbReady(api))
    return false;
  int r = 0;
  __try {
    r = api.db_open(path_utf8.c_str());
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return false;
  }
  return r != 0;
}

bool OverridesDbPut(const std::string& record_wire) {
  Api& api = GetApi();
  if (!DbReady(api))
    return false;
  int r = 0;
  __try {
    r = api.db_put(record_wire.c_str());
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return false;
  }
  return r != 0;
}

bool OverridesDbRemove(const std::string& key_wire, bool* existed_out) {
  Api& api = GetApi();
  if (!DbReady(api))
    return false;
  int r = 0;
  __try {
    r = api.db_remove(key_wire.c_str());
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return false;
  }
  // Rust 返回「原本是否存在」，调用方按它决定要不要重排候选。
  if (existed_out)
    *existed_out = (r != 0);
  return true;
}

namespace {
// 通用：调一个返回 char* 的导出并把结果写进 out（调用方负责 free）。
bool TakeStr(char* p, std::string* out) {
  if (!p)
    return false;
  if (out)
    out->assign(p);
  GetApi().string_free(p);
  return true;
}
}  // namespace

bool OverridesDbQuerySchema(const std::string& schema_id, std::string* wire_out) {
  Api& api = GetApi();
  if (!DbReady(api))
    return false;
  char* out = nullptr;
  __try {
    out = api.db_query(schema_id.c_str());
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return false;
  }
  return TakeStr(out, wire_out);
}

bool OverridesDbAll(std::string* wire_out) {
  Api& api = GetApi();
  if (!DbReady(api))
    return false;
  char* out = nullptr;
  __try {
    out = api.db_all();
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return false;
  }
  return TakeStr(out, wire_out);
}

bool OverridesDbHasSchema(const std::string& schema_id) {
  Api& api = GetApi();
  if (!DbReady(api))
    return false;
  int r = 0;
  __try {
    r = api.db_has(schema_id.c_str());
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return false;
  }
  return r != 0;
}

bool OverridesDbSetSig(const std::string& key_wire) {
  Api& api = GetApi();
  if (!DbReady(api))
    return false;
  int r = 0;
  __try {
    r = api.db_set_sig(key_wire.c_str());
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return false;
  }
  return r != 0;
}

bool OverridesDbGetSig(const std::string& schema_id, uint64_t* sig_out) {
  Api& api = GetApi();
  if (!DbReady(api))
    return false;
  unsigned long long v = 0;
  __try {
    v = api.db_get_sig(schema_id.c_str());
  } __except (EXCEPTION_EXECUTE_HANDLER) {
    return false;
  }
  if (sig_out)
    *sig_out = static_cast<uint64_t>(v);
  return true;
}

void OverridesDbClose() {
  Api& api = GetApi();
  if (!DbReady(api))
    return;
  __try {
    api.db_close();
  } __except (EXCEPTION_EXECUTE_HANDLER) {
  }
}

}  // namespace weasel_core_link
