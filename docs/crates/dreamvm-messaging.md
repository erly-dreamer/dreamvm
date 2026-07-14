# dreamvm-messaging

Status: building (v0.8 C2 -- the messaging vocabulary: `Delivery` +
`classify`, `ReplyTo`, `Request`, `Dest`/`IntoDest`, the gen_call
client wire helper). Consumed by the service tiers (host-runtime
gen_server home, the future `Node` handle C3, the SDK C3b) and by the
in-scheduler native-receive specialist.
Milestone: v0.8 C2 (`docs/rust-interop/04-messaging.md`).
Layer: 5 (see `crates/xtask/src/main.rs::layer_map`).

## What this crate is

The typed messaging surface a native process reaches for when it
speaks the OTP mailbox protocol -- the vocabulary that turns an
untyped BEAM mailbox into typed, exhaustively-matched deliveries and
typed request/reply. It sits one step above the codec
(`dreamvm-nif`) and the call context (`dreamvm-bif-traits`),
composing them into the messaging layer every service tier wraps.

- [`Delivery<T>`] -- the OTP envelope unwrapped exactly once. An
  Elixir `GenServer.call` and a native `.call()` land in the SAME
  match arm. `Delivery::Foreign` is a variant of the enum ITSELF, so
  rustc's ordinary match-exhaustiveness makes the open world
  unskippable -- no protocol-side catch-all.
- [`classify`] -- THE envelope unwrap, used by every native receiver
  (the fiber recv, the in-scheduler specialist, the test facade). NOT
  used by the erly `GenServer` core, which owns its own service-side
  classify; they coexist by design.
- [`ReplyTo`] -- an owned, single-use reply capability. An in-VM callback uses
  `ReplyTo::reply`; async, thread, and fiber process homes expose matching
  context-local `reply` methods. `ReplyTo::reply_via` is reserved for work that
  has deliberately left its receiving process.
- [`Request`] -- one call shape defined once, consumed by every
  caller tier; `type Reply` carries both `Encode + Decode`.
- [`Dest`] / [`IntoDest`] -- the full OTP destination grammar
  (`Pid`, registered name, `{name, node}`, `{global, _}`,
  `{via, M, N}`).
- [`gen_call_send`] -- the internal gen_call CLIENT wire helper the
  tiers wrap. Mints the correlation ref, emits the `$gen_call`
  request, and hands back the refs to await on.
- [`ProcessMonitor`] and [`ProcessEffectError`] -- the monitor handle and
  shared error vocabulary used by fiber, async, and thread process homes for
  standalone links and monitors.

## Two design laws (load-bearing)

### The owned-delivery invariant (`03-env-and-suspend.md`)

`Delivery<T>` borrows NOTHING from the fiber or its `Env` -- it owns
its detached [`OffHeapTerm`] backings (`Foreign`, and the `Down`/`Exit`
reasons) outright. That is the single fact the whole suspend borrow
story rests on: an owned `Delivery` can be held across a suspend and a
`Delivery::borrow()` survives it, because no collection moves detached
storage. A future zero-copy `Delivery` that BORROWED from the fiber
(`'a`-tied) would re-entangle them and break the marquee
classify-and-destructure pattern; it is rejected by construction (the
type owns, never borrows). Tribunal F3-positive pins it.

`Delivery::borrow()` is `Option`, not `Result` (a landed-shape
refinement of `03`'s "fallible" wording): only the raw-bearing arm
(`Foreign`) carries a `TermRef`; there is no error to report, just
arms with no raw backing.

### classify accepts BOTH gen_call From shapes

`classify` unwraps `{'$gen_call', {FromPid, Tag}, Msg}` where `Tag` is
EITHER a plain `reference()` OR the OTP-24+ `[alias | Ref]` improper
list -- the alias form is what a modern `GenServer.call` emits
(`gen.erl` `do_call/4`: local-infinity uses `{self(), Mref}`, the
general/timeout/remote path uses `Tag = [alias | Mref]`, gen.erl
lines 239-268; `gen:reply/2` sends `{Tag, Reply}` to the caller for
the plain form and to the alias ref for the alias form, gen.erl lines
549-554). A `Call` whose inner `Msg` fails to decode becomes
`Foreign(whole original term)` with the `ReplyTo` NOT extracted -- an
un-replied foreign call times out caller-side, BEAM-faithfully.
`Foreign` always carries the ORIGINAL bytes intact; a
partially-consumed foreign term is a bug class.

## The in-scheduler gen_call physics (landed-shape note)

`gen_call_send` emits OTP's **local-infinity plain-ref From form**
(`{'$gen_call', {self, Ref}, Req}`), the shape whose reply
`{Ref, Reply}` the shipped A5 `take_matching` scan matches at tuple
element 0 (`mailbox_await_ref_match`, `dreamvm-process`). This is
genuinely OTP-faithful -- it is `gen.erl`'s own local-infinity path,
where the single `Ref` is BOTH the reply tag and the monitor ref. The
alias-form From (`{self, [alias|Ref]}`) belongs to the OFF-VM / tokio
caller path (the R1 channel-alias, C3), whose reply routes through the
channel alias, NOT the A5 mailbox scan; emitting it in-scheduler would
require (a) an alias-mint verb on `Env` (not yet present) and (b) an
A5 scan that probes INSIDE `[alias|Ref]` at element 0 (the shipped
scan matches only a bare ref). See the C2 report + `04-messaging.md`
landed note. `classify` still accepts both From shapes on the RECEIVE
side (independent of the scan), so an inbound alias-form call from a
future off-VM caller already unwraps correctly.

## Coexistence with the erly gen_server core

The erly `GenServer` core (C1's home) owns its OWN service-side
classify; `dreamvm-messaging::classify` is the NATIVE-receiver unwrap
(fiber recv, in-scheduler specialist, test facade). They coexist by
design -- adopting `Request`/`ReplyTo` in a typed service example is
ADDITIVE; it does not rewire the erly core.

## Layering

Deps: `dreamvm-term` (L4, downward) + `dreamvm-nif` /
`dreamvm-bif-traits` / `dreamvm-error` (all L5, same-layer DAG) +
`erly-symbols`. `dreamvm-nif-derive` (proc-macro, layer-exempt)
supplies `#[derive(Request)]`, re-exported here. No `tokio`, no
process/scheduler crate -- the vocabulary is transport-agnostic; the
`Env` boundary is the only privileged seam it reaches, and only
through `dreamvm-bif-traits`.
