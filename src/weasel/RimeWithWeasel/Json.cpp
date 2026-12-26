#include "stdafx.h"

#include <Json.h>

#include <string>
#include <string_view>
#include <vector>

namespace candidate_ops {
namespace {

// 极简 JSON 解析实现：从原 AiCandidate.cpp 逐字节抽取（2026-12-13 AI 残留清除）。
// struct Json 定义见 Json.h；只保留 dict_query.json 反查功能所需的解析能力。

void SkipWs(std::string_view s, size_t& i) {
  while (i < s.size() &&
         (s[i] == ' ' || s[i] == '\t' || s[i] == '\n' || s[i] == '\r'))
    ++i;
}

void AppendUtf8(std::string& out, unsigned cp) {
  if (cp < 0x80) {
    out.push_back(static_cast<char>(cp));
  } else if (cp < 0x800) {
    out.push_back(static_cast<char>(0xC0 | (cp >> 6)));
    out.push_back(static_cast<char>(0x80 | (cp & 0x3F)));
  } else if (cp < 0x10000) {
    out.push_back(static_cast<char>(0xE0 | (cp >> 12)));
    out.push_back(static_cast<char>(0x80 | ((cp >> 6) & 0x3F)));
    out.push_back(static_cast<char>(0x80 | (cp & 0x3F)));
  } else {
    out.push_back(static_cast<char>(0xF0 | (cp >> 18)));
    out.push_back(static_cast<char>(0x80 | ((cp >> 12) & 0x3F)));
    out.push_back(static_cast<char>(0x80 | ((cp >> 6) & 0x3F)));
    out.push_back(static_cast<char>(0x80 | (cp & 0x3F)));
  }
}

bool ParseHex4(std::string_view s, unsigned& v) {
  if (s.size() < 4)
    return false;
  v = 0;
  for (size_t k = 0; k < 4; ++k) {
    char c = s[k];
    v <<= 4;
    if (c >= '0' && c <= '9')
      v |= static_cast<unsigned>(c - '0');
    else if (c >= 'a' && c <= 'f')
      v |= static_cast<unsigned>(c - 'a' + 10);
    else if (c >= 'A' && c <= 'F')
      v |= static_cast<unsigned>(c - 'A' + 10);
    else
      return false;
  }
  return true;
}

bool ParseString(std::string_view s, size_t& i, std::string& out) {
  if (i >= s.size() || s[i] != '"')
    return false;
  ++i;
  out.clear();
  while (i < s.size()) {
    char c = s[i];
    if (c == '"') {
      ++i;
      return true;
    }
    if (c != '\\') {
      out.push_back(c);
      ++i;
      continue;
    }
    ++i;
    if (i >= s.size())
      return false;
    char e = s[i++];
    switch (e) {
      case '"': out.push_back('"'); break;
      case '\\': out.push_back('\\'); break;
      case '/': out.push_back('/'); break;
      case 'b': out.push_back('\b'); break;
      case 'f': out.push_back('\f'); break;
      case 'n': out.push_back('\n'); break;
      case 'r': out.push_back('\r'); break;
      case 't': out.push_back('\t'); break;
      case 'u': {
        unsigned cp = 0;
        if (!ParseHex4(s.substr(i), cp))
          return false;
        i += 4;
        if (cp >= 0xD800 && cp <= 0xDBFF && i + 5 < s.size() &&
            s[i] == '\\' && s[i + 1] == 'u') {
          unsigned lo = 0;
          if (ParseHex4(s.substr(i + 2), lo) && lo >= 0xDC00 &&
              lo <= 0xDFFF) {
            cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
            i += 6;
          }
        }
        AppendUtf8(out, cp);
        break;
      }
      default:
        return false;
    }
  }
  return false;
}

bool ParseValue(std::string_view s, size_t& i, Json& out);

bool ParseArray(std::string_view s, size_t& i, Json& out) {
  out.type = Json::kArr;
  ++i;
  SkipWs(s, i);
  if (i < s.size() && s[i] == ']') {
    ++i;
    return true;
  }
  for (;;) {
    Json v;
    if (!ParseValue(s, i, v))
      return false;
    out.items.push_back(v);
    SkipWs(s, i);
    if (i < s.size() && s[i] == ',') {
      ++i;
      continue;
    }
    if (i < s.size() && s[i] == ']') {
      ++i;
      return true;
    }
    return false;
  }
}

bool ParseObject(std::string_view s, size_t& i, Json& out) {
  out.type = Json::kObj;
  ++i;
  SkipWs(s, i);
  if (i < s.size() && s[i] == '}') {
    ++i;
    return true;
  }
  for (;;) {
    SkipWs(s, i);
    std::string key;
    if (!ParseString(s, i, key))
      return false;
    SkipWs(s, i);
    if (i >= s.size() || s[i] != ':')
      return false;
    ++i;
    Json v;
    if (!ParseValue(s, i, v))
      return false;
    out.fields.emplace_back(key, v);
    SkipWs(s, i);
    if (i < s.size() && s[i] == ',') {
      ++i;
      continue;
    }
    if (i < s.size() && s[i] == '}') {
      ++i;
      return true;
    }
    return false;
  }
}

bool ParseValue(std::string_view s, size_t& i, Json& out) {
  SkipWs(s, i);
  if (i >= s.size())
    return false;
  const char c = s[i];
  if (c == '{')
    return ParseObject(s, i, out);
  if (c == '[')
    return ParseArray(s, i, out);
  if (c == '"') {
    out.type = Json::kStr;
    return ParseString(s, i, out.text);
  }
  if (s.substr(i, 4) == "true") {
    out.type = Json::kBool;
    out.boolean = true;
    i += 4;
    return true;
  }
  if (s.substr(i, 5) == "false") {
    out.type = Json::kBool;
    out.boolean = false;
    i += 5;
    return true;
  }
  if (s.substr(i, 4) == "null") {
    out.type = Json::kNull;
    i += 4;
    return true;
  }
  const size_t start = i;
  if (s[i] == '-' || s[i] == '+')
    ++i;
  bool any = false;
  while (i < s.size() &&
         ((s[i] >= '0' && s[i] <= '9') || s[i] == '.' || s[i] == 'e' ||
          s[i] == 'E' || s[i] == '-' || s[i] == '+')) {
    ++i;
    any = true;
  }
  if (!any)
    return false;
  out.type = Json::kNum;
  out.number = atof(std::string(s.substr(start, i - start)).c_str());
  return true;
}

// ===========================================================================
// 生成
// ===========================================================================

std::string JsonEscape(std::string_view s) {
  std::string out;
  for (char c : s) {
    switch (c) {
      case '"': out += "\\\""; break;
      case '\\': out += "\\\\"; break;
      case '\n': out += "\\n"; break;
      case '\r': out += "\\r"; break;
      case '\t': out += "\\t"; break;
      default: out.push_back(c); break;
    }
  }
  return out;
}

std::string NumToString(double v) {
  char buf[64];
  snprintf(buf, sizeof(buf), "%.6g", v);
  return std::string(buf);
}

// ===========================================================================
// 杂项
// ===========================================================================

std::string Trim(std::string_view s) {
  size_t b = 0, e = s.size();
  while (b < e && static_cast<unsigned char>(s[b]) <= ' ')
    ++b;
  while (e > b && static_cast<unsigned char>(s[e - 1]) <= ' ')
    --e;
  return std::string(s.substr(b, e - b));
}

}  // namespace

// JsonParse 放在匿名 namespace 外导出；ParseValue/SkipWs 在同 TU 匿名 namespace 内可见。
bool JsonParse(std::string_view s, Json& out) {
  size_t i = 0;
  if (!ParseValue(s, i, out))
    return false;
  SkipWs(s, i);
  return true;
}

}  // namespace candidate_ops
