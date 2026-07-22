#!/usr/bin/env bash
# Narrow production-default cold-start spot mode. Invoked by
# `PRODUCTION_DEFAULT_SPOT=1 scripts/perf-cold-start.sh`; not a standalone A/B.

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
REPORT_PY="$SCRIPT_DIR/perf_cold_start_report.py"
SNAPSHOT_LIB="$SCRIPT_DIR/perf-cold-start-snapshot.sh"
REPORT_OUT="${REPORT_OUT:-}"
REPS="${REPS:-10}"
DRY_RUN="${PRODUCTION_DEFAULT_SPOT_DRY_RUN:-0}"
INTEGRATED_ROW="cold_start_integrated/embedded_otp_boot_to_ready_image_disabled"
PROCESS_ROW="embedded_cli_erl_halt_production_default"
SPOT_EMBED_ENV=(
  DREAM_EMBED_OTP_ROOT
  DREAM_EMBED_OTP_ARCHIVE
  DREAM_EMBED_OTP_BOOT_IMAGE
  DREAM_EMBED_OTP_ZIP_POLICY
  DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE
)
SPOT_UNSET_ARGS=()

fail() { echo "perf-cold-start: production-default spot: $*" >&2; exit 1; }

[ -f "$SNAPSHOT_LIB" ] || fail "snapshot helper not found: $SNAPSHOT_LIB"
# shellcheck source=perf-cold-start-snapshot.sh
source "$SNAPSHOT_LIB"

[ "$REPS" = 10 ] || fail "REPS must be exactly 10"
case "$DRY_RUN" in
  0|1) ;;
  *) fail "PRODUCTION_DEFAULT_SPOT_DRY_RUN must be 0 or 1" ;;
esac

# The spot subject is defined by absence, not by spelling the current default.
for name in "${SPOT_EMBED_ENV[@]}"; do
  unset "$name"
  SPOT_UNSET_ARGS+=(-u "$name")
done

if [ "$DRY_RUN" = 1 ]; then
  python3 - <<'PYEOF'
import json, os
names = [
    "DREAM_EMBED_OTP_ROOT",
    "DREAM_EMBED_OTP_ARCHIVE",
    "DREAM_EMBED_OTP_BOOT_IMAGE",
    "DREAM_EMBED_OTP_ZIP_POLICY",
    "DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE",
]
print(json.dumps({
    "classified_policy": "boot-beams-stored",
    "criterion_rows": ["cold_start_integrated/embedded_otp_boot_to_ready_image_disabled"],
    "env_unset": names,
    "full_evidence": ["instructions", "cycles", "task-clock", "minor_faults", "major_faults", "peak_rss"],
    "mode": "production_default_spot",
    "process_rows": ["embedded_cli_erl_halt_production_default"],
    "repetitions": 10,
    "runs_image_enabled": False,
    "scrubbed_environment": {name: os.environ.get(name) for name in names},
    "selector": None,
    "wall_order": "sequential repetitions 1..10",
}, sort_keys=True, separators=(",", ":")))
PYEOF
  exit 0
fi

command -v mise >/dev/null 2>&1 || fail "mise not found on PATH"
command -v cargo >/dev/null 2>&1 || fail "cargo not found"
command -v python3 >/dev/null 2>&1 || fail "python3 not found"
command -v perf >/dev/null 2>&1 || fail "perf not found"
[ -f "$REPORT_PY" ] || fail "report parser not found: $REPORT_PY"
mise exec -- erl -version >/dev/null 2>&1 || fail "mise erl not runnable"

INITIAL_GIT_STATUS="$(git -C "$ROOT" status --porcelain)" \
  || fail "cannot inspect worktree state"
[ -z "$INITIAL_GIT_STATUS" ] || fail "a clean worktree is required"

OTP_ROOT_RAW="$(mise exec -- erl -noshell -boot no_dot_erlang -eval \
  'io:format("~s",[code:root_dir()]),halt(0).' 2>/dev/null)" \
  || fail "cannot query the pinned OTP root"
[ -d "$OTP_ROOT_RAW" ] || fail "pinned OTP root is not a directory: $OTP_ROOT_RAW"
OTP_ROOT="$(cd "$OTP_ROOT_RAW" && pwd -P)"
OTP_RELEASE="$(mise exec -- erl -noshell -eval \
  'io:format("~s",[erlang:system_info(otp_release)]),halt(0).' 2>/dev/null)" \
  || fail "cannot query the pinned OTP release"
OTP_PIN="$(python3 - "$ROOT/mise.toml" <<'PYEOF'
import pathlib, re, sys
text = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
match = re.search(r'^erlang\s*=\s*"([^"]+)"', text, re.MULTILINE)
if match is None:
    raise SystemExit("mise.toml has no erlang pin")
print(match.group(1))
PYEOF
)" || fail "cannot read the pinned OTP version"
OTP_VERSION="$(python3 - "$OTP_ROOT" <<'PYEOF'
import pathlib, sys
root = pathlib.Path(sys.argv[1])
releases = root / "releases"
fields = (releases / "start_erl.data").read_text(encoding="utf-8").split()
release = fields[1] if len(fields) > 1 else ""
for path in (releases / release / "OTP_VERSION", root / "OTP_VERSION"):
    if path.is_file():
        version = path.read_text(encoding="utf-8").strip().rstrip("*").strip()
        if version:
            print(version)
            break
else:
    print(release or root.name)
PYEOF
)" || fail "cannot read the selected OTP version"
[ "$OTP_VERSION" = "$OTP_PIN" ] || fail \
  "selected OTP $OTP_VERSION does not match mise.toml pin $OTP_PIN"

TARGET_DIR="$(cd "$ROOT" && cargo metadata --no-deps --format-version 1 2>/dev/null \
  | python3 -c "import json,sys; print(json.load(sys.stdin)['target_directory'])")" \
  || fail "cannot resolve Cargo target directory"
SCRATCH="$(mktemp -d "$TARGET_DIR/perf-cold-start-default-spot.XXXXXX")" \
  || fail "cannot create scratch directory"
clock_pid=""
cleanup() {
  if [ -n "$clock_pid" ]; then
    kill "$clock_pid" >/dev/null 2>&1 || true
    wait "$clock_pid" >/dev/null 2>&1 || true
  fi
  rm -rf "$SCRATCH"
}
trap cleanup EXIT

INTEGRATED_OUT="$SCRATCH/integrated.txt"
BASE_REPORT="$SCRATCH/base.json"
DIAGNOSTIC_REPORT="$SCRATCH/diagnostic.json"
WALL_REPORT="$SCRATCH/wall.json"
FINAL_REPORT="$SCRATCH/final.json"
EVIDENCE_REPORT="$SCRATCH/evidence.json"
DIAGNOSTIC_LOG="$SCRATCH/production.jsonl"
WALL_SAMPLES="$SCRATCH/wall.tsv"
PERF_OUT="$SCRATCH/perf.csv"
RESOURCES_OUT="$SCRATCH/resources.json"

echo "perf-cold-start: production-default spot: building ordinary release..." >&2
(cd "$ROOT" && env "${SPOT_UNSET_ARGS[@]}" \
  DREAM_OTP_ROOT="$OTP_ROOT" cargo build --release -p dreamvm-cli) >&2 \
  || fail "release build failed"
BUILT_DREAM_BIN="$TARGET_DIR/release/dreamvm"
[ -x "$BUILT_DREAM_BIN" ] || fail "built binary not found at $BUILT_DREAM_BIN"
BUILT_DREAM_BIN="$(realpath -e "$BUILT_DREAM_BIN")" \
  || fail "cannot canonicalize built DREAM binary"
SNAPSHOT_DREAM_BIN="$SCRATCH/dreamvm-production"
BINARY_PROVENANCE_JSON="$(snapshot_cold_start_executable \
  "$BUILT_DREAM_BIN" "$SNAPSHOT_DREAM_BIN")" \
  || fail "cannot snapshot the production executable"
DREAM_BIN="$(realpath -e "$SNAPSHOT_DREAM_BIN")" \
  || fail "cannot canonicalize the production executable snapshot"

echo "perf-cold-start: production-default spot: running one integrated row..." >&2
if ! (cd "$ROOT" && env "${SPOT_UNSET_ARGS[@]}" DREAM_OTP_ROOT="$OTP_ROOT" \
  cargo bench -p dreamvm-cli --bench embedded_cold_start \
    --no-default-features --features unsafe-arena,embedded-otp -- \
    "$INTEGRATED_ROW") >"$INTEGRATED_OUT" 2>&1; then
  cat "$INTEGRATED_OUT" >&2
  fail "integrated production row failed"
fi

GIT_REVISION="$(git -C "$ROOT" rev-parse HEAD)" || fail "cannot read git revision"
[ -z "$(git -C "$ROOT" status --porcelain)" ] || fail "worktree became dirty"
CARGO_VERSION="$(cargo --version)" || fail "cannot read cargo version"
RUSTC_VERSION="$(rustc --version)" || fail "cannot read rustc version"
PERF_VERSION="$(perf version)" || fail "cannot read perf version"
HOST="$(uname -srm)"
CPU_PROVENANCE_JSON="$(python3 - <<'PYEOF'
import collections, json, os, pathlib
affinity = sorted(os.sched_getaffinity(0)) if hasattr(os, "sched_getaffinity") else []
model = None
for line in pathlib.Path("/proc/cpuinfo").read_text(errors="replace").splitlines():
    key, separator, value = line.partition(":")
    if separator and key.strip() in {"model name", "Hardware"}:
        model = value.strip() or None
        if model:
            break
governors = collections.Counter()
for cpu in affinity:
    path = pathlib.Path(f"/sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_governor")
    try:
        governors[path.read_text().strip()] += 1
    except OSError:
        governors["unavailable"] += 1
print(json.dumps({"affinity": affinity, "model": model, "governors": dict(sorted(governors.items()))}, sort_keys=True, separators=(",", ":")))
PYEOF
)" || fail "cannot collect CPU provenance"
SUBJECT_JSON="$(python3 - "$GIT_REVISION" "$OTP_ROOT" "$OTP_PIN" "$OTP_RELEASE" \
  "$OTP_VERSION" "$CARGO_VERSION" "$RUSTC_VERSION" "$PERF_VERSION" "$HOST" \
  "$CPU_PROVENANCE_JSON" "$DREAM_BIN" "$BINARY_PROVENANCE_JSON" <<'PYEOF'
import json, pathlib, sys
(git_revision, otp_root, otp_pin, otp_release, otp_version, cargo, rustc,
 perf_version, host, cpu_json, binary, binary_provenance_json) = sys.argv[1:]
binary_path = pathlib.Path(binary)
binary_provenance = json.loads(binary_provenance_json)
measured_binary = binary_provenance["measured_binary"]
if measured_binary["path"] != str(binary_path):
    raise SystemExit("measured binary provenance changed paths")
scrubbed = [
    "DREAM_EMBED_OTP_ROOT",
    "DREAM_EMBED_OTP_ARCHIVE",
    "DREAM_EMBED_OTP_BOOT_IMAGE",
    "DREAM_EMBED_OTP_ZIP_POLICY",
    "DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE",
]
scrub = " ".join(f"-u {name}" for name in scrubbed)
subject = {
    "git_revision": git_revision,
    "git_dirty": False,
    "otp_root": otp_root,
    "otp_pin": otp_pin,
    "otp_release": otp_release,
    "otp_version": otp_version,
    "cargo_version": cargo,
    "rustc_version": rustc,
    "perf_version": perf_version,
    "host": host,
    "cpu": json.loads(cpu_json),
    "otp_zip_selector": None,
    "otp_zip_policy": "boot-beams-stored",
    "production_boot_image_attached": False,
    "scrubbed_environment": {name: None for name in scrubbed},
    "wall_repetitions": 10,
    "full_evidence": True,
    "built_binary": binary_provenance["built_binary"],
    "dream_binary": str(binary_path),
    "dream_binary_sha256": measured_binary["sha256"],
    "dream_binary_bytes": measured_binary["bytes"],
    "command_descriptions": {
        "release_build": f"env {scrub} DREAM_OTP_ROOT={otp_root} cargo build --release -p dreamvm-cli",
        "integrated": f"env {scrub} DREAM_OTP_ROOT={otp_root} cargo bench -p dreamvm-cli --bench embedded_cold_start --no-default-features --features unsafe-arena,embedded-otp -- cold_start_integrated/embedded_otp_boot_to_ready_image_disabled",
        "process": f"env -u DREAM_OTP_ROOT {scrub} dreamvm erl -noshell -eval halt(0).",
    },
}
print(json.dumps(subject, sort_keys=True, separators=(",", ":")))
PYEOF
)" || fail "cannot assemble subject provenance"

python3 "$REPORT_PY" spot-build --bench-output "$INTEGRATED_OUT" \
  --subject-json "$SUBJECT_JSON" >"$BASE_REPORT" \
  || { cat "$INTEGRATED_OUT" >&2; fail "cannot build spot report"; }

TRACE_FILTER='dreamvm_code_server::load=trace,dreamvm_code_server::boot_image=debug'
env -u DREAM_OTP_ROOT "${SPOT_UNSET_ARGS[@]}" \
  DREAM_LOG="$TRACE_FILTER" DREAM_LOG_FORMAT=json DREAM_LOG_FILE="$DIAGNOSTIC_LOG" \
  "$DREAM_BIN" erl -noshell -eval 'halt(0).' >/dev/null 2>&1 \
  || fail "production admission diagnostic failed"
python3 "$REPORT_PY" spot-add-diagnostic --report "$BASE_REPORT" \
  --log "$DIAGNOSTIC_LOG" >"$DIAGNOSTIC_REPORT" \
  || fail "cannot add production diagnostic"

run_production() {
  env -u DREAM_OTP_ROOT "${SPOT_UNSET_ARGS[@]}" \
    "$DREAM_BIN" erl -noshell -eval 'halt(0).'
}
run_production >/dev/null 2>&1 || fail "production warmup failed"

echo "perf-cold-start: production-default spot: measuring ten process starts..." >&2
: >"$WALL_SAMPLES" || fail "cannot create wall sample file"
coproc SPOT_CLOCK { python3 "$REPORT_PY" monotonic-clock; }
clock_pid="${SPOT_CLOCK_PID:-}"
clock_read="${SPOT_CLOCK[0]:-}"
clock_write="${SPOT_CLOCK[1]:-}"
[ -n "$clock_pid" ] && [ -n "$clock_read" ] && [ -n "$clock_write" ] \
  || fail "cannot start monotonic clock helper"
for repetition in $(seq 1 10); do
  printf '\n' >&"$clock_write" || fail "cannot request start timestamp"
  IFS= read -r started <&"$clock_read" || fail "cannot read start timestamp"
  run_production >/dev/null 2>&1 || fail "process sample $repetition failed"
  printf '\n' >&"$clock_write" || fail "cannot request end timestamp"
  IFS= read -r ended <&"$clock_read" || fail "cannot read end timestamp"
  elapsed="$(awk -v ns="$((ended - started))" 'BEGIN { printf "%.6f", ns / 1000000.0 }')"
  printf '%s\t%s\t%s\t%s\n' \
    "$repetition" "$PROCESS_ROW" "$repetition" "$elapsed" >>"$WALL_SAMPLES"
done
exec {clock_write}>&-
wait "$clock_pid" || fail "monotonic clock helper failed"
clock_pid=""
exec {clock_read}<&-

python3 "$REPORT_PY" spot-add-wall --report "$DIAGNOSTIC_REPORT" \
  --samples-file "$WALL_SAMPLES" >"$WALL_REPORT" \
  || fail "cannot add production wall observations"

echo "perf-cold-start: production-default spot: collecting counters/resources..." >&2
perf stat -x, -r 10 -e 'instructions:u,cycles:u,task-clock:u' -o "$PERF_OUT" -- \
  env -u DREAM_OTP_ROOT "${SPOT_UNSET_ARGS[@]}" \
  "$DREAM_BIN" erl -noshell -eval 'halt(0).' >/dev/null 2>&1 \
  || fail "production perf stat failed"
python3 - "$RESOURCES_OUT" "$DREAM_BIN" <<'PYEOF'
import json, resource, statistics, subprocess, sys, time
output, binary = sys.argv[1:]
wall, minor, major = [], [], []
max_rss = 0
command = [binary, "erl", "-noshell", "-eval", "halt(0)."]
environment = dict(__import__("os").environ)
for name in (
    "DREAM_OTP_ROOT",
    "DREAM_EMBED_OTP_ROOT",
    "DREAM_EMBED_OTP_ARCHIVE",
    "DREAM_EMBED_OTP_BOOT_IMAGE",
    "DREAM_EMBED_OTP_ZIP_POLICY",
    "DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE",
):
    environment.pop(name, None)
for _ in range(10):
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    started = time.monotonic_ns()
    completed = subprocess.run(command, env=environment, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    ended = time.monotonic_ns()
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    if completed.returncode != 0:
        raise SystemExit(f"resource subject exited {completed.returncode}")
    wall.append((ended - started) / 1_000_000)
    minor.append(after.ru_minflt - before.ru_minflt)
    major.append(after.ru_majflt - before.ru_majflt)
    max_rss = max(max_rss, after.ru_maxrss)
summary = {
    "repetitions": 10,
    "wall_ms_median": statistics.median(wall),
    "minor_faults_median": statistics.median(minor),
    "major_faults_median": statistics.median(major),
    "max_rss_kb": max_rss,
}
pathlib = __import__("pathlib")
pathlib.Path(output).write_text(json.dumps(summary, sort_keys=True, separators=(",", ":")), encoding="utf-8")
PYEOF

python3 "$REPORT_PY" spot-add-full-evidence --report "$WALL_REPORT" \
  --perf "$PERF_OUT" --resources "$RESOURCES_OUT" >"$EVIDENCE_REPORT" \
  || fail "cannot add production full evidence"
python3 "$REPORT_PY" spot-add-binary-verification --report "$EVIDENCE_REPORT" \
  --binary "$DREAM_BIN" >"$FINAL_REPORT" \
  || fail "production executable changed during measurement"
python3 "$REPORT_PY" spot-validate --report "$FINAL_REPORT" \
  || fail "final spot report failed validation"

INTEGRATED_MS="$(python3 "$REPORT_PY" spot-value --report "$FINAL_REPORT" \
  --row "$INTEGRATED_ROW" --precision 3)" || fail "missing integrated value"
PROCESS_MS="$(python3 "$REPORT_PY" spot-value --report "$FINAL_REPORT" \
  --row "$PROCESS_ROW" --precision 3)" || fail "missing process value"
echo "perf-cold-start: production-default spot: integrated ${INTEGRATED_MS}ms, process ${PROCESS_MS}ms" >&2
cat "$FINAL_REPORT"
echo
if [ -n "$REPORT_OUT" ]; then
  cp "$FINAL_REPORT" "$REPORT_OUT" || fail "cannot write REPORT_OUT=$REPORT_OUT"
  echo "perf-cold-start: production-default spot: wrote $REPORT_OUT" >&2
fi
