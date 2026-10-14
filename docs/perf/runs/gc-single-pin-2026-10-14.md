# Writable append single-pin allocation

Source labels in this record are historical lookup keys. The local experiment
branches and tags were removed after consolidation. The [frozen source
inventory](../experiments/audrey-source-snapshots-2026-10-14.json) maps them to
exact revisions retained in the history of `audrey-improvements-20261013`.

Status: Accepted

`ProcessTermScope::try_active_writable_append` now consumes its pin directly
through the canonical owner’s single-pin root combiner. The old temporary
one-element pin Vec is gone. The existing Vec and retained-scratch entrypoints
share the same private slice-based validation and word-copy core. Each public
entrypoint consumes its original pins; validation precedes scratch allocation,
and pin retirement precedes exact scratch sealing.

This removes work without introducing a policy branch or replacing the required
root allocation. Allocation counts qualify that claim; no throughput or CPU
improvement is inferred from profiler timings.

The owning crate’s ignored `writable_pin_allocation_profile` test constructs a
real process heap containing an active binary and a sixteen-cell list inside a
tuple. It checks a fitting append, a pinned-backing miss returning the original
tail for complete-root fallback, and a non-bitstring typed refusal. Both frozen
release executables use the same populated-owner setup and assertions, including
unchanged original binary bytes, every list head, nil tail, successful result
bytes, and refused tail bytes. Setup, checking and teardown are included.

| Case | Operations | Baseline allocation calls | Candidate allocation calls | Calls saved |
| --- | ---: | ---: | ---: | ---: |
| fit | 100 | 4,131 | 4,031 | 100 |
| fit | 1,000 | 35,631 | 34,631 | 1,000 |
| pinned fallback | 100 | 4,031 | 3,931 | 100 |
| pinned fallback | 1,000 | 34,631 | 33,631 | 1,000 |
| typed refusal | 100 | 3,831 | 3,731 | 100 |
| typed refusal | 1,000 | 32,631 | 31,631 | 1,000 |

Heaptrack allocation stacks attribute the same exact difference to the append
facade. Fit allocates three times per operation in the baseline and twice in the
candidate; pinned fallback and refusal allocate twice versus once. The candidate
retains its root-scratch allocation. These are allocation-call counts, including
ordinary reallocation calls where applicable, rather than live-byte accounting.
Heaptrack’s injected overhead and RSS are not product measurements.

Tags `perf/gc-single-pin/final-baseline` and `final-candidate` freeze the matched
sources. The baseline restores only GC’s pin-vector staging and uses the common
term-core refactor and driver. Default-feature release builds use the same Cargo
profile and toolchain. The [packet](gc-single-pin-2026-10-14.json) retains compiler
and profiler identities, executable hashes, exact commands, profiler summaries,
work counts, digests and all append allocation stacks. Full native profiler
records remain at the packet’s on-disk scratch paths. Reproduce each leg with
`DREAM_GC_PIN_CASE=<fit|pinned|refuse> DREAM_GC_PIN_ITERS=<100|1000>
heaptrack --record-only -o <output> <executable> --ignored --exact
heap::active_writable_process_facade_tests::writable_pin_allocation_profile
--nocapture`, then inspect it with `heaptrack_print`.

The complete term and GC test runs pass, including 805 term unit tests and 33 GC
unit tests plus integration, compile-fail and documentation tests. Single-pin
checks cover foreign and stale pin rejection before the armed allocation fault,
exact-capacity refusal, root-count mismatch and ordered root output. Existing
Vec and retained callers remain covered. Formatter, affected-crate clippy and
BIF consumer compile checks qualify the accepted source. Fresh-eyes review
caught the initial generic-input ownership gap; the concrete consuming entrypoint
and strengthened driver address it.

Documentation effect: hidden owner API and maintainer storage contract. Public
BEAM behavior and the learning path remain unchanged. GC F1 is resolved.
