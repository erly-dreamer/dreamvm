#!/usr/bin/env bash
# Shared executable-snapshot primitive for the production-default cold-start rig.

snapshot_cold_start_executable() {
  local source="$1"
  local destination="$2"

  python3 - "$source" "$destination" <<'PYEOF'
import hashlib, json, os, pathlib, shutil, sys

source = pathlib.Path(sys.argv[1]).resolve(strict=True)
destination = pathlib.Path(sys.argv[2])
if destination.exists():
    raise SystemExit(f"snapshot destination already exists: {destination}")
if not source.is_file() or not os.access(source, os.X_OK):
    raise SystemExit(f"snapshot source is not an executable file: {source}")

shutil.copy2(source, destination)
snapshot = destination.resolve(strict=True)
if not os.access(snapshot, os.X_OK):
    raise SystemExit(f"snapshot did not preserve executable mode: {snapshot}")

def identity(path):
    payload = path.read_bytes()
    return {
        "path": str(path),
        "sha256": hashlib.sha256(payload).hexdigest(),
        "bytes": path.stat().st_size,
    }

built = identity(source)
measured = identity(snapshot)
if built["sha256"] != measured["sha256"] or built["bytes"] != measured["bytes"]:
    raise SystemExit("production executable snapshot does not match the built binary")
print(json.dumps(
    {"built_binary": built, "measured_binary": measured},
    sort_keys=True,
    separators=(",", ":"),
))
PYEOF
}
