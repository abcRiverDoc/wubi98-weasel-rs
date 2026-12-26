#!/bin/bash
# Build ui_probe.exe with VS2022 BuildTools MSVC
set -e
export MSYS_NO_PATHCONV=1
HERE="$(cd "$(dirname "$0")" && pwd)"
cd "$HERE"

VCTOOLS="C:/Program Files (x86)/Microsoft Visual Studio/2022/BuildTools/VC/Tools/MSVC/14.44.35207"
SDKVER="10.0.26100.0"
SDKROOT="C:/Program Files (x86)/Windows Kits/10"
HDR="<用户目录>/WorkBuddy/2026-11-01-13-50-00/weasel_build/weasel-pb/include"
CLDIR="/c/Program Files (x86)/Microsoft Visual Studio/2022/BuildTools/VC/Tools/MSVC/14.44.35207/bin/Hostx64/x64"
export PATH="$CLDIR:$PATH"
export INCLUDE="$VCTOOLS/include;$SDKROOT/Include/$SDKVER/ucrt;$SDKROOT/Include/$SDKVER/um;$SDKROOT/Include/$SDKVER/shared;$HDR"
export LIB="$VCTOOLS/lib/x64;$SDKROOT/Lib/$SDKVER/ucrt/x64;$SDKROOT/Lib/$SDKVER/um/x64"

CL="$VCTOOLS/bin/Hostx64/x64/cl.exe"
"$CL" /nologo /O2 /MD /W3 /utf-8 commit_probe.c /link /nologo /OUT:commit_probe.exe user32.lib
ls -la commit_probe.exe | awk '{print "built commit_probe.exe:",$5,"bytes"}'
