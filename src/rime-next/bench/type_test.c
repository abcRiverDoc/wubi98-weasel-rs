// type_test.c —— 端到端验证：开记事本、模拟真实按键、读回内容
//
// 为什么要模拟真实按键：TSF 只对真实键盘输入（SendInput）走输入法管线，
// 直接发 WM_CHAR / SetWindowText 不会触发，测不出问题。
//
// 判读：
//   记事本里出现 "wq"（两个字母） -> 输入法没接管（TSF 未激活 / Activate 失败）
//   出现中文候选或 "你"           -> 输入法正常工作
//
// 用法：type_test.exe [文本，默认 wq]
#include <stdio.h>
#include <stdlib.h>
#include <stdarg.h>
#include <string.h>
#include <windows.h>
#include <psapi.h>

static void say(const char* fmt, ...) {
  va_list ap;
  va_start(ap, fmt);
  vprintf(fmt, ap);
  va_end(ap);
  printf("\n");
  fflush(stdout);
}

static BOOL CALLBACK find_edit(HWND h, LPARAM p) {
  wchar_t cls[64] = {0};
  GetClassNameW(h, cls, 64);
  if (wcscmp(cls, L"Edit") == 0) {
    *(HWND*)p = h;
    return FALSE;
  }
  return TRUE;
}

// 关键诊断：TSF 把 weasel.dll 加载进某个进程 ≠ 该线程的 TIP 被 Activate。
// 直接看真正要打字的目标进程里有没有前端模块。
static void probe_tsf(DWORD pid) {
  HANDLE h = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, FALSE, pid);
  if (!h) { say("  [模块] 打不开进程: %lu", GetLastError()); return; }
  HMODULE mods[1024]; DWORD need = 0;
  if (EnumProcessModules(h, mods, sizeof(mods), &need)) {
    int n = (int)(need / sizeof(HMODULE)), found = 0;
    for (int i = 0; i < n; i++) {
      wchar_t name[MAX_PATH] = {0};
      if (GetModuleFileNameExW(h, mods[i], name, MAX_PATH)) {
        const wchar_t* base = wcsrchr(name, L'\\');
        base = base ? base + 1 : name;
        if (_wcsicmp(base, L"weasel.dll") == 0) {
          say("  [模块] 已加载 TSF 前端 weasel.dll"); found = 1;
        }
      }
    }
    if (!found) say("  [模块] >>> 未加载 weasel.dll：这个窗口里小狼毫没被 Activate");
    say("  [模块] 模块总数 %d", n);
  }
  CloseHandle(h);
}

int main(int argc, char** argv) {
  SetConsoleOutputCP(CP_UTF8);
  const char* text = argc > 1 ? argv[1] : "wq";

  // 1) 启动记事本
  STARTUPINFOW si = {sizeof(si)};
  PROCESS_INFORMATION pi = {0};
  wchar_t cmd[] = L"notepad.exe";
  if (!CreateProcessW(NULL, cmd, NULL, NULL, FALSE, 0, NULL, NULL, &si, &pi)) {
    say("CreateProcess 失败: %lu", GetLastError());
    return 2;
  }
  say("[1] 记事本 PID=%lu", pi.dwProcessId);

  // 2) 等主窗口
  HWND wnd = NULL;
  for (int i = 0; i < 100 && !wnd; i++) {
    Sleep(100);
    struct { DWORD pid; HWND h; } ctx = {pi.dwProcessId, NULL};
    EnumWindows(
        [](HWND h, LPARAM p) -> BOOL {
          auto* c = (decltype(&ctx))p;
          DWORD pid = 0;
          GetWindowThreadProcessId(h, &pid);
          if (pid == c->pid && IsWindowVisible(h)) {
            c->h = h;
            return FALSE;
          }
          return TRUE;
        },
        (LPARAM)&ctx);
    wnd = ctx.h;
  }
  if (!wnd) {
    say("没等到记事本窗口");
    return 2;
  }
  say("[2] 窗口句柄 0x%p", wnd);
  probe_tsf(pi.dwProcessId);

  // 3) 抢前台（AttachThreadInput 才能可靠 SetForegroundWindow）
  DWORD fg_tid = GetWindowThreadProcessId(GetForegroundWindow(), NULL);
  DWORD my_tid = GetCurrentThreadId();
  AttachThreadInput(my_tid, fg_tid, TRUE);
  SetForegroundWindow(wnd);
  SetFocus(wnd);
  AttachThreadInput(my_tid, fg_tid, FALSE);
  Sleep(600);
  say("[3] 已置前");

  // 4) 模拟真实按键
  say("[4] 输入 \"%s\"", text);
  // 必须用虚拟键码：KEYEVENTF_UNICODE 是"直接注入字符"，会绕过输入法管线，
  // 测出来永远是原始字母，等于没测。
  for (const char* p = text; *p; ++p) {
    SHORT vk = VkKeyScanA(*p);
    INPUT in[2] = {0};
    in[0].type = INPUT_KEYBOARD;
    in[0].ki.wVk = (WORD)(vk & 0xFF);
    in[0].ki.wScan = (WORD)MapVirtualKeyW(vk & 0xFF, MAPVK_VK_TO_VSC);
    in[0].ki.dwFlags = 0;
    in[1] = in[0];
    in[1].ki.dwFlags = KEYEVENTF_KEYUP;
    SendInput(2, in, sizeof(INPUT));
    Sleep(150);
  }
  Sleep(700);
  // 发空格提交第一候选：如果输入法在工作，记事本里会出现中文；
  // 没接管的话只会多一个空格。
  INPUT sp[2] = {0};
  sp[0].type = INPUT_KEYBOARD;
  sp[0].ki.wVk = VK_SPACE;
  sp[1] = sp[0];
  sp[1].ki.dwFlags = KEYEVENTF_KEYUP;
  SendInput(2, sp, sizeof(INPUT));
  Sleep(600);

  // 5) 读回内容：Win11 记事本用 RichEditD2D / UWP XAML，既没有 "Edit" 子窗口，
  //    GetWindowTextW 跨进程也拿不到文本。只能走剪贴板（Ctrl+A / Ctrl+C）。
  const auto tap = [](WORD vk) {
    INPUT in[2] = {0};
    in[0].type = INPUT_KEYBOARD; in[0].ki.wVk = vk;
    in[1] = in[0]; in[1].ki.dwFlags = KEYEVENTF_KEYUP;
    SendInput(2, in, sizeof(INPUT));
  };
  INPUT ctrl[2] = {0};
  ctrl[0].type = INPUT_KEYBOARD; ctrl[0].ki.wVk = VK_CONTROL;
  ctrl[1] = ctrl[0]; ctrl[1].ki.dwFlags = KEYEVENTF_KEYUP;
  SendInput(1, ctrl, sizeof(INPUT));   // Ctrl down
  tap('A'); tap('C');
  SendInput(1, &ctrl[1], sizeof(INPUT)); // Ctrl up
  Sleep(400);

  wchar_t buf[512] = {0};
  if (OpenClipboard(NULL)) {
    HANDLE hd = GetClipboardData(CF_UNICODETEXT);
    if (hd) {
      const wchar_t* t = (const wchar_t*)GlobalLock(hd);
      if (t) { wcsncpy_s(buf, 512, t, _TRUNCATE); GlobalUnlock(hd); }
    }
    CloseClipboard();
  }

  int n = WideCharToMultiByte(CP_UTF8, 0, buf, -1, NULL, 0, NULL, NULL);
  char* u = (char*)malloc(n > 0 ? n : 1);
  if (n > 0) WideCharToMultiByte(CP_UTF8, 0, buf, -1, u, n, NULL, NULL);

  say("[5] 记事本内容 = \"%s\"", u ? u : "");

  // 6) 判读
  if (u && strcmp(u, text) == 0) {
    say("\n>>> 结果是原始字母：输入法没接管（TSF 未激活或 Activate 失败）");
  } else if (u && u[0]) {
    say("\n>>> 内容变了：输入法在工作（请人工确认是否是候选/中文）");
  } else {
    say("\n>>> 记事本为空：可能焦点没抢到，或按键被吞");
  }

  // 7) 关掉（不保存）
  PostMessageW(wnd, WM_CLOSE, 0, 0);
  Sleep(500);
  HWND dlg = FindWindowW(L"#32770", NULL);
  if (dlg) {
    HWND no = GetDlgItem(dlg, 7);  // "否"
    if (no) PostMessageW(dlg, WM_COMMAND, IDNO, 0);
  }
  free(u);
  return 0;
}
