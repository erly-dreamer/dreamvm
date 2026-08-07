# dreamvm-liveview

Layer: 10 (see `crates/xtask/src/main.rs::layer_map`)

The Rust surface for Phoenix LiveView applications whose application code is
100% Rust. Phoenix's channels, transport, and diff engine keep running as
BEAM bytecode; this crate supplies the typed Rust side and the
Erlang-visible dispatch module the DREAM-shipped adapter proxies the
behaviour callbacks through. Design and the verified phoenix_live_view
1.1.30 wire contract: `docs/design/rust-liveview.md`; dispatch primitive:
`docs/design/native/native-module-export.md`.

## Scope

- The `LiveView` trait (`NAME`, typed `Assigns`, enum-dispatched `Event`,
  `Info`): mount, handle_event, handle_info, and the associated compiled
  template. Callbacks run inside the Phoenix channel process on its
  scheduler slot.
- The compiled `Template`: `Phoenix.LiveView.Rendered`'s static/dynamic
  split (`statics == slots + 1`, per-slot assign dependency sets,
  fingerprint, root bit) with `__changed__`-driven `nil` dynamics.
- HTML escape-by-default (`ToHtml`, `Raw` opt-out).
- Client event decoding (`LiveEvent`, borrowed string-keyed `Payload<'call>`
  maps). Derived events decode only their declared fields directly from the
  incoming BEAM term.
- The view registry (inventory, `register_live_view!`) and the
  `dreamvm_liveview` BIF module: `template/1`, `mount/3`,
  `render_dynamics/3`, `handle_event/4`, `handle_info/3`, and
  `adapter_beam/0` (returns the compiled `DreamVM.LiveView.Adapter` `.beam`
  so an application can load it at boot without carrying the fixture on
  disk). `template/1` hands
  back the `heex!` statics as the `&'static [&'static str]` they already are.
  `handle_info/3` decodes the message before the assigns and returns the
  caller's own assigns term unchanged for a message outside the view's `Info`
  protocol, so a dropped signal costs no decode, no encode, and no copy;
  the erased vtable entry says so in its type, returning
  `Option<OwnedTerm>` where `None` is "unchanged".
- The adapter module: committed Elixir source
  (`sources/dreamvm_liveview_adapter.ex`, `DreamVM.LiveView.Adapter`) plus
  the pinned-toolchain `.beam` fixture, exported as `ADAPTER_EX` /
  `ADAPTER_BEAM` / `ADAPTER_MODULE`. The source is deliberately not
  `use Phoenix.LiveView`: every Phoenix call is a plain runtime remote
  call, so regeneration is `mise exec -- elixirc -o fixtures
  sources/dreamvm_liveview_adapter.ex` with no Hex dependencies, and the
  fixture stays decoupled from the pinned phoenix_live_view version
  (undefined-remote warnings at compile are expected). Commit the fixture
  with `git add -f`. `elixirc` bakes the absolute source path into the
  `Dbgi`/`Docs`/`CInf` chunks, so after recompiling run
  `cargo xtask normalize-fixture-paths` to rewrite those to the in-tree
  relative path (preserves `module_md5`; idempotent).

## Boundaries

- v0.8 vertical: flat escaped dynamics only. Nested `Rendered`,
  `Comprehension` (`:for`), `Component`, uploads, and live navigation land
  behind demo evidence, not speculatively.
- No Rust-side view state registry: state is the typed assigns struct,
  owned by the socket as terms. Native heavyweight state uses a
  `#[resource]` handle inside an assign.
- Change-tracking bookkeeping is never reimplemented: the adapter merges
  assign updates through `'Elixir.Phoenix.Component':assign/3`.
- No Phoenix scaffolding (router/endpooint): the app or example owns it.

## Layer

Layer 10, same-layer acyclic edge onto `dreamvm-native`: the crate is
modelled on a third-party library consuming only the SDK facade, so the
surface stays copyable out-of-tree ("a rust-liveview library splits out one
day"). Proc-macros live in `dreamvm-liveview-macro` (layer-exempt).

## Testing

`tests/template.rs` covers the template compiler invariants, escaping,
tracked/untracked dynamics, event decode, and the erased registry path
driven with the exact assigns-term shapes the adapter passes (including
`__changed__` as a map, as `nil`, and absent). End-to-end acceptance (a
mounted view over the LiveView WebSocket against real Phoenix) is exercised
by `crates/dreamvm-acceptance/tests/tokenboard_rust_liveview.rs` and the
Tokenboard demo in `examples/tokenboard`.
`tests/html_allocations.rs` holds plain and escape-heavy text slots to one
allocation with no reallocations, and verifies that byte-scanned escaping
preserves UTF-8 runs exactly.
`tests/change_tracking_allocations.rs` verifies that extracting changed atom
names borrows from flat and HAMT-sized maps without adding per-key
allocations.
`tests/view_ctx_message_allocations.rs` checks that server-push messages
encode directly into a process term without an intermediate detached owner.
`tests/bif_string_allocations.rs` invokes the generated `template/1` shim and
pins its allocation count so view-key decoding remains a borrowed `&str`
instead of adding an owned buffer on every dispatch, and so the statics are
not collected into an owned vector on the way out.
`tests/event_payload_allocations.rs` verifies that derived event fields decode
directly from flat and HAMT payload maps without an intermediate allocation.
