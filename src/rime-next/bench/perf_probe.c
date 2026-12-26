// perf_probe.c —— 引擎性能对照探针（原生 librime vs Rust 移植版）
//
// 为什么要这样一个探针：probe.exe 只输出候选结果、不输出耗时；而拿进程
// 运行总时间对比会把「进程启动 + DLL 加载」算进去，噪声太大。这里在**一次
// 进程内**完成：加载指定 rime.dll → 初始化 → 部署 → 跑同一套按键 → 报分段耗时。
// 两边用同一份探针、同一份配置、同一台机器，差异就只剩引擎本身。
//
// 测四个指标：
//   T1 init      RimeSetup + RimeInitialize（含加载方案与 prism 检验）
//   T2 deploy    RimeStartMaintenance(full_check) + JoinMaintenanceThread
//   T3 key       每键 RimeProcessKey 的平均耗时（1000 次，含首次 translate）
//   T4 context   每键 RimeGetContext + FreeContext 的平均耗时（候选组装）
//
// 用法：perf_probe.exe <rime.dll> <shared_data_dir> <user_dir> [key_bytes] [repeat]
//   key_bytes 默认 "lgyilgyi..."（可传十六进制串，见下）
//
// 编译（MSVC）：
//   cl /O2 /nologo perf_probe.c /link /SUBSYSTEM:CONSOLE

#define _CRT_SECURE_NO_WARNINGS
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <windows.h>
#include "rime_api.h"

static double g_freq_inv_ms = 0.0;

static void init_timer(void) {
  LARGE_INTEGER f;
  QueryPerformanceFrequency(&f);
  g_freq_inv_ms = 1000.0 / (double)f.QuadPart;
}

static double now_ms(void) {
  LARGE_INTEGER c;
  QueryPerformanceCounter(&c);
  return (double)c.QuadPart * g_freq_inv_ms;
}

/// 模拟一次真实按键：keycode 用 ASCII，mask=0。
static void press(RimeApi* api, RimeSessionId sid, int ch) {
  api->process_key(sid, (int)ch, 0);
}

int main(int argc, char** argv) {
  if (argc < 4) {
    printf("usage: perf_probe.exe <rime.dll> <shared> <user> [repeat]\n");
    return 2;
  }
  const char* dll_path = argv[1];
  const char* shared = argv[2];
  const char* user = argv[3];
  int repeat = (argc >= 5) ? atoi(argv[4]) : 200;
  if (repeat < 1) repeat = 200;

  init_timer();

  HMODULE mod = LoadLibraryA(dll_path);
  if (!mod) {
    printf("FAIL LoadLibrary(%s) err=%lu\n", dll_path, GetLastError());
    return 3;
  }
  typedef RimeApi* (*GetApiFn)(void);
  GetApiFn get_api = (GetApiFn)GetProcAddress(mod, "rime_get_api");
  if (!get_api) {
    printf("FAIL no rime_get_api\n");
    return 4;
  }

  double t_load = now_ms();  // 从进程开始到 LoadLibrary 返回（近似）
  RimeApi* api = get_api();
  if (!api) {
    printf("FAIL rime_get_api() null\n");
    return 5;
  }

  // ---- T1: setup + initialize ----
  RIME_STRUCT(RimeTraits, traits);
  traits.shared_data_dir = shared;
  traits.user_data_dir = user;
  traits.distribution_name = "perf";
  traits.distribution_code_name = "perf";
  traits.distribution_version = "0.1";
  traits.app_name = "rime.perf";
  traits.min_log_level = 0;  // 0=INFO 便于对照官方引擎的部署错误

  double t0 = now_ms();
  api->setup(&traits);
  // 必须传 NULL：传 traits 会让引擎走「已配置好、不必部署」的分支，
  // 表现是 start_maintenance 立即返回、user 目录一个文件都不产。
  // 现有 probe 也是这么调的（见 bench/seq_probe.c）。
  api->initialize(NULL);
  double t_init = now_ms() - t0;

  // ---- T2: 全量部署 ----
  //
  // 走 `deployer_*` 而不是 `start_maintenance`：后者在「user 目录里已经有
  // default.yaml」时会认为无事可做、立即返回（实测 0.00 ms，build/ 空）。
  // deployer 路径是 librime 真正用来编译 prism/table 的入口。
  double t1 = now_ms();
  api->deployer_initialize(&traits);
  api->prebuild();
  Bool deployed = api->deploy();
  double t_deploy = now_ms() - t1;
  if (!deployed) printf("  [warn] deploy() 返回 0（可能有方案未构建成功）\n");

  RimeSessionId sid = api->create_session();
  if (!sid) {
    printf("FAIL create_session\n");
    return 6;
  }

  // 第 7 个参数可指定方案（默认用 schema_list 第一项）。
  if (argc >= 7 && api->select_schema) {
    Bool ok = api->select_schema(sid, argv[6]);
    printf("select_schema(%s) = %d\n", argv[6], ok);
  }

  // ---- T3/T4: 按键与候选 ----
  // 键序列：用五笔真实编码循环（lgyi=图表语法 / wqvb=你好 …）
  // 键序列可用第 6 个参数覆盖；默认用拼音（两个引擎都支持 luna_pinyin，
  // 保证「相同输入 → 相同工作量」）。测五笔时传 "lgyiwqvb..." 即可。
  const char* seq = (argc >= 6) ? argv[5] : "nihaomajintiantianqi";
  const int seq_len = (int)strlen(seq);

  // 预热：先跑一遍，把 prism 页缓存、正则编译等一次性开销排除在统计外
  for (int i = 0; i < seq_len; ++i) {
    press(api, sid, seq[i]);
    RIME_STRUCT(RimeContext, ctx);
    if (api->get_context(sid, &ctx)) api->free_context(&ctx);
    press(api, sid, 0xff0d);  // Return 清空组合
  }

  double key_total = 0.0, ctx_total = 0.0;
  long key_n = 0, ctx_n = 0;
  int ctx_cands = 0;

  for (int r = 0; r < repeat; ++r) {
    for (int i = 0; i < seq_len; ++i) {
      double a = now_ms();
      press(api, sid, seq[i]);
      double b = now_ms();
      key_total += (b - a);
      ++key_n;

      double c = now_ms();
      RIME_STRUCT(RimeContext, ctx);
      if (api->get_context(sid, &ctx)) {
        ctx_cands += ctx.menu.num_candidates;
        // LRN_DUMP_CANDS=1：打印本条输入的 preedit 与前几条候选文本，
        // 用于人工核对「优化后功能没变」（自动化断言看 verify_all.sh）。
        static int dump = -1;
        if (dump < 0) dump = getenv("LRN_DUMP_CANDS") ? 1 : 0;
        if (dump && ctx.menu.num_candidates > 0) {
          printf("  [cands] preedit=%s  n=%d :",
                 ctx.composition.preedit ? ctx.composition.preedit : "",
                 ctx.menu.num_candidates);
          int lim = ctx.menu.num_candidates < 6 ? ctx.menu.num_candidates : 6;
          for (int k = 0; k < lim; k++) {
            const char *t = ctx.menu.candidates[k].text;
            printf(" %s", t ? t : "");
          }
          printf("\n");
        }
        api->free_context(&ctx);
      }
      double d = now_ms();
      ctx_total += (d - c);
      ++ctx_n;
    }
    press(api, sid, 0xff0d);  // Return 清空，进入下一轮
  }

  double t_end = now_ms();

  api->destroy_session(sid);
  // 不调 finalize：进程退出时 DLL 会自己收尾，避免把 finalize 的 IO 算进任何一段

  int major = 0, minor = 0, patch = 0;
  const char* ver = api->get_version();
  if (ver) sscanf(ver, "%d.%d.%d", &major, &minor, &patch);

  printf("=== %s ===\n", dll_path);
  printf("version          : %s\n", ver ? ver : "?");
  printf("T1 init          : %8.2f ms\n", t_init);
  printf("T2 deploy(full)  : %8.2f ms\n", t_deploy);
  printf("T3 key avg       : %8.4f ms  (%ld 次)\n", key_total / (double)key_n, key_n);
  printf("T4 context avg   : %8.4f ms  (%ld 次, 共 %d 条候选)\n",
         ctx_total / (double)ctx_n, ctx_n, ctx_cands);
  printf("T5 total         : %8.2f ms  (LoadLibrary 之后到结束)\n", t_end - t_load);

  return 0;
}
