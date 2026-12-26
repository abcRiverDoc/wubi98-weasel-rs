#!/bin/bash
# prepack_check.sh - release gate before building an installer.
#
# Borrowed from RustTerm's "Code Checks" section: one command chains several
# independent checks and refuses to continue on the first failure. This project
# shipped five broken packages in a row because the self-check only covered
# the Rust DLL, never the files NSIS actually packs. The gate is therefore
# split into (a) source/packaging consistency, (b) Rust compile check,
# (c) C ABI full-table scan, (d) real-host behaviour probe, (e) assertions,
# (f) real front-end commit paths + candidate numbering regressions.
#
# (f) was added on 2026-11-06 after a package passed (a)-(e) yet the Space key
# dead-looped the engine (100% CPU, global lock held forever) and deleting a
# candidate made the on-screen numbers go 1,3,4. Both were reachable only
# through paths the earlier gate never exercised.
#
# Usage: bash prepack_check.sh [candidate rime.dll]
set -e
export MSYS_NO_PATHCONV=1
HERE="$(cd "$(dirname "$0")" && pwd)"
cd "$HERE"

ROOT="<用户目录>/WorkBuddy/2026-11-01-13-50-00"
OUT="$ROOT/weasel_build/weasel-pb/output"
CRATE="$ROOT/weasel_src/librime-next"
DLL="${1:-$CRATE/target/release/librime_next.dll}"
SHARED="C:/Program Files/Rime/weasel-1.0.0.0/data"
USERD="<用户目录>/AppData/Roaming/Rime"
PY="<用户目录>/AppData/Local/Programs/Python/Python311/python.exe"
CARGO="<用户目录>/.cargo/bin/cargo.exe"
LOG="$HERE/prepack_check.log"
PROBE_OUT="$HERE/prepack_probe.out"
PACK_OUT="$HERE/prepack_packaging.out"
I18N_OUT="$HERE/prepack_i18n.out"
ABI_OUT="$HERE/prepack_abi.out"
COMMIT_OUT="$HERE/prepack_commit.out"
LABEL_OUT="$HERE/prepack_label.out"

: > "$LOG"
say() { echo "$*" | tee -a "$LOG"; }
fail() { say "===== PREPACK GATE FAILED: $* ====="; exit 1; }

[ -f "$DLL" ]             || fail "DLL not found: $DLL"
[ -x ./abi_check.exe ]    || fail "abi_check.exe missing (run build_bench.sh)"
[ -x ./ui_probe.exe ]      || fail "ui_probe.exe missing (run build_ui_probe.sh)"
[ -x ./commit_probe.exe ] || fail "commit_probe.exe missing (run build_commit_probe.sh)"
[ -x ./label_probe.exe ]   || fail "label_probe.exe missing (run build_label_probe.sh)"
[ -x "$PY" ]              || fail "python.exe missing"
[ -x "$CARGO" ]           || fail "cargo.exe missing"

say "Candidate DLL : $DLL"
"$PY" -c "
import hashlib,sys
b=open(sys.argv[1],'rb').read()
print('  size=%d  md5=%s' % (len(b), hashlib.md5(b).hexdigest()))
" "$DLL" | tee -a "$LOG"

say "[1/6] Code Checks: packaging inputs + tray i18n + resource IDs"
"$PY" ./check_packaging.py "$DLL" "$OUT" "$USERD" > "$PACK_OUT" 2>&1 \
  || { cat "$PACK_OUT" >> "$LOG"; cat "$PACK_OUT"; fail "packaging inputs inconsistent"; }
cat "$PACK_OUT" | tee -a "$LOG"
"$PY" ./check_tray_i18n.py > "$I18N_OUT" 2>&1 \
  || { cat "$I18N_OUT" >> "$LOG"; cat "$I18N_OUT"; fail "tray i18n / resource ID mismatch"; }
cat "$I18N_OUT" | tee -a "$LOG"

say "[2/6] Rust compile check: cargo check --release --lib"
( cd "$CRATE" && "$CARGO" check --release --lib ) >> "$LOG" 2>&1 \
  || fail "cargo check --release --lib failed (see $LOG)"
say "      OK"

say "[3/6] ABI full-table scan: 105 slots, zero NULL function pointers"
./abi_check.exe "$DLL" "$SHARED" "$USERD" > "$ABI_OUT" 2>&1 \
  || { cat "$ABI_OUT" >> "$LOG"; fail "abi_check returned non-zero (see $ABI_OUT)"; }
cat "$ABI_OUT" >> "$LOG"
# Only scan the ABI output: cargo check writes thousands of warning lines into
# $LOG and could legitimately contain the word FAIL in an unrelated message.
if grep -q "FAIL" "$ABI_OUT"; then fail "abi_check reported FAIL (see $ABI_OUT)"; fi
say "      OK"

say "[4/6] Real-host probe: schema list, default schema, levers, wubi, F4 switcher"
./ui_probe.exe api "$DLL" "$SHARED" "$USERD" wubi98_ci > "$PROBE_OUT" 2>&1 \
  || fail "ui_probe crashed"
cat "$PROBE_OUT" >> "$LOG"

say "[5/6] Behaviour assertions"
assert() {
  if grep -qF "$2" "$PROBE_OUT"; then
    say "      OK   $1"
  else
    fail "$1 (missing pattern: $2)"
  fi
}
assert "default schema is wubi98_ci / 标准98五笔"   'get_current_schema ret=1 -> "wubi98_ci"'
assert "status reports wubi98_ci"             'get_status ret=1 schema_id=wubi98_ci'
assert "schema list has the 6 user schemas"   'get_schema_list ret=1 size=6'
assert "levers module is available"           'module_name=levers'
assert "levers api table is reachable"         'levers_get_api='
assert "wubi typing produces candidates"      'preedit=wq num_candidates=3'
assert "candidate can be committed"            'commit after selecting cand[0] ='
assert "F4 opens the schema switcher menu"    'num_candidates=7'

say "[6/6] Regression: Space-key commit, all commit paths, candidate numbering"
# Each mode runs in its own process: a hung round holds the DLL's global lock
# forever, so a single process would make later rounds report HANG too.
: > "$COMMIT_OUT"
for m in 0 1 2 3; do
  echo "--- commit_probe mode $m ---" >> "$COMMIT_OUT"
  ./commit_probe.exe "$DLL" "$m" >> "$COMMIT_OUT" 2>&1 \
    || fail "commit_probe mode $m crashed (see $COMMIT_OUT)"
done
cat "$COMMIT_OUT" >> "$LOG"
if grep -qE "HANG|abnormal replay|replay exceeded" "$COMMIT_OUT"; then
  cat "$COMMIT_OUT"
  fail "a commit path hung / synthetic-key replay loop detected"
fi
n_ok=$(grep -c "UP-SCREEN OK" "$COMMIT_OUT" || true)
[ "$n_ok" -eq 4 ] || { cat "$COMMIT_OUT"; fail "expected 4 working commit paths, got $n_ok"; }

./label_probe.exe "$DLL" > "$LABEL_OUT" 2>&1 || fail "label_probe crashed"
cat "$LABEL_OUT" >> "$LOG"
grep -q "select_labels=NON-NULL" "$LABEL_OUT" \
  || fail "select_labels is NULL -> candidate numbers skip after delete/reorder"
grep -q "ACTIVE branch = branch1" "$LABEL_OUT" \
  || fail "frontend would fall back to select_keys[rime_index] numbering"
say "      OK   4/4 commit paths, no replay loop, select_labels present"

say "===== PREPACK GATE PASSED ====="
exit 0
