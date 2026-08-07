# Phoenix and LiveView on DREAM

DREAM boots ordinary Elixir applications, and that includes the full Phoenix
stack. An existing Phoenix application runs unmodified. If you want to go
further, a LiveView's lifecycle can be implemented in Rust while Phoenix keeps
handling WebSockets, DOM diffing, and the client protocol.

That split is the interesting part: Phoenix is very good at the browser-facing
half, and it does not need to know that the process holding a LiveView's state
is written in Rust.

## What runs today

DREAM runs standard Mix releases using their own generated start scripts. The
acceptance suite, pinned to the OTP release named in `mise.toml`, covers:

- **Phoenix 1.7+ and LiveView** — the full WebSocket join, render, diff, and
  event path.
- **Distribution** — clustered nodes over mutual TLS with a shared EPMD.
- **PubSub and Presence** — cross-node broadcasts and presence diffs.
- **Ecto** — database connectivity and query execution.
- **HTTP/2 and HTTPS** — endpoint termination for JSON, channels, and
  telemetry.

[What works end-to-end today](../reference/what-works.md) names the test behind each of
these.

## Running a Phoenix application

Nothing about the workflow changes. Build a Mix release as usual and run it on
DREAM, either by putting DREAM's `bin/` first on `PATH` (see
[Deployment](deployment.md)) or by assembling the application and its Rust
components into a single executable (see [Application assembly](assembly.md)).

During development, the assembled executable stands in for `mix`:

```console
./build/bin/dreamvm mix phx.server
```

## The Tokenboard reference application

[Tokenboard](../../examples/tokenboard/) is a clustered Phoenix LiveView
application backed by Rust services — the fullest worked example of this
combination. It pairs a standard Phoenix frontend in `acceptance/phoenix_app/`
with two Rust components:

- **`native/services/`** — a typed gen server with timers and dirty-CPU
  cancellation, exposing the `ExTokenize` NIF-shaped API and making typed calls
  back into live Elixir policy code.
- **`native/liveview/`** — a `"counter"` LiveView implemented entirely in Rust,
  served through `DreamVM.LiveView.Adapter`, handling mount, render, diff, and
  server-initiated pushes.

Elixir starts both through ordinary OTP child specs. They are supervised like
any other child: if a Rust component panics, it crashes and is restarted with a
fresh pid and clean state, exactly as an Erlang process would be.

To see the whole stack run:

```console
just acceptance-test tokenboard_native_gen_server
```

That scenario assembles the locked executable and exercises NIF interception,
supervision, fiber calls, timers, typed imports, HTTPS, LiveView, and native
rollout through the acceptance harness.

## What to watch out for

The Phoenix stack itself runs well, but DREAM's runtime is a separate
implementation rather than a port of the C BEAM. The things most likely to
cause trouble are tools that reach past the documented interfaces: deep
introspection of scheduler internals, unsupported NIFs, and code that depends
on C BEAM implementation details rather than OTP behaviour.

Check [known limitations](../reference/known-limitations.md) for the current inventory of
gaps before committing a production Phoenix deployment.

## What to read next

- [Deployment](deployment.md) — Mix releases and running a node.
- [Distributed clusters](distributed-clusters.md) — the clustering LiveView and
  PubSub rely on.
- [Elixir with Rust](elixir-with-rust.md) — adding a Rust service to a Mix
  application.
