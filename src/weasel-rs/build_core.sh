#!/usr/bin/env bash
# 构建 weasel_core.dll —— 五文件之一（覆盖库 / 码表 / IPC 协议 / 布局）。
#
# 为什么单独一个脚本（2026-11-23）：
#
#   1. 本机没有 gcc。`rusqlite` 开了 bundled feature，要编 SQLite 的 C 代码，
#      所以 gnu toolchain 直接失败（cc-rs 报 "failed to find tool gcc.exe"）。
#      改用 MSVC —— 机器上有 VS BuildTools，cc-rs 能通过 vswhere 找到 cl.exe。
#
#   2. 加 `+crt-static` 静态链接 CRT，避免目标机没装 vcruntime140.dll 时
#      加载失败。代价是体积大约 128 KB（2.13 MB vs 2.01 MB），可以接受。
#
#   3. 门禁 `check_core_files.py` 约定的产物路径是
#        src/weasel-rs/weasel_core/target/x86_64-pc-windows-msvc/release/weasel_core.dll
#      而 `cargo +msvc build`（host 就是 msvc）把产物放在 `target/release/`。
#      所以编译完**必须拷一份**到约定路径，否则门禁报
#      「产物比源码旧 —— 编译没跑完或编译失败，禁止打包」。
#      这个坑今天踩过一次，写进脚本免得再犯。
#
# 用法：bash src/weasel-rs/build_core.sh
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
CORE="$ROOT/src/weasel-rs/weasel_core"
export PATH="${HOME}/.cargo/bin:${PATH}"

if [ ! -d "$CORE" ]; then
  echo "找不到 $CORE" >&2
  exit 1
fi

echo "=== 编译 weasel_core（MSVC + 静态 CRT）==="
cd "$CORE"
RUSTFLAGS="-C target-feature=+crt-static" \
  cargo +stable-x86_64-pc-windows-msvc build --release

OUT="$CORE/target/release/weasel_core.dll"
DEST_DIR="$CORE/target/x86_64-pc-windows-msvc/release"
DEST="$DEST_DIR/weasel_core.dll"

if [ ! -f "$OUT" ]; then
  echo "编译未产出 $OUT" >&2
  exit 1
fi

mkdir -p "$DEST_DIR"
cp "$OUT" "$DEST"

echo ""
echo "=== 产物 ==="
ls -la "$OUT" "$DEST"
md5sum "$OUT"

echo ""
echo "下一步（二选一）："
echo "  收尾打包："
echo "    cp $OUT $ROOT/packaging/weasel_core.dll"
echo "    cd $ROOT/src/rime-next && python bench/check_core_files.py prepack"
echo "  仅跑单测："
echo "    cd $CORE && cargo +stable-x86_64-pc-windows-msvc test --release"
