# DREAM backlog

The durable v0.6 queue. The rolling plan -- *Now* plus the
immediately-next item -- lives in `plan.md`; this doc holds
everything queued behind it.

v0.6 is the production-grade BEAM replacement milestone: full OTP
parity, no known incompatibilities, comparable-or-better perf vs
C BEAM, no DREAM-shaped extensions in scope. 1.0 follows v0.6 per
ADR 0007. See `docs/design/02-roadmap.md`.

> **RULE -- delete-on-completion (no tombstones).** When a chunk
> LANDS, its backlog entry is **REMOVED** from this file. The durable
> record is the git commit plus the design / scope / crate doc -- never
> a "-> LANDED" / "DONE" / "CLOSED" / "RESOLVED" / "(done)" marker left
> in place here. Marking an entry done instead of deleting it is a
> process error; this file is forward-looking only and carries no
> history. A forward entry MAY name a landed prerequisite when it
> genuinely sharpens the remaining work (e.g. "build X on the now-landed
> Y seam"), but a past-tense done-record is not a forward entry.

Division of labour:

- **Per-crate engineering detail** lives in each crate's
  `docs/crates/<name>.md` *Deferred* / *Out of scope* section.
  This doc carries a one-line pointer per such item.
- **Cross-cutting work** lives here in full.
- **Genuine open questions** stay in `plan.md` *Open questions*;
  this doc is decided-not-done only.
- **Out of scope** items are named explicitly so a cold reader
  sees what we declined.

**Grooming** rides chunk boundaries: close done (delete the entry
per the rule above), reclassify stale, promote ripe. This doc is
forward-looking; tombstones belong in git.

## Classification

Per `docs/stewardship/scope-and-completeness.md`:

- **v0.6-IN (BEAM-compat parity)** -- DREAM's observable behaviour
  diverges from C BEAM on a real `.beam` input. Must fix for v0.6.
- **v0.6-CONTINGENT** -- DREAM's *result* is BEAM-faithful; the
  *cost* differs. Lands only if the perf bar in
  `docs/stewardship/performance-bar.md` measures the gap.
- **ERLY-OWNED** -- primitive belongs in `~/projects/erly/`;
  DREAM consumes via thin wrapper.
- **v0.6-OUT** -- out of v0.6 scope per the reframe; named here
  so a cold pickup sees the decline.

---

# v0.6-IN -- BEAM-compat parity

## Substrate / scheduler readiness

> **Governing direction: `docs/design/multi-scheduler-runtime.md` +
> ADR 0014 (accepted).** The N-thread runtime design is the authority:
> N dedicated OS threads, one scheduler/thread over a shared
> `Arc<Environment>`, tokio separate for trap futures; Chase-Lev
> work-stealing (`crossbeam-deque`); per-scheduler MPSC inbox for
> cross-scheduler send. The entries below are the residuals the runtime
> buildout did not close.

- **Cross-table process migration mid-flight.** A *running* process is
  not migrated between scheduler tables once it materializes; the
  `Stealer` seam (`PriorityQueue::stealers()` / `Pool::stealers()`) is
  in place but the steal-on-idle migration policy + the
  migration-FIFO-flush loom harness are owed. Per ADR 0014 this is the
  H6 port-migration follow-on (ports also pin to their owner scheduler
  until it lands). See `multi-scheduler-runtime.md` "After R6".
- **Per-seam loom harnesses (ADR 0014 DoD).** The harnesses named in the
  design's "loom concurrency-test DoD" (work-stealing deque integration,
  `DistInboxRouter` sharding, `PortTable` notify race,
  `AsyncBifVmState` isolation, migration-FIFO flush) still owe coverage.
  The `SocketDeliveryRegistry` harness is the template.
  (Also tracked under Test infrastructure.)
- **Mid-run preemption (JIT only).** The *interpreter* preempts at
  function boundaries (`LatencyPolicy::should_yield(fcalls <= 0)` ->
  `InterpError::Yielded`); the gap is **JIT Tier 1**, which does not
  generate yield-safe suspension points. Per ADR 0014 this does NOT
  block multi-scheduler; it slots into the same `Yielded`
  machinery when the JIT becomes a headline execution path.
- **`fairness_redistribution_oracle` push-rebalance test is flaky. -- RESOLVED.**
  `producer_consumer_redistributes_under_push_rebalance` was flaking ~4/15
  runs ("0 moved off scheduler 0") because the multi-threaded phase used a
  fixed 300ms `sleep` that could expire before push-rebalance fired on a
  loaded host. Fixed by replacing the fixed sleep with a drive-until-condition
  loop: a shared `push_fired: Arc<AtomicBool>` is set the moment any sibling
  scheduler thread detects `process_count > 2` (evidence push-rebalance fired),
  and the main thread stops all threads only after that signal -- with a 20s
  wall-clock deadline as hang-guard only. Confirmed 15/15 green after fix.
- **ring's Gate-2 residual is NOT a per-slot sched/spawn lever -- localised
  + closed for the substrate lanes (2026-06-14).** A `dreamvm-sched` +
  `dreamvm-process` profiling pass measured that `ring` runs ~50-90 token
  hops per `run_one` slot (4000-reduction budget; `ring(100,1000)` =
  100 000 hops in 1 103 slots), so all per-slot overhead (the
  `ProcessBifCtx` rebuild's ~15 `Arc` clones + 2 `RwLock<Arc<_>>` reads,
  the trace/profile hooks, the heap-arena bracket) is amortised ~90x and
  is immaterial. Built + measured two candidate per-slot reductions (a
  generation-guarded snapshot cache for the `init_args`/dispatch-table
  RwLock reads; an `AtomicBool` fast-path gate for the unconditional
  `system_profile` emits): interleaved A/B (21 reps each) moved
  single-thread `ring(2000,2000)` by +0.4% (noise) -- **reverted** under
  "keep only what helps". Also confirmed the empty per-spawn collections
  already allocate nothing (Rust std lazy), and the `mailbox_tokens`
  64 B-`Option`-per-message queue costs ~1.4 ns/op (boxing saves ~0.2%).
  **Lever redirected:** ring's per-hop cost is the dispatch loop
  (`dreamvm-interp`, the ADR-0018 dispatch-encoding/IR-count lever) + the
  per-message `Term::copy_into` (`dreamvm-gc`/`dreamvm-term`), the same
  layers that bound fib/sieve -- not a distinct substrate lever. The
  per-slot `RwLock` reads stay a real N>1 contention point; revisit only
  with a multi-scheduler contention measurement. See
  `docs/process/perf-bar-current-2026-06-14.md` ("ring lever localisation")
  + `docs/crates/dreamvm-sched.md` / `dreamvm-process.md`.
- **gen_server's Gate-2 residual is NOT the process-side mailbox -- the
  mailbox is already optimal for the call/reply round-trip (localised
  2026-06-14, `dreamvm-process`/`dreamvm-mailbox` lane).** A profile-guided
  pass attacked gen_server's "mailbox + dispatch" residual from the mailbox
  data-structure side. Findings, with `erl_message.c` /
  `erl_proc_sig_queue.h` comparison:
  - **Save-pointer optimisation is present and BEAM-correct.** `Mailbox`
    carries `save_ptr`; `try_receive` / `peek_current` + `advance_save` +
    `consume_current` + `reset_save` implement OTP's
    `erts_msgq_set_save_first/_next/_end` exactly: scan from the save
    pointer, advance to the tail on a failed scan (skipping the rejected
    prefix on re-entry), reset to head on consume, reset to head on timeout.
    DREAM is NOT re-scanning from the head per arrival. The O(n^2)
    selective-receive trap the lever brief feared does not exist.
  - **Enqueue is O(1)** (`VecDeque::push_back`); the gen_server reply match
    is a **front match** (mailbox depth ~1 in the steady state, save_ptr=0),
    and `VecDeque::remove(0)` is O(1) (it pops the near end). The whole
    mailbox round-trip costs **~14 ns** (criterion `mailbox/front_match`);
    against the ~18-21 us/call gen_server total that is < 0.1%. The mailbox
    is not the lever; gen_server's residual is the **dispatch loop** (the
    OTP gen_server interpreted stack, ADR-0018 dispatch-encoding/IR-count)
    + the per-message `Term::copy_into` -- the same layers that bound
    ring/fib/sieve, NOT a distinct process-side lever.
  - **The `mailbox_tokens` token-slot box -- DONE at FAN-OUT scale
    (2026-06-14).** The ring/gen_server pass rejected it at mailbox depth ~1
    (64 B `Option<SeqTraceToken>`/msg, ~1.4 ns/op, ~0.2% on ring). That verdict
    held only for the gen_server shape; the **fan-out** shape (one publish to N
    subscribers, the Phoenix-PubSub workload, NOT exercised by ring) amplifies
    it: the token slot is 8x the 8 B `Term` slot, so every fresh subscriber
    mailbox pays a token-queue realloc 8x larger than its message queue, N times
    per broadcast. A focused fan-out microbench (`dreamvm-process`
    `benches/send_envelope.rs`, immediate payload so the copy is a word copy and
    the envelope dominates) measured boxing the slot to
    `Option<Box<SeqTraceToken>>` at **~17% (fan-out 64) / ~10% (fan-out 256)**
    faster under `--features unsafe-arena`; `None` is a free null pointer and the
    `Some` heap allocation is paid only when seq_trace is active (mirrors OTP's
    inline `ERL_MESSAGE_TOKEN`, free when `am_undefined`). The feared cross-crate
    API churn was zero: `Box`'s `Deref` made every external (test-only) read
    site compile unchanged and the public `push_with_token` /
    `consume_current_message_token` signatures stayed `Option<SeqTraceToken>`.
    seq_trace lockstep (the desync-fix tests) green both flip states. The
    residual fan-out-256 cost is the two per-mailbox `VecDeque` first-push
    reallocs + working-set pressure across N fresh processes -- a deeper
    allocator/cache lever, separate from the token slot. See
    `docs/crates/dreamvm-process.md` ("send-envelope fan-out lever").
  - **Two genuine findings recorded as separate follow-ups (NOT perf
    levers, do not chase for Gate-2):** (1) `Mailbox` remove-on-match is
    `VecDeque::remove(i)` = O(n) for a *mid-queue* match, where OTP's
    linked-list `erts_msgq_unlink_msg_set_save_first` is O(1) -- a
    complexity-class divergence that only bites deep-prefix selective
    receive (`mailbox/back_match/1000` ~2.7 us), which gen_server does not
    exercise; the scope doc's standing "hold until profiling shows it
    matters" verdict is reaffirmed (profiling shows it does not).
    (2) **seq_trace token desync on selective receive -- RESOLVED (Gate-1
    correctness lane, 2026-06-14).** `op_remove_message` consumed the matched
    message at `save_ptr` but popped the token from the FRONT
    (`pop_mailbox_token`) -- aligned only when `save_ptr == 0`. A selective
    receive that skipped K >= 1 messages under an active seq_trace token
    installed message[0]'s token instead of the matched message[save_ptr]'s, a
    real divergence from OTP (`emu/msg_instrs.tab:179` reads the token of the
    message at the save pointer, `erts_msgq_peek_msg` ==
    `*c_p->sig_qs.save`, `erl_proc_sig_queue.h:2302`). **Fixed** by replacing
    `pop_mailbox_token` with `Process::consume_current_message_token()`, which
    removes the message at `save_ptr` and the token slot at the SAME index in
    one call (the parallel queues can no longer desync). Failing-first proof:
    `selective_receive_installs_matched_message_seq_trace_token` (dreamvm-interp)
    -- front-pop installs label 10, the matched-message token is label 999.
    Green both flip states. See `docs/crates/dreamvm-mailbox.md` +
    `docs/crates/dreamvm-process.md` (mailbox_tokens lockstep invariant) +
    `docs/crates/dreamvm-interp.md` ("Selective receive: message + seq_trace
    token consumed in lockstep").
    **(3) `op_loop_rec` double mailbox lookup -- RESOLVED (same lane).**
    `op_loop_rec` did two `ctx.table.get_mut(pid)` HashMap lookups per receive
    iteration (`peek_current().is_some()` then `peek_current().cloned()`).
    Collapsed to a single peek-and-branch (`get_mut(pid).and_then(peek_current
    ().cloned())`, branch on the `Option`). Semantics identical
    (peek-or-jump-to-`fail`); existing dispatch benches (fib/list_walk) show no
    codegen regression under the flip. A dedicated loop_rec criterion microbench
    was not added (net-new fixture/harness scope for a strict one-fewer-lookup
    simplification); correctness preservation is locked by the existing
    selective-receive dispatch tests.

- **Per-message `Term::copy_into` immediate fast path -- DONE (2026-06-14,
  `dreamvm-term` lane).** The first half of the redirected ring/gen_server
  copy lever above. `copy_into` (the cross-boundary deep copy a message send
  pays into the receiver's arena -- OTP's `copy_object_x`/`copy_struct`,
  `erts/emulator/beam/copy.c`) was front-gating EVERY copy on a
  `CurrentArena::enter` thread-local read+replace + RAII restore, even for an
  immediate term that needs no heap copy. Added `tagged::is_heap_word` and a
  front short-circuit mirroring OTP's `is_immed(obj)` guard (`copy.c:54`):
  immediates (small int / nil / non_value -- and DREAM's boxed-identity
  layout's non-heap words) return a bare-word copy with no scope setup. New
  criterion `term_copy` bench (`crates/dreamvm-term/benches/term_copy.rs`,
  `--features unsafe-arena`): immediate copy **~2.3 ns -> ~1.0 ns (~52-56%)**,
  heap shapes (tuple/cons-list/binary) unchanged. Byte-identical under both
  flip states (an immediate has no payload to share); proven green flip-ON +
  flip-OFF on `dreamvm-term` / `dreamvm-gc` / `dreamvm-process` / `dreamvm-sched`
  (the live message path) + Miri `copy_into` clean (`-Zmiri-ignore-leaks`, the
  flip-ON cons-no-op-Drop convention). The cons-spine deep copy was left on the
  iterative collect-then-fold path: a recursive forward-order rebuild was
  measured (won tiny shapes, regressed real lists ~2-4x) and REVERTED as a
  no-win. **Remaining half of the lever:** the dispatch-loop opcodes
  (`dreamvm-interp`, ADR-0018) + the boxed-message arena-bump cost on the live
  region path (the bench measures the `Box`-fallback allocator, not
  `region_bump`). See `docs/crates/dreamvm-term.md` (the `copy_into` immediate
  fast path block).

- **Per-message `Term::copy_into` large-binary share -- DONE (2026-06-14,
  `dreamvm-term` lane).** The second high-value shape of the messaging copy
  lever (Phoenix/PubSub payloads -- JSON frames, topic strings -- are binaries).
  `deep_copy_word` was byte-copying EVERY binary (`Boxed::Binary(Vec<u8>)` ->
  fresh box with `bytes.clone()`), so a 1 MB binary message was O(1 MB) to
  "copy". C BEAM does NOT byte-copy a large binary on send: a binary over
  `ERL_ONHEAP_BINARY_LIMIT` (64, `erts/emulator/beam/erl_bits.h:167`) is an
  off-heap refcounted `BinRef` that `copy_struct` shares via a refcount bump
  (`copy.c:836`). DREAM now mirrors this: `deep_copy_word` shares a binary larger
  than `tagged::ONHEAP_BINARY_LIMIT` (64) across the copy boundary via an
  `Arc<Boxed>` refcount bump (`boxed_clone_word`); binaries at or below 64 bytes
  are still copied inline (OTP's on-heap bitstrings). Sound under the same
  argument that already lets `HamtMap`/`BitBinary`/`Resource` share their
  off-heap interiors: a `Boxed::Binary` carries no interior `Term` into a
  collectable Region, the `Arc`-owned `Vec<u8>` is heap-independent and freed
  only at strong-count zero, and binaries are immutable (`ReprViewMut::Binary`
  has no consumer; OTP pins/copies writable binaries before mutation). Bench
  (`--features unsafe-arena`): binary65 ~31 ns -> ~10 ns, binary4k ~67 ns ->
  ~11 ns, binary64k ~617 ns -> ~11 ns, **binary1m ~15.1 us -> ~10.7 ns
  (~1400x)** -- O(1) regardless of size; binary64 unchanged (~27-29 ns,
  on-heap). Refcount correctness proven by the flip-ON-gated
  `deep_copy_shares_large_binary_copies_small` test (strong count 1 -> 2 on
  share; last reference survives the source drop) + Miri-clean on the share +
  drop path. Green flip-ON + flip-OFF on `dreamvm-term` / `dreamvm-gc` /
  `dreamvm-process` / `dreamvm-sched`. **Maps measured, left unchanged (no
  waste):** a large `HamtMap` already shares its off-heap `imbl::HashMap`
  interiors (~30 ns flat); a small `Map` (sorted Vec) is an OTP on-heap map
  correctly copied per-pair. See `docs/crates/dreamvm-term.md` (the `copy_into`
  large-binary share block).

## GC + reduction model (K3 cluster)

The reduction-charging fidelity arc (target, gaps, ordered chunks,
observable-vs-latitude split) is decided in
`docs/design/reduction-cost-model.md`. The entries below are the
remaining work items.

- **GC reduction-cost charging (Chunk 1, observable must-fix) -- DONE.**
  `GcStats::reduction_cost()` returns OTP's `gc_cost(total_kept, 0)`
  (`erl_gc.c:219`); the scheduler charges it to `proc.reductions` at the
  slot-boundary GC site (added to the per-process tally rather than
  `fcalls`, which the slot reset would discard -- see the design doc's
  Chunk 1). `gc_reduction_count_oracle.rs` un-ignored (exact per-size
  charge + a proportional-to-live-heap monotonicity test, both default
  and `unsafe-arena` builds). `gc_accounting_oracle.rs` kept its
  conservative `delta >= 500` bound (the design's 176000 "tighten"
  goal was refuted: the gc_stress accumulator keeps little live data, so
  the GC charge is small vs the instruction baseline, and exact-integer
  parity is explicitly a non-goal per design 3.2). *Residual (K3 Gap A):*
  the hibernate full-sweep charge -- CLOSED. `hibernate`/`hibernate_roots`
  now return `GcStats`; `GcStats::hibernate_reduction_cost()` uses
  `gc_cost(total_kept, total_kept)` (OTP `erl_gc.c:1094,1101`); charged
  at both run_loop hibernate sites and in `SignalDispatch::hibernate`.
- **Allocation-pressure GC trigger -- mid-slot trigger DONE; `need`
  parameter RESOLVED; per-BIF budget RESIDUAL.** C BEAM also collects mid-
  execution on allocation pressure (`test_heap`/`HAlloc` runs
  `erts_garbage_collect` when an allocation would overflow the young gen
  against `HEAP_LIMIT(p)`), not only at the reduction-yield point. DONE:
  a per-slot soft cap armed at `young_limit`
  (`dreamvm_gc::arm_alloc_pressure_cap`, set at context-IN + re-armed
  after the boundary GC); `cons_alloc`'s arena branch counts in-slot cons
  (O(1)) and trips a thread-local flag at the cap; the interpreter's
  reduction-boundary check polls `young_alloc_pressure()` and forces an
  early yield, so the existing slot-boundary GC fires immediately and
  bounds the young gen. Does NOT move where `gc_minor` runs, so the K3
  Gap A `reduction_cost()` charge accounts a mid-slot pressure GC with no
  new wiring. Inert under the snapshot collector. Gated by
  `dreamvm-gc/tests/alloc_pressure_trigger.rs` (mechanism, both legs,
  failing-test-first) + `dreamvm-sched/tests/alloc_pressure_oracle.rs`
  (full-VM composition over `alloc_pressure_probe.beam`). See
  reduction-cost-model.md "Chunk 1 Residual 2". `need` parameter
  RESOLVED: DREAM has no flat word-addressable young heap, so OTP's
  contiguous "`need` words must fit after GC" (`ASSERT(need <=
  HEAP_LIMIT(p) - HEAP_TOP(p))`, `erl_gc.c:930`) has no failure analogue
  -- cons cells bump a slab-list arena that rolls a fresh slab on demand
  (`Region::bump`, never fails), and boxed terms (tuple/binary/bignum)
  each own a single `Box`/`Vec`. The one genuine gap -- the post-GC
  limit growing a single table step when one slot's live set jumped
  several entries -- is fixed by `grow_to_fit` (snap to
  `next_heap_size(MAX(size_before, need), 0)`, OTP `erl_gc.c:1462` minor
  / `:2042` fullsweep) on every minor/major grow site. Gated by
  `gc_minor_grows_to_fit_oversized_live_set` (snapshot) +
  `gc_minor_arena_grows_to_fit_oversized_live_set` (arena), both
  proving a 1000-cell single-slot alloc succeeds and the heap snaps to
  fit, both builds. *Residual:* only the per-BIF allocation budget (a
  single mega-allocating BIF like `lists:seq/2` builds its list
  atomically, mirroring OTP's in-BIF `HAlloc`; the dispatch-loop trigger
  cannot interrupt mid-BIF).
- **Live-tagged x_reg root subset (flip-OFF default only).** The
  flip-OFF default GC root set still includes all 1024 x_regs; OTP
  narrows to the `live` operand only. Over-conserves binaries in dead
  registers. The flip path (`unsafe-arena`) is DONE -- C12's
  `resume_live_x_extent` narrows to the resume op's live bound
  (c4-copying-collector.md 9.11.15); porting the same model to the
  flip-OFF default is low-priority (snapshot model is correct either way).
- **C4 flip fib regression -- CLOSED (C14, 9.11.17).** It was NOT a layout
  effect. The dispatch split C13 prescribed (split `dispatch_instr` into a small
  HOT match + `#[cold] #[inline(never)] dispatch_cold`) shrank the hot loop
  70KB -> 8.7KB and collapsed its flip-size-delta +1920 -> +16 bytes, yet fib
  still regressed -- REFUTING the layout hypothesis. With the hot loop diffable,
  per-callee sizing found `op_select_val` 3.2x larger flip-ON: its
  `#[cfg(unsafe-arena)]` `DREAMVM_GC_LEAK_POISON` diagnostic ran
  `std::env::var_os` on every select_val (2.69M times on fib(30)). Fixed by
  caching the env check in a `OnceLock<bool>` (`leak_poison_enabled()`); fib
  flip-ON is now at parity / faster. The split is KEPT for a separate ~8-12%
  absolute compute-bound win on both flip states. See c4-copying-collector.md
  9.11.17.
- **Dispatch lever: `ReturnFrame` 112 -> 32 bytes (boxed trace mark) -- LANDED
  (2026-06-14).** Post-C4-flip-default-ON, with the GC spine no longer the
  bottleneck, the dominant `fib`/`sieve` residual is pure dispatch cost. A
  `size_of` probe found `ReturnFrame` at 112 B (pushed/popped per non-tail
  `call`; `fib` = 2^N times). The bloat was `return_trace: Option<ReturnTraceMark>`
  carried inline (~80 B of `String`s + `Pid`, `None` on every untraced call);
  boxing it to `Option<Box<_>>` dropped the frame to 32 B (3.5x). Confined to
  `dreamvm-interp`, behaviour bit-identical, layout-robust. Measured (criterion
  `--baseline`, flip-ON default, p < 0.05): fib/n25 -5..-8.6%, sieve/n1000 -4.5%,
  sieve/n5000 -3.7%. See `docs/crates/dreamvm-interp.md` ("Shrink the per-call
  `ReturnFrame`") + rebar3-empirical-investigation.md.

- **Dispatch lever: drop the per-call `return_module` Arc clone (C16) -- LANDED
  (2026-06-14).** The residual the `ReturnFrame`-box entry flagged. Every
  non-tail local `call` pushed `Some(Arc::clone(&self.cur_module))` + dropped it
  on return -- an atomic RMW pair per call on the same-module spine, measured
  ~4% of `fib28` under the flip-ON default (no change under snapshot: the atomic
  only bites under the copying collector). Solved WITHOUT a `Copy` registry or
  `unsafe`: a local `call`'s target is always in `cur_module`, so push `None`
  (intra-module) and lazily stamp the pre-tail-call module onto the top `None`
  frame at the cross-module-tail-without-frame sites
  (`stamp_caller_return_module`: `op_call_ext_only` x2, `apply/2`+`apply/3`
  intercept tails, `op_apply_last`). Stacktrace `None`-inherit unchanged.
  Measured (`--features unsafe-arena`, p < 0.05): **fib28 -2.4%**,
  **list_walk -17..-22%**, factorial neutral. Confined to `dreamvm-interp`;
  zero behaviour change validated across interp (3 configs) + sched (435 flip-ON,
  cross-module/gen_server oracles) + dreamvm (282 flip-ON, real OTP boot).
  Tried-and-dropped: boxing the 80 B `Result<DispatchStep, InterpError>`
  REGRESSED fib ~35% (inlined hot-loop layout perturbation, the C12/C13 effect);
  hot-arm reorder is a no-op (enum `match` = jump table). **Remaining
  intra-module gap** is now the dispatch `match` tax (interpreter-vs-threaded-
  code structural cost) + genuine-move clones (`op_move`, `gc_bif2` owned args)
  that cannot be borrowed away. Gate 2 still fails (sieve/fib/gen_server/ring);
  these incremental levers narrow but do not close the structural interpreter
  gap -- the JIT (`dreamvm-jit-cranelift`) is the path to threaded-code parity.

## Arena (C4 copying-collector)

- **C4 default-ON blocker: intermittent arena UAF (`dialyzer_debug_info_probe`)
  -- RESOLVED (C15, 9.11.18); THE FLIP IS DEFAULT-ON.** C14 hypothesised this was
  the section-9.9.2 shared-HAMT-interior UAF (an arena cons leaking into a shared
  HAMT node). C15 PROVED that wrong (the C1.6 construction-path off-heap promotion
  was already complete + sound; the tripwire never fired; a deep-copy-on-copy_into
  experiment did not change the crash) and root-caused the true bug with
  AddressSanitizer: a `heap-use-after-free` at `Region::bump`, of a `Region` freed
  at `exit_process`. The SE-3 post-GC `current_arena` re-install dangled across
  process exit (context-OUT cleared the arena BEFORE the slot-boundary GC, which
  then re-installed it; the process exited and freed the `Region`, leaving
  `current_arena` dangling for the next out-of-slot `Term::cons`). FIXED in
  `dreamvm-sched::run_loop` with a second context-OUT `exit_arena()` after the GC
  block. Evidence: dialyzer probe 0/10 debug + 0/10 release (was ~25%), 0/8 poison
  + 0 missed-root, ASan 0/10 (was 10/10), differential 54/54 single-threaded, Miri
  UB-clean (gc 22/0, term 18/0), default workspace build green (only the
  pre-existing `erts_internal_purge_module` v0.5 stub still fails), zero perf
  impact. `default = ["unsafe-arena"]` on `dreamvm` + `dreamvm-cli`.
  **COMPREHENSIVE workspace soak (2026-06-14) CONFIRMS the milestone:**
  `cargo test --workspace --no-fail-fast` under the default flip-ON build
  (feature unification builds EVERY flip crate's own test binary flip-ON --
  verified via `dreamvm-term`'s `arena::tests` running green) =
  **6245 passed / 0 failed / 12 env-or-known-flake `#[ignore]` skips**,
  exit 0; `just gate` green; flip-OFF differential build intact. ZERO
  flip-ON-only defects. (The C15-noted `erts_internal_purge_module` stub
  failure no longer reproduces -- closed on this base.) Verdict: the
  default-ON flip is comprehensively sound across the workspace. See
  `docs/process/c4-flip-on-workspace-soak-2026-06-14.md`.
- **Per-pool GC variation** (multi-scheduler concern).
- **Old-gen initial capacity.** Currently `2 * INITIAL_HEAP_SIZE`
  (466 slots); BEAM starts at 0. Subtle but observable.

## Term representation

- **Narrow `Term` follow-ons (N4, N5) -- GOVERNED BY ADR 0013
  (Accepted).** The tagged-word flip (N0-N3) landed; `Term` is now a
  tagged 8-byte word. Remaining on the ADR 0013 roadmap: **N4**
  (bignum/float boxing perf guard) and **N5** (magic refs -- the
  ETS-compiled-MS / `re:compile` / `binary:compile_pattern`
  `is_reference/1`-true fix, see the magic-ref item below; the boxed-ref
  payload gains a magic-payload slot + a `Ref -> program` side table).
  **Read ADR 0013 + `docs/design/narrow-term-n3-playbook.md` before
  touching any Term-representation / magic-ref / X-reg-scale item
  below;** Term-rep changes still serialize (no two run concurrent).

- **Native-record "always false" site inventory.** DREAM has no
  native-record (OTP 29) representation; the stance is encoded in
  FOUR places that must all flip together when the repr lands:
  `erlang:is_record/1,2,3` (dreamvm-bif-erlang `type_tests.rs`) and
  the `is_any_native_record` / `is_native_record` /
  `get_record_elements` / `is_record_accessible` opcode arms
  (dreamvm-interp). Each site cites this stance; this entry is the
  single list so the native-record chunk misses none.

- **Bit-level binary residuals.** The `Repr::BitBinary` representation
  is built (see `docs/design/bit-level-binary-representation.md`).
  Remaining: the zero-copy-send perf follow-on below.
- **Refc-binary repr / zero-copy send -- bit-binary chunk 6.** The
  `BitBinary` `Arc<[u8]>` backing serves this; binary cloning on send is
  a measured Phoenix HTML broadcast cost. Perf follow-on, behind a
  criterion benchmark.

## Distribution

- **Distributed-spawn residuals.**
  - **DREAM-as-INITIATOR + true two-DREAM-daemon.** DREAM driving
    `spawn_request/4` as the initiator end to end from inside a running
    daemon (not just the unit paths), and a full two-DREAM-daemon pair.
    Needs the acceptance suite to gain a second live DREAM daemon with a
    control-plane (pairs with the alias/monitor + timer-ref two-node
    residuals below). Candidate when the acceptance harness grows.
  - **`erts_link_dist_insert` failure window** (degenerate race): OTP
    sends `link_exit_noconnection` if the dist-link insert fails on a
    mid-spawn disconnect; DREAM's `dist_links.insert` cannot fail. Out
    of scope for single-tenant resilience; note only.
- **`rpc:call/4`** end-to-end. Requires `erly-rpc-tokio`
  integration + `user` process for I/O. ERLY-OWNED on the
  protocol side; DREAM wires it up. (`dreamvm-distribution.md` C3)
- **Distribution group leader + I/O routing.** The `user` process +
  remote IO group leader for distributed `io:format` and `rpc:call`
  output capture. The `DOP_GROUP_LEADER` opcode is wired; the full
  IO device routing defers until the `user` process is built.
- **Cross-node creation tracking across reconnects.** A remote node
  restarting *while* a peer holds its pids (and the dist connection
  never fully drops) requires per-peer-node creation history across
  reconnects. Promote when a real consumer hits it.
- **Cross-node `{alias, demonitor}` 2-node daemon differential.**
  PARTIALLY PINNED. Cross-node `demonitor(Ref, [flush])` is now
  differentially pinned end-to-end over a real TLS-dist wire:
  `multi_peer_remote_monitor.rs`
  `demonitor_flush_scrubs_already_delivered_remote_down` drives a real
  `DOP_MONITOR_P` / `DOP_MONITOR_P_EXIT` round-trip so a genuine
  `Signal::Down` lands queued, then proves `demonitor(Ref, [flush])`'s
  dead-target arm scrubs it (the wire-round-tripped ref matches
  `monitors_out`, so the scrub fires) -- matching C BEAM `demonitor_2`
  `[flush]` (`bif.c:636-643`). The flush-scrub itself has NO
  cross-node-specific code path: once routed to `Signal::Down`, scrubbing
  is identical to the single-node unit-pinned case, so a 2-OS-daemon
  variant would only re-test composition of three already-pinned legs.
  Cross-node alias-send (`DOP_ALIAS_SEND`) is wired both directions and
  implicitly exercised by every `cluster status`/`app-status` RPC (the
  `gen_server:call`/`rpc:call` reply path uses it); a dedicated
  user-`alias/1` 2-node differential is the only remaining residual here.
- **Timer surface residuals.** `TimerWheel::set_node` has no production
  caller (dead-ish pre-1.0 API; only matters if dynamic dist-up via
  `net_kernel:start/1` ever lands, at which point DREAM's pre-dist
  sentinel-keyed timers would epoch-split where OTP's internal refs
  survive `setnode`). The filed "cross-node-timer-delivery gap" below is
  now RESOLVED -- it turned out NOT to be a dist-routing gap (OTP rejects a
  remote-pid timer dest with `badarg` at arm time; there is no cross-node
  send on the timer surface). The real fix was a missing arm-time guard.
- **Cross-node `exit/2` (DOP_EXIT2) + `link/1` (DOP_LINK) + `unlink/1`
  (DOP_UNLINK_ID) outbound -- RESOLVED (Gate-1 batch).** The OUTBOUND
  half is now wired, mirroring the existing `DOP_MONITOR_P` plumbing:
  - `dreamvm-process` gained `PendingDist{Link,Exit,Unlink}` queues +
    `take_*` drains.
  - `bif_link`/`bif_unlink`/`do_exit_2` (`dreamvm-bif-erlang`) added a
    remote-pid arm: `link/1` records the local link half (`Process.links`)
    + parks `PendingDistLink`; `unlink/1` records the in-flight id in
    `links_unlinking`, keeps the link, parks `PendingDistUnlink`; `exit/2`
    parks `PendingDistExit` (no local bookkeeping).
  - `dreamvm-distribution` gained `PeerConnection::{send_link, send_exit2,
    send_unlink}` (emit `{DOP_LINK,Local,Remote}` /
    `{DOP_EXIT2,From,To,Reason}` / `{DOP_UNLINK_ID,Id,Local,Remote}` +
    `dist_links` insert/remove for link/unlink), wrapped by
    `DreamNode::{send_link, send_exit2, send_unlink}`.
  - The daemon (`dreamvm-cli`) drains the queues via
    `flush_pending_dist_{links,exits,unlinks}`; an unreachable peer on
    `link/1` delivers a local `noconnection` link-exit.
  - Inbound `DOP_UNLINK_ID_ACK` was ALSO wired (it was dropped on the
    `collect_dist_events` path): new `DistEvent::UnlinkAck` ->
    `Signal::UnlinkAck` clears the initiator's link half (replay-safe on
    the id).
  Proof: `tests/outbound_exit_link.rs` (wire-codec round-trip through the
  shared `erly-erldist` codec + receiver-effect via the inbound handler:
  Link->Signal::Link, Exit2->Signal::Exit, UnlinkId->Signal::Unlink +
  UNLINK_ID_ACK reply, UnlinkIdAck->Signal::UnlinkAck) plus
  remote-pid unit tests in `dreamvm-bif-erlang`. OTP verified:
  `dist.c::erts_dsig_send_{link,unlink,exit2}`, `bif.c::{link_opt,
  unlink_1,exit_2}`, `erl_proc_sig_queue.c:6752` (initiator ack removal).
  The unreachable-peer `link/1` path leaves the inert local link
  half in place; `exit/2` to an unreachable peer is silently dropped
  (OTP-equivalent best-effort).
- **Live 2-daemon outbound exit/link/unlink differential -- PINNED
  (the residual above is resolved).** `dreamvm-acceptance/tests/
  dist_exit_link_e2e.rs` boots two real `dreamvm-cli daemon` processes
  loading the `dist_exit_link_drv` fixture and drives the live round-trips
  over `rpc:call` (n1 acts on a pid hosted by n2), asserting each observable
  against the committed C BEAM oracle `fixtures/dist_exit_link/
  exit_link.oracle` (`sources/dist_exit_link_make_oracle.escript`, two real
  OTP `peer` nodes, pinned OTP 29.0.1). Two outbound paths pinned GREEN vs C
  BEAM: **exit2** (n1 `exit(TargetOnN2, kill)` kills the n2 target) and
  **nodedown link-exit** (n1 links a n2 pid, n2 is `kill -9`'d, n1 gets
  `{'EXIT', Target, noconnection}`). The differential surfaced one real bug
  (next entry).
- **Remote-process-death link-exit back-propagation -- WIRED (the link-exit
  half) + an INDEPENDENT residual blocking the live e2e.** When a local
  process dies while a remote node holds a dist link to it, the reverse
  `{DOP_EXIT, DeadPid, RemoteLinker, Reason}` (the LINK-death op, NOT
  `DOP_EXIT2` -- C BEAM `erts_dsig_send_link_exit`, `dist.c:1745`) is now
  sent back: `ProcessTable::exit_process` parks a `PendingDistLinkExit { pid,
  reason }` on death; the daemon's `flush_pending_dist_link_exits` ->
  `DreamNode::flush_local_link_exit` -> `PeerConnection::notify_local_exit` ->
  `DistLinkTable::links_to_notify` fans the `DOP_EXIT` out over each peer's
  `dist_links`. Parked unconditionally (the scheduler layer cannot see
  `dist_links`, which is the authoritative remote-linker set -- it holds the
  inbound link half even when `proc.links` does not, e.g. a kill while a
  `Signal::Link` is unprocessed); the daemon flush is a no-op when the dead
  pid had no remote linker. Proven by `dreamvm-distribution`
  `tests/outbound_exit_link.rs::
  local_death_emits_reverse_dop_exit_and_receiver_link_exits` (DOP_EXIT round-
  trips + receiver delivers a link-propagated `Signal::Exit`) and the
  `dreamvm-process` `exit_process_queues_reverse_dop_exit_*` unit tests.
  - **RESOLVED -- local-pid creation normalization at lookup.** The defect:
    a local pid received *over distribution* carries the live EPMD creation
    (e.g. 1781443644), but n2's local process is keyed `creation=0` in
    `ProcessTable.processes`, so a local `Pid ! Msg` / `is_process_alive/1` /
    `exit/2` to it hash-missed the table and silently dropped. Fix:
    `ProcessTable::localize_pid_for_lookup` (`dreamvm-process`) rewrites a
    target pid naming *this* node to the generator's local-key creation before
    every table lookup; a foreign-node pid (or one already at that creation)
    passes through borrowed, no allocation. Applied in `deliver_send`,
    `send_with_token`, and the public `get` / `get_mut` / `contains` accessors,
    so the same one helper covers the `!` operator send path AND
    `is_process_alive/1`, `exit/2`, `process_info/1`, and every other
    BIF-facing pid lookup. Mirrors OTP `dec_pid`'s external->internal pid
    conversion, which drops creation when the pid names this node
    (`external.c:3125`, gated on `dec_is_this_node` `external.c:3107`;
    internal pids carry no creation, `erl_term.h:660`). Proven by
    `dreamvm-process` `deliver_send_to_dist_round_tripped_local_pid_delivers`
    and `is_alive_for_dist_round_tripped_local_pid` (failing-first verified).
    Remaining work to flip the e2e green is OWNED BY THE LINK-EXIT LANE:
    un-ignore `dist_remote_link_exit_propagation_matching_c_beam` once the
    reverse DOP_EXIT back-prop also lands -- with this fix the n2 target now
    receives `{self_exit, boom}`, dies, and enters `exit_process`.
- **Cross-node timer delivery (`start_timer`/`send_after` to a remote
  pid) -- RESOLVED; the filed premise was wrong about OTP.** The Gate-1
  2-daemon lane saw a remote-pid timer fire but the message go nowhere and
  inferred the fix was "route the fired message over dist." It is not. OTP
  has **no** dist path on the BIF timer surface: `setup_bif_timer`
  (`erl_hl_timer.c:1814`) does `if (is_not_internal_pid(rcvr) &&
  is_not_atom(rcvr)) goto badarg;` -- a *remote* (external) pid is
  `is_not_internal_pid`, so it is rejected with `badarg` **at arm time**,
  never stored. The `start_timer/4` doc is explicit: "If `Dest` is a
  `pid/0`, it must be a `pid/0` of a process created on the current runtime
  system instance" and an atom dest "is interpreted as the name of a
  *locally* registered process." At fire time (`bif_timer_timeout`,
  `:1162-1196`) the receiver is a local proc or a *locally* resolved name
  (`erts_whereis_name_to_id` + `erts_proc_lookup`) -- no cross-node send.
  So the real DREAM gap was a **missing arm-time guard**: all four BIFs
  (`start_timer/3,4`, `send_after/3,4`) accepted *any* pid, including remote,
  then `expire_timers`' local-only `send` silently dropped it (which is C
  BEAM's *delivery* behaviour for a local dest, but C BEAM would never have
  let the remote pid arm). Fix: `validate_timer_dest` (`dreamvm-bif-erlang`)
  rejects a remote pid (node != local) with `error:badarg`, shared by all
  four arm-time BIFs; the local-only `expire_timers` delivery is left
  unchanged because it is correct for the only dests that can now arm.
  `expire_timers` and the scheduler run loop were NOT touched (stayed clear
  of the live gc-trigger lane). Tests: `dreamvm-bif-erlang`
  `start_timer_remote_pid_dest_raises_badarg_and_installs_nothing`,
  `send_after_remote_pid_dest_raises_badarg`,
  `start_timer_local_pid_dest_still_arms`. (Distinct from the timer-ref
  cancel residual above, which is `cancel_timer`/`read_timer` ref-shape
  normalization via `normalize_timer_ref_for_lookup`.)

## Process model + signals

- **`sequential_trace_token` live 5-tuple not reconstructable cross-process.**
  `{sequential_trace_token, [] | {Flags, Label, Serial, Sender, LastCnt}}`.
  DREAM now returns `[]` (correct OTP absent-token sentinel). The live
  5-tuple requires the sender Pid from `SeqTraceToken` (layer 7 state).
  Full implementation deferred until cross-process execution state is
  reachable at layer 6. OTP source: `erl_bif_info.c:2161`.
- **`process_flag(error_handler)` already wired**, but module-loaded
  dispatch fallback still needs more empirical coverage of Elixir's
  `Kernel.ErrorHandler` path.
- **Process flags stored-but-ignored audit.** `process_flag/2`
  accepts flags that DREAM stores but does not fully act on
  (`priority`, `async_dist`, `message_queue_data`). Re-audit
  periodically.

## BIF surface gap-fill (erlang module)

- **Fabricated-shape sweep for NIF-surface BIFs -- residuals.** The bug
  class: a shipped NIF-surface BIF whose contract was invented (return
  shape or argument acceptance diverges from the C `nif_funcs[]` impl) and
  then pinned by a test that drove an inner helper with a self-invented
  shape rather than the registered BIF with the OTP wrapper's exact call
  shape. `prim_buffer`, `prim_inet` shims, `erts_internal`, and
  `prim_file` were swept and verified clean (return shapes match the OTP
  C impls / wrapper reply shapes; tests drive the registered BIF through
  the real `BifTable` with the wrapper call shapes -- see
  `crates/dreamvm-bif-erlang/tests/{prim_buffer_bifs,erts_internal_bifs,
  prim_tty_nif_shapes}.rs`, `crates/dreamvm-bif-inet/tests/
  prim_inet_nif_shapes.rs`, and `crates/dreamvm-bif-file/tests/
  prim_file_bifs.rs`). The prim_file sweep re-probed the full path-op +
  time-opt + list_dir surface against the mise-pinned OTP 29.0.1, added
  the missing `prim_file:list_dir_all/1`, and documented the swept-clean
  status in `docs/crates/dreamvm-bif-file.md` (the `list_dir/1`
  undecodable-name skip is an ERLY-OWNED `fs_ops` gap deferred there).
  The surviving erts_internal divergence (`prim_tty:wcswidth/1`
  arg-shape) is deferred under *NIF-surface sweep residuals* below.
- `phash2` for Resources (DREAM-additive extension; stable zero
  hash preserved for now; promote when a consumer observes a
  collision gap).
- **Tracer side, still open**: IP-tracer port wiring; `call_time`
  per-MFA accumulator (`:eprof` substrate). DEFERRED.
- **OTP 28+ `kernel:erl_debugger` full attach** (live breakpoint
  suspension + resume) on top of the existing
  `erts_internal:breakpoint/4` / `notify_breakpoint_hit/3` stubs.
  Promote when a consumer drives it.
- `erlang:system_flag/2` remaining surface: `schedulers_online`
  (currently only `system_logger`, `fullsweep_after`, `min_heap_size`,
  `min_bin_vheap_size`, `backtrace_depth`, `microstate_accounting`,
  `cpu_topology` handled). `observer` writes `schedulers_online`
  interactively; substrate gap is single-scheduler.

## Stdlib BIFs

- `maps:filter/2` iterator argument -- intercepts for `map/2`,
  `filter/2`, `fold/3`, `foreach/2`, `filtermap/2` were dropped;
  auto-load path through `maps.beam` works, but no native fast path.
  Promote when perf bar measures it.
- `re:` exotic-PCRE2 residue (latent). The engine is now `fancy-regex`
  (DECIDED -- see docs/crates/dreamvm-bif-erlang.md *re: engine
  decision*); lookahead / lookbehind / backreferences / named groups
  match C BEAM (differential oracle: `tests/re_oracle.rs`). Residue
  fancy-regex does not express: PCRE2 recursion / DEFINE subroutines,
  `\R` / `\X`, possessive-quantifier edge cases, and the PCRE2-only
  compile options (`dupnames`, `dollar_endonly`, `bsr_*`, `ucp`, which
  are accepted-and-discarded with a warning). None are exercised by OTP
  stdlib / Elixir / Phoenix. Close (with a fresh ADR + a real trigger,
  per ADR 0009 for any C-FFI/libpcre2 route) only when a real consumer
  reaches one of these constructs.
- **Retire the `put_chars`/`setopts`/`getopts` intercepts** that
  shadow OTP `io.beam`. The io_server protocol substrate (phases
  A-D) is in place; confirm it has proven solid before retiring.
- `prim_tty:isatty/1`: intercept in place; real check deferred.
- `zlib:*` -- verify full OTP `zlib.beam` coverage on the next
  consumer touch (the common surface is implemented via flate2).
- **`peer` module substrate.** Remaining:
  - The `peer:start_link/1` end-to-end test (child node spawns,
    connects back, `Node.list()` includes it) requires a full DREAM
    daemon boot with `-sname` -- blocked on `erl_distribution` /
    `net_kernel` boot path in DREAM's OTP-AC runner.
- `xmerl` auto-load verification (rebar3 hex.pm manifest parsing).
  Pure Erlang but uses binary pattern matching; `xmerl_scan` calls
  `file:get_cwd/0` which requires `file_server_2` (Chain F +
  Chain A). Re-test once Chain A AC lands.
- `net_adm:ping/1` + `names/0,1` (gated on `rpc:call` from
  ERLY-OWNED cluster).
- **escript run-past-halt (drain-design divergence).** A script `main` that
  prints *after* `erlang:halt(N)` emits that output under DREAM where OTP
  (immediate halt) would not -- DREAM's flush-drain lets the calling process
  run to quiescence. CB-2 made the *exit code* faithful (first-writer-wins on
  the halt arming); the stdout-after-halt gap remains. Closing it means
  terminating the calling process at the halt site, which touches the shell
  `q().` path and `init:stop` -- a bounded but cross-cutting scheduler change.
  See `docs/process/escript-verify-investigation.md` (residual section).
- `meck`, `proper`, `triq` verification once `apply_fun` trap+resume
  + `code:load_binary/3` + `function_exported/3` land.
- `stdlib:zstd` (OTP 28+ NIF-backed compression). No Rust impl in
  DREAM; would undef on any call.
- `kernel:erl_debugger` (OTP 28+ process debugger). Gated on
  `erts_internal:breakpoint/4` BIFs above.
- OTP 27+ native coverage BIFs: `code:coverage_support/0`,
  `code:get_coverage_mode/{0,1}`, `code:get_coverage/2`,
  `code:reset_coverage/1`, `code:set_coverage_mode/1` -- real
  implementation. Honest stubs are in place (`coverage_support/0`
  returns `false` so `cover.erl` falls back to the form-patch path
  without crashing); native coverage support is the remaining work.
- `OTP_VERSION` file at install root for release tooling (`mix`,
  `kerl`, `mise`, `asdf` read it) -- folded into the CB-4b install layout
  (`docs/design/compat-binary-install-and-arity.md` section 2.2).
### Stdlib coverage gaps (2026-06-12)

First-pass sweep: OTP 29.0.1 exports cross-checked against DREAM's
BIF_REGISTRY + PROCESS_BIF_REGISTRY + ETS_BIF_REGISTRY for all
high-value modules. Only BIF-backed (nif_error stub in OTP source)
functions missing from DREAM are classified v0.6-IN; pure-Erlang
functions auto-load from the OTP code path and are only blocked when
their BIF dependencies are absent. Methodology: live `erl` probe for
export lists; OTP source (`~/github/erlang/otp/`) for BIF-backend
verification; OTP source map `nif_error` lines -> function names.

Two sweeps ran (first-pass high-value modules; second-pass filename/
file/unicode/re/zlib/lower-priority). Most surfaced gaps were fixed in
the v0.6 stdlib batches (git log has the per-function detail). REMAINING
OPEN gaps:

- **`erts_internal:spawn_request/4`** -- deferred; promote when a real
  consumer (`peer`/`erpc`/proc_lib) fails an acceptance test.
- **`zlib:set_controlling_process/2`** -- needs scheduler pid context
  (BIFs do not receive pid); low priority, deferred until a consumer.
- **`zlib:deflateParams/3` mid-stream continuity** -- true in-stream
  level change needs live Sync/Full flush in the base streaming impl.
- **`re` `{offset, N}` option** (latent) -- `run_inner` does not advance
  the scan to N (re-scans from 0); only matters if the `re.beam` `grun2`
  dispatch path is ever activated (DREAM handles `global` natively).
- **`net_kernel:dflag_unicode_io/1`** -- ERLY-OWNED (route to
  `erly-net-kernel-tokio` if a distribution consumer surfaces it).

Modules confirmed gap-free / pure-Erlang-auto-load: `math`, `lists`,
`maps` (HO paths deferred separately), `calendar`, `proplists`, `dict`,
`sets`, `ordsets`, `gb_trees`, `gb_sets`, `queue`, `io_lib`, `filename`,
`string` (unicode API). NOT-YET-SWEPT at per-BIF resolution (research
thread; mostly Chain-A-blocked pure Erlang): `sasl`/`release_handler`,
`observer`, `runtime_tools`, `inet_db`, `mnesia`, `dets`, `logger`,
`dialyzer`/`typer`.

## Network / TLS

- **Ranch echo round-trip probe** -- static investigation complete;
  B1 (prim_tty kernel supervisor) and B2 (file_server_2) are the
  ordered blockers. Once both land, un-ignore the ranch probe and
  confirm no additional BIF gaps. See
  `docs/process/ranch-verify-investigation.md`.
- `inet:controlling_process/2` caller-pid check (`{error, not_owner}`)
  + mailbox flush. Requires caller-pid threading into the BIF
  dispatch surface (cross-cutting change touching every BIF crate's
  `BifFn` type).
- TLS session resumption (correctness-acceptable today; perf
  CONTINGENT).
- SNI server-side `{sni_fun, F}` callback -- rejected at `ssl:listen`
  time with honest error; full crossing of the tokio/rustls boundary
  into an Erlang fun deferred.
- OCSP stapling -- knob landed (warns + proceeds); rustls
  integration deferred. See Security primitives section.

## File I/O

> The `NodeSubstrate`-over-`ProcessTable` seam (ADR 0015,
> `docs/design/node-substrate-over-process-table.md`) is built and the
> file *surface* is OTP-faithful and closed. The remaining structural
> gate -- booting `file_server_2` *through the kernel supervisor* -- is
> tracked under Application / OTP (Chain A remainder).

- Async file I/O off scheduler thread (currently blocks). Trigger:
  profiler shows file I/O blocking a scheduler thread. (Long-running I/O
  *inside* the host task offloads to the tokio blocking pool via
  `BifReturn::Trap`, as the current streaming `prim_file` ops already do.)

## Code loading

- `.boot` `$ROOT` / `$<Var>` placeholder resolution. ERLY-OWNED on
  the `erly-boot-script` side; DREAM consumes.
- Cover-compiled module support.

## Application / OTP

- **Chain A remainder (#36) -- `file_server_2` native host as the sole
  front door.** The host SEAM (ADR 0015), the *install* seam, the
  *daemon boot wiring*, AND the `{open, ...}` streaming-device drive all
  landed: `dreamvm_host_runtime::install_file_server_2` boots the file
  host into a live `Scheduler` and installs a `FileDeviceDriver` that
  gives each `file_io_server` device pid a `ProcessTable` mailbox slot
  and routes its `io_request` / `file_request`s through
  `FileHost::handle_device_event` (proven end-to-end on the native host
  by `crates/dreamvm-host-runtime/tests/file_open_device_read_line.rs`:
  `{open}` -> device pid -> `get_line` x2 -> `close`). The kernel-boot
  path serving `file:path_consult/2` -> `file_server_2` -> the
  `file_io_server` device is green (`net_adm_host_file_probe`,
  `file_io_server_probe`). The remaining work:
  1. **erly device `get_until` (the `path_consult` / `consult` /
     `dets` blocker on the NATIVE host).** The erly `file_io_server`
     device (`erly-file-host-core::device`) serves `get_line` /
     `get_chars` / `put_chars` / `setopts` / `getopts` / `position` /
     `close`, but NOT the `{get_until, Enc, Prompt, Mod, Fun, Args}`
     io_request that `io:read/2,3` (and thus `file:path_consult/2`,
     `file:consult/1`, `dets`) drives. Until the erly device gains
     `get_until` (route to the erly agent-pool, NOT a fork; the
     tokenizer-apply shape is `file_io_server.erl` `get_chars/8` ->
     `get_until` `io_lib:Fun`), `net_adm:host_file/0` / `path_consult`
     work ONLY via the kernel-boot OTP `file_io_server` (which the
     probes use), never via the bare-VM native host. The native host's
     `file:open/2` -> `file:read/2` / `file:read_line/1` /
     `io:get_line/2` path already works (the get_line/get_chars surface).
  2. **The native host as the sole front door** -- retire OTP's
     `file_server` boot child + the interp's `dispatch_file_bif`
     intercept together. A deliberate sequenced swap (the daemon install
     is a no-collide guard today: it installs the native host ONLY when
     `file_server_2` is unbound, i.e. the bare-VM path; when `kernel`
     boots, OTP's `kernel_sup` `{file_server, start_link, []}` is the
     front door and a double-register would regress boot). Parked until
     the native device reaches full `file_io_server` parity (chunk 1).
  - NOTE: `file:get_cwd/0`, `file:read_file/1`, etc. are intercepted
    natively by `dispatch_file_bif` and never reach `file_server_2`, so
    the xmerl autoload smoke (`xmerl_scan` -> `file:get_cwd/0`) already
    passes WITHOUT the host (its stale `#[ignore]` was removed).
- **`global` module** auto-loads and runs through interp unchanged.
  Remaining blockers for full single-node smoke: Chain A AC proper
  boot needed for auto-start through kernel supervisor. Multi-node
  gaps: `erlang:system_info(creation)` system_info key (backlogged
  separately under BIF surface gap-fill).
- **`global_group` module**: cluster partitioning. Same status as
  `global`.
- **`global:trans`-serialised concurrent multi-app takeover races.** The
  release-handling R-series (`release_handler` / `relup` / `appup` +
  distributed-app placement / failover / takeover, R1-R7) is closed; the
  remaining gap is the deeper rolling upgrade across 3 nodes + net
  partition + heal that needs cluster-wide `global:trans` serialisation.
  This is a future `global`-host (C10) conformance item, NOT a
  NodeSubstrate seam-capability gap (§3.3's no-new-capability claim holds;
  R6's deterministic positional handoff is correct for the
  single-distributed-app scope and matches C BEAM). See
  `docs/design/release-handling-and-dist-applications.md`.
- **`code_change/3`** callback invocation in hot reload.
- **`sys` module surface** -- verified loadable; pure-Erlang routes
  through gen_server system-message dispatch. Watch for
  `format_status/2` callback edge cases.
- **`init:stop/1` non-integer fall-through** -- verify the
  `init.beam` stop pathway against Chain A AC boot.
- **`mix release` embedded mode** -- `VmConfig::boot.boot_mode`
  stored + `Scheduler::run_one` autoload gate wired per integration
  tests. Verify with a real `mix release --mode embedded` flow once
  Chain A AC lands.
- **`ERL_DIST_PORT` inbound EPMD bypass** (skip EPMD registration
  entirely per OTP 23+ `-start_epmd false`; the outbound bypass
  works). Promote when a consumer needs zero-EPMD operation.
- **`Config.Provider` runtime injection** -- `application:set_env/3`
  called after boot. Requires AC proper boot (Chain A file_server_2
  phase).

## pg (Phoenix.PubSub / Phoenix.Tracker substrate)

- pg interpreter wiring: `Signal::Down` -> caller-pid sentinel
  cleanup pending scheduler context slot.
- pg dist-acceptor-wire oracle.
- **`Phoenix.Tracker.Shard` noproc race in 3-daemon cluster**
  (#tr-1 / #tr-2). Revised diagnosis: a Tracker.Shard
  crash-and-restart cycle triggered by cross-node pg/Tracker
  heartbeat traffic arriving right after dist connections establish.
  Existing retry loop in `cluster.rs` is a workaround. Next step:
  `DREAMVM_TRACE_EXIT_TO=Elixir.Phoenix.Tracker.Shard` in a 3-daemon
  run to confirm and identify the crash reason. Investigation notes
  in `docs/process/tracker-noproc-investigation.md`.
- **`Phoenix.Tracker.State.down_replicas/1` crash -- ROOT-CAUSED + FIXED
  (tail-HO-BIF cross-module closure dispatch bug, `dreamvm-interp`).**
  Full diagnosis in `docs/process/tracker-presence-investigation-2026-06-14.md`.
  Surfaced by the presence load rig (`scripts/perf-phoenix-liveview-load.sh`,
  `MODE=presence`): once 2+ presences are tracked, the Tracker heartbeat
  raised `FunctionClauseError in Phoenix.Tracker.State.down_replicas/1` with
  `{nonode@nohost, vsn}` as the arg. The maps-enumeration hypothesis was
  correctly refuted earlier (the `map_enum_tuplekey` fixture proves DREAM's
  `for {k,v} <- Map` / `maps:fold` enumeration matches OTP). The arg was NOT a
  corrupted State either: Phoenix builds the State with
  `State.new(Replica.ref(replica), _)`, so `state.replica` is legitimately a
  `{node, vsn}` tuple -- the WRONG CODE ran and was handed the State's
  `replica` field. The reported stack (`do_push -> Clock."-inlined-__info__/1-"
  -> clocks/1 -> down_replicas/1`) is internally impossible (`do_push` calls
  `State.merge_deltas/2`, not `clocks/1`), which was the tell. **Root cause:**
  `merge_deltas/2` tail-calls `Clock.lowerbound/2` /`upperbound/2`, whose body
  is `Map.merge(c1, c2, fun)` -- a TAIL call (`call_ext_only`) into the HO BIF
  `maps:merge_with/3` with a closure DEFINED IN `Clock`. DREAM's tail-HO-BIF
  path (`ho_tail_apply_fun_call`) restored `cur_module` to the caller before
  returning `InterpError::ApplyFunRequested`, and the generic `Err(e)` arm in
  `Dispatcher::run` then clobbered the `dispatch_module` that
  `setup_closure_entry` had set to the closure's module. The next slot decoded
  the closure body's `ip` against the wrong module -> garbage / interpreter
  fault (`InstructionPointerOutOfRange`). Enum.reduce/`maps:fold`-based HO BIFs
  were unaffected (regular CallFun dispatch, not the `setup_closure_entry` trap
  path); only `merge_with`/`intersect_with`/fun-`iterator/2` use the trap path,
  and only the tail form clobbered. **Fix:** one match arm in
  `crates/dreamvm-interp/src/lib.rs` `Dispatcher::run` -- return
  `ApplyFunRequested` without overwriting `dispatch_module` (already set by
  `setup_closure_entry`). **Repro/regression:** minimal 2-module fixtures
  `cross_module_ho_fun_{caller,callee}` + `crates/dreamvm/tests/
  cross_module_ho_fun.rs` (fails-before-fix verified). Rig `MODE=presence` now
  PASSES (errors DREAM=0, was 14). The C4 flip / X-reg work is unrelated.

## Compat-binary tree

> **DECIDED -- see `docs/design/compat-binary-tree.md`.** That design
> inventories the full OTP binary surface, audits DREAM's current state
> against the real `dreamvm-cli` code, decides the architecture for each
> binary (native multi-call `dream` + basename symlinks / ERLY-OWNED host
> / OTP-`.beam`-consumed launcher), and sequences chunks CB-0..CB-11.
> Verified already-done (retired from this list): `-eval`/`-s`/`-run`
> dispatch (`run_erl_shim_inner` dispatches `erl_eval:eval_str`; the stale
> in-code "Gap" doc-comment has been corrected), `-args_file` expansion,
> multi-`-config` last-wins, release-layout discovery.

Chunk sequence (priority by tooling unblock; full DoD in the design):

- **P0 build/run loop:** ~~CB-0 named-boot resolver~~ **DONE** (`-boot
  start_clean`/`no_dot_erlang` resolve via `init.erl::get_boot/2`'s search;
  `resolve_boot_value` + `extract_boot_flag` in `daemon_cmd.rs`).
  ~~CB-1 `erlc`~~ **DONE (compiles end-to-end)**: `dream erlc foo.erl`
  produces a `.beam` behaviourally identical to OTP-erlc's output
  (`tests/dream_erlc_compile.rs`). The two substrate fixes that closed it
  also unblock CB-2/CB-3 on the IO side: (1) the daemon registers a faithful
  headless kernel IO tree (`standard_error` -> host stderr + `user`,
  idempotent, via `dreamvm_user_io:ensure_kernel_io/0` from
  `register_kernel_io_processes`) so `erl_compile`'s
  `group_leader(whereis(standard_error), _)` no longer badargs -- the full
  `prim_tty`-backed `user_drv`/`standard_error` stack is a documented
  follow-up (see "user_drv + group full stack" below); (2) `term_to_binary/2`
  accepts the OTP-26+ `deterministic`/`local` options (the `beam_asm`
  literal-table pass uses `[{minor_version,2},deterministic]`). Then ->
  ~~CB-2 `escript`~~ **DONE (all three script kinds run)**: `dream escript`
  + the `escript` basename run OTP's `escript.beam` on source / beam /
  archive (basename + `-escript main`) scripts, matching OTP-29 stdout +
  exit code (`tests/dream_escript_run.rs`). Launcher
  `main.rs::escript_erl_flags` + `parse_shebang_args` (the `%%!`-row splice);
  substrate fixes: primary-archive ROOT module resolution
  (`code_path.rs` Case 4), `halt/N` first-writer-wins exit code
  (`maybe_arm_halt_drain`), launcher quiet-mode (`QUIET_LAUNCHER`). `rebar3`
  now launches end-to-end; `erlang:phash/2` landed (clears `dict:store/3` in
  `init_config/0`); `erl_prim_loader:read_file/1` now serves the primary
  archive (clears `application:load(rebar)` -> `application:get_env(rebar,
  providers)` -> the `{badmatch,undefined}` in `rebar3:run_aux/2`), so
  `dream escript rebar3 version` runs to completion (`rebar 3.25.1 on
  Erlang/OTP 29`). Next cliff is a PERF cliff: app-loading drives an
  `erl_scan`/`erl_anno` tight loop that takes ~90s for `version` (see
  `rebar3-empirical-investigation.md`). Then -> ~~CB-3 launcher~~
  **CB-3 LAUNCHER DONE; BOOT PERF-BLOCKED**: `elixir`/`iex` are dedicated
  launchers (`main.rs::elixir_erl_flags`/`iex_erl_flags`), no longer
  pass-through `OTP_SHIM_NAMES`. `elixir` -> `-noshell -boot no_dot_erlang
  -elixir_root <root>/lib -pa <root>/lib/elixir/ebin -s elixir start_cli
  -extra`; `iex` -> `-user elixir +iex`. `discover_elixir_root`
  (`DREAM_ELIXIR_ROOT` or `elixir`/`iex` on PATH). Elixir's `.beam` set is
  consumed (ADR 0012): `-elixir_root` honoured via `init:get_argument` so
  `elixir:start/2` `code:add_pathsa`'s the sibling ebins; injected `-boot
  no_dot_erlang` starts `application_controller` (without it the boot dies
  `{noproc, application_controller}`). Bounded smoke
  (`tests/dream_elixir_smoke.rs`): boot LOADS Elixir + reaches
  `application:ensure_all_started(elixir)`, then hits the dispatch/memory
  cliff (OOM-aborts in ~2s under a 3 GB cap -- same root as rebar3 ~90s /
  typer ~10 GB). **CB-3 next step = the dispatch-loop perf lever** (no
  launcher/code-path/BIF gap remains on the boot path; `mix` launcher DONE);
  then un-ignore `dream_elixir_io_puts_matches_system`.
  Unblocks `iex -S mix` / `mix test` / `mix release`. The dispatch lever
  is THE shared wall for the whole compat-tool tier (rebar3, Elixir/iex,
  typer/dialyzer all hit the same cliff). Several sub-levers have already
  landed (cross-module call resolution O(n)->O(1) cache; cons-spine
  borrow-walk; per-opcode read-only-operand borrow reader -- detail +
  measurements in `docs/process/rebar3-empirical-investigation.md`
  POST-O(1)-WIN section), bringing rebar3 `version` 90s -> 12s and making
  Elixir `IO.puts(:ok)` complete (was OOM). **Remaining:** the 457-arm
  dispatch `match` + the genuine move/store/construct clones (op_move,
  put_list, put_tuple); fib(35) DREAM ~2.9s / C BEAM 0.15s (~20x raw
  compute gap). Hot workload is `erl_scan`/`erl_parse` during `.app` file
  parsing (687KB `erl_parse.beam`); largest single intra-module gap: 0.75s
  in `erl_scan` between two cross-module dispatch events.
- **P1 dist/ops:** CB-4 install layout + `which erl` + basename dispatch
  + erlexec-arity table (**spec'd -- see
  `docs/design/compat-binary-install-and-arity.md`**: the per-flag arity
  table from `erlexec.c` that fixes the `-env FOO -noshell` divergence via
  a positional value-grouping scan; the `$ROOT`-shaped install +
  `which erl` -> `dream` symlink decision; the busybox basename dispatch +
  asdf/mise plugin (kerl out); chunks CB-4a arity table -> CB-4b install
  layout -> CB-4c symlink wiring, CB-4d `erts-<vsn>` shim CONTINGENT) ->
  CB-5 `epmd` daemon **(DONE)**: the production `dreamvm-cli daemon`
  self-hosts EPMD via the ERLY-OWNED `erly-epmd-host-tokio::EpmdHost`
  (not client-only) -- standard-mode embed on the configured address,
  `--epmd-mode auto|embedded|external` toggle (default `auto`, OTP
  first-node-starts-epmd parity), bypass + external paths preserved. See
  `docs/crates/dreamvm-cli.md` (## Embedded EPMD) and
  `crates/dreamvm-cli/tests/embedded_epmd.rs`. -> CB-6 `erl_call`
  subcommand (over `erly-rpc-tokio`).
- **P2 contingent / own sub-design:** CB-7 `heart` native helper, CB-8
  `run_erl`/`to_erl` (both CONTINGENT), CB-9 `dialyzer`/`typer` (own
  sub-design `docs/design/dialyzer-typer-compat.md`: launcher reuses the
  CB-1 `-run` seam; chunks DT-1 launcher (DONE: `dialyzer`/`typer` native
  launchers, `main.rs::dialyzer_erl_flags`/`typer_erl_flags`) -> DT-2
  debug_info->Core (DONE: `dialyzer_debug_info_probe.rs`) -> DT-3 MVP
  differential vs prebuilt PLT (DONE: `dream_dialyzer_diff.rs`, byte-exact
  vs OTP 29.0.1 under `--no_indentation`; closed the `erlang:phash/2`,
  `ets:give_away/3`-delivery, and `ets:info(_,memory|owner|heir|id|node)`
  gaps en route) -> DT-3a default-indent warning byte-exactness (residual:
  the `pp_spec`/`sig` indent path falls back on DREAM) -> DT-4 PLT-build
  on DREAM (write path + staleness) -> DT-5 typer source mode
  (`compile:noenv_file`); DT-6 full-PLT perf deferred), CB-10 `ct_run`
  (own sub-design
  `docs/design/ct-run-compat.md`: launcher reuses the multi-`-s` seam
  with the `ct_run.c` `-config`->`-ct_config` rename pass, no `-boot`;
  chunks DT-CT-1 launcher -> DT-CT-2 MVP differential vs prebuilt suite
  (one pass + one fail, summary `{Ok,Failed,{US,AS}}` + exit code) ->
  DT-CT-3 log/HTML sanity -> DT-CT-4 runtime suite compile (shares the
  `compile:file` compiler-on-source prereq with typer DT-5 / dialyzer
  DT-2) -> DT-CT-5 realistic single-node suite; DT-CT-6 distributed CT /
  hooks / cover deferred), CB-11 asdf/mise
  plugin. `gleam` is external (DREAM provides the targets; smoke after
  CB-0/CB-1/CB-2).

Items the design deliberately does NOT own (kept here):

- **VM flag wiring from `vm.args`**: `+Bd`/`+Bi`/`+Bc` (break mode),
  `+W`, `+K`, `+M*`. Accepted, logged, explicitly not wired: break
  mode (Ctrl-C handler shape fixed at v0.5; wiring requires SIGINT
  handler install at daemon startup) and driver warning mode (`+W`; port
  layer not wired to a warning-level knob).
- **`.erlang` startup file** (#101) -- the `.boot`-script path works
  (script ends with `{apply,{c,erlangrc,[]}}`); the lazy-load path
  (no `--boot`) is blocked on Chain C eager-stdlib: stdlib not preloaded,
  so `c:erlangrc/0` would `{error,nofile}` from `code:ensure_loaded(c)`.
  OTP source: `lib/stdlib/src/c.erl::erlangrc/0,1`. (`read_erlang_startup_file`
  stub at `daemon_cmd.rs:2620`.)
- **`rex` gen_server auto-start** on distributed node boot (prerequisite
  for `rpc:call` via the legacy `rex` path; `erl_call -a`/CB-6 does not
  strictly need it).

## Observability / introspection (BEAM-shaped only)

> **The BEAM observability surface is DECIDED -- see ADR 0016 +
> `docs/design/beam-observability-surface.md`.** That design consolidates
> the scattered `erlang:trace/3`, `trace_pattern`, `system_monitor`,
> `seq_trace`, `system_profile`, cross-process `process_info`,
> `statistics`/`scheduler_wall_time`, `:dbg`/`:recon`/`observer_cli`/
> `etop`/`:tprof`, and tool-attach entries into one IN/CONTINGENT/OUT
> boundary + the O-roadmap + the trace differential-oracle strategy.
> The entries that remain below are *adjacent* surfaces the design
> deliberately does NOT own (Rust-side logging, DREAM-internal dispatch
> tracing, crash stacktraces, the io_server / SASL / logger kernel-boot
> stack).

- **Statistics key-parity context (subsumed by ADR 0016).** Per-key
  detail + OTP 29.0.1 citations in
  `docs/process/key-parity-sweep-2026-06-12.md`. The fix-now keys
  (`statistics(garbage_collection|io)`) and the DEFER-to-multi-scheduler
  keys (`run_queue_lengths`/`active_tasks_all`/`microstate_accounting`)
  are classified in the observability design section 4. Architectural
  non-fixes documented there too: `time_warp_mode`/`time_offset` (no
  multi_time_warp), `kernel_poll` (false vs true).
- **NIF-surface sweep residuals.** From the prim_*/erts_internal
  fabricated-shape sweep:
  - **`prim_tty:wcswidth/1` arg-shape** -- OTP C NIF takes a binary of
    4-byte-LE wchar_t; DREAM takes a codepoint-integer list. Not on any
    boot path (internal uses go through wcwidth); fixing would break
    DREAM's own callers -- coordinate if ever wired.
- **Fixture-shape audit sweep for case-identity folding.** OTP 29
  erlc folds `case Call of V -> V end` into a tail call and
  known-fun invocations into direct calls; the d1c suite was proving
  precedence on one opcode site while claiming five. Sweep other
  fixture-based tests that use the case-identity trick to claim
  non-tail position (erlang_runtime_bifs.rs already uses arithmetic
  pins; the rest of the tree is unaudited).

- **Dispatch-trace residuals.** `trace_send_bif` is sprinkled at six
  dispatch sites because no shared interp-side wrapper exists around
  `ctx.process_bif_table.dispatch` (different borrow/arg shapes per
  site) -- a future dispatch path can forget both traces; a
  consolidating helper is the follow-up. Minor: `Bif1`/`Bif2`/`GcBif`
  inline-BIF arms still emit no dispatch events (BIF-table only,
  lower diagnostic value), and the pid-id extraction idiom is
  inconsistent (`u64::from(..id())` vs `as u64`).
- **Crash-report stacktraces are shallow.** PARTIALLY RESOLVED: the `[]`
  location slots are fixed -- exception frames now carry
  `{file, File}, {line, Line}` from the module's `Line` chunk (see "DREAM-wide
  stacktrace fidelity" below; loader `Line` -> IR `line_map` ->
  `build_stacktrace_term`). So a crash report from a line-info-compiled module
  now names the raising site's file + line the way OTP does. RESIDUAL: the
  *depth/shape* observation (the report carried only
  `[{gen_statem,terminate,7,_},{proc_lib,init_p_do_apply,3,_}]` with no frames
  from the deeper raising site) is a separate capture-point question -- those
  two frames are what OTP itself reports for a `gen_statem` callback crash
  (the callback's own stack was unwound before `terminate` ran), so verify
  against an OTP differential before treating it as a DREAM gap rather than
  the genuine OTP shape.
- **Trace-tool attach (`:dbg`, `:recon`/`:redbug`, `:tprof`, `:fprof`/
  `:eprof`/`:msacc`/`:cprof`, `:lcnt`, `observer_cli`/`etop`) -- all
  classified in ADR 0016 / the observability design** (roadmap O1-O8):
  `:dbg`/`:recon`/`observer_cli`/`etop` are IN (gated on match-spec
  evaluation + the IP-tracer port + cross-process `process_info`); the
  profiling collectors are ERLY-OWNED wrapped by a future
  `dreamvm-bif-runtime-tools`; `:lcnt` is OUT (DREAM's per-scheduler
  lock-free topology has no OTP-shaped locks to count). Verification
  probes already exist (`dbg_tracer_probe`, `recon_probe`,
  `tprof_probe`, `observer_cli_bif_surface`).
- **SASL error reports + legacy `error_logger` shape.** Routes
  through OTP's gen_event mechanism; full path needs Chain A
  kernel boot (event manager). Not a BIF surface gap.
- **`logger_olp` full smoke** -- BIF primitives verified; the
  full end-to-end smoke needs OTP `timer` server + live `logger_sup`
  -- blocked on Chain A.
- **`logger_std_h` + `logger_olp` substrate** -- allow OTP's
  default handler to run. Requires `logger_sup` + `logger_olp` as
  real supervised kernel processes (Chain A).
- **`user_drv` + `group` full stack.** The io_server protocol
  phases (user registration, sync io_request round-trip,
  `io:get_line`/`get_chars`, `-remsh` passthrough) are in; the full
  user_drv/group stack rides the interactive-shell arc in plan.md.
  Largest daily-ops pain.
- **LiveDashboard OS-data page full web-boot acceptance smoke.** The
  `os_mon` native backend + the `:os_mon` application no-op are closed
  (O-1..O-6; the `os_mon_callback/0` MFA sequence returns real data
  end-to-end). The residual is a full Phoenix LiveDashboard *web boot*
  that drives the OS-data page over HTTP and asserts the rendered metrics
  -- an acceptance-harness item (heavy + flaky, belongs with the
  cluster/Phoenix acceptance suite), not an os_mon-backend gap. Candidate
  when the acceptance harness grows a LiveDashboard page-render probe.

## Daemon lifecycle + systemd

- **`logger_disk_log_h` file handler** -- OTP's rotating file log
  backend (`max_no_bytes` + `max_no_files`). Required for file-
  based logging (vs stderr-only). Dependency: `disk_log:*` + file
  write.

## Cgroup + NUMA + resource awareness

- **`+stbt` scheduler bind type** -- NUMA-aware CPU affinity.
  Multi-socket production hardware suffers L3 cache misses without
  this. Deferred to v0.7: approach is `core_affinity` crate +
  tokio's `on_thread_start` hook. Requires multi-scheduler substrate.

## Security primitives

### TLS hardening (single-tenant)

- **OCSP stapling** -- knob landed; full implementation deferred.

  The `[tls] stapling = true` knob and `{stapling, ...}` SSL option
  both parse correctly. When `stapling = true` is requested, DREAM
  emits a `tracing::warn!` once per call and proceeds without stapling.

  Implementation path (rustls integration):
  1. Custom `rustls::server::ResolvesServerCert` wrapping
     `ResolvesServerCertUsingSni`, attaching cached `OcspResponse`
     DER blob to each `CertifiedKey` from `resolve()`.
  2. Background task fetches OCSP responder URL from leaf cert's AIA
     extension, updates cached response before `nextUpdate` expires.
  3. Pass to `ServerConfig::with_cert_resolver`.
  4. Client-side stapling via custom `ServerCertVerifier`.
  5. Wire `TlsConfig::stapling` from `dreamvm-config` into
     `dreamvm-bif-ssl`.

### Crypto API surface

- **Password hashing strategy** (see Crypto cluster).

### `:public_key` surface

- **`public_key:pkix_path_validation/3` leaf -- residual non-standard
  cert algorithms.** The `crypto:verify/{5,6}` leaf is now correct for
  RSA + ECDSA cert signatures (any digest x any wired curve; the
  digest-curve hard-coupling that silently raised `notsup` on common
  pairings like P-256/SHA-384 is fixed and KAT-verified against OTP
  29.0.1). The call chain is documented explicitly in
  `docs/crates/dreamvm-bif-crypto.md` ("The `crypto:verify/5` ->
  `pkix_path_validation/3` chain"). Residual leaf gaps that still break
  a non-standard chain, each raising loud `notsup` (not a silent wrong
  answer): (a) DSS / ed448 / Ed25519ph / ML-DSA leaf signature
  algorithms -- `crypto:verify` supports `rsa`/`ecdsa`/Ed25519 (the
  **Ed25519 EdDSA leaf is resolved**: `crypto:verify(eddsa, none, ...)`
  via `ed25519-dalek`, KAT-verified against OTP 29.0.1 + RFC 8032 --
  see "EdDSA (Ed25519) sign/verify" in the crate scope doc); (b)
  RSASSA-PSS certs that demand a distinct MGF1 md (the `rsa` crate ties
  MGF1 to the signing digest -- see "Bounded PSS residual"). Promote
  per consumer: ed448 / Ed25519ph cert chains need a maintained ed448 /
  prehash-Ed25519 verify backend; ML-DSA needs a PQC backend. Out of
  immediate v0.6 web-PKI scope.
- **`crypto:verify/sign(ecdsa, ...)` error-class parity -- RESOLVED.** Aligned
  to OTP 29.0.1 (`tests/ecdsa_error_parity.rs`): (a) a bogus (non-curve) atom now
  raises `error:badarg` ("Couldn't get ECDSA key", `pkey.c:511,703`), not
  `notsup`; (b) `md5` (and the full `crypto:hash/2` digest set) now hashes +
  verifies `false` / round-trips, via the shared `digest_fixed` helper, instead
  of `notsup`; an unrecognised digest raises `badarg` "Bad digest type"
  (`pkey.c:278`); (c) the resolution order matches OTP -- digest type, then
  `{digest,_}` length, then the key. **secp521r1 RESOLVED** -- wired via the
  RustCrypto `p521` 0.13 crate (same `ecdsa`/`elliptic-curve` 0.13 stack as
  `p256`/`p384`), KAT cross-verified against OTP 29.0.1 in
  `tests/ecdsa_secp521r1.rs` (DREAM verifies OTP-produced sha512 + sha256
  signatures; an OTP node verifies a DREAM-produced signature). P-521's 66-byte
  field needs a short-digest left-pad (`pad_prehash_to_field`) to clear
  RustCrypto's `bits2field` half-field floor (SHA-256's 32B < 33B); the pad
  preserves the SEC1 integer value. secp521r1 also added to
  `crypto:supports(curves)`. **Residual (a real backend gap, not a class
  bug):** the Koblitz / brainpool / binary ECDSA families (secp256k1, secp192r1,
  brainpoolP*, sect*/c2*, ...) have no Rust backend and raise an honest
  `error:notsup` where OTP succeeds. Promote per consumer (no internal consumer
  drives them today; RustCrypto's `k256` would back secp256k1 if one appears).
  `unwired_ecdsa_curve_error` already classifies them, so the day a backend
  lands only the wired-curve match arms change.
- **PKCS#8 der_decode residuals.**
  - **Intermediate cipher-info shape divergence (documented, niche).**
    DREAM's `pem_decode/1` returns an encrypted entry's cipher-info as
    `{<<CipherName>>, <<FullEncPkiDer>>}` (re-parsed at decrypt time) vs
    OTP's `{CipherName, #'PBES2-params'{...}}` record. The common
    `pem_entry_decode(Entry, Password)` path is OTP-correct; only code
    that manually destructures the PBES2-params record observes it.
  - RESOLVED: AES-128-CBC PBES2 path now has a dedicated differential test
    (`pem_entry_decode_encrypted_rsa_aes128_matches_otp` -- committed fixture
    generated against OTP 29.0.1, modulus byte-for-byte vs OTP).
  - RESOLVED (premise corrected): the "already-decoded tuple returned
    unchanged" claim was wrong. Probed against OTP 29.0.1: OTP's
    `pem_entry_decode/{1,2}` has no catch-all clause
    (`public_key.erl:460-520`); an already-decoded record, a non-tuple, a
    non-atom tag, a non-binary Der, or a garbage third field ALL raise
    `error:function_clause`, never a passthrough. DREAM now matches
    (`function_clause`, not `badarg`) -- failing-test-first proved the
    divergence; `pem_entry_decode_2_no_matching_clause_is_function_clause`.
  - Still honest-`notsup` (deferred per consumer): legacy
    PBES1/DES-EDE3/AES-192.
  - RESOLVED: the `pem_entry_decode/1` vs `/2` SubjectPublicKeyInfo
    deep-decode asymmetry (flagged by the function_clause / AES-128 lane).
    OTP's `/1` has a SPECIAL SPKI clause (`public_key.erl:460`) that
    deep-decodes a `'SubjectPublicKeyInfo'` entry into the concrete key
    record (`{'RSAPublicKey', N, E}` / `{#'ECPoint'{}, Curve}`), while `/2`
    (`public_key.erl:499-501`, plain `der_decode/2`) returns the RAW
    `{'SubjectPublicKeyInfo', {'AlgorithmIdentifier', Oid, Params}, KeyDer}`
    record (RSA params -> `'NULL'`, EC params -> `{namedCurve, Oid}`). Live
    probe (OTP 29.0.1): `/1 =:= /2` is `false`. DREAM previously routed both
    arities through one inner function (collapsing the asymmetry) AND its
    `der_decode('SubjectPublicKeyInfo')` wrongly deep-decoded; both now match
    OTP. Failing-test-first proved the divergence
    (`pem_entry_decode_spki_arity_asymmetry_matches_otp`, committed RSA SPKI
    DER + N/KeyDer byte-for-byte vs OTP). RSA + EC SPKI key types covered;
    DSA / ML-DSA / ML-KEM / SLH-DSA SPKI deep-decode raises honest `notsup`.
- **PKCS#12 parsing** (#75) -- `.p12` / `.pfx` cert bundle loading.
  v0.6-CONTINGENT (trigger: operator with PKCS#12 provisioning).

### Binary_to_term safety (single-tenant)

- **`binary_to_term/2 [safe]` full atom-creation restriction.**
  Requires a tag-scanning pass before decode (fun-term rejection
  and `max_depth`/`max_size` caps are already enforced). Promote
  when a consumer relies on atom-creation restriction.

## Process-level resource caps

- ~~**`fullsweep_after` process flag wire to
  `ProcessHeap::set_max_minor_gcs`.** Mechanism exists in GC; wire from
  flag storage is absent.~~ RESOLVED. `process_flag(fullsweep_after, N)`
  (`dreamvm-bif-erlang::process::bif_process_flag_2`) stores the value on
  `ProcessFlags::fullsweep_after`, returns the OLD value (OTP
  `bif.c:2100`), and calls `proc.heap.set_max_minor_gcs(N)`. Spawn-time
  inherits the VM-wide default (`SpawnDefaults::fullsweep_after`, OTP
  `erl_process.c:12247,12564`); `system_flag(fullsweep_after, N)` updates
  that default. The GC heap escalates a minor to a fullsweep when
  `minor_gc_count >= max_minor_gcs` and resets the counter on the major
  (OTP `erl_gc.c:694,800,1480,1912`); `N=0` => every GC is a fullsweep.
  `process_info(Pid, garbage_collection)` reports `max_minor_gcs()` as
  `fullsweep_after`. Escalation + reset proven by driven-GC tests under
  BOTH collectors (snapshot: `minor_gc_escalates_to_major_when_counter_
  saturates`; shipped arena:
  `arena_minor_gc_escalates_to_major_after_fullsweep_after_minors` +
  the `*_zero_makes_every_gc_a_fullsweep` pair).

## Production monitor hooks

> Classified in ADR 0016 / the observability design (section 2 +
> roadmap O3 for the monitor surface; `system_profile` is a STUB today,
> v0.6-IN for `runnable_procs`/`scheduler`/`exclusive` emission). Fix
> locations below.

- **`{busy_port, true}` + `{busy_dist_port, true}` live trigger.** The
  `system_monitor` option + message shape exist; what remains is the
  actual back-pressure instrumentation on the port + dist send paths
  (DREAM has no port back-pressure today, so the signal never fires).
  The live trigger pairs with ADR-0014 dist work.
- **`system_profile` event hook points.** `runnable_procs`,
  `scheduler` activity, `exclusive` mode. `ProcessStatus`
  transitions exist; profiling channel hooks don't.

## Rust-substrate OOM safety

- **`std::alloc::set_alloc_error_hook`** -- feature-gated `oom-hook`
  infrastructure is in place; stabilise once Rust
  `alloc_error_hook` (#51245) ships stable.

## Other resilience

- **`cancel_timer` thread safety** under multi-scheduler.
  `dreamvm_timer` wheel has no documented thread-safety contract;
  latent bug for multi-scheduler chunk. CONTINGENT on multi-
  scheduler landing.

# Hot upgrade lifecycle

The existing `release_handler` / `relup` / `appup` entry is
ERLY-OWNED but the BIFs + behaviour callbacks it needs are spread
across other clusters. This section names them as a coherent set.

## Release handler dependencies

- **Add `file:rename/2` + `file:make_link/2` to the release-handler
  smoke list explicitly** (both implemented under Chain F).

## Cluster semantics doc

- **`code:atomic_load/1` cluster meaning** -- "atomic" is single-
  node; cross-node atomicity requires `sync_nodes` in relup OR the
  DREAM 2PC path. Document when `atomic_load` lands.
- **DREAM 2PC vs OTP `release_handler` division of labour** --
  `release_handler` is per-node; DREAM's 2PC is a parallel DREAM-native
  fast path. They don't bridge today. Document the division.
  Investigation notes in `docs/design/atomic_load-cluster-semantics.md`.
- **`restart_emulator` in relup = clean shutdown in DREAM.** No in-
  process restart loop (heart-driven path is OUT); rely on
  systemd/Docker restart policies. Fail loudly on
  `restart_new_emulator` with `{error, no_erts_upgrade_path}`.

# Test infrastructure

- **RESOLVED: `verify-fixtures` ignored `.S` assembly sources.**
  `cargo xtask verify-fixtures` hardcoded `{stem}.erl` when resolving
  each provenance entry's source, so every hand-crafted `.S` fixture
  (`bs_test_tail2_fixture`) was reported MISSING and the whole pass
  exited 1 (silently, since verify-fixtures is not in `just gate`).
  `gen-fixtures` and `check-fixture-provenance` already understood `.S`
  sources; the `.S` fallback was simply never added to `verify-fixtures`
  when the rest of the `.S` support landed. Fix: extracted a shared
  `resolve_fixture_source` (`.erl` preferred, `.S` fallback) used by
  both passes. The fixture/provenance/`.beam` were all correct -- this
  was a tooling gap, not a stale fixture or an exec bug.
- **`loom` concurrency harnesses.** The full list and per-chunk
  mapping is governed by ADR 0014 / `multi-scheduler-runtime.md`
  ("loom concurrency-test DoD"): cross-scheduler MPSC inbox (FIFO +
  no-loss), work-stealing deque integration, `DistInboxRouter`
  sharding, `PortTable` notify race, `AsyncBifVmState` isolation,
  migration-FIFO flush. The `SocketDeliveryRegistry` harness is the
  template. DoD on every multi-scheduler substrate chunk.
- **Property differential oracle xtask** -- given a proper property
  module, run against pinned OTP + DREAM, compare outcomes. Extends
  differential discipline to composition-level correctness.
- **Rust proptest expansion** to `dreamvm-interp` (load+call
  soundness), `dreamvm-ets` (match-spec purity), `dreamvm-gc`
  (reachability preservation), `dreamvm-distribution` (ETF round-
  trip identity). Proptest already a workspace dep.
- **`proper_statem` / `proper_fsm` stateful unlock** requires
  `erlang:trace/3` (landed) + `apply_fun` trap+resume.
- **`two_sessions_with_different_patterns_each_receive_own_events`
  is flaky** under parallel test execution; trace registry global
  state contention. Passes in isolation. Root fix is the test
  harness sharing VmRegistries across tests. Workaround:
  `cargo test ... -- --test-threads=1` for trace tests, or serialize
  via `serial_test` per-binary mutex.

# Erly consumption

Net-new erly crates DREAM should consume for v0.6. Each names a
specific v0.6 use case + wire-up location.

- **`erly-rpc-tokio`** -- `rpc:call/4` substrate. Wire in
  `dreamvm-distribution`.
- **`erly-io-host-core`** -- substrate-generic `io_protocol` group-
  leader host. Required for distributed `io:format`, `rpc:call`
  output capture, eunit io capture. Wire into a new `dreamvm-bif-io`
  or fold into `dreamvm-host-runtime`.
- **`erly-erpc-host-tokio`** -- erpc `SPAWN_REQUEST` handler.
  Required for `erpc:call/4` (Elixir's default RPC). Wire into
  `dreamvm-host-runtime`.
- **`erly-dist-pool-tokio`** -- async multi-peer connection pool +
  reconnect + fan-out. Wire into `dreamvm-node`. Solves the
  auto-reconnect + `DistInboxRouter` items.
- **`erly-trace-events`** + **`erly-tracer-client`** -- OTP binary
  trace file reader + IP-tracer client. Wire into new `dreamvm-trace`
  crate.
- **`erly-fprof-tokio`** + **`erly-eprof-tokio`** +
  **`erly-msacc-tokio`** + **`erly-cprof-blocking`** +
  **`erly-cover-blocking`** -- profiling/coverage async clients.
  Wire into new `dreamvm-bif-runtime-tools`.
- **`erly-crashdump`** -- OTP `erl_crash.dump` reader. Already wired
  as the round-trip oracle for `dreamvm-logging`'s `emit_text` (DREAM's
  hand-rolled OTP-text emitter).
- **Swap `dreamvm-logging::emit_text` to `erly-crashdump-encode`**
  (Chunk 3 residual). BLOCKED on an erly-side change:
  `erly_crashdump::CrashDump<'a>` -- the encoder's input -- has no
  public constructor (reader-output-only, `pub(crate)` internals), so
  DREAM cannot build it from its owned `CrashDump` model. The
  encoder is wired as a dev-dep and fenced against `emit_text` for
  field-equivalence (`crashdump.rs::tests::fence`); the swap is
  mechanical once erly grows a public `CrashDump` builder/constructor.
  Unblocking step: add that builder to `erly-crashdump` (erly pool
  slot + erly main merge), then convert `dreamvm_logging::CrashDump ->
  erly_crashdump::CrashDump<'_>` in a thin `emit_text` wrapper (keep
  the signature so `daemon_cmd.rs` is untouched) and keep the
  DREAM-only `recent_log` section emitted DREAM-side. The fence test
  guarantees the swap is non-regressing.
- **`erly-process-info-tokio`** + **`erly-system-info-tokio`** --
  async cross-node introspection clients. Wire into
  `dreamvm-host-runtime` for cluster-ops queries.
- **`erly-persistent-term-tokio`** -- async cross-node
  `persistent_term` queries. Wire into `dreamvm-host-runtime`.
- **`erly-global-tokio`** -- async `global` registered-name
  queries. Wire into `dreamvm-host-runtime`.
- **`erly-anchor-tokio`** -- peer-side cleanup-on-disconnect.
  Required for tracing teardown on observer disconnect.
- **`erly-net-kernel-tokio`** -- async client for
  `net_kernel:get_state`, `connect_node`. Wire into `dreamvm-node`.
- **`erly-code-host-core`** -- substrate-generic `code_server` host.
  Required when peers query DREAM's code server via
  `{code_call, Pid, Req}`. Wire into `dreamvm-host-runtime` or new
  `dreamvm-bif-code-host`.

## Erly-side roadmap items DREAM should track

- **`erly-etf` is the leading 1.0 candidate per erly's plan.**
  `dreamvm-etf` + `dreamvm-distribution` + `dreamvm-bif-erlang` +
  `dreamvm-loader` all depend. Ensure DREAM's thin wrappers are
  clean before erly-etf hits 1.0 (Hyrum's Law kicks in).
- **`erly-sys` oracle is the last unfinished ADR-0008 oracle** per
  erly's plan. DREAM's `sys:get_state`/`replace_state`/`get_status`
  items depend.
- **Phase 9.5 capability triplets active in erly** (`erly-code` +
  `erly-code-blocking`, `erly-port-info` + `erly-port-info-blocking`).
  When erly ships `erly-code-blocking`, DREAM's
  `dreamvm-host-runtime` should pick it up rather than reinventing
  the wire codec.

## Erly crates NOT to consume (preempting future questions)

- `erly-node-blocking`, `erly-erldist-blocking`,
  `erly-dist-pool-blocking`, `erly-rpc-blocking` -- blocking-runtime
  variants; DREAM is tokio.
- `erly-genserver-*`, `erly-supervisor-host-*` -- DREAM runs OTP
  `.beam` files through interp; consuming Rust-native gen_server
  hosting would bypass interp + break BEAM-compat.
- `erly-erl-ast`, `erly-erl-rewrite`, `erly-core-erlang`,
  `erly-spec*`, `erly-types*` (direct) -- static-analysis tools;
  only earn place if Tier 2 JIT triggers.
- `erly-cluster*` (full surface) -- operator control-plane tools,
  not node-participant. DREAM is a participant.
- `erly-mnesia`, `erly-dets`, `erly-disk-log`, `erly-ets-snapshot`
  -- offline file readers, not runtime modules.

# Crate organization

## New crates

- **`dreamvm-trace`** (layer 6/7). Owns trace flag types, trace-
  event emission helpers used at dispatch sites, IP-tracer port
  resource type, per-MFA match-spec entry storage, `call_time` +
  `call_count` accumulators. `dreamvm-bif-erlang` exposes the BIF
  surface that delegates.
- **`dreamvm-bif-runtime-tools`** (layer 6). Wraps `erly-fprof`,
  `erly-eprof`, `erly-msacc`, `erly-cprof`, `erly-cover` exposing
  them as BIF surfaces matching the OTP `runtime_tools` application
  boundary.
- ~~**`dreamvm-compat-bins`** umbrella crate (one `[[bin]]` per tool)~~
  -- **REJECTED** by `docs/design/compat-binary-tree.md` in favour of a
  single multi-call `dream` binary + basename symlinks (busybox pattern;
  simplicity.md). OTP's own tools share a single launcher shape; twelve
  `main`s buy nothing.

## Crate splits

- **`dreamvm-sched` god-object decomposition** (also under
  Substrate). Split into `dreamvm-sched` (run loop), `dreamvm-env`
  (code/atoms/modules/ets), `dreamvm-controllers` (AC / boot).
  Land before multi-scheduler.

## Crates to branch (mirror ADR 0012 pattern)

- **`dreamvm-types`** (84-line scope doc, v0.6-CONTINGENT). Built
  for JIT Tier 2 which only lands if the perf bar demands it.
  Recommendation: move to a `tier2-prep` branch, remove from `main`,
  re-pull when the perf measurement triggers Tier 2 work. Needs an
  ADR.

## Crates to audit

- **`dreamvm-etf` vs `erly-etf` overlap.** DREAM ships `dreamvm-etf`
  alongside the `erly-etf` it consumes. Why both? Research thread:
  walk `dreamvm-etf` exports and decide per-symbol: upstream /
  DREAM-side / merge into `dreamvm-distribution`. Not blocking v0.6
  but worth a clean-up pass when other distribution work touches it.

# Concrete v0.6-IN items with known fix locations

- **`put_record/6` (opcode 189) -- OTP 29+ native-record creation.**
  Stub landed: modules with opcode 189 load cleanly and a stale call
  raises `error:{badrecord, Id}`. Full impl rated XL: requires
  `Repr::NativeRecord` in `dreamvm-term`, GC integration, per-VM
  `ErtsRecordEntry` table staged across code loads, module-load-time
  registration. Trigger: a real OTP 29 consumer compiles with native
  records (`is_native_record` always branches away in current OTP
  stdlib). See `docs/process/opcode-coverage-audit-2026-06-06.md`.

## Audit round 2 (2026-06-11): cross-crate items with fix locations + decisions

An independent two-round audit landed dozens of in-crate fixes plus a
build wave. These are the remaining items whose
fix spans crates a single-crate agent could not touch; each carries its
OTP citation, fix location, and decision inline. `DECISION:` marks a
direction already settled.

### Critical (corrupts running processes / production paths)

### BEAM-compat divergences (v0.6-IN)

- **`fun erlang:halt/0` via a native HO BIF skips the flush-drain.**
  The normal `halt` flush-drain landed (the three dynamic-apply sites);
  the gap is a `fun erlang:halt/0` dispatched by a *native* HO BIF (e.g.
  `lists:foreach(fun erlang:halt/0, [x])`) reaching `apply_fun_inner`'s
  static-BIF arm, which takes the immediate `process::exit` body instead
  of arming the flush-drain. `apply_fun_inner` now threads the
  `ProcessBifCtx` (see the resolved dynamic-apply gap below), so the
  unblocker is in place; what remains is adding a `halt` flush-drain
  pre-check to the external-fun arm (mirror `try_arm_halt_via_apply`).
  Unusual path; low priority.
- **Daemon banner residual:** `NodeTerminated` in `daemon_cmd.rs` drive
  thread uses raw `eprintln!` (not `daemon_enote!`) -- a crash path that
  should be gated on shell mode.
- **Workspace Cargo version is stale (0.4.0).** Leaks into
  `system_version`, the CLI boot/daemon banners, and the CBOR crashdump
  header. Bump `Cargo.toml workspace.package.version` when v0.6
  versioning is decided; the strings self-heal.
- **Dynamic-apply intercept gaps -- RESOLVED (Gate-3 item 1, 2026-06-14).**
  `apply_fun_inner`'s external-fun arm applies the same MFA precedence as
  the direct `op_call_ext` path: pdict + runtime-state intercepts, then the
  synchronous non-runtime CallExt families (`persistent_term` via
  `dreamvm_persistent_term::dispatch`, `prim_file`/`file` via
  `dispatch_file_bif`, `code` via `dispatch_code_bif`), then the
  `ProcessBifTable` (threading the `ProcessBifCtx`), then the native
  `BifTable`, then user-module dispatch. So a `fun erlang:get/1` /
  `fun erlang:system_info/1` / `fun erlang:is_process_alive/1` /
  `fun code:is_loaded/1` handed to a native HO BIF (`lists:filtermap/2`,
  ...) dispatches identically to a direct call -- previously the
  non-runtime families autoloaded the target `.beam` and ran its
  `nif_error` stub (-> `undef`). Covered by
  `interp_intercepts_via_higher_order_bif_apply_fun` (pdict + ProcessBif)
  and `pdict_via_higher_order_bif_apply_fun` (code intercept) in
  `dreamvm-sched/tests/erlang_runtime_bifs.rs`. The async
  `code:soft_purge`/`purge` orchestration is op_call_ext-only and cannot be
  reached through a synchronous `apply_fun_inner`, so the sync arm is the
  complete code surface here. NOTE: the `erlang:apply/2,3` (`try_intercept_
  apply2/3`) sites still thread only pdict/runtime/init/standard_error/halt/
  ets (NOT the full code/file/persistent_term set); extend them
  per-consumer if `apply(persistent_term, get, [K])` from erl_eval surfaces
  as a real gap (the HO-BIF apply_fun path -- the actual Gate-3 item -- is
  closed).
- **Match-spec `IsFunctionArity` requires a literal N at compile time.**
  OTP compiles guard-BIF args as general expressions, so
  `{is_function, '$1', '$2'}` is plausibly legal but a DREAM compile
  error. Unverified -- probe first.
- **Match-spec `ets:match_spec_run/2` caller-pid residual.** The
  do_catch body model + guard_tab + arithmetic comparators landed; the
  registry path (`EtsRegistry::match_spec_run`, no caller pid)
  guard-fails `self/0`/`node/0`. Thread a caller pid into it if a real
  consumer needs them there (OTP runs `match_spec_run` in the calling
  process).
- **Hoist a `Term`-level tuple-record predicate.** The is_record
  guard arm added a layer-legal but heavy `dreamvm-ets` ->
  `dreamvm-bif-erlang` dep edge (pulls loader/flate2/chrono into
  ets's build closure). The established sharing pattern for type
  tests is a `Term::is_*` helper in `dreamvm-term`; moving the
  tuple-record predicate there and pointing both consumers at it
  drops the edge. Three-crate refactor; deliberately deferred.
- **ETS compiled match-spec must be a magic ref -- GOVERNED BY ADR 0013
  (chunk N5).** `ets:match_spec_compile/1` returns `{'$dream_ms', Spec}`
  (a tuple); OTP returns a MAGIC REF (`erts_db_make_match_prog_ref`), and
  `ets:is_compiled_ms/1` checks it. `ets:is_compiled_ms/1` itself now SHIPS
  against the current tuple repr (recognizes the `{'$dream_ms', Spec}` wrapper
  whose embedded spec compiles; raw lists / non-MS terms are false) -- what
  remains in N5 is making the wrapper an UNFORGEABLE magic ref so it answers
  `is_reference/1`-true and cannot be hand-constructed. Observable via
  `is_reference/1`. Same
  representation class as `re:compile`, `binary:compile_pattern`, and zlib
  stream handles (all `Repr::Resource` where OTP uses `reference()`) -- ONE
  cross-cutting work item. ADR 0013 folds it into the narrow-Term redesign:
  the boxed-ref payload gains a magic-payload slot + a `Ref -> program`
  side table, so these return real `is_reference/1`-true refs. Sequenced as
  N5, after the boxed-ref variant lands. See ADR 0013 §3.
- **Distributed-spawn name/alias exit 2-node daemon differential**
  (residual; the live-path name/alias exit resolution + the monitor arm
  landed, covered by drain/collect-level unit tests only). Add a live
  `erl -name` peer doing `exit({global,Name},R)`/`exit(Alias,R)`/
  `demonitor` into a DREAM `-sname` daemon, asserting DREAM's behaviour
  matches C BEAM. Needs the `TEST_ERL_SNAME`-gated harness shape (search
  the existing 2-node daemon-differential tests for the pattern). The
  arity-vs-arglist-badarg part of this entry was retired: empirically
  (OTP 29.0.1) and per `erts/emulator/beam/bif.c:1068`
  `erts_internal_spawn_request_4`, an arity-vs-arglist *mismatch* is NOT
  a `badarg` -- the C BIF only checks `is_atom(M)`/`is_atom(F)`/proper
  `ArgList`, then spawns the doomed child (success spawn_reply) which
  crashes `undef` async. The real gap was the missing local
  `erts_internal:spawn_request/4` BIF (a local `spawn_request` faulted
  `undef` at the call site); now landed in `dreamvm-bif-erlang`.
- **interp HO-BIF trap-resume substrate.** A `.beam` fun passed to a
  native HO BIF (`lists:sort/2`, `filtermap/2`) parking on `receive`
  trips the `apply_fun` fault instead of trap-resuming. The substrate
  half (`setup_closure_entry`/`ApplyFunCall`, interp lib.rs ~4604-4660)
  is still deferred. (Related: the `apply_fun` substrate smell in the
  cross-cutting observations.)
- **`controlling_process/2` mailbox flush.** Owner-gate done in inet+ssl; the
  FLUSH (re-deliver queued `{tcp,..}`/`{ssl,..}` from old owner to new) needs
  cross-process mailbox access in `dreamvm-sched` -- part of the shared
  "scheduler mailbox-manipulation from a BIF" capability below. (The
  non-erlang `PROCESS_BIF_REGISTRY` aggregation half is DONE: `ProcessBifTable`
  now seeds from `dreamvm_bif_erlang::PROCESS_BIF_REGISTRY` and is extended at
  `Environment::new` (`dreamvm-sched`) with `dreamvm_bif_ssl::PROCESS_BIF_REGISTRY`
  via `ProcessBifTable::extend_from`, so `ssl:controlling_process/2` resolves
  through the process-BIF dispatch path. `-inet`/`-pg` have no process-aware
  registry, so nothing to wire there.)
- **Scheduler mailbox-manipulation capability** (unblocks several): pg
  `demonitor/2` flush, `controlling_process/2` flush. All need a way for a BIF
  to drain/rewrite another process's mailbox via the scheduler. Design it once.
  (Dist `DemonitorPName` does NOT need this -- it only removes a `monitors_in`
  entry on the named process; done in the live-path name/alias resolution
  chunk above.)
- **pg per-scope host isolation + `demonitor/2` flush.** `PgHostHandle`
  (`dreamvm-host-runtime`) has no scope parameter, so pg scopes collapse onto
  one host (OTP `pg:start_link(s1)`+`s2` are independent). DECISION: add a scope
  param to the host API. The demonitor flush is the mailbox-manipulation item.
- **DREAM-wide stacktrace fidelity.** RESOLVED. (1) `erlang:raise/3` now
  carries the caller-supplied stacktrace VERBATIM: the `raw_raise` opcode and
  the `bif_raise_3` BIF stash X[2]/arg3 on `Exception::provided_stacktrace`,
  and `raise_exception` returns it (capped at `backtrace_depth`, OTP floor of
  1) on both the caught and uncaught paths instead of rebuilding -- matching
  OTP `raise_3` storing the trace as `c_p->ftrace`. (2) Exception frames now
  carry `{file, File}, {line, Line}` location slots: the loader's `Line` chunk
  is resolved per `line` opcode by `erly-beam-disasm`, threaded through IR
  lowering into a sparse `DreamModule::line_map` (instruction-offset -> active
  `{file, line}`), and `build_stacktrace_term` prepends `[{file,F},{line,L}]`
  to each frame's Loc (OTP `erts_build_mfa_item` order). The file name is the
  module source basename (`<module>.erl` fallback for `+deterministic` builds
  whose `CInf` `source` is stripped, matching OTP's load-time derivation). The
  DREAM-only `[{ip,N}]` survives ONLY as the fallback when a module carries no
  `Line` chunk. Tests: `fixture_stacktrace_carries_file_and_line` (file+line
  pinned to the OTP-29.0.1 oracle line numbers) +
  `fixture_raise_3_preserves_supplied_stacktrace_verbatim` (round-trips against
  the fixture's own term). RESIDUAL: per-instruction precision is governed by
  the `line` opcodes the OTP compiler chose to emit (one per source statement,
  not per IR instruction) -- this is OTP-faithful, not a gap; `-include`d
  header lines carry their own `LineFile::Named` file string verbatim.
- **Top-level bare tail-call into a trapping BIF -> `UnsupportedInstruction`
  -- RESOLVED (Gate-3 item 4, 2026-06-14).** OTP compiles a trapping-BIF
  tail-call (last expression, empty Y-stack) to a bare `call_ext_only` whose
  saved CP is the process-exit continuation: the BIF traps, reschedules, and
  the resume returns into that CP, terminating the process with the result.
  DREAM's `Deallocate + CallExtOnly` empty-stack case had no frame to resume
  into and raised `UnsupportedInstruction`. FIX: the static-BIF Trap arm's
  empty-stack `None` case now calls `trap_terminating_top_level`, which arms
  the `ProcessImpl::terminate_on_resume` one-shot and parks with `Trapped`; on
  wake, the next `Dispatcher::run` slot entry (after the exception drain so an
  Err-resolved trap propagates) terminates the process with `x_regs[0]`. The
  one-shot is checked once per slot entry, never in the hot loop. Covered by
  `crates/dreamvm/tests/top_level_trapping_tail_call.rs` (real `prim_file:sync/1`
  fixture). Still fail-fast: the `APPLY_FUN_RETURN_SENTINEL` sentinel-frame edge
  (closure body trapping under `apply_fun`) -- a different shape, not top-level.
- **Export dual-source-of-truth** (investigate first). `function_exported/3`
  answers from the ExpT-derived registry while external dispatch scans
  `module.functions`. A mutated `.beam` (ExpT `fact/99` vs body `fact/1`) yields a
  registry export naming no dispatchable function. The loader is OTP-faithful
  (`parse_export_table` validates ranges, not arity-vs-body). REPRODUCE the
  auditor's OTP-29 result (`function_exported(factorial,fact,99) -> false`) before
  acting -- it suggests OTP WOULD register the corrupted arity. Spans ir/sched/
  bif-erlang/interp.
- **inet option strictness.** DECISION: (a) closed-socket
  `setopts/getopts -> {error,einval}` -- do it (low Phoenix risk). (b) `setopts`
  unknown-option strictness: the leniency masks UNIMPLEMENTED options, not
  truly-unknown ones, so the chunk is "audit which options Phoenix/Cowboy pass
  that DREAM ignores -> IMPLEMENT those -> then make truly-unknown strict (einval)",
  gated on a `just acceptance` run.
  (The `+fnl`/`+fnu`/`+fna` filename-encoding sub-item is DONE: parsed in
  `dreamvm-config` into `VmFlags::filename_encoding`, installed by the daemon's
  `configure_vm_flags` via `dreamvm_bif_file::set_native_name_encoding`, and
  `file:native_name_encoding/0` honors it. **Residual:** the `w|i|e`
  warning-mode suffix is parsed but discarded -- it selects wrongly-coded-name
  reporting, a channel DREAM does not yet surface; tied to the `list_dir/1`
  undecodable-name SkipInvalid residual in `docs/crates/dreamvm-bif-file.md`.)
- **`binary_to_term` compressed-payload atom interning** (narrow residual): the
  new `etf::intern_atoms` (shipped this session) skips `COMPRESSED_EXT`, so a
  compressed non-safe payload's novel atoms still don't reach the node table.
  Needs the erly-etf decompress-then-walk helper (see ERLY-OWNED).

### Resilience / infra

- **Restore OTP default `logger_std_h` handler.** Currently suppressed, so
  `logger:get_handler_ids/0` omits `default`. Needs logger_olp/logger_sup
  overload-protection supervision in the scheduler/boot substrate.

### Test-infra + oracle discipline (ADR 0008)

- **Oracle regenerator project (PARTIAL -- exception + bif + interp +
  crypto + lists + maps + process done; the `oracle_tag` -> `otp_expr`
  harness now unlocks the runtime-shaped spot-checkers).** Make the remaining
  Required-tier generators FULL regenerators driving OTP over the entire
  committed input set (matching `gen-asn1-oracle`), with the
  `curated = true` + `curated_reason` carve-out from ADR 0008's Amendments
  for genuinely-non-reproducible entries.
  - The `gen-exception-oracle` / `gen-bif-oracle` / `gen-interp-oracle`
    full regenerators have landed (the `curated = true` carve-out
    mechanism in `crates/xtask/src/oracle/exception.rs` is the template
    the remaining generators follow; the shared `compile_term_formatter`
    / `dream_oracle_fmt:fmt/1` keeps numeric / binary notation byte-stable
    + UTF-8-safe). They are verify-only in `gen-all-oracles`.
  - RESOLVED (crypto): `gen-crypto-oracle` is now a full regenerator --
    drives every `crypto:hash/2` / `hash_xof/3` / `mac/4` entry through
    `erl -noshell` and hex-encodes OTP's actual digest / MAC. Two curated
    carve-outs: the `sha1` alias entries drive OTP with the canonical
    `sha` atom (DREAM-additive alias OTP rejects), and
    `hash_notsup_unknown_atom` pins DREAM's `error:notsup` (OTP raises
    `error:badarg`). Byte-stable (two runs = identical sha256); the
    consuming oracle test passes against the regenerated fixture.
  - RESOLVED (lists): `gen-lists-oracle` is now a full regenerator --
    drives `apply(lists,'F',[Args])` per entry, authors every non-HO
    `expected_value` via `dream_oracle_fmt:fmt/1`, and cross-checks each
    exception class + reason against OTP. The 10 `ho_only` entries are the
    curated carve-out (their `fun` is not stored in the TOML). Captures
    are keyed *positionally*, not by name, because the committed oracle
    has duplicate `name`s (two `append_2_basic` / `append_2_empty_left`
    with different args). The only diff from the prior hand-curated file
    is cosmetic spacing inside list literals (the values are byte-equal to
    OTP's output). Byte-stable; consuming test passes.
  - RESOLVED (maps): `gen-maps-oracle` is now a full regenerator built on
    the new `oracle_tag` -> `otp_expr` harness. The maps oracle's inputs
    are `Term::Map`s (not expressible in the term-notation `args`) and the
    consuming test compares a *projection* of the result (size / looked-up
    value / tuple element / list length / cons-or-keylist shape), so the
    generic `apply(M,F,[Args])` path the lists/bif regenerators use cannot
    drive it. The harness gives every `oracle_tag` entry an `otp_expr`: a
    complete Erlang expression that constructs the canonical input, calls
    `maps:F(...)`, and applies the same projection the DREAM-side
    `dispatch_by_tag` mirrors -- so OTP and DREAM are driven over identical
    inputs and the generator authors every `expected_value` /
    `expected_reason` (via `dream_oracle_fmt:fmt/1`) from OTP's output. The
    6 `ho_skip` entries are the curated carve-out (their `fun` is not in the
    TOML; spot-checked against OTP -- same residual as the lists `ho_only`
    rows). Byte-stable (two runs identical); consuming test passes;
    verify-only in `gen-all-oracles`.
  - RESOLVED (process, PARTIAL): `gen-process-oracle` is now a partial
    regenerator on the same `oracle_tag` -> `otp_expr` harness as maps. Six
    of the eight entries are driveable: each `otp_expr` spins up an ISOLATED
    subject process, runs the exact lifecycle the consuming test models
    (spawn / trap_exit + linked abnormal exit / silent-consume / monitor-DOWN
    / demonitor-flush / trap_exit + normal exit), and projects the BEAM-
    observable scalar the test compares -- a mailbox message count
    (`process_info(self(), message_queue_len)`), a DOWN-message count, or an
    aliveness boolean (`is_process_alive/1`). The generator authors those
    `expected_value`s from OTP via `dream_oracle_fmt:fmt/1`. The 2 `status`
    entries (`linked_abnormal_exit_kills_non_trapping`,
    `kill_signal_bypasses_trap_exit`) are the `curated` carve-out: their
    DREAM-side projection is the `ProcessStatus::Exiting` variant plus, for
    the kill case, the "no EXIT message delivered" invariant, which
    `is_process_alive/1` flattens to a lossy boolean (both lethal paths read
    `false`), so authoring them from OTP would WEAKEN the assertion -- read
    through verbatim, hand-verified against `erl_proc_sig_queue.c`. Byte-
    stable (two runs identical sha256); consuming test passes; verify-only
    in `gen-all-oracles`.
  - RESOLVED (mailbox, FULL): `gen-mailbox-oracle` is now a FULL
    regenerator on the same `oracle_tag` -> `otp_expr` harness as maps
    and process. All 14 entries carry `otp_expr` fields; each spawns a
    fresh worker process (`Ctrl = self(), spawn(fun() -> Self = self(),
    ..., Ctrl ! Result end), receive R -> R after 2000 -> timeout end`)
    to isolate mailbox state from the single `-eval` process. The
    expected value is a single tuple string: `{ConsumedValue,Remaining}`
    for one-consume entries and `{First,Second,Remaining}` for
    two-consume entries; the `suspend` atom marks the after-0 no-match
    path. There are NO curated entries: every entry has a faithfully
    comparable OTP projection. The consuming test (`oracle.rs`) was
    updated to `parse_expected_value()` from the tuple string instead of
    separate fields. Byte-stable (two runs identical); consuming tests
    pass; `verify_mailbox_oracle` wired into `gen-all-oracles`.
  - RESOLVED (gc, PARTIAL): `gen-gc-oracle` is now a FULL regenerator
    for `gc_stress_oracle.toml`. All 4 `gc_stress` entries carry
    `otp_expr` IIFE fields that inline the `gc_stress:run/2` recurrence
    and are authored from OTP 29.0.1. `gc_accounting_oracle.toml` stays
    curated: DREAM's collector trigger (slot-boundary vs
    allocation-pressure) and reduction granularity differ from OTP's, so
    byte-for-byte comparison is not meaningful -- the oracle pins
    structural invariants (monotonicity) and OTP reference data instead.
    Byte-stable (two runs identical); consuming tests pass;
    `verify_gc_oracle` wired into `gen-all-oracles`. The
    oracle-regenerator arc (maps -> interp -> lists -> process -> mailbox
    -> gc) is now COMPLETE.
  - RESOLVED (zlib): `gen-zlib-oracle` is now a FULL regenerator -- drives
    `zlib:compress/gzip/zip(<<input>>)` per compression entry via `erl
    -noshell` and re-authors each entry's `compressed_hex` from OTP's
    binary output. Error entries and decompression-only entries are curated
    (read through verbatim). `verify_zlib_oracle` wired into
    `gen-all-oracles` in verify-only mode. Byte-stable: two runs identical;
    consuming zlib_oracle.rs tests pass (7/7). zlib is the first binary-
    output oracle converted (crypto uses hex round-trip; zlib writes raw
    hex directly from OTP binary output).
  - RESOLVED (counters): `gen-counters-oracle` is now a PARTIAL regenerator
    via the `otp_expr` harness (counters_oracle.toml, NEW). A `counters` ref
    is opaque, so each driveable entry's `otp_expr` constructs a fresh
    counter array, mutates it (add/sub/put), and projects a deterministic
    scalar (a cell value via get/2, or `size` / `maps:size` of info/1); the
    generator authors every `expected_value` from OTP via
    `dream_oracle_fmt:fmt/1`. Covers new/2 (both `[atomics]` and
    `[write_concurrency]` kinds + `[]` default), get/add/sub/put (negative
    deltas + 64-bit two's-complement wraparound, verified against OTP), and
    info/1 backend-specific map shape (20 otp_expr entries). Curated
    carve-outs (6): the two info/1 `memory` entries
    (representation-dependent byte count -- consuming test asserts
    non-negative-integer only) and the four `badarg` exception entries
    (out-of-range index / non-counter ref; harness is value-only). NEW
    consuming test `tests/counters_oracle.rs` maps each `oracle_tag` to the
    equivalent `BifTable` call sequence (real `Repr::Resource`, no mocking)
    and asserts DREAM matches the OTP-authored values (26/26 entries).
    Byte-stable (two runs identical); `verify_counters_oracle` wired into
    `gen-all-oracles` in verify-only mode. The pre-existing `counters_bifs.rs`
    unit tests (shape validation + cost registration) are retained as
    complementary coverage.
  - RESOLVED (code_server, PARTIAL): `gen-code-server-oracle` is now a
    PARTIAL regenerator via the `otp_expr` harness (code_server_oracle.toml).
    Honest determinism assessment: most `code:` results are stateful and
    environment-dependent (code path, what is loaded, absolute filesystem
    paths that differ between OTP's install and DREAM), so the bulk is
    genuinely non-reproducible. 3 driveable entries project a stable
    CLASSIFICATION (never an absolute path): `code:which(<absent>)` ->
    `non_existing`, `code:is_loaded(<absent>)` -> `false`,
    `code:is_loaded(<loaded>)` -> `file_tuple` (the `{file, _}` shape, path
    dropped). The generator drives each `otp_expr` through `erl -noshell` and
    authors `expected_value` from OTP; the consuming test runs the BEAM-
    observable equivalent against the real DREAM `CodePath` / `CodeServer`
    (no mocks). 16 curated carve-outs read through verbatim, each with a
    concrete `curated_reason` citing OTP source: the two-version model
    (`loaded`/`upgraded`/`not_purged` name OTP's PRIVATE
    `code_server.erl::load_code/4` state machine -- no headless `code:` BIF
    returns them), the boot-script parser (`boot_*` + on_load: structural
    shape checks of DREAM's `parse_boot_script` vs `init.erl`'s private
    `eval_script/2`, not scalar projections), and registry purge (DREAM
    `remove_old` legs). Byte-stable (two runs identical);
    `verify_code_server_oracle` wired into `gen-all-oracles` in verify-only
    mode (19/19 entries dispatch; 3 OTP-authored + 16 curated).
  - RESOLVED (application, PARTIAL regenerator): `gen-application-oracle` was
    an inline spot-check that asserted shapes against a phantom oracle path
    (`crates/dreamvm-application/tests/oracles/application_env_oracle.toml` --
    the `dreamvm-application` crate was retired by ADR 0012, so no TOML and no
    consuming test existed). Now a PARTIAL regenerator on the same
    `oracle_tag` -> `otp_expr` harness as code_server, with a real committed
    oracle at `crates/dreamvm/tests/oracles/application_oracle.toml` (the
    `dreamvm` crate owns the OTP-AC boot integration tests). `application:` is
    stateful, so most of the surface stays curated. 10 driveable entries
    project a deterministic, ENVIRONMENT-INDEPENDENT scalar: the app-not-loaded
    / not-started paths (`get_env/2` absent -> `undefined`, `get_env/3` absent
    -> the echoed Default, `get_key/2` + `get_all_key/1` absent -> `undefined`,
    `get_all_env/1` absent -> `[]`, `stop/1` not-started ->
    `{error,{not_started,App}}`, `get_application/1` unowned -> `undefined`)
    plus self-contained `set_env` round-trips whose value the expression
    supplies (`set_env`+`get_env/2` -> `{ok,Val}`, `get_env/3` present -> the
    stored value, `get_all_env/1` after set -> `[{Key,Val}]`). Given a running
    AC (which owns `ac_tab`), each result is fixed by the call args alone, so
    OTP and DREAM answer identically. The generator drives each `otp_expr`
    through `erl -noshell` (wrapped in `begin..end` so the multi-statement
    set_env entries evaluate to their last expression) and authors
    `expected_value` from OTP; the consuming test
    (`application_oracle_conformance.rs`) boots the real OTP
    `application_controller.beam` gen_server on a DREAM scheduler and drives the
    BEAM-observable equivalent of every driveable entry (no mocks). 5 curated
    carve-outs read through verbatim, each with a concrete `curated_reason`:
    `which_applications/0` + `loaded_applications/0` (snapshot the node's
    running/loaded set -- differs OTP vs DREAM, drifts), `get_key(kernel,vsn)`
    (version string bumps with each OTP release), and `start/1` +
    `ensure_all_started/1` on a missing app (embed the platform's
    `strerror(ENOENT)` text -- not portable). Byte-stable (two runs identical);
    `verify_application_oracle` wired into `gen-all-oracles` in verify-only mode
    (10 OTP-authored + 5 curated = 15 entries).
  - REMAINING (genuinely-entangled spot-check by design): pg, logger.
    Specific entanglement reasons documented in
    `crates/xtask/src/oracle/mod.rs` (spot-check generators section). The
    xtask oracle module doc carries the live regenerator-vs-spot-check
    inventory. The `oracle_tag` -> `otp_expr` harness is available for
    future migrations when/if the entanglement is resolved.
  - RESOLVED (jiffy, FULL regenerator): `gen-jiffy-oracle` is now a full
    regenerator (was a TOML-driven spot-check). jiffy is a community NIF, NOT
    OTP-bundled, so the pinned *reference toolchain* is the real jiffy NIF built
    from source at tag `2.0.1` (`b74c78357478237b6eae2c60df3938c71e0cee3e`),
    driven under OTP 29.0.1 -- the same role the pinned OTP plays for the
    OTP-bundled oracles. Each driveable entry carries a self-contained
    `jiffy_expr` (a `jiffy:encode/1` / `jiffy:decode/1` call on a literal); the
    generator authors `expected_value` from the live NIF -- encode entries author
    the raw JSON text (`~s`), decode entries author canonical numeric term
    notation (`dream_oracle_fmt:fmt/1`). 29/38 driveable; 9 curated
    carve-outs read through verbatim: (1) the 2 object-to-map decode entries,
    where DREAM intentionally diverges from jiffy (DREAM -> map, jiffy -> EJSON
    tuple) -- authoring from the NIF would change the oracle to disagree with
    DREAM (the ADR 0008 trap); (2) all 7 `expected_exception` entries -- the
    value-only `jiffy_expr` harness cannot represent a raise (same carve-out as
    ets / counters), and 5 of those are ALSO documented divergences (reason term
    differs from jiffy). Multi-key object encode is deliberately NOT added: jiffy
    member order follows Erlang's internal map iteration, which DREAM's
    serde_json encoder does not reproduce (the determinism trap). The consuming
    test (`tests/oracle.rs`) drives DREAM's real `bif_encode_inner` /
    `bif_decode_inner` (no mocks) and parses driveable decode values with the
    shared `parse_term_notation`; curated map entries keep the legacy
    `map_bin_kv:` / `map_empty` notation. Byte-stable (two regenerations
    identical SHA); `verify_jiffy_oracle` wired into `gen-all-oracles` in
    verify-only mode; both the writing generator and the verify path skip
    gracefully when the NIF-build toolchain (git + cc + mise/erl + erl_nif.h) is
    unavailable. FINDING: DREAM implements only `jiffy:encode/1` + `jiffy:decode/1`
    (the BIF_REGISTRY has no arity-2 variants), so all of jiffy's encode/decode
    OPTIONS (`return_maps`, `uescape`, `pretty`, `force_utf8`, `use_nil`,
    `dedupe_keys`, `copy_strings`, `escape_forward_slashes`, `return_trailer`)
    are out of scope -- no oracle entries author them. Closing the documented
    divergences (EJSON-tuple decode default, lenient integer-key / improper-list
    / bigint encode, the `invalid_json` vs `invalid_literal` atom) and the
    option matrix remain separate v0.6 jiffy-compat items.
- **test-harness bindings-aware oracle assertion.** `assert_matches_oracle` calls
  `parse_term_notation` with EMPTY bindings, so oracle entries with `Pid(N)`/`Ref(N)`
  placeholders are SKIPPED. The harness already has `parse_term_with_bindings` +
  `TermBindings`; wire a bindings-aware entry point end-to-end through the
  bif-erlang/process oracle drivers (populate bindings, stop skipping).
- **Centralize `dreamvm-test-fixtures` dev-dep** in `[workspace.dependencies]`
  (spans 13 crates + root). Mechanical; partial conversion is worse than none.

### Cleanups / low

- **`float_to_list_scientific20` duplication.** `dreamvm-bif-lists::construction.rs`
  duplicates the exponent fix-up in `dreamvm-bif-erlang::stdlib::format_scientific_otp`;
  hoist one copy into `dreamvm-term` (shared dep).
- **Remaining RSA-PSS gaps** (`dreamvm-bif-crypto`): distinct `{rsa_mgf1_md, X}`
  where X != signing digest -> `notsup` (the `rsa` crate ties MGF1 to the signing
  digest); a true RFC-8017 MAX-salt (`-2`) verifier. Documented in the crypto
  scope doc; promote when a strict consumer appears.
### ERLY-OWNED (route to erly agent-pool)

- **Loader accepts the OTP-20 legacy `Atom` chunk that C BEAM rejects.**
  `erly-beam-format::iff.rs::select_atom_chunk` falls back to the latin-1 `Atom`
  chunk; C BEAM rejects with `BEAMFILE_READ_OBSOLETE_ATOM_TABLE`.
- **`[safe]` must decompress `COMPRESSED_EXT` before the safe atom check.**
  OTP decompresses first (`external.c:1744/1758`) then applies the safe check on
  the inflated stream. erly owns the zlib framing; needs an erly-etf decompress
  helper the dreamvm-etf prescan/intern can call (unblocks the compressed
  `binary_to_term` residual above).

# Cross-cutting design observations

- **Opcode coverage at 91.7% (132 active; 11 unsupported).** The
  coverage audit (`docs/process/opcode-coverage-audit-2026-06-06.md`)
  surfaced 11 gaps: `set_tuple_element/3` (pre-OTP-29 `.beam` only;
  zero impact on OTP 29 compiled code), `executable_line/2` and
  `debug_line/4` (coverage-instrumentation-only), native-record opcodes
  187/188/190/191 (stubbed as always-branch; no widespread OTP stdlib
  use yet), and `put_record/6` (opcode 189, Large). The Concrete items
  section above has the actionable entry for opcode 189.
- **The "stub returns wrong value silently" class of bug** is the
  recurring trap. Each is "accept and return plausible value" rather
  than "fail honestly." **Discipline:** when adding or auditing a
  BIF, the decision tree is (a) implement real semantics, (b) return
  honest error (`badarg`, `not_implemented`), or (c) document the
  stub and add a sweep entry -- never silently lie.
- **v0.6 backlog clusters are not dependency-sequenced.** Multi-
  scheduler substrate is a prerequisite for K3 reduction model, GC
  root-set narrowing, signal queue MPSC, per-VM isolation; term
  repr (bit-level binaries) blocks several `bs_*` opcodes;
  `apply_fun` external-fun trap path unblocks telemetry intercept
  removal. The flat-cluster shape does not make these chains
  explicit. Build a dependency DAG before the next big substrate
  chunk if sequencing becomes the bottleneck.
- **Memory entries for v0.5 / closed phases accumulate.** Memory
  at `~/.claude/projects/-home-devuser-projects-dreamvm/memory/` has
  substantial v0.5-era project entries. Periodic grooming: archive
  v0.5 phase entries; keep durable methodology entries.
- **`apply_fun` substrate complexity smell.** The trap+resume
  substrate landed across a long arc. The shape where DREAM tries to
  fit BEAM's process-yield semantics into Rust async is fundamentally
  lossy. **Worth a design review** when the next substantial
  substrate touch comes through.
- **`BifReturn` / `Result` pattern-match fragility.** The unsafe-jit
  shims missed wrapping `BifReturn::ApplyFunCall` in `Ok(...)`.
  `BifReturn` enum has 3 variants (`Term`, `Trap`, `ApplyFunCall`)
  all wrapped in `Result`, giving 4 effective shapes to match.
  Consider: is `BifReturn` the right type, or should the trap +
  apply-fun paths surface differently?
- **"Single-tenant correct" assumption masking real bugs.** Several
  `// single-tenant is fine` comments mark spots where the assumption
  may not hold under multi-VM tests. Sweep + reclassify under
  per-VM isolation (now Phase 2 landed).
- **Daemon argv-parsing pipeline has too many entry points.**
  vm.args + CLI flags + trailing `--` passthrough + `--sys-config` +
  `dream.toml` + env vars all converge on the same config. Document
  a precedence table before adding the next set of v0.6 knobs.
- **Per-surface key parity (process_info / statistics / port_info /
  system_info) re-verifies on every OTP bump** -- the checklist
  lives in `docs/process/otp-bump-procedure.md`; `bif-gap-sweep`
  catches new MFAs but not new keys on existing BIFs.
- **BIF-layer stubs left in place after interp intercept overrides.**
  `#[interp_override_ok]` acknowledges intentional dual paths. Audit
  any new interp intercept for corresponding BIF-layer stub.
- **Two distinct `Pid` types confuse caller-signature mechanics.**
  `dreamvm_term::Pid` (in-VM packed) vs `erly_symbols::Pid` (raw
  identity). Conversions are `pid.inner().clone()` one way and
  `dreamvm_term::Pid::new(erly_pid)` the other. Document the
  convention at the `wants_process` macro doc + add a compile-time
  check that the parameter type is the expected one.

# Migration documentation (v0.6 pre-ship)

User-facing documentation gaps. These do not gate the v0.6 code
work but block external evaluators and BEAM-user migration.

- **`mix test` against DREAM** explicit empirical scenario entry.
  Distinct blockers: `apply_fun` for ExUnit, `telemetry` for
  instrumented tests, `code:load_binary/3` for `meck`.
- **`tprof` end-to-end** -- gaps documented in the tprof probe;
  fold into `docs/profilers-guide.md` when closed.

---

# v0.6-CONTINGENT -- gated on perf bar

Lands only if `docs/stewardship/performance-bar.md` measurement
says it does. "We might need this someday" is not a trigger.

- **JIT Tier 2** (type-specialized dispatch) + `dreamvm-types`
  lattice consumer. **DECIDED: DEFER, substrate-first (ADR 0017).**
  The bar is MEASURED (4/5 workloads FAIL) and the root cause is the
  56-byte boxed `Term` (ADR 0013), which the substrate program
  (narrow-`Term`, multi-scheduler ADR 0014, dispatch-loop) attacks
  directly -- a layer below the JIT. Decisive evidence (ADR 0017): C
  BEAM's own JIT (BeamAsm) is a template/copy-patch JIT that buys ~2x
  over the OTP interpreter; DREAM's gap is 17x-1500x, so it is a
  representation cost, not a missing JIT, and a template JIT cannot
  close it. Tier 2 is NOT pursued until the substrate wins land and the
  bar is RE-MEASURED under the multi-scheduler daemon; it triggers only
  if a workload still misses 1.5x *and* the residual is
  dispatch-attributable (not GC/alloc/message-passing/scheduling, which
  Tier 2 does not fix). Full reasoning + trigger + Tier 2 definition in
  ADR 0017; `docs/crates/dreamvm-jit-cranelift.md` + `dreamvm-types.md`.
- **JIT y_stack model port** -- only if JIT grows cross-catch
  unwinding.
- **JIT readiness sequencing (current state -> Gate-2).** The Tier 1
  JIT is standalone (no `dreamvm_jit` reference in interp/sched) and
  leaf-only. The single-operand type-test cohort (`IsPid`/`IsList`/
  `IsNil`/`IsNonemptyList`/`IsTuple`/`IsMap`/`IsFloat`/`IsNumber`/
  `IsBinary`) now lowers (removed nine whole-function deopts; each a
  predicate shim mirroring `dispatch::guards::is_*`, equivalence-tested).
  Ordered remaining increments, per the "Current state -> Gate-2" section
  in `docs/crates/dreamvm-jit-cranelift.md`: (1) more cheap leaf cohorts
  (`IsReference`/`IsPort`/`IsFunction`/`IsBitstring`/`IsBoolean`, then
  arity-shaped `IsTaggedTuple`/`TestArity`/`SelectTupleArity`) -- shim +
  arm + equivalence test each, NO scheduler wiring; (2) data-access opcodes
  (`Get*`/`Put*`) -- need alloc shims that touch the GC; (3) **GC
  safepoints** -- the per-basic-block stack-map decision is recorded but
  NOT emitted; prerequisite for any allocating/non-leaf JIT and the
  largest correctness gap; (4) reduction accounting (the entry below);
  (5) inter-function calls (`Call*`) -- first scheduler-integration
  increment, needs JIT->JIT ABI + JIT->interp trampoline + yield-safe
  suspension; (6) scheduler hot-loop integration (hotness counter, tiering
  policy, `unsafe-jit` in a build with ADR-0009 evidence). **DEFER per ADR
  0017/0018: NOT the Gate-2 critical path.** The measured residual is
  interpreter-dispatch-shaped (switch-vs-threaded-code) + X-reg footprint,
  both below the JIT and ahead of Tier 2 in priority; a Tier 1 shim JIT
  still pays the boxed-term/shim-call cost per op. Steps 1-2 are
  worthwhile cheap readiness investment; steps 3-6 are large and gated on
  the trigger.
- **IR instruction-count lever (Move elimination / operand
  pre-resolution) -- ASSESSED, NO SAFE WORK (ADR 0018).** ADR 0018 names
  this as a shovel-ready stable-Rust dispatch lever ahead of the JIT
  (fewer instructions lowered == fewer dispatches). Assessed in
  `dreamvm-ir`: **no safe elimination exists on the real corpus.** erlc's
  SSA pipeline already runs liveness-driven copy/dead elimination
  (`ssa_opt_live` -- repeatedly -- plus `ssa_opt_cse`/`ssa_opt_dead`, then
  `beam_ssa_pre_codegen`/`beam_trim`; OTP `lib/compiler/src/`), so the
  bytecode DREAM lowers carries no redundant moves. A full-corpus scan
  (164 modules, ~20k instrs, ~3k `Move`s) found 0 self-moves and 0 safe
  dead-dst moves; locked in as a regression test
  (`safe_move_elimination_opportunities_are_zero_on_the_real_corpus`,
  with a non-vacuity companion). Operand pre-resolution is already fully
  exploited (`Operand` is a 2-variant enum read by a single match +
  register index; atoms/BIFs/literals pre-resolved; labels via the dense
  `LabelOffsets` array -- the "A3" win). Safety note for any future
  reactivation: the flat-stream `label_offsets`/`line_map` are
  offset-keyed (removal must rewrite them), and many ops read X regs
  IMPLICITLY (`Send`, `Apply`/`CallFun`/`PutTuple`/`Raise`) so a
  named-operand-only liveness check is unsound. Reactivates only if a
  loader/erlc change reintroduces redundant moves (the regression test
  goes non-zero). Full write-up: `docs/crates/dreamvm-ir.md`
  ("Move-elimination assessment"). The remaining live ADR-0018 dispatch
  lever is switch->threaded dispatch (`become`/`musttail`, nightly-gated);
  the encoding axis (superinstructions) was attempted and reverted -- see
  the next entry.
- **Superinstruction dispatch-encoding lever (ADR 0018, encoding axis) --
  ATTEMPTED, REVERTED, CODEGEN-BOUND NO-WIN (2026-06-14).** ADR 0018's
  highest-priority interpreter dispatch lever. Pair-frequency analysis (a
  throwaway thread-local adjacent-opcode-pair profiler over the real
  fib(28) and list_walk(2000) `.beam` fixtures driven through
  `call_function_with_policy`) found the dominant fusable pair on the
  compute-bound path is **`move; move`** (~9.1% of fib's adjacent pairs;
  `move` singles ~18.2% of all fib dispatches -- the OTP compiler emits
  back-to-back arg-shuffle moves before every recursive `call`, e.g. fib's
  `move X0,Y0; move X1,X0`). Markers (`Label` ~18.2% + `Line` ~4.5%) are
  even more frequent but are metadata no-ops whose fusion would touch
  reduction accounting, out of a pure-encoding lane. Implemented the fusion
  as an **in-dispatch lookahead** inside `op_move` (no new IR enum variant,
  so no out-of-scope `dreamvm-ir` edit): after a `move`, peek the next
  instruction and, if it is also a `move`, execute it in the same dispatch
  turn (charging its reduction so `fcalls` stays bit-identical). It worked
  *by construction* -- the profiler confirmed fib's total dispatches fell
  11.31M -> 10.28M (~9.1%) and every `move->move` pair collapsed -- and all
  behaviour suites stayed green (interp 300 + oracle 2; sched; dreamvm 64;
  both flip states; real `.beam` C-BEAM oracles = the ADR-0008
  behaviour-preservation proof). **But wall-clock REGRESSED the headline
  fib bench under `--features unsafe-arena`: fib28 +8% to +19.5%
  (p<0.05, reproduced)**, while list_walk improved ~7%. An `if let`
  pair-only variant regressed fib even harder. This is the same
  irreducible inlined-hot-loop codegen sensitivity documented for C12/C13
  and the boxed-`Result` attempt: `op_move` is inlined into `run`'s ~70 KB
  hot loop, and the added lookahead branch perturbs LLVM's layout of the
  call-bound path by more than the saved dispatches buy back. A 9.1%
  dispatch-count REDUCTION produced a wall-clock LOSS. Per the lane's
  measure-driven discipline (no-win => revert), the working tree was
  restored byte-identical to baseline. **Lesson:** dispatch-count is not a
  proxy for wall-clock in this codegen-fragile loop; the encoding axis is
  closed for the interpreter. The remaining live ADR-0018 lever is
  switch->threaded dispatch (`become`/`musttail`), which restructures the
  loop itself rather than adding to the inlined match -- the only path that
  can escape this layout ceiling. Full write-up:
  `docs/crates/dreamvm-interp.md` ("Superinstruction encoding lever").
- **JIT reduction accounting (Tier 1)** -- correctness item
  (currently 0 reductions = JIT can spin infinitely). **IN, not
  CONTINGENT** despite living in JIT scope.
- **JIT `BifReturn::Trap` shim correctness** -- correctness; same.
  **IN.**
- **X-register file scale** (narrow `Term` -- ADR 0013 decided the rep:
  low-bit tagged `u64`). **De-escalated 2026-06-14: soft-triggered, no
  longer the dominant per-proc cost. The lazy-allocation lever LANDED
  2026-06-14.** The per-proc RSS gap was measured and the dominant
  ~126 kB component was a per-process `BifTable` deep clone (now shared
  via `Arc`; per-proc RSS ~174 kB -> ~11.5 kB, ~70x -> ~5x C BEAM). The
  next reducible piece was the eager 1024-slot X-register `Vec` (~8 kB).
  DONE: the X bank now starts at `X_REG_INITIAL = 16` (128 B) and grows
  on demand (capped at `X_REG_COUNT = 1024`) via `ProcessImpl::ensure_x`
  -- saving `(1024 - 16) * 8 = 8064 B` per process with the register-file
  contract unchanged (unwritten valid index reads nil, write grows the
  bank) and no measurable dispatch regression on fib/list_walk under
  `--features unsafe-arena` (grow branch is cold; typical X working set
  fits 16). The remaining (heavier) OTP-faithful lever -- a
  scheduler-shared X-register array save/restored at the park/resume
  context switch (OTP's `ErtsSchedulerData.x_reg_array` / `arg_reg`) --
  and narrow-`Term` (NaN-boxing) stay available if the per-process
  residual ever re-dominates. Authoritative measurement:
  `docs/process/perf-bar-measurement-flip-on-2026-06-14.md`.
  **Raw-index follow-up (DONE 2026-06-14, Gate-1 correctness):** the
  right-size lane routed the *known* write paths through `ensure_x` but
  left a few raw `x_regs[idx]` sites that bypassed the grow -- a latent
  index-out-of-bounds panic on bytecode naming a register past the
  initial 16 (the eager-1024 alloc had hidden it). An exhaustive
  `x_regs[` audit across `dreamvm-interp` (lib.rs + dispatch/*) found
  exactly two unsafe WRITE sites -- `op_make_fun3`'s destination write
  (the one `compile_forms_probe` caught) and `dispatch_call_fun_term`'s
  captured-env binding `x_regs[arity + i]` -- now both routed through
  `store_register` / `ensure_x`. The dynamic fun/MFA READS at
  `X[arity]` / `X[arity+1]` in `call_fun` / `apply` now go through a
  `read_x` helper (nil for a slot past the grown bank, matching the
  eager-1024 read). All other raw indexings are provably-low fixed
  indices (`X[0..3]`) or slots the calling convention already wrote.
  Guarded by `make_fun3_to_high_x_register_grows_bank_no_panic` (drives
  the real opcode to X[900]); `compile_forms_probe` green both flip
  states.
- **`dreamvm-process` per-process memory floor (IN, not CONTINGENT).**
  **ADVANCED 2026-06-14.** Root-caused + the dominant component fixed: the
  per-proc RSS was ~174 kB (~70x C BEAM's ~2.5 kB), of which **~126 kB was
  a per-process deep clone of the global `BifTable`** in `Dispatcher::new`
  (`Arc::new(bif_table.clone())` -- deep-copying a `(String, String, u32)`-
  keyed dispatch map per process on its first slot). FIXED by sharing one
  `Arc<BifTable>` from the scheduler (refcount bump, not deep clone);
  per-proc RSS dropped to **~11.5 kB** (~5x C BEAM). The PCB struct is
  small (`size_of::<Process>()` ~1392 B); `INITIAL_HEAP_SIZE` is already
  OTP-sized (233 words); the young/old cons regions start empty (0 slabs
  for idle procs). The residual ~11.5 kB was dominated by the eager
  1024-slot X-register `Vec` (~8 kB); **that ~8 kB is now reclaimed**
  (2026-06-14) by lazy X-bank allocation (initial 16 slots, grow on
  demand) -- see the X-register entry above. Authoritative measurement:
  `docs/process/perf-bar-measurement-flip-on-2026-06-14.md`.
- **CATree ETS backend.** Trigger: concurrent ETS contention
  appears under multi-scheduler.
- **Lock-free atom-table read path** (hazard-pointer). Trigger:
  atom intern throughput in profiles.
- **HAMT transition for maps > 32 entries.** Functionally correct
  today; performance diverges on large maps. Trigger:
  Phoenix.Presence with many users in perf bar.
- **`decentralized_counters` for ETS.** Trigger: counter contention.
- **TLS session resumption.** Correctness-acceptable; trigger:
  high-connection-rate deployment.
- **Acceptor pool single-mutex.** Phase 6.2 fix deadlock; scale-out
  remains. Trigger: load characterisation.
- **Per-pool GC variation.** Trigger: pool-policy diversity in
  scheduler design.
- **`unsafe-gc` arena, `unsafe-threaded-dispatch`, `unsafe-mailbox-
  linked-list`.** Per ADR 0009: feature-gated, default off, requires
  criterion evidence >=20% improvement on a realistic workload.
- **`compile_pattern/1` perf-bar measurement** -- the Aho-Corasick
  implementation is in; measure against the bar when the perf
  sweep runs.
- **Streaming / mmap `.beam` load path.** Trigger: load time in
  benchmarks.
- **`SelectVal` Box<[...]>** vs Vec. Trigger: criterion data.

## Perf-bar measurement infrastructure -- remaining rigs

The exact C-BEAM-relative compute/memory harnesses
(`scripts/perf-throughput.sh`, `scripts/perf-spawn-rss.sh`) exist; the
authoritative post-flip verdict and per-workload levers live in
`docs/process/substrate-progress-post-n3.md` and the v0.6 readiness
audit. The ETS-contention, multi-scheduler-contention, and cold-start
criterion rigs have landed (`crates/dreamvm-ets/benches/ets_ops.rs`,
`crates/dreamvm/benches/sched_contention.rs`,
`crates/dreamvm/benches/cold_start.rs` -- see the bench header for how to
run + which trigger/bar each informs; pointer also in
`docs/stewardship/performance-bar.md`). The cold-start rig measures the
Class-4 boot-to-ready latency (bare scheduler-init floor vs full OTP
kernel boot to ready: kernel_sup + code_server + file_server_2 up);
run it with `cargo bench -p dreamvm --bench cold_start`.

The **Class-3 distribution-throughput rig has LANDED**
(`scripts/perf-dist-throughput.sh` + the `dist_storm` driver
`crates/dreamvm-cli/examples/dist_storm.rs` + the in-process codec floor
`crates/dreamvm-etf/benches/dist_codec.rs`). It measures DREAM's dist
client (msgs/sec, RTT p50/p95/p99) against a C-BEAM `erl` responder,
with a C-BEAM `erl` rpc loop as the baseline -- the ratio is the
Class-3 bar verdict (small leg measured ~1.15x, within 1.5x). It feeds
the dist arm of the JIT-Tier-2 evidence + the Class-3 regression gate.
Two findings it surfaced: the outbound-fragmentation 64 KiB defect (now
fixed in erly's shared codec + proven green by
`crates/dreamvm-distribution/tests/dist_fragmentation_wire_format.rs`)
and the bare-daemon-runs-no-rex responder bound (both recorded in
`docs/design/remaining-perf-rigs.md` Section 1.7). The remaining
perf-rig work that still gates CONTINGENT triggers:

- **Dist-throughput large leg vs live C BEAM** -- run
  `scripts/perf-dist-throughput.sh` with `PAYLOAD_LARGE >= 65536`
  against a live C BEAM peer to confirm the throughput rig completes
  across the fragmentation boundary end-to-end (the wire-format
  correctness is already proven by the regression test + erly's OTP
  differential; this is the live-peer-rig leg).

- **Dist small-msg throughput -- straddle reframed, lever measured +
  rejected (2026-06-14).** The small leg is NOT a stable ~1.6x miss: a
  re-measurement put C/D at 1.18x-1.77x, median ~1.45-1.47x,
  host-noise-dominated (sibling load) -- on the bar boundary, not below
  it. The intuitive "per-message encode/copy" lever was implemented on
  the erly branch `perf-dist-small-msg-zerocopy`
  (`Connection::send_into` eliminating the fresh-Vec-then-copy into
  `write_buf`, plus a reused inbound read buffer replacing the per-poll
  4 KiB `BytesMut`; wire bytes byte-identical, erly tests green) and an
  **interleaved A/B (6 passes each) showed NO movement (C/D 1.47x both)**.
  The 8-byte RTT is dominated by the async round-trip machinery (oneshot
  channel-hop + `select!` driver loop + read/write syscall count, p50
  ~16 us), not encode allocations. `dreamvm-distribution` has no leverage
  (its `DistTransport` is a pass-through into the erly dist-client stack).
  The actionable lever is therefore ERLY-OWNED (async RTT path) -- routed
  below; the zero-copy cleanup is preserved on its branch but not merged
  (it does not move this bar). See
  `docs/process/perf-bar-current-2026-06-14.md` Section 4.

- **Phoenix-under-load load rig** (Class-1) -- blocks the HAMT large-map
  trigger + the X-register-scale trigger + the Class-1 bar. Specified in
  `docs/design/remaining-perf-rigs.md` Section 2 (setup, workload,
  measurement, bar thresholds + triggers, and the MANDATORY
  resource-guard discipline -- `systemd-run MemoryMax` + bounded counts +
  timeouts, because the dispatch cliff makes heavy runs a box-killing
  runaway risk). A standalone release-readiness-walk script, not
  `just preflight`. **BUILT + DEEPENED 2026-06-14** -- the rig exists
  (`scripts/perf-phoenix-liveview-load.sh`, 4 modes) and the numbers are in.

- **Class-1 SATURATION lever -- the dominant new Gate-2 application FAIL
  (2026-06-14).** The deepened Class-1 rig's `saturation` mode (a pipeline
  of in-flight ping/pong requests per client) shows DREAM **~52-70x slower**
  than C BEAM on saturated throughput (DREAM ~1870 rt/s vs C BEAM
  ~98k-131k rt/s, rock-stable across runs) -- the SAME order as the
  fib/sieve dispatch microbenches. The synchronous `pingpong` mode PASSES
  (~1.0x) only because it is latency/RTT-bound and never saturates the
  server. **This is the load-bearing finding: the interpreter dispatch
  cliff DOES carry into the real application path once the workload is
  throughput-bound, not just RTT-bound.** The lever is the SAME one
  `perf-bar-current` names for fib/sieve/ring: dispatch-encoding / IR
  instruction-count reduction + the per-message mailbox/copy path -- NOT
  the JIT. The Class-1 `fanout` mode (PubSub broadcast amplification,
  1 publish -> N LV diffs) is a more modest ~2-3x, the within-reach part of
  the same dispatch+copy lever. See
  `docs/process/perf-phoenix-liveview-load-2026-06-14.md`.

---

# ERLY-OWNED -- route to erly

Primitives DREAM consumes via thin wrapper. When v0.6 surfaces the
gap, route to erly's backlog.

- `:erpc` / `rpc:call/4` -> `erly-rpc-tokio`.
- **Dist small-msg RTT lever** -> `erly-rpc-tokio` / `erly-erldist-tokio`.
  The Class-3 small-msg bar straddle (median ~1.46x) is bound by the async
  round-trip machinery, NOT encode allocations (measured -- see the
  perf-rig section above). The lever is the dist-client RTT path:
  the per-call oneshot channel-hop + `select!` driver-loop scheduling +
  read/write syscall count per round-trip. The zero-copy encode cleanup
  (`send_into` + reused read buffer) is on the erly branch
  `perf-dist-small-msg-zerocopy` (sound, wire-identical, tests green) but
  does not move the bar; merge it on its own efficiency merits via the
  erly gate/pool, not as the small-msg fix.
- `.boot` `$ROOT` resolution -> `erly-boot-script`.
- `:fprof` -> `erly-fprof`, `erly-fprof-tokio`.
- `:eprof` -> `erly-eprof`, `erly-eprof-tokio`.
- `:msacc` -> `erly-msacc`, `erly-msacc-blocking`, `erly-msacc-tokio`.
- `erl_crash.dump` generation -> `erly-crashdump`.
- `release_handler` scaffolding -> `erly-release`.
- Cluster ops primitives -> `erly-cluster*`.
- `erly_symbols::Pid` atomicity -> `erly-symbols`.
- `system_info` / `process_info` cross-node primitives ->
  `erly-system-info*`, `erly-process-info*`.
- `port_info` cross-node -> `erly-port-info*`.
- `sys` module host -> `erly-sys*`.
- `net_kernel` host -> `erly-net-kernel*`.
- `global` / `global_group` host -> `erly-global*`.
- `persistent_term` primitives -> `erly-persistent-term*`.
- Pure-Rust OTP-service convergence (`NodeSubstrate` seam) ->
  `erly-node-substrate`, `erly-node-substrate-conformance`,
  `erly-supervisor*`, `erly-genserver*`, `erly-app-runtime*`.

Verify erly-prep before consuming new erly surface (check erly's
`docs/process/plan.md` *Last completed* or erly `main`).

---

# v0.6-OUT -- explicitly out of scope

Named here so a cold pickup sees what we declined. Not deferred;
permanently out of v0.6.

- **Multi-tenant primitives.** Per-tenant atom partitioning, ETS
  quotas, reduction budgets, sandbox policies, audit log.
- **WASM, embedded microcontroller, unikernel.**
- **DREAM-specific OpenTelemetry stack.** Telemetry handlers fire
  correctly per BEAM contract; new DREAM-shaped surfaces are out.
- **C NIF ABI compatibility.** Curated Rust reimplementation
  remains the strategy; per-NIF surface ships as needed.
- **Reimplementing every OTP module from scratch.** DREAM consumes
  the OTP `.beam` files where possible; native fast paths only
  where measured.
- **`gen_sctp:*`** unless a consumer appears.
- **wxErlang GUI bindings.** Headless only.
- **`mFn:M:F/A`** for proprietary VM extension hooks.

Reclassified from OUT to CONTINGENT (the "no consumer" deferral
didn't hold up to scrutiny):

- **`:mnesia`** -- CONTINGENT (trigger: any application using
  mnesia for state).
- **`:ssh` + `:ssh_sftp`** -- CONTINGENT (trigger: any operator
  who wants SSH-based introspection or any application using SSH).
- **Atom GC** -- CONTINGENT (trigger: production node with long-
  running adversarial input). Default `+t 1048576` limit is real
  and breachable.
- **Adversarial bytecode hardening (single-tenant resilience).**
  CONTINGENT (trigger: any production deployment loading bytecode
  from non-trusted sources). Multi-tenant isolation is out; basic
  resilience against a misbehaving `.beam` is not. Per
  `resilience.md`: "DREAM is user-facing infrastructure; a crashing
  VM is worse than a typed error."

---

# Research threads (dispatch as backlog thins)

When `plan.md` *Now* + *Up next* + the regular backlog above are
exhausted, dispatch a research thread BEFORE declaring done.
Each is a named lead that surfaces net-new backlog entries.

## 1. Stdlib coverage sweep
Enumerate every module + exported function in OTP 29.0.1 stdlib
(`erts/preloaded/`, `lib/stdlib/`, `lib/kernel/`). Cross-check
against DREAM's coverage. Surface unmet entries.
Trigger: anytime; cumulative.
First sweep landed 2026-06-12: findings in `## Stdlib BIFs / Stdlib
coverage gaps (2026-06-12)` above. Modules not yet swept at per-BIF
resolution: `file`, `filename`, `unicode` (sub-fn level), `re`,
`zlib`, `sasl`, `observer`, `runtime_tools`, `inet_db`, `net_kernel`,
`mnesia`, `dets`, `logger`.

## 2. Tooling persona empirical loop
Install DREAM via mise. Run a BEAM developer's first-day flow:
`mix new myapp`, `mix deps.get`, `iex -S mix`, `mix test`,
`mix release`. Surface every break.
Trigger: after compat-binary phase lands; rerun on each iteration.

## 3. Observability smoke test
Attach `observer_cli` to a running DREAM node. Surface every
introspection BIF that errors or returns wrong shape. Repeat for
`:dbg`, `:recon`, `:fprof`.
Trigger: after the observability surface lands; rerun on regressions.

## 4. Phoenix-feature empirical loop
Drive the next Phoenix feature trace: channels, sessions, ecto /
dbconnection, presence under heavy churn. Surface the next BIF cliff.
First investigation round landed (`docs/process/phoenix-feature-investigation.md`).
Trigger: after each previous round lands.

## 5. OTP-version-bump dry run
Run all DREAM tests against the next OTP minor; surface every
divergence.
Trigger: when the OTP bump becomes ripe (Phoenix-dep forcing).

## 6. Perf bar measurement sweep
Run the v0.6 perf workloads (Phoenix LiveView under load, ring/fib/
sieve/gen_server/ets compute, dist throughput, cold start) against
current main. Record numbers. First v0.6 criterion baseline landed
(`docs/process/perf-bar-baseline-2026-06-06.md`); ring, sieve, and
gen_server ping-pong criterion benches added.
Trigger: after substrate cleanups land; rerun on each substrate chunk.

## 7. Cluster ops smoke
Drive `release_handler` rolling upgrade across 3 nodes; net
partition + heal; node drain; dynamic add / remove. Plan doc at
`docs/process/cluster-ops-smoke-plan.md`. Remaining piece: full
release_handler end-to-end, gated on Chain A.
Trigger: after `release_handler` scaffolding + Chain A land.

## 8. rebar3 / hex empirical loop
Erlang-native build flow: `rebar3 new`, `rebar3 compile`, `rebar3
shell`, `rebar3 eunit`, `rebar3 ct`, `rebar3 release`. Static BIF
cliff map landed (`docs/process/rebar3-empirical-investigation.md`).
Hard blocker on all commands: `file:consult/1` for `rebar.config`
(needs Chain A `file_server_2`). Use `REBAR_OFFLINE=1` for initial
testing post-Chain A.
Trigger: after Chain A `file_server_2` lands.

## 9. Dialyzer / typer empirical
Run dialyzer over a real Phoenix application using DREAM as the
runtime. Static dependency analysis landed at
`docs/process/dialyzer-empirical-investigation.md`.
Trigger: after dialyzer scoping pass lands.

## 10. Common Test empirical
Run a real OTP application's `common_test` suite via `ct_run`
against DREAM. Empirical investigation landed
(`docs/process/ct-run-empirical-investigation.md`); the remaining
blocker is Chain A `file_server_2` for the full ct_log path.
Trigger: after Chain A `file_server_2` lands.

## 11. Stress / soak
Run a representative Phoenix app for N hours under sustained mixed
load. Watch for memory leaks, FD leaks, process-table growth,
atom-table growth, signal-queue growth. Three gate durations (S1 1h,
S2 8h, S3 24h) and measurement metrics defined in
`docs/process/stress-soak-plan.md`.
Trigger: as v0.6 approaches readiness (S1 before each readiness-walk).

## 12. Migration documentation smoke
Walk the BEAM-user-to-DREAM migration path with the
`docs/dream-toml-schema.md`, `docs/mix-release-guide.md`,
`docs/operator-observability.md`. Surface every doc gap.
Trigger: pre-1.0 sweep.

---

# Methodology / cross-session observations

Design lessons that should bias future decisions. Reference material,
not work items. (Dispatch / worktree / integration lessons live in
`orchestration.md`, not here.)

- **Bias substrate-decision-time toward smoke-test discipline.**
  `docs/process/smoke-test-discipline.md` is underused. "If I move
  trap state onto Process, what does a Phoenix-dev persona see
  differently?" pulls UX concerns earlier than the empirical loop.
- **Multi-scheduler-readiness audit on each substrate change.**
  Every substrate refactor asks: "would this be different if I knew
  multi-scheduler was coming v0.6?" Bias the simpler refactor that
  way.
- **Minimal-daemon test rigs.** A minimal-daemon harness that
  exercises the run-loop + a single trapping BIF + dist accept
  without booting LiveView catches substrate bugs in minutes.
- **Re-examine the BIF intercept-vs-auto-load boundary.** Each
  intercept (ssl, gen_tcp, logger, io) is a future divergence risk.
  Intercept fewer things; lean on auto-load + trap substrate.
- **Intercept-shadows-real-code is recurring design debt.** Each
  new intercept declares its trigger-to-remove in the comment; each
  removal measures the boot stays green after.
- **Intercepts can mask MISSING FIXTURES.** Before deferring an
  intercept removal as "blocked on substrate," try removing against
  a test VM with the OTP modules the intercept would call preloaded.
- **"No internal consumer yet" is not a valid deferral reason for
  BEAM-compat behaviour.** The audience is `.beam` files compiled
  by real Erlang / Elixir / Gleam, not DREAM's own roadmap.
- **Sync `Handle::block_on` in a BIF body is a substrate smell.**
  Freezes every other BEAM process. For sync syscalls, use
  `std::net`; for genuine async, use `trap_io`.
- **Wholesale rewrites must port forward existing fixes.** Any
  non-trivial rewrite that touches the same surface as a recent
  load-bearing fix should grep for the fix's symbols before
  submitting; the fix's commit should land a unit test that pins it.
- **Bad-BIF-in-supervised-process cascade is a real diagnostic
  trap.** A symptom of "WS silent for 60s" can root-cause as a
  match-spec gap raising badarg 4 layers up in the supervision tree.
- **Test-fixture identity must be cluster-unique, not VM-unique.**
  Anything that crosses node boundaries must include `node()` or
  `System.system_time/1`; `System.unique_integer([:positive])` is
  per-VM.
- **LV `handle_info` for `Phoenix.Socket.Broadcast` suppresses the
  channel auto-forward to WS.** Cross-node LV test assertions should
  target rendered diff content, not the underlying
  `Phoenix.Socket.Broadcast` shape.
- **Match-spec gaps surface as restart-loop crashes, not loud BIF
  failures.** Crashes inside gen_server hot paths get rate-limited
  by logger; symptoms look like flakes.
- **Backlog observations that name a divergence must be verified
  against OTP before action.** Several "X diverges from OTP"
  entries during prior sweeps turned out misdiagnosed; always
  cite the OTP source line before opening a fix chunk.

---

# Standing background threads

Ongoing context; each awaits a forcing function.

- **Phase 3-5 empirical loop.** The probes at
  `crates/dreamvm/tests/phase{3,4,5}_*_boot.rs` are on the regular
  gate (un-ignored by Chain A infrastructure). They serve as
  regression guards for the OTP boot path.
- **Erly drift watch.** `../erly` changes under us; build breaks on
  upstream API drift are expected -- accommodate minimally on the
  dreamvm side, do not fix erly, route genuine erly concerns to
  the erly workspace.
- **North star (post-v0.6).** Pure-Rust single-binary DREAM =
  erly's OTP-service hosts (on `NodeSubstrate` seam) + DREAM's VM
  substrate. See ADR 0011, `docs/stewardship/erly-boundary.md`,
  `docs/crates/dreamvm-node-substrate.md`.
