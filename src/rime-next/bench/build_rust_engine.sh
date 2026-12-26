#!/bin/bash
# build_rust_engine.sh - MSVC-safe release build of the Rust engine DLL.
#
# Borrowed from RustTerm's scripts/build-release.mjs: MSVC lib.exe/link.exe
# create scratch files (lnk{GUID}.tmp) under %TEMP%. A nearly-full system
# drive or an over-eager antivirus turns that into LNK1104. Point TEMP/TMP
# at a project-local directory before invoking cargo.
#
# RustTerm also documents the CARGO_TARGET_DIR trap: do not mix a custom
# target dir with the default one or every build recompiles from scratch.
# We deliberately keep the default target/release path because every probe,
# gate and packaging script refers to it.
set -e
export MSYS_NO_PATHCONV=1

ROOT="<用户目录>/WorkBuddy/2026-11-01-13-50-00"
CRATE="$ROOT/weasel_src/librime-next"
BUILD_TMP="$ROOT/.build-tmp"
CARGO="${CARGO:-<用户目录>/.cargo/bin/cargo.exe}"
PY="<用户目录>/AppData/Local/Programs/Python/Python311/python.exe"

[ -x "$CARGO" ] || { echo "cargo not found: $CARGO"; exit 1; }
mkdir -p "$BUILD_TMP"
WTMP="$(cygpath -w "$BUILD_TMP")"
export TEMP="$WTMP" TMP="$WTMP"
echo "TEMP=TMP=$WTMP"

cd "$CRATE"
"$CARGO" build --release "$@"

DLL="$CRATE/target/release/librime_next.dll"
[ -f "$DLL" ] || { echo "build produced no DLL"; exit 1; }
"$PY" -c "
import hashlib, sys
b = open(sys.argv[1], 'rb').read()
print('release DLL: size=%d md5=%s' % (len(b), hashlib.md5(b).hexdigest()))
" "$DLL"
