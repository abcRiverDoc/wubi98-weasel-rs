#pragma once

// 极简 JSON 读写（object / array / string / number / true / false / null）。
//
// 2026-12-13 从 AiCandidate.h 抽出为独立工具：它原本只服务于 ai_config.json，
// 后来被词典反查窗口的 dict_query.json（词典列表 / 字号 / 顺序 / 隐藏）复用。
// AI 候选需求已取消并清除，但 dict_query.json 仍需要这套解析器，故独立保留。
//
// 字符串支持 \n \t \" \\ \/ \uXXXX（含代理对）；UTF-8 多字节序列直接透传
// （中文的字节里不会出现 0x22 或 0x5C）。不引入第三方库、不改 vcxproj 依赖。

#include <string>
#include <string_view>
#include <utility>
#include <vector>

namespace candidate_ops {

struct Json {
  enum Type { kNull, kBool, kNum, kStr, kArr, kObj } type = kNull;
  bool boolean = false;
  double number = 0;
  std::string text;
  std::vector<Json> items;
  std::vector<std::pair<std::string, Json>> fields;

  const Json* Find(std::string_view key) const {
    for (const auto& kv : fields)
      if (kv.first == key)
        return &kv.second;
    return nullptr;
  }
  std::string Str(std::string_view key, const std::string& def) const {
    const Json* v = Find(key);
    return (v && v->type == kStr) ? v->text : def;
  }
  double Num(std::string_view key, double def) const {
    const Json* v = Find(key);
    return (v && v->type == kNum) ? v->number : def;
  }
  bool Bool(std::string_view key, bool def) const {
    const Json* v = Find(key);
    if (!v)
      return def;
    if (v->type == kBool)
      return v->boolean;
    if (v->type == kNum)
      return v->number != 0;
    if (v->type == kStr)
      return v->text == "true" || v->text == "1";
    return def;
  }
};

// 解析一段 JSON 文本；失败返回 false。
bool JsonParse(std::string_view s, Json& out);

}  // namespace candidate_ops
