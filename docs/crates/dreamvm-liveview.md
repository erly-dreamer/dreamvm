# dreamvm-liveview

Layer: 10. The crate consumes the public `dreamvm-native` SDK. Its procedural
macros live in `dreamvm-liveview-macro`.

## Scope

Rust applications supply typed LiveView callbacks and flat escaped templates.
Phoenix owns its channel process, socket, assign change tracking, rendering
and WebSocket protocol. Assigns remain BEAM terms in the original socket;
there is no Rust view-state process or retained state registry.

The linked `dreamvm_liveview` functions use the public scoped `#[bif]` API.
A view key selects a registered application implementation. Mount, event and
info callbacks run on the original Phoenix caller; results contain assign
updates and ordered server-push events. Templates return static segments,
a fingerprint and bounded escaped dynamics. The tracking flag comes from
Phoenix, and an untracked render always returns every dynamic value.

The companion `DreamVM.LiveView.Adapter` is committed Elixir source and BEAM
bytecode. It owns the actual Socket and the `Rendered.dynamic` BEAM fun,
merges updates through `Phoenix.Component.assign/2`, and applies outgoing
events through `Phoenix.LiveView.push_event/3`. Its closure captures the
original assigns map and view key. Callback exceptions propagate through
ordinary Phoenix channel lifecycle; no helper PID or alternate dispatcher
owns their results.

## Boundaries

The supported initial template is flat static HTML with escaped dynamic
values. Components, comprehensions, uploads, navigation, layouts supplied by
Rust and code migration require separate actual consumers. Raw HTML is an
explicit opt-out from escaping. Phoenix scaffolding, routes, endpoint and
application supervision belong to the application.

The public facade does not advertise a complete loaded native BEAM module.
The companion is a real loaded module and supplies the LiveView callback
metadata and BEAM closure that Phoenix requires. Application Rust callbacks
remain linked functions reached through ordinary remote calls.

## Fixture maintenance

Compile `sources/dreamvm_liveview_adapter.ex` with the mise-pinned Elixir and
OTP, emitting `fixtures/Elixir.DreamVM.LiveView.Adapter.beam`. The source uses
plain runtime calls, so compilation needs no Phoenix dependency. Expected
undefined-remote warnings do not replace runtime qualification against the
locked Phoenix package. Normalize its build path with the existing
`cargo xtask normalize-fixture-paths` command, then commit the bytecode.

The exact Phoenix contract and callback result shapes live in
[the design](../design/rust-liveview.md). Real WebSocket consumers use the
application's locked Phoenix code; Rust template and event tests qualify
escaping, field decoding and change tracking separately.
