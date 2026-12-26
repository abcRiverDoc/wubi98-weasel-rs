// tsf_activate.cpp —— 诊断并强制激活小狼毫的 TSF 语言配置。
//
// 背景：注册表里 TIP 已注册、Enable=1、LanguageProfile 存在、语言列表里也排第一，
// 但打字仍是原始字母。注册表 ≠ 运行时状态：TSF 的"当前激活 profile"由
// ITfInputProcessorProfiles 管理，必须直接问它、并用 ActivateLanguageProfile 切换。
//
// 用法：
//   tsf_activate.exe                         只诊断
//   tsf_activate.exe <CLSID> <PROFILE_GUID>  诊断 + 强制激活
#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>
#include <stdarg.h>
#include <windows.h>
#include <msctf.h>
#include <objbase.h>

static void say(const char* fmt, ...) {
  va_list ap; va_start(ap, fmt); vprintf(fmt, ap); va_end(ap);
  fputc('\n', stdout); fflush(stdout);
}
static const char* gs(const GUID& g) {
  static char b[4][64]; static int k = 0;
  char* o = b[(k++) & 3];
  sprintf_s(o, 64, "{%08lX-%04X-%04X-%02X%02X-%02X%02X%02X%02X%02X%02X}",
            (unsigned long)g.Data1, g.Data2, g.Data3,
            g.Data4[0], g.Data4[1], g.Data4[2], g.Data4[3],
            g.Data4[4], g.Data4[5], g.Data4[6], g.Data4[7]);
  return o;
}
static int parse_guid(const char* a, GUID* g) {
  wchar_t w[128];
  MultiByteToWideChar(CP_ACP, 0, a, -1, w, 128);
  return SUCCEEDED(CLSIDFromString(w, g));
}

int main(int argc, char** argv) {
  HRESULT hr = CoInitializeEx(NULL, COINIT_APARTMENTTHREADED);
  if (FAILED(hr)) { say("CoInitializeEx 失败 0x%08lX", hr); return 2; }

  ITfInputProcessorProfiles* p = NULL;
  hr = CoCreateInstance(CLSID_TF_InputProcessorProfiles, NULL,
                        CLSCTX_INPROC_SERVER, IID_ITfInputProcessorProfiles,
                        (void**)&p);
  if (FAILED(hr)) { say("拿不到 ITfInputProcessorProfiles: 0x%08lX", hr); CoUninitialize(); return 2; }

  LANGID cur = 0;
  hr = p->GetCurrentLanguage(&cur);
  say("当前输入语言: hr=0x%08lX  LANG=0x%04X", hr, cur);

  say("\n-- 0x0804 下枚举到的 LanguageProfile --");
  IEnumTfLanguageProfiles* en = NULL;
  hr = p->EnumLanguageProfiles(0x0804, &en);
  if (SUCCEEDED(hr) && en) {
    TF_LANGUAGEPROFILE lp; ULONG got = 0; int i = 0;
    while (SUCCEEDED(en->Next(1, &lp, &got)) && got) {
      BSTR desc = NULL;
      hr = p->GetLanguageProfileDescription(lp.clsid, lp.langid, lp.guidProfile, &desc);
      char d[256] = {0};
      if (SUCCEEDED(hr) && desc) {
        WideCharToMultiByte(CP_UTF8, 0, desc, -1, d, sizeof(d), NULL, NULL);
        SysFreeString(desc);
      }
      BOOL enabled = FALSE;
      p->IsEnabledLanguageProfile(lp.clsid, lp.langid, lp.guidProfile, &enabled);
      say("  [%d] clsid=%s prof=%s active=%d enabled=%d  desc=\"%s\"",
          i++, gs(lp.clsid), gs(lp.guidProfile),
          lp.fActive ? 1 : 0, enabled ? 1 : 0, d);
    }
    en->Release();
  } else {
    say("  EnumLanguageProfiles 失败 0x%08lX", hr);
  }

  if (argc >= 3) {
    CLSID c; GUID pg;
    if (!parse_guid(argv[1], &c) || !parse_guid(argv[2], &pg)) {
      say("\n[FAIL] GUID 解析失败");
    } else {
      const LANGID lg = 0x0804;
      say("\n-- 强制激活 %s / %s / 0x%04X --", gs(c), gs(pg), lg);
      hr = p->ChangeCurrentLanguage(lg);
      say("ChangeCurrentLanguage  -> 0x%08lX", hr);
      hr = p->EnableLanguageProfile(c, lg, pg, TRUE);
      say("EnableLanguageProfile  -> 0x%08lX", hr);
      hr = p->EnableLanguageProfileByDefault(c, lg, pg, TRUE);
      say("EnableByDefault        -> 0x%08lX", hr);
      hr = p->SetDefaultLanguageProfile(lg, c, pg);
      say("SetDefaultLanguageProfile -> 0x%08lX", hr);
      hr = p->ActivateLanguageProfile(c, lg, pg);
      say("ActivateLanguageProfile-> 0x%08lX %s", hr,
          SUCCEEDED(hr) ? "(成功)" : "(失败)");

      LANGID l2 = 0; GUID p2 = GUID_NULL;
      hr = p->GetActiveLanguageProfile(c, &l2, &p2);
      say("GetActiveLanguageProfile: hr=0x%08lX LANG=0x%04X PROFILE=%s",
          hr, l2, gs(p2));
      p->GetCurrentLanguage(&l2);
      say("当前输入语言(再次)= 0x%04X", l2);
      if (SUCCEEDED(hr) && p2 == pg)
        say(">>> [OK] 小狼毫已是当前激活的输入法");
      else
        say(">>> [!] 仍未激活，需检查 TSF 会话/注册");
    }
  }

  p->Release();
  CoUninitialize();
  return 0;
}
