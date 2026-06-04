# apply_fun trap+resume substrate

Closes task #54. Read-only design report (2026-06-04). Owner:
post-v0.5 substrate sweep. Depends on the BifReturn shape proposed
in `trap-state-on-process-design.md` (task #4); **chunks 1, 2, AND
3 of that plan must land first** (audit revision 2026-06-04:
chunk 3 introduces the `InterpError::Trapped { future }` carry +
the 6 BifReturn match-arms that this design's chunk 3 dispatcher
extends).

## 1. Why

Two compounding problems.

### 1a. Closure-side receive cannot park

`ProcessImpl::apply_fun_inner` (`crates/dreamvm-interp/src/lib.rs:3129`)
runs the user-supplied fun via a *recursive* `dispatch_loop` call on
the native Rust stack (line 3486 for the regular-closure path; line
3262 for the external-fun arm). When the inner loop returns
`InterpError::WaitingForMessage`, `WaitingForTimeout`, `Yielded`, or
`Trapped`, the outer match at line 3546-3568 has no path to bubble
those signals up to the scheduler -- the Rust stack frame for
`apply_fun_inner` *is* the lost continuation. The arm at line 3551
promotes any non-`Exception` `InterpError` to a synthetic
`apply_fun_interp_fault` atom and raises it as an Erlang error.

The downstream consequence: every HO BIF that calls
`process.apply_fun(...)` cannot accept a closure that parks. The
real consumer set is small but load-bearing:

- `maps:update_with/3` and `update_with/4`
  (`crates/dreamvm-bif-maps/src/higher_order.rs:96, 134`).
- `ets:foldl/3` and `ets:foldr/3` via `fold_objects`
  (`crates/dreamvm-ets/src/registry.rs:1052`).
- *(historical)* `telemetry:execute/2,3` are no-op intercepts
  (`crates/dreamvm-bif-erlang/src/telemetry.rs:69-81`) precisely
  because OTP's `do_execute/4` (a regular Erlang function that calls
  `HandlerFunction(EventName, Measurements, Metadata, Config)` via
  the *normal* CallFun path, not BIF-internal `apply_fun`) would run
  fine -- except that the handler funs themselves frequently do
  `:gen_server.call`, and the existing telemetry intercept short-
  circuits to `ok` so Phoenix boot doesn't trip the gap. Drop the
  intercept once apply_fun can park.

The 11 `lists:*` HOs and 5 `maps:*` HOs (map/2, filter/2, fold/3,
foreach/2, filtermap/2) were *already* dropped to user-module body
dispatch (see `crates/dreamvm-bif-lists/src/lib.rs:15-28` and
`crates/dreamvm-bif-maps/src/higher_order.rs:40-58`). For those, the
fun is invoked via `CallFun` from `.beam` body bytecode -- not from
within a Rust HO BIF -- so the closure parks cleanly along the
regular receive path. The remaining native HO BIFs (`maps:update_
with/*`, `ets:fold*`) cannot be dropped to the user module without
losing the native acceleration (`update_with` has a single fun call
buried inside a map lookup; ETS fold owns its snapshot).

### 1b. `apply_fun_inner` runs with `preemptible = false`

The recursive `dispatch_loop` call passes `preemptible = false`
(lines 3262 and 3486). Reduction *counting* still fires inside the
inner loop, but the *yield action* is suppressed: when `fcalls`
drops to zero, the inner loop refuses to yield because the outer
`apply_fun_inner` cannot resume a yielded inner state. A
long-running closure (a `maps:update_with` whose fun does heavy
work, or an `ets:foldl` over a 100k-entry table with a non-trivial
reducer) monopolises the scheduler slot for the duration. Every
other BEAM process is starved.

The fix for 1a is also the fix for 1b: once the BIF can save its
iteration state into a typed continuation, the closure body becomes
a normal preemptible dispatch_loop entry. A reduction-budget yield
parks the same way a receive park does.

### 1c. Multi-scheduler readiness

Per `docs/stewardship/resilience.md` ("Single-scheduler assumptions
accrete silently"), every substrate decision today bakes in a
single-scheduler invariant. The recursive `apply_fun_inner`
specifically baked in: the calling BIF's Rust stack frame *is* the
HO iteration state. Under v0.6 work-stealing, a process that yields
mid-fold should be free to resume on a *different* scheduler thread,
but Rust stack frames are pinned to the thread that allocated them.
The continuation-on-Process shape is the multi-scheduler-ready
shape; this design produces it.

## 2. Current substrate inventory

### 2a. apply_fun entry points

| File:line | Symbol | Notes |
| --- | --- | --- |
| `crates/dreamvm-interp/src/lib.rs:3092` | `impl BifProcess::apply_fun` | Public surface; depth-guard wrapper |
| `crates/dreamvm-interp/src/lib.rs:3129` | `fn apply_fun_inner` | Real body; recursive `dispatch_loop` |
| `crates/dreamvm-interp/src/lib.rs:3262` | inner `dispatch_loop` call (external-fun arm) | preemptible = false |
| `crates/dreamvm-interp/src/lib.rs:3486` | inner `dispatch_loop` call (regular-closure arm) | preemptible = false |
| `crates/dreamvm-interp/src/lib.rs:3551-3568` | `apply_fun_interp_fault` promotion | The lost-park path |
| `crates/dreamvm-bif-traits/src/lib.rs:94` | `trait BifProcess::apply_fun` | The layer-5 trait surface |

### 2b. apply_fun call sites in HO BIFs

Inventory of every BIF body that calls `process.apply_fun(...)`,
with the iteration state each carries:

| File:line | BIF | Iteration state at park point |
| --- | --- | --- |
| `crates/dreamvm-bif-maps/src/higher_order.rs:96` | `maps:update_with/3` | `pairs: Vec<(Term,Term)>, key, idx` -- single fun call, no loop |
| `crates/dreamvm-bif-maps/src/higher_order.rs:134` | `maps:update_with/4` | `pairs: Vec<(Term,Term)>, key, idx` -- single fun call |
| `crates/dreamvm-ets/src/registry.rs:1052` (`fold_objects`) | `ets:foldl/3`, `ets:foldr/3` | `objects: Vec<Term>, current_idx, acc, fun_term` |

The `bif-erlang/src/telemetry.rs` no-op intercepts (lines 41-87)
are not real HO BIFs -- they short-circuit before any apply_fun
call -- but they exist because the OTP `do_execute/4` user-module
body invokes handler funs via `CallFun`, and the handler funs are
the things that park. Drop the intercept once apply_fun can park
and let OTP's `do_execute/4` walk the handler list itself. No new
typed-continuation needed; the OTP body recurses via CallFun, not
BIF-internal apply_fun.

That is the complete set. Three BIFs (two of them sharing a single
`fold_objects` helper) covers it.

### 2c. What "iteration state" looks like in practice

`maps:update_with/{3,4}` carries:

- The `Map` argument (`pairs: Vec<(Term, Term)>` after `as_map`).
- The `Key` (already lookup'd).
- The matched-index `idx` so the post-fun `map_put` can splice.
- The `fun_term` itself.

`ets:foldl/3` / `ets:foldr/3` carry:

- The `objects: Vec<Term>` snapshot (already detached from the
  table; the registry borrow was released before fold entry).
- The current iteration position (which entry we're on).
- The accumulator `acc`.
- The `fun_term`.

In both cases, the state is cheap to construct -- it's all data the
BIF body already holds in Rust locals at the moment of the
`process.apply_fun(...)` call. The question is how to *type* the
continuation so the scheduler can resume into the right BIF.

## 3. Proposed shape

### 3a. Decision: per-BIF typed continuations (option A)

Two shapes were considered:

**Option A: per-BIF typed continuation enum.** Each HO BIF defines
its own continuation struct carrying exactly the state it needs.
A top-level enum tags them.

```rust
// in dreamvm-bif-traits (layer 5)
pub enum ApplyFunContinuation {
    MapsUpdateWith3 {
        pairs: Vec<(Term, Term)>,
        key: Term,
        idx: usize,
    },
    MapsUpdateWith4 {
        pairs: Vec<(Term, Term)>,
        key: Term,
        idx: usize,
    },
    EtsFold {
        objects: Vec<Term>,
        next_idx: usize,
        acc: Term,
        fun_term: Term,
    },
}
```

**Option B: single shared `ApplyFunTrap` state.** All HO BIFs
project into `{remaining_input: Vec<Term>, current_acc: Term,
fun: Term, kind: ApplyFunKind}` and reconstruct their own shape on
resume.

Trade-offs:

- **B saves enum variants** -- one shape covers everything. Cheaper
  to add a new HO BIF (no new variant).
- **A keeps each BIF's state honest** -- `maps:update_with` has a
  `key` and `idx`, not a "remaining list"; squashing it into
  `Vec<Term>` is a costume. Per `simplicity.md` "single-user
  abstraction = costume."
- **B forces every BIF through one fold-shape** -- `maps:update_
  with` is *not* a fold. Forcing it through `{remaining_input,
  current_acc}` adds a fake-fold-of-length-1 wrapper that buys
  nothing.
- **A keeps the resume dispatcher honest** -- a `match
  continuation` at resume hands each BIF its own state directly.
  B's resume always needs an extra "now reconstruct your real
  state" step.
- **A composes with multi-scheduler** identically to B -- the
  continuation lives on `Process`, owned by ProcessTable, polled
  by the owning scheduler.

Decision: **A**. The set is small (three BIFs at v0.5+); the
abstraction earns its place only if it has 5+ users with
genuinely-similar shapes. ETS fold and maps update_with are not
similar.

### 3b. The continuation enum lives in `dreamvm-bif-traits` (layer 5)

Reasoning: layer 6 BIF crates (bif-maps, ets) define and own their
variants; layer 7 (interp) needs to *carry* the continuation
without naming concrete BIF types. The enum being in layer 5 means
both sides can name it without a layer cycle.

```rust
// crates/dreamvm-bif-traits/src/lib.rs
pub enum ApplyFunContinuation {
    MapsUpdateWith3 { pairs: Vec<(Term, Term)>, key: Term, idx: usize },
    MapsUpdateWith4 { pairs: Vec<(Term, Term)>, key: Term, idx: usize },
    EtsFold {
        objects: Vec<Term>,
        next_idx: usize,
        acc: Term,
        fun_term: Term,
        kind: EtsFoldKind, // {Left, Right} -- traversal order already baked into objects
    },
}
```

`EtsFoldKind` here is purely informational at resume (objects are
pre-snapshotted in the correct order). It's kept for diagnostic
trace and for differentiating the resume site.

### 3c. BifReturn::ApplyFunCall

Audit revision (2026-06-04): an earlier draft of this section
defined a richer `BifReturn::ApplyFunTrap { cont, wait_signal }`
variant with a parallel `WaitSignal` enum. Per the audit, the
`wait_signal` was premature elaboration -- section 3e's flatter
design observed that the BIF doesn't need to know *why* the closure
parked at return time; the scheduler observes that at the normal
`Err(InterpError::*)` arms. Collapsed into 3e: only
`ApplyFunCall { cont }` ships in chunk 1; the wait-signal classification
is a `PendingApplyFun` field populated at park time, not a variant
of `BifReturn`.

### 3d. Process-side storage

Reuse the slot landed in `#4 chunk 2`: `Process.pending_trap:
Option<TrapFuture>` (`crates/dreamvm-process/src/process.rs:562`).
Add a sibling for HO continuations:

```rust
// crates/dreamvm-process/src/process.rs
pub struct Process {
    // ... existing fields ...
    pub pending_trap: Option<TrapFuture>,
    pub pending_apply_fun: Option<PendingApplyFun>,
}

pub struct PendingApplyFun {
    pub continuation: ApplyFunContinuation,
    /// The closure-side parked process state. `None` when the
    /// continuation was just installed (closure hasn't yet had a
    /// chance to park); `Some` once the scheduler observes the park
    /// reason at the `Err(InterpError::*)` arm. When the closure
    /// wakes (message arrives, timeout fires, trap resolves, or
    /// yield budget refills), the scheduler re-invokes the HO BIF
    /// with `continuation`.
    pub wait_signal: Option<WaitSignal>,
}

pub enum WaitSignal {
    /// Closure called `receive` -- park, wake on message at `resume_ip`.
    Receive { resume_ip: usize },
    /// Closure called `receive` with finite timeout.
    ReceiveTimeout { resume_ip: usize, timeout_ip: usize, timeout_ms: u64 },
    /// Closure hit a reduction-boundary yield -- requeue, no park.
    Yielded { resume_ip: usize },
    /// Closure called a trapping I/O BIF -- park, drive the future.
    AsyncTrap { resume_ip: usize, future: TrapFuture },
}
```

Only one of `pending_trap` and `pending_apply_fun` is `Some` at a
time. A process is either parked on its own I/O trap, parked on a
closure-side receive inside an HO BIF, or runnable -- never two at
once. Could be tightened later into a single `ParkReason` enum;
keep them separate at landing so the I/O-trap path (`#4`) and HO
path (`#54`) don't blocker each other.

### 3e. The new apply_fun shape

`apply_fun_inner` stops being recursive. Instead, it:

1. Performs all the *setup* (module resolution, env binding, label
   resolution, push of `APPLY_FUN_RETURN_SENTINEL`, save of
   ip/y_top/call_stack_len).
2. Sets `self.ip = entry_ip`.
3. Returns to the caller (the HO BIF) with a sentinel value
   meaning "the closure is set up; let the normal dispatch loop
   run it."
4. The HO BIF returns `BifReturn::ApplyFunTrap { cont, wait_signal
   = ... }` -- but the `wait_signal` is special: at *initial* call,
   it's not yet known. So the shape needs one more variant:
   `BifReturn::ApplyFunCall { cont }` for "run the closure that's
   already set up; on wake, resume me."

Refined:

```rust
pub enum BifReturn {
    Term(Term),
    Trap(TrapFuture),
    /// HO BIF wants the dispatcher to run the closure it just set
    /// up on `self`. The dispatcher runs the closure body inline:
    /// on normal return, the result is in X[0] and the HO BIF is
    /// re-invoked with `cont` (the next iteration). On Wait/Trap/
    /// Yield, the process parks per the standard semantics and the
    /// `cont` is stored on `Process.pending_apply_fun`; on wake,
    /// re-invoke the HO BIF.
    ApplyFunCall { cont: ApplyFunContinuation },
}
```

This is cleaner: the BIF doesn't need to know *why* the closure
parked; it just hands the continuation up. The scheduler observes
the closure-park reason at the normal `Err(InterpError::*)` site
and parks accordingly.

### 3f. Dispatcher control flow

The interp's BIF-dispatch sites (the existing six trap-poll sites
at `crates/dreamvm-interp/src/lib.rs:5190, 5690, 6245, 8524, 8764,
9023`) gain a fourth arm:

```rust
match bif_table.dispatch(bif_ref, &expanded_args) {
    Ok(BifReturn::Term(result)) => { /* existing happy path */ }
    Ok(BifReturn::Trap(fut)) => { /* per #4 design */ }
    Ok(BifReturn::ApplyFunCall { cont }) => {
        // The BIF already set up closure-body entry on self.
        // Save the continuation on the process; the closure now
        // runs through the normal dispatch loop. On park (the
        // existing Err(InterpError::WaitingForMessage) etc. arms
        // in dispatch_loop), the continuation rides with the
        // park signal. On clean return (APPLY_FUN_RETURN_SENTINEL
        // hit), the dispatcher checks pending_apply_fun and
        // re-invokes the HO BIF with the saved cont.
        self.process.pending_apply_fun = Some(PendingApplyFun {
            continuation: cont,
            wait_signal: None, // not parked yet; populated by the scheduler at the
                               // closure's next `Err(InterpError::*)` observation
        });
        return Some(Ok(DispatchStep::Continue));
    }
    Err(exc) => { /* existing exception path */ }
}
```

The closure now runs *through the normal preemptible dispatch
loop*. Reduction yields work. Receive park works. Async traps work.
All without `apply_fun_inner` sitting on the Rust stack waiting.

On `APPLY_FUN_RETURN_SENTINEL` (the closure's clean return), the
dispatch_loop pops the sentinel frame, observes `pending_apply_
fun.is_some()`, takes the continuation, and calls back into the
HO BIF (a single function pointer carried alongside the
continuation, or a tag the dispatcher matches on -- see open
question Q1).

### 3g. Why this composes with #4 trap-state-on-process

The two designs share `Process.pending_*` as the resume-state slot
and `BifReturn` as the boundary type. `BifReturn::Trap` (for I/O)
and `BifReturn::ApplyFunCall` (for closure entry) are sibling
variants. The scheduler's wake-side polling distinguishes them:

- `pending_trap.is_some()` -> poll the future.
- `pending_apply_fun.is_some()` -> the closure resumed normally
  (a message arrived for its receive, the timer fired, etc.); the
  dispatch loop will hit `APPLY_FUN_RETURN_SENTINEL` on return,
  observe the pending cont, and re-invoke the HO BIF.

The HO BIF's re-entry hook is a small function the BIF crate
exposes:

```rust
// crates/dreamvm-bif-traits/src/lib.rs
pub trait HoBifResume {
    fn resume<P: BifProcess>(
        process: &mut P,
        ctx: Option<&mut P::Ctx<'_>>,
        cont: ApplyFunContinuation,
        closure_result: Term, // X[0] at SENTINEL pop
    ) -> Result<BifReturn, Exception>;
}
```

The HO BIF returns another `ApplyFunCall { cont }` for the next
iteration, or `Term(final_acc)` when done.

## 4. Preemption integration

The `preemptible = false` flag at lines 3262 and 3486 disappears
entirely. The inner `dispatch_loop` call goes away; the closure
runs through the *outer* dispatch loop, which is already
preemptible.

This means:

- A long-running closure inside `ets:foldl` honours reduction
  yields. `Yielded { resume_ip }` parks via the standard re-enqueue
  path; `pending_apply_fun` keeps the iteration state. On the next
  slot, the closure resumes; on its return, the HO BIF resumes the
  fold.
- A closure that calls `gen_server:call` parks on the receive's
  resume_ip exactly as it would in any other call site. No
  special-casing.
- A closure that calls `gen_tcp:recv` traps via the I/O substrate
  (`#4`); on completion, the closure resumes and on return the HO
  BIF picks up.

This is the natural fall-out of stopping the recursive Rust-stack
descent. Closure parks were always handled by the dispatch_loop;
the bug was that `apply_fun_inner` ran the closure on the *inner*
loop where the outer scheduler couldn't see those signals.

The depth-guard `APPLY_FUN_MAX_DEPTH` (line 3115) keeps a different
shape: it's no longer guarding native stack growth (there is no
recursive descent), but it can still meaningfully cap *logical*
nesting (a closure that calls `ets:foldl` that calls a closure
that calls `ets:foldl` ...). Each level pushes a
`PendingApplyFun`; the depth lives in `Process.apply_fun_depth`
just as today (line 3115). The cap stays as a defence-in-depth
against pathological recursion.

## 5. Migration order

Each chunk stands alone (compiles + passes its own tests). DoD is
the acceptance assertion the chunk meets. Files named are the
ones changed.

### Chunk 1: `ApplyFunContinuation` + `BifReturn::ApplyFunCall` variants

**Files**:
- `crates/dreamvm-bif-traits/src/lib.rs` -- add `ApplyFunContinuation`
  enum, add `BifReturn::ApplyFunCall` variant (depends on `BifReturn`
  from `#4 chunk 1` -- if `#4 chunk 1` lands first, this is additive).

**DoD**: `cargo build --workspace` green; the new enum is reachable
from layer 6 BIF crates; no behaviour change yet (no BIF emits
`ApplyFunCall`).

### Chunk 2: `Process.pending_apply_fun` slot

**Files**:
- `crates/dreamvm-process/src/process.rs` -- add `pending_apply_fun:
  Option<PendingApplyFun>` field; add `PendingApplyFun` struct.

**DoD**: `cargo build --workspace` green; field is `None` everywhere
no-one writes to it yet.

### Chunk 3: Dispatcher arm + `apply_fun_inner` flattening

**Files**:
- `crates/dreamvm-interp/src/lib.rs` -- the big one. Rewrite
  `apply_fun_inner` to set up the closure entry and return
  `BifReturn::ApplyFunCall` instead of recursing into
  `dispatch_loop`. Wire up the new `ApplyFunCall` arm at the six
  BIF-dispatch sites. Wire up `APPLY_FUN_RETURN_SENTINEL` to check
  `pending_apply_fun` and re-invoke the HO BIF resume hook.
- Remove the `apply_fun_interp_fault` promotion arms (lines
  3308-3320 and 3546-3568).

**DoD**: A unit-level constructed test using a synthetic stub HO-BIF
that returns `BifReturn::ApplyFunCall { cont: <test-cont> }`,
exercising:
  1. Dispatcher installs `pending_apply_fun`.
  2. Closure runs through normal dispatch_loop.
  3. On `APPLY_FUN_RETURN_SENTINEL`, dispatcher observes
     `pending_apply_fun.is_some()`, calls the resume hook with the
     stub continuation, and the test stub asserts `cont`'s identity
     is preserved end-to-end.

This DoD avoids leaning on chunks 4+ (which port real HO BIFs);
chunk 3 must compile + pass tests standalone before chunk 4 begins.
Audit-revised 2026-06-04 (the previous DoD's gen_server:call test
required maps:update_with from chunk 4).

### Chunk 4: port `maps:update_with/{3,4}` to the new shape

**Files**:
- `crates/dreamvm-bif-maps/src/higher_order.rs` -- rewrite to
  return `BifReturn::ApplyFunCall { cont:
  ApplyFunContinuation::MapsUpdateWith3 { ... } }` instead of
  calling `process.apply_fun(...)` synchronously. Implement the
  resume hook (the closure's result becomes the new value at the
  saved `idx`).

**DoD**: A `.beam` fixture that calls `maps:update_with(key, fun(V)
-> gen_server:call(some_server, V) end, Map)` parks correctly on
the gen_server:call's receive, resumes on reply, and produces the
updated map. Existing `maps_update_with_*` unit tests continue to
pass (the stub `BifProcess` impl needs an `ApplyFunCall`-aware
extension).

### Chunk 5: port `ets:foldl/foldr` to the new shape

**Files**:
- `crates/dreamvm-ets/src/registry.rs` -- rewrite `fold_objects`.
  Each iteration returns `BifReturn::ApplyFunCall { cont:
  ApplyFunContinuation::EtsFold { objects, next_idx, acc, fun_term,
  kind } }`. The resume hook bumps `next_idx`, threads the closure's
  result into `acc`, and either emits another `ApplyFunCall` or
  `Term(acc)` when done.
- `crates/dreamvm-ets/src/ets_bif_table.rs` -- adjust the
  `EtsHoBifTable::fold` signature to return `BifReturn`.

**DoD**: An `ets:foldl` over a 10k-entry table where the fold fun
does `:gen_server.call` on every fifth entry completes correctly,
no `apply_fun_interp_fault`, and yields the same accumulator a
synchronous fold would produce. Reduction budget is honoured (the
fold yields the slot when budget hits zero, resumes on next slot).

### Chunk 6: drop telemetry no-op intercepts

**Files**:
- `crates/dreamvm-bif-erlang/src/telemetry.rs` -- delete.
- `crates/dreamvm-bif-erlang/src/dispatch.rs` -- drop the registry
  registrations.

**DoD**: A Phoenix acceptance test that attaches a custom telemetry
handler doing `:gen_server.call` sees the handler fire with the
correct event data. `do_execute/4` in OTP's `telemetry.beam` walks
the handler list via CallFun; with the intercepts gone, real
handlers run. (This is the first chunk that's observably
behaviour-changing for Phoenix; gate the merge on `just
acceptance` staying green.)

### Chunk 7: drop the `apply_fun_depth` cap (optional)

**Files**:
- `crates/dreamvm-interp/src/lib.rs` -- the depth guard at line
  3115 was defending native stack growth. With recursion gone, it
  no longer has that role. Leave it as a logical-nesting defence
  or remove. Decide based on whether the test suite has a case
  that depends on it.

**DoD**: All workspace tests still pass with the cap removed (or
the cap kept and a rationale documented).

## 6. Multi-scheduler readiness

Same question as the trap-state design: "would this be different if
I knew multi-scheduler was coming v0.6?"

**Answer: no.** The per-process continuation slot IS the
per-scheduler-shard shape. A process owns its `pending_apply_fun`
just as it owns its mailbox. Under v0.6 work-stealing:

- A process is always owned by exactly one scheduler at a time
  (Erlang's invariant; ADR 0011 amendment in 0012 preserves this).
- The owning scheduler observes the process's `pending_apply_fun`
  state on its scheduling pass.
- On a closure-side wake (message arrived, timer fired, trap
  resolved), the wake-up event is delivered to whichever scheduler
  the process is currently parked on; that scheduler observes
  `pending_apply_fun` and drives the resume.

No cross-scheduler coordination needed. No shared mutex. The
recursive Rust-stack-based design *would* have needed shared
coordination (the inner stack frame is pinned to one thread); the
continuation-on-Process shape removes that constraint.

Bonus: a hot HO BIF that yields often (a large `ets:foldl`) becomes
*more* parallel-friendly under v0.6 -- between yields, work-stealing
can pick up the process on a different scheduler. With the
recursive design, work-stealing during a fold was impossible.

## 7. Tests that must stay green

| Test | What it covers |
| --- | --- |
| `crates/dreamvm/tests/maps_fold_throw_probe.rs` | maps:fold over user-module body (not native HO); pins the unwind path |
| `crates/dreamvm-bif-maps/src/higher_order.rs` unit tests | `maps:update_with/{3,4}` stub-process happy paths |
| `crates/dreamvm-ets/tests/*` | ETS foldl/foldr behaviour (snapshot ordering, badarg, ETS-TRANSFER) |
| `crates/dreamvm-sched/tests/autoload_code_path.rs` | apply_fun re-entry path; the synthetic `apply_fun_interp_fault` reference will need updating once the variant is dead |
| `acceptance/` Phase 6.3 cluster suite (`just acceptance`) | Phoenix telemetry handlers firing through `do_execute/4` with real funs (chunk 6 makes this load-bearing) |
| `crates/dreamvm-bif-erlang/src/telemetry.rs` test references | Need delete or rewrite once the intercepts go |

New tests the migration adds:

- A `.beam` fixture exercising `maps:update_with` with a closure
  that does `:gen_server.call` -- pins the chunk 4 DoD.
- A `.beam` fixture exercising `ets:foldl` with a long-running
  fold and a budget that forces multiple yields -- pins the chunk
  5 DoD plus the preemption story from section 4.
- An acceptance test attaching a `:telemetry.attach` handler that
  does `:gen_server.call` -- pins the chunk 6 DoD.

## 8. Open questions

**Q1: How does the dispatcher find the HO BIF resume hook?**
On `APPLY_FUN_RETURN_SENTINEL` with `pending_apply_fun.is_some()`,
the dispatcher needs to call back into the right BIF. Options:

- (a) `ApplyFunContinuation` variants carry an `fn(...)` pointer
  to their own resume hook. Each variant ships its hook with the
  state.
- (b) The dispatcher matches on the variant tag and calls a
  hard-coded site (`MapsUpdateWith3 => maps_update_with_3_resume`).
  Less indirection, more coupling.
- (c) An `HoBifResume` trait implemented per BIF and a `&'static
  dyn HoBifResume` pointer carried in the continuation. More
  uniform but layer-7 dispatcher would need to name a layer-6
  trait via a vtable.

(a) is the cleanest in Rust terms but bakes fn-pointer-shape into
the enum. (b) is the simplest. Forced choice: take (b) at chunk
3, refactor to (a) if the set grows past 5 BIFs. Consequence of
(b): adding a new HO BIF requires editing the dispatcher's match.
Consequence of (a): the continuation enum's variants each carry an
extra pointer field that all consumers must construct correctly.

**Q2: What happens if the closure raises an exception?**
Current behaviour: `apply_fun_inner` returns `Err(Exception)`; the
HO BIF body's `?` operator propagates it. New behaviour: the
exception unwinds through the dispatch loop, hits the
`APPLY_FUN_RETURN_SENTINEL`, and... what? Option: the sentinel-pop
arm checks `pending_apply_fun`; if `Some` *and* an exception is in
flight, drop the continuation and let the exception propagate
through the HO BIF's caller (the user-code that called
`maps:update_with`). The HO BIF never sees the exception (just as
today, the `?` doesn't run any HO-BIF cleanup code). This is the
BEAM-faithful shape: a closure exception in `ets:foldl` aborts the
fold and propagates to the foldl caller.

Forced choice: (a) sentinel-pop arm checks for exception-in-flight
and discards `pending_apply_fun` cleanly. (b) the HO BIF gets a
chance to run cleanup via a separate `Drop`-on-cont hook.
Consequence of (b): more complexity, no observable benefit for the
v0.5 BIF set (none of them need cleanup -- `maps:update_with`
discards its `pairs` Vec naturally on Drop; `ets:foldl` already
released the registry borrow before fold entry). Take (a).

**Q3: What about reduction accounting?**
Today, the recursive `dispatch_loop` charges reductions inside the
inner loop, but those reductions never count against the outer
slot's budget (the outer fcalls is restored after the inner returns
-- or rather, isn't, but the bookkeeping is subtle). The new shape
runs the closure body in the *same* dispatch loop as the HO BIF;
its reductions naturally charge against the outer budget. This is
strictly more faithful -- a closure that does a lot of work no
longer hides from the budget. But it changes observable yield
timing in HO BIF chains.

Forced choice: (a) accept the changed timing (this matches OTP
better); (b) preserve the inner-budget semantics by saving/restoring
fcalls around the closure entry. Consequence of (b): closures
remain "free" from the outer caller's perspective, which is
*wrong* but matches v0.4 behaviour. Take (a). Differential testing
against OTP should confirm.

**Audit (2026-06-04)** added a chunk-3 DoD bullet to capture a
reductions-per-fold baseline before/after via existing benchmark or
new criterion micro-bench. Without that, the "more OTP-faithful"
claim ships unmeasured against tests that depend on the old
yield timing.

**Q4: How does the existing six-trap-site pattern in dispatch.rs
generalise?**
The six existing `take_pending_trap()` sites (`crates/dreamvm-
interp/src/lib.rs:5190, 5690, 6245, 8524, 8764, 9023`) each handle
a BIF-dispatch result. After `#4 chunk 3`, they become
`BifReturn` match arms. This design adds a *fourth* arm
(`ApplyFunCall`) at the same six sites. The shape is uniform; the
addition is mechanical. But: the `apply_fun_inner` flattening
(chunk 3 here) introduces a *seventh* dispatch site -- the
`APPLY_FUN_RETURN_SENTINEL` arm. That site needs to check
`pending_apply_fun` and dispatch back into the HO BIF. Does that
share code with the other six? Forced choice: (a) extract a
helper that all seven sites call; (b) inline at the sentinel arm
(it's a different shape -- "resume an HO BIF" rather than "process
a fresh BIF result"). Take (b) -- the sentinel arm is structurally
different (it's a *return* path, not a *call* path) and forcing
shared code would costume one or the other.

**Q5: Do we need an explicit `ApplyFunCall` -> `Trap` precedence?**
If a HO BIF's closure body itself calls a trapping I/O BIF, the
closure's dispatch_loop returns `InterpError::Trapped`. The
existing trap path (per `#4`) installs `Process.pending_trap`;
the HO BIF's continuation is on `Process.pending_apply_fun`. Two
park-state fields, both `Some`. On wake, the scheduler polls the
trap future; on Ready, the closure resumes; on closure return, the
HO BIF resumes via `pending_apply_fun`. This is the natural order
and doesn't need explicit precedence -- the two fields represent
different layers of pending work. The only invariant: the trap
field is *closer* to the running code (the closure's I/O); the
apply_fun field is *outer* (the HO BIF's iteration). Document this
ordering in `process.rs` next to the field defs.

**Audit (2026-06-04)**: the invariant ("trap closer to running
code than apply_fun") must ship as a `debug_assert!` in
`Scheduler::resume_completed_traps` / the wake path, not just a
doc comment. A future refactor that swaps install order would
silently break the semantics; an assertion fails loudly. Specifically:
when `pending_trap.is_some()` AND `pending_apply_fun.is_some()`, the
scheduler MUST poll the trap before consulting the apply_fun cont;
the trap arm should `debug_assert!(self.is_trap_closer_to_running())`
or similar.

## 9. Effort estimate

| Chunk | Scope | Effort |
| --- | --- | --- |
| 1 | enum additions in bif-traits | Small commit |
| 2 | Process field | Small commit |
| 3 | dispatcher + apply_fun_inner flattening | Single session, careful (the big one) |
| 4 | maps:update_with migration | Single session |
| 5 | ets:foldl/foldr migration | Single session |
| 6 | telemetry intercept removal + acceptance | Multi-test sweep |
| 7 | depth-cap retirement | Small commit (optional) |

Total: 4-6 focused sessions, gated on **#4 chunks 1-3 landing first**
(audit-revised 2026-06-04: chunk 3 introduces the
`InterpError::Trapped { future }` carry + the 6 BifReturn match-arms
that this design's chunk 3 dispatcher extends). The previous "1-4"
phrasing was wrong; chunk 4 (scheduler poll) is parallel to this
chunk 3, not a prerequisite.
