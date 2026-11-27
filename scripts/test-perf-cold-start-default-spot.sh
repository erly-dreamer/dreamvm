#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
HARNESS="$ROOT/scripts/perf-cold-start.sh"
SPOT="$ROOT/scripts/perf-cold-start-default-spot.sh"
SNAPSHOT_LIB="$ROOT/scripts/perf-cold-start-snapshot.sh"

plan="$(DREAMVM_EMBED_OTP_ROOT=/hostile/root \
  DREAMVM_EMBED_OTP_ARCHIVE=/hostile/archive.zip \
  DREAMVM_EMBED_OTP_ZIP_POLICY=deflated \
  PRODUCTION_DEFAULT_SPOT=1 PRODUCTION_DEFAULT_SPOT_DRY_RUN=1 \
  REPS=10 "$HARNESS")"
PLAN="$plan" python3 - <<'PYEOF'
import json, os
plan = json.loads(os.environ["PLAN"])
assert plan == {
    "criterion_rows": [
        "cold_start_integrated/embedded_otp_boot_to_ready_image_disabled"
    ],
    "env_unset": [
        "DREAMVM_EMBED_OTP_ROOT",
        "DREAMVM_EMBED_OTP_ARCHIVE",
        "DREAMVM_EMBED_OTP_ZIP_POLICY",
    ],
    "full_evidence": [
        "instructions",
        "cycles",
        "task-clock",
        "minor_faults",
        "major_faults",
        "peak_rss",
    ],
    "mode": "production_default_spot",
    "process_rows": ["embedded_cli_erl_halt_production_default"],
    "repetitions": 10,
    "scrubbed_environment": {
        "DREAMVM_EMBED_OTP_ROOT": None,
        "DREAMVM_EMBED_OTP_ARCHIVE": None,
        "DREAMVM_EMBED_OTP_ZIP_POLICY": None,
    },
    "wall_order": "sequential repetitions 1..10",
}
PYEOF

scratch="$(mktemp -d)"
cleanup() { rm -rf "$scratch"; }
trap cleanup EXIT
# shellcheck source=perf-cold-start-snapshot.sh
source "$SNAPSHOT_LIB"
built="$scratch/release-dreamvm"
snapshot="$scratch/dreamvm-production"
printf '#!/usr/bin/env bash\nprintf "ordinary-production\\n"\n' >"$built"
chmod +x "$built"
identity="$(snapshot_cold_start_executable "$built" "$snapshot")"
printf '#!/usr/bin/env bash\nprintf "mutated-by-bench\\n"\n' >"$built"
chmod +x "$built"
[ "$("$snapshot")" = "ordinary-production" ]
[ "$("$built")" = "mutated-by-bench" ]
IDENTITY="$identity" BUILT="$built" SNAPSHOT="$snapshot" python3 - <<'PYEOF'
import hashlib, json, os, pathlib
identity = json.loads(os.environ["IDENTITY"])
built = identity["built_binary"]
measured = identity["measured_binary"]
assert built["path"] == str(pathlib.Path(os.environ["BUILT"]).resolve())
assert measured["path"] == str(pathlib.Path(os.environ["SNAPSHOT"]).resolve())
assert built["sha256"] == measured["sha256"]
assert built["bytes"] == measured["bytes"]
current_built = pathlib.Path(os.environ["BUILT"]).read_bytes()
assert hashlib.sha256(current_built).hexdigest() != measured["sha256"]
PYEOF

for name in DREAMVM_EMBED_OTP_ROOT DREAMVM_EMBED_OTP_ARCHIVE \
  DREAMVM_EMBED_OTP_ZIP_POLICY; do
  rg -q "$name" "$SPOT"
done
rg -q 'perf stat -x, -r 10' "$SPOT"
rg -q 'for repetition in \$\(seq 1 10\)' "$SPOT"
rg -q 'spot-add-binary-verification' "$SPOT"
rg -q 'SNAPSHOT_DREAM_BIN="\$SCRATCH/dreamvm-production"' "$SPOT"
rg -q 'DREAMVM_BIN="\$\(realpath -e "\$SNAPSHOT_DREAM_BIN"\)"' "$SPOT"
rg -q -- '--binary "\$DREAMVM_BIN"' "$SPOT"
if rg -n '^DREAMVM_BIN="\$TARGET_DIR/release/dreamvm"' "$SPOT"; then
  echo "production commands must not use the mutable top-level release binary" >&2
  exit 1
fi

echo "test-perf-cold-start-default-spot: ok"
