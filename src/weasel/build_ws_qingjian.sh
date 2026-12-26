#!/bin/bash
# ============================================================================
# 青简渲染 A/B 试验包独立构建脚本（build_ws.sh 的副本）
#   - 增加 -DWEASEL_BITMAP_BACKEND，启用分层窗口 CPU 位图后端
#   - 中间 obj 放到 bld/x64-qingjian/，绝不污染主构建的 bld/x64/
#   - 输出 output/WeaselServer-Qingjian.exe，绝不覆盖主包 WeaselServer.exe
# 原 build_ws.sh 保持逐字节不变。
# ============================================================================
set -e
export MSYS_NO_PATHCONV=1

# 从 Windows 进程（比如更新程序）直接调用 bash 时，继承来的 PATH 只有 Windows 路径，
# head/mkdir/sed 这些基础命令就找不到（报 exit=127）。这里先把 POSIX 目录补回 PATH。
export PATH="/usr/local/bin:/usr/bin:/bin:$PATH"

# 本脚本要跑在**完整工程**里：先 bash apply.sh 把覆盖层文件同步到 ../weasel，
# 再在那边执行本脚本（或直接 ./apply.sh 后由它调用）。默认 ROOT = 同级 ../weasel。
_self_dir="$(cd "$(dirname "$0")" && pwd)"
ROOT="${WEASEL_ROOT:-$(cd "$_self_dir/../weasel" 2>/dev/null && pwd -W || printf '%s' "$_self_dir")}"
cd "$ROOT"

# 工具链全部可用环境变量覆盖：别的机器 MSVC / SDK 版本号不同，不必改脚本。
VCROOT="${VCROOT:-C:/Program Files (x86)/Microsoft Visual Studio/2022/BuildTools}"
VCTOOLS="${VCTOOLS:-$VCROOT/VC/Tools/MSVC/14.44.35207}"
ATLMFC="$VCTOOLS/atlmfc"
SDKVER="${SDKVER:-10.0.26100.0}"
SDKROOT="${SDKROOT:-C:/Program Files (x86)/Windows Kits/10}"

export PATH="$VCTOOLS/bin/Hostx64/x64;$SDKROOT/bin/$SDKVER/x64;$PATH"

export INCLUDE="\
$VCTOOLS/include;\
$ATLMFC/include;\
$SDKROOT/Include/$SDKVER/ucrt;\
$SDKROOT/Include/$SDKVER/um;\
$SDKROOT/Include/$SDKVER/shared;\
$SDKROOT/Include/$SDKVER/winrt;\
$ROOT/include;\
$ROOT/deps/boost_1_90_0;\
$ROOT/deps/sqlite"

export LIB="\
$VCTOOLS/lib/x64;\
$ATLMFC/lib/x64;\
$SDKROOT/Lib/$SDKVER/ucrt/x64;\
$SDKROOT/Lib/$SDKVER/um/x64;\
$ROOT/lib64"

CL="$VCTOOLS/bin/Hostx64/x64/cl.exe"
LIBEXE="$VCTOOLS/bin/Hostx64/x64/lib.exe"
LINK="$VCTOOLS/bin/Hostx64/x64/link.exe"
RC="$SDKROOT/bin/$SDKVER/x64/rc.exe"

echo "=== cl version ==="
"$CL" 2>&1 | head -2 || true

CFLAGS="/nologo /c /O2 /MT /EHsc /std:c++17 /Zc:threadSafeInit- /utf-8 /GR /DUNICODE /D_UNICODE /DNDEBUG /DWIN32 /D_LIB /DBOOST_ALL_NO_LIB /DWEASEL_BITMAP_BACKEND /DVERSION_MAJOR=0 /DVERSION_MINOR=17 /DVERSION_PATCH=4 /DPRODUCT_VERSION=1.0.0.0 /DFILE_VERSION=1.0.0.0"
WSFLAGS="/nologo /c /O2 /MT /EHsc /std:c++17 /Zc:threadSafeInit- /utf-8 /GR /DUNICODE /D_UNICODE /DNDEBUG /DWIN32 /D_WINDOWS /DSTRICT /DBOOST_ALL_NO_LIB /DWEASEL_BITMAP_BACKEND /DVERSION_MAJOR=0 /DVERSION_MINOR=17 /DVERSION_PATCH=4 /DPRODUCT_VERSION=1.0.0.0 /DFILE_VERSION=1.0.0.0"

mkdir -p bld/x64-qingjian/RimeWithWeasel bld/x64-qingjian/WeaselIPC bld/x64-qingjian/WeaselIPCServer bld/x64-qingjian/WeaselUI bld/x64-qingjian/WeaselServer bld/x64-qingjian/lib

echo "=== RimeWithWeasel ==="
"$CL" $CFLAGS /Fo"bld/x64-qingjian/RimeWithWeasel/" \
  RimeWithWeasel/RimeWithWeasel.cpp RimeWithWeasel/CandidateOps.cpp RimeWithWeasel/DictEditor.cpp \
  RimeWithWeasel/CommandDirect.cpp RimeWithWeasel/Json.cpp RimeWithWeasel/WeaselUtility.cpp \
  RimeWithWeasel/OverrideDB.cpp RimeWithWeasel/OverrideEngine.cpp \
  RimeWithWeasel/WeaselCoreLink.cpp

echo "=== sqlite3 (C, amalgamation) ==="
# sqlite3.c 是 C 源，不能用 C++ 的 /std:c++17 /EHsc /GR；单独用 C 旗标编译。
# 产物放进 bld/x64-qingjian/RimeWithWeasel/，随后面的 lib.exe 一并打进 RimeWithWeasel.lib。
"$CL" /nologo /c /O2 /MT /utf-8 /DNDEBUG /DSQLITE_THREADSAFE=1 \
  /Fo"bld/x64-qingjian/RimeWithWeasel/sqlite3.obj" deps/sqlite/sqlite3.c

echo "=== WeaselIPC ==="
"$CL" $CFLAGS /Fo"bld/x64-qingjian/WeaselIPC/" \
  WeaselIPC/Configurator.cpp WeaselIPC/Deserializer.cpp WeaselIPC/PipeChannel.cpp \
  WeaselIPC/ResponseParser.cpp WeaselIPC/Styler.cpp WeaselIPC/WeaselClientImpl.cpp \
  WeaselIPC/ActionLoader.cpp WeaselIPC/Committer.cpp WeaselIPC/ContextUpdater.cpp

echo "=== WeaselIPCServer ==="
"$CL" $CFLAGS /Fo"bld/x64-qingjian/WeaselIPCServer/" \
  WeaselIPCServer/SecurityAttribute.cpp WeaselIPCServer/WeaselServerImpl.cpp

echo "=== WeaselUI (Qingjian bitmap backend) ==="
# 用独立试验 TU 替换 WeaselPanel.cpp，并加入 BitmapRenderer.cpp；
# 其余 Layout / d2d / WeaselUI 源保持不变（D2D 仅用于测量与布局）。
"$CL" $CFLAGS /Fo"bld/x64-qingjian/WeaselUI/" \
  WeaselUI/d2d.cpp WeaselUI/FullScreenLayout.cpp WeaselUI/HorizontalLayout.cpp \
  WeaselUI/Layout.cpp WeaselUI/StandardLayout.cpp WeaselUI/VerticalLayout.cpp \
  WeaselUI/VHorizontalLayout.cpp WeaselUI/WeaselPanelQingjian.cpp \
  WeaselUI/BitmapRenderer.cpp WeaselUI/WeaselUI.cpp

echo "=== WeaselServer objs ==="
"$CL" $WSFLAGS /Fo"bld/x64-qingjian/WeaselServer/" \
  WeaselServer/SystemTraySDK.cpp WeaselServer/WeaselServer.cpp WeaselServer/WeaselServerApp.cpp \
  WeaselServer/WeaselService.cpp WeaselServer/WeaselTrayIcon.cpp

echo "=== Resource compile ==="
"$RC" /nologo /i"$ROOT/include" \
  /DVERSION_MAJOR=0 /DVERSION_MINOR=17 /DVERSION_PATCH=4 \
  /DPRODUCT_VERSION=1.0.0.0 /DFILE_VERSION=1.0.0.0 /DNDEBUG /DUNICODE /D_UNICODE \
  /Fo"bld/x64-qingjian/WeaselServer/WeaselServer.res" WeaselServer/WeaselServer.rc

echo "=== Archive libs ==="
"$LIBEXE" /nologo /OUT:"bld/x64-qingjian/lib/RimeWithWeasel.lib" bld/x64-qingjian/RimeWithWeasel/*.obj
"$LIBEXE" /nologo /OUT:"bld/x64-qingjian/lib/WeaselIPC.lib" bld/x64-qingjian/WeaselIPC/*.obj
"$LIBEXE" /nologo /OUT:"bld/x64-qingjian/lib/WeaselIPCServer.lib" bld/x64-qingjian/WeaselIPCServer/*.obj
"$LIBEXE" /nologo /OUT:"bld/x64-qingjian/lib/WeaselUI.lib" bld/x64-qingjian/WeaselUI/*.obj
# 2026-11-23：WeaselCoreLink 被服务端与 TSF **两边**引用，而 TSF 不链接
# RimeWithWeasel.lib（那里含整套服务端 handler，拉进来不合适）。
# 单独归档一份；静态库按需提取，服务端同时链接两者也不会重复定义。
"$LIBEXE" /nologo /OUT:"bld/x64-qingjian/lib/WeaselCoreLink.lib" \
  bld/x64-qingjian/RimeWithWeasel/WeaselCoreLink.obj

echo "=== boost tss_cleanup stub (required when linking boost_thread statically on MSVC) ==="
mkdir -p bld/x64-qingjian/boost_extra
# 2026-11-23：tss_fix.cpp 已固化为 deps/tss_fix.cpp，不再每次 heredoc 重写。
"$CL" $CFLAGS /Fo"bld/x64-qingjian/boost_extra/" deps/tss_fix.cpp

echo "=== Link WeaselServer-Qingjian.exe ==="
"$LINK" /nologo /SUBSYSTEM:WINDOWS /MACHINE:X64 /OUT:"output/WeaselServer-Qingjian.exe" \
  bld/x64-qingjian/WeaselServer/*.obj bld/x64-qingjian/WeaselServer/WeaselServer.res bld/x64-qingjian/boost_extra/tss_fix.obj \
  bld/x64-qingjian/lib/RimeWithWeasel.lib bld/x64-qingjian/lib/WeaselIPC.lib bld/x64-qingjian/lib/WeaselIPCServer.lib bld/x64-qingjian/lib/WeaselUI.lib \
  lib64/rime.lib \
  deps/boost_1_90_0/stage/lib/libboost_thread-vc144-mt-s-x64-1_90.lib \
  deps/boost_1_90_0/stage/lib/libboost_chrono-vc144-mt-s-x64-1_90.lib \
  deps/boost_1_90_0/stage/lib/libboost_atomic-vc144-mt-s-x64-1_90.lib \
  deps/boost_1_90_0/stage/lib/libboost_serialization-vc144-mt-s-x64-1_90.lib \
  deps/boost_1_90_0/stage/lib/libboost_wserialization-vc144-mt-s-x64-1_90.lib \
  "$ATLMFC/lib/x64/atls.lib" \
  imm32.lib usp10.lib d2d1.lib dwrite.lib d3d11.lib dxgi.lib dcomp.lib shcore.lib \
  kernel32.lib user32.lib gdi32.lib comctl32.lib ole32.lib oleaut32.lib uuid.lib \
  advapi32.lib shell32.lib shlwapi.lib version.lib ws2_32.lib crypt32.lib bcrypt.lib

echo "=== DONE ==="
ls -la output/WeaselServer-Qingjian.exe

# 2026-11-23：删除「构建指纹」调用。它指向另一台机器的 Python 与脚本
# （<用户目录>/...），在本机必然失败；`set -e` 下整个脚本会以非 0 退出，
# 看起来像编译失败、其实产物已经生成。门禁（check_core_files /
# check_packaging / verify_all）从未引用这个指纹，删除不影响任何校验。
