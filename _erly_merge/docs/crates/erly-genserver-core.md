# erly-genserver-core

Status: ready
Release: v0.1
Layer: 8

`erly-genserver-core` is the runtime-neutral core of the `erly-genserver`
family: the substrate-generic `gen_server`-style callback model for
Rust-side BEAM processes. It is the crate a bring-your-own-runtime
consumer (DREAM) links directly; `erly-genserver-blocking` and
`erly-genserver-tokio` are thin bridges that wire it onto the two shipped
node runtimes.

The crate is **sans-io and generic over the [`NodeSubstrate`] seam**
(ADR 0034). All gen_server dispatch logic -- event routing, the
`{'$gen_cast', _}` / `'$gen_call'` / `sys:` classification, the
synthesised `{'EXIT',_,_}` / `{'DOWN',_,_,_,_}` / `{nodeup,_}` /
`{nodedown,_}` info-message shapes, the reply-to-outcome mapping, and the
reply I/O -- lives here, driven through the seam's `SubstrateEvent` and
substrate-op surface. The runtime bridges add only the wait loop
(`Mailbox::recv` blocking / `AsyncMailbox::recv` tokio) and, for tokio,
the async callback trait.

Layer 8 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
(ADR 0009): the bridges depend on `-core` (8); `-core` depends only on
`erly-node-substrate` (6), `erly-etf`, `erly-symbols`, and `thiserror`.
It is **never bound to a concrete `Node`**.

## What this crate is

The OTP `gen_server` callback model, expressed sans-io over the
`NodeSubstrate` seam. A consumer implements the sync [`GenServer`] trait
(this crate) or the async `AsyncGenServer` trait (`erly-genserver-tokio`)
and the core threads each inbound `SubstrateEvent` through the callbacks.

The model is factored so the **sync** and **async** runtimes share every
piece that is genuinely runtime-neutral, and duplicate only what the
sync/async split forces them to:

- **Shared (this crate):**
  - The reply enums `CallReply<S>`, `CastReply<S>`, `InfoReply<S>`,
    `SysReply<S>` -- pure data, returned by both the sync and async
    callback traits.
  - `Outcome<S>` and `ApplyResult<S>` -- the dispatch product and the
    apply result.
  - `GenServerError<E>` -- generic over the substrate error `E`
    (`NodeSubstrate::Error`); the typed source is preserved, not
    stringified.
  - `classify(SubstrateEvent) -> Dispatch` -- the **routing decision**:
    which callback an event drives and with what argument. It performs
    the cast/call detection and builds the synthesised info-message
    terms (`{'EXIT',From,Reason}`, the canonical
    `{'DOWN',Ref,process,Object,Reason}`, `{nodeup,Node}`,
    `{nodedown,Node}`). Pure; no I/O, no callback invocation.
  - `outcome_from_call_reply` / `outcome_from_cast_reply` /
    `outcome_from_info_reply` / `outcome_from_sys_reply` -- the
    **reply-to-outcome** mappers. Pure.
  - `apply_outcome<St, S: NodeSubstrate>(&mut S, Outcome<St>) ->
    ApplyResult<St>` -- performs the reply I/O an outcome carries
    (`NodeSubstrate::reply_gen_call`, fire-and-forget) and reports loop
    continuation. **Generic over the state type `St`, not over a
    callback trait**, so both runtimes call it.
  - The sync `GenServer` trait, `spawn_genserver<G: GenServer, S>` (an
    init+spawn sequence inspired by OTP's `gen_server:init_it/6` over the
    substrate, with `init` kept synchronous on the caller's thread and
    `init` return collapsed to `Result<State, Term>`), and the sync
    `dispatch_event<G>(SubstrateEvent, G::State) -> Outcome` -- the
    ready-made sync surface a synchronous BYO runtime drives directly.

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
siblings -- and a sibling differential catches *drift* but the
`cross_substrate` test only exercises the sync surface, so async-vs-sync
mapping drift would go untested. Extracting them is not premature
abstraction: there is a real second consumer (tokio), a third on the way
(DREAM), and a concrete drift hazard. The `Dispatch` sum type names the
model ("which callback, with what").

## Public API surface

```text
// callback.rs
trait GenServer { type State; init; handle_call; handle_cast;
                  handle_info; handle_sys (default ignore);
                  trap_exit (default true); terminate }
enum CallReply<S> { Reply, Defer, Stop, StopNoReply }
enum CastReply<S> { Continue, Stop }
enum InfoReply<S> { Continue, Stop }
enum SysReply<S>  { Reply, Ignore }

// dispatch.rs
enum Dispatch { Call(GenCallEnvelope), Cast(Term), Info(Term),
                Sys { from_pid: Pid, tag: GenCallTag, message: SystemMessage },
                Ignore }
fn classify(SubstrateEvent) -> Dispatch
enum Outcome<S> { Continue(S), Stop { reason, state },
                  Reply { envelope, reply_term, state },
                  StopNoReply { reason, state },
                  StopWithReply { envelope, reply_term, reason, state },
                  SysReply { envelope, reply_term, state } }
enum ApplyResult<S> {
    Continue(S),
    Stop { reason: Term, state: S },
    StopWithReply { envelope: Box<GenCallEnvelope>, reply_term: Term,
                    reason: Term, state: S },
}
fn outcome_from_call_reply<St>(CallReply<St>, GenCallEnvelope) -> Outcome<St>
fn outcome_from_cast_reply<St>(CastReply<St>) -> Outcome<St>
fn outcome_from_info_reply<St>(InfoReply<St>) -> Outcome<St>
fn outcome_from_sys_reply<St>(SysReply<St>, Pid, GenCallTag) -> Outcome<St>
fn dispatch_event<G: GenServer>(SubstrateEvent, G::State) -> Outcome<G::State>
fn spawn_genserver<G: GenServer, S: NodeSubstrate>(
       &mut S, Atom, Term, impl FnOnce(S::Mailbox, G::State, Pid))
       -> Result<Pid, GenServerError<S::Error>>
fn apply_outcome<St, S: NodeSubstrate>(&mut S, Outcome<St>) -> ApplyResult<St>

// error.rs
enum GenServerError<E> { Substrate(#[source] E), InitFailed { reason: Term } }

// lib.rs (re-exports)
pub use erly_node_substrate::SystemMessage;
```

## Out of scope

### Out of domain

- **The concrete drive loops** (`run_drive_loop`) -- the runtime-specific
  wait loop is irreducibly runtime-bound and lives in the bridge crates.
- **The async `AsyncGenServer` trait** -- the sync/async split is
  irreducible; the async trait lives in `erly-genserver-tokio`.
- **A `supervisor` behaviour** -- that is `erly-supervisor-host-*`. The
  gen_server / supervisor scope boundary is unchanged by this extraction.

### Deferred (with engineering reason)

- **Node-event delivery from the convenience drivers.** The seam's
  `SubstrateEvent::NodeUp` / `NodeDown` arms are handled by
  `classify`/`dispatch_event` (so a BYO loop feeding node events works),
  but the shipped convenience drivers wait on the mailbox only and do not
  pump node events. A proper fix needs the tokio awaitable node-event
  primitive (a node-tier change); tracked in `backlog.md` (latent bugs
  #1/#2).

- **`handle_continue` support.** OTP's `gen_server` supports returning
  `{continue, Continue}` from any callback to trigger `handle_continue/2`
  before the next external message is processed (`gen_server.erl:439-442`,
  `:2290-2299`). This requires a new `HandleContinueReply` variant, a new
  callback, new `Outcome` plumbing through `apply_outcome`, and new drive
  loop integration in the blocking and tokio bridges. None of this exists
  yet. Trigger: a consumer building a stateful protocol gen_server where
  init-time work must yield to the message loop quickly without blocking
  the mailbox.

- **Action support (timeout, hibernate, `{timeout, T, Msg}`).** OTP
  callbacks can return a timeout or hibernate action alongside any reply
  variant (`gen_server.erl:678-744` action type, `:2596-2626` handling).
  The current `CallReply` / `CastReply` / `InfoReply` enums carry only
  state; they have no action slot. Adding actions requires widening every
  reply enum and threading action dispatch through the drive loops.
  Trigger: a consumer needing timeout-driven retries or hibernation that
  today must drive its own deadline tracking through the message loop.

- **Extended `init` return shapes.** OTP's `gen_server:init/1` can return
  `{ok, State}`, `{ok, State, Action}`, `{stop, Reason}`, `{stop, Reason,
  State}`, or `{error, Reason}` (`gen_server.erl:394-400`). The current
  `init` return is `Result<State, Term>`, which collapses all five into two
  branches: `Ok(State)` (treated as `{ok, State}`, no init-time action)
  and `Err(reason)` (treated as `{stop, Reason}`). The distinction between
  `{stop, Reason}` and `{error, Reason}` matters for supervisor restart
  accounting. Trigger: a consumer needing to distinguish init-time stop
  from init-time error for correct supervisor restart semantics.

## ADR-0008 oracle posture

**N/A** (no wire format or protocol at this tier).

genserver-core is a pure callback-dispatch state machine: it routes
inbound `SubstrateEvent`s to consumer callbacks, maps reply variants to
outcomes, and applies outcomes through the substrate seam. The
`'$gen_call'` / `sys:` wire decoding lives in `erly-node-substrate`
(which carries the ADR 0008 discipline at its tier). There is no remote
OTP `gen_server` component to differential against at the callback-
routing layer in isolation -- the `gen_server.erl` reference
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
the synthesised info-message tuples and clones the gen_call envelope to
retain the reply tag (one clone per inbound call, unavoidable -- the
callback consumes the request, the reply path needs the tag). No
per-message heap churn beyond that. No benchmark gate at v0.1; the work
is bounded by term size, set by the peer.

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
      15 tests): `GenServer` trait dispatch without node I/O --
      call/cast/info/sys routing, all reply variants including
      `StopNoReply` and `Defer`.
- [x] Dispatch-internals unit tests (`tests/dispatch_internals.rs`,
      12 tests): direct coverage of `outcome_from_*` mappers and
      `classify` -- each `SubstrateEvent` variant mapped to the
      expected `Dispatch`, each reply variant mapped to the expected
      `Outcome`.
- [x] `cargo xtask check-layers` accepts `erly-genserver-core` at layer 8.
- [x] `just preflight` green.

## Open questions

None.
