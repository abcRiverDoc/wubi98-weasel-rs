#!/bin/bash
set -e
export MSYS_NO_PATHCONV=1

# 从 Windows 进程（比如更新程序）直接调用 bash 时，继承来的 PATH 只有 Windows 路径，
# head/mkdir/sed 这些基础命令就找不到（报 exit=127）。这里先把 POSIX 目录补回 PATH。
export PATH="/usr/local/bin:/usr/bin:/bin:$PATH"

# 工程根：默认取本脚本所在目录，源码拷到任何机器都能直接跑；需要指向别处时设 WEASEL_ROOT。
# 用 pwd -W 取 C:/ 风格路径 —— 下面的 INCLUDE / LIB 是分号分隔的 Windows 路径，
# 混进 /c/Users/... 这种 MSYS 风格会被 cl.exe 当成不存在的目录。
_self_dir="$(cd "$(dirname "$0")" && pwd)"
ROOT="${WEASEL_ROOT:-$(cd "$_self_dir" && pwd -W 2>/dev/null || printf '%s' "$_self_dir")}"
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
$ROOT/lib64;$ROOT/deps/boost_1_90_0/stage/lib"

CL="$VCTOOLS/bin/Hostx64/x64/cl.exe"
LIBEXE="$VCTOOLS/bin/Hostx64/x64/lib.exe"
LINK="$VCTOOLS/bin/Hostx64/x64/link.exe"
RC="$SDKROOT/bin/$SDKVER/x64/rc.exe"

echo "=== cl version ==="
"$CL" 2>&1 | head -2 || true

CFLAGS="/nologo /c /O2 /MT /EHsc /std:c++17 /Zc:threadSafeInit- /utf-8 /GR /DUNICODE /D_UNICODE /DNDEBUG /DWIN32 /D_LIB /DWEASEL_BITMAP_BACKEND /DBOOST_ALL_NO_LIB /DBOOST_MPL_CFG_NO_PREPROCESSED_HEADERS /DVERSION_MAJOR=0 /DVERSION_MINOR=17 /DVERSION_PATCH=4 /DPRODUCT_VERSION=1.0.0.0 /DFILE_VERSION=1.0.0.0"
WSFLAGS="/nologo /c /O2 /MT /EHsc /std:c++17 /Zc:threadSafeInit- /utf-8 /GR /DUNICODE /D_UNICODE /DNDEBUG /DWIN32 /D_WINDOWS /DSTRICT /DWEASEL_BITMAP_BACKEND /DBOOST_ALL_NO_LIB /DBOOST_MPL_CFG_NO_PREPROCESSED_HEADERS /DVERSION_MAJOR=0 /DVERSION_MINOR=17 /DVERSION_PATCH=4 /DPRODUCT_VERSION=1.0.0.0 /DFILE_VERSION=1.0.0.0"

mkdir -p bld/x64/RimeWithWeasel bld/x64/WeaselIPC bld/x64/WeaselIPCServer bld/x64/WeaselUI bld/x64/WeaselServer bld/x64/lib

echo "=== RimeWithWeasel ==="
"$CL" $CFLAGS /Fo"bld/x64/RimeWithWeasel/" \
  RimeWithWeasel/RimeWithWeasel.cpp RimeWithWeasel/CandidateOps.cpp RimeWithWeasel/DictEditor.cpp \
  RimeWithWeasel/CommandDirect.cpp RimeWithWeasel/Json.cpp RimeWithWeasel/WeaselUtility.cpp \
  RimeWithWeasel/OverrideDB.cpp RimeWithWeasel/OverrideEngine.cpp \
  RimeWithWeasel/WeaselCoreLink.cpp

echo "=== sqlite3 (C, amalgamation) ==="
# sqlite3.c 是 C 源，不能用 C++ 的 /std:c++17 /EHsc /GR；单独用 C 旗标编译。
# 产物放进 bld/x64/RimeWithWeasel/，随后面的 lib.exe 一并打进 RimeWithWeasel.lib。
"$CL" /nologo /c /O2 /MT /utf-8 /DNDEBUG /DSQLITE_THREADSAFE=1 \
  /Fo"bld/x64/RimeWithWeasel/sqlite3.obj" deps/sqlite/sqlite3.c

echo "=== WeaselIPC ==="
"$CL" $CFLAGS /Fo"bld/x64/WeaselIPC/" \
  WeaselIPC/Configurator.cpp WeaselIPC/Deserializer.cpp WeaselIPC/PipeChannel.cpp \
  WeaselIPC/ResponseParser.cpp WeaselIPC/Styler.cpp WeaselIPC/WeaselClientImpl.cpp \
  WeaselIPC/ActionLoader.cpp WeaselIPC/Committer.cpp WeaselIPC/ContextUpdater.cpp

echo "=== WeaselIPCServer ==="
"$CL" $CFLAGS /Fo"bld/x64/WeaselIPCServer/" \
  WeaselIPCServer/SecurityAttribute.cpp WeaselIPCServer/WeaselServerImpl.cpp

echo "=== WeaselUI ==="
"$CL" $CFLAGS /Fo"bld/x64/WeaselUI/" \
  WeaselUI/d2d.cpp WeaselUI/FullScreenLayout.cpp WeaselUI/HorizontalLayout.cpp \
  WeaselUI/Layout.cpp WeaselUI/StandardLayout.cpp WeaselUI/VerticalLayout.cpp \
  WeaselUI/VHorizontalLayout.cpp WeaselUI/WeaselPanelQingjian.cpp \
  WeaselUI/BitmapRenderer.cpp WeaselUI/WeaselUI.cpp

echo "=== WeaselServer objs ==="
"$CL" $WSFLAGS /Fo"bld/x64/WeaselServer/" \
  WeaselServer/SystemTraySDK.cpp WeaselServer/WeaselServer.cpp WeaselServer/WeaselServerApp.cpp \
  WeaselServer/WeaselService.cpp WeaselServer/WeaselTrayIcon.cpp

echo "=== Resource compile ==="
"$RC" /nologo /i"$ROOT/include" \
  /DVERSION_MAJOR=0 /DVERSION_MINOR=17 /DVERSION_PATCH=4 \
  /DPRODUCT_VERSION=1.0.0.0 /DFILE_VERSION=1.0.0.0 /DNDEBUG /DUNICODE /D_UNICODE \
  /Fo"bld/x64/WeaselServer/WeaselServer.res" WeaselServer/WeaselServer.rc

echo "=== Archive libs ==="
"$LIBEXE" /nologo /OUT:"bld/x64/lib/RimeWithWeasel.lib" bld/x64/RimeWithWeasel/*.obj
"$LIBEXE" /nologo /OUT:"bld/x64/lib/WeaselIPC.lib" bld/x64/WeaselIPC/*.obj
"$LIBEXE" /nologo /OUT:"bld/x64/lib/WeaselIPCServer.lib" bld/x64/WeaselIPCServer/*.obj
"$LIBEXE" /nologo /OUT:"bld/x64/lib/WeaselUI.lib" bld/x64/WeaselUI/*.obj

echo "=== boost tss_cleanup stub (required when linking boost_thread statically on MSVC) ==="
mkdir -p bld/x64/boost_extra
cat > bld/x64/boost_extra/tss_fix.cpp <<'EOF'
namespace boost { void tss_cleanup_implemented() {} }
EOF
"$CL" $CFLAGS /Fo"bld/x64/boost_extra/" bld/x64/boost_extra/tss_fix.cpp

echo "=== Link WeaselServer.exe ==="
"$LINK" /nologo /SUBSYSTEM:WINDOWS /MACHINE:X64 /OUT:"output/WeaselServer_new.exe" \
  bld/x64/WeaselServer/*.obj bld/x64/WeaselServer/WeaselServer.res bld/x64/boost_extra/tss_fix.obj \
  bld/x64/lib/RimeWithWeasel.lib bld/x64/lib/WeaselIPC.lib bld/x64/lib/WeaselIPCServer.lib bld/x64/lib/WeaselUI.lib \
  lib64/rime.lib \
  deps/boost_1_90_0/stage/lib/libboost_thread-vc144-mt-s-x64-1_90.lib \
  deps/boost_1_90_0/stage/lib/libboost_chrono-vc144-mt-s-x64-1_90.lib \
  deps/boost_1_90_0/stage/lib/libboost_atomic-vc144-mt-s-x64-1_90.lib \
  deps/boost_1_90_0/stage/lib/libboost_serialization-vc144-mt-s-x64-1_90.lib \
  deps/boost_1_90_0/stage/lib/libboost_wserialization-vc144-mt-s-x64-1_90.lib \
  "$ATLMFC/lib/x64/atls.lib" \
  imm32.lib usp10.lib d2d1.lib dwrite.lib d3d11.lib dxgi.lib dcomp.lib shcore.lib \
  kernel32.lib user32.lib gdi32.lib comctl32.lib comdlg32.lib ole32.lib oleaut32.lib uuid.lib \
  advapi32.lib shell32.lib shlwapi.lib version.lib ws2_32.lib crypt32.lib bcrypt.lib

echo "=== DONE ==="
ls -la output/WeaselServer.exe
