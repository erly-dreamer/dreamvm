#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
HARNESS="$ROOT/scripts/perf-cold-start.sh"
SPOT="$ROOT/scripts/perf-cold-start-default-spot.sh"
SNAPSHOT_LIB="$ROOT/scripts/perf-cold-start-snapshot.sh"

plan="$(DREAM_EMBED_OTP_ROOT=/hostile/root \
  DREAM_EMBED_OTP_ARCHIVE=/hostile/archive.zip \
  DREAM_EMBED_OTP_BOOT_IMAGE=/hostile/image.bin \
  DREAM_EMBED_OTP_ZIP_POLICY=deflated \
  DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1 \
  PRODUCTION_DEFAULT_SPOT=1 PRODUCTION_DEFAULT_SPOT_DRY_RUN=1 \
  REPS=10 "$HARNESS")"
PLAN="$plan" python3 - <<'PYEOF'
import json, os
plan = json.loads(os.environ["PLAN"])
assert plan == {
    "classified_policy": "boot-beams-stored",
    "criterion_rows": [
        "cold_start_integrated/embedded_otp_boot_to_ready_image_disabled"
    ],
    "env_unset": [
        "DREAM_EMBED_OTP_ROOT",
        "DREAM_EMBED_OTP_ARCHIVE",
        "DREAM_EMBED_OTP_BOOT_IMAGE",
        "DREAM_EMBED_OTP_ZIP_POLICY",
        "DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE",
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
    "runs_image_enabled": False,
    "scrubbed_environment": {
        "DREAM_EMBED_OTP_ROOT": None,
        "DREAM_EMBED_OTP_ARCHIVE": None,
        "DREAM_EMBED_OTP_BOOT_IMAGE": None,
        "DREAM_EMBED_OTP_ZIP_POLICY": None,
        "DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE": None,
    },
    "selector": None,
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

if rg -n 'DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1' "$SPOT"; then
  echo "spot helper must never enable the BootImage" >&2
  exit 1
fi
for name in DREAM_EMBED_OTP_ROOT DREAM_EMBED_OTP_ARCHIVE \
  DREAM_EMBED_OTP_BOOT_IMAGE DREAM_EMBED_OTP_ZIP_POLICY \
  DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE; do
  rg -q "$name" "$SPOT"
done
rg -q 'perf stat -x, -r 10' "$SPOT"
rg -q 'for repetition in \$\(seq 1 10\)' "$SPOT"
rg -q 'spot-add-binary-verification' "$SPOT"
rg -q 'SNAPSHOT_DREAM_BIN="\$SCRATCH/dreamvm-production"' "$SPOT"
rg -q 'DREAM_BIN="\$\(realpath -e "\$SNAPSHOT_DREAM_BIN"\)"' "$SPOT"
rg -q -- '--binary "\$DREAM_BIN"' "$SPOT"
if rg -n '^DREAM_BIN="\$TARGET_DIR/release/dreamvm"' "$SPOT"; then
  echo "production commands must not use the mutable top-level release binary" >&2
  exit 1
fi

echo "test-perf-cold-start-default-spot: ok"
