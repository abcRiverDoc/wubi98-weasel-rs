#include "stdafx.h"

#include <CommandDirect.h>
#include <CandidateOps.h>
#include <WeaselUtility.h>

#include <rime_api.h>

#include <shellapi.h>

#include <algorithm>
#include <chrono>
#include <cctype>
#include <filesystem>
#include <fstream>
#include <mutex>
#include <vector>

namespace command_direct {

bool Enabled();

namespace {

namespace fs = std::filesystem;

constexpr const char kTokenPrefix[] = "\x01CMD|";
constexpr size_t kTokenPrefixLen = sizeof(kTokenPrefix) - 1;
constexpr wchar_t kUserFile[] = L"command_direct.txt";

void Log(const std::wstring& text) {
#ifndef COMMAND_DIRECT_SELFTEST
  candidate_ops::LogLine(L"[CMD] " + text);
#else
  (void)text;
#endif
}

std::string trim_copy(const std::string& in) {
  size_t b = 0;
  size_t e = in.size();
  while (b < e && std::isspace(static_cast<unsigned char>(in[b])))
    ++b;
  while (e > b && std::isspace(static_cast<unsigned char>(in[e - 1])))
    --e;
  return in.substr(b, e - b);
}

std::string lower_copy(const std::string& in) {
  std::string out = in;
  for (char& c : out)
    if (c >= 'A' && c <= 'Z')
      c = static_cast<char>(c - 'A' + 'a');
  return out;
}

std::wstring lower_copy_w(const std::wstring& in) {
  std::wstring out = in;
  for (wchar_t& c : out)
    if (c >= L'A' && c <= L'Z')
      c = static_cast<wchar_t>(c - L'A' + L'a');
  return out;
}

std::vector<std::string> split_tabs(const std::string& line) {
  std::vector<std::string> out;
  size_t start = 0;
  while (true) {
    size_t pos = line.find('\t', start);
    if (pos == std::string::npos) {
      out.push_back(line.substr(start));
      break;
    }
    out.push_back(line.substr(start, pos - start));
    start = pos + 1;
  }
  return out;
}

bool valid_code(const std::string& code) {
  if (code.empty() || code.size() > 16)
    return false;
  for (char c : code) {
    const bool ok = (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9');
    if (!ok)
      return false;
  }
  return true;
}

std::vector<Entry> builtins() {
  std::vector<Entry> out;
  out.push_back({"oav", "打开程序目录", "@shared", true});
  out.push_back({"ocm", "打开终端", "@terminal", true});
  out.push_back({"odn", "文件管理器", "explorer.exe", true});
  out.push_back({"ogj", "打开用户目录", "@user", true});
  out.push_back({"ojs", "打开计算器", "calc.exe", false});
  // 888-fix3：包内 YAML 编辑器（Ferrite MIT 便携版最小集成），只编辑用户配置。
  out.push_back({"dcge", "编辑码表YAML", "@editor", true});
  return out;
}

bool is_url_or_shell_target(const std::wstring& app) {
  static const wchar_t* prefixes[] = {L"http://", L"https://", L"mailto:",
                                       L"file://"};
  const std::wstring low = lower_copy_w(app);
  for (const wchar_t* p : prefixes)
    if (low.rfind(p, 0) == 0)
      return true;
  return false;
}

std::wstring quote_path(const std::wstring& s) {
  return std::wstring(L"\"") + s + L"\"";
}

fs::path user_file_path() {
  return WeaselUserDataPath() / kUserFile;
}

std::mutex g_cache_mu;
std::vector<Entry> g_cache;
std::chrono::steady_clock::time_point g_last =
    (std::chrono::steady_clock::time_point::min)();
fs::file_time_type g_mtime{};

void refresh_unlocked() {
  std::vector<Entry> out;
  if (Enabled()) {
    out = builtins();

    std::error_code ec;
    const fs::path path = user_file_path();
    const bool exists = fs::exists(path, ec) && !ec;
    g_mtime = exists ? fs::last_write_time(path, ec) : fs::file_time_type{};
    if (ec)
      g_mtime = fs::file_time_type{};

    if (exists) {
      std::ifstream in(path, std::ios::binary);
      std::string line;
      int line_no = 0;
      while (std::getline(in, line)) {
        ++line_no;
        while (!line.empty() && (line.back() == '\r' || line.back() == '\n'))
          line.pop_back();
        const std::string t = trim_copy(line);
        if (t.empty() || t[0] == '#')
          continue;
        Entry e;
        if (!ParseLine(line, &e)) {
          Log(L"跳过无效命令配置 行=" + std::to_wstring(line_no));
          continue;
        }
        bool replaced = false;
        for (Entry& old : out) {
          if (old.code == e.code) {
            old = e;
            replaced = true;
            break;
          }
        }
        if (!replaced)
          out.push_back(e);
      }
      Log(L"已加载 " + std::to_wstring(out.size()) + L" 条命令");
    }
  } else {
    g_mtime = fs::file_time_type{};
  }
  g_cache = std::move(out);
  g_last = std::chrono::steady_clock::now();
}

void ensure_unlocked() {
  const auto now = std::chrono::steady_clock::now();
  if (now - g_last < std::chrono::seconds(1))
    return;
  std::error_code ec;
  const fs::path path = user_file_path();
  const fs::file_time_type mtime =
      (fs::exists(path, ec) && !ec) ? fs::last_write_time(path, ec)
                                    : fs::file_time_type{};
  if (ec)
    return;
  if (mtime != g_mtime || now - g_last >= std::chrono::seconds(5))
    refresh_unlocked();
}

void execute(const Entry& e) {
  std::wstring target = u8tow(e.target);
  std::wstring params;
  const size_t bar = target.find(L'|');
  if (bar != std::wstring::npos) {
    params = target.substr(bar + 1);
    target = target.substr(0, bar);
  }
  {
    size_t b = 0;
    size_t e = target.size();
    while (b < e && std::isspace(static_cast<unsigned char>(target[b])))
      ++b;
    while (e > b && std::isspace(static_cast<unsigned char>(target[e - 1])))
      --e;
    target = target.substr(b, e - b);
  }

  std::wstring app = target;
  if (app == L"@shared") {
    app = WeaselSharedDataPath().parent_path().wstring();
    params.clear();
  } else if (app == L"@user") {
    app = WeaselUserDataPath().wstring();
    params.clear();
  } else if (app == L"@terminal") {
    app = L"cmd.exe";
  } else if (app == L"@editor") {
    wchar_t exe_path[MAX_PATH] = {0};
    GetModuleFileNameW(nullptr, exe_path, _countof(exe_path));
    app = (fs::path(exe_path).remove_filename() / L"dcge.exe").wstring();
  }

  std::error_code ec;
  const fs::path p(app);
  const bool is_dir = fs::exists(p, ec) && !ec && fs::is_directory(p, ec);
  const bool use_shell = e.foreground || is_dir || is_url_or_shell_target(app);

  if (use_shell) {
    const HINSTANCE rc = ::ShellExecuteW(nullptr, L"open", app.c_str(),
                                    params.empty() ? nullptr : params.c_str(),
                                    nullptr, SW_SHOWNORMAL);
    const int code = reinterpret_cast<intptr_t>(rc);
    Log(L"ShellExecute code=" + std::to_wstring(code) + L" target=" + app +
        L" label=" + u8tow(e.label));
    return;
  }

  std::wstring cmdline = quote_path(app);
  if (!params.empty())
    cmdline += L" " + params;
  std::vector<wchar_t> buffer(cmdline.begin(), cmdline.end());
  buffer.push_back(L'\0');

  STARTUPINFOW si{};
  si.cb = sizeof(si);
  si.dwFlags = STARTF_USESHOWWINDOW;
  si.wShowWindow = SW_HIDE;
  PROCESS_INFORMATION pi{};
  const BOOL ok =
      ::CreateProcessW(app.c_str(), buffer.data(), nullptr, nullptr, FALSE,
                       CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP, nullptr,
                       nullptr, &si, &pi);
  Log(std::wstring(ok ? L"CreateProcess OK pid=" : L"CreateProcess FAILED err=") +
      std::to_wstring(ok ? static_cast<unsigned long>(pi.dwProcessId)
                         : ::GetLastError()) +
      L" target=" + app + L" label=" + u8tow(e.label));
  if (ok) {
    ::CloseHandle(pi.hThread);
    ::CloseHandle(pi.hProcess);
  }
}

}  // namespace

bool Enabled() {
  RimeApi* api = rime_get_api();
  if (!api)
    return false;
  RimeConfig cfg = {0};
  if (!api->config_open("weasel", &cfg))
    return false;
  Bool v = False;
  bool enabled = false;
  if (api->config_get_bool(&cfg, "command_direct/enabled", &v))
    enabled = static_cast<bool>(v);
  api->config_close(&cfg);
  return enabled;
}

std::vector<Entry> Entries() {
  std::lock_guard<std::mutex> lk(g_cache_mu);
  ensure_unlocked();
  return g_cache;
}

bool Match(const std::string& code, Entry* out, std::size_t* index) {
  if (!Enabled() || code.empty())
    return false;
  const std::string needle = lower_copy(code);
  const std::vector<Entry> all = Entries();
  for (size_t i = 0; i < all.size(); ++i) {
    if (all[i].code == needle) {
      if (out)
        *out = all[i];
      if (index)
        *index = i;
      return true;
    }
  }
  return false;
}

std::string MakeToken(std::size_t index) {
  return std::string(kTokenPrefix, kTokenPrefixLen) + std::to_string(index);
}

bool ParseToken(const std::string& text, std::size_t* index) {
  if (text.size() <= kTokenPrefixLen ||
      text.compare(0, kTokenPrefixLen, kTokenPrefix, kTokenPrefixLen) != 0)
    return false;
  try {
    const std::size_t v = std::stoul(text.substr(kTokenPrefixLen));
    if (index)
      *index = v;
    return true;
  } catch (...) {
    return false;
  }
}

bool ParseLine(const std::string& line, Entry* out) {
  if (!out)
    return false;
  std::string s = line;
  while (!s.empty() && (s.back() == '\r' || s.back() == '\n'))
    s.pop_back();
  const std::string probe = trim_copy(s);
  if (probe.empty() || probe[0] == '#')
    return false;

  const std::vector<std::string> f = split_tabs(s);
  if (f.size() < 4)
    return false;
  Entry e;
  e.code = lower_copy(trim_copy(f[0]));
  e.label = trim_copy(f[1]);
  const std::string mode = trim_copy(f[2]);
  e.target = trim_copy(f[3]);
  if (!valid_code(e.code) || e.label.empty() || e.target.empty())
    return false;
  if (mode == "fg" || mode == "foreground" || mode == "X")
    e.foreground = true;
  else if (mode == "bg" || mode == "background" || mode == "x")
    e.foreground = false;
  else
    return false;
  *out = e;
  return true;
}

bool ExecuteToken(const std::string& token) {
  std::size_t index = 0;
  if (!ParseToken(token, &index))
    return false;
  const std::vector<Entry> all = Entries();
  if (index >= all.size()) {
    Log(L"命令 token 下标越界 index=" + std::to_wstring(index));
    return true;
  }
  Log(L"执行命令 code=" + u8tow(all[index].code));
  execute(all[index]);
  return true;
}

#ifdef COMMAND_DIRECT_SELFTEST
int SelfTest() {
  Entry e;
  if (!ParseLine("ojs\t计算器\tbg\tcalc.exe", &e))
    return 1;
  if (e.code != "ojs" || e.label != "计算器" || e.foreground)
    return 2;
  if (!ParseLine("odn\t文件管理器\tfg\texplorer.exe", &e))
    return 3;
  if (!e.foreground)
    return 4;
  if (ParseLine("bad line without tabs", &e))
    return 5;
  const std::string token = MakeToken(17);
  std::size_t idx = 999;
  if (!ParseToken(token, &idx) || idx != 17)
    return 6;
  if (ParseToken("普通候选", &idx))
    return 7;
  return 0;
}
#endif

}  // namespace command_direct

#ifdef COMMAND_DIRECT_SELFTEST
int wmain() {
  return command_direct::SelfTest();
}
#endif
