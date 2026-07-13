# O4 -- layer-7 process-introspection snapshot architecture

Status: Decided (detail under ADR 0016; depends on ADR 0014)
Date: 2026-06-12

This document specifies observability chunk **O4** from
`docs/design/beam-observability-surface.md` section 9: the per-process
mechanism that reaches another process's live `ProcessImpl` state
(stack / process dictionary / catch depth / GC counters) from the BIF
surface, for a *non-self* pid. ADR 0016 names O4 "a shared layer-7
snapshot mechanism" and flags it the highest-leverage observability
substrate chunk, because **one mechanism closes four backlog clusters**:

1. Cross-process `process_info/2` completeness (`backtrace`,
   `stack_size`, `dictionary`, `catchlevel`, `label`,
   `garbage_collection_info`, `current_function`, `current_location`,
   `current_stacktrace`, live `sequential_trace_token`).
2. The O1-deferred trace match-spec actions that need frame reach
   (`caller`, `process_dump`) -- `beam-observability-surface.md` O1
   follow-on. **RESOLVED by O4e** (both are self-reads at the trace
   dispatch site, resolved in-context without the O4a signal).
3. `soft_purge` / `check_process_code` live-frame correctness (the
   audit's FALSE-NEGATIVE proxy scan, which silently broke the Phoenix
   rolling-reload headline workload) -- **RESOLVED by O4d**.
4. O5's `:dbg` smoke (`process_dump` action).

The governing constraint is **ADR 0014**: `ProcessTable` is owned by the
`Scheduler` *by value*, one per scheduler thread, lock-free, never
shared. At N>1 the target pid may live on a different scheduler. The
core question this doc answers is: **how does DREAM snapshot another
process's live `ProcessImpl` state safely -- without a lock (the
ADR-0014 discipline) and without blocking a scheduler thread?**

## 0. The decisive structural fact

The introspection values do not live where `process_info` is served.

- `process_info/1,2` is served at **layer 6** in
  `dreamvm-bif-erlang/src/process.rs` (`bif_process_info`, ~3658-4250),
  reading the target's `Process` (layer 6: heap, mailbox, flags,
  status, reductions, links, monitors).
- The missing keys -- the live call stack, the process dictionary, the
  catch stack -- live in **`ProcessImpl`** at **layer 7**
  (`dreamvm-interp/src/lib.rs`: `call_stack` ~1383, `y_stack`/`y_top`
  ~1368/1381, `catch_stack` ~1438, `pdict` ~1497, `ip` ~1394). The BIF
  surface at layer 6 cannot see them.

DREAM already proves the only place these values are in hand: the
**self** case. `try_process_info_self_intercept`
(`dreamvm-interp/src/lib.rs:9195-9214`) fires *inside the dispatch
loop*, where the running `ProcessImpl` is `&self.process`, and calls
`process_info_self_exec_state` (`:16033`) with `call_stack`, `ip`,
`pdict` directly. The cross-process keys return honest stubs
(`[]` / `0` / `not_implemented`) from the layer-6 path precisely because
layer 6 has no `ProcessImpl` to read.

This is the same split OTP has. OTP's `current_function`/`backtrace`/
`dictionary`/`current_stacktrace` items carry the
`ERTS_PI_FLAG_FORCE_SIG_SEND` flag in the `pi_args` table
(`erl_bif_info.c:813-855`): they *cannot* be read with a lock-and-peek,
they must be computed in the target's own execution context. OTP's
direct-read fast path
(`process_info_bif`, `erl_bif_info.c:1374-1418`: `erts_try_lock_sig_free_proc`
then `erts_process_info` with locks held) is reserved for the items that
*are* lock-readable (`status`, `message_queue_len`, `heap_size`,
`catchlevel`, `sequential_trace_token`, `garbage_collection`) -- and
even those go async if the lock is busy.

So O4 is not "thread the value up from layer 7 to layer 6." The value
is only well-defined while the target is *not running* (a consistent
stack/heap) and is only *reachable* from inside the target's own
dispatch context. That double constraint is what dictates the
mechanism.

## 1. Decision: (A) -- async self-serve introspection signal

**DREAM mirrors OTP. A `process_info`/introspection request is an
asynchronous signal routed to the target via the R1/R2
`CrossSchedSignal` inbox; the target serves it from *inside its own
dispatch context* at its next reduction slot, snapshotting its live
`ProcessImpl` and replying to the requester by message. The requester
BIF traps and resumes on the reply.** This is option (A) from the
mandate.

Option (B) -- a stop-the-world snapshot or a shared read-locked PCB
region -- is **rejected** on three counts:

1. **It violates ADR 0014's lock-free discipline.** A shared read-locked
   `ProcessImpl` region is exactly the "shared mutable state OTP keeps
   thread-local" the ADR forbids; `ErtsSchedulerData`'s per-scheduler
   `current_process` is never shared (ADR 0014, `erl_process.h:687`).
   OTP itself does *not* take this path for the FORCE_SIG_SEND items.
2. **The value isn't lock-readable anyway.** A `backtrace` /
   `current_stacktrace` is a *computed* term (walk continuation
   pointers, resolve each to an `{M,F,A,Loc}`, cap at `backtrace_depth`).
   A lock over the raw stack words does not give you the term; you would
   have to run the same `build_stacktrace_term` logic
   (`dreamvm-interp/src/lib.rs:16094`) while holding a lock on a
   scheduler that may be mid-mutation. Stop-the-world would freeze every
   BEAM process for an `observer_cli` poll -- the
   `Handle::block_on`-in-a-BIF anti-pattern at runtime scale
   (`stewardship/resilience.md`).
3. **The async path already exists in DREAM as built infrastructure.**
   R1 landed `CrossSchedSignal` + the routing function; R2 landed the
   per-scheduler MPSC inbox (`SchedulerIo::sched_inbox_tx/rx`,
   `dreamvm-sched/src/io.rs`), the slot-boundary `drain_scheduler_inbox`
   (`run_loop/drain.rs:284`), and `apply_cross_sched_signal`
   (`:298`). DREAM also already has the request/trap/reply substrate: a
   BIF returns `BifReturn::Trap(future)`, the scheduler polls it at slot
   boundaries (the inet trap pattern, ADR 0014's decisive-facts list).
   Option (A) is *assembling landed parts*, not new concurrency.

### OTP evidence (the authority)

The mechanism O4 mirrors is OTP's process-info request signal:

- **Dispatch decision** (`erl_bif_info.c:1374-1418`): for a non-self
  target, if the item has `ERTS_PI_FLAG_FORCE_SIG_SEND`, or the
  try-lock fails (`ERTS_PROC_LOCK_BUSY`), or the target is exiting, OTP
  jumps to the `send_signal` path (`:1480-1501`):
  `erts_proc_sig_send_process_info_request()` + trap to
  `erts_await_result`.
- **The signal** (`erl_proc_sig_queue.c:3075-3189`,
  `erts_proc_sig_send_process_info_request`): carries the requester pid,
  a fresh `ref`, the requested item-index array (`item_ix[len]`), and a
  `flags` word. Queued onto the target's signal queue via
  `proc_queue_signal`.
- **The target serves itself** (`erl_proc_sig_queue.c:5316-5421`,
  the `ERTS_SIG_Q_OP_PROCESS_INFO` handler): runs
  `erts_process_info(c_p, ..., c_p, ERTS_PROC_LOCK_MAIN, ...)` *on
  itself, in its own context* (`:5397-5399`), wraps the result
  `{Ref, Res}` (`:5411`), and `erts_queue_proc_message`s it back to the
  requester (`:5417`). The requester, trapped in `erts_await_result`,
  receives the reply and returns it from `process_info`.

The key reconciliation with ADR 0014: **the target reads its own state**
-- there is no cross-thread read of `ProcessImpl` at all. The only
cross-thread step is the *enqueue* of the request onto the target
scheduler's inbox (a `Send`-safe MPSC push, exactly what R2 built) and
the *enqueue* of the reply message onto the requester's mailbox (the
same `CrossSchedSignal::Send` path the inbox already carries). No lock,
no shared `ProcessImpl`, no blocked scheduler.

## 2. The mechanism in DREAM terms

### 2.1 Where the target serves the request -- layer 7, not the layer-6 drain

This is the one place DREAM's layering forces a refinement over a naive
"add a `CrossSchedSignal` variant and handle it in
`apply_cross_sched_signal`." The existing `apply_cross_sched_signal`
runs in `dreamvm-sched` (layer ~7-sched) under `&mut ProcessTable`,
operating on layer-6 `Process` (push a `Signal`, push a wakeup). It
**cannot** build a `current_stacktrace`: that needs the target's
`ProcessImpl` (`call_stack`, `pdict`, `ip`), which is the interp's
execution state, materialised only when the interpreter runs that
process's slot.

So the introspection request is a **two-phase deferred signal**, not an
apply-at-drain signal:

- **Phase 1 (drain, layer-6/sched):** the inbox carries an
  `IntrospectRequest`. The drain does not *answer* it; it parks it onto
  the target `Process` as a pending introspection request (a new
  `Vec<IntrospectRequest>` field on `Process`, drained the next time
  that process is dispatched -- the same shape as the existing
  `pending_pdict_writes` / `pending_apply_fun` deferral fields on
  `Process`, `process.rs:1313/1277`). It pushes a wakeup so the target
  gets scheduled.
- **Phase 2 (dispatch, layer-7/interp):** when the interpreter next
  enters that process's slot and has `ProcessImpl` in hand, it drains
  the parked introspection requests *before or after* running the slot
  body (at a yield-safe point, mirroring how the self-intercept already
  reads `call_stack`/`pdict`), builds each requested key's term via the
  *same* `process_info_self_exec_state` / `build_stacktrace_term`
  helpers the self case uses, and sends the `{Ref, ResultList}` reply to
  the requester (via `table.send`, which already routes cross-scheduler
  via R2 when N>1).

The payoff: **the snapshot logic is written once.** The self-intercept
(`process_info_self_exec_state`, `:16033`) and the cross-process
responder call the same builder. That is exactly OTP's invariant --
`erts_process_info` is one function, called on `c_p` whether the
request is for self or arrived as a signal (`erl_bif_info.c:1417` vs
`erl_proc_sig_queue.c:5397`). One builder, two entry points, no second
implementation to drift.

### 2.2 The requester side -- trap and resume

`process_info(OtherPid, Key)` for a non-self pid, when `Key` is a
snapshot key:

1. Mint a `Ref`. Register a pending-result slot keyed by that ref (the
   trap-resume substrate -- the same `pending_trap` parking the inet
   BIFs use, `process.rs:1255`).
2. Route an `IntrospectRequest { target, requester, ref, items }` onto
   the target's home-scheduler inbox via the routing function. At N=1
   the target is self-owned, so this is a local park onto the target
   `Process` directly (no inbox hop); at N>1 it crosses the inbox.
3. Return `BifReturn::Trap`. The requester parks until the reply message
   `{Ref, ResultList}` lands in its mailbox; the scheduler's
   reply-matching resumes the BIF, which returns the value (or the
   single-key value for the `process_info/2` single-atom form).

For **lock-readable keys** (the OTP non-FORCE_SIG_SEND set: `status`,
`message_queue_len`, `heap_size`, `catchlevel` [DREAM: see note],
`sequential_trace_token`, `garbage_collection`, `registered_name`,
`reductions`, ...), no signal is needed -- the layer-6 `process_info`
path reads them from the target `Process` directly, as it does today.
O4 does **not** route those through the signal. This matches OTP's
fast/slow split and keeps the common `observer_cli` poll cheap.

> **catchlevel placement note.** OTP marks `catchlevel` *non*-FORCE_SIG
> (`erl_bif_info.c` pi_args) because OTP's catch depth is reachable from
> the lock-protected process struct. In DREAM the catch stack lives in
> `ProcessImpl` (`catch_stack`, `:1438`), layer 7 -- so DREAM must serve
> `catchlevel` via the snapshot signal, not the layer-6 fast path. This
> is a *DREAM structural* difference, not a BEAM-semantic one: the
> returned `{catchlevel, N}` shape is identical; only the internal route
> differs. Documented here so the implementor routes it correctly and
> the differential oracle still passes (the oracle pins the term, not
> the route).

### 2.3 The N=1 short-circuit (what ships today)

At N=1 the target always resolves to `SchedulerId::FIRST` (the routing
function, `routing.rs`, returns FIRST for every pid). The requester and
target share one scheduler and one `ProcessTable`. So at N=1 the inbox
hop is *elided*: the requester parks an `IntrospectRequest` directly
onto the target `Process` (Phase 1 without the MPSC), the target serves
it on its next slot (Phase 2), replies, the requester resumes. **This
is a complete, shippable O4 at N=1** -- it closes all four backlog
clusters today, because the deferred-request-and-reply shape is
independent of thread count. The R2 inbox is the *transport* that makes
Phase 1 also correct when the target is on another scheduler; it is not
a prerequisite for the mechanism's correctness at N=1.

This matters for sequencing (section 6): O4 does **not** block on R6
(the N>1 flip). It builds on R1+R2 (landed) for the cross-scheduler
*envelope*, and is fully exercisable and correct at N=1 today.

## 3. soft_purge / check_process_code -- bundle, but as a sibling sub-chunk

**Decision: the soft_purge / check_process_code live-frame scan bundles
into the O4 chunk family (it is a sibling sub-chunk O4d, not a separate
track), because it is the *same* "target scans its own live frames at
its next slot and replies" mechanism -- but it is a distinct sub-chunk
because the per-process operation it runs is a frame scan, not a
key-term build, and the aggregation across all processes is
fan-out/collect rather than single-target request/reply.**

The O1 agent flagged whether soft_purge correctness bundles with O4 or
is a separate track. The OTP evidence settles it: in C BEAM,
`check_process_code` is **also** a self-serve-at-next-reduction
mechanism, dispatched as a **system task** rather than a signal, but
structurally identical to the process-info request:

- `check_process_code` per-process is `ERTS_PSTT_CPC`
  (`erl_process.c:461`), executed by the *target* process against its
  *own* stack at its next reduction
  (`erl_process.c:10859-10870`: the scheduler runs
  `erts_check_process_code(c_p, ...)` for the CPC system task on `c_p`).
- The scan itself (`beam_bif_load.c:1149-1217`,
  `check_process_code`): checks `rp->i` against the old module area
  (`:1166`), the NIF wrapper (`:1172`), then **walks every word of the
  process's own stack** looking for a continuation pointer into the old
  module (`:1175-1184`: `for (sp = rp->stop; sp < STACK_START(rp); sp++)
  if (is_CP(*sp) && ErtsInArea(cp_val(*sp), mod_start, mod_size)) return
  am_true;`), plus the exception ftrace (`:1191-1214`).
- Cross-scheduler safety is the same as process-info: the per-process
  scan runs in the target's own context (system task on the target), so
  no other scheduler reads the target's stack. The purge orchestrator
  (`beam_bif_load.c` purge state machine) coordinates visibility with a
  thread-progress barrier (`erts_schedule_thr_prgr_later_op`,
  `:2180`) and intercepts new fun calls with pending-purge markers --
  but the actual *stack scan* is always self-served.

So soft_purge and process_info share the load-bearing primitive: **the
target inspects its own live frames at its next reduction and reports
the verdict.** Building O4's introspection-signal substrate gives
soft_purge its correct scan for free; *not* sharing it would mean two
parallel "reach the live stack" mechanisms -- the duplication
`simplicity.md` forbids. Hence bundle.

### Why O4d is a sub-chunk, not folded into O4a/b/c

The per-process operation differs:

- process_info: build a term (`current_stacktrace`, `dictionary`, ...)
  and reply to *one* requester.
- check_process_code: run a boolean **frame scan** (`is module M live on
  this stack?`) and report yes/no.

And the aggregation differs:

- process_info: one target, one reply (point-to-point request/reply).
- soft_purge: ask **every** process "is M on your stack?" and proceed
  only if *all* say no -- a fan-out/collect (a barrier over N replies),
  mirroring OTP's per-process CPC system task fanned across the run set
  plus the thread-progress barrier.

The fan-out/collect (and the N>1 barrier discipline) is genuinely more
than the single-target reply, so it earns its own sub-chunk with its own
oracle (a running-old-code purge test). But it reuses O4's frame-reach
substrate -- the parked-request-served-in-dispatch shape and the
home-scheduler routing -- so it lives in the O4 family.

### The bug O4d fixes (audit FALSE NEGATIVE -- RESOLVED)

Old DREAM (`dreamvm-code-server/src/registry.rs`):
`has_processes_in_old` / `kill_processes_in_old` scanned only
`process.spawn_intent.module_atom()` -- a proxy the scheduler *cleared*
once a process started running. A process that called into module M past
its spawn frame, or that held an M continuation on its stack after a
cross-module call/return, was invisible. soft_purge returned "safe to
purge," the old generation was dropped, the process later returned into
freed code -> crash. This broke Phoenix rolling reload (the headline
workload), where supervisors and gen_servers hold live frames across the
hot-swap. **O4d replaced the proxy** with a real per-process stack scan
(`process_has_live_frame_in_old`: the `is_CP` continuation-pointer
analogue over `cur_module` / `dispatch_module` / `call_stack` by
`Arc::ptr_eq` against `entry.old`), self-served exactly like OTP's CPC,
fanned out and collected by the interpreter-layer purge orchestrator.
The proxy functions and the proxy-backed `CodeServer::soft_purge` /
`hard_purge` / `PurgerState::purge` / `soft_purge` are deleted; the
registry now exposes only the decision-free `remove_old` /
`kill_pids_in_old` primitives the orchestrator drives. The
Phoenix-rolling-reload correctness proof is `purge_live_frame_oracle.rs`.

## 4. The process_info key inventory

Routing each missing/stubbed key. "local" = served from the layer-6
`Process` on the existing `bif_process_info` path, no signal. "snapshot"
= served via the O4 introspection signal from `ProcessImpl` at the
target's next slot.

| Key | Route | OTP reply shape | OTP source |
| --- | --- | --- | --- |
| `current_function` | snapshot | `{current_function, {M,F,A}}` or `undefined` | `erl_bif_info.c:2341-2377` |
| `current_location` | snapshot | `{current_location, {M,F,A,[{file,F},{line,L}]}}` | `erl_bif_info.c:2348-2377` (`erts_build_mfa_item`) |
| `current_stacktrace` | snapshot | `{current_stacktrace, [{M,F,A,[{file,F},{line,L}]} \| ...]}` (or `{M,F,A}` no-loc), capped at `backtrace_depth` | `erl_bif_info.c:2396-2446` (`erts_build_stacktrace`) |
| `backtrace` | snapshot | `{backtrace, Bin}` -- `Bin` is the UTF-8 text stack dump (`erts_stack_dump`) | `erl_bif_info.c:2172-2181` |
| `stack_size` | snapshot* | `{stack_size, N}` -- N in **words** (`STACK_START - stop`) | `erl_bif_info.c:2050-2057` |
| `dictionary` | snapshot | `{dictionary, [{K,V} \| ...]}` (`[]` if empty/sensitive) | `erl_bif_info.c:1963-1972`; `erl_process_dict.c:244-295` |
| `{dictionary, Key}` | snapshot | `{{dictionary, Key}, Value}` (`undefined` if absent) | `erl_bif_info.c` pi_args `ERTS_PI_FLAG_KEY_TUPLE2` |
| `catchlevel` | snapshot (DREAM) | `{catchlevel, N}` -- catch-stack depth | `erl_bif_info.c:2168-2170` (OTP: local; DREAM: snapshot, sec 2.2) |
| `label` | snapshot | `{label, Term}` -- pdict `'$process_label'`, `undefined` if unset | `erl_bif_info.c:2304-2318` (`erts_pd_hash_get`) |
| `garbage_collection_info` | snapshot/local** | `{garbage_collection_info, [{old_heap_block_size,N},{heap_block_size,N},{mbuf_size,N},{recent_size,N},{stack_size,N},{old_heap_size,N},{heap_size,N},{bin_vheap_size,N},{bin_vheap_block_size,N},{bin_old_vheap_size,N},{bin_old_vheap_block_size,N}]}` (11 keys, fixed order) | `erl_bif_info.c:2096-2105`; `erl_gc.c:3627-3695` |
| `sequential_trace_token` | local | `{sequential_trace_token, []}` (no token) or the live 5-tuple `{Flags, Label, Serial, From, Timestamp}` | `erl_bif_info.c:2161-2166` |

`*` `stack_size` is a *count* (stack words) -- in OTP it is lock-readable
from the stack pointers (non-FORCE_SIG). In DREAM the stack
(`y_stack`/`y_top` + `call_stack`) lives in `ProcessImpl`, so DREAM
serves it via the snapshot. Same structural reason as `catchlevel`. The
returned `{stack_size, N}` shape is unchanged. **Units must match OTP:
words, not frames** -- the differential oracle pins this.

`**` `garbage_collection_info` reads GC counters that in DREAM live
partly on the layer-6 `ProcessHeap` (`Process`) and partly need the
live execution `stack_size`. If every sub-key is reachable from layer-6
`Process`, it can be local; if any sub-key (e.g. the `stack_size`
element) needs `ProcessImpl`, route the whole key via the snapshot for a
consistent point-in-time view (OTP computes the whole proplist in one
`erts_process_gc_info` pass; do not split it across a lock boundary).
The implementor confirms reachability when wiring O4c; default to
snapshot if any element needs layer 7.

Already-correct keys (`registered_name`, `messages`, `links`,
`monitors`, `monitored_by`, `status`, `priority`, `trap_exit`,
`heap_size`, `total_heap_size`, `reductions`, `memory`,
`garbage_collection`, `group_leader`, `initial_call`, `last_calls`,
`message_queue_len`, ...) stay on the layer-6 local path. The `self`
case for the snapshot keys stays on the interp intercept
(`try_process_info_self_intercept`) -- the snapshot path is the *cross*
-process route; self never traps.

## 5. The IntrospectRequest signal -- shape

A new `CrossSchedSignal` variant (additive to the R1 enum in
`dreamvm-resources/src/cross_sched.rs`). It is the first
*request/reply* variant; every existing variant is fire-and-forget.

```
CrossSchedSignal::IntrospectRequest {
    target:    Pid,        // the process to introspect (owning-sched-local)
    requester: Pid,        // who gets the reply
    req_ref:   Ref,        // correlates reply to the trapped requester BIF
    items:     IntrospectItems,  // which snapshot keys (bitset/small vec)
}
```

- `IntrospectItems` is a compact set of the snapshot keys (sec 4), the
  DREAM analogue of OTP's `item_ix[]` array.
- The variant carries only layer-4 `Pid`/`Ref` + a plain item set, so it
  stays `Send` and cheap (the cross_sched.rs layer-note discipline).
- `target()` returns `&target` so the router picks the target's home
  scheduler -- identical to every other variant.
- The **reply** is not a new variant: it is an ordinary mailbox message
  `{req_ref, ResultList}` delivered via the existing
  `CrossSchedSignal::Send` / `table.send` path. The requester's parked
  BIF matches on `req_ref`. This mirrors OTP exactly (`{Ref, Res}` via
  `erts_queue_proc_message`, `erl_proc_sig_queue.c:5411-5417`).

For O4d, a second request variant
`CrossSchedSignal::CheckProcessCode { target, requester, req_ref,
module }` whose reply is a boolean (`{req_ref, true|false}`); the
purge orchestrator fans these out and collects (sec 3). Whether O4d
needs its own variant or reuses a generalised `SelfServeRequest` is an
implementor call at O4d time; the enum cost is one variant either way.

**Phase-1 drain handling.** `apply_cross_sched_signal` gains an arm for
`IntrospectRequest` that does *not* answer it (no `ProcessImpl` at the
drain) but **parks** it onto the target `Process`'s new
`pending_introspect: Vec<IntrospectRequest>` field and pushes a wakeup.
The interpreter drains `pending_introspect` at a yield-safe slot point,
builds the reply via the shared `process_info_self_exec_state` builder,
and sends `{req_ref, ResultList}` back.

## 6. R-series dependency + what ships when

| Capability | Needs | Ships |
| --- | --- | --- |
| O4 mechanism (park-request, serve-in-dispatch, reply) | R1 (`CrossSchedSignal` enum, landed) + R2 (inbox + drain, landed) | **Now** (N=1 path elides the inbox hop; correct today) |
| Cross-process `process_info` snapshot keys at N=1 | O4 mechanism | **Now** |
| Same keys correct when target on another scheduler | R6 (N>1 flip) wires `home_scheduler` to real ids + installs the cross-sched outbox; the `IntrospectRequest` arm is already present, so it "just works" at R6 with no O4 rework | At R6 |
| soft_purge / check_process_code real scan at N=1 | O4 mechanism (frame-reach) | **Now** (O4d) |
| soft_purge fan-out/collect correct at N>1 | R6 + a thread-progress-equivalent barrier (the per-scheduler "all schedulers have run one slot" guarantee OTP gets from `erts_schedule_thr_prgr_later_op`) | At R6; **the barrier is the one genuinely-new N>1 primitive O4d needs and must be designed with R6** |

So: **O4 is N=1-shippable now on landed R1+R2.** It needs no un-landed
R-chunk to be *correct at N=1*. At N>1, the cross-scheduler routing is
already provided by R6's outbox install -- O4's signal variant rides it
with zero rework, because the variant + drain arm are built now and lie
dormant at N=1 (exactly how the other `CrossSchedSignal` variants sit
dormant today). The **one** O4 item that needs an N>1 primitive beyond
R6's existing scope is **O4d's purge barrier** (a "wait for every
scheduler to have drained its parked check-process-code requests once"
quiesce). That barrier should be co-designed with R6 (it is the same
thread-progress discipline R6's shutdown coordinator and steal-on-idle
already reason about); until N>1, the single-scheduler purge scan is
complete and correct on its own.

A loom harness for the new request/reply `IntrospectRequest` round-trip
joins the existing `loom_cross_sched_inbox` suite
(`dreamvm-resources/tests/loom_cross_sched_inbox.rs`), per ADR 0014's
"every lock-free seam ships a loom harness in the same commit" DoD --
asserting the reply is never lost and the `req_ref` correlation holds
under interleaving.

## 7. Chunked O4 roadmap

Each chunk is a cohesive commit (or small series) gated by a
real-`.beam`-fixture differential oracle (ADR 0008). Sequenced so the
substrate (O4a) lands first and the keys hang off it.

- **O4a -- introspection-signal substrate. LANDED.** Added
  `CrossSchedSignal::IntrospectRequest` (the first request/reply variant)
  + `IntrospectItems` (the snapshot-key set, `CurrentStacktrace` only at
  O4a) + `IntrospectReply` (the on-scheduler-thread reply cell) in
  `dreamvm-resources::cross_sched`; added the `pending_introspect:
  Vec<PendingIntrospect>` deferral field to `Process` (mirroring
  `pending_pdict_writes`); added the `apply_cross_sched_signal` drain arm
  that parks (not answers); added the interp-side serve at a yield-safe
  slot point (top of `Dispatcher::run`, before any reduction) that calls
  the shared `process_info_self_exec_state` builder
  (`serve_introspect_items`) and delivers the reply; added the
  requester-side intercept `try_process_info_cross_intercept` that mints a
  ref, parks the request onto the live local target, and TRAPS via the
  landed `pending_trap` substrate (an `IntrospectReply`-polling future,
  resumed by `resume_completed_traps`). At N=1 the inbox hop is elided:
  the intercept parks directly onto the local target (the routing
  function returns FIRST for every pid), so the drain arm lies dormant.
  *Reply transport decision:* the N=1 reply rides an `IntrospectReply`
  cell (an `Arc<Mutex<Option<OffHeapTerm>>>` the trap future polls) rather than a
  mailbox message -- it reuses the existing trap-resume path exactly (no
  new "BIF parks on a selective receive" primitive) and stays on-thread.
  The mailbox `{req_ref, Result}` route the design sketched is the N>1
  (R6) pickup; the observable `process_info/2` value is identical, only
  the internal route differs (the oracle pins the term, not the route).
  *Gate (green):* `process_info_cross_stacktrace.beam` -- A spawns B in a
  known NON-TAIL call chain (`worker_loop -> deeper -> innermost`, parked
  in a receive), then `process_info(B, current_stacktrace)`; differential
  against OTP 29.0.1 (MFA chain `[innermost/1, deeper/1, worker_loop/1]`
  exact; B's pid by position; the per-frame location slot a list -- DREAM
  emits `[]`, an additive structural difference). **+ loom harness**
  (`loom_introspect_reply.rs`) for the request/reply round-trip (no-loss
  + exactly-once on the reply cell).
  *Depends on:* R1, R2 (landed). N=1.

- **O4b -- stack + dictionary keys. LANDED.** Routed `dictionary`,
  `{dictionary, Key}`, `stack_size`, `catchlevel`, `label`,
  `backtrace` through the O4a substrate. Extended `IntrospectItems`
  additively (`Dictionary`, `DictionaryKey(Term)`, `StackSize`,
  `CatchLevel`, `Label`, `Backtrace` -- the `{dictionary, Key}` form
  carries the lookup key as a layer-4 `Term` in the request envelope,
  exactly as `CrossSchedSignal::Send`'s `msg` does). Extended the
  shared `process_info_self_exec_state` builder with `stack_size`
  (DREAM's `y_top` watermark, the used-stack-word analogue of OTP's
  `STACK_START - stop`), `catchlevel` (`catch_stack.len()`, the DREAM
  analogue of `p->catches`), and `label` (`'$process_label'` pdict
  read); `dictionary` / `{dictionary, Key}` / `backtrace` were already
  in the builder from O4a (self path) and now ride the cross route too.
  The builder gained two args (`y_top`, `catch_depth`) threaded at both
  entry points (the self-intercept and `serve_introspect_items`), so
  the *one builder* still serves both routes. The cross-intercept's
  key->item map recognises the six O4b keys (atom form + the
  `{dictionary, Key}` tuple form); local keys still fall through to the
  layer-6 BIF (OTP's fast/slow split). *Gate (green):*
  `process_info_cross_o4b.beam` -- A introspects B (parked in a
  `receive` inside a live `try`, pdict seeded with `colour`/`count`/
  `'$process_label'`) for every O4b key, plus two self-introspection
  probes; differential against OTP 29.0.1 (live reference captured):
  dictionary `[{K,V}]` as an order-independent set (pdict order is not
  a BEAM-semantic guarantee); `{dictionary, colour}` -> `blue`;
  `{dictionary, no_such_key}` -> `undefined`; `stack_size` an integer
  by shape (the count is layout-dependent -- DREAM `y_top` vs OTP
  `STACK_START - stop`; section-8 normalisation, same rule as
  `garbage_collection_info`); `catchlevel` `1` exactly (a semantic
  active-catch-frame count, identical in DREAM and OTP); `label` ->
  `{my_worker, 1}`; `backtrace` a non-empty binary containing the
  expected MFA names; `self_label` -> `undefined` and `self_dict` ->
  `found` proving the self-intercept path shares the same builder.
  *Depends on:* O4a. N=1.

- **O4c -- function/location/GC keys. LANDED.** Routed
  `current_function`, `current_location`, `garbage_collection_info`
  through the O4a substrate. Extended `IntrospectItems` additively
  (`CurrentFunction`, `CurrentLocation`, `GcInfo`); the
  `current_function`/`current_location` builder arms already existed
  from O4a (self path) and now ride the cross route via the
  cross-intercept's key->item map. **Reachability decision
  (`garbage_collection_info`): SNAPSHOT.** Per the sec-4 `**` note, one
  of the 11 elements (`stack_size` = OTP `STACK_START - stop`) is the
  layer-7 Y-stack watermark (`y_top`), so the whole key routes via the
  snapshot for a consistent point-in-time view (OTP computes the whole
  proplist in one `erts_process_gc_info` pass; DREAM does not split it
  across a lock boundary). The other 10 elements read the layer-6
  `Process` heap, gathered into a `dreamvm_process::GcInfoSnapshot` at
  the serve point / self-intercept (both reach the target `Process`)
  and threaded into the shared builder alongside `y_top`. The builder's
  exec-state fields were bundled into an `ExecStateSnapshot` struct so
  both entry points + the builder stay under clippy's arg cap (one
  cohesive borrow). *Necessarily-approximate `garbage_collection_info`
  values (flagged, never silently wrong; documented on
  `GcInfoSnapshot`):* DREAM's generational-`Vec` heap has no exact
  analogue for `mbuf_size` (-> `0`, no off-heap message-buffer chain),
  `recent_size` (-> `young_len`, no `HIGH_WATER` mark), and the binary
  virtual-heap quartet (`bin_vheap_size`/`bin_old_vheap_size`/
  `bin_old_vheap_block_size` -> `0`; `bin_vheap_block_size` ->
  `min_bin_vheap_size`, the closest faithful floor). The exact-analogue
  values: `heap_block_size`/`old_heap_block_size` = young/old capacity,
  `heap_size`/`old_heap_size` = young/old length, `stack_size` =
  `y_top`. *current_location source-location handling:* DREAM has no
  source locations at v0.6, so the `Loc` slot is `[]` (the same
  additive structural difference O4a documented for `current_stacktrace`
  frames); the observable `{M,F,A,Loc}` 4-tuple shape is identical to
  OTP. *Gate (green):* `process_info_cross_o4c.beam` -- A introspects B
  (parked in a `receive` at the innermost frame of a `worker -> middle
  -> inner` tail chain) for all three keys, plus a self
  `garbage_collection_info` probe; differential against OTP 29.0.1
  (live reference captured): `current_function` -> `{process_info_cross_o4c,
  inner, 1}` (MFA exact -- the chain is all tail calls so `inner/1` is
  live); `current_location` -> `{process_info_cross_o4c, inner, 1, Loc}`
  (MFA exact, `Loc` a list -- DREAM `[]`, OTP `[{file,_},{line,_}]`);
  `garbage_collection_info` -> the 11 keys in OTP's FIXED order with
  non-negative-integer values (KEYS + ORDER + types pinned, NOT the
  allocator-dependent byte counts -- the section-8 rule, same as
  `large_heap`); the self probe proves the self-intercept gathers the
  layer-6 heap snapshot too (one builder, two entry points).
  *Depends on:* O4a. N=1.

- **O4d -- live-frame purge scan (soft_purge / check_process_code).
  LANDED. The audit FALSE NEGATIVE is RESOLVED.** Replaced the
  `spawn_intent` proxy (`dreamvm-code-server/src/registry.rs`
  `has_processes_in_old` / `kill_processes_in_old`, now deleted) with a
  real per-process frame scan, self-served via the O4a substrate.
  Added `IntrospectItems::CheckProcessCode(Term)` +
  `CrossSchedSignal::CheckProcessCode` (the first request/reply variant
  whose per-process op is a BOOLEAN, not a key-term build) in
  `dreamvm-resources`; the per-process op is `process_has_live_frame_in_old`
  in `dreamvm-interp` -- the DREAM analogue of `beam_bif_load.c:1175`'s
  `is_CP` continuation-pointer loop -- which scans the target's
  `cur_module` (OTP's `rp->i` current PC), `dispatch_module`, and every
  `call_stack[].return_module` (OTP's on-stack CPs) by `Arc::ptr_eq`
  against the code server's `entry.old` generation. A frame that names
  the same module but is a clone of the CURRENT generation's Arc is NOT
  a match -- exactly OTP's "into the OLD instance" semantics (a process
  merely running the current version, or linked/registered, does not
  count). DREAM has no separate `ftrace` exception-stackdump scan
  (OTP `:1191-1214`): DREAM's caught stacktrace is a materialised BEAM
  term, not raw code pointers, so it holds no CP into the old instance.
  The orchestrator (`try_purge_orchestrate`, `dreamvm-interp`) fans the
  scan out to every other live process (the calling process scans its
  own frames in-hand), parks the in-flight state on the layer-6
  `Process.pending_purge_scan` field, TRAPS the calling process,
  collects the per-process boolean verdicts at resume, and acts:
  `soft_purge` refuses (`false`) iff any process holds a live old frame,
  else removes the old generation (`CodeServer::remove_old`) and returns
  `true`; `purge` (hard) signals the holders (`kill_pids_in_old`) and
  removes the old generation. *N=1 quiesce note:* a task-less process
  (the application_controller placeholder) never runs a slot to serve
  its parked request, so the scheduler reaps its `CheckProcessCode`
  request as `false` (`reap_taskless_introspect`) -- a task-less
  process holds no BEAM frame -- so the trapped orchestrator never
  deadlocks on a cell that would never be filled. The N>1 fan-out
  barrier (wait for every scheduler to drain its parked
  check-process-code requests once) co-designs with R6 (sec 6); the
  single-scheduler scan is complete and correct on its own.
  *Gate (green):* `purge_live_frame.beam` +
  `dreamvm-sched/tests/purge_live_frame_oracle.rs` -- a worker parked
  WITH a live frame in the OLD instance (staged by a BEAM `spawn/3` so
  its frames hold the exact Arc demoted to `entry.old`); `code:soft_purge`
  returns `false` (refuse, old generation RETAINED); after the worker is
  released and exits, `code:soft_purge` returns `true` (old generation
  DROPPED). Behavioural differential against OTP 29.0.1's documented
  `soft_purge` contract. This is the **Phoenix-rolling-reload
  correctness** proof.
  *Depends on:* O4a. N=1 correct now; the N>1 fan-out barrier
  co-designs with R6 (sec 6).

- **O4e -- trace-action frame reach (O1 follow-on). LANDED.** Wired
  the O1-deferred match-spec actions that need frame reach: `caller`
  and `process_dump`. **Both are SELF-reads, not cross-process
  snapshots** (confirmed against OTP source): in a *trace* match-spec
  they run in the traced process's OWN context at the call site, so
  they read the running frame directly and need no O4a introspection
  signal. Added the `Expr::Caller` / `Expr::ProcessDump` trace-dialect
  forms to the shared `dreamvm-ets` match-spec engine (the same
  evaluator O1 built), compiled only under `DCOMP_TRACE` (the table
  dialect rejects them, mirroring OTP's `DCOMP_ALLOW_TRACE_OPS` gate).
  Both are VALUE-producing forms (like `{self}`): they push a term onto
  the body result, so `{message, {caller}}` / `{message,
  {process_dump}}` carry the value as the appended `match_spec_result`.
  - `caller` -- the `{M, F, Arity}` of the function that CALLED the
    traced function, or the atom `undefined`. DREAM cannot reach the
    interpreter's call stack from `dreamvm-ets` (layer boundary), so
    the interpreter resolves the MFA term at the trace dispatch site --
    where it holds the live call stack -- and threads it through a new
    `MatchEnv::with_trace_context`, exactly as `caller_pid` is
    pre-resolved for `{self}`/`{node}`. The caller frame is the running
    `(cur_module, ip)` making the traced call, the DREAM analogue of
    OTP's `c_p->stop[0]` return-address CP (`erl_db_util.c:2879`).
  - `process_dump` -- the text backtrace binary, built via the SAME
    builder `process_info(P, backtrace)` uses (O4b). The backtrace
    text-formatting was extracted into the free function
    `build_backtrace_text` (`dreamvm-interp`) so the self-intercept and
    the trace action share ONE builder, mirroring OTP's single
    stack-dump printer. OTP: `matchProcessDump` (`erl_db_util.c:2756`)
    dumps `c_p` itself via `print_process_info`.
  *Gate (green):* extended the O1 `trace_matchspec_oracle`
  (`dreamvm-sched/tests/trace_matchspec_oracle.rs`) with `{caller}` and
  `{process_dump}` scenarios on the committed `trace_matchspec.beam`
  fixture; differential against OTP 29.0.1 (live probe): `caller` ->
  `{trace_matchspec, run_classify, 0}` (MFA exact -- the caller of the
  traced `classify/1`); `process_dump` -> a non-empty binary CONTAINING
  the live-frame MFA names (pinned by content per section-8
  normalisation -- the dump is a layout/allocator-flavoured debug blob,
  the same rule O4b applies to `backtrace`). Plus `dreamvm-ets` unit
  tests for the new forms (trace-dialect compile + eval, table-dialect
  rejection). **Unblocks O5's `:dbg` smoke** (the `process_dump` action
  the `dbg`/`recon` trace handlers emit).
  *Depends on:* O4b (backtrace text). N=1. **No O4a signal needed**
  (both actions are self-reads, resolved in-context at the dispatch
  site).

`current_stacktrace`/`current_function`/`current_location` for **self**
already work via the interp intercept; O4 adds only the *cross-process*
route, so the self oracles are unaffected and the cross-process oracles
are net-new fixtures.

## 8. Differential-oracle plan (per ADR 0008)

Every O4 chunk ships a cross-process `.beam` fixture run against the
`mise.toml`-pinned OTP 29.0.1, asserting DREAM's `process_info(Other,
Key)` reply matches OTP's term-for-term, with the section-7
normalisation from the observability doc:

- **Pins pids/refs structurally** ("a pid in position N"), reusing the
  existing dist/ETF pid-normalisation -- the requester/target pids and
  the `req_ref` are not asserted as exact values.
- **Stacktraces** assert the MFA sequence + the `{file, line}` presence
  (line *numbers* assert presence/structure, not exact values where
  they are erlc-layout-dependent; the MFA chain is exact).
- **`backtrace`** asserts the binary is non-empty text and contains the
  expected MFA names (not byte-exact -- the text format is
  allocator/layout-flavoured; OTP itself documents it as a debug dump).
- **`garbage_collection_info`** asserts the 11 keys in OTP's fixed
  order with integer values present (not exact byte counts -- those are
  allocator-dependent and legitimately differ, same rule the
  observability doc applies to `large_heap`).
- **soft_purge (O4d)** asserts the *verdict* (`false` when a live frame
  exists, `true`/`ok` when clear) and the post-purge process state
  matches OTP -- this is a behavioural oracle, not a term-shape oracle.

The oracle fixtures live in `dreamvm-acceptance` (or `dreamvm-trace`
once O8 extracts it), under the standard ADR-0008
regeneration-is-audited rule.

## 9. Stewardship reconciliation

- **ADR 0014 (lock-free per-scheduler).** Honoured: no shared
  `ProcessImpl`, no lock over another scheduler's state. The only
  cross-thread operations are MPSC enqueues (request onto the target's
  inbox, reply onto the requester's mailbox) -- both already part of
  R1/R2. The target reads only *its own* state, in *its own* dispatch
  context. This is OTP's exact discipline
  (`erl_proc_sig_queue.c:5397` runs `erts_process_info` on `c_p`).
- **resilience.md (no `block_on` in a BIF; degrade gracefully).** The
  requester *traps* (does not block the scheduler) while awaiting the
  reply -- the sanctioned async path, not the banned synchronous
  `block_on`. A request to a dead/exiting target is a silent no-op reply
  (the requester's trap resolves to the OTP `undefined`/`badarg` shape
  per OTP's dead-target handling), never a VM crash.
- **beam-compatibility.md (shapes are compat surface).** The reply term
  shapes are pinned by the section-8 oracle against OTP 29.0.1; the
  internal *route* (snapshot vs local) differs from OTP for `catchlevel`
  / `stack_size` (DREAM's layer-7 stack placement) but the *observable
  term* is identical -- an additive structural difference, not a
  semantic divergence.
- **simplicity.md (one builder, no costume).** The snapshot logic is
  written once (`process_info_self_exec_state`) and shared by the self
  intercept and the cross-process responder, mirroring OTP's single
  `erts_process_info`. No second introspection engine.

## 10. References

- `docs/decisions/0016-beam-observability-surface.md` -- O4 is the
  highest-leverage observability substrate chunk (this doc is its
  detail; an amendment note points here).
- `docs/design/beam-observability-surface.md` section 4 + section 9 O4
  -- the key cluster and the chunk slot this doc fills.
- `docs/decisions/0014-multi-scheduler-runtime.md` -- the per-scheduler
  lock-free `ProcessTable` constraint; R1 (`CrossSchedSignal`), R2
  (inbox + drain), R6 (N>1 flip) this doc builds on / sequences against.
- `docs/design/multi-scheduler-runtime.md` -- the R-series chunk
  definitions.
- `docs/stewardship/resilience.md` (trap not block; degrade on
  user-facing input), `beam-compatibility.md` (shapes are compat
  surface), `simplicity.md` (one builder).
- OTP source (OTP 29.0.1, `~/github/erlang/otp/`):
  `erts/emulator/beam/erl_bif_info.c` (pi_args flags table 813-855;
  dispatch fast/slow split 1374-1418; send_signal 1480-1501; key
  builders -- dictionary 1963-1972, stack_size 2050-2057,
  garbage_collection 2072-2094, garbage_collection_info 2096-2105,
  sequential_trace_token 2161-2166, catchlevel 2168-2170, backtrace
  2172-2181, label 2304-2318, current_function 2341-2377,
  current_stacktrace 2396-2446);
  `erts/emulator/beam/erl_proc_sig_queue.c` (request signal build
  3075-3189; self-serve handler + reply 5316-5421; CLA/copy_literals
  request 3436 as the request/reply precedent);
  `erts/emulator/beam/erl_process_dict.c:244-295` (dictionary copy);
  `erts/emulator/beam/erl_gc.c:3627-3695` (gc_info 11-key proplist);
  `erts/emulator/beam/erl_process.c` (CPC system task: 461, 10859-10870)
  + `beam_bif_load.c` (check_process_code stack scan 1149-1217, esp. the
  `is_CP` continuation-pointer loop 1175-1184; purge thread-progress
  barrier 2180).
- DREAM source: `dreamvm-interp/src/lib.rs`
  (`try_process_info_self_intercept` 9195-9214; `process_info_self_exec_state`
  16033; `build_stacktrace_term` 16094; `ProcessImpl` fields
  call_stack 1383 / y_stack 1368 / catch_stack 1438 / pdict 1497 / ip
  1394); `dreamvm-bif-erlang/src/process.rs` (`bif_process_info`
  3658-4250, the stubbed cross-process keys);
  `dreamvm-process/src/process.rs` (`Process` fields + the
  `pending_pdict_writes` 1313 / `pending_apply_fun` 1277 deferral
  precedent the new `pending_introspect` field mirrors);
  `dreamvm-resources/src/cross_sched.rs` (`CrossSchedSignal` enum 76-149,
  the new `IntrospectRequest` variant's home);
  `dreamvm-sched/src/run_loop/drain.rs` (`drain_scheduler_inbox` 284,
  `apply_cross_sched_signal` 298, the new park-arm's home);
  `dreamvm-sched/src/routing.rs` (`home_scheduler`, the N=1-elide point);
  `dreamvm-code-server/src/registry.rs` (`has_processes_in_old` 780 /
  `kill_processes_in_old` 813, the proxy O4d replaces; KNOWN-INCORRECT
  note 764);
  `dreamvm-resources/tests/loom_cross_sched_inbox.rs` (the loom suite the
  O4a round-trip harness joins).
