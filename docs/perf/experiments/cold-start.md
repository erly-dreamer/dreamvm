# Cold-start: kernel boot-to-ready latency

For affinity examples, set and export `WORK_CPU` to one allowed logical CPU
and `WORK_CPUS` to the required set of distinct cores, chosen from verified
local CPU topology. Keep work and orchestration cores separate.

- **Lever**: reduce `kernel_boot_to_ready` (daemon, no app), currently straddling
  the <100ms bar.
- **Branch**: `perf/cold-start`
- **Status**: quiet-host archive and BootImage verdict recorded; the historical
  row remains above its bar.

## Current state

Measured **~80-122ms** depending on host load (quiesced clears ~80-94ms; loaded
misses ~110-122ms, `status.md` "Cold start, Class-4"). Bare VM init
(`scheduler_init`) is **~0.3ms**. The historical bar row is narrower than a
process or daemon boot: it runs a synthetic disk-backed `BootScript` containing
the application controller, logger, and `application:ensure_all_started(kernel)`
through `BootExecutor`. Scheduler construction is untimed batched setup. The
process wall row separately exercises the CLI's named `no_dot_erlang.boot` path.

The current-tree quiet-host closeout is
[OTP boot archive and BootImage closeout](../runs/boot-image-cold-start-2026-07-22.md).
On that host the historical row measured 105.69-106.04 ms, so the bar remains
open. The exact 202-entry Stored candidate improved the primary embedded CLI
median by 3.25% and integrated boot by 8.00%, at a 2,028,592-byte archive cost.
It is now the production default. Current BootImage activation made the
same-binary primary row 3.50% to 3.58% slower and increased instructions and
peak RSS, so production bundles no longer attach it. Its deterministic producer
and carriage remain dormant for internal comparison and later cleanup; it must
not be extended or presented as an accelerator.

The follow-up
[production-default spot](../runs/production-default-cold-start-spot-2026-07-22.md)
confirmed the ordinary selector-free build at 113.49 ms integrated and a
415.434 ms production-process median. Its archive classified as 202 Stored /
1,326 Deflated entries, the image remained detached, and all 74 admissions were
not considered. It did not run the historical row, which remains open.

The embedded-OTP central-directory re-parse that made archive boot much slower
than disk is fixed. The maintained rig now keeps the historical bar boundary
and adds matched disk/archive rows at the public `Vm::start_blocking` boundary,
so archive construction and integrated boot can be attributed without changing
the old threshold.

## Maintainer measurement contract

This is maintainer-only instrumentation. It does not define a supported startup
latency, expose an AOT control, or justify a README or operator claim. A public
claim requires a representative quiet-host record which passes the performance
bar.

`scripts/perf-cold-start.sh` runs the `embedded_cold_start` Criterion bench in
`dreamvm-cli`. The earlier `dreamvm` `cold_start` bench (rows
`cold_start/scheduler_init` and `cold_start/kernel_boot_to_ready`) was removed
with the legacy runtime and has no narrow equivalent, so the synthetic kernel
boot row, the only input to the `<100ms` bar, is not currently measured and the
script prints no bar verdict. The pre-C1/C3 baseline records that row at
129.6 ms and the integrated disk boot to ready at 149.3 ms as separate rows;
`disk_otp_boot_to_ready` stays comparable to the 149.3 ms row only. The stable
row names and timing boundaries are:

| Row | Timed work |
| --- | --- |
| `cold_start_integrated/disk_otp_boot_to_ready` | A `CoreVm` boot through OTP's `init:boot/1` with the `no_dot_erlang` script from the pinned OTP installation's `lib` directory, to an `-eval` halt. Comparable to the baseline's disk boot-to-ready row. |
| `cold_start_integrated/embedded_otp_bundle_construct` | `compiled_runtime_bundle` over the exact OTP archive compiled into the benchmark, including archive validation. |
| `cold_start_integrated/embedded_otp_boot_to_ready_image_disabled` | The same boot from the production-default bundle's archive in the same executable, with no BootImage attached. The embedded `-bindir` cache is written once before timing. |

The CoreVm cutover retired the BootImage producer, so no build carries an
image and the historical image-enabled `embedded_otp_boot_to_ready` row, and
the bundle-construct row's image attachment, are not measured. Their earlier
records below remain historical.

The integrated boot rows return the running `Vm` from Criterion's timed
routine. `BatchSize::PerIteration` ends the measurement before Criterion drops
that value, so teardown is excluded. The disk and embedded rows cross the same
readiness boundary. Earlier records in this file measured the narrower
`kernel_boot_to_ready` row, which excluded scheduler setup; do not compare them
directly with the integrated rows, and do not read `disk_otp_boot_to_ready`
against the `<100ms` bar.

The stock executable also recognizes
`DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE=1` for this maintainer counterfactual.
The variable is intentionally read only by the stock `dreamvm` composition
root. `compiled_runtime_bundle` and generated applications remain on the
production raw-archive path, and the public assembly contract has no image
control. A valid comparison records one binary hash and invokes that exact
binary once with the variable present and once with it absent. This is
diagnostic instrumentation, not a user-facing enablement switch.

The integrated benchmark lives in `dreamvm-cli` because that crate owns the
production build-time archive. Run it with only the OTP payload enabled. An
unset selector uses the measured 202-entry Stored default:

```console
cargo bench -p dreamvm-cli --bench embedded_cold_start \
  --no-default-features --features unsafe-arena,embedded-otp
```

Set `DREAM_EMBED_OTP_ZIP_POLICY=deflated` explicitly to reproduce the compact
all-Deflated comparison subject.

After adoption, a final-default spot check does not need to repeat that A/B or
activate the dormant image. The narrow canonical mode removes every embedded
OTP source, archive, image, policy, and activation override from its environment,
then supplies only the pinned `DREAM_OTP_ROOT`. It filters Criterion to the
production image-detached integrated row and records ten production process
starts plus counters, faults, RSS, archive/executable hashes, and admission
provenance:

```console
taskset -c "$WORK_CPUS" env \
  -u DREAM_EMBED_OTP_ROOT \
  -u DREAM_EMBED_OTP_ARCHIVE \
  -u DREAM_EMBED_OTP_BOOT_IMAGE \
  -u DREAM_EMBED_OTP_ZIP_POLICY \
  -u DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE \
  PRODUCTION_DEFAULT_SPOT=1 \
  REPORT_OUT="$HOME/dream-perf-work/production-default-spot.json" \
  scripts/perf-cold-start.sh
```

This mode requires a clean worktree and exactly ten repetitions. Its separate
compact schema requires selector absence, the classified 202 Stored / 1326
Deflated archive, `NotConsidered` production admissions, one integrated row,
one sequential process population, production-only full evidence, and an
unchanged executable hash and size after measurement. It does not run the
historical `<100 ms` row, so its result cannot close that bar.

The mode copies the exact ordinary release executable into its on-disk scratch
directory before Cargo builds the OTP-only Criterion target. Every production
process, counter, resource, and post-measurement identity check uses that
immutable copy. The report retains both the original build path and the
measured-copy identity and requires their initial hash and size to match, so a
later Cargo feature-specific build cannot silently replace the process subject.

It uses the public `compiled_runtime_bundle`, `RuntimeBundle` attachment,
`ApplicationBundle`, `VmConfig`, and `Vm::start_blocking` APIs. It does not
reach into the CLI's private archive module or duplicate the runtime packer.
`dreamvm-cli/build.rs` selects the explicit OTP root, verifies the pinned
version, invokes the same deterministic packer used by normal builds, and
`include_bytes!` supplies those exact archive and image bytes to the benchmark.

`DREAM_EMBED_OTP_ZIP_POLICY` accepts exactly `deflated` and
`boot-beams-stored`. The latter parses the installed, pinned
`no_dot_erlang.script`, takes the union of its `$ROOT/.../ebin` path actions,
and requires the `.beam` stems in those directories to equal the union of its
`primLoad` actions. On OTP 29.0.1 this is 202 entries: 104 in the kernel ebin
and 98 in the stdlib ebin. The derivation contains no versioned directory or
module-name list, and a changed script shape or incomplete installation fails
the build rather than silently changing the subject. `boot-beams-stored` is the
default for source-packed OTP archives; `deflated` is the explicit compact
opt-out.

Only those boot-loaded BEAM entries become Stored. `.app` files remain
Deflated because the no-dot script carries the kernel and stdlib application
specifications inline. `.boot` and `.script` files remain Deflated because
they are one small startup read rather than the repeated per-module inflate
cost this A/B is meant to isolate. All other ebin siblings, headers, `priv`
data, install attribution, and in-repository license material also remain
Deflated. Entry order, ZIP metadata, uncompressed payload bytes, source bundle
contents, Elixir archive contents, and generated application's configured
prepacked archive bytes are unchanged. A configured archive is validated and
copied byte-for-byte; the selector never repacks it. Its actual policy is
classified from the entry methods and, for a hybrid, from an exact comparison
with its own embedded no-dot script. A wrong Stored set or an explicit
selector which conflicts with those bytes fails the build. With no explicit
selector, provenance uses the classified policy.

The process rows are also explicit:

- `embedded_cli_erl_halt` removes `DREAM_OTP_ROOT` and explicitly enables the
  dormant image, preserving the historical enabled-row meaning;
- `embedded_cli_erl_halt_image_disabled` invokes that same binary and archive
  with the production-default image-detached path;
- `disk_cli_erl_halt` sets `DREAM_OTP_ROOT` to the same pinned root used to
  build the archive; and
- `otp_cli_erl_halt` invokes the `mise.toml`-pinned C BEAM.

A nonzero process sample fails the rig. A failed command is never recorded as a
startup duration.

## Report and provenance

The rig prints a canonical JSON report and optionally writes it through
`REPORT_OUT`. The report records:

- exact Criterion row names with lower, point, and upper estimates normalized
  to milliseconds (the compatibility `rows_ms` view remains the point
  estimate);
- ordered raw process wall observations with row, repetition, and global
  sequence, plus median, median absolute deviation, minimum, and maximum for
  each row;
- Git revision and dirty state;
- canonical OTP root, configured pin, reported release, and full version;
- Cargo and Rust compiler versions, benchmark profile and feature selection;
- host kernel, CPU count, inherited CPU-affinity set, CPU model, observed
  scaling-governor counts, repetition count, and optional perf version;
- normalized command descriptions and DREAM binary path, SHA-256, and size; and
- the requested OTP ZIP selector and whether the measured bytes came from the
  root packer or a configured prepacked archive;
- embedded OTP archive SHA-256, archive size, virtual ebin count, plus Stored
  and Deflated entry counts and compressed/uncompressed byte totals;
- embedded image SHA-256, byte length, and module count; and
- paired enabled/disabled resolution sources, embedded-entry compression and
  byte totals, admission counts, unique prepared and published-module counts,
  stable resolved/prepared/published module-population digests plus detailed
  resolution and embedded-read record-population digests, fallback-reason
  histograms, and summed resolve, archive-read, parse, lower, prepare, and
  generation-publication microseconds from conditional production trace points;
  and
- paired real short-tooling wall rows for a tiny Erlang escript, an Elixir
  evaluation, and a dependency-free warmed `gleam run`, including the fixture,
  pinned Gleam executable, and warm-up provenance.

Resolution time surrounds the selected source access and therefore includes
embedded-entry read time. The report keeps both totals to distinguish source
selection from ZIP read/decompression work, but they are nested observations,
not additive stages.

The default run needs no perf-event privileges. `FULL_EVIDENCE=1` additionally
records `perf stat -x, -r "$REPS"` instructions, cycles, and task-clock for both
modes, summing numeric hybrid-PMU rows and rejecting an event below 99% running
time. It also runs each exact DREAM child through a fresh `RUSAGE_CHILDREN`
observer and records median wall time, median minor/major page-fault deltas, and
peak RSS. These optional fields are observations for the quiet-host decision
record, not a performance claim. When `perf stat` emits repeat relative
standard deviation, the report retains it with the exact hybrid-PMU component
label and running percentage. Perf still reports aggregated counters rather
than raw per-repeat counter populations. The canonical noise evidence therefore
comes from the ordered raw wall observations, their robust spread, and
Criterion's retained interval; counters support attribution rather than
replacing that evidence.

For every enabled/disabled primary process wall pair, the script alternates
invocation order on each repetition: AB, then BA, then AB again. The report
builder rejects a missing repetition, a population that differs from
`wall_repetitions`, or observations recorded all-A-then-all-B. This limits
ordering drift without pretending that paired samples make a busy host suitable
for closeout. One persistent Python helper reads the monotonic clock around
each process invocation, so system-time adjustments cannot distort a sample
and clock-helper interpreter startup stays outside every timed interval.
Optional perf/resource collections remain enabled-then-disabled aggregate
corroboration. The disk and C-BEAM reference rows are unpaired populations and
still retain their raw samples.

The repeated process rows observe a warm host page cache. Minor and major
faults, peak RSS, archive size, and executable size are useful policy evidence,
but they are not a claim about first access after an OS cache eviction. The rig
does not require privilege, drop global caches, or add a synthetic `mincore`
policy to manufacture that claim.

The report builder rejects a selector that differs from the benchmark's
compiled archive provenance. This catches the easy failure mode where an A/B
label changes but Cargo reuses a binary built under the other policy. Cargo's
rerun input and archive sidecar stamp also include the selector, while the
build-script identity hashes both the driver and shared packer source.

`scripts/perf_cold_start_report.py` parses exact Criterion name lines and
normalizes `ns`, `us`, `µs`, `μs`, `ms`, and `s`. Missing, duplicate, malformed,
or substring-only rows fail. Its standard-library-only tests require neither a
benchmark build nor perf-event privileges:

```console
python3 scripts/test_perf_cold_start_report.py
```

The report schema aggregates the paired Criterion/process rows and admission
traces on every run. Hardware counters, faults, and RSS are present only when
the caller opts into `FULL_EVIDENCE=1`. A report created under concurrent build
load remains a harness smoke rather than closeout evidence.

Ordinary exploratory runs may use a dirty worktree, which is recorded in
provenance. Set `REQUIRE_CLEAN=1` for closeout: the rig then rejects a dirty
worktree before it builds or measures anything. This guard does not quiesce the
host; follow the quiet-host procedure separately.

## Hypothesis

The module load pipeline is the primary boot-specific target. The maintained
rows first establish its disk/archive share, then support two bounded changes:

1. **Stored boot entries A/B.** The bounded hybrid policy and comparable
   provenance were implemented and measured. The quiet-host result supported
   adoption, and the exact script-derived set is now the source-packed default.
   Because archive layout is fixed at build time, this evidence compares
   separately built executables rather than a same-binary runtime toggle. Do not
   widen the set without new size and latency evidence.
2. **Canonical pre-lowered `BootImage`.** Build a deterministic image of the
   pinned boot module set, keyed by exact BEAM identity and compiler/runtime
   compatibility, so startup can skip repeated disassembly and lowering while
   retaining bytecode for fallback and compatibility checks.

Further lazy/deferred `primLoad` work is closed. DREAM preserves OTP's eager
load semantics around `kernel_load_completed`; moving additional loads past
that boundary would change observable boot behavior rather than optimize the
same workload.

## perf attribution: LANDED 2026-07-02 (refines the "all dispatch" hypothesis)

`perf` now works in-sandbox (`task-clock:u` user-space sampling; see
`../quiet-host-measurement.md`), so the attribution chunk (S) has real data, and it
partly CORRECTS the "essentially ALL the cost is boot bytecode on the switch
interpreter" claim above. A flat profile of a noop escript boot (`main(_) -> ok`,
~0.5s wall, single-threaded) shows the module LOAD pipeline is a large share, not
just init-bytecode dispatch:

- **zlib `inflate` ~12%**: decompressing the embedded-OTP `.beam` bytes from the
  bundle zip, per module. (The zip *central-directory* re-parse was already fixed;
  this is the per-entry inflate, still paid.)
- **BEAM disassembly ~10%**: `erly_beam_disasm::decode::disassemble` (4.6%) +
  `Cursor::decode_operand` (3.9%) + `resolve_instruction` (1.2%).
- **malloc/free/memcpy churn ~15%** (libc): per-module allocation during load.
- **atom interning ~4%** (the former SipHash-based intern path), **IR lowering ~3%**
  (`lower_instruction_into` + `check_label_refs`), **MD5 ~2%** (module version
  hash), **ETF literal decode ~1%**.
- Only a modest slice is `Dispatcher::run` (~2.7%): the actual boot init bytecode.

So for a short invocation the dominant cost is loading and lowering the boot
modules (inflate -> disassemble -> lower -> intern -> hash), single-threaded,
not interpreter dispatch. That evidence motivates the stored-entry A/B and the
canonical `BootImage` above. The former targets inflate with an explicit binary
size trade-off; the latter targets repeated decode/lowering work without
changing OTP's load order.

## Sub-chunks

- **(S, complete)** exact embedded measurement: matched public disk/archive
  boot rows, isolated bundle construction, explicit process rows, and canonical
  provenance.
- **(S/M, measured and adopted)** stored critical-path boot entries: the
  bounded archive-format A/B improves the integrated and process rows, and its
  exact 202-entry selector is the production default.
- **(M/L, measured negative)** canonical pre-lowered `BootImage`: the artifact,
  validation, fallback, and integration work is complete, but current
  activation regresses the primary row, instructions, and RSS. Production
  leaves it detached; retire the dormant producer/carriage or redesign it only
  behind new evidence.

## Attribution target

`scripts/perf-cold-start.sh`. Use `disk_otp_boot_to_ready`,
`embedded_otp_bundle_construct`, and `embedded_otp_boot_to_ready` for archive
and `BootImage` decisions. Closing the `<100ms` bar needs the synthetic kernel
boot row measured again at its original boundary.

Do not run the A/B while the host is concurrently compiling or benchmarking.
After following `../quiet-host-measurement.md`, use these exact commands from
the workspace root, keeping reports in a working directory outside the
repository. Choose a homogeneous work-core set after inspecting local topology
with `lscpu -e`. Affinity does not make a busy host quiet.
These rows use a warm host page cache and do not claim first-access latency:

```console
PERF_WORK_DIR="$HOME/dream-perf-work/cold-start"
mkdir -p "$PERF_WORK_DIR" || exit 1
set -o pipefail
run_cold_start_policy() {
  local policy="$1"
  local report="$PERF_WORK_DIR/$policy.json"
  local log="$PERF_WORK_DIR/$policy.log"
  local harness_status tee_status
  local -a statuses

  if ! rm -f -- "$report" "$log"; then
    echo "cannot remove prior evidence for $policy" >&2
    return 1
  fi
  taskset -c "$WORK_CPUS" env OTP_ZIP_POLICY="$policy" \
    REPS=10 \
    FULL_EVIDENCE=1 \
    REQUIRE_CLEAN=1 \
    REPORT_OUT="$report" \
    scripts/perf-cold-start.sh 2>&1 | tee "$log"
  statuses=("${PIPESTATUS[@]}")
  harness_status="${statuses[0]}"
  tee_status="${statuses[1]}"

  if [ "$tee_status" -ne 0 ]; then
    echo "tee failed for $policy" >&2
    return 1
  fi
  if [ ! -s "$log" ] || [ ! -s "$report" ]; then
    echo "missing new nonempty evidence for $policy" >&2
    return 1
  fi
  if ! python3 scripts/perf_cold_start_report.py value \
    --report "$report" --row cold_start_integrated/disk_otp_boot_to_ready \
    --precision 6 >/dev/null; then
    echo "invalid canonical report for $policy" >&2
    return 1
  fi
  if [ "$harness_status" -ne 0 ]; then
    echo "$policy retained a valid report, but the harness exited non-zero" >&2
  fi
}
run_cold_start_policy deflated || exit 1
run_cold_start_policy boot-beams-stored || exit 1
```

Keep useful canonical reports outside the repository. Commit a concise
sanitized Markdown summary. A default-policy decision must compare the
integrated embedded boot row, process wall row, archive digest/size, per-method
byte totals, host/toolchain identity, and run noise; the historical synthetic
kernel row is not the decision boundary for this archive change. The rig writes
and validates its canonical report before returning nonzero for a historical
threshold miss, so the wrapper retains that evidence while still rejecting
earlier harness failures, a failed `tee`, stale or empty paths, and malformed
reports.

## Gleam short-tooling workload

The pinned Gleam 1.16 compiler does not support the older claim that one run
necessarily starts more than twenty concurrent Erlang probes. Its current
BEAM compiler keeps one `escript` child for compilation work within a compiler
invocation, and `gleam run` then starts the Erlang target through `erl`. An
up-to-date project may avoid compilation entirely.

The maintained workload therefore measures the behavior that exists: one
dependency-free project is built once outside timing, then each sample runs
the real pinned `gleam run --no-print-progress` up-to-date check and Erlang
target. A private compatibility directory points `erl` and `escript` at the
same hashed DREAM binary used by the other process rows. This is a practical
short-tooling row, not a multiplier extrapolation.

## Risks

The stored-entry experiment trades executable size for inflate time and must
remain scoped to the measured boot set. A `BootImage` must reject stale target,
compiler, runtime, or BEAM identities and retain the ordinary loader as a
fallback. Host noise dominates the historical threshold straddle; a release
claim still needs a quiescent host.

## Dependencies / sequencing

First establish the integrated archive baseline and retain its exact
provenance. The stored-entry A/B may proceed independently. The canonical
`BootImage` follows exact BEAM source identity and the AOT compatibility
contract; its integrated row must use the same pinned archive subject.

## Safe/unsafe

Safe stable Rust. Neither measurement, archive-entry selection, nor canonical
`BootImage` encoding requires a new unsafe path.
