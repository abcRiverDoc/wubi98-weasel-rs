// pipe_probe.c —— 直接按 Weasel 的 IPC 协议问服务端一句话
//
// 目的：把「服务端到底能不能处理请求」和「TSF 客户端有没有在发请求」分开。
//   * 探针拿到非 0 session_id  -> 服务端正常，问题 100% 在 TSF 前端（没激活/没连）
//   * 探针超时或拿到 0         -> 服务端 handler 有问题（和引擎有关）
//
// 协议（include/WeaselIPC.h）：
//   struct PipeMessage { DWORD Msg; DWORD wParam; DWORD lParam; };   // 12 字节
//   enum { WEASEL_IPC_ECHO = WM_APP+1, WEASEL_IPC_START_SESSION, ... };
//   响应是一个 DWORD（session_id）。
//
// 用法：pipe_probe.exe [用户名]
#include <stdio.h>
#include <stdlib.h>
#include <stdarg.h>
#include <windows.h>

#define WEASEL_IPC_ECHO (WM_APP + 1)
#define WEASEL_IPC_START_SESSION (WM_APP + 2)
#define WEASEL_IPC_END_SESSION (WM_APP + 3)

#pragma pack(push, 4)
typedef struct {
  DWORD Msg;
  DWORD wParam;
  DWORD lParam;
} PipeMessage;
#pragma pack(pop)

// wprintf 在 UTF-8 代码页下会丢中文（按 ANSI 走字节流），统一走这个。
static void say(const wchar_t* fmt, ...) {
  wchar_t buf[2048];
  va_list ap;
  va_start(ap, fmt);
  _vsnwprintf_s(buf, 2048, _TRUNCATE, fmt, ap);
  va_end(ap);
  int n = WideCharToMultiByte(CP_UTF8, 0, buf, -1, NULL, 0, NULL, NULL);
  if (n > 1) {
    char* u = (char*)malloc(n);
    WideCharToMultiByte(CP_UTF8, 0, buf, -1, u, n, NULL, NULL);
    fwrite(u, 1, n - 1, stdout);
    free(u);
  }
  fputc('\n', stdout);
  fflush(stdout);
}

static HANDLE open_pipe(const wchar_t* name) {
  HANDLE h = CreateFileW(name, GENERIC_READ | GENERIC_WRITE, 0, NULL,
                         OPEN_EXISTING, 0, NULL);
  if (h == INVALID_HANDLE_VALUE) {
    say(L"  CreateFile 失败: %ls  错误 %lu\n", name, GetLastError());
    return INVALID_HANDLE_VALUE;
  }
  DWORD mode = PIPE_READMODE_MESSAGE;
  if (!SetNamedPipeHandleState(h, &mode, NULL, NULL)) {
    say(L"  SetNamedPipeHandleState 失败: %lu\n", GetLastError());
    CloseHandle(h);
    return INVALID_HANDLE_VALUE;
  }
  return h;
}

static int transact(HANDLE h, DWORD cmd, DWORD wp, DWORD lp, DWORD* out) {
  PipeMessage m = {cmd, wp, lp};
  DWORD wrote = 0;
  if (!WriteFile(h, &m, sizeof(m), &wrote, NULL)) {
    say(L"    写入失败: %lu\n", GetLastError());
    return 0;
  }
  // 服务端对 START_SESSION 会回一整块（PipeMessage + 数据），只读 4 字节会
  // 拿到 ERROR_MORE_DATA(234)。这里读到 4KB 缓冲，取前 4 字节当返回值。
  static char buf[4096];
  DWORD got = 0;
  if (!ReadFile(h, buf, sizeof(buf), &got, NULL)) {
    DWORD err = GetLastError();
    if (err != ERROR_MORE_DATA) {
      say(L"    读取失败: %lu（服务端没回包）\n", err);
      return 0;
    }
  }
  if (got < sizeof(DWORD)) {
    say(L"    回包只有 %lu 字节\n", got);
    return 0;
  }
  memcpy(out, buf, sizeof(DWORD));
  say(L"    回包 %lu 字节，首字段 %lu\n", got, *out);
  return 1;
}

int main(int argc, char** argv) {
  SetConsoleOutputCP(CP_UTF8);
  wchar_t user[256] = {0};
  if (argc > 1) {
    MultiByteToWideChar(CP_ACP, 0, argv[1], -1, user, 256);
  } else {
    DWORD n = 256;
    if (!GetUserNameW(user, &n)) wcscpy_s(user, 256, L"");
  }

  wchar_t name[512];
  swprintf_s(name, 512, L"\\\\.\\pipe\\%ls\\WeaselNamedPipe", user);
  say(L"管道: %ls\n", name);

  HANDLE h = open_pipe(name);
  if (h == INVALID_HANDLE_VALUE) return 2;

  DWORD res = 0;

  say(L"[1] ECHO ...\n");
  if (transact(h, WEASEL_IPC_ECHO, 0, 0, &res))
    say(L"    服务端回了 %lu —— 管道通路正常\n", res);
  else
    say(L"    ECHO 无响应\n");

  say(L"[2] START_SESSION ...\n");
  if (transact(h, WEASEL_IPC_START_SESSION, 0, 0, &res)) {
    say(L"    session_id = %lu", res);
    if (res) say(L"  >>> 服务端能建会话，引擎侧完全正常\n");
    else say(L"  >>> 服务端返回 0：建会话失败（问题在引擎/部署）\n");
  } else {
    say(L"    无响应 >>> 服务端 handler 没接住请求\n");
  }

  if (res) {
    // 客户端 ClientImpl::Echo() 要求回值 == session_id，否则前端判定
    // "服务断开"，_ProcessKeyEvent 会把所有按键透传（打出来是字母）。
    DWORD sid = res;
    say(L"[2b] ECHO(带 session_id=%lu) ...\n", sid);
    DWORD echo = 0;
    if (transact(h, WEASEL_IPC_ECHO, 0, sid, &echo)) {
      say(L"    返回 %lu —— %ls\n", echo,
          (echo == sid) ? L"[OK] Echo 通过，前端会吞键" :
                          L"[BUG] Echo 不相等！前端不吞键，字母直接上屏");
    } else {
      say(L"    无响应 >>> Echo 失败\n");
    }

    say(L"[3] END_SESSION ...\n");
    DWORD r2 = 0;
    if (transact(h, WEASEL_IPC_END_SESSION, 0, res, &r2))
      say(L"    已结束会话 (%lu)\n", r2);
  }

  CloseHandle(h);
  return res ? 0 : 1;
}
