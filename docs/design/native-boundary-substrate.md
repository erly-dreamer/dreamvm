# The native-code boundary substrate

The definitive mental model of DREAM's native-code boundary **as
shipped**, the redesign of its one flagged piece of design debt, and the
substrate-delta map the v0.8 Rust<->BEAM interop layer will build on. It
exists so the v0.8 interop design does not re-derive the substrate: the
seams below are the ground truth, the redesign in Part 2 is the shape the
interop's suspend surface must take, and the delta map in Part 3 is the
sized backlog between here and there.

Scope: this is a design doc, not a change. Nothing here modifies
production code. Where the pre-workspace archaeology (the v0.8 scout
reports) described a shape that later shipped differently, **the shipped
code wins the description** and the conflict is called out as a named
amendment. The single biggest such amendment is up front in the
breakthrough note.

Related programs this doc hands work to, by name:

- ADR 0025 (`docs/decisions/0025-rust-native-nif-boundary.md`) -- the
  boundary decision this substrate implements: (B) Rust-native spine, C
  `erl_nif` binary compat permanently out.
- ADR 0028 + `docs/design/term-build-arena.md` -- the term-arena
  ownership model the boundary copies terms across.
- `docs/design/process-row-endstate.md` -- the mailbox/receive/monitor
  machinery `AwaitMailbox` plugs into.
- `docs/design/beamasm-architecture-study.md` +
  `gate2-capability-map.md` + `gate2-jit-program.md` -- the JIT
  end-state that co-owns the inline-apply and safepoint deltas.
- `docs/process/apply-fun-trap-substrate-design.md` -- the #54 HO-BIF
  trap+resume substrate this doc's Part 1.6 summarizes.

---

## Breakthrough note (read first): the panic contract already shipped

The archaeology's loudest claim about this boundary -- that let-it-crash
for native code is "design-true but shipped-FALSE," that "a shipped
`RustProcess` panic unwinds into the scheduler and KILLS THE VM" -- is
**stale**. Between the scout reports (dated early July) and now, the
whole P1-P7 panic contract landed as the NIF-3 / NIF-4 / native-process
work. As shipped today:

- A `RustProcess` body panic is caught at its drive boundary
  (`RustProcessHost::drive`, `crates/dreamvm-rust-process/src/host.rs`)
  and isolated to an abnormal `{rust_panic, Msg}` exit routed through the
  BEAM-faithful exit path. It does **not** reach the scheduler thread.
- A `#[bif]` body panic is caught by the dispatch macro and surfaces as
  `error:rust_panic`.
- Poisoned resources are treated as dead (P3); destructor panics are
  caught and leaked-not-aborted (P7); the message is a bounded binary
  (P4); the daemon crash path stays quiet for isolated panics (P6);
  crash-path backtraces are captured (P5).

What is *not* fully closed is one half of P2 -- see Part 3.3 for the
exact line. The corrected honest statement, with per-item shipped status,
is Part 3.3. Everything else in the panic story is done. Treat any doc or
comment that still says "a RustProcess panic kills the VM" as archaeology.

---

# Part 1 -- The substrate as shipped

The native boundary is the seam where compiled-in Rust (BIF crates,
re-authored NIFs, native processes) meets the interpreter, the scheduler,
and the GC. Every native call resolves to one protocol; every blocking
native call parks through one trap seam; every native process is driven
and torn down through one host wrapper. This part documents each as it
exists in the tree.

## 1.1 Two entry shapes, one of them off the discriminant

A native BIF has **two** possible entry shapes, and only one of them is
the `NativeOutcome` protocol. This split is load-bearing for the hot
path and is the first thing to understand.

1. **The fast bare-`Term` entry.** A pure BIF that only reads its args
   and returns a value (`erlang:+/2`, `element/2`, `is_atom/1`) compiles
   to a body that returns a bare `Term`. It never constructs an `Env`,
   never names `NativeOutcome`, and the pool wrapper's codegen for it is
   exactly what a hand-written body would emit. This is a gate, not a
   nicety: the boundary is required to add **zero** cost to today's BIF
   hot path (ADR 0025; the dispatch micro-bench guards it).

2. **The full `NativeOutcome` entry.** Anything that can raise, trap, or
   drive a higher-order closure returns `NativeOutcome` (the per-arity
   shim the `#[bif]` macro emits, typed `BifFn = fn(&[Term]) ->
   NativeOutcome`, `crates/dreamvm-error/src/lib.rs`). `BifTable::dispatch`
   forwards it to the interpreter / JIT dispatch sites.

The macro selects statically. A pure BIF that never asks for `Env` gets
no `Env` constructed and stays on shape (1); the moment a body needs to
raise-as-a-value, trap, or reach a cross-process verb, it is on shape
(2). Keeping the fast entry *off* the `NativeOutcome` discriminant is why
the common case pays nothing: there is no enum match, no `Trap` arm to
skip, no `Result` to unwrap on the path that dominates every compute
workload.

## 1.2 `NativeOutcome`: the four-outcome protocol (+ one internal, one reserved)

`NativeOutcome` (`crates/dreamvm-error/src/lib.rs`) is the single "native
outcome protocol" every full-entry native call resolves to (NIF-1, ADR
0025). It folds what used to be `Result<NativeOutcome, Exception>` into
ONE enum, so a dispatch site matches one exhaustive protocol rather than
an outer `Result` wrapping an inner enum.

The author-facing surface is four outcomes:

- **`Return(Term)`** -- produced a value normally.
- **`Except(Exception)`** -- raised. The macro shim maps an inner-body
  `Err(exc)` to this variant, folding the synchronous-raise path into the
  protocol. This is the fold: there is no outer `Result`.
- **`Trap(Pin<Box<dyn Future<Output = Result<Term, Exception>>> + Send>)`**
  -- cannot complete synchronously; hand the future to the dispatcher.
  Resolving to `Result<Term, Exception>` lets an async error inject an
  exception at resume. The dispatcher routes it through
  `InterpError::Trapped { future }` -> `Process.pending_trap`.
- **`AwaitMailbox(AwaitReserved)`** -- RESERVED for the v0.8
  native-process tier (a native call that parks awaiting a mailbox
  arrival). `AwaitReserved` is an **uninhabited** empty enum, so this
  variant cannot be constructed *anywhere*, including inside its own
  crate. Downstream code discharges the arm with `match reserved {}` (an
  owned scrutinee), provably total at zero runtime cost. It is named +
  documented now so `NativeOutcome` never takes a breaking change when
  the tier lands; the wake plumbing (`Process::wake_eligible()` + the
  `trap_wants_mailbox` bit) already shipped in NIF-1 checkpoint 1.

Plus one INTERNAL variant, `#[doc(hidden)]`, that no NIF author
constructs:

- **`ApplyFunCall { cont: ApplyFunContinuation }`** -- a higher-order BIF
  set up closure entry on the process and wants the dispatcher to run the
  closure body through the normal preemptible dispatch loop, resuming the
  HO BIF with the closure's result. The continuation carries the HO BIF's
  iteration state. Emitted by the lists/maps/ETS HO BIFs; never by a NIF
  author.

Three deliberate properties of the type:

- **Not `Clone`.** A `Trap` future is a live, single-owner in-flight
  computation. The old `BifReturn` carried a `Clone` impl whose `Trap`
  arm *panicked at runtime*; that landmine is removed by construction --
  the type simply does not implement `Clone`.
- **Manual `Debug` / `PartialEq`.** `Trap` holds a non-`Debug` boxed
  future and has no identity, so `Debug` prints `Trap(<future>)` and
  `PartialEq` never reports two traps equal.
- **`into_sync_result()`** collapses a known-synchronous outcome back to
  `Result<Term, Exception>` for tests and the differential oracle;
  panics on `Trap`/`ApplyFunCall` because those have no synchronous
  value.

The `ApplyFunContinuation` enum lives in `dreamvm-error` (alongside
`NativeOutcome`) so both `dreamvm-process` (carries it on
`PendingApplyFun`) and `dreamvm-interp` (installs + consumes it) can name
it without a same-layer cycle. Each variant is one migrated HO BIF
(`MapsUpdateWith3/4`, `EtsFold`, `ListsFiltermap`, `ListsZipwith`/`3`,
`ListsMerge`, `ListsSort`, `MapsMergeWith`, `MapsIntersectWith`), and each
exposes `term_roots_mut()` so the copying collector can trace the input
snapshots, accumulator, fun term, and work-in-progress output a parked
continuation holds live across a slot. That rootset is OTP's "any
NIF/BIF saved arguments" (`erl_gc.c` `setup_rootset`,
`erts_setup_nif_export_rootset`).

## 1.3 The trap slot+wake seam

A blocking BIF must not `block_on` the scheduler thread -- the first
scheduled acceptor looping `gen_tcp:accept` at `infinity` would freeze
every other process forever. Instead it *traps*: spawn the work on the
tokio runtime, return `NativeOutcome::Trap(future)`, the interpreter
installs the future on `Process.pending_trap` and parks the caller, and
`resume_completed_traps` polls it per slot.

The one home for this is the shared trap module
(`crates/dreamvm-bif-inet/src/trap.rs`, re-exported to the ssl / file /
pg producers). Two invariants live here, once, for every producer:

1. **Store the result BEFORE firing the wake, and resolve off the store.**
   `store_and_wake` writes the task's result into an
   `Arc<Mutex<Option<T>>>` slot and THEN fires the completion wake. The
   trap future is a `poll_fn` (`finish_slot_trap`) that resolves off the
   *slot*, never off the tokio `JoinHandle`. Because the store
   happens-before the wake (same `Mutex`), any scheduler re-polling on
   that wake observes a filled slot. This also side-steps `JoinHandle`
   re-poll subtleties: the completion signal is decoupled from tokio's
   waker machinery entirely.

2. **Fire a completion wake.** The spawned task pokes the
   socket-delivery fan-out waker the instant its work resolves, so an
   idle-parked scheduler (`park_for_io`, up to 10ms backstop) wakes and
   re-polls within one loop trip. The socket path always did this; before
   the consolidation the file/pg producers fired nothing and waited out
   the backstop -- a latency gap, closed by routing them through the
   shared seam.

The concrete producers, all funneling through `trap_future_with`:

- `trap_io` / `trap_io_build` -- socket recv/send/accept/connect (inet +
  ssl). `trap_io_build` splits the async I/O from the result-term BUILD
  so the term is not consed on a tokio worker (see 1.5).
- `trap_blocking_slot` -- the `spawn_blocking` arm with a `CancelOnDrop`
  guard, for `prim_file` dirty-I/O.
- pg RPC threads a `Result<Term, Exception>` through the build.

**Dead-arm liveness.** A task that ends without filling the slot (panic /
abort) is caught by `finish_slot_trap`: if the `JoinHandle` is finished
but the slot is empty, the future resolves via `dead()` -- `{error,
closed}` for I/O, `badarg` for pg. This makes a panicked recv/send task
*indistinguishable in shape* from an orderly peer close, so user code
matching `{error, _}` handles it without a special case. The arm emits a
loud `tracing::warn!` so a masked task-death is greppable (this is
exactly the shape of the TLS-bulk `{error,closed}` intermittent if a
reader task ever dies mid-stream).

**Cancel-on-drop.** `finish_slot_trap` captures an optional
`CancelOnDrop` guard by move; when the future drops (a scheduler kill
drops `pending_trap`), the guard drops and flips the `CancelToken`, so a
checkpointing dirty closure bails instead of squatting a blocking-pool
thread. The prim_file closures are single uninterruptible syscalls and
ignore the token; the plumbing exists for the dirty-CPU consumers
(macro-generated `schedule = "dirty_cpu"`, zstd) that run long
checkpointable closures.

**`{error, closed}` shapes.** `closed_dead()` builds `{error, closed}`
from content-addressed atoms (no interner), so the term is
heap-independent and safe to hand to the resuming process. It is the
canonical dead value for every I/O producer.

## 1.4 Two execution modes, and the offload gate

The interpreter runs in **two execution modes**, and trap code must gate
on which:

- **Daemon under a multi-thread tokio runtime.** The real cluster node.
  `Handle::try_current()` yields a multi-thread runtime, a scheduler slot
  is active, and offloading a blocking op FREES the scheduler thread so
  other BEAM processes run while the op blocks.
- **Synchronous no-runtime boot-eval.** escript / `dream_erl` / epp run
  the interpreter with NO tokio runtime (`Handle::try_current()` is
  `Err`), OR under a current-thread runtime driven by a manual poll loop
  (`Vm::run_scheduled`). A current-thread drive does not pump the
  blocking pool, so a `spawn_blocking` trap would never resolve there,
  and with one thread there is nothing to free anyway.

The gating discipline, shared by both the `prim_file` helper
(`on_multi_thread_runtime()` in `crates/dreamvm-bif-file/src/trap.rs`)
and the `#[bif(schedule = "dirty_*")]` macro shim:

```
offload+park  iff  runtime_flavor == MultiThread
                   AND async_bif::owning_pid_attribution().is_some()
otherwise     run inline, return NativeOutcome::Return
```

Two subtleties make this correct:

- The **flavor** check gates the offload: current-thread and no-runtime
  drives collapse to "run inline."
- The **attribution** check keeps an off-slot caller (a unit test with a
  multi-thread runtime but no scheduler to resume the trap) synchronous.
  `owning_pid_attribution()` (`crates/dreamvm-resources/src/async_bif.rs`)
  returns the pid the scheduler stamped for the current slot, or `None`
  off-slot. The general future-spawn arm (`trap_future_with`) gates on
  attribution alone but still requires a runtime (`try_current`), falling
  back to synchronous `block_on` + inline build when off-slot.

The test implication is that **both front doors must be exercised**: a
sync-path test (attributed but no runtime -> runs synchronously; the
`beam_lib_epp` shape) and a daemon-path test (multi-thread + slot ->
traps + parks). Gating a trap on attribution alone and calling
`Handle::current()` panics in the no-runtime mode ("there is no reactor
running"); the guard on `try_current()` is what keeps epp / escript
alive. This is the same fix that unified the dirty-CPU offload rule.

## 1.5 `resume_completed_traps` and the owner-region homing discipline (#47)

`resume_completed_traps` (`crates/dreamvm-sched/src/run_loop/drain.rs`)
polls each `pending_trap` future once per slot with a `noop` waker. On
`Ready(Ok)` it clears the trap, marks the process Runnable, writes the
result into `X[0]` (a register, not the mailbox, so completions never
queue behind messages), and wakes. On `Ready(Err)` it injects the
exception. On `Pending` it re-publishes and moves on.

The subtle part is **where the result term lives**, and it is the #47
leak-fix discipline. Under the copying-collector flip (`unsafe-arena`):

- Before polling, the RESUMING process's young `Region` is installed as
  the current arena (`set_current_arena(young_region_ptr())`). A trap
  future whose OUTER body builds its result term during this poll --
  the recv family via `trap_io_build` -- then cons-allocates into THAT
  region (GC-reclaimable) instead of the off-slot immortal `Box`-RAII
  form a tokio-worker build strands. That off-slot immortal form was the
  leak: a `{mode, list}` recv stranded its whole payload per call.
- The `build` closure inside `finish_slot_trap` runs HERE, in the
  poll_fn, on the scheduler thread, with the resuming process's region
  installed -- so a list-mode payload's cons spine is built in-slot,
  GC-reclaimable, not off-slot immortal. This is why the seam splits I/O
  from build (`trap_io_build`): the async work runs on the worker, the
  *term construction* runs at resume in the right arena.
- On resolve, the result is `copy_into(for_region(region_ptr))` --
  homed into the resuming process's young region, not `off_heap`. A
  cross-process trap reply (an `io:get_line` charlist built in the
  owner's region) is deep-copied here into the resuming process's region
  -- the same no-dangling-pointer discipline `copy_message_home`
  follows. The exception arm detaches the exception's terms the same way.

The rule, stated as an invariant for anyone touching the trap path:
**in-slot builds home into `for_region(resuming.young)`; off-slot cons is
a leak under the flip.** `young_region_ptr` addresses the move-stable
`Region` struct (not a slab), so it stays valid across a mid-poll slab
growth. The process is parked (`TrapWaiting`), so this scheduler thread
holds the only `&mut` to its heap -- the bump is race-free, exactly as
`copy_message_home` bumps a parked receiver's region. Under flip-OFF
(the default), `copy_into(off_heap)` is a `clone` and off-heap is normal
owned `Box`-RAII reclaimed by Drop, so the default build is
byte-identical and leak-free without the arena machinery.

**Exit-during-trap (A2-narrowed, ADR 0030).**
`interrupt_trap_with_exit_signal` (same file) resumes a trap-parked
process so it can observe a queued exit signal -- and since A2 it polls
the trap future ONCE before deciding:

- **Completed op** (`Ready`): the process gets the op's REAL result (or
  real exception), homed through the shared `resolve_ready_trap` tail --
  identical to an ordinary trap resume. OTP-faithful.
- **Still-pending op** (`Pending`): drop `pending_trap` (dropping the
  JoinHandle detaches/cancels the task), write `{error, closed}` to
  `X[0]`, resume. This arm is the retained deviation (below).

Either way the process re-enters its loop, hits its next `receive`, and
drains the exit signal there where the up-to-date `trap_exit` flag
decides terminate-vs-message.

The OTP comparison is per-class (all source-verified, OTP-29.0):

1. **Dirty NIFs** (`erl_nif.c` `erts_call_dirty_nif`): the NIF always
   runs to completion; a `trap_exit` survivor gets the real result (the
   `dirty_nif_finalizer` schedule), an exiting process's result is
   silently discarded. A2's poll-once matches the survivor case exactly
   for completed ops.
2. **Yielding/trapping BIF continuations** (`erl_process.c`
   `erts_proc_sig_handle_incoming` at schedule-in): a survivor's exit
   converts to a message and the continuation completes with the real
   result. Same match.
3. **Message-driven blocking I/O** (`prim_inet.erl` `accept0`: a
   selective `receive {inet_async, L, Ref, ..}`): OTP NEVER interrupts
   it -- a survivor's `{'EXIT',..}` sits unmatched in the mailbox while
   the op keeps blocking, indefinitely. There is no OTP result to
   deliver; the "deviation" here is that DREAM's abandon arm reaches a
   blocked op stock OTP cannot reach.

The retained `{error, closed}` abandon on still-pending ops is a
deliberate, caller-visible deviation chosen for signal promptness: a
supervisor `exit(Pid, shutdown)` must reach a process blocked in
`gen_tcp:accept infinity`. It is excluded from the differential suites
and stated in the author guide. (The pre-A2 note's claim that "OTP
delivers a dirty op's real result to a trap_exit survivor" was accurate
for classes 1-2 but over-claimed for class 3, where OTP's actual
comparison behavior is an uninterruptible block -- corrected above.)

## 1.6 `apply_fun` / `setup_closure_entry`: HO re-entry, the depth cap, the fault arm

Higher-order BIFs invoke user funs through the `BifProcess` trait
(`crates/dreamvm-bif-traits/src/lib.rs`), which `dreamvm-interp` impls
for `ProcessImpl<P>`. There are two paths, and understanding the split is
the whole of Part 2's premise.

**Synchronous re-entry: `apply_fun`.** `apply_fun(fun_term, args, ctx)`
runs a user fun by RECURSIVELY re-entering the dispatch loop on the
native stack (`crates/dreamvm-interp/src/lib.rs`). It returns the fun's
value or the exception it raised. It **cannot suspend**: it is a nested
synchronous `dispatch_loop`, so a fun that would park has nowhere to go.
The path is depth-capped: `apply_fun_depth >= APPLY_FUN_MAX_DEPTH`
returns a catchable `error:system_limit` rather than overflowing the OS
stack on a ~10k-deep external-fun chain and segfaulting the VM (OTP's
resource-exhaustion reason; `beam_common.c` sets `freason =
SYSTEM_LIMIT`). The depth is decremented unconditionally after the inner
call (normal-return and exception-unwind), so a caught `system_limit`
never leaves the counter stuck high.

**Asynchronous trap+resume: `setup_closure_entry` + `ApplyFunCall`.** The
#54 migration routed every blocking / HO-shaped closure invocation off
the synchronous re-entry. A migrated HO BIF calls `setup_closure_entry`,
which -- when it returns `Some(())` -- has placed the args + the
closure's captured environment in the X-registers (matching OTP's
`call_fun` env layout), pushed an `APPLY_FUN_RETURN_SENTINEL` frame, and
set `ip` to the closure's entry label. The BIF body then returns
`NativeOutcome::ApplyFunCall { cont }`; the dispatcher issues
`InterpError::ApplyFunRequested` and parks the process with
`pending_apply_fun = Some(cont)`. The closure runs through the normal
preemptible dispatch loop on the next slot; on `APPLY_FUN_RETURN_SENTINEL`
pop the scheduler re-invokes the HO BIF's resume hook with the closure
result. This is what lets a fun called from inside `lists:foreach/2` /
`ets:foldl/3` reach `spawn`/`send`/`monitor` and park on a `receive` --
capabilities the synchronous re-entry cannot offer.

**The suspend-fault arm (the flagged debt).** The remaining synchronous
callers of `apply_fun` are external funs (`fun M:F/A`) and any legacy HO
BIF that calls `apply_fun` directly. If a non-`Exception` `InterpError`
(a `Trapped` / `WaitingForMessage` / `ApplyFunRequested` control signal)
escapes that synchronous nested `dispatch_loop`, it hits
`apply_fun_interp_fault_fallback` -- a `#[cold]` arm guarded by
`debug_assert!(false)` that raises `error:system_limit` in release. The
comment is explicit that after #54 this is **structurally unreachable**:
every trapping/HO closure invocation routes through `setup_closure_entry`
+ `ApplyFunCall` and bypasses the synchronous re-entry. So today the arm
is dormant. It becomes reachable the moment `#[import(inline)]` (v0.8)
re-animates the in-process synchronous apply path -- and a
`debug_assert`-panicking, misleading-`system_limit` arm is not an
acceptable user-facing contract for that. Fixing it is delta R6 (Part 2.3
and Part 3.1).

## 1.7 The `Env` facade today

`Env` (`crates/dreamvm-bif-traits/src/env.rs`) is the single handle a
`#[bif(wants_process = true)]` body reaches privileged VM effects
through. As shipped it is a **zero-cost two-tier forwarder**:

- `Env<'e, 'a, Proc>` holds `proc: &'e mut Proc` (the self-directed tier:
  `charge` / `set_exception` / `should_yield` / `apply`) and `ctx: &'e mut
  Proc::Ctx<'a>` (the cross-process tier: the `ProcessTable` the verbs
  drive), plus an owned `caller: Pid`.
- Construction is a field move the optimizer erases; every method is an
  `#[inline]` forward. A pure BIF that never asks for `Env` gets none
  constructed -- the macro selects the fast entry statically (1.1).

The verbs are DEFAULTED methods on `BifProcess`, not `Env` methods,
because at layer 5 `Proc::Ctx<'a>` is an OPAQUE associated type -- only
the interpreter, which sets `Ctx = ProcessBifCtx`, can name its
`ProcessTable` and drive a verb. `Env` is a thin generic forwarder that
pairs `self.proc` with `self.ctx` in a disjoint split borrow. The shipped
verb set: `self_pid`, `charge`, `set_exception`, `should_yield`, `apply`
(the self-directed tier), and `send` / `link` / `unlink` / `monitor` /
`demonitor` / `send_exit` (the cross-process tier). All the cross-process
verbs have `BifProcess` defaults so the ~10 non-interpreter stubs (test
mocks, macro compile-pass fixtures) compile untouched; `ProcessImpl<P>`
overrides them with real `ProcessTable` routing. They are dormant until
NIF-2+ consumers arrive.

Two shipped design choices worth naming:

- **The two-lifetime signature.** `Env<'e, 'a>` keeps the ctx borrow
  `&'e mut Ctx<'a>`, never the invariant `&'a mut Ctx<'a>` lifetime trap
  the borrow analysis flagged. `apply` uses the same disjoint split
  (`self.proc.apply_fun(.., Some(&mut *self.ctx))`).
- **Ambient term construction, no `heap()` method.** `Term::tuple` /
  `cons` / `binary` / `reference` take no heap argument (the per-slot
  thread-local arena), so a body freely interleaves self-directed
  charges, cross-process verbs, and term building with no borrow held
  across the boundary. The earlier drafts that threaded a `HeapBuilder`
  through the boundary were adjudicated wrong; the arena seam stays below
  the boundary, invisible to native code.

**What `Env` today is NOT.** It has no suspend verbs -- no `call`,
`eval`, `offload`, `sleep`, `checkpoint`, `await`. A `#[bif]` body
cannot suspend; it expresses waiting through its RETURN value
(`NativeOutcome::Trap`), never by parking on an `Env` method. `apply` is
the sole re-entry method, and it is the synchronous non-suspending path
(1.6). This is exactly the shipped `Env` being the *non-suspending* tier
of the two-tier typestate the v0.8 sync tier will introduce (Part 2.2).
`spawn` is intentionally NOT a verb: native-process spawn semantics have
no NIF-1 consumer and no settled shape, so adding it now would be a
costume; it lands with its forcing consumer.

`owning_pid_attribution` and `wake_eligible` round out the shipped
facade state: attribution is the slot-scoped current-pid read used to
stamp socket/TLS resource ownership (1.4); `wake_eligible()`
(`crates/dreamvm-process/src/process.rs`) is the centralized wake
predicate, `status == Waiting || (status == TrapWaiting &&
trap_wants_mailbox)`, already consulted at the mailbox/signal/monitor/
link/owner wake sites (NIF-1 checkpoint 1). Because `trap_wants_mailbox`
is presently never set (AwaitMailbox is uninhabited), it behaves
identically to a bare `status == Waiting` check today.

## 1.8 `Resource<T>`, the drop-hook, and the arc-A detach discipline

`Resource<T>` (`dreamvm-resources`) wraps opaque native state in a
`Mutex<Option<T>>` behind an `Arc`; `ResourceRef`
(`crates/dreamvm-term/src/resource.rs`) is the type-erased handle stored
in `Repr::Resource`. `ResourceRef` lives in `dreamvm-term` (layer 4) so
`Repr::Resource` can be a term variant without inverting the layering;
the minimal type-erased view is the `ErasedResource` trait (`is_closed` /
`force_close` / `as_any`), implemented by `ResourceInner<T>` from
`dreamvm-resources`.

The lifecycle at the boundary:

- Resources are opaque in BEAM: they compare by Arc identity (`=:=` is
  pointer-equality; `enif_is_identical`), never serialise through ETF.
- **Explicit close is the contract.** `ResourceRef::close` calls
  `force_close`, dropping the inner value immediately; idempotent across
  every clone that shares the allocation.
- **The GC drop-hook.** When the collector reclaims the last
  `Repr::Resource` term, `ForceCloseResourceDropHook` (from
  `dreamvm-gc`, wired into the scheduler run loop) calls `force_close`,
  so `T::drop` runs deterministically at collection. This is the
  post-mortem #9 coverage: a native resource releases at a well-defined
  point whether closed explicitly or reclaimed by GC.
- **P7 lives here.** `force_close` runs `T::drop` inside a `drop_caught`
  helper (`catch_unwind`), so a panicking destructor is swallowed +
  logged and the value leaked rather than aborting the VM (Part 3.3).

**The arc-A off-heap detach discipline** applies at every point the
boundary stashes a `Term` that must outlive the slot that built it: park
a HO-BIF continuation, cache a spawn arg, a timer payload, a trap result,
a signal payload. Under the copying collector a held `Term` addressing a
young slab dangles the moment a collection relocates or reclaims it
(the measured `inets_probe` `lists:filtermap` dangle). The rule:
`detach_off_heap()` every held `Term` once, at park time, via
`copy_into(off_heap)` -- making the continuation heap-INDEPENDENT so no
subsequent collection of any process heap can move it (`DedupState`,
`MergeSortState`, `SortPost`, and `ApplyFunContinuation` all expose
`term_roots_mut()` for exactly this). Off the cons hot path: one detach
per parked call, not per cons. This is the same SE-10 / C6 / C9
boundary-detach discipline the closure-result, spawn-arg, timer,
trap-result, and signal boundaries already apply. Idempotent: an
already-off-heap term's `copy_into(off_heap)` is a no-op-shaped deep copy.

## 1.9 Latent-bug watch

The brief flagged the trap/panic/resource interactions as fertile ground.
Reading them end to end, I found **no new shipped defect** -- the fertile
ground is in good shape (P-family landed, wake consolidated, #47 fixed,
the dead-arm traced). Three honest edges worth stating, none a surprise:

1. **The `finish_slot_trap` dead-arm masks a panicked trap task as
   `{error, closed}`.** By design (a died task is shape-identical to an
   orderly close), with a loud `warn`. This is the TLS-bulk intermittent
   shape if a reader task ever dies mid-stream; the trace is the
   detection hook, not a fix.
2. **P2's exit-to-peers half is the one genuine hole in let-it-crash**
   (Part 3.3). A first-party host task panic is made loud but is NOT
   translated into a BEAM exit signal, so a process linked to a panicked
   `pg` / `file_server_2` / `global_name_server` host sees closed
   channels, not `{'EXIT', ..., rust_panic}`. Documented + deliberate,
   but it is the honest "still not clean" of the native-process story.
3. **The AwaitMailbox wake cliff is narrower than the archaeology
   feared** (Part 3.2). The wake-eligibility consolidation is already
   landed -- `wake_eligible()` is the predicate at the mailbox / signal /
   monitor / link / owner sites -- so the "regress one site at a time"
   anti-pattern is mostly closed. The residual before the
   `trap_wants_mailbox` bit can ever be set is the timer-fire /
   boot-executor paths (which still test `status == Waiting` directly in
   a couple of spots) plus the absent `AwaitTimeout` wheel-kind. A v0.8
   pre-req, not a shipped bug (the bit is never set today).

---

# Part 2 -- The `apply_fun` / `BifReturn` redesign

This is the piece that must be RIGHT for v0.8: it is the type that the
interop layer's suspend surface is built on. The backlog carries it as a
`[Design-debt]` entry ("`BifReturn` (`Term`/`Trap`/`ApplyFunCall` x
`Result` = 4 shapes) fragility -- reassess whether the trap + apply-fun
paths should surface differently; the NativeOutcome fold is the live
vehicle").

## 2.1 The 4-shape fragility, and what the fold already fixed

The debt was named against the OLD `BifReturn`: a body could return
`Term`, `Trap`, or `ApplyFunCall`, each wrapped in a `Result`, giving
four cross-product shapes a dispatch site had to case on, plus a `Clone`
impl whose `Trap` arm panicked at runtime. Two of those four problems are
**already gone**, closed by the NativeOutcome fold (1.2):

- The outer `Result` is gone. `Except` folds the synchronous-raise path
  into the enum, so a dispatch site matches ONE exhaustive protocol.
- The `Clone` landmine is gone by construction: `NativeOutcome` is not
  `Clone`.

What REMAINS fragile after the fold:

- **`ApplyFunCall` is an interpreter-internal variant on the same enum
  the NIF author sees.** It is `#[doc(hidden)]`, but it is still a
  constructible variant of the author-facing type, and every exhaustive
  match on `NativeOutcome` must discharge it. The author surface and the
  interpreter's HO-resume mechanism share a type they should not.
- **`AwaitMailbox` is a reserved-uninhabited variant on that same enum.**
  Correct and zero-cost today (`match reserved {}`), but it means the
  author-facing outcome carries a placeholder for a capability that only
  exists on the future sync tier.
- **Suspend-capability is a runtime property, not a type property.**
  Whether a given native context *may* park (return `Trap` / park on a
  mailbox / re-enter a suspending apply) is decided by convention and
  enforced, at best, by a `debug_assert`-panicking fault arm (1.6). A
  `#[bif]` body that "returns `Trap`" and a sync-tier body that "parks on
  `env.call`" are different physics wearing the same `Env`.

## 2.2 Suspend-capability as a type-level property (the CanSuspend/NoSuspend adjudication)

The candidate answer from the archaeology's API-feel reference is a
typestate `Env`: `Env<'a, S>` parameterised on a zero-size suspend
marker, with `CanSuspend` (the sync/fiber tier, has the suspend verbs)
and `NoSuspend` (`BifEnv`, the `#[bif]` tier, does NOT). The suspend
verbs -- `call` (gen_call an existing process, park until `{Ref, Reply} |
DOWN | timeout`), `eval` (run an MFA on an ephemeral crash-isolated helper
and park), `offload` (park the fiber, run a closure on the blocking pool
with the cancel token), `sleep`, `checkpoint` -- exist only in `impl<'a>
Env<'a, CanSuspend>`. A `#[bif]` body receives `&mut BifEnv` and *cannot
name* those verbs; misuse is a compile error, the marker monomorphizes
away, and the hot path pays nothing.

**Adjudicated against the shipped code, the verdict is: adopt it.** It is
not a costume -- it resolves a real fragility (2.1) at the type level,
and the shipped code is *already* one pole of it:

- The shipped `Env` (1.7) is precisely the `NoSuspend`/`BifEnv` pole. It
  has `apply` (synchronous, non-suspending re-entry) and the
  cross-process verbs, and it expresses waiting through the RETURN value
  (`NativeOutcome::Trap`), never through a park method. It already has no
  `heap()` (ambient construction) and the two-lifetime `Env<'e, 'a>`
  signature, both of which the typestate design also assumes. Adding the
  `S` parameter with a `CanSuspend = default` and moving nothing on the
  `NoSuspend` side is a backward-compatible widening.
- The distinction the typestate encodes is exactly the two execution
  physics the shipped code ALREADY has: a `#[bif]` body returns and the
  dispatcher parks it (the `Trap` return protocol), whereas a fiber
  parks its stack and the scheduler thread moves on (the v0.8 sync
  tier). Today that distinction is enforced by a `debug_assert`-panicking
  fault arm (1.6). The typestate makes it a compile error instead. That
  is the whole point: "zero-cost honesty."

The one honest divergence to record: the *archaeology design docs*
(`discussion.md`, `env-borrow-analysis.md`) model suspension via the
`NativeOutcome::Trap` return protocol on a SINGLE `Env` and do **not**
carry the CanSuspend/NoSuspend typestate. The typestate lives only in the
showcase reference code (`dreamvm-native/src/env.rs`). Since the shipped
`Env` is already the single-facade return-protocol shape, adopting the
typestate is a v0.8 addition on top of the shipped pole, not a change to
it -- the `NoSuspend` tier stays byte-for-byte the shipped `Env`, and the
`CanSuspend` tier is new sync-tier surface.

**Consequence for the outcome enum.** With suspend-capability at the type
level, the internal-vs-author fragility (2.1) resolves cleanly:
`ApplyFunCall` can only be *constructed* from a context that is allowed to
drive a preemptible closure re-entry, and `AwaitMailbox` can only be
returned from a `CanSuspend` context. The design choice is between (a)
keeping the folded `NativeOutcome` and making the two suspend-only
variants constructible only through `CanSuspend`-gated paths, or (b)
splitting a small author-facing `BifOutcome` (`Return` / `Except` /
`Trap` / `AwaitMailbox`) from the interpreter-internal `ApplyFunCall`
continuation. Both are viable; (a) is the smaller step and preserves the
one-enum dispatch the fold bought. The typestate `Env` is the unifier
either way -- it is what makes "may this outcome be produced here" a
compile-time question.

## 2.3 The inline-apply fault becomes a catchable error (R6)

The shipped fault arm (1.6) -- `apply_fun_interp_fault_fallback`,
`#[cold]` + `debug_assert!(false)` -> release `system_limit` -- is
structurally unreachable today but becomes reachable when
`#[import(inline)]` re-animates the in-process synchronous apply path.
The redesign (substrate delta R6):

- Replace the `debug_assert!(false)` + misleading `system_limit` with a
  distinct, catchable `error:{inline_apply_suspended, MFA}`.
- An inlined fun that calls `receive` (or otherwise suspends) then raises
  that named reason in BOTH build profiles, panicking neither.
- Documented at the `inline` attribute; the typed default (`eval`, which
  runs on a helper and CAN suspend) makes this exposure opt-in-only.

This is the correct shape because inline apply is the *inherently
non-suspending* path (it runs on YOUR process, YOUR reductions, YOUR
fate) -- a callee that suspends is a genuine, catchable user error, not
an invariant violation. It ships WITH the first `inline` import, not
before: adding the fault now, ahead of any consumer, would be a costume;
the arm stays a documented dormant `#[cold]` until R6 lands with its
forcing consumer.

The `apply()` verb exists on BOTH `Env` tiers in the typestate design
(it is in-process, not a fiber-park), and on both it faults the same way
if the callee suspends. That is consistent: inline apply is the one
re-entry that does not gain suspend capability from the tier it runs on.

## 2.4 Verdict

- The NativeOutcome fold already fixed the two worst parts of the
  4-shape fragility (the outer `Result`, the `Clone`-panic). Keep it.
- Adopt the CanSuspend/NoSuspend typestate `Env` for v0.8. The shipped
  `Env` is the `NoSuspend` pole unchanged; the sync tier adds the
  `CanSuspend` pole with the five-verb suspend surface. Suspend-capability
  becomes a compile-time property, monomorphized to zero cost.
- Gate the two suspend-only outcome variants (`ApplyFunCall`,
  `AwaitMailbox`) behind `CanSuspend` construction; prefer keeping the
  one folded enum over splitting a second author-facing type unless the
  interop implementation shows the split pays.
- Land R6 (`error:{inline_apply_suspended, MFA}`) with the first
  `#[import(inline)]`, replacing the dormant `debug_assert` arm.

---

# Part 3 -- The substrate-delta map for v0.8

The v0.8 interop layer needs specific, sized changes to the shipped
substrate. This part lifts the archaeology's delta lists inline (with
amendment where shipped reality diverged), maps each to what it touches
in the tree, its correctness cliff, its size class, and which sibling
design program co-owns it. Where a cost is unknown, the cheap probe that
would size it is named.

## 3.1 Deltas R1-R6

The R-family extends the boundary's substrate-change list. Each has a
gate (the workspace is licensed to change shipped shapes when they cause
friction, guarded by "no significant perf regression").

**R1 -- alias registry value widening.** Widen the alias registry value
from `ErlRef -> ErlPid` to `ErlRef -> AliasTarget::{Pid(ErlPid),
Channel(CompletionSender)}`, adding one match arm at the single
resolution point. A `Channel` alias hands the (copied-off-heap) reply
term to a non-blocking channel send on the scheduler thread and
unregisters; late replies after timeout hit an unregistered alias and
drop silently (BEAM-faithful hygiene, inherited for free). This is what
routes a `call`/`eval` reply from a Rust caller back into native code.
- Touches: the alias registry + its single resolution arm in
  `dreamvm-process` (`table.rs`).
- Cliff: the alias micro-path must stay unchanged for `Pid` targets (one
  enum discriminant); channel aliases are never BEAM-visible so the
  differential suite is untouched.
- Size: **small** (registry value widening + one arm).
- Co-owns: `process-row-endstate.md` (the alias/monitor machinery).

**R2 -- bounded external ingress.** Node ops ride the existing HostOp
drain, but external handles feed it through a BOUNDED `tokio::sync::mpsc`
instead of the unbounded `std::sync::mpsc` the six trusted first-party
hosts keep, so a runaway external producer awaits instead of growing VM
memory.
- Touches: host ingress in `dreamvm-sched` / `dreamvm-host-runtime` (the
  slot-boundary HostOp drain).
- Cliff: gives the "unbounded event inboxes have no backpressure" radar
  flag its first concrete consumer; the drain-pass bench is the gate.
- Size: **small-medium**.
- Co-owns: `process-row-endstate.md` (`$gen_call` budget / mailbox
  backpressure) is the natural home for the boundedness policy.

**R5 -- non-stealable process flag.** The fiber tier pins a fiber process
to its home scheduler for life; the Chase-Lev steal path respects a
non-stealable flag. Pinning is load-bearing three times: it erases the
TLS-migration unsoundness (a compiler-cached TLS address going stale on
another thread cannot occur if the fiber never changes threads --
research-verified as the specific UB pinning kills), sidesteps `Send`
infection on fiber-local state, and matches the shipped per-scheduler
table ownership.
- Touches: the work-stealing steal path in `dreamvm-sched` (Chase-Lev
  deques, `MigrateRequest` handshake).
- Cliff: a long-lived heavy fiber cannot be load-balanced away (accepted,
  documented difference from BEAM processes); the steal-path bench at
  N>1 is the gate. Lands WITH the fiber tier, not before.
- Size: **small** (one flag + one steal-path check).
- Co-owns: the scheduler-migration design (`scheduler-migration.md`) owns
  the steal path this flag gates.

**R6 -- a real fault for suspend-during-inline-apply.** Replace the
`debug_assert!(false)` + `system_limit` fallback with a distinct
catchable `error:{inline_apply_suspended, MFA}` (Part 2.3).
- Touches: `apply_fun_interp_fault_fallback` in `dreamvm-interp`.
- Cliff: the both-profiles test (an inlined fun that calls `receive`
  raises the new reason in debug AND release, panicking neither). Lands
  WITH the first `inline` import.
- Size: **small**.
- Co-owns: the Gate-2 JIT program (`gate2-jit-program.md`) -- inline
  imports and cross-module inlining are the JIT end-state's territory.

Two more the archaeology lists (R3, R4) are interop-mechanism, not
substrate-shape, and are lighter:

**R3 -- `drive_rust_hosts` instrumentation.** Add an `Instant` pair +
reduction ledger to the native-process drive pass (which has no timing
and no reduction accounting today), buying attribution and in-slot yield.
Touches `drive_rust_hosts` in `dreamvm-sched/src/run_loop/mod.rs`. Size:
small; gate is a drive-pass diagnostic bench. Co-owns:
`process-row-endstate.md` (reduction fairness).

**R4 -- eval helper wrapper.** A `dream_eval` module (or spawn option)
implementing spawn+monitor+reply-to-alias -- pure addition over the
shipped `HostOp::ApplyMfa` precedent, whose three gaps (token-route not
alias, `catch` not monitor, one-outstanding assumption) are exactly what
R4 closes. Size: pure addition. This is the substrate under the
`CanSuspend` `eval` verb (2.2).

## 3.2 The `AwaitMailbox` implementation

`AwaitMailbox` is the reserved `NativeOutcome` variant (1.2); its
implementation is the native analog of `receive ... after`. Lifted from
the archaeology's spec, amended to the shipped seams:

**Contract.** `AwaitMailbox(MailboxAwait)` where `MailboxAwait` carries
`refs: SmallVec<[Ref; 2]>` (ref-EQUALITY only) and `deadline_ms:
Option<u64>`. It parks until an inbox MESSAGE whose term matches one of
the refs at a fixed position arrives (or is already queued), leaving
every other entry in place. Resolution writes `Ok(Term)` (the matched
message, REMOVED from the inbox) or `Err(Timeout)` into `X[0]` at resume.
Two refs, not one, because gen_call's monitor-alias idiom wants
reply-ref and monitor-ref watched together (OTP's reply shapes put the
ref second: `{Ref, Reply}`, `{'DOWN', Ref, ..}`, `{timeout, Ref, ..}`).
No general predicates: user closures do not run in the scheduler's inbox
path; ref-equality covers gen_call, monitors, and timers -- the three
consumers that exist.

**Mechanism (as shipped, v0.8 A5).** The await is a STATE on the process
(`Process::mailbox_await: Option<Box<MailboxAwaitState>>`), NOT a boxed
`Trap(future)`. The original sketch here said "`Trap(future)` where the
future's per-slot poll scans the inbox" -- that cannot be literal: a
`Trap` future is `Send + 'static` (`NativeOutcome::Trap`'s bound) and so
cannot borrow the process's `Inbox` (owned by the table, polled under a
`&mut proc` borrow in `resume_completed_traps`). Inhabiting the reserved
`NativeOutcome::AwaitMailbox(MailboxAwait)` variant surfaced every dispatch
site that discharged the arm (the fold working as designed); each mirrors
its `Trap` arm. On `AwaitMailbox`, the dispatcher installs the
`MailboxAwaitState` (spec + watermark + removals snapshot + `timed_out` +
the armed `AwaitTimeout` ref), sets `trap_wants_mailbox`, parks
`TrapWaiting`, and RESOLVES at slot entry (`Process::resolve_mailbox_await`,
the same place the dispatch loop drains a pending exception): a HIT writes
`{ok, Msg}` into `X[0]`, a fired deadline writes `timeout`, and a spurious
arrival wake (no match, no timeout) re-parks via an
`InterpError::MailboxAwaitContinue`. The scan
(`Inbox::take_matching`, a sibling of `Inbox::try_receive`) walks + removes
the match via the existing `remove_entry` (which already carries the
`save_ptr`-shift-adjustment discipline) and never REPOSITIONS `save_ptr`,
so it does not disturb the process's selective-receive position. A
per-state WATERMARK (outside the Inbox, so `remove_entry`'s shift-adjust
does not reach it) keeps the scan O(new arrivals) in steady state; a
monotonic `removals` counter on the Inbox triggers a conservative full
re-scan on any concurrent removal. Signals are drained (DOWN / trapped EXIT
-> mailbox message) at the same slot-entry point before the scan, so a
monitor DOWN carrying the watched ref matches. `Inbox` (and `take_matching`)
live in `crates/dreamvm-process/src/inbox.rs`, NOT in the `dreamvm-mailbox`
crate an earlier sketch named.

**Waking.** This is where the shipped state is BETTER than the
archaeology feared. AwaitMailbox needs a hybrid: park as `TrapWaiting`
(the resume is a trap resume -- result into `X[0]`, no interpreter
receive) but WAKE on mailbox arrival. The single bit
`Process::trap_wants_mailbox` (already shipped, 1.7) plus the centralized
`Process::wake_eligible()` predicate (already shipped, already the
predicate at the mailbox / signal / monitor / link / owner wake sites)
is the whole mechanism. The archaeology's warning that the `== Waiting`
predicate is duplicated across ~8 sites and would regress one at a time
is **substantially retired**: the consolidation landed in NIF-1
checkpoint 1, and the A5 audit confirmed no functional bare `== Waiting`
wake-flip remained (the `deliver_send` fast-path preflip deliberately falls
through to the drain where `wake_eligible` is authoritative; the timer-fire
arms already gate on it). The kill-storm test is the gate and is GREEN
(`crates/dreamvm-sched/tests/mailbox_await.rs`): an await resumed by (a) a
monitor DOWN carrying a watched ref, (b) a linked abnormal EXIT (which
terminates the awaiter -- link semantics reach native code), (c) its own
`AwaitTimeout` firing (`timeout`), and (d) a plain send whose term carries a
watched ref (`{ok, Msg}`) -- all four resolve or propagate, never wedge.

**Timeout.** `MailboxAwait.deadline_ms` arms a new
`DeliveryKind::AwaitTimeout` wheel entry (no message; at fire, if the target
is still mailbox-awaiting with that exact ref recorded on its await state,
set the state's `timed_out` flag and wake through `wake_eligible`).
The ref lives on the await state's OWN `timeout_ref` field, NOT
`receive_timer` (which the bytecode `receive ... after` path owns).
Cancellation is LAZY via the stale-ref guard: on resolution the await state
(including `timeout_ref`) is cleared, so a wheel entry that fires late finds
no matching await -- or a fresh await's freshly-minted ref -- and no-ops,
exactly the wheel's own lazy-deletion model. The scheduler's `next_deadline`
/ idle-park bounds cover it for free (same wheel).

- Touches (as shipped): `Inbox` (`take_matching` + `removals` counter) in
  `crates/dreamvm-process/src/inbox.rs`; the timer wheel (`AwaitTimeout`
  kind, `dreamvm-timer` + the `expire_timers` arm in `dreamvm-process`);
  the now-inhabited `NativeOutcome::AwaitMailbox(MailboxAwait)` payload in
  `dreamvm-error`; `Process::mailbox_await` state + `resolve_mailbox_await`
  (`dreamvm-process`); the `AwaitingMailbox` / `MailboxAwaitContinue`
  `InterpError` variants + slot-entry resolution (`dreamvm-interp`); the
  scheduler park/re-park handlers + the exit-interrupt mailbox arm
  (`dreamvm-sched`). ADR 0031.
- Cliff: the wake-gate hybrid (the four-arrival kill-storm test) + the
  `save_ptr`-undisturbed scan.
- Size: **medium** (scan + wheel kind + payload; the wake bit is one
  branch on an existing path).
- Co-owns: `process-row-endstate.md` owns the mailbox/receive-marker
  machinery `take_matching` and the watermark sit next to.
- Fidelity: BEAM has no native selective receive, so AwaitMailbox is
  never BEAM-observable (the messages it removes are exactly those the
  equivalent Erlang `receive` would consume). The recv-marker
  optimization is a no-op in DREAM today; the watermark is independent.

## 3.3 The P1-P7 panic contract: shipped status (the amendment)

The archaeology's headline was that let-it-crash for native code is
"design-true but shipped-FALSE." **That is stale.** Here is the honest,
per-item shipped status against the current tree, and the exact residual.

Guarantees the contract is written against (G1-G4): a failure kills
exactly one process (isolation); the failed process's state dies with it
(no torn state observed); the crash reason reaches the supervisor /
logger (diagnosability); cleanup during the crash cannot escalate to VM
death (no collateral abort).

| Item | What it closes | Shipped status |
|------|----------------|----------------|
| P1 | catch_unwind at the native-process drive boundary -> abnormal `{rust_panic, Msg}` exit; delete the `.expect()` | **SHIPPED.** `RustProcessHost::drive` catches the body panic and routes `exit_on_panic` through `ProcessTable::exit_process` (link propagation + monitor `{'DOWN', .., rust_panic}`), then force-closes the resource. It does not reach the scheduler thread. |
| P2 | spawn wrappers own JoinHandles; panic -> EXIT translation, for the six shipped hosts | **PARTIAL.** `spawn_supervised` owns the JoinHandle in a sibling watcher and surfaces a panic LOUDLY (structured `error!` with service + P4-truncated payload). But it is deliberately NOT a restart supervisor and does NOT translate the panic into a BEAM exit signal: peers still see closed channels, not `{'EXIT', .., rust_panic}`. This is the one genuine residual. |
| P3 | poisoned resource => force-close (serve `AlreadyClosed`, never torn state) | **SHIPPED.** A `Mutex` poisoned by a panic-under-`with_value_mut` reports `is_closed() == true` and `with_value` returns `Poisoned`; the torn value is never served. |
| P4 | `{rust_panic, TruncatedMsg}` replaces the bare atom | **SHIPPED.** `rust_panic_reason` builds `{rust_panic, Msg}` with `Msg` a binary hard-capped at `MAX_PANIC_MSG_BYTES` (256, a correctness bound so a runaway payload cannot bloat the exit signal every linked process receives). |
| P5 | backtrace capture, crash-path only | **SHIPPED.** The daemon hook passes `!in_caught_dispatch()` to `dreamvm_logging::capture_crash_backtrace`, so a genuinely-escaping panic captures a backtrace and an isolated one does not. |
| P6 | thread-local guard: stash for caught, crashdump only for escaping | **SHIPPED.** `CaughtDispatch` / `in_caught_dispatch` (`dreamvm-resources/src/native_panic.rs`). Held across the `catch_unwind` at the native-process drive, the `#[bif]` dispatch macro, and the cranelift `finalize_definitions` catch; the daemon `set_hook` reads it and stays quiet for a panic about to be isolated. |
| P7 | catch_unwind around `T::drop` in force_close / GC hook; leak + log | **SHIPPED.** `Resource::force_close` runs `T::drop` inside `drop_caught` (`catch_unwind`): a panicking destructor is swallowed + logged, the value leaked (leak > abort). |

The loud honest statement, corrected: **a `RustProcess` panic does NOT
kill the VM today** -- P1 isolates it to a clean `{rust_panic, Msg}`
exit, and the whole G1-G4 machinery for the synchronous native tiers is
in the tree. The archaeology's "shipped-FALSE" was true when written and
is now false; the P-family landed as the NIF-3 / NIF-4 / native-process
work.

**What still kills the VM after P1-P7**, by nature (full-trust
compiled-in code has four irreducible residual classes, exactly as every
BEAM deployment accepts for C NIFs -- strictly safer, same category):

1. `unsafe` / FFI memory corruption -- SIGSEGV does not unwind; nothing
   to catch. Safe Rust cannot reach it; the trust rule ("you compile it,
   you review it") is the control.
2. Unbounded allocation -- Rust aborts on alloc failure; native
   allocations are system-heap with no per-process bound. Guidance + the
   counting-allocator opt-in make growth visible; no hard cap at v1.
3. Stack overflow -- guard page -> abort, every tier.
4. Deliberate `process::exit`, or a panic in a user `Drop` DURING unwind
   (double-panic -> `abort()` past P7's backstop).

And the one contract residual inside the P-family: **P2's exit-to-peers
half.** Closing it means the six first-party host tasks translating a
panic into a real BEAM exit signal (folds into the cluster-ops hardening
pass; the host tasks have no exit-signal path today, only "the task is
gone and its channels closed").

Prerequisite for the whole contract: `panic = "unwind"`. `dreamvm build`
must refuse a manifest that sets `panic = "abort"` (one check in the
generator); embedded hosts get the requirement in the embedding contract.

## 3.4 Co-ownership map

The deltas are not this program's alone. The seams they touch are jointly
owned with the other design-shelf programs, and the interop design should
read the co-owner before implementing:

- **`process-row-endstate.md`** (the coherent mailbox/receive/monitor
  join) co-owns R1 (alias registry), R2/R3 (ingress + drive reduction
  fairness), and the `AwaitMailbox` scan/watermark/wake machinery. If the
  process-row program reshapes the mailbox or the alias table,
  AwaitMailbox and R1 move with it.
- **`beamasm-architecture-study.md` + `gate2-capability-map.md` +
  `gate2-jit-program.md`** (the JIT end-state) co-own R6 and the
  inline-apply path: `#[import(inline)]`, cross-module CallExt inlining,
  and safepoints/GC-at-native are the JIT program's territory. The
  suspend-during-inline fault is where the two programs meet.
- **`term-build-arena.md` + ADR 0028** (the term-arena ownership model)
  co-own the copy-across-the-boundary discipline (1.5, 1.8): the #47
  in-slot-build/home rule and the arc-A off-heap detach are both
  expressions of the arena's detached-and-`Send` ownership model. Any
  change to how detached terms are owned changes the trap-resume homing
  and the continuation rootset.
- **ADR 0025** is the parent decision: (B) Rust-native spine, one `Env`,
  one outcome protocol, `Resource<T>`, native processes; C `erl_nif`
  binary compat permanently out; dispatch precedence baked at
  table-construction, never per-call. Every delta here rides that spine.

---

## Appendix -- amendment notes (archaeology vs shipped)

Named divergences where the shipped tree wins the description:

1. **The P1-P7 panic contract is shipped, not shipped-FALSE** (3.3). The
   scout reports' "a RustProcess panic kills the VM today" is stale; P1
   isolates it. Only P2's exit-to-peers half remains open.
2. **`BifReturn` is `NativeOutcome`** (1.2, 2.1). The fold already
   removed the outer `Result` and the `Clone`-panic. The backlog's
   `[Design-debt]` "4 shapes" framing predates the fold; two of the four
   problems are closed.
3. **The CanSuspend/NoSuspend typestate is reference-code-only, not in
   the design docs** (2.2). The archaeology's `discussion.md` /
   `env-borrow-analysis.md` model suspension via the `Trap` return
   protocol on a single `Env`; the typestate lives only in the showcase
   `dreamvm-native/src/env.rs`. The shipped `Env` is the `NoSuspend`
   pole, so the typestate is a v0.8 addition on top, not a rewrite.
4. **The wake-eligibility consolidation is largely done** (3.2). The
   archaeology treated "replace every scattered `== Waiting` with
   `wake_eligible()`" as pending NIF-1 work with a per-site regression
   hazard; it landed in checkpoint 1. The AwaitMailbox residual is
   narrower than the scout report frames it.
5. **The `Env` two-lifetime signature is `Env<'e, 'a, Proc>`, not the
   `&'a mut Ctx<'a>` sketch** (1.7). The borrow-analysis flagged the
   invariant-lifetime trap as "known, mechanical, flagged for the
   compile prototype"; the shipped code resolved it with the distinct
   `'e` borrow lifetime.
