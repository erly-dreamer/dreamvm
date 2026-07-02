# arc A -- non-atomic intra-process boxed refcount (the highest-leverage data-model lever)

- **Lever**: under the shipped `unsafe-arena` flip a boxed `Term` is an
  `Arc<Boxed>`, so every clone/drop of a tuple/pid/ref/map/binary/float/bignum/fun
  pays an ATOMIC refcount RMW. A BEAM process is single-threaded over its own heap
  (C BEAM terms are bare pointers, zero per-access refcount), so the atomic is
  pure overhead within a process.
- **Status**: SCOPED (this doc), not implemented. Correctness-critical (a wrong
  split is a data race = the #1 non-negotiable), so design-first.
- **Confirmed the top structural lever (2026-07-02):** `perf` of
  `docs/perf/rigs/gs_pingpong.escript` (gen_server:call, the real pingpong
  exit-criterion class, 13.8x off OTP) showed the app-path cost SPREAD, with
  `Term::clone` ~2.9% + `Term::drop` ~3.5% + `Arc::drop_slow` the largest
  addressable non-dispatch cluster -- and it grows with record/map/binary density
  (invisible to fib/sieve, which stay in immediate `i61`s). The `term_alloc`
  meter already quantifies it: `clone_drop` is a near-constant ~8.6 ns atomic RMW
  for ALL boxed shapes under `unsafe-arena`.

## Where the cost is

Only under `unsafe-arena` (the shipped default). The word is one `Arc<Boxed>`
reference (`tagged.rs` `boxed_alloc` / `boxed_dealloc`, C4 section 9.11 option a);
`clone` = `Arc::clone` (atomic inc), `drop` = `Arc::drop` (atomic dec + maybe
free). The interpreter clones a boxed term into a register on every read
(`eval_operand`) and drops it on overwrite/return, so the RMW traffic is
per-operation, not just per-message. (The Box-RAII flip has no refcount but
deep-copies on clone -- 24-25x for structured shapes -- so it is not the answer.)

## The design: `Rc` intra-process, `Arc` only for genuinely-shared off-heap

DREAM already has the boundary primitive: `OffHeapTerm::detach`
(`term/src/off_heap.rs`) copies a term into the heap-independent, table-owned
`Box`-RAII off-heap form. Everything that OUTLIVES or LEAVES a process heap
already goes through it -- ETS/persistent_term storage, the compiled-match-spec
cache, dist/timer messages. So the split is:

- **intra-process boxed = non-atomic `Rc`-style** (the process arena; single
  threaded).
- **shared/off-heap = `Arc`** (ETS, persistent_term, cross-process binaries) --
  reached only via `detach`, which already exists.

## The crux (why this is NOT a quick change): the `Send` boundary

`Rc` is `!Send`. Terms cross a THREAD boundary in three places, and each must be
handled or the split is a data race:

1. **Cross-scheduler process migration (R6 steal/rebalance).** The whole process
   -- arena + its `Rc`-bearing terms -- moves to another scheduler thread
   (`MigratableProcess`). A process runs on ONE thread at a time (migration is a
   handoff, not concurrent access), so it is SAFE to move, but `Rc: !Send` means
   the compiler rejects it. Options: (a) a custom `ProcRc` that is `unsafe impl
   Send` justified by the "single-threaded-at-a-time, ownership fully transferred
   at the handoff" invariant (what C BEAM effectively relies on -- bare pointers
   moved with the process); (b) convert `Rc`->`Arc` (or a full arena copy) at the
   migration handoff (simpler, but a per-migration cost). (a) is the real design;
   it needs the handoff to be a proven exclusive-ownership transfer (no aliasing
   `Rc` left on the origin thread) -- audit `pack_task`/`install_migrated`.
2. **Cross-scheduler mailbox send.** The message is deep-copied at the send
   boundary and crosses to the recipient's inbox (a `Send` channel). The copy is
   built on the SENDER thread but owned by the RECIPIENT -- so the copied term
   must be Send in transit. Detach to off-heap (`Arc`) for the in-transit payload,
   re-materialize as process-local `Rc` at the recipient's drain. (The N=1 /
   same-scheduler send is already a local copy -- stays `Rc`.)
3. **The in-process erly host / substrate seams** that build terms off the
   scheduler thread (`dreamvm-node-substrate`) -- already off-heap by ADR 0014;
   confirm they never hold a process-local `Rc`.

## Validation plan (before ANY merge)

1. `term_alloc` + `term_copy` benches (both flip states) -- the clone RMW must drop
   (target: from ~8.6 ns atomic to a non-atomic RMW) with NO construct regression.
2. `gs_pingpong` + a record/map-heavy bench -- the app-path `Term::clone`/`drop`
   cluster must shrink.
3. **Data-race validation is mandatory** -- run the migration + cross-scheduler
   mailbox suites under ThreadSanitizer or `loom` (the cross_sched loom harness
   exists), because a mis-handled `Send` boundary is a UAF/race, not a wrong value.
4. Full workspace BOTH flips + differential vs OTP (the split must be
   behaviourally invisible to pure-BEAM code).

## Relationship to the shipped work

This is the residual after the 2026-07-02 message-passing campaign (the trace-gate
Arc RMW #31, ProcessTable/pool pid-keying, the per-slot-drain fixes, inline
tuples -- message-passing 2.75x). Those removed the per-SLOT and per-LOOKUP RMW/
alloc costs; this removes the per-TERM-OPERATION refcount RMW, the last big
data-model cluster on the safe path. It is independent of the JIT (the other big
dispatch lever, an unsafe-path feature gate). Large, multi-week,
correctness-critical -- a dedicated effort, driven by the term benches.
