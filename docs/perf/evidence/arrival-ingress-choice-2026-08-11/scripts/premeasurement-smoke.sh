#!/usr/bin/env bash
set -euo pipefail

ROOT=${PACKET_ROOT:?set PACKET_ROOT to an external working copy of this prototype}
# Copy this historical prototype packet outside the checkout before running it.
if git -C "$ROOT" rev-parse --show-toplevel >/dev/null 2>&1; then
  echo "copy this packet to a working directory outside any Git checkout" >&2
  exit 1
fi
BIN="$ROOT/artifacts/arrival-bench"
CPU_P2=${ARRIVAL_BENCH_CPU_P2:-0,1}

test -x "$BIN"
cmp "$BIN" "$ROOT/target/release/arrival-bench"

effective_affinity() {
  taskset -c "$1" python3 -c \
    'import os; print(",".join(str(cpu) for cpu in sorted(os.sched_getaffinity(0))))'
}

P2_EFFECTIVE=$(effective_affinity "$CPU_P2")
IFS=, read -r P2_LEFT P2_RIGHT P2_EXTRA <<< "$P2_EFFECTIVE"
test -n "$P2_LEFT"
test -n "$P2_RIGHT"
test -z "${P2_EXTRA:-}"
test "$P2_LEFT" != "$P2_RIGHT"

CPU_TOPOLOGY=$(lscpu -p=CPU,CORE,SOCKET,MAXMHZ | \
  awk -F, '$1 !~ /^#/ {print $1 " " $2 " " $3 " " $4}')
P2_LEFT_ROW=$(awk -v cpu="$P2_LEFT" '$1 == cpu {print $2 ":" $3 ":" $4}' \
  <<< "$CPU_TOPOLOGY")
P2_RIGHT_ROW=$(awk -v cpu="$P2_RIGHT" '$1 == cpu {print $2 ":" $3 ":" $4}' \
  <<< "$CPU_TOPOLOGY")
test -n "$P2_LEFT_ROW"
test -n "$P2_RIGHT_ROW"
IFS=: read -r P2_LEFT_CORE P2_LEFT_SOCKET P2_LEFT_MAXMHZ <<< "$P2_LEFT_ROW"
IFS=: read -r P2_RIGHT_CORE P2_RIGHT_SOCKET P2_RIGHT_MAXMHZ <<< "$P2_RIGHT_ROW"
test "$P2_LEFT_SOCKET:$P2_LEFT_MAXMHZ" = \
  "$P2_RIGHT_SOCKET:$P2_RIGHT_MAXMHZ"

printf 'binary_sha256='
sha256sum "$BIN" | awk '{print $1}'
printf 'p2_requested_affinity=%s\n' "$CPU_P2"
printf 'p2_effective_affinity=%s\n' "$P2_EFFECTIVE"
printf 'p2_left_core=%s\np2_right_core=%s\n' \
  "$P2_LEFT_CORE" "$P2_RIGHT_CORE"
printf 'p2_socket_maxmhz_class=%s:%s\n' \
  "$P2_LEFT_SOCKET" "$P2_LEFT_MAXMHZ"

run_and_check() {
  local candidate=$1
  local workload=$2
  local population=$3
  local producers=$4
  local iterations=$5
  local fixed_waits=$6
  local output

  printf 'command=taskset -c %q %q %q %q %q 100 %q %q 1\n' \
    "$CPU_P2" "$BIN" "$candidate" "$workload" "$population" \
    "$producers" "$iterations"
  output=$(taskset -c "$CPU_P2" "$BIN" \
    "$candidate" "$workload" "$population" 100 "$producers" \
    "$iterations" 1)
  printf '%s\n' "$output"
  python3 -c '
import json
import sys

row = json.loads(sys.argv[1])
candidate, workload, iterations, fixed_waits = sys.argv[2:]
iterations = int(iterations)
fixed_waits = int(fixed_waits)
assert row["candidate"] == candidate
assert row["workload"] == workload
assert row["observer_enabled"] is False
assert row["accepted"] == iterations
assert row["observed"] == iterations
assert row["terminal"] == 0
assert row["applied"] == iterations
assert row["fixed_transactions"] == iterations
assert row["fixed_entries"] == iterations
assert row["fixed_blocking_waits"] == fixed_waits
assert row["constructed"] == row["dropped"] == 0
for name in (
    "delivery_attempts", "delivery_rejects", "transactions", "entries",
    "reservation_attempts", "reservation_commits", "reservation_rejects",
    "reservation_drops", "initial_notices", "reposts", "terminal_notices",
):
    assert row[name] == 0, (name, row[name])
' "$output" "$candidate" "$workload" "$iterations" "$fixed_waits"
}

for candidate in a b; do
  run_and_check "$candidate" remote-two-producer 100 2 10000 0
  run_and_check "$candidate" park 100 1 1000 1000
done
