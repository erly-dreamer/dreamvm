#!/usr/bin/env bash
# Run a test command and reject a successful result that reports missing or
# pending coverage. This is for release lanes where an ordinary developer run
# may still self-skip because an external prerequisite is absent.

set -euo pipefail

if [[ $# -eq 0 ]]; then
    echo "usage: $0 <command> [arg ...]" >&2
    exit 2
fi

output="$(mktemp -t dreamvm-strict-test.XXXXXX)"
trap 'rm -f "$output"' EXIT

set +e
"$@" 2>&1 | tee "$output"
statuses=("${PIPESTATUS[@]}")
status=${statuses[0]}
tee_status=${statuses[1]}
set -e

if [[ $status -ne 0 ]]; then
    exit "$status"
fi
if [[ $tee_status -ne 0 ]]; then
    echo "error: strict test output capture failed (tee exit $tee_status)" >&2
    exit 1
fi

# Test binaries print `SKIP: reason` or `skip: reason`; a few older acceptance
# probes print `PENDING -- reason`. A marker counts only at the start of a line
# or right after libtest's `test <name> ... ` prefix, so prose that merely
# mentions the words, or a test named `pending_entries`, does not turn a
# successful run red.
marker_status=0
grep -Eiq '^([[:space:]]*|test [^[:space:]]+ \.\.\. )(skip(ped)?|pending)(:|[[:space:]]+--)' \
    "$output" || marker_status=$?
if [[ $marker_status -eq 0 ]]; then
    echo "error: strict test command reported incomplete coverage" >&2
    exit 1
elif [[ $marker_status -ne 1 ]]; then
    echo "error: strict test could not scan its output capture (grep exit $marker_status)" >&2
    exit 1
fi

# A libtest run whose every "test result" line reports 0 passed ran no test at
# all -- typically an operator filter that matched nothing -- and must not
# pass strict coverage. Commands that print no libtest summary (not test
# harnesses) are not judged here. awk exits 0 for "ran no tests", 1 otherwise.
empty_status=0
awk '
    /^test result:/ { results++; if ($0 !~ / 0 passed;/) nonzero = 1 }
    END { exit !(results > 0 && !nonzero) }
' "$output" || empty_status=$?
if [[ $empty_status -eq 0 ]]; then
    echo "error: strict test command ran no tests (check the target/filter selectors)" >&2
    exit 1
elif [[ $empty_status -ne 1 ]]; then
    echo "error: strict test could not scan its output capture (awk exit $empty_status)" >&2
    exit 1
fi
