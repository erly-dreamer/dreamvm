#!/usr/bin/env bash
#
# perf-cold-start.sh -- Class-4 cold-start measurement rig.
#
# The historical `cold_start/kernel_boot_to_ready` row remains the only
# <100 ms bar input. Integrated rows use the public embedding boundary to
# separate disk OTP boot, embedded bundle validation, and embedded OTP boot.
# Binary wall-clock rows explicitly force disk or embedded OTP so ambient
# `DREAM_OTP_ROOT` cannot silently change the subject. Paired short-tooling
# rows exercise real Erlang escript, Elixir evaluation, and a warmed
# dependency-free Gleam run through the same hashed executable.
#
# Usage:
#   scripts/perf-cold-start.sh
#   REPS=5 scripts/perf-cold-start.sh
#   OTP_ZIP_POLICY=boot-beams-stored scripts/perf-cold-start.sh
#   FULL_EVIDENCE=1 scripts/perf-cold-start.sh
#   REQUIRE_CLEAN=1 scripts/perf-cold-start.sh
#   PRODUCTION_DEFAULT_SPOT=1 scripts/perf-cold-start.sh
#   REPORT_OUT=/path/to/report.json scripts/perf-cold-start.sh
#
# `REPORT_OUT` is optional. The canonical JSON report is always printed and
# contains exact row names plus archive, binary, toolchain, source, and host
# provenance. This rig needs Criterion and the pinned language toolchain, but
# it does not need perf-event privileges unless `FULL_EVIDENCE=1` requests the
# paired instructions, cycles, task-clock, page-fault, and peak-RSS evidence.
# `PRODUCTION_DEFAULT_SPOT=1` is a separate compact mode: it requires the
# ordinary selector-free default, ten repetitions, and production-only full
# evidence. It never activates the carried BootImage or runs the prior A/B.

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
REPORT_PY="$SCRIPT_DIR/perf_cold_start_report.py"
REPS="${REPS:-10}"
REPORT_OUT="${REPORT_OUT:-}"
OTP_ZIP_POLICY="${OTP_ZIP_POLICY:-boot-beams-stored}"
FULL_EVIDENCE="${FULL_EVIDENCE:-0}"
REQUIRE_CLEAN="${REQUIRE_CLEAN:-0}"
PRODUCTION_DEFAULT_SPOT="${PRODUCTION_DEFAULT_SPOT:-0}"

fail() { echo "perf-cold-start: $*" >&2; exit 1; }

case "$PRODUCTION_DEFAULT_SPOT" in
  0) ;;
  1)
    exec env -u DREAM_EMBED_OTP_ROOT \
      -u DREAM_EMBED_OTP_ARCHIVE \
      -u DREAM_EMBED_OTP_BOOT_IMAGE \
      -u DREAM_EMBED_OTP_ZIP_POLICY \
      -u DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE \
      "$SCRIPT_DIR/perf-cold-start-default-spot.sh"
    ;;
  *) fail "PRODUCTION_DEFAULT_SPOT must be 0 or 1" ;;
esac

command -v mise >/dev/null 2>&1 || fail "mise not found on PATH"
command -v cargo >/dev/null 2>&1 || fail "cargo not found"
command -v python3 >/dev/null 2>&1 || fail "python3 not found"
mise exec -- erl -version >/dev/null 2>&1 || fail "mise erl not runnable; run 'mise install'"
[ -f "$REPORT_PY" ] || fail "report parser not found: $REPORT_PY"
[[ "$REPS" =~ ^[1-9][0-9]*$ ]] || fail "REPS must be a positive integer"
case "$FULL_EVIDENCE" in
  0|1) ;;
  *) fail "FULL_EVIDENCE must be 0 or 1" ;;
esac
case "$REQUIRE_CLEAN" in
  0|1) ;;
  *) fail "REQUIRE_CLEAN must be 0 or 1" ;;
esac
if [ "$FULL_EVIDENCE" = 1 ]; then
  command -v perf >/dev/null 2>&1 || fail "FULL_EVIDENCE=1 requires perf"
  PERF_VERSION="$(perf version)" || fail "cannot read perf version"
else
  PERF_VERSION=""
fi
case "$OTP_ZIP_POLICY" in
  deflated|boot-beams-stored) ;;
  *) fail "OTP_ZIP_POLICY must be deflated or boot-beams-stored" ;;
esac
INITIAL_GIT_STATUS="$(git -C "$ROOT" status --porcelain)" \
  || fail "cannot inspect worktree state"
if [ "$REQUIRE_CLEAN" = 1 ] && [ -n "$INITIAL_GIT_STATUS" ]; then
  fail "REQUIRE_CLEAN=1 requires a clean worktree"
fi

# Resolve one pinned OTP input and force every disk/archive build to use it.
OTP_ROOT_RAW="$(mise exec -- erl -noshell -boot no_dot_erlang -eval \
  'io:format("~s",[code:root_dir()]),halt(0).' 2>/dev/null)" \
  || fail "cannot query the pinned OTP root"
[ -d "$OTP_ROOT_RAW" ] || fail "pinned OTP root is not a directory: $OTP_ROOT_RAW"
OTP_ROOT="$(cd "$OTP_ROOT_RAW" && pwd -P)"
OTP_REL="$(mise exec -- erl -noshell -eval \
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
candidates = [releases / release / "OTP_VERSION", root / "OTP_VERSION"]
for path in candidates:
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
  "selected OTP $OTP_VERSION at $OTP_ROOT does not match mise.toml pin $OTP_PIN"

# Build the binary used for the process-level wall rows. External binary
# overrides are intentionally unsupported: the embedded row and recorded
# archive digest must describe the same controlled source root and build tree.
echo "perf-cold-start: building release dreamvm-cli..." >&2
(cd "$ROOT" && DREAM_OTP_ROOT="$OTP_ROOT" \
  DREAM_EMBED_OTP_ZIP_POLICY="$OTP_ZIP_POLICY" \
  cargo build --release -p dreamvm-cli) >&2 \
  || fail "release build of dreamvm-cli failed"
TARGET_DIR="$(cd "$ROOT" && cargo metadata --no-deps --format-version 1 2>/dev/null \
  | python3 -c "import json,sys; print(json.load(sys.stdin)['target_directory'])")" \
  || fail "cannot resolve Cargo target directory"
DREAM_BIN="$TARGET_DIR/release/dreamvm"
[ -x "$DREAM_BIN" ] || fail "built binary not found at $DREAM_BIN"
DREAM_BIN="$(python3 - "$DREAM_BIN" <<'PYEOF'
import pathlib, sys
print(pathlib.Path(sys.argv[1]).resolve(strict=True))
PYEOF
)" || fail "cannot canonicalize DREAM_BIN"

SCRATCH="$(mktemp -d "$TARGET_DIR/perf-cold-start-scratch.XXXXXX")" \
  || fail "cannot create report scratch directory"
MONOTONIC_CLOCK_PID_VALUE=""
MONOTONIC_CLOCK_READ_FD=""
MONOTONIC_CLOCK_WRITE_FD=""
stop_monotonic_clock() {
  local wait_status=0
  if [ -n "$MONOTONIC_CLOCK_WRITE_FD" ]; then
    exec {MONOTONIC_CLOCK_WRITE_FD}>&- || true
    MONOTONIC_CLOCK_WRITE_FD=""
  fi
  if [ -n "$MONOTONIC_CLOCK_PID_VALUE" ]; then
    wait "$MONOTONIC_CLOCK_PID_VALUE" || wait_status=$?
    MONOTONIC_CLOCK_PID_VALUE=""
  fi
  if [ -n "$MONOTONIC_CLOCK_READ_FD" ]; then
    exec {MONOTONIC_CLOCK_READ_FD}<&- || true
    MONOTONIC_CLOCK_READ_FD=""
  fi
  return "$wait_status"
}
cleanup() {
  stop_monotonic_clock >/dev/null 2>&1 || true
  rm -rf "$SCRATCH"
}
trap cleanup EXIT
LOW_OUT="$SCRATCH/cold-start-low-level.txt"
INTEGRATED_OUT="$SCRATCH/cold-start-integrated.txt"
BASE_REPORT="$SCRATCH/base-report.json"
DIAGNOSTIC_REPORT="$SCRATCH/diagnostic-report.json"
WALL_REPORT="$SCRATCH/wall-report.json"
FINAL_REPORT="$SCRATCH/report.json"
ENABLED_LOG="$SCRATCH/image-enabled.jsonl"
DISABLED_LOG="$SCRATCH/image-disabled.jsonl"
ERLANG_PROBE="$SCRATCH/short-tool.escript"
GLEAM_PROJECT="$SCRATCH/gleam-short-tool"
COMPAT_DIR="$SCRATCH/compat"
WALL_SAMPLES="$SCRATCH/wall-samples.tsv"
mkdir -p "$GLEAM_PROJECT/src" "$COMPAT_DIR" \
  || fail "cannot create short-tooling fixtures"
cat >"$ERLANG_PROBE" <<'EOF'
#!/usr/bin/env escript
main(_) -> ok.
EOF
cat >"$GLEAM_PROJECT/gleam.toml" <<'EOF'
name = "dream_boot_probe"
version = "0.1.0"
target = "erlang"

[dependencies]
EOF
cat >"$GLEAM_PROJECT/src/dream_boot_probe.gleam" <<'EOF'
pub fn main() {
  Nil
}
EOF
GLEAM_BIN="$(mise which gleam)" || fail "cannot resolve the pinned Gleam executable"
[ -x "$GLEAM_BIN" ] || fail "pinned Gleam executable is not runnable: $GLEAM_BIN"
GLEAM_BIN="$(python3 - "$GLEAM_BIN" <<'PYEOF'
import pathlib, sys
print(pathlib.Path(sys.argv[1]).resolve(strict=True))
PYEOF
)" || fail "cannot canonicalize the pinned Gleam executable"
GLEAM_VERSION="$("$GLEAM_BIN" --version)" || fail "cannot read the pinned Gleam version"
TOOLING_FIXTURE_SHA256="$(python3 - "$ERLANG_PROBE" "$GLEAM_PROJECT" <<'PYEOF'
import hashlib, pathlib, sys
digest = hashlib.sha256()
paths = [pathlib.Path(sys.argv[1]), *sorted(pathlib.Path(sys.argv[2]).rglob("*"))]
for path in paths:
    if not path.is_file():
        continue
    relative = path.name if path == pathlib.Path(sys.argv[1]) else path.relative_to(sys.argv[2]).as_posix()
    digest.update(relative.encode("utf-8"))
    digest.update(b"\0")
    digest.update(path.read_bytes())
print(digest.hexdigest())
PYEOF
)" || fail "cannot hash short-tooling fixtures"
"$DREAM_BIN" link "$COMPAT_DIR" >/dev/null \
  || fail "cannot create same-binary compatibility entries"

# Compile the dependency-free Gleam fixture once outside timing. Each measured
# `gleam run` still performs the real up-to-date build check and launches its
# Erlang target through the compatibility `erl` entry.
(cd "$GLEAM_PROJECT" && env -u DREAM_OTP_ROOT \
  -u DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE \
  PATH="$COMPAT_DIR:$PATH" "$GLEAM_BIN" build --no-print-progress) >/dev/null 2>&1 \
  || fail "cannot warm the Gleam short-tooling fixture"

echo
echo "perf-cold-start: running historical low-level Criterion rows..."
if ! (cd "$ROOT" && DREAM_OTP_ROOT="$OTP_ROOT" \
  cargo bench -p dreamvm --bench cold_start) >"$LOW_OUT" 2>&1; then
  cat "$LOW_OUT" >&2
  fail "historical cold_start bench failed"
fi

echo "perf-cold-start: running integrated disk/archive Criterion rows..."
if ! (cd "$ROOT" && DREAM_OTP_ROOT="$OTP_ROOT" \
  DREAM_EMBED_OTP_ZIP_POLICY="$OTP_ZIP_POLICY" \
  cargo bench -p dreamvm-cli --bench embedded_cold_start \
    --no-default-features --features unsafe-arena,embedded-otp) \
    >"$INTEGRATED_OUT" 2>&1; then
  cat "$INTEGRATED_OUT" >&2
  fail "integrated embedded_cold_start bench failed"
fi

GIT_REVISION="$(cd "$ROOT" && git rev-parse HEAD)" || fail "cannot read git revision"
GIT_STATUS="$(git -C "$ROOT" status --porcelain)" \
  || fail "cannot inspect worktree state after setup"
if [ "$REQUIRE_CLEAN" = 1 ] && [ -n "$GIT_STATUS" ]; then
  fail "worktree became dirty during setup under REQUIRE_CLEAN=1"
fi
if [ -z "$GIT_STATUS" ]; then
  GIT_DIRTY=false
else
  GIT_DIRTY=true
fi
CARGO_VERSION="$(cargo --version)" || fail "cannot read cargo version"
RUSTC_VERSION="$(rustc --version)" || fail "cannot read rustc version"
HOST="$(uname -srm)"
CPU_PROVENANCE_JSON="$(python3 - <<'PYEOF'
import collections, json, os, pathlib

if hasattr(os, "sched_getaffinity"):
    affinity = sorted(os.sched_getaffinity(0))
else:
    affinity = list(range(os.cpu_count() or 0))

model = None
cpuinfo = pathlib.Path("/proc/cpuinfo")
if cpuinfo.is_file():
    for line in cpuinfo.read_text(encoding="utf-8", errors="replace").splitlines():
        key, separator, value = line.partition(":")
        if separator and key.strip() in {"model name", "Hardware"}:
            model = value.strip()
            if model:
                break

governors = collections.Counter()
for cpu in affinity:
    path = pathlib.Path(
        f"/sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_governor"
    )
    try:
        governor = path.read_text(encoding="utf-8").strip()
    except OSError:
        continue
    if governor:
        governors[governor] += 1

print(json.dumps({
    "affinity_cpus": affinity,
    "model": model,
    "scaling_governors": dict(sorted(governors.items())),
}, sort_keys=True, separators=(",", ":")))
PYEOF
)" || fail "cannot read CPU provenance"

SUBJECT_JSON="$(python3 - \
  "$GIT_REVISION" "$GIT_DIRTY" "$OTP_ROOT" "$OTP_PIN" "$OTP_REL" "$OTP_VERSION" \
  "$CARGO_VERSION" "$RUSTC_VERSION" "$HOST" "$REPS" "$DREAM_BIN" \
  "$OTP_ZIP_POLICY" "$FULL_EVIDENCE" "$GLEAM_BIN" "$GLEAM_VERSION" \
  "$TOOLING_FIXTURE_SHA256" "$REQUIRE_CLEAN" "$CPU_PROVENANCE_JSON" \
  "$PERF_VERSION" <<'PYEOF'
import hashlib, json, os, pathlib, sys
(
    revision, dirty, otp_root, otp_pin, otp_release, otp_version,
    cargo, rustc, host, reps, binary, otp_zip_policy, full_evidence,
    gleam_binary, gleam_version, tooling_fixture_sha256,
    require_clean, cpu_provenance, perf_version,
) = sys.argv[1:]
binary_path = pathlib.Path(binary)
digest = hashlib.sha256(binary_path.read_bytes()).hexdigest()
subject = {
    "git_revision": revision,
    "git_dirty": dirty == "true",
    "otp_root": otp_root,
    "otp_pin": otp_pin,
    "otp_release": otp_release,
    "otp_version": otp_version,
    "cargo_version": cargo,
    "rustc_version": rustc,
    "host": host,
    "cpu_count": os.cpu_count(),
    "cpu": json.loads(cpu_provenance),
    "criterion_profile": "bench",
    "integrated_features": ["unsafe-arena", "embedded-otp"],
    "integrated_default_features": False,
    "wall_repetitions": int(reps),
    "wall_pair_schedule": "AB/BA alternating per repetition, enabled first",
    "full_evidence": full_evidence == "1",
    "perf_version": perf_version or None,
    "require_clean": require_clean == "1",
    "otp_zip_policy": otp_zip_policy,
    "production_boot_image_attached": False,
    "enabled_row_activation": "DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1",
    "dream_binary": str(binary_path),
    "dream_binary_sha256": digest,
    "dream_binary_bytes": binary_path.stat().st_size,
    "short_tooling": {
        "fixture_sha256": tooling_fixture_sha256,
        "gleam_binary": gleam_binary,
        "gleam_binary_sha256": hashlib.sha256(pathlib.Path(gleam_binary).read_bytes()).hexdigest(),
        "gleam_version": gleam_version,
        "warmup": "dependency-free Gleam build once, then one untimed internal-enabled and production-disabled invocation per workload",
    },
    "command_descriptions": {
        "low_level": "cargo bench -p dreamvm --bench cold_start",
        "release_build": f"DREAM_EMBED_OTP_ZIP_POLICY={otp_zip_policy} cargo build --release -p dreamvm-cli",
        "integrated": f"DREAM_EMBED_OTP_ZIP_POLICY={otp_zip_policy} cargo bench -p dreamvm-cli --bench embedded_cold_start --no-default-features --features unsafe-arena,embedded-otp",
        "embedded_cli": "env -u DREAM_OTP_ROOT DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1 dreamvm erl -noshell -eval halt(0).",
        "embedded_cli_image_disabled": "env -u DREAM_OTP_ROOT -u DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE dreamvm erl -noshell -eval halt(0).",
        "disk_cli": "env -u DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE DREAM_OTP_ROOT=<pinned-root> dreamvm erl -noshell -eval halt(0).",
        "otp_cli": "mise exec -- erl -noshell -eval halt(0).",
        "erlang_escript_short": "env -u DREAM_OTP_ROOT DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1 dreamvm escript <fixture>",
        "erlang_escript_short_image_disabled": "env -u DREAM_OTP_ROOT -u DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE dreamvm escript <fixture>",
        "elixir_eval_short": "env -u DREAM_OTP_ROOT -u DREAM_ELIXIR_ROOT DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1 dreamvm elixir -e IO.write(:ok)",
        "elixir_eval_short_image_disabled": "env -u DREAM_OTP_ROOT -u DREAM_ELIXIR_ROOT -u DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE dreamvm elixir -e IO.write(:ok)",
        "gleam_run_warm": "env -u DREAM_OTP_ROOT DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1 PATH=<same-binary-compat>:$PATH gleam run --no-print-progress",
        "gleam_run_warm_image_disabled": "env -u DREAM_OTP_ROOT -u DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE PATH=<same-binary-compat>:$PATH gleam run --no-print-progress",
    },
}
print(json.dumps(subject, ensure_ascii=False, sort_keys=True, separators=(",", ":")))
PYEOF
)" || fail "cannot assemble subject provenance"

python3 "$REPORT_PY" build \
  --bench-output "$LOW_OUT" \
  --bench-output "$INTEGRATED_OUT" \
  --row cold_start/scheduler_init \
  --row cold_start/kernel_boot_to_ready \
  --row cold_start_integrated/disk_otp_boot_to_ready \
  --row cold_start_integrated/embedded_otp_bundle_construct \
  --row cold_start_integrated/embedded_otp_boot_to_ready \
  --row cold_start_integrated/embedded_otp_boot_to_ready_image_disabled \
  --subject-json "$SUBJECT_JSON" >"$BASE_REPORT" \
  || { cat "$LOW_OUT" >&2; cat "$INTEGRATED_OUT" >&2; fail "Criterion report parse failed"; }

TRACE_FILTER='dreamvm_code_server::load=trace,dreamvm_code_server::boot_image=debug'
echo "perf-cold-start: recording paired same-binary admission diagnostics..." >&2
env -u DREAM_OTP_ROOT DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1 \
  DREAM_LOG="$TRACE_FILTER" DREAM_LOG_FORMAT=json DREAM_LOG_FILE="$ENABLED_LOG" \
  "$DREAM_BIN" erl -noshell -eval 'halt(0).' >/dev/null 2>&1 \
  || fail "image-enabled diagnostic boot failed"
env -u DREAM_OTP_ROOT -u DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE \
  DREAM_LOG="$TRACE_FILTER" DREAM_LOG_FORMAT=json DREAM_LOG_FILE="$DISABLED_LOG" \
  "$DREAM_BIN" erl -noshell -eval 'halt(0).' >/dev/null 2>&1 \
  || fail "image-disabled diagnostic boot failed"
python3 "$REPORT_PY" add-diagnostics --report "$BASE_REPORT" \
  --enabled-log "$ENABLED_LOG" --disabled-log "$DISABLED_LOG" \
  >"$DIAGNOSTIC_REPORT" || fail "cannot add admission diagnostics to report"

# Keep one Python monotonic-clock helper alive for the complete primary wall
# population. Starting a fresh clock-helper Python interpreter for each
# timestamp would add its startup to every measured command; `date +%s%N`
# would instead observe the adjustable real-time clock.
coproc MONOTONIC_CLOCK { python3 "$REPORT_PY" monotonic-clock; }
MONOTONIC_CLOCK_PID_VALUE="${MONOTONIC_CLOCK_PID:-}"
MONOTONIC_CLOCK_READ_FD="${MONOTONIC_CLOCK[0]:-}"
MONOTONIC_CLOCK_WRITE_FD="${MONOTONIC_CLOCK[1]:-}"
[ -n "$MONOTONIC_CLOCK_PID_VALUE" ] \
  && [ -n "$MONOTONIC_CLOCK_READ_FD" ] \
  && [ -n "$MONOTONIC_CLOCK_WRITE_FD" ] \
  || fail "cannot capture monotonic clock helper"
kill -0 "$MONOTONIC_CLOCK_PID_VALUE" >/dev/null 2>&1 \
  || fail "cannot start monotonic clock helper"

monotonic_now() {
  local destination="$1"
  local value
  printf '\n' >&"$MONOTONIC_CLOCK_WRITE_FD" || return 1
  IFS= read -r value <&"$MONOTONIC_CLOCK_READ_FD" || return 1
  [[ "$value" =~ ^[0-9]+$ ]] || return 1
  printf -v "$destination" '%s' "$value"
}

record_wall_sample() {
  local label="$1"
  local sample_number="$2"
  local runner="$3"
  local start end elapsed_ms
  monotonic_now start || return 1
  if ! "$runner" >/dev/null 2>&1; then
    echo "perf-cold-start: $label sample $sample_number failed" >&2
    return 1
  fi
  monotonic_now end || return 1
  elapsed_ms="$(awk -v ns="$((end - start))" \
    'BEGIN { printf "%.6f", ns / 1000000.0 }')" || return 1
  WALL_SEQUENCE=$((WALL_SEQUENCE + 1))
  printf '%s\t%s\t%s\t%s\n' \
    "$WALL_SEQUENCE" "$label" "$sample_number" "$elapsed_ms" >>"$WALL_SAMPLES"
}

measure_wall_pair() {
  local enabled_label="$1"
  local enabled_runner="$2"
  local disabled_label="$3"
  local disabled_runner="$4"
  local i sample_number
  for ((i = 0; i < REPS; i++)); do
    sample_number=$((i + 1))
    if ((i % 2 == 0)); then
      record_wall_sample "$enabled_label" "$sample_number" "$enabled_runner" || return 1
      record_wall_sample "$disabled_label" "$sample_number" "$disabled_runner" || return 1
    else
      record_wall_sample "$disabled_label" "$sample_number" "$disabled_runner" || return 1
      record_wall_sample "$enabled_label" "$sample_number" "$enabled_runner" || return 1
    fi
  done
}

measure_wall_single() {
  local label="$1"
  local runner="$2"
  local i
  for ((i = 0; i < REPS; i++)); do
    record_wall_sample "$label" "$((i + 1))" "$runner" || return 1
  done
}

run_embedded_cli() {
  env -u DREAM_OTP_ROOT DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1 \
    "$DREAM_BIN" erl -noshell -eval 'halt(0).'
}

run_embedded_cli_image_disabled() {
  env -u DREAM_OTP_ROOT -u DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE \
    "$DREAM_BIN" erl -noshell -eval 'halt(0).'
}

run_disk_cli() {
  env -u DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE DREAM_OTP_ROOT="$OTP_ROOT" \
    "$DREAM_BIN" erl -noshell -eval 'halt(0).'
}

run_otp_cli() {
  mise exec -- erl -noshell -eval 'halt(0).'
}

run_erlang_short_tool() {
  env -u DREAM_OTP_ROOT DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1 \
    "$DREAM_BIN" escript "$ERLANG_PROBE"
}

run_erlang_short_tool_image_disabled() {
  env -u DREAM_OTP_ROOT -u DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE \
    "$DREAM_BIN" escript "$ERLANG_PROBE"
}

run_elixir_short_tool() {
  env -u DREAM_OTP_ROOT -u DREAM_ELIXIR_ROOT \
    DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1 \
    "$DREAM_BIN" elixir -e 'IO.write(:ok)'
}

run_elixir_short_tool_image_disabled() {
  env -u DREAM_OTP_ROOT -u DREAM_ELIXIR_ROOT \
    -u DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE \
    "$DREAM_BIN" elixir -e 'IO.write(:ok)'
}

run_gleam_short_tool() {
  (cd "$GLEAM_PROJECT" && env -u DREAM_OTP_ROOT \
    DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1 \
    PATH="$COMPAT_DIR:$PATH" "$GLEAM_BIN" run --no-print-progress)
}

run_gleam_short_tool_image_disabled() {
  (cd "$GLEAM_PROJECT" && env -u DREAM_OTP_ROOT \
    -u DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE \
    PATH="$COMPAT_DIR:$PATH" "$GLEAM_BIN" run --no-print-progress)
}

# One untimed invocation of each side keeps first-use filesystem and language
# setup out of the paired medians. The fixture digest and this policy are part
# of report provenance.
env -u DREAM_OTP_ROOT DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1 \
  "$DREAM_BIN" escript "$ERLANG_PROBE" >/dev/null 2>&1 \
  || fail "Erlang short-tooling warmup failed"
env -u DREAM_OTP_ROOT -u DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE \
  "$DREAM_BIN" escript "$ERLANG_PROBE" >/dev/null 2>&1 \
  || fail "image-disabled Erlang short-tooling warmup failed"
env -u DREAM_OTP_ROOT -u DREAM_ELIXIR_ROOT \
  DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1 \
  "$DREAM_BIN" elixir -e 'IO.write(:ok)' >/dev/null 2>&1 \
  || fail "Elixir short-tooling warmup failed"
env -u DREAM_OTP_ROOT -u DREAM_ELIXIR_ROOT \
  -u DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE \
  "$DREAM_BIN" elixir -e 'IO.write(:ok)' >/dev/null 2>&1 \
  || fail "image-disabled Elixir short-tooling warmup failed"
run_gleam_short_tool >/dev/null 2>&1 || fail "Gleam short-tooling warmup failed"
run_gleam_short_tool_image_disabled >/dev/null 2>&1 \
  || fail "image-disabled Gleam short-tooling warmup failed"

echo "perf-cold-start: measuring AB/BA paired wall rows ($REPS samples per side)..." >&2
: >"$WALL_SAMPLES" || fail "cannot create wall sample file"
WALL_SEQUENCE=0
measure_wall_pair embedded_cli_erl_halt run_embedded_cli \
  embedded_cli_erl_halt_image_disabled run_embedded_cli_image_disabled \
  || fail "embedded CLI paired wall-clock measurement failed"
measure_wall_pair erlang_escript_short run_erlang_short_tool \
  erlang_escript_short_image_disabled run_erlang_short_tool_image_disabled \
  || fail "Erlang short-tooling paired measurement failed"
measure_wall_pair elixir_eval_short run_elixir_short_tool \
  elixir_eval_short_image_disabled run_elixir_short_tool_image_disabled \
  || fail "Elixir short-tooling paired measurement failed"
measure_wall_pair gleam_run_warm run_gleam_short_tool \
  gleam_run_warm_image_disabled run_gleam_short_tool_image_disabled \
  || fail "Gleam short-tooling paired measurement failed"
measure_wall_single disk_cli_erl_halt run_disk_cli \
  || fail "disk CLI wall-clock measurement failed"
measure_wall_single otp_cli_erl_halt run_otp_cli \
  || fail "OTP CLI wall-clock measurement failed"
stop_monotonic_clock || fail "monotonic clock helper failed"

python3 "$REPORT_PY" add-wall --report "$DIAGNOSTIC_REPORT" \
  --samples-file "$WALL_SAMPLES" \
  --require-pair embedded_cli_erl_halt \
  --require-pair erlang_escript_short \
  --require-pair elixir_eval_short \
  --require-pair gleam_run_warm >"$WALL_REPORT" \
  || fail "cannot add wall-clock rows to report"

if [ "$FULL_EVIDENCE" = 1 ]; then
  ENABLED_PERF="$SCRATCH/image-enabled-perf.csv"
  DISABLED_PERF="$SCRATCH/image-disabled-perf.csv"
  ENABLED_RESOURCES="$SCRATCH/image-enabled-resources.json"
  DISABLED_RESOURCES="$SCRATCH/image-disabled-resources.json"
  PERF_EVENTS='instructions:u,cycles:u,task-clock:u'
  echo "perf-cold-start: recording optional paired counters and resources..." >&2
  perf stat -x, -r "$REPS" -e "$PERF_EVENTS" -o "$ENABLED_PERF" -- \
    env -u DREAM_OTP_ROOT DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1 \
    "$DREAM_BIN" erl -noshell -eval 'halt(0).' \
    >/dev/null 2>&1 || fail "image-enabled perf stat failed"
  perf stat -x, -r "$REPS" -e "$PERF_EVENTS" -o "$DISABLED_PERF" -- \
    env -u DREAM_OTP_ROOT -u DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE \
    "$DREAM_BIN" erl -noshell -eval 'halt(0).' \
    >/dev/null 2>&1 || fail "image-disabled perf stat failed"

  measure_resources() {
    local output="$1"
    shift
    python3 - "$REPS" "$output" "$@" <<'PYEOF'
import json, resource, statistics, subprocess, sys, time
repetitions = int(sys.argv[1])
output = sys.argv[2]
command = sys.argv[3:]
wall = []
minor = []
major = []
max_rss = 0
for _ in range(repetitions):
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    started = time.monotonic_ns()
    completed = subprocess.run(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    elapsed = time.monotonic_ns() - started
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    if completed.returncode != 0:
        raise SystemExit(f"resource subject exited {completed.returncode}")
    wall.append(elapsed / 1_000_000)
    minor.append(after.ru_minflt - before.ru_minflt)
    major.append(after.ru_majflt - before.ru_majflt)
    max_rss = max(max_rss, after.ru_maxrss)
summary = {
    "repetitions": repetitions,
    "wall_ms_median": statistics.median(wall),
    "minor_faults_median": statistics.median(minor),
    "major_faults_median": statistics.median(major),
    "max_rss_kb": max_rss,
}
with open(output, "w", encoding="utf-8") as target:
    json.dump(summary, target, sort_keys=True, separators=(",", ":"))
PYEOF
  }
  measure_resources "$ENABLED_RESOURCES" env -u DREAM_OTP_ROOT \
    DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1 \
    "$DREAM_BIN" erl -noshell -eval 'halt(0).' \
    || fail "image-enabled resource measurement failed"
  measure_resources "$DISABLED_RESOURCES" env -u DREAM_OTP_ROOT \
    -u DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE \
    "$DREAM_BIN" erl -noshell -eval 'halt(0).' \
    || fail "image-disabled resource measurement failed"

  python3 "$REPORT_PY" add-full-evidence --report "$WALL_REPORT" \
    --enabled-perf "$ENABLED_PERF" --disabled-perf "$DISABLED_PERF" \
    --enabled-resources "$ENABLED_RESOURCES" \
    --disabled-resources "$DISABLED_RESOURCES" >"$FINAL_REPORT" \
    || fail "cannot add full evidence to report"
else
  cp "$WALL_REPORT" "$FINAL_REPORT" || fail "cannot finalize report"
fi

report_value() {
  python3 "$REPORT_PY" value --report "$FINAL_REPORT" --row "$1" --precision "$2"
}

SCHED_INIT_MS="$(report_value cold_start/scheduler_init 3)" || fail "missing scheduler row"
KERNEL_BOOT_MS="$(report_value cold_start/kernel_boot_to_ready 1)" || fail "missing kernel row"
DISK_BOOT_MS="$(report_value cold_start_integrated/disk_otp_boot_to_ready 1)" \
  || fail "missing integrated disk row"
BUNDLE_MS="$(report_value cold_start_integrated/embedded_otp_bundle_construct 3)" \
  || fail "missing bundle row"
EMBEDDED_BOOT_MS="$(report_value cold_start_integrated/embedded_otp_boot_to_ready 1)" \
  || fail "missing integrated embedded row"
EMBEDDED_DISABLED_BOOT_MS="$(report_value cold_start_integrated/embedded_otp_boot_to_ready_image_disabled 1)" \
  || fail "missing integrated image-disabled row"
EMBEDDED_CLI_MS="$(report_value embedded_cli_erl_halt 3)" \
  || fail "missing embedded CLI wall row"
EMBEDDED_DISABLED_CLI_MS="$(report_value embedded_cli_erl_halt_image_disabled 3)" \
  || fail "missing image-disabled embedded CLI wall row"
DISK_CLI_MS="$(report_value disk_cli_erl_halt 3)" \
  || fail "missing disk CLI wall row"
OTP_CLI_MS="$(report_value otp_cli_erl_halt 3)" \
  || fail "missing OTP CLI wall row"
ERLANG_TOOL_MS="$(report_value erlang_escript_short 3)" \
  || fail "missing Erlang short-tooling wall row"
ERLANG_TOOL_DISABLED_MS="$(report_value erlang_escript_short_image_disabled 3)" \
  || fail "missing image-disabled Erlang short-tooling wall row"
ELIXIR_TOOL_MS="$(report_value elixir_eval_short 3)" \
  || fail "missing Elixir short-tooling wall row"
ELIXIR_TOOL_DISABLED_MS="$(report_value elixir_eval_short_image_disabled 3)" \
  || fail "missing image-disabled Elixir short-tooling wall row"
GLEAM_TOOL_MS="$(report_value gleam_run_warm 3)" \
  || fail "missing Gleam short-tooling wall row"
GLEAM_TOOL_DISABLED_MS="$(report_value gleam_run_warm_image_disabled 3)" \
  || fail "missing image-disabled Gleam short-tooling wall row"

BAR_MS=100.0
VERDICT="$(awk -v v="$KERNEL_BOOT_MS" -v bar="$BAR_MS" \
  'BEGIN { if (v+0 < bar+0) print "PASS"; else print "FAIL" }')"

echo
echo "perf-cold-start: Class-4 cold-start measurement"
echo "  DREAM binary : $DREAM_BIN"
echo "  OTP input    : $OTP_VERSION ($OTP_ROOT)"
echo "  ZIP policy   : $OTP_ZIP_POLICY"
echo "  host         : $HOST, $(nproc) CPUs"
echo "  clean guard  : REQUIRE_CLEAN=$REQUIRE_CLEAN"
echo
echo "--- Historical low-level Criterion (bar boundary unchanged) ---"
echo "  cold_start/scheduler_init         : $SCHED_INIT_MS ms"
echo "  cold_start/kernel_boot_to_ready   : $KERNEL_BOOT_MS ms"
echo "  Bar                               : <${BAR_MS} ms"
echo "  Verdict                           : $VERDICT"
echo
echo "--- Integrated public Vm::start_blocking boundary (informational) ---"
echo "  disk_otp_boot_to_ready            : $DISK_BOOT_MS ms"
echo "  embedded_otp_bundle_construct     : $BUNDLE_MS ms"
echo "  embedded_otp_boot_to_ready        : $EMBEDDED_BOOT_MS ms"
echo "  embedded_otp_boot_image_disabled  : $EMBEDDED_DISABLED_BOOT_MS ms"
echo
echo "--- Process wall-clock (informational; AB/BA pairs retain raw observations + MAD) ---"
echo "  embedded_cli_erl_halt             : $EMBEDDED_CLI_MS ms (median of $REPS)"
echo "  embedded_cli_image_disabled       : $EMBEDDED_DISABLED_CLI_MS ms (median of $REPS)"
echo "  disk_cli_erl_halt                 : $DISK_CLI_MS ms (median of $REPS)"
echo "  otp_cli_erl_halt                  : $OTP_CLI_MS ms (median of $REPS)"
echo "  erlang_escript_short              : $ERLANG_TOOL_MS ms (median of $REPS)"
echo "  erlang_escript_image_disabled     : $ERLANG_TOOL_DISABLED_MS ms (median of $REPS)"
echo "  elixir_eval_short                 : $ELIXIR_TOOL_MS ms (median of $REPS)"
echo "  elixir_eval_image_disabled        : $ELIXIR_TOOL_DISABLED_MS ms (median of $REPS)"
echo "  gleam_run_warm                    : $GLEAM_TOOL_MS ms (median of $REPS)"
echo "  gleam_run_warm_image_disabled     : $GLEAM_TOOL_DISABLED_MS ms (median of $REPS)"
echo
echo "--- Canonical JSON report ---"
cat "$FINAL_REPORT"
echo

if [ -n "$REPORT_OUT" ]; then
  cp "$FINAL_REPORT" "$REPORT_OUT" || fail "cannot write REPORT_OUT=$REPORT_OUT"
  echo "perf-cold-start: wrote report to $REPORT_OUT"
fi

if [ "$VERDICT" = "PASS" ]; then
  echo "perf-cold-start: PASS -- historical kernel row ${KERNEL_BOOT_MS}ms < ${BAR_MS}ms."
  exit 0
fi

echo "perf-cold-start: FAIL -- historical kernel row ${KERNEL_BOOT_MS}ms >= ${BAR_MS}ms." >&2
echo "  Re-run on a quiescent host before treating a host-sensitive miss as a regression." >&2
exit 1
