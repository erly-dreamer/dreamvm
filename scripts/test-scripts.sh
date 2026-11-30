#!/usr/bin/env bash
# Run the fast self-tests of the repository's shell and Python tooling. The
# compiler-fixture probe test is separate (`just test-perf-compiler-fixtures`)
# because it starts Elixir.

set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

bash scripts/test-strict-and-sweep.sh
bash scripts/test-worktree-cargo-target.sh
python3 -B scripts/test_perf_app_latency_verdict.py >/dev/null
echo "script tests: ok"
