// tsf_compartment.cpp —— 读取/强制打开 TSF 的"键盘开关" compartment。
//
// WeaselTSF::KeyEventSink.cpp 的 _ProcessKeyEvent 第一句：
//   if ((_isToOpenClose && !_IsKeyboardOpen()) || _IsKeyboardDisabled())
//        { *pfEaten = FALSE; return; }   // 连 Echo 都不发，按键全部透传
// WeaselSetup 默认把 ToggleImeOnOpenClose 写成 "yes"，于是
// GUID_COMPARTMENT_KEYBOARD_OPENCLOSE 一旦是 VT_EMPTY/0，打字就只剩原始字母。
// 这里把它显式设成 1，并把 KEYBOARD_DISABLED 清成 0。
#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <windows.h>
#include <msctf.h>
#include <objbase.h>

static void dump(const char* tag, ITfCompartment* c) {
  VARIANT v; VariantInit(&v);
  HRESULT hr = c->GetValue(&v);
  printf("  %-24s GetValue hr=0x%08lX  vt=%d  lVal=%ld\n",
         tag, hr, (int)v.vt, (v.vt == VT_I4) ? (long)v.lVal : -1);
  VariantClear(&v);
}

int main(int argc, char** argv) {
  int do_set = (argc > 1 && strcmp(argv[1], "set") == 0);
  HRESULT hr = CoInitializeEx(NULL, COINIT_APARTMENTTHREADED);
  if (FAILED(hr)) { printf("CoInitializeEx 0x%08lX\n", hr); return 2; }

  ITfThreadMgr* tm = NULL;
  hr = CoCreateInstance(CLSID_TF_ThreadMgr, NULL, CLSCTX_INPROC_SERVER,
                        IID_ITfThreadMgr, (void**)&tm);
  if (FAILED(hr)) { printf("ThreadMgr 0x%08lX\n", hr); CoUninitialize(); return 2; }
  TfClientId cid = 0;
  hr = tm->Activate(&cid);
  printf("ThreadMgr::Activate hr=0x%08lX clientId=%lu\n", hr, (unsigned long)cid);

  ITfCompartmentMgr* cm = NULL;
  hr = tm->QueryInterface(IID_ITfCompartmentMgr, (void**)&cm);
  if (FAILED(hr)) { printf("CompartmentMgr 0x%08lX\n", hr); tm->Release(); CoUninitialize(); return 2; }

  printf("\n-- 修改前 --\n");
  ITfCompartment* oc = NULL;
  if (SUCCEEDED(cm->GetCompartment(GUID_COMPARTMENT_KEYBOARD_OPENCLOSE, &oc))) {
    dump("KEYBOARD_OPENCLOSE", oc);
    if (do_set) {
      VARIANT nv; VariantInit(&nv);
      nv.vt = VT_I4; nv.lVal = 1;
      hr = oc->SetValue(cid, &nv);
      printf("  SetValue(1) -> 0x%08lX %s\n", hr, SUCCEEDED(hr) ? "OK" : "FAIL");
      VariantClear(&nv);
    }
    oc->Release();
  } else printf("  KEYBOARD_OPENCLOSE 取不到\n");

  ITfCompartment* dc = NULL;
  if (SUCCEEDED(cm->GetCompartment(GUID_COMPARTMENT_KEYBOARD_DISABLED, &dc))) {
    dump("KEYBOARD_DISABLED", dc);
    if (do_set) {
      VARIANT nv; VariantInit(&nv);
      nv.vt = VT_I4; nv.lVal = 0;
      hr = dc->SetValue(cid, &nv);
      printf("  SetValue(0) -> 0x%08lX %s\n", hr, SUCCEEDED(hr) ? "OK" : "FAIL");
      VariantClear(&nv);
    }
    dc->Release();
  } else printf("  KEYBOARD_DISABLED 取不到\n");

  if (do_set) {
    printf("\n-- 修改后 --\n");
    if (SUCCEEDED(cm->GetCompartment(GUID_COMPARTMENT_KEYBOARD_OPENCLOSE, &oc))) {
      dump("KEYBOARD_OPENCLOSE", oc); oc->Release();
    }
  } else {
    printf("\n(只读模式；加参数 set 可强制打开)\n");
  }

  cm->Release();
  tm->Deactivate();
  tm->Release();
  CoUninitialize();
  return 0;
}
