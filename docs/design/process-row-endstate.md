# Process-row end-state: the resident process-op context join

Status: DESIGNED 2026-07-10 (lane PR, task #72). No production code; this is the
architecture plan.md demands and forbids attempting piecemeal. It is the durable
answer to the recorded lesson: "the next process-row move should be a coherent
process-op context join covering Send, LoopRec, RemoveMessage, Wait, and
WaitTimeout together, with OTP receive semantics as the correctness guardrail."

## Thesis (read this first)

The gen_server / ping-pong / ring hop is NOT gated by any single machinery
symbol. The fresh attribution
(`docs/perf/runs/genserver-machinery-2026-07-11.md`) is unambiguous: ~18.3% term
clone/drop (owned by #59/#58/#40, EXCLUDED here), ~18.7% interpreter dispatch
(owned by the Gate-2 JIT program, EXCLUDED here), and a long tail of
individually-small, mostly OTP-necessary lifecycle work with NO actionable
non-term-model lever >=2%. The machinery this design owns -- mailbox, receive,
monitor/alias lifecycle, wakeups, the slot context -- totals ~15% of the hop and
is spread thin. Six local tweaks to exactly these paths were built and rejected
(the graveyard in section 1). Their common failure mode is real: a point fix
removes one visible symbol while leaving the shared PER-OP re-derivation tax --
re-borrow the process from the table by key, re-drain, re-check -- in place, and
adds enough branch/layout/ownership work to lose runtime.

So the end-state is not a lever. It is a STRUCTURAL JOIN: make the running
process a resident, checked-out context that all five process opcodes and the
signal drain share, so the per-op re-derivation vanishes AND the receive loop can
stay resident across hops without unwinding to the scheduler. On its own the join
reclaims only the ~15% machinery tail (still ~7.5x). Its real value is as the
SUBSTRATE the process-op JIT needs to finally pay off: the gated JIT
(`jit-process-receive-loop-gated-2026-07-08.md`) lost precisely because it had no
such context and paid a C-ABI shim per process opcode. The join is NECESSARY and
not SUFFICIENT; it lands as a behavior-neutral substrate first, then the JIT
increment turns it into the win, alongside #59 (term-model) and the dispatch JIT.

## 0. What already landed since the brief's evidence base was assembled

The brief cites `signal-message-arrival-ordering.md` as "DESIGNED, not
implemented." It is now IMPLEMENTED. Three facts reshape the questions:

- The unified arrival-ordered inbox SHIPPED (`dreamvm-process/src/inbox.rs`,
  `Inbox`). The mailbox is a single `VecDeque<InboxEntry>` carrying messages AND
  signals in arrival order, with a `save_ptr`, a `signal_floor` (O(1)
  steady-state signal scan), a `prio_count` EEP-76 priority prefix, `message_count`
  / `signal_count` O(1) caches, in-place signal->message conversion
  (`convert_signal_in_place`, OTP `convert_to_msg` parity), and the ADR-0022
  cross-scheduler staging (`InboxProducer` / `ingest`). The
  positional-lockstep `mailbox_tokens` footgun is retired (the token rides
  `InboxEntry::Message`). So the brief's "what replaces the VecDeque to give
  arrival order + cross-scheduler ingest + off_heap compatibility" is ALREADY
  DONE except one property: O(1) unlink-on-match. Section 3 adjudicates that one.
- R2c deadline-aware fast-resume SHIPPED (`run_loop/mod.rs:596`
  `fast_resume_world_quiet`). It blocks the switch-to-receiver inline resume only
  on a DUE timer (`has_due_timer()`, deadline <= now), NOT on any armed timer. A
  far-future `gen_server:call` 5000ms timeout does NOT throttle the hop. I
  verified this against the source before proposing anything on it: the
  "gen_server:call caller's timer disqualifies it from fast resume" hypothesis is
  ALREADY CLOSED. Not a lever. (Recorded so no future lane re-chases it.)
- The `CurrentProcessSlot` substrate SHIPPED (`dreamvm-interp/src/lib.rs:633`)
  but carries only `{ pid: &Pid, key: LocalPidKey }`. It is the SEED the join
  upgrades; today it only saves an `Arc<str>` node-atom bump on the current-pid
  reads. It does not yet make the running `Process` resident.

## 1. The measured reality (what the join must and must not chase)

Per-hop = ~90,000 instructions (min-of-7); at 8.89x, OTP is ~10,123/hop. Category
rollup from the fresh cycles:u self-% profile (used here as a hop-composition
proxy; term-model and dispatch are the two big blocks, the rest is the tail):

| category                         | share | owner / disposition                              |
| -------------------------------- | ----: | ------------------------------------------------ |
| interp dispatch core             | ~18.7 | Gate-2 JIT program (ADR 0018). EXCLUDED here.     |
| term clone / drop / copy         | ~18.3 | term-model program #59/#58/#40. EXCLUDED here.   |
| scheduler continuation seam      |  ~4.3 | THIS design: `run_one_..._continuation` re-entry |
| monitor / alias / ref lifecycle  |  ~4.5 | THIS design: mint / install / register / teardown |
| timer wheel (arm + cancel/hop)   |  ~3.8 | per-hop-constant, MATCHES OTP (arms same 5s timer)|
| ref-keyed table hashing          |  ~3.5 | NEUTRAL-proven (FxHash swap = -0.00% ins). Closed.|
| call / BIF resolution            |  ~3.1 | already FxHash. Shared with dispatch program.    |
| tag decode (`tagged::view`)      |  ~2.8 | type-specialization Step 2.                      |
| tokio bind/spawn/shutdown        |  ~2.9 | boot + teardown, NOT per-hop. Closed.            |

The machinery this design owns is the continuation seam + monitor/alias +
mailbox/send ops (`op_remove_message` 0.62%, `deliver_send_prio` 0.58%,
`ProcessTable::get_mut` 0.74%, `op_loop_rec` below the cut). ~15% total, none
individually >=2% and reducible.

### The graveyard (why every local move lost; the join must avoid each)

Read these before touching anything on this row:

- Receive candidate ownership (`process-row-negative-probes-2026-07-08.md`):
  held an owned candidate across LoopRec/RemoveMessage to skip one clone.
  ring 153.6M -> 159.1M ins, gen_server 233.4M -> 238.7M ins. The
  mailbox/table ownership machinery cost MORE than the clone it removed.
- Borrowed local-pid send: borrowed the message/target for the guarded local
  send. ring 200ms -> 214ms. The target clone is not the next profitable seam.
- Alias active fast check: local `alias_monitors_out` as proof a reply alias is
  live. ping-pong 783ms -> 810ms. The local proof path is the wrong shape.
- Scheduler VM ambient split: held VM-scoped ambient across run(), cleared before
  park. ins flat/slightly-down, cycles up. The visible clears are real but the
  split does not remove them profitably.
- Standalone receive markers (`scheduler-current-pid-send-2026-07-08.md`): the
  reserve opcode PROBED ProcessTable to learn mailbox-empty. Rejected; "markers
  only become worth revisiting if their reserve path can use the current-process
  state directly." (Section 4 is exactly that.)
- The gated process-op JIT (`jit-process-receive-loop-gated-2026-07-08.md`):
  lowered Send/LoopRec/RemoveMessage/Wait with C-ABI shims. ring 771M -> 1.077B
  ins. Every process opcode crossed a shim; the generated body exited through
  process-JIT reconstruction repeatedly; interpreter receive rows were not
  removed. The decision named the two win conditions this design adopts: "make
  the scheduler/current-process slot itself the native process context" and
  "share the same wakeup, timer, signal-drain, and save-pointer state across
  Send, LoopRec, RemoveMessage, Wait, and WaitTimeout."

The through-line: the shared per-op re-derivation is the tax. No local patch
removes it because it is structural. The join removes it.

## 2. The two-representation split (the structural key nobody has named)

The running process is TWO structs, and only one of them is resident:

- `ProcessImpl<P>` (`dreamvm-interp/src/lib.rs:2277`) -- x_regs, y_stack, ip,
  fcalls, call_stack, heap, pid. The EXECUTION half. It lives on the pool `Task`
  (`task.interp`) and the dispatcher runs against `&mut self.process` DIRECTLY --
  no lookup, no borrow dance. This half is already a resident context.
- `dreamvm_process::Process` (`dreamvm-process`, in the `ProcessTable`) -- the
  `Inbox`, the `ProcessRareState` monitor/alias tables, `flags`,
  `receive_timer`, seq_trace token. The MAILBOX/SIGNAL/MONITOR half. It lives in
  `LocalPidMap.inner: HashMap<u64, Process>` (`table.rs:1149`), stored BY VALUE.

Because the map stores `Process` by value, a rehash on spawn/exit MOVES every
`Process`. A `&mut Process` (or a raw `*mut`) into it is invalidated by any
insert/remove. That is the whole reason `CurrentProcessSlot` caches only the
`LocalPidKey` and every process opcode re-probes
`ctx.table.get_by_local_key(key)`:

- `op_loop_rec` (`lib.rs:22082`): `drain_signals` (a keyed probe +
  `ingest_current`) THEN `with_current_process_ref(...peek_current...)` (a second
  keyed probe).
- `op_loop_rec_end`, `op_remove_message`, `op_wait`, `op_wait_timeout`,
  `op_timeout`: each re-probes via `with_current_process` / `current_process_mut_or`.
- `op_send` (`lib.rs:21861`): mutates the TARGET (`ctx.table.get_mut`,
  `try_deliver_local_pid_user_fast`) -- a different entry.
- `drain_signals` (`lib.rs:25264`): re-probes `current_process_mut_or` per
  drained signal.

`ProcessTable::get_mut` alone is 0.74% of the hop; the inlined
`with_current_process` probes add more that does not surface as its own symbol.
Small per call, but it is the SHARED tax the graveyard kept leaving in place. The
join makes the mailbox/monitor half resident the way the execution half already
is.

## 3. Mailbox structure end-state: keep the VecDeque; reject the intrusive rewrite

The brief asks what replaces the VecDeque to give O(1) unlink-on-match. Answer,
with evidence: nothing. The `VecDeque<InboxEntry>` IS the end-state. Here is why
the intrusive-list rewrite is a mirage on every row we actually run, documented
so no future lane re-litigates it.

### What OTP does

`erl_proc_sig_queue.h` threads the message queue as an intrusive singly-linked
list of `ErtsMessage` with a `**save` pointer (a pointer to the previous node's
`next` field). `erts_msgq_unlink_msg_set_save_first` (line 1800) splices the
matched node out in O(1) and resets save to the head. Selective receive walks
from `save`; a miss advances `save = &msg->next`. OTP can afford this because its
messages are already individually heap-allocated `ErtsMessage` structs -- there
is no contiguity to lose.

### Why O(1) unlink is NOT a hop lever here

- The gen_server / ping-pong / ring mailbox holds ~1 message at the receive.
  `VecDeque::remove(i)` shifts `min(i, len-i)` elements, so removing the matched
  head-ish message shifts ~0. `op_remove_message` profiles at 0.62% -- the O(n) is
  not paid on these rows.
- The only case where DREAM is genuinely O(n) and OTP is O(1) is a MATCH IN THE
  MIDDLE OF A LARGE MAILBOX (removing near either end is cheap; `VecDeque::remove`
  shifts the shorter side). The classic large-mailbox anti-pattern
  (scan-from-head, match near the tail) is already handled by `save_ptr`, and the
  tail removal shifts ~0. No real workload has surfaced the middle-of-large-mailbox
  pattern.
- An index-linked slab (`Vec<Node { entry, next: u32 }>` + free list) gives O(1)
  unlink in SAFE Rust with no `unsafe`, but it is pointer-chasing where the
  VecDeque is contiguous. For the 1-2 message mailbox that is EVERY throughput
  row, the slab is strictly worse (cache miss per hop + free-list bookkeeping vs
  a contiguous scan of two elements). It regresses the common case to fix a case
  no benchmark hits. This is exactly the receive-candidate-ownership failure mode
  (ownership machinery costs more than it saves), one abstraction level up.

### Decision

The arrival-ordered `VecDeque<InboxEntry>` is the mailbox end-state: it already
carries FIFO + save-pointer selective receive + cross-scheduler ingest +
off_heap-fragment residency (`roots_mut` skips off-heap entries) + the priority
prefix + the O(1) signal_floor. The index-linked-slab / intrusive-list rewrite is
REJECTED (cache regression on every measured row; the O(n) it removes is a narrow
middle-of-large-mailbox case no workload hits). If a real consumer ever surfaces
that pattern (the "no surprises" trigger), the surgical fix is a save-pointer-
anchored unlink for that one shape, NOT a wholesale structure change. Recorded as
a rejected probe.

The one mailbox property still worth adding is the RECEIVE MARKER (section 4) --
which is a save-pointer FLOOR that persists across the monitor->send->receive
sequence, not a change to the container.

## 4. Receive markers, on top of the resident context

### The gap

OTP's `gen:call` (`lib/stdlib/src/gen.erl:252`) does
`Mref = erlang:monitor(process, Process, [{alias,demonitor}])`, sends the tagged
request, then `receive {[alias|Mref], Reply} -> ...`. The compiler recognises the
ref minted just before the receive and emits a RECEIVE MARKER
(`erts_msgq_recv_marker_create_insert_set_save`, `erl_proc_sig_queue.h:1884`): the
reply-scan starts AT THE MARKER (the tail position at monitor time), so it never
re-walks whatever backlog the caller's mailbox already held. gen_server:call is
O(1) in the caller's mailbox depth.

DREAM's `save_ptr` resets to 0 on every fresh receive entry (`try_receive` and
`consume_current_message` set `save_ptr = 0`; `op_timeout` calls `reset_save`).
So a caller with a deep mailbox re-scans from the head on each reply. For the
CLEAN row (empty caller mailbox) this is identical to OTP. For a BUSY caller
(anything doing real work between calls) it is a genuine O(mailbox) DREAM-vs-OTP
divergence -- a "no surprises" parity item AND a real perf cliff, though NOT a
lever on the clean throughput row.

### Why the standalone attempt lost, and why the join fixes it

The rejected marker (`scheduler-current-pid-send-2026-07-08.md`) had the reserve
opcode probe the ProcessTable to learn the mailbox-empty position. That probe is
the per-op re-derivation tax. On the resident context the running `Process` is
already in hand, so `recv_mark` is a slot-local read of `inbox.entries.len()`
(the current tail) recorded on the context, and `recv_set` at the receive sets
`save_ptr` to that floor. No probe.

### Design

Add a `recv_marker: Option<RecvMarker>` to the resident context, where
`RecvMarker { ref_id: Ref, floor: usize }`. The `recv_mark` bytecode (emitted by
the loader when it sees the OTP marker opcodes, or synthesised for the monitor->
receive idiom) records `floor = inbox.message tail at mark time` bound to the
minted ref. The matching `recv_set` before the reply-receive sets the scan floor
to `floor` instead of 0. The marker is cleared on match, on the ref going out of
scope, and on process exit. This is additive: with no marker, the scan starts at
0 exactly as today, so pure-BEAM code without the marker opcodes is unchanged. It
is correctness-gated by the priority-prefix and signal-floor invariants the Inbox
already maintains (a priority insert or in-place signal conversion below the
floor pulls the floor back, the same `FS_SET_SAVE_INFO_FIRST` correction
`push_priority_message` and `convert_signal_in_place` already apply to `save_ptr`).

Honest sizing: neutral on the clean gen_server row (empty mailbox), real on busy
callers and on the "no surprises" bar. Sequence it AFTER the resident context
exists (it needs the slot-local read); do not attempt standalone again.

## 5. The join: the resident process-op context

### Shape

Upgrade `CurrentProcessSlot` from `{ pid, key }` to a resident handle to the
mailbox/monitor half of the running process, so the five process opcodes and
`drain_signals` reach it directly -- the way the dispatcher already reaches the
execution half (`ProcessImpl`) directly. The context carries, for the running
process's slot:

- the mailbox cursor: already ON the `Inbox` (`save_ptr`), reached without a probe;
- the receive marker (section 4);
- the monitor/alias table handle (`ProcessRareState`), reached without a probe;
- the `receive_timer` handle (arm/cancel without a probe);
- the pending-wake hint (the `Wake`/`FastSend` classification already exists);
  this is the wake bit the v0.8 native-process tier also rides -- see reservation
  R1 in section 11;
- the fcalls bridge (the interpreter charges reductions on `ProcessImpl.fcalls`;
  `loop_rec_end` charges 1/scanned-message -- the resident context keeps that on
  the execution half, unchanged).

### The stability problem and its two resolutions

A resident `&mut Process` cannot be held across a `HashMap<u64, Process>` rehash.
Two clean transfers of OTP's stable `c_p`, in increasing cost/reward:

- Box the value: `LocalPidMap.inner: HashMap<u64, Box<Process>>`. A rehash then
  moves 8-byte pointers, not whole `Process` values -- a general win (spawn/exit
  rehash gets cheaper, and `Process` is large: `Inbox` + `ProcessRareState` +
  flags). This is a prerequisite for BOTH options below and is worth doing on its
  own merits. It is behavior-neutral.

- 5a. Checkout / check-in (SAFE, default-buildable). At slot entry, `remove` the
  running process's `Box<Process>` from the table into the slot; run all five ops
  and `drain_signals` against the OWNED `&mut Process` (zero probes, and no
  borrow conflict with `&mut table` because the running process is no longer IN
  the table); `insert` it back at every slot-exit boundary (park, migrate, trap,
  trace-suspend, exit, GC-that-needs-the-table). Cost: one `remove` + one
  `insert` (two hash ops) per slot, replacing ~6-12 per-op probes -- a net probe
  reduction, and with the Box the moved payload is 8 bytes.

  Checkout hazards and their handling (this is the part a less-capable executor
  MUST get exactly right):
  - Self-send (`Pid ! Msg` where the target is the running process). With the
    process checked out, the target lookup misses the table. Handle it: `op_send`
    and the send BIFs compare the target key to the resident key FIRST and route a
    self-send to the owned `Inbox` directly (OTP special-cases self-send too).
  - Exit/DOWN signal to the running process caused BY the running process this
    slot (it does `exit(Linked, kill)` and the kill walks back over the link, or
    it kills a monitored process). `exit_process` and the monitor-DOWN path must
    check "is this target the resident checked-out process?" and route the signal
    to the owned `Inbox` (or a small pending buffer folded at reinsert) instead
    of `table.get_mut(target)`. This is the one genuinely new invariant; it is
    bounded (only the running process can trigger a death this slot on this
    scheduler -- single-threaded per scheduler) and it has a direct OTP analogue
    (a signal to `c_p` is applied to `c_p`, always reachable).
  - Cross-scheduler sends/signals: UNAFFECTED. They stage into the
    `Arc<InboxProducer>` published in the `InboxDirectory` at spawn
    (`inbox_directory.rs`), which is independent of the table entry. A sibling
    stages while the process is checked out; `drain_signals`/`ingest` folds the
    staged buffer at the next receive boundary -- the same ADR-0022 seam,
    unchanged. At N=1 the directory is empty and there are no cross-scheduler
    producers, so checkout is the only path and self-send is the only special case.
  - Cross-process introspection of the running process by a request served this
    slot (process_info of self via a served request, purge live-frame scans): the
    server paths already run in the target's own slot or defer; route them to the
    owned context or the deferred queue.

- 5b. Stable pointer (UNSAFE, ADR-0009 feature-gated). With the Box, the heap
  allocation is stable across rehash, so the slot can cache a `*mut Process` valid
  for the whole slot, invalidated only by the running process's own removal (which
  ends the slot). The table stays authoritative (no checkout, no self-send/exit
  special cases -- `table.get_mut(target)` still works for every target including
  self, because the process is still in the map). This is the truest `c_p`
  transfer. The only `unsafe` is the raw deref; it goes behind a per-crate feature
  gate with criterion evidence per ADR 0009. On its own the per-op probe is ~1-2%,
  so 5b does NOT clear the ADR-0009 >=20% bar alone -- it is only justified as
  part of the JIT increment where the aggregate (resident context + native
  receive loop) clears it. Default builds use 5a.

Recommendation: Box unconditionally (behavior-neutral, general win). Ship the
resident context via 5a (safe checkout) as the default substrate. Reserve 5b as
the `unsafe-jit`-gated fast path the process-op JIT consumes, benchmarked as an
aggregate.

### Materialization / write-back matrix

The context is materialized at slot entry (checkout) and written back at each
boundary. The invariant: every boundary that can be observed by another entity
(or that can move the table) must see the process reinserted with a consistent
Inbox/save_ptr/marker/timer:

| boundary                    | write-back action                                   |
| --------------------------- | --------------------------------------------------- |
| `Wait` / `WaitTimeout` park | reinsert; save_ptr/marker/timer persisted on Inbox  |
| migration to sibling sched  | reinsert on destination table; re-arm receive_timer |
| trap (`TrapWaiting`)        | reinsert; context invalid until `resume_completed_traps` |
| trace/introspect suspend    | reinsert; caches re-synced on next normal slot      |
| normal exit / signal exit   | do NOT reinsert; drain Inbox roots, run exit_process |
| GC needing table            | GC runs on the resident `&mut`; no reinsert needed  |
| burst-cap forced normal slot| reinsert; next slot re-checks out (fresh probe)     |

### The ADR-0022 seam under a checked-out context

The cross-scheduler ingest-before-push discipline is preserved by construction:
producers stage into the `InboxProducer` (Arc, directory-addressed), never into
the table `Process`. `drain_signals` calls `ingest_current` at every receive
boundary and reduction-boundary drain, folding staged arrivals in true arrival
order BEFORE the scan observes messages or signals. A checked-out context runs
that SAME ingest at the SAME hook (now against the owned Inbox instead of a
probed one). No new race: the sole consumer is still the owning scheduler, the
sole ordered queue is still the Inbox, and the loom-proven single-lock take_staged
shape (`dreamvm_resources::decoupled_inbox`) is unchanged.

## 6. The $gen_call round-trip: instruction budget

One `gen_server:call` hop = client sends `{'$gen_call', {Self, [alias|Mref]},
Req}`, server receives it, replies `{Mref, Reply}`, client receives the reply.
Per leg: monitor(alias)+send+receive on the client, receive+reply(send) on the
server, demonitor(flush) on the client.

OTP hop, ~10,123 instructions, is roughly:

| OTP work                                             | approx share |
| ---------------------------------------------------- | -----------: |
| dispatch + reduction accounting (both processes)     | ~35%         |
| build/copy the request + reply terms                 | ~20%         |
| monitor mint (fresh Mref) + install both directions  | ~12%         |
| send x2 (queue-link + schedule the receiver)         | ~12%         |
| receive x2 (marker set_save + O(1) match + unlink)   | ~8%          |
| demonitor + flush + alias deactivate                 | ~8%          |
| receive-after timer arm + cancel                     | ~5%          |

DREAM hop, ~90,000 instructions, is the section-1 rollup. What the JOIN
end-state removes, category by category:

| DREAM category           | ~ins/hop | join end-state effect                          |
| ------------------------ | -------: | ---------------------------------------------- |
| dispatch core (18.7%)    | ~16,800  | UNCHANGED by the join (Gate-2 JIT owns it)     |
| term clone/drop (18.3%)  | ~16,500  | UNCHANGED by the join (#59 owns it)            |
| continuation seam (4.3%) |  ~3,900  | REMOVED by the JIT receive loop the join enables (resident hops, no unwind) |
| monitor/alias (4.5%)     |  ~4,050  | ~1/3 removed (self+target disjoint, one fewer probe); the rest is OTP-necessary |
| timer wheel (3.8%)       |  ~3,400  | UNCHANGED (matches OTP; arms the same 5s timer)|
| ref hashing (3.5%)       |  ~3,150  | UNCHANGED (neutral-proven)                     |
| call/BIF resolution (3.1%)|  ~2,800 | shared with dispatch program                   |
| tag decode (2.8%)        |  ~2,500  | type-spec Step 2                               |
| per-op re-probe (in the tail) | ~1,500 | REMOVED (resident context)                  |

Join-alone ceiling: it reclaims the continuation seam (~3,900) + the per-op
re-probe (~1,500) + ~1/3 of monitor/alias (~1,350) ~= 6,750 ins/hop, i.e. 90,000
-> ~83,000, or 8.89x -> ~8.2x. That is the honest ceiling of the machinery join
by itself. The row only approaches OTP's 10K WITH the term-model program (#59,
~16,500) and the dispatch JIT (~16,800) landing on the same hop. State this
plainly in the perf status: the process-op context join is the machinery leg of a
THREE-legged reduction (machinery + term-model + dispatch), not a standalone
gen_server fix. Its unique contribution is the continuation seam, which ONLY the
resident-context-plus-JIT combination can remove -- neither the term-model program
nor the dispatch JIT touches the per-hop scheduler re-entry.

## 7. Monitor / alias lifecycle: no pooling

The brief asks whether the per-call alias monitor create/teardown can be pooled
per caller-callee pair. Answer: no, and OTP does not either. `gen:call`
(`gen.erl:252`) mints a FRESH `erlang:monitor(process, P, [{alias,demonitor}])`
on every call and `demonitor(Mref, [flush])` on every reply. There is no per-pair
alias reuse in OTP; the ref's uniqueness is load-bearing (it is the reply alias,
the monitor id, and -- via the marker -- the receive floor). Pooling would be a
DREAM-only divergence with real correctness hazards: a reused alias could match a
stale reply or a late DOWN, and the ref would no longer be unique per outstanding
request. REJECTED (BEAM-compat is non-negotiable; the extension would not be
additive).

The join's contribution to this category is modest and structural, not a
pooling trick: with the running process checked out (5a) or stable-pointed (5b),
the monitor install touches SELF (the owned/pointed context) and TARGET (the
table) as two disjoint accesses with no `get_disjoint_mut` dance and one fewer
keyed probe. `demonitor` on reply is the mirror. The mint itself (a fresh Ref)
and the two-directional install (`monitors_out` on the caller, `monitors_in` on
the target) are genuinely-needed OTP work and stay. The alias RESOLUTION point
(where a reply's alias ref maps to its owner, `AliasRegistry::owner_of`) is the
seam the v0.8 interop widens -- see reservation R2 in section 11; design it as
one match arm on the widened value type, not a second routing pass.

## 8. Sequencing: pre-JIT vs with-JIT

The join splits cleanly into a behavior-neutral substrate (pure interpreter +
scheduler, buildable and shippable on its own like `CurrentProcessSlot` was) and
a perf increment (the process-op JIT that consumes it). Order:

- Increment A (substrate, behavior-neutral, no `unsafe`): Box the Process in
  `LocalPidMap`. Gate: full workspace + acceptance green; criterion mailbox/ring/
  gen_server within noise (Box moves 8 bytes on rehash -- expect neutral-to-better
  on spawn-heavy rows). This is a self-contained landable chunk.

- Increment B (substrate, behavior-neutral): the resident context via 5a
  checkout. Upgrade `CurrentProcessSlot` to carry the owned `Box<Process>` for the
  slot; route the five ops + `drain_signals` through it; implement the self-send
  and exit-to-resident routing; reinsert at every write-back boundary. Gate: this
  is the highest-risk chunk (it touches the hottest paths and the exit/signal
  routing); it needs the full signal-ordering fixture set, the loom harnesses, and
  the differential list in section 9, PLUS a criterion A/B proving neutral-or-
  better (the substrate must not regress before the JIT pays it back). If B alone
  regresses, keep it gated and land it only WITH increment D.

- Increment C (receive marker, section 4): add the marker on the resident context;
  wire the loader marker opcodes. Gate: busy-caller differential + neutral on the
  clean row.

- Increment D (the payoff, `unsafe-jit`-gated): the process-op JIT receive loop
  consumes the resident context (5b stable pointer inside the gate), running
  Send/LoopRec/RemoveMessage/Wait/WaitTimeout resident across hops with NO C-ABI
  shim and NO per-hop process-exit reconstruction -- the two failure modes of the
  gated 2026-07-08 attempt. This is where the continuation seam (~4,300) is
  actually removed. Gate: the aggregate must clear ADR-0009's >=20%-on-a-realistic-
  workload bar on ring + gen_server, measured as the whole (resident context +
  native loop), with interleaved wall time AND counters (the gated attempt taught
  that lower instructions can still lose cycles).

### Interlocks

- Term-model (#59) exclusion window: increment B reshapes how the Inbox is
  reached (owned vs probed) but NOT the `Term` representation, and #59 reshapes the
  `Term` build path but NOT the Inbox container. They touch different structs.
  They CAN proceed in parallel PROVIDED neither changes `InboxEntry`'s `Term`
  field ownership. If #59's off-heap/arena work changes message-term residency
  (the `off_heap` marker path in `push_message_with_residency` /
  `convert_signal_in_place_with_residency`), that IS shared surface -- serialize
  those two sub-changes.
- Mailbox structure exclusion window: none needed, because section 3 keeps the
  VecDeque. Had we taken the intrusive-list rewrite, it would have been a
  Term-rep-class flag-day (the GC rootset `roots_mut` walks the container); keeping
  the VecDeque avoids that entirely -- an additional reason the reject is correct.
- The dispatch JIT (Gate-2) and increment D share the JIT crate; sequence D after
  the Gate-2 process-op admission substrate exists (task #71), since D IS the
  process-op leg of that program. D should be planned as a joint increment with
  task #71, not a separate JIT entry point.

## 9. Correctness gates (per increment)

Every increment runs the existing signal-ordering + selective-receive fixtures;
increments B and D add the concurrency and differential coverage.

- Inbox unit invariants (already green, must stay): `messages_consume_in_fifo_order`,
  `selective_receive_skips_non_matching`, `save_ptr_advances_on_miss_and_resets_on_consume`,
  `priority_insert_resets_a_parked_save_pointer`, `save_ptr_survives_signal_drain_between_receives`,
  `save_ptr_tracks_message_across_interleaved_signal_drain`, `signal_count_mirrors_scan_across_every_mutation`
  (all in `inbox.rs` tests).
- Arrival-order production repro: `dreamvm-sched/tests/signal_message_arrival_order.rs`
  (`nonparked_link_exit_before_later_message`) stays green; the parked counterpart
  in `signal_drain.rs` stays green.
- Loom (ADR 0014 DoD), for increments B and D: the ADR-0022 ingest-before-push
  model (`dreamvm_resources::decoupled_inbox`) plus a new harness for
  checkout-vs-sibling-stage -- a sibling stages into the directory `InboxProducer`
  while the owner has the process checked out; assert the staged entry is folded
  in arrival order at the next `ingest` and no entry is lost or reordered.
- Differential list (ADR 0008, against pinned OTP 29), for increments B, C, D --
  all as real `.beam` fixtures:
  - ring send/receive token hop (FIFO, wake path).
  - `gen_server:call` reply then `demonitor(flush)` -- alias reply consumed, monitor
    torn down, no stale DOWN left behind.
  - DOWN-before-alias-reply: the monitored server dies AFTER replying but BEFORE
    the caller receives; caller must see the reply, not the DOWN (alias semantics).
  - receive-after timeout shapes: `after 0`, `after N` (armed + cancelled on
    message arrival), `after infinity`, and the re-arm-suppression on a
    non-matching wake (OTP's `F_INSLPQUEUE|F_TIMO` guard, mirrored in
    `op_wait_timeout`).
  - signal conversion before vs after a save-pointer advance: a signal arriving
    into a slot below the save pointer (must pull the pointer back) vs above it.
  - priority ordering (EEP-76): a `[priority]` message inserted ahead of ordinary
    traffic with a parked selective receive (the `priority_insert_resets_a_parked_save_pointer`
    shape, end-to-end).
  - seq_trace propagation across the hop: the token installed/preserved/reset
    through the resident-context send path (the `MsgToken` three-state).
  - busy-caller receive marker (increment C): a caller with a deep pre-existing
    mailbox does `gen_server:call`; assert the reply-scan does not re-walk the
    backlog (observable via reduction count / a large-mailbox timing differential).
  - self-send under checkout (increment B): `Self ! Msg` inside a slot lands in the
    owner's own mailbox in order (the checkout self-send special case).
  - exit-to-resident under checkout (increment B): the running process kills a
    linked/monitored peer whose exit signal walks back to it this slot; assert the
    signal is delivered/observed correctly (the one genuinely-new invariant).

## 10. Breakthrough-watch

I looked for a cheap safe increment nobody has tried that is NOT in the graveyard.
Two candidates, adjudicated:

- The receive marker on the resident context (section 4) is the closest thing to a
  standalone win, and it is genuinely new in its resident form. But it is honest to
  say it is PARITY-first: neutral on the clean gen_server row (empty caller
  mailbox), real only for busy callers. It cannot ship standalone -- it needs the
  resident context (increment B) to avoid the probe that sank the 2026-07-08
  attempt. So it is increment C, not a shortcut around the join.
- The "far-future gen_server timer disqualifies fast-resume" idea is ALREADY DONE
  (R2c, `fast_resume_world_quiet` uses `has_due_timer()`). Verified against source
  before proposing it. Not a lever. Recorded so it is not re-chased.

No graveyard-free >=2% machinery lever exists on this row. That is the finding.
The machinery's end-state is the join, and the join's payoff is the JIT it
unblocks plus the continuation seam only it can remove -- landing alongside the
term-model and dispatch programs, not instead of them.

## 11. v0.8 interop reservations (do not re-derive)

The v0.8 Rust<->BEAM interop tier (the ergonomic layer over v0.7's native-call
boundary) reuses this machinery. Four seams must be SHAPED for it now, so the
interop lands as one arm / one consumer on top rather than re-deriving the
process row. The authoritative AwaitMailbox spec lives in the native-boundary
design lane (task #74); this design's job is only to leave the seams the right
shape. None of these adds v0.8 work to a v0.7 increment -- they are constraints
on HOW the increments below are shaped.

- R1. AwaitMailbox is a first-class wake consumer (constrains increment B's wake
  design, section 5). `NativeOutcome::AwaitMailbox(AwaitReserved)` is reserved,
  uninhabited today (`dreamvm-error/src/lib.rs:585`); the wake plumbing
  (`Process::wake_eligible()` + the `trap_wants_mailbox` bit) already shipped in
  NIF-1 checkpoint 1. A trap-parked native process (the `TrapWaiting` state,
  section 5's write-back matrix) that is awaiting a mailbox arrival MUST be a wake
  target with the SAME classified-hint precision as an interpreter `Waiting`
  process: the `Wake`/`FastSend` preflip machinery flips it and carries its
  priority identically. Plain and selective native receive wake through the SAME
  `trap_wants_mailbox` bit; they differ ONLY at poll time -- a plain receive takes
  the head, a selective receive runs a save_ptr-preserving `take_matching` scan
  over new arrivals (the native twin of `try_receive`, reusing the resident
  context's Inbox + save pointer, section 5). The receive-timeout path gains an
  `AwaitTimeout` wheel kind alongside the existing `ReceiveTimeout`. Consequence
  for this design: the resident context (section 5) must expose the Inbox and its
  save pointer to a NATIVE poller the same way it exposes them to the interpreter
  ops -- do not bake "the consumer is the interpreter" into the checkout API; the
  native selective-receive poll is a second consumer of the same `try_receive` /
  save-pointer surface. The wake-classification hint (section 5, the `Wake`/
  `FastSend` field) is the shared bit; note it there.

- R2. The alias registry reserves a widened target (constrains section 7). Today
  `AliasRegistry.alias_to_owner: HashMap<ErlRef, ErlPid>`
  (`dreamvm-process/src/alias_registry.rs:56`) maps an alias ref to a bare owner
  pid. The interop widens the VALUE to `AliasTarget::{ Pid(ErlPid),
  Channel(CompletionSender) }` so an external Rust caller's reply routes to a
  completion channel instead of a process mailbox. Design the single
  scheduler-thread resolution point (where `op_send` / the reply-delivery path
  resolves an alias ref to its destination) so that becomes ONE extra match arm
  on the widened value type, NOT a second routing pass layered over pid routing:
  the reply term is copied off-heap (a `CompletionSender` receives an owned term
  that has crossed the VM boundary), and a late reply arriving after the caller's
  timeout drops silently (the channel is already closed -- the mirror of an alias
  reply to a dead pid). Consequence for this design: the monitor/alias rework
  (section 7) must keep alias resolution a SINGLE point with a single owner value
  it matches on, so the widening is additive. It must not fan alias resolution
  across the five ops.

- R3. The interop eval helper is a per-call process spawn (a served consumer).
  The interop's `eval`-style helper spawns a fresh process per call, so the
  spawn + mailbox-setup + switch-to-receiver hop cost this design governs SETS THE
  FLOOR for every interop eval round-trip. It is a served consumer of the exact
  hop the section-6 budget measures: any reduction in the spawn/receive envelope
  (the resident-context join, the continuation seam removal) lowers the interop
  eval floor for free. No new work here -- just recorded so the interop does not
  independently re-optimize a spawn+receive path this program already owns.

- R4. Two distinct copies -- do not conflate them in the budget (constrains
  section 6). This program eliminates the IN-VM mailbox-append clone (the
  `Term::clone` into the receiver's Inbox, part of section 1's ~18.3% term
  clone/drop, owned by #59). The interop SEPARATELY pays a C4 copy-OUT (an
  `OwnedTerm` off-heap detach) when a term crosses OUT to a Rust caller. These are
  TWO DIFFERENT copies at two different boundaries: the section-6 instruction
  budget accounts ONLY the in-VM copy; the interop copy-out is a separate line the
  interop tier owns and must not be folded into this row's term-model share. A
  future lane reading the budget must not "double-count" or "reclaim" the
  copy-out here -- it is not on this hop.

## Delegation notes (for the executor of each increment)

- Increment A (Box the Process) is mechanical and self-contained; a
  sonnet-class lane can do it with the struct-size guards updated. It is
  behavior-neutral; the gate is "full workspace green + benches within noise."
- Increment B (resident checkout) is the hard one and must NOT be handed to a
  less-capable agent as "just cache the process." The self-send routing, the
  exit-to-resident invariant, and the write-back matrix (section 5) are load-
  bearing; getting the exit routing wrong is a dropped-signal / UAF-class bug. It
  wants the full signal-ordering + loom + differential gate and a fresh-eyes
  review of the exit/signal routing specifically.
- Increment D is the process-op leg of task #71 (Gate-2). Do NOT plan it as a
  separate JIT entry point; fold it into #71's staged path, and measure the
  aggregate (context + native loop) against the ADR-0009 bar.
- Do not re-open section 3 (the VecDeque decision) without a real workload that
  exhibits repeated middle-of-large-mailbox matches; the cache regression on every
  throughput row is the standing counter-argument.
