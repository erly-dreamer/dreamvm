# Trap substrate refactor design

Move trap state from a global `async_bif::registry` + thread-locals
onto the `Process` directly. Closes task #4.

Read-only design report (2026-06-04). Owner: post-v0.5 substrate
sweep.

## Why

Today's trap substrate has:

1. **Global `async_bif::registry`** -- `Mutex<HashMap<Pid, PendingTrap>>`
   in `crates/dreamvm-resources/src/async_bif.rs`. Every `arm`,
   every `drain`, every `cancel` locks it. Cross-thread visibility
   of the trap slot is fragile (the Phase 6.3 substrate gap that
   couldn't be fully isolated lives in this seam).
2. **Thread-local `PENDING_TRAP`** flag (`Cell<bool>`) signalling
   from BIF body to dispatcher.
3. **Thread-local `CURRENT_PID`** so a BIF body can identify itself
   for `arm`.

Per `docs/stewardship/resilience.md` ("Single-scheduler assumptions
accrete silently"), the global lock is a serialisation bottleneck
for v0.6 multi-scheduler; the per-process slot is the multi-scheduler-
ready shape.

The pg block_on chunk (commit `aaf436d`) also surfaced a second
limitation: `TrapResult = Term` cannot inject exceptions at resume,
so pg encodes `PgClientError` as a term. The new shape fixes this
by carrying `Result<Term, Exception>` through the trap future.

## Current substrate inventory

### Global registry (`dreamvm-resources/src/async_bif.rs`)

| Symbol | Line | Role |
| ------ | ---- | ---- |
| `REGISTRY: OnceLock<Mutex<Registry>>` | 128-134 | Global lock on `HashMap<Pid, PendingTrap>` |
| `fn arm(owner, rx)` | 177 | Lock -> insert; called per-trap from BIF body |
| `fn drain()` | 212 | Lock -> try_recv all entries; called each scheduler slot |
| `fn has_pending()` | 273 | Lock -> `!pending.is_empty()`; called by drive loop |
| `fn cancel(owner)` | 281 | Lock -> remove; called from process exit cleanup |
| `fn retain(pred)` | 295 | Lock -> `HashMap::retain`; called at slot start |
| `pub type TrapResult = Term` | 89 | Exceptions cannot be injected asynchronously |

### Thread-locals

| Symbol | Line | Role |
| ------ | ---- | ---- |
| `PENDING_TRAP: Cell<bool>` | 140 | BIF sets -> dispatcher reads; 1-bit channel |
| `CURRENT_PID: RefCell<Option<Pid>>` | 148 | Scheduler writes per slot, BIF reads to `arm` |

### Interpreter consumption (`dreamvm-interp/src/lib.rs`)

Six `take_pending_trap()` call sites, each after a
`bif_table.dispatch(...)` success:

- 5190 (apply_fun -> BIF, non-tail)
- 5690 (op_call_ext -> BIF)
- 6245 (op_call_ext_only, tail BIF)
- 8524 (apply_fun closure body -> external BIF)
- 8764 (Apply opcode -> BIF)
- 9023 (ApplyLast opcode -> BIF)

Each emits `DispatchStep::Trap { resume_ip }` -> `InterpError::Trapped`
via `finalize_step` (line 4082-4084).

### `trap_io` helper (`dreamvm-bif-inet/src/trap.rs`)

Lines 44-88. Pattern every trapping BIF follows:
1. `async_bif::current_pid()` -> Some(owner) -> trap path, None -> sync `block_on` fallback.
2. Spawn tokio task, `tx.send(fut.await)`.
3. `async_bif::arm(owner, rx)`.
4. `async_bif::set_pending_trap()`.
5. Return `Ok(Term::atom("trap"))` placeholder.

### Callers (BIF crates)

- `dreamvm-bif-inet/src/tcp.rs`: 385, 424, 480, 654, 698, 739 -- accept/recv/send/connect.
- `dreamvm-bif-ssl/src/tls.rs`: 698, 805, 867, 905, 946, 1020 -- accept/recv/send/close.
- `dreamvm-bif-pg/src/dispatch.rs`: 197, 230, 260 -- pg queries.
- `dreamvm-port/src/port.rs`: 348 -- port stdin write.

Direct `async_bif::current_pid()` reads outside `trap_io`:
`tcp.rs:340, 379, 421, 476`; `tls.rs:419, 693, 802` -- used for
resource ownership attribution before `trap_io`. These need a
different mechanism after `CURRENT_PID` is deleted (see Q5).

### Scheduler sites (`dreamvm-sched/src/lib.rs`)

| Line | Action |
| ---- | ------ |
| 1012 | `set_current_pid` before slot |
| 1020 | `clear_current_pid` after slot |
| 1268-1290 | `Err(InterpError::Trapped)` arm -> sets `TrapWaiting`, parks |
| 1818-1881 | `fn resume_completed_traps` -- calls retain, drain, writes X[0], wakes |
| 1555 | `cancel(pid)` in `close_owned_ports` |
| 2289-2290 | `fn has_pending_traps()` -> `async_bif::has_pending()` |

Caller of `has_pending_traps`: `crates/dreamvm-cli/src/daemon_cmd.rs:1036`.

## Proposed shape

### `BifReturn` -- replaces `Result<Term, Exception>` at the boundary

```rust
pub enum BifReturn {
    /// BIF produced a value normally.
    Term(Term),
    /// BIF cannot complete synchronously; hand the future to the
    /// dispatcher. Resolves to `Result<Term, Exception>` so async
    /// errors can inject an exception at resume.
    Trap(Pin<Box<dyn Future<Output = Result<Term, Exception>> + Send + 'static>>),
}

pub type BifFn = fn(args: &[Term]) -> Result<BifReturn, Exception>;
```

`Result<BifReturn, Exception>` covers all three exits: sync value,
sync exception, async delegation. The outer `Err` is sync (bad arg,
wrong arity). The inner `Trap` future's `Result` covers async errors
that `TrapResult = Term` currently cannot express.

### `InterpError::Trapped` -- carries the future directly

```rust
pub enum InterpError {
    // ... existing variants unchanged ...
    Trapped {
        resume_ip: usize,
        future: Pin<Box<dyn Future<Output = Result<Term, Exception>> + Send + 'static>>,
    },
}
```

Interpreter extracts the future from `BifReturn::Trap` at the
dispatch site (replacing the `take_pending_trap()` check) and
threads it up.

### `Process.pending_trap` -- future slot on the process

```rust
// in crates/dreamvm-process/src/process.rs
pub type TrapFuture = Pin<Box<dyn Future<Output = Result<Term, Exception>> + Send + 'static>>;

pub struct Process {
    // ... existing fields ...
    /// In-flight trap future. `Some` iff `status == TrapWaiting`.
    pub pending_trap: Option<TrapFuture>,
}
```

`Process` is layer 6; `TrapFuture` only imports
`std::future::Future`, `dreamvm_error::Exception`, `dreamvm_term::Term`
-- all already in `dreamvm-process`'s dep graph. No layer violation.

### Scheduler: install + poll

```rust
// In the Err(InterpError::Trapped { resume_ip, future }) arm:
if let Some(proc) = self.table.get_mut(&erl_pid) {
    proc.status = ProcessStatus::TrapWaiting;
    proc.pending_trap = Some(future);
}
// task.interp.ip = resume_ip; pool.park; return Waiting(erl_pid)
```

`resume_completed_traps` polls per-process futures:

```rust
fn resume_completed_traps(&mut self) {
    for pid in self.trap_parked_pids() {
        let proc = self.table.get_mut(&pid).unwrap();
        let Some(fut) = proc.pending_trap.as_mut() else { continue };
        let cx = &mut noop_context();
        match fut.as_mut().poll(cx) {
            Poll::Pending => continue,
            Poll::Ready(Ok(result)) => {
                proc.pending_trap = None;
                proc.status = ProcessStatus::Runnable;
                if let Some(task) = self.pool.get_task_mut(&pid) {
                    task.interp.x_regs[0] = result;
                }
                self.pool.wake(pid);
            }
            Poll::Ready(Err(exc)) => {
                proc.pending_trap = None;
                proc.status = ProcessStatus::Runnable;
                if let Some(task) = self.pool.get_task_mut(&pid) {
                    task.interp.pending_exception = Some(exc);
                }
                self.pool.wake(pid);
            }
        }
    }
}
```

### `has_pending_traps` -- no global registry

```rust
pub fn has_pending_traps(&self) -> bool {
    self.table.iter_pids().any(|pid| {
        self.table.get(&pid)
            .map(|p| p.status == ProcessStatus::TrapWaiting)
            .unwrap_or(false)
    })
}
```

O(n_processes) but called once per idle drive loop iteration.

## Migration order

**Chunk 1**: `BifReturn` + `BifFn` signature in dreamvm-bif-erlang.
Change `pub type BifFn = fn(&[Term]) -> Result<Term, Exception>` to
`Result<BifReturn, Exception>`. Update every BIF to return
`Ok(BifReturn::Term(term))`. Mechanical, self-contained. No trap
behaviour changes.

**Chunk 2**: `TrapFuture` + `Process.pending_trap` in dreamvm-process.
Add the field (initialised `None`). Add `TrapFuture` type alias.
No callers change yet.

**Chunk 3**: `InterpError::Trapped` carries the future + interpreter
dispatch sites. Change `DispatchStep::Trap` and
`InterpError::Trapped` to carry `future`. Update all six
`take_pending_trap()` sites to extract from `BifReturn::Trap`.
Remove `set_pending_trap` / `take_pending_trap` from `async_bif`.
The `PENDING_TRAP` thread-local is deleted.

**Chunk 4**: Scheduler installs + polls. Rewrite the
`Err(InterpError::Trapped)` arm to install `proc.pending_trap`.
Rewrite `resume_completed_traps` to poll per-process futures.
Delete `async_bif::drain`, `retain`, `arm`. Rewrite
`has_pending_traps`. Global registry eliminated.

**Chunk 5**: `CURRENT_PID` + `trap_io` cleanup in
dreamvm-bif-{inet,ssl,pg}, dreamvm-port. Rewrite `trap_io` to just
return `BifReturn::Trap(Box::new(fut))` directly -- no tokio spawn,
no channel, no `current_pid` lookup. Delete `set_current_pid`,
`clear_current_pid`, `current_pid`. The `CURRENT_PID` thread-local
is deleted.

**Chunk 6**: gut `dreamvm-resources/src/async_bif.rs`. The module
only contains `error_closed_term` and `trap_trace_enabled` after
chunks 3-5. Decide whether to keep the file or inline the trace
helper.

## Multi-scheduler readiness

The new shape is clean for multi-scheduler (per
`docs/stewardship/resilience.md`).

Old shape baked in: global Mutex contended across all schedulers.
New shape: `pending_trap` lives on `Process`, owned by
ProcessTable. Each scheduler's `resume_completed_traps` only polls
futures on processes it currently owns -- no cross-scheduler
coordination, no global lock.

Under v0.6 work-stealing: a process is always owned by one
scheduler at a time; the owning scheduler drives the trap poll.
The new shape preserves that. Additive at v0.6.

Answer to "would this be different if I knew multi-scheduler was
coming?" -- no. The per-process slot IS the per-scheduler-shard
shape.

## Tests that must stay green

| Test | What it covers |
| ---- | -------------- |
| `dreamvm-sched/tests/async_bif_trap.rs` | Full K1 integration: park/resume, no-wedge, 100-acceptor stress, exit-while-parked, DOWN suppression, `has_pending_traps` transitions |
| `dreamvm-sched/tests/async_io_delivery.rs` | Socket active-mode + trap share slot drain |
| `dreamvm-acceptance/tests/cluster.rs` | Multi-process cluster with SSL + TCP trapping BIFs |
| `dreamvm-bif-pg/tests/bif_dispatch.rs` | pg BIF trap-io path |
| `dreamvm-port/tests/oracle.rs` | Port stdin write via `trap_io` |
| `dreamvm/tests/phase6_3_liveview_mount.rs` | LiveView + PostgreSQL + SSL trapping BIFs e2e |
| `dreamvm-resources/src/async_bif.rs` unit tests | OLD substrate; delete/replace |

The registry unit tests at `async_bif.rs:349-421` test the
structure being removed. Replace with tests that construct a
`TrapFuture`-carrying `Process`, poll with a no-op waker, verify
the `Result<Term, Exception>` outcome including exception injection.

## Open questions

**Q1: Waker / polling strategy.** RESOLVED (2026-06-04 fresh-eyes
audit). Audit found that the original phrasing -- "no-op context
works for tokio JoinHandle / oneshot::Receiver" -- is **structurally
unsound** when combined with chunk 5's stated rewrite (delete the
tokio spawn + channel, return `BifReturn::Trap(Box::new(fut))`
directly). Raw tokio I/O futures (e.g. `gen_tcp:recv`, `ssl:read`)
register interest with the tokio reactor through their `Waker`;
polled with a `noop` waker they return `Pending` indefinitely and
never re-poll. The chunk-5 rewrite as originally described is a
**deadlock**.

Decision: keep the existing spawn-task + `std::sync::mpsc::channel()`
indirection in `trap_io` ((see `crates/dreamvm-bif-inet/src/trap.rs`
lines 62-73). `trap_io` still spawns the user future on the tokio
runtime via `Handle::spawn`, the future sends its `Result<Term,
Exception>` through a `oneshot::Sender`, and `BifReturn::Trap`
wraps the `oneshot::Receiver`. The `Receiver` is itself a future that
COMPLETES (rather than re-polls) when the sender side is dropped or
sends a value -- so the scheduler's `try_recv`-equivalent (or
`Future::poll` against the receiver with a no-op waker) succeeds
because the future is already-ready by construction, not because the
waker needs to drive it.

Chunk 5 effort revised: the spawn-and-channel pattern is preserved;
what changes is the `BifFn` return type from a placeholder Term to
the actual receiver-wrapped future. The `CURRENT_PID` thread-local
is the only thing that goes away.

**Q2: Exception injection at resume_ip.** RESOLVED. `ProcessImpl`
already has a `pub exception: Option<Exception>` field
(`crates/dreamvm-interp/src/lib.rs` line 967). Chunk 4's scheduler-side
poll writes to `task.interp.exception` (not `pending_exception` --
naming corrected). The dispatch loop already consumes it at slot
entry; `#[bif]` wrappers populate the same field on synchronous
`Err`, so the async path piggy-backs on existing plumbing. Q2 closed.

**Q3: Off-slot `block_on` fallback in `trap_io`.** Currently when
`current_pid() == None`, `trap_io` does `block_on(fut)`. With the
new shape, the BIF returns `BifReturn::Trap(Box::new(fut))` and
there's no slot to install it on. Options: (a) BIF tests drive a
scheduler; (b) `trap_io` keeps a detection path -- if no scheduler
context exists, poll the future to completion synchronously before
returning `BifReturn::Term(result)`. Option (b) preserves the
off-slot test shape.

**Q4: Port write via `trap_io`.** `dreamvm-port/src/port.rs:348`
calls `dreamvm_bif_inet::trap_io(fut)` from the port BIF, returning
`Result<Term, Exception>`. With `BifReturn` as the new return type,
`trap_io` returns `Result<BifReturn, Exception>` and the port BIF's
own `BifFn` must return that. Every BIF-table type in every crate
needs its local `BifFn` alias updated in chunk 1.

**Q5: ssl/tls.rs lines 419, 693, 802** -- direct
`async_bif::current_pid()` reads outside `trap_io`. RESOLVED
(2026-06-04 audit). Decision: **keep `CURRENT_PID` solely for
resource attribution**; rename the public surface to
`owning_pid_attribution()` with a scope-doc note explicitly stating
"MUST NOT be used for trap arming." The thread-local stays, but its
purpose narrows to socket-handle ownership at construction time.
Passing the owner PID through every `BifFn` would be a much larger
signature change spreading across every BIF crate; the resource-
attribution use case is bounded and well-localised. Chunk 5's
"delete CURRENT_PID" goal is reframed: delete the
`set_pending_trap` / `take_pending_trap` mechanism (`async_bif`
chunk 6), but `CURRENT_PID` is preserved with a renamed surface and
a scope-doc note pointing at this Q5 closure.

**M1: pg's `Result<Term, Exception>` cleanup.** Audit finding from
2026-06-04. The Why section advertises async-error injection as
fixing pg's `PgClientError`-as-term workaround
(`crates/dreamvm-bif-pg/src/dispatch.rs` line 194 documents this);
no chunk in the migration ports pg's three `trap_io` calls to surface
`Err(Exception)` through the inner future. Add **chunk 5.5**
(or extend chunk 5): rewrite `pg`'s `bif_which_groups` /
`bif_get_members` / `bif_get_local_members` so their inner
`Result<Term, PgClientError>` becomes
`Result<Term, Exception>` and surfaces through the trap future. The
"PgClientError as term" wrapping is then deletable.

**S1 (intermediate state between chunks 3 and 4)**: Chunks 3 and 4
each say "standalone (compiles + passes tests on its own)" while also
saying "3 and 4 must be sequential." Both can be true only if
chunk 3 lands a transient bridge: `pending_trap` holds the future and
the **old** drain still runs against it. Spell this out in chunk 3's
DoD: "compiles; new `Process.pending_trap` field carries the future;
the OLD `async_bif::Registry::drain` is still consulted; tests pass
because both paths route to the same `Process.pending_trap`."
Chunk 4 then deletes the old registry path.

**T1/T2 (test list gaps)**: add to the "Tests that must stay green"
table:
- `dreamvm-bif-pg` async-Err round-trip: a constructed test where a
  trapping BIF asynchronously returns `Err(Exception)` and the
  calling `.beam` `try/catch` matches the reason.
- `dreamvm-port` / `dreamvm-bif-pg` off-slot `block_on` fallback
  path: explicitly named in chunk 5's DoD.

## Effort estimate

| Chunk | Scope | Effort |
| ----- | ----- | ------ |
| 1 | BifReturn + BifFn signature | Mechanical, single session; two prior agent attempts hit context wall, see plan.md |
| 2 | TrapFuture + Process.pending_trap | DONE (commit `f8d4c9d`) |
| 3 | `InterpError::Trapped` carries future; 6 interp sites; chunk-3 bridge per S1 | Single session, careful |
| 4 | Scheduler poll + drain rewrite; delete old `async_bif::drain` | Single session, careful |
| 5 | `trap_io` chunk: BifFn return shape (NOT removing spawn-task/channel per Q1); `CURRENT_PID` rename to `owning_pid_attribution()` per Q5 | Multi-crate sweep |
| 5.5 | pg `PgClientError -> Exception` cleanup per M1 | Small commit |
| 6 | `async_bif.rs` final cleanup (deletes the trap-arming side only) | Small commit |

**Total: 5-7 focused sessions.** Chunks 1-2 are independent and
can run in parallel; chunk 2 is DONE. Chunks 3-4 must be sequential
with chunk 3's bridge per S1. Chunk 5 depends on 1+4. Chunk 5.5 is
optional but unlocks the headline benefit. Chunk 6 depends on
everything.
