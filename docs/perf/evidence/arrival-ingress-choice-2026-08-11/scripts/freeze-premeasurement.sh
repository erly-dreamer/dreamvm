#!/usr/bin/env bash
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
WORKSPACE=/home/devuser/projects/dreamvm/.claude/agent-pool/slot-2
RESULTS="$ROOT/results"

mkdir -p "$RESULTS"
git -C "$WORKSPACE" diff --quiet
git -C "$WORKSPACE" diff --cached --quiet
cmp "$ROOT/artifacts/arrival-bench" "$ROOT/target/release/arrival-bench"

bash "$ROOT/scripts/source-manifest.sh" > "$RESULTS/source-sha256.txt"
(cd "$ROOT" && sha256sum -c results/source-sha256.txt)

{
  printf 'workspace_head=%s\n' "$(git -C "$WORKSPACE" rev-parse HEAD)"
  printf 'workspace_tree=%s\n' "$(git -C "$WORKSPACE" rev-parse 'HEAD^{tree}')"
  printf 'workspace_status=clean\n'
  printf 'staged_entry_size=32\n'
  printf 'staged_entry_alignment=8\n'
  printf 'representative_payload_size=32\n'
  printf 'representative_payload_alignment=8\n'
  printf 'validation_command=bash scripts/validate.sh\n'
  printf 'build_command=bash scripts/build.sh\n'
  printf 'measurement_command=ARRIVAL_BENCH_CPU_P1=0 ARRIVAL_BENCH_CPU_P2=0,1 ARRIVAL_BENCH_REPS=5 bash scripts/measure.sh\n'
} > "$RESULTS/reproduction-inputs.txt"

sha256sum \
  "$WORKSPACE/Cargo.lock" \
  "$WORKSPACE/crates/dreamvm-process/Cargo.toml" \
  "$WORKSPACE/crates/dreamvm-process/src/inbox.rs" \
  "$WORKSPACE/crates/dreamvm-process/src/lib.rs" \
  > "$RESULTS/workspace-input-sha256.txt"

{
  sha256sum "$ROOT/artifacts/arrival-bench"
  sha256sum "$ROOT/artifacts/arrival-bench-observer"
  sha256sum "$ROOT/target/release/arrival-bench"
  file "$ROOT/artifacts/arrival-bench"
  file "$ROOT/artifacts/arrival-bench-observer"
  size "$ROOT/artifacts/arrival-bench" "$ROOT/artifacts/arrival-bench-observer"
} > "$RESULTS/binary-identity.txt"

for marker in BeforeEnqueue AfterEnqueue AfterNotify; do
  if grep -aFq "$marker" "$ROOT/artifacts/arrival-bench"; then
    printf 'physical binary retains validation-only marker %s\n' \
      "$marker" >&2
    exit 1
  fi
  if ! grep -aFq "$marker" "$ROOT/artifacts/arrival-bench-observer"; then
    printf 'observer binary lacks validation marker %s\n' "$marker" >&2
    exit 1
  fi
done
{
  printf 'physical_fault_strings=absent\n'
  printf 'observer_fault_strings=present\n'
  printf 'physical_observer_enabled=false\n'
  printf 'physical_observer_counters=zero\n'
} > "$RESULTS/feature-erasure.txt"

(cd "$ROOT" && find Cargo.toml Cargo.lock src tests scripts artifacts results \
  -type f ! -path results/all-artifact-sha256.txt -print0 \
  | sort -z | xargs -0 sha256sum) > "$RESULTS/all-artifact-sha256.txt"
