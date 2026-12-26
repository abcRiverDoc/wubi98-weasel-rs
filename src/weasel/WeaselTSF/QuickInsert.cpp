// QuickInsert.cpp —— 给**同进程的 Rust 前端**提供「写文档」的 C++ 实现。
//
// ## 为什么要有这个文件
//
// Rust 前端在自己的 TSF 实现里写文档，在 Chromium 系（CEF）能上屏，
// 在 EmEditor 这类原生宿主里「能出候选、不能上屏」，`读回=""`。
// 而同一个进程里的 C++ 前端从没出过这个问题 —— 它已经在写同一份文档了。
//
// 于是让 Rust 侧直接调 C++ 的写文档能力（`edit.rs::try_cpp_insert`）。
// 但那条路一直没生效：日志里是
//     C++ 兜底: 找不到 WeaselQuickInsert 导出 ...\weaselx64.dll
// 因为导出压根不存在 —— 下面的实现原先写在 `Server.cpp` 里，被 `#if 0` 停了。
//
// ## 当初为什么被停（这次的教训）
//
// 原注释（2026-11-26 22:10）说：加了这段导出后 C++ 前端出现「无候选窗、按键无反应」，
// 怀疑 `com_ptr` / `std::wstring` 成员在 `Server.cpp` 这个 TU 里引入了额外的
// 静态初始化 / ATL 依赖，影响 `DllMain` 阶段的加载。
//
// 所以这里**刻意做得极简**：
//   * 不 include `stdafx.h`、不 include ATL —— 只用 `<windows.h>` + `<msctf.h>`；
//   * 不用 `com_ptr` / `std::wstring`，裸接口指针 + 手动 `AddRef/Release`；
//   * 没有任何命名空间级对象、没有静态构造，`DllMain` 阶段一字节都不执行。
//
// ## 注意
//
// 本 DLL 用 `.def` 链接（`/DEF:WeaselTSF/WeaselTSF.def`），**导出表以 .def 为准**，
// 光有 `__declspec(dllexport)` 不会出现在导出表里 —— 必须同时在 .def 里加一行。
// 这个坑也是「加了导出却查不到」的原因之一。

#include <windows.h>
#include <msctf.h>

#include <new>

namespace {

void SafeRelease(IUnknown*& p) {
  if (p) {
    p->Release();
    p = nullptr;
  }
}

/// 一次性的「写文档」编辑会话。
///
/// 流程照 C++ 前端已验证的那条（原 `Server.cpp` 的 `CQuickInsertSession`）：
/// 先用 `InsertTextAtSelection(TF_IAS_QUERYONLY)` 拿一个空 range，
/// 在这个 range 上 `StartComposition`（**sink 不能是 NULL**），
/// 往组合 range 里 `SetText`，`SetSelection` 把光标挪到末尾，最后 `EndComposition`。
///
/// 为什么不直接 `range->SetText`：原生宿主的文本存储只认「组合 → 结束组合」这条，
/// 直接写会被当作未提交内容丢掉。
class CQuickInsert final : public ITfEditSession, public ITfCompositionSink {
 public:
  CQuickInsert(ITfContext* ctx, LPCWSTR text) : _ref(1), _ctx(ctx), _text(nullptr), _len(0) {
    if (_ctx) _ctx->AddRef();
    if (text) {
      size_t n = 0;
      while (text[n]) ++n;
      _len = static_cast<int>(n);
      _text = new (std::nothrow) WCHAR[n + 1];
      if (_text) {
        for (size_t i = 0; i <= n; ++i) _text[i] = text[i];
      } else {
        _len = 0;
      }
    }
  }

  /* IUnknown */
  STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override {
    if (!ppv) return E_INVALIDARG;
    *ppv = nullptr;
    if (riid == IID_IUnknown || riid == IID_ITfEditSession) {
      *ppv = static_cast<ITfEditSession*>(this);
    } else if (riid == IID_ITfCompositionSink) {
      // StartComposition 传 NULL sink 会失败（chewing 源码里注记过这个反直觉行为）
      *ppv = static_cast<ITfCompositionSink*>(this);
    } else {
      return E_NOINTERFACE;
    }
    AddRef();
    return S_OK;
  }

  STDMETHODIMP_(ULONG) AddRef() override {
    return static_cast<ULONG>(InterlockedIncrement(&_ref));
  }

  STDMETHODIMP_(ULONG) Release() override {
    LONG c = InterlockedDecrement(&_ref);
    if (c == 0) delete this;
    return static_cast<ULONG>(c);
  }

  /* ITfCompositionSink */
  STDMETHODIMP OnCompositionTerminated(TfEditCookie, ITfComposition*) override {
    return S_OK;  // 提交后立刻 EndComposition，这里不需要做事
  }

  /* ITfEditSession */
  STDMETHODIMP DoEditSession(TfEditCookie ec) override {
    if (!_ctx || !_text || _len <= 0) return E_FAIL;

    ITfInsertAtSelection* ins = nullptr;
    if (FAILED(_ctx->QueryInterface(IID_ITfInsertAtSelection, reinterpret_cast<void**>(&ins))) || !ins)
      return E_FAIL;

    ITfRange* range = nullptr;
    // TF_IAS_QUERYONLY 的值是 2（1 是 TF_IAS_NOQUERY）；传 1 又给 ppRange 会 E_INVALIDARG。
    HRESULT hr = ins->InsertTextAtSelection(ec, TF_IAS_QUERYONLY, nullptr, 0, &range);
    ins->Release();
    if (FAILED(hr) || !range) return E_FAIL;

    ITfContextComposition* comp_ctx = nullptr;
    if (FAILED(_ctx->QueryInterface(IID_ITfContextComposition,
                                    reinterpret_cast<void**>(&comp_ctx))) ||
        !comp_ctx) {
      range->Release();
      return E_FAIL;
    }

    ITfComposition* comp = nullptr;
    hr = comp_ctx->StartComposition(ec, range, static_cast<ITfCompositionSink*>(this), &comp);
    comp_ctx->Release();
    range->Release();
    if (FAILED(hr) || !comp) return E_FAIL;

    ITfRange* cr = nullptr;
    if (SUCCEEDED(comp->GetRange(&cr)) && cr) {
      cr->SetText(ec, 0, _text, _len);
      cr->Collapse(ec, TF_ANCHOR_END);
      TF_SELECTION sel;
      sel.range = cr;
      sel.style.ase = TF_AE_NONE;
      sel.style.fInterimChar = FALSE;
      _ctx->SetSelection(ec, 1, &sel);
      cr->Release();
    }

    comp->EndComposition(ec);
    comp->Release();
    return S_OK;
  }

 private:
  ~CQuickInsert() {
    if (_text) delete[] _text;
    if (_ctx) _ctx->Release();
  }
  CQuickInsert(const CQuickInsert&) = delete;
  CQuickInsert& operator=(const CQuickInsert&) = delete;

  volatile LONG _ref;
  ITfContext* _ctx;
  WCHAR* _text;
  int _len;
};

}  // namespace

/// Rust 前端调用入口。
///
/// `tid` 传**宿主线程 id**（`GetCurrentThreadId()`），不是进程 id；
/// 传错会导致 `RequestEditSession` 直接 `TS_E_NOLOCK`，表现为静默不写。
extern "C" __declspec(dllexport) BOOL __stdcall WeaselQuickInsert(ITfContext* pContext,
                                                                 LPCWSTR pszText,
                                                                 DWORD tid) {
  if (!pContext || !pszText || !*pszText) return FALSE;

  CQuickInsert* s = new (std::nothrow) CQuickInsert(pContext, pszText);
  if (!s) return FALSE;

  HRESULT hr = E_FAIL;
  HRESULT req = pContext->RequestEditSession(tid, s, TF_ES_SYNC | TF_ES_READWRITE, &hr);
  s->Release();

  return SUCCEEDED(req) && hr == S_OK;
}
