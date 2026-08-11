#!/usr/bin/env bash
set -euo pipefail

binary=/home/devuser/dream-slot-2-disk/resident-choice-target/release/resident-choice-prototype
results=/home/devuser/dream-slot-2-disk/tmp/resident-choice-results

run_perf() {
  local candidate=$1
  local operation=$2
  local residents=$3
  local iterations=$4
  local repeats=$5
  local stem="${candidate}-${operation}-${residents}-${iterations}"
  taskset -c 0 perf stat -x, -r "$repeats" -o "$results/${stem}.csv" \
    -e task-clock:u,cycles:u,instructions:u,branches:u,branch-misses:u,cache-misses:u,minor-faults,major-faults \
    -- env PROTOTYPE_VALIDATE=0 "$binary" "$candidate" "$operation" "$residents" "$iterations" \
    > "$results/${stem}.out"
}

validate_run() {
  local candidate=$1
  local operation=$2
  local residents=$3
  local iterations=$4
  local stem="${candidate}-${operation}-${residents}-${iterations}"
  "$binary" "$candidate" "$operation" "$residents" "$iterations" \
    > "$results/${stem}.validation.out"
}

for candidate in a b; do
  validate_run "$candidate" run 100000 10000000
  validate_run "$candidate" withdraw 100000 10000000
  validate_run "$candidate" priority 100000 10000000
  validate_run "$candidate" close 100000 1000000
  run_perf "$candidate" run 100000 10000000 5
  run_perf "$candidate" withdraw 100000 10000000 5
  run_perf "$candidate" priority 100000 10000000 5
  run_perf "$candidate" close 100000 1000000 5
done
