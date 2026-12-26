#include "stdafx.h"
#include <WeaselCoreLink.h>

#include "WeaselTSF.h"
#include "CandidateList.h"
#include <KeyEvent.h>
#include <math.h>
#include <cstdio>
#include <fstream>
#include <algorithm>
#include <unordered_map>
#include <vector>
#include <shlobj.h>

using namespace std;
using namespace weasel;

// 2026-11-17 自包含 UI 层诊断（写 %TEMP%\weasel_ts_diag.log），
// 用于定位「首键候选不显示」到底卡在 _pbShow / 窗口句柄 / 候选数 哪一环。
// 与 KeyEventSink.cpp 的 TsDiag 同一套改造（2026-11-19）：句柄常驻 +
// 连续重复行丢弃 + 每行加时间戳，避免每次 UI 更新都 open/close 一次文件。
// 2026-11-23（A5 补漏）：与 KeyEventSink.cpp 的 TsDiagOn 同款开关。
// 之前只关了 KeyEventSink 那一份，本文件的 TsDiagUI 仍在无条件写盘，
// 所以 weasel_ts_diag.log 在装完新版后还在涨（4.4MB）。两个翻译单元各自
// static 一份，会各读一次环境变量，无害。
static bool TsDiagOn() {
  static const bool on = [] {
    wchar_t buf[8] = {0};
    const DWORD n = ::GetEnvironmentVariableW(L"WEASEL_TS_DIAG", buf, 8);
    // 值 "0" 也算关闭（存在即开容易误伤）。
    return n > 0 && !(n == 1 && buf[0] == L'0');
  }();
  return on;
}

static void TsDiagUI(const wchar_t* line) {
  if (!TsDiagOn())
    return;
  static HANDLE s_h = INVALID_HANDLE_VALUE;
  static bool s_open_tried = false;
  if (!s_open_tried) {
    s_open_tried = true;
    wchar_t dir[MAX_PATH] = {0};
    DWORD n = ::GetTempPathW(MAX_PATH, dir);
    if (n && n < MAX_PATH) {
      std::wstring path(dir);
      path += L"weasel_ts_diag.log";
      s_h = ::CreateFileW(
          path.c_str(), FILE_APPEND_DATA,
          FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, NULL,
          OPEN_ALWAYS, FILE_ATTRIBUTE_NORMAL, NULL);
    }
  }
  if (s_h == INVALID_HANDLE_VALUE)
    return;

  static wchar_t s_last[448] = {0};
  if (wcscmp(s_last, line) == 0)
    return;
  wcsncpy_s(s_last, _countof(s_last), line, _TRUNCATE);

  SYSTEMTIME st;
  ::GetLocalTime(&st);
  wchar_t full[512];
  swprintf_s(full, L"[%02u:%02u:%02u.%03u] %s", st.wHour, st.wMinute,
             st.wSecond, st.wMilliseconds, line);

  char buf[768];
  int len = ::WideCharToMultiByte(CP_UTF8, 0, full, -1, buf, sizeof(buf), NULL, NULL);
  if (len > 1) {
    DWORD w = 0;
    ::WriteFile(s_h, buf, len - 1, &w, NULL);
    ::WriteFile(s_h, "\r\n", 2, &w, NULL);
  }
}

CCandidateList::CCandidateList(com_ptr<WeaselTSF> pTextService)
    : _ui(make_unique<UI>()), _tsf(pTextService), _pbShow(TRUE) {
  _cRef = 1;
}

CCandidateList::~CCandidateList() {}

STDMETHODIMP CCandidateList::QueryInterface(REFIID riid, void** ppvObj) {
  if (ppvObj == nullptr) {
    return E_INVALIDARG;
  }

  *ppvObj = nullptr;

  if (IsEqualIID(riid, IID_ITfUIElement) ||
      IsEqualIID(riid, IID_ITfCandidateListUIElement) ||
      IsEqualIID(riid, IID_ITfCandidateListUIElementBehavior)) {
    *ppvObj = (ITfCandidateListUIElementBehavior*)this;
  } else if (IsEqualIID(riid, IID_IUnknown) ||
             IsEqualIID(riid,
                        __uuidof(ITfIntegratableCandidateListUIElement))) {
    *ppvObj = (ITfIntegratableCandidateListUIElement*)this;
  }

  if (*ppvObj) {
    AddRef();
    return S_OK;
  }

  return E_NOINTERFACE;
}

STDMETHODIMP_(ULONG) CCandidateList::AddRef(void) {
  return ++_cRef;
}

STDMETHODIMP_(ULONG) CCandidateList::Release(void) {
  LONG cr = --_cRef;

  assert(_cRef >= 0);

  if (_cRef == 0) {
    delete this;
  }

  return cr;
}

STDMETHODIMP CCandidateList::GetDescription(BSTR* pbstr) {
  static auto str = SysAllocString(L"Candidate List");
  if (pbstr) {
    *pbstr = str;
  }
  return S_OK;
}

STDMETHODIMP CCandidateList::GetGUID(GUID* pguid) {
  /// 36c3c795-7159-45aa-ab12-30229a51dbd3
  *pguid = {0x36c3c795,
            0x7159,
            0x45aa,
            {0xab, 0x12, 0x30, 0x22, 0x9a, 0x51, 0xdb, 0xd3}};
  return S_OK;
}

STDMETHODIMP CCandidateList::Show(BOOL showCandidateWindow) {
  if (showCandidateWindow)
    _ui->Show();
  else
    _ui->Hide();
  return S_OK;
}

STDMETHODIMP CCandidateList::IsShown(BOOL* pIsShow) {
  *pIsShow = _ui->IsShown();
  return S_OK;
}

STDMETHODIMP CCandidateList::GetUpdatedFlags(DWORD* pdwFlags) {
  if (!pdwFlags)
    return E_INVALIDARG;

  *pdwFlags = TF_CLUIE_DOCUMENTMGR | TF_CLUIE_COUNT | TF_CLUIE_SELECTION |
              TF_CLUIE_STRING | TF_CLUIE_CURRENTPAGE;
  return S_OK;
}

STDMETHODIMP CCandidateList::GetDocumentMgr(ITfDocumentMgr** ppdim) {
  *ppdim = nullptr;
  auto pThreadMgr = _tsf->_GetThreadMgr();
  if (pThreadMgr == nullptr) {
    return E_FAIL;
  }
  if (FAILED(pThreadMgr->GetFocus(ppdim)) || (*ppdim == nullptr)) {
    return E_FAIL;
  }
  return S_OK;
}

STDMETHODIMP CCandidateList::GetCount(UINT* pCandidateCount) {
  *pCandidateCount = static_cast<UINT>(_ui->ctx().cinfo.candies.size());
  return S_OK;
}

STDMETHODIMP CCandidateList::GetSelection(UINT* pSelectedCandidateIndex) {
  *pSelectedCandidateIndex = _ui->ctx().cinfo.highlighted;
  return S_OK;
}

STDMETHODIMP CCandidateList::GetString(UINT uIndex, BSTR* pbstr) {
  *pbstr = nullptr;
  auto& cinfo = _ui->ctx().cinfo;
  if (uIndex >= cinfo.candies.size())
    return E_INVALIDARG;

  auto& str = cinfo.candies[uIndex].str;
  *pbstr = SysAllocStringLen(str.c_str(), static_cast<UINT>(str.size()) + 1);

  return S_OK;
}

STDMETHODIMP CCandidateList::GetPageIndex(UINT* pIndex,
                                          UINT uSize,
                                          UINT* puPageCnt) {
  if (!puPageCnt)
    return E_INVALIDARG;
  *puPageCnt = 1;
  if (pIndex) {
    if (uSize < *puPageCnt) {
      return E_INVALIDARG;
    }
    *pIndex = 0;
  }
  return S_OK;
}

STDMETHODIMP CCandidateList::SetPageIndex(UINT* pIndex, UINT uPageCnt) {
  if (!pIndex)
    return E_INVALIDARG;
  return S_OK;
}

STDMETHODIMP CCandidateList::GetCurrentPage(UINT* puPage) {
  *puPage = 0;
  return S_OK;
}

STDMETHODIMP CCandidateList::SetSelection(UINT nIndex) {
  _ui->ctx().cinfo.highlighted = nIndex;
  return S_OK;
}

STDMETHODIMP CCandidateList::Finalize(void) {
  Destroy();
  return S_OK;
}

STDMETHODIMP CCandidateList::Abort(void) {
  _tsf->_AbortComposition(true);
  Destroy();
  return S_OK;
}

STDMETHODIMP CCandidateList::SetIntegrationStyle(GUID guidIntegrationStyle) {
  return S_OK;
}

STDMETHODIMP CCandidateList::GetSelectionStyle(
    TfIntegratableCandidateListSelectionStyle* ptfSelectionStyle) {
  *ptfSelectionStyle = _selectionStyle;
  return S_OK;
}

STDMETHODIMP CCandidateList::OnKeyDown(WPARAM wParam,
                                       LPARAM lParam,
                                       BOOL* pIsEaten) {
  *pIsEaten = TRUE;
  return S_OK;
}

STDMETHODIMP CCandidateList::ShowCandidateNumbers(BOOL* pIsShow) {
  *pIsShow = TRUE;
  return S_OK;
}

STDMETHODIMP CCandidateList::FinalizeExactCompositionString() {
  _tsf->_AbortComposition(false);
  return E_NOTIMPL;
}

void CCandidateList::_UpdateOwner() {
  // 2026-11-17 修复「WorkBuddy 里候选窗完全不出现」（实机定位）：
  // _GetActiveWnd() 在 Chromium 里并不总是返回宿主顶层窗口 —— 实测返回值
  // 上溯 GA_ROOT 后是 WeaselIPCWindow_1.0（WeaselServer 自己的隐藏 IPC 窗）。
  // 把候选窗 owner 设成自己进程的隐藏窗，Chromium 的合成器就不绘制它：
  // 日志 nCand=3、IsWindowVisible=1、尺寸正常，屏幕却一个像素都没有。
  // 记事本恰好返回真宿主窗口，所以只有 Chromium 类宿主复现。
  HWND hwnd = _ui ? _ui->hwnd() : nullptr;
  if (!hwnd || !::IsWindow(hwnd))
    return;

  const DWORD selfPid = ::GetCurrentProcessId();
  // 判定逻辑已迁到 Rust（`weasel_core/src/window.rs`）：四条判据 + 返回码，
  // 便于日志定位。Rust 不可用时（返回 -1）回落本地实现。
  auto HostWindowOKImpl = [&](HWND h, int loose) -> bool {
    int r = weasel_core_link::HostWindowOk(reinterpret_cast<long long>(h),
                                           reinterpret_cast<long long>(hwnd),
                                           selfPid, loose);
    if (r >= 0)
      return r == 0;
    // —— 以下为回落路径（Rust 不可用）——
    if (!h || !::IsWindow(h) || h == hwnd)
      return false;
    if (!loose && !::IsWindowVisible(h))
      return false;
    // 2026-11-18 修正：**不能**因为「同进程」拒绝。TSF 前端 DLL 是注入宿主的，
    // 宿主的真实窗口必然与本进程同 PID —— 早期这条判据把 WorkBuddy 的
    // Chrome_WidgetWin_1 也挡掉了（日志：pid=2312 self=2312），owner 从未设成功。
    // 真正该排的是「隐藏」（已由 IsWindowVisible 覆盖）和「非顶层」。
    if (::GetAncestor(h, GA_ROOT) != h)
      return false;
    wchar_t cls[64] = {0};
    ::GetClassNameW(h, cls, 64);
    if (wcsstr(cls, L"Weasel"))
      return false;
    return true;
  };
  auto HostWindowOK = [&](HWND h) -> bool { return HostWindowOKImpl(h, 0); };

  // 2026-11-18：WorkBuddy 里 0 条 OWNER 日志说明这段每次都提前返回了 ——
  // owner 从未设置成功。加上逐分支诊断，把每个候选窗口的类名/PID/可见性都打出来，
  // 同时加一条兜底：实在找不到「干净」的宿主窗口时，退而求其次用前台窗口的顶层
  // 根窗口（哪怕它看起来不可见），并让候选窗置顶 —— 总比完全没有像素好。
  // 2026-11-19：诊断日志必须节流。
  //
  // 上一版这里无条件写文件，而 _UpdateOwner 每次按键都会被调用、每次打 3 条 ——
  // 等于每次按键做 3 次 fopen/fwrite/fclose，打字明显发涩，日志也涨到 1.5MB。
  // 现在只在前 12 次记录（足够看清开机时的窗口状态），之后完全静默。
  // 2026-11-21 收回预算：定位已完成（15:47 日志确证 Chromium 里 owner 设对了、
  // 窗口却停在 1x1），不再需要每键 3 条。预算 400 时每次按键做 3 次同步
  // fopen/fwrite/fclose，实测 KEY -> UI-UPD 被拖到 100~315ms，是「候选太慢」
  // 的直接来源之一。恢复成前 12 条（足够看开机时的窗口状态）。
  static int s_owner_diag_budget = 12;
  auto DiagOwner = [&](const wchar_t* stage, HWND h) {
    if (s_owner_diag_budget <= 0)
      return;
    --s_owner_diag_budget;
    wchar_t cls[64] = {0};
    DWORD pid = 0;
    if (h) {
      ::GetClassNameW(h, cls, 64);
      ::GetWindowThreadProcessId(h, &pid);
    }
    wchar_t dbg[256];
    swprintf_s(dbg, L"[OWNER-DIAG] %s hwnd=0x%p cls=%s pid=%lu self=%lu vis=%d",
               stage, (void*)h, cls, pid, selfPid,
               h ? (::IsWindowVisible(h) ? 1 : 0) : -1);
    TsDiagUI(dbg);
  };

  HWND owner = _GetActiveWnd();
  DiagOwner(L"active", owner);
  if (owner) {
    HWND root = ::GetAncestor(owner, GA_ROOT);
    if (root) {
      DiagOwner(L"active-root", root);
      owner = root;
    }
  }
  if (!HostWindowOK(owner)) {
    owner = ::GetForegroundWindow();
    DiagOwner(L"foreground", owner);
  }
  if (owner) {
    HWND root = ::GetAncestor(owner, GA_ROOT);
    if (HostWindowOK(root)) {
      DiagOwner(L"foreground-root", root);
      owner = root;
    }
  }

  bool host_ok = HostWindowOK(owner);
  if (!host_ok) {
    // 兜底：前台窗口的顶层根窗口，即使 IsWindowVisible 为假也接受
    // （Chromium 的顶层窗口在某些时序下会被判为不可见）。
    HWND fg = ::GetForegroundWindow();
    HWND root = fg ? ::GetAncestor(fg, GA_ROOT) : nullptr;
    if (root && root != hwnd) {
      wchar_t cls[64] = {0};
      ::GetClassNameW(root, cls, 64);
      // 2026-11-20 修「WorkBuddy 里候选窗还是不出现」：
      // 这里原来还要求 `pid != selfPid`，但 TSF 前端 DLL 是**注入宿主**的，
      // 宿主的真实窗口必然与本进程同 PID —— 这条判据把 Chromium 类宿主
      // （WorkBuddy / 微信 / Electron）的候选窗全挡掉了。
      // `HostWindowOK` 在 11-18 就删掉了同进程判据，这里漏改，导致兜底形同虚设。
      // 真正该排的只有「类名含 Weasel」和「自己」。
      if (root != hwnd && !wcsstr(cls, L"Weasel")) {
        DiagOwner(L"fallback-root", root);
        owner = root;
        host_ok = true;
      }
    }
  }
  if (!host_ok) {
    DiagOwner(L"FAILED-keep-old", owner);
    // 2026-11-20（第三次尝试，前两次编译失败）：判定不出宿主窗口时，
    // 不要 `return` 保持旧 owner —— Chromium 不合成「别人家的 owner 窗」，
    // 表现为 nCand 有值、hwnd 有效、屏幕上没像素（用户侧就是「打不了字」）。
    // 改成：清掉 owner + 自己置顶。独立 topmost 分层窗 Chromium 照常显示。
    //
    // 注意：`RedrawWindow()` 是 WeaselPanel 的成员，这里不能直接调（上次就是这里
    // 编译不过）；用 Win32 的 InvalidateRect 就够了。
    ::SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, 0);
    ::SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0,
                   SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOREDRAW);
    // 2026-11-20：`TRUE` 会擦背景 → 分层窗每擦一次就是一闪（用户报「窗口有点闪」）。
    // 分层窗的像素完全由 UpdateLayeredWindow 提交，这里只标脏、不擦底。
    ::InvalidateRect(hwnd, nullptr, FALSE);
    return;
  }
  if (::GetWindow(hwnd, GW_OWNER) == owner) {
    // 2026-11-18 修「有点闪」：owner 没变就**什么都不做**。
    // 上一版在这里补了一次 SetWindowPos(HWND_TOPMOST)，而 _UpdateOwner 每次
    // 按键都会被调用 —— 等于每次按键都重绘一遍分层窗，肉眼就是"闪一下"。
    // （而且那次调用漏了 SWP_NOREDRAW。）置顶只在 owner 真正变化时做一次就够。
    return;
  }

  wchar_t cls[64] = {0};
  ::GetClassNameW(owner, cls, 64);
  wchar_t dbg[192];
  swprintf_s(dbg, L"[OWNER] hwnd=0x%p -> 0x%p cls=%s", (void*)hwnd,
             (void*)owner, cls);
  TsDiagUI(dbg);
  ::SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, reinterpret_cast<LONG_PTR>(owner));
  // owner 变了才置顶一次。必须带 SWP_NOREDRAW：分层窗的像素由
  // UpdateLayeredWindow 提交，这里若触发重绘会和随后的正式绘制叠成两帧 → 闪。
  ::SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0,
                 SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOREDRAW);
}

// ===========================================================================
// 加词对话框（2026-11-17 架构改造）
//
// 以前这个框在服务端进程（WeaselServer.exe）里弹，两个死结：
//   1) 服务端 RunDialog 用 future.wait_for(10min) 同步阻塞了处理按键的线程。
//      用户在框里打中文时，按键要经 前端→IPC→服务端 才能变成汉字，而服务端
//      正卡着等弹窗返回 —— 中文永远打不进去（死锁，不是输入法坏）；
//   2) 就算出字，候选窗和上屏也发生在宿主应用侧，落不进弹窗的编辑框。
// 现在改到宿主进程里弹（宿主是正常 TSF 应用，输入法天然可用），服务端只把
// 默认值随 ctx.addword 带过来，用户确认后回传 WEASEL_IPC_ADD_WORD_COMMIT。
// ===========================================================================
namespace {

// ---------------------------------------------------------------------------
// 本地五笔码表 + 算码（2026-11-17）
//
// 原本想通过 IPC 让服务端算码，但加词弹窗是在 UpdateUI（解析服务端响应）的
// 调用栈里弹的，此时再发同步 IPC 会重入管道，消息根本发不出去 —— 表现就是
// 「编码一直不自动生成」。前端本来就能读到同一份字根表，直接在本地算。
//
// 数据源：98单字.txt（UTF-16LE，格式「字<TAB>全码」），依次找
//   %APPDATA%\Rime\98单字.txt
//   %APPDATA%\Rime\dicts\98单字.txt
//   <安装目录>\data\98单字.txt
// ---------------------------------------------------------------------------
const std::unordered_map<wchar_t, std::wstring>& LocalWubiTable() {
  static std::unordered_map<wchar_t, std::wstring> table;
  static bool loaded = false;
  if (loaded)
    return table;

  std::vector<std::wstring> paths;
  wchar_t appdata[MAX_PATH] = {0};
  if (::SHGetFolderPathW(nullptr, CSIDL_APPDATA, nullptr, 0, appdata) == S_OK) {
    paths.push_back(std::wstring(appdata) + L"\\Rime\\98单字.txt");
    paths.push_back(std::wstring(appdata) + L"\\Rime\\dicts\\98单字.txt");
  }
  // 本 DLL 就在安装根目录，data\ 与它同级
  HMODULE self_mod = nullptr;
  if (::GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
                               GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                           reinterpret_cast<LPCWSTR>(&LocalWubiTable),
                           &self_mod)) {
    wchar_t dll[MAX_PATH] = {0};
    if (::GetModuleFileNameW(self_mod, dll, MAX_PATH)) {
      std::wstring dir(dll);
      const size_t slash = dir.find_last_of(L'\\');
      if (slash != std::wstring::npos) {
        dir = dir.substr(0, slash);
        paths.push_back(dir + L"\\data\\98单字.txt");
      }
    }
  }

  for (const std::wstring& p : paths) {
    FILE* f = nullptr;
    if (_wfopen_s(&f, p.c_str(), L"rb") != 0 || !f)
      continue;
    std::string raw;
    char buf[8192];
    size_t n = 0;
    while ((n = fread(buf, 1, sizeof(buf), f)) > 0)
      raw.append(buf, n);
    fclose(f);
    if (raw.size() < 6)
      continue;

    const size_t start = (static_cast<unsigned char>(raw[0]) == 0xFF &&
                          static_cast<unsigned char>(raw[1]) == 0xFE)
                             ? 2
                             : 0;
    std::wstring w;
    w.reserve((raw.size() - start) / 2);
    for (size_t i = start; i + 1 < raw.size(); i += 2)
      w.push_back(static_cast<wchar_t>(
          static_cast<unsigned char>(raw[i]) |
          (static_cast<unsigned char>(raw[i + 1]) << 8)));

    size_t pos = 0;
    while (pos < w.size()) {
      size_t nl = w.find(L'\n', pos);
      std::wstring line =
          (nl == std::wstring::npos) ? w.substr(pos) : w.substr(pos, nl - pos);
      pos = (nl == std::wstring::npos) ? w.size() : nl + 1;
      while (!line.empty() && (line.back() == L'\r' || line.back() == L' '))
        line.pop_back();
      const size_t tab = line.find(L'\t');
      if (tab == std::wstring::npos || tab == 0)
        continue;
      if (line.size() - tab < 2)
        continue;
      const wchar_t ch = line[0];
      if (ch == L'#' || ch == L' ')
        continue;
      std::wstring code = line.substr(tab + 1);
      while (!code.empty() && code.back() == L' ')
        code.pop_back();
      if (!code.empty())
        table[ch] = code;
    }
    if (!table.empty())
      break;
  }
  // 只有真读到内容才标记已加载 —— 失败时下次会重试（新装/刚部署时表可能还没就位）。
  if (!table.empty())
    loaded = true;
  return table;
}

std::wstring LocalWubiCode(const std::wstring& word) {
  if (word.empty())
    return std::wstring();
  const auto& table = LocalWubiTable();
  if (table.empty())
    return std::wstring();
  auto code_of = [&](wchar_t ch) -> std::wstring {
    auto it = table.find(ch);
    return it == table.end() ? std::wstring() : it->second;
  };
  const size_t n = word.size();
  if (n == 1) {
    const std::wstring c = code_of(word[0]);
    return c.empty() ? c : c.substr(0, (std::min)(c.size(), size_t(4)));
  }
  if (n == 2) {
    const std::wstring a = code_of(word[0]), b = code_of(word[1]);
    if (a.size() < 2 || b.size() < 2)
      return std::wstring();
    return a.substr(0, 2) + b.substr(0, 2);
  }
  if (n == 3) {
    const std::wstring a = code_of(word[0]), b = code_of(word[1]),
                      c = code_of(word[2]);
    if (a.empty() || b.empty() || c.size() < 2)
      return std::wstring();
    return a.substr(0, 1) + b.substr(0, 1) + c.substr(0, 2);
  }
  const std::wstring a = code_of(word[0]), b = code_of(word[1]),
                    c = code_of(word[2]), d = code_of(word[n - 1]);
  if (a.empty() || b.empty() || c.empty() || d.empty())
    return std::wstring();
  return a.substr(0, 1) + b.substr(0, 1) + c.substr(0, 1) + d.substr(0, 1);
}

struct AddWordCtx {
  WeaselTSF* tsf = nullptr;
  bool code_auto = true;   // 编码框内容是否由本程序自动生成
  bool filling = false;    // 正在回填编码，避免把自己的改动当成用户手改
  HWND e_word = nullptr;
  HWND e_code = nullptr;
  HWND e_weight = nullptr;
  bool done = false;
  bool ok = false;
  std::wstring word;
  std::wstring code;
  std::wstring weight;
};

LRESULT CALLBACK AddWordDlgProc(HWND h, UINT m, WPARAM wp, LPARAM lp) {
  AddWordCtx* c = reinterpret_cast<AddWordCtx*>(
      ::GetWindowLongPtrW(h, GWLP_USERDATA));
  switch (m) {
    case WM_CREATE: {
      auto* cs = reinterpret_cast<CREATESTRUCTW*>(lp);
      c = reinterpret_cast<AddWordCtx*>(cs->lpCreateParams);
      ::SetWindowLongPtrW(h, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(c));
      HINSTANCE inst = ::GetModuleHandleW(nullptr);
      HFONT f = static_cast<HFONT>(::GetStockObject(DEFAULT_GUI_FONT));
      const int L = 16;
      const int LW = 58;
      const int EH = 26;
      const int CW = 452;
      const wchar_t* labels[3] = {L"词条：", L"编码：", L"权重："};
      HWND* edits[3] = {&c->e_word, &c->e_code, &c->e_weight};
      const int ids[3] = {101, 102, 103};
      for (int i = 0; i < 3; ++i) {
        const int y = 16 + i * 36;
        ::CreateWindowW(L"STATIC", labels[i], WS_CHILD | WS_VISIBLE, L, y + 5,
                        LW, 20, h, nullptr, inst, nullptr);
        HWND e = ::CreateWindowExW(
            WS_EX_CLIENTEDGE, L"EDIT", L"",
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL, L + LW, y,
            CW - L * 2 - LW, EH, h,
            reinterpret_cast<HMENU>(static_cast<INT_PTR>(ids[i])), inst,
            nullptr);
        ::SendMessageW(e, WM_SETFONT, reinterpret_cast<WPARAM>(f), TRUE);
        *edits[i] = e;
      }
      // 初始化填值期间必须挡住 EN_CHANGE —— 否则填编码框那一下会被当成
      // 「用户手改过编码」，把 code_auto 关掉，之后改词条就再也不自动算码了。
      c->filling = true;
      ::SetWindowTextW(c->e_word, c->word.c_str());
      ::SetWindowTextW(c->e_code, c->code.c_str());
      ::SetWindowTextW(c->e_weight, c->weight.c_str());
      c->filling = false;

      HWND ok = ::CreateWindowW(
          L"BUTTON", L"确定",
          WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON, CW - L - 190,
          130, 88, 30, h, reinterpret_cast<HMENU>(static_cast<INT_PTR>(1)),
          inst, nullptr);
      HWND no = ::CreateWindowW(
          L"BUTTON", L"取消", WS_CHILD | WS_VISIBLE | WS_TABSTOP, CW - L - 94,
          130, 88, 30, h, reinterpret_cast<HMENU>(static_cast<INT_PTR>(2)),
          inst, nullptr);
      ::SendMessageW(ok, WM_SETFONT, reinterpret_cast<WPARAM>(f), TRUE);
      ::SendMessageW(no, WM_SETFONT, reinterpret_cast<WPARAM>(f), TRUE);

      ::SetFocus(c->e_word);
      // 预选预填的词条：用户直接敲键就覆盖，不必先删。
      ::SendMessageW(c->e_word, EM_SETSEL, 0, -1);
      return 0;
    }
    case WM_COMMAND: {
      if (!c)
        break;
      const int id = LOWORD(wp);
      const int ev = HIWORD(wp);
      // 2026-11-17：改词条 → 自动重算五笔编码（这是旧服务端弹窗里有、
      // 搬到前端后漏掉的那一步）。用户手改过编码就不再覆盖。
      if (id == 101 && ev == EN_CHANGE && c->code_auto && !c->filling &&
          c->tsf) {
        wchar_t wbuf[512] = {0};
        ::GetWindowTextW(c->e_word, wbuf, 511);
        if (wbuf[0]) {
          const std::wstring code = c->tsf->RequestWubiCode(wbuf);
          if (!code.empty()) {
            c->filling = true;
            ::SetWindowTextW(c->e_code, code.c_str());
            c->filling = false;
          }
        }
        return 0;
      }
      if (id == 102 && ev == EN_CHANGE && !c->filling)
        c->code_auto = false;  // 用户自己改了编码，往后不再自动覆盖
      if (id == 1) {
        wchar_t buf[1024] = {0};
        ::GetWindowTextW(c->e_word, buf, 1023);
        c->word = buf;
        ::GetWindowTextW(c->e_code, buf, 1023);
        c->code = buf;
        ::GetWindowTextW(c->e_weight, buf, 1023);
        c->weight = buf;
        c->ok = true;
        c->done = true;
        ::DestroyWindow(h);
        return 0;
      }
      if (id == 2) {
        c->ok = false;
        c->done = true;
        ::DestroyWindow(h);
        return 0;
      }
      break;
    }
    case WM_CLOSE:
      if (c) {
        c->ok = false;
        c->done = true;
      }
      ::DestroyWindow(h);
      return 0;
    case WM_DESTROY:
      ::PostQuitMessage(0);
      return 0;
    default:
      break;
  }
  return ::DefWindowProcW(h, m, wp, lp);
}

bool ShowAddWordDialog(WeaselTSF* tsf,
                       const weasel::AddWordReq& req,
                       std::wstring* out_word,
                       std::wstring* out_code,
                       int* out_weight) {
  static bool cls_ok = false;
  HINSTANCE inst = ::GetModuleHandleW(nullptr);
  if (!cls_ok) {
    WNDCLASSW wc{};
    wc.lpfnWndProc = AddWordDlgProc;
    wc.hInstance = inst;
    wc.hCursor = ::LoadCursorW(nullptr, IDC_ARROW);
    wc.hbrBackground =
        reinterpret_cast<HBRUSH>(static_cast<INT_PTR>(COLOR_BTNFACE + 1));
    wc.lpszClassName = L"WeaselAddWordDialog";
    ::RegisterClassW(&wc);
    cls_ok = true;
  }

  AddWordCtx ctx;
  ctx.tsf = tsf;
  ctx.word = req.word;
  ctx.code = req.code;
  ctx.weight = req.weight;

  const int CW = 452;
  RECT rc{0, 0, CW, 176};
  ::AdjustWindowRectEx(&rc, WS_CAPTION | WS_SYSMENU | WS_POPUP, FALSE,
                       WS_EX_DLGMODALFRAME | WS_EX_TOPMOST);
  const int w = rc.right - rc.left;
  const int hgt = rc.bottom - rc.top;
  const int sx = ::GetSystemMetrics(SM_CXSCREEN);
  const int sy = ::GetSystemMetrics(SM_CYSCREEN);

  HWND h = ::CreateWindowExW(
      WS_EX_DLGMODALFRAME | WS_EX_TOPMOST, L"WeaselAddWordDialog", L"新增候选",
      WS_POPUP | WS_CAPTION | WS_SYSMENU, (sx - w) / 2, (sy - hgt) / 3, w, hgt,
      nullptr, nullptr, inst, &ctx);
  if (!h)
    return false;

  ::ShowWindow(h, SW_SHOWNORMAL);
  ::SetForegroundWindow(h);

  MSG msg;
  while (!ctx.done && ::GetMessageW(&msg, nullptr, 0, 0)) {
    if (msg.message == WM_KEYDOWN && msg.wParam == VK_ESCAPE) {
      ctx.ok = false;
      ctx.done = true;
      break;
    }
    if (!::IsDialogMessageW(h, &msg)) {
      ::TranslateMessage(&msg);
      ::DispatchMessageW(&msg);
    }
  }
  if (::IsWindow(h))
    ::DestroyWindow(h);
  if (!ctx.ok)
    return false;
  if (out_word)
    *out_word = ctx.word;
  if (out_code)
    *out_code = ctx.code;
  if (out_weight) {
    const int v = _wtoi(ctx.weight.c_str());
    if (v > 0)
      *out_weight = v;
  }
  return true;
}

}  // namespace

void CCandidateList::UpdateUI(const Context& ctx, const Status& status) {
  if (_ui->style().inline_preedit) {
    _ui->style().client_caps |= weasel::INLINE_PREEDIT_CAPABLE;
  } else {
    _ui->style().client_caps &= ~weasel::INLINE_PREEDIT_CAPABLE;
  }

  /// In UWP, candidate window will only be shown
  /// if it is owned by active view window
  ///
  /// 2026-11-17 修复「Chromium 类应用（WorkBuddy/Edge）里候选窗不显示」：
  /// 记事本里同一份 DLL 正常，Chromium 里窗口 IsWindowVisible=1、尺寸正确
  /// 却完全没有像素 —— 因为宿主用自己的合成器，候选窗必须归属到**顶层**
  /// 前台窗口，否则不会被合成。原代码把这行注释掉了（只覆盖 UWP 场景）。
  /// _GetActiveWnd() 在 Chromium 常返回内部子窗口，故上溯 GA_ROOT。
  _UpdateOwner();
  _ui->Update(ctx, status);
  if (_uiStarted)
    _UpdateUIElement();

  // 2026-11-17 架构改造：加词请求。服务端只发一次（发出即清），
  // 这里在**宿主进程**弹窗 —— 宿主是正常 TSF 应用，中文输入法天然可用。
  // 用户确认后把词条/编码写临时文件并回传服务端写库。
  if (ctx.add_word.active) {
    static bool s_in_dialog = false;
    if (!s_in_dialog) {
      s_in_dialog = true;
      std::wstring w, c;
      int wt = _wtoi(ctx.add_word.weight.c_str());
      if (ShowAddWordDialog(_tsf, ctx.add_word, &w, &c, &wt))
        _tsf->AddWordCommit(w, c, wt);
      s_in_dialog = false;
    }
  }

  {
    // 2026-11-21 节流：UpdateUI 每次按键会被调 1~2 次，原来每次都同步写文件，
    // 与 OWNER-DIAG 叠加成「打字发涩」。只留前 20 条供定位，之后静默。
    static int s_ui_upd_budget = 2000;
    if (s_ui_upd_budget > 0 && TsDiagOn()) {
      --s_ui_upd_budget;
      wchar_t dbg[256];
      swprintf_s(dbg, L"[UI-UPD] composing=%d pbShow=%d started=%d hwnd=0x%p nCand=%d",
                 status.composing ? 1 : 0, _pbShow ? 1 : 0, _uiStarted ? 1 : 0,
                 (void*)_ui->hwnd(), (int)ctx.cinfo.candies.size());
      TsDiagUI(dbg);
    }
  }

  // 2026-11-27：数字模式（`\1234`）候选窗不显示，改成「有候选就显示」。
  //
  // 旧逻辑只认 `status.composing`。数字模式的候选由服务端自己产出
  // （`m_showing_num` + `_BuildNumCandidates`，不进 Rime 组合），
  // 如果那一帧 `composing` 没带到前端，`Show(FALSE)` 就会把刚生好的候选藏起来 ——
  // 表现正是「候选已生成（空格能上屏）但窗口空白」。
  // `ctx.cinfo.candies` 非空已经是更强的信号，不必再依赖 composing。
  if (status.composing || !ctx.cinfo.candies.empty())
    Show(_pbShow);
  else
    Show(FALSE);
}

void CCandidateList::UpdateStyle(const UIStyle& sty) {
  _ui->style() = sty;
}

void CCandidateList::UpdateInputPosition(RECT const& rc) {
  _ui->UpdateInputPosition(rc);
}

void CCandidateList::Destroy() {
  // EndUI();
  Show(FALSE);
  _DisposeUIWindow();
}

void CCandidateList::DestroyAll() {
  // EndUI();
  Show(FALSE);
  _DisposeUIWindowAll();
}
UIStyle& CCandidateList::style() {
  // return _ui->style();
  return _style;
}

HWND CCandidateList::_GetActiveWnd() {
  com_ptr<ITfDocumentMgr> pDocumentMgr;
  com_ptr<ITfContext> pContext;
  com_ptr<ITfContextView> pContextView;
  com_ptr<ITfThreadMgr> pThreadMgr = _tsf->_GetThreadMgr();

  HWND w = NULL;

  // Reset current context
  _pContextDocument = nullptr;

  if (pThreadMgr != nullptr && SUCCEEDED(pThreadMgr->GetFocus(&pDocumentMgr)) &&
      SUCCEEDED(pDocumentMgr->GetTop(&pContext)) &&
      SUCCEEDED(pContext->GetActiveView(&pContextView))) {
    // Set current context
    _pContextDocument = pContext;
    pContextView->GetWnd(&w);
  }

  if (w == NULL)
    w = ::GetFocus();
  return w;
}

HRESULT CCandidateList::_UpdateUIElement() {
  HRESULT hr = S_OK;

  com_ptr<ITfUIElementMgr> pUIElementMgr;
  com_ptr<ITfThreadMgr> pThreadMgr = _tsf->_GetThreadMgr();
  if (nullptr == pThreadMgr) {
    return S_OK;
  }
  hr = pThreadMgr->QueryInterface(IID_ITfUIElementMgr, (void**)&pUIElementMgr);

  if (hr == S_OK) {
    pUIElementMgr->UpdateUIElement(uiid);
  }

  return S_OK;
}

void CCandidateList::StartUI() {
  if (_uiStarted)
    return;

  com_ptr<ITfThreadMgr> pThreadMgr = _tsf->_GetThreadMgr();
  if (!pThreadMgr) {
    return;
  }

  com_ptr<ITfUIElementMgr> pUIElementMgr;
  auto hr = pThreadMgr->QueryInterface(&pUIElementMgr);
  if (FAILED(hr))
    return;

  if (pUIElementMgr == NULL) {
    return;
  }

  if (!_ui->uiCallback())
    _ui->SetUICallBack([this](size_t* const sel, size_t* const hov,
                              bool* const next, bool* const scroll_next) {
      _tsf->HandleUICallback(sel, hov, next, scroll_next);
    });
  if (FAILED(pUIElementMgr->BeginUIElement(this, &_pbShow, &uiid)))
    return;
  _uiStarted = true;
  if (TsDiagOn()) {
    wchar_t dbg[256];
    swprintf_s(dbg, L"[UI-START] pbShow=%d uiid=%u", _pbShow ? 1 : 0, uiid);
    TsDiagUI(dbg);
  }
  // pUIElementMgr->UpdateUIElement(uiid);
  if (_pbShow) {
    _ui->style() = _style;
    _MakeUIWindow();
    if (!_ui_warmed_up && _ui->hwnd() != nullptr) {
      // Warm up render resources before first visible paint in TSF path.
      _ui->Refresh();
      _ui->Hide();
      _ui_warmed_up = true;
    }
  }
}

void CCandidateList::EndUI() {
  if (!_uiStarted)
    return;

  com_ptr<ITfThreadMgr> pThreadMgr = _tsf->_GetThreadMgr();
  if (pThreadMgr) {
    com_ptr<ITfUIElementMgr> emgr;
    auto hr = pThreadMgr->QueryInterface(&emgr);
    if (FAILED(hr))
      return;
    if (emgr != NULL)
      emgr->EndUIElement(uiid);
  }
  _uiStarted = false;
  _DisposeUIWindow();
}

com_ptr<ITfContext> CCandidateList::GetContextDocument() {
  return _pContextDocument;
}

void CCandidateList::_DisposeUIWindow() {
  if (_ui == nullptr) {
    return;
  }

  _ui->Destroy();
}

void CCandidateList::_DisposeUIWindowAll() {
  if (_ui == nullptr) {
    return;
  }

  // call _ui->Destroy(true) to clean resources
  _ui->Destroy(true);
  _ui_warmed_up = false;
}

void CCandidateList::_MakeUIWindow() {
  HWND p = _GetActiveWnd();
  _ui->Create(p);
}

void WeaselTSF::_UpdateUI(const Context& ctx, const Status& status) {
  _cand->UpdateUI(ctx, status);
}

void WeaselTSF::_StartUI() {
  _cand->StartUI();
}

void WeaselTSF::_EndUI() {
  _cand->EndUI();
}

void WeaselTSF::_ShowUI() {
  _cand->Show(TRUE);
}

void WeaselTSF::_HideUI() {
  _cand->Show(FALSE);
}

com_ptr<ITfContext> WeaselTSF::_GetUIContextDocument() {
  return _cand->GetContextDocument();
}

void WeaselTSF::_DeleteCandidateList() {
  _cand->Destroy();
}

void WeaselTSF::_SelectCandidateOnCurrentPage(size_t index) {
  m_client.SelectCandidateOnCurrentPage(index);
  // simulate a VK_SELECT presskey to get data back and DoEditSession
  // the simulated keycode must be the one make TranslateKeycode Non-Zero return
  // fix me: are there any better ways?
  INPUT inputs[2];
  inputs[0].type = INPUT_KEYBOARD;
  inputs[0].ki = {VK_SELECT, 0, 0, 0, 0};
  inputs[1].type = INPUT_KEYBOARD;
  inputs[1].ki = {VK_SELECT, 0, KEYEVENTF_KEYUP, 0, 0};
  ::SendInput(sizeof(inputs) / sizeof(INPUT), inputs, sizeof(INPUT));
}

void WeaselTSF::_HandleMousePageEvent(bool* const nextPage,
                                      bool* const scrollNextPage) {
  // from scrolling event
  if (scrollNextPage) {
    if (_cand->style().paging_on_scroll)
      m_client.ChangePage(!(*scrollNextPage));
    else {
      UINT current_select = 0, cand_count = 0;
      _cand->GetSelection(&current_select);
      _cand->GetCount(&cand_count);
      bool is_reposition = _cand->GetIsReposition();
      int offset = *scrollNextPage ? 1 : -1;
      offset = offset * (is_reposition ? -1 : 1);
      int index = (int)current_select + offset;
      if (index >= 0 && index < (int)cand_count)
        m_client.HighlightCandidateOnCurrentPage((size_t)index);
      else {
        KeyEvent ke{0, 0};
        ke.keycode = (index < 0) ? ibus::Up : ibus::Down;
        m_client.ProcessKeyEvent(ke);
      }
    }
  } else {  // from click event
    m_client.ChangePage(!(*nextPage));
  }
  _UpdateComposition(_pEditSessionContext);
}

void WeaselTSF::_HandleMouseHoverEvent(const size_t index) {
  UINT current_select = 0;
  _cand->GetSelection(&current_select);

  if (index != current_select) {
    m_client.HighlightCandidateOnCurrentPage(index);
    _UpdateComposition(_pEditSessionContext);
  }
}

std::wstring WeaselTSF::RequestWubiCode(const std::wstring& word) {
  // 本地算码：不经过 IPC（在 UpdateUI 栈内发同步消息会重入管道而失败）。
  return LocalWubiCode(word);
}

void WeaselTSF::AddWordCommit(const std::wstring& word,
                              const std::wstring& code,
                              int weight) {
  // 词条/编码走临时文件：管道消息只有两个 DWORD，塞不下中文串。
  // 服务端 RimeWithWeaselHandler::AddWordCommit 读走并删除。
  wchar_t dir[MAX_PATH] = {0};
  if (::GetTempPathW(MAX_PATH, dir)) {
    std::wstring path = std::wstring(dir) + L"weasel_addword.txt";
    std::string u8 = wtou8(word) + "\t" + wtou8(code);
    FILE* f = nullptr;
    if (_wfopen_s(&f, path.c_str(), L"wb") == 0 && f) {
      fwrite(u8.data(), 1, u8.size(), f);
      fclose(f);
    }
  }
  m_client.AddWordCommit(weight);
}

void WeaselTSF::HandleUICallback(size_t* const sel,
                                 size_t* const hov,
                                 bool* const next,
                                 bool* const scroll_next) {
  if (sel)
    _SelectCandidateOnCurrentPage(*sel);
  else if (hov)
    _HandleMouseHoverEvent(*hov);
  else if (next || scroll_next)
    _HandleMousePageEvent(next, scroll_next);
}
