// abi_check.c —— 按 WeaselServer 的真实启动顺序压一遍 rime_api。
//
// 为什么需要它：bench 只用了 create_session / process_key / get_context 这一小撮，
// 而 WeaselServer 在**建会话之前**就会用 RimeConfig 读 `weasel.yaml`（候选窗样式）。
//
// 连续四次坏包的共同点，都是「自检只覆盖了自己想到的那一小撮」：
//   1) 早先 config 系列槽位是 NULL，一调即崩（0xC0000005 @ 0x0），bench 全绿；
//   2) start_maintenance 返回 true → WeaselServer 把自己置为 m_disabled，
//      FindSession 恒 0、客户端 Echo 失败 → 每个按键都被前端透传；
//   3) get_context/status/commit 返回了结构但字段客户端读不到 → 候选窗空白；
//   4) 自检用「简化版 RimeTraits」且总是先 select_schema()，掩盖了
//      prebuilt_data_dir 被当成 build 目录 → engine=None → process_key 全返回 0；
//   5) **2026-11-06 这次**：自检只列了 20 个「以为宿主会用」的槽位，漏掉
//      config_begin_list。而 weasel.yaml 默认没写 show_notifications，
//      _UpdateShowNotifications() 必然走 ForEachRimeList → 不判空直接
//      `call [rax+0x228]` → 跳到地址 0 → 服务每次启动必崩。
//
// 因此本文件的第一条门禁改为：**扫描整张 RimeApi 表，一个 NULL 都不许有**。
// 不再靠人列清单。
//
// 用法：abi_check.exe <rime.dll> <shared_data> <user_data>
#include <stdio.h>
#include <stddef.h>
#include <windows.h>
#include "rime_api.h"

typedef RimeApi* (*GetApiFn)(void);

static int fail = 0;
static void check(const char* what, int ok) {
  printf("  %-52s %s\n", what, ok ? "OK" : "FAIL");
  if (!ok) fail++;
}

// 与 rime_api.h 的字段顺序逐字一致（由头文件自动生成，共 98 项），
// 末尾 7 项是 librime-next 追加的扩展槽位，宿主按自己的 sizeof 不会读，
// 但同样不许是 NULL。
static const char* kSlotNames[] = {
    "setup", "set_notification_handler", "initialize", "finalize", "start_maintenance",
    "is_maintenance_mode", "join_maintenance_thread", "deployer_initialize", "prebuild", "deploy",
    "deploy_schema", "deploy_config_file", "sync_user_data", "create_session", "find_session",
    "destroy_session", "cleanup_stale_sessions", "cleanup_all_sessions", "process_key", "commit_composition",
    "clear_composition", "get_commit", "free_commit", "get_context", "free_context",
    "get_status", "free_status", "set_option", "get_option", "set_property",
    "get_property", "get_schema_list", "free_schema_list", "get_current_schema", "select_schema",
    "schema_open", "config_open", "config_close", "config_get_bool", "config_get_int",
    "config_get_double", "config_get_string", "config_get_cstring", "config_update_signature", "config_begin_map",
    "config_next", "config_end", "simulate_key_sequence", "register_module", "find_module",
    "run_task", "get_shared_data_dir", "get_user_data_dir", "get_sync_dir", "get_user_id",
    "get_user_data_sync_dir", "config_init", "config_load_string", "config_set_bool", "config_set_int",
    "config_set_double", "config_set_string", "config_get_item", "config_set_item", "config_clear",
    "config_create_list", "config_create_map", "config_list_size", "config_begin_list", "get_input",
    "get_caret_pos", "select_candidate", "get_version", "set_caret_pos", "select_candidate_on_current_page",
    "candidate_list_begin", "candidate_list_next", "candidate_list_end", "user_config_open", "candidate_list_from_index",
    "get_prebuilt_data_dir", "get_staging_dir", "commit_proto", "context_proto", "status_proto",
    "get_state_label", "delete_candidate", "delete_candidate_on_current_page", "get_state_label_abbreviated", "set_input",
    "get_shared_data_dir_s", "get_user_data_dir_s", "get_prebuilt_data_dir_s", "get_staging_dir_s", "get_sync_dir_s",
    "highlight_candidate", "highlight_candidate_on_current_page", "change_page",
    "(ext)get_candidate_preview", "(ext)free_candidate_preview", "(ext)get_program_dir",
    "(ext)get_program_dir_s", "(ext)set_program_dir", "(ext)set_shared_data_dir",
    "(ext)set_user_data_dir",
};

int main(int argc, char** argv) {
  if (argc < 4) {
    printf("usage: abi_check.exe <rime.dll> <shared_data> <user_data>\n");
    return 2;
  }
  HMODULE mod = LoadLibraryA(argv[1]);
  if (!mod) {
    printf("LoadLibrary failed: %lu\n", GetLastError());
    return 2;
  }
  GetApiFn get_api = (GetApiFn)GetProcAddress(mod, "rime_get_api");
  if (!get_api) {
    printf("no rime_get_api export\n");
    return 2;
  }
  RimeApi* api = get_api();
  printf("RimeApi data_size = %d（宿主编译视角 sizeof = %d）\n",
         api->data_size, (int)sizeof(RimeApi));

  // ================= 门禁 1：整张表不允许任何 NULL 槽位 =================
  printf("\n-- 门禁 1：全表空槽位扫描 --\n");
  int nulls = 0;
  size_t begin = offsetof(RimeApi, setup);
  size_t end = (size_t)sizeof(int) + (size_t)api->data_size;
  int slot_count = 0;
  for (size_t off = begin; off + sizeof(void*) <= end; off += sizeof(void*)) {
    void* p = *(void**)((char*)api + off);
    int idx = (int)((off - begin) / sizeof(void*));
    const char* nm = idx < (int)(sizeof(kSlotNames) / sizeof(kSlotNames[0]))
                         ? kSlotNames[idx] : "(未知扩展)";
    if (!p) {
      printf("    NULL 槽位 [%3d] +0x%03x  %s\n", idx, (unsigned)off, nm);
      nulls++;
    }
    slot_count++;
  }
  printf("    共扫描 %d 个函数指针槽位\n", slot_count);
  check("RimeApi 全表无 NULL 函数指针（含扩展槽位）", nulls == 0);
  check("data_size >= 宿主编译的 RimeApi 表大小",
        api->data_size >= (int)(sizeof(RimeApi) - sizeof(int)));

  // 有 NULL 就别往下调了：那正是宿主崩溃的方式（call 到地址 0）。
  if (nulls) {
    printf("\n===== 有问题：存在 %d 个 NULL 槽位，跳过后续调用以免崩溃（失败 %d 项）=====\n",
           nulls, fail);
    FreeLibrary(mod);
    return 1;
  }

  // ================= 真实调用（完整复刻 WeaselServer::_Setup） =================
  printf("\n-- 门禁 2：按 WeaselServer 顺序真实调用 --\n");
  RimeTraits traits = {0};
  traits.data_size = sizeof(RimeTraits) - sizeof(traits.data_size);
  traits.shared_data_dir = argv[2];
  traits.user_data_dir = argv[3];
  traits.distribution_name = "Weasel";
  traits.distribution_code_name = "weasel";
  traits.distribution_version = "1.0.0.0";
  traits.app_name = "rime.weasel";
  // WeaselServer::_Setup() 会额外传 prebuilt_data_dir = <install>\data。
  // 它**不是** build 目录；引擎必须仍然从 <user>/build 装配。
  traits.prebuilt_data_dir = argv[2];

  api->setup(&traits);
  api->initialize(NULL);
  check("setup + initialize", 1);

  // Initialize() 见到 true 就 m_disabled=true（等异步维护线程）；我们同步跑完，必须 false。
  Bool sm = api->start_maintenance(False);
  check("start_maintenance(False) == False", sm == False);
  check("is_maintenance_mode() == False", api->is_maintenance_mode() == False);
  api->join_maintenance_thread();

  RimeConfig cfg = {0};
  int ok = api->config_open ? api->config_open("weasel", &cfg) : 0;
  check("config_open(\"weasel\")", ok);
  if (ok) {
    char buf[256] = {0};
    int got = api->config_get_string(&cfg, "style/color_scheme", buf, sizeof(buf));
    printf("    color_scheme = \"%s\" (get_string=%d)\n", buf, got);
    check("config_get_string(style/color_scheme)", got);

    Bool b = 0;
    int gb = api->config_get_bool(&cfg, "style/inline_preedit", &b);
    printf("    inline_preedit = %d (get_bool=%d)\n", b, gb);

    int iv = 0;
    int gi = api->config_get_int(&cfg, "style/layout/border_width", &iv);
    printf("    border_width = %d (get_int=%d)\n", iv, gi);

    const char* cs = api->config_get_cstring(&cfg, "style/font_face");
    printf("    font_face = \"%s\"\n", cs ? cs : "(null)");

    RimeConfigIterator it = {0};
    int begun = api->config_begin_map(&it, &cfg, "style");
    int n = 0;
    if (begun) {
      while (api->config_next(&it)) n++;
      api->config_end(&it);
    }
    printf("    style/* keys = %d (begin_map=%d)\n", n, begun);
    check("config_begin_map/next/end（首键也不能漏）", begun && n > 0);

    // ---- 崩溃点回归：_UpdateShowNotifications 的 list 分支 ----
    // weasel.yaml 默认没有 show_notifications（或写成列表），config_get_bool
    // 返回 0，宿主不判空直接调 config_begin_list。旧 DLL 该槽为 NULL → 崩。
    Bool show = 0;
    int gb_show = api->config_get_bool(&cfg, "show_notifications", &show);
    RimeConfigIterator lit = {0};
    int lb = api->config_begin_list(&lit, &cfg, "show_notifications");
    int ln = 0;
    if (lb) {
      while (api->config_next(&lit)) ln++;
      api->config_end(&lit);
    }
    printf("    show_notifications: get_bool=%d begin_list=%d items=%d list_size=%d\n",
           gb_show, lb, ln, (int)api->config_list_size(&cfg, "show_notifications"));
    check("ForEachRimeList 路径可安全调用（旧版在此崩溃）", 1);
    check("config_begin_list 返回 false 或产出合法迭代", lb == 0 || ln > 0);

    api->config_close(&cfg);
    check("config_close", 1);
  }

  // ---- 所有「安全桩」也实际调一遍，确认不会崩 ----
  printf("\n-- 门禁 3：未实现能力的桩函数可调用性 --\n");
  RimeConfig tmp = {0};
  check("config_init", api->config_init(&tmp) != 0);
  check("config_load_string", api->config_load_string(&tmp, "style:\n  inline_preedit: true\n") != 0);
  api->config_set_bool(&tmp, "a", 1);
  api->config_set_int(&tmp, "b", 2);
  api->config_set_double(&tmp, "c", 3.0);
  api->config_set_string(&tmp, "d", "x");
  api->config_get_item(&tmp, "a", NULL);
  api->config_set_item(&tmp, "a", &tmp);
  api->config_clear(&tmp, "a");
  api->config_create_list(&tmp, "l");
  api->config_create_map(&tmp, "m");
  api->config_close(&tmp);
  api->register_module(NULL);
  (void)api->find_module("levers");
  api->run_task("installation_update");
  api->commit_proto(0, NULL);
  api->context_proto(0, NULL);
  api->status_proto(0, NULL);
  check("config_* / module / proto 桩函数调用不崩", 1);

  RimeStringSlice sl = api->get_state_label_abbreviated(0, "ascii_mode", 0, 1);
  check("get_state_label_abbreviated 返回可用切片", sl.str != NULL);

  RimeConfig uc = {0};
  int uok = api->user_config_open("installation", &uc);
  if (uok) api->config_close(&uc);
  printf("    user_config_open(installation) = %d\n", uok);
  check("user_config_open 可调用", 1);

  RimeConfig sc = {0};
  int sok = api->schema_open ? api->schema_open("wubi98_ci", &sc) : 0;
  printf("    schema_open(wubi98_ci) = %d\n", sok);
  if (sok) api->config_close(&sc);

  // ---- 裸会话回归：不能先 select_schema！宿主建会话时不会调它 ----
  printf("\n-- 门禁 4：裸会话吞键（prebuilt_data_dir 场景） --\n");
  RimeSessionId raw = api->create_session();
  Bool raw_w = raw ? api->process_key(raw, 'w', 0) : 0;
  check("裸会话 process_key('w') 吞键", raw != 0 && raw_w);
  if (raw) api->destroy_session(raw);

  RimeSessionId sid = api->create_session();
  check("create_session", sid != 0);
  if (sid) {
    Bool sel = api->select_schema(sid, "wubi98_ci");
    check("select_schema(wubi98_ci)", sel);

    RIME_STRUCT(RimeStatus, st);
    check("get_status + data_size 可读",
          api->get_status(sid, &st) &&
          RIME_STRUCT_HAS_MEMBER(st, st.is_composing) &&
          st.data_size == (int)(sizeof(RimeStatus) - sizeof(int)));
    api->free_status(&st);

    Bool e1 = api->process_key(sid, 'w', 0);
    Bool e2 = api->process_key(sid, 'q', 0);
    printf("    process_key w/q = %d/%d\n", e1, e2);
    check("process_key 吞键（返回非 0）", e1 && e2);

    RIME_STRUCT(RimeContext, ctx);
    Bool gc = api->get_context(sid, &ctx);
    printf("    preedit=%s  num_candidates=%d\n",
           ctx.composition.preedit ? ctx.composition.preedit : "(null)",
           ctx.menu.num_candidates);
    check("get_context + RIME_STRUCT_HAS_MEMBER(menu)",
          gc && RIME_STRUCT_HAS_MEMBER(ctx, ctx.menu) &&
          ctx.data_size == (int)(sizeof(RimeContext) - sizeof(int)));
    check("候选非空（wq → 你/您/低）", ctx.menu.num_candidates > 0);
    if (ctx.menu.num_candidates > 0 && ctx.menu.candidates)
      printf("    cand[0] = %s\n", ctx.menu.candidates[0].text);
    api->free_context(&ctx);

    api->commit_composition(sid);
    RIME_STRUCT(RimeCommit, cm);
    Bool gcm = api->get_commit(sid, &cm);
    printf("    commit text = %s\n",
           (gcm && RIME_PROVIDED(&cm, text)) ? cm.text : "(无)");
    check("get_commit 提交文本", gcm && RIME_PROVIDED(&cm, text));
    if (gcm) api->free_commit(&cm);

    api->destroy_session(sid);
  }

  api->finalize();
  printf("\n===== %s（失败 %d 项）=====\n", fail ? "有问题" : "通过", fail);
  return fail ? 1 : 0;
}
