/* ui_probe.c - real-host checks for Weasel + librime-next
 *
 * mode 1: ui_probe.exe api <rime.dll> <shared_data> <user_data> [schema_id]
 *   Replicates WeaselServer::_Setup(), then exercises the schema APIs that
 *   back "Input method settings" and the schema switcher.
 *
 * mode 2: ui_probe.exe gui [exe_path]
 *   Launches WeaselDeployer.exe (the "输入法设定" shortcut target), waits,
 *   enumerates its top-level windows, prints titles/classes/visibility,
 *   then closes the window it opened.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wchar.h>
#include <windows.h>
#include "rime_api.h"

typedef RimeApi* (*GetApiFn)(void);

static void utf8_from_w(const WCHAR* w, char* out, int cap) {
  if (!w || !*w) { if (cap) out[0] = 0; return; }
  WideCharToMultiByte(CP_UTF8, 0, w, -1, out, cap, NULL, NULL);
  out[cap - 1] = 0;
}

/* ------------------------------- mode: api ------------------------------- */
static int run_api(int argc, char** argv) {
  if (argc < 5) {
    printf("usage: ui_probe.exe api <dll> <shared> <user> [schema]\n");
    return 2;
  }
  const char* dll = argv[2];
  const char* shared = argv[3];
  const char* user = argv[4];
  const char* target = argc >= 6 ? argv[5] : "wubi98_ci";

  HMODULE mod = LoadLibraryA(dll);
  if (!mod) { printf("LoadLibrary failed: %lu\n", GetLastError()); return 2; }
  GetApiFn get_api = (GetApiFn)GetProcAddress(mod, "rime_get_api");
  if (!get_api) { printf("no rime_get_api export\n"); return 2; }
  RimeApi* api = get_api();
  printf("RimeApi data_size=%d\n", api->data_size);

  /* --- 0. levers: WeaselDeployer's settings dialog needs this module --- */
  {
    RimeModule* levers = api->find_module("levers");
    printf("[0] find_module(levers) ptr=%p\n", (void*)levers);
    if (levers) {
      printf("    module_name=%s\n",
             levers->module_name ? levers->module_name : "(null)");
      if (levers->get_api) {
        printf("    levers_get_api=%p\n", (void*)levers->get_api());
      }
    }
  }

  RimeTraits traits; memset(&traits, 0, sizeof(traits));
  traits.data_size = sizeof(RimeTraits) - sizeof(traits.data_size);
  traits.shared_data_dir = shared;
  traits.user_data_dir = user;
  traits.prebuilt_data_dir = shared;
  traits.distribution_name = "Weasel";
  traits.distribution_code_name = "weasel";
  traits.distribution_version = "1.0.0.0";
  traits.app_name = "rime.weasel";

  api->setup(&traits);
  api->initialize(NULL);
  api->start_maintenance(False);
  printf("setup + initialize done\n");

  /* --- 1. get_schema_list: what the settings dialog shows --- */
  RimeSchemaList sl; memset(&sl, 0, sizeof(sl));
  int ok = api->get_schema_list(&sl);
  printf("\n[1] get_schema_list ret=%d size=%d\n", ok, (int)sl.size);
  if (ok && sl.list) {
    for (size_t i = 0; i < sl.size; i++) {
      printf("    [%d] id=%-16s name=%s\n", (int)i,
             sl.list[i].schema_id ? sl.list[i].schema_id : "(null)",
             sl.list[i].name ? sl.list[i].name : "(null)");
    }
  }
  api->free_schema_list(&sl);

  /* --- 2. config_open: settings dialog reads these --- */
  printf("\n[2] config_open probes\n");
  const char* cfg_names[] = {"default", "weasel", "default.custom", "installation"};
  for (int i = 0; i < 4; i++) {
    RimeConfig c; memset(&c, 0, sizeof(c));
    int r = api->config_open(cfg_names[i], &c);
    printf("    config_open(%-16s) = %d\n", cfg_names[i], r);
    if (r) {
      char buf[256] = {0};
      int g = api->config_get_string(&c, "schema_list/@0/schema", buf, sizeof(buf));
      printf("      schema_list/@0/schema = \"%s\" (get_string=%d)\n", buf, g);
      api->config_close(&c);
    }
  }

  /* --- 3. session + current schema + status --- */
  RimeSessionId sid = api->create_session();
  printf("\n[3] create_session = %lu\n", (unsigned long)sid);
  char cur[256] = {0};
  int gc = api->get_current_schema(sid, cur, sizeof(cur));
  printf("    get_current_schema ret=%d -> \"%s\"\n", gc, cur);

  RimeStatus st; memset(&st, 0, sizeof(st));
  int gs = api->get_status(sid, &st);
  printf("    get_status ret=%d schema_id=%s schema_name=%s\n", gs,
         st.schema_id ? st.schema_id : "(null)",
         st.schema_name ? st.schema_name : "(null)");
  if (gs) api->free_status(&st);

  /* --- 4. select_schema: the actual switch --- */
  int r = api->select_schema(sid, target);
  printf("\n[4] select_schema(\"%s\") = %d\n", target, r);
  memset(cur, 0, sizeof(cur));
  gc = api->get_current_schema(sid, cur, sizeof(cur));
  printf("    get_current_schema after = ret %d -> \"%s\"\n", gc, cur);
  memset(&st, 0, sizeof(st));
  gs = api->get_status(sid, &st);
  printf("    get_status after = ret %d schema_id=%s schema_name=%s\n", gs,
         st.schema_id ? st.schema_id : "(null)",
         st.schema_name ? st.schema_name : "(null)");
  if (gs) api->free_status(&st);

  /* --- 5. does typing still work after the switch? --- */
  int k1 = api->process_key(sid, 'w', 0);
  int k2 = api->process_key(sid, 'q', 0);
  printf("\n[5] process_key w/q = %d/%d\n", k1, k2);
  RimeContext ctx; memset(&ctx, 0, sizeof(ctx));
  if (api->get_context(sid, &ctx)) {
    printf("    preedit=%s num_candidates=%d\n",
           ctx.composition.preedit ? ctx.composition.preedit : "(null)",
           (int)ctx.menu.num_candidates);
    for (int i = 0; i < (int)ctx.menu.num_candidates && i < 6; i++) {
      printf("      cand[%d] = %s %s\n", i,
             ctx.menu.candidates[i].text ? ctx.menu.candidates[i].text : "(null)",
             ctx.menu.candidates[i].comment ? ctx.menu.candidates[i].comment : "");
    }
    api->free_context(&ctx);
  }
  api->select_candidate(sid, 0);
  RimeCommit commit; memset(&commit, 0, sizeof(commit));
  if (api->get_commit(sid, &commit)) {
    printf("    commit after selecting cand[0] = \"%s\"\n",
           commit.text ? commit.text : "(null)");
    api->free_commit(&commit);
  }

  /* --- 6. switcher hotkeys (F4 / Ctrl+grave), Rime uses X11-ish keysyms --- */
  printf("\n[6] switcher hotkey probes\n");
  /* XK_F4 = 0xffc1, XK_grave = 0x60, control mask bit in librime = 1<<? */
  const int hotkeys[] = {0xffc1 /* F4 */, 0x60 /* grave */, 0xfe03 /* ctrl+grave guess */};
  for (int i = 0; i < 3; i++) {
    int k = api->process_key(sid, hotkeys[i], 0);
    printf("    process_key(0x%x) = %d\n", hotkeys[i], k);
    RimeContext c2; memset(&c2, 0, sizeof(c2));
    if (api->get_context(sid, &c2)) {
      printf("      preedit=%s num_candidates=%d\n",
             c2.composition.preedit ? c2.composition.preedit : "(null)",
             (int)c2.menu.num_candidates);
      api->free_context(&c2);
    }
    api->clear_composition(sid);
  }

  api->destroy_session(sid);
  api->finalize();
  FreeLibrary(mod);
  return 0;
}

/* ------------------------------- mode: gui ------------------------------- */
static DWORD g_pid = 0;
static int g_windows = 0;
static HWND g_last = NULL;

static BOOL CALLBACK EnumChildProc(HWND hwnd, LPARAM lp) {
  (void)lp;
  WCHAR clsW[128] = {0};
  GetClassNameW(hwnd, clsW, 128);
  if (wcscmp(clsW, L"SysListView32") == 0) {
    /* LVM_GETITEMCOUNT = LVM_FIRST(0x1000) + 4 */
    LRESULT n = SendMessageW(hwnd, 0x1004, 0, 0);
    printf("      SysListView32 item count = %d\n", (int)n);
  }
  return TRUE;
}

static BOOL CALLBACK EnumProc(HWND hwnd, LPARAM lp) {
  (void)lp;
  DWORD pid = 0;
  GetWindowThreadProcessId(hwnd, &pid);
  int own = (pid == g_pid);
  WCHAR clsW[256] = {0}, titleW[512] = {0};
  GetClassNameW(hwnd, clsW, 256);
  GetWindowTextW(hwnd, titleW, 512);
  /* PyInstaller onefile spawns a child process that owns the real window;
     also report visible titled windows from other pids so we can see it. */
  if (!own && (!IsWindowVisible(hwnd) || !titleW[0])) return TRUE;
  char cls[512], title[1024];
  utf8_from_w(clsW, cls, sizeof(cls));
  utf8_from_w(titleW, title, sizeof(title));
  printf("    hwnd=0x%p own=%d visible=%d class=\"%s\" title=\"%s\"\n",
         (void*)hwnd, own, IsWindowVisible(hwnd) ? 1 : 0, cls, title);
  if (own) {
    g_windows++;
    if (IsWindowVisible(hwnd)) {
      g_last = hwnd;
      EnumChildWindows(hwnd, EnumChildProc, 0);
    }
  }
  return TRUE;
}

static int run_gui(int argc, char** argv) {
  const char* exe = argc >= 3 ? argv[2]
      : "C:\\Program Files\\Rime\\weasel-1.0.0.0\\WeaselDeployer.exe";
  int wait_ms = argc >= 4 ? atoi(argv[3]) : 2500;
  if (wait_ms < 100) wait_ms = 100;
  if (wait_ms > 60000) wait_ms = 60000;
  char dir[MAX_PATH];
  strncpy(dir, exe, sizeof(dir) - 1); dir[sizeof(dir) - 1] = 0;
  char* slash = strrchr(dir, '\\');
  char* fslash = strrchr(dir, '/');
  if (fslash > slash) slash = fslash;  /* accept both separators from the shell */
  if (slash) *slash = 0;
  printf("exe=[%s]\n dir=[%s]\n", exe, dir);

  WCHAR exeW[MAX_PATH], dirW[MAX_PATH];
  MultiByteToWideChar(CP_UTF8, 0, exe, -1, exeW, MAX_PATH);
  MultiByteToWideChar(CP_UTF8, 0, dir, -1, dirW, MAX_PATH);

  STARTUPINFOW si; memset(&si, 0, sizeof(si)); si.cb = sizeof(si);
  PROCESS_INFORMATION pi; memset(&pi, 0, sizeof(pi));
  BOOL ok = CreateProcessW(exeW, NULL, NULL, NULL, FALSE, 0, NULL, dirW, &si, &pi);
  if (!ok) { printf("CreateProcess failed: %lu\n", GetLastError()); return 2; }
  g_pid = pi.dwProcessId;
  printf("launched WeaselDeployer.exe pid=%lu\n", (unsigned long)g_pid);

  WaitForInputIdle(pi.hProcess, 5000);
  Sleep(wait_ms);

  DWORD code = 0;
  int alive = GetExitCodeProcess(pi.hProcess, &code) && code == STILL_ACTIVE;
  printf("process alive=%d exit_code=%lu\n", alive, (unsigned long)code);

  printf("top-level windows owned by pid:\n");
  EnumWindows(EnumProc, 0);
  printf("window count = %d\n", g_windows);

  if (g_last) {
    printf("closing settings window...\n");
    PostMessageW(g_last, WM_CLOSE, 0, 0);
    Sleep(800);
  }
  if (GetExitCodeProcess(pi.hProcess, &code) && code == STILL_ACTIVE)
    TerminateProcess(pi.hProcess, 0);
  CloseHandle(pi.hThread);
  CloseHandle(pi.hProcess);
  return 0;
}

int main(int argc, char** argv) {
  if (argc < 2) { printf("usage: ui_probe.exe api|gui [args]\n"); return 2; }
  if (strcmp(argv[1], "api") == 0) return run_api(argc, argv);
  if (strcmp(argv[1], "gui") == 0) return run_gui(argc, argv);
  printf("unknown mode\n"); return 2;
}
