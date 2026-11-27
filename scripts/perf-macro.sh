#!/usr/bin/env bash
#
# perf-macro.sh: macro-workload wall-clock sampler.
#
# WHAT THIS IS
#   A sampler (no PASS/FAIL performance bar) for two real-world boundaries
#   outside the micro dispatch-isolating rigs in perf-throughput.sh:
#
#     (a) A fresh-VM Mix boundary over the committed Plug+Bandit fixture.
#         Dependencies are fetched and compiled once with the mise-pinned OTP
#         oracle. Each DREAM and OTP sample then starts a fresh VM and measures
#         either:
#
#           - app rebuild: remove only `_build/dev/lib/plug_bandit`, then run
#             `mix compile --verbose`; or
#           - no-op control: leave the fully built tree intact, then run the
#             same `mix compile --verbose` launcher.
#
#         The rebuild therefore includes Elixir/Mix startup, compiler-module
#         loading, manifest discovery, and the app's own compilation. It is not
#         an app-compiler-only measurement. The no-op control retains all but
#         the final app rebuild and makes that surrounding fresh-VM work
#         visible. Every rebuild must reproduce the oracle-provisioned app
#         artifact manifest; every no-op must leave it unchanged.
#
#     (b) An escript-style bare boot-to-halt proxy. DREAM runs a trivial
#         single-shot MFA and OTP runs `erl -noshell -eval 'halt(0).'`. These
#         are intentionally identified as different subjects, not a
#         subtraction control for the Mix rows.
#
#   DREAM and OTP samples are paired and interleaved. Each subject's no-op
#   immediately follows its rebuild so the control sees that subject's exact
#   output. Odd rounds run DREAM first and even rounds run OTP first. Raw
#   samples are retained in the report alongside min and median summaries.
#
#   A same-VM warm rebuild is deliberately not included yet. It needs a
#   dedicated Mix driver that can re-enable compiler tasks, invalidate the
#   app's manifests, and prove the same output without restarting the VM. A
#   naive second `Mix.Task.run("compile")` is only a task-cache measurement.
#
# USAGE
#   scripts/perf-macro.sh
#   ROUNDS=5 DREAMVM_BIN=/path/to/dreamvm scripts/perf-macro.sh
#
# ENV OVERRIDES
#   ROUNDS        paired rounds per workload (default 3).
#   SCHEDULERS    schedulers and schedulers-online for both VMs (default 1).
#   DREAMVM_BIN path to the release `dreamvm` binary (default: the active
#                 worktree target directory's `release/dreamvm`).
#   FIXTURE_ROOT  path to the plug_bandit fixture (default:
#                 crates/dreamvm-cli/tests/fixtures/plug_bandit).
#
# EXIT STATUS
#   0  every round ran to completion and satisfied its correctness boundary.
#   1  setup failure, command failure, or output/manifest mismatch.
#
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

ROUNDS="${ROUNDS:-3}"
SCHEDULERS="${SCHEDULERS:-1}"
FIXTURE_ROOT="${FIXTURE_ROOT:-$ROOT/crates/dreamvm-cli/tests/fixtures/plug_bandit}"

fail() { echo "perf-macro: $*" >&2; exit 1; }

[[ "$ROUNDS" =~ ^[1-9][0-9]*$ ]] || fail "ROUNDS must be a positive integer, got: $ROUNDS"
[[ "$SCHEDULERS" =~ ^[1-9][0-9]*$ ]] || fail "SCHEDULERS must be a positive integer, got: $SCHEDULERS"

# ---------------------------------------------------------------------------
# Tooling preflight.
# ---------------------------------------------------------------------------
command -v mise >/dev/null 2>&1 || fail "mise not found on PATH (needed for the pinned erl/elixir)"
(cd "$ROOT" && mise exec -- erl -version) >/dev/null 2>&1 || fail "mise erl not runnable; run 'mise install'"

OTP_ROOT="$(cd "$ROOT" && mise where erlang)" || fail "cannot resolve the mise-pinned Erlang installation"
ELIXIR_ROOT="$(cd "$ROOT" && mise where elixir)" || fail "cannot resolve the mise-pinned Elixir installation"
ELIXIR_BIN="$ELIXIR_ROOT/bin"
[ -d "$OTP_ROOT" ] || fail "mise Erlang installation is missing: $OTP_ROOT (run 'mise install')"
[ -x "$ELIXIR_BIN/elixir" ] || fail "mise Elixir installation is missing: $ELIXIR_ROOT (run 'mise install')"

DEFAULT_TARGET_DIR="$(cd "$ROOT" && bash scripts/cargo-target-dir.sh)"
DREAMVM_BIN="${DREAMVM_BIN:-$DEFAULT_TARGET_DIR/release/dreamvm}"
[ -x "$DREAMVM_BIN" ] || fail "DREAM binary not found/executable: $DREAMVM_BIN (set DREAMVM_BIN or run 'cargo build --release -p dreamvm-cli')"

[ -d "$FIXTURE_ROOT" ] || fail "plug_bandit fixture not found: $FIXTURE_ROOT"

FACTORIAL_BEAM="$ROOT/crates/dreamvm-test-support/fixtures/factorial.beam"
[ -f "$FACTORIAL_BEAM" ] || fail "factorial.beam fixture not found: $FACTORIAL_BEAM"

VM_OPTIONS="+fnu +S ${SCHEDULERS}:${SCHEDULERS}"

# ---------------------------------------------------------------------------
# Timing and reporting helpers.
# ---------------------------------------------------------------------------
now_ns() { date +%s%N; }
elapsed_s() { awk -v s="$1" -v e="$2" 'BEGIN { printf "%.3f", (e - s) / 1000000000.0 }'; }

min_median() {
  printf '%s\n' "$@" | sort -n | awk '
    { a[NR] = $1 }
    END {
      n = NR
      min = a[1]
      if (n % 2 == 1) { med = a[(n + 1) / 2] }
      else            { med = (a[n / 2] + a[n / 2 + 1]) / 2 }
      printf "%.3f %.3f", min, med
    }'
}

print_samples() {
  local label="$1"
  shift
  printf '  %-34s' "$label:"
  printf ' %s' "$@"
  printf '\n'
}

RESULT_ELAPSED=""
time_command() {
  local label="$1" log="$2"
  shift 2
  local t0 t1
  t0="$(now_ns)"
  if ! "$@" >"$log" 2>&1; then
    sed 's/^/  | /' "$log" >&2
    fail "$label failed"
  fi
  t1="$(now_ns)"
  RESULT_ELAPSED="$(elapsed_s "$t0" "$t1")"
}

# ---------------------------------------------------------------------------
# Mix launchers. Both receive the same scheduler settings and environment.
# ---------------------------------------------------------------------------
mix_oracle() {
  local dir="$1"
  shift
  (
    cd "$dir"
    PATH="$OTP_ROOT/bin:$ELIXIR_BIN:$PATH" \
      ELIXIR_ERL_OPTIONS="$VM_OPTIONS" HEX_OFFLINE=1 MIX_ENV=dev \
      "$ELIXIR_BIN/elixir" "$ELIXIR_BIN/mix" "$@"
  )
}

mix_dream() {
  local dir="$1"
  shift
  (
    cd "$dir"
    DREAMVM_OTP_ROOT="$OTP_ROOT" DREAMVM_ELIXIR_ROOT="$ELIXIR_ROOT" \
      ELIXIR_ERL_OPTIONS="$VM_OPTIONS" HEX_OFFLINE=1 MIX_ENV=dev \
      "$DREAMVM_BIN" mix "$@"
  )
}

run_mix() {
  local subject="$1"
  shift
  case "$subject" in
    dream) mix_dream "$SCRATCH" "$@" ;;
    oracle) mix_oracle "$SCRATCH" "$@" ;;
    *) fail "unknown Mix subject: $subject" ;;
  esac
}

# ---------------------------------------------------------------------------
# Provision plug_bandit once and establish the output correctness boundary.
# ---------------------------------------------------------------------------
SCRATCH="$(mktemp -d -t perf-macro-plug-bandit.XXXXXX)"
trap 'rm -rf "$SCRATCH"' EXIT

cp -r "$FIXTURE_ROOT/." "$SCRATCH/"
rm -rf "$SCRATCH/_build" "$SCRATCH/deps"
mkdir -p "$SCRATCH/perf-logs"
LOG_DIR="$SCRATCH/perf-logs"

echo "perf-macro: provisioning plug_bandit offline (deps.get + compile, oracle elixir)..." >&2
mix_oracle "$SCRATCH" deps.get >/dev/null 2>&1 || fail "offline 'mix deps.get' failed (seed ~/.hex with network access first)"
mix_oracle "$SCRATCH" compile --verbose >/dev/null 2>&1 || fail "offline 'mix compile' failed"

APP_BUILD_DIR="$SCRATCH/_build/dev/lib/plug_bandit"
APP_EBIN_DIR="$APP_BUILD_DIR/ebin"
[ -d "$APP_EBIN_DIR" ] || fail "expected app ebin dir missing after provisioning: $APP_EBIN_DIR"

APP_SOURCE_COUNT="$(find "$SCRATCH/lib" -type f -name '*.ex' | wc -l | tr -d ' ')"
[ "$APP_SOURCE_COUNT" -gt 0 ] || fail "fixture has no lib/*.ex source files"

write_app_manifest() {
  local output="$1"
  local artifacts=()
  local artifact digest
  [ -d "$APP_EBIN_DIR" ] || fail "app ebin directory is missing: $APP_EBIN_DIR"
  mapfile -d '' -t artifacts < <(find "$APP_EBIN_DIR" -maxdepth 1 -type f -print0 | sort -z)
  [ "${#artifacts[@]}" -gt 0 ] || fail "app ebin directory contains no artifacts: $APP_EBIN_DIR"
  : >"$output"
  for artifact in "${artifacts[@]}"; do
    digest="$(sha256sum "$artifact" | awk '{print $1}')"
    printf '%s  %s\n' "$digest" "$(basename "$artifact")" >>"$output"
  done
}

REFERENCE_MANIFEST="$LOG_DIR/reference-app-manifest.sha256"
REFERENCE_ARTIFACTS="$LOG_DIR/reference-app-artifacts.txt"
write_app_manifest "$REFERENCE_MANIFEST"
awk '{ print $2 }' "$REFERENCE_MANIFEST" >"$REFERENCE_ARTIFACTS"
REFERENCE_MODULES="$(awk '$2 ~ /[.]beam$/ { sub(/[.]beam$/, "", $2); printf "%s%s", separator, $2; separator="," }' "$REFERENCE_MANIFEST")"
[ -n "$REFERENCE_MODULES" ] || fail "reference app manifest contains no BEAM modules"

assert_reference_artifacts() {
  local label="$1" actual="$2"
  local actual_artifacts="$actual.artifacts"
  awk '{ print $2 }' "$actual" >"$actual_artifacts"
  if ! cmp -s "$REFERENCE_ARTIFACTS" "$actual_artifacts"; then
    echo "perf-macro: reference artifact set:" >&2
    sed 's/^/  | /' "$REFERENCE_ARTIFACTS" >&2
    echo "perf-macro: $label artifact set:" >&2
    sed 's/^/  | /' "$actual_artifacts" >&2
    fail "$label produced a different app artifact set"
  fi
}

assert_rebuild_log() {
  local label="$1" log="$2"
  local expected="Compiling $APP_SOURCE_COUNT files (.ex)"
  if ! grep -Fq "$expected" "$log"; then
    sed 's/^/  | /' "$log" >&2
    fail "$label did not report the expected '$expected' work"
  fi
}

assert_noop_log() {
  local label="$1" log="$2"
  if grep -Eq '^Compiling [1-9][0-9]* files? \(' "$log"; then
    sed 's/^/  | /' "$log" >&2
    fail "$label unexpectedly compiled source files"
  fi
}

DREAM_REBUILD_SAMPLES=()
ORACLE_REBUILD_SAMPLES=()
DREAM_NOOP_SAMPLES=()
ORACLE_NOOP_SAMPLES=()
DREAM_BOOT_SAMPLES=()
ORACLE_BOOT_SAMPLES=()
LAST_DREAM_MANIFEST=""
LAST_ORACLE_MANIFEST=""

append_sample() {
  local workload="$1" subject="$2" sample="$3"
  case "$workload:$subject" in
    rebuild:dream) DREAM_REBUILD_SAMPLES+=("$sample") ;;
    rebuild:oracle) ORACLE_REBUILD_SAMPLES+=("$sample") ;;
    noop:dream) DREAM_NOOP_SAMPLES+=("$sample") ;;
    noop:oracle) ORACLE_NOOP_SAMPLES+=("$sample") ;;
    boot:dream) DREAM_BOOT_SAMPLES+=("$sample") ;;
    boot:oracle) ORACLE_BOOT_SAMPLES+=("$sample") ;;
    *) fail "unknown sample bucket: $workload:$subject" ;;
  esac
}

run_rebuild_sample() {
  local subject="$1" round="$2"
  local label="$subject fresh-VM app rebuild round $round"
  local log="$LOG_DIR/rebuild-$subject-$round.log"
  local manifest="$LOG_DIR/rebuild-$subject-$round.sha256"
  rm -rf "$APP_BUILD_DIR"
  time_command "$label" "$log" run_mix "$subject" compile --verbose
  assert_rebuild_log "$label" "$log"
  write_app_manifest "$manifest"
  assert_reference_artifacts "$label" "$manifest"
  case "$subject" in
    dream) LAST_DREAM_MANIFEST="$manifest" ;;
    oracle) LAST_ORACLE_MANIFEST="$manifest" ;;
  esac
  append_sample rebuild "$subject" "$RESULT_ELAPSED"
}

run_noop_sample() {
  local subject="$1" round="$2"
  local label="$subject fresh-VM no-op control round $round"
  local before="$LOG_DIR/noop-$subject-$round-before.sha256"
  local after="$LOG_DIR/noop-$subject-$round-after.sha256"
  local log="$LOG_DIR/noop-$subject-$round.log"
  write_app_manifest "$before"
  assert_reference_artifacts "$label precondition" "$before"
  time_command "$label" "$log" run_mix "$subject" compile --verbose
  assert_noop_log "$label" "$log"
  write_app_manifest "$after"
  assert_reference_artifacts "$label" "$after"
  cmp -s "$before" "$after" || fail "$label changed the app artifact manifest"
  append_sample noop "$subject" "$RESULT_ELAPSED"
}

run_boot_sample() {
  local subject="$1" round="$2"
  local label="$subject boot proxy round $round"
  local log="$LOG_DIR/boot-$subject-$round.log"
  case "$subject" in
    dream)
      time_command "$label" "$log" env ERL_FLAGS="+S ${SCHEDULERS}:${SCHEDULERS}" \
        "$DREAMVM_BIN" run "$FACTORIAL_BEAM" 'factorial:fact/1' 0
      ;;
    oracle)
      time_command "$label" "$log" env ERL_FLAGS="+S ${SCHEDULERS}:${SCHEDULERS}" \
        "$OTP_ROOT/bin/erl" -noshell -eval 'halt(0).'
      ;;
    *) fail "unknown boot subject: $subject" ;;
  esac
  append_sample boot "$subject" "$RESULT_ELAPSED"
}

run_interleaved_mix_rounds() {
  local round first second
  for ((round = 1; round <= ROUNDS; round++)); do
    if ((round % 2 == 1)); then
      first=dream
      second=oracle
    else
      first=oracle
      second=dream
    fi
    run_rebuild_sample "$first" "$round"
    run_noop_sample "$first" "$round"
    run_rebuild_sample "$second" "$round"
    run_noop_sample "$second" "$round"
  done
}

run_interleaved_boot_rounds() {
  local round first second
  for ((round = 1; round <= ROUNDS; round++)); do
    if ((round % 2 == 1)); then
      first=dream
      second=oracle
    else
      first=oracle
      second=dream
    fi
    run_boot_sample "$first" "$round"
    run_boot_sample "$second" "$round"
  done
}

echo "perf-macro: timing interleaved fresh-VM rebuild + no-op pairs ($ROUNDS paired rounds)..." >&2
run_interleaved_mix_rounds

echo "perf-macro: timing interleaved boot proxy ($ROUNDS paired rounds)..." >&2
run_interleaved_boot_rounds

read -r DREAM_REBUILD_MIN DREAM_REBUILD_MED <<<"$(min_median "${DREAM_REBUILD_SAMPLES[@]}")"
read -r ORACLE_REBUILD_MIN ORACLE_REBUILD_MED <<<"$(min_median "${ORACLE_REBUILD_SAMPLES[@]}")"
read -r DREAM_NOOP_MIN DREAM_NOOP_MED <<<"$(min_median "${DREAM_NOOP_SAMPLES[@]}")"
read -r ORACLE_NOOP_MIN ORACLE_NOOP_MED <<<"$(min_median "${ORACLE_NOOP_SAMPLES[@]}")"
read -r DREAM_BOOT_MIN DREAM_BOOT_MED <<<"$(min_median "${DREAM_BOOT_SAMPLES[@]}")"
read -r ORACLE_BOOT_MIN ORACLE_BOOT_MED <<<"$(min_median "${ORACLE_BOOT_SAMPLES[@]}")"

# ---------------------------------------------------------------------------
# Report.
# ---------------------------------------------------------------------------
echo
echo "perf-macro: macro-workload wall-clock sampler (no PASS/FAIL performance bar)"
echo "  DREAM bin  : $DREAMVM_BIN"
echo "  OTP root   : $OTP_ROOT"
echo "  Elixir root: $ELIXIR_ROOT"
echo "  fixture    : $FIXTURE_ROOT"
echo "  schedulers : $SCHEDULERS:$SCHEDULERS for DREAM and OTP"
echo "  rounds     : $ROUNDS paired and interleaved (min + median reported)"
echo
printf '%-30s | %8s | %8s | %8s | %8s\n' "workload" "D-min s" "D-med s" "C-min s" "C-med s"
printf '%-30s-+-%8s-+-%8s-+-%8s-+-%8s\n' "------------------------------" "--------" "--------" "--------" "--------"
printf '%-30s | %8s | %8s | %8s | %8s\n' "fresh-VM app rebuild" "$DREAM_REBUILD_MIN" "$DREAM_REBUILD_MED" "$ORACLE_REBUILD_MIN" "$ORACLE_REBUILD_MED"
printf '%-30s | %8s | %8s | %8s | %8s\n' "fresh-VM no-op control" "$DREAM_NOOP_MIN" "$DREAM_NOOP_MED" "$ORACLE_NOOP_MIN" "$ORACLE_NOOP_MED"
printf '%-30s | %8s | %8s | %8s | %8s\n' "boot proxy (different subjects)" "$DREAM_BOOT_MIN" "$DREAM_BOOT_MED" "$ORACLE_BOOT_MIN" "$ORACLE_BOOT_MED"
echo
echo "  raw samples (seconds, subject-local round order):"
print_samples "fresh-VM app rebuild DREAM" "${DREAM_REBUILD_SAMPLES[@]}"
print_samples "fresh-VM app rebuild OTP" "${ORACLE_REBUILD_SAMPLES[@]}"
print_samples "fresh-VM no-op control DREAM" "${DREAM_NOOP_SAMPLES[@]}"
print_samples "fresh-VM no-op control OTP" "${ORACLE_NOOP_SAMPLES[@]}"
print_samples "boot proxy DREAM" "${DREAM_BOOT_SAMPLES[@]}"
print_samples "boot proxy OTP" "${ORACLE_BOOT_SAMPLES[@]}"
echo
echo "  rebuild correctness proof:"
echo "    source files compiled each round: $APP_SOURCE_COUNT"
echo "    exact generated modules: $REFERENCE_MODULES"
echo "    oracle-provisioned reference manifest:"
sed 's/^/      /' "$REFERENCE_MANIFEST"
echo "    final DREAM rebuild manifest:"
sed 's/^/      /' "$LAST_DREAM_MANIFEST"
echo "    final OTP rebuild manifest:"
sed 's/^/      /' "$LAST_ORACLE_MANIFEST"
echo "    every rebuild produced the exact reference artifact set."
echo "    every no-op compiled zero source files and left its immediately preceding"
echo "      rebuild manifest byte-for-byte unchanged."
echo
echo "  fresh-VM app rebuild includes Elixir/Mix startup, module loading, manifest"
echo "    discovery, and app compilation. The no-op row retains the same launcher"
echo "    and built tree but does not compile app source. Neither row is a same-VM"
echo "    warm compiler measurement."
echo "  boot proxy compares different subjects and is not subtracted from Mix."
echo
echo "perf-macro: done (sampler and correctness boundary only)."
