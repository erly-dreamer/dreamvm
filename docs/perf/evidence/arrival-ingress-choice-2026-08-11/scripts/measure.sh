#!/usr/bin/env bash
set -euo pipefail

ROOT=${PACKET_ROOT:?set PACKET_ROOT to an external working copy of this prototype}
# Copy this historical prototype packet outside the checkout before running it.
if git -C "$ROOT" rev-parse --show-toplevel >/dev/null 2>&1; then
  echo "copy this packet to a working directory outside any Git checkout" >&2
  exit 1
fi
BIN="$ROOT/artifacts/arrival-bench"
RAW="$ROOT/results/raw"
CPU_P1=${ARRIVAL_BENCH_CPU_P1:-0}
CPU_P2=${ARRIVAL_BENCH_CPU_P2:-0,1}
REPS=${ARRIVAL_BENCH_REPS:-5}
EVENTS='task-clock:u,cycles:u,instructions:u,branches:u,branch-misses:u,cache-misses:u,minor-faults,major-faults'

mkdir -p "$RAW"
test -x "$BIN"
taskset -c "$CPU_P1" true
taskset -c "$CPU_P2" true
effective_affinity() {
  taskset -c "$1" python3 -c \
    'import os; print(",".join(str(cpu) for cpu in sorted(os.sched_getaffinity(0))))'
}
P1_EFFECTIVE=$(effective_affinity "$CPU_P1")
P2_EFFECTIVE=$(effective_affinity "$CPU_P2")
IFS=, read -r P2_LEFT P2_RIGHT P2_EXTRA <<< "$P2_EFFECTIVE"
test -n "$P2_LEFT"
test -n "$P2_RIGHT"
test -z "${P2_EXTRA:-}"
test "$P2_LEFT" != "$P2_RIGHT"
CPU_TOPOLOGY=$(lscpu -p=CPU,CORE,SOCKET,MAXMHZ | \
  awk -F, '$1 !~ /^#/ {print $1 " " $2 " " $3 " " $4}')
P2_LEFT_ROW=$(awk -v cpu="$P2_LEFT" '$1 == cpu {print $2 ":" $3 ":" $4}' <<< "$CPU_TOPOLOGY")
P2_RIGHT_ROW=$(awk -v cpu="$P2_RIGHT" '$1 == cpu {print $2 ":" $3 ":" $4}' <<< "$CPU_TOPOLOGY")
IFS=: read -r P2_LEFT_CORE P2_LEFT_SOCKET P2_LEFT_MAXMHZ <<< "$P2_LEFT_ROW"
IFS=: read -r P2_RIGHT_CORE P2_RIGHT_SOCKET P2_RIGHT_MAXMHZ <<< "$P2_RIGHT_ROW"
P2_LEFT_CLASS="$P2_LEFT_SOCKET:$P2_LEFT_MAXMHZ"
P2_RIGHT_CLASS="$P2_RIGHT_SOCKET:$P2_RIGHT_MAXMHZ"
test -n "$P2_LEFT_CLASS"
test "$P2_LEFT_CLASS" = "$P2_RIGHT_CLASS"
if [[ $P2_LEFT_CORE == "$P2_RIGHT_CORE" ]]; then
  P2_TOPOLOGY_POLICY=smt-siblings
else
  P2_TOPOLOGY_POLICY=distinct-cores-same-socket-class
fi

{
  date --iso-8601=seconds
  uname -a
  lscpu
  taskset -pc $$
  printf 'p1_requested_affinity=%s\np1_effective_affinity=%s\n' \
    "$CPU_P1" "$P1_EFFECTIVE"
  printf 'p2_requested_affinity=%s\np2_effective_affinity=%s\n' \
    "$CPU_P2" "$P2_EFFECTIVE"
  printf 'p2_left_core=%s\np2_right_core=%s\np2_topology_policy=%s\n' \
    "$P2_LEFT_CORE" "$P2_RIGHT_CORE" "$P2_TOPOLOGY_POLICY"
  printf 'p2_socket_maxmhz_class=%s\n' "$P2_LEFT_CLASS"
  perf --version
  getconf PAGESIZE
  rustc -Vv
  cargo -V
  cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_driver 2>/dev/null || true
  cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null || true
} > "$ROOT/results/environment.txt"

run_case() {
  local label=$1
  shift
  local affinity=$CPU_P1
  if [[ $label == *-p2 ]]; then
    affinity=$CPU_P2
  fi
  {
    printf 'taskset -c %q perf stat -x, -r %q -e %q -- %q' \
      "$affinity" "$REPS" "$EVENTS" "$BIN"
    printf ' %q' "$@"
    printf '\n'
  } > "$RAW/$label.command.txt"
  taskset -c "$affinity" perf stat -x, -r "$REPS" \
    -o "$RAW/$label.perf.csv" -e "$EVENTS" -- "$BIN" "$@" \
    > "$RAW/$label.stdout.jsonl"
}

for candidate in a b; do
  for population in 10000 100000; do
    for install in 0 1 10 100; do
      run_case "${candidate}-density-${population}-${install}" \
        "$candidate" density "$population" "$install" 1 0 1
    done

    if [[ $population == 10000 ]]; then
      iterations=1000000
    else
      iterations=2000000
    fi
    run_case "${candidate}-remote-${population}-p1" \
      "$candidate" remote "$population" 100 1 "$iterations" 1
    run_case "${candidate}-remote-${population}-p2" \
      "$candidate" remote-two-producer "$population" 100 2 "$iterations" 1
    run_case "${candidate}-burst64-${population}" \
      "$candidate" burst "$population" 100 1 "$iterations" 64
    run_case "${candidate}-burst1024-${population}" \
      "$candidate" burst "$population" 100 1 "$iterations" 1024
    run_case "${candidate}-first-install-${population}" \
      "$candidate" first-install "$population" 0 1 "$population" 1
  done

  run_case "${candidate}-n1-pristine" \
    "$candidate" n1-pristine 1 0 1 10000000 1
  run_case "${candidate}-n1-first-install" \
    "$candidate" first-install 1 0 1 1 1
  run_case "${candidate}-n1-installed-external" \
    "$candidate" n1-installed-external 1 100 1 1000000 1
  run_case "${candidate}-park-p2" \
    "$candidate" park 10000 100 1 100000 1
  run_case "${candidate}-move-restamp" \
    "$candidate" move-restamp 1 100 1 200000 1
  run_case "${candidate}-close-reuse" \
    "$candidate" close-reuse 1 100 1 100000 1
done
