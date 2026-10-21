# Printer root-order cut accepted

Accept the complete printer cut to the existing canonical synchronous
root-pair comparison authority. The deep-key whole-CLI command uses 5.190%
less child CPU. The stable-output control costs 1.143% more CPU initially and
1.136% more in an independent confirmation. That regression is accepted for
the simpler authority boundary and the deep-workload gain; the control is not
neutral. This establishes neither a whole-runtime gain nor closure of the
remaining map/list ordering finding.

## Products and behavior

Both products use ordinary release CLI defaults, including Jemalloc, embedded
OTP, Elixir and source, with the default execution-word JIT library. Builds use
Rust 1.95.0 and `CARGO_BUILD_JOBS=2`:

```text
cargo build --release -p dreamvm-cli -p dreamvm-jit-cranelift --message-format=json
```

The frozen baseline is DREAM `9dbcd4b51244f391c5a6407c1854e85f2537f84e`;
the candidate is `73bb447167c8d5d42b121af1bd0f0368503551fa`, tree
`1f3a4fae69ee6190804881808f5d1947a3d8db57`. Both use erly
`76b9f48a2cfbeb146241be1eaab4dcd58ecaa6f4`. Runtime Term, Interp, Sched,
Alloc, JIT and CLI units use opt-level 3, with debug assertions, overflow checks
and test mode disabled. Normal opt-level-0 host build-dependency copies remain
separate. All artifact units match by package, target, profile and features;
no observation features are selected.

| Frozen ELF | SHA-256 |
| --- | --- |
| Baseline | `3a1e679e00b3ba5b5a886cb765826b418f603521e8827a2f17c368acc3874fec` |
| Candidate | `69d6367c839e94fda333df5f37c19b4a4a1bb39088344c23063cdfd57c481d19` |

The printer now compares retained roots under the existing immutable owner
loan, with typed allocation refusal, rather than retaining semantic-pair
comparison work between slices. Representation snapshots avoid starting an
inner ordered Hybrid schedule. The existing small-map insertion sort and
atom-index special case remain. Large-map diagnostic association order stays
VM-local physical order; byte-identical large-Hybrid strings are not promised.
Pinned OTP 29.0.5 likewise walks large-map representation order in its diagnostic
printer. A key comparison now completes synchronously, as selected comparison
BIFs already do; outer traversal and result publication still retain their
rooted slices. Public entry cost remains one reduction.

## Fixed work and method

Both commands boot a fresh CLI with `erl +S 1:1 -noshell -pz` pointing at the
existing committed fixtures, then execute a fixed eval and halt. The deep row
runs `term_printer_private_work:sort_worker_receipt/0` 32 times. Each iteration
constructs two keys with a common 4,096-level prefix and an inner 40-association
Hybrid map, spawns the existing worker, prints with precision two and asserts
the complete receipt `{1,true,{list,7,51893993}}`. The summary hash and length
are not a comparison of every deep output byte. The stable control runs
`printer_strings/0` 256 times and asserts both complete expected byte charlists,
including the small map and quoted 300-byte list. Both assertions precede the
final `work_digest` line. Baseline, candidate and pinned OTP pass untimed
single-repetition smokes with identical complete stdout. Construction, process
spawn, boot, assertions, summary and teardown stay inside the measured command.

Separate baseline-only calibration precedes fixed commands. Initial runs use
one warm leg per product, then seven interleaved A/A and seven A/B pairs. The
stable confirmation uses eleven pairs of each kind with unchanged operands
and work count. It is not pooled with the initial phase. ELF-child wait4 user
plus system CPU excludes the Python wrapper. Perf user instructions, cycles
and separately retained perf task-clock inherit the wrapper and child.

The AMD RYZEN AI MAX+ 395 host runs Linux 7.1.6-arch1-1 and perf 7.1.1-1.
The workload is pinned to CPU 8, sibling 24; orchestration uses CPU 0, with
builds and tests held. Initial whole-host/CPU8/CPU24 busy fractions are
4.014%/98.066%/0.0555%; confirmation is 3.926%/96.064%/0.0333%.
These include workload occupancy. Raw host, process and per-sample snapshots
are retained; sampling cannot exclude every brief unrelated task.

## Results and limits

Positive changes cost more. CPU medians are milliseconds. Paired CPU is the
median of same-repetition B/A changes, with a descriptive 95% percentile
bootstrap interval from complete pairs, 20,000 resamples and seed 20261021
independently per row. A/A is not subtracted. Small samples and shared-host
effects limit inference; no multiple-comparison adjustment is applied.

| Command | CPU ms A/B | CPU | Paired CPU median [95% CI] | A/A CPU | Instructions | Cycles |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Deep, initial | 2795.103 / 2650.034 | -5.190% | -5.355% [-5.571, -5.011] | +0.229% | -5.176% | -5.317% |
| Stable, initial | 601.818 / 608.695 | +1.143% | +0.580% [+0.107, +1.493] | +0.521% | +0.013% | +0.558% |
| Stable, confirmation | 598.927 / 605.730 | +1.136% | +0.961% [+0.193, +1.399] | -0.656% | -0.000667% | +0.482% |

Whole-child RSS ranges overlap. Median baseline/candidate RSS is
287,336/287,148 KiB for deep, 262,532/260,432 KiB for initial stable and
261,536/262,756 KiB for confirmed stable. Allocation counts and total allocator
bytes are unknown; no allocation or memory-saving claim is made.

The [compressed evidence packet](printer-root-order-2026-10-21.json.zst)
contains exact measured source patch, compiler/build identities, full Cargo
JSON and composition, fixture source/bytes and hashes, argv, full smoke output,
calibrations, raw samples, host series, bootstrap computation and both harness
sources/hashes, including the wait4/RSS wrapper. ELF contents are omitted;
their original hashes and sizes remain. Focused-check and review receipts are
explicitly conversation-reported summaries rather than raw test transcripts.

Both independent source reviews are clean. Focused checks cover context
invalidation and unsupported destinations, deep Hybrid keys with no private
semantic-pair calls, allocation retry, entry-one and no-GC receipts, complete
stable output, every association in a large map, and existing map construction
callers. Strict touched-library/oracle Clippy and formatting pass. The final
integrated-base five printer authority/oracle tests qualify the unchanged
production files after rebase; the original Erlang source and BEAM bytes remain
unchanged. No workspace sweep or preflight is claimed.
