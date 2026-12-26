#include "stdafx.h"

#include <OverrideEngine.h>
#include <OverrideDB.h>
#include <WeaselCoreLink.h>
#include <WeaselCoreLinkServer.h>

#include <algorithm>
#include <unordered_map>
#include <unordered_set>

namespace candidate_overrides {

// 渲染层覆盖引擎的核心：把「数据库里的覆盖记录」套用到当前这一页候选上。
//
// 输入：
//   page                当前页候选（已是 RIME 顺序，rime_index 即其在 ctx.menu 中的位置）
//   recs                该方案的数据库记录（删 / 调序；增不在渲染层处理）
//   highlighted_rime_index  RIME 报上来的高亮序号（指向 rime 菜单位置）
//
// 输出：
//   ordered   重排 / 过滤后的显示顺序（每项仍保留它原始的 rime_index）
//   remap     remap[显示序号] = RIME 原始序号；空表示「无覆盖，按恒等处理」
//   highlighted  高亮候选在新显示顺序里的序号（被删则 -1）
//
// 关键点：删除 / 调序只改这里，不碰 yaml、不触发重编译；选词 / 高亮时由
// RimeWithWeaselHandler 按 remap 把「显示序号」翻译回「RIME 序号」，保证
// 「按数字提交到的是你真正看到的那个候选」。
namespace {

// 原始 C++ 实现（2026-11-18 起成为**回落路径**）。
//
// 保留它的两个理由：
//   1. weasel_core.dll 缺失/版本不符/调用异常时要能立刻退回老路，输入法不能因为
//      迁移而不可用；
//   2. 它同时是 Rust 版的对照基准（`src/weasel-rs/tools/gen_oracle.py` 直接编这份源码）。
ApplyResult ApplyOverridesCpp(const std::vector<CandView>& page,
                              const std::vector<Record>& recs,
                              int highlighted_rime_index,
                              const std::string& code) {
  ApplyResult res;
  res.highlighted = highlighted_rime_index;

  // 没有覆盖记录：原样返回，remap 留空（调用方按恒等处理，零开销）。
  if (recs.empty()) {
    res.ordered = page;
    return res;
  }

  // 按 text 维度收拢覆盖意图：删除 = 集合；调序 = 权重表（同 text 取最后一条）；
  // 固定位次 = 目标位置表（AI 候选默认钉在第 5 位）。
  std::unordered_set<std::string> deleted;
  std::unordered_map<std::string, int> weight;
  std::unordered_map<std::string, int> pinned;
  for (const Record& r : recs) {
    if (r.action == Action::Delete) {
      deleted.insert(r.text);
    } else if (r.action == Action::Reorder) {
      weight[r.text] = r.weight;
    } else if (r.action == Action::Pin) {
      if (r.weight > 0)
        pinned[r.text] = r.weight;  // weight = 目标显示位置（1 起）
    }
  }
  // 同一条词既有「调序」又有「固定位次」时，人工调序优先 —— 用户刚亲手
  // 把它顶到第一位，就别再被 AI 的第 5 位规则拽回去。
  for (auto it = pinned.begin(); it != pinned.end();) {
    if (weight.count(it->first))
      it = pinned.erase(it);
    else
      ++it;
  }

  // 1) 过滤被删候选
  std::vector<CandView> kept;
  kept.reserve(page.size());
  for (const CandView& c : page) {
    if (deleted.count(c.text))
      continue;
    kept.push_back(c);
  }

  // 2) 稳定排序：权重降序；权重相同保持原始（rime）顺序。
  //    调序时 DoReorder 会把「想靠前」的候选权重填大，越靠前权重越大。
  std::stable_sort(kept.begin(), kept.end(),
                   [&](const CandView& a, const CandView& b) {
                     int wa = 0, wb = 0;
                     auto ita = weight.find(a.text);
                     if (ita != weight.end())
                       wa = ita->second;
                     auto itb = weight.find(b.text);
                     if (itb != weight.end())
                       wb = itb->second;
                     if (wa != wb)
                       return wa > wb;
                     return a.rime_index < b.rime_index;
                   });

  // 3) 固定位次：把 Pin 记录指向的候选挪到目标显示位置（AI 候选 = 第 5 位）。
  //
  //    这里只在「当前这一页」里挪。AI 词条写进码表时权重给得高，会出现在第
  //    一页最前面，所以挪到第 5 位一定落在可见范围内；万一它压根不在本页
  //    （比如该编码候选太多被挤到后面），这里找不到就直接跳过，不会凭空造
  //    一个候选出来 —— 凭空造会导致它没法通过 RIME 提交。
  //
  //    多条 Pin 时按目标位置升序落位：先占位者先坐，后来的顺延，避免互相踩。
  if (!pinned.empty()) {
    std::vector<std::pair<int, std::string>> wanted;  // (目标位置, 文本)
    wanted.reserve(pinned.size());
    for (const CandView& c : kept) {
      auto it = pinned.find(c.text);
      if (it != pinned.end())
        wanted.emplace_back(it->second, c.text);
    }
    std::stable_sort(wanted.begin(), wanted.end(),
                     [](const std::pair<int, std::string>& a,
                        const std::pair<int, std::string>& b) {
                       return a.first < b.first;
                     });
    for (const auto& w : wanted) {
      size_t from = kept.size();
      for (size_t i = 0; i < kept.size(); ++i) {
        if (kept[i].text == w.second) {
          from = i;
          break;
        }
      }
      if (from == kept.size())
        continue;
      // 绝不挪动「RIME 当前高亮」的那一条。
      //
      // 空格提交的是 RIME 自己的高亮项，而高亮只能在 handle_key 里通过 API 改。
      // 一旦在渲染层把它挪到别处，屏幕上高亮着 A、空格却上屏 B，用户会以为
      // 输入法坏了。宁可不固定位次，也不能让「看到的高亮」和「上屏的候选」分家。
      if (kept[from].rime_index == highlighted_rime_index)
        continue;
      size_t to = static_cast<size_t>(w.first > 0 ? w.first - 1 : 0);
      if (to >= kept.size())
        to = kept.size() - 1;
      if (from == to)
        continue;
      CandView v = kept[from];
      kept.erase(kept.begin() + static_cast<std::ptrdiff_t>(from));
      kept.insert(kept.begin() + static_cast<std::ptrdiff_t>(to), v);
    }
  }

  // 4) 追加「新增词」（Action::Add）。
  //
  // 这些词不在任何码表里，是用户 Ctrl+= 现加的，只能由渲染层凭空显示出来，
  // 所以 rime_index 标成 -1：选中时服务端不走 RIME 的候选机制，而是直接把
  // 文本提交给前端（见 RimeWithWeaselHandler 里对 -1 的处理）。
  //
  // 这样做的好处是「加完立刻可用」，不用改 37 万行的码表、不用重新部署。
  if (!code.empty()) {
    std::unordered_set<std::string> present;
    for (const CandView& c : kept)
      present.insert(c.text);

    std::vector<CandView> adds;
    for (const Record& r : recs) {
      if (r.action != Action::Add)
        continue;
      if (r.code != code)
        continue;
      if (deleted.count(r.text))
        continue;
      if (!present.insert(r.text).second)
        continue;  // 码表里已经有同名词，不重复显示
      CandView v;
      v.text = r.text;
      v.rime_index = -1;
      adds.push_back(std::move(v));
    }

    // 2026-12-06 修复（与 Rust overrides.rs 同步）：旧实现把新增词无条件插到
    // 第一位，无论 Reorder 权重多大都压不过它 —— fifd 下用户加的词永远第一，
    // Ctrl+2 调别的词虽写入了权重，屏幕上却毫无变化（用户报「调序失效」）。
    //
    // 现在按权重分派：kept 在第 2 步已按权重降序排好（有 Reorder 记录的在前）。
    // boundary 是「有权重 / 无权重」的分界：
    //   · 被 Ctrl+数字 调过序的新增词 → 按权重降序插入头部，压过普通新增词；
    //   · 未调序的新增词 → 放到尾部组（未调序码表候选）之前，保持
    //     「加完编码直接空格上屏」的体验。
    if (!adds.empty()) {
      size_t boundary = 0;
      while (boundary < kept.size() && weight.count(kept[boundary].text))
        ++boundary;
      std::vector<CandView> head(kept.begin(), kept.begin() + static_cast<std::ptrdiff_t>(boundary));
      std::vector<CandView> tail(kept.begin() + static_cast<std::ptrdiff_t>(boundary), kept.end());
      std::vector<CandView> adds_normal;
      for (const CandView& v : adds) {
        auto it = weight.find(v.text);
        if (it != weight.end()) {
          int wv = it->second;
          size_t at = head.size();
          for (size_t i = 0; i < head.size(); ++i) {
            auto hit = weight.find(head[i].text);
            if (hit == weight.end() || hit->second < wv) {
              at = i;
              break;
            }
          }
          head.insert(head.begin() + static_cast<std::ptrdiff_t>(at), v);
        } else {
          adds_normal.push_back(v);
        }
      }
      kept = head;
      kept.insert(kept.end(), adds_normal.begin(), adds_normal.end());
      kept.insert(kept.end(), tail.begin(), tail.end());
    }
  }

  // 5) 生成 remap 与高亮
  res.ordered = std::move(kept);
  res.remap.reserve(res.ordered.size());
  for (const CandView& c : res.ordered)
    res.remap.push_back(c.rime_index);

  res.highlighted = -1;
  for (size_t i = 0; i < res.ordered.size(); ++i) {
    if (res.ordered[i].rime_index == highlighted_rime_index) {
      res.highlighted = static_cast<int>(i);
      break;
    }
  }
  return res;
}

}  // namespace

namespace {

// 协议里制表符与换行是分隔符，字段内不能出现（候选文本来自词库单行，正常不会有）。
std::string CleanField(const std::string& s) {
  std::string out = s;
  for (char& c : out) {
    if (c == '\t' || c == '\n' || c == '\r')
      c = ' ';
  }
  return out;
}

// 把一行按 \t 切开（保留空字段，与原协议一致）。
bool SplitTab(const std::string& line, std::vector<std::string>* out) {
  out->clear();
  size_t start = 0;
  while (true) {
    const size_t tb = line.find('\t', start);
    if (tb == std::string::npos) {
      out->push_back(line.substr(start));
      break;
    }
    out->push_back(line.substr(start, tb - start));
    start = tb + 1;
  }
  return true;
}

// 解析 Rust 返回的报文，还原成 C++ 侧的结构。
// 注意：Rust 只决定**顺序与映射**，comment / label 这类字段不在协议里，
// 这里按 rime_index 回查原始 page 还原（rime_index 在页内唯一）。
bool ParseWire(const std::string& wire,
               const std::vector<CandView>& page,
               ApplyResult* res) {
  std::unordered_map<int, const CandView*> by_index;
  by_index.reserve(page.size());
  for (const CandView& c : page)
    by_index[c.rime_index] = &c;

  bool got_x = false;
  std::vector<std::string> f;
  size_t pos = 0;
  while (pos <= wire.size()) {
    const size_t nl = wire.find('\n', pos);
    std::string line =
        (nl == std::string::npos) ? wire.substr(pos) : wire.substr(pos, nl - pos);
    pos = (nl == std::string::npos) ? wire.size() + 1 : nl + 1;
    if (!line.empty() && line.back() == '\r')
      line.pop_back();
    if (line.empty())
      continue;

    SplitTab(line, &f);
    if (f.empty())
      continue;

    if (f[0] == "O" && f.size() >= 3) {
      CandView v;
      v.rime_index = atoi(f[1].c_str());
      if (v.rime_index >= 0) {
        auto it = by_index.find(v.rime_index);
        if (it != by_index.end())
          v = *it->second;  // 完整还原（含 comment / label）
        else
          v.text = f[2];  // 理论上不会发生，兜底
      } else {
        v.text = f[2];  // 虚拟候选，只能从报文取文本
      }
      res->ordered.push_back(std::move(v));
    } else if (f[0] == "M" && f.size() >= 2) {
      res->remap.push_back(atoi(f[1].c_str()));
    } else if (f[0] == "X" && f.size() >= 2) {
      res->highlighted = atoi(f[1].c_str());
      got_x = true;
    }
  }
  return got_x;
}

}  // namespace

ApplyResult ApplyOverrides(const std::vector<CandView>& page,
                           const std::vector<Record>& recs,
                           int highlighted_rime_index,
                           const std::string& code) {
  // 2026-11-18：优先走 Rust 核心（weasel_core.dll）。
  //
  // 迁移策略是「并行实现 + 可回落」：Rust 版先在
  // `src/weasel-rs/check_overrides.sh` 里与这份 C++ 原实现做过逐字节对照，
  // 运行时再兜一层 —— DLL 缺失、ABI 不符、报文解析失败，任何一环出问题都退回
  // ApplyOverridesCpp。输入法的底线是「永远能打字」，不能因为迁移而变脆。
  if (weasel_core_link::Available()) {
    std::string in;
    in.reserve(256 + page.size() * 32 + recs.size() * 40);
    for (const CandView& c : page) {
      in += "P\t";
      in += std::to_string(c.rime_index);
      in += '\t';
      in += CleanField(c.text);
      in += '\n';
    }
    for (const Record& r : recs) {
      in += "R\t";
      in += std::to_string(static_cast<int>(r.action));
      in += '\t';
      in += std::to_string(r.weight);
      in += '\t';
      in += CleanField(r.code);
      in += '\t';
      in += CleanField(r.text);
      in += '\n';
    }
    in += "H\t";
    in += std::to_string(highlighted_rime_index);
    in += "\nC\t";
    in += CleanField(code);
    in += '\n';

    std::string out;
    if (weasel_core_link::ApplyOverrides(in, &out)) {
      ApplyResult res;
      if (ParseWire(out, page, &res)) {
        // 报文合法性的最低要求：页非空时不能给出空结果（那等于把候选吃光）。
        if (!page.empty() && res.ordered.empty()) {
          // 落到下面走 C++
        } else {
          return res;
        }
      }
    }
  }
  return ApplyOverridesCpp(page, recs, highlighted_rime_index, code);
}

}  // namespace candidate_overrides
