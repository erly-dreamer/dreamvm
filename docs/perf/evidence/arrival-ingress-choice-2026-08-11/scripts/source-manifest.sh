#!/usr/bin/env bash
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"
find Cargo.toml Cargo.lock src tests scripts -type f -print0 \
  | sort -z \
  | xargs -0 sha256sum

