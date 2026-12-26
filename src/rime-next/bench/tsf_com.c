// tsf_com.c —— 测 TSF 前端能不能被实例化
//
// 打字出字母 = 输入法没激活。激活的第一步是 COM 创建
// `ITfTextInputProcessor`，走的是 weasel.dll 导出的 DllGetClassObject。
// 这一步失败会给出确切 HRESULT，比在注册表里猜有效得多。
//
// 用法：tsf_com.exe
#include <stdio.h>
#include <stdarg.h>
#include <windows.h>
#include <objbase.h>

static void say(const char* fmt, ...) {
  va_list ap;
  va_start(ap, fmt);
  vprintf(fmt, ap);
  va_end(ap);
  printf("\n");
  fflush(stdout);
}

static const char* hr_name(HRESULT hr) {
  switch (hr) {
    case S_OK: return "S_OK";
    case REGDB_E_CLASSNOTREG: return "REGDB_E_CLASSNOTREG (CLSID 没注册)";
    case CLASS_E_CLASSNOTAVAILABLE: return "CLASS_E_CLASSNOTAVAILABLE (DLL 没导出该类)";
    case E_NOINTERFACE: return "E_NOINTERFACE";
    case E_FAIL: return "E_FAIL";
    case E_OUTOFMEMORY: return "E_OUTOFMEMORY";
    case CO_E_ERRORINDLL: return "CO_E_ERRORINDLL (DllMain 失败)";
    case REGDB_E_IIDNOTREG: return "REGDB_E_IIDNOTREG";
    default: return "其它";
  }
}

int main(void) {
  SetConsoleOutputCP(CP_UTF8);
  CoInitializeEx(NULL, COINIT_APARTMENTTHREADED);

  const wchar_t* clsid_str = L"{A3F4CDED-B1E9-41EE-9CA6-7B4D0DE6CB0A}";
  CLSID clsid;
  HRESULT hr = CLSIDFromString(clsid_str, &clsid);
  say("[0] CLSIDFromString -> 0x%08lX", (unsigned long)hr);
  if (FAILED(hr)) return 2;

  // 1) 直接从 DLL 里取类工厂（绕过 COM 注册，只看 DLL 本身行不行）
  say("\n[1] LoadLibrary(C:\\Windows\\system32\\weasel.dll)");
  HMODULE mod = LoadLibraryW(L"C:\\Windows\\system32\\weasel.dll");
  if (!mod) {
    say("    失败，GetLastError=%lu  >>> DLL 或它的依赖加载不了", GetLastError());
  } else {
    say("    OK");
    typedef HRESULT(WINAPI * Fn)(REFCLSID, REFIID, void**);
    Fn get_class = (Fn)GetProcAddress(mod, "DllGetClassObject");
    if (!get_class) {
      say("    没有导出 DllGetClassObject >>> 这不是 TSF 的实现 DLL");
    } else {
      IClassFactory* cf = NULL;
      hr = get_class(clsid, IID_IClassFactory, (void**)&cf);
      say("    DllGetClassObject -> 0x%08lX (%s)", (unsigned long)hr, hr_name(hr));
      if (SUCCEEDED(hr) && cf) {
        IUnknown* obj = NULL;
        HRESULT hr2 = cf->CreateInstance(NULL, IID_IUnknown, (void**)&obj);
        say("    CreateInstance  -> 0x%08lX (%s)", (unsigned long)hr2, hr_name(hr2));
        if (SUCCEEDED(hr2) && obj) {
          say("    >>> DLL 能正常实例化：前端本体没问题");
          obj->Release();
        }
        cf->Release();
      }
    }
  }

  // 2) 走正常 COM 路径（会看注册表里的 InprocServer32）
  say("\n[2] CoGetClassObject(CLSCTX_INPROC_SERVER)");
  IClassFactory* cf2 = NULL;
  hr = CoGetClassObject(clsid, CLSCTX_INPROC_SERVER, NULL, IID_IClassFactory,
                        (void**)&cf2);
  say("    -> 0x%08lX (%s)", (unsigned long)hr, hr_name(hr));
  if (SUCCEEDED(hr) && cf2) {
    IUnknown* obj = NULL;
    HRESULT hr2 = cf2->CreateInstance(NULL, IID_IUnknown, (void**)&obj);
    say("    CreateInstance -> 0x%08lX (%s)", (unsigned long)hr2, hr_name(hr2));
    if (SUCCEEDED(hr2) && obj) {
      say("    >>> COM 注册 + 实例化都正常");
      obj->Release();
    }
    cf2->Release();
  }

  CoUninitialize();
  return 0;
}
