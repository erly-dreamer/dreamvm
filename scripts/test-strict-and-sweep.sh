#!/usr/bin/env bash
# Synthetic tests for strict-test.sh and sweep.sh failure handling.

set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
strict="${script_dir}/strict-test.sh"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

expect_exit() {
    local label="$1" want="$2"
    shift 2
    local got=0
    "$@" >"$scratch/out" 2>&1 || got=$?
    [[ $got -eq $want ]] || {
        cat "$scratch/out" >&2
        fail "${label}: exit ${got}, wanted ${want}"
    }
}

expect_exit "plain pass" 0 "$strict" echo ok
expect_exit "skip marker" 1 "$strict" echo "SKIP: no epmd"

# An output capture that fails must fail the run even when the command passed.
fakebin="${scratch}/fakebin"
mkdir -p "$fakebin"
printf '#!/usr/bin/env bash\ncat >/dev/null\nexit 1\n' >"$fakebin/tee"
chmod +x "$fakebin/tee"
PATH="$fakebin:$PATH" expect_exit "tee failure" 1 "$strict" echo ok
grep -q "output capture failed" "$scratch/out" || fail "tee failure not named"
rm "$fakebin/tee"

# A scanner error is not a clean scan.
printf '#!/usr/bin/env bash\nexit 2\n' >"$fakebin/grep"
chmod +x "$fakebin/grep"
PATH="$fakebin:$PATH" expect_exit "grep failure" 1 "$strict" echo ok
grep -q "could not scan" "$scratch/out" || fail "grep failure not named"
rm "$fakebin/grep"

# A failing pipeline stage fails a sweep step.
cat >"$scratch/sweep-probe.sh" <<EOS
set -uo pipefail
source "${script_dir}/sweep.sh"
sweep_step "pipeline" 'false | cat'
sweep_report "probe"
EOS
expect_exit "sweep pipeline" 1 bash "$scratch/sweep-probe.sh"

echo "strict-test and sweep: all scenarios passed"
