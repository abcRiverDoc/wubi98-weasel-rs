#include "stdafx.h"

#include <WeaselIPCData.h>
#include <thread>
#include <shellapi.h>
#include <tlhelp32.h>
#include "WeaselTSF.h"
#include "CandidateList.h"
#include "LanguageBar.h"
#include "Compartment.h"
#include "ResponseParser.h"

static void error_message(const WCHAR* msg) {
  static DWORD next_tick = 0;
  DWORD now = GetTickCount();
  if (now > next_tick) {
    next_tick = now + 10000;  // (ms)
    MessageBox(NULL, msg, get_weasel_ime_name().c_str(), MB_ICONERROR | MB_OK);
  }
}

WeaselTSF::WeaselTSF() {
  _cRef = 1;

  _dwThreadMgrEventSinkCookie = TF_INVALID_COOKIE;

  _dwTextEditSinkCookie = TF_INVALID_COOKIE;
  _dwTextLayoutSinkCookie = TF_INVALID_COOKIE;
  _dwThreadFocusSinkCookie = TF_INVALID_COOKIE;
  _fTestKeyDownPending = FALSE;
  _fTestKeyUpPending = FALSE;

  _fCUASWorkaroundTested = _fCUASWorkaroundEnabled = FALSE;

  _cand = new CCandidateList(this);

  DllAddRef();
}

WeaselTSF::~WeaselTSF() {
  DllRelease();
}

STDMETHODIMP WeaselTSF::QueryInterface(REFIID riid, void** ppvObject) {
  if (ppvObject == NULL)
    return E_INVALIDARG;

  *ppvObject = NULL;

  if (IsEqualIID(riid, IID_IUnknown) ||
      IsEqualIID(riid, IID_ITfTextInputProcessor))
    *ppvObject = (ITfTextInputProcessor*)this;
  else if (IsEqualIID(riid, IID_ITfTextInputProcessorEx))
    *ppvObject = (ITfTextInputProcessorEx*)this;
  else if (IsEqualIID(riid, IID_ITfThreadMgrEventSink))
    *ppvObject = (ITfThreadMgrEventSink*)this;
  else if (IsEqualIID(riid, IID_ITfTextEditSink))
    *ppvObject = (ITfTextEditSink*)this;
  else if (IsEqualIID(riid, IID_ITfTextLayoutSink))
    *ppvObject = (ITfTextLayoutSink*)this;
  else if (IsEqualIID(riid, IID_ITfKeyEventSink))
    *ppvObject = (ITfKeyEventSink*)this;
  else if (IsEqualIID(riid, IID_ITfCompositionSink))
    *ppvObject = (ITfCompositionSink*)this;
  else if (IsEqualIID(riid, IID_ITfEditSession))
    *ppvObject = (ITfEditSession*)this;
  else if (IsEqualIID(riid, IID_ITfThreadFocusSink))
    *ppvObject = (ITfThreadFocusSink*)this;
  else if (IsEqualIID(riid, IID_ITfDisplayAttributeProvider))
    *ppvObject = (ITfDisplayAttributeProvider*)this;

  if (*ppvObject) {
    AddRef();
    return S_OK;
  }
  return E_NOINTERFACE;
}

STDMETHODIMP_(ULONG) WeaselTSF::AddRef() {
  return ++_cRef;
}

STDMETHODIMP_(ULONG) WeaselTSF::Release() {
  LONG cr = --_cRef;

  assert(_cRef >= 0);

  if (_cRef == 0)
    delete this;

  return cr;
}

STDMETHODIMP WeaselTSF::Activate(ITfThreadMgr* pThreadMgr,
                                 TfClientId tfClientId) {
  return ActivateEx(pThreadMgr, tfClientId, 0U);
}

STDMETHODIMP WeaselTSF::Deactivate() {
  m_client.EndSession();

  _InitTextEditSink(com_ptr<ITfDocumentMgr>());

  _UninitThreadMgrEventSink();

  _UninitKeyEventSink();
  _UninitPreservedKey();

  _UninitLanguageBar();

  _UninitCompartment();

  _UninitThreadMgrEventSink();

  _pThreadMgr = NULL;

  _tfClientId = TF_CLIENTID_NULL;

  _cand->DestroyAll();

  return S_OK;
}

static void fake_key() {
  INPUT inputs[2];
  inputs[0].type = INPUT_KEYBOARD;
  inputs[0].ki = {VK_SELECT, 0, 0, 0, 0};
  inputs[1].type = INPUT_KEYBOARD;
  inputs[1].ki = {VK_SELECT, 0, KEYEVENTF_KEYUP, 0, 0};
  ::SendInput(sizeof(inputs) / sizeof(INPUT), inputs, sizeof(INPUT));
}

STDMETHODIMP WeaselTSF::ActivateEx(ITfThreadMgr* pThreadMgr,
                                   TfClientId tfClientId,
                                   DWORD dwFlags) {
  LoadWeaselLogLevelFromRegistry();
  com_ptr<ITfDocumentMgr> pDocMgrFocus;
  _activateFlags = dwFlags;

  _pThreadMgr = pThreadMgr;
  _tfClientId = tfClientId;

  if (!_InitThreadMgrEventSink())
    goto ExitError;

  if ((_pThreadMgr->GetFocus(&pDocMgrFocus) == S_OK) &&
      (pDocMgrFocus != NULL)) {
    _InitTextEditSink(pDocMgrFocus);
  }

  if (!_InitKeyEventSink())
    goto ExitError;

  // if (!_InitDisplayAttributeGuidAtom())
  //	goto ExitError;
  //	some app might init failed because it not provide DisplayAttributeInfo,
  // like some opengl stuff
  _InitDisplayAttributeGuidAtom();

  if (!_InitPreservedKey())
    goto ExitError;

  fake_key();
  if (!_InitLanguageBar())
    goto ExitError;

  if (!_IsKeyboardOpen())
    _SetKeyboardOpen(TRUE);

  if (!_InitCompartment())
    goto ExitError;
  if (!_InitThreadFocusSink())
    goto ExitError;

  _EnsureServerConnected();

  // 2026-11-17 修复「Ctrl+空格 切回后打不了中文，必须重启」：
  //
  // 会话唯一的创建点是 _Reconnect()（由 _EnsureServerConnected 在 Echo 失败时触发），
  // 而 _EnsureServerConnected 只验证**管道是否连通**，不验证会话是否存在。
  //
  // Ctrl+空格 切走时 Deactivate → EndSession 会把 session_id 置 0；
  // 切回走的是 ActivateEx，此时服务端进程仍在、Echo 成功 → 不会重连 → 不建会话；
  // 焦点没有变化，OnSetFocus 也不会被触发（它本身也不建会话）。
  // 结果 session_id 一直是 0，之后每个按键都被 _Active()（要求 session_id != 0）
  // 挡在门外 —— 表现就是完全打不了中文。
  //
  // StartSession 内部有 `if (_Active() && Echo()) return;` 的幂等判断
  // （_Active 已含 session_id != 0），所以这里无条件调用不会重复建会话。
  m_client.StartSession();

  return S_OK;

ExitError:
  Deactivate();
  return E_FAIL;
}

STDMETHODIMP WeaselTSF::OnSetThreadFocus() {
  std::wstring _ToggleImeOnOpenClose{};
  RegGetStringValue(HKEY_CURRENT_USER, L"Software\\Rime\\weasel",
                    L"ToggleImeOnOpenClose", _ToggleImeOnOpenClose);
  _isToOpenClose = (_ToggleImeOnOpenClose == L"yes");
  if (m_client.Echo()) {
    m_client.ProcessKeyEvent(0);
    weasel::ResponseParser parser(NULL, NULL, &_status, &_config,
                                  &_cand->style());
    bool ok = m_client.GetResponseData(std::ref(parser));
    if (ok)
      _UpdateLanguageBar(_status);
    _ShowLanguageBar(!_config.hide_ime_mode_icon);
  }
  return S_OK;
}
STDMETHODIMP WeaselTSF::OnKillThreadFocus() {
  _AbortComposition();
  return S_OK;
}
BOOL WeaselTSF::_InitThreadFocusSink() {
  com_ptr<ITfSource> pSource;
  if (FAILED(_pThreadMgr->QueryInterface(&pSource)))
    return FALSE;
  if (FAILED(pSource->AdviseSink(IID_ITfThreadFocusSink,
                                 (ITfThreadFocusSink*)this,
                                 &_dwThreadFocusSinkCookie)))
    return FALSE;
  return TRUE;
}
void WeaselTSF::_UninitThreadFocusSink() {
  com_ptr<ITfSource> pSource;
  if (FAILED(_pThreadMgr->QueryInterface(&pSource)))
    return;
  if (FAILED(pSource->UnadviseSink(_dwThreadFocusSinkCookie)))
    return;
}

STDMETHODIMP WeaselTSF::OnActivated(REFCLSID clsid,
                                    REFGUID guidProfile,
                                    BOOL isActivated) {
  if (!IsEqualCLSID(clsid, c_clsidTextService)) {
    return S_OK;
  }

  if (isActivated) {
    // 2026-11-17 修复「Ctrl+空格 切回后打不了中文 / Shift 不切换」：
    // Ctrl+空格切换中英文时，系统可能走 OnActivated(FALSE/TRUE) 而**不是**
    // Deactivate/ActivateEx。切走时若 Deactivate 已把 session_id 归零，
    // 切回来只靠这里原来的 _ShowLanguageBar/_UpdateLanguageBar 并不重建会话。
    // 虽然按键路径上 _EnsureServerConnected 有 Echo 失败自愈，但那条链依赖
    // 时序和 retry 计数，某些应用（记事本、WorkBuddy）下不生效。
    // 在这里显式确保会话存在：StartSession 内部有 _Active()&&Echo() 幂等判断，
    // session 有效时是空操作，失效时立即重建。
    _EnsureServerConnected();
    m_client.StartSession();
    _ShowLanguageBar(TRUE);
    _UpdateLanguageBar(_status);
  } else {
    _DeleteCandidateList();
    _ShowLanguageBar(FALSE);
  }
  return S_OK;
}

void WeaselTSF::_Reconnect() {
  m_client.Disconnect();
  m_client.Connect(NULL);
  m_client.StartSession();
  weasel::ResponseParser parser(NULL, NULL, &_status, NULL, &_cand->style());
  bool ok = m_client.GetResponseData(std::ref(parser));
  if (ok) {
    _UpdateLanguageBar(_status);
  }
}

static unsigned int retry = 0;

bool WeaselTSF::_EnsureServerConnected() {
  // ---------------------------------------------------------------------
  // 2026-11-19 回滚：**不要在这里提前 StartSession**。
  //
  // 曾尝试：会话丢失（session_id==0）时先调 StartSession 再判 Echo，想省掉
  // 预热轮询的 0.3~2.4 秒空转。实测造成严重回归 —— 候选窗显示一帧就被清空。
  //
  // 原因：START_SESSION 走的是 focus 级超时（25ms），而服务端 AddSession
  // 要初始化引擎，经常超过 25ms → 返回 0 → session_id 仍为 0 → Echo 仍
  // false → 每次按键都重复「建会话失败 + 预热 + 重连」，服务端会话被反复
  // 创建，按键最终落到空会话，服务端回 composing=0，前端就把候选窗关掉。
  //
  // 结论：会话重建只能走下面「预热失败 → _Reconnect」这条唯一路径（每条
  // 路径只跑一次），不能在按键热路径上反复尝试。KEY-DROP 成串的问题要修，
  // 但必须换思路（例如给 START_SESSION 单独设更长的超时后再改）。
  // ---------------------------------------------------------------------
  // 2026-11-23（B3）：500ms 内已确认连通过，跳过这次同步管道往返。
  // 取值理由：连续打字键间隔 80~200ms，500ms 能覆盖；停手后必然重探。
  // 失败路径由 ProcessKeyEvent 兜底 —— 它返回 false 时会把 _lastEchoOk 清零。
  const ULONGLONG now = ::GetTickCount64();
  if (_lastEchoOk != 0 && now - _lastEchoOk < 500)
    return true;
  if (m_client.Echo()) {
    _lastEchoOk = now;
    return true;
  }
  _lastEchoOk = 0;

  // ---------------------------------------------------------------------
  // 2026-11-18 重大修正：**连不上时不要循环 _Reconnect()**。
  //
  // 昨天那版在预热循环里每轮都调 _Reconnect()，而 _Reconnect 会新建一条
  // 命名管道连接，服务端为每条连接开一个线程。WorkBuddy 有十几个进程都加载
  // 了本 DLL，每个进程各自循环重连 → 服务端线程涨到 700+，线程/句柄耗尽后
  // 不再响应任何 IPC。实测症状：所有按键 [KEY-DROP] server/session not ready，
  // 服务端日志停在某一秒不再增长，任务管理器里 WeaselServer 线程数 741。
  //
  // 现在改成：先只轮询 Echo（纯探测，不建连接），全部失败才重连一次。
  // 既保住「开机后等一会就能打」的体验，又不会把服务端线程打爆。
  // ---------------------------------------------------------------------
  static bool warmup_done = false;
  const int tries = warmup_done ? 2 : 16;
  // 2026-11-23（B4）：轮询间隔 150ms → 20ms。
  // 原来首轮最坏阻塞按键线程 2.4 秒、稳态 300ms —— 用户感受就是「切到某个
  // 程序后第一下没反应，字母一个个慢慢进文档」。Echo 是 25ms 档的纯探测，
  // 20ms 间隔足够；总上限从 2.4s 降到 320ms，且失败后仍然只重连一次
  // （不会重现 2026-11-18 的 741 线程）。
  for (int i = 0; i < tries; ++i) {
    std::this_thread::sleep_for(std::chrono::milliseconds(20));
    if (m_client.Echo()) {
      _lastEchoOk = ::GetTickCount64();
      return true;
    }
  }
  warmup_done = true;

  // 只重连一次。_Reconnect 内部会 StartSession；再补一次无条件 StartSession
  // （内部幂等）确保 session_id != 0，否则 ProcessKeyEvent 会丢弃所有按键。
  _Reconnect();
  m_client.StartSession();
  if (m_client.Echo()) {
    _lastEchoOk = ::GetTickCount64();
    return true;
  }

  // 仍未连上：服务端进程可能压根没起来（自启项失效/被杀），异步拉起，
  // 本次按键仍交给系统，下次按键再连。
  ++retry;
  if (retry >= 2) {
    HANDLE hMutex = CreateMutex(NULL, TRUE, L"WeaselDeployerExclusiveMutex");
    const auto count_server_process = []() -> int {
      int count = 0;
      HANDLE snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
      if (snap == INVALID_HANDLE_VALUE)
        return 0;
      PROCESSENTRY32 pe;
      pe.dwSize = sizeof(pe);
      if (Process32First(snap, &pe)) {
        do {
          if (_wcsicmp(pe.szExeFile, L"WeaselServer.exe") == 0)
            count++;
        } while (Process32Next(snap, &pe));
      }
      CloseHandle(snap);
      return count;
    };
    if (!m_client.Echo() && GetLastError() != ERROR_ALREADY_EXISTS &&
        !count_server_process()) {
      std::wstring dir = _GetRootDir();
      std::thread th([dir, this]() {
        ShellExecuteW(NULL, L"open", (dir + L"\\start_service.bat").c_str(),
                      NULL, dir.c_str(), SW_HIDE);
        // wait 500ms, then reconnect
        std::this_thread::sleep_for(std::chrono::milliseconds(500));
        _Reconnect();
      });
      th.detach();
    }
    if (hMutex) {
      CloseHandle(hMutex);
    }
    retry = 0;
  }
  return false;
}
