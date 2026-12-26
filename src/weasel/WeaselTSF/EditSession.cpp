#include "stdafx.h"
#include "WeaselTSF.h"
#include "CandidateList.h"
#include "ResponseParser.h"

STDMETHODIMP WeaselTSF::DoEditSession(TfEditCookie ec) {
  // get commit string from server
  std::wstring commit;
  weasel::Config config;
  auto context = std::make_shared<weasel::Context>();
  weasel::ResponseParser parser(&commit, context.get(), &_status, &config,
                                &_cand->style());

  bool ok = m_client.GetResponseData(std::ref(parser));

  if (config.hide_ime_mode_icon != _config.hide_ime_mode_icon) {
    _config = config;
    _UninitLanguageBar();
    _InitLanguageBar();
  }
  _UpdateLanguageBar(_status);

  // 2026-11-17 修复「第一个字母不出候选、第二键才出」（第二次，改对入口）：
  // 旧逻辑把 composing 的候选存进 _pendingUI，指望异步定位回调
  // CGetTextExtentEditSession::_SetCompositionPosition -> _FlushPendingUI 来发布。
  // 但首键 _UpdateCompositionWindow 只要 RequestEditSession 入队成功就返回 TRUE，
  // positioned=true 让下面的兜底 _UpdateUI 不执行；而异步回调里 GetTextExt
  // 一旦失败或坐标 (0,0)，_SetCompositionPosition 根本不调用 → pending 永不发布，
  // 首键候选就没了。第二键因时序不同才侥幸出来。
  // 正解：候选数据每次都无条件发布，定位只影响坐标、不能成为显示与否的开关。
  // 保留 pending 赋值仅作兼容（_FlushPendingUI 若被调用会再发一次，UI 层有幂等短路）。
  bool compositionEnded = false;
  if (ok && _status.composing) {
    _pendingUIContext = context;
    _pendingUIStatus = _status;
    _hasPendingUI = true;
  }
  if (ok) {
    compositionEnded = false;
    if (!commit.empty()) {
      // For auto-selecting, commit and preedit can both exist.
      // Commit the old TSF composition. If Rime immediately has a new
      // preedit (top-word input), _EndComposition() drops the local pointer
      // synchronously, so the following state check starts a new TSF
      // composition instead of observing the old one.
      if (!_IsComposing()) {
        _StartComposition(_pEditSessionContext,
                          _fCUASWorkaroundEnabled && !config.inline_preedit);
      }
      _InsertText(_pEditSessionContext, commit);
      // Keep the candidate UI alive while the replacement composition is
      // being created; otherwise the key-down path destroys the old window
      // and the new one cannot be positioned until key-up.
      _EndComposition(_pEditSessionContext, false, !_status.composing);
      compositionEnded = true;
      _committed = TRUE;
    } else {
      _committed = FALSE;
    }
    if (_status.composing && (compositionEnded || !_IsComposing())) {
      _StartComposition(_pEditSessionContext,
                        _fCUASWorkaroundEnabled && !config.inline_preedit);
    } else if (!_status.composing && _IsComposing()) {
      _EndComposition(_pEditSessionContext, true);
    }
    if (_IsComposing() && config.inline_preedit) {
      _ShowInlinePreedit(_pEditSessionContext, context);
    }
  }

  // For a normal update, position the panel before publishing new candidates.
  // After a commit, the replacement composition's extent session flushes the
  // pending UI from _SetCompositionPosition().
  bool positioned = false;
  if (ok && _IsComposing() && !compositionEnded)
    positioned = _UpdateCompositionWindow(_pEditSessionContext) != FALSE;

  // Wait for the current composition's real text extent before painting new
  // candidates. This avoids one frame at the previous caret position.
  // 注意：这里的兜底只在「没进入定位流程」时触发。首键丢失的场景由
  // Composition.cpp 的 CGetTextExtentEditSession::DoEditSession 兜底
  // （拿不到有效坐标时也 flush pending），不要在这里改成无条件 _UpdateUI ——
  // 那会在 StartUI 之前就 Show(_pbShow=FALSE)，把候选窗整个隐藏掉。
  //
  // 2026-11-21（用户报「候选显示慢，跟不上打字」）：旧逻辑在组字中且定位
  // 入队成功（positioned=TRUE）时**一律跳过立即发布**，候选要等异步
  // GetTextExt 回调才显示，每键多等一次 TSF 异步调度 = 慢半拍。
  // 现在：只要 UI 已启动且 TSF 允许显示（_pbShow=TRUE），就立即发布候选，
  // 精确坐标仍由随后的异步回调修正（_Reposition 兜底）。首键 / CUAS 未就绪
  // 时 CanPublishUINow() 为 false，仍走原来的回调路径，历史首键逻辑不变。
  const bool uiReady = _cand && _cand->CanPublishUINow();
  // 2026-11-27：**改为无条件发布**，修「\1234 大写数字候选已生成但不显示」。
  //
  // 现象：微信里按 `\` + 数字，服务端候选已生成（空格能上屏），候选窗却空白。
  // 根因：数字模式进组后 `positioned=true`，旧条件会跳过这里的 `_UpdateUI`，
  // 改等 CGetTextExtEditSession 的异步回调去 `_FlushPendingUI`；而 CEF 进程里
  // 那个异步定位回调会丢，pending 永远发不出去。普通五笔因为 `uiReady=true`
  // 走的是立即发布，所以看不出问题 —— 这也是为什么只有数字模式/首键会中招。
  //
  // 本文件第 30 行早已定下原则：「候选数据每次都无条件发布，定位只影响坐标、
  // 不能成为显示与否的开关」。11-21 那次为「跟上打字」加的条件判断把这条
  // 原则局部推翻了，这里恢复。`_UpdateUI` 内部对 StartUI 之前的状态有保护
  // （`_pbShow`），不会把窗口提前隐藏。
  _UpdateUI(*context, _status);
  if (uiReady) {
    _hasPendingUI = false;
    _pendingUIContext.reset();
  }

  // 2026-11-17（借鉴 lyyIme 的 Shift/CapsLock 联动）：
  // 识别「英文 → 中文」的切换，切回中文时解除系统大写锁。
  // 只在本次响应有效（ok）时判断，避免连接异常时误触发。
  if (ok) {
    if (_prevAsciiMode && !_status.ascii_mode)
      _SimulateCapsUnlock();
    _prevAsciiMode = _status.ascii_mode;
  }

  return TRUE;
}
