# What works end-to-end today

DREAM today boots OTP and Elixir applications, runs the Phoenix LiveView,
PubSub, and Presence stack over a TLS-distributed cluster, boots an assembled
Mix release, runs Rust services inside ordinary Erlang, Elixir, and Gleam
supervision trees, and matches the pinned OTP 29.0.5 on a broad differential
suite. Every entry below names the test, example, or compatibility row that
proves it. Where a commonly claimed capability has only partial runnable
proof, that is stated; nothing here is aspirational.

## Highlights

Before the full inventory, here's what DREAM can do today in plain terms:

- **Run a full Phoenix LiveView app in a distributed cluster.** Three DREAM
  nodes boot over mutual-TLS, serve LiveView pages, and broadcast PubSub and
  Presence updates across nodes—the same stack production Elixir apps use.
- **Boot a standard Mix release unmodified.** A `mix release` built for OTP
  29.0.5 boots on DREAM using its own generated start scripts, with no
  changes to the release. That covers `start`, `start_iex`, `eval`, `rpc`,
  `remote`, and the detached `daemon` forms over `run_erl`/`to_erl`. A release
  that bundles its own C ERTS is handled by `dreamvm link --release-root`,
  which overlays the bundled `erts-<vsn>/bin` in place and reverts.
- **Supervise and reach a node with the standard tools.** `-heart` runs a real
  watchdog on Unix: a stopped heartbeat runs `HEART_COMMAND`, and a deliberate
  `init:stop/0` shuts down without a reboot. `erl_call` joins the cluster as a
  hidden node over a real distribution handshake and reproduces the documented
  flag set, its `ei_print_term` result rendering, and the exit statuses scripts
  branch on.
- **Run Rust services inside Erlang/Elixir supervision trees.** A typed Rust
  service can be supervised by an Elixir supervisor, crash, and restart with
  a fresh pid—just like an Erlang process would.
- **Use Rust processes without any BEAM engine at all.** The `native-processes`
  feature gives you pids, mailboxes, links, monitors, and supervision as a
  pure Rust dependency, without needing Erlang or Elixir at all.
- **Interop across Rust, Erlang, Elixir, and Gleam in one binary.** Each
  language combination has a tested example that builds a single executable
  and verifies cross-language calls.

All acceptance tests named below run under `just acceptance`, which rejects a
`SKIP` or `PENDING` result. Compatibility claims are pinned to OTP 29.0.5
through `mise.toml`.

## Verified end-to-end scenarios

- **Phoenix LiveView, PubSub, and Presence over a TLS-distributed cluster.**
  Proof: `cluster::formation_three_tls_nodes_register_and_serve` boots three
  same-host DREAM nodes over mutual-TLS distribution with a shared EPMD and
  serves LiveView from each; `cluster::liveview_mounts_over_https`,
  `cluster::pubsub_broadcast_crosses_nodes`, and
  `cluster::presence_diff_crosses_nodes` assert the cross-node behavior. The
  LiveView WebSocket join, render, and event path is differential against the C
  BEAM in `liveview_wire::liveview_socket_join_render_and_event_diff`. The
  `beam-compat-matrix.md` cluster summary row records this as the cluster-level
  evidence. The runnable reference is the clustered Phoenix application at
  [`acceptance/phoenix_app/`](../../acceptance/phoenix_app); see its
  [README](../../acceptance/phoenix_app/README.md). That reference is backed by
  native Rust services in [`examples/tokenboard`](../../examples/tokenboard)
  and includes [`dreamvm-liveview`](../../crates/dreamvm-liveview), the Rust
  LiveView capability: a Phoenix LiveView view whose application code is 100%
  Rust (mount, render+diff, `handle_event`, and server push), proven by
  `tokenboard_rust_liveview::rust_counter_liveview_mounts_diffs_and_server_pushes`;
  the design and verified wire contract are in
  [`docs/design/rust-liveview.md`](../design/rust-liveview.md) (deeper reading).

- **Phoenix HTTP and HTTPS endpoints (JSON, Channels, Telemetry, HTTP/2).**
  Proof: `phoenix_features::phoenix_runtime_features_match_c_beam` and
  `phoenix_work_endpoint_matches_c_beam` exercise JSON encode/decode,
  telemetry, tasks, calendar, and ETS-backed work against the C BEAM;
  `http2::http2_alpn_negotiate_and_get` covers TLS ALPN and HTTP/2; and
  `channels::channel_join_and_ping_roundtrip` covers a Phoenix Channel join and
  event round trip. Matrix rows: `ssl` Phoenix path faithful, `gen_tcp` Bandit
  plain-HTTP faithful.

- **Distributed cluster: node loss, live native rollout, `global`, `mnesia`.**
  Proof: `cluster::crash_kill9_drops_dead_node_survivors_stay_up`,
  `cluster::rolling_reload_keeps_sessions`, and
  `partition_heal::partition_and_heal_delivers_nodedown_then_nodeup` cover
  crash, reload, and partition behavior. The three-node
  `tokenboard_rollout::node_loss_and_native_rollout_preserve_unrelated_work`
  kills one node, restarts it from a separately assembled native component, and
  verifies survivor state plus uninterrupted LiveView and Rust-service
  continuity. `global_converge::global_cluster_survives_dist_churn_and_converges_when_gap_closes`
  and the `mnesia_dist` test cover `global` and `mnesia` over distribution.

- **Boot an assembled Mix release.**
  Proof: `dream_mix_release_embedded_boot::mix_release_embedded_boots_on_dream`
  boots a real Elixir `mix release` on DREAM and compares boot output against
  the C BEAM. The same suite builds the target-PATH release shape and runs its
  unmodified generated `bin/<app> start|daemon` script through DREAM's `erl`
  and `run_erl` compatibility entries.

- **Phoenix code-reload development loop.**
  Proof: the `phoenix_code_reload` test, run via
  `just acceptance-phoenix-reload`, edits an Elixir module and resource through
  the assembled executable's Mix and verifies the next HTTP request serves both
  changes, with no host BEAM tools on `PATH`.

- **Rust service supervised by an Elixir (Mix) supervisor.**
  Proof: `examples/supervised-counter`, checked by `just supervised-counter`.
  The ExUnit case "the generated DREAM binary runs the supervised Rust
  lifecycle" copies only the assembled executable to a clean directory,
  increments the counter, crashes its Rust process, observes a new pid with
  reset state, and calls the restarted service again.

- **Rust and Erlang in one executable (rebar3).**
  Proof: `examples/erlang-interop`, checked by `just erlang-interop`. An
  Erlang module starts a typed Rust counter and calls it through the
  `gen_server` protocol. The check runs source-free in a clean directory and
  asserts the exact `{40,42}` result, then recompiles twice.

- **Rust and Gleam in one executable.**
  Proof: `examples/gleam-interop`, checked by `just gleam-interop`. Gleam and
  Rust exchange ordinary tagged BEAM messages, verified source-free plus two
  development recompiles through the assembled executable's BEAM tools.

- **Rust and BEAM interop with an OTP oracle.**
  Proof: `examples/embedded-rules` test `rust_and_erlang_call_each_other` runs
  `env_clear` in a clean directory and asserts exact stdout; and
  `examples/interop-testing` tests `erlang_module_calls_the_real_rust_service`
  and `committed_beam_replays_otp_results` cover live source compilation and
  committed `.beam` fixtures replayed against OTP results.

- **Port a Rustler NIF to a DREAM-native implementation.**
  Proof: `examples/ported-nif`, checked by `just ported-nif`. One unchanged
  Elixir wrapper runs on stock BEAM with Rustler and on DREAM against a shared
  corpus.

- **BEAM-callable Rust: `#[bif]` functions, opaque resources, app config.**
  Proof: `examples/native-extension`, checked by `just native-extension`. It
  exercises `#[bif]` entry points, opaque resource types, and live OTP
  application configuration.

- **Rust-only process model (no BEAM engine).**
  Proof: `examples/native-counter`, `examples/native-supervision`,
  `examples/process-homes`, and `examples/tokio-host` name only
  `dreamvm-native` with the `native-processes` feature. `cargo xtask
  check-sdk-consumer` (part of `just gate`) verifies that dependency graph
  excludes the bytecode engine, BIFs, ETS, ports, distribution, and code
  loading. The runnable headline
  `cargo run --manifest-path examples/native-counter/Cargo.toml` prints
  `count: 50` (its asserted output is documented in the project README; the
  example binary itself is not runtime-asserted beyond compiling and the graph
  check).

- **Run committed BEAM bytecode.**
  Proof: `dreamvm run crates/dreamvm-test-fixtures/fixtures/factorial.beam
  factorial:fact/1 20` prints `2432902008176640000`, as shown in the project
  README.

- **OTP 29.0.5 differential parity.**
  Proof: the `dream_*_diff` suite in `crates/dreamvm-cli/tests/` compares DREAM
  against the pinned C BEAM, including `dream_inets_httpc_diff`,
  `dream_dets_advanced_diff`, `dream_common_test_suite_diff`,
  `dream_ct_event_handler_diff`, `dream_eunit_*`,
  and the SSH and SFTP differentials (`dream_ssh_*`, `dream_sftp_differential`).
  The per-module coverage snapshot and status lives in
  `beam-compat-matrix.md`.

## Run one yourself

The acceptance suite needs the pinned toolchains and the Phoenix fixture tree
first:

```console
mise install
just acceptance-fixtures
just acceptance
```

Run a single acceptance binary for a shorter loop:

```console
just acceptance-test cluster
```

The mixed-language examples each assemble an application-specific executable
and check it:

```console
just supervised-counter
just erlang-interop
just gleam-interop
just ported-nif
just native-extension
```

A Rust-only service, with no Erlang or Elixir at runtime:

```console
cargo run --manifest-path examples/native-counter/Cargo.toml
```

Run a compiled `.beam`:

```console
dreamvm run path/to/module.beam module:function/1 argument
```

## Scope

DREAM is pre-1.0 and built from source. This page lists what is verified
end-to-end today; it is not a blanket guarantee of every OTP option, and the
matrix rows marked `partial` identify the remaining boundaries. For the gaps,
the deferred surfaces, and the deliberate deviations, read
[Known limitations](known-limitations.md) and
[OTP parity gaps](otp-parity-gaps.md). A difference from the pinned OTP
behavior is a bug unless it is a documented additive extension.
