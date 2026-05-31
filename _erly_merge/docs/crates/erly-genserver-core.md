# erly-genserver-core

Status: ready candidate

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
  - The sync `GenServer` trait, `spawn_genserver<G: GenServer, S>` (the
    OTP `gen_server:init_it/6` sequence over the substrate), and the
    sync `dispatch_event<G>(SubstrateEvent, G::State) -> Outcome` -- the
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

## What this crate is NOT (out of scope)

- **The concrete drive loops** (`run_drive_loop`) -- out-of-domain here;
  they own the runtime-specific wait and live in the bridge crates.
- **The async `AsyncGenServer` trait** -- out-of-domain here; it lives in
  `erly-genserver-tokio` (the sync/async split is irreducible).
- **Node-event delivery to the convenience drivers.** The seam's
  `SubstrateEvent::NodeUp` / `NodeDown` arms are handled by
  `classify`/`dispatch_event` (so a BYO loop feeding node events works),
  but the shipped convenience drivers wait on the mailbox only and do not
  pump node events. *Deferred* (engineering-bounded): a proper fix needs
  the tokio awaitable node-event primitive (a node-tier change); tracked
  in `backlog.md` (latent bugs #1/#2).
- **A `supervisor` behaviour** -- that is `erly-supervisor-host-*`. The
  gen_server / supervisor scope boundary is unchanged by this extraction.

## Public API surface

```text
// callback.rs
trait GenServer { type State; init; handle_call; handle_cast;
                  handle_info; handle_sys (default ignore); terminate }
enum CallReply<S> { Reply, Defer, Stop }
enum CastReply<S> { Continue, Stop }
enum InfoReply<S> { Continue, Stop }
enum SysReply<S>  { Reply, Ignore }

// dispatch.rs
enum Dispatch { Call(GenCallEnvelope), Cast(Term), Info(Term),
                Sys { from_pid: Pid, tag: GenCallTag, message: SystemMessage },
                Ignore }
fn classify(SubstrateEvent) -> Dispatch
enum Outcome<S> { Continue, Stop, Reply, StopWithReply, SysReply }
enum ApplyResult<S> { Continue, Stop }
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
```

## Performance budget

Cold-path / "don't be embarrassing": the dispatch surface allocates only
the synthesised info-message tuples and clones the gen_call envelope to
retain the reply tag (one clone per inbound call, unavoidable -- the
callback consumes the request, the reply path needs the tag). No
per-message heap churn beyond that. No benchmark gate at v0.1; the work
is bounded by term size, set by the peer.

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
- [x] `cargo xtask check-layers` accepts `erly-genserver-core` at layer 8.
- [x] `just preflight` green.

No differential oracle: this crate runs no format/protocol wire codec of
its own (the `'$gen_call'` / `sys:` decode lives in `erly-node-substrate`,
which carries that discipline). Coverage is the `cross_substrate`
behaviour tests plus the bridge crates' integration tests. The `ready`
flip rides the host-fleet readiness pass (`backlog.md`), coherent across
the `-core` family, not piecemeal.
