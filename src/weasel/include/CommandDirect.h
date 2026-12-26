#pragma once

// 命令直通车：编码精确匹配 → 虚拟候选 → 选中后执行命令。
//
// 设计边界：
//   - 只在 weasel.yaml 的 command_direct/enabled=true 时启用；
//   - 内置命令固定编译在 CommandDirect.cpp，用户命令从
//     %APPDATA%\Rime\command_direct.txt 读取；
//   - 命令候选走 RimeWithWeasel 的 m_virtual_texts / m_remap=-1 通道，
//     选中后由服务端拦截，命令文本绝不上屏；
//   - 不经过 cmd.exe /c，不做字符串 shell 解析。

#include <cstddef>
#include <string>
#include <vector>

namespace command_direct {

struct Entry {
  std::string code;
  std::string label;
  std::string target;  // "程序或路径[|参数]"
  bool foreground = false;
};

// 读 weasel.yaml / command_direct/enabled；缺省 false。
bool Enabled();

// 返回内置命令 + 用户命令（同 code 用户覆盖内置）。带 1 秒缓存 + 文件 mtime 失效。
std::vector<Entry> Entries();

// 精确匹配当前编码；index 是 Entries() 中的下标，供 MakeToken 使用。
bool Match(const std::string& code, Entry* out, std::size_t* index);

// 虚拟候选文本里存的是不可见 token，不是真正要上屏的文字。
std::string MakeToken(std::size_t index);
bool ParseToken(const std::string& text, std::size_t* index);

// 解析用户配置行：编码<TAB>说明<TAB>fg|bg<TAB>程序[|参数]
bool ParseLine(const std::string& line, Entry* out);

// 由 _CommitVirtualText 调用；命中 token 时执行命令，返回是否命中。
bool ExecuteToken(const std::string& token);

#ifdef COMMAND_DIRECT_SELFTEST
int SelfTest();
#endif

}  // namespace command_direct
