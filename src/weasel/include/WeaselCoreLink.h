#pragma once

// Rust 核心（weasel_core.dll）的加载与调用封装（2026-11-18）。
//
// 为什么单独一个文件：DLL 是**可选依赖** —— 缺了它输入法也必须能用。
// 所以加载逻辑、失败回落、ABI 校验集中在这里，业务代码只管
// 「调一下，拿到就用，拿不到就走老路」。
//
// # 2026-11-19 拆分说明（重要）
//
// 本头是**前后端共用**的（`weaselx64.dll` 与 `WeaselServer.exe` 都 include）。
// 构建门禁的时间链规则是「产物必须新于它依赖的所有源码」，而前端产物的依赖
// 目录里含 `src/weasel/include` —— 于是**每加一个服务端专用接口，前端 DLL
// 就被判定过期、必须重编**（连续踩了三轮，每次多 5 分钟编译 + 一次重启）。
//
// 现在本头**只保留前端也用的 8 个接口**（布局 / 窗口 / IPC 解析）。
// 服务端专用的一律放 `WeaselCoreLinkServer.h`（已加入
// `check_core_files.py` 的 `SERVER_ONLY_HEADERS`，算前端时间链时排除）：
//   覆盖库 OverridesDb*、覆盖引擎 ApplyOverrides、词典写操作 Dict*/Resolve*/
//   Find*、时间展开 SpecialExpandTime、五笔取码 Wubi*、前缀判据 IsPrefixMode、
//   以及诊断用的 LoadedPath。
//
// 服务端的 .cpp 两个头都要 include；前端只 include 本头。
// **往本头加东西前先问一句：前端真的用得到吗？**

#include <string>
#include <vector>

namespace weasel_core_link {

// 解析一行 IPC 报文（`key.path=value`）。
// 输出：`action \x1f key2 \x1f ... \x1f value`；该行应被忽略时 out 为空。
// 返回 false = Rust 不可用（调用方回落 C++ 实现）。
bool ParseIpcLine(const std::string& line_utf8, std::string* out);

// 横向布局（影子比对用）：传行式报文，返回矩形报文。
// 返回 false = Rust 不可用。
bool LayoutHorizontal(const std::string& input_wire, std::string* output_wire);

// 候选窗 owner 判定（2026-11-18）：0 = 可当 owner，1..5 = 拒绝理由。
// `loose != 0` 时不要求窗口「可见」（Chromium 顶层窗会被误判为不可见）。
int HostWindowOk(long long hwnd, long long candidate_hwnd, unsigned long self_pid, int loose);

// 竖排布局（默认布局）：传行式报文，返回矩形报文。false = Rust 不可用。
bool LayoutVertical(const std::string& input_wire, std::string* output_wire);

// 竖排 + 自动换行布局（5b 影子比对用）。
// 与 LayoutVertical 是两套算法：生产配置 `vertical_text_with_wrap: true`
// 走这条分支（候选超高即换列 + 按方向镜像列序）。
// false = Rust 不可用（老 DLL 没有该导出）。
bool LayoutVerticalWrap(const std::string& input_wire, std::string* output_wire);

// 内联行布局（preedit / aux）。成功时返回 true 并写回矩形与推进后的尺寸。
bool LayoutInlineRect(int vertical, int is_preedit, int cx, int cy, int pgw,
                      int pgh, int base_coord, int margin_x, int offset_y,
                      int margin_y, int spacing, int show_status_icon,
                      int width, int height, long* l, long* t, long* r,
                      long* b, int* new_w, int* new_h);

// 候选窗定位。成功返回 true 并写回 x / y / sticky / istorepos。
bool Reposition(int work_l, int work_t, int work_r, int work_b, int win_w,
                int win_h, int in_l, int in_t, int in_b, int shadow_r,
                int sh_off_x, int sh_off_y, int sh_trans, int lo_x, int lo_y,
                int vtext, int vtext_ltr, int is_vert, int auto_rev, int adj,
                int sticky, int istorepos, int* x, int* y, int* out_sticky,
                int* out_istorepos);

// 状态图标布局。成功时写回矩形与尺寸。
bool LayoutStatusIcon(int vertical_text, int show, int pl, int pt, int pr,
                      int pb, int al, int at, int ar, int ab, int spacing,
                      int margin_x, int margin_y, int offset_x, int offset_y,
                      int vwrap, int fullscreen, int border, int width,
                      int height, long* l, long* t, long* r, long* b,
                      int* new_w, int* new_h);

// DLL 是否已成功加载（诊断用）。
bool Available();

}  // namespace weasel_core_link
