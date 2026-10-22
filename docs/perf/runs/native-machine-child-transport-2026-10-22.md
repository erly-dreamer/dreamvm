# Broad native machine-child transport rejected

Reject uniform tagged ABI 2.1 for all integer entries as a broad default.
The initial cross-module run improves, but Fibonacci costs substantially
more CPU and instructions in both the initial run and independent confirmation.
The actual linked-call mechanism remains promising; narrower placement remains
under investigation. This is an early frozen-source hypothesis result, not
historical recovery, current-tip qualification, a global speedup or S4 completion.

## Frozen products

Both peers use DREAM `0225bbc28b0d1f0a13c3c25c3fd7aeaf8077745b`, tree
`d86fcfeeba7a5ba44f63e7cd7aabc3a688903caf`, based on
`23affcf6cc5303ca3fecd6bffe360a4ba0abd429`, with erly
`76b9f48a2cfbeb146241be1eaab4dcd58ecaa6f4`. Later rebases and placement changes
are not measured here. Both are ordinary release CLI products with Jemalloc,
embedded OTP, Elixir and source. Rust is 1.95.0, LLVM 22.1.2, x86_64 Linux.

```text
cargo build --release -p dreamvm-cli -p dreamvm-jit-cranelift --message-format=json
cargo build --release -p dreamvm-cli -p dreamvm-jit-cranelift --message-format=json --features dreamvm-jit-cranelift/integer-machine-child-jit
```

Builds run sequentially with `CARGO_BUILD_JOBS=2`, without RUSTFLAGS or profile
overrides. Each ELF is copied read-only before the next build. Source, erly,
lockfile and clean-state snapshots match before and after both builds. All
837 compiler-artifact units match as a multiset of full package ID, target and
profile. Only the requested feature closure differs: `integer-machine-child-jit`
features on runtime Native Code, Interp, Sched and JIT, plus the JIT host build
script. Separate opt-level-0 host copies are preserved. Runtime units use
opt-level 3 without debug assertions, overflow checks, test mode or observation
features; CLI and allocator defaults remain identical.

| Frozen ELF | Bytes | SHA-256 |
| --- | ---: | --- |
| Baseline | 202348280 | `5b5f9b177d493d023fd37d9cf18c56499b53df0cc9f365a6615d064084408d73` |
| Candidate | 202587728 | `b2ef7e6e4e960c63ce75dc2cac4372088345aa84ef9bea4be6d424b6bdc53c5a` |

## Whole-command work and method

Each invocation uses the actual CLI `run` command with original committed
BEAM fixtures and their dependencies. Fixture source and BEAM bytes match the
pinned base, including the original cross-module loop. No checked launcher or
replacement benchmark producer is used. Both products pass untimed smokes,
and every timing leg checks complete decimal stdout before recording a sample:

```sh
"$CLI" run "$FIXTURES/jit_callext_a.beam" jit_callext_a:run/2 5000000 0 --pa "$FIXTURES"
"$CLI" run "$FIXTURES/fib.beam" fib:fib/1 37 --pa "$FIXTURES"
"$CLI" run "$FIXTURES/jit_nested_external_drv.beam" jit_nested_external_drv:entry/1 16 --pa "$FIXTURES"
```

Expected complete stdout is respectively `12500002500000`, `24157817` and
`16`, each followed by one newline. Startup, loading, execution, result
formatting and teardown remain inside the command.

The original fixed comparison harness is adapted to assert complete stdout
instead of a work-digest line, with bounded process-group cleanup. Harness
reviews are clean after process-name truncation and timeout-group fixes; no
timing precedes those fixes. Each initial row runs one warm leg per product,
then seven A/A and seven A/B pairs. Separate confirmations of the two controls
use eleven pairs of each kind on unchanged operands. Phases remain separate;
A/A is not subtracted. All 182 records, including warm legs, remain available.
ELF-child wait4 user plus system CPU excludes Python. Perf user instructions,
cycles and separately retained perf task-clock inherit the wrapper and child.

The AMD RYZEN AI MAX+ 395 host uses Linux 7.1.6-arch1-1 and perf 7.1.1-1.
Work is pinned to CPU 8, sibling 24, with powersave governor; orchestration uses
CPU 0. The quiet-window record explicitly says the root gate is interrupted
and its process group terminated, with all worker commands complete. It does
not claim a green gate. Process guards report no compiler/test/OTP workers.
Raw UTC timestamps place initial sampling at 2026-10-21 23:55 and confirmation
at 23:56; this report is dated the following day.

Initial endpoint whole-host/CPU8/CPU24 busy fractions are
3.398%/76.260%/0.000%; confirmation is 3.375%/76.787%/0.136%. These include
workload occupancy. Initial 1/5/15-minute loads change from 1.16/2.82/4.04 to
1.19/2.69/3.96; confirmation changes from 1.79/2.47/3.77 to 1.48/2.36/3.71.
Complete monitor, topology, process and per-sample snapshots remain in the
packet. Sampling cannot exclude every short unrelated task.

## Results and decision

Positive changes cost more. CPU medians are milliseconds. Paired CPU is the
median of same-repetition B/A percentages with a descriptive 95% percentile
bootstrap interval, using complete pairs, 20,000 resamples, seed 20261022
independently per row and linear percentile interpolation. Small samples and
shared-host effects limit inference; no multiple-comparison adjustment applies.

| Phase and command | CPU ms A/B | CPU | Paired CPU median [95% CI] | A/A CPU | Instructions | Cycles |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Initial cross-module 5M | 236.122 / 173.844 | -26.375% | -26.498% [-27.951, -24.691] | +0.849% | -27.865% | -26.846% |
| Initial Fibonacci 37 | 210.317 / 270.744 | +28.731% | +26.603% [+26.343, +29.820] | -1.578% | +44.471% | +28.000% |
| Initial nested 16 | 97.001 / 98.954 | +2.013% | +2.130% [+1.214, +3.760] | +0.681% | +8.883% | +3.304% |
| Confirmation Fibonacci 37 | 209.385 / 267.934 | +27.962% | +26.607% [+25.667, +27.992] | +4.291% | +44.466% | +27.836% |
| Confirmation nested 16 | 100.626 / 102.136 | +1.501% | +3.035% [-1.261, +4.559] | +1.758% | +8.863% | +3.919% |

Fibonacci confirmation shows substantial A/A CPU drift (+4.291%); the exact
CPU percentage should not be treated as stable. Its roughly 44.47% instruction
increase persists independently and is decisive against broad placement.
Nested confirmation's paired CPU interval includes zero and its small median
cost is comparable to A/A variation. It does not establish a precise CPU loss;
the roughly 8.86% instruction increase remains visible. The cross-module gain
supports investigating the linked-call mechanism with narrower admission,
without accepting its cost on all integer entries.

RSS ranges overlap in every row. Exact medians and ranges remain in the packet.
There is no allocation-count, allocator-byte or memory-saving claim.

## Qualification and preserved evidence

The [compressed packet](native-machine-child-transport-2026-10-22.json.zst)
contains all raw runs/stdout/stderr, holds and host series, original/adapted
harnesses, wait4/RSS wrapper, initial/confirmation drivers and hashes, adaptation
records, exact build snapshots/full Cargo JSON/composition, helper sources,
source patch, manifests, smokes and original fixture source/BEAM bytes. Every
asset has a hash and length. ELF bytes are omitted; identity and size remain.
The bootstrap/monitor computation is included. Product/composition QA and both
harness reviews are conversation-reported clean, with raw product records
preserved rather than reconstructed.

The author reports generated runtime proofs with native compilation and
registry=3, epoch=1 and cold-scalar=1 observations, actual BigInt/Float/Atom entry returning
status 3 at the original child guard (Label 2, offset 4), matching native and
interpreter results/traces/reductions, and active-breakpoint refusal before
entry. The final raw proof transcript is not available in these artifacts.
Earlier raw runtime logs are included with explicitly unpinned provenance;
they do not substitute for that final receipt. Independent source-proof
reviews are reported clean. Broader runtime, low-budget and full-release
qualification remain pending. No source-only S4 completion, historical
recovery or current-tip acceptance is claimed.
