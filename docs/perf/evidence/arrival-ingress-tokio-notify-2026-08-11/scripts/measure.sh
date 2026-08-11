#!/usr/bin/env bash
set -euo pipefail

packet_root=/home/devuser/dream-slot-2-disk/arrival-ingress-tokio-notify-2026-08-11
subject="$packet_root/artifacts/tokio-notice-bench"
control="$packet_root/artifacts/arrival-condvar-reference"
raw="$packet_root/results/raw"
cpu_p1=${TOKIO_NOTICE_CPU_P1:-0}
cpu_p2=${TOKIO_NOTICE_CPU_P2:-0,1}
reps=${TOKIO_NOTICE_REPS:-5}
events=task-clock:u,cycles:u,instructions:u,branches:u,branch-misses:u,cache-misses:u,minor-faults,major-faults

test "$reps" = 5
test "$(sha256sum "$control" | cut -d' ' -f1)" = \
  7180d09f44ebfbe17ead4323b3ac9bf1dafe1c2d5fd2f9214007e034398f65b9
test -x "$subject"
test ! -e "$raw"
mkdir -p "$raw"

{
  date --iso-8601=seconds
  uname -a
  rustc --version --verbose
  cargo --version
  perf --version
  lscpu
  taskset -pc $$
  grep '^Cpus_allowed_list:' /proc/self/status
  taskset -c "$cpu_p1" grep '^Cpus_allowed_list:' /proc/self/status
  taskset -c "$cpu_p2" grep '^Cpus_allowed_list:' /proc/self/status
  sha256sum "$subject" "$control"
  sha256sum /home/devuser/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/tokio-1.52.3/src/sync/notify.rs
  git -C /home/devuser/projects/dreamvm/.claude/agent-pool/slot-2 rev-parse HEAD
  git -C /home/devuser/projects/dreamvm/.claude/agent-pool/slot-2 rev-parse HEAD^{tree}
} > "$packet_root/results/environment.txt"

run_row() {
  local label=$1
  local affinity=$2
  local binary=$3
  shift 3
  {
    printf 'taskset -c %q perf stat -x, -r %q -e %q -- %q' \
      "$affinity" "$reps" "$events" "$binary"
    printf ' %q' "$@"
    printf '\n'
  } > "$raw/$label.command.txt"
  taskset -c "$affinity" perf stat -x, -r "$reps" \
    -e "$events" -o "$raw/$label.perf.csv" -- "$binary" "$@" \
    > "$raw/$label.stdout.jsonl"
}

# Matched remote rows. The p2 `iterations` count is total entries in both
# binaries, not entries per producer.
run_row condvar-remote-10000-p1 "$cpu_p1" "$control" \
  a remote 10000 100 1 1000000 1
run_row tokio-remote-10000-p1 "$cpu_p1" "$subject" \
  remote 10000 1 1000000 1 2 0
run_row condvar-remote-10000-p2 "$cpu_p2" "$control" \
  a remote-two-producer 10000 100 2 1000000 1
run_row tokio-remote-10000-p2 "$cpu_p2" "$subject" \
  remote 10000 2 1000000 1 2 0
run_row condvar-remote-100000-p1 "$cpu_p1" "$control" \
  a remote 100000 100 1 2000000 1
run_row tokio-remote-100000-p1 "$cpu_p1" "$subject" \
  remote 100000 1 2000000 1 2 0
run_row condvar-remote-100000-p2 "$cpu_p2" "$control" \
  a remote-two-producer 100000 100 2 2000000 1
run_row tokio-remote-100000-p2 "$cpu_p2" "$subject" \
  remote 100000 2 2000000 1 2 0

# The preserved control has a real one-producer wait and one-producer burst.
# Tokio p2 variants below are contextual and deliberately have no fake control.
run_row condvar-wait-p1 "$cpu_p2" "$control" \
  a park 10000 100 1 100000 1
run_row tokio-wait-p1 "$cpu_p2" "$subject" \
  wait 10000 1 100000 1 2 0
run_row tokio-wait-p2-unmatched "$cpu_p2" "$subject" \
  wait 10000 2 100000 1 2 0
run_row condvar-burst64-100000-p1 "$cpu_p1" "$control" \
  a burst 100000 100 1 2000000 64
run_row tokio-burst64-100000-p1 "$cpu_p1" "$subject" \
  burst 100000 1 2000000 64 2 0
run_row tokio-burst64-100000-p2-unmatched "$cpu_p2" "$subject" \
  burst 100000 2 2000000 64 2 0

run_row condvar-pristine-n1 "$cpu_p1" "$control" \
  a n1-pristine 1 0 1 10000000 1
run_row tokio-pristine-n1 "$cpu_p1" "$subject" \
  pristine-n1 1 1 10000000 1 1 0
run_row condvar-installed-n1 "$cpu_p1" "$control" \
  a n1-installed-external 1 100 1 1000000 1
run_row tokio-installed-n1 "$cpu_p1" "$subject" \
  installed-n1 1 1 1000000 1 1 0

run_row condvar-movement-restamp "$cpu_p1" "$control" \
  a move-restamp 1 100 1 200000 1
run_row tokio-movement-restamp "$cpu_p1" "$subject" \
  movement-restamp 1 1 200000 1 2 0
run_row condvar-close-reuse "$cpu_p1" "$control" \
  a close-reuse 1 100 1 100000 1
run_row tokio-close-reuse "$cpu_p1" "$subject" \
  close-reuse 1 1 100000 1 2 0

# Typed shutdown has no implementation in the frozen control. These are
# absolute cost and conservation rows, not matched selection evidence.
run_row tokio-shutdown-empty-2 "$cpu_p1" "$subject" \
  shutdown-empty 10000 1 1 1 2 0
run_row tokio-shutdown-populated-2 "$cpu_p2" "$subject" \
  shutdown-populated 10000 2 1 1 2 65536
run_row tokio-shutdown-empty-32 "$cpu_p2" "$subject" \
  shutdown-empty 10000 1 1 1 32 0
run_row tokio-shutdown-populated-32 "$cpu_p2" "$subject" \
  shutdown-populated 10000 2 1 1 32 65536
