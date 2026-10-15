# ETS binding scope qualification tools

Documentation effect: private maintainer experiment tooling. The scripts have
not been executed or syntax-validated. They build no runtime and imply no
permission to start a workload. Root owns every build, smoke and timing lease.
Both peers must use one future committed source selected after earlier decisions;
the current checkpoint is not a frozen baseline.

The twelve input rows cover one/wide real binding sets, retained graph/mailbox
custody, explicit collection and recursion controls, with one/four independent
VM owners. The fixture itself checks every returned capture and cleanup FIFO;
the driver additionally checks its exact result and fixed digest. Each four-owner
row divides aggregate work across four VMs. This is complete-entry work including
setup/teardown, not shared-VM scaling or a claim that ordinary mailbox length is
a linear running-root census.

## Build and freeze under the root's exclusive lease

Use the configured worktree target and keep all logs/scratch on disk. For each
leg, first select the future full source SHA explicitly, guard the target and
require a clean tree. Capture HEAD/tree immediately before and after the actual
build; no source edits may occur during the build. The freeze verifies these
records, normal opt3 library/profile/features and a matching bench artifact. A
Cargo build JSONL alone does not prove its source commit.

Example command sequence after root has supplied F274_SOURCE, F274_LEG and the
paths below; it is not an execution request:

```sh
F274_ROOT=/home/dhedlund/projects/dreamvm/.claude/agent-pool/slot-4
F274_TARGET=/home/dhedlund/dream-slot-4-disk
F274_OUT="$F274_TARGET/perf/ets-binding-scope-2026-10-15"
F274_TOOL="$F274_ROOT/docs/perf/experiments/sched-ets-binding-root-scope-2026-10-15"
: "${F274_SOURCE:?root selects the future full source SHA}"
: "${F274_LEG:?baseline or candidate}"
cd "$F274_ROOT"
bash scripts/check-worktree-cargo-target.sh
test -z "$(git status --porcelain)"
test "$(git rev-parse HEAD)" = "$F274_SOURCE"
mkdir -p "$F274_OUT"
export CARGO_TARGET_DIR="$F274_TARGET"
export TMPDIR="$F274_TARGET/tmp"
case "$F274_LEG" in
    baseline) F274_FEATURES=ets-binding-bench ;;
    candidate) F274_FEATURES=ets-binding-bench,ets-binding-root-scope ;;
    *) exit 2 ;;
esac
git rev-parse HEAD HEAD^{tree} > "$F274_OUT/$F274_LEG-source-before.txt"
cargo bench -p dreamvm-sched --bench ets_binding_scope --no-run \
    --features "$F274_FEATURES" --message-format=json \
    > "$F274_OUT/$F274_LEG-build.jsonl" 2> "$F274_OUT/$F274_LEG-build.log"
git rev-parse HEAD HEAD^{tree} > "$F274_OUT/$F274_LEG-source-after.txt"
test -z "$(git status --porcelain)"
python3 "$F274_TOOL/freeze.py" "$F274_LEG" \
    --root "$F274_ROOT" --target "$F274_TARGET" --out "$F274_OUT" \
    --expected-source "$F274_SOURCE" \
    --build-log "$F274_OUT/$F274_LEG-build.jsonl" \
    --source-before "$F274_OUT/$F274_LEG-source-before.txt" \
    --source-after "$F274_OUT/$F274_LEG-source-after.txt"
```

Freeze records the Cargo artifacts, source/tree/files, erly state, toolchain,
environment, target/config, CPU topology/governor, input and script hashes. It
refuses to replace either frozen binary/binding. The executable and scripts are
copied to the evidence directory, including both exact measurement helpers.

The custom fixture is different from embedded OTP preloads: Harness resolves its
file from the test-fixtures crate's compiled CARGO_MANIFEST_DIR. Freeze derives
that manifest from the actual Cargo artifact, records the resulting absolute
runtime path and hash, and retains a copy. Keep the checkout at that path; do not
reset or edit it after freeze. Smoke and controller recheck the actual runtime
file plus copy before/after each smoke and measured row, outside measured
subprocesses. Running the controller from another directory does not redirect
that compiled fixture path.

## Smoke and timing need their own leases

After each freeze, root may run smoke.py LEG --out DIRECTORY under its smoke
lease. All twelve rows run with 128 aggregate rounds, so four-owner collecting
smoke still executes actual GC. The reports bind binary, input and binding hashes,
check exact headers/digests and preserve validated/failed partial records. A
report is passed only when all rows validate. Existing reports are preserved.

After both smokes pass, root obtains worker quiet acknowledgements, checks active
build/test/workload processes, and records a fresh host precheck. The controller
requires time_utc and selected_cpu_busy_percent for CPUs 2–5, less than 5% busy and
less than 120 seconds old, plus matching CPU topology/governors. These are startup
checks; per-leg CPU/environment snapshots still govern host-noise interpretation.
The precheck is not authorization.

Under the root's separate timing lease, run controller.py --out DIRECTORY
--quiet-evidence PRECHECK_JSON. It validates both source/profile/feature pairs,
all frozen scripts/helpers, exact inputs, runtime fixture and both smoke bindings
before invoking the shared runner. Each row records two warm samples, seven AA
pairs and seven alternating-order AB pairs. PMU instructions/cycles cover the
wrapper and inherited child; wait4 independently accounts for actual benchmark
child user+system CPU and process peak RSS. No allocation-saving, isolated
publication latency, per-VM memory or application-throughput claim follows.
