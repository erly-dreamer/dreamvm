#!/usr/bin/env bash
# lane-nr: interleaved A/B perf stat instructions:u, min of N reps.
# A = baseline binary, B = new binary. Prints min for each + delta.
set -u
A=${A:-$HOME/dream-slot-1-disk/dreamvm-baseline}
B=${B:-$HOME/dream-slot-1-disk/release/dreamvm}
REPS=${REPS:-5}
D=crates/dreamvm-test-fixtures/fixtures

run_ins() { # $1=binary, rest=args to `run`
  local bin=$1; shift
  # CSV mode; hybrid CPUs emit one instructions row per PMU
  # (cpu_core/cpu_atom) -- sum the numeric rows, skip "<not counted>".
  perf stat -x, -e instructions:u -- "$bin" run "$@" >/dev/null 2>/tmp/lane-nr-perf.txt
  awk -F, '$3 ~ /instructions/ && $1 ~ /^[0-9]/ { s += $1 } END { if (s > 0) printf "%.0f\n", s }' /tmp/lane-nr-perf.txt
}

row() { # $1=label, rest=run args
  local label=$1; shift
  local amin="" bmin="" a b
  for _ in $(seq 1 "$REPS"); do
    a=$(run_ins "$A" "$@"); b=$(run_ins "$B" "$@")
    [ -n "$a" ] && { [ -z "$amin" ] || [ "$a" -lt "$amin" ]; } && amin=$a
    [ -n "$b" ] && { [ -z "$bmin" ] || [ "$b" -lt "$bmin" ]; } && bmin=$b
  done
  if [ -n "$amin" ] && [ -n "$bmin" ] && [ "$amin" -gt 0 ]; then
    local delta
    delta=$(awk -v a="$amin" -v b="$bmin" 'BEGIN{printf "%+.2f%%", (b-a)*100.0/a}')
    printf "%-14s base=%15d new=%15d  %s\n" "$label" "$amin" "$bmin" "$delta"
  else
    printf "%-14s FAILED (a=%s b=%s)\n" "$label" "$amin" "$bmin"
  fi
}

row callext    "$D/jit_callext_a.beam" "jit_callext_a:run/2" "${CALLEXT_N:-5000000}" 0 --pz "$D"
row fib35      "$D/fib.beam" "fib:fib/1" 35
row mutual32   "$D/rec_mutual.beam" "rec_mutual:mf/1" 32
row sieve16000 "$D/sieve.beam" "sieve:run/1" 16000
row ring       "$D/ring.beam" "ring:run/2" 1000 50000
row pingpong   "$D/ping_pong_bench.beam" "ping_pong_bench:run/1" 100000 --pz "$D"
