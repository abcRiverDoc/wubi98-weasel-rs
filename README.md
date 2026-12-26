# 【五笔98 · 小狼毫】Rust 版输入法

基于 [中州韵输入法引擎／Rime Input Method Engine](https://rime.im) 等开源技术，以及 [fxliang/weasel](https://github.com/fxliang/weasel) 小狼毫前端的 Rust 化改造。

内置 **标准 98 五笔词库**（98五笔小组 `yanhuacuo/98wubi-tables`，GB18030-27533 标准 27,533 字，官方已声明无版权问题），不含任何私人词库、个人输入历史或论坛语料。

[![Download](https://img.shields.io/github/v/release/abcRiverDoc/wubi98-weasel-rs)](https://github.com/abcRiverDoc/wubi98-weasel-rs/releases/latest)
[![License: GPLv3](https://img.shields.io/badge/license-GPLv3-blue.svg)](LICENSE)
[![Platform: Windows](https://img.shields.io/badge/platform-Windows%208.1%20~%2011-lightgrey.svg)](https://github.com/abcRiverDoc/wubi98-weasel-rs)

授权条款：GPLv3

项目主页：https://rime.im

您可能还需要 RIME 用于其他操作系统的发行版：

* ibus-rime、fcitx5-rime 或 fcitx-rime 用于 Linux
* 【鼠须管】用于 macOS（64 位）

## 功能特性

| 功能 | 说明 |
|---|---|
| **全流程 Rust** | 服务端 `WeaselServer.exe`（静态链 `librime-next`）、TSF 前端 `weaselx64_rs.dll` / `weasel_rs32.dll`、GPU 候选渲染 `weasel_gpu64.dll` / `weasel_gpu.dll` 均由 Rust 同源产出，64 位与 32 位宿主一致 |
| **标准 98 五笔** | 27,533 个 GB18030 标准单字全码，按 98 五笔编码规则自动构词；敲 `z` 键进入拼音反查 |
| **本地 AI 续写（可选）** | 结合本地 llama.cpp 模型，打字停顿后给出联想 / AI 补全候选；SSE 流式首行快出，停手 3 秒自动停联，仅数字键 `1`–`9` 上屏 AI 行，字母 / 符号键立即结束；提供「无 AI 版」安装包 |
| **零延迟联想** | 80+ 触发词表本地即时联想，无 I/O、无模型调用，掩盖大模型首 token 延迟 |
| **插入点状态圆点** | 插入点下方小圆点实时指示状态（红＝中文、蓝＝英文、绿＝大写），下方显示方案简称，空闲 3 秒自动隐藏 |
| **命令直通车** | 五笔编码直达程序、文件、网址或内置命令；用户命令表 `command_direct.txt` 可自定义 |
| **隐私防护** | 密码 / PIN 框（`ITfInputScope`）自动直通不组字；隐私会话不学词、不写调序、不记历史、不发起 AI 请求 |
| **宿主兼容性** | 针对 Chromium TSF（如微信）、Office / WPS 等宿主做了 test-key 与光标定位加固；CapsLock 中英切换、简繁切换、Ctrl+数字调序均支持 |
| **更新式安装** | 升级完整保留用户词库、自定义配置、AI 模型与注册表安装路径 |

## 安装输入法

本品适用于 Windows 8.1 ~ Windows 11（32 位 / 64 位）。

1. 从 [Releases](https://github.com/abcRiverDoc/wubi98-weasel-rs/releases) 下载安装包：
   * `wubi98-weasel-ai.exe` —— 含本地 AI 补全运行时（需自行准备兼容的 GGUF 模型）
   * `wubi98-weasel-noai.exe` —— 纯五笔与联想，体积更小
2. 双击安装，按提示完成注册；首次安装会显示「安装选项」对话框。
3. 安装完成后可在开始菜单打开设定工具与用户文件夹。

> 也可从源码自行构建，见 [docs/构建说明.md](docs/构建说明.md)。

## 使用输入法

选取输入法指示器菜单里的【中】字样图标，开始用五笔98写字。

| 按键 | 功能 |
|---|---|
| `Ctrl+Shift+M` / `Ctrl+\`` / `F4` | 呼出方案选单、切换输入方案 |
| `z` + 拼音 | 拼音反查五笔编码 |
| `Shift` / `CapsLock` | 中英文切换（CapsLock 亮＝英文大写） |
| `Ctrl+数字` | 候选调序 |
| `1`–`9` | 选取联想 / AI 补全候选 |
| `\` + 数字 | 中文大写数字 / 中文日期 |
| 命令直通车编码 | 直接打开程序、文件或网址 |

## 定制输入法

通过 **开始菜单 » 五笔98输入法** 访问设定工具及常用位置。

用户词库、配置文件位于 `%AppData%\Rime`，可通过菜单中的「用户文件夹」打开：

* `dict/wubi98_extra/wubi98_extra.dict.yaml` —— 自定义加词（手动加行，别删表头）
* `command_direct.txt` —— 命令直通车用户命令
* `weasel.custom.yaml` —— 开关命令直通车等全局行为

修改词库、配置文件后，须「重新部署」方可生效。

定制 Rime 的方法，请参考 Wiki [《定制指南》](https://github.com/rime/home/wiki/CustomizationGuide)。词库来源与替换说明见 [docs/词库说明.md](docs/词库说明.md)。

## 致谢

### 输入方案与词库设计

* 98五笔小组 [yanhuacuo/98wubi-tables](https://github.com/yanhuacuo/98wubi-tables) —— GB18030-27533 标准 98 五笔码表，已声明无版权问题
* [rime/rime-pinyin-simp](https://github.com/rime/rime-pinyin-simp) —— 袖珍简化字拼音（z 键反查用）
* [BlindingDark/rime-easy-en](https://github.com/BlindingDark/rime-easy-en) —— Easy English 英文词库（LGPL-3.0）
* 王永民先生 —— 五笔字型 98 版发明人

### 程序设计

* [佛振](https://github.com/lotem)、[邹旭](https://github.com/zouxu09)、[Xiangyan Sun](https://github.com/wishstudio)、[Prcuvu](https://github.com/Prcuvu)、[nameoverflow](https://github.com/nameoverflow)、[fxliang](https://github.com/fxliang)、[Azuk 443](https://github.com/determ1ne) —— 小狼毫 / Rime 核心贡献者
* 查看更多 [代码贡献者](https://github.com/rime/weasel/graphs/contributors)

### 本品引用了以下开源软件

* [Boost C++ Libraries](http://www.boost.org/) (Boost Software License)
* [curl](https://curl.haxx.se/) (MIT/X derivate license)
* [google-glog](https://github.com/google/glog) (BSD 3-Clause License)
* [Google Test](https://github.com/google/googletest) (BSD 3-Clause License)
* [LevelDB](https://github.com/google/leveldb) (BSD 3-Clause License)
* [librime](https://github.com/rime/librime) (BSD 3-Clause License)
* [marisa-trie](https://github.com/s-yata/marisa-trie) (BSD 2-Clause License, LGPL 2.1)
* [OpenCC / 开放中文转换](https://github.com/BYVoid/OpenCC) (Apache License 2.0)
* [plum](https://github.com/rime/plum) (GNU LGPLv3)
* [WinSparkle](https://github.com/vslavik/winsparkle) (MIT License)
* [yaml-cpp](https://github.com/jbeder/yaml-cpp) (MIT License)
* [7-Zip](https://www.7-zip.org) (GNU LGPLv2.1+ with unRAR restriction)
* [llama.cpp](https://github.com/ggml-org/llama.cpp) (MIT License，仅 AI 版可选运行时)

## 问题与反馈

发现程序有 bug，请到 GitHub 反馈：<https://github.com/abcRiverDoc/wubi98-weasel-rs/issues>

欢迎提交 pull request：<https://github.com/abcRiverDoc/wubi98-weasel-rs/pulls>

Rime 输入法（不限于 Windows 平台）功能、使用方法与配置相关的问题，请反馈到：<https://github.com/rime/home/issues>

## 联系方式与赞赏

技术交流，欢迎光临 [Rime 代码之家](https://github.com/rime/home)。

如果这个项目对您有帮助，可以扫码赞赏一下：

微信赞赏码

<img src="assets/sponsor.jpg" width="420" alt="微信赞赏码" />

谢谢！
