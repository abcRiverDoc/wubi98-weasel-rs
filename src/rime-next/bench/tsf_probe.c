// tsf_probe.c —— 查「小狼毫的 TSF 前端到底有没有被激活」
//
// 打字没反应时最需要区分两件事：
//   A. 输入法框架根本没激活（前台进程没加载 weasel.dll）→ 用户在别的输入法上
//   B. 框架激活了，但服务端没响应（加载了 weasel.dll 却出不来候选）
// 这个程序把两者分开：枚举进程模块，看谁加载了 weasel.dll。
//
// 用法：tsf_probe.exe
#include <stdio.h>
#include <windows.h>
#include <psapi.h>

static void print_foreground(void) {
  HWND h = GetForegroundWindow();
  DWORD pid = 0;
  GetWindowThreadProcessId(h, &pid);
  wchar_t title[512] = {0};
  GetWindowTextW(h, title, 512);
  wprintf(L"前台窗口 : 「%ls」\n", title);
  wprintf(L"进程 PID : %lu\n", pid);

  HANDLE proc = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, FALSE, pid);
  if (!proc) {
    wprintf(L"  (无法打开进程，权限不足)\n");
    return;
  }
  HMODULE mods[1024];
  DWORD need = 0;
  if (EnumProcessModules(proc, mods, sizeof(mods), &need)) {
    int n = (int)(need / sizeof(HMODULE));
    int found = 0;
    for (int i = 0; i < n; i++) {
      wchar_t name[MAX_PATH] = {0};
      if (GetModuleFileNameExW(proc, mods[i], name, MAX_PATH)) {
        const wchar_t* base = wcsrchr(name, L'\\');
        base = base ? base + 1 : name;
        if (_wcsicmp(base, L"weasel.dll") == 0 ||
            _wcsicmp(base, L"weaselx64.dll") == 0) {
          wprintf(L"  >>> 已加载 TSF 前端: %ls\n", name);
          found = 1;
        }
      }
    }
    if (!found)
      wprintf(L"  >>> 未加载 weasel.dll —— 小狼毫在这个窗口里没被激活\n");
    wprintf(L"  模块数 %d\n", n);
  }
  CloseHandle(proc);
}

int main(void) {
  SetConsoleOutputCP(CP_UTF8);
  print_foreground();

  wprintf(L"\n---- 全系统加载了 weasel.dll 的进程 ----\n");
  DWORD pids[2048];
  DWORD got = 0;
  if (EnumProcesses(pids, sizeof(pids), &got)) {
    int n = (int)(got / sizeof(DWORD));
    int any = 0;
    for (int i = 0; i < n; i++) {
      if (pids[i] == 0)
        continue;
      HANDLE proc =
          OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, FALSE, pids[i]);
      if (!proc)
        continue;
      HMODULE mods[1024];
      DWORD need = 0;
      if (EnumProcessModules(proc, mods, sizeof(mods), &need)) {
        int m = (int)(need / sizeof(HMODULE));
        for (int k = 0; k < m; k++) {
          wchar_t name[MAX_PATH] = {0};
          if (GetModuleFileNameExW(proc, mods[k], name, MAX_PATH)) {
            const wchar_t* base = wcsrchr(name, L'\\');
            base = base ? base + 1 : name;
            if (_wcsicmp(base, L"weasel.dll") == 0 ||
                _wcsicmp(base, L"weaselx64.dll") == 0) {
              wchar_t pname[MAX_PATH] = {0};
              GetModuleBaseNameW(proc, NULL, pname, MAX_PATH);
              wprintf(L"  %-28ls PID %-6lu %ls\n", pname, pids[i], name);
              any = 1;
              break;
            }
          }
        }
      }
      CloseHandle(proc);
    }
    if (!any) wprintf(L"  (没有任何进程加载 weasel.dll)\n");
  }
  return 0;
}
