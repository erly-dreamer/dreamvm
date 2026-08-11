#!/usr/bin/env bash
set -euo pipefail

binary=/home/devuser/dream-slot-2-disk/resident-choice-target/release/resident-choice-prototype
results=/home/devuser/dream-slot-2-disk/tmp/resident-choice-results
mkdir -p "$results"

sha256sum \
  /home/devuser/dream-slot-2-disk/tmp/resident-choice-prototype/Cargo.toml \
  /home/devuser/dream-slot-2-disk/tmp/resident-choice-prototype/src/main.rs \
  "$binary" > "$results/sha256.txt"
rustc -Vv > "$results/rustc.txt"
lscpu > "$results/lscpu.txt"
perf --version > "$results/perf-version.txt"
uname -a > "$results/uname.txt"

for candidate in a b; do
  "$binary" "$candidate" panic 10000 1 \
    > "$results/${candidate}-panic-10000-1.out" \
    2> "$results/${candidate}-panic-10000-1.err"
  "$binary" "$candidate" abnormal 10000 1 \
    > "$results/${candidate}-abnormal-10000-1.out" \
    2> "$results/${candidate}-abnormal-10000-1.err"
done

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
  validate_run "$candidate" memory 10000 0
  validate_run "$candidate" memory 100000 0
  validate_run "$candidate" run 10000 10000000
  validate_run "$candidate" withdraw 10000 10000000
  validate_run "$candidate" priority 10000 10000000
  validate_run "$candidate" close 10000 5000000
  validate_run "$candidate" rehash 10000 90000
  run_perf "$candidate" memory 10000 0 5
  run_perf "$candidate" memory 100000 0 5
  run_perf "$candidate" run 10000 10000000 5
  run_perf "$candidate" withdraw 10000 10000000 5
  run_perf "$candidate" priority 10000 10000000 5
  run_perf "$candidate" close 10000 5000000 5
  run_perf "$candidate" rehash 10000 90000 5
done
