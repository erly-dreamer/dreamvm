# Scoped published-source opening, 2026-10-20

Keep the existing published source through external HAMT bounded projection
and referenced-byte-size lookup. Validate the complete source once before
pinning selected active writers, then open each selected slot locally. These
consumers stop rescanning unrelated cold descriptors while retaining selected
payload, extent, window and epoch checks.

The [raw samples](local-published-opener-2026-10-20.json.zst) establish a
local direct-crate improvement. They do not measure socket throughput or the
whole-runtime recovery basket.

## Source and method

Frozen release unit-test executables come from experiment
`205c36016752dddd68d2bbb2a05f5e50367826ed`, with erly
`5f1f01c08dc2b72d8aa4e69e57e91d69a022487e`. Baseline and candidate use the
same source; only the candidate sets the private test configuration
`--cfg dreamvm_active_local_opener_candidate`. Neither timing executable
uses `test-observability`. Separate observer executables provide diagnostic
counts. The production cut removes the configuration and measurement harness;
Git retains their source. All executable hashes and build commands are in
the raw artifact.

Build the baseline with `cargo test --release -p dreamvm-term --lib --no-run`
and the candidate with the same command and the configuration above in
`RUSTFLAGS`. The ignored test is
`execution_word::region_set::storage::tests::local_opener::measure_local_published_opener_baseline_or_candidate`.
The runner supplies `DREAMVM_LOCAL_OPENER_WORKLOAD` (`map`, `binary-size` or
`writers`), `DREAMVM_LOCAL_OPENER_COLD_SLOTS` and
`DREAMVM_LOCAL_OPENER_REPETITIONS`. It runs the test with `--exact`, `--ignored`,
`--nocapture` and `--test-threads=1`.

The map fixture has numeric entries and an immutable Store-backed tuple in
its base, plus a resident nested FlatMap overlay value. Each projection checks
all five resulting pairs. It is not a socket address fixture or a separate
resident-tuple-child benchmark. The size
fixture has one active writer with 128-byte capacity and a 101-bit visible
window. The writer fixture has four such writers; each iteration constructs,
detaches and destroys a fresh populated owner, and final validation checks
pinned epochs, window bytes and low padding. Unrelated cold Float descriptors
vary independently. Setup, validation and teardown remain inside the process
counters.

The integrator pauses worker CPU activity and checks for remaining builds and
tests. Rust 1.95.0 runs on an AMD RYZEN AI MAX+ 395, pinned to CPU 8 with the
`powersave` governor. The precheck records 0.92% host activity, 0% on CPU 8
and 0.33% on its SMT sibling 24. Raw host and per-sample CPU snapshots are
retained.

`scripts/perf-fixed-compare.py` performs symmetric warmups, A/A pairs and
interleaved A/B pairs with `--peak-rss` and `--task-cpu wait4-total`.
User-mode instructions and cycles include the Python RSS observer and test
executable. Child CPU and peak RSS cover the test executable. All output
digests agree. The initial campaign uses 4096 operations and seven pairs per
phase for cold occupancies 1 and 256. Longer cold-1 runs reduce startup noise:
map and writers use 65,536 operations with seven pairs; byte size uses 262,144
operations with 21 pairs. Cold-4096 rows use 4096 operations and seven pairs.
The artifact retains initial and extended samples.

## Results

Changes compare A/B medians. CPU entries are baseline/candidate milliseconds.
The first column names the consumer and unrelated cold-slot count.

| Consumer, cold slots | Operations | Instructions | Cycles | Child CPU, ms | CPU change |
| --- | ---: | ---: | ---: | ---: | ---: |
| Map, 1 | 65,536 | -10.55% | -5.60% | 65.643 / 61.692 | -6.02% |
| Byte size, 1 | 262,144 | -27.42% | -8.38% | 20.949 / 18.414 | -12.10% |
| Writers, 1 | 65,536 | -2.36% | -2.81% | 207.183 / 201.150 | -2.91% |
| Map, 256 | 4,096 | -60.65% | -29.14% | 10.497 / 5.002 | -52.35% |
| Byte size, 256 | 4,096 | -46.31% | -17.02% | 3.417 / 1.269 | -62.86% |
| Writers, 256 | 4,096 | -19.01% | -11.54% | 45.701 / 39.483 | -13.61% |
| Map, 4096 | 4,096 | -95.92% | -85.99% | 88.448 / 5.145 | -94.18% |
| Byte size, 4096 | 4,096 | -92.79% | -75.52% | 32.579 / 1.475 | -95.47% |
| Writers, 4096 | 4,096 | -24.33% | -17.58% | 508.717 / 417.531 | -17.92% |

The selected rows have A/A child-CPU median changes within 0.36%. Gains persist
in the longer small-owner runs and grow with unrelated occupancy. Initial
small byte-size samples are near process startup cost; the extended result
provides the stronger timing evidence.

An unchanged exhaustive `copy_bits` test acts as the unaffected control.
It uses a small Python wrapper to assert test success and emit a fixed digest;
its child CPU also includes that wrapper. Extending this control from seven
to 21 pairs gives -0.018% instructions, -0.092% cycles and -0.128% child CPU,
with overlapping ranges. Its A/A CPU change is +0.065%. It gives no regression
signal or precise timing-equivalence claim.

Peak-RSS ranges overlap in every selected row. Allocation counts are not
instrumented, and no memory saving is claimed. Observer diagnostics count
both full and local geometry openings, so they are not directory-pass counts:
at one operation, baseline/candidate counts are 4/1 for map, 2/1 for size and
10/11 for writers, at both cold occupancies 1 and 256. The writer improvement
comes from reducing full scans, despite one additional local opening.

## Retained correctness

Standalone views retain their complete-open refusal precedence. Scoped
projection may ignore an unrelated malformed slot, while selected malformed
payloads still refuse. Writer pinning validates the complete source and all
selected kinds before the first mutation; unrelated malformed data cannot
leave partial pins. Tests also cover multiple writer epochs, retained windows
and padded bytes. The focused map, binary, detach and lexical suites and
clippy pass. Fresh Luna and Sol reviews of the experiment find no correctness
issue. The public API and BEAM behavior are unchanged; documentation effects
are private algorithm contracts and this measurement record.
