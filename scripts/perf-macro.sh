#!/usr/bin/env bash
#
# perf-macro.sh -- macro-workload wall-clock SAMPLER (mix compile, cold boot).
#
# WHAT THIS IS
#   A sampler (no PASS/FAIL, no bar) for two real-world macro workloads
#   outside the micro dispatch-isolating rigs in perf-throughput.sh:
#     (a) `dream mix compile` of the committed Plug+Bandit fixture
#         (crates/dreamvm-cli/tests/fixtures/plug_bandit), timed for the APP
#         ONLY. Deps are fetched + compiled ONCE offline (HEX_OFFLINE=1) with
#         the mise-pinned oracle `elixir`/`mix` -- the same recipe
#         `dream_plug_bandit_diff.rs` uses -- seeding `deps/` +
#         `_build/dev/lib/<dep>` so every timed round measures ONLY the app's
#         own `lib/*.ex` -> `.beam` recompile: before each round,
#         `_build/dev/lib/plug_bandit` is removed and `mix compile` re-run.
#     (b) escript-style bare boot-to-halt -- a trivial `dreamvm run` call
#         (the same single-shot MFA probe perf-throughput.sh's DREAM
#         start-up floor uses) alongside mise-pinned `erl -noshell halt(0).`
#         as a cold-start proxy on the OTP side.
#
# USAGE
#   scripts/perf-macro.sh
#   ROUNDS=5 DREAM_CLI_BIN=/path/to/dreamvm scripts/perf-macro.sh
#
# ENV OVERRIDES
#   ROUNDS        timed rounds per workload (default 3; min + median reported).
#   DREAM_CLI_BIN path to the release `dreamvm` binary (default:
#                 $ROOT/target/release/dreamvm).
#   FIXTURE_ROOT  path to the plug_bandit fixture (default:
#                 crates/dreamvm-cli/tests/fixtures/plug_bandit).
#
# EXIT STATUS
#   0  every round ran to completion (timings are reported, not judged).
#   1  setup failure, or a round's command exited non-zero.
#
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

ROUNDS="${ROUNDS:-3}"
FIXTURE_ROOT="${FIXTURE_ROOT:-$ROOT/crates/dreamvm-cli/tests/fixtures/plug_bandit}"

fail() { echo "perf-macro: $*" >&2; exit 1; }

# ---------------------------------------------------------------------------
# Tooling preflight.
# ---------------------------------------------------------------------------
command -v mise >/dev/null 2>&1 || fail "mise not found on PATH (needed for the pinned erl/elixir)"
mise exec -- erl -version >/dev/null 2>&1 || fail "mise erl not runnable; run 'mise install'"

OTP_ROOT="$HOME/.local/share/mise/installs/erlang/29.0.1"
ELIXIR_ROOT="$HOME/.local/share/mise/installs/elixir/1.20.0-rc.6-otp-29"
ELIXIR_BIN="$ELIXIR_ROOT/bin"
[ -d "$OTP_ROOT" ] || fail "mise OTP 29.0.1 not installed: $OTP_ROOT (run 'mise install')"
[ -x "$ELIXIR_BIN/elixir" ] || fail "mise Elixir 1.20.0-rc.6-otp-29 not installed: $ELIXIR_BIN (run 'mise install')"

DREAM_BIN="${DREAM_CLI_BIN:-$ROOT/target/release/dreamvm}"
[ -x "$DREAM_BIN" ] || fail "DREAM binary not found/executable: $DREAM_BIN (set DREAM_CLI_BIN or run 'cargo build --release -p dreamvm-cli')"

[ -d "$FIXTURE_ROOT" ] || fail "plug_bandit fixture not found: $FIXTURE_ROOT"

FACTORIAL_BEAM="$ROOT/crates/dreamvm-test-fixtures/fixtures/factorial.beam"
[ -f "$FACTORIAL_BEAM" ] || fail "factorial.beam fixture not found: $FACTORIAL_BEAM"

# ---------------------------------------------------------------------------
# Timing core (mirrors perf-throughput.sh's median_ns, but min+median over
# ROUNDS wall-clock seconds -- a sampler needs fewer, cheaper reps).
# ---------------------------------------------------------------------------
now_ns() { date +%s%N; }
elapsed_s() { awk -v s="$1" -v e="$2" 'BEGIN { printf "%.3f", (e - s) / 1000000000.0 }'; }

# min_median SAMPLE... -> echoes "min median" (both %.3f seconds).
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

# ---------------------------------------------------------------------------
# mix runners. Called directly (never inside a `$(...)` subshell) so `fail`'s
# `exit` propagates to the top level under `set -e`.
# ---------------------------------------------------------------------------
mix_oracle() {
  local dir="$1"; shift
  ( cd "$dir" && PATH="$OTP_ROOT/bin:$ELIXIR_BIN:$PATH" \
      ELIXIR_ERL_OPTIONS="+fnu" HEX_OFFLINE=1 MIX_ENV=dev \
      "$ELIXIR_BIN/elixir" "$ELIXIR_BIN/mix" "$@" )
}

mix_dream() {
  local dir="$1"; shift
  ( cd "$dir" && DREAM_OTP_ROOT="$OTP_ROOT" DREAM_ELIXIR_ROOT="$ELIXIR_ROOT" \
      ELIXIR_ERL_OPTIONS="+fnu" HEX_OFFLINE=1 MIX_ENV=dev \
      "$DREAM_BIN" mix "$@" )
}

# ---------------------------------------------------------------------------
# 1. Provision plug_bandit offline (once) with the oracle toolchain, then time
#    an app-only recompile on both DREAM and the oracle.
# ---------------------------------------------------------------------------
SCRATCH="$(mktemp -d -t perf-macro-plug-bandit.XXXXXX)"
trap 'rm -rf "$SCRATCH"' EXIT

cp -r "$FIXTURE_ROOT/." "$SCRATCH/"
rm -rf "$SCRATCH/_build" "$SCRATCH/deps"

echo "perf-macro: provisioning plug_bandit offline (deps.get + compile, oracle elixir)..." >&2
mix_oracle "$SCRATCH" deps.get >/dev/null 2>&1 || fail "offline 'mix deps.get' failed (seed ~/.hex with network access first)"
mix_oracle "$SCRATCH" compile  >/dev/null 2>&1 || fail "offline 'mix compile' failed"

APP_BUILD_DIR="$SCRATCH/_build/dev/lib/plug_bandit"
[ -d "$APP_BUILD_DIR" ] || fail "expected app build dir missing after provisioning: $APP_BUILD_DIR"

# timed_rounds LABEL PRE_HOOK CMD... -> sets RESULT_MIN / RESULT_MED.
# PRE_HOOK runs before each timed round (':' for no-op); CMD... is timed.
timed_rounds() {
  local label="$1" pre="$2"; shift 2
  local samples=() i t0 t1
  for (( i = 0; i < ROUNDS; i++ )); do
    "$pre"
    t0="$(now_ns)"
    "$@" >/dev/null 2>&1 || fail "$label round $((i + 1)) failed"
    t1="$(now_ns)"
    samples+=( "$(elapsed_s "$t0" "$t1")" )
  done
  read -r RESULT_MIN RESULT_MED <<< "$(min_median "${samples[@]}")"
}
clean_app_build() { rm -rf "$APP_BUILD_DIR"; }

echo "perf-macro: timing dream mix compile ($ROUNDS rounds)..." >&2
timed_rounds "dream mix compile" clean_app_build mix_dream "$SCRATCH" compile
DREAM_MIX_MIN="$RESULT_MIN"; DREAM_MIX_MED="$RESULT_MED"

echo "perf-macro: timing oracle mix compile ($ROUNDS rounds)..." >&2
timed_rounds "oracle mix compile" clean_app_build mix_oracle "$SCRATCH" compile
ORACLE_MIX_MIN="$RESULT_MIN"; ORACLE_MIX_MED="$RESULT_MED"

# ---------------------------------------------------------------------------
# 2. escript-style bare boot-to-halt, both VMs.
# ---------------------------------------------------------------------------
echo "perf-macro: timing boot-to-halt ($ROUNDS rounds)..." >&2
timed_rounds "dream boot-to-halt" : "$DREAM_BIN" run "$FACTORIAL_BEAM" 'factorial:fact/1' 0
DREAM_BOOT_MIN="$RESULT_MIN"; DREAM_BOOT_MED="$RESULT_MED"

timed_rounds "erl boot-to-halt" : mise exec -- erl -noshell -eval 'halt(0).'
ERL_BOOT_MIN="$RESULT_MIN"; ERL_BOOT_MED="$RESULT_MED"

# ---------------------------------------------------------------------------
# 3. Report.
# ---------------------------------------------------------------------------
echo
echo "perf-macro: macro-workload wall-clock sampler (SAMPLER -- no PASS/FAIL)"
echo "  DREAM bin  : $DREAM_BIN"
echo "  elixir/erl : mise OTP 29.0.1 / Elixir 1.20.0-rc.6-otp-29"
echo "  fixture    : $FIXTURE_ROOT"
echo "  rounds     : $ROUNDS timed (min + median reported)"
echo
printf '%-24s | %8s | %8s | %8s | %8s\n' "workload" "D-min s" "D-med s" "C-min s" "C-med s"
printf '%-24s-+-%8s-+-%8s-+-%8s-+-%8s\n' "------------------------" "--------" "--------" "--------" "--------"
printf '%-24s | %8s | %8s | %8s | %8s\n' "mix compile (app only)" "$DREAM_MIX_MIN" "$DREAM_MIX_MED" "$ORACLE_MIX_MIN" "$ORACLE_MIX_MED"
printf '%-24s | %8s | %8s | %8s | %8s\n' "boot-to-halt" "$DREAM_BOOT_MIN" "$DREAM_BOOT_MED" "$ERL_BOOT_MIN" "$ERL_BOOT_MED"
echo
echo "  mix compile: deps provisioned offline once; each round recompiles ONLY"
echo "    the app's own lib/*.ex from a clean app _build dir (deps stay warm)."
echo "  boot-to-halt: DREAM runs a trivial single-shot MFA (factorial:fact/1 0);"
echo "    erl runs -noshell halt(0). Not the same MFA -- a cold-start PROXY,"
echo "    not a throughput comparison."
echo
echo "perf-macro: done (sampler only -- no PASS/FAIL verdict)."
