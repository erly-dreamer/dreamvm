# dreamvm-mailbox

Status: ready
Milestone: v0.2
Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The per-process message queue for DREAM. Owns the untyped FIFO mailbox that
every BEAM process carries: messages arrive in send-order, selective receive
scans from the save pointer, and a process suspends when no message matches.
This is the v0.2 untyped-only shape; typed and hybrid mailbox variants are
deferred to v0.3+.

## Design background

### BEAM mailbox mechanics

BEAM's mailbox is a singly-linked list of heap-copied message terms scanned
in arrival order by a `receive` expression. Selective receive iterates from
the save pointer (or head on first entry), pattern-matching against each
message in turn. On no-match the process suspends and wakes on the next
message delivery, resuming the scan from where it left off.

The save pointer (managed via `erts_msgq_set_save_first` / `_next` / `_end`
in OTP's `erts/emulator/beam/erl_proc_sig_queue.h`, dispatched from
`loop_rec` / `loop_rec_end` in `erts/emulator/beam/emu/msg_instrs.tab`) is
the key optimisation: it marks the boundary between messages that have already
been considered and rejected and messages that are new. After a failed scan
the pointer advances to the end of the queue. New messages land beyond that
boundary; on re-entry the scan picks up from the save pointer rather than
the head, skipping the already-rejected prefix. On a successful consume the
pointer resets to 0 (BEAM semantics: the next receive re-scans from the head).

### Mailbox shapes (v0.2 through v0.5 progression)

The mailbox shape was explored across six options (untyped Term, typed enum,
hybrid tagged-at-recv, dynamic conversion, per-process policy, per-message
channels). The conclusion: support three spawn shapes via Option E (per-process
policy) -- untyped BEAM-faithful for v0.2; hybrid (`spawn_hybrid::<T>`) for
Rust senders (v0.6+); typed-only for pure-Rust closed subsystems (v0.6+).

Progression:

- **v0.2** (this chunk): untyped only. `Mailbox<Term>` -- faithful BEAM.
  No Rust-typing machinery yet.
- **v0.6**: hybrid. `spawn_hybrid::<T>` adds typed arm for Rust senders;
  Term arm for Erlang senders. Both arms reach the recipient. Requires
  stable message-type tags from the distribution layer.
- **v0.6**: typed-only (pure Rust, closed subsystems). Adds auto-injected
  `System` variant for VM signals (EXIT, DOWN, etc.).

The untyped shape is complete and correct for all current process BIFs. It
does not constrain the v0.6 shapes: the typed and hybrid shapes enqueue into
the same underlying queue data structure; the `Mailbox` type becomes the
`UntypedMailbox` component of a wider `HybridMailbox<T>` when that lands.

### Cross-process delivery and wakeup (not in this crate)

The cross-crate send chain:

1. `dreamvm-mailbox`: owns the queue; signals "first message since parked"
   via `EnqueueResult` (deferred to v0.6 when multi-scheduler concurrency is
   live -- see Open questions).
2. `dreamvm-process`: owns lifecycle state; CAS-transitions Suspended ->
   Runnable.
3. `dreamvm-sched`: owns the run queue and per-pool thread wakeup.

At v0.2 `Mailbox` is used single-threaded by the interpreter; cross-process
delivery and multi-producer safety live in `dreamvm-process` (B1).

## Scope

- `Mailbox` type: untyped FIFO queue of `dreamvm-term::Term` values.
- `RecvResult` enum: `Consumed(Term)` (match found, matched term returned by
  value, process continues) or `Suspend` (no match, process should be
  descheduled). The matched term flows out by return value -- no side-channel
  capture.
- `Mailbox::push`: O(1) tail append; does not affect the save pointer.
- `Mailbox::try_receive<F: Fn(&Term) -> bool>`: selective-receive scan from
  the save pointer; removes first match and returns it inside `Consumed(term)`;
  advances save pointer on no-match; resets on consume. Matcher bound is `Fn`
  (pure -- must not modify state).
- `Mailbox::len`, `Mailbox::is_empty`: queue size queries.
- `Mailbox::save_ptr`: save-pointer position (diagnostics / tests).
- `Mailbox::drain`: consume the queue on process teardown.
- Receive-loop helpers (the interpreter drives these directly from the BEAM
  `loop_rec` / `remove_message` / `loop_rec_end` / `timeout` opcodes; they
  expose the same save-pointer state that `try_receive` manages internally,
  one message at a time):
  - `Mailbox::peek_current`: load the message at the save pointer without
    consuming it (`loop_rec`).
  - `Mailbox::advance_save`: step the save pointer past a non-matching message
    (`loop_rec_end`).
  - `Mailbox::consume_current`: remove the peeked message after a successful
    match and reset the save pointer to the head (`remove_message`).
  - `Mailbox::reset_save`: reset the save pointer to the head on receive
    timeout, so skipped pre-timeout messages are reconsidered (`timeout`).
  - `Mailbox::peek_all`: snapshot the queue in arrival order without disturbing
    receive state (`process_info(Pid, messages)`).
  - `Mailbox::iter`: borrowing read-only iterator over queued messages in
    arrival order (no clone, no save-pointer touch). The scheduler's
    `max_heap_size` fold sums `Term::heap_word_size` over it (M1); OTP walks the
    on-heap message queue the same way (`erl_gc.c:616-625`).
- BEAM save-pointer optimisation: shipped at v0.2 (cheap, correct, required
  for BEAM-faithful selective receive across multiple `try_receive` calls).
- **The mailbox is and stays cap-free.** `push` always succeeds at the
  data-structure level. The `max_message_queue_len` hard cap (mailbox OOM
  resilience, `docs/design/mailbox-oom-resilience.md`) is *policy* owned by
  `dreamvm-sched` -- it terminates the owning *process* at a slot boundary, it
  never makes a `push` fail or mutates the queue. This mirrors OTP's separation:
  `erl_message.c` enqueues unconditionally; the GC / scheduler own the kill.

## Out of scope

### Out of domain

- **PID routing and delivery dispatch.** Deciding which mailbox a message
  goes to is `dreamvm-process` / `dreamvm-sched` territory. `dreamvm-mailbox`
  owns the queue structure; the routing layer owns the lookup and hand-off.
- **Message serialisation / ETF encoding.** Wire format is `erly-etf`'s
  concern. Messages arrive at this crate already decoded into `Term` values.
- **Heap allocation of incoming terms.** GC-managed copy-on-receive is
  `dreamvm-gc`'s concern. The mailbox stores `Term` values regardless of
  their allocation origin.
- **Process suspension / wakeup.** Descheduling and re-scheduling a process
  that has hit `RecvResult::Suspend` is `dreamvm-process` / `dreamvm-sched`
  territory. The mailbox signals the outcome; it does not perform the
  scheduling action.

### Deferred (with engineering reason)

- **Typed and hybrid mailbox shapes.** v0.6-IN. Engineering reason: typed
  routing requires stable message-type tags that the distribution layer defines;
  building the routing machinery before the wire format is stable produces an
  abstraction with no real consumer. The v0.2 untyped shape is complete and
  correct for all process BIFs.
- **Multi-producer `EnqueueResult` + wakeup hint.** v0.6-IN. Engineering
  reason: multi-producer safety (`was_waiting` hint, `Mutex<VecDeque>` or
  lock-free MPSC) is not needed until multi-scheduler. The wakeup interface
  (`EnqueueResult::WakeRecipient` signalling to `dreamvm-process`): the hint
  comes from `dreamvm-process`; the signal lands with B1's ProcessState CAS.
- **Per-mailbox capacity limits / back-pressure.** LANDED -- as scheduler
  *policy*, not as a mailbox feature. The faithful `max_heap_size` on-heap-msgq
  fold (M1) and the additive `max_message_queue_len` hard cap (M2/M3) live in
  `dreamvm-sched`; the mailbox stays a cap-free FIFO (see Scope). The cap
  terminates the owning process with `{message_queue_overflow, N}`; it never
  drops, reorders, or refuses a message. Design + OTP citations:
  `docs/design/mailbox-oom-resilience.md`.

## Definition of done

- `Mailbox` type with `push` (O(1) tail append) and `try_receive` (selective
  scan with save-pointer optimisation). Done.
- `RecvResult` communicates `Consumed` vs `Suspend` to the interpreter
  caller. Done.
- Save-pointer optimisation: advance on failed scan, reset on consume. Done.
- Constructed-input unit tests: empty-mailbox suspend, single-message consume,
  FIFO ordering, selective skip, save-pointer advance, save-pointer rescan,
  multi-receive sequences, preserve-queue-order after partial match. Done
  (15 unit tests + 2 doctests = 17 total).
- Differential oracle: `tests/oracle.rs` replays `tests/oracles/mailbox_oracle.toml`
  and asserts the provenance OTP pin (2 integration tests). Done.
- [x] ADR 0005 7-item release-readiness checklist (Z3 walk: clean).

## Performance budget

- **Enqueue**: O(1) amortised via `VecDeque::push_back`. No allocation beyond
  the `Term` itself.
- **Selective-receive scan**: O(n) where n = messages scanned before match.
  BEAM-equivalent. The save pointer bounds re-scan cost: only new messages
  (those appended after the last failed scan) are rescanned on re-entry.
- **Remove on match**: O(n) worst-case (VecDeque shift). Acceptable at v0.2;
  a cursor-based or index-tagged structure could reduce this to O(1) amortised
  at v0.3+ if profiling shows it matters (hot mailboxes under selective receive
  with many non-matching prefixes).
- **Benchmarks**: shipped. The criterion harness `benches/mailbox.rs` covers
  the front-match (cheapest scan), back-match (worst-case O(n) scan + remove
  shift, parameterised by mailbox size), and interleaved selective-receive
  (repeated scans with a non-matching prefix) workloads that exercise the
  save-pointer scan and remove-cost concerns above.

## Test strategy

- **Constructed-input tests**: FIFO ordering under always-true matcher;
  selective receive skips non-matching terms; save pointer resumes correctly;
  empty-mailbox suspend; consume-all then suspend; multi-receive interleaved
  with pushes; preserve-order of non-matching tail. All in `src/lib.rs`.
- **Differential oracle against C BEAM**: shipped. The committed oracle file
  `tests/oracles/mailbox_oracle.toml` encodes save-pointer-observable
  behaviour (FIFO order, selective skip, save-pointer reset on consume,
  rescan-from-head on timeout, two-sender within-pair ordering, multi-guard
  selection, signal-mailbox interleaving) curated against the `mise.toml`-pinned
  OTP; `tests/oracle.rs` replays each entry against `Mailbox` and asserts the
  match. See ADR 0008.
- **End-to-end coverage**: BEAM message ordering and selective receive are
  additionally exercised through the `ring.beam` end-to-end test in C1.

## Runtime stance

Sans-io. Pure data structure + algorithms. No async, no I/O, no `tokio`.
Per ADR 0002, layer-5 crates are foundation tier.

## Dependencies

- `dreamvm-term` (path dep: `{ path = "../dreamvm-term" }`). `Term` is the
  message currency. Consistent with v0.1 pattern of path deps for intra-
  workspace crates; not workspace deps.

## Open questions

- **`EnqueueResult` + multi-producer wakeup interface.** The
  `wakeup-interface.md` design doc specifies `EnqueueResult` (Delivered /
  WakeRecipient) for the mailbox's enqueue call when the sender needs to
  know whether to CAS-wake the recipient. This is deferred to B1
  (`dreamvm-process`). Decision: does `EnqueueResult` live in
  `dreamvm-mailbox` (closer to the queue) or `dreamvm-process` (closer to
  the state machine)? The design doc places it in `dreamvm-mailbox`; the
  `was_waiting` hint comes from `dreamvm-process`. Re-evaluate at B1 when
  the ProcessState CAS is co-located. The current single-threaded `push`
  is the right interface at v0.2.
- **Remove-on-match O(n) cost -- PROFILED 2026-06-14; HOLD reaffirmed.**
  `VecDeque::remove(i)` shifts elements, where OTP's linked-list
  `erts_msgq_unlink_msg_set_save_first` (`erl_proc_sig_queue.h:2366`) splices
  the matched node out in O(1). This is a complexity-class divergence for a
  *mid-queue* match. A profile-guided pass (the gen_server Gate-2 messaging
  lever) measured the criterion harness on the shipped collector
  (`--features unsafe-arena`): `front_match` ~14 ns, `back_match/10` ~36 ns,
  `/100` ~310 ns, `/1000` ~2.7 us (O(n) confirmed), `interleaved` ~554 ns.
  **The gen_server round-trip is a front match** (steady-state mailbox depth
  ~1, save_ptr=0), where `VecDeque::remove(0)` is already O(1) -- the
  ~14 ns mailbox cost is < 0.1% of the ~18-21 us/call gen_server total.
  The O(n) remove only bites deep-prefix selective receive, which the named
  Gate-2 workloads do not exercise; gen_server's residual is dispatch + the
  per-message `Term::copy_into`, not the mailbox. **Verdict: hold.** A
  linked/slab structure to reach O(1) mid-removal would complicate the GC
  root scan (`roots_mut`), the `iter`/`peek_all` accounting, and the
  parallel token queue for a path no measured workload hits -- over-
  engineering per the simplicity discipline. Revisit only if a real
  workload surfaces hot deep-prefix selective receive.
- **seq_trace token desync on selective receive (RESOLVED -- Gate-1
  correctness lane).** The interpreter's `op_remove_message` used to call
  `mailbox.consume_current()` (removes the message at `save_ptr`) then
  `Process::pop_mailbox_token()` (popped the FRONT of the parallel
  `mailbox_tokens` queue). These aligned only when `save_ptr == 0`, so a
  selective receive that skipped K messages under an active seq_trace token
  installed the token of message[0] instead of message[save_ptr] -- a real
  divergence from OTP (`emu/msg_instrs.tab:179` reads the token of the
  *matched* `ErlMessage`, which `erts_msgq_peek_msg` returns from the save
  pointer, `erl_proc_sig_queue.h:2302`). **Fix:** replaced
  `pop_mailbox_token` with `Process::consume_current_message_token()`, which
  removes the message at `save_ptr` and the token slot at the SAME index in
  one call -- the two parallel queues can no longer desync. Locked by
  `selective_receive_installs_matched_message_seq_trace_token` in
  `dreamvm-interp` (failing-first: front-pop installs label 10, the matched
  token is label 999). Cross-ref `docs/crates/dreamvm-process.md`
  (`mailbox_tokens` positional invariant). The "fold the token into the queue
  element" alternative was weighed and declined: the save-pointer-index
  removal keeps `roots_mut` / `iter` / `peek_all` and the GC root scan working
  on a plain `VecDeque<Term>` (folding a token into every element would touch
  all of those for no observable gain), and it closes the desync class just as
  completely.
- **token slot boxed for the fan-out envelope (DONE -- 2026-06-14).** The
  parallel token queue lives on `Process` (`mailbox_tokens`), not on the
  `Mailbox` struct, but it is the per-message envelope companion to this
  queue, so the decision is recorded here too. The slot was an unboxed
  `Option<SeqTraceToken>` (64 B), 8x the 8 B `Term` slot in this `Mailbox`.
  At fan-out scale (one publish to N subscribers) that asymmetry costs N
  oversized token-queue reallocs per broadcast. Boxing the slot to
  `Option<Box<SeqTraceToken>>` (8 B; `None` = null pointer, free) cut the
  `dreamvm-process` `send_envelope` fan-out microbench ~17% (fan-out 64) /
  ~10% (fan-out 256) under `--features unsafe-arena`, with the heap
  allocation paid only when seq_trace is actually active -- mirroring OTP's
  inline `ERL_MESSAGE_TOKEN` (free when `am_undefined`). The lockstep
  invariant is unchanged (push re-boxes, consume unboxes; positions stay
  aligned). See `docs/crates/dreamvm-process.md` (`mailbox_tokens` field +
  "send-envelope fan-out lever").

### v0.3 post-mortem follow-ups (v0.4 pickup)

Items surfaced during the v0.3 buildout that don't block v0.3
release but need v0.4 attention.

- **Unbounded mailbox** (post-mortem D). `VecDeque<Term>` -- no
  bound. A flood of messages can OOM. OTP has
  `{message_queue_data, off_heap}` + `max_heap_size` per-process.
  v0.6-IN BEAM-compat item.
- **Binary cloning on send** (post-mortem B). Every send of a
  `Repr::Binary(Vec<u8>)` deep-clones the bytes. OTP uses refc-
  binaries (atomic refcount, shared bytes) for binaries > 64 bytes.
  Phoenix HTML broadcasts (100KB+ payload × N subscribers) = N×size
  allocation per broadcast. Owned by `dreamvm-term` (binary repr);
  cross-ref here because the mailbox is where the copying happens
  on send.
