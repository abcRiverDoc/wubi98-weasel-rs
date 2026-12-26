// il_probe.c —— 打印进程的完整性级别（UIPI 诊断）。
//
// 为什么需要它：命名管道默认 DACL 不允许「低完整性」进程连「高完整性」
// 服务端创建的管道。如果 WeaselServer.exe 是被管理员脚本 start 起来的
// （High 完整性），普通应用（notepad / explorer，Medium 完整性）就
// CreateFile 失败 → WeaselTSF::_EnsureServerConnected() 判服务断开
// → 前端把每个按键都透传（打出来是英文字母）。
//
// 用法：il_probe.exe [pid ...]   不带 pid 时只报告自己
#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>
#include <windows.h>

static const char* il_name(DWORD rid) {
  if (rid < 0x1000) return "Untrusted";
  if (rid < 0x2000) return "Low";
  if (rid < 0x3000) return "Medium";
  if (rid < 0x4000) return "High (管理员)";
  if (rid < 0x5000) return "System";
  return "Protected";
}

static void report(const char* tag, DWORD pid) {
  HANDLE h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
  if (!h) { printf("  %-22s PID=%-7lu 打不开 (%lu)\n", tag, pid, GetLastError()); return; }
  HANDLE tok = NULL;
  if (!OpenProcessToken(h, TOKEN_QUERY, &tok)) {
    printf("  %-22s PID=%-7lu 无 token (%lu)\n", tag, pid, GetLastError());
    CloseHandle(h); return;
  }
  DWORD need = 0;
  GetTokenInformation(tok, TokenIntegrityLevel, NULL, 0, &need);
  TOKEN_MANDATORY_LABEL* lbl = (TOKEN_MANDATORY_LABEL*)malloc(need ? need : 1);
  DWORD rid = 0;
  if (need && GetTokenInformation(tok, TokenIntegrityLevel, lbl, need, &need)) {
    PSID sid = lbl->Label.Sid;
    rid = *GetSidSubAuthority(sid, (DWORD)(*GetSidSubAuthorityCount(sid) - 1));
  }
  DWORD elev = 0; DWORD sz = sizeof(elev);
  GetTokenInformation(tok, TokenElevation, &elev, sz, &sz);
  printf("  %-22s PID=%-7lu IL=0x%04lX %-16s Elevated=%lu\n",
         tag, pid, rid, il_name(rid), elev);
  free(lbl);
  CloseHandle(tok);
  CloseHandle(h);
}

int main(int argc, char** argv) {
  SetConsoleOutputCP(CP_UTF8);
  printf("-- 完整性级别（Medium=普通应用，High=管理员） --\n");
  report("本探针", GetCurrentProcessId());
  for (int i = 1; i < argc; i++) {
    char buf[64]; snprintf(buf, sizeof(buf), "参数%s", argv[i]);
    report(buf, (DWORD)strtoul(argv[i], NULL, 10));
  }
  printf("\n-- 前台窗口所属进程 --\n");
  HWND hw = GetForegroundWindow();
  DWORD pid = 0;
  GetWindowThreadProcessId(hw, &pid);
  report("前台进程", pid);
  return 0;
}
