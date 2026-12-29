【五笔98 · 小狼毫】Rust 版输入法
================================

基于中州韵输入法引擎／Rime Input Method Engine 等开源技术，
以及 fxliang/weasel 小狼毫前端的 Rust 化改造。

内置标准 98 五笔词库（98五笔小组 yanhuacuo/98wubi-tables，
GB18030-27533 标准 27,533 字，官方已声明无版权问题），
不含任何私人词库、个人输入历史或论坛语料。

授权条款：GPLv3
项目主页：https://github.com/abcRiverDoc/wubi98-weasel-rs

安装输入法
----------
本品适用于 Windows 8.1 ~ Windows 11（32 / 64 位）。
安装时按提示完成注册；首次安装会显示「安装选项」对话框。
升级安装会完整保留用户词库、自定义配置、AI 模型与安装路径。

使用输入法
----------
选取输入法指示器菜单里的【中】字样图标，开始用五笔98写字。

  Ctrl+Shift+M / Ctrl+` / F4   呼出方案选单、切换输入方案
  z + 拼音                     拼音反查五笔编码
  Shift / CapsLock             中英文切换
  Ctrl+数字                    候选调序
  1–9                          选取联想 / AI 补全候选
  \ + 数字                     中文大写数字 / 中文日期

定制输入法
----------
用户词库、配置文件位于 %AppData%\Rime：
  dict/wubi98_extra/wubi98_extra.dict.yaml   自定义加词
  command_direct.txt                         命令直通车用户命令
  weasel.custom.yaml                         全局开关

修改词库、配置文件后，须「重新部署」方可生效。

问题与反馈
----------
https://github.com/abcRiverDoc/wubi98-weasel-rs/issues

赞赏
----
如果觉得本项目对您有帮助，可以扫码赞赏：

<img src="sponsor.jpg" width="360" alt="微信赞赏码" />

谢谢！
