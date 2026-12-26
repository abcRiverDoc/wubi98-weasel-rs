// seq_probe.c —— 按引擎 trace 里记录的服务端真实按键序列复现。
//
// 2026-11-06：服务端 trace 显示每次会话都以 0xff60 / 0x0000 开头，
// 之后连字母都返回 0（不吃键）→ 前端把字母透传 → 打字出来是英文。
// 而 ctx_probe 单独发 'w' 却返回 1。这里把整串原样发一遍，
// 并在每一步打印 ascii_mode，定位是哪个键把会话切走了。
#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdarg.h>
#include <windows.h>
#include "rime_api.h"

typedef RimeApi* (*GetApiFn)(void);

static void say(const char* fmt, ...) {
  va_list ap; va_start(ap, fmt); vprintf(fmt, ap); va_end(ap);
  fputc('\n', stdout); fflush(stdout);
}

int main(int argc, char** argv) {
  if (argc < 4) { say("usage: seq_probe.exe <rime.dll> <shared> <user>"); return 2; }
  HMODULE mod = LoadLibraryA(argv[1]);
  if (!mod) { say("LoadLibrary %lu", GetLastError()); return 2; }
  GetApiFn get_api = (GetApiFn)GetProcAddress(mod, "rime_get_api");
  RimeApi* api = get_api();

  RIME_STRUCT(RimeTraits, t);
  t.shared_data_dir = argv[2];
  t.user_data_dir = argv[3];
  t.distribution_name = "Weasel";
  t.distribution_code_name = "weasel";
  t.distribution_version = "1.0.0.0";
  t.app_name = "rime.weasel";
  // WeaselServer::_Setup() 会额外设 prebuilt_data_dir = shared_data_dir。
  // 用第 5 个参数 "prebuilt" 复刻它，验证是否导致引擎装配失败。
  if (argc > 5 && strcmp(argv[5], "prebuilt") == 0) {
    t.prebuilt_data_dir = t.shared_data_dir;
    say("prebuilt_data_dir = %s", argv[2]);
  }
  api->setup(&t);
  api->initialize(NULL);
  api->start_maintenance(False);
  api->join_maintenance_thread();

  RimeSessionId sid = api->create_session();
  say("session=%llu  ascii_mode(before)=%d", (unsigned long long)sid,
      api->get_option ? api->get_option(sid, "ascii_mode") : -1);

  // 第 4 个参数 = "weasel" 时，复刻 WeaselServer::AddSession 对每个新会话
  // 做的全部额外设置（_ReadClientInfo / _LoadAppOptions / inline preedit）。
  if (argc > 4 && strcmp(argv[4], "weasel") == 0) {
    say("-- 模拟 AddSession 的 set_option/set_property --");
    api->set_property(sid, "client_app", "notepad.exe");
    api->set_option(sid, "inline_preedit", True);
    api->set_option(sid, "soft_cursor", False);
    say("   inline_preedit=%d soft_cursor=%d ascii_mode=%d",
        api->get_option(sid, "inline_preedit"),
        api->get_option(sid, "soft_cursor"),
        api->get_option(sid, "ascii_mode"));
  }

  // 对照组：没加任何 set_option 时，先发一个 w 看基线
  Bool base = api->process_key(sid, 0x0077, 0);
  say("  [基线] 直接 process_key('w') -> %d", base);
  api->clear_composition(sid);

  // 与 %TEMP%\rime_next_trace.log 里的一模一样
  struct { int code; int mask; const char* tag; } seq[] = {
    {0xff60, 0x00000000, "?"},
    {0xff60, 0x40000000, "? release"},
    {0x0000, 0x00000000, "reset"},
    {0x0077, 0x00000000, "w"},
    {0x0077, 0x40000000, "w release"},
    {0x0071, 0x00000000, "q"},
    {0x0071, 0x40000000, "q release"},
    {0x0020, 0x00000000, "space"},
    {0x0020, 0x40000000, "space release"},
  };
  for (int i = 0; i < (int)(sizeof(seq)/sizeof(seq[0])); ++i) {
    Bool ret = api->process_key(sid, seq[i].code, seq[i].mask);
    int ascii = api->get_option ? api->get_option(sid, "ascii_mode") : -1;
    say("  [%d] code=0x%04x mask=0x%08x %-12s -> %d   ascii_mode=%d",
        i, seq[i].code, (unsigned)seq[i].mask, seq[i].tag, ret, ascii);
  }

  RIME_STRUCT(RimeContext, ctx);
  if (api->get_context(sid, &ctx)) {
    say("preedit=%s  num_candidates=%d",
        ctx.composition.preedit ? ctx.composition.preedit : "(null)",
        ctx.menu.num_candidates);
    api->free_context(&ctx);
  }

  // 若是 ascii_mode 被打开，强制关掉再发一次 w，确认能否恢复
  if (api->get_option && api->get_option(sid, "ascii_mode")) {
    say("-- 强制 set_option(ascii_mode, 0) 后重发 w --");
    api->set_option(sid, "ascii_mode", False);
    Bool r = api->process_key(sid, 0x0077, 0);
    say("  process_key('w') -> %d", r);
  }

  api->destroy_session(sid);
  api->finalize();
  return 0;
}
