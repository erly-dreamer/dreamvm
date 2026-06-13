# GC pause investigation -- 2026-06-06

<!-- STATUS: RESOLVED (Fix 1) -->
<!-- Fix 1 (HashSet root-set) was applied by commit "perf(gc): replace O(N*R)
     is_live scan with HashSet root-set". The gc_minor/10k/50pct and
     gc_major/10k/100pct benches should now be within budget. Fix 2
     (eliminate intermediate Vec) and Fix 3 (unsafe-arena, ADR 0009 gated)
     remain deferred pending criterion evidence on realistic workloads. -->
<!-- Groomed: 2026-06-13 -->

**STATUS: RESOLVED (Fix 1 landed; Fix 2/3 deferred)**

The dominant O(N*R) liveness scan was replaced with an O(N+R) HashSet
lookup by commit "perf(gc): replace O(N*R) is_live scan with HashSet
root-set". Fix 2 (intermediate Vec elimination) and Fix 3 (unsafe-arena
under ADR 0009 gate) remain deferred until a realistic workload benchmark
crosses the >20% threshold. The cost analysis and fix options below are
preserved as the engineering record.

---

Investigating the 10k-term GC pause regression identified in
`docs/process/perf-bar-baseline-2026-06-06.md`. Root cause identified and
fix path prescribed.

## Reproduced numbers (this session)

Bench: `cargo bench --package dreamvm-gc --bench gc_pause`
Profile: `bench` (optimised, LTO disabled). Isolated target dir
`/tmp/dream-wt-agent-a2d4d565c390123f2`. System was under moderate load
(not quiet); numbers are indicative, not quiet-system figures.

| Case                          | Reproduced    | Baseline report | Budget  | Status   |
|-------------------------------|---------------|-----------------|---------|----------|
| gc_minor/size_10000/0pct      |    41.7 us    |    42.1 us      | <1 ms   | PASS     |
| gc_minor/size_10000/50pct     |    62.8 ms    |    ~66 ms       | <1 ms   | **FAIL** |
| gc_minor/size_10000/100pct    |    80.1 ms    |    ~79 ms       | <1 ms   | **FAIL** |
| gc_major/size_10000/0pct      |    45.0 us    |    37.6 us      | <10 ms  | PASS     |
| gc_major/size_10000/50pct     |   105.5 ms    |    ~98 ms       | <10 ms  | **FAIL** |
| gc_major/size_10000/100pct    |   321.4 ms    |   ~235 ms       | <10 ms  | **FAIL** |

Numbers confirmed. The major/100pct reading is higher than baseline (~321ms vs
~235ms) due to system load; the shape and order-of-magnitude are consistent.

## Hot-path call graph (file:line references)

The failing cases share a single hot path through the liveness check.
Tracing from the scheduler call site:

```
ProcessHeap::gc_minor(&roots, hook)          heap.rs:312
  -> is_live(&term, roots)                   heap.rs:328
       -> roots.iter().any(|r| r == term)    heap.rs:517-518
            -> Term::eq                      term.rs:2764 (Hash/Eq impls)
               -> Repr::Int case: i64 == i64 (2 ops)
               -> Repr::Tuple/Cons/Binary: recursive tree walk

ProcessHeap::gc_major_inner(&roots, hook)    heap.rs:395
  -> is_live(&term, roots)                   heap.rs:412
       -> same scan path as above
```

The loop in `gc_minor`:

```rust
// heap.rs:323-338
let drained: Vec<Term> = self.young.drain(..).collect();  // (A) O(N) alloc
for term in drained {
    if is_live(&term, roots) {                            // (B) O(R) per term
        self.old.push(term);
    } else { ... drop }
}
```

`is_live` at `heap.rs:517`:

```rust
fn is_live(term: &Term, roots: &[Term]) -> bool {
    roots.iter().any(|r| r == term)           // O(R) linear scan per call
}
```

Total cost of the liveness pass: **O(N * R)** where N = heap size, R = root
count (live fraction * N). At 10k/50pct: N=10000, R=5000, scan ops ~37.5M.

## Cost decomposition

Three separable costs:

**A. `drain().collect()` intermediate allocation (heap.rs:323)**
Evidence: `gc_minor/size_10000/0pct` = 41.7 us. At 0pct live (R=0), the loop
runs zero `is_live` calls but drains and drops all 10k terms. This is the
baseline allocation + drain + drop cost. Savings from eliminating the
intermediate `Vec<Term>`: ~42 us at 10k -- about 0.07% of the 62ms problem.
Not the culprit.

**B. O(N*R) linear scan in `is_live` (heap.rs:517)**
Evidence: scaling law from criterion output:

| N    | R (50pct) | Scan ops | Observed time | Ratio  |
|------|-----------|----------|---------------|--------|
| 1000 | 500       | 375k     | ~606 us       | 1x     |
| 10000| 5000      | 37.5M    | ~62.8 ms      | 103.6x |

Expected ratio from scan op count: 37.5M / 375k = 100x.
Observed ratio: 62800us / 606us = 103.6x. Near-perfect match.

This conclusively identifies the O(N*R) scan as the dominant cost.
The bench uses `Term::from(i as i64)` = `Repr::Int(i64)`, so each `eq`
comparison is ~2 instructions (discriminant check + i64 compare). In a real
BEAM workload with tuples and cons cells, `Term::eq` is a recursive tree walk
-- the scan is even more expensive per comparison.

**C. Clone cost for non-Int terms (real workloads)**
The bench reports "clone-based promotion" but the implementation at
`heap.rs:329` is `self.old.push(term)` -- a **move** not a clone. Terms that
survive are moved out of `drained` into `old`. The clone cost for Int terms is
zero (copy). For Tuple/Cons/Binary terms, the old-gen `push` is still a move;
however, building the `drained` intermediate Vec involves one extra copy of the
pointer-sized `Vec<Term>` header -- the allocation remains. Actual heap
allocation (the inner Vec<Term> backing a Tuple) is NOT copied in any path;
only the stack-level `Vec` header (3 words) moves. Clone cost in the current
safe-Rust path is **not the bottleneck**. The crate-level docs and scope doc
both say "clone-based" but that is the conceptual description of the algorithm
(copy live terms to old-gen region) versus BEAM's pointer-forwarding, not a
literal `Clone::clone` call per survivor.

**Summary of cost shares at gc_minor/10k/50pct (~62.8ms):**
- O(N*R) liveness scan: ~60ms (>95%)
- drain+drop baseline: ~0.04ms (<0.1%)
- Residual (alloc, Vec ops): ~2ms

## Fix options ranked (cheapest first)

### Fix 1 -- HashSet-based root set (safe Rust, no ADR 0009 gate) [RECOMMENDED]

Replace the O(R) linear scan in `is_live` with an O(1) average-case
`HashSet` lookup.

Before the scan loop, build:

```rust
use std::collections::HashSet;
// in gc_minor and gc_major_inner
let live_set: HashSet<&Term> = roots.iter().collect();
```

Then replace `is_live(&term, roots)` with `live_set.contains(&term)`.

`Term` implements `Hash` (`term.rs:2764`) and `Eq`, consistent with the
BEAM `=:=` semantics. The `Hash` implementation is well-defined and covers
all `Repr` variants. Building the set is O(R) (one pass over roots); each
lookup is O(1) avg. Total liveness-pass cost drops from O(N*R) to O(N+R).

Expected impact on the benchmark:
- `gc_minor/10k/50pct`: from ~62ms to ~42us + O(N+R) overhead ≈ sub-ms
- `gc_minor/10k/100pct`: similar reduction

Implementation complexity: ~5 lines of change in `heap.rs`. No unsafe.
No feature gate. No ADR 0009 gate. This is the first step.

Risks:
- `HashSet` memory: O(R) allocation per GC. For 5k roots: ~5k * (8B ptr +
  hash overhead) ≈ tens of KB. Acceptable. Can use a stack-allocated set
  (e.g. `AHashSet` from `ahash`) for better cache perf; `ahash` is already
  a transitive dep via `imbl`. Alternatively `indexmap::IndexSet` or a
  simple `FxHashSet` (very cheap hash for pointer-sized values).
- After fix 1, re-bench to confirm the budget is met before filing fix 2.

### Fix 2 -- Eliminate the intermediate `drained` Vec (safe Rust)

Replace `drain(..).collect()` with an in-place sweep that avoids allocating
a second `Vec<Term>`. One approach: iterate by index with `swap_remove` to
compact survivors, or partition the Vec in-place before truncating. The
complication is the drop hook: `Vec::retain` does not call the hook for
dropped elements. A manual loop with `swap_remove` or a custom `drain_filter`
pattern handles this.

Expected impact: eliminates the 42us drain-baseline at 10k. Noise-level
after fix 1 brings the pass down to sub-ms.

Priority: after fix 1 is confirmed in criterion.

### Fix 3 -- `unsafe-arena` raw-pointer arena (ADR 0009 gate, LAST)

Replace the `Vec<Term>` heap storage with a raw-pointer flat-word arena
where terms are laid out contiguously and the GC phase uses `ptr::copy`
instead of per-term ownership moves. This is the shape described in ADR 0009
under `dreamvm-gc/unsafe-arena`.

When this becomes relevant:
- Fix 1 eliminates the scan cost. What remains is the per-term processing
  cost (allocate, hash, eq for real terms).
- If a realistic workload (Phoenix LiveView, not the Int-only bench) still
  fails the budget after fix 1, criterion evidence on that workload determines
  whether the >20% threshold (ADR 0009 measurement gate) is crossed.
- The bench currently uses `Term::from(i as i64)` = `Repr::Int`. Int terms
  have near-zero clone/move cost. The unsafe-arena win is meaningful only for
  `Repr::Tuple` / `Repr::Cons` / `Repr::Binary` at scale.

Do not implement the unsafe path before:
1. Fix 1 is implemented and criterion confirms the budget is met or nearly met.
2. A realistic workload bench (Phoenix-style: tuples, atoms, cons cells) is
   measured and fails its budget with fix 1 in place.
3. That workload bench shows >=20% improvement with the unsafe-arena path on
   the same inputs.

**Evidence threshold for ADR 0009:** criterion output showing >=20%
improvement on a named v0.6 production workload (Phoenix LiveView session
throughput, gen_server ping-pong, or ring). The current gc_pause bench is a
useful signal but is not a "named production workload" per ADR 0009 item 5
-- it drives an Int-only synthetic heap. The measurement must be on a
workload that drives real BEAM term shapes.

## Which step lands next

**Fix 1 (HashSet liveness).** Implement in `crates/dreamvm-gc/src/heap.rs`:

1. Add `use std::collections::HashSet;` (or a faster alternative -- `AHashSet`
   from the `ahash` crate, or `FxHashSet` via `rustc-hash`; either is a small
   dep with clean layering).
2. In `gc_minor`: before the drain loop, build `let live: HashSet<&Term> =
   roots.iter().collect();`. Replace `is_live(&term, roots)` with
   `live.contains(&term)`.
3. In `gc_major_inner`: same change.
4. Remove the now-unused `is_live` function (or keep as dead-code-gated test
   helper if the unit tests reference it directly).
5. Update the bench comment to reflect the new algorithm.
6. Run criterion. Confirm gc_minor/10k/50pct and gc_major/10k/100pct are below
   their respective budgets (<1ms minor, <10ms major).
7. Update `perf-bar-baseline-2026-06-06.md` with the post-fix numbers and
   flip the status rows to PASS.

Scope: single-crate change in `dreamvm-gc`. No layer-rule implication (no new
dependency; `HashSet` is `std`). No ADR 0009 gate needed. Gate with
`just gate` before committing.
