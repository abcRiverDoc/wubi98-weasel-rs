#!/bin/bash
# ============================================================================
# 青简渲染试验包：32 位 TSF DLL -> output/weasel.dll
#
# 与 build_tsf_qingjian.sh 同源码 / 同宏 (DWEASEL_BITMAP_BACKEND)，但用
# Hostx86/x86 工具链，产出 x86 PE，安装后落到 SysWOW64\weasel.dll。
# 原厂 WeaselSetup.exe 是 32 位进程：第一次 copy (重定向 ON) 把 weasel.dll
# 放进 SysWOW64，随后 Wow64DisableWow64FsRedirection 再把 weaselx64.dll
# 放进真 System32。所以本脚本只负责把 32 位那份也换成青简 CPU 位图版。
#
# 中间 obj 全部放在 bld/x86-qingjian/，不污染 bld/x64* 任何目录。
# 失败时不会覆盖 output/weasel.dll（link 是最后一步）。
# ============================================================================
set -e
export MSYS_NO_PATHCONV=1
export PATH="/usr/local/bin:/usr/bin:/bin:$PATH"

ROOT="${WEASEL_ROOT:-$(cd "$(dirname "$0")" && { pwd -W 2>/dev/null || pwd; })}"
cd "$ROOT"

VCROOT="C:/Program Files (x86)/Microsoft Visual Studio/2022/BuildTools"
VCTOOLS="$VCROOT/VC/Tools/MSVC/14.44.35207"
ATLMFC="$VCTOOLS/atlmfc"
SDKVER="10.0.26100.0"
SDKROOT="C:/Program Files (x86)/Windows Kits/10"

export PATH="$VCTOOLS/bin/Hostx86/x86;$SDKROOT/bin/$SDKVER/x86;$PATH"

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
$VCTOOLS/lib/x86;\
$ATLMFC/lib/x86;\
$SDKROOT/Lib/$SDKVER/ucrt/x86;\
$SDKROOT/Lib/$SDKVER/um/x86;\
$ROOT/lib;\
$ROOT/deps/boost_1_90_0/stage/lib"

CL="$VCTOOLS/bin/Hostx86/x86/cl.exe"
LIBEXE="$VCTOOLS/bin/Hostx86/x86/lib.exe"
LINK="$VCTOOLS/bin/Hostx86/x86/link.exe"
RC="$SDKROOT/bin/$SDKVER/x86/rc.exe"

CFLAGS="/nologo /c /O2 /MT /EHsc /std:c++17 /Zc:threadSafeInit- /utf-8 /GR /DUNICODE /D_UNICODE /DNDEBUG /DWIN32 /D_WINDOWS /DSTRICT /DBOOST_ALL_NO_LIB /DWEASEL_BITMAP_BACKEND /DVERSION_MAJOR=0 /DVERSION_MINOR=17 /DVERSION_PATCH=4 /DPRODUCT_VERSION=1.0.0.0 /DFILE_VERSION=1.0.0.0"

mkdir -p bld/x86-qingjian/WeaselUI bld/x86-qingjian/WeaselIPC \
         bld/x86-qingjian/WeaselTSF bld/x86-qingjian/lib \
         bld/x86-qingjian/boost_extra

echo "=== [x86] WeaselUI (Qingjian bitmap backend) ==="
"$CL" $CFLAGS /Fo"bld/x86-qingjian/WeaselUI/" \
  WeaselUI/d2d.cpp WeaselUI/FullScreenLayout.cpp WeaselUI/HorizontalLayout.cpp \
  WeaselUI/Layout.cpp WeaselUI/StandardLayout.cpp WeaselUI/VerticalLayout.cpp \
  WeaselUI/VHorizontalLayout.cpp WeaselUI/WeaselPanelQingjian.cpp \
  WeaselUI/BitmapRenderer.cpp WeaselUI/WeaselUI.cpp

# 2026-11-23（5b）：x86 也要一份链接层，否则 VHorizontalLayout 的影子比对
# 引用不到 LayoutVerticalWrap。注意 32 位进程加载不了 64 位 weasel_core.dll，
# 运行时 Available() 为 false、影子比对会自动跳过 —— 这里只为让链接能过。
mkdir -p bld/x86-qingjian/WeaselCoreLink
"$CL" $CFLAGS /Fo"bld/x86-qingjian/WeaselCoreLink/" \
  RimeWithWeasel/WeaselCoreLink.cpp

echo "=== [x86] WeaselIPC ==="
"$CL" $CFLAGS /Fo"bld/x86-qingjian/WeaselIPC/" \
  WeaselIPC/Configurator.cpp WeaselIPC/Deserializer.cpp WeaselIPC/PipeChannel.cpp \
  WeaselIPC/ResponseParser.cpp WeaselIPC/Styler.cpp WeaselIPC/WeaselClientImpl.cpp \
  WeaselIPC/ActionLoader.cpp WeaselIPC/Committer.cpp WeaselIPC/ContextUpdater.cpp

# boost 1.90 的 thread 库已自带 tss_cleanup_implemented，不再生成 tss_fix stub
# （否则链接 LNK2005 重复定义）。

echo "=== [x86] archive libs ==="
"$LIBEXE" /nologo /OUT:"bld/x86-qingjian/lib/WeaselUI.lib" \
  bld/x86-qingjian/WeaselUI/*.obj
"$LIBEXE" /nologo /OUT:"bld/x86-qingjian/lib/WeaselCoreLink.lib" \
  bld/x86-qingjian/WeaselCoreLink/*.obj
"$LIBEXE" /nologo /OUT:"bld/x86-qingjian/lib/WeaselIPC.lib" \
  bld/x86-qingjian/WeaselIPC/*.obj

echo "=== [x86] WeaselTSF objects ==="
"$CL" $CFLAGS /Fo"bld/x86-qingjian/WeaselTSF/" \
  WeaselTSF/CandidateList.cpp WeaselTSF/Compartment.cpp \
  WeaselTSF/Composition.cpp WeaselTSF/DisplayAttribute.cpp \
  WeaselTSF/DisplayAttributeInfo.cpp WeaselTSF/DisplayAttributeProvider.cpp \
  WeaselTSF/EditSession.cpp WeaselTSF/EnumDisplayAttributeInfo.cpp \
  WeaselTSF/Globals.cpp WeaselTSF/KeyEvent.cpp WeaselTSF/KeyEventSink.cpp \
  WeaselTSF/LanguageBar.cpp WeaselTSF/Register.cpp WeaselTSF/Server.cpp \
  WeaselTSF/TextEditSink.cpp WeaselTSF/ThreadMgrEventSink.cpp \
  WeaselTSF/WeaselTSF.cpp WeaselTSF/dllmain.cpp WeaselTSF/stdafx.cpp \
  WeaselTSF/QuickInsert.cpp

echo "=== [x86] resource ==="
"$RC" /nologo /i"$ROOT/include" /i"$ROOT/WeaselTSF" \
  /DVERSION_MAJOR=0 /DVERSION_MINOR=17 /DVERSION_PATCH=4 \
  /DPRODUCT_VERSION=1.0.0.0 /DFILE_VERSION=1.0.0.0 /DNDEBUG /DUNICODE /D_UNICODE \
  /Fo"bld/x86-qingjian/WeaselTSF/WeaselTSF.res" WeaselTSF/WeaselTSF.rc

# 32 位 stage 库实际使用 -x32- 后缀（见 stage/lib），链接行直接用该名字。

echo "=== [x86] link output/weasel.dll (Qingjian UI) ==="
"$LINK" /nologo /DLL /SUBSYSTEM:WINDOWS /MACHINE:X86 \
  /DEF:WeaselTSF/WeaselTSF.def \
  /OUT:"output/weasel.dll" /IMPLIB:"output/weasel.lib" \
  bld/x86-qingjian/WeaselTSF/*.obj bld/x86-qingjian/WeaselTSF/WeaselTSF.res \
  bld/x86-qingjian/lib/WeaselUI.lib bld/x86-qingjian/lib/WeaselIPC.lib \
  bld/x86-qingjian/lib/WeaselCoreLink.lib \
  deps/boost_1_90_0/stage/lib/libboost_thread-vc144-mt-s-x32-1_90.lib \
  deps/boost_1_90_0/stage/lib/libboost_chrono-vc144-mt-s-x32-1_90.lib \
  deps/boost_1_90_0/stage/lib/libboost_atomic-vc144-mt-s-x32-1_90.lib \
  deps/boost_1_90_0/stage/lib/libboost_serialization-vc144-mt-s-x32-1_90.lib \
  deps/boost_1_90_0/stage/lib/libboost_wserialization-vc144-mt-s-x32-1_90.lib \
  "$ATLMFC/lib/x86/atls.lib" \
  usp10.lib d2d1.lib dwrite.lib d3d11.lib dxgi.lib dcomp.lib shcore.lib dwmapi.lib \
  kernel32.lib user32.lib gdi32.lib comctl32.lib ole32.lib oleaut32.lib uuid.lib \
  advapi32.lib shell32.lib shlwapi.lib version.lib imm32.lib

echo "=== DONE ==="
ls -la output/weasel.dll
