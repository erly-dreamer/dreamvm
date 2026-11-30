#!/usr/bin/env bash
# Focused correctness checks for the maintained application-compiler probes.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

fail() {
  echo "test-perf-compiler-fixtures: $*" >&2
  exit 1
}

# Each probe is bounded; stderr is kept so a failure shows the child's words.
PROBE_TIMEOUT="${PERF_COMPILER_PROBE_TIMEOUT:-300}"
run_probe() {
  (cd "$ROOT" && timeout "$PROBE_TIMEOUT" mise exec -- elixir scripts/perf-elixir-compiler.exs "$1")
}

bash -n "$ROOT/scripts/perf-macro.sh"

zero="$(run_probe 0)"
[[ "$zero" == *"expressions=0"* ]] || fail "zero probe did not report its expression count"
[[ "$zero" == *"module=DreamvmEexCompileProbe.N0"* ]] || fail "zero probe compiled the wrong module"
[[ "$zero" == *"compiled_modules=1"* ]] || fail "zero probe did not compile exactly one module"
[[ "$zero" == *"rendered_bytes=0"* ]] || fail "zero probe did not render an empty result"
[[ "$zero" == *"rendered_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"* ]] ||
  fail "zero probe rendered unexpected content"
[[ "$zero" =~ compiled_us=[0-9]+$ ]] || fail "zero probe did not report an integer compile duration"

three="$(run_probe 3)"
[[ "$three" == *"expressions=3"* ]] || fail "scaled probe did not report its expression count"
[[ "$three" == *"module=DreamvmEexCompileProbe.N3"* ]] || fail "scaled probe compiled the wrong module"
[[ "$three" == *"compiled_modules=1"* ]] || fail "scaled probe did not compile exactly one module"
[[ "$three" == *"rendered_bytes=5"* ]] || fail "scaled probe rendered the wrong byte count"
[[ "$three" == *"rendered_sha256=ad53e8806d17c82d38902738d1d47d96bddaade27513466322efa0f793149dd0"* ]] ||
  fail "scaled probe rendered unexpected content"
[[ "$three" =~ compiled_us=[0-9]+$ ]] || fail "scaled probe did not report an integer compile duration"

if negative="$(run_probe -1 2>&1)"; then
  fail "negative expression count unexpectedly succeeded"
fi
[[ "$negative" == *"EXPRESSION_COUNT must be a non-negative integer"* ]] ||
  fail "negative expression count failed for another reason: $negative"

echo "test-perf-compiler-fixtures: ok"
