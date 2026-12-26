#include "stdafx.h"
#include "WeaselIPC.h"
#include "WeaselTSF.h"
#include <KeyEvent.h>
#include "CandidateList.h"
#include <cstdio>

static weasel::KeyEvent prevKeyEvent;
static BOOL prevfEaten = FALSE;
static int keyCountToSimulate = 0;

// 2026-11-17 自包含诊断日志（前端会话/按键路径），写 %TEMP%\weasel_ts_diag.log。
// 只用 Win32 API，不依赖 CandidateOps.lib，前端 TSF DLL 可直接链接。
//
// 2026-11-19 性能改造（三处，都是为了「打字不涩」）：
//  1. **句柄常驻**：原来每次调用 CreateFile + WriteFile×2 + CloseHandle，
//     而一个按键会走 2~4 次（[KEY] + 2~3 条 [UI-UPD]）。杀软实时扫描下
//     每次 open/close 是毫秒级，累积起来打字明显发涩。
//  2. **连续重复行只写一次**：日志里大半是 `composing=0 ... nCand=0` 这种
//     空闲行，重复写没有信息增量。相同内容连续出现时直接丢弃，写入量降一个
//     数量级，排障需要的「某键有没有进来」完全不受影响（每次键内容不同）。
//  3. **加时间戳**：原来没有时间，算不出按键间隔。现在每行带 `[HH:MM:SS.mmm]`，
//     定位「IPC 超时」「处理变慢」时能直接量延迟。
// FILE_SHARE_DELETE 让用户随时可以删掉日志文件（句柄常驻不影响删除）。
// 2026-11-23（架构整合第二批）：诊断日志默认关闭。
//
// 原来每个字母键 / Shift 都会走 `TsDiag` → 2 次同步 `WriteFile`。去重只能挡住
// 「连续同一个键」，正常打字字母交替 ⇒ 几乎每键都写。句柄已常驻（省了 open），
// 但 `WriteFile` 仍是系统调用 + 磁盘刷写，这是「打字发涩」的固定成本之一。
// 排障（KEY-DROP / 丢键 / 定位）时才需要，设 WEASEL_TS_DIAG=1 再复现。
static bool TsDiagOn() {
  static const bool on = [] {
    wchar_t buf[8] = {0};
    const DWORD n = ::GetEnvironmentVariableW(L"WEASEL_TS_DIAG", buf, 8);
    // 值 "0" 也算关闭（存在即开容易误伤）。
    return n > 0 && !(n == 1 && buf[0] == L'0');
  }();
  return on;
}

// 2026-11-23：分两档。
//   TsDiag       —— 每键 / 每次 UI 更新的高频日志，受 WEASEL_TS_DIAG 控制，默认关；
//   TsDiagAlways —— 低频异常（KEY-DROP、CapsLock 修正），**始终写**。
//
// 为什么异常日志不能一起关：丢键是本项目最顽固的问题（历史日志里 999 条
// KEY-DROP，全在 12:50 之前）。全关之后现场没有任何证据，只能靠复现猜。
// 它一天也就几百条，开销可忽略，不该为省这点 IO 把排查能力也砍掉。
static void TsDiagImpl(const wchar_t* line, bool force) {
  if (!force && !TsDiagOn())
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
    return;  // 连续重复，无信息增量
  wcsncpy_s(s_last, _countof(s_last), line, _TRUNCATE);

  SYSTEMTIME st;
  ::GetLocalTime(&st);
  wchar_t full[512];
  swprintf_s(full, L"[%02u:%02u:%02u.%03u] %s", st.wHour, st.wMinute,
             st.wSecond, st.wMilliseconds, line);

  char buf[768];
  int len = ::WideCharToMultiByte(CP_UTF8, 0, full, -1, buf, sizeof(buf),
                                  NULL, NULL);
  if (len > 1) {
    DWORD w = 0;
    ::WriteFile(s_h, buf, len - 1, &w, NULL);
    ::WriteFile(s_h, "\r\n", 2, &w, NULL);
  }
}

/// 高频日志：受 WEASEL_TS_DIAG 控制。
static void TsDiag(const wchar_t* line) {
  TsDiagImpl(line, false);
}

/// 低频异常：始终写，保证丢键现场有据可查。
static void TsDiagAlways(const wchar_t* line) {
  TsDiagImpl(line, true);
}

void WeaselTSF::_ProcessKeyEvent(WPARAM wParam, LPARAM lParam, BOOL* pfEaten) {
  // when _IsKeyboardDisabled don't eat the key,
  // when keyboard closable and keyboard closed, don't eat the key
  if ((_isToOpenClose && !_IsKeyboardOpen()) || _IsKeyboardDisabled()) {
    TsDiagAlways(L"[KEY-DROP] keyboard closed/disabled — key passed to system");
    *pfEaten = FALSE;
    return;
  }

  // if server connection is Not OK, don't eat it.
  if (!_EnsureServerConnected()) {
    TsDiagAlways(L"[KEY-DROP] server/session not ready — key passed to system");
    *pfEaten = FALSE;
    return;
  }
  weasel::KeyEvent ke;
  GetKeyboardState(_lpbKeyState);
  if (!ConvertKeyEvent(static_cast<UINT>(wParam), lParam, _lpbKeyState, ke)) {
    // 2026-11-27：`\`（VK_OEM_5=0xDC）专项取证。用户报「大写数字不出候选」，
    // 服务端 `\` 分支（RimeWithWeasel.cpp m_showing_num）会写 CAND_LOG
    // "Num: 进入"，但日志里从来没有 —— 先确认键到底有没有进到 TSF。
    if ((UINT)wParam == 0xDC) {
      TsDiagAlways(L"[KEY-DC] ConvertKeyEvent=false vk=0xDC -> key passed to system");
    }
    /* Unknown key event */
    *pfEaten = FALSE;
  } else {
    if ((UINT)wParam == 0xDC || ke.keycode == 0x5C) {
      wchar_t dbg[160];
      swprintf_s(dbg, L"[KEY-DC] vk=0x%04X kc=0x%04X mask=0x%X", (UINT)wParam,
                 (UINT)ke.keycode, (UINT)ke.mask);
      TsDiagAlways(dbg);
    }
    // cheet key code when vertical auto reverse happened, swap up and down
    if (_cand->GetIsReposition()) {
      if (ke.keycode == ibus::Up)
        ke.keycode = ibus::Down;
      else if (ke.keycode == ibus::Down)
        ke.keycode = ibus::Up;
    }
    if (!keyCountToSimulate) {
      // 2026-11-18（P0-2，借鉴 lyyIme）：
      // Shift 从英文切回中文时，若 CapsLock 还锁着，顺手解除系统大写锁。
      // 五笔用户高频坑：英文态开过 CapsLock，切回中文后打出的字母仍全是
      // 大写，得再手动按一次 CapsLock 才正常。这里在「英文→中文」那一次
      // 切换上补一次 VK_CAPITAL（与上面 CapsLock 分支同一套模拟方式）。
      const bool was_ascii_mode = _status.ascii_mode;
      bool sent = m_client.ProcessKeyEvent(ke);
      if ((UINT)wParam == 0xDC || ke.keycode == 0x5C) {
        wchar_t dbg[160];
        swprintf_s(dbg, L"[KEY-DC] sent=%d kc=0x%04X ascii=%d", sent ? 1 : 0,
                   (UINT)ke.keycode, _status.ascii_mode ? 1 : 0);
        TsDiagAlways(dbg);
      }
      if (!sent) {
        // 2026-11-23（B3）：管道断了/会话丢了 —— 让下一次按键重新探活。
        // 不清的话，Echo 的 500ms 缓存会让后续几次按键继续命中「假连通」，
        // 变成连续漏键；清掉后最多漏这一次。
        _lastEchoOk = 0;
      }
      if (sent && !(ke.mask & ibus::RELEASE_MASK) &&
          (ke.keycode == ibus::Shift_L || ke.keycode == ibus::Shift_R) &&
          was_ascii_mode && !_status.ascii_mode &&
          (GetKeyState(VK_CAPITAL) & 0x01)) {
        keyCountToSimulate = 2;
        INPUT caps[2];
        caps[0].type = INPUT_KEYBOARD;
        caps[0].ki = {VK_CAPITAL, 0, 0, 0, 0};
        caps[1].type = INPUT_KEYBOARD;
        caps[1].ki = {VK_CAPITAL, 0, KEYEVENTF_KEYUP, 0, 0};
        ::SendInput(sizeof(caps) / sizeof(INPUT), caps, sizeof(INPUT));
        TsDiagAlways(L"[CAPS] Shift 切回中文，已解除大写锁");
      }
      if (TsDiagOn() &&
          (ke.keycode == ibus::Shift_L || ke.keycode == ibus::Shift_R ||
           ke.keycode == 0xffe1 || ke.keycode == 0xffe2 ||
           (ke.keycode >= 'a' && ke.keycode <= 'z'))) {
        wchar_t dbg[128];
        swprintf_s(dbg, L"[KEY] kc=0x%04x sent=%d release=%d", ke.keycode,
                   sent ? 1 : 0, (ke.mask & ibus::RELEASE_MASK) ? 1 : 0);
        TsDiag(dbg);
      }
      *pfEaten = (BOOL)sent;
    }

    if (ke.keycode == ibus::Caps_Lock) {
      if (prevKeyEvent.keycode == ibus::Caps_Lock && prevfEaten == TRUE &&
          (ke.mask & ibus::RELEASE_MASK) && (!keyCountToSimulate)) {
        if ((GetKeyState(VK_CAPITAL) & 0x01)) {
          if (_committed || (!*pfEaten && _status.composing)) {
            keyCountToSimulate = 2;
            INPUT inputs[2];
            inputs[0].type = INPUT_KEYBOARD;
            inputs[0].ki = {VK_CAPITAL, 0, 0, 0, 0};
            inputs[1].type = INPUT_KEYBOARD;
            inputs[1].ki = {VK_CAPITAL, 0, KEYEVENTF_KEYUP, 0, 0};
            ::SendInput(sizeof(inputs) / sizeof(INPUT), inputs, sizeof(INPUT));
          }
        }
        *pfEaten = TRUE;
      }
      if (keyCountToSimulate)
        keyCountToSimulate--;
    }

    prevfEaten = *pfEaten;
    prevKeyEvent = ke;
  }
}

// 2026-11-17（借鉴 lyyIme 的 Shift/CapsLock 联动）：
// 从英文切回中文时，如果系统大写锁还锁着，顺手解除。
// 场景：英文态开着 CapsLock 敲了一串大写，按 Shift 回中文后仍是大写状态，
// 继续打字母会得到全大写，很困惑。切回中文即解锁，符合「中文态正常打字」的预期。
void WeaselTSF::_SimulateCapsUnlock() {
  if (!(::GetKeyState(VK_CAPITAL) & 0x01))
    return;  // 没锁，什么都不做
  // 跳过计数设 2：下面 SendInput 会产生 down + up 两次按键事件，
  // 不能再送回服务端（否则又会触发一次中英切换）——复用本文件的跳过机制。
  keyCountToSimulate = 2;
  INPUT inputs[2] = {};
  inputs[0].type = INPUT_KEYBOARD;
  inputs[0].ki.wVk = VK_CAPITAL;
  inputs[1].type = INPUT_KEYBOARD;
  inputs[1].ki.wVk = VK_CAPITAL;
  inputs[1].ki.dwFlags = KEYEVENTF_KEYUP;
  ::SendInput(_countof(inputs), inputs, sizeof(INPUT));
}

STDMETHODIMP WeaselTSF::OnSetFocus(BOOL fForeground) {
  if (fForeground)
    m_client.FocusIn();
  else {
    m_client.FocusOut();
    _AbortComposition();
  }

  return S_OK;
}

// ---------------------------------------------------------------- 打字统计（A4）
//
// 2026-11-20（用户要求 A4）：按**活跃打字时长**算 WPM —— 思考停顿不计入。
//
// 规则：相邻两键间隔 ≤ 1.5 秒算「活跃」（算进时长），超过则视为停顿、不计。
// 词数按 5 字符 = 1 词（国际通行口径）。每 50 键往
// `%TEMP%\weasel_typing_stats.log` 追加一行，便于随时查看历史速度。
//
// 为什么不用墙钟时间：打完一句话想半天再打下一句，墙钟算法会把思考时间也算成
// "打字时间"，速度被严重低估。活跃时长才反映真实手速。
// 2026-11-20：候选窗（WeaselUI）与按键统计（本 TU）共享的打字速度。
// 定义在 WeaselPanelQingjian.cpp 的 namespace weasel 里；这里不 include
// WeaselPanel.h —— TSF 工程的搜索路径里没有 WeaselUI 目录。
namespace weasel {
extern int g_typing_wpm;
extern int g_typing_wpm_current;
}

namespace {
struct TypingStats {
  unsigned long long keys = 0;
  unsigned long long active_ms = 0;
  unsigned long long last_tick = 0;  // GetTickCount64

  // 2026-11-21（用户要「平均 + 当前」双速）：平均速度走全程累计；当前速度用
  // 最近一小段滑动窗口反映「此刻手速」。固定环形缓冲存最近按键时间戳，
  // 不做堆分配；窗口跨度过大（停顿/思考）时只取活跃间隔，避免把思考时间
  // 摊进当前速度导致数字暴跌。
  static const int kWindow = 24;
  unsigned long long recent[kWindow] = {0};
  int recent_count = 0;
  int recent_head = 0;

  void OnKey() {
    const unsigned long long now = GetTickCount64();
    if (last_tick != 0 && now > last_tick) {
      const unsigned long long gap = now - last_tick;
      if (gap <= 1500)
        active_ms += gap;
    }
    last_tick = now;
    ++keys;
    // 2026-11-20：把平均速度写到共享变量，候选窗在第一个候选上方显示它。
    // 活跃不足 3 秒不显示（样本太少，数字会跳得很难看）。
    if (active_ms >= 3000) {
      const double minutes = active_ms / 60000.0;
      if (minutes > 0.0)
        weasel::g_typing_wpm = (int)((keys / 5.0) / minutes);
    }

    // 当前速度：最近 kWindow 个键，按相邻活跃间隔（<=1500ms）累加活跃时长。
    // 至少攒够 8 键且活跃 >=1.2s 才更新，样本太少时保留上一值不跳数字。
    recent[recent_head] = now;
    recent_head = (recent_head + 1) % kWindow;
    if (recent_count < kWindow)
      ++recent_count;
    if (recent_count >= 8) {
      unsigned long long win_active = 0;
      unsigned long long prev = 0;
      for (int i = 0; i < recent_count; ++i) {
        const int idx = (recent_head - recent_count + i + kWindow) % kWindow;
        const unsigned long long t = recent[idx];
        if (prev != 0 && t > prev) {
          const unsigned long long g = t - prev;
          if (g <= 1500)
            win_active += g;
        }
        prev = t;
      }
      if (win_active >= 1200) {
        const double min = win_active / 60000.0;
        if (min > 0.0)
          weasel::g_typing_wpm_current = (int)((recent_count / 5.0) / min);
      }
    }
    if (keys % 50 == 0)
      Dump();
  }

  void Dump() {
    if (active_ms == 0)
      return;
    // WPM = (字符数 / 5) / (活跃分钟)
    const double minutes = active_ms / 60000.0;
    if (minutes <= 0.0)
      return;
    const double wpm = (keys / 5.0) / minutes;
    wchar_t buf[256];
    wsprintfW(buf, L"%llu 键 / 活跃 %.1f 秒 / %.0f WPM",
              keys, active_ms / 1000.0, wpm);
    wchar_t tmp[MAX_PATH] = {0};
    if (GetTempPathW(MAX_PATH, tmp)) {
      std::wstring path(tmp);
      path += L"weasel_typing_stats.log";
      FILE* f = _wfopen(path.c_str(), L"a, ccs=UTF-8");
      if (f) {
        SYSTEMTIME st;
        GetLocalTime(&st);
        fwprintf(f, L"[%04d-%02d-%02d %02d:%02d:%02d] %ls" L"\r\n",
                 st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute,
                 st.wSecond, buf);
        fclose(f);
      }
    }
  }
};
TypingStats& Stats() {
  static TypingStats s;
  return s;
}
}  // namespace

/* Some apps sends strange OnTestKeyDown/OnKeyDown combinations:
 *  Some sends OnKeyDown() only. (QQ2012)
 *  Some sends multiple OnTestKeyDown() for a single key event. (MS WORD 2010
 * x64)
 *
 * We assume every key event will eventually cause a OnKeyDown() call.
 * We use _fTestKeyDownPending to omit multiple OnTestKeyDown() calls,
 *  and for OnKeyDown() to check if the key has already been sent to the server.
 */

STDMETHODIMP WeaselTSF::OnTestKeyDown(ITfContext* pContext,
                                      WPARAM wParam,
                                      LPARAM lParam,
                                      BOOL* pfEaten) {
  _fTestKeyUpPending = FALSE;
  if (_fTestKeyDownPending) {
    *pfEaten = TRUE;
    return S_OK;
  }
  _ProcessKeyEvent(wParam, lParam, pfEaten);
  _UpdateComposition(pContext);
  if (*pfEaten)
    _fTestKeyDownPending = TRUE;
  return S_OK;
}




STDMETHODIMP WeaselTSF::OnKeyDown(ITfContext* pContext,
                                  WPARAM wParam,
                                  LPARAM lParam,
                                  BOOL* pfEaten) {
  // 2026-11-20（A4）：真实按键记一笔（测试键 It is OnTestKeyDown，不重复计）。
  Stats().OnKey();
  _fTestKeyUpPending = FALSE;
  if (_fTestKeyDownPending) {
    _fTestKeyDownPending = FALSE;
    *pfEaten = TRUE;
  } else {
    _ProcessKeyEvent(wParam, lParam, pfEaten);
    _UpdateComposition(pContext);
  }
  return S_OK;
}

STDMETHODIMP WeaselTSF::OnTestKeyUp(ITfContext* pContext,
                                    WPARAM wParam,
                                    LPARAM lParam,
                                    BOOL* pfEaten) {
  _fTestKeyDownPending = FALSE;
  if (_fTestKeyUpPending) {
    *pfEaten = TRUE;
    return S_OK;
  }
  _ProcessKeyEvent(wParam, lParam, pfEaten);
  _UpdateComposition(pContext);
  if (*pfEaten)
    _fTestKeyUpPending = TRUE;
  return S_OK;
}

STDMETHODIMP WeaselTSF::OnKeyUp(ITfContext* pContext,
                                WPARAM wParam,
                                LPARAM lParam,
                                BOOL* pfEaten) {
  _fTestKeyDownPending = FALSE;
  if (_fTestKeyUpPending) {
    _fTestKeyUpPending = FALSE;
    *pfEaten = TRUE;
  } else {
    _ProcessKeyEvent(wParam, lParam, pfEaten);
    if (!_async_edit)
      _UpdateComposition(pContext);
  }
  return S_OK;
}

STDMETHODIMP WeaselTSF::OnPreservedKey(ITfContext* pContext,
                                       REFGUID rguid,
                                       BOOL* pfEaten) {
  *pfEaten = FALSE;
  return S_OK;
}

BOOL WeaselTSF::_InitKeyEventSink() {
  com_ptr<ITfKeystrokeMgr> pKeystrokeMgr;
  HRESULT hr;

  if (_pThreadMgr->QueryInterface(&pKeystrokeMgr) != S_OK)
    return FALSE;

  hr = pKeystrokeMgr->AdviseKeyEventSink(_tfClientId, (ITfKeyEventSink*)this,
                                         TRUE);

  return (hr == S_OK);
}

void WeaselTSF::_UninitKeyEventSink() {
  com_ptr<ITfKeystrokeMgr> pKeystrokeMgr;

  if (_pThreadMgr->QueryInterface(&pKeystrokeMgr) != S_OK)
    return;

  pKeystrokeMgr->UnadviseKeyEventSink(_tfClientId);
}

BOOL WeaselTSF::_InitPreservedKey() {
  return TRUE;
#if 0
	com_ptr<ITfKeystrokeMgr> pKeystrokeMgr;
	if (_pThreadMgr->QueryInterface(pKeystrokeMgr.GetAddressOf()) != S_OK)
	{
		return FALSE;
	}
	TF_PRESERVEDKEY preservedKeyImeMode;

	/* Define SHIFT ONLY for now */
	preservedKeyImeMode.uVKey = VK_SHIFT;
	preservedKeyImeMode.uModifiers = TF_MOD_ON_KEYUP;

	auto hr = pKeystrokeMgr->PreserveKey(
		_tfClientId,
		GUID_IME_MODE_PRESERVED_KEY,
		&preservedKeyImeMode, L"", 0);
	
	return SUCCEEDED(hr);
#endif
}

void WeaselTSF::_UninitPreservedKey() {}
