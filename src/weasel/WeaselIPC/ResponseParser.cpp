#include "stdafx.h"
#include <StringAlgorithm.hpp>
#include <WeaselIPC.h>
#include "Deserializer.h"
#include <WeaselCoreLink.h>

using namespace weasel;

ResponseParser::ResponseParser(std::wstring* commit,
                               Context* context,
                               Status* status,
                               Config* config,
                               UIStyle* style)
    : p_commit(commit),
      p_context(context),
      p_status(status),
      p_config(config),
      p_style(style) {
  Deserializer::Initialize(this);
}

bool ResponseParser::operator()(LPWSTR buffer, UINT length) {
  wbufferstream bs(buffer, length);
  std::wstring line;
  while (bs.good()) {
    std::getline(bs, line);
    if (!bs.good())
      return false;

    // file ends
    if (line == L".")
      break;

    Feed(line);
  }
  return bs.good();
}

void ResponseParser::FeedCpp(const std::wstring& line) {
  // ignore blank lines and comments
  if (line.empty() || line.find_first_of(L'#') == 0)
    return;

  Deserializer::KeyType key;
  std::wstring value;

  // extract key (split by L'.') and value
  std::wstring::size_type sep_pos = line.find_first_of(L'=');
  if (sep_pos == std::wstring::npos)
    return;
  split(key, line.substr(0, sep_pos), L".");
  if (key.empty())
    return;
  value = line.substr(sep_pos + 1);

  // first part of the key serve as action type
  std::wstring const& action = key[0];

  // get required action deserializer instance
  std::map<std::wstring, Deserializer::Ptr>::iterator i =
      deserializers.find(action);
  if (i == deserializers.end()) {
    // line ignored... since corresponding deserializer is not active
    return;
  }

  // dispatch
  Deserializer::Ptr p = i->second;
  p->Store(key, value);
}

void ResponseParser::Feed(const std::wstring& line) {
  // 2026-11-18 紧急回退：Rust 版行解析会导致**候选窗完全不出候选**。
  //
  // 根因：`ctx.cand` 的 value 是 boost `text_woarchive` 的输出，里面可能含
  // 非 ASCII 字节。旧的 Rust 路径把 wstring 转成 UTF-8 再转回来
  // （`wtou8` → `u8tow`），遇到非法 UTF-8 序列就会用替换字符毁掉数据，
  // 于是 `_StoreCand` 里的 boost 解析失败 → 候选数组为空 → 界面上没有候选。
  // 服务端日志（`_GetCandidateInfo: n=3 ordered=3`）证明服务端是好的，
  // 问题只在这一层。
  //
  // 正确做法：跨 FFI 传**原始 UTF-16LE 字节**而不是 UTF-8 字符串，
  // 或者只让 Rust 做「忽略判断 + key 拆分」，value 由 C++ 自己 substr。
  // 在做出正确的版本之前，这里保持纯 C++ 实现。
  FeedCpp(line);
#if 0  // ↓ 以下 Rust 路径已停用，等改为「UTF-16LE 直传」后再启用

  // 2026-11-18：整行拆解交给 Rust（weasel_ipc_parse_line）。
  //
  // 迁移理由不是性能（这段逻辑本身很快），而是**规则集中**：空行、注释行、
  // 没有 '='、key 为空 —— 这四种「该忽略」的情况原来散在函数各处，
  // 漏一个就会出现「某行被当成有效字段」的诡异 bug。现在规则只写在
  // `ipc_wire::parse_line` 一处，且由 11 项单测看着。
  //
  // 失败时无条件回落 FeedCpp：这是按键热路径，Rust 不可用时输入法必须照常工作。
  if (weasel_core_link::Available()) {
    std::string out;
    if (weasel_core_link::ParseIpcLine(wtou8(line), &out)) {
      if (out.empty())
        return;  // 该行应忽略
      // 拆成 action / key... / value（字段用 '\x1f' 分隔）
      std::vector<std::string> f;
      size_t start = 0;
      for (;;) {
        const size_t sp = out.find('\x1f', start);
        if (sp == std::string::npos) {
          f.push_back(out.substr(start));
          break;
        }
        f.push_back(out.substr(start, sp - start));
        start = sp + 1;
      }
      if (f.size() < 2)
        return;
      Deserializer::KeyType key;
      key.reserve(f.size() - 1);
      for (size_t i = 0; i + 1 < f.size(); ++i)
        key.push_back(u8tow(f[i]));
      if (key.empty())
        return;
      const std::wstring& action = key[0];
      auto i = deserializers.find(action);
      if (i == deserializers.end())
        return;  // 没有对应的 deserializer：静默忽略（向前兼容）
      i->second->Store(key, u8tow(f.back()));
      return;
    }
  }
  FeedCpp(line);
#endif
}
