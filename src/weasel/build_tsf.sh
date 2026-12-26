#!/bin/bash
# 编译 WeaselTSF（候选窗口真正在这里绘制）→ output/weaselx64.dll
#
# 为什么必须有这一步：候选窗不是 WeaselServer 画的，而是 TSF 的 DLL 里
# 那份 WeaselUI 画的。只重编 WeaselServer.exe 时，改 WeaselPanel.cpp 的
# 效果永远不会出现 —— 因为应用进程加载的是 weaselx64.dll / weasel.dll。
set -e
export MSYS_NO_PATHCONV=1

ROOT="${WEASEL_ROOT:-C:/Users/daomao/WorkBuddy/2026-11-16-07-10-56/src/weasel}"
cd "$ROOT"

VCROOT="C:/Program Files (x86)/Microsoft Visual Studio/2022/BuildTools"
VCTOOLS="$VCROOT/VC/Tools/MSVC/14.44.35207"
ATLMFC="$VCTOOLS/atlmfc"
SDKVER="10.0.26100.0"
SDKROOT="C:/Program Files (x86)/Windows Kits/10"

export PATH="$VCTOOLS/bin/Hostx64/x64;$SDKROOT/bin/$SDKVER/x64;$PATH"

export INCLUDE="\
$VCTOOLS/include;\
$ATLMFC/include;\
$SDKROOT/Include/$SDKVER/ucrt;\
$SDKROOT/Include/$SDKVER/um;\
$SDKROOT/Include/$SDKVER/shared;\
$SDKROOT/Include/$SDKVER/winrt;\
$ROOT/include;\
$ROOT/WeaselTSF;\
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

CFLAGS="/nologo /c /O2 /MT /EHsc /std:c++17 /Zc:threadSafeInit- /utf-8 /GR /DUNICODE /D_UNICODE /DNDEBUG /DWIN32 /D_WINDOWS /DSTRICT /DBOOST_ALL_NO_LIB /DVERSION_MAJOR=0 /DVERSION_MINOR=17 /DVERSION_PATCH=4 /DPRODUCT_VERSION=1.0.0.0 /DFILE_VERSION=1.0.0.0"

mkdir -p bld/x64/WeaselTSF bld/x64/lib

echo "=== WeaselUI / WeaselIPC（复用 build_ws.sh 的产物，没有就现编）==="
if [ ! -f bld/x64/lib/WeaselUI.lib ] || [ ! -f bld/x64/lib/WeaselIPC.lib ]; then
  echo "缺少 WeaselUI.lib / WeaselIPC.lib，请先跑 build_ws.sh" >&2
  exit 1
fi

echo "=== WeaselTSF objects ==="
"$CL" $CFLAGS /Fo"bld/x64/WeaselTSF/" \
  WeaselTSF/CandidateList.cpp WeaselTSF/Compartment.cpp \
  WeaselTSF/Composition.cpp WeaselTSF/DisplayAttribute.cpp \
  WeaselTSF/DisplayAttributeInfo.cpp WeaselTSF/DisplayAttributeProvider.cpp \
  WeaselTSF/EditSession.cpp WeaselTSF/EnumDisplayAttributeInfo.cpp \
  WeaselTSF/Globals.cpp WeaselTSF/KeyEvent.cpp WeaselTSF/KeyEventSink.cpp \
  WeaselTSF/LanguageBar.cpp WeaselTSF/Register.cpp WeaselTSF/Server.cpp \
  WeaselTSF/TextEditSink.cpp WeaselTSF/ThreadMgrEventSink.cpp \
  WeaselTSF/WeaselTSF.cpp WeaselTSF/dllmain.cpp WeaselTSF/stdafx.cpp \
  WeaselTSF/QuickInsert.cpp

echo "=== 资源 ==="
"$RC" /nologo /i"$ROOT/include" /i"$ROOT/WeaselTSF" \
  /DVERSION_MAJOR=0 /DVERSION_MINOR=17 /DVERSION_PATCH=4 \
  /DPRODUCT_VERSION=1.0.0.0 /DFILE_VERSION=1.0.0.0 /DNDEBUG /DUNICODE /D_UNICODE \
  /Fo"bld/x64/WeaselTSF/WeaselTSF.res" WeaselTSF/WeaselTSF.rc

echo "=== 链接 weaselx64.dll ==="
"$LINK" /nologo /DLL /SUBSYSTEM:WINDOWS /MACHINE:X64 \
  /DEF:WeaselTSF/WeaselTSF.def \
  /OUT:"output/weaselx64_new.dll" /IMPLIB:"output/weaselx64_new.lib" \
  bld/x64/WeaselTSF/*.obj bld/x64/WeaselTSF/WeaselTSF.res \
  bld/x64/lib/WeaselUI.lib bld/x64/lib/WeaselIPC.lib bld/x64/lib/RimeWithWeasel.lib \
  deps/boost_1_90_0/stage/lib/libboost_thread-vc144-mt-s-x64-1_90.lib \
  deps/boost_1_90_0/stage/lib/libboost_chrono-vc144-mt-s-x64-1_90.lib \
  deps/boost_1_90_0/stage/lib/libboost_atomic-vc144-mt-s-x64-1_90.lib \
  deps/boost_1_90_0/stage/lib/libboost_serialization-vc144-mt-s-x64-1_90.lib \
  deps/boost_1_90_0/stage/lib/libboost_wserialization-vc144-mt-s-x64-1_90.lib \
  "$ATLMFC/lib/x64/atls.lib" \
  usp10.lib d2d1.lib dwrite.lib d3d11.lib dxgi.lib dcomp.lib shcore.lib dwmapi.lib \
  kernel32.lib user32.lib gdi32.lib comctl32.lib ole32.lib oleaut32.lib uuid.lib \
  advapi32.lib shell32.lib shlwapi.lib version.lib imm32.lib

echo "=== DONE ==="
ls -la output/weaselx64.dll
echo -n "含 candidate_color 标记: "
grep -c "candidate_color_" output/weaselx64.dll || true
