# 影子验证报告 · Rust 安装/部署工具（2026-12-06）

> 状态：**影子产物，未进包**。真实提权安装需 ADMIN=YES，当前会话 ADMIN=NO，
> 由用户双击整包实测后再决定是否替换。回退点：
> `./回退点_1.0.0_Rust安装工具改造前_20261206_224913/`

## 1. 对标对象与机制来源

- 外部检索先行：`windows-rs` 0.62 的 `ITfInputProcessorProfiles`
  （EnableLanguageProfile / EnableLanguageProfileByDefault / RemoveLanguageProfile）；
  LingshuIME（MulanPSL-2.0）的 `lingshu-tsf-tool register` 用 `InstallLayoutOrTip` +
  注册表兜底的思路；微软 Text Service Registration 文档。只学机制，不抄代码。
- C++ oracle：`WeaselSetup.cpp::Run`（CLI 分派）、`imesetup.cpp::install/uninstall/
  enable_profile/install_layout_or_tip/register_text_service`、`WeaselDeployer.cpp::Run`
  与 `Configurator.cpp::UpdateWorkspace/SyncUserData`。

## 2. 契约对拍（dry-run + 单测）

| 项 | C++ 基线 | Rust 影子 | 结论 |
|---|---|---|---|
| WeaselSetup CLI 分支 | /? /help /u /userdir: /ls /lt /le /eu /du /toggleime /toggleascii /testing /release /s /t /i | 16/16 全实现 | MATCH（单测钉死） |
| install() 操作数 | 15（6 DLL/注册 + 2 HKLM + 1 ILOT + 4 WER + 2 HKCU） | 15 | MATCH |
| uninstall() 操作数 | 8（ILOT + 4 注销 + 3 删除键） | 8 | MATCH |
| /deploy /install 序列 | deploy + deploy_config_file + start_maintenance(TRUE) + join | 同 | MATCH |
| /sync 序列 | sync_user_data + join | 同 | MATCH |
| /dict | 完整词典对话框 | spawn WeaselDictQuery.exe | 不降级 |
| PE 子系统 | GUI | GUI（release 加 windows_subsystem） | MATCH |
| 位数 | setup=x86 / deployer=x64 | setup 出 i686+x86_64 双份 / deployer=x64 | 覆盖基线 |

## 3. 真实运行时验证（无需提权部分）

用 debug 版（CUI）在真实 HKCU 上跑：
- `/testing` → `HKCU\Software\Rime\Weasel\UpdateChannel = testing` ✓
- `/release` → 变为 `release` ✓
- 已恢复为原先的「不存在」状态 ✓

过程中发现并修复一个真实 bug：WOW64 视图标志被误 OR 进 HKEY 句柄
（`RegOpenKeyExW` 返回 rc=6 ERROR_INVALID_HANDLE）。修法：视图标志加在
`samDesired` 参数，句柄保持纯 HKEY。该 bug 靠运行时冒烟测试发现，dry-run 测不出。

## 4. 单元测试

`cargo test --target x86_64-pc-windows-msvc`：5 passed / 0 failed。

## 5. 产物哈希（最终，含修复）

| 产物 | MD5 |
|---|---|
| WeaselSetup.exe (i686) | 8da4b22d8bce8128883a6cec18ec7567 |
| WeaselSetup.exe (x86_64) | 942c2622a1389e1c9fd146eb3e3bfc88 |
| WeaselDeployer.exe (x86_64) | 64de92bac80ee31fb13107d477db47e9 |

## 6. 未验证 / 风险

- **HKLM 写入、InstallLayoutOrTip、regsvr32、enable_profile**：需提权，本会话无法实测。
  NSIS 脚本本身在 635~762 行把这批注册表项全部显式写死（兜底注册），
  所以即使 WeaselSetup 的 HKLM 分支行为有出入，整包安装仍有 NSIS 兜底。
- **进包前必须**：用户双击整包实测安装 → 确认语言列表只有一个「五笔98」、
  能正常打字、托盘正常 → 再决定是否把这两个 exe 换进 packaging。
- 微云默认不上传；禁止交付 .bat 给用户手动运行。
