#include "stdafx.h"

#include "Globals.h"
#include "Register.h"
#include "WeaselTSF.h"
#include <VersionHelpers.hpp>

void DllAddRef() {
  InterlockedIncrement(&g_cRefDll);
}

void DllRelease() {
  InterlockedDecrement(&g_cRefDll);
}

class CClassFactory : public IClassFactory {
 public:
  // IUnknown methods
  STDMETHODIMP QueryInterface(REFIID riid, void** ppvObject);
  STDMETHODIMP_(ULONG) AddRef();
  STDMETHODIMP_(ULONG) Release();

  // IClassFactory methods
  STDMETHODIMP CreateInstance(IUnknown* pUnkOuter,
                              REFIID riid,
                              void** ppvObject);
  STDMETHODIMP LockServer(BOOL fLock);
};

STDMETHODIMP CClassFactory::QueryInterface(REFIID riid, void** ppvObject) {
  if (IsEqualIID(riid, IID_IClassFactory) || IsEqualIID(riid, IID_IUnknown)) {
    *ppvObject = this;
    DllAddRef();
    return NOERROR;
  }
  *ppvObject = NULL;
  return E_NOINTERFACE;
}

STDMETHODIMP_(ULONG) CClassFactory::AddRef() {
  DllAddRef();
  return g_cRefDll + 1;
}

STDMETHODIMP_(ULONG) CClassFactory::Release() {
  DllRelease();
  return g_cRefDll + 1;
}

STDMETHODIMP CClassFactory::CreateInstance(IUnknown* pUnkOuter,
                                           REFIID riid,
                                           void** ppvObject) {
  WeaselTSF* pCase;
  HRESULT hr;
  if (ppvObject == NULL)
    return E_INVALIDARG;
  *ppvObject = NULL;
  if (pUnkOuter != NULL)
    return CLASS_E_NOAGGREGATION;
  if ((pCase = new WeaselTSF()) == NULL)
    return E_OUTOFMEMORY;
  hr = pCase->QueryInterface(riid, ppvObject);
  pCase->Release();  // caller still holds ref if hr == S_OK
  return hr;
}

STDMETHODIMP CClassFactory::LockServer(BOOL fLock) {
  if (fLock)
    DllAddRef();
  else
    DllRelease();
  return S_OK;
}

static CClassFactory* g_classFactory = NULL;

static void BuildGlobalObjects() {
  g_classFactory = new CClassFactory();
}

STDAPI DllGetClassObject(REFCLSID rclsid, REFIID riid, void** ppvObject) {
  if (g_classFactory == NULL) {
    EnterCriticalSection(&g_cs);
    if (g_classFactory == NULL)
      BuildGlobalObjects();
    LeaveCriticalSection(&g_cs);
  }
  if (IsEqualIID(riid, IID_IClassFactory) || IsEqualIID(riid, IID_IUnknown)) {
    *ppvObject = g_classFactory;
    DllAddRef();
    return NOERROR;
  }
  *ppvObject = NULL;
  return CLASS_E_CLASSNOTAVAILABLE;
}

STDAPI DllCanUnloadNow() {
  if (g_cRefDll >= 0)
    return S_FALSE;
  return S_OK;
}

STDAPI DllRegisterServer() {
  if (!RegisterServer() || !RegisterProfiles() || !RegisterCategories()) {
    DllUnregisterServer();
    return E_FAIL;
  }
  return S_OK;
}

STDAPI DllUnregisterServer() {
  UnregisterProfiles();
  UnregisterCategories();
  UnregisterServer();
  return S_OK;
}

// ============================================================
// **已停用（2026-11-26 22:10）**
//
// 这段 `WeaselQuickInsert` 导出加入后，C++ 前端出现「无候选窗、按键无反应」——
// 排查指向 `CQuickInsertSession` 里的 `com_ptr`/`std::wstring` 成员在
// `Server.cpp` 这个编译单元里引入了额外的静态初始化/ATL 依赖，影响了
// DllMain 阶段的正常加载。为保证 C++ 前端稳定，整段用 #if 0 停用。
//
// 结论：跨 DLL 上屏这条路暂时搁置。C++ 前端一个 DLL 覆盖所有程序，
// 这是清风/墨奇/水杉/chewing 四个项目共同验证的方向，不再绕路。
// ============================================================
#if 0
namespace {

class CQuickInsertSession : public ITfEditSession,
                            public ITfCompositionSink {
 public:
  CQuickInsertSession(ITfContext* ctx, const std::wstring& text)
      // com_ptr 的拷贝构造本身就会 AddRef —— 不要再手写 `_ctx->AddRef()`，
      // 那个名字会解析到 ATL 的 _NoAddRefReleaseOnCComPtr（private），报 C2248。
      : _ctx(ctx), _text(text) {}

  STDMETHODIMP QueryInterface(REFIID riid, void** ppv) override {
    if (riid == IID_IUnknown || riid == IID_ITfEditSession) {
      *ppv = static_cast<ITfEditSession*>(this);
      InterlockedIncrement(&_ref);
      return S_OK;
    }
    // **必须应答 ITfCompositionSink**：StartComposition 传 NULL 会失败
    // （chewing 源码里明确注记过这个反直觉行为）
    if (riid == IID_ITfCompositionSink) {
      *ppv = static_cast<ITfCompositionSink*>(this);
      InterlockedIncrement(&_ref);
      return S_OK;
    }
    *ppv = nullptr;
    return E_NOINTERFACE;
  }
  STDMETHODIMP_(ULONG) AddRef() override {
    return static_cast<ULONG>(InterlockedIncrement(&_ref));
  }

  // ITfCompositionSink：提交后立刻 EndComposition，这里不需要做事
  STDMETHODIMP OnCompositionTerminated(TfEditCookie,
                                       ITfComposition*) override {
    return S_OK;
  }
  STDMETHODIMP_(ULONG) Release() override {
    ULONG c = InterlockedDecrement(&_ref);
    if (c == 0) delete this;
    return c;
  }

  STDMETHODIMP DoEditSession(TfEditCookie ec) override {
    com_ptr<ITfInsertAtSelection> ins;
    if (FAILED(_ctx->QueryInterface(IID_ITfInsertAtSelection, (void**)&ins)))
      return E_FAIL;
    com_ptr<ITfRange> range;
    if (FAILED(ins->InsertTextAtSelection(ec, TF_IAS_QUERYONLY, NULL, 0,
                                          &range)))
      return E_FAIL;

    com_ptr<ITfContextComposition> compCtx;
    if (FAILED(
            _ctx->QueryInterface(IID_ITfContextComposition, (void**)&compCtx)))
      return E_FAIL;
    com_ptr<ITfComposition> comp;
    // **sink 传 this**，不能传 nullptr（见类注释）
    if (FAILED(compCtx->StartComposition(
            ec, range, static_cast<ITfCompositionSink*>(this), &comp)) ||
        !comp)
      return E_FAIL;

    com_ptr<ITfRange> cr;
    if (SUCCEEDED(comp->GetRange(&cr)) && cr) {
      cr->SetText(ec, 0, _text.c_str(), (LONG)_text.length());
      cr->Collapse(ec, TF_ANCHOR_END);
      TF_SELECTION sel;
      sel.range = cr;
      sel.style.ase = TF_AE_NONE;
      sel.style.fInterimChar = FALSE;
      _ctx->SetSelection(ec, 1, &sel);
    }
    comp->EndComposition(ec);
    return S_OK;
  }

 private:
  volatile LONG _ref = 1;
  com_ptr<ITfContext> _ctx;
  std::wstring _text;
};

}  // namespace

extern "C" __declspec(dllexport) BOOL __stdcall WeaselQuickInsert(
    ITfContext* pContext, LPCWSTR pszText, DWORD tid) {
  if (!pContext || !pszText) return FALSE;
  auto* s = new (std::nothrow) CQuickInsertSession(pContext, pszText);
  if (!s) return FALSE;
  HRESULT hr = E_FAIL;
  pContext->RequestEditSession(tid, s, TF_ES_SYNC | TF_ES_READWRITE, &hr);
  s->Release();
  return SUCCEEDED(hr) && hr == S_OK;
}

#endif  // 停用 WeaselQuickInsert（见上方说明）
