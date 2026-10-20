# Rejected term performance candidates

## Fixed scratch for writable append

**Idea:** Replace the fitting writable append's temporary seven-word BuildVec
with an array passed through its existing tail writer. A combined variant
also replaces the inline COW seed's byte Vec with bounded 64-byte stack
scratch. Keep owner publication, writer epoch, source snapshots and charges.

**Verdict:** slower. Retain the Vec implementations. The array reduces
instructions on fitting appends but increases cycles and whole-child CPU on
the deciding integrated-source comparison. The combined variant improves
fitting append CPU but regresses the seed controls. Both experiments and their
measurement configuration are removed from production source.

**Evidence:** Measured on 2026-10-20 against the existing Vec implementations,
including the integrated module-literal heap changes. These are optimized
`dreamvm-term` release unit-test executables, not ordinary CLI products. Both
products use Rust 1.95.0 and identical default crate features; only the private
candidate test configuration differs. Source, build commands, executable
hashes, every sample and per-sample CPU snapshots are in the
[raw artifact](dreamvm-term-append-scratch-2026-10-20.json.zst).

The host is an AMD RYZEN AI MAX+ 395, pinned to CPU 8 with sibling 24 and the
powersave governor. Active workers pause builds, tests and formatting. The
final precheck observes 1.05% host activity, 0.75% on CPU 8 and none on its
sibling; no Cargo, rustc or nextest process remains. The runner records CPU
snapshots around every sample rather than inferring quietness from load
averages.

Each final row performs 262,144 appends with a 1-byte or 64-byte source, with
21 A/A pairs and 21 interleaved A/B pairs. Fitting appends reuse one populated
writer with reserved direct storage and backing capacity. Seed cases repeatedly
append to the original inline or pinned leased source, retaining and checking
the previous result separately. Each result is the source plus that iteration's
tail, and the original source remains unchanged. Setup, assertions, snapshots
and owner retirement remain inside the measured process. Digests agree in
every comparison.

User-mode instructions and cycles include the Python observation wrapper and
test executable. Child CPU is wait4 user plus system CPU for the test process;
RSS is its peak resident memory. The table compares medians, not a subtraction
of A/A noise. CPU entries are baseline/candidate milliseconds.

| Fitting-only candidate | Instructions | Cycles | Child CPU, ms | CPU change |
| --- | ---: | ---: | ---: | ---: |
| Fitting, 1 B | -7.145% | +1.782% | 57.341 / 58.437 | +1.911% |
| Fitting, 64 B | -7.149% | +1.917% | 57.254 / 58.401 | +2.003% |
| Inline seed, 1 B | -0.001% | +6.248% | 141.480 / 150.135 | +6.117% |
| Inline seed, 64 B | -0.001% | +4.620% | 160.131 / 167.075 | +4.336% |
| Leased seed, 1 B | +0.000% | +6.724% | 145.553 / 155.323 | +6.712% |
| Leased seed, 64 B | -0.003% | +6.334% | 156.305 / 165.556 | +5.919% |

The largest final A/A CPU median change is 0.161%. The repeated A/B CPU and
cycle increases exceed that control variation, including seed paths that do
not execute the fitting array. The instruction reduction alone does not
qualify this variant. The experiment does not establish the machine-level
cause of the cycle changes.

The raw artifact also retains the earlier comparisons. The combined candidate
starts with seven A/A and seven A/B pairs at 4,096 appends. Adverse seed/control
CPU results lead to 21 pairs of each phase with 64 times the work. The extended
combined run improves fitting CPU by 8.7% but increases inline-seed CPU by
0.6% to 1.1% and leased-seed CPU by 1.4% to 2.5%, against at most 0.163% A/A
CPU variation. The fitting-only variant is then measured on the original
experiment base and again after current integration is merged. The latter is
the deciding table above. These runs are retained rather than selecting the
favorable fitting-only instruction result or combined fitting CPU result.

Peak-RSS ranges overlap. Allocation counts and stack high-water marks are not
instrumented; this record claims no memory saving and no whole-runtime
recovery result. Existing fitting, growth and COW semantic tests pass after
removing the candidates, and both configurations pass full-sized correctness
smokes before measurement.

**Source:** Tag `perf-rejected/dreamvm-term/append-scratch` retains the final
fitting-only experiment and measurement harness. Its ancestors retain the
combined candidate. The fitting change replaces
`BuildVec::try_reserve_exact(7)` plus `extend` with the same seven encoded
words in an array, passed through `PreparedTermBuildTail<Words>` and the
existing `AsRef` commit writer. The combined variant additionally reconstructs
validated inline source words into `[u8; 64]` before calling the unchanged
`BinaryOwnerLease::try_seed_active_writable`. Neither adds another writer.

Historical build commands from that source:

```sh
cargo test -p dreamvm-term --lib --release --no-run
RUSTFLAGS='--cfg dreamvm_active_writable_append_scratch_candidate' \
  cargo test -p dreamvm-term --lib --release --no-run
```

The exact ignored test is
`execution_word::region_set::storage::tests::binary::measure_active_writable_append_scratch_baseline_or_candidate`.
The runner is `scripts/perf-fixed-compare.py --cpu 8 --reps 21 --peak-rss
--task-cpu wait4-total`; environment selects the workload, source byte size and
repetitions. The raw artifact retains the complete command vectors.

**Reopen when:** a changed tail writer or toolchain gives a new physical
candidate that removes the observed CPU and cycle regressions under the same
fitting and seed controls. Do not restore this array solely because it
eliminates an allocation in source.
