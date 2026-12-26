/* numprobe.c - 复现「\1234 大写数字 -> 标点选候选」的完整链路。
 * 打印每一步：process_key 吞键返回值、候选数、高亮索引、上屏内容。
 * usage: numprobe.exe <rime.dll> <shared> <user>
 */
#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <string.h>
#include <windows.h>
#include "rime_api.h"

typedef RimeApi* (*GetApiFn)(void);
static RimeApi* api;
static RimeSessionId sid;

static void ctx(const char* tag) {
  RIME_STRUCT(RimeContext, c);
  int ok = api->get_context(sid, &c);
  if (!ok) { printf("[%s] get_context FAILED\n", tag); return; }
  printf("[%s] preedit='%s' num=%d hi=%d labels=[",
         tag, c.composition.preedit ? c.composition.preedit : "",
         c.menu.num_candidates, c.menu.highlighted_candidate_index);
  int n = c.menu.num_candidates < 6 ? c.menu.num_candidates : 6;
  for (int i = 0; i < n && c.menu.candidates; i++) {
    printf("%d:%s ", i, c.menu.candidates[i].text ? c.menu.candidates[i].text : "?");
  }
  printf("]\n");
  api->free_context(&c);
}

static void key(int vk, const char* label) {
  Bool eaten = api->process_key(sid, vk, 0);
  printf("  key %-8s (vk=%d) -> eaten=%d\n", label, vk, eaten);
}

static void commit(void) {
  Bool ok = api->commit_composition(sid);
  RIME_STRUCT(RimeCommit, cm);
  int got = api->get_commit(sid, &cm);
  printf("  commit_composition=%d get_commit=%d text='%s'\n",
         ok, got, (got && cm.text) ? cm.text : "");
  if (got) api->free_commit(&cm);
  api->clear_composition(sid);
}

int main(int argc, char** argv) {
  if (argc < 4) { printf("usage: numprobe.exe <rime.dll> <shared> <user>\n"); return 2; }
  HMODULE mod = LoadLibraryA(argv[1]);
  if (!mod) { printf("LoadLibrary failed %lu\n", GetLastError()); return 2; }
  api = ((GetApiFn)GetProcAddress(mod, "rime_get_api"))();

  RIME_STRUCT(RimeTraits, t);
  t.shared_data_dir = argv[2];
  t.user_data_dir = argv[3];
  t.prebuilt_data_dir = argv[2];
  t.distribution_name = "Weasel";
  t.distribution_code_name = "weasel";
  t.distribution_version = "1.0.0.0";
  t.app_name = "rime.weasel";
  api->setup(&t);
  api->initialize(NULL);
  api->start_maintenance(False);
  api->join_maintenance_thread();
  sid = api->create_session();
  printf("session=%llu select_schema=%d\n",
         (unsigned long long)sid, api->select_schema(sid, "wubi98_ci"));

  printf("\n=== 场景 A: \\1234 后按分号(; -> send 2，期望选第2条金额) ===\n");
  key('\\', "backslash");
  ctx("after \\");
  key('1', "1"); key('2', "2"); key('3', "3"); key('4', "4");
  ctx("after \\1234");
  key(';', "semicolon");
  ctx("after ;");
  commit();

  printf("\n=== 场景 B: \\1234 后按单引号(' -> send 3，期望选第3条小写) ===\n");
  key('\\', "backslash"); key('1', "1"); key('2', "2"); key('3', "3"); key('4', "4");
  ctx("after \\1234");
  key('\'', "apostrophe");
  ctx("after '");
  commit();

  printf("\n=== 场景 C: \\1234 后直接用数字键 2 选第2条 ===\n");
  key('\\', "backslash"); key('1', "1"); key('2', "2"); key('3', "3"); key('4', "4");
  ctx("after \\1234");
  key('2', "2");
  ctx("after digit 2");
  commit();

  printf("\n=== 场景 D: \\1234 后按句号(. -> send 5，但 . 也是小数点) ===\n");
  key('\\', "backslash"); key('1', "1"); key('2', "2"); key('3', "3"); key('4', "4");
  ctx("after \\1234");
  key('.', "period");
  ctx("after .");
  commit();

  api->destroy_session(sid);
  return 0;
}
