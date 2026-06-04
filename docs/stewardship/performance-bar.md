# Performance bar

What DREAM commits to on performance, what it doesn't, and how
performance claims get measured rather than asserted.

## The bar is BEAM-relative

DREAM is positioned as a Rust BEAM-compatible VM. Performance
comparisons are against the C BEAM running the same `.beam` files,
not against an absolute number.

The bar at each milestone:

- **v0.1 (interpreter)**: "don't be embarrassing." A factorial
  benchmark should run within ~10x of C BEAM; basic Erlang
  programs should not be 100x slower. The interpreter is the
  interpreter; competitive numbers come at v0.4 with JIT.
- **v0.2-v0.3 (scheduler + GC + behaviours)**: still within ~5x
  of C BEAM on the headline benchmarks (factorial, prime sieve,
  gen_server ping-pong). Tightening as the substrate matures.
- **v0.4 (Cranelift JIT)**: competitive with C BEAM on hot loops
  (1-2x). Type-specialized dispatch is the headline lever per
  `~/projects/dreamvm-docs/jit-cranelift/`.
- **v0.5 (Phoenix LiveView)**: G1a + G1b cluster acceptance green
  end-to-end against three real OS processes over mTLS. The
  v0.5-original throughput target ("within 1.5x of C BEAM") and
  cold-start target ("<100ms") are restated as **v0.6 bars**: the
  cluster-acceptance gate is the v0.5 headline, the perf bars
  land with the Tier 2 JIT in v0.6.

  Trajectory measurement at v0.5 *is* a v0.5 deliverable
  (`docs/process/v0.5-readiness-walk.md` records the baseline so
  v0.6 has a starting number).  See also the *Re-baseline rationale*
  section below.

These are bars, not targets. A crate that ships within the bar is
fine; one that beats it doesn't get extra credit.

## Per-crate performance budget

Every crate's scope doc declares:

- **Workload.** What operation matters. ("load factorial.beam";
  "interpret one reduction"; "atom interning lookup".)
- **Budget.** The numeric bound. (`< 50us per .beam load`; `<
  20ns per instruction dispatch`; `< 100ns per atom lookup`.)
- **Benchmarks.** The criterion or built-in benchmark that
  measures the workload against the budget.

"Don't be embarrassing" is acceptable as a budget for cold paths
when named explicitly. A scope doc that says `Cold path: don't be
embarrassing -- targets within 10x of C BEAM, not measured` is
honest; one that omits the bar is not.

## Not doing unnecessary work

The baseline is "don't do unnecessary work in the first place,"
not "optimize later." A reasonable implementation that avoids
gratuitous allocation, gratuitous cloning, and gratuitous indirection
clears the v0.1-v0.3 bars without any optimization pass. The point
of measurement is to catch the cases where reasonable code happens
to be wrong, not to chase a number.

Cost compounds: a 10ns extra step on a per-instruction hot path is
visible on a million-instruction benchmark. Per-instruction work
gets the closest reading.

## Worth doing without a benchmark

When the change preserves or improves readability:

- Consolidate redundant work (one pass instead of two).
- Pick the right data structure (HashMap when you want lookup,
  not Vec scan).
- Avoid an obvious unnecessary clone.

These are fine to land without a microbenchmark. The cost of being
wrong is small (the code was already cleaner); the cost of
benchmarking every cleanup is high.

## Need a benchmark first

When readability cost is real:

- Clever encoding (NaN-boxing, custom interners, bit-packed
  representations beyond what the design document already
  specifies).
- Big-O improvements without a realistic N.
- Optimization on a cold path.
- Branch hints, `#[inline(always)]`, manual loop unrolling.

These need a microbenchmark showing the improvement is real before
they land. "I think this is faster" is not a reason; "this is 3x
faster on the hot-path benchmark" is.

## Re-baseline rationale (v0.5 readiness walk decision)

The v0.5-original commitment named two perf numbers --
`<=1.5x C BEAM throughput` and `<100ms cold start` -- alongside the
G1a + G1b cluster-acceptance gate.  The Z5 readiness walk
(`docs/process/v0.5-readiness-walk.md`) reads the workspace and
finds:

- **Cluster acceptance:** READY.  `just acceptance` is 11/0 across
  three real OS processes over mTLS, the v0.5 substrate program
  (Phases 0-7) cleared the BEAM-node half and the Phoenix headline.
- **Cold start:** measured ~1030ms at v0.5 readiness (the
  single-daemon dist-less variant, release binary, no-distribution
  acceptance app).  ~10x over the 100ms target.  Closing the gap
  needs either AOT prebake of the OTP boot script or the Tier 2 JIT
  lifting the boot path -- both are v0.6 substrate work, not v0.5
  Phase 7 scope.
- **Throughput:** not yet measured.  The companion harness
  (`scripts/perf-throughput.sh`, sibling to the Rust perf test) is
  v0.6 scope: the C BEAM oracle needs `mix phx.server` running
  side-by-side with `dreamvm-cli`.

Per ADR 0007, v0.5 is the **first 1.0-eligible** milestone, not the
**production-ready** milestone.  The 1.0 trigger names "external
consumer + ~3 months API soak" as the gate -- which means v0.5 is
allowed to ship without the perf-bar numbers closed if (a) the
cluster-acceptance gate is green, (b) the trajectory toward those
numbers is *measured* and recorded so v0.6 knows the starting
position, (c) the docs are honest about what is shipped.

This re-baseline does (a) + (b) + (c).  The v0.5 tag commits to:
"the Phoenix headline runs on a 3-node DREAM cluster with TLS,
PubSub, Presence, and hot reload."  v0.6 commits to closing the
perf bars and the external-adopter UX (the persona-surfaced gaps
in `backlog.md` *Post-v0.5 doc gaps from G2 personas*).

## What DREAM does not promise

- **"Faster than C BEAM out of the box."** v0.1-v0.3 interpreter
  is not going to beat C BEAM at general workloads. The headline
  is BEAM-compat first, performance second; JIT brings the
  competitive numbers.
- **Sub-millisecond GC pauses at v0.1.** The v0.1 heap shape is
  the BEAM-default per-process heap; GC pauses are bounded but
  not engineered for hard-realtime. Realtime per-pool GC lands
  per `~/projects/dreamvm-docs/gc-strategy/` at v0.2+.
- **Startup latency under 1ms.** Sub-millisecond is post-v0.5
  work. v0.1 targets <50ms cold; v0.5 targets <100ms cold for the
  Phoenix application shape.
- **Zero-allocation hot paths.** DREAM allocates where the design
  calls for it. Allocation is not the enemy; gratuitous
  allocation is.

## Regression discipline

Per-PR microbenchmarks are not a v0.1 commitment. The per-milestone
benchmark suite (per `~/projects/dreamvm-docs/benchmarking/`)
runs at release-readiness time, not per-PR. Regression detection
matters when the absolute numbers matter; for v0.1-v0.3, the
absolute numbers are bounded by "don't be embarrassing" and the
correctness bar is doing the heavy lifting.

Once v0.4 JIT lands, the per-release benchmark sweep becomes a
gate. The discipline shape is per
`~/projects/dreamvm-docs/benchmarking/discussion.md`.

## Honesty

Performance claims have workload + budget + measurement. "DREAM
is 2x faster than C BEAM" is meaningless without naming the
workload; "DREAM runs the factorial benchmark in 1.2x of C BEAM
on $hardware, measured by $tool" is the shape we accept.

Gaming a benchmark (special-case-ing the input, hand-tuning for
a single corpus, picking the workload that flatters DREAM) is the
explicit anti-pattern. The benchmarks live in the workspace and
the methodology is documented; reviewers can re-run the numbers.
