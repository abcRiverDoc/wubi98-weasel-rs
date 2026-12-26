#!/bin/bash
# ============================================================================
# 青简渲染试验包：重编 WeaselTSF -> output/weaselx64.dll
#
# 真 BUG（2026-11-08 实机定位）：候选窗不是 WeaselServer.exe 画的，而是
# 应用进程加载的 weaselx64.dll 里那份 WeaselUI 画的（见 build_tsf.sh 头部）。
# 之前所有 sphere / 圆形候选 / 金属浮雕改造只重编了 WeaselServer-Qingjian.exe，
# 而 weaselx64.dll 一直是 2026-11-06 用主构建 bld/x64/lib/WeaselUI.lib 编的
# 旧 D2D 版本 —— 所以配置再正确、服务再重载，屏幕上永远是旧皮肤。
#
# 本脚本复用 build_ws_qingjian.sh 产出的 bld/x64-qingjian/lib/*.lib
# （含 WeaselPanelQingjian.cpp + BitmapRenderer.cpp，DWEASEL_BITMAP_BACKEND），
# 并用同一套宏/同一份新版 WeaselIPCData.h 重编 WeaselTSF 的 obj，
# 保证两端 UIStyle 的 boost::serialization 字段逐一致（lighting /
# candidate_palette / client_caps 不少一个）。
#
# 输出仍是 output/weaselx64.dll —— NSIS 本来就打包这个名字。
# ============================================================================
set -e
export MSYS_NO_PATHCONV=1

ROOT="${WEASEL_ROOT:-$(cd "$(dirname "$0")" && { pwd -W 2>/dev/null || pwd; })}"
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
LINK="$VCTOOLS/bin/Hostx64/x64/link.exe"
RC="$SDKROOT/bin/$SDKVER/x64/rc.exe"

CFLAGS="/nologo /c /O2 /MT /EHsc /std:c++17 /Zc:threadSafeInit- /utf-8 /GR /DUNICODE /D_UNICODE /DNDEBUG /DWIN32 /D_WINDOWS /DSTRICT /DBOOST_ALL_NO_LIB /DWEASEL_BITMAP_BACKEND /DVERSION_MAJOR=0 /DVERSION_MINOR=17 /DVERSION_PATCH=4 /DPRODUCT_VERSION=1.0.0.0 /DFILE_VERSION=1.0.0.0"

for lib in bld/x64-qingjian/lib/WeaselUI.lib bld/x64-qingjian/lib/WeaselIPC.lib; do
  if [ ! -f "$lib" ]; then
    echo "缺少 $lib，请先跑 build_ws_qingjian.sh" >&2
    exit 1
  fi
done

mkdir -p bld/x64-qingjian/WeaselTSF

echo "=== WeaselTSF objects (qingjian macros + current WeaselIPCData.h) ==="
"$CL" $CFLAGS /Fo"bld/x64-qingjian/WeaselTSF/" \
  WeaselTSF/CandidateList.cpp WeaselTSF/Compartment.cpp \
  WeaselTSF/Composition.cpp WeaselTSF/DisplayAttribute.cpp \
  WeaselTSF/DisplayAttributeInfo.cpp WeaselTSF/DisplayAttributeProvider.cpp \
  WeaselTSF/EditSession.cpp WeaselTSF/EnumDisplayAttributeInfo.cpp \
  WeaselTSF/Globals.cpp WeaselTSF/KeyEvent.cpp WeaselTSF/KeyEventSink.cpp \
  WeaselTSF/LanguageBar.cpp WeaselTSF/Register.cpp WeaselTSF/Server.cpp \
  WeaselTSF/TextEditSink.cpp WeaselTSF/ThreadMgrEventSink.cpp \
  WeaselTSF/WeaselTSF.cpp WeaselTSF/dllmain.cpp WeaselTSF/stdafx.cpp

echo "=== resource ==="
"$RC" /nologo /i"$ROOT/include" /i"$ROOT/WeaselTSF" \
  /DVERSION_MAJOR=0 /DVERSION_MINOR=17 /DVERSION_PATCH=4 \
  /DPRODUCT_VERSION=1.0.0.0 /DFILE_VERSION=1.0.0.0 /DNDEBUG /DUNICODE /D_UNICODE \
  /Fo"bld/x64-qingjian/WeaselTSF/WeaselTSF.res" WeaselTSF/WeaselTSF.rc

echo "=== link output/weaselx64.dll (qingjian UI) ==="
"$LINK" /nologo /DLL /SUBSYSTEM:WINDOWS /MACHINE:X64 \
  /DEF:WeaselTSF/WeaselTSF.def \
  /OUT:"output/weaselx64.dll" /IMPLIB:"output/weaselx64.lib" \
  bld/x64-qingjian/WeaselTSF/*.obj bld/x64-qingjian/WeaselTSF/WeaselTSF.res \
  bld/x64-qingjian/lib/WeaselUI.lib bld/x64-qingjian/lib/WeaselIPC.lib \
  bld/x64-qingjian/lib/WeaselCoreLink.lib \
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
echo -n "candidate_color_ markers: "
grep -c "candidate_color_" output/weaselx64.dll || true
echo -n "sphere markers: "
grep -c "sphere" output/weaselx64.dll || true

# 2026-11-23：删除「构建指纹」调用（指向另一台机器的 Python，本机必失败；
# `set -e` 下会让脚本假失败）。门禁从未引用它，详见 build_ws_qingjian.sh 注释。
