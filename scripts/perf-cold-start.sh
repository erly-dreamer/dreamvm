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
#   REPORT_OUT=/path/to/report.json scripts/perf-cold-start.sh
#
# `REPORT_OUT` is optional. The canonical JSON report is always printed and
# contains exact row names plus archive, binary, toolchain, source, and host
# provenance. This rig needs Criterion and the pinned language toolchain, but
# it does not need perf-event privileges unless `FULL_EVIDENCE=1` requests the
# paired instructions, cycles, task-clock, page-fault, and peak-RSS evidence.

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
REPORT_PY="$SCRIPT_DIR/perf_cold_start_report.py"
REPS="${REPS:-10}"
REPORT_OUT="${REPORT_OUT:-}"
OTP_ZIP_POLICY="${OTP_ZIP_POLICY:-deflated}"
FULL_EVIDENCE="${FULL_EVIDENCE:-0}"

fail() { echo "perf-cold-start: $*" >&2; exit 1; }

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
if [ "$FULL_EVIDENCE" = 1 ]; then
  command -v perf >/dev/null 2>&1 || fail "FULL_EVIDENCE=1 requires perf"
fi
case "$OTP_ZIP_POLICY" in
  deflated|boot-beams-stored) ;;
  *) fail "OTP_ZIP_POLICY must be deflated or boot-beams-stored" ;;
esac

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
trap 'rm -rf "$SCRATCH"' EXIT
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
if [ -z "$(cd "$ROOT" && git status --porcelain)" ]; then
  GIT_DIRTY=false
else
  GIT_DIRTY=true
fi
CARGO_VERSION="$(cargo --version)" || fail "cannot read cargo version"
RUSTC_VERSION="$(rustc --version)" || fail "cannot read rustc version"
HOST="$(uname -srm)"

SUBJECT_JSON="$(python3 - \
  "$GIT_REVISION" "$GIT_DIRTY" "$OTP_ROOT" "$OTP_PIN" "$OTP_REL" "$OTP_VERSION" \
  "$CARGO_VERSION" "$RUSTC_VERSION" "$HOST" "$REPS" "$DREAM_BIN" \
  "$OTP_ZIP_POLICY" "$FULL_EVIDENCE" "$GLEAM_BIN" "$GLEAM_VERSION" \
  "$TOOLING_FIXTURE_SHA256" <<'PYEOF'
import hashlib, json, os, pathlib, sys
(
    revision, dirty, otp_root, otp_pin, otp_release, otp_version,
    cargo, rustc, host, reps, binary, otp_zip_policy, full_evidence,
    gleam_binary, gleam_version, tooling_fixture_sha256,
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
    "criterion_profile": "bench",
    "integrated_features": ["unsafe-arena", "embedded-otp"],
    "integrated_default_features": False,
    "wall_repetitions": int(reps),
    "full_evidence": full_evidence == "1",
    "otp_zip_policy": otp_zip_policy,
    "dream_binary": str(binary_path),
    "dream_binary_sha256": digest,
    "dream_binary_bytes": binary_path.stat().st_size,
    "short_tooling": {
        "fixture_sha256": tooling_fixture_sha256,
        "gleam_binary": gleam_binary,
        "gleam_binary_sha256": hashlib.sha256(pathlib.Path(gleam_binary).read_bytes()).hexdigest(),
        "gleam_version": gleam_version,
        "warmup": "dependency-free Gleam build once, then one untimed enabled and disabled invocation per workload",
    },
    "commands": {
        "low_level": "cargo bench -p dreamvm --bench cold_start",
        "release_build": f"DREAM_EMBED_OTP_ZIP_POLICY={otp_zip_policy} cargo build --release -p dreamvm-cli",
        "integrated": f"DREAM_EMBED_OTP_ZIP_POLICY={otp_zip_policy} cargo bench -p dreamvm-cli --bench embedded_cold_start --no-default-features --features unsafe-arena,embedded-otp",
        "embedded_cli": "env -u DREAM_OTP_ROOT dreamvm erl -noshell -eval halt(0).",
        "embedded_cli_image_disabled": "env -u DREAM_OTP_ROOT DREAMVM_INTERNAL_DISABLE_OTP_BOOT_IMAGE=1 dreamvm erl -noshell -eval halt(0).",
        "disk_cli": "env DREAM_OTP_ROOT=<pinned-root> dreamvm erl -noshell -eval halt(0).",
        "otp_cli": "mise exec -- erl -noshell -eval halt(0).",
        "erlang_escript_short": "env -u DREAM_OTP_ROOT dreamvm escript <fixture>",
        "erlang_escript_short_image_disabled": "env -u DREAM_OTP_ROOT DREAMVM_INTERNAL_DISABLE_OTP_BOOT_IMAGE=1 dreamvm escript <fixture>",
        "elixir_eval_short": "env -u DREAM_OTP_ROOT -u DREAM_ELIXIR_ROOT dreamvm elixir -e IO.write(:ok)",
        "elixir_eval_short_image_disabled": "env -u DREAM_OTP_ROOT -u DREAM_ELIXIR_ROOT DREAMVM_INTERNAL_DISABLE_OTP_BOOT_IMAGE=1 dreamvm elixir -e IO.write(:ok)",
        "gleam_run_warm": "env -u DREAM_OTP_ROOT PATH=<same-binary-compat>:$PATH gleam run --no-print-progress",
        "gleam_run_warm_image_disabled": "env -u DREAM_OTP_ROOT DREAMVM_INTERNAL_DISABLE_OTP_BOOT_IMAGE=1 PATH=<same-binary-compat>:$PATH gleam run --no-print-progress",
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
env -u DREAM_OTP_ROOT \
  DREAM_LOG="$TRACE_FILTER" DREAM_LOG_FORMAT=json DREAM_LOG_FILE="$ENABLED_LOG" \
  "$DREAM_BIN" erl -noshell -eval 'halt(0).' >/dev/null 2>&1 \
  || fail "image-enabled diagnostic boot failed"
env -u DREAM_OTP_ROOT \
  DREAMVM_INTERNAL_DISABLE_OTP_BOOT_IMAGE=1 \
  DREAM_LOG="$TRACE_FILTER" DREAM_LOG_FORMAT=json DREAM_LOG_FILE="$DISABLED_LOG" \
  "$DREAM_BIN" erl -noshell -eval 'halt(0).' >/dev/null 2>&1 \
  || fail "image-disabled diagnostic boot failed"
python3 "$REPORT_PY" add-diagnostics --report "$BASE_REPORT" \
  --enabled-log "$ENABLED_LOG" --disabled-log "$DISABLED_LOG" \
  >"$DIAGNOSTIC_REPORT" || fail "cannot add admission diagnostics to report"

ns_to_ms() { awk -v ns="$1" 'BEGIN { printf "%.1f", ns / 1000000.0 }'; }

median_wall_ms() {
  local label="$1"
  shift
  local samples=() i start end
  for ((i = 0; i < REPS; i++)); do
    start="$(date +%s%N)" || return 1
    if ! "$@" >/dev/null 2>&1; then
      echo "perf-cold-start: $label sample $((i + 1)) failed" >&2
      return 1
    fi
    end="$(date +%s%N)" || return 1
    samples+=("$((end - start))")
  done
  local median_ns
  median_ns="$(printf '%s\n' "${samples[@]}" | sort -n | awk '
    { a[NR] = $1 }
    END {
      n = NR
      if (n % 2 == 1) { print a[(n+1)/2] }
      else            { print int((a[n/2]+a[n/2+1])/2) }
    }')" || return 1
  ns_to_ms "$median_ns"
}

run_gleam_short_tool() {
  (cd "$GLEAM_PROJECT" && env -u DREAM_OTP_ROOT \
    PATH="$COMPAT_DIR:$PATH" "$GLEAM_BIN" run --no-print-progress)
}

run_gleam_short_tool_image_disabled() {
  (cd "$GLEAM_PROJECT" && env -u DREAM_OTP_ROOT \
    DREAMVM_INTERNAL_DISABLE_OTP_BOOT_IMAGE=1 \
    PATH="$COMPAT_DIR:$PATH" "$GLEAM_BIN" run --no-print-progress)
}

# One untimed invocation of each side keeps first-use filesystem and language
# setup out of the paired medians. The fixture digest and this policy are part
# of report provenance.
env -u DREAM_OTP_ROOT "$DREAM_BIN" escript "$ERLANG_PROBE" >/dev/null 2>&1 \
  || fail "Erlang short-tooling warmup failed"
env -u DREAM_OTP_ROOT DREAMVM_INTERNAL_DISABLE_OTP_BOOT_IMAGE=1 \
  "$DREAM_BIN" escript "$ERLANG_PROBE" >/dev/null 2>&1 \
  || fail "image-disabled Erlang short-tooling warmup failed"
env -u DREAM_OTP_ROOT -u DREAM_ELIXIR_ROOT \
  "$DREAM_BIN" elixir -e 'IO.write(:ok)' >/dev/null 2>&1 \
  || fail "Elixir short-tooling warmup failed"
env -u DREAM_OTP_ROOT -u DREAM_ELIXIR_ROOT \
  DREAMVM_INTERNAL_DISABLE_OTP_BOOT_IMAGE=1 \
  "$DREAM_BIN" elixir -e 'IO.write(:ok)' >/dev/null 2>&1 \
  || fail "image-disabled Elixir short-tooling warmup failed"
run_gleam_short_tool >/dev/null 2>&1 || fail "Gleam short-tooling warmup failed"
run_gleam_short_tool_image_disabled >/dev/null 2>&1 \
  || fail "image-disabled Gleam short-tooling warmup failed"

echo "perf-cold-start: measuring explicit enabled, disabled, disk, and OTP wall rows ($REPS each)..." >&2
EMBEDDED_CLI_MS="$(median_wall_ms embedded_cli_erl_halt \
  env -u DREAM_OTP_ROOT "$DREAM_BIN" erl -noshell -eval 'halt(0).')" \
  || fail "embedded CLI wall-clock measurement failed"
EMBEDDED_DISABLED_CLI_MS="$(median_wall_ms embedded_cli_erl_halt_image_disabled \
  env -u DREAM_OTP_ROOT DREAMVM_INTERNAL_DISABLE_OTP_BOOT_IMAGE=1 \
  "$DREAM_BIN" erl -noshell -eval 'halt(0).')" \
  || fail "image-disabled embedded CLI wall-clock measurement failed"
DISK_CLI_MS="$(median_wall_ms disk_cli_erl_halt \
  env DREAM_OTP_ROOT="$OTP_ROOT" "$DREAM_BIN" erl -noshell -eval 'halt(0).')" \
  || fail "disk CLI wall-clock measurement failed"
OTP_CLI_MS="$(median_wall_ms otp_cli_erl_halt \
  mise exec -- erl -noshell -eval 'halt(0).')" \
  || fail "OTP CLI wall-clock measurement failed"
ERLANG_TOOL_MS="$(median_wall_ms erlang_escript_short \
  env -u DREAM_OTP_ROOT "$DREAM_BIN" escript "$ERLANG_PROBE")" \
  || fail "Erlang short-tooling measurement failed"
ERLANG_TOOL_DISABLED_MS="$(median_wall_ms erlang_escript_short_image_disabled \
  env -u DREAM_OTP_ROOT DREAMVM_INTERNAL_DISABLE_OTP_BOOT_IMAGE=1 \
  "$DREAM_BIN" escript "$ERLANG_PROBE")" \
  || fail "image-disabled Erlang short-tooling measurement failed"
ELIXIR_TOOL_MS="$(median_wall_ms elixir_eval_short \
  env -u DREAM_OTP_ROOT -u DREAM_ELIXIR_ROOT \
  "$DREAM_BIN" elixir -e 'IO.write(:ok)')" \
  || fail "Elixir short-tooling measurement failed"
ELIXIR_TOOL_DISABLED_MS="$(median_wall_ms elixir_eval_short_image_disabled \
  env -u DREAM_OTP_ROOT -u DREAM_ELIXIR_ROOT \
  DREAMVM_INTERNAL_DISABLE_OTP_BOOT_IMAGE=1 \
  "$DREAM_BIN" elixir -e 'IO.write(:ok)')" \
  || fail "image-disabled Elixir short-tooling measurement failed"
GLEAM_TOOL_MS="$(median_wall_ms gleam_run_warm run_gleam_short_tool)" \
  || fail "Gleam short-tooling measurement failed"
GLEAM_TOOL_DISABLED_MS="$(median_wall_ms gleam_run_warm_image_disabled \
  run_gleam_short_tool_image_disabled)" \
  || fail "image-disabled Gleam short-tooling measurement failed"

python3 "$REPORT_PY" add-wall --report "$DIAGNOSTIC_REPORT" \
  --row "embedded_cli_erl_halt=$EMBEDDED_CLI_MS" \
  --row "embedded_cli_erl_halt_image_disabled=$EMBEDDED_DISABLED_CLI_MS" \
  --row "disk_cli_erl_halt=$DISK_CLI_MS" \
  --row "otp_cli_erl_halt=$OTP_CLI_MS" \
  --row "erlang_escript_short=$ERLANG_TOOL_MS" \
  --row "erlang_escript_short_image_disabled=$ERLANG_TOOL_DISABLED_MS" \
  --row "elixir_eval_short=$ELIXIR_TOOL_MS" \
  --row "elixir_eval_short_image_disabled=$ELIXIR_TOOL_DISABLED_MS" \
  --row "gleam_run_warm=$GLEAM_TOOL_MS" \
  --row "gleam_run_warm_image_disabled=$GLEAM_TOOL_DISABLED_MS" \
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
    env -u DREAM_OTP_ROOT "$DREAM_BIN" erl -noshell -eval 'halt(0).' \
    >/dev/null 2>&1 || fail "image-enabled perf stat failed"
  perf stat -x, -r "$REPS" -e "$PERF_EVENTS" -o "$DISABLED_PERF" -- \
    env -u DREAM_OTP_ROOT DREAMVM_INTERNAL_DISABLE_OTP_BOOT_IMAGE=1 \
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
    "$DREAM_BIN" erl -noshell -eval 'halt(0).' \
    || fail "image-enabled resource measurement failed"
  measure_resources "$DISABLED_RESOURCES" env -u DREAM_OTP_ROOT \
    DREAMVM_INTERNAL_DISABLE_OTP_BOOT_IMAGE=1 \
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

BAR_MS=100.0
VERDICT="$(awk -v v="$KERNEL_BOOT_MS" -v bar="$BAR_MS" \
  'BEGIN { if (v+0 < bar+0) print "PASS"; else print "FAIL" }')"

echo
echo "perf-cold-start: Class-4 cold-start measurement"
echo "  DREAM binary : $DREAM_BIN"
echo "  OTP input    : $OTP_VERSION ($OTP_ROOT)"
echo "  ZIP policy   : $OTP_ZIP_POLICY"
echo "  host         : $HOST, $(nproc) CPUs"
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
echo "--- Process wall-clock (informational; explicit source) ---"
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
