# arc A -- non-atomic intra-process boxed refcount (the highest-leverage data-model lever)

- **Lever**: under the shipped `unsafe-arena` flip a boxed `Term` is an
  `Arc<Boxed>`, so every clone/drop of a tuple/pid/ref/map/binary/float/bignum/fun
  pays an ATOMIC refcount RMW. A BEAM process is single-threaded over its own heap
  (C BEAM terms are bare pointers, zero per-access refcount), so the atomic is
  pure overhead within a process.
- **Status**: **IMPLEMENTED + VALIDATED + MERGED 2026-07-02.** Per-box refcount kind
  (bit-48 `BOXED_ATOMIC_FLAG`): process-local boxes are non-atomic `Rc` (the win),
  SHARED-cross-thread boxes are atomic `Arc`. See "## SHIPPED" below; the rest of this
  doc is the design/debug trail that led here.

## SHIPPED (2026-07-02)

`boxed_alloc` reads a thread-local (`with_shared_boxes` / `OffHeapScope` set it) to
choose `Rc` (process-local) vs `Arc`+`BOXED_ATOMIC_FLAG` (shared); `clone_word`/
`boxed_drop`/`boxed_take`/`boxed_strong_count` recover the kind from the word bit and
dispatch atomic-vs-not (so the collector needs no change); `boxed_ptr` masks bit 48
(0 for canonical userspace pointers on 4-level paging; `debug_assert` guards it). The
two shared sources (ASan-pinpointed): **module literals** (baked into the shared
`Arc<DreamModule>`, atomic via `OffHeapScope` which already wraps lowering) and the
**off-heap form** (ETS / persistent_term / cross-sched transient / detach, atomic via
`copy_into(Arena::off_heap())` -> `is_off_heap()`).

**Validation (UB-critical -- validated accordingly):** workspace 632/0; BOTH flips
build; FOUR multi-scheduler ASan (`-Zsanitizer=address`) stress rigs CLEAN at -S8 --
`mscheduler_stress` (literals), `ets_stress` (off-heap), large-binary cross-process,
`spawn_stress` -- all double-freeing under a blanket swap, all byte-identical to OTP.
**Perf:** message-passing ~2-4% (pingpong 1700->1670, gen_server 3652->3496); modest
because atoms/literals stay atomic. VALIDATE any change with `mscheduler_stress` +
`ets_stress` under ASan. A FIFTH, permanent slice covers the process-independent
STATIC stores that the stress rigs never reach: `trace_config_uaf` (cpu_topology /
error_logger / system_logger / system_monitor / system_profile) -- three of those
were shipped raw-box UB found via this rig (2026-07-03, the third confirmed
stored-term-outlives-arena defect). See
[Off-heap ownership findings](serving-multisched-stall.md#off-heap-ownership-findings)
for the rule and recipe; the rig is
`docs/perf/rigs/trace_config_uaf.escript`.
- **FOURTH source (2026-07-09, JIT-shim static cache):** `shim_store_bool`
  (`dreamvm-jit-cranelift`) cached its `true`/`false` result terms in
  `static OnceLock<Term>`s built with a BARE `Term::atom` (a process-local,
  NON-atomic `Rc` box), then handed `.clone()`s to every scheduler thread that
  JIT-ran a boolean guard. Concurrent `store_register` clone/drop across
  schedulers raced the non-atomic refcount -> premature free -> UAF. This is the
static-store class again, but a JIT path the `trace_config_uaf` rig (BIF/config
  stores) never reaches; it surfaced only under a JIT-heavy multi-scheduler
  macro-workload (`dreamvm mix compile`, ~1-in-5 aborts: `malloc(): unaligned
  tcache chunk` / SIGSEGV / wrong-value compiler crashes). Fix: build the cached
  term under [`with_shared_boxes`] (the module-literal idiom -> atomic `Arc`
  box). Guard: `Term::is_atomically_owned()` + the `store_bool_caches_thread_
  shareable_terms` unit test; end-to-end proof was the nightly ASan
  `dreamvm mix compile` repro (fired within 2 rounds pre-fix, 0/20 post-fix).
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

## EMPIRICAL BLOCKER 2026-07-02: blanket Arc->Rc HEAP-CORRUPTS -- the off-heap alloc path

The 5-site `std::sync::Arc` -> `std::rc::Rc` swap was IMPLEMENTED on top of arc B +
the bridge, compiled, and passed dreamvm-term single-thread (363/0). Then a
multi-scheduler cross-process stress (`docs/perf/rigs/mscheduler_stress.escript` --
64 procs on `-S8` exchanging boxed tuples/pids/refs/binaries/lists) **DUMPED CORE on
every run**: `malloc(): unaligned tcache chunk detected` -- a DOUBLE-FREE from the
non-atomic `Rc` count being RMW'd by two threads and hitting zero early. Reverting to
`Arc` made the exact same stress pass (56238336, stable). So the blanket swap is
UNSOUND, and the bridge (deep_copy makes fresh boxes) was necessary but NOT
sufficient. **Validate arc A with this rig -- it caught the UB in one `-S8` run.**

**ASan CORRECTION 2026-07-02 (the hypothesis below was WRONG -- the real culprit is
MODULE LITERALS, not the off-heap send path).** Built with `-Zsanitizer=address` and
re-ran the stress: ASan reported a HEAP-USE-AFTER-FREE whose freed object was
"previously allocated by `dreamvm_ir::lower::lower_operand_val`" -- a MODULE LITERAL
(a constant term, e.g. a `{nested,tuple}`/list baked into the loaded `DreamModule` at
lower time). Scheduler thread T34 dropped its `Rc<Boxed>` (`store_register` ->
`Rc<Boxed>::drop_slow`) while another thread cloned it (`put_tuple` ->
`eval_operand` -> `Term::clone`). The `DreamModule` is ONE shared `Arc<DreamModule>`
across every scheduler thread, so ALL processes that reference a module literal share
the SAME boxed term, and its non-atomic `Rc` count is RMW'd concurrently from
multiple threads -> premature free -> UAF. Confirmed steal is OFF everywhere
(`steal_on=false`), so migration is NOT involved -- purely shared-literal contention.
The shared-cross-thread term sources are therefore (at least): **(1) module literals
(dreamvm-ir lowering)** -- the dominant one ASan caught; (2) the off-heap form
(copy_into off_heap: ETS/persistent_term/cross-sched transient). BOTH must alloc
ATOMIC `Arc` boxes; process-arena stays `Rc`. Enumerating ALL shared sources is the
completeness-critical part -- ASan (`-Zsanitizer=address` + `mscheduler_stress.escript`
`-S2`) is the tool: it pinpoints each missed source's alloc site exactly. The
`boxed_alloc`-is-flip-determined framing below is right in SPIRIT (shared boxes need
atomic) but the OFF-HEAP was not the (only) offender -- the LITERALS were.

**Root cause: `boxed_alloc` is FLIP-determined, not ARENA-determined.** The off-heap
form (`Term::copy_into(&mut Arena::off_heap())` -- used for ETS, persistent_term, AND
cross-scheduler transient delivery / detach) allocates its boxes through the SAME
`boxed_alloc`, which under `unsafe-arena` is now `Rc`. But off-heap boxes are
GENUINELY SHARED CROSS-THREAD (that is their entire purpose) -- so they REQUIRE the
atomic `Arc`. A blanket swap makes the off-heap boxes `Rc` too, and the cross-thread
refcount RMW races. The atomic was load-bearing for the OFF-HEAP boxes, not (only)
the binary bytes.

**So the real arc-A design is a PER-BOX refcount-kind distinction, not a swap:**
- process-arena boxes (single scheduler thread) = non-atomic `Rc` -- the win.
- off-heap boxes (ETS / persistent_term / cross-sched transient / detach) = atomic
  `Arc` -- OR make the off-heap arena `Box`-RAII single-owner with copy-on-read (if
  every off-heap READ already copies into the reader's arena; VERIFY that -- if any
  read shares the off-heap term, Box-RAII single-owner also breaks).
The choice is made at ALLOC (the arena is known there) but must be recoverable at
CLONE/DROP (`clone_word`/`boxed_drop` see only the word) -- so the refcount-kind has
to be ENCODED (a spare word bit / a distinct primary tag) so drop picks atomic vs
non-atomic. This is the "tagged shared bit" design, materially more than arc B + the
bridge + the 5-site swap. It is the concrete remaining arc-A effort.

## BLOCKER found 2026-07-02 (refines the design): entangled with arc B (binary sharing)

A blanket `Arc<Boxed>` -> non-atomic `Rc<Boxed>` in `tagged.rs` (the 5 boxed
refcount sites: `boxed_alloc` 335 / `boxed_take` 495 / `boxed_drop` 538 /
`boxed_clone_word` 574 / `boxed_strong_count` 619) is NOT sound as-is, because
**`deep_copy_word` SHARES a large binary's `Arc<Boxed>` across the copy**
(`tagged.rs:1439`, the >64B zero-copy optimization) -- and if that copy crosses to
another scheduler thread, a non-atomic `Rc` refcount would be RMW'd by two threads
= a data race. So the refcount atomicity is load-bearing for exactly the
large-binary cross-thread share.

Three ways forward (the design decision the dedicated effort must make FIRST):
1. **arc-B first (clean):** give `Boxed::Binary` a separate `Arc<[u8]>` backing
   (the refc-binary lever), so the BYTES carry their own atomic refcount shareable
   cross-thread, and the `Boxed` WRAPPER becomes non-atomic `Rc`. deep_copy_word
   then shares the `Arc<[u8]>` (atomic, safe) inside a fresh `Rc<Boxed>`. This
   decouples the two and is the right end state, but it means doing arc B first.
2. **Copy large binaries in deep_copy_word (simple, has a regression):** drop the
   large-binary zero-copy share; always copy. Makes `Boxed` fully `Rc`-able, but
   regresses large-binary cross-PROCESS message passing (measure against the http
   exit-criterion class before accepting).
3. **Confirm deep_copy_word is intra-thread-only** -- **VERIFIED FALSE 2026-07-02,
   this option is CLOSED.** `deep_copy_word` IS the cross-process / ETS /
   cross-scheduler copy path (`gc/src/collector.rs:1998`; `Term::copy_into(off_heap)`
   runs the `deep_copy_word` body for message-send), and it SHARES a large binary's
   `Arc<Boxed>` across that copy -- `tagged.rs:1439-1474`: "large binary copy shares
   the SAME Arc word (refc bump, no byte copy)", OTP's `copy.c:836` refc-binary bump,
   so a 1 MB cross-node/cross-scheduler message is O(1). So a cross-SCHEDULER send of
   a large binary genuinely refcounts ONE `Arc<Boxed>` from two threads (sender drops
   its ref on its thread, recipient on its). A non-atomic `Rc` there is a data race.
   The cross-thread share is real; option 3 does not hold.

**RESOLUTION (2026-07-02): the path is option 1 (arc-B first).** Options 2 and 3 are
out -- 3 is disproven above; 2 (always-copy large binaries) regresses the O(1)
large-message property OTP guarantees, a BEAM-behaviour-visible slowdown on the http/
large-payload classes. So arc A is GATED ON arc B: `Boxed::Binary` must carry a
separate `Arc<[u8]>` (or equivalent) whose atomic refcount is shareable cross-thread,
leaving the `Boxed` WRAPPER free to become non-atomic `Rc` (the arena arc). Then
`deep_copy_word` shares the `Arc<[u8]>` (atomic, safe) inside a FRESH `Rc<Boxed>`.
arc B is itself real work, SCOPED in `arc-b-refc-binaries.md` (thread the backing
through construction / sub-binary / match-context / ETF / NIF / ETS-key / send). Sequence: **arc B, then the 5-site
`Arc`->`Rc` conversion, then TSan/loom the migration + cross-scheduler mailbox
suites.** This is the confirmed shape of the dedicated effort -- no shortcut.
