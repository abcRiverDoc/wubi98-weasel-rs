#!/usr/bin/env bash
# 构建并运行 weasel_core 的跨 ABI 探针（2026-11-18）
#
# 验证三件事：
#   1. Rust（GNU target）编出的 cdylib 能被 MSVC 编译的 C++ 加载；
#   2. C ABI 导出齐全、ABI 版本一致；
#   3. 五笔算码结果与 C++ 现有实现逐项一致。
#
# 用法：bash src/weasel-rs/build_probe.sh

set -euo pipefail

# Git Bash 会把 cl 的 /nologo、/Fo: 之类当成路径改写掉（实测会变成
# PortableGit/nologo.exe），必须关掉路径转换。
export MSYS_NO_PATHCONV=1
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
RS="$ROOT/src/weasel-rs"
# cl.exe 只认 Windows 路径；Git Bash 的 /c/... 会被当成命令行开关。
RS_WIN="$(cd "$RS" && pwd -W)"

VCROOT="${VCROOT:-C:/Program Files (x86)/Microsoft Visual Studio/2022/BuildTools}"
VCTOOLS="$VCROOT/VC/Tools/MSVC/14.44.35207"
SDKROOT="${SDKROOT:-C:/Program Files (x86)/Windows Kits/10}"
SDKVER="${SDKVER:-10.0.26100.0}"
CL="$VCTOOLS/bin/Hostx64/x64/cl.exe"

if [ ! -x "$CL" ]; then
  echo "找不到 cl.exe: $CL" >&2
  echo "请用 VCROOT 环境变量指定 Visual Studio 根目录" >&2
  exit 1
fi

echo "=== 1/3 构建 Rust cdylib ==="
export PATH="$PATH:/c/Users/daomao/.cargo/bin"
( cd "$RS/weasel_core" && cargo build --release )
cp "$RS/weasel_core/target/release/weasel_core.dll" "$RS/probe/weasel_core.dll"

echo "=== 2/3 用 MSVC 编译 C++ 探针 ==="
export INCLUDE="$VCTOOLS/include;$SDKROOT/Include/$SDKVER/ucrt;$SDKROOT/Include/$SDKVER/um;$SDKROOT/Include/$SDKVER/shared"
export LIB="$VCTOOLS/lib/x64;$SDKROOT/Lib/$SDKVER/ucrt/x64;$SDKROOT/Lib/$SDKVER/um/x64"
"$CL" /nologo /EHsc /MT /utf-8 /O2 /I "$RS_WIN/include" \
  "$RS_WIN/probe/abi_probe.cpp" /Fo:"$RS_WIN/probe/" /Fe:"$RS_WIN/probe/abi_probe.exe"

echo "=== 3/3 运行探针 ==="
( cd "$RS/probe" && ./abi_probe.exe )
