# Substrate cleanup 02: trap state onto `Process`, kill the global trap registry

> **Status:** scoped, ready to start AFTER #01 (eliminate sync block_on)
> lands. The two refactors are independent in shape but the inventory in
> #01 surfaces every BIF this one touches.
> **Backlog item:** *Substrate architecture cleanups* #2.
> **Rough size:** 2-3 sessions. Touches every BIF crate that calls
> `async_bif::arm` plus the interpreter, scheduler, and process crates.
> **Why it's second:** eliminates the cross-thread visibility class the
> Phase 6.3 thread-split couldn't fully isolate. Also a precondition for
> multi-scheduler (per-process trap state has no global to contend on).

## What this is

Today the trap substrate has three globals:

1. `async_bif::registry()` -- `&'static Mutex<HashMap<Pid, PendingTrap>>`
   keyed by process pid. Every `arm` and every `drain` locks it.
2. `async_bif::PENDING_TRAP` -- a `thread_local!` `Cell<bool>` set by
   a trapping BIF body to signal "I trapped" to the dispatcher.
3. `async_bif::CURRENT_PID` -- a `thread_local!`
   `RefCell<Option<Pid>>` published by the scheduler around each
   slot's dispatch so a BIF body can recover its caller.

All three exist because `BifFn = fn(&[Term]) -> Result<Term,
Exception>` has no channel to signal "I trapped" other than a global
flag. The substrate gap Phase 6.3 surfaced -- worker thread's
`tx.send` returning Ok yet drive thread's `try_recv` always returning
Empty -- almost certainly lives at the interaction between the global
registry and the cross-thread arm/drain shape.

This refactor pushes the trap state onto the `Process` directly,
returns trapping from the BIF as a typed value, and deletes the
three globals.

## Target shape

### `BifFn` signature change

Today:
```rust
pub type BifFn = fn(&[Term]) -> Result<Term, Exception>;
```

Target:
```rust
pub enum BifReturn {
    /// Synchronous return: place this in X[0] and continue.
    Value(Term),
    /// Trap: park the caller, install this future on the Process,
    /// resume X[0] with its output when it completes.
    Trap(Box<dyn Future<Output = Term> + Send + 'static>),
}

pub type BifFn = fn(&[Term]) -> Result<BifReturn, Exception>;
```

(The `Box<dyn Future>` shape keeps the signature object-safe across
the BIF table; the alternative is an enum-of-concrete-futures, which
forces every BIF crate to share a unified future type.)

### `Process` gains a trap-future field

```rust
pub struct Process {
    // ...existing fields...

    /// Pending trap: the future the scheduler polls at slot entry to
    /// see if the parked caller is ready to resume. Set when the
    /// process transitions to `TrapWaiting`; consumed (`take()`-d)
    /// when the scheduler resumes it.
    trap_future: Option<Pin<Box<dyn Future<Output = Term> + Send + 'static>>>,
}
```

### Dispatcher: route Trap up as `InterpError::Trapped`

Today:
```rust
let result = bif_fn(args);
if async_bif::take_pending_trap() {
    return Err(InterpError::Trapped { resume_ip });
}
result
```

Target:
```rust
match bif_fn(args) {
    Ok(BifReturn::Value(v)) => /* place in X[0], continue */,
    Ok(BifReturn::Trap(future)) => {
        return Err(InterpError::Trapped { resume_ip, future });
    }
    Err(exc) => /* raise */,
}
```

The `InterpError::Trapped` variant carries the future. The scheduler
installs it on the `Process` and marks the process `TrapWaiting`.

### Scheduler: install future at park, poll at slot entry

Today (`scheduler.run_one`):
```rust
self.resume_completed_traps();   // calls async_bif::drain, walks the global registry
let pid = self.pool.dequeue();
// ... drive the slot ...
```

Target:
```rust
self.poll_trap_futures();   // iterate self.table.trap_parked() and poll each
let pid = self.pool.dequeue();
// ... drive the slot ...
```

`poll_trap_futures` walks every process currently in `TrapWaiting`,
polls its `trap_future` field with a `noop_waker` context, and:
- on `Poll::Ready(result)`: write `result` into the process's `X[0]`,
  drop the future, transition `TrapWaiting -> Runnable`, re-enqueue
  on the pool.
- on `Poll::Pending`: leave it parked.

The Trap variant in `InterpError`:
```rust
pub enum InterpError {
    // ...existing variants...
    Trapped {
        resume_ip: usize,
        future: Pin<Box<dyn Future<Output = Term> + Send + 'static>>,
    },
}
```

In the `Err(InterpError::Trapped { resume_ip, future })` arm of
`run_one`, install the future on the `Process` and park:
```rust
if let Some(proc) = self.table.get_mut(&pid) {
    proc.status = ProcessStatus::TrapWaiting;
    proc.trap_future = Some(future);
}
self.pool.park(&pid);
```

### `trap_io` becomes a small helper

Today (`dreamvm-bif-inet/src/trap.rs`):
```rust
pub fn trap_io<F>(fut: F) -> Result<Term, Exception>
where F: Future<Output = Term> + Send + 'static
{
    let handle = Handle::try_current()?;
    match async_bif::current_pid() {
        Some(owner) => {
            let (tx, rx) = std::sync::mpsc::channel();
            handle.spawn(async move { tx.send(fut.await); });
            async_bif::arm(owner, rx);
            async_bif::set_pending_trap();
            Ok(Term::atom("trap"))
        }
        None => Ok(handle.block_on(fut)),
    }
}
```

Target:
```rust
pub fn trap_io<F>(fut: F) -> Result<BifReturn, Exception>
where F: Future<Output = Term> + Send + 'static
{
    // No registry; no thread-locals; no current_pid lookup. The
    // BIF body just returns the future; the dispatcher routes it
    // up and the scheduler installs it on the parked Process.
    Ok(BifReturn::Trap(Box::pin(fut)))
}
```

The OFF-SLOT fallback (`block_on` for unit tests / HO BIF re-entry)
goes away because the caller is the dispatcher, which always has a
slot.

## Why this is cleaner

1. **No global mutex.** Each trap's future lives on its own process.
   No cross-thread visibility class. The Phase 6.3 substrate gap
   (worker's `tx.send` Ok / drive thread's `try_recv` Empty) cannot
   exist in this shape: there's no channel between worker and
   scheduler at all -- the scheduler polls the future directly.

2. **No thread-local signalling.** Whether a BIF trapped is in the
   return value, not a side effect. Robust under any thread-shape
   (current daemon, thread-split daemon, multi-scheduler).

3. **No `current_pid` thread-local.** The BIF body doesn't need to
   know its own pid -- the future is owned by the process anyway.
   The scheduler tracks the binding.

4. **Multi-scheduler-ready.** Each scheduler thread owns its own
   processes. Trap futures are per-process. No contention with
   other schedulers.

5. **Cancel-on-exit is free.** When a process exits, dropping the
   `Process` drops its `trap_future`. The driver task is no longer
   reachable, gets dropped on the next tokio gc pass. No
   `async_bif::cancel` call needed.

## Migration path

The scheduler needs to poll futures, which requires a tokio runtime
context for any future that uses `tokio::spawn` or async I/O. Options:

- **Option A: poll under `handle.enter()`.** The scheduler thread is
  already in `handle.enter()` (per Phase 6.3 thread-split shape).
  Polling a future there works as long as the future doesn't itself
  call `block_on`. If we land #01 first, no futures call `block_on`
  in BIF bodies. ✓
- **Option B: poll on a tokio task.** Spawn a polling task that
  receives "poll this future" commands. More indirection; only
  needed if Option A has issues.

Recommend Option A. It mirrors what `async_bif::drain` already does
today (`try_recv` on a channel under the scheduler's runtime context).

## Crates affected

1. **`dreamvm-resources/src/async_bif.rs`** -- delete the registry, the
   `PENDING_TRAP` thread-local, the `CURRENT_PID` thread-local, and
   the `arm` / `drain` / `cancel` / `retain` / `set_current_pid` /
   `clear_current_pid` / `set_pending_trap` / `take_pending_trap`
   functions. Keep `CompletedTrap` if it's still useful for the
   scheduler's resume path.
2. **`dreamvm-process/src/process.rs`** -- add the `trap_future`
   field. Add a method to install / take / drop it. Update
   `ProcessStatus::TrapWaiting` doc to reference the new field.
3. **`dreamvm-bif-erlang/src/lib.rs`** (where `BifFn` is defined) --
   change the signature to return `BifReturn`.
4. **`dreamvm-bif-inet/src/trap.rs`** -- rewrite `trap_io` to return
   `BifReturn::Trap(Box::pin(fut))`. Delete the OFF-SLOT path.
5. **Every BIF crate that calls `trap_io`** -- the call sites are
   unchanged (the helper handles the wrap). The BIF's return type
   changes from `Result<Term, Exception>` to `Result<BifReturn,
   Exception>` and `Ok(term)` becomes `Ok(BifReturn::Value(term))`.
   Mechanical sweep across `dreamvm-bif-inet`, `dreamvm-bif-ssl`,
   `dreamvm-bif-pg`, `dreamvm-bif-file`, `dreamvm-bif-crypto`,
   `dreamvm-bif-asn1`, `dreamvm-bif-jiffy`, `dreamvm-bif-lists`,
   `dreamvm-bif-maps`, `dreamvm-bif-erlang`, `dreamvm-bif-traits`.
   The `#[bif]` macro at `dreamvm-bif-macro` does the wrap
   automatically if updated once.
6. **`dreamvm-interp/src/lib.rs`** -- update the dispatcher's BIF
   call sites (the ~6 `take_pending_trap` call sites) to consume
   `BifReturn`. Add `future` field to `InterpError::Trapped`.
7. **`dreamvm-sched/src/lib.rs`** -- add `poll_trap_futures()` (new
   slot-entry drain). Update `Err(InterpError::Trapped { resume_ip,
   future })` arm to install the future on the Process. Delete the
   `resume_completed_traps` call and the `has_pending_traps` getter
   (replace with `self.table.any_trap_parked()` or similar).
8. **`dreamvm-cli/src/daemon_cmd.rs`** -- remove the `scheduler.
   has_pending_traps()` check in the run loop's busy decision.
   Replace with whatever the new substrate exposes.

## Testing

Per-crate:
- `dreamvm-resources/src/async_bif.rs` tests get deleted along with
  the registry.
- `dreamvm-process` gets a new `trap_future` round-trip test.
- `dreamvm-sched` gets a `poll_trap_futures` test (mock a process
  with a ready future; assert resume).

Integration:
- The minimal-daemon harness (task #11) becomes the natural place
  for cross-thread trap+resume validation.
- Phase 6.3 single-daemon test should pass after this lands (or get
  much closer; #9 is the other prereq).

## Open questions

- **`Box<dyn Future>` performance.** Each trap is a heap allocation.
  Acceptable in practice (a process traps O(seconds), not O(slots)),
  but worth measuring. If it shows up, the alternative is a tagged
  enum-of-concrete-futures shared across BIF crates -- harder to
  evolve, more performant.

- **Should `BifReturn::Trap` carry a "category" tag?** Today the trap
  registry has uniform behaviour. If we want different categories
  (timer-based traps, socket-based traps, port-based traps) to
  surface differently to the scheduler (e.g., for tracing), the
  enum can grow:
  ```rust
  enum BifReturn {
      Value(Term),
      Trap { future: ..., category: TrapCategory },
  }
  ```
  Skip for v1; revisit if observability needs it.

- **`Waker` and re-poll on driver readiness.** A naive
  `poll_trap_futures` calls `poll` on every parked process every
  slot, even if the future isn't ready. For O(1000) parked
  processes per scheduler this is fine; for O(100k) it's not. If
  the count grows, use a real `Waker` that re-enqueues the
  process on readiness, and `poll_trap_futures` becomes
  `drain_ready_trap_processes` (re-enqueued ones only).

## What's intentionally NOT in scope

- Multi-scheduler invariants beyond "each Scheduler owns its own
  processes." A real multi-scheduler design lands separately.
- Replacing `tokio::spawn` inside `trap_io` callers with anything
  else. The future still gets spawned onto tokio workers.
- Trace integration. That's task #10.
