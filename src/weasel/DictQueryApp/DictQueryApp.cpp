// WeaselDictQuery.exe —— 词典反查独立进程。
//
// 2026-12-06：Rust 服务端接管后，C++ 服务端进程里的 Ctrl+/ 词典对话框
// （多词典勾选 / 拖动排序 / 字号 / 窗口位置记忆 / Freewb 私有库解码 /
// 字根拆分置顶）整块消失。把已验证的 candidate_ops::RunDialog(DictQuery)
// 抽成独立 exe：Rust 服务端 Ctrl+/ 只负责拉起它并传词条，界面与查询
// 仍走 C++ 那套 100% 保留的实现，不重写、不降级。
//
// 命令行：
//   WeaselDictQuery.exe <词条>          弹词典反查对话框
//   无参数                              弹空对话框（手动填词条）
// 独立进程按 build_ws.sh 的同款编译参数直接编，工程里没有 stdafx.h。
#include <windows.h>
#include <string>
#include <CandidateOps.h>

// 与 CandidateOps.cpp 里的 DialogRequest/DialogResult 定义保持一致。
// 通过头文件暴露的入口组装请求；这里只依赖公开结构。
int WINAPI wWinMain(HINSTANCE, HINSTANCE, PWSTR lpCmdLine, int) {
  ::CoInitialize(nullptr);

  std::wstring word = lpCmdLine ? lpCmdLine : L"";
  // 去掉命令行两端引号（路径/词条带空格时 explorer/ShellExecute 会加引号）。
  if (word.size() >= 2 && word.front() == L'"' && word.back() == L'"')
    word = word.substr(1, word.size() - 2);

  candidate_ops::ShowDictQueryDialog(word);
  ::CoUninitialize();
  return 0;
}
