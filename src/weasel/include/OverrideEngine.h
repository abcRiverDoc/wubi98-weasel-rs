#pragma once

// 渲染层覆盖引擎：把「数据库里的覆盖记录」套用到当前这一页候选上。
//
// 关键：删除 / 调序不再改 yaml、不触发重编译；只在 WeaselServer 生成候选列表时
// 在这里过滤 / 重排，并产出「显示序号 → RIME 序号」的映射，选词 / 高亮时按映射
// 翻译，保证「按数字提交到的是你真正看到的那个候选」。

#include <string>
#include <vector>

#include <OverrideDB.h>

namespace candidate_overrides {

// 当前页里 RIME 给出的一条候选（带它在 RIME 菜单里的原始序号）
struct CandView {
  std::string text;
  std::string comment;
  std::string label;  // RIME 给的标签（1/2/3 或字母）
  int rime_index = -1;
};

struct ApplyResult {
  std::vector<CandView> ordered;  // 重排 / 过滤后的显示顺序
  std::vector<int> remap;         // remap[显示序号] = RIME 原始序号
  int highlighted = -1;           // 高亮候选在新顺序里的显示序号
};

// page：当前页候选（已是 RIME 顺序，rime_index 即其在 ctx.menu 中的位置）
// recs：该方案的数据库记录（删 / 调序 / 新增）
// highlighted_rime_index：RIME 报上来的高亮序号
// code：当前输入的编码。传了就把数据库里 Action::Add 且编码匹配的词追加到末尾，
//       这些「虚拟候选」的 rime_index 为 -1 —— RIME 里不存在它们，选中时由
//       服务端直接把文本提交给前端（不走 RIME 的候选机制）。
ApplyResult ApplyOverrides(const std::vector<CandView>& page,
                           const std::vector<Record>& recs,
                           int highlighted_rime_index,
                           const std::string& code = std::string());

}  // namespace candidate_overrides
