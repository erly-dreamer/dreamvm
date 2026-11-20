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

## Typed callback contract

`LiveView` declares `NAME`, `Assigns`, `Event`, `Info`, a compiled `Template`,
and synchronous mount, event and info callbacks. `ViewCtx` exposes the actual
caller PID, connected-mount state and ordered push events. It creates no
executor, timer owner or mailbox. Host-origin info messages use the channel's
ordinary address and mailbox.

`#[derive(Assigns)]` supports named fields of `i64`, `String` and `bool`.
Signed integers round-trip over the full Rust `i64` range.
The scoped `Payload` projects only requested atom-keyed assigns or
string-keyed params, session and event values. Each field lookup has an
explicit SDK work bound of 4096 candidate pairs. Immutable maps follow
the existing hash route, without limiting logical map size. Exceeding the
work bound is a conversion failure, never a successful partial decode. This
is a borrowed semantic map lookup, not an ioctl projection or detached
document snapshot.

`#[derive(LiveEvent)]` maps client names to unit or named-field variants.
Unit variants also decode atom-shaped server info messages. Unknown info
messages leave assigns unchanged. Event replies and push payloads contain
string-keyed scalar pairs, which the companion converts to maps.

`heex!(AssignsType, "...")` accepts `{@field}` slots. Rust checks each field
against the assigns type. The template records per-slot dependencies;
Phoenix's `__changed__` map controls tracked slots. An absent or nil change
map requests a complete render. The adapter owns the actual BEAM dynamic
fun; Rust returns only escaped binary dynamics or the Elixir `nil` atom for
unchanged slots. The no-reply event result and nil change metadata use that
same atom. Proper empty lists remain container values, including empty
pushes and dynamic lists.

## Boundaries

The supported initial template is flat static HTML with escaped dynamic
values. Components, comprehensions, uploads, navigation, layouts supplied by
Rust and code migration require separate actual consumers. Dynamic text is
always escaped; no raw-HTML opt-out is exposed. Phoenix scaffolding, routes,
endpoint and application supervision belong to the application.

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

## Verification

```console
cargo nextest run -p dreamvm-liveview
cargo test -p dreamvm-liveview --doc doc_pages
```

The `doc_pages` doctest compiles the `rust` blocks in the
[Phoenix LiveView guide](../guides/phoenix-liveview.md).
