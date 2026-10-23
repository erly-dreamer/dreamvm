# S3: bounded effects commit in place

Status: design for [ADR 0061](../decisions/0061-commit-bounded-effects-in-place.md)
(Accepted in part). Date: 2026-10-18. Builds on the
[S1 design](s1-run-lease-custody-proof.md) ([ADR 0059](../decisions/0059-run-lease-custody-proof.md))
and the [S2 design](s2-slot-scoped-storage-access.md)
([ADR 0060](../decisions/0060-slot-scoped-storage-access.md)).

Eligible peer/self sends, alias replies and local monitor/demonitor effects
already have production dispatcher consumers. The remaining work is the full
transaction, payload and workspace envelope described by the
[performance plan](../plans/otp-performance-gap-closure.md). Historical source
locations and measurements below describe the pre-cut baseline; current law
tests in `dreamvm-sched/tests/inline_effect_laws.rs` retain the accepted bounds.

## Outcome

A same-owner send, a self-send, a same-owner alias send, and the monitor and
demonitor of a same-owner process commit inside the dispatcher. They do not
return a `Requested` stop, do not re-enter through the scheduler's settlement
iteration, and do not leave a signal for a later drain slot when the receiver
has nothing pending. A gen_server call then takes two slots, as on OTP.

Local message delivery copies once, from the sender heap into the receiver
heap, for every family the basket sends (tuples, lists, immediates, pids and
refs). A self-send with an on-heap queue copies nothing, as on OTP. The scratch
that each effect allocates today comes from a per-scheduler workspace that is
filled once and reused.

The VM allocation-origin index is replaced by placement for the jemalloc
backend: every VM origin allocates from its own jemalloc arena, a chunk map
filled by that arena's extent hook names the origin of any pointer, and
`dealloc`'s `Layout` gives the exact size. No lock, hash table or reference
count is touched per allocation. Any other backend keeps exact accounting
through a slim index, so `erlang:memory` stays exact for every embedder that
installs the provider.

Three by-value holders that every slot, effect or spawn moves today stop
moving: the 728-byte `InterpError`, the 6,784-byte `PendingResidentSend`, and
the 38,560-byte `Task`.

Hard targets (counter laws, exact):

| per op | baseline | tip | S3 target |
| --- | ---: | ---: | ---: |
| slots per gen_server call | 2.0 (OTP 2.0) | 4.2 | 2.0 |
| context switches per gen_server call | 2.0 (OTP) | 4.1 | 2.0 |
| `Requested` settlements per gen_server call (client + server) | 0 | 4 | 0 |
| Fragment detaches per same-owner send | 0 | 1 when the message holds a pid or ref | 0 |
| mallocs per gen_server call | 49.9 | 83.4 | at most 52 |
| mallocs per ring hop | 2.2 | 4.8 | at most 2.5 |
| mallocs per self-send round | 5 | 58 | at most 5 |
| allocation-origin locks per alloc/free pair | 0 | 2 | 0 |
| `size_of::<InterpError>()` | n/a | 728 | at most 64 |
| `size_of::<Task<LatencyPolicy>>()` | n/a | 38,560 | at most 10,240 |

## 1. Historical baseline (October 18)

### 1.1 The fitting envelope and its exits

The dispatcher completes a send inline only through
`Dispatcher::finish_or_request_selected_send`
(`crates/dreamvm-interp/src/lib.rs:19903`). It exits with
`InterpError::SelectedSendRequested` for:

- every site except the `send` opcode and non-tail `erlang:send/3`, and any
  holder with trace routes, a detach, or a prepared badarg (`:19911-19925`);
- every target that is not a pid: aliases, registered names, ports (`:19929`);
- every miss from the scheduler's fitting callback (`:19950`).

The scheduler callback, `try_dispatcher_owner_local_send`
(`crates/dreamvm-sched/src/process_kernel/send.rs:396`), misses for:

- a self-send or a retained containment (`:409`);
- a sender with a seq_trace token or a pending action (`:420`);
- a pending self-signal drain (`:423`);
- a cross-owner target (`:427-432`);
- a graph the direct copier declines (`:450`, through `CopyDeclined`).

The direct copier declines every message that holds a pid or a ref: the
message purpose admits only cons and tuple nodes
(`crates/dreamvm-term/src/execution_word/region_set/storage/direct_copy.rs:544-555`).
The gen_server request `{'$gen_call', {Pid, [alias | Mref]}, Req}` and the
reply `{[alias | Mref], Reply}` both hold a ref, so neither fits.

A process BIF with an effect always exits, as
`InterpError::ProcessBifSettlementReady`
(`crates/dreamvm-interp/src/lib.rs:17898`, `:17919`, `:18121`). Monitor and
demonitor are effects (`crates/dreamvm-process/src/process_bif.rs:860-871`).

### 1.2 What an exit costs

`Requested` and `SettlementReady` stops are handled in the slot loop
(`crates/dreamvm-sched/src/run_loop/mod.rs:8616`, `:9041`). The scheduler
settles the effect and `continue`s, which rebuilds the whole dispatcher
iteration: wake buffers, the module dispatch snapshot, the lexical workspace
loan, a fresh `ProcessTermContext`, `ResidentOps` binding and `ProcessBifCtx`
(`run_loop/mod.rs:7440-7530`). The general send path detaches the message into
a Fragment and imports it into the receiver: two copies. A same-owner alias
send publishes an alias signal (`crates/dreamvm-sched/src/process_kernel.rs:2201-2287`)
whose conversion into a message is an Action the receiver's next drain runs
(`crates/dreamvm-sched/src/process_kernel/kernel/signals.rs:1718-1790`). That
drain is the extra slot.

Measured (2026-10-18 attribution, instructions:u per op, tip vs baseline):
the alias reply alone costs +145k against +6k, a self-send round 140.1k
against 10.2k, and the monitor/demonitor settlement 53k per call. 41 percent of
the gen_server gap (220.5k per call) runs under settlement frames.

### 1.3 Per-effect scratch

Even the fitting send allocates and builds per effect:

| Holder | Where | Size or count |
| --- | --- | --- |
| Postpublication containment: pending-index reservation and terminal record | `prepare_send_postpublication_containment`, `send.rs:352-389` | one per send |
| Terminal cleanup owner, boxed through `OriginAllocator` | `PreparedResidentTerminalCleanupOwner::try_new`, `process_kernel/owner_exit.rs:119-130` | 9,968 bytes built from `empty()` and moved into a fresh box, per send |
| Graph-copy plan: traversal index, values, nodes, placements, starts, outputs, work list | `with_prepared_resident_copy`, `direct_copy.rs:446-620`; `flatten_message_graph`, `:171-267` | 7 to 10 allocations, plus one boxed field array per tuple (`:243`) and one reseal per array (`finish_message_array`, `:146-166`) |
| Same-owner arrival storage | `PreparedOwnerLocalArrivalStorage::try_new`, `send.rs:519` | one per staged arrival |
| Route roots | `Vec::try_reserve_exact(2)`, `process_kernel/send.rs:168-171` | one per settled send |

Sizes from DWARF on the integ tip's debug test binary (gdb `sizeof`).

### 1.4 By-value holders

| Type | Size | Moved where |
| --- | ---: | --- |
| `InterpError` / `DispatchStop` | 728 (debug build; 712 reported for release) | every `Requested`, `SettlementReady` and `Yielded` stop, through each `?` frame. The size is `ResidentProcessBifCompletion` inline in `ProcessBifSettlementReady` (`crates/dreamvm-interp/src/error.rs:601`) |
| `PendingResidentSend` | 6,784 | by value into and out of every settlement helper (`process_kernel/active_scope/send.rs:340-460`, each `fn(.., pending) -> Result<PendingResidentSend, _>`) |
| `Task<LatencyPolicy>` | 38,560 | by value into `PendingBeamIntentClaim::commit` (`crates/dreamvm-sched/src/resident_store.rs:8787`) before boxing; about 89k instructions of memcpy per spawn |
| `ProcessImpl` (inside `Task`) | 36,360 | 33,616 of it is 11 inline `Option` holders, one per settlement kind (`resident_code_mutation_retirement` 6,216; `selected_send` 3,200; `resident_nif_init` 3,080; `resident_rustler_call` 2,984; ...) |
| `PreparedResidentTerminalCleanup` | 9,968 | built per effect (section 1.3); `nif_init_retirement` alone is 6,216 |

### 1.5 The allocation-origin index

`dreamvm_alloc::Allocator` (`crates/dreamvm-alloc/src/provider.rs:57-127`) does,
per tracked allocation: an `Arc` clone of the scope's account
(`scope.rs:311-321`), a striped atomic charge, a 128-bit multiply hash, a
shard `Mutex` lock, a hashbrown reserve and insert (`index.rs:66-91`). Per
free, tracked or not: hash, lock, probe and remove (`index.rs:157-163`), the
striped release, and the `Arc` drop. Every untracked host free also takes a
shard lock to learn that it is untracked.

## 2. The design

### 2.1 One law for in-place commits

Let S be the leased sender and R the receiver of an effect `e` (a message, an
alias message, a monitor or a demonitor). R is same-owner: its body lives in
the same store, so S's lease can borrow it (S1 I1, I8).

**Direct application.** When R's queue is quiet, `e` is applied to R now,
exactly as R's own drain would apply it next. "Quiet" is the predicate the
fitting send already uses (`send.rs:642-651`, `process.rs:5303`, `:10485`):

- R has no pending signal (`Process::has_pending_signals`);
- R has no claimed arrival (`with_empty_owner_local_arrival_frontier`);
- R is `Waiting` or `Runnable`, not a fiber, not `trap_wants_mailbox`, and has
  no receive-trace holder in flight.

**Wake.** Direct application ends with R's existing wake: the owner-local
arrival action the fitting send already commits
(`try_dispatcher_owner_local_send`, `process_kernel/send.rs:396`, through
`prepare_owner_local_message_copy`, `crates/dreamvm-process/src/table.rs:3660`).
For a BEAM receiver it makes R runnable; for a native host it nominates the
host's owner service. Skipping it is a lost wake, observed as a hang, so every
new effect kind is "applied and woken exactly as R's drain would".

**Lane append.** Otherwise `e` is appended to R's owner-local signal lane, as
settlement does today, and R's drain applies it in order.

**Self.** For R = S, the predicate is S's own: no pending signal, no claimed
arrival, no self-signal drain requested (`send.rs:423`).

The predicate is unchanged from the fitting send, so S3 introduces no new
ordering class. It is extended to new effect kinds, not loosened.

### 2.2 Why direct application keeps OTP order

OTP guarantees order per sender-target pair only. The receiver applies signals
in arrival order when it handles its queue.

1. *Earlier effects from S to R.* Any effect S issued earlier is either applied
   or still pending at R. Pending means the predicate is false and `e` is
   appended behind it. Applied means it is already in R's state.
2. *Earlier settled effects.* An effect that missed the envelope is settled
   synchronously before the dispatcher resumes (`run_loop/mod.rs:8616-8660`
   `continue`; `:9041-9055`). It is applied or appended before any later
   inline effect from S runs (E4 below).
3. *Later effects from others.* R cannot run before S's slot ends (one slot per
   scheduler thread). Anything that arrives later is behind `e` on OTP too.
4. *R's own state changes.* Only R mutates its aliases, monitors and mailbox
   cursor (E5). R is not running, so the state `e` is applied against is the
   state R's drain would apply it against.
5. *Cross-owner producers.* Their entries are other sender lanes, staged in
   R's ingress. ADR 0043 gives them no order relative to S. The existing pid
   send already accepts this class.

Self-send: OTP enqueues a self-sent message into the sender's own signal queue
(`erts/emulator/beam/erl_message.c:824-833`, `erts_queue_proc_message` at
`:868`). With S's queue quiet, the message is next in mailbox order either way.

### 2.3 What commits in place

| Effect | Today | Under S3 |
| --- | --- | --- |
| `send` / `erlang:send/3` to a same-owner pid, message with pid or ref | Fragment detach + import via settlement | Direct copy (2.5), direct or lane |
| Same as above, tail `erlang:send/2,3` (`call_ext_only`) | settlement, to consume the return continuation | Inline, then the interpreter's ordinary return; commit C9b |
| Self-send, on-heap queue | settlement, Fragment detach + import | Install the existing word into S's mailbox; zero words copied (OTP `erl_message.c:824-826`) |
| Self-send, `message_queue_data = off_heap` | same | One copy with `Fragment` placement (OTP `:834-861`) |
| Same-owner alias send | settlement, alias signal, receiver drain slot | Quiet R: resolve, apply the alias fold (2.4), deliver; otherwise append the alias signal, as today, but inline |
| `erlang:monitor/2,3` on a same-owner pid, options `alias` and `priority` | `ProcessBifSettlementReady`, `PreparedResidentSignalDelivery` | The same prepare and commit (`active_scope/process_bif.rs:3126-3215`, `:4145-4175`) from the effect callback; quiet R gets its monitor-in entry now |
| `erlang:demonitor/1,2`, options `flush` and `info` | same | Same, inline; `flush` still traps to `erts_internal:flush_monitor_messages/3` (`interp lib.rs:17682-17712`), which is ordinary interpreted code |

Kept on settlement, with a counter, in this series:

- cross-owner targets (staging needs a detached Fragment; ADR 0043 lanes);
- registered-name and port targets;
- messages whose graph holds a literal origin (literal aliasing needs the
  Fragment literal sidecar until S5's literal area) or a family the direct
  copier does not yet support (2.5);
- `monitor/3` with `{tag, T}` (it detaches the tag through the root
  inventory, `process_bif.rs:3133-3160`);
- links and unlinks (they emit `getting_linked` and `getting_unlinked` procs
  trace events at the target);
- any sender with a seq_trace token, send-trace routes or a pending action, or
  a receiver with receive-trace routes being prepared (unchanged gates).

### 2.4 Alias delivery

An alias is live when the VM alias table maps it to R
(`crates/dreamvm-process/src/table.rs:11610-11616`). Only R changes that
mapping: the `alias` monitor option reserves it (`process_bif.rs:3176-3190`),
`unalias` and demonitor remove it, a `reply_demonitor` reply consumes it
(`signals.rs:1784`), and R's exit retires it.

The receiver-side conversion moves out of the drain arm
(`signals.rs:1718-1790`) into one function,
`fold_alias_message(context, receiver, alias, from, priority, message)`. The
drain calls it for a queued alias signal. The inline commit calls it when R is
quiet. It performs, in order: the liveness check, `reply_demonitor`
preparation and commit, the priority-alias test, receive-trace route
preparation, mailbox publication, and `consume_selected_reply_alias`. A dead
alias drops the message, as on OTP. There is one implementation.

### 2.5 Single-copy local delivery

The direct message copier already copies into the receiver's vacant tail with
no Fragment (`direct_copy.rs:425-445`, called from `send.rs:678` and `:532`).
It also already computes OTP's flat size for the placement decision
(`flat_copy_size::count`, `direct_copy.rs:609`), and placement already follows
OTP's strict-fit rule (`storage.rs:2240-2246`; OTP `erl_message.c` heap versus
fragment). Sharing is not preserved, which matches OTP's default build:
`SHCOPY_SEND` is defined only under `SHCOPY` (`erts/emulator/beam/global.h:1046-1049`),
which is off by default.

S3 widens it in two steps:

1. **Identity records.** The message purpose admits `Pid` and `Ref` nodes
   (C7a). Each occurrence materializes its own cold descriptor in R, through
   the descriptor writer the ordinary purpose already uses. Placement keeps
   OTP's flat size, so `process_info(_, [heap_size, total_heap_size])` after a
   receive is unchanged. This covers every basket message.
2. **Payload families.** Floats, bignums, heap and refc binaries, flatmaps and
   hashmaps, and funs follow in C7b, each with its own differential. Until a
   family lands, a message holding it takes today's detached path. That is
   the same authority with a narrower envelope, not a second path.

Literal-origin graphs stay on the detached path (`direct_copy.rs:568-606`). OTP
keeps literals shared across a send; DREAM's Fragment sidecar is what keeps
`erts_debug:same/2` aliasing exact today. S5's literal area removes this case.

### 2.6 The per-scheduler effect workspace

```rust
/// Scratch for bounded effects that commit inside the dispatcher.
///
/// One per scheduler thread. Filled fallibly at slot entry; every effect
/// checks capacity before its first visible mutation and allocates nothing.
pub(crate) struct EffectWorkspace {
    /// The current dispatcher run's postpublication containment.
    containment: Option<PreparedRunningProcessBifContainment>,
    /// A boxed, empty terminal cleanup owner, ready to bind.
    cleanup_spare: Option<PreparedResidentTerminalCleanupOwner>,
    arrival_spare: Option<PreparedOwnerLocalArrivalStorage>,
    copy: dreamvm_term::MessageCopyScratch,
    receive_routes: Vec<SelectedReceiveTraceRoute>,
}
```

- **Owner.** The scheduler's slot driver. It is lent `&mut` to the effect
  callback for one dispatcher run (E1). It replaces `fitting_send_containment`
  (`run_loop/mod.rs:7449`, `:7793`), which already has the right scope.
- **Containment.** Prepared at the first inline effect of a dispatcher run,
  not per effect. Binding is allocation-free: the cleanup owner comes from
  `cleanup_spare` and is still in its `empty()` state; the pending-index
  reservation is capacity-backed (E10); the terminal record is a join of
  scheduler-local tables. It is released when the dispatcher returns to the
  slot loop, because settlement there can change the resident's attachments.
  A caught panic consumes it (`PublishedStop`), and later effects in that
  slot miss, as today (`send.rs:409`, `:451-455`).
- **Copy scratch.** `MessageCopyScratch` (dreamvm-term) owns the plan vectors
  and a single tuple-field arena. The plan becomes a view borrowed from the
  scratch for the lexical copy loan (`RegionSetGraphCopyCommitLoan` never
  escapes, `direct_copy.rs:6-12`), so the per-tuple boxes and the reseal step
  go away. Charged to the VM's system category. Capacity above 64 KiB is
  released at slot end (reversible policy, ADR 0051).
- **Refill.** At slot entry, any spare that a panic consumed is refilled with
  `try_new`. A refused refill leaves the spare empty; every inline effect then
  misses and settlement handles it. Nothing panics or aborts.

This is the "reserve first, commit once" boundary that
`docs/design/runtime-operation-costs.md` already selects, with the
reservation hoisted from the effect to the scheduler.

### 2.7 One effect callback

`FittingOwnerLocalSendCallback` (`crates/dreamvm-process/src/resident_ops/backend.rs:297`)
and its ten-argument closure (`run_loop/mod.rs:7496-7501`) become one trait in
dreamvm-process, implemented by a sched struct holding the workspace, hosts,
fibers and VM registries:

```rust
#[doc(hidden)]
pub trait DispatcherEffects {
    fn send(&mut self, source: &mut ProcessTermScope<'_>, target: EffectTarget<'_>,
            message: ExecutionWord, priority: bool) -> InlineEffect;
    fn monitor(&mut self, request: &SelectedMonitorRequest) -> InlineEffect;
    fn demonitor(&mut self, request: &SelectedDemonitorRequest) -> InlineEffect;
}

#[doc(hidden)]
pub enum EffectTarget<'a> { Pid(&'a Pid), Alias(&'a Ref), Current }

#[doc(hidden)]
pub enum InlineEffect { Miss, Published, PublishedStop }
```

The sched implementation calls the same prepare and commit functions that
settlement calls. The monitor and demonitor arms of
`prepare_selected_process_bif_effect` and its commit
(`active_scope/process_bif.rs:3126-3290`, `:4145-4202`) move onto
`ResidentCallbackContext`, which both callers already hold. Settlement remains
the fallback for a miss: one implementation, two entry points.

In the interpreter, `finish_or_request_selected_send` gains the alias and
self target arms. `dispatch_direct_process_bif_retaining_call` tries the
effect callback for `Monitor` and `Demonitor` effects whose invocation is a
rootless synchronous terminal (the inline stateless terminal installer,
`lib.rs:18135-18170`) before returning `ProcessBifSettlementReady`. The per-call
string compares that classify `demonitor/2` and `process_flag/3`
(`lib.rs:17620-17628`, `:17716-17726`) become an entry kind decided once at
table build, the M8a idiom.

### 2.8 Small holders

- **`InterpError`.** `ProcessBifSettlementReady` carries no completion. The
  completion is stored in a `ProcessImpl::pending_completion` slot inside the
  already boxed Task, and the variant is a token. The remaining large variants
  get the same treatment. A `const` assertion fixes
  `size_of::<InterpError>() <= 64`.
- **`ProcessImpl` holders.** The 11 inline settlement holders are folded into
  one `PendingHolder` enum for those proven mutually exclusive (C3a proves it
  with a debug assertion across the corpus before C3b folds). Target:
  `ProcessImpl` at most 9 KiB, `Task` at most 10 KiB.
- **`PendingResidentSend`.** Lives in the Task's materialization slot, which
  already exists (`task.pending_resident_materialization`); the settlement
  helpers take `&mut`.
- **`Task`.** The spawn path builds `Box<Task>` fallibly where the task is
  created and passes the box to `PendingBeamIntentClaim::commit`.

### 2.9 Allocation origin from placement

Verified against the vendored jemalloc 5.3.0 (`tikv-jemalloc-sys 0.6.1`) and
a feasibility probe (section 7.3).

**What the deep-dive sketch got wrong.**

- There is no cheap public "arena of pointer". `arenas.lookup` takes the
  global `ctl_mtx` (`jemalloc/src/ctl.c:3152`), which is worse than today's
  sharded index.
- `MALLOCX_ARENA(a)` alone does not place the block in arena `a`. A tcache hit
  returns any cached block of the size class, whatever arena filled it
  (`include/jemalloc/internal/tcache_inlines.h:51-52`). The probe misattributed
  2.15M of 3.2M observations this way.
- The flags path is not "a few tens of instructions". Any nonzero flag takes
  `imalloc`'s general path and `sdallocx_default` (`src/jemalloc.c:3400-3425`,
  `:3934-3943`): about 190 instructions per pair more than the fast path.

**What works.**

- `tikv_jemallocator::Jemalloc` cannot express arena or tcache flags: it calls
  `malloc` and `sdallocx(.., 0)` (the fast path) or `mallocx` with alignment
  only. The provider therefore calls `tikv-jemalloc-sys` (`mallocx`, `rallocx`,
  `sdallocx`, `mallctl`, `mallctlbymib`, `extent_hooks_t`) directly.

- One explicit arena per VM origin (VM x category), created with
  `arenas.create` and a per-origin `extent_hooks_t`.
- The hook's `alloc` calls the default hook with the size rounded up to a
  2 MiB multiple and 2 MiB alignment, and records every covered 2 MiB chunk in
  a chunk map (one `AtomicU16` per chunk, 2^27 entries for a 48-bit address
  space, reserved `MAP_NORESERVE`, populated lazily by the kernel). The hook
  refuses a non-null `new_addr`; with retain on, growth always passes `NULL`
  (`src/extent.c:672`) and expansion never calls the hook (`src/extent.c:106-113`).
- `dalloc = NULL` makes jemalloc retain every extent instead of unmapping it
  (`include/jemalloc/internal/ehooks.h:126-132`). A chunk therefore never
  leaves its arena, and the map never needs clearing.
- An explicit arena bypasses the huge-allocation arena
  (`include/jemalloc/internal/arena_inlines_b.h:22-23`).
- Scheduler and dirty-scheduler threads get one explicit tcache per origin
  they allocate in (`tcache.create`; its storage comes from jemalloc's own
  arena 0, `src/tcache.c:754-767`, never through the global allocator). Their
  VM allocations pass `MALLOCX_ARENA | MALLOCX_TCACHE`; their VM frees pass the
  origin's tcache. A tcache then only ever holds its own origin's blocks.
- Every other thread that allocates or frees under a VM scope (admitted Thread
  homes, Tokio workers driving Async homes, embedder threads) passes
  `MALLOCX_ARENA | MALLOCX_TCACHE_NONE`. That is exact, and it bounds the
  explicit-tcache count by the scheduler set rather than by the Thread-home
  pool or the Tokio worker count. The density qualification at the
  Thread-home pool bound measures its cost.
- **Origin recycling.** Dropping a VM's accounting flushes its tcaches and
  retires each origin. A retired origin whose live bytes reach zero returns its
  arena to a free pool, and the next `VmAccounting::new` reuses it with a fresh
  origin id in the chunk map's origin table. Reuse is exact: `dalloc = NULL`
  keeps every chunk in its arena, and no block of the old origin is live, so
  no later free can name it. An origin that still has live blocks (a value
  leaked across threads past VM drop) stays retired until they are freed.
- Origin of a freed pointer: one load, `chunk_map[addr >> 21]`. Size:
  `layout.size()`. Charge and release: the existing striped `Account`, held by
  a static origin table so no reference count moves.

**Limits.**

- `MALLOCX_ARENA_LIMIT` is 4095 (`include/jemalloc/internal/jemalloc_internal_types.h:50`),
  shared with the automatic arenas (4 per CPU plus arena 0: 129 on the
  32-thread development host). Six origins per VM leaves room for about 660
  simultaneously live VMs here, about 510 on a 256-thread host. Recycling
  (above) makes this a bound on live VMs plus retired origins that still hold
  live blocks, not on VMs created over the process lifetime, so long-lived
  embedders that restart VMs and multi-VM test processes do not run out.
  Arenas are reused rather than destroyed: `arena.<i>.destroy` discards extant
  blocks and needs every tcache flushed first. Exhaustion makes
  `VmAccounting::new` return `AccountingError::OriginsExhausted`; that VM
  reports `erlang:memory` as `notsup`.
- Explicit tcaches are limited to 4093 (`jemalloc_internal_types.h:53`). When
  `tcache.create` fails, or `opt.tcache` is off, that thread and origin use
  `MALLOCX_TCACHE_NONE`: exact, slower.
- Explicit tcaches take no part in tcache GC. Each is flushed when its
  scheduler parks and destroyed in a TLS destructor. A free after that
  destructor uses `MALLOCX_TCACHE_NONE`, decided from a destructor-free
  thread-local flag. The flush cadence is reversible policy.
- **Generic backends.** `Allocator<A>` keeps one public type and its
  activation contract (`from_allocator`, `observe_global`), which the crate
  scope documents for embedders. The origin structure is chosen by the backend
  type at compile time: `Allocator<Jemalloc>` uses the arenas above; any other
  `GlobalAlloc` (`System`, mimalloc, an embedder's own) uses an exact sharded
  index in the slim form the probe measured (one address hash, one shard lock,
  no `Arc` clone; +196 instructions per pair). It keeps the shared lock, so it
  is the slower path under contention, but `erlang:memory` stays exact. The
  current index (`index.rs`) is deleted in both cases. An embedder that installs
  no provider reports `notsup`, as today.
- Miri cannot execute jemalloc. Section 7.4 states what Miri covers.

## 3. Invariants

| # | Invariant | Evidence | Holds? |
| --- | --- | --- | --- |
| E1 | One slot runs at a time per scheduler thread, and the workspace is used only under that slot's lease. | `RunLease` holds `&'store mut ResidentStore` and is `!Send` (`resident_store.rs:8693`); the fitting callback is built inside the lease projection (`run_loop/mod.rs:7486-7503`). | Yes |
| E2 | A same-owner receiver is not running and is exclusively borrowed for the commit. | `with_stopped_send_peer_terms` (`resident_store.rs:11899`) through `PeerWithdrawal`, which flips membership to `Leased` (`:12505`, S1 I8). | Yes |
| E3 | The quiet predicate admits direct application only with nothing pending at R. | `send.rs:642-651`; `Process::has_pending_signals` (`process.rs:10485`); `with_empty_owner_local_arrival_frontier` asserts the frontier stays empty through publication (`process.rs:5303-5316`). | Yes |
| E4 | A missed effect is applied or lane-appended before the dispatcher resumes. | Settlement runs in the slot loop before `continue` (`run_loop/mod.rs:8616-8660`, `:9041-9055`). | Yes |
| E5 | Alias liveness and monitor-in state at R change only through R. | Alias reservation at R's own monitor call (`process_bif.rs:3176-3190`); reply consumption in R's fold (`signals.rs:1784`); monitor-in entries applied by R's drain or, under S3, by S under E2/E3. | Yes |
| E6 | Self-send needs no copy for an on-heap queue. | OTP `erl_message.c:824-826`. DREAM's on-heap placement is a fit test on R's young heap (`scope_read.rs:694-716`); for R = S the word is already there. | OTP side yes. DREAM side needs C9 to show that an inbox root may name an existing owner word (today every root is a fresh copy); if it may not, self-send copies once and loses only the zero-copy row |
| E7 | Monitor and demonitor signals emit no trace event at the target. | Procs tracing covers spawn, exit, link, unlink, getting_linked, getting_unlinked, register and unregister; links are kept off the envelope (2.3). | Yes |
| E8 | Prevalidate-then-commit holds per effect. | Fallible steps: workspace capacity, alias seat (`process_bif.rs:3176`), inbox slot (`prepare_owner_local_direct_message`, `send.rs:654`), copy plan and capacity (`direct_copy.rs:446-620`). The publication tail allocates nothing (`send.rs:690-697`). ADR 0043, "Every consuming disposition prevalidates ...". | Yes |
| E9 | At most one containment is consumed per slot. | `PublishedStop` ends the slot and `retained.is_some()` misses later sends (`send.rs:409`, `:451-455`, `run_loop/mod.rs:7793`). | Yes |
| E10 | Binding a containment for the current resident does not allocate. | `prepare_insert` reserves one entry in `order` and `members` (`resident_store.rs:3002-3013`). C6 keeps the OwnerExit index's capacity at the live-resident bound at seat time (`prepare_live_resident_bound`, `:3015`), so the reservation is a membership test. | Needs C6 |
| E11 | Attachments change only through settlement or slot boundaries, never inside one dispatcher run. | Host and fiber attachment changes are process BIF effects (`NativeSpawn`, `LocalSpawn`, fiber relationships) that settle in the slot loop. The containment is released at every return to that loop (2.6). | Yes |
| A1 | A block's origin never changes after allocation. | Chunks never leave their arena (`ehooks.h:126-132` with `dalloc = NULL`); `rallocx` with the origin's flags moves within the arena. | Yes |
| A2 | VM blocks never enter an automatic tcache, and host blocks never enter an explicit one. | VM frees always pass their origin's tcache or `TCACHE_NONE`; host frees pass flags 0. Probe: 0 misattributions in 1.6M cross-thread frees with rallocx growth. | Yes, by construction |
| A3 | The size released equals the size charged. | Rust passes `dealloc` the allocation's own `Layout`; `realloc` charges `new_size - old.size()` on the same origin. | Yes |
| A4 | The provider never allocates through itself and never unwinds. | Hook storage is static; the chunk map is one `mmap`; tcache metadata is jemalloc-internal. Hooks are `extern "C"` and use checked arithmetic returning `NULL`. | Yes |
| A5 | Frees work during and after TLS teardown and after VM drop. | Chunk map and origin table are static; the stripe index is a destructor-free `Cell` (`account.rs:372-375`); the torn-down flag is destructor-free. An origin is recycled only once its live bytes are zero, so no later free names a reused origin. | Yes |

## 4. Failure modes

| Event | Under S3 |
| --- | --- |
| Workspace refill refused at slot entry | Every inline effect in the slot misses; settlement handles it exactly as today. |
| Copy capacity miss in R | The copier declines before the first write; the effect misses or is lane-appended per today's fallback (`send.rs:518-566`). |
| Panic in the commit tail after publication | Contained: the containment is consumed, the slot ends `PublishedStop`, the sender is terminated by the prepared terminal. The send is never replayed. |
| Panic before publication | The commit is abandoned; R is restored by `PeerWithdrawal::drop` (S1); the effect misses. |
| Alias dead at commit | Message dropped, as OTP. |
| Monitor target dead (same owner) | `noproc` DOWN through the prepared `noproc` delivery (`process_kernel/process_bif.rs:100-106`). |
| R gains a pending signal between S's effects | Later effects are lane-appended; order preserved (2.2). |
| Trace or seq_trace becomes active mid-slot | It arrives as an epoch or signal and is seen by the next gate; the envelope gates are evaluated per effect. |
| Node rename mid-slot | Pid and ref descriptors copy wire identity per identity-bearing operation (S2 J7). |
| GC between two effects | Views end before `owner_mut`; the copy loan is lexical. The workspace holds no term word. |
| Origin arenas exhausted | `VmAccounting::new` errors; `erlang:memory` is `notsup` for that VM. |
| Explicit tcache unavailable | `MALLOCX_TCACHE_NONE` for that thread and origin; exact. |
| Extent hook gets `new_addr != NULL` | Hook returns `NULL`; jemalloc moves the block instead of expanding in place. |
| Address above the chunk map's range | Hook refuses; free-side lookup treats it as host (one bounds compare). |

## 5. ADR effect

[ADR 0061](../decisions/0061-commit-bounded-effects-in-place.md) records:

- the direct-application law for owner-local effects, as a clarification of
  ADR 0043's owner-local arrival paragraph;
- that a reservation retained by the scheduler's workspace satisfies ADR
  0043's prevalidation, when checked before the first visible mutation;
- single-copy same-owner delivery through the direct copier, with the Fragment
  path kept for cross-owner, literal and not-yet-supported families (an ADR
  0051 clarification, not a change of its installation choice);
- the ADR 0052 amendment: placement-derived origin through recycled
  per-origin jemalloc arenas, explicit tcaches for scheduler and dirty threads
  only, a slim exact index for generic backends, the deleted current index, the
  Miri boundary, and the explicit reopening of the "allocator arenas"
  sentence;
- a size budget for hot-path stop and holder types.

## 6. Not pursued

- **A slimmer index for jemalloc.** Measured at +196 instructions per pair
  over the plain backend, against +221 for arenas: no instruction win for
  arenas. But the index keeps a shared lock and a table that scales with the
  live set; under 8 threads it used 2.9 times its single-thread CPU, the arena
  path 1.13 times. Arenas win on cycles and contention for the jemalloc
  backend; the slim index remains only for generic backends, which have no
  arena API.
- **A Rust-side per-thread front cache** over the explicit arenas, to recover
  jemalloc's fast path. It would be a second tcache with its own flush and
  teardown protocol. Not before the arena cut is measured in the VM.
- **Per-thread charge deltas folded at query time.** The striped atomic is one
  instruction per charge and is already exact. A delta registry adds thread
  registration and teardown for no measured need.
- **Pid-embedding alias references** (OTP's alias refs carry the owner pid and
  need no table). It removes the alias table's `RwLock` read per alias send,
  but it is an `erly-symbols` identity change (ADR 0004). Recorded as a
  follow-on candidate with the alias-table read count from C1 as its trigger.
- **Cross-owner effects inline.** They need an inline Fragment detach and
  ingress staging. The second copy at the receiver is ADR 0051's deferred
  Slice 5c attachment question, not S3's.
- **Map construction settlement** (`MapUpdateSettlementRequested`, the 2-key map
  row at 43x). It is construction, not an effect, and belongs to the S5 data
  program. `MessageCopyScratch` is the pattern it can adopt.

## 7. Test plan

Each item names what a broken in-place commit would look like.

### 7.1 Counters and laws (C1, test-observability)

Per-thread counts of: `Requested` and `SettlementReady` stops by kind;
settlement iterations; Fragment detaches per same-owner send; direct versus
lane-appended applications by effect kind; workspace refills and refusals;
alias-table reads; slot entries; context switches; mallocs. Laws in
`crates/dreamvm-sched/tests/inline_effect_laws.rs` on real `.beam` fixtures
(`g1_counter` gen_server call, ring hop, `msgp` self-send and alias-reply
probes, monitor/demonitor loop), at today's bounds first, then tightened per
commit to the targets in the Outcome table. A law that loosens is a
regression.

### 7.2 Ordering (property and differential)

- **Script differential.** A `proptest` generator emits scripts over 2 to 6
  processes: send to pid, self and alias; monitor with and without `alias`,
  `{alias, reply_demonitor}`, `priority`; demonitor with `flush` and `info`;
  `unalias`; `exit/2` with and without `trap_exit`; `link` (settlement
  control); kill; receive-all with selective patterns. A fixture module
  (`effect_script.erl`, compiled against the pinned OTP) interprets a script
  term. Each script runs on pinned OTP and on DREAM at `+S 1`; per-process
  received sequences, DOWN and EXIT messages, and `process_info(_,
  [messages, monitors, monitored_by])` must match exactly. Failing seeds are
  committed as regression fixtures.
- **Native-host receivers.** The same effect kinds with an Async host, a
  Thread host and a serialized service as receiver, plus a lost-wake test: a
  host blocked in `recv` receives an inline alias reply and wakes. A typed
  `call` and `reply` between a Rust host and a BEAM gen_server on one
  scheduler takes two slots.
- **Per-pair invariant at `+S 4`.** The same scripts at four schedulers; only
  per-pair order is asserted (OTP's guarantee), plus the absence of loss and
  duplication.
- **All-settle switch.** A `cfg(test)` switch makes the effect callback return
  `Miss` for every effect. The interp corpus, the script corpus and the
  gen_server and supervisor fixtures run both ways; output, reductions,
  `context_switches` deltas excluded, trace messages and message order must be
  identical. The switch exists in test builds only.

### 7.3 Allocator

- **Placement oracle.** A test-observability check that every live tracked
  block's chunk origin equals its charged origin, run after each step of a
  property model: allocate, zero-allocate, grow, shrink and free across 4
  threads and 3 VMs, cross-thread frees, frees after VM drop, frees during TLS
  teardown. This is the probe's oracle (section 2.9) moved into the crate.
- **Conservation.** Per-origin live bytes return to zero; `memory_query_parity`
  and `fragment_origin_custody` run against the jemalloc provider and a
  system-backed provider.
- **Recycling.** Create and drop more VMs than the arena limit allows live,
  sequentially and with overlap; a leaked cross-thread block keeps its origin
  retired until freed, and its free is charged to the original origin.
- **Threads.** A Thread home and a Tokio worker allocate and free under a VM
  scope through `MALLOCX_TCACHE_NONE`; the placement oracle holds and no
  explicit tcache is created for them.
- **Exhaustion.** Origin exhaustion yields the typed error; tcache exhaustion
  and `opt.tcache:false` (through the prefixed `MALLOC_CONF`) stay exact.
- **jemalloc debug build.** The property suite also runs with
  `tikv-jemalloc-sys/debug` (jemalloc's internal assertions) in CI.
- **Feasibility probe (done, not decision-bearing).** C harness linked against
  the tip's `libjemalloc.a`, and a Rust probe over the real `dreamvm-alloc`,
  both outside the repo (paths in the commit body of C5). Instructions per
  alloc/free pair over plain jemalloc: current provider +349, current host
  free path +137, slim index +196, origin arenas +221. Cycles: +205, +58, +136,
  +73. Eight threads: slim index 9.2 s CPU for 3.2 s of single-thread work,
  arenas 2.45 s for 2.16 s. The decision-bearing comparison is ADR 0052's
  matched run on committed C5 source.

### 7.4 Miri

- dreamvm-term: the existing B5 Miri suite plus the identity-record message
  copy, scratch reuse across two copies, and a declined copy that leaves both
  owners unchanged. No new unsafe; `direct_copy.rs` gains
  `#![forbid(unsafe_code)]`.
- dreamvm-alloc: Miri runs the Rust side of the provider (origin table, chunk
  map indexing, flag computation, scope cell, handle accounting) over a
  `cfg(miri)` chunk source that carves 2 MiB-aligned chunks from `System`.
  Miri cannot run jemalloc or the extent hook ABI; those are covered by 7.3.
  This boundary is stated in ADR 0061, not hidden.

### 7.5 Fault injection

Refuse each workspace refill; refuse the alias seat, the inbox slot and the
copy capacity; panic inside the copy commit, the alias fold and the monitor
commit, before and after publication. Assert: no lost or duplicated message,
monitor or DOWN; the sender's exit reason matches today's contained exit; the
receiver is restored; the next slot refills the workspace.

### 7.6 Differential corpus (ADR 0008, pinned OTP)

Existing corpus, plus: gen_server call, cast and reply with `infinity` and
integer timeouts, including a timeout racing a reply; `gen:reply` to a dead
alias; `erlang:send/3` with `noconnect` and `priority`; self-send with
`message_queue_data` on and off heap followed by `process_info(self(),
[heap_size, total_heap_size, message_queue_len])`; messages holding pids, refs,
nested tuples of refs, and (C7b) each payload family, with
`erts_debug:flat_size/1` on both sides; monitor of self, of a dead same-owner
pid, of a registered name; demonitor `[flush, info]` after DOWN; send and
receive tracing on both ends (settlement path, identical trace output);
seq_trace through a gen_server call.

## 8. Commit plan and file fence

Ordered and compilable. Each commit runs its crates' tests and
`cargo xtask check-layers`. C5, C7a, C9 and C10 also run workspace nextest.
The S3 series ends with one `just preflight` after S1 and S2 have landed.

1. **test(runtime): count in-place and settled effects.** 7.1 counters and
   laws at today's bounds; `effect_script.erl` fixture and the script
   differential harness. Files: new `crates/dreamvm-sched/tests/inline_effect_laws.rs`,
   new `crates/dreamvm-sched/tests/effect_script_differential.rs`, fixture
   sources and `.beam` files (`git add -f`), interp and sched
   test-observability counters. Parallel with S1 and S2.
2. **perf(dreamvm-interp): keep a process-BIF completion in the process.** 2.8
   first bullet and the size assertion. Files: interp `error.rs`, `lib.rs` at
   `:17898`, `:17919`, `:18121`; sched `run_loop/mod.rs:9041` arm. Parallel
   with S1 and S2 (disjoint from S2's `run_slot` range `:9835-10120` and S1's
   six call sites).
3. **refactor(dreamvm-interp): hold one pending settlement at a time.** C3a: a
   debug assertion that at most one of the 11 holders is `Some` at every stop,
   run over the corpus. C3b: fold the exclusive ones into `PendingHolder`;
   `Task` size assertion. Files: interp `lib.rs` (`ProcessImpl` fields and
   setters) and the interp modules that assign them.
4. **perf(dreamvm-alloc): derive allocation origin from placement.** 2.9 and
   ADR 0061's ADR 0052 section. Files: `crates/dreamvm-alloc/**` (provider
   split into `provider/` modules for the arena backend, chunk map, origin
   table; `index.rs` deleted), `crates/dreamvm-alloc/Cargo.toml`
   (`tikv-jemalloc-sys`), `crates/dreamvm-cli/src/lib.rs:56-75`,
   `crates/dreamvm-cli/src/daemon_cmd.rs:1024-1028` (observe before
   `VmAccounting::new`; builds without a provider report `notsup`), the
   generic-backend slim index, origin recycling, dev-dependencies
   and global allocators in `crates/dreamvm/tests/memory_query_parity.rs` and
   `crates/dreamvm-term/tests/fragment_origin_custody.rs`. Disjoint from S1,
   S2 and S4; may land first. Commit the probe paths and numbers in the body.
5. **perf(dreamvm-sched): pass a pending send by reference and box the task
   once.** 2.8 last two bullets. Files: sched `task.rs`,
   `process_kernel/active_scope/send.rs` (helper signatures),
   `resident_store.rs:8787` (`PendingBeamIntentClaim::commit` only). After S1
   commit 6, because S1 owns `resident_store.rs`.
6. **perf(dreamvm-sched): reserve effect scratch per scheduler.** 2.6:
   `EffectWorkspace`, containment per dispatcher run, cleanup and arrival
   spares, OwnerExit index capacity bound (E10). Files: sched
   `process_kernel/send.rs`, `process_kernel/process_bif.rs`,
   `process_kernel/owner_exit.rs` (cleanup-owner reuse only),
   `run_loop/mod.rs:7440-7530` and `:7793`, `resident_store.rs:2990-3050`
   (pending index). After S1 commit 5 (`owner_exit.rs`,
   `resident_store.rs`).
7. **perf(dreamvm-term, dreamvm-gc): copy messages with identity records once,
   from reusable scratch.** C7a: message purpose admits `Pid` and `Ref`;
   `MessageCopyScratch`; the borrowed plan view; the writer takes the view.
   Files: term `storage/direct_copy.rs`, `storage/owner_term_build.rs`
   (`finish_prepared_term_tail_stage` signature only); gc
   `heap/scope_build.rs` (`with_prepared_resident_message_copy`, using
   `owner_mut()`). After S2 commit 2 (gc scope files) and S2 commit 4
   (`owner_term_build.rs`). C7b (payload families) follows as one commit per
   family.
8. **refactor(runtime): lend the dispatcher one effect interface.** 2.7 trait,
   replacing the fitting-send closure. Files: process
   `resident_ops/backend.rs`, `resident_ops/ops_mailbox.rs`,
   `resident_ops.rs` (re-exports); sched `run_loop/mod.rs:7486-7503`,
   `process_kernel/send.rs`; interp `lib.rs:19940-19975`. After S1 commit 7
   (S1 owns the three process files).
9. **perf(runtime): send to self and to same-owner aliases in the
   dispatcher.** 2.3 rows 3 to 5 and 2.4: interp target arms in
   `finish_or_request_selected_send`; `fold_alias_message` extracted from
   `kernel/signals.rs:1718-1790` and called from both sites; process inbox
   self-message install; sched `process_kernel.rs:2201-2287` folded into the
   effect implementation. C9b: tail `erlang:send/2,3`. C9c: the native-host
   send path (`drive_rust_host_selected_send`,
   `process_kernel/kernel/rust_host.rs:1696`) uses the same `DispatcherEffects`
   implementation, so a Rust host replying to a same-owner BEAM caller
   (`ctx.reply`, typed service replies) takes the same direct application.
10. **perf(runtime): monitor and demonitor in the dispatcher.** 2.3 rows 6 and
    7: monitor and demonitor prepare and commit moved onto
    `ResidentCallbackContext` (`active_scope/process_bif.rs:3126-3290`,
    `:4145-4202`); interp effect branch in
    `dispatch_direct_process_bif_retaining_call`; entry kinds for the
    `demonitor/2` and `process_flag/3` checks (`lib.rs:17620-17628`,
    `:17716-17726`).
11. **perf(dreamvm-interp): keep stateless-BIF arguments inline.** The request's
    argument vector (`resident/stateless_prepare.rs:184-186`) becomes inline
    storage of at most three words. After S2 commit 4. Kept only if 7.1's
    malloc counters show it at or above 5 percent of the residual per-op
    mallocs on any basket row.
12. **docs: accept ADR 0061.** ADR status; ADR 0043, 0051 and 0052 status
    lines; decisions README; `docs/crates/dreamvm-alloc.md`,
    `dreamvm-sched.md`, `dreamvm-interp.md`, `dreamvm-term.md`;
    `docs/design/runtime-operation-costs.md` (workspace row); the
    `erlang:memory` support note (exact with any installed provider,
    `notsup` without one) in the user reference;
    a perf run record with the rows below measured.

**Fence against S1.** S3 does not edit S1's lease, peer, acquisition, close or
migration code. Its touches of S1-owned files are: `resident_store.rs`
pending index (`:2990-3050`) and `PendingBeamIntentClaim::commit` (`:8787`),
after S1 commit 6; `owner_exit.rs` cleanup-owner construction (`:46-130`,
`:5509-5527`), after S1 commit 5; `resident_ops/backend.rs`,
`ops_mailbox.rs` and `resident_ops.rs`, after S1 commit 7. S3 relies on S1's
claim-backed peer borrow but not on its deletion of proofs: S3 is correct with
or without S1.

**Fence against S2.** S3 owns `process_kernel/active_scope/*`,
`storage/direct_copy.rs` and `dreamvm-alloc`; S2 edits none of them. S3's gc
scope edit (`scope_build.rs`) lands after S2 commit 2 and uses `owner_mut()`.
S3's `owner_term_build.rs` and `stateless_prepare.rs` edits land after S2
commit 4. S3 does not touch `run_slot` (`lib.rs:9835-10120`), the obligations
word or msacc.

**Fence against S4.** S3 does not edit `selected_native_entry.rs`,
`execution_word_invocation.rs`, `dreamvm-jit-cranelift`, native statepoint or
link-cell code, or the slot loop's yield and handoff path. In
`run_loop/mod.rs`, S3 edits only the effect callback construction
(`:7440-7530`), the containment finish (`:7793`) and the settlement arms it
retires (`:8616`, `:9041`). A native-loop BIF that wants the inline effects
reaches them through the same `DispatcherEffects` interface S4 can lend to
its helper table.

## 9. Expected gain

Instructions:u per op. "Laws" are exact; the rest are engineering estimates on
the 2026-10-18 deltas, to be replaced by measured rows in commit 12. Basis:

- M5 after S3 = (mallocs per op after C6 and C7) x 221 instructions per pair
  (the probe's arena overhead), against today's measured M5 delta.
- M3/M4 removal: 80 percent on the messaging rows, 20 percent on parse and
  ETF (only the BIF-request share is S3's; their continuations are S5).
- gen_server settlement: the extra 2.2 slots per call at about 10k each after
  S1 and S2; about 3 settlement re-entries at about 5k; the alias drain at 30
  percent of its tip cost once S1 and S2 have removed custody and loans inside
  it; the double copy of request and reply.
- The column "after S1+S2" is from the S2 design (section 11).

| Row | base/op | after S1+S2 | M3/M4 removed | M5 removed | settlement and slots removed | after S1+S2+S3 | ratio after S1+S2 | ratio after S3 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Ring hop | 15.1k | 34.4k | 1.8k | 3.1k | 2k-3k (containment build) | 26.5k-27.5k | 2.28 | 1.75-1.82 |
| Gen_server call | 144.6k | 371.6k | 15.9k | 15.5k | 25k-65k | 275k-315k | 2.57 | 1.90-2.18 |
| Selective receive, per skipped message | 1,362 | 1,934 | 0 | 0 | 0 | 1,934 | 1.42 | 1.42 |
| Parser, per pass | 239.8M | 755.4M | 3.3M | 8.5M | 0 | 744M | 3.15 | 3.10 |
| ETF, per iteration | 26.0M | 327.6M | 16M | 6.8M | 0 | 305M | 12.6 | 11.7 |
| External calls, per call | 173 | 1,024 | 0 | 2 | 0 | 1,022 | 5.92 | 5.91 |
| Identity append, per call | 100 | 2,908 | 0 | 0 | 0 | 2,908 | 29.1 | 29.1 |
| Counters, per add | 1,087 | 3,855 | 0-50 | 3 | 0 | 3,800-3,850 | 3.55 | 3.50-3.54 |
| Fib 37, per call | 45.3 | 68.2 | 0 | 0 | 0 | 68.2 | 1.51 | 1.51 |
| Boot | 90.2M | 554.6M | 10M | 29.7M | 0 | 515M | 6.15 | 5.71 |

Probe rows (not in the basket; S3 alone, then with S1 and S2):

| Probe | base | tip | after S3 | after S1+S2+S3 |
| --- | ---: | ---: | ---: | ---: |
| self-send round | 10.2k | 140.1k | 35k-50k | 15k-25k |
| alias reply, extra per call | 6k | 145k | 15k-30k | 8k-15k |
| monitor + demonitor | 21.2k | 89.1k | 36k | 22k-28k |
| spawn_monitor + exit + DOWN | 80.8k | 630.6k | 540k-560k (Task copy) | S1/S2-dependent |

Cycles should improve more than instructions on the messaging rows: the index
is the second-largest gen_server cache-miss source, the per-effect 10 KB
cleanup build and 6.8 KB pending-send moves leave L1, and the index lock is
the multi-scheduler contention point the 8-thread probe shows. Not projected.

What S3 does not reach: custody and loans (S1, S2), the native host loop
(S4), the rooted relation and codec engines and map construction (S5), the
counters row's per-site entry facts (M8a), and cross-owner delivery's second
copy (ADR 0051 Slice 5c).
