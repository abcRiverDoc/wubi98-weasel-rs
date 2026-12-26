/* commit_probe.c - reproduce the REAL frontend candidate-commit path.
 *
 * The release gate only tested select_candidate(); the C++ frontend actually
 * uses highlighted_candidate_index + select_candidate_on_current_page() on
 * Space, so a failure there would pass the gate but break real typing.
 *
 * Every API call runs on its own thread with a timeout, so a deadlock is
 * reported as HANG instead of hanging the probe itself.
 *
 * usage: commit_probe.exe <rime.dll>
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <windows.h>
#include "rime_api.h"

typedef RimeApi* (*GetApiFn)(void);
static RimeApi* g_api = NULL;
static RimeSessionId g_sid = 0;

static const char* SHARED = "C:\\Program Files\\Rime\\weasel-1.0.0.0\\data";
static const char* USERD = "C:\\Users\\ddc\\AppData\\Roaming\\Rime";

enum { OP_SETUP, OP_SESSION, OP_KEY, OP_CTX, OP_SELECT,
       OP_SELECT_CUR, OP_COMMIT, OP_CLEAR };

typedef struct {
  int op, key, mask, index;
  int ret, num_cands, highlight;
  char preedit[256], commit[256], cand0[256];
} Job;

static void do_setup(void) {
  RimeTraits t; memset(&t, 0, sizeof(t));
  t.data_size = sizeof(RimeTraits) - sizeof(t.data_size);
  t.shared_data_dir = SHARED;
  t.user_data_dir = USERD;
  t.prebuilt_data_dir = SHARED;
  t.distribution_name = "Weasel";
  t.distribution_code_name = "weasel";
  t.distribution_version = "1.0.0.0";
  t.app_name = "rime.weasel";
  g_api->setup(&t);
  g_api->initialize(NULL);
  g_api->start_maintenance(False);
}

static DWORD WINAPI Worker(LPVOID p) {
  Job* j = (Job*)p;
  switch (j->op) {
    case OP_SETUP: do_setup(); j->ret = 1; break;
    case OP_SESSION: g_sid = g_api->create_session(); j->ret = (int)g_sid; break;
    case OP_KEY: j->ret = g_api->process_key(g_sid, j->key, j->mask); break;
    case OP_CLEAR: g_api->clear_composition(g_sid); j->ret = 1; break;
    case OP_CTX: {
      RimeContext c; memset(&c, 0, sizeof(c));
      j->ret = g_api->get_context(g_sid, &c);
      if (j->ret) {
        j->num_cands = (int)c.menu.num_candidates;
        j->highlight = c.menu.highlighted_candidate_index;
        strncpy(j->preedit, c.composition.preedit ? c.composition.preedit : "", 255);
        if (c.menu.num_candidates > 0 && c.menu.candidates && c.menu.candidates[0].text)
          strncpy(j->cand0, c.menu.candidates[0].text, 255);
        g_api->free_context(&c);
      }
      break;
    }
    case OP_SELECT:
      j->ret = g_api->select_candidate(g_sid, (size_t)j->index); break;
    case OP_SELECT_CUR:
      j->ret = g_api->select_candidate_on_current_page(g_sid, (size_t)j->index); break;
    case OP_COMMIT: {
      RimeCommit c; memset(&c, 0, sizeof(c));
      j->ret = g_api->get_commit(g_sid, &c);
      if (j->ret) {
        strncpy(j->commit, c.text ? c.text : "", 255);
        g_api->free_commit(&c);
      }
      break;
    }
  }
  return 0;
}

static int run(Job* j, const char* label, DWORD ms) {
  /* Only clear OUTPUT fields. Wiping the whole struct here would also erase
     op/key/mask/index set by the caller and silently turn every call into
     OP_SETUP -- exactly the mistake that made the first run meaningless. */
  j->ret = 0; j->num_cands = 0; j->highlight = 0;
  j->preedit[0] = 0; j->commit[0] = 0; j->cand0[0] = 0;
  HANDLE h = CreateThread(NULL, 0, Worker, j, 0, NULL);
  if (!h) { printf("HANG  %-30s CreateThread failed\n", label); return 0; }
  DWORD w = WaitForSingleObject(h, ms);
  if (w == WAIT_TIMEOUT) {
    /* Distinguish a busy loop (100% CPU, e.g. a self-feeding synthetic key
       queue) from a real lock deadlock (no CPU at all). */
    FILETIME ct, et, k1, u1, k2, u2;
    unsigned __int64 c1 = 0, c2 = 0;
    if (GetThreadTimes(h, &ct, &et, &k1, &u1)) {
      c1 = ((unsigned __int64)k1.dwHighDateTime << 32) | k1.dwLowDateTime;
      c1 += (((unsigned __int64)u1.dwHighDateTime << 32) | u1.dwLowDateTime);
    }
    Sleep(300);
    if (GetThreadTimes(h, &ct, &et, &k2, &u2)) {
      c2 = ((unsigned __int64)k2.dwHighDateTime << 32) | k2.dwLowDateTime;
      c2 += (((unsigned __int64)u2.dwHighDateTime << 32) | u2.dwLowDateTime);
    }
    printf("HANG  %-30s (> %lu ms) cpu_delta=%llu  << %s\n", label, ms,
           (unsigned long long)(c2 - c1),
           (c2 > c1) ? "BUSY LOOP (self-feeding synthetic queue)" :
                       "DEADLOCK / waiting on a lock");
    return 0;
  }
  CloseHandle(h);
  return 1;
}

static Job mkjob(int op, int key, int mask, int index) {
  Job j; memset(&j, 0, sizeof(j));
  j.op = op; j.key = key; j.mask = mask; j.index = index;
  return j;
}

static void one_round(const char* name, int mode) {
  printf("\n=== %s ===\n", name);
  Job j;
  j = mkjob(OP_SESSION, 0, 0, 0);
  if (!run(&j, "create_session", 8000)) return;
  printf("  create_session = %d\n", j.ret);

  j = mkjob(OP_KEY, 'w', 0, 0);
  if (!run(&j, "process_key 'w'", 4000)) return;
  printf("  process_key 'w' = %d\n", j.ret);
  j = mkjob(OP_KEY, 'q', 0, 0);
  if (!run(&j, "process_key 'q'", 4000)) return;
  printf("  process_key 'q' = %d\n", j.ret);

  j = mkjob(OP_CTX, 0, 0, 0);
  if (!run(&j, "get_context", 4000)) return;
  printf("  context: ret=%d preedit=\"%s\" num_candidates=%d highlighted=%d cand0=\"%s\"\n",
         j.ret, j.preedit, j.num_cands, j.highlight, j.cand0);

  switch (mode) {
    case 0: /* Space key, RIME handles it */
      j = mkjob(OP_KEY, 0x20, 0, 0);
      break;
    case 1: /* frontend calls select_candidate_on_current_page(0) */
      j = mkjob(OP_SELECT_CUR, 0, 0, 0);
      break;
    case 2: /* number key '1' */
      j = mkjob(OP_KEY, '1', 0, 0);
      break;
    default: /* control: select_candidate(0), the gated path */
      j = mkjob(OP_SELECT, 0, 0, 0);
      break;
  }
  const char* label = mode == 0 ? "process_key SPACE" :
                      mode == 1 ? "select_candidate_on_current_page(0)" :
                      mode == 2 ? "process_key '1'" : "select_candidate(0)";
  if (!run(&j, label, 8000)) return;
  printf("  %s = %d\n", label, j.ret);

  j = mkjob(OP_COMMIT, 0, 0, 0);
  if (!run(&j, "get_commit", 8000)) return;
  printf("  get_commit ret=%d text=\"%s\"   << %s\n", j.ret, j.commit,
         (j.ret && j.commit[0]) ? "UP-SCREEN OK" : "NO COMMIT (candidate cannot be committed)");
}

int main(int argc, char** argv) {
  const char* dll = argc >= 2 ? argv[1]
      : "C:\\Program Files\\Rime\\weasel-1.0.0.0\\rime.dll";
  HMODULE mod = LoadLibraryA(dll);
  if (!mod) { printf("LoadLibrary failed: %lu\n", GetLastError()); return 2; }
  GetApiFn get_api = (GetApiFn)GetProcAddress(mod, "rime_get_api");
  if (!get_api) { printf("no rime_get_api export\n"); return 2; }
  g_api = get_api();
  printf("dll=[%s]\nRimeApi data_size=%d\n", dll, g_api->data_size);

  Job j = mkjob(OP_SETUP, 0, 0, 0);
  if (!run(&j, "setup+initialize", 15000)) return 3;
  printf("setup+initialize OK\n");

  static const char* kNames[4] = {
      "A. Space key (frontend lets RIME handle it)",
      "B. select_candidate_on_current_page(0) (frontend Space path)",
      "C. number key '1'",
      "D. select_candidate(0) (release-gate control)"};
  /* Pass a mode (0..3) as argv[2] to run ONE round in a fresh process.
     A hung round keeps the DLL's global lock forever, so running all rounds
     in one process would make every later round report HANG too. */
  int only = argc >= 3 ? atoi(argv[2]) : -1;
  if (only >= 0 && only <= 3)
    one_round(kNames[only], only);
  else
    for (int i = 0; i < 4; ++i) one_round(kNames[i], i);

  return 0;
}
