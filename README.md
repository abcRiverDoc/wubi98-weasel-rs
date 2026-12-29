# 【五笔98 · 小狼毫】Rust 版输入法

如果这个项目对你有帮助，欢迎扫码赞赏支持开发：

<img src="assets/sponsor.jpg" width="190" align="right" alt="微信赞赏码" />

基于 [中州韵输入法引擎／Rime Input Method Engine](https://rime.im) 等开源技术，以及 [fxliang/weasel](https://github.com/fxliang/weasel) 小狼毫前端的 Rust 化改造。

内置 **标准 98 五笔词库**（98五笔小组 `yanhuacuo/98wubi-tables`，GB18030-27533 标准 27,533 字全码，官方已声明无版权问题），不含任何私人词库、个人输入历史或论坛语料；**不分发任何有版权限制的释义词典**。

[![Download](https://img.shields.io/github/v/release/abcRiverDoc/wubi98-weasel-rs)](https://github.com/abcRiverDoc/wubi98-weasel-rs/releases/latest)
[![License: GPLv3](https://img.shields.io/badge/license-GPLv3-blue.svg)](LICENSE)
[![Platform: Windows](https://img.shields.io/badge/platform-Windows%208.1%20~%2011-lightgrey.svg)](https://github.com/abcRiverDoc/wubi98-weasel-rs)

授权条款：GPLv3

项目主页：https://rime.im

您可能还需要 RIME 用于其他操作系统的发行版：

* ibus-rime、fcitx5-rime 或 fcitx-rime 用于 Linux
* 【鼠须管】用于 macOS（64 位）

---

## 目录

- [功能特性总览](#功能特性总览)
- [新手上手动图](#新手上手动图)
- [功能详解](#功能详解)
- [快捷键总表](#快捷键总表)
- [安装输入法](#安装输入法)
- [定制输入法](#定制输入法)
- [从源码构建](#从源码构建)
- [常见问题](#常见问题)
- [词库与版权说明](#词库与版权说明)
- [致谢](#致谢)
- [问题与反馈](#问题与反馈)
- [联系方式与赞赏](#联系方式与赞赏)

---

## 功能特性总览

| 分类 | 功能 | 一句话说明 |
|---|---|---|
| **核心输入** | 标准 98 五笔 | GB18030-27533 标准 27,533 字全码，按 98 规则自动构词；四码唯一自动上屏、三码不抢跑 |
| | 候选窗 | 跟随光标、自动避让屏幕边缘、鼠标点选、不抢焦点；支持横排/竖排与 3D 球状等渲染风格 |
| | 插入点状态圆点 | 插入点下方小圆点实时指示状态（红＝中文、蓝＝英文、绿＝大写）+ 方案简称，空闲自动隐藏 |
| **查字查码** | **以形查音** | `\` + 五笔码（或 `Ctrl+Shift+T` / `~`）查同码候选并附注带调拼音，忘记读音时特别好用 |
| | **z 键拼音反查** | `z` + 拼音反查五笔编码；**候选直接带字根/编码拆分与带调拼音，无需热键** |
| | **词典反查** | `Ctrl+/` 打开反查窗：字根拆分 + 整词编码 + 带调拼音 + 多词典释义；右栏字根键盘与 98 口诀；可勾选/排序/导入词典、改词条重查、调字号 |
| | 字符集与简繁 | `Ctrl+Shift+U` / `Ctrl+\` 切 GB2312 常用/扩展生僻字；`Ctrl+Shift+P` 切简繁 |
| **词库维护** | 加词 | `Ctrl+=` 弹窗加词（词条/编码/权重），立即生效，无需重新部署 |
| | 时间占位符 | 加词词条支持 `$y $M $d $h $m $s $$`，每次输入自动展开为当前日期时间 |
| | 调序 / 删除 / 恢复 | `Ctrl+数字` 永久置顶、`Ctrl+Shift+数字` 永久删除、`Ctrl+Alt+数字` 全局置顶、`Ctrl+Shift+R` 恢复 |
| | 词典工具 | 词库管理、词典反查、码表处理、词典导出四个窗口程序（Rust，无黑窗，见第 12 节） |
| **快捷输入** | 符号输入 | `/` + 编码调出符号表；引号/括号等成对符号交替输入 |
| | 大写数字 / 中文日期 | `\` + 数字一次给出大写、金额、中文、原样四种写法；八位合法日期另补中文日期 |
| | 命令直通车 | 五笔编码直达程序、文件、网址或内置命令，用户命令表可自定义 |
| **智能与体验** | 本地 AI 续写（可选） | 本地 llama.cpp 模型；停键后给联想/AI 补全候选，SSE 流式首行快出，停手 3 秒自动停联；仅数字键上屏 AI 行 |
| | 零延迟联想 | 80+ 触发词表本地即时联想，零 I/O、零模型调用，掩盖大模型首 token 延迟 |
| | 候选显示稳定化 | 统一 500ms AI 帧节拍、相同帧指纹去重，AI 帧不覆盖按键帧、首次显示不重叠 |
| | 方案切换提示 | 切换方案时在插入点上方短暂弹出胶囊提示 |
| **工程特性** | 全流程 Rust | 服务端 `WeaselServer.exe`（静态链 `librime-next`）、TSF 前端 `weaselx64_rs.dll`/`weasel_rs32.dll`、GPU 渲染 `weasel_gpu64.dll`/`weasel_gpu.dll` 同源产出，64/32 位一致 |
| | 隐私防护 | 密码/PIN 框自动直通不组字；隐私会话不学词、不写调序、不记历史、不发起 AI 请求 |
| | 宿主兼容性 | 针对 Chromium TSF（如微信）、Office/WPS 做 test-key 与光标定位加固；CapsLock 中英切换 |
| | 更新式安装 | 升级完整保留用户词库、自定义配置、AI 模型与注册表安装路径；核心件哈希可自证 |

---

## 新手上手动图

> 下列 GIF 为**交互示意图**（非录屏），示例编码均按内置标准 98 码表核对，便于快速了解按键与候选形态。

| 场景 | 动图 | 要点 |
|---|---|---|
| 1. 五笔基础输入 | ![基础输入](assets/gif/01-basic-input.gif) | `khk`→中、`lgyi`→国；空格/数字选词、四码唯一自动上屏 |
| 2. **以形查音** | ![以形查音](assets/gif/02-zhuyin-lookup.gif) | `\`+字母进入，用五笔码查带调拼音（`lgyi`→国 guó） |
| 3. **z 键拼音反查 + 拆分显示** | ![z 键反查](assets/gif/03-z-reverse-split.gif) | `z`+拼音，直接显示五笔编码与字根拆分 |
| 4. **词典反查** | ![词典反查](assets/gif/04-dict-lookup.gif) | `Ctrl+/` 查看字根拆分、整词编码与释义（释义词典自行导入） |
| 5. 大写数字与符号 | ![数字与符号](assets/gif/05-numbers-symbols.gif) | `\1234` 大写金额、`\20261119` 中文日期、`/1` 符号表 |
| 6. 加词 / 调序 / AI 续写 | ![加词与AI](assets/gif/06-custom-ai.gif) | `Ctrl+=` 加词、`Ctrl+数字` 调序、数字键选 AI 行 |

---

## 功能详解

### 1. 基础输入与候选窗

| 按键 | 效果 |
|---|---|
| 输入五笔编码 | 候选窗即时出现，编码显示在候选栏上方 |
| `空格` | 上屏第 1 个候选 |
| `1`–`9` / `0` | 选第 N 个候选（`0` 为第 10 个） |
| `-` / `=`、`,` / `.` | 上一页 / 下一页 |
| `Tab` | 在候选之间轮转 |
| `Esc` | 取消本次输入 |
| `回车` | 把已输入的编码原样上屏（英文） |

* **四码唯一自动上屏**：打到第 4 码且只剩一个候选时自动上屏，无需按空格；三码即使唯一也不抢跑，避免误上屏。
* **候选排序**：四码定长输入时，码表四码单字自动沉底，词组与一/二/三简码字优先。
* **候选窗**：紧贴光标、自动避让屏幕边缘、可直接鼠标点选、不夺走宿主窗口焦点；查询场景（以形查音 / z 反查）球与字体自动放大约 1.7 倍。
* **中英文切换**：单击 `Shift` 先把已输入的字母原样上屏再切英文（`commit_code` 策略，不会丢字母）；`CapsLock` 亮＝英文大写，灭＝中文。

### 2. 以形查音（用五笔码查读音）

忘记某个字怎么读、只记得五笔拆法时，用它按「形」查「音」：

```
\ l g y i   →   国  guó
\ f p i     →   过  guò
```

* 入口有三种：`\` + 字母（推荐，`\` + 数字仍是大写数字）、`Ctrl+Shift+T`、`~`。
* 候选附带**带调拼音**注释；查询场景候选球与字体放大；按数字或空格上屏。
* 拼音数据来自项目自带的带调单字表与拼音反查表（均为开源词库，见[词库与版权说明](#词库与版权说明)）。

### 3. z 键拼音反查与拆分显示

在五笔方案下，以 `z` 开头输入拼音，可反查对应汉字的五笔编码。**候选会直接带出五笔编码和字根拆分，不需要再按任何热键**：

```
zguo
  1  过  fpi
  2  国  lgyi
  3  果  jsi
  4  郭  ybbh
```

* 每个候选直接显示 **五笔编码 + 逐字字根拆分（98 字根字体）+ 带调拼音**；查询场景候选球与字体自动放大（约 1.7 倍）。
* 反查同时支持单字与整词（如 `zzhongguo` → 中国按标准 98 编码计算的结果），整词给出【整词编码】与整词带调拼音。
* 普通五笔输入默认只显示候选字；想看拆分时按 **`Ctrl+Shift+H`** 打开/关闭（开关式，不影响 z 反查）。

### 4. 词典反查（`Ctrl+/`）

先打出候选（让候选栏里有字），再按 `Ctrl+/` 打开反查窗：

* **顶部**：词条输入框、字号（9~40 pt）、`查询` 按钮；改词条后回车即重查；
* **左栏**：词典勾选列表（勾选＝参与查询）；支持上移 / 置顶 / 下移 / 恢复全部词典 / 移除词典（只记配置、不删文件）/ 导入词典（可多选 `.db`、`.txt`，`.txt` 会自动转 SQLite）；
* **中栏**：结果区——最上方是**字根拆分**（含【整词编码】与整词带调拼音），之后是每本勾选词典的释义，按 `■ 词典名（N 条）` 分块；
* **右栏**：字根键盘——点亮对应五笔键，显示 98 口诀与逐字字根，可滚动；
* **底部**：全选 / 全不选 / 删除词条（弹确认框，直接改词典库）/ 移除词典 / 最小化 / 隐藏侧栏 / 关闭；
* 三栏分隔线可拖动调宽；窗口大小、分栏宽度、字号、词典顺序与勾选状态自动写回 `%AppData%\Rime\dict_query.json`，下次打开保持。
* 首次打开稍慢（初始化窗口与 98 字根字体），之后有预热与 256 条内存缓存。

> **版权提示**：公开仓库**不分发任何有版权限制的释义词典**。请把您有权使用的 `.db` 词典放入 `%AppData%\Rime\dicts\`，重启后即出现在词典列表中；也可在窗口里点「导入词典」直接添加。词典工具见第 12 节。

### 5. 加词与时间占位符（`Ctrl+=`）

打出编码后按 `Ctrl+=` 弹出加词窗，填写三个字段：

| 字段 | 说明 |
|---|---|
| 词条 | 要加的词（默认预填当前候选） |
| 编码 | 五笔编码（默认自动生成） |
| 权重 | 数值越大越靠前（默认 1） |

确认后写入覆盖库，**立即生效，不需要重新部署**。

词条支持动态时间占位符，每次输入时展开为当前时间：

| 占位 | 含义 | 示例 |
|---|---|---|
| `$y` | 年（4 位） | `2026` |
| `$M` | 月（2 位） | `12` |
| `$d` | 日（2 位） | `26` |
| `$h` | 时（24 小时制） | `18` |
| `$m` | 分 | `45` |
| `$s` | 秒 | `08` |
| `$$` | 字面 `$` | `$` |

例如词条 `$y-$M-$d`、编码 `rqd` → 上屏 `2026-12-26`。中文输入态按 `$` 会出全角「￥」，加词时请先按 `Shift` 切英文再输入 `$`。

### 6. 调序、删除与恢复

| 快捷键 | 效果 |
|---|---|
| `Ctrl+1`–`9` / `Ctrl+0` | 把第 N 个候选**永久调到最前**，下次同编码排第一 |
| `Ctrl+Shift+1`–`9` / `Ctrl+Shift+0` | 从该编码下**永久删除**第 N 个候选 |
| `Ctrl+Alt+1`–`9` / `Ctrl+Alt+0` | 全局候选置顶（跨编码保留） |
| `Ctrl+Shift+R` / `Alt+Shift+数字` | 恢复被压制的候选 |

这些操作写入用户目录的覆盖库，**不修改码表文件**，因此不会触发重新部署、也不影响词库更新；删除覆盖库文件即可恢复初始排序。

### 7. 符号输入与成对符号

输入 `/` 加编码调出符号表：

| 输入 | 内容 |
|---|---|
| `/1` | 单个数字的各种写法（一 壹 ₁ ¹ Ⅰ ⅰ ① ➀ ❶ ➊ …） |
| `/fh` | 分类助记（© ® ℗ ℠ ™ ☎ …） |
| `/10` | 十位以上的圆/弧数字（⑩ ➉ ❿ ➓） |

包含标点、数学、箭头、序号、货币、单位等；引号与括号启用**成对交替**（按一次出左，再按出右）。英文模式下半角成对符号同样生效。

### 8. 大写数字与中文日期（`\` + 数字）

```
\1234
  1  壹仟贰佰叁拾肆        大写
  2  壹仟贰佰叁拾肆元整    金额
  3  一千二百三十四        中文
  4  1234                  原样

\520.13
  1  伍佰贰拾元壹角叁分
  2  伍佰贰拾点壹叁
  3  五百二十点一叁
  4  520.13

\20261119
  …（前四条同上）
  5  二零二六年十一月十九日
  6  2026-11-19
```

* 带小数时金额排第一（适合支票/合同）；大写不省略「壹」（`10` → `壹拾`）。
* 金额只到「分」，小数超过两位不认；整数上限约 1.8×10¹⁹。
* 八位日期做真实日历校验（含闰年），`20261131` 这类不存在的日期不会出日期候选；前导零保留在第 4 条候选（`\007` → 柒 / 柒元整 / 七 / **007**）。

### 9. 命令直通车

在 `command_direct.txt` 里写「五笔编码 → 命令/路径/网址」，打对应编码即可直接打开程序、文件或网址，也可调用内置命令。用户命令表位于 `%AppData%\Rime\command_direct.txt`，升级不覆盖。

### 10. 本地 AI 续写与零延迟联想（可选）

AI 版安装包附带本地 llama.cpp 运行时（**需自行准备兼容的 GGUF 模型**）；如果不需要，可直接安装体积更小的「无 AI 版」。

* **零延迟联想**：80+ 触发词表本地即时给出「联想」行，零 I/O、零模型调用，用来掩盖模型首 token 延迟；模型结果到达后自动替换为 3 条「AI补全」。
* **语句提示**：上屏后（编码为空）也能根据前文给出续写提示，数字键上屏。
* **流式首行快出**：SSE 流式响应，第一行可用即显示，完整结果到达后自动替换。
* **稳定不闪**：AI 帧统一 500ms 节拍、相同帧指纹去重、按键后 250ms 保护窗，AI 帧不覆盖按键帧。
* **自动收尾**：停手 3 秒自动停联并收起 AI 行；切英文、按符号键立即结束；仅数字键 `1`–`9` 上屏 AI 行，字母/符号键不会误选。

### 11. 插入点状态圆点与方案切换提示

* 插入点下方小圆点实时显示状态：**红＝中文、蓝＝英文、绿＝大写**；下方带方案简称胶囊，空闲 3 秒自动隐藏，焦点离开时收起。
* 可用环境变量 `WEASEL_DOT_HINT=0` 或注册表 `HKCU\Software\Rime\Weasel\DotHint=0` 关闭。
* 切换输入方案时在插入点上方弹出短暂胶囊提示（约 1.4 秒收起）。

### 12. 词典工具（四个入口，三个程序）

均为 Rust 重写、带图形窗口（无控制台黑窗），从开始菜单「五笔98 输入法」或安装目录运行：

| 入口 | 程序 | 用途 |
|---|---|---|
| 词库管理 | `dict_manager.exe` | 词库维护：加词 / 删词 / 批量无码加词 / 导入 / 导出 / 部署 |
| 词典格式转换 | `dict_query.exe` | 词典反查窗口（与 `Ctrl+/` 同一个）：字根拆分、整词编码、多词典释义、字根键盘 |
| 码表处理 | `make_dict.exe` | 从文本词表生成 `.dict.yaml` 副词库（make） |
| 词典导出 | `make_dict.exe` | 合并导出现用词库（merge） |

程序同时保留命令行参数，`--selftest` 可自检；`dict_cli.exe` 为纯命令行小工具。

### 13. 隐私防护与宿主兼容

* 密码 / PIN 框（通过 `ITfInputScope` 识别）按键直通，不组字、不弹候选；
* 隐私会话不学词、不写调序覆盖、不记历史、不发起 AI 请求；
* 针对 Chromium TSF（如微信）、Office / WPS 等宿主的 test-key 与光标定位加固；
* 支持 UILess 宿主候选列表、全零矩形兜底、空焦点容忍等兼容性处理。

---

## 快捷键总表

| 快捷键 | 功能 |
|---|---|
| `Ctrl+Shift+M` / `Ctrl+\`` / `F4` | 呼出方案选单、切换输入方案 |
| `Shift`（单击） | 已输入字母原样上屏并切英文；再按切回中文 |
| `CapsLock` | 中英文 / 大写锁切换 |
| `\` + 字母 | **以形查音**（`\` + 数字为大写数字） |
| `Ctrl+Shift+T` / `~` | 以形查音（备用入口） |
| `z` + 拼音 | 拼音反查五笔编码 |
| `Ctrl+Shift+H` | 打开/关闭**普通输入**的拆分与编码显示（默认关闭；z 反查已直接显示，无需按） |
| `Ctrl+/` | 词典反查（字根拆分 + 释义） |
| `Ctrl+=` | 加词 |
| `Ctrl+数字` | 把第 N 个候选调到最前 |
| `Ctrl+Shift+数字` | 删除第 N 个候选 |
| `Ctrl+Alt+数字` | 全局候选置顶 |
| `Ctrl+Shift+R` / `Alt+Shift+数字` | 恢复被压制候选 |
| `Ctrl+Shift+P` | 简体 / 繁体切换 |
| `Ctrl+Shift+U` / `Ctrl+\` | GB2312 常用 / 扩展字符集切换 |
| `Ctrl+Shift+B` | 切换候选渲染路径（GDI ⇄ D2D） |
| `Ctrl+Shift+J` | 拼音显示开关 |
| `1`–`9` / `0` | 选取候选 / 选取联想或 AI 补全候选 |
| `-` / `=`、`,` / `.` | 候选翻页 |
| `Tab` | 候选轮转 |
| `Esc` | 取消输入 / 关闭词典窗 |
| `\` + 数字 | 大写数字、金额、中文日期 |
| `/` + 编码 | 符号表 |

---

## 安装输入法

本品适用于 Windows 8.1 ~ Windows 11（32 位 / 64 位）。

1. 从 [Releases 最新版](https://github.com/abcRiverDoc/wubi98-weasel-rs/releases/latest) 下载安装包：
   * `wubi98-weasel-ai.exe` —— 含本地 AI 补全运行时（需自行准备兼容的 GGUF 模型）
   * `wubi98-weasel-noai.exe` —— 纯五笔与联想，体积更小
2. 双击安装，按提示完成注册；首次安装会显示「安装选项」对话框。
3. 建议安装完成后重启电脑（核心 DLL 可能被宿主进程占用，重启才会全部换新）。
4. 升级直接覆盖安装即可：用户词库、自定义配置、AI 模型与注册表安装路径全部保留。

### 卸载

控制面板 →「程序和功能」→ 卸载。**用户词库、自造词、配置不会被删除**（位于 `%AppData%\Rime`）。

> 也可从源码自行构建，见 [docs/构建说明.md](docs/构建说明.md)。

---

## 定制输入法

通过 **开始菜单 » 五笔98输入法** 访问设定工具及常用位置。

用户词库、配置文件位于 `%AppData%\Rime`（托盘菜单 →「用户文件夹」）：

| 文件 | 作用 |
|---|---|
| `dict/wubi98_extra/wubi98_extra.dict.yaml` | 自定义加词（手动加行，别删表头） |
| `command_direct.txt` | 命令直通车用户命令 |
| `weasel.yaml` | 主配置：字体、字号、候选数、皮肤、3D 效果 |
| `weasel.custom.yaml` | 用户自定义（优先级更高，升级不覆盖） |
| `default.custom.yaml` | 方案列表、快捷键 |
| `dicts/*.db` | 自行导入的释义词典（公开仓库不分发） |
| `dict_query.json` | 词典反查窗口配置：词典顺序/勾选、字号、窗口大小 |

常用配置示例：

```yaml
style:
  font_face: "微软雅黑"     # 候选字体
  font_point: 40            # 候选字号
  horizontal: true          # true 横排 / false 竖排
  lighting: sphere          # off / glass / neon / sphere
  color_scheme: graphite    # 皮肤
```

修改词库、配置文件后，须「重新部署」（托盘菜单，或开始菜单「五笔98 输入法 → 重新部署」）方可生效。

定制 Rime 的方法，请参考 Wiki [《定制指南》](https://github.com/rime/home/wiki/CustomizationGuide)。词库来源与替换说明见 [docs/词库说明.md](docs/词库说明.md)。

---

## 从源码构建

见 [docs/构建说明.md](docs/构建说明.md)。核心组件：

* `src/rime-next/` —— Rime 引擎 Rust 移植版（`librime-next`）
* `src/weasel-rs/` —— 服务端、TSF 前端、候选渲染、部署与词典工具
* `packaging/` —— NSIS 安装脚本、方案与词库、校验清单

Windows 下推荐 Rust 稳定版 + NSIS 3.11；源码包刻意不包含第三方二进制依赖、商业字体、AI 模型与用户数据。

---

## 常见问题

| 问题 | 处理 |
|---|---|
| 打不了字 / 候选窗不显示 | 确认 `WeaselServer.exe` 在运行；看 `%TEMP%\weasel_ts_diag.log`、`%TEMP%\weasel_candidate_ops.log` |
| 装完没效果（还是旧版） | 核心 DLL 被占用需重启；重启后核对核心件哈希与 `CORE_FILES.md5` |
| `z` 反查看不到五笔编码 / 拆分 | 新版 z 反查已直接显示；若仍没有，确认装的是最新版（对照 `CORE_FILES.md5`）后重启 |
| 词典窗没有释义 | 公开仓库不含版权词典；把有权使用的 `.db` 放到 `%AppData%\Rime\dicts\`，或在词典窗点「导入词典」 |
| 改了 yaml 不生效 | 托盘菜单 →「重新部署」 |
| AI 补全不出现 | 确认安装的是 AI 版且已配置兼容的 GGUF 模型；英文态或停手 3 秒后 AI 行会自动收起 |
| 候选字体显示异常 | 公开版不含商业字体，请在 `weasel.yaml` 中改用系统自带字体并重新部署 |

---

## 词库与版权说明

| 内容 | 来源 | 许可 / 说明 |
|---|---|---|
| 主词库 `wubi98_ci` | [yanhuacuo/98wubi-tables](https://github.com/yanhuacuo/98wubi-tables) GB18030-27533 | 98五笔小组官方声明已无版权问题 |
| 全拼反查 `luna_pinyin` | [rime/rime-pinyin-simp](https://github.com/rime/rime-pinyin-simp) | 开源袖珍简化字拼音 |
| 带调拼音 `wb_spelling` | 项目开源字根拼音表 | 用于以形查音带调注释 |
| 英文方案 `easy_en` | [BlindingDark/rime-easy-en](https://github.com/BlindingDark/rime-easy-en) | LGPL-3.0 |
| 释义词典（`.db`） | **不随仓库分发** | 由用户按自身授权导入 |

本项目发布包**不含**任何私人词库、个人输入历史、版权不明的释义词典或商业字体。详见 [docs/词库说明.md](docs/词库说明.md)。

---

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

<!-- linguist-refresh 2026-12-27 -->
