#!/bin/bash
set -e
export MSYS_NO_PATHCONV=1
export PATH="/usr/local/bin:/usr/bin:/bin:$PATH"

# WeaselDictQuery.exe —— 词典反查独立进程。
# 复用 build_ws.sh 已经编译好的 bld/x64/{RimeWithWeasel,WeaselServer}/*.obj
# 与 lib64/*.lib；只新编 DictQueryApp.cpp 并链接，避免重复编译整个前端。
_self_dir="$(cd "$(dirname "$0")" && pwd)"
ROOT="${WEASEL_ROOT:-$(cd "$_self_dir" && pwd -W 2>/dev/null || printf '%s' "$_self_dir")}"
cd "$ROOT"

VCROOT="${VCROOT:-C:/Program Files (x86)/Microsoft Visual Studio/2022/BuildTools}"
VCTOOLS="${VCTOOLS:-$VCROOT/VC/Tools/MSVC/14.44.35207}"
ATLMFC="$VCTOOLS/atlmfc"
SDKVER="${SDKVER:-10.0.26100.0}"
SDKROOT="${SDKROOT:-C:/Program Files (x86)/Windows Kits/10}"
export PATH="$VCTOOLS/bin/Hostx64/x64;$SDKROOT/bin/$SDKVER/x64;$PATH"
export INCLUDE="\
$VCTOOLS/include;$ATLMFC/include;\
$SDKROOT/Include/$SDKVER/ucrt;$SDKROOT/Include/$SDKVER/um;\
$SDKROOT/Include/$SDKVER/shared;$SDKROOT/Include/$SDKVER/winrt;\
$ROOT/include;$ROOT/deps/boost_1_90_0;$ROOT/deps/sqlite"
export LIB="\
$VCTOOLS/lib/x64;$ATLMFC/lib/x64;\
$SDKROOT/Lib/$SDKVER/ucrt/x64;$SDKROOT/Lib/$SDKVER/um/x64;\
$ROOT/lib64;$ROOT/deps/boost_1_90_0/stage/lib"

CL="$VCTOOLS/bin/Hostx64/x64/cl.exe"
LINK="$VCTOOLS/bin/Hostx64/x64/link.exe"
WSFLAGS="/nologo /c /O2 /MT /EHsc /std:c++17 /Zc:threadSafeInit- /utf-8 /GR /DUNICODE /D_UNICODE /DNDEBUG /DWIN32 /D_WINDOWS /DSTRICT /DWEASEL_BITMAP_BACKEND /DBOOST_ALL_NO_LIB /DBOOST_MPL_CFG_NO_PREPROCESSED_HEADERS /DVERSION_MAJOR=0 /DVERSION_MINOR=17 /DVERSION_PATCH=4 /DPRODUCT_VERSION=1.0.0.0 /DFILE_VERSION=1.0.0.0"

# 前置：必须已有 build_ws.sh 的产物（含新增的 ShowDictQueryDialog / 导入按钮）。
for f in bld/x64/RimeWithWeasel/CandidateOps.obj bld/x64/RimeWithWeasel/WeaselUtility.obj bld/x64/lib/RimeWithWeasel.lib; do
  if [ ! -f "$f" ]; then
    echo "缺少 $f —— 请先跑 ./build_ws.sh" >&2
    exit 1
  fi
done

mkdir -p bld/x64/DictQueryApp
echo "=== compile DictQueryApp.cpp ==="
"$CL" $WSFLAGS /Fo"bld/x64/DictQueryApp/" DictQueryApp/DictQueryApp.cpp

echo "=== link WeaselDictQuery.exe ==="
"$LINK" /nologo /SUBSYSTEM:WINDOWS /MACHINE:X64 /OUT:"output/WeaselDictQuery.exe" \
  bld/x64/DictQueryApp/DictQueryApp.obj bld/x64/boost_extra/tss_fix.obj \
  bld/x64/lib/RimeWithWeasel.lib \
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
ls -la output/WeaselDictQuery.exe
