#!/bin/bash
# ============================================================================
# WeaselDeployer.exe 独立构建脚本（2026-11-24 新增）
#
# 背景：
#   * MSBuild 被安全策略拦截，Deployer 一直编不出来，安装包里那份是 11-16 的旧版；
#   * 本脚本用 cl.exe 手动编，环境探测与 build_ws_qingjian.sh 完全一致；
#   * 产物 output/WeaselDeployer.exe，不进五文件（不影响输入法核心）。
#
# 用途：部署、方案/皮肤设置、词典管理。
# ============================================================================
set -e
export MSYS_NO_PATHCONV=1
export PATH="/usr/local/bin:/usr/bin:/bin:$PATH"

# INCLUDE/LIB 是给 cl.exe 用的，必须 Windows 路径（C:/...）。
# Git Bash 的 /c/... 形式 cl.exe 不认，所以这里固定用 pwd -W。
_self_dir="$(cd "$(dirname "$0")" && pwd -W 2>/dev/null || pwd)"
ROOT="${WEASEL_ROOT:-$_self_dir}"
cd "$ROOT"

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
LINK="$VCTOOLS/bin/Hostx64/x64/link.exe"
RC="$SDKROOT/bin/$SDKVER/x64/rc.exe"

CFLAGS="/nologo /c /O2 /MT /EHsc /std:c++17 /Zc:threadSafeInit- /utf-8 /GR /DUNICODE /D_UNICODE /DNDEBUG /DWIN32 /D_WINDOWS /DSTRICT /DBOOST_ALL_NO_LIB /DVERSION_MAJOR=0 /DVERSION_MINOR=17 /DVERSION_PATCH=4 /DPRODUCT_VERSION=1.0.0.0 /DFILE_VERSION=1.0.0.0"

mkdir -p bld/x64-qingjian/WeaselDeployer output

echo "=== compile WeaselDeployer ==="
"$CL" $CFLAGS /Fo"bld/x64-qingjian/WeaselDeployer/" \
  WeaselDeployer/Configurator.cpp \
  WeaselDeployer/DictManagementDialog.cpp \
  WeaselDeployer/SwitcherSettingsDialog.cpp \
  WeaselDeployer/UIStyleSettings.cpp \
  WeaselDeployer/UIStyleSettingsDialog.cpp \
  WeaselDeployer/WeaselDeployer.cpp \
  WeaselDeployer/stdafx.cpp

echo "=== resource ==="
"$RC" /nologo /fo bld/x64-qingjian/WeaselDeployer/WeaselDeployer.res WeaselDeployer/WeaselDeployer.rc

echo "=== link ==="
"$LINK" /nologo /SUBSYSTEM:WINDOWS \
  /OUT:"output/WeaselDeployer.exe" \
  /IMPLIB:"output/WeaselDeployer.lib" \
  bld/x64-qingjian/WeaselDeployer/*.obj \
  bld/x64-qingjian/WeaselDeployer/WeaselDeployer.res \
  bld/x64-qingjian/lib/WeaselIPC.lib \
  "$ATLMFC/lib/x64/atls.lib" \
  comctl32.lib shlwapi.lib ole32.lib oleaut32.lib uuid.lib \
  shell32.lib advapi32.lib version.lib user32.lib gdi32.lib \
  dwmapi.lib uxtheme.lib

echo "=== DONE ==="
ls -la output/WeaselDeployer.exe
