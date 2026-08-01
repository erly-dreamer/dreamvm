# erly-genserver-core

Status: ready
Release: v0.1
Layer: 8

`erly-genserver-core` is the runtime-neutral core of the `erly-genserver`
family: the substrate-generic `gen_server`-style callback model for
Rust-side BEAM processes. It is the crate a bring-your-own-runtime
caller  links directly; `erly-genserver-blocking` and
`erly-genserver-tokio` are thin bridges that wire it onto the two shipped
node runtimes.

The crate is **sans-io and generic over the [`NodeSubstrate`] seam**
(ADR 0034). All gen_server dispatch logic (event routing, the
`{'$gen_cast', _}` / `'$gen_call'` / `sys:` classification, the
synthesised `{'EXIT',_,_}` / `{'DOWN',_,_,_,_}` / `{nodeup,_}` /
`{nodedown,_}` info-message shapes, the reply-to-outcome mapping, and the
reply I/O) lives here, driven through the seam's `SubstrateEvent` and
substrate-op surface. The runtime bridges add only the wait loop
(`Mailbox::recv` blocking / `AsyncMailbox::recv` tokio) and, for tokio,
the async callback trait.

Layer 8 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
(ADR 0009): the bridges depend on `-core` (8); `-core` depends only on
`erly-node-substrate` (6), `erly-etf`, `erly-symbols`, and `thiserror`.
It is **never bound to a concrete `Node`**.

## What this crate is

The OTP `gen_server` callback model, expressed sans-io over the
`NodeSubstrate` seam. A caller implements the sync [`GenServer`] trait
(this crate) or the async `AsyncGenServer` trait (`erly-genserver-tokio`)
and the core threads each inbound `SubstrateEvent` through the callbacks.

The model is factored so the **sync** and **async** runtimes share every
piece that is genuinely runtime-neutral, and duplicate only what the
sync/async split forces them to:

- **Shared (this crate):**
  - The reply enums `CallReply<S>`, `CastReply<S>`, `InfoReply<S>`,
    `SysReply<S>`: pure data, returned by both the sync and async
    callback traits.
  - `Outcome<S>` and `ApplyResult<S>`: the dispatch product and the
    apply result.
  - `GenServerError<E>`: generic over the substrate error `E`
    (`NodeSubstrate::Error`); the typed source is preserved, not
    stringified.
  - `classify(SubstrateEvent) -> Dispatch`: the **routing decision**:
    which callback an event drives and with what argument. It performs
    the cast/call detection and builds the synthesised info-message
    terms (`{'EXIT',From,Reason}`, the canonical
    `{'DOWN',Ref,process,Object,Reason}`, `{nodeup,Node}`,
    `{nodedown,Node}`). Pure; no I/O, no callback invocation.
  - `outcome_from_call_reply` / `outcome_from_cast_reply` /
    `outcome_from_info_reply` / `outcome_from_sys_reply`: the
    **reply-to-outcome** mappers. Pure.
  - `apply_outcome<St, S: NodeSubstrate>(&mut S, Outcome<St>) ->
    ApplyResult<St>`: performs the reply I/O an outcome carries
    (`NodeSubstrate::reply_gen_call`, fire-and-forget) and reports loop
    continuation. **Generic over the state type `St`, not over a
    callback trait**, so both runtimes call it.
  - The sync `GenServer` trait, `spawn_genserver<G: GenServer, S>` (an
    init+spawn sequence inspired by OTP's `gen_server:init_it/6` over the
    substrate, with `init` kept synchronous on the caller's thread and
    `init` return collapsed to `Result<State, Term>`), and the sync
    `dispatch_event<G>(SubstrateEvent, G::State) -> Outcome`: the
    ready-made sync surface a synchronous BYO runtime drives directly.
  - The **receive-timeout** leg (`Timeout`, `TimeoutTimer`,
    `GenServer::init_timeout`, the `…Timeout` reply / `Outcome` /
    `ApplyResult` variants): OTP's `{noreply, State, Timeout}` /
    `{reply, Reply, State, Timeout}` / `{ok, State, Timeout}` expressed over
    the substrate `start_timer` / `cancel_timer` ops. A drive loop threads
    each inbound event through `TimeoutTimer::intercept` (arbitrate live /
    stale / cancel) and arms what the applied outcome requested; the engine
    lives substrate-side (only a timer-hosting substrate honours it, a
    timerless one fails loud at the arm). See `src/timeout.rs`.
  - The callback-requested `hibernate` action. Reply-bearing callbacks send
    their reply before returning `ApplyResult::Hibernate`; no-reply and
    continue callbacks return the same driver instruction directly. A foreign
    runtime can compact its process state before waiting. The shipped Rust
    bridges already park on mailbox receive and retain their Rust state.

- **Per-runtime (the bridge crates):** the callback trait flavour (sync
  `GenServer` here / async `AsyncGenServer` in `-tokio`),
  `spawn_genserver`'s `init` await, the dispatch loop's `.await`, and the
  concrete `run_drive_loop` wait. Each dispatch loop is the same
  five-arm match over `classify` + the mappers; only the `.await`
  differs. This kills the reply-mapping drift hazard between the
  siblings (a bug fix or new reply variant changes one place).

### Why `classify` + mappers are extracted, not inlined

The reply-to-outcome mapping and the event-routing decision encode OTP
gen_server semantics. Inlining them in each runtime's `dispatch_event`
duplicates ~70 lines of semantic logic across the sync and async
siblings, and a sibling differential catches *drift* but the
`cross_substrate` test only exercises the sync surface, so async-vs-sync
mapping drift would go untested. Extracting them is not premature
abstraction: there is a real second caller (tokio), a third on the way
, and a concrete drift hazard. The `Dispatch` sum type names the
model ("which callback, with what").

## Public API surface

```text
// callback.rs
trait GenServer { type State; init; init_timeout (default Infinity);
                  init_continue (default None);
                  handle_continue (default stop);
                  handle_call; handle_cast; handle_info;
                  handle_sys (default ignore);
                  trap_exit (default false); terminate }
enum ContinueReply<S> { NoReply, NoReplyTimeout, Hibernate, Continue, Stop }
enum CallReply<S> { Reply, ReplyTimeout, ReplyHibernate,
                    Defer, DeferTimeout, DeferHibernate, Stop, StopNoReply }
enum CastReply<S> { Continue, ContinueTimeout, Hibernate, Stop }
enum InfoReply<S> { Continue, ContinueTimeout, Hibernate, Stop }
enum SysReply<S>  { Reply, Ignore }

// timeout.rs -- the receive-timeout leg (OTP's {noreply|reply, .., Timeout} /
// {ok, State, Timeout}), over the substrate start_timer / cancel_timer ops.
enum Timeout { Infinity, After { after_ms: u64 } }
enum TimerVerdict { Deliver(SubstrateEvent), Stale }
struct TimeoutTimer { /* one in-flight receive-timeout */ }
    fn intercept(&mut S, owner, SubstrateEvent) -> TimerVerdict
    fn arm(&mut S, owner, after_ms)   // panics on TimerError::Unsupported
    fn is_armed() -> bool

// dispatch.rs
enum Dispatch { Call(GenCallEnvelope), Cast(Term), Info(Term),
                Sys { from_pid: Pid, tag: GenCallTag, message: SystemMessage },
                Ignore }
fn classify(SubstrateEvent) -> Dispatch
enum Outcome<S> { Continue(S), ContinueTimeout { state, after_ms }, Hibernate(S),
                  Stop { reason, state },
                  Reply { envelope, reply_term, state },
                  ReplyTimeout { envelope, reply_term, state, after_ms },
                  ReplyHibernate { envelope, reply_term, state },
                  StopNoReply { reason, state },
                  StopWithReply { envelope, reply_term, reason, state },
                  SysReply { envelope, reply_term, state } }
enum ApplyResult<S> {
    Continue(S),
    ContinueTimeout { state: S, after_ms: u64 },
    Hibernate(S),
    Stop { reason: Term, state: S },
    StopWithReply { envelope: Box<GenCallEnvelope>, reply_term: Term,
                    reason: Term, state: S },
}
enum ContinueApply<S> { Done, Timeout, Hibernate, Chain, Stop }
fn continue_apply_from_reply<S>(ContinueReply<S>) -> ContinueApply<S>
fn dispatch_continue<G: GenServer>(state: G::State, cont: Term)
    -> ContinueApply<G::State>
fn outcome_from_call_reply<St>(CallReply<St>, Pid, GenCallTag) -> Outcome<St>
fn outcome_from_cast_reply<St>(CastReply<St>) -> Outcome<St>
fn outcome_from_info_reply<St>(InfoReply<St>) -> Outcome<St>
fn outcome_from_sys_reply<St>(SysReply<St>, Pid, GenCallTag) -> Outcome<St>
fn dispatch_event<G: GenServer>(SubstrateEvent, G::State) -> Outcome<G::State>
fn spawn_genserver<G: GenServer, S: NodeSubstrate>(
       &mut S, Atom, Term, impl FnOnce(S::Mailbox, G::State, Pid, Timeout))
       -> Result<Pid, GenServerError<S::Error>>
//   (the Timeout is init_timeout(&state) -- OTP {ok, State, Timeout})
fn apply_outcome<St, S: NodeSubstrate>(&mut S, Outcome<St>) -> ApplyResult<St>

// error.rs
enum GenServerError<E> { Substrate(#[source] E), InitFailed { reason: Term } }

// lib.rs (re-exports)
pub use erly_etf::Term;
pub use erly_node_substrate::{
    GenCallEnvelope, GenCallTag, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions,
    SpawnResponse, SubstrateEvent, SystemMessage, TimerError,
};
pub use erly_symbols::{Atom, MonitorTarget, Pid, Ref};
```

Most of these appear on this crate's own surface: `init` /
`handle_cast` / `handle_info` take `Term`s, `handle_call` a
`GenCallEnvelope` (whose reply is keyed by `GenCallTag`), `handle_sys` a
`SystemMessage`, `dispatch_event` a `SubstrateEvent` over a
`NodeSubstrate`, and the server is named by `Pid` / `Atom`. A caller
implementing `GenServer` should not need direct dependencies on
`erly-etf`, `erly-symbols` or `erly-node-substrate` to spell them.

`LinkTarget`, `SendTarget`, `SpawnOptions`, `SpawnResponse`,
`TimerError`, `MonitorTarget` and `Ref` come with `NodeSubstrate`
rather than from this crate's own signatures: the trait is re-exported
here as an *authoring* surface -- a bring-your-own-runtime caller writes
`impl NodeSubstrate for MyNode` against this root -- and an implementor
has to be able to spell every type the trait's own methods mention.

## Out of scope

### Out of domain

- **The concrete drive loops** (`run_drive_loop`): the runtime-specific
  wait loop is irreducibly runtime-bound and lives in the bridge crates.
- **The async `AsyncGenServer` trait**: the sync/async split is
  irreducible; the async trait lives in `erly-genserver-tokio`.
- **A `supervisor` behaviour**: that is `erly-supervisor-host-*`. The
  gen_server / supervisor scope boundary is unchanged by this extraction.

### Known gaps (in-domain, not yet implemented)

- **Callback reply types cannot request a continue.** The core ships
  `handle_continue`, `init_continue`, `ContinueReply`,
  `continue_apply_from_reply`, and `dispatch_continue`, but none of
  `CallReply`, `CastReply`, or `InfoReply` have a
  `{noreply, State, {continue, _}}` variant. In OTP, every callback can
  return the continue action (`gen_server.erl` action type, lines
  738-744). Without these variants, the only continue entry point is
  `init_continue` (the init-returns-fast contract). The `-blocking` and
  `-tokio` bridge drive loops now dispatch the `init_continue` chain
  before the first mailbox receive (each is generic over `G`, so it calls
  `G::init_continue` / `handle_continue` directly); core's substrate-generic
  `spawn_genserver` still threads only `init_timeout` to the caller's
  `thread_fn`, so a bring-your-own drive loop calls `G::init_continue`
  itself. A tool builder porting a gen_server that uses `handle_continue`
  from any callback *other than init* will still find that entry point
  unreachable. In tension with `Status: ready`.
- **Extended `init` return shapes (stop vs error).** OTP's
  `gen_server:init/1` can return `{ok, State}`, `{ok, State, Action}`,
  `{stop, Reason}`, `ignore`, or `{error, Reason}`
  (`gen_server.erl:315-320`). The timeout action is covered
  ([`GenServer::init_timeout`] supplies the `{ok, State, Timeout}`
  timeout), but `Err(reason)` folds `{stop, Reason}` and
  `{error, Reason}` into one branch, and the distinction matters for
  supervisor restart accounting (`{stop, _}` triggers a restart for
  transient children; `{error, _}` does not). `ignore` (OTP returns
  `ignore` to signal "do not restart") is also absent. No engineering
  blocker; widening the init return type is a pre-1.0 signature change.
  In tension with `Status: ready`.

### Deferred (with engineering reason)

- **Named-timeout actions (`{timeout, T, Msg}`).**
  The integer receive-timeout leg (`{noreply, State, Timeout}` /
  `{reply, Reply, State, Timeout}` / init `{ok, State, Timeout}`,
  delivering the atom `timeout` to `handle_info`) landed: the
  `…Timeout` reply variants, [`Timeout`], and [`TimeoutTimer`] express
  it over the substrate `start_timer` / `cancel_timer` ops (arm a
  wrapped self-timer on return, cancel on the next delivered message,
  drop a stale fire by ref; gen_server.erl:2328-2334, :2373-2388). What
  remains deferred is the rest of OTP's action type
  (`gen_server.erl:738-744`): the named timeout `{timeout, T, Msg}` (a
  custom message rather than the atom `timeout`, plus the `{abs, Bool}`
  option). Blocked on the substrate timer carrying a custom message
  rather than the fixed `timeout` atom, which is an upstream
  `erly-node-substrate` change.

## ADR-0008 oracle posture

**N/A** (no wire format or protocol at this tier).

genserver-core is a pure callback-dispatch state machine: it routes
inbound `SubstrateEvent`s to caller callbacks, maps reply variants to
outcomes, and applies outcomes through the substrate seam. The
`'$gen_call'` / `sys:` wire decoding lives in `erly-node-substrate`
(which carries the ADR 0008 discipline at its tier). There is no remote
OTP `gen_server` component to differential against at the callback-
routing layer in isolation; the `gen_server.erl` reference
implementation lives in the concrete node, not in a standalone codec or
state-machine that a peer calls into.

This is the same posture as `erly-global-host-core` (HashMap registry,
no wire format to differential), with one nuance worth naming: a remote
wire shape (`'$gen_call'` / `'$gen_cast'` / `sys:`) does exist for
genserver, but it is *owned by `erly-node-substrate`*, not deferred from
this crate. ADR 0008 covers the substrate's decoding at its own tier;
genserver-core's responsibility starts after decode, at the dispatch
layer, where there is no OTP-side reference implementation to
differential against at this tier in isolation. Coverage is the
`cross_substrate` behaviour tests (`tests/cross_substrate.rs` via
`StubSubstrate`) plus the bridge crates' integration tests against real
nodes.

## Performance budget

Cold-path / "don't be embarrassing": the dispatch surface allocates only
the synthesised info-message tuples. For an inbound gen_call it clones
only the small caller PID and reply tag before moving the original
request envelope into the callback; reply outcomes carry `Term::Nil` in
the request field because routing never reads the request payload. No
request-sized clone occurs on the ordinary call path. No benchmark gate
at v0.1; the work is bounded by term size, set by the peer.

## Runtime stance

Sans-io. Generic over `NodeSubstrate`. No concrete `erly-node` dependency;
no runtime primitives. Both the blocking and tokio bridge crates depend on
this crate; neither requires that this crate know about their runtimes.

## Definition of done

- [x] The substrate-generic surface (trait, reply enums, `Outcome` /
      `ApplyResult`, `classify`, mappers, `dispatch_event`,
      `spawn_genserver`, `apply_outcome`, `GenServerError<E>`) lives here,
      sans-io, generic over `NodeSubstrate`, with no `erly-node-blocking`
      / `erly-node-tokio` dependency.
- [x] `erly-genserver-blocking` is reduced to `run_drive_loop` + re-exports
      and its tests pass unchanged in behaviour.
- [x] `erly-genserver-tokio` drives off this crate's `classify` + mappers +
      `apply_outcome`, sharing the reply-mapping logic.
- [x] The cross-substrate genericity tests (`StubSubstrate` from
      `erly-node-substrate-conformance` driving `dispatch_event` +
      `apply_outcome`) live here (`tests/cross_substrate.rs`).
- [x] Callback-dispatch unit tests (`tests/callback_dispatch.rs`,
      14 tests): `GenServer` trait dispatch without node I/O --
      call/cast/info/sys routing, all reply variants including
      `StopNoReply` and `Defer`.
- [x] Dispatch-internals unit tests (`tests/dispatch_internals.rs`,
      16 tests): direct coverage of `outcome_from_*` mappers and
      `classify`: each `SubstrateEvent` variant mapped to the
      expected `Dispatch`, each reply variant mapped to the expected
      `Outcome`.
- [x] The receive-timeout leg (`Timeout` / `TimeoutTimer`): the `…Timeout`
      reply variants + `init_timeout` arm a wrapped self-timer over the
      substrate `start_timer` / `cancel_timer` ops; the next delivered message
      cancels it, a stale fire is dropped by ref, a `sys` message leaves it
      armed, and a timerless substrate fails loud. Exercised over the stub
      wheel in `tests/receive_timeout.rs` (9 tests): noreply-timeout fires ->
      `handle_info(timeout)`, message-arrival cancels, reply-timeout replies +
      arms, `Timeout == 0` fires-when-empty / yields-to-queued, stale-fire
      drop, sys-survives, `init_timeout` arms, and the `Unsupported` loud
      panic.
- [x] `cargo xtask check-layers` accepts `erly-genserver-core` at layer 8.
- [x] `just preflight` green.

## Open questions

None.
