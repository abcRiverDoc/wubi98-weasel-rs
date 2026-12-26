#include "stdafx.h"

#include <unordered_set>
#define DEPLOY_GUARD_PROBE_ONLY  // 只编译只读探测，不链接 WeaselIPC
#include <RimeWithWeasel.h>
#include <DeployGuard.h>
#include <StringAlgorithm.hpp>
#include <WeaselConstants.h>
#include <WeaselStyleColor.h>
#include <WeaselUtility.h>

#include <atomic>
#include <filesystem>
#include <fstream>
#include <map>
#include <array>
#include <vector>
#include <regex>
#include <chrono>
#include <CandidateOps.h>
#include <CommandDirect.h>
#include <DictEditor.h>
#include <OverrideDB.h>
#include <OverrideEngine.h>
#include <rime_api.h>

// Build fix: this translation unit uses std::thread, boost::interprocess::wbufferstream
// and boost::archive::text_woarchive but its include chain did not pull these headers in.
#include <thread>
#include <boost/archive/text_woarchive.hpp>
#include <boost/interprocess/streams/bufferstream.hpp>
using boost::interprocess::wbufferstream;

#define TRANSPARENT_COLOR 0x00000000

// 2026-11-23（架构整合第二批）：候选诊断日志的惰性求值。
//
// 背景：`candidate_ops::LogLine` 内部虽然已经用 `WEASEL_CAND_DBG` 把
// `_GetCandidateInfo` 这一类的写入关掉了，但**参数在调用点就已经求值**：
// 每键 3~5 处 `L"..." + std::to_wstring(n) + u8tow(preedit) + ...`，
// 光是拼串就有 15~40 次小分配。IO 关了、CPU 没关，注释容易让人误以为已彻底关闭。
//
// 这里把开关提到调用点：参数只在真需要时求值。开关语义与 `CandidateOps.cpp`
// 的 `cand_dbg` 完全一致（同一个环境变量 `WEASEL_CAND_DBG`），互不冲突。
// 注意：宏名不能写成 `candidate_ops::LogLine(...)` 的直接别名，否则无法短路求值。
namespace {
inline bool CandDbgOn() {
  static const bool on = [] {
    wchar_t buf[8] = {0};
    const DWORD n = ::GetEnvironmentVariableW(L"WEASEL_CAND_DBG", buf, 8);
    // 2026-11-23：值 "0" 也算关闭。原来只判「长度 > 0」，排查时设成 =0
    // 想关日志，结果反而开启（实测用户机器上留了 WEASEL_CAND_DBG=1，
    // 每键写一条 _GetCandidateInfo，日志涨到 2.4MB）。
    return n > 0 && !(n == 1 && buf[0] == L'0');
  }();
  return on;
}
}  // namespace

#define CAND_LOG(expr)                 \
  do {                                 \
    if (CandDbgOn())                   \
      candidate_ops::LogLine(expr);    \
  } while (0)

using namespace weasel;
static bool hide_ime_mode_icon = false;

static RimeApi* rime_api;
WeaselSessionId _GenerateNewWeaselSessionId(SessionStatusMap sm, DWORD pid) {
  if (sm.empty())
    return (WeaselSessionId)(pid + 1);
  return (WeaselSessionId)(sm.rbegin()->first + 1);
}

int expand_ibus_modifier(int m) {
  return (m & 0xff) | ((m & 0xff00) << 16);
}

RimeWithWeaselHandler::RimeWithWeaselHandler(UI* ui)
    : m_ui(ui),
      m_active_session(0),
      m_disabled(true),
      m_current_dark_mode(false),
      m_global_ascii_mode(false),
      m_show_notifications_time(1200),
      _UpdateUICallback(NULL) {
  LOG(INFO) << "constructing RimeWithWeaselHandler";
  m_ui->InServer() = true;
  rime_api = rime_get_api();
  assert(rime_api);
  m_pid = GetCurrentProcessId();
  uint16_t msbit = 0;
  for (auto i = 31; i >= 0; i--) {
    if (m_pid & (1 << i)) {
      msbit = i;
      break;
    }
  }
  m_pid = (m_pid << (31 - msbit));
  LOG(INFO) << "setting up Rime traits";
  _Setup();
  LOG(INFO) << "RimeWithWeaselHandler constructed";
}

RimeWithWeaselHandler::~RimeWithWeaselHandler() {
  m_show_notifications.clear();
  m_session_status_map.clear();
  m_app_options.clear();
}

bool add_session = false;
void _UpdateUIStyle(RimeConfig* config, UI* ui, bool initialize);
bool _UpdateUIStyleColor(RimeConfig* config,
                         UIStyle& style,
                         const std::string& color = std::string());
void _LoadAppOptions(RimeConfig* config, AppOptionsByAppName& app_options);

void _RefreshTrayIcon(const RimeSessionId session_id,
                      const std::function<void()> _UpdateUICallback) {
  // Dangerous, don't touch
  //
  // 2026-11-18 修「服务端线程暴涨到 741、之后所有按键 KEY-DROP」：
  // 这里原来每次调用都 detach 一个线程，没有任何并发限制。而回调里要写 IPC
  // 管道，一旦主线程正在写、这些线程就一起阻塞堆着 —— 实测开机一段时间后
  // WeaselServer 线程数冲到 700+，线程/句柄耗尽后彻底不响应前端。
  // 图标刷新本身是幂等的，用「同时只允许一个在跑」的闸门挡住即可。
  char app_name[256] = {0};
  auto ret = rime_api->get_property(session_id, "client_app", app_name,
                                    sizeof(app_name) - 1);
  if (!ret || u8tow(app_name) == std::wstring(L"explorer.exe")) {
    static std::atomic<bool> refreshing{false};
    if (refreshing.exchange(true))
      return;  // 已有刷新在排队，直接跳过（不需要排队刷新）
    std::thread([=]() {
      ::Sleep(100);
      if (_UpdateUICallback)
        _UpdateUICallback();
      refreshing.store(false);
    }).detach();
  } else if (_UpdateUICallback) {
    _UpdateUICallback();
  }
}

void RimeWithWeaselHandler::_Setup() {
  RIME_STRUCT(RimeTraits, weasel_traits);
  std::string shared_dir = wtou8(WeaselSharedDataPath().wstring());
  std::string user_dir = wtou8(WeaselUserDataPath().wstring());
  weasel_traits.shared_data_dir = shared_dir.c_str();
  weasel_traits.user_data_dir = user_dir.c_str();
  weasel_traits.prebuilt_data_dir = weasel_traits.shared_data_dir;
  std::string distribution_name = wtou8(get_weasel_ime_name());
  weasel_traits.distribution_name = distribution_name.c_str();
  weasel_traits.distribution_code_name = WEASEL_CODE_NAME;
  weasel_traits.distribution_version = WEASEL_PRODUCT_VERSION;
  weasel_traits.app_name = "rime.weasel";
  std::string log_dir = WeaselLogPath().u8string();
  weasel_traits.log_dir = log_dir.c_str();
  rime_api->setup(&weasel_traits);
  rime_api->set_notification_handler(&RimeWithWeaselHandler::OnNotify, this);
}

void RimeWithWeaselHandler::Initialize(bool force) {
  // QingjianDeployerWatchdog: a stuck/failed deployer can hold
  // WeaselDeployerMutex forever. `force` bypasses that probe for the
  // watchdog's one-shot recovery, so the service can come back on its own.
  m_disabled = force ? false : _IsDeployerRunning();
  if (m_disabled) {
    return;
  }
  m_maintenance_since = 0;

  LOG(INFO) << "Initializing la rime.";
  LOG(INFO) << "calling rime_api->initialize";
  rime_api->initialize(NULL);
  LOG(INFO) << "starting Rime maintenance";
  if (rime_api->start_maintenance(/*full_check = */ False)) {
    m_disabled = true;
    LOG(INFO) << "waiting for Rime maintenance";
    rime_api->join_maintenance_thread();
  }

  RimeConfig config = {NULL};
  if (rime_api->config_open("weasel", &config)) {
    if (m_ui) {
      _UpdateUIStyle(&config, m_ui, true);
      _UpdateShowNotifications(&config, true);
      m_current_dark_mode = IsUserDarkMode();
      if (m_current_dark_mode) {
        const int BUF_SIZE = 255;
        char buffer[BUF_SIZE + 1] = {0};
        if (rime_api->config_get_string(&config, "style/color_scheme_dark",
                                        buffer, BUF_SIZE)) {
          std::string color_name(buffer);
          _UpdateUIStyleColor(&config, m_ui->style(), color_name);
        }
      }
      m_base_style = m_ui->style();
      // Warm up UI resources with finalized style to avoid first-show latency.
      m_ui->Refresh();
      m_ui->Hide();
    }
    Bool global_ascii = false;
    if (rime_api->config_get_bool(&config, "global_ascii", &global_ascii))
      m_global_ascii_mode = !!global_ascii;
    if (!rime_api->config_get_int(&config, "show_notifications_time",
                                  &m_show_notifications_time))
      m_show_notifications_time = 1200;
    _LoadAppOptions(&config, m_app_options);
    rime_api->config_close(&config);
  }
  m_last_schema_id.clear();

  // 打开候选覆盖数据库（位于 RIME 用户目录），并在启动 / 部署后做一次
  // 「源码 yaml 与数据库是否一致」的检查。不一致才弹确认框，平时静默。
  candidate_overrides::OverrideDBInstance().Open(
      (WeaselUserDataPath() / L"candidate_overrides.db").wstring());
  _CheckOverrideMismatch();
}

void RimeWithWeaselHandler::Finalize() {
  m_active_session = 0;
  m_disabled = true;
  m_session_status_map.clear();
  LOG(INFO) << "Finalizing la rime.";
  rime_api->finalize();
}

DWORD RimeWithWeaselHandler::FindSession(WeaselSessionId ipc_id) {
  if (m_disabled)
    return 0;
  Bool found = rime_api->find_session(to_session_id(ipc_id));
  DLOG(INFO) << "Find session: session_id = " << to_session_id(ipc_id)
             << ", found = " << found;
  return found ? (ipc_id) : 0;
}

DWORD RimeWithWeaselHandler::AddSession(LPWSTR buffer, EatLine eat) {
  if (m_disabled) {
    // QingjianDeployerWatchdog: after 60s in maintenance, stop trusting the
    // deployer mutex and force a clean re-initialisation. Without this the
    // service stays disabled until somebody runs WeaselServer.exe /quit.
    // DeployGuard R5: 旧 60s 硬超时会和首次全量部署（>10min）打架——
    // 部署还在写 build 产物时强行 Initialize(true) 会重载半截引擎，
    // 表现就是「配置编译完了、词典 table.bin 没更新」。只有部署锁确实
    // 释放（部署器退出或崩溃）且又等了 30s，才强制恢复服务。
    const bool overdue =
        m_maintenance_since != 0 &&
        (GetTickCount() - m_maintenance_since) > 30000 &&
        !_IsDeployerRunning();
    if (overdue) {
      LOG(WARNING) << "maintenance watchdog: forcing re-initialize";
      m_disabled = false;
      m_maintenance_since = 0;
      Initialize(true);
    } else {
      DLOG(INFO) << "Trying to resume service.";
      EndMaintenance();
    }
    if (m_disabled)
      return 0;
  }
  RimeSessionId session_id = (RimeSessionId)rime_api->create_session();
  if (m_global_ascii_mode) {
    for (const auto& pair : m_session_status_map) {
      if (pair.first) {
        rime_api->set_option(session_id, "ascii_mode",
                             !!pair.second.status.is_ascii_mode);
        break;
      }
    }
  }

  WeaselSessionId ipc_id =
      _GenerateNewWeaselSessionId(m_session_status_map, m_pid);
  DLOG(INFO) << "Add session: created session_id = " << session_id
             << ", ipc_id = " << ipc_id;
  SessionStatus& session_status = new_session_status(ipc_id);
  session_status.style = m_base_style;
  session_status.session_id = session_id;
  _ReadClientInfo(ipc_id, buffer);

  RIME_STRUCT(RimeStatus, status);
  if (rime_api->get_status(session_id, &status)) {
    std::string schema_id = status.schema_id;
    m_last_schema_id = schema_id;
    _LoadSchemaSpecificSettings(ipc_id, schema_id);
    _LoadAppInlinePreeditSet(ipc_id, true);
    _UpdateInlinePreeditStatus(ipc_id);
    // 2026-11-23：与切方案路径同理 —— 先把刚读到的方案样式同步给 UI，
    // 再刷新托盘，否则新会话的托盘图标会停在 m_base_style（默认中/英）。
    m_ui->style() = session_status.style;
    _RefreshTrayIcon(session_id, _UpdateUICallback);
    session_status.status = status;
    session_status.__synced = false;
    rime_api->free_status(&status);
  }
  m_ui->style() = session_status.style;
  // show session's welcome message :-) if any
  if (eat) {
    _Respond(ipc_id, eat);
  }
  add_session = true;
  _UpdateUI(ipc_id);
  add_session = false;
  m_active_session = ipc_id;
  return ipc_id;
}

DWORD RimeWithWeaselHandler::RemoveSession(WeaselSessionId ipc_id) {
  if (m_ui)
    m_ui->Hide();
  if (m_disabled)
    return 0;
  DLOG(INFO) << "Remove session: session_id = " << to_session_id(ipc_id);
  // TODO: force committing? otherwise current composition would be lost
  rime_api->destroy_session(to_session_id(ipc_id));
  m_session_status_map.erase(ipc_id);
  m_active_session = 0;
  return 0;
}

void RimeWithWeaselHandler::UpdateColorTheme(BOOL darkMode) {
  RimeConfig config = {NULL};
  if (rime_api->config_open("weasel", &config)) {
    if (m_ui) {
      _UpdateUIStyle(&config, m_ui, true);
      m_current_dark_mode = darkMode;
      if (darkMode) {
        const int BUF_SIZE = 255;
        char buffer[BUF_SIZE + 1] = {0};
        if (rime_api->config_get_string(&config, "style/color_scheme_dark",
                                        buffer, BUF_SIZE)) {
          std::string color_name(buffer);
          _UpdateUIStyleColor(&config, m_ui->style(), color_name);
        }
      }
      m_base_style = m_ui->style();
    }
    rime_api->config_close(&config);
  }

  for (auto& pair : m_session_status_map) {
    RIME_STRUCT(RimeStatus, status);
    if (rime_api->get_status(to_session_id(pair.first), &status)) {
      _LoadSchemaSpecificSettings(pair.first, std::string(status.schema_id));
      _LoadAppInlinePreeditSet(pair.first, true);
      _UpdateInlinePreeditStatus(pair.first);
      pair.second.status = status;
      pair.second.__synced = false;
      rime_api->free_status(&status);
    }
  }
  m_ui->style() = get_session_status(m_active_session).style;
}

// ---------------------------------------------------------------- 以形查音（`~`）
//
// 为什么不走 Rime 的 `rvl_zhuyin` 段：那一套（affix_segmentor + table_translator）
// 实测只能查单字 —— `~khl` → 盅，而 `~khlg`（中国）恒为 0 候选。穷举过
// enable_completion / max_code_length / 移除 affix_segmentor / 补 stem 拼音列 /
// always_show_comments 五种改法全部无效，probe 也拿不到 Rime 内部日志。
//
// 现在改为调用 rime.dll 里 Rust 实现的索引（`zhuyin.rs`）：直接读
// `dict/wubi98_ci/wubi98_ci.dict.yaml`（37 万条）+ `luna_pinyin.dict.yaml`
// （6.5 万条），自建前缀索引、自拼拼音。行为完全可控、可单测。
namespace {

using ZhuyinLoadFn = unsigned (*)(const char*);
using ZhuyinLookupFn = char* (*)(const char*);
using ZhuyinFreeFn = void (*)(char*);

struct ZhuyinApi {
  ZhuyinLoadFn load = nullptr;
  ZhuyinLookupFn lookup = nullptr;
  ZhuyinFreeFn release = nullptr;
  bool ready = false;
};

// 从已加载的 rime.dll 取导出函数。服务端通过 `rime_api` 已经加载了它，
// 所以 `GetModuleHandleW` 一定能拿到（不额外 LoadLibrary，避免加载第二份）。
ZhuyinApi& Zhuyin() {
  static ZhuyinApi api;
  static bool tried = false;
  if (tried)
    return api;
  tried = true;
  HMODULE h = GetModuleHandleW(L"rime.dll");
  if (!h)
    return api;
  api.load = reinterpret_cast<ZhuyinLoadFn>(
      GetProcAddress(h, "rime_zhuyin_load"));
  api.lookup = reinterpret_cast<ZhuyinLookupFn>(
      GetProcAddress(h, "rime_zhuyin_lookup"));
  api.release = reinterpret_cast<ZhuyinFreeFn>(
      GetProcAddress(h, "rime_zhuyin_free"));
  api.ready = api.load && api.lookup && api.release;
  return api;
}

// 以形查音的触发键。默认 `~`（Shift+`）。
//
// 用环境变量 `WEASEL_ZHUYIN_KEY` 覆盖，取值就是一个字符：`~` / `` ` `` / `\` /
// `/` / `;` / `'` 等。为什么用环境变量而不是 yaml：这个键在**按键分发的最前面**
// 判断（早于 Rime），读 yaml 要走配置树、还有部署缓存问题；环境变量是进程级、
// 启动时读一次，最省事。
//
// 注意：换成 `\` 会和 symbols.yaml 里的单字符标点定义冲突（那个键会先弹符号候选），
// 换成 `` ` `` 会和 schema 的 delimiter（造词引导符）冲突。推荐 `~` 或 `/`。
wchar_t ZhuyinHotkey() {
  static const wchar_t k = [] {
    wchar_t buf[8] = {0};
    if (::GetEnvironmentVariableW(L"WEASEL_ZHUYIN_KEY", buf, 8) > 0 && buf[0])
      return buf[0];
    return L'~';
  }();
  return k;
}

// 懒加载（第一次用到时）。失败不缓存 —— 新装/刚部署时词库可能还没就位。
void EnsureZhuyinLoaded() {
  static bool loaded = false;
  if (loaded)
    return;
  auto& api = Zhuyin();
  if (!api.ready)
    return;
  // 只传用户目录：三个词库（五笔词表 / 带调单字 / 无调词组）的相对位置由
  // Rust 自己拼（`zhuyin::load`）。C++ 侧不再持有任何词库路径知识。
  const auto base = WeaselUserDataPath();
  const std::string dir = wtou8(base.wstring());
  const unsigned n = api.load(dir.c_str());
  if (n > 0) {
    loaded = true;
    CAND_LOG(L"Zhuyin: 索引就绪 " + std::to_wstring(n) +
                           L" 条");
  } else {
    CAND_LOG(L"Zhuyin: 索引加载失败（下次重试）");
  }
}

// 查询：code 是已剥掉 `~` 的编码。返回 vector<(文本, 拼音)>。
bool ZhuyinLookup(const std::string& code,
                  std::vector<std::pair<std::string, std::string>>* out) {
  auto& api = Zhuyin();
  if (!api.ready || !out)
    return false;
  char* raw = api.lookup(code.c_str());
  if (!raw)
    return false;
  const std::string s(raw);
  api.release(raw);
  out->clear();
  size_t pos = 0;
  while (pos < s.size()) {
    const size_t nl = s.find('\n', pos);
    const std::string line =
        (nl == std::string::npos) ? s.substr(pos) : s.substr(pos, nl - pos);
    pos = (nl == std::string::npos) ? s.size() : nl + 1;
    if (line.empty())
      continue;
    const size_t tab = line.find('\t');
    if (tab == std::string::npos)
      out->emplace_back(line, std::string());
    else
      out->emplace_back(line.substr(0, tab), line.substr(tab + 1));
  }
  return !out->empty();
}

// ============================================================================
// 2026-11-26：`\` 大写数字的候选生成（照 `~` 以形查音的模型）
//
// 为什么不在 Rime 里做：`special_num_translator` 依赖 composer，而数字键会先被
// ProcessKeyEvent 的「位置化选词」当成「选第 N 个候选」吃掉，
// 于是 \2024 打到第二个数字就上屏了（日志实测 commit="贰拾元整"）。
// 这里由服务端自己累积数字串、自己算候选，数字完全不进 Rime。
//
// 输出顺序与 Rime 的 special_num 保持一致：大写 / 金额 / 中文 / 原样。
// ----------------------------------------------------------------------------
const wchar_t* kNumUpper[] = {L"零", L"壹", L"贰", L"叁", L"肆",
                              L"伍", L"陆", L"柒", L"捌", L"玖"};
const wchar_t* kNumLower[] = {L"零", L"一", L"二", L"三", L"四",
                              L"五", L"六", L"七", L"八", L"九"};
// 单位按「从右往左第几位」索引：0=个 1=十 2=百 3=千 4=万 …
const wchar_t* kUnitUpper[] = {L"", L"拾", L"佰", L"仟", L"万",
                               L"拾", L"佰", L"仟", L"亿",
                               L"拾", L"佰", L"仟", L"万"};
const wchar_t* kUnitLower[] = {L"", L"十", L"百", L"千", L"万",
                               L"十", L"百", L"千", L"亿",
                               L"十", L"百", L"千", L"万"};

/// 把纯数字串读成中文。`upper` 决定用壹贰叁还是 一二三。
/// 空串 / 超长返回空（调用方据此不出这条候选）。
std::wstring DigitsToChinese(const std::string& digits, bool upper) {
  const size_t st = digits.find_first_not_of('0');
  if (st == std::string::npos)
    return L"零";
  const std::string s = digits.substr(st);
  if (s.size() > 12)  // 超过千亿就不硬算
    return std::wstring();
  const wchar_t** num = upper ? kNumUpper : kNumLower;
  const wchar_t** unit = upper ? kUnitUpper : kUnitLower;

  std::wstring out;
  bool zero_pending = false;
  const int n = static_cast<int>(s.size());
  for (int i = 0; i < n; ++i) {
    const int d = s[i] - '0';
    const int pos = n - 1 - i;  // 从右数第几位
    if (d == 0) {
      zero_pending = true;
      // 万 / 亿 位上即使是 0 也要保留节单位（十万、十亿）
      if (pos == 4 || pos == 8) {
        out += unit[pos];
        zero_pending = false;
      }
      continue;
    }
    if (zero_pending && !out.empty()) {
      out += num[0];
    }
    zero_pending = false;
    // 口语习惯：小写「十」前面不写「一」（10 → 十，不是一十）
    if (!upper && d == 1 && pos == 1 && out.empty()) {
      out += unit[pos];
      continue;
    }
    out += num[d];
    out += unit[pos];
  }
  return out;
}

}  // namespace

// 2026-12-06 R1 落地：优先调用 rime.dll 里的 Rust 大写数字实现（已 golden 验证），
// 取不到导出或返回空则回退下面的原 C++ 逻辑 —— 零功能风险。
using RimeNumCandidatesFn = char* (*)(const char*);
using RimeRustFreeFn = void (*)(char*);
static std::vector<std::string> NumCandidatesFromRust(const std::string& buf) {
  HMODULE h = GetModuleHandleW(L"rime.dll");
  if (!h) return {};
  auto fn = reinterpret_cast<RimeNumCandidatesFn>(GetProcAddress(h, "rime_num_candidates"));
  auto fr = reinterpret_cast<RimeRustFreeFn>(GetProcAddress(h, "rime_rust_free"));
  if (!fn || !fr) return {};
  char* p = fn(buf.c_str());
  if (!p) return {};
  std::string text(p);
  fr(p);
  std::vector<std::string> out;
  size_t pos = 0;
  while (pos <= text.size()) {
    const size_t e = text.find('\n', pos);
    out.push_back(text.substr(pos, (e == std::string::npos ? text.size() : e) - pos));
    if (e == std::string::npos) break;
    pos = e + 1;
  }
  return out;
}

std::vector<std::string> RimeWithWeaselHandler::_BuildNumCandidates() const {
  std::vector<std::string> out;
  if (m_num_buf.empty())
    return out;
  out = NumCandidatesFromRust(m_num_buf);
  if (!out.empty())
    return out;
  const std::wstring up = DigitsToChinese(m_num_buf, true);
  const std::wstring lo = DigitsToChinese(m_num_buf, false);
  if (!up.empty()) {
    out.push_back(wtou8(up));
    out.push_back(wtou8(up + L"元整"));
  }
  if (!lo.empty())
    out.push_back(wtou8(lo));
  out.push_back(m_num_buf);  // 原样
  return out;
}

BOOL RimeWithWeaselHandler::ProcessKeyEvent(KeyEvent keyEvent,
                                            WeaselSessionId ipc_id,
                                            EatLine eat) {
  DLOG(INFO) << "Process key event: keycode = " << keyEvent.keycode
             << ", mask = " << keyEvent.mask << ", ipc_id = " << ipc_id;
  // 2026-11-27：`\` 大写数字取证。前端日志已确认
  // `[KEY-DC] vk=0x00DC kc=0x005C sent=1`，但本层从未出现 "Num: 进入"，
  // 到底是「没收到」还是「收到了但 keycode 变了」，只有这里能看到。
  {
    wchar_t kb[128];
    swprintf_s(kb, L"KEYIN: kc=0x%X mask=0x%X showing_num=%d",
               static_cast<UINT>(keyEvent.keycode),
               static_cast<UINT>(keyEvent.mask), m_showing_num ? 1 : 0);
    CAND_LOG(kb);
  }
  if (m_disabled)
    return FALSE;
  RimeSessionId session_id = to_session_id(ipc_id);

  // 2026-11-22：`~` 以形查音入口。
  //
  // 不把 `~` 传给 Rime —— 它在 symbols 里是标点，会被 punct_segmentor 吃掉，
  // preedit 里就再也看不到它（实测 `~khlg` 的 preedit 是 `khlg`）。
  // 这里只置标记并吞掉这个键，后续编码照常由 Rime 组合；候选为 0 时
  // `_GetCandidateInfo` 用 Rust 索引兜底。
  //
  // 只认「按下」：抬键也认领的话，会把上屏后的第一个字母一起吞掉。
  {
    const UINT kc = static_cast<UINT>(keyEvent.keycode);
    const bool release = (keyEvent.mask & ibus::RELEASE_MASK) != 0;
    const wchar_t hotkey = ZhuyinHotkey();
    // `~` 的 keycode 有两个来源：字符码 0x7E（部分宿主）与 VK_OEM_3 0xC0，
    // 两种都认；换其它键时直接比 ASCII。
    const bool is_hotkey =
        (hotkey == L'~') ? (kc == 0x7E || kc == 0xC0)
                         : (kc == static_cast<UINT>(hotkey));
    if (!release && is_hotkey) {
      m_showing_zhuyin = true;
      // 引导符要「重新开始」：把上一段组合清掉。
      // 不清的话，`~` 会追加到已有组合后面（实测 `k` 后打 `~kh` 得到 `KKH`，
      // 查的是错误编码）。
      if (session_id)
        rime_api->clear_composition(session_id);
      wchar_t kbuf[16] = {0};
      swprintf_s(kbuf, L"0x%X", kc);
      CAND_LOG(std::wstring(L"Zhuyin: 进入（kc=") + kbuf + L"）");
      return TRUE;
    }
    // 2026-11-22：`~` 被本层拦走后，**波浪号字符本身打不出来了**（原来它是
    // symbols.yaml 里的标点）。这里补一个出口：`~` 之后**还没输入编码**就按
    // 空格/回车 → 把 `~` 当普通字符上屏，等价于原来的标点行为。
    if (!release && m_showing_zhuyin && (kc == 32 || kc == 13) && session_id) {
      RIME_STRUCT(RimeContext, cempty);
      bool empty = true;
      if (rime_api->get_context(session_id, &cempty)) {
        empty = (cempty.composition.length == 0);
        rime_api->free_context(&cempty);
      }
      if (empty) {
        m_showing_zhuyin = false;
        m_forced_commit = "~";
        _Respond(ipc_id, eat);
        _UpdateUI(ipc_id);
        m_active_session = ipc_id;
        return TRUE;
      }
    }

    // 任何非编码键都结束这一段：空格上屏 / Esc 取消 / 数字选词 / 方向键翻页。
    //
    // **必须排除抬起事件**：`~` 的抬键 kc 也是 0x7E，不排除的话按下刚置的
    // 标记会被同一颗键的抬起立刻清掉（实测 122 ms 后「离开」），表现为
    // 「装了没反应」。
    if (!release && m_showing_zhuyin) {
      const bool is_code = (kc >= 'a' && kc <= 'z') ||
                           (kc >= 'A' && kc <= 'Z') || kc == 0x08 /*Back*/;
      if (!is_code) {
        m_showing_zhuyin = false;
        CAND_LOG(L"Zhuyin: 离开");
      }
    }
  }

  // ---- `\` 大写数字（2026-11-26，完全照 `~` 的模型）----
  //
  // 数字键在这里就被自己吃掉，**不往 Rime 送**：一旦送进去，下面那段
  // 「位置化选词」会把 1-9 当成「选第 N 个候选」直接上屏（实测 commit="贰拾元整"），
  // 多位数永远打不全。所以由本层自己累积 m_num_buf、自己出候选。
  {
    const UINT kc = static_cast<UINT>(keyEvent.keycode);
    const bool release = (keyEvent.mask & ibus::RELEASE_MASK) != 0;
    // 进入：字符码 0x5C，部分宿主给 VK_OEM_5(0xDC)，两种都认
    if (!release && !m_showing_num && (kc == 0x5C || kc == 0xDC)) {
      m_showing_num = true;
      m_num_buf.clear();
      if (session_id)
        rime_api->clear_composition(session_id);
      CAND_LOG(L"Num: 进入");
      _Respond(ipc_id, eat);
      _UpdateUI(ipc_id);
      m_active_session = ipc_id;
      return TRUE;
    }
    if (m_showing_num && !release) {
      if (kc >= '0' && kc <= '9') {
        if (m_num_buf.size() < 12)
          m_num_buf.push_back(static_cast<char>(kc));
        _Respond(ipc_id, eat);
        _UpdateUI(ipc_id);
        m_active_session = ipc_id;
        return TRUE;
      }
      if (kc == 0x08) {  // BackSpace：删一位
        if (!m_num_buf.empty())
          m_num_buf.pop_back();
        if (m_num_buf.empty()) {
          m_showing_num = false;
        }
        _Respond(ipc_id, eat);
        _UpdateUI(ipc_id);
        m_active_session = ipc_id;
        return TRUE;
      }
      if (kc == 0x1B) {  // Esc：取消
        m_showing_num = false;
        m_num_buf.clear();
        _Respond(ipc_id, eat);
        _UpdateUI(ipc_id);
        m_active_session = ipc_id;
        return TRUE;
      }
      if (kc == 32 || kc == 13) {  // 空格 / 回车：上屏当前高亮项
        auto v = _BuildNumCandidates();
        int idx = 0;
        auto it = m_display_highlight.find(session_id);
        if (it != m_display_highlight.end())
          idx = it->second;
        if (!v.empty() && idx >= 0 && idx < static_cast<int>(v.size()))
          m_forced_commit = v[static_cast<size_t>(idx)];
        m_showing_num = false;
        m_num_buf.clear();
        _Respond(ipc_id, eat);
        _UpdateUI(ipc_id);
        m_active_session = ipc_id;
        return TRUE;
      }
      // 2026-12-06：`;` `'` `,` 在数字模式里按显示位置选候选上屏。
      // 数字键已被本层接管（不进 Rime），所以 schema 的 {accept: semicolon,
      // send: 2} 绑定在数字模式下无从触发；原先这些标点会退出数字模式、
      // 再落到 punctuator 上屏成「；」「，」，用户看到的就是「大写数字只能
      // 上屏第一个」。这里照空格的 m_forced_commit 机制补上：
      // ; = 第2个(金额)、' = 第3个(小写)、, = 第4个(原样)。
      // 第5/6个候选在数字模式下不存在（. / 保持其小数点/符号引导原义）。
      // 借鉴：极点/WeTypeX 均把「组合内 ; ' 选 2/3 位」置于引号配对之前。
      int num_display = -1;
      if (kc == ';') num_display = 1;
      else if (kc == '\'') num_display = 2;
      else if (kc == ',') num_display = 3;
      if (num_display >= 0) {
        auto v = _BuildNumCandidates();
        if (!v.empty() && num_display < static_cast<int>(v.size())) {
          m_forced_commit = v[static_cast<size_t>(num_display)];
          CAND_LOG(std::wstring(L"Num: 标点选候选 idx=") +
                   std::to_wstring(num_display) + L" text=" +
                   u8tow(v[static_cast<size_t>(num_display)]));
          m_showing_num = false;
          m_num_buf.clear();
          _Respond(ipc_id, eat);
          _UpdateUI(ipc_id);
          m_active_session = ipc_id;
          return TRUE;
        }
      }
      // 其它键（字母/标点）：退出数字模式，交给后面正常处理
      m_showing_num = false;
      m_num_buf.clear();
    }
  }

  // ---- 方案切换热键：服务端直接裁决（2026-11-21 换路线）----
  //
  // 旧路线（schema 里 key_binder select:.next）连断四层：TSF 送键 → 引擎
  // process_key → key_binder 认领 → next_schema_id 从 default.yaml 读清单。
  // 用户的方案清单写在 default.custom.yaml，此处若读成 1 个方案，.next 直接
  // 返回 None，静默失败且无日志。任何一层断掉都表现为"按了没反应"。
  //
  // 新路线：按键在 OnTestKeyDown 阶段就经 IPC 到服务端，这里一定能收到。
  // 用验证可靠的 C API：get_schema_list（读 default.custom.yaml，确认 3 个
  // 方案）+ get_current_schema + select_schema（原子重建会话）。整条链不经过
  // 引擎处理器链和方案清单解析，避免上面的沉默失败。
  // 绑定：F4（无修饰）/ Ctrl+Shift+M，均只在按下（非抬键）时触发。
  if (session_id && !(keyEvent.mask & ibus::RELEASE_MASK)) {
    const UINT kc = static_cast<UINT>(keyEvent.keycode);
    const UINT mk = keyEvent.mask;
    const bool hit_f4 =
        (kc == ibus::F4) && (mk & (ibus::CONTROL_MASK | ibus::SHIFT_MASK |
                                   ibus::ALT_MASK)) == 0;
    const bool hit_ctrl_shift_m =
        (kc == 'm' || kc == 'M') &&
        (mk & ibus::CONTROL_MASK) && (mk & ibus::SHIFT_MASK) &&
        !(mk & ibus::ALT_MASK);
    if (hit_f4 || hit_ctrl_shift_m) {
      RimeSchemaList sl = {0};
      if (rime_api->get_schema_list(&sl) && sl.size > 0) {
        char cur[256] = {0};
        rime_api->get_current_schema(session_id, cur, sizeof(cur) - 1);
        size_t next = 0;
        for (size_t i = 0; i < sl.size; ++i) {
          if (sl.list[i].schema_id &&
              !_stricmp(sl.list[i].schema_id, cur)) {
            next = (i + 1) % sl.size;
            break;
          }
        }
        const char* target = sl.list[next].schema_id;
        bool ok = target && rime_api->select_schema(session_id, target);
        {
          wchar_t dbg[256];
          swprintf_s(dbg, L"[SCHEMA] hotkey kc=0x%04x cur=%S -> %S ok=%d",
                     kc, cur, target ? target : "(null)", ok ? 1 : 0);
          CAND_LOG(dbg);
        }
        if (ok) {
          // 2026-11-21（用户报「切到'英文'后输入 D 候选却是 da」）：
          // da→「打」是拼音候选，说明按一次 F4 落在了 luna_pinyin —— 因为
          // schema_list 顺序是 五笔→拼音→英文。rime_select_schema 重建会话
          // 走 Rust C API，不会触发引擎 OnNotify("schema")，切换后没有任何
          // 提示，用户不知道自己其实在拼音方案。这里手动补一条 schema 提示，
          // _ShowMessage 会用新会话的 status.schema_name 显示方案名。
          {
            std::lock_guard<std::mutex> lock(m_notifier_mutex);
            m_message_type = "schema";
            m_message_value = target ? target : "";
          }
          rime_api->free_schema_list(&sl);
          _Respond(ipc_id, eat);
          _UpdateUI(ipc_id);
          m_active_session = ipc_id;
          return TRUE;  // 吞掉热键，不让引擎再当普通字母处理
        }
        rime_api->free_schema_list(&sl);
      }
    }
  }

  // ---- 候选操作快捷键的抬键：必须在这里就地吞掉 ----
  //
  // Ctrl+数字 调序 / Ctrl+Shift+数字 删除的「按下」由 candidate_ops::HandleKey
  // 认领，但抬键它会按 RELEASE_MASK 放行。若 Ctrl 先松开、或宿主没给
  // isKeyUp 位，抬键就退化成裸数字，掉进下面的「位置化选词」或
  // rime_api->process_key()：speller 把它当选词键直接提交，组字结束、
  // 候选窗隐藏 —— 表现就是「调序成功了，却没法继续选候选上屏」。
  //
  // 借鉴青简 preflight_digit：数字键是否被接管必须由服务端显式裁决。
  // 命中后重发一次上下文（_Respond 会带上重排后的候选），窗口保持可见。
  if (candidate_ops::ConsumeClaimedKeyUp(session_id, keyEvent.keycode,
                                         keyEvent.mask)) {
    m_keep_candidate_window_until = GetTickCount() + 2000;
    _Respond(ipc_id, eat);
    _UpdateUI(ipc_id);
    _EnsureCandidateWindowVisible(ipc_id);
    m_active_session = ipc_id;
    return TRUE;
  }

  // 组合结束、或者用户自己按方向键换候选时，清掉「调序粘住的高亮」。
  if (session_id) {
    const int kc0 = static_cast<int>(keyEvent.keycode);
    const bool nav = (kc0 == 0x25 || kc0 == 0x26 || kc0 == 0x27 ||
                      kc0 == 0x28 || kc0 == 0x21 || kc0 == 0x22);
    RIME_STRUCT(RimeStatus, st0);
    bool composing0 = false;
    if (rime_api->get_status(session_id, &st0)) {
      composing0 = !!st0.is_composing;
      rime_api->free_status(&st0);
    }
    if (!composing0 || nav)
      candidate_ops::ClearStickyHighlight(session_id);
  }

  // ---- 位置化选词：数字键 / 分号 / 引号 / 空格，一律按「屏幕上第几个」来 ----
  //
  // 渲染层会重排候选（Ctrl+数字调序），RIME 自己的序号就和屏幕对不上了。
  // 以前候选上显示的序号用的是 RIME 原始键位，所以按数字还算对；但 schema 里
  // 的 - {accept: semicolon, send: 2} 这种绑定是**写死**发 2/3 的，完全绕过
  // 了序号，调序之后就正好错位（用户看到的「2、3 位置相反」就是这个）。
  //
  // 这里统一改成按显示位置取：数字 = 第几个，分号 = 第 2 个，引号 = 第 3 个
  // （对应极点/五笔习惯的 send: 2 / send: 3）。
  if (session_id) {
    const int kc = static_cast<int>(keyEvent.keycode);
    // 抬键绝不参与位置化选词。快捷键抬键已在函数开头被
    // ConsumeClaimedKeyUp 吞掉，这里再挡一道，防止任何残留抬键
    // 退化成裸数字后把候选直接提交、把候选窗关掉。
    const bool is_key_up = (keyEvent.mask & ibus::RELEASE_MASK) != 0;
    const bool no_mod = (keyEvent.mask == 0) && !is_key_up;
    int display = -1;
    if (no_mod) {
      if (kc >= '1' && kc <= '9')
        display = kc - '1';
      else if (kc == '0')
        display = 9;
      else if (kc == ';')
        display = 1;
      else if (kc == '\'')
        display = 2;
    }
    auto rm = m_remap.find(session_id);
    if (display >= 0 && rm != m_remap.end() &&
        display < static_cast<int>(rm->second.size())) {
      RIME_STRUCT(RimeStatus, st);
      bool composing = false;
      if (rime_api->get_status(session_id, &st)) {
        composing = !!st.is_composing;
        rime_api->free_status(&st);
      }
      if (composing) {
        SelectCandidateOnCurrentPage(static_cast<size_t>(display), ipc_id);
        _Respond(ipc_id, eat);
        _UpdateUI(ipc_id);
        m_active_session = ipc_id;
        return TRUE;
      }
    }
  }

  // 新增词是「虚拟候选」：RIME 里并没有它，所以空格 / 回车不能交给 RIME，
  // 否则提交的是 RIME 里同位置的真实候选。这里直接把它的文本提交给前端。
  if ((keyEvent.keycode == 32 || keyEvent.keycode == 13) &&
      keyEvent.mask == 0 &&
      !(keyEvent.mask & ibus::RELEASE_MASK)) {
    auto vt = m_virtual_texts.find(session_id);
    if (vt != m_virtual_texts.end() && !vt->second.empty()) {
      auto hi = m_display_highlight.find(session_id);
      const int idx = (hi != m_display_highlight.end()) ? hi->second : -1;
      if (idx >= 0 && idx < static_cast<int>(vt->second.size()) &&
          !vt->second[idx].empty()) {
        if (_CommitVirtualText(vt->second[idx], ipc_id)) {
          _Respond(ipc_id, eat);
          _UpdateUI(ipc_id);
          m_active_session = ipc_id;
          return TRUE;
        }
      }
    }

    // 屏幕上高亮的是「按显示位置」的候选，RIME 的高亮可能还在原来的位置
    // （调序只改了渲染层）。空格必须提交看到的那一条，否则就是「看到的和
    // 上屏的不是同一个」。
    if (session_id) {
      auto rm = m_remap.find(session_id);
      auto hi = m_display_highlight.find(session_id);
      if (rm != m_remap.end() && hi != m_display_highlight.end()) {
        const int d = hi->second;
        if (d >= 0 && d < static_cast<int>(rm->second.size())) {
          const int target = rm->second[d];
          if (target >= 0) {
            int cur = -1;
            RIME_STRUCT(RimeContext, ctx);
            if (rime_api->get_context(session_id, &ctx)) {
              cur = ctx.menu.highlighted_candidate_index;
              rime_api->free_context(&ctx);
            }
            CAND_LOG(
                L"space: display=" + std::to_wstring(d) + L" target=" +
                std::to_wstring(target) + L" rime_hl=" + std::to_wstring(cur));
            if (cur != target) {
              // 和 RIME 的高亮不一致才接管；一致就交给 RIME，少一次重绘（不闪）。
              rime_api->select_candidate_on_current_page(
                  session_id, static_cast<size_t>(target));
              _Respond(ipc_id, eat);
              _UpdateUI(ipc_id);
              m_active_session = ipc_id;
              return TRUE;
            }
          }
        }
      }
    }
  }
  // ---- 候选操作：Ctrl+数字 调序 / Ctrl+Shift+数字 删除 / Ctrl+= 新增 ----
  {
    candidate_ops::Params _ops;
    _ops.session = session_id;
    _ops.keycode = keyEvent.keycode;
    _ops.mask = keyEvent.mask;
    std::string _schema_id;
    char _schema_buf[256] = {0};
    if (rime_api->get_current_schema(session_id, _schema_buf, sizeof(_schema_buf) - 1))
      _schema_id = _schema_buf;
    _ops.reload = [this, _schema_id]() {
      StartMaintenance();
      // 重新部署前，把数据库里的「删除」真正落到码表文件上 ——
      // 否则渲染层只是隐藏，换台电脑或导出词库时那些词会诈尸。
      if (!_schema_id.empty())
        candidate_ops::PurgeDeletedFromDicts(_schema_id);
      if (!_schema_id.empty())
        rime_api->deploy_schema((_schema_id + ".schema.yaml").c_str());
      else
        rime_api->deploy();
      EndMaintenance();
    };
    // 重新部署是在后台线程里触发的（见 CandidateOps.cpp），
    // 那会儿会话已经被销毁重建，这里把指向旧会话的缓存清掉。
    _ops.reload_done = [this]() { m_active_session = 0; };
    // 删除 / 调序已改为在 HandleKey 内主线程同步完成（只写覆盖数据库，微秒级），
    // 不再设置跨线程的 refresh 回调 —— HandleKey 返回后，下面这次主线程
    // _UpdateUI 就会读到刚写入的覆盖并立刻重画候选。
    if (candidate_ops::HandleKey(_ops)) {
      // 调序完成后 _UpdateUI 会先 m_ui->Hide()；若引擎仍在组字且候选非空，
      // 这一次 Hide 就不会被 Show 抵消 —— 表现为「调序成功、候选窗立刻消失」。
      m_keep_candidate_window_until = GetTickCount() + 2000;
      // HandleKey 只负责认领按键，码表读写在后台线程上做，
      // 所以这里可以当场把响应发回客户端（此刻会话仍然有效），
      // 输入法不会有任何卡顿。
      _Respond(ipc_id, eat);
      _UpdateUI(ipc_id);
      _EnsureCandidateWindowVisible(ipc_id);
      _FixHighlightIfHidden(ipc_id);
      _RunPendingDeploy(ipc_id);
      m_active_session = ipc_id;
      return TRUE;
    }
  }

  Bool handled = rime_api->process_key(session_id, keyEvent.keycode,
                                       expand_ibus_modifier(keyEvent.mask));
  // vim_mode when keydown only
  if (!handled && !(keyEvent.mask & ibus::Modifier::RELEASE_MASK)) {
    bool isVimBackInCommandMode =
        (keyEvent.keycode == ibus::Keycode::Escape) ||
        ((keyEvent.mask & (1 << 2)) &&
         (keyEvent.keycode == ibus::Keycode::XK_c ||
          keyEvent.keycode == ibus::Keycode::XK_C ||
          keyEvent.keycode == ibus::Keycode::XK_bracketleft));
    if (isVimBackInCommandMode &&
        rime_api->get_option(session_id, "vim_mode") &&
        !rime_api->get_option(session_id, "ascii_mode")) {
      rime_api->set_option(session_id, "ascii_mode", True);
    }
  }
  _Respond(ipc_id, eat);
  _UpdateUI(ipc_id);
  _FixHighlightIfHidden(ipc_id);
  _RunPendingDeploy(ipc_id);
  m_active_session = ipc_id;
  return (BOOL)handled;
}

// AI 结果写进码表之后，等「组字结束」再把新词条部署进去。
//
// 为什么要等：deploy 会 finalize 整个 Rime 实例、所有会话一起失效。
// 如果用户正打到一半，deploy 会把他正在输入的东西直接抹掉。本地模型推理慢，
// AI 返回时用户往往已经上屏、甚至开始打下一句了 —— 不能在那种时刻动会话。
// 所以后台线程只登记，这里在每个击键的末尾检查：上下文里没有组字才真正执行。
void RimeWithWeaselHandler::_RunPendingDeploy(WeaselSessionId ipc_id) {
  std::string schema_id;
  if (!candidate_ops::PeekPendingDeploy(&schema_id))
    return;
  if (!m_session_status_map.count(ipc_id))
    return;
  const RimeSessionId sid = to_session_id(ipc_id);
  if (!sid)
    return;

  RIME_STRUCT(RimeContext, ctx);
  bool idle = true;
  if (rime_api->get_context(sid, &ctx)) {
    idle = (ctx.composition.length == 0);
    rime_api->free_context(&ctx);
  }
  if (!idle)
    return;  // 还在组字，等下一次击键

  candidate_ops::ClearPendingDeploy();
  DLOG(INFO) << "pending deploy for schema: " << schema_id;
  StartMaintenance();
  if (!schema_id.empty())
    rime_api->deploy_schema((schema_id + ".schema.yaml").c_str());
  else
    rime_api->deploy();
  EndMaintenance();
  // 会话已经全部重建，缓存的 active session 作废。
  m_active_session = 0;
}

// RIME 的高亮停在一条「已被删除（渲染层隐藏）」的候选上时，把它挪到当前显示的
// 第一条。
//
// 只修渲染是没用的：空格 / 回车提交的是 RIME 自己的 highlighted_candidate_index，
// 所以用户会看到「候选栏里明明没有这个词了，按空格却把它打出来」。而且这个幽灵
// 状态会一直存在，下次再打同一串编码还是它 —— 必须在每次取完上下文后纠正。
// 调序 / 快捷键抬键后的最终保活：只要引擎仍在组字且菜单非空，
// 就把候选窗重新显示出来，抵消 _UpdateUI 里的 Hide()。
void RimeWithWeaselHandler::_EnsureCandidateWindowVisible(
    WeaselSessionId ipc_id) {
  if (!m_ui)
    return;
  const RimeSessionId sid = to_session_id(ipc_id);
  if (!sid)
    return;
  RIME_STRUCT(RimeStatus, status);
  if (!rime_api->get_status(sid, &status)) {
    rime_api->free_status(&status);
    return;
  }
  const bool composing = !!status.is_composing;
  rime_api->free_status(&status);
  if (!composing)
    return;
  RIME_STRUCT(RimeContext, ctx);
  if (!rime_api->get_context(sid, &ctx)) {
    rime_api->free_context(&ctx);
    return;
  }
  const bool has_candidates = ctx.menu.num_candidates > 0;
  rime_api->free_context(&ctx);
  if (has_candidates)
    m_ui->Show();
}

void RimeWithWeaselHandler::_FixHighlightIfHidden(WeaselSessionId ipc_id) {
  if (m_pending_highlight_index < 0)
    return;
  const int target = m_pending_highlight_index;
  const RimeSessionId pending_session = m_pending_highlight_session;
  m_pending_highlight_index = -1;
  m_pending_highlight_session = 0;

  if (!m_session_status_map.count(ipc_id))
    return;
  const RimeSessionId sid = to_session_id(ipc_id);
  if (!sid || sid != pending_session)
    return;

  if (rime_api->highlight_candidate_on_current_page(sid, target)) {
    DLOG(INFO) << "fix hidden highlight: session=" << sid << " -> " << target;
    // 高亮改了要再刷一次，前端才会把高亮画到新位置；
    // 这次 _GetCandidateInfo 里 res.highlighted 已经 >= 0，不会再排一次修正。
    _UpdateUI(ipc_id);
  }
}

void RimeWithWeaselHandler::CommitComposition(WeaselSessionId ipc_id) {
  DLOG(INFO) << "Commit composition: ipc_id = " << ipc_id;
  if (m_disabled)
    return;
  rime_api->commit_composition(to_session_id(ipc_id));
  _UpdateUI(ipc_id);
  m_active_session = ipc_id;
}

void RimeWithWeaselHandler::ClearComposition(WeaselSessionId ipc_id) {
  DLOG(INFO) << "Clear composition: ipc_id = " << ipc_id;
  if (m_disabled)
    return;
  rime_api->clear_composition(to_session_id(ipc_id));
  _UpdateUI(ipc_id);
  m_active_session = ipc_id;
}

void RimeWithWeaselHandler::SelectCandidateOnCurrentPage(
    size_t index,
    WeaselSessionId ipc_id) {
  DLOG(INFO) << "select candidate on current page, ipc_id = " << ipc_id
             << ", index = " << index;
  if (m_disabled)
    return;
  RimeSessionId sid = to_session_id(ipc_id);
  // 渲染层做过删 / 调序时，屏幕上「第 index 个」对应的是 RIME 菜单里的另一个序号。
  // -1 表示这一条是新增词（RIME 里不存在），直接提交它的文本。
  int rime_index = static_cast<int>(index);
  auto it = m_remap.find(sid);
  if (it != m_remap.end() && index < it->second.size())
    rime_index = it->second[index];
  if (rime_index < 0) {
    auto vt = m_virtual_texts.find(sid);
    if (vt != m_virtual_texts.end() && index < vt->second.size() &&
        _CommitVirtualText(vt->second[index], ipc_id)) {
      _Respond(ipc_id, 0);
      _UpdateUI(ipc_id);
    }
    return;
  }
  rime_api->select_candidate_on_current_page(sid,
                                             static_cast<size_t>(rime_index));
}

// 把「新增词」的文本直接交给前端上屏。
//
// 这些词只存在于覆盖数据库里，RIME 的候选列表里没有它们，所以不能走
// select_candidate_on_current_page。做法是：清掉当前组合，再让 _Respond 把
// 文本当作 commit 发给前端 —— 前端拿到的就是「正常上屏」的结果。
bool RimeWithWeaselHandler::_CommitVirtualText(const std::string& text,
                                               WeaselSessionId ipc_id) {
  if (text.empty())
    return false;
  if (!m_session_status_map.count(ipc_id))
    return false;
  const RimeSessionId sid = to_session_id(ipc_id);
  if (!sid)
    return false;

  // 命令直通车：虚拟候选里存的是不可见 token。选中后执行命令，
  // 绝不把命令字符串当作文本上屏。
  if (command_direct::ExecuteToken(text)) {
    CAND_LOG(L"_CommitVirtualText: command token consumed");
    rime_api->clear_composition(sid);
    return true;
  }

  m_forced_commit = text;
  CAND_LOG(L"_CommitVirtualText: [" + u8tow(text) + L"]");
  rime_api->clear_composition(sid);
  return true;
}

bool RimeWithWeaselHandler::HighlightCandidateOnCurrentPage(
    size_t index,
    WeaselSessionId ipc_id,
    EatLine eat) {
  DLOG(INFO) << "highlight candidate on current page, ipc_id = " << ipc_id
             << ", index = " << index;
  RimeSessionId sid = to_session_id(ipc_id);
  size_t rime_index = index;
  auto it = m_remap.find(sid);
  if (it != m_remap.end() && !it->second.empty() && index < it->second.size())
    rime_index = static_cast<size_t>(it->second[index]);
  bool res = rime_api->highlight_candidate_on_current_page(sid, rime_index);
  _Respond(ipc_id, eat);
  _UpdateUI(ipc_id);
  return res;
}

bool RimeWithWeaselHandler::ChangePage(bool backward,
                                       WeaselSessionId ipc_id,
                                       EatLine eat) {
  DLOG(INFO) << "change page, ipc_id = " << ipc_id
             << (backward ? "backward" : "foreward");
  bool res = rime_api->change_page(to_session_id(ipc_id), backward);
  _Respond(ipc_id, eat);
  _UpdateUI(ipc_id);
  return res;
}

void RimeWithWeaselHandler::AddWordCommit(int weight, WeaselSessionId ipc_id) {
  if (m_disabled)
    return;
  const RimeSessionId sid = to_session_id(ipc_id);
  if (!sid)
    return;

  // 前端（宿主进程）弹窗填完后把「词条\t编码」写到临时文件，这里读走并删除。
  wchar_t dir[MAX_PATH] = {0};
  if (!GetTempPathW(MAX_PATH, dir))
    return;
  std::wstring path = std::wstring(dir) + L"weasel_addword.txt";
  std::string raw;
  {
    std::ifstream in(path, std::ios::binary);
    if (!in.is_open())
      return;
    raw.assign((std::istreambuf_iterator<char>(in)),
               std::istreambuf_iterator<char>());
  }
  DeleteFileW(path.c_str());

  const size_t tab = raw.find('\t');
  if (tab == std::string::npos)
    return;
  const std::string word = raw.substr(0, tab);
  const std::string code = raw.substr(tab + 1);

  char schema_id[256] = {0};
  if (!RIME_API_AVAILABLE(rime_api, get_current_schema) ||
      !rime_api->get_current_schema(sid, schema_id, sizeof(schema_id) - 1))
    return;
  candidate_ops::ApplyAddWordResult(schema_id, word, code, weight);
  _UpdateUI(ipc_id);
}

void RimeWithWeaselHandler::MakeWubiCode(WeaselSessionId ipc_id) {
  // 前端在加词框里改了词条，请求重算编码。词条/编码都走临时文件（UTF-8），
  // 管道消息只有两个 DWORD，塞不下中文。
  wchar_t dir[MAX_PATH] = {0};
  if (!GetTempPathW(MAX_PATH, dir))
    return;
  const std::wstring in_path = std::wstring(dir) + L"weasel_wubi_in.txt";
  const std::wstring out_path = std::wstring(dir) + L"weasel_wubi_out.txt";

  std::string raw;
  {
    std::ifstream in(in_path, std::ios::binary);
    if (!in.is_open())
      return;
    raw.assign((std::istreambuf_iterator<char>(in)),
               std::istreambuf_iterator<char>());
  }
  DeleteFileW(in_path.c_str());

  const std::wstring code =
      candidate_ops::MakeWubiCodeForWord(u8tow(raw));
  std::string u8 = wtou8(code);
  FILE* f = nullptr;
  if (_wfopen_s(&f, out_path.c_str(), L"wb") == 0 && f) {
    fwrite(u8.data(), 1, u8.size(), f);
    fclose(f);
  }
}

void RimeWithWeaselHandler::FocusIn(DWORD client_caps, WeaselSessionId ipc_id) {
  DLOG(INFO) << "Focus in: ipc_id = " << ipc_id
             << ", client_caps = " << client_caps;
  if (m_disabled)
    return;
  _UpdateUI(ipc_id);
  m_active_session = ipc_id;
}

void RimeWithWeaselHandler::FocusOut(DWORD param, WeaselSessionId ipc_id) {
  DLOG(INFO) << "Focus out: ipc_id = " << ipc_id;
  // QingjianKeepAlive: a brief focus change right after a reorder must not
  // close the candidate window while the 2s keep-alive TTL is running.
  if (m_ui && !(GetTickCount() < m_keep_candidate_window_until))
    m_ui->Hide();
  m_active_session = 0;
  if (!m_disabled && RIME_API_AVAILABLE(rime_api, cleanup_stale_sessions))
    rime_api->cleanup_stale_sessions();
}

void RimeWithWeaselHandler::UpdateInputPosition(RECT const& rc,
                                                WeaselSessionId ipc_id) {
  DLOG(INFO) << "Update input position: (" << rc.left << ", " << rc.top
             << "), ipc_id = " << ipc_id
             << ", m_active_session = " << m_active_session;
  if (m_ui)
    m_ui->UpdateInputPosition(rc);
  if (m_disabled)
    return;
  if (m_active_session != ipc_id) {
    _UpdateUI(ipc_id);
    m_active_session = ipc_id;
  }
}

std::string RimeWithWeaselHandler::m_message_type;
std::string RimeWithWeaselHandler::m_message_value;
std::string RimeWithWeaselHandler::m_message_label;
std::string RimeWithWeaselHandler::m_option_name;
std::mutex RimeWithWeaselHandler::m_notifier_mutex;

void RimeWithWeaselHandler::OnNotify(void* context_object,
                                     uintptr_t session_id,
                                     const char* message_type,
                                     const char* message_value) {
  // may be running in a thread when deploying rime
  RimeWithWeaselHandler* self =
      reinterpret_cast<RimeWithWeaselHandler*>(context_object);
  if (!self || !message_type || !message_value)
    return;
  std::lock_guard<std::mutex> lock(m_notifier_mutex);
  m_message_type = message_type;
  m_message_value = message_value;
  if (RIME_API_AVAILABLE(rime_api, get_state_label) &&
      !strcmp(message_type, "option")) {
    Bool state = message_value[0] != '!';
    const char* option_name = message_value + !state;
    m_option_name = option_name;
    const char* state_label =
        rime_api->get_state_label(session_id, option_name, state);
    if (state_label) {
      m_message_label = std::string(state_label);
    }
  }
}

void RimeWithWeaselHandler::_ReadClientInfo(WeaselSessionId ipc_id,
                                            LPWSTR buffer) {
  std::string app_name;
  // parse request text
  wbufferstream bs(buffer, WEASEL_IPC_BUFFER_LENGTH);
  std::wstring line;
  while (bs.good()) {
    std::getline(bs, line);
    if (!bs.good())
      break;
    // file ends
    if (line == L".")
      break;
    const std::wstring kClientAppKey = L"session.client_app=";
    if (starts_with(line, kClientAppKey)) {
      std::wstring lwr = line;
      to_lower(lwr);
      app_name = wtou8(lwr.substr(kClientAppKey.length()));
    }
  }
  SessionStatus& session_status = get_session_status(ipc_id);
  RimeSessionId session_id = session_status.session_id;
  // set app specific options
  if (!app_name.empty()) {
    rime_api->set_property(session_id, "client_app", app_name.c_str());

    auto it = m_app_options.find(app_name);
    if (it != m_app_options.end()) {
      AppOptions& options(m_app_options[it->first]);
      for (const auto& pair : options) {
        DLOG(INFO) << "set app option: " << pair.first << " = " << pair.second;
        rime_api->set_option(session_id, pair.first.c_str(), Bool(pair.second));
      }
    }
  }
  // inline preedit
  bool inline_preedit = session_status.style.inline_preedit;
  rime_api->set_option(session_id, "inline_preedit", Bool(inline_preedit));
  // show soft cursor on weasel panel but not inline
  rime_api->set_option(session_id, "soft_cursor", Bool(!inline_preedit));
}

void RimeWithWeaselHandler::_GetCandidateInfo(CandidateInfo& cinfo,
                                              RimeContext& ctx,
                                              RimeSessionId session_id) {
  const int n = ctx.menu.num_candidates;
  CAND_LOG(
      L"_GetCandidateInfo: n=" + std::to_wstring(n) + L" preedit=[" +
      (ctx.composition.preedit ? u8tow(ctx.composition.preedit) : L"<null>") +
      L"]");
  // 提取编码串（preedit 里的字母 / 数字，转小写）。
  // 提到函数开头是因为「以形查音」要在 **n 判断之前** 用它 —— 见下面。
  std::string code0;
  if (ctx.composition.preedit) {
    for (const char* p = ctx.composition.preedit; *p; ++p) {
      char c = *p;
      if (c >= 'A' && c <= 'Z')
        c = static_cast<char>(c - 'A' + 'a');
      if ((c >= 'a' && c <= 'z') || (c >= '0' && c <= '9'))
        code0.push_back(c);
    }
  }

  // 2026-11-22（第 5 层，也是最后一层）：`~` 以形查音**必须优先于 Rime 候选**。
  //
  // 实测（CandCheck 日志）：`~` 被本层吃掉后，`khlg` 会被**主 translator**
  // 当成普通五笔码处理，返 n=6（中国/跑车/跨国…）。所以：
  //   * 若把兜底放在 `if (n <= 0)` 里 → 永远不执行（n=6 不为 0）；
  //   * 用户看到的其实是普通五笔候选，没有拼音注释，根本不是以形查音。
  // 因此这里放在 n 判断**之前**，命中就直接 return，Rime 的候选整页丢弃。
  // `\` 大写数字：命中就整页自己出，Rime 的候选整页丢弃。
  // 与 `~` 用同一套虚拟候选机制（m_virtual_texts + m_remap），
  // 所以数字键选词、点击上屏、空格上屏都不用另外接。
  if (m_showing_num && !m_num_buf.empty()) {
    auto vnum = _BuildNumCandidates();
    if (!vnum.empty()) {
      cinfo.candies.resize(vnum.size());
      cinfo.comments.resize(vnum.size());
      cinfo.labels.resize(vnum.size());
      std::vector<std::string> texts;
      texts.reserve(vnum.size());
      for (size_t i = 0; i < vnum.size(); ++i) {
        texts.push_back(vnum[i]);
        cinfo.candies[i].str = escape_string(u8tow(vnum[i]));
        cinfo.comments[i].str = L"";
        cinfo.labels[i].str = std::wstring(1, L'0' + ((i + 1) % 10));
      }
      cinfo.highlighted = 0;
      cinfo.currentPage = 0;
      cinfo.is_last_page = true;
      m_virtual_texts[session_id] = texts;
      m_display_highlight[session_id] = 0;
      std::vector<int> rmnum(texts.size(), -1);
      m_remap[session_id] = std::move(rmnum);
      CAND_LOG(L"Num: 候选 " + std::to_wstring(vnum.size()) + L" 条 buf=" +
               u8tow(m_num_buf));
      return;
    }
  }

  if (m_showing_zhuyin && !code0.empty()) {
    EnsureZhuyinLoaded();
    std::vector<std::pair<std::string, std::string>> hits;
    if (ZhuyinLookup(code0, &hits)) {
      // 上限一页 9 条：再多会把候选窗撑得很高、字号被压小，
      // 用户反馈「汉字太小、拼音太大」正是候选过多导致的。
      const size_t kMax = 9;
      if (hits.size() > kMax)
        hits.resize(kMax);
      cinfo.candies.resize(hits.size());
      cinfo.comments.resize(hits.size());
      cinfo.labels.resize(hits.size());
      std::vector<std::string> texts;
      texts.reserve(hits.size());
      for (size_t i = 0; i < hits.size(); ++i) {
        texts.push_back(hits[i].first);
        cinfo.candies[i].str = escape_string(u8tow(hits[i].first));
        cinfo.comments[i].str = escape_string(u8tow(hits[i].second));
        cinfo.labels[i].str = std::wstring(1, L'0' + ((i + 1) % 10));
      }
      cinfo.highlighted = 0;
      cinfo.currentPage = 0;
      cinfo.is_last_page = true;
      m_virtual_texts[session_id] = texts;
      m_display_highlight[session_id] = 0;
      std::vector<int> rm(texts.size(), -1);
      m_remap[session_id] = std::move(rm);
      CAND_LOG(L"Zhuyin: 候选 " + std::to_wstring(texts.size()) +
                             L" 条 code=" + u8tow(code0));
      return;
    }
  }

  // 命令直通车：编码精确命中命令表时，整页只出这一条虚拟候选。
  // 放在 Rime 候选之前，但让 `~` / `\` / 注音这些已有专用通道优先。
  command_direct::Entry cmd_entry;
  std::size_t cmd_index = 0;
  if (!code0.empty() &&
      command_direct::Match(code0, &cmd_entry, &cmd_index)) {
    cinfo.candies.resize(1);
    cinfo.comments.resize(1);
    cinfo.labels.resize(1);
    cinfo.candies[0].str = escape_string(u8tow(cmd_entry.label));
    cinfo.comments[0].str = L"命令";
    cinfo.labels[0].str = L"1";
    cinfo.highlighted = 0;
    cinfo.currentPage = 0;
    cinfo.is_last_page = true;
    m_virtual_texts[session_id] = {command_direct::MakeToken(cmd_index)};
    m_display_highlight[session_id] = 0;
    m_remap[session_id] = {-1};
    CAND_LOG(L"CmdDirect: 候选 code=" + u8tow(cmd_entry.code) +
             L" label=" + u8tow(cmd_entry.label));
    return;
  }

  if (n <= 0) {
    std::string schema0;
    char sbuf[256] = {0};
    if (rime_api->get_current_schema(session_id, sbuf, sizeof(sbuf) - 1))
      schema0 = sbuf;

    std::vector<std::string> texts;
    if (!code0.empty() && !schema0.empty()) {
      const auto recs0 =
          candidate_overrides::OverrideDBInstance().QuerySchema(schema0);
      std::unordered_set<std::string> deleted0;
      for (const auto& r : recs0)
        if (r.action == candidate_overrides::Action::Delete)
          deleted0.insert(r.text);
      for (const auto& r : recs0) {
        if (r.action != candidate_overrides::Action::Add)
          continue;
        if (r.code != code0 || deleted0.count(r.text))
          continue;
        texts.push_back(r.text);
      }
    }

    if (!texts.empty()) {
      cinfo.candies.resize(texts.size());
      cinfo.comments.resize(texts.size());
      cinfo.labels.resize(texts.size());
      for (size_t i = 0; i < texts.size(); ++i) {
        cinfo.candies[i].str = escape_string(u8tow(texts[i]));
        cinfo.labels[i].str = std::wstring(1, L'0' + ((i + 1) % 10));
      }
      cinfo.highlighted = 0;
      cinfo.currentPage = 0;
      cinfo.is_last_page = true;
      m_virtual_texts[session_id] = texts;
      m_display_highlight[session_id] = 0;
      std::vector<int> rm(texts.size(), -1);
      m_remap[session_id] = std::move(rm);
      CAND_LOG(L"_GetCandidateInfo: 库里造出 " +
                             std::to_wstring(texts.size()) +
                             L" 个候选 code=" + u8tow(code0));
      return;
    }

    // 2026-11-22：`~` 以形查音 —— Rime 侧只有单字命中，词组恒 0 候选。
    // 这里用 rime.dll 里的 Rust 索引兜底（37 万条、前缀匹配、带拼音注释）。
    // 复用与「Ctrl+= 造词」相同的虚拟候选通道：m_virtual_texts + m_remap(-1)，
    // 用户选词/空格上屏时由服务端直接把文本作为 commit 发给前端。
    cinfo.highlighted = -1;
    cinfo.currentPage = ctx.menu.page_no;
    cinfo.is_last_page = ctx.menu.is_last_page;
    return;
  }

  // 先把 RIME 这一页原样收齐（保留每条的原始 rime 序号，供后面重写 label / remap）。
  std::vector<candidate_overrides::CandView> page;
  page.reserve(n);
  for (int i = 0; i < n; ++i) {
    candidate_overrides::CandView cv;
    cv.text = ctx.menu.candidates[i].text ? ctx.menu.candidates[i].text : "";
    cv.comment =
        ctx.menu.candidates[i].comment ? ctx.menu.candidates[i].comment : "";
    cv.label =
        ctx.menu.select_keys ? std::string(1, ctx.menu.select_keys[i]) : "";
    cv.rime_index = i;
    page.push_back(std::move(cv));
  }

  // 查该方案的覆盖记录，套用到这一页上（删 / 调序只在渲染层做，不碰 yaml）。
  std::string schema_id;
  char schema_buf[256] = {0};
  if (rime_api->get_current_schema(session_id, schema_buf,
                                   sizeof(schema_buf) - 1))
    schema_id = schema_buf;
  std::vector<candidate_overrides::Record> recs =
      candidate_overrides::OverrideDBInstance().QuerySchema(schema_id);

  // 当前编码：新增词（Action::Add）靠它挂到对应编码下。
  //
  // 取 ctx.input（用户实际敲进去的键）而不是 preedit：
  // 有些方案（标准98五笔就是这样）在满码时把 preedit 显示成候选词，例如 preedit 变成
  // "沽名市誉"，从中过滤字母得到空串，新增词就永远挂不上去了 ——
  // 表现就是「加词成功但打不出来」。input 始终是 iqyi。
  std::string code;
  const char* src = ctx.composition.preedit ? ctx.composition.preedit : nullptr;
  if (src) {
    for (const char* p = src; *p; ++p) {
      char c = *p;
      if (c >= 'A' && c <= 'Z')
        c = static_cast<char>(c - 'A' + 'a');
      if ((c >= 'a' && c <= 'z') || (c >= '0' && c <= '9'))
        code.push_back(c);
    }
  }
  int adds_for_code = 0;
  for (const auto& r : recs)
    if (r.action == candidate_overrides::Action::Add && r.code == code)
      ++adds_for_code;
  CAND_LOG(
      L"_GetCandidateInfo: schema=" + u8tow(schema_id) + L" code=[" +
      u8tow(code) + L"] preedit=[" +
      (ctx.composition.preedit ? u8tow(ctx.composition.preedit) : L"<null>") +
      L"] recs=" + std::to_wstring(recs.size()) + L" adds_for_code=" +
      std::to_wstring(adds_for_code) + L" page=" +
      std::to_wstring(page.size()));
  candidate_overrides::ApplyResult res =
      candidate_overrides::ApplyOverrides(
          page, recs, ctx.menu.highlighted_candidate_index, code);
  if (!res.ordered.empty()) {
    std::wstring head;
    for (size_t i = 0; i < res.ordered.size() && i < 3; ++i)
      head += u8tow(res.ordered[i].text) + L"|";
    CAND_LOG(L"_GetCandidateInfo: ordered=" +
                           std::to_wstring(res.ordered.size()) + L" head=" + head);
  }

  // 按显示顺序写回 cinfo；label 仍用「该候选原始 rime 序号」对应的选词键，
  // 这样用户在屏幕上看到的键，和我们稍后 remap 回的 rime 序号一一对应。
  const size_t m = res.ordered.size();
  cinfo.candies.resize(m);
  cinfo.comments.resize(m);
  cinfo.labels.resize(m);
  std::vector<std::string> virtual_texts(m);
  for (size_t i = 0; i < m; ++i) {
    const int ri = res.ordered[i].rime_index;
    if (ri < 0) {
      // 新增词：RIME 里没有这一条，文本直接从记录里取，序号按显示位置给。
      const std::wstring w = u8tow(res.ordered[i].text);
      cinfo.candies[i].str = escape_string(w);
      cinfo.labels[i].str = std::wstring(1, L'0' + ((i + 1) % 10));
      virtual_texts[i] = res.ordered[i].text;
      continue;
    }
    cinfo.candies[i].str =
        escape_string(u8tow(ctx.menu.candidates[ri].text));
    if (ctx.menu.candidates[ri].comment) {
      cinfo.comments[i].str =
          escape_string(u8tow(ctx.menu.candidates[ri].comment));
    }
    if (RIME_STRUCT_HAS_MEMBER(ctx, ctx.select_labels) && ctx.select_labels) {
      // 序号改成「屏幕位置」而不是 RIME 原始键位：
      // 候选被调序后，按 1/2/3 也应该选到屏幕上的第 1/2/3 个。
      // QingjianLabelFastPath: digits contain no escape-worthy chars, so
      // skip escape_string's stringstream entirely.
      cinfo.labels[i].str = std::wstring(1, L'0' + ((i + 1) % 10));
    } else if (ctx.menu.select_keys) {
      cinfo.labels[i].str =
          escape_string(std::wstring(1, ctx.menu.select_keys[ri]));
    } else {
      cinfo.labels[i].str = std::wstring(1, L'0' + ((i + 1) % 10));
    }
  }
  cinfo.highlighted = res.highlighted;
  // RIME 的高亮从 0 开始（刚起手、还没按方向键时永远是 0）。
  //
  // 但我们的显示顺序可能被调序改过：显示第 1 位往往是「被顶上来」的那条，
  // 而 RIME 的第 0 条是原来那条第第一 —— 直接把 0 当显示位置，就会把高亮画到
  // 错的候选上（表现：调序后第一次正常，重新输入这个编码时空格又上屏第二条）。
  // 所以 RIME 报 0 时，显示高亮统一给第 1 位，语义上才对齐「当前选中第一个」。
  if (!res.ordered.empty() && ctx.menu.highlighted_candidate_index == 0)
    cinfo.highlighted = 0;
  // 刚调过序：把高亮对准「被顶上来的那个词」。
  // 用粘性标记（不是一次性的），因为这一轮会连续取好几次上下文 ——
  // 一次性标记在第二次就失效了，高亮会跳回原位。
  {
    std::string sticky;
    if (candidate_ops::GetStickyHighlight(session_id, &sticky) &&
        !sticky.empty()) {
      for (size_t i = 0; i < m; ++i) {
        if (res.ordered[i].text == sticky) {
          cinfo.highlighted = static_cast<int>(i);
          break;
        }
      }
      CAND_LOG(L"_GetCandidateInfo: sticky [" + u8tow(sticky) +
                      L"] -> display=" + std::to_wstring(cinfo.highlighted) +
                      L" rime_hl=" +
                      std::to_wstring(ctx.menu.highlighted_candidate_index));
    }
  }
  cinfo.currentPage = ctx.menu.page_no;
  cinfo.is_last_page = ctx.menu.is_last_page;
  m_virtual_texts[session_id] = std::move(virtual_texts);
  m_display_highlight[session_id] = cinfo.highlighted;

  // 高亮的那一条被「删除」隐藏掉了（res.highlighted == -1）。
  // 记下来，等这次 _UpdateUI 结束、回到 ProcessKeyEvent 之后再改 RIME 的高亮。
  // 为什么不能在这里直接改：这里仍在一次 get_context 的调用栈上，
  // librime 不是线程安全的，也不支持在取上下文的过程中回调自己。
  if (res.highlighted < 0 && !res.ordered.empty()) {
    m_pending_highlight_index = res.ordered.front().rime_index;
    m_pending_highlight_session = session_id;
  }

  // 记下映射，供 SelectCandidateOnCurrentPage / HighlightCandidateOnCurrentPage 翻译。
  m_remap[session_id] = std::move(res.remap);
}

// 启动 / 部署后检查：源码 yaml 改过，但与候选覆盖数据库（按内容指纹）不一致时，
// 弹确认框让用户拍板：保留覆盖（推荐） / 清空覆盖改回源码原样。
//
// 指纹是「每条码表文件的 路径 + 大小 + mtime」折叠成的 FNV-1a，只 stat 不读内容，
// 所以即使有 37 万行的主码表，枚举全部方案也很快。
void RimeWithWeaselHandler::_CheckOverrideMismatch() {
  RimeSchemaList list = {0};
  if (!rime_api->get_schema_list(&list))
    return;
  std::vector<std::string> schemas;
  for (size_t i = 0; i < list.size; ++i)
    if (list.list[i].schema_id)
      schemas.push_back(list.list[i].schema_id);
  rime_api->free_schema_list(&list);

  auto sig_of = [](const std::string& sid) -> uint64_t {
    std::wstring err;
    auto chain = candidate_ops::ResolveDictChain(sid, &err);
    if (chain.empty())
      return 0;
    return candidate_overrides::HashYamlChain(chain);
  };

  std::vector<std::string> mismatch;
  for (auto& sid : schemas) {
    uint64_t cur = sig_of(sid);
    if (cur == 0)
      continue;
    uint64_t stored =
        candidate_overrides::OverrideDBInstance().GetYamlSig(sid);
    if (stored != 0 && stored != cur &&
        candidate_overrides::OverrideDBInstance().HasSchema(sid))
      mismatch.push_back(sid);
  }

  if (mismatch.empty()) {
    // 无冲突：把「有覆盖记录」的方案签名刷新成当前值，保持最新。
    for (auto& sid : schemas) {
      if (!candidate_overrides::OverrideDBInstance().HasSchema(sid))
        continue;
      uint64_t cur = sig_of(sid);
      if (cur != 0)
        candidate_overrides::OverrideDBInstance().SetYamlSig(sid, cur);
    }
    candidate_overrides::OverrideDBInstance().Save();
    return;
  }

  // 用户已经确认过一次「源码与词库不一致」的处理方式 → 之后统一保留现有词库，
  // 只静默刷新指纹，不再每次启动都弹窗。
  static const char* kMismatchAskedMarker = "\x01mismatch_asked";
  if (candidate_overrides::OverrideDBInstance().GetYamlSig(kMismatchAskedMarker) !=
      0) {
    for (auto& sid : mismatch) {
      uint64_t cur = sig_of(sid);
      if (cur != 0)
        candidate_overrides::OverrideDBInstance().SetYamlSig(sid, cur);
    }
    candidate_overrides::OverrideDBInstance().Save();
    return;
  }

  std::wstring msg =
      L"检测到以下方案的词库源码（.yaml）自上次记录后被修改过，\n"
      L"与「候选覆盖数据库」可能不一致：\n\n";
  for (auto& s : mismatch)
    msg += L"  • " + u8tow(s) + L"\n";
  msg +=
      L"\n点「是」保留数据库里的覆盖（推荐，日常调整都在库里，不动源码）；\n"
      L"点「否」清空这些方案的覆盖记录，候选改回源码原样。\n\n"
      L"（本提示只询问这一次，之后将默认保留现有词库，不再弹窗。）";
  int r = MessageBoxW(nullptr, msg.c_str(), L"候选覆盖 · 源码不一致",
                      MB_YESNO | MB_ICONQUESTION | MB_TOPMOST | MB_SETFOREGROUND);
  for (auto& sid : mismatch) {
    uint64_t cur = sig_of(sid);
    if (cur == 0)
      continue;
    if (r == IDNO) {
      auto recs = candidate_overrides::OverrideDBInstance().QuerySchema(sid);
      for (auto& rec : recs)
        candidate_overrides::OverrideDBInstance().Remove(sid, rec.text,
                                                        rec.code);
    }
    candidate_overrides::OverrideDBInstance().SetYamlSig(sid, cur);
  }
  // 记住问过了：以后一律默认保留现有词库
  candidate_overrides::OverrideDBInstance().SetYamlSig(kMismatchAskedMarker, 1);
  candidate_overrides::OverrideDBInstance().Save();
}

void RimeWithWeaselHandler::StartMaintenance() {
  m_maintenance_since = GetTickCount();
  m_session_status_map.clear();
  Finalize();
  _UpdateUI(0);
}

void RimeWithWeaselHandler::EndMaintenance() {
  if (m_disabled) {
    Initialize();
    _UpdateUI(0);
  }
  if (!m_disabled)
    m_maintenance_since = 0;
  // A deploy recompiles build/weasel.yaml, but the UIStyle cached when the
  // service started never refreshes on its own. Reload it here so colour
  // scheme / lighting changes take effect without restarting WeaselServer.
  UpdateColorTheme(m_current_dark_mode);
  m_session_status_map.clear();
}

void RimeWithWeaselHandler::SetOption(WeaselSessionId ipc_id,
                                      const std::string& opt,
                                      bool val) {
  // from no-session client, not actual typing session
  if (!ipc_id) {
    if (m_global_ascii_mode && opt == "ascii_mode") {
      for (auto& pair : m_session_status_map)
        rime_api->set_option(to_session_id(pair.first), "ascii_mode", val);
    } else {
      rime_api->set_option(to_session_id(m_active_session), opt.c_str(), val);
    }
  } else {
    rime_api->set_option(to_session_id(ipc_id), opt.c_str(), val);
  }
  // refresh UI (and tray icon) so the option change takes effect immediately,
  // e.g. when toggling ascii_mode from the TSF language bar
  _UpdateUI(ipc_id ? ipc_id : m_active_session);
}

void RimeWithWeaselHandler::OnUpdateUI(std::function<void()> const& cb) {
  _UpdateUICallback = cb;
}

bool RimeWithWeaselHandler::_IsDeployerRunning() {
  // DeployGuard R4: 旧实现用 CreateMutex(NULL, TRUE, ...) 判断「对象是否
  // 存在」，探测本身会创建并夺取所有权；只要任何进程残留句柄，Initialize()
  // 就会把 m_disabled 永久置 true。改为共享的只读探测：只有锁确实还被
  // 持有时才算「部署中」。
  return weasel::IsDeployInProgress();
}

void RimeWithWeaselHandler::_UpdateUI(WeaselSessionId ipc_id) {
  // if m_ui nullptr, _UpdateUI meaningless
  if (!m_ui)
    return;

  Status& weasel_status = m_ui->status();
  Context weasel_context;

  RimeSessionId session_id = to_session_id(ipc_id);

  if (ipc_id == 0)
    weasel_status.disabled = m_disabled;

  _GetStatus(weasel_status, ipc_id, weasel_context);

  SessionStatus& session_status = get_session_status(ipc_id);
  if (rime_api->get_option(session_id, "inline_preedit"))
    session_status.style.client_caps |= INLINE_PREEDIT_CAPABLE;
  else
    session_status.style.client_caps &= ~INLINE_PREEDIT_CAPABLE;

  const bool showing_message = _ShowMessage(weasel_context, weasel_status);
  if (!showing_message) {
    // 调序后的那一次刷新，引擎仍在组字：不要 Hide，否则候选窗直接消失。
    // TTL instead of a one-shot bool: _FixHighlightIfHidden() calls
    // _UpdateUI() a SECOND time in the same keystroke. Clearing the flag at
    // the end of the first pass let that second pass Hide() the just-shown
    // window -> "reorder succeeded but candidate window vanished".
    const bool keep =
        (GetTickCount() < m_keep_candidate_window_until) && weasel_status.composing;
    if (!keep)
      m_ui->Hide();
  }
  // QingjianKeepAlive: while a notification countdown is active
  // _ShowMessage() returns true and the old code skipped m_ui->Update()
  // entirely, so the reordered candidates never reached the panel. Always
  // push the newest Context/Status; UI::Update short-circuits equal input.
  m_ui->Update(weasel_context, weasel_status);
  // Never clear the keep-alive here: it expires by TTL on its own.

  _RefreshTrayIcon(session_id, _UpdateUICallback);

  {
    std::lock_guard<std::mutex> lock(m_notifier_mutex);
    m_message_type.clear();
    m_message_value.clear();
    m_message_label.clear();
    m_option_name.clear();
  }
}

void RimeWithWeaselHandler::_LoadSchemaSpecificSettings(
    WeaselSessionId ipc_id,
    const std::string& schema_id) {
  if (!m_ui)
    return;
  RimeConfig config;
  if (!rime_api->schema_open(schema_id.c_str(), &config)) {
    // 这条一旦出现，说明整个 per-schema 样式（含图标）都没加载 —— 优先级最高。
    candidate_ops::LogLine(std::wstring(L"[ICON] schema_open 失败: ") +
                           u8tow(schema_id));
    return;
  }
  _UpdateShowNotifications(&config);
  m_ui->style() = m_base_style;
  _UpdateUIStyle(&config, m_ui, false);
  // 青简试验包 2026-11-08 实机截图定位：方案 yaml 顶层没有 style 段，
  // LoadWeaselUIStyle() 读不到 style/lighting 时会无条件回落到 neon(2)，
  // 把初始化时 config_open("weasel") 读到的 sphere(3) 覆盖掉。前端收到
  // lighting=2 后就画「一整条 neon 底板」，而不是「每候选一颗自适应球」。
  // 三条调用链（建会话 220 / 部署 276 / 切方案 2173）都经过本函数，
  // 因此在 per-schema 路径末尾统一恢复全局基准光影，一次修全。
  // 本试验包不支持按方案单独定制 lighting（优化只服务 wubi98_ci）。
  if (m_ui->style().lighting != m_base_style.lighting) {
    OutputDebugStringW(
        L"QingjianLightingRestore: per-schema lighting override reverted");
    m_ui->style().lighting = m_base_style.lighting;
  }
  SessionStatus& session_status = get_session_status(ipc_id);
  session_status.style = m_ui->style();
  UIStyle& style = session_status.style;
  // load schema color style config
  const int BUF_SIZE = 255;
  char buffer[BUF_SIZE + 1] = {0};
  const auto update_color_scheme = [&]() {
    std::string color_name(buffer);
    RimeConfigIterator preset = {0};
    if (rime_api->config_begin_map(
            &preset, &config, ("preset_color_schemes/" + color_name).c_str())) {
      _UpdateUIStyleColor(&config, style, color_name);
      rime_api->config_end(&preset);
    } else {
      RimeConfig weaselconfig;
      if (rime_api->config_open("weasel", &weaselconfig)) {
        _UpdateUIStyleColor(&weaselconfig, style, color_name);
        rime_api->config_close(&weaselconfig);
      }
    }
  };
  const char* key =
      m_current_dark_mode ? "style/color_scheme_dark" : "style/color_scheme";
  if (rime_api->config_get_string(&config, key, buffer, BUF_SIZE))
    update_color_scheme();
  // load schema icon start
  {
    const auto load_icon = [](RimeConfig& config, const char* key1,
                              const char* key2) {
      const auto user_dir = WeaselUserDataPath();
      const auto shared_dir = WeaselSharedDataPath();
      const int BUF_SIZE = 255;
      char buffer[BUF_SIZE + 1] = {0};
      // 只有主图标（schema/icon）缺失才算问题；ascii/full/half 是可选的，
      // 三个方案都没配，不该每次建会话都刷一条「读取失败」。
      const bool critical = std::string(key1) == "schema/icon";
      if (rime_api->config_get_string(&config, key1, buffer, BUF_SIZE) ||
          (key2 != NULL &&
           rime_api->config_get_string(&config, key2, buffer, BUF_SIZE))) {
        auto resource = u8tow(buffer);
        const bool in_user = fs::is_regular_file(user_dir / resource);
        const bool in_shared = fs::is_regular_file(shared_dir / resource);
        if (in_user)
          return (user_dir / resource).wstring();
        else if (in_shared)
          return (shared_dir / resource).wstring();
        // 2026-11-23 诊断（低频：只在建会话/切方案时写一次，不按键）。
        // 现象：方案 yaml 明明写了 `icon: "icons/wubi.ico"`，托盘仍显示内置「中」。
        // 这条日志把「名字读到了没有 / 文件在哪找不到」一次说清，避免再靠猜。
        if (critical)
          candidate_ops::LogLine(std::wstring(L"[ICON] ") + u8tow(key1) +
                                 L"=\"" + resource +
                                 L"\" 文件不存在; user=" + user_dir.wstring() +
                                 L" shared=" + shared_dir.wstring());
      } else if (critical) {
        candidate_ops::LogLine(std::wstring(L"[ICON] ") + u8tow(key1) +
                               L" 读取失败（配置里没有这个键）");
      }
      return std::wstring();
    };
    style.current_zhung_icon =
        load_icon(config, "schema/icon", "schema/zhung_icon");
    style.current_ascii_icon = load_icon(config, "schema/ascii_icon", NULL);
    style.current_full_icon = load_icon(config, "schema/full_icon", NULL);
    style.current_half_icon = load_icon(config, "schema/half_icon", NULL);
  }
  // load schema icon end
  rime_api->config_close(&config);
}

void RimeWithWeaselHandler::_LoadAppInlinePreeditSet(WeaselSessionId ipc_id,
                                                     bool ignore_app_name) {
  SessionStatus& session_status = get_session_status(ipc_id);
  RimeSessionId session_id = session_status.session_id;
  static char _app_name[50];
  rime_api->get_property(session_id, "client_app", _app_name,
                         sizeof(_app_name) - 1);
  std::string app_name(_app_name);
  if (!ignore_app_name && m_last_app_name == app_name)
    return;
  m_last_app_name = app_name;
  bool inline_preedit = session_status.style.inline_preedit;
  bool found = false;
  if (!app_name.empty()) {
    auto it = m_app_options.find(app_name);
    if (it != m_app_options.end()) {
      AppOptions& options(m_app_options[it->first]);
      for (const auto& pair : options) {
        if (pair.first == "inline_preedit") {
          rime_api->set_option(session_id, pair.first.c_str(),
                               Bool(pair.second));
          session_status.style.inline_preedit = Bool(pair.second);
          found = true;
          break;
        }
      }
    }
  }
  if (!found) {
    session_status.style.inline_preedit = m_base_style.inline_preedit;
    // load from schema.
    RIME_STRUCT(RimeStatus, status);
    if (rime_api->get_status(session_id, &status)) {
      std::string schema_id = status.schema_id;
      RimeConfig config;
      if (rime_api->schema_open(schema_id.c_str(), &config)) {
        Bool value = False;
        if (rime_api->config_get_bool(&config, "style/inline_preedit",
                                      &value)) {
          session_status.style.inline_preedit = value;
        }
        rime_api->config_close(&config);
      }
      rime_api->free_status(&status);
    }
  }
  if (session_status.style.inline_preedit != inline_preedit)
    _UpdateInlinePreeditStatus(ipc_id);
}

bool RimeWithWeaselHandler::_ShowMessage(Context& ctx, Status& status) {
  std::lock_guard<std::mutex> lock(m_notifier_mutex);
  if (m_message_type.empty() || m_message_value.empty())
    return m_ui->IsCountingDown();
  // show as auxiliary string
  std::wstring& tips(ctx.aux.str);
  bool show_icon = false;
  if (m_message_type == "deploy") {
    if (m_message_value == "start")
      if (GetThreadUILanguage() == MAKELANGID(LANG_ENGLISH, SUBLANG_ENGLISH_US))
        tips = L"Deploying RIME";
      else
        tips = L"正在部署 RIME";
    else if (m_message_value == "success")
      if (GetThreadUILanguage() == MAKELANGID(LANG_ENGLISH, SUBLANG_ENGLISH_US))
        tips = L"Deployed";
      else
        tips = L"部署完成";
    else if (m_message_value == "failure") {
      if (GetThreadUILanguage() ==
          MAKELANGID(LANG_CHINESE, SUBLANG_CHINESE_TRADITIONAL))
        tips = L"有錯誤，請查看日誌 %TEMP%\\rime.weasel\\rime.weasel.*.INFO";
      else if (GetThreadUILanguage() ==
               MAKELANGID(LANG_CHINESE, SUBLANG_CHINESE_SIMPLIFIED))
        tips = L"有错误，请查看日志 %TEMP%\\rime.weasel\\rime.weasel.*.INFO";
      else
        tips =
            L"There is an error, please check the logs "
            L"%TEMP%\\rime.weasel\\rime.weasel.*.INFO";
    }
  } else if (m_message_type == "schema") {
    tips = /*L"【" + */ status.schema_name /* + L"】"*/;
  } else if (m_message_type == "option") {
    status.type = SCHEMA;
    if (m_message_value == "!ascii_mode") {
      show_icon = true;
    } else if (m_message_value == "ascii_mode") {
      show_icon = true;
    } else
      tips = u8tow(m_message_label);

    if (m_message_value == "full_shape" || m_message_value == "!full_shape")
      status.type = FULL_SHAPE;
  } else if (m_message_type == "property") {
    return false;
  }
  auto counter = m_ui->IsCountingDown();
  if (!show_icon && counter)
    return counter;
  auto foption = m_show_notifications.find(m_option_name);
  auto falways = m_show_notifications.find("always");
  if ((!add_session && (foption != m_show_notifications.end() ||
                        falways != m_show_notifications.end())) ||
      m_message_type == "deploy") {
    m_ui->Update(ctx, status);
    if (m_show_notifications_time)
      m_ui->ShowWithTimeout(m_show_notifications_time);
    return true;
  } else {
    return m_ui->IsCountingDown();
  }
}
inline std::string _GetLabelText(const std::vector<Text>& labels,
                                 int id,
                                 const wchar_t* format) {
  wchar_t buffer[128];
  swprintf_s<128>(buffer, format, labels.at(id).str.c_str());
  return wtou8(std::wstring(buffer));
}

bool RimeWithWeaselHandler::_Respond(WeaselSessionId ipc_id, EatLine eat) {
  std::wstring body;
  body.reserve(4096);
  std::vector<const char*> actions;
  actions.reserve(8);

  SessionStatus& session_status = get_session_status(ipc_id);
  RimeSessionId session_id = session_status.session_id;
  RIME_STRUCT(RimeCommit, commit);
  if (rime_api->get_commit(session_id, &commit)) {
    actions.push_back("commit");
    std::wstring commit_text_w = escape_string(u8tow(commit.text));
    body.append(L"commit=").append(commit_text_w).append(L"\n");
    rime_api->free_commit(&commit);
  }
  // 新增词（虚拟候选）要提交的文本：RIME 那边没有 commit，这里补一条。
  if (!m_forced_commit.empty()) {
    const bool has_commit =
        !actions.empty() && std::string(actions.front()) == "commit";
    if (!has_commit) {
      actions.insert(actions.begin(), "commit");
      body.insert(0, L"commit=" + escape_string(u8tow(m_forced_commit)) +
                         L"\n");
    }
    m_forced_commit.clear();
  }

  bool is_composing = false;
  RIME_STRUCT(RimeStatus, status);
  static const std::wstring Bool_wstring[] = {L"0", L"1"};
  if (rime_api->get_status(session_id, &status)) {
    // 2026-11-27：**`\1234` 大写数字「候选已生成但不显示」的真因就在这一行。**
    //
    // 数字候选由服务端自己产出（`_BuildNumCandidates`），不进 Rime 组合，
    // 所以 Rime 的 `is_composing` 永远是 false。而前端
    // `CCandidateList::UpdateUI` 只在 `status.composing` 为真时才 `Show()`。
    //
    // 上面 `_GetStatus()` 里那句 `stat.composing = m_showing_num || ...`
    // 只喂给了服务端自己的 `m_ui`，**真正发往 TSF 的是这里序列化的
    // `status.composing`** —— 两处各写各的，数字模式正好被漏掉。
    // 表现：服务端日志有 `Num: 候选 4 条`，前端 `[UI-UPD] composing=0 nCand=0`。
    const bool composing_now = !!status.is_composing || m_showing_num;
    is_composing = composing_now;
    actions.push_back("status");
    body.append(L"status.ascii_mode=")
        .append(Bool_wstring[!!status.is_ascii_mode])
        .append(L"\n")
        .append(L"status.composing=")
        .append(Bool_wstring[composing_now])
        .append(L"\n")
        .append(L"status.disabled=")
        .append(Bool_wstring[!!status.is_disabled])
        .append(L"\n")
        .append(L"status.full_shape=")
        .append(Bool_wstring[!!status.is_full_shape])
        .append(L"\n")
        .append(L"status.schema_id=")
        .append(status.schema_id ? u8tow(status.schema_id) : std::wstring())
        .append(L"\n");
    if (m_global_ascii_mode &&
        (session_status.status.is_ascii_mode != status.is_ascii_mode)) {
      for (auto& pair : m_session_status_map) {
        if (pair.first != ipc_id)
          rime_api->set_option(to_session_id(pair.first), "ascii_mode",
                               !!status.is_ascii_mode);
      }
    }
    session_status.status = status;
    rime_api->free_status(&status);
  }

  RIME_STRUCT(RimeContext, ctx);
  // 2026-11-22：`~` 以形查音进行中时，在预编辑串前加提示。
  // Rime 原来的 rvl_zhuyin 用 `tips: "〔以形查音〕"` 显示，但 `~` 被本层
  // 拦走、Rime 根本不知道有输入，只能自己拼。
  auto preedit_with_tip = [this](const char* p) -> std::wstring {
    std::wstring w = p ? u8tow(p) : std::wstring();
    return m_showing_zhuyin ? (std::wstring(L"〔以形查音〕") + w) : w;
  };
  if (rime_api->get_context(session_id, &ctx)) {
    const bool has_candidates = ctx.menu.num_candidates > 0;
    CandidateInfo cinfo;
    // 2026-11-22：**必须无条件调用**。
    // `~` 以形查音在 Rime 侧恒为 0 候选（它只认单字），而 Rust 兜底逻辑就在
    // _GetCandidateInfo 内部。若沿用「有候选才组装」的判据，兜底永远不执行 ——
    // 实测表现就是「装了 `~` 没反应」，且日志里连 _GetCandidateInfo 都不出现。
    _GetCandidateInfo(cinfo, ctx, session_id);
    if (is_composing) {
      const auto& preedit = ctx.composition.preedit;
      const auto& start = ctx.composition.sel_start;
      const auto& end = ctx.composition.sel_end;
      const auto& cursor = ctx.composition.cursor_pos;
      static const auto u8towstring = [](const char* u8str, int len = 0) {
        return std::to_wstring(utf8towcslen(u8str, len));
      };
      actions.push_back("ctx");
      switch (session_status.style.preedit_type) {
        case UIStyle::PREVIEW: {
          if (ctx.commit_text_preview) {
            const char* first_utf8 = ctx.commit_text_preview;
            const size_t first_len = std::strlen(first_utf8);
            const std::wstring first_w = escape_string(u8tow(first_utf8));
            const std::wstring tmp = u8towstring(first_utf8, (int)first_len);
            body.append(L"ctx.preedit=")
                .append(first_w)
                .append(L"\n")
                .append(L"ctx.preedit.cursor=")
                .append(u8towstring(first_utf8, 0))
                .append(L",")
                .append(tmp)
                .append(L",")
                .append(tmp)
                .append(L"\n");
            break;
          }
          // no preview, fall back to composition
        }
        case UIStyle::COMPOSITION: {
          body.append(L"ctx.preedit=")
              .append(escape_string(preedit_with_tip(preedit)))
              .append(L"\n");
          if (start <= end) {
            body.append(L"ctx.preedit.cursor=")
                .append(u8towstring(preedit, start))
                .append(L",")
                .append(u8towstring(preedit, end))
                .append(L",")
                .append(u8towstring(preedit, cursor))
                .append(L"\n");
          }
          break;
        }
        case UIStyle::PREVIEW_ALL: {
          body.append(L"ctx.preedit=")
              .append(escape_string(preedit_with_tip(preedit)))
              .append(L"  [");
          auto label_valid = session_status.style.label_font_point > 0;
          auto comment_valid = session_status.style.comment_font_point > 0;
          const std::wstring mark_text_w =
              session_status.style.mark_text.empty()
                  ? std::wstring(L"*")
                  : session_status.style.mark_text;
          for (auto i = 0; i < ctx.menu.num_candidates; i++) {
            std::wstring label_w;
            if (label_valid) {
              wchar_t buf_lbl[128];
              swprintf_s<128>(buf_lbl,
                              session_status.style.label_text_format.c_str(),
                              cinfo.labels.at(i).str.c_str());
              label_w = std::wstring(buf_lbl);
            }
            std::wstring comment_w =
                comment_valid ? cinfo.comments.at(i).str : std::wstring();
            std::wstring prefix_w = (i != ctx.menu.highlighted_candidate_index)
                                        ? std::wstring()
                                        : mark_text_w;
            body.append(L" ")
                .append(prefix_w)
                .append(escape_string(label_w))
                .append(escape_string(u8tow(ctx.menu.candidates[i].text)))
                .append(L" ")
                .append(escape_string(comment_w));
          }
          body.append(L" ]\n");
          if (start <= end) {
            body.append(L"ctx.preedit.cursor=")
                .append(u8towstring(preedit, start))
                .append(L",")
                .append(u8towstring(preedit, end))
                .append(L",")
                .append(u8towstring(preedit, cursor))
                .append(L"\n");
          }
          break;
        }
      }
    }
    // 2026-11-22：`~` 以形查音在 Rime 侧恒为 0 候选，候选由 Rust 兜底填进
    // cinfo。若沿用 `if (has_candidates)`，填好的候选永远不会被序列化发给前端 ——
    // 这是「装了没反应」的最后一层（前几层分别是：键没拦到、抬键误清、
    // _GetCandidateInfo 只在有候选时调用）。
    if (has_candidates || !cinfo.candies.empty()) {
      std::wstringstream ss;
      boost::archive::text_woarchive oa(ss);

      oa << cinfo;

      auto s = ss.str();
      body.append(L"ctx.cand=").append(std::move(s)).append(L"\n");
    }
    rime_api->free_context(&ctx);
  }

  // 2026-11-17 架构改造：待发送的加词请求（一次性）。
  // 前端收到 ctx.addword 后在**宿主进程**弹窗 —— 宿主是正常 TSF 应用，
  // 输入法天然可用；服务端不再用 RunDialog 阻塞按键线程（那是打不出中文的根因）。
  {
    std::wstring aw, ac, awt;
    std::string aschema;
    if (candidate_ops::ConsumeAddWord(&aw, &ac, &awt, &aschema)) {
      bool has_ctx = false;
      for (const char* a : actions) {
        if (a && !strcmp(a, "ctx")) {
          has_ctx = true;
          break;
        }
      }
      if (!has_ctx)
        actions.push_back("ctx");
      body.append(L"ctx.addword=1|")
          .append(escape_string(aw))
          .append(L"|")
          .append(escape_string(ac))
          .append(L"|")
          .append(escape_string(awt))
          .append(L"\n");
      candidate_ops::LogLine(L"_Respond: ctx.addword 已写入响应 word=" + aw +
                             L" code=" + ac + L" weight=" + awt);
    }
  }

  // configuration information
  actions.push_back("config");
  body.append(L"config.inline_preedit=")
      .append(std::to_wstring((int)session_status.style.inline_preedit))
      .append(L"\n");

  // style
  if (!session_status.__synced) {
    body.append(L"config.hide_ime_mode_icon=")
        .append(std::to_wstring((int)hide_ime_mode_icon))
        .append(L"\n");
    std::wstringstream ss;
    boost::archive::text_woarchive oa(ss);
    oa << session_status.style;

    actions.push_back("style");
    body.append(L"style=").append(ss.str()).append(L"\n");
    session_status.__synced = true;
  }

  // summarize: send header first to avoid vector head-insert cost
  std::wstring header;
  if (actions.empty()) {
    header = L"action=noop\n";
  } else {
    std::string actionList;
    actionList.reserve(64);
    for (size_t i = 0; i < actions.size(); ++i) {
      if (i > 0)
        actionList += ',';
      actionList += actions[i];
    }
    header = std::wstring(L"action=") + u8tow(actionList) + L"\n";
  }
  if (!eat(header))
    return false;

  body.append(L".\n");
  // **发送前核对 body**（2026-11-25）：`ctx.addword` 那段确实执行了，
  // 但前端收不到。这里把「本次 body 有多大、含不含 addword」记下来，
  // 和前端 `resp len=` 对照，就能确定丢在哪一环。
  {
    const bool has_aw = body.find(L"ctx.addword=") != std::wstring::npos;
    if (has_aw) {
      candidate_ops::LogLine(L"_Respond: 发送 body_size=" +
                             std::to_wstring(body.size()) + L" has_addword=1");
    }
  }
  if (!eat(body))
    return false;

  return true;
}

// Blend foreground and background ARGB colors taking alpha into account.
// Returns an ABGR COLORREF with premultiplied alpha blended result.
static inline COLORREF blend_colors(COLORREF fcolor, COLORREF bcolor) {
  // Extract ARGB channels from both colors.
  BYTE fA = (fcolor >> 24) & 0xFF;
  BYTE fB = (fcolor >> 16) & 0xFF;
  BYTE fG = (fcolor >> 8) & 0xFF;
  BYTE fR = fcolor & 0xFF;
  BYTE bA = (bcolor >> 24) & 0xFF;
  BYTE bB = (bcolor >> 16) & 0xFF;
  BYTE bG = (bcolor >> 8) & 0xFF;
  BYTE bR = bcolor & 0xFF;
  // Convert alpha to [0,1]
  float fAlpha = fA / 255.0f;
  float bAlpha = bA / 255.0f;
  // Result alpha
  float retAlpha = fAlpha + (1 - fAlpha) * bAlpha;
  if (retAlpha <= 1e-6f) {
    // Fully transparent result — return background unchanged as fallback.
    return bcolor;
  }
  auto mix = [&](float fc, float bc) -> BYTE {
    return static_cast<BYTE>((fc * fAlpha + bc * bAlpha * (1 - fAlpha)) /
                             retAlpha);
  };
  BYTE retR = mix(fR, bR);
  BYTE retG = mix(fG, bG);
  BYTE retB = mix(fB, bB);
  BYTE outA = static_cast<BYTE>(retAlpha * 255.0f);
  return (static_cast<COLORREF>(outA) << 24) | (retB << 16) | (retG << 8) |
         retR;
}
// parse color value, with fallback value
static Bool _RimeGetColor(RimeConfig* config,
                          const std::string& key,
                          int& value,
                          const ColorFormat& fmt,
                          const unsigned int& fallback) {
  char color[256] = {0};
  if (!rime_api->config_get_string(config, key.c_str(), color, 256)) {
    value = fallback;
    return False;
  }
  unsigned int parsed = 0;
  if (!ParseColorValue(std::string(color), fmt, &parsed)) {
    value = fallback;
    return False;
  }
  value = static_cast<int>(parsed);
  return True;
}

template <typename T, size_t N>
using Array = std::array<std::pair<const char*, T>, N>;

// parset bool type configuration to T type value trueValue / falseValue
template <typename T>
void _RimeGetBool(RimeConfig* config,
                  const char* key,
                  bool cond,
                  T& value,
                  const T& trueValue = true,
                  const T& falseValue = false) {
  Bool tempb = False;
  if (rime_api->config_get_bool(config, key, &tempb) || cond)
    value = (!!tempb) ? trueValue : falseValue;
}
// parse string option to T type value, with fallback
template <typename T, size_t N>
void _RimeParseStringOptWithFallback(RimeConfig* config,
                                     const char* key,
                                     T& value,
                                     const Array<T, N>& arr,
                                     const T& fallback) {
  char str_buff[256] = {0};
  if (rime_api->config_get_string(config, key, str_buff, 255)) {
    for (size_t i = 0; i < N; ++i) {
      if (strcmp(arr[i].first, str_buff) == 0) {
        value = arr[i].second;
        return;
      }
    }
  }
  value = fallback;
}

template <typename T>
void _RimeGetIntStr(RimeConfig* config,
                    const char* key,
                    T& value,
                    const char* fb_key = nullptr,
                    const void* fb_value = nullptr,
                    const std::function<void(T&)>& func = nullptr) {
  if constexpr (std::is_same<T, int>::value) {
    if (!rime_api->config_get_int(config, key, &value) && fb_key != 0)
      rime_api->config_get_int(config, fb_key, &value);
  } else if constexpr (std::is_same<T, std::wstring>::value) {
    const int BUF_SIZE = 2047;
    char buffer[BUF_SIZE + 1] = {0};
    if (rime_api->config_get_string(config, key, buffer, BUF_SIZE) ||
        rime_api->config_get_string(config, fb_key, buffer, BUF_SIZE)) {
      value = u8tow(buffer);
    } else if (fb_value) {
      value = *(T*)fb_value;
    }
  }
  if (func)
    func(value);
}

// Helper to iterate a Rime map and invoke callback with key/path
static void ForEachRimeMap(
    RimeConfig* config,
    const std::string& path,
    const std::function<void(const char* key, const char* child_path)>& cb) {
  RimeConfigIterator iter;
  if (!rime_api->config_begin_map(&iter, config, path.c_str()))
    return;
  while (rime_api->config_next(&iter)) {
    cb(iter.key, iter.path);
  }
  rime_api->config_end(&iter);
}

// Helper to iterate a Rime list and invoke callback with item path
static void ForEachRimeList(
    RimeConfig* config,
    const std::string& path,
    const std::function<void(const char* item_path)>& cb) {
  RimeConfigIterator iter;
  if (!rime_api->config_begin_list(&iter, config, path.c_str()))
    return;
  while (rime_api->config_next(&iter)) {
    cb(iter.path);
  }
  rime_api->config_end(&iter);
}

void RimeWithWeaselHandler::_UpdateShowNotifications(RimeConfig* config,
                                                     bool initialize) {
  Bool show_notifications = true;
  if (initialize)
    m_show_notifications_base.clear();
  m_show_notifications.clear();

  if (rime_api->config_get_bool(config, "show_notifications",
                                &show_notifications)) {
    // config read as bool, for global all on or off
    if (show_notifications)
      m_show_notifications["always"] = true;
    if (initialize)
      m_show_notifications_base = m_show_notifications;
  } else {
    // read as list using helper
    ForEachRimeList(config, "show_notifications", [&](const char* item_path) {
      char buffer[256] = {0};
      if (rime_api->config_get_string(config, item_path, buffer, 256))
        m_show_notifications[std::string(buffer)] = true;
    });
    if (initialize)
      m_show_notifications_base = m_show_notifications;
    if (m_show_notifications.empty()) {
      // not configured, or incorrect type
      if (initialize)
        m_show_notifications_base["always"] = true;
      m_show_notifications = m_show_notifications_base;
    }
  }
}

// Load style parameters from `config` into `style`. When `initialize` is true,
// unset values are replaced with defaults; otherwise existing values are kept.
// A non-empty `color_scheme` selects that scheme instead of the active one.
void LoadWeaselUIStyle(RimeConfig* config,
                       UIStyle& style,
                       bool initialize,
                       const std::string& color_scheme) {
  if (!rime_api)
    rime_api = rime_get_api();
  if (!rime_api || !config)
    return;
  const std::function<void(std::wstring&)> rmspace = [](std::wstring& str) {
    str = std::regex_replace(str, std::wregex(L"\\s*(,|:|^|$)\\s*"), L"$1");
  };
  const std::function<void(int&)> _abs = [](int& value) { value = abs(value); };
  // get font faces
  _RimeGetIntStr(config, "style/font_face", style.font_face, 0, 0, rmspace);
  std::wstring* const pFallbackFontFace = initialize ? &style.font_face : NULL;
  _RimeGetIntStr(config, "style/label_font_face", style.label_font_face, 0,
                 pFallbackFontFace, rmspace);
  _RimeGetIntStr(config, "style/comment_font_face", style.comment_font_face, 0,
                 pFallbackFontFace, rmspace);
  // able to set label font/comment font empty, force fallback to font face.
  if (style.label_font_face.empty())
    style.label_font_face = style.font_face;
  if (style.comment_font_face.empty())
    style.comment_font_face = style.font_face;
  // get font points
  _RimeGetIntStr(config, "style/font_point", style.font_point);
  if (style.font_point <= 0)
    style.font_point = 12;
  _RimeGetBool(config, "hide_ime_mode_icon", initialize, hide_ime_mode_icon);
  _RimeGetIntStr(config, "style/label_font_point", style.label_font_point,
                 "style/font_point", 0, _abs);
  _RimeGetIntStr(config, "style/comment_font_point", style.comment_font_point,
                 "style/font_point", 0, _abs);
  _RimeGetIntStr(config, "style/candidate_abbreviate_length",
                 style.candidate_abbreviate_length, 0, 0, _abs);
  _RimeGetBool(config, "style/inline_preedit", initialize,
               style.inline_preedit);
  _RimeGetBool(config, "style/vertical_auto_reverse", initialize,
               style.vertical_auto_reverse);
  static constexpr Array<UIStyle::PreeditType, 3> _preeditArr = {
      {{"composition", UIStyle::COMPOSITION},
       {"preview", UIStyle::PREVIEW},
       {"preview_all", UIStyle::PREVIEW_ALL}}};
  _RimeParseStringOptWithFallback(config, "style/preedit_type",
                                  style.preedit_type, _preeditArr,
                                  style.preedit_type);
  static constexpr Array<UIStyle::AntiAliasMode, 5> _aliasModeArr = {
      {{"force_dword", UIStyle::FORCE_DWORD},
       {"cleartype", UIStyle::CLEARTYPE},
       {"grayscale", UIStyle::GRAYSCALE},
       {"aliased", UIStyle::ALIASED},
       {"default", UIStyle::DEFAULT}}};
  _RimeParseStringOptWithFallback(config, "style/antialias_mode",
                                  style.antialias_mode, _aliasModeArr,
                                  style.antialias_mode);
  static constexpr Array<UIStyle::HoverType, 3> _hoverTypeArr = {
      {{"none", UIStyle::HoverType::NONE},
       {"semi_hilite", UIStyle::HoverType::SEMI_HILITE},
       {"hilite", UIStyle::HoverType::HILITE}}};
  _RimeParseStringOptWithFallback(config, "style/hover_type", style.hover_type,
                                  _hoverTypeArr, style.hover_type);
  static constexpr Array<UIStyle::LayoutAlignType, 3> _alignType = {
      {{"top", UIStyle::ALIGN_TOP},
       {"center", UIStyle::ALIGN_CENTER},
       {"bottom", UIStyle::ALIGN_BOTTOM}}};
  _RimeParseStringOptWithFallback(config, "style/layout/align_type",
                                  style.align_type, _alignType,
                                  style.align_type);
  _RimeGetBool(config, "style/display_tray_icon", initialize,
               style.display_tray_icon);
  _RimeGetBool(config, "style/ascii_tip_follow_cursor", initialize,
               style.ascii_tip_follow_cursor);
  _RimeGetBool(config, "style/horizontal", initialize, style.layout_type,
               UIStyle::LAYOUT_HORIZONTAL, UIStyle::LAYOUT_VERTICAL);
  _RimeGetBool(config, "style/paging_on_scroll", initialize,
               style.paging_on_scroll);
  _RimeGetBool(config, "style/click_to_capture", initialize,
               style.click_to_capture, true, false);
  bool fullscreen = false;
  _RimeGetBool(config, "style/fullscreen", false, fullscreen);
  bool vertical_text = false;
  _RimeGetBool(config, "style/vertical_text", false, vertical_text);
  if (vertical_text) {
    if (fullscreen) {
      style.layout_type = UIStyle::LAYOUT_VERTICAL_TEXT_FULLSCREEN;
    } else {
      style.layout_type = UIStyle::LAYOUT_VERTICAL_TEXT;
    }
  } else {
    if (fullscreen) {
      style.layout_type = (style.layout_type == UIStyle::LAYOUT_HORIZONTAL)
                              ? UIStyle::LAYOUT_HORIZONTAL_FULLSCREEN
                              : UIStyle::LAYOUT_VERTICAL_FULLSCREEN;
    }
  }
  _RimeGetBool(config, "style/vertical_text_left_to_right", false,
               style.vertical_text_left_to_right);
  _RimeGetBool(config, "style/vertical_text_with_wrap", false,
               style.vertical_text_with_wrap);
  _RimeGetBool(config, "style/vertical_right_to_left", initialize,
               style.vertical_right_to_left);
  static constexpr Array<bool, 2> _text_orientation = {
      {{"horizontal", false}, {"vertical", true}}};
  bool _text_orientation_bool = false;
  _RimeParseStringOptWithFallback(config, "style/text_orientation",
                                  _text_orientation_bool, _text_orientation,
                                  _text_orientation_bool);
  if (_text_orientation_bool) {
    if (fullscreen) {
      style.layout_type = UIStyle::LAYOUT_VERTICAL_TEXT_FULLSCREEN;
    } else {
      style.layout_type = UIStyle::LAYOUT_VERTICAL_TEXT;
    }
  }
  _RimeGetIntStr(config, "style/label_format", style.label_text_format);
  _RimeGetIntStr(config, "style/mark_text", style.mark_text);
  _RimeGetIntStr(config, "style/layout/baseline", style.baseline, 0, 0, _abs);
  _RimeGetIntStr(config, "style/layout/linespacing", style.linespacing, 0, 0,
                 _abs);
  _RimeGetIntStr(config, "style/layout/min_width", style.min_width, 0, 0, _abs);
  _RimeGetIntStr(config, "style/layout/max_width", style.max_width, 0, 0, _abs);
  _RimeGetIntStr(config, "style/layout/min_height", style.min_height, 0, 0,
                 _abs);
  _RimeGetIntStr(config, "style/layout/max_height", style.max_height, 0, 0,
                 _abs);
  // layout (alternative to style/horizontal)
  static constexpr Array<UIStyle::LayoutType, 6> _layoutArr = {
      {{"vertical", UIStyle::LAYOUT_VERTICAL},
       {"horizontal", UIStyle::LAYOUT_HORIZONTAL},
       {"vertical_text", UIStyle::LAYOUT_VERTICAL_TEXT},
       {"vertical+fullscreen", UIStyle::LAYOUT_VERTICAL_FULLSCREEN},
       {"horizontal+fullscreen", UIStyle::LAYOUT_HORIZONTAL_FULLSCREEN},
       {"vertical_text+fullscreen", UIStyle::LAYOUT_VERTICAL_TEXT_FULLSCREEN}}};
  _RimeParseStringOptWithFallback(config, "style/layout/type",
                                  style.layout_type, _layoutArr,
                                  style.layout_type);
  // Keep fullscreen vertical-text mode stable even when layout/type is also
  // set. Otherwise layout/type can override the earlier
  // fullscreen+vertical_text combination and cause unintended column wrapping
  // behavior.
  if (fullscreen && (vertical_text || _text_orientation_bool)) {
    style.layout_type = UIStyle::LAYOUT_VERTICAL_TEXT_FULLSCREEN;
  }
  // disable max_width when full screen
  if (style.layout_type == UIStyle::LAYOUT_HORIZONTAL_FULLSCREEN ||
      style.layout_type == UIStyle::LAYOUT_VERTICAL_FULLSCREEN) {
    style.max_width = 0;
    style.inline_preedit = false;
  }
  _RimeGetIntStr(config, "style/layout/border", style.border,
                 "style/layout/border_width", 0, _abs);
  _RimeGetIntStr(config, "style/layout/margin_x", style.margin_x);
  _RimeGetIntStr(config, "style/layout/margin_y", style.margin_y);
  _RimeGetIntStr(config, "style/layout/spacing", style.spacing, 0, 0, _abs);
  _RimeGetIntStr(config, "style/layout/candidate_spacing",
                 style.candidate_spacing, 0, 0, _abs);
  _RimeGetIntStr(config, "style/layout/hilite_spacing", style.hilite_spacing, 0,
                 0, _abs);
  _RimeGetIntStr(config, "style/layout/hilite_padding_x",
                 style.hilite_padding_x, "style/layout/hilite_padding", 0,
                 _abs);
  _RimeGetIntStr(config, "style/layout/hilite_padding_y",
                 style.hilite_padding_y, "style/layout/hilite_padding", 0,
                 _abs);
  _RimeGetIntStr(config, "style/layout/shadow_radius", style.shadow_radius, 0,
                 0, _abs);
  _RimeGetIntStr(config, "style/layout/shadow_offset_x", style.shadow_offset_x);
  _RimeGetIntStr(config, "style/layout/shadow_offset_y", style.shadow_offset_y);
  // round_corner as alias of hilited_corner_radius
  _RimeGetIntStr(config, "style/layout/hilited_corner_radius",
                 style.round_corner, "style/layout/round_corner", 0, _abs);
  // corner_radius not set, fallback to round_corner
  _RimeGetIntStr(config, "style/layout/corner_radius", style.round_corner_ex,
                 "style/layout/round_corner", 0, _abs);
  // fix padding and spacing settings
  if (style.layout_type != UIStyle::LAYOUT_VERTICAL_TEXT) {
    // hilite_padding vs spacing
    // if hilite_padding over spacing, increase spacing
    style.spacing = max(style.spacing, style.hilite_padding_y * 2);
    // hilite_padding vs candidate_spacing
    if (style.layout_type == UIStyle::LAYOUT_VERTICAL_FULLSCREEN ||
        style.layout_type == UIStyle::LAYOUT_VERTICAL) {
      // vertical, if hilite_padding_y over candidate spacing,
      // increase candidate spacing
      style.candidate_spacing =
          max(style.candidate_spacing, style.hilite_padding_y * 2);
    } else {
      // horizontal, if hilite_padding_x over candidate
      // spacing, increase candidate spacing
      style.candidate_spacing =
          max(style.candidate_spacing, style.hilite_padding_x * 2);
    }
    // hilite_padding_x vs hilite_spacing
    if (!style.inline_preedit)
      style.hilite_spacing = max(style.hilite_spacing, style.hilite_padding_x);
  } else  // LAYOUT_VERTICAL_TEXT
  {
    // hilite_padding_x vs spacing
    // if hilite_padding over spacing, increase spacing
    style.spacing = max(style.spacing, style.hilite_padding_x * 2);
    // hilite_padding vs candidate_spacing
    // if hilite_padding_x over candidate
    // spacing, increase candidate spacing
    style.candidate_spacing =
        max(style.candidate_spacing, style.hilite_padding_x * 2);
    // vertical_text_with_wrap and hilite_padding_y over candidate_spacing
    if (style.vertical_text_with_wrap)
      style.candidate_spacing =
          max(style.candidate_spacing, style.hilite_padding_y * 2);
    // hilite_padding_y vs hilite_spacing
    if (!style.inline_preedit)
      style.hilite_spacing = max(style.hilite_spacing, style.hilite_padding_y);
  }
  if (style.layout_type == UIStyle::LAYOUT_VERTICAL_TEXT_FULLSCREEN) {
    style.max_height = 0;
  }
  // fix padding and margin settings
  int scale = style.margin_x < 0 ? -1 : 1;
  style.margin_x = scale * max(style.hilite_padding_x, abs(style.margin_x));
  scale = style.margin_y < 0 ? -1 : 1;
  style.margin_y = scale * max(style.hilite_padding_y, abs(style.margin_y));
  // get enhanced_position
  _RimeGetBool(config, "style/enhanced_position", initialize,
               style.enhanced_position, true, false);
  // 光影/立体风格：style/lighting = off|glass|neon|sphere，也接受 0|1|2|3。
  // 读不到或非法值一律回落到默认 glass(1)，保证与 UIStyle 构造默认值一致。
  {
    char buff[64] = {0};
    int lighting = -1;
    if (rime_api->config_get_string(config, "style/lighting", buff,
                                    sizeof(buff) - 1)) {
      // 不依赖区域设置的大小写不敏感比较
      auto ieq = [](const char* a, const char* b) {
        while (*a && *b) {
          char ca = (*a >= 'A' && *a <= 'Z') ? (*a - 'A' + 'a') : *a;
          char cb = (*b >= 'A' && *b <= 'Z') ? (*b - 'A' + 'a') : *b;
          if (ca != cb)
            return false;
          ++a;
          ++b;
        }
        return *a == *b;
      };
      if (ieq(buff, "off") || strcmp(buff, "0") == 0)
        lighting = 0;
      else if (ieq(buff, "glass") || strcmp(buff, "1") == 0)
        lighting = 1;
      else if (ieq(buff, "neon") || strcmp(buff, "2") == 0)
        lighting = 2;
      else if (ieq(buff, "sphere") || strcmp(buff, "3") == 0)
        lighting = 3;
    }
    // 配置写成纯数字时 config_get_string 可能取不到，再补一次 int 读取
    if (lighting < 0) {
      int int_val = 0;
      if (rime_api->config_get_int(config, "style/lighting", &int_val) &&
          int_val >= 0 && int_val <= 3)
        lighting = int_val;
    }
#ifdef WEASEL_BITMAP_BACKEND
    // 青简试验包（CPU 位图后端）：三档光影完整透传。
    // 旧写法 `(lighting == 0) ? 0 : 2` 本意是防止用户 patch 里遗留的
    // `style/lighting: glass` 盖掉出厂默认 neon，但副作用是 glass(1)
    // 永远选不中 —— 用户显式写 glass 也会被强改成 neon 的 3px 白高光
    // 与 5 层投影。2026-11-08 改为透传：默认档由出厂 weasel.yaml 显式
    // 写 lighting 决定（当前 graphite 方案用 glass），读不到/非法值才
    // 回落到青简默认 neon(2)。主包 D2D 后端完全不受影响（见 #else）。
    style.lighting = (lighting >= 0 && lighting <= 3) ? lighting : 2;
#else
    style.lighting = (lighting >= 0 && lighting <= 2) ? lighting : 1;
#endif
  }
  // get color scheme
  const int BUF_SIZE = 255;
  char buffer[BUF_SIZE + 1] = {0};
  if ((initialize && rime_api->config_get_string(config, "style/color_scheme",
                                                 buffer, BUF_SIZE)) ||
      !color_scheme.empty())
    _UpdateUIStyleColor(config, style, color_scheme);
}

static void _UpdateUIStyle(RimeConfig* config, UI* ui, bool initialize) {
  LoadWeaselUIStyle(config, ui->style(), initialize);
}
// load color configs to style, by "style/color_scheme" or specific scheme name
// "color" which is default empty
static bool _UpdateUIStyleColor(RimeConfig* config,
                                UIStyle& style,
                                const std::string& color) {
  if (!rime_api)
    rime_api = rime_get_api();
  if (!rime_api || !config)
    return false;
  const int BUF_SIZE = 255;
  char buffer[BUF_SIZE + 1] = {0};
  std::string color_mark = "style/color_scheme";
  // color scheme
  if (rime_api->config_get_string(config, color_mark.c_str(), buffer,
                                  BUF_SIZE) ||
      !color.empty()) {
    std::string prefix("preset_color_schemes/");
    prefix += (color.empty()) ? buffer : color;
    // define color format, default abgr if not set
    ColorFormat fmt = COLOR_ABGR;
    static constexpr Array<ColorFormat, 3> _colorFmt = {
        {{"argb", COLOR_ARGB}, {"rgba", COLOR_RGBA}, {"abgr", COLOR_ABGR}}};
    _RimeParseStringOptWithFallback(config, (prefix + "/color_format").c_str(),
                                    fmt, _colorFmt, COLOR_ABGR);
#define COLOR(key, value, fallback) \
  _RimeGetColor(config, (prefix + "/" + key), value, fmt, fallback)
    COLOR("back_color", style.back_color, 0xffffffff);
    COLOR("shadow_color", style.shadow_color, 0);
    COLOR("prevpage_color", style.prevpage_color, 0);
    COLOR("nextpage_color", style.nextpage_color, 0);
    COLOR("text_color", style.text_color, 0xff000000);
    COLOR("candidate_text_color", style.candidate_text_color, style.text_color);
    COLOR("candidate_back_color", style.candidate_back_color, 0);
    COLOR("border_color", style.border_color, style.text_color);
    COLOR("hilited_text_color", style.hilited_text_color, style.text_color);
    COLOR("hilited_back_color", style.hilited_back_color, style.back_color);
    COLOR("hilited_candidate_text_color", style.hilited_candidate_text_color,
          style.hilited_text_color);
    COLOR("hilited_candidate_back_color", style.hilited_candidate_back_color,
          style.hilited_back_color);
    COLOR("hilited_candidate_shadow_color",
          style.hilited_candidate_shadow_color, 0);
    COLOR("hilited_shadow_color", style.hilited_shadow_color, 0);
    COLOR("candidate_shadow_color", style.candidate_shadow_color, 0);
    COLOR("candidate_border_color", style.candidate_border_color, 0);
    COLOR("hilited_candidate_border_color",
          style.hilited_candidate_border_color, 0);
    COLOR("label_color", style.label_text_color,
          blend_colors(style.candidate_text_color, style.candidate_back_color));
    COLOR("hilited_label_color", style.hilited_label_text_color,
          blend_colors(style.hilited_candidate_text_color,
                       style.hilited_candidate_back_color));
    COLOR("comment_text_color", style.comment_text_color,
          style.label_text_color);
    COLOR("hilited_comment_text_color", style.hilited_comment_text_color,
          style.hilited_label_text_color);
    COLOR("hilited_mark_color", style.hilited_mark_color, 0);
#undef COLOR

    // 多彩候选：candidate_color_1..8，按出现顺序收进调色板。
    // 不写就保持空，绘制时退回 candidate_text_color（老皮肤行为不变）。
    style.candidate_palette.clear();
    for (int i = 1; i <= 8; ++i) {
      const std::string key =
          prefix + "/candidate_color_" + std::to_string(i);
      int c = 0;
      if (_RimeGetColor(config, key.c_str(), c, fmt, 0) && c != 0)
        style.candidate_palette.push_back(c);
    }

    // 也接受 style/candidate_color_N：它不跟着 preset_color_schemes 走。
    //
    // 为什么需要这一份：用户一旦打开小狼毫自带的「外观设置」并保存，那个界面
    // 会把 style/color_scheme 重写成它自己列表里的方案，我们自定义的方案就
    // 不再是当前方案了 —— 挂在方案下的 candidate_color_* 随之失效，候选又变
    // 回单一颜色。写在 style/ 下面就不会被换方案带走。
    std::vector<int> style_palette;
    for (int i = 1; i <= 8; ++i) {
      const std::string key =
          "style/candidate_color_" + std::to_string(i);
      int c = 0;
      if (_RimeGetColor(config, key.c_str(), c, fmt, 0) && c != 0)
        style_palette.push_back(c);
    }
    if (!style_palette.empty())
      style.candidate_palette.swap(style_palette);
    return true;
  }
  return false;
}
static void _LoadAppOptions(RimeConfig* config,
                            AppOptionsByAppName& app_options) {
  app_options.clear();
  ForEachRimeMap(
      config, "app_options", [&](const char* app_key, const char* app_path) {
        AppOptions& options(app_options[app_key]);
        ForEachRimeMap(
            config, app_path, [&](const char* opt_key, const char* opt_path) {
              Bool value = False;
              if (rime_api->config_get_bool(config, opt_path, &value)) {
                options[opt_key] = !!value;
              }
            });
      });
}

void RimeWithWeaselHandler::_GetStatus(Status& stat,
                                       WeaselSessionId ipc_id,
                                       Context& ctx) {
  SessionStatus& session_status = get_session_status(ipc_id);
  RimeSessionId session_id = session_status.session_id;
  RIME_STRUCT(RimeStatus, status);
  if (rime_api->get_status(session_id, &status)) {
    // 2026-11-24（Ctrl+空格 第三层，也是最可能的一层）：
    // 把引擎的实时状态**写回会话缓存**。
    //
    // 原来这里只把结果拷进 `stat`（给 m_ui / 候选窗用），
    // `session_status.status` 自构造函数里的 RIME_STRUCT 初始化后**从未更新**。
    // 而 TSF 的 `GetResponseData` 读的正是 `m_session_status_map[ipc].status` ——
    // 于是无论引擎怎么切，TSF 拿到的 `is_ascii_mode` 永远是 0，
    // 「Ctrl+空格 切回中文」的判定永远错。前两版都在改 TSF 侧（超时档、
    // 同步拉取、focus 探针）却没效果，因为数据源本身就是坏的。
    session_status.status = status;
    std::string schema_id = "";
    if (status.schema_id)
      schema_id = status.schema_id;
    stat.schema_name = u8tow(status.schema_name);
    stat.schema_id = u8tow(status.schema_id);
    stat.ascii_mode = !!status.is_ascii_mode;
    // 2026-11-26：`\` 大写数字期间强制 composing。
    //
    // 数字**不进 Rime**（否则会被当选字键截断），Rime 那边 is_composing 永远是
    // false，而候选窗只在 composing 时显示 —— 实测表现就是「`\` 不上屏、
    // 也没有候选框」。这里把状态抬起来，让候选窗正常出。
    stat.composing = m_showing_num || !!status.is_composing;
    stat.disabled = !!status.is_disabled;
    stat.full_shape = !!status.is_full_shape;
    if (schema_id != m_last_schema_id) {
      session_status.__synced = false;
      m_last_schema_id = schema_id;
      if (schema_id != ".default") {  // don't load for schema select menu
        bool inline_preedit = session_status.style.inline_preedit;
        _LoadSchemaSpecificSettings(ipc_id, schema_id);
        _LoadAppInlinePreeditSet(ipc_id, true);
        if (session_status.style.inline_preedit != inline_preedit)
          // in case of inline_preedit set in schema
          _UpdateInlinePreeditStatus(ipc_id);
        // 2026-11-23：先更新 m_ui 的 style，再刷新托盘。
        // 原来顺序反了 —— RequestRefresh() 里的 WeaselTrayIconState::From
        // 读的是 m_ui.style()，此时还是上一个方案的值，导致托盘图标永远
        // 慢一个方案（用户报「切方案图标没变化」）。
        m_ui->style() = session_status.style;
        // refresh icon after schema changed
        _RefreshTrayIcon(session_id, _UpdateUICallback);
        if (m_show_notifications.find("schema") != m_show_notifications.end() &&
            m_show_notifications_time > 0) {
          ctx.aux.str = stat.schema_name;
          m_ui->Update(ctx, stat);
          m_ui->ShowWithTimeout(m_show_notifications_time);
        }
      }
    }
    rime_api->free_status(&status);
  }
}

void RimeWithWeaselHandler::_GetContext(Context& weasel_context,
                                        RimeSessionId session_id) {
  RIME_STRUCT(RimeContext, ctx);
  if (rime_api->get_context(session_id, &ctx)) {
    if (ctx.composition.length > 0) {
      weasel_context.preedit.str = u8tow(ctx.composition.preedit);
      if (ctx.composition.sel_start < ctx.composition.sel_end) {
        TextAttribute attr;
        attr.type = HIGHLIGHTED;
        attr.range.start =
            utf8towcslen(ctx.composition.preedit, ctx.composition.sel_start);
        attr.range.end =
            utf8towcslen(ctx.composition.preedit, ctx.composition.sel_end);

        weasel_context.preedit.attributes.push_back(attr);
      }
    }
    {
      // 同上：无条件组装，否则 `~` 的 0 候选场景拿不到兜底结果。
      CandidateInfo& cinfo(weasel_context.cinfo);
      _GetCandidateInfo(cinfo, ctx, session_id);
    }
    rime_api->free_context(&ctx);
  }
}

void RimeWithWeaselHandler::_UpdateInlinePreeditStatus(WeaselSessionId ipc_id) {
  if (!m_ui)
    return;
  SessionStatus& session_status = get_session_status(ipc_id);
  RimeSessionId session_id = session_status.session_id;
  // set inline_preedit option
  bool inline_preedit = session_status.style.inline_preedit;
  rime_api->set_option(session_id, "inline_preedit", Bool(inline_preedit));
  // show soft cursor on weasel panel but not inline
  rime_api->set_option(session_id, "soft_cursor", Bool(!inline_preedit));
}
