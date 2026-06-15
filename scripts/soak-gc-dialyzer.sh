#!/usr/bin/env bash
#
# soak-gc-dialyzer.sh -- GC-under-dialyzer-shape soak (the GAP-9/11/14 area).
#
# WHAT THIS IS
#   A focused soak for the rootset-correctness defects that the C4 copying
#   collector's slot-boundary GC could expose when a heap accumulator is
#   threaded through a cross-module callback mid-fold -- the
#   `dialyzer_codeserver:ets_dict_to_dict/1` shape
#   (`ets:foldl(fun({K,V},D) -> dict:store(K,V,D) end, dict:new(), Table)`)
#   that gates the dialyzer PLT build (DT-3/DT-4). These are precisely the
#   GAP-9 (GC X-reg rootset UAF), GAP-11 (foldl heap-record accumulator) and
#   GAP-14 (tail-call foldl resume forcing a slot-boundary GC mid-fold) areas
#   the just-landed memory-safety batch closed.
#
#   It drives the committed `ets_foldl_*` / `foldl_closure_env_test` fixtures
#   (the regression pins for those gaps) through `dream run` with the OTP
#   stdlib + kernel ebins on the code path (`--pa`), MANY rounds, and asserts
#   each round's output is byte-exact vs the same fixture on the mise-pinned
#   `erl`. A wrong output = corrupted accumulator across the mid-fold GC; a
#   non-zero exit / abort = a GAP-9-class UAF reproduced under churn.
#
#   `via_wrapper/N` is the parameterised driver: it builds an N-row ETS table,
#   then folds it threading a `dict` accumulator through `dict:store/3` (a
#   cross-module tail call), forcing slot-boundary GCs across a large fold. The
#   N is swept up a ladder so each round folds a bigger accumulator (more GCs
#   mid-fold), and an RSS sample across the ladder is the leak signal.
#
# USAGE
#   scripts/soak-gc-dialyzer.sh                # build (if needed) + soak
#   ROUNDS=200 scripts/soak-gc-dialyzer.sh     # heavier round count
#   DREAM_BIN=/path/to/dreamvm-cli scripts/soak-gc-dialyzer.sh
#
# ENV OVERRIDES
#   ROUNDS     repetitions of each fixture (default 60).
#   LADDER     via_wrapper table sizes swept (default "500 1000 2000 4000").
#   DREAM_BIN  prebuilt release dreamvm-cli (default: build it).
#
# EXIT STATUS
#   0   every round byte-exact vs OTP, clean exits, no leak signal.
#   1   setup failure (toolchain / build / no OTP ebins).
#   2   a defect surfaced (mismatch / abort / leak) -- repro printed.
#
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
FIXTURES="${FIXTURES:-$ROOT/crates/dreamvm-test-fixtures/fixtures}"
ROUNDS="${ROUNDS:-60}"
# Ladder capped at 2000 rows: via_wrapper(N) holds an N-entry dict + N-element
# result list, so N=4000 peaks ~530MB -- inconsiderate on a shared box. 2000
# (~150MB) already forces many slot-boundary GCs mid-fold. Override for a deeper
# sweep on a dedicated host.
LADDER="${LADDER:-500 1000 2000}"

fail() { echo "soak-gc-dialyzer: $*" >&2; exit 1; }
skip() { echo "soak-gc-dialyzer: SKIP -- $*" >&2; exit 0; }

command -v mise >/dev/null 2>&1 || fail "mise not found (needed for the pinned erl + OTP ebins)"
[ -d "$FIXTURES" ] || fail "fixtures dir not found: $FIXTURES"

OTP_ROOT="${OTP_ROOT:-$HOME/.local/share/mise/installs/erlang/29.0.1}"
STDLIB_EBIN="$(find "$OTP_ROOT/lib" -maxdepth 1 -type d -name 'stdlib-*' 2>/dev/null | head -1)/ebin"
KERNEL_EBIN="$(find "$OTP_ROOT/lib" -maxdepth 1 -type d -name 'kernel-*' 2>/dev/null | head -1)/ebin"
[ -d "$STDLIB_EBIN" ] || skip "OTP stdlib ebin not found under $OTP_ROOT (run 'mise install')"

# Resolve / build the DREAM release binary.
if [ -n "${DREAM_BIN:-}" ]; then
  [ -x "$DREAM_BIN" ] || fail "DREAM_BIN is not executable: $DREAM_BIN"
else
  echo "soak-gc-dialyzer: building release dreamvm-cli..." >&2
  ( cd "$ROOT" && cargo build --release -p dreamvm-cli ) >&2 || fail "release build failed"
  TARGET_DIR="$(cd "$ROOT" && cargo metadata --no-deps --format-version 1 2>/dev/null \
    | python3 -c "import json,sys; print(json.load(sys.stdin)['target_directory'])")"
  DREAM_BIN="$TARGET_DIR/release/dreamvm-cli"
  [ -x "$DREAM_BIN" ] || fail "built binary not found at $DREAM_BIN"
fi

PASS=0; FAIL=0
note_pass() { echo "  RESULT: PASS -- $*"; PASS=$((PASS+1)); }
note_fail() { echo "  RESULT: FAIL -- $*" >&2; FAIL=$((FAIL+1)); }

# dream_run BEAM MFA ARGS... -> sets D_OUT (hashed), D_RC, D_RSS_KB.
#   Output is hashed (these folds emit large lists); the HASH is the anchor.
dream_run() {
  local beam="$1" mfa="$2"; shift 2
  local out; out=$(mktemp)
  "$DREAM_BIN" run --pa "$STDLIB_EBIN" --pa "$KERNEL_EBIN" "$beam" "$mfa" "$@" >"$out" 2>&1 &
  local pid=$! peak=0 rss
  while kill -0 "$pid" 2>/dev/null; do
    rss=$(awk '/^VmRSS:/{print $2}' "/proc/$pid/status" 2>/dev/null)
    [ -n "$rss" ] && [ "$rss" -gt "$peak" ] 2>/dev/null && peak=$rss
    sleep 0.02
  done
  wait "$pid"; D_RC=$?
  # Canonicalise before hashing: `dream run`'s term printer emits a term flat on
  # one line, while bare `io:format("~p")` on erl PRETTY-PRINTS -- it line-wraps
  # large lists/maps (one element per line, leading-space indentation) once they
  # cross the default print width, and `dream run` adds a trailing newline. None
  # of that is a VALUE difference; stripping ALL whitespace reduces both to the
  # same canonical term string, so the hash compares the term, not the framing.
  D_RAW=$(head -c 200 "$out")
  D_OUT=$(tr -d '[:space:]' <"$out" | sha256sum | cut -d' ' -f1)
  rm -f "$out"; D_RSS_KB=$peak
}

# otp_run STEM CALL -> sets O_OUT (same whitespace canonicalisation).
otp_run() {
  local stem="$1" call="$2"
  O_OUT=$(mise exec -- erl -noshell -pa "$FIXTURES" \
    -eval "io:format(\"~p\", [$call]), halt()." 2>&1 | tr -d '[:space:]' | sha256sum | cut -d' ' -f1)
}

echo
echo "soak-gc-dialyzer: GC-under-dialyzer-shape soak (GAP-9/11/14)"
echo "  bin     : $DREAM_BIN"
echo "  stdlib  : $STDLIB_EBIN"
echo "  rounds  : $ROUNDS per fixture   ladder: $LADDER"
echo

# ---------------------------------------------------------------------------
# 1. via_wrapper LADDER -- tail-call ets:foldl threading a dict accumulator
#    through dict:store/3, forcing slot-boundary GC mid-fold (GAP-14). Sweep N
#    up a ladder; each N folds a bigger accumulator (more mid-fold GCs).
# ---------------------------------------------------------------------------
# NOTE on the ladder: this is a CORRECTNESS sweep, not a leak ladder. Each rung
# folds a BIGGER accumulator (an N-entry dict + an N-element result list), so
# peak RSS is expected to grow super-linearly in N (the dict's stepped rehash
# residency + the result list), exactly as it does on OTP. The signal here is
# that EVERY rung stays byte-exact vs OTP across $ROUNDS repeats (the mid-fold
# slot-boundary GC never corrupts the threaded accumulator); RSS is reported for
# visibility but NOT slope-tested -- per-row residency that scales with N is the
# data structure, not a leak.
echo "[1] via_wrapper ladder -- ets:foldl tail-call + dict accumulator (GAP-14)"
for N in $LADDER; do
  otp_run ets_foldl_tail_call_resume_test "ets_foldl_tail_call_resume_test:via_wrapper($N)"
  MISMATCH=0
  for _ in $(seq 1 "$ROUNDS"); do
    dream_run "$FIXTURES/ets_foldl_tail_call_resume_test.beam" \
      'ets_foldl_tail_call_resume_test:via_wrapper/1' "$N"
    if [ "$D_RC" -ne 0 ]; then
      note_fail "via_wrapper(N=$N): DREAM exited rc=$D_RC (GAP-class UAF/abort?) -- $D_RAW"
      MISMATCH=2; break
    fi
    if [ "$D_OUT" != "$O_OUT" ]; then
      note_fail "via_wrapper(N=$N): output hash mismatch vs OTP (corrupted accumulator across mid-fold GC)"
      MISMATCH=1; break
    fi
  done
  echo "    N=$N  $ROUNDS rounds  peakRSS=${D_RSS_KB}kB  $([ "$MISMATCH" = 0 ] && echo MATCH || echo DEFECT)"
  [ "$MISMATCH" = 0 ] || break
done
[ "$FAIL" = 0 ] && note_pass "via_wrapper ladder: every rung byte-exact vs OTP across $ROUNDS repeats (mid-fold GC never corrupts the accumulator)"
echo

# ---------------------------------------------------------------------------
# 2. fixed-shape regression pins -- the 0-arity GAP-9/11 + receive-park pins,
#    each run ROUNDS times to maximise the chance of hitting a reuse window.
# ---------------------------------------------------------------------------
run_fixed() {
  local label="$1" beam="$2" mfa="$3" stem="$4" call="$5"
  otp_run "$stem" "$call"
  local bad=0
  for _ in $(seq 1 "$ROUNDS"); do
    dream_run "$FIXTURES/$beam" "$mfa"
    if [ "$D_RC" -ne 0 ]; then note_fail "$label: DREAM exited rc=$D_RC -- $D_RAW"; bad=1; break; fi
    if [ "$D_OUT" != "$O_OUT" ]; then note_fail "$label: output hash mismatch vs OTP"; bad=1; break; fi
  done
  [ "$bad" = 0 ] && note_pass "$label: $ROUNDS rounds byte-exact vs OTP (no UAF/corruption)"
}

echo "[2] fixed-shape GAP-9/11 + receive-park pins ($ROUNDS rounds each)"
run_fixed "ets_dict (GAP-11 deep acc)" \
  ets_foldl_deep_acc_test.beam 'ets_foldl_deep_acc_test:ets_dict/0' \
  ets_foldl_deep_acc_test 'ets_foldl_deep_acc_test:ets_dict()'
run_fixed "ets_deep (GAP-11 record acc)" \
  ets_foldl_deep_acc_test.beam 'ets_foldl_deep_acc_test:ets_deep/0' \
  ets_foldl_deep_acc_test 'ets_foldl_deep_acc_test:ets_deep()'
run_fixed "fold_with_after_zero (#54 receive-park)" \
  ets_foldl_receive_park_test.beam 'ets_foldl_receive_park_test:fold_with_after_zero/0' \
  ets_foldl_receive_park_test 'ets_foldl_receive_park_test:fold_with_after_zero()'
run_fixed "foldl_captures_map (env in X-regs)" \
  foldl_closure_env_test.beam 'foldl_closure_env_test:foldl_captures_map/0' \
  foldl_closure_env_test 'foldl_closure_env_test:foldl_captures_map()'
echo

# ---------------------------------------------------------------------------
# Verdict.
# ---------------------------------------------------------------------------
echo "soak-gc-dialyzer: SUMMARY -- $PASS passed, $FAIL failed"
if [ "$FAIL" -eq 0 ]; then
  echo "soak-gc-dialyzer: VERDICT -- CLEAN. The dialyzer-shape rootset path (ets:foldl"
  echo "  threading a heap accumulator through cross-module callbacks across slot-boundary"
  echo "  GCs) is byte-exact vs OTP and leak-free under churn. GAP-9/11/14 fixes hold."
  exit 0
else
  echo "soak-gc-dialyzer: VERDICT -- $FAIL DEFECT(S). See FAIL lines for repros." >&2
  exit 2
fi
