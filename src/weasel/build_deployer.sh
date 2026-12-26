#!/bin/bash
# 单独构建 WeaselDeployer.exe（build_ws.sh 只编 WeaselServer.exe）。
# 复用 build_ws.sh 的 cl.exe 参数与 bld/x64/lib 下已生成的静态库。
set -e
export MSYS_NO_PATHCONV=1
export PATH="/usr/local/bin:/usr/bin:/bin:$PATH"

ROOT="<用户目录>/WorkBuddy/2026-11-01-13-50-00/weasel_build/weasel-pb"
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

echo "=== cl version ==="
"$CL" 2>&1 | head -2 || true

WSFLAGS="/nologo /c /O2 /MT /EHsc /std:c++17 /Zc:threadSafeInit- /utf-8 /GR /DUNICODE /D_UNICODE /DNDEBUG /DWIN32 /D_WINDOWS /DSTRICT /DBOOST_ALL_NO_LIB /DVERSION_MAJOR=0 /DVERSION_MINOR=17 /DVERSION_PATCH=4 /DPRODUCT_VERSION=1.0.0.0 /DFILE_VERSION=1.0.0.0"

mkdir -p bld/x64/WeaselDeployer bld/x64/boost_extra_deployer

echo "=== Compile WeaselDeployer sources ==="
"$CL" $WSFLAGS /Fo"bld/x64/WeaselDeployer/" \
  WeaselDeployer/stdafx.cpp \
  WeaselDeployer/Configurator.cpp \
  WeaselDeployer/DictManagementDialog.cpp \
  WeaselDeployer/FontSettingDialog.cpp \
  WeaselDeployer/SwitcherSettingsDialog.cpp \
  WeaselDeployer/UIStyleSettings.cpp \
  WeaselDeployer/UIStyleSettingsDialog.cpp \
  WeaselDeployer/WeaselDeployer.cpp

echo "=== Resource compile ==="
"$RC" /nologo /i"$ROOT/include" /i"$ROOT/WeaselDeployer" \
  /DVERSION_MAJOR=0 /DVERSION_MINOR=17 /DVERSION_PATCH=4 \
  /DPRODUCT_VERSION=1.0.0.0 /DFILE_VERSION=1.0.0.0 /DNDEBUG /DUNICODE /D_UNICODE \
  /Fo"bld/x64/WeaselDeployer/WeaselDeployer.res" WeaselDeployer/WeaselDeployer.rc

echo "=== boost tss_cleanup stub ==="
cat > bld/x64/boost_extra_deployer/tss_fix.cpp <<'EOF'
namespace boost { void tss_cleanup_implemented() {} }
EOF
"$CL" $WSFLAGS /Fo"bld/x64/boost_extra_deployer/" bld/x64/boost_extra_deployer/tss_fix.cpp

echo "=== Link WeaselDeployer.exe ==="
"$LINK" /nologo /SUBSYSTEM:WINDOWS /MACHINE:X64 /MANIFEST \
  /OUT:"output/WeaselDeployer.exe" \
  bld/x64/WeaselDeployer/*.obj bld/x64/WeaselDeployer/WeaselDeployer.res \
  bld/x64/boost_extra_deployer/tss_fix.obj \
  bld/x64/lib/RimeWithWeasel.lib bld/x64/lib/WeaselIPC.lib bld/x64/lib/WeaselUI.lib \
  lib64/rime.lib \
  deps/boost_1_90_0/stage/lib/libboost_thread-vc143-mt-s-x64-1_90.lib \
  deps/boost_1_90_0/stage/lib/libboost_chrono-vc143-mt-s-x64-1_90.lib \
  deps/boost_1_90_0/stage/lib/libboost_atomic-vc143-mt-s-x64-1_90.lib \
  deps/boost_1_90_0/stage/lib/libboost_serialization-vc143-mt-s-x64-1_90.lib \
  "$ATLMFC/lib/x64/atls.lib" \
  imm32.lib usp10.lib d2d1.lib dwrite.lib d3d11.lib dxgi.lib dcomp.lib shcore.lib \
  kernel32.lib user32.lib gdi32.lib comctl32.lib ole32.lib oleaut32.lib uuid.lib \
  advapi32.lib shell32.lib shlwapi.lib version.lib ws2_32.lib crypt32.lib bcrypt.lib \
  winspool.lib comdlg32.lib odbc32.lib odbccp32.lib

echo "=== Embed manifest (link.exe 在 MSYS PATH 下找不到 rc.exe，故改由 mt.exe 嵌入) ==="
"$SDKROOT/bin/$SDKVER/x64/mt.exe" -nologo \
  -manifest output/WeaselDeployer.exe.manifest \
  "-outputresource:output/WeaselDeployer.exe;1"

echo "=== DONE ==="
ls -la output/WeaselDeployer.exe
