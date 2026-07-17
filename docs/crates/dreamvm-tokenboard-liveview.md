# dreamvm-tokenboard-liveview

The Tokenboard acceptance application's Rust LiveView: the `"counter"` demo
view served through the DREAM-shipped adapter module
(`DreamVM.LiveView.Adapter`). It is the executable proof for the v0.8 Rust
LiveView vertical (`docs/design/rust-liveview.md`): mount with typed
assigns, `heex!` static/dynamic rendering with `__changed__`-driven diffs,
client events, and server push via `ctx.send_after`.

Layer: 10, beside `dreamvm-liveview` (acyclic same-layer edges:
tokenboard-liveview -> liveview -> native). The view cannot live in
`dreamvm-tokenboard` (layer 9) because that would create an upward edge
onto `dreamvm-liveview`. Like `dreamvm-liveview`, it is modelled on a
third-party crate: it consumes only the public LiveView surface plus the
`dreamvm-native` facade, so it doubles as a copyable example.

## Scope

- The `Counter` view registered as `"counter"`: assigns
  `{count, label, ticks}`, events `inc` and `set{value}`, and a 200ms
  server-push tick armed in `mount` and re-armed from `handle_info`.
- Unit tests pinning the template's slot order and rendered HTML, which the
  acceptance test's diff-index assertions depend on.

## Boundaries

- An acceptance fixture, not a reusable widget library. Reusable LiveView
  surface belongs in `dreamvm-liveview`.
- No workspace crate depends on it. The acceptance build manifests
  (`acceptance/*.dream.build.toml`) link it into the generated Tokenboard
  executables; the Phoenix route and session wiring live under
  `acceptance/phoenix_app`.

## Validation

Unit tests cover the template shape and event dispatch. The load-bearing
evidence is the LiveView WebSocket acceptance test that mounts `/counter`
against the assembled Tokenboard executable and asserts the rendered tree,
the `inc` event diff, and the pushed tick diff.
