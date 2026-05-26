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

The design exploration in `~/projects/dreamvm-docs/mailbox-shape/discussion.md`
evaluated six mailbox shapes (untyped Term, typed enum, hybrid tagged-at-recv,
dynamic conversion, per-process policy, per-message channels) against BEAM
compatibility, Rust ergonomics, type safety, performance, and migration cost.

The conclusion: support three spawn shapes via Option E (per-process policy)
with hybrid as the strongly-recommended default for any Rust process that might
receive cross-language messages.

Progression:

- **v0.2** (this chunk): untyped only. `Mailbox<Term>` -- faithful BEAM.
  No Rust-typing machinery yet.
- **v0.3**: hybrid. `spawn_hybrid::<T>` adds typed arm for Rust senders;
  Term arm for Erlang senders. Typed arm is zero-copy (just enqueue the
  enum value); Term arm is zero-copy for Erlang senders. Both arms reach
  the recipient; recipient pattern matches on the tag. Requires the
  distribution wire format (v0.3 `dreamvm-distribution`) to define stable
  message-type tags.
- **v0.4**: typed-only (pure Rust, closed subsystems). Adds auto-injected
  `System` variant for VM signals (EXIT, DOWN, etc.).
- **v0.5**: cross-node typed sends with schema registry and versioned
  message types.

The untyped shape (this crate, v0.2) is complete and correct for all v0.2
process BIFs. It does not constrain the v0.3+ shapes: the typed and hybrid
shapes enqueue into the same underlying queue data structure; the `Mailbox`
type at v0.3 becomes the `UntypedMailbox` component of a wider
`HybridMailbox<T>`.

### Cross-process delivery and wakeup (not in this crate)

The design doc `~/projects/dreamvm-docs/mailbox-shape/wakeup-interface.md`
describes the full cross-crate send chain:

1. `dreamvm-mailbox`: owns the queue; signals "first message since parked"
   via `EnqueueResult` (deferred to v0.3 when multi-producer concurrency is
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
- BEAM save-pointer optimisation: shipped at v0.2 (cheap, correct, required
  for BEAM-faithful selective receive across multiple `try_receive` calls).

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

- **Typed and hybrid mailbox shapes.** v0.3+. Engineering reason: typed
  routing requires stable message-type tags that the distribution wire format
  (v0.3 `dreamvm-distribution`) will define; building the routing machinery
  before the wire format exists produces an abstraction with no real consumer
  to validate it. The v0.2 untyped shape is complete and correct for all v0.2
  process BIFs.
- **Multi-producer `EnqueueResult` + wakeup hint.** v0.3+. Engineering
  reason: multi-producer safety (`was_waiting` hint, `Mutex<VecDeque>`
  or lock-free MPSC) is not needed at v0.2 because the interpreter is
  single-threaded and there is no cross-process sender. The wakeup interface
  (`EnqueueResult::WakeRecipient` signalling to `dreamvm-process`) is designed
  in `~/projects/dreamvm-docs/mailbox-shape/wakeup-interface.md`; it will land
  with B1 (`dreamvm-process`) where the ProcessState CAS can be co-located.
- **Per-mailbox capacity limits / back-pressure.** v0.3+. Engineering
  reason: capacity policy depends on the scheduler's credit model, which is
  not fully specified until the multi-pool scheduler work (v0.3+
  `dreamvm-sched` growth). v0.2 delivers unbounded mailboxes; the bound lands
  with the policy that defines what "overloaded" means.
- **Differential oracle for mailbox ordering.** v0.2 C3 chunk. Engineering
  reason: the oracle generator requires the term-notation parser extension
  (C2 chunk) to express atom and tuple message payloads in oracle entries;
  C2 must land before C3.

## Definition of done

- `Mailbox` type with `push` (O(1) tail append) and `try_receive` (selective
  scan with save-pointer optimisation). Done.
- `RecvResult` communicates `Consumed` vs `Suspend` to the interpreter
  caller. Done.
- Save-pointer optimisation: advance on failed scan, reset on consume. Done.
- Constructed-input unit tests: empty-mailbox suspend, single-message consume,
  FIFO ordering, selective skip, save-pointer advance, save-pointer rescan,
  multi-receive sequences, preserve-queue-order after partial match. Done
  (14 unit tests + 2 doctests = 16 total).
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
- **Benchmarks**: criterion harness lands at C4; baselines for mailbox scan
  and remove cost are part of that chunk.

## Test strategy

- **Constructed-input tests**: FIFO ordering under always-true matcher;
  selective receive skips non-matching terms; save pointer resumes correctly;
  empty-mailbox suspend; consume-all then suspend; multi-receive interleaved
  with pushes; preserve-order of non-matching tail. All in `src/lib.rs`.
- **Real fixtures**: deferred to C3 (differential oracle). BEAM message
  ordering and selective receive are verified via the `ring.beam` end-to-end
  test in C1.
- **Differential tests against C BEAM**: C3 chunk; requires C2 term-notation
  parser.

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
- **Remove-on-match O(n) cost.** `VecDeque::remove(i)` shifts elements.
  For mailboxes with long non-matching prefixes under selective receive this
  is quadratic across multiple receives. Measure at C4 (criterion); if the
  cost is visible in the ring.beam benchmark, consider a linked-list-based
  structure or an explicit removal-cursor approach. Hold until profiling data
  exists.

### v0.3 post-mortem follow-ups (v0.4 pickup)

Items surfaced during the v0.3 buildout that don't block v0.3
release but need v0.4 attention.

- **Unbounded mailbox** (post-mortem D). `VecDeque<Term>` -- no
  bound. A flood of messages can OOM. OTP has
  `{message_queue_data, off_heap}` + `max_heap_size` per-process.
  v0.4-5 hardening item before the multi-tenant primary landing.
- **Binary cloning on send** (post-mortem B). Every send of a
  `Repr::Binary(Vec<u8>)` deep-clones the bytes. OTP uses refc-
  binaries (atomic refcount, shared bytes) for binaries > 64 bytes.
  Phoenix HTML broadcasts (100KB+ payload × N subscribers) = N×size
  allocation per broadcast. Owned by `dreamvm-term` (binary repr);
  cross-ref here because the mailbox is where the copying happens
  on send.
