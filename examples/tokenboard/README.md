# Tokenboard

Tokenboard is the Rust half of DREAM's clustered Phoenix LiveView reference
application. The Phoenix source remains in
[`acceptance/phoenix_app/`](../../acceptance/phoenix_app/); the build manifests
under [`acceptance/`](../../acceptance/) assemble that application with the two
application-specific Rust components in this directory.

## Layout

- [`native/services/`](native/services/) implements the `ExTokenize`
  NIF-shaped API, a typed gen server, a scheduler fiber, timers, dirty CPU
  cancellation, and typed calls into live Elixir policy.
- [`native/liveview/`](native/liveview/) implements the `"counter"` Rust
  LiveView served through `DreamVM.LiveView.Adapter`.

The services package depends only on `dreamvm-native`. The LiveView package
depends only on `dreamvm-liveview` and `dreamvm-native`. Both manifests use
exact SDK versions like an out-of-tree application; the generated build patches
those versions to the source bundle carried by the DREAM CLI until the SDK
crates are published. They remain workspace members so the repository gate
owns their tests and lints, but they are excluded from DREAM's runtime layer
inventory.

## Runtime Behavior

Elixir starts `pool_manager` and `doc_watcher` through ordinary OTP child
specs. The public native registration macros provide their constructors.
Supervision is observed through replacement pids and fresh state, without
application access to VM-owned storage. The document watcher calls the Elixir
config server through public `Fiber::call`, including finite and infinite
deadlines.

The `rule-v1-3` feature produces the separately linked rollout candidate. It
does not dynamically load Rust code: the acceptance scenario replaces an
operating-system process with an executable carrying the new native component.

## Validation

Unit tests cover service protocols, tokenizer rules, allocation behavior, and
the Rust LiveView template and events. The load-bearing checks assemble the
locked application executable and drive NIF interception, supervision, fiber
calls, timers, typed imports, HTTPS, LiveView, and native rollout through the
acceptance harness.

Run a focused scenario from the repository root:

```console
just acceptance-test tokenboard_native_gen_server
```

See the [Rust interop acceptance guide](../../docs/reference/rust-sdk/acceptance.md)
for the complete scenario map.
