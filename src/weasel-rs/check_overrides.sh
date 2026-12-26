#!/usr/bin/env bash
# 覆盖引擎（候选删除/调序/钉位/新增）的 C++ ↔ Rust 对照验证
#
# 做法：把 C++ 原源码 `OverrideEngine.cpp` **原样**编成 oracle（只剥掉 #include，
# 用最小桩替代预编译头），再跑 Rust 迁移版 `overrides.rs` 的同一批用例，
# 两边输出逐字节 diff。
#
# 为什么必须这样验：迁移最容易出的错是"看起来一样"——分支顺序、稳定排序、
# 高亮保护这些细节差一点，用户就会遇到"按 2 上屏的却是第 3 个"。
#
# 用法：bash src/weasel-rs/check_overrides.sh

set -euo pipefail
export MSYS_NO_PATHCONV=1
cd "$(dirname "$0")/../.."

RS="src/weasel-rs"
export PATH="$PATH:/c/Users/daomao/.cargo/bin"

echo "=== 1/3 用 C++ 原源码生成 oracle 并编译 ==="
python "$RS/tools/gen_oracle.py" | tail -3

echo "=== 2/3 跑 Rust 迁移版 ==="
( cd "$RS/weasel_core" && cargo run --release --quiet --example override_dump \
    > "../../../$RS/probe/rust_actual.txt" )

echo "=== 3/3 逐字节比对 ==="
if diff -u "$RS/probe/oracle_expected.txt" "$RS/probe/rust_actual.txt"; then
  echo "PASS：Rust 迁移版与 C++ 原实现输出完全一致（逐字节）"
else
  echo "FAIL：两边行为有差异，禁止切换调用点"
  exit 1
fi
