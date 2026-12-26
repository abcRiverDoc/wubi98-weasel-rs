// ctx_probe.c —— 用官方 rime_api.h 完整复刻 Weasel 的读链路。
//
// 为什么需要它：abi_check 只验证"槽位非 NULL"和启动顺序，从不真正调用
// get_context / get_status / get_commit。而 Weasel 是用 RIME_STRUCT 初始化
// 结构体、再靠 RIME_STRUCT_HAS_MEMBER 判断字段有效性的 —— 结构体布局或
// 字段填充有任何偏差，表现都是"按键被吞、候选窗空白、记事本没字"。
//
// 这里发真实按键（w、q），然后按 Weasel 的方式把上下文读回来打印。
// 用法：ctx_probe.exe <rime.dll> <shared_data> <user_data> [schema]
#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>
#include <stdarg.h>
#include <string.h>
#include <windows.h>
#include "rime_api.h"

typedef RimeApi* (*GetApiFn)(void);

static void say(const char* fmt, ...) {
  va_list ap;
  va_start(ap, fmt);
  vprintf(fmt, ap);
  va_end(ap);
  fputc('\n', stdout);
  fflush(stdout);
}

static void key(RimeApi* api, RimeSessionId sid, int vk) {
  Bool eaten = api->process_key(sid, vk, 0);
  // 前端 _ProcessKeyEvent 直接拿这个返回值当 pfEaten。返回 0 就会把
  // 按键透传给应用 —— 即使引擎内部其实已经进了 composition。
  say("  process_key('%c',0) -> %d  %s", vk, eaten,
      eaten ? "(吞键/应显示候选)" : "[BUG] 不吞键 -> 字母直接上屏");
}

int main(int argc, char** argv) {
  if (argc < 4) {
    say("usage: ctx_probe.exe <rime.dll> <shared_data> <user_data> [schema]");
    return 2;
  }
  const char* schema = argc > 4 ? argv[4] : "wubi98_ci";
  HMODULE mod = LoadLibraryA(argv[1]);
  if (!mod) { say("LoadLibrary failed: %lu", GetLastError()); return 2; }
  GetApiFn get_api = (GetApiFn)GetProcAddress(mod, "rime_get_api");
  if (!get_api) { say("no rime_get_api export"); return 2; }
  RimeApi* api = get_api();
  say("RimeApi data_size = %d (本程序期望 %d)",
      api->data_size, (int)(sizeof(RimeApi) - sizeof(int)));

  RIME_STRUCT(RimeTraits, traits);
  traits.shared_data_dir = argv[2];
  traits.user_data_dir = argv[3];
  traits.distribution_name = "Weasel";
  traits.distribution_code_name = "weasel";
  traits.distribution_version = "1.0.0.0";
  traits.app_name = "rime.weasel";
  api->setup(&traits);
  api->initialize(NULL);

  // WeaselServer::Initialize() 用这个返回值判断"是否启动了异步维护任务"：
  //   返回 true -> m_disabled = true，之后 FindSession 恒为 0，
  //   客户端 Echo() 失败 -> 所有按键被透传（打出来是字母）。
  // 我们的部署是同步完成的，没有后台线程可等，必须返回 false(0)。
  Bool sm = api->start_maintenance(False);
  say("start_maintenance(False) = %d  %s", sm,
      sm ? "[BUG] 服务会把自己置为 disabled" : "[正确] 无需等待维护线程");
  say("is_maintenance_mode()   = %d", api->is_maintenance_mode());
  api->join_maintenance_thread();

  RimeSessionId sid = api->create_session();
  say("create_session = %llu", (unsigned long long)sid);
  if (!sid) return 1;
  say("select_schema(%s) = %d", schema, api->select_schema(sid, schema));

  // --- get_status：Weasel 判断 is_composing / ascii_mode 全靠它
  RIME_STRUCT(RimeStatus, st);
  int sok = api->get_status(sid, &st);
  say("get_status -> %d  data_size=%d (期望 %d)", sok, st.data_size,
      (int)(sizeof(RimeStatus) - sizeof(int)));
  say("  HAS_MEMBER(is_composing)=%d  schema_id=%s  is_ascii_mode=%d",
      RIME_STRUCT_HAS_MEMBER(st, st.is_composing) ? 1 : 0,
      RIME_PROVIDED(&st, schema_id) ? st.schema_id : "(读不到)",
      st.is_ascii_mode);
  api->free_status(&st);

  // --- 真实按键：w q （五笔 98「你」）
  // librime 的字母键码是**小写 ASCII**；Windows 虚拟键码是大写，
  // Weasel 前端在 IPC 前会做转换。这里直接用小写复刻引擎侧收到的值。
  key(api, sid, 'w');
  key(api, sid, 'q');

  RIME_STRUCT(RimeContext, ctx);
  int cok = api->get_context(sid, &ctx);
  say("get_context -> %d  data_size=%d (期望 %d)", cok, ctx.data_size,
      (int)(sizeof(RimeContext) - sizeof(int)));
  say("  HAS_MEMBER(composition)=%d  HAS_MEMBER(menu)=%d  HAS_MEMBER(select_labels)=%d",
      RIME_STRUCT_HAS_MEMBER(ctx, ctx.composition) ? 1 : 0,
      RIME_STRUCT_HAS_MEMBER(ctx, ctx.menu) ? 1 : 0,
      RIME_STRUCT_HAS_MEMBER(ctx, ctx.select_labels) ? 1 : 0);
  say("  composition.length=%d  preedit=%s", ctx.composition.length,
      ctx.composition.preedit ? ctx.composition.preedit : "(null)");
  say("  menu.num_candidates=%d  page_size=%d  highlighted=%d",
      ctx.menu.num_candidates, ctx.menu.page_size,
      ctx.menu.highlighted_candidate_index);
  if (ctx.menu.num_candidates > 0 && ctx.menu.candidates) {
    for (int i = 0; i < ctx.menu.num_candidates && i < 5; ++i) {
      say("    cand[%d] = %s  comment=%s", i,
          ctx.menu.candidates[i].text ? ctx.menu.candidates[i].text : "(null)",
          ctx.menu.candidates[i].comment ? ctx.menu.candidates[i].comment : "");
    }
  }
  api->free_context(&ctx);

  // --- 提交
  api->commit_composition(sid);
  RIME_STRUCT(RimeCommit, cm);
  int mok = api->get_commit(sid, &cm);
  say("get_commit -> %d  data_size=%d  text=%s", mok, cm.data_size,
      (mok && RIME_PROVIDED(&cm, text)) ? cm.text : "(无)");
  if (mok) api->free_commit(&cm);

  api->destroy_session(sid);
  api->finalize();
  return 0;
}
