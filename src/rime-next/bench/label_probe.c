/* label_probe.c - reproduce the "wrong candidate numbers after delete" bug.
 *
 * The C++ frontend (_GetCandidateInfo) numbers candidates like this:
 *   if (ctx.select_labels)                 label[i] = (i+1)%10   // display pos
 *   else if (ctx.menu.select_keys)         label[i] = select_keys[ri]  // rime index!
 * where ri is the ORIGINAL rime index kept in res.ordered[i].rime_index.
 *
 * After ApplyOverrides deletes/reorders candidates, ri no longer equals the
 * display position i, so select_keys[ri] produces skipped / duplicated
 * numbers. This probe reads a real context from the DLL and replays that
 * rendering logic for a delete and a reorder.
 *
 * usage: label_probe.exe <rime.dll>
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <windows.h>
#include "rime_api.h"

typedef RimeApi* (*GetApiFn)(void);

static void utf8_from_w(const WCHAR* w, char* out, int cap) { (void)w; (void)cap; if (out) out[0] = 0; }

static const char* SHARED = "C:\\Program Files\\Rime\\weasel-1.0.0.0\\data";
static const char* USERD = "C:\\Users\\ddc\\AppData\\Roaming\\Rime";

static void show(const char* title, const int* ri, int n, const char* selkeys,
                 int labels_present, const char* const* texts) {
  printf("\n%s\n", title);
  printf("  %-6s %-10s %-24s %-24s %s\n", "disp", "rime_idx",
         "branch2 select_keys[ri]", "branch1 (i+1)%10", "word");
  int bad = 0;
  for (int i = 0; i < n; ++i) {
    char b2[32], b1[32];
    /* Frontend branch 2 (taken when select_labels == NULL). */
    size_t klen = selkeys ? strlen(selkeys) : 0;
    int r = ri[i];
    if (!selkeys || r < 0 || (size_t)r >= klen) {
      snprintf(b2, sizeof(b2), "<OUT-OF-RANGE ri=%d>", r);
    } else {
      snprintf(b2, sizeof(b2), "%c", selkeys[r]);
    }
    snprintf(b1, sizeof(b1), "%d", (i + 1) % 10);
    printf("  %-6d %-10d %-24s %-24s %s\n", i, r, b2, b1,
           texts ? texts[r >= 0 ? r : 0] : "");
    if (strcmp(b2, b1) != 0) ++bad;
  }
  printf("  ACTIVE branch = %s\n",
         labels_present
             ? "branch1 (display position) -> numbers 1,2,3... CORRECT"
             : "branch2 (select_keys[ri]) -> WRONG numbers after delete/reorder");
  if (labels_present) {
    printf("  branch2 counterfactual mismatches = %d (NOT used, shown for comparison)\n", bad);
  } else {
    printf("  branch2 mismatches    = %d  %s\n", bad,
           bad ? "<< BUG: numbers skip / duplicate after this operation" : "(OK)");
  }
}

int main(int argc, char** argv) {
  const char* dll = argc >= 2 ? argv[1]
      : "C:\\Program Files\\Rime\\weasel-1.0.0.0\\rime.dll";
  HMODULE mod = LoadLibraryA(dll);
  if (!mod) { printf("LoadLibrary failed: %lu\n", GetLastError()); return 2; }
  GetApiFn get_api = (GetApiFn)GetProcAddress(mod, "rime_get_api");
  if (!get_api) { printf("no rime_get_api export\n"); return 2; }
  RimeApi* api = get_api();

  RimeTraits t; memset(&t, 0, sizeof(t));
  t.data_size = sizeof(RimeTraits) - sizeof(t.data_size);
  t.shared_data_dir = SHARED;
  t.user_data_dir = USERD;
  t.prebuilt_data_dir = SHARED;
  t.distribution_name = "Weasel";
  t.distribution_code_name = "weasel";
  t.distribution_version = "1.0.0.0";
  t.app_name = "rime.weasel";
  api->setup(&t);
  api->initialize(NULL);
  api->start_maintenance(False);

  RimeSessionId sid = api->create_session();
  api->process_key(sid, 'w', 0);
  api->process_key(sid, 'q', 0);
  RimeContext c; memset(&c, 0, sizeof(c));
  if (!api->get_context(sid, &c)) { printf("get_context failed\n"); return 3; }
  int n = (int)c.menu.num_candidates;
  printf("dll=[%s]\n", dll);
  printf("candidates=%d select_keys=\"%s\" (len=%d)\n", n,
         c.menu.select_keys ? c.menu.select_keys : "(NULL)",
         c.menu.select_keys ? (int)strlen(c.menu.select_keys) : 0);
  printf("select_labels=%s\n", c.select_labels ? "NON-NULL" : "NULL");
  const char* texts[16] = {0};
  for (int i = 0; i < n && i < 16; ++i)
    texts[i] = c.menu.candidates[i].text ? c.menu.candidates[i].text : "";

  /* Identity: no overrides. */
  int id[16];
  for (int i = 0; i < n && i < 16; ++i) id[i] = i;
  show("A. no delete/reorder (control)", id, n, c.menu.select_keys,
       c.select_labels != NULL, texts);

  /* Delete display candidate #2 -> ApplyOverrides drops rime_index 1. */
  int del[16], dn = 0;
  for (int i = 0; i < n && i < 16; ++i)
    if (i != 1) del[dn++] = i;
  show("B. after DELETING candidate #2 (rime_index 1 removed)", del, dn,
       c.menu.select_keys, c.select_labels != NULL, texts);

  /* Reorder: display candidate #3 promoted to first. */
  int re[16], rn = 0;
  if (n > 2) re[rn++] = 2;
  for (int i = 0; i < n && i < 16; ++i)
    if (i != 2) re[rn++] = i;
  show("C. after REORDER (candidate #3 promoted to first)", re, rn,
       c.menu.select_keys, c.select_labels != NULL, texts);

  api->free_context(&c);
  api->destroy_session(sid);
  api->finalize();
  return 0;
}
