小狼毫定制版 源码包
====================

构建：
  1. 需要 VS2022 BuildTools (MSVC 14.44) + Windows SDK 10.0.26100 + Git Bash
  2. 在源码根目录执行：bash build_ws.sh
  3. 产物在 output\（WeaselServer.exe / weaselx64.dll / weasel.dll）
  4. 打包安装包：makensis install.nsi（需 NSIS）

目录：
  RimeWithWeasel\   引擎与前端之间的处理器（本项目定制重点）
    CandidateOps.cpp   调序 / 删除 / 加词 / 词典查询 / 码表落盘
    CommandDirect.cpp  命令直通车（编码精确匹配 → 虚拟候选 → 执行命令）
    RimeWithWeasel.cpp 候选页组装、位置映射、虚拟候选、粘性高亮
    OverrideDB.cpp     覆盖库（SQLite，Add/Delete/Reorder/Pin）
    OverrideEngine.cpp 覆盖记录套用到候选页（纯函数，可离线测）
    DictEditor.cpp     码表读写
    Json.cpp           JSON 解析工具（dict_query.json 反查依赖）
  WeaselTSF\         TSF 前端（按键接入、候选窗）
  WeaselUI\          候选窗渲染
  WeaselIPC\         进程间通信
  WeaselServer\      服务端主程序
  include\           公共头文件
  data\              默认配置模板

依赖：
  librime 1.17.0（预编译 rime.dll，随安装包分发）
  SQLite3 amalgamation（deps/sqlite）

本次清理：删除 EnsureExtraDict / EnsureExtraImported / ExtraDictPath 三个废弃函数（71 行）。
