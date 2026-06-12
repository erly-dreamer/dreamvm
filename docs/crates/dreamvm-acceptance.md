# dreamvm-acceptance

Status: ready (G1 -- GREEN end to end: cluster formation + crash + TLS-dist
handshake + dist-link mesh, AND the G1b Phoenix/LiveView/PubSub/Presence/
rolling-reload acceptance over HTTPS). The G1b assertions previously blocked on
the OTP/Elixir application-runtime substrate (file I/O, OTP C-BIF stubs,
Elixir/logger/Phoenix boot, HTTPS endpoint bind, the request-handling layer)
are all CLOSED: Phase 6.3 landed and `just acceptance` is green. The four G1b
tests run as active `#[test]` items under `--cfg acceptance` with NO `#[ignore]`
attribute -- they pass, they are not faked.
Milestone: v0.5 (G1)
Layer: test-infra (excluded from the xtask layer map -- see below)

## What this crate is

The v0.5 headline acceptance harness. It drives the milestone's headline test:
a 3-node DREAM cluster, formed from three real `dreamvm-cli daemon` OS
processes, over TLS distribution, against a real `epmd`. It is the
whole-system tier of the test pyramid -- above the per-crate integration tests,
it asserts that the shipped binary, spawned three times and wired to a private
PKI + EPMD, forms a cluster, survives the crash of a member, and serves a real
Phoenix/LiveView application over HTTPS with cross-node PubSub + Presence and a
rolling code reload that keeps live sessions.

## Scope

In:

- **OS-process cluster orchestration.** Spawn a private `epmd` on an ephemeral
  port, spawn three real `dreamvm-cli daemon` processes wired to a private PKI,
  form a TLS-dist mesh, and tear them all down on drop. The reusable building
  blocks (PKI, EPMD guard, daemon spawn/teardown, `dream.toml` / `sys.config`
  writers, toolchain discovery + self-skip) live in `tests/harness/`.
- **In-harness PKI** (`src/pki.rs`): a CA, per-node dist leaf certs, and a
  client-facing HTTPS leaf, all `rcgen`-generated into a throwaway temp dir.
  This is the only library surface; everything else is integration-test code.
- **G1a assertions** (`tests/cluster.rs`, `--cfg acceptance`): cluster
  formation (EPMD registration of all three nodes), crash handling (`kill -9`
  one node, the dead node drops out of EPMD + its dist port refuses, survivors
  stay up), the TLS-dist handshake into a spawned daemon (a real DREAM mTLS
  initiator), the plaintext-prober-is-pang sanity, and the Phase 6.2
  endpoint-listens check (each daemon's Phoenix endpoint binds its per-node
  HTTPS port and completes a TLS handshake). See *G1a / Phase 6.2 boundary*
  below.
- **G1b assertions** (`tests/cluster.rs`, `--cfg acceptance`): LiveView mount
  over HTTPS (rendered markup + a `phx_join` reply over the WebSocket),
  cross-node PubSub broadcast, cross-node Presence diff, and a rolling hot
  reload that keeps live sessions. Plus the single-daemon `GET /` bisection
  probes (dist and no-dist) that localise daemon-vs-in-process gaps.
- **Phoenix Channel raw-WS acceptance** (`tests/channels.rs`, `--cfg
  acceptance`): the bandit HTTP-1.1 -> WebSocket upgrade + `Phoenix.Channel`
  dispatch path, independent of LiveView.
- **Performance-bar measurement** (`tests/perf.rs`, `--cfg acceptance`):
  cold-start timing of the release daemon (see *Performance budget*).
- **In-process dist-link MESH oracle** (`tests/tls_mesh.rs`, NOT cfg-gated):
  three real `DreamNode`s over loopback mutual-TLS against a private EPMD,
  asserting `nodes/0` convergence, a cross-node broadcast, and dist-link
  `{nodedown, Node}`. This is the only assertion that reaches the live
  `nodes/0` connection set (the spawned daemons expose no control-plane RPC to
  read their pool from outside).
- **Dynamic-membership + remote-monitor + partition-heal scenarios**
  (`tests/dynamic_member.rs`, `tests/multi_peer_remote_monitor.rs`,
  `tests/partition_heal.rs`, NOT cfg-gated): in-process `DreamNode` meshes over
  real TLS-dist + private EPMD, asserting nodeup/nodedown delivery, pg-scope
  convergence, `monitor/2` remote DOWN delivery, and partition/heal.
- **Distributed-spawn `[link]` / `[monitor]` differential**
  (`tests/dist_spawn_link_monitor.rs`, NOT cfg-gated): a live `DreamNode` + a
  real erly initiator peer. The peer sends a real `DOP_SPAWN_REQUEST` with
  `[link]` (then `[monitor]`); DREAM drains it through its actual `poll_all` ->
  `DistInbox` inbound path and replies via the daemon sequence
  (`apply_dist_spawn_request` -> `send_spawn_reply`), then kills the child. The
  peer reads the reply flag bit and the reverse `DOP_EXIT` / `DOP_MONITOR_P_EXIT`
  off the wire. The erly peer is the differential oracle. This is the
  peer-initiates-into-DREAM direction; the DREAM-as-initiator direction and a
  true two-DREAM-daemon pair stay deferred (see `backlog.md`).

## Out of scope

- **A daemon control-plane RPC surface** -- *Deferred (engineering reason).*
  Reading a *spawned daemon's* `nodes/0` / `{nodedown, Node}` from outside the
  process needs a control-plane RPC the daemon does not yet expose. Until it
  exists, the OS-process suite asserts at the EPMD-registration + dist-port
  level, and the in-process `tls_mesh` oracle (a real `DreamNode`, not a mock)
  carries the `nodes/0`-mesh-level assertion. The RPC surface is a separate
  chunk; building it here would be scope creep.
- **The throughput half of the performance bar** -- *Deferred (engineering
  reason).* The cold-start bar lives here; the throughput-vs-C-BEAM bar needs a
  separate spawn / measurement / aggregation shape (a C BEAM oracle running the
  same `.beam` artefacts) that does not fit one Rust test binary. Tracked for a
  companion harness.
- **Mocked / "3 logical nodes" simulations** -- *Out of domain.* This crate is
  the no-mocking whole-system tier; a logical-node mock is the mock-the-VM
  anti-pattern (ADR 0008 spirit). Every process, socket, certificate, and
  handshake here is real.
- **Unit-level coverage of the runtime crates it exercises** -- *Out of
  domain.* Those live in each runtime crate's own integration tests; this crate
  asserts the system, not the units.

## Definition of done

v0.5 (G1), all shipped:

- Three real daemons form a TLS-dist cluster against a private EPMD; the
  `formation` test asserts EPMD registration of all three names.
- `kill -9` one daemon; the dead node drops out of EPMD + its dist port
  refuses TCP while survivors stay up (C4 nodedown end to end across OS
  processes).
- A real DREAM mTLS initiator completes the full `port_please -> TLS -> dist`
  handshake into each running daemon (C8 off-tick-handshake fix).
- The in-process `tls_mesh` oracle proves `nodes/0` convergence + dist-link
  `{nodedown, Node}` at the net_kernel level.
- Each daemon's Phoenix endpoint binds its per-node HTTPS port and completes a
  TLS handshake (Phase 6.2).
- The four G1b assertions pass over HTTPS against the 3-daemon cluster:
  LiveView mount, cross-node PubSub, cross-node Presence diff, rolling reload
  with no dropped session (Phase 6.3).
- Cold-start timing is measured and printed; the strict bar gate is opt-in
  (`--cfg acceptance_strict_perf`).

## Performance budget

- **Cold start.** `g3a_cold_start_under_threshold` (`tests/perf.rs`) times from
  `Command::spawn` of a release-build `dreamvm-cli daemon` (the dist-less
  single-daemon variant, the simplest representative boot shape) to the first
  successful TCP connect on the Phoenix endpoint port. Under the default
  `--cfg acceptance` it PRINTS the number and asserts only a soft deadline so a
  dip below the bar does not break `just acceptance`; the hard v0.5 bar
  (`BAR_MS`) is asserted only under `--cfg acceptance_strict_perf` (opt-in, so
  host-load noise does not flake the default acceptance run). Methodology per
  `docs/stewardship/performance-bar.md`.
- **Throughput.** Deferred to a companion harness (see *Out of scope*).

## Test strategy

No mocking, real everything (ADR 0008 spirit): real `epmd`, three real daemon
processes, real `rcgen` certs, a real DREAM TLS initiator, a real provisioned
OTP 29.0.1 + Elixir 1.20.0-rc.6 + Phoenix 1.8.7 tree on the daemon code path.
This crate is the system tier; it does not use `.beam` fixtures directly (the
daemons lazy-load the real provisioned ebins). Two gating regimes:

- **`--cfg acceptance` (gated)** -- `tests/cluster.rs`, `tests/channels.rs`,
  `tests/perf.rs`. These spawn release daemon OS processes and need the release
  binary + provisioned ebins; they compile to zero tests without the cfg. Run
  via `just acceptance` (builds the release `dreamvm-cli`, sets
  `RUSTFLAGS=--cfg acceptance`); CI runs them as a separate nightly /
  on-dispatch stage, never the per-push gate.
- **Default `cargo test` (NOT cfg-gated)** -- `tests/tls_mesh.rs`,
  `tests/dynamic_member.rs`, `tests/multi_peer_remote_monitor.rs`,
  `tests/partition_heal.rs`, `tests/dist_spawn_link_monitor.rs`. These run under
  the default workspace test sweep.
  They do NOT spawn the release binary, but they DO start a private `epmd` on an
  ephemeral port and bring up in-process `DreamNode`s over real TLS-dist
  sockets. They self-skip green (printing why) when `epmd` or the mise OTP
  toolchain is unavailable, matching the `dreamvm-distribution` dist tests. So
  the default run binds an ephemeral EPMD port and exercises real dist sockets
  in-process -- it does not spawn the daemon binary, but it is not socket-free.

The harness self-skips green when prerequisites (the release binary, the
provisioned acceptance ebins, `epmd`, the mise OTP toolchain) are absent, so an
environment without the BEAM toolchain reports SKIP rather than failing.

## Runtime stance

Test-infra. The library half (`src/pki.rs`) is sync and side-effect-free except
for temp-dir generation. The integration tests use a multi-thread tokio runtime
(`[dev-dependencies] tokio`) to drive the HTTPS / WebSocket clients and the
in-process `DreamNode` mesh oracles. This crate links no runtime crate into a
shipped artifact; all runtime crates are `[dev-dependencies]` only (see *Why
this is test-infra*).

## Why this is test-infra (ADR 0005 / layer-map exclusion)

The crate links no runtime crate into a shipped artifact. It drives the
`dreamvm-cli` *binary* as OS processes and speaks the wire over real sockets;
its in-process oracles consume runtime crates strictly as test-only
`[dev-dependencies]`. So the crate sits outside the runtime layer graph exactly
like `dreamvm-test-harness` and `dreamvm-test-fixtures`, and is in the xtask
`excluded` set (`crates/xtask/src/main.rs`). ADR 0005's scope-doc requirement is
satisfied by this file; there is no layer assignment because the crate is not a
layer-graph node.

The runtime crates consumed as `[dev-dependencies]` are broader than the
original dist-TLS probe pair, because the in-process mesh / dynamic-member /
remote-monitor / partition-heal oracles build and drive real `DreamNode`s:

- `dreamvm-distribution` + `dreamvm-atom-table` -- the dist-TLS *initiator*
  probe (a real DREAM mTLS initiator dialing a spawned daemon).
- `dreamvm-node` -- the in-process `DreamNode` mesh oracle and the
  dynamic-member / remote-monitor / partition-heal scenarios.
- `dreamvm-host-runtime`, `dreamvm-rust-process`, `dreamvm-process`,
  `dreamvm-bif-erlang`, `dreamvm-resources`, `dreamvm-term`, `dreamvm-error` --
  the substrate the in-process `DreamNode` scenarios drive directly (pg-scope
  convergence, `monitor/2` round-trips, nodeup/nodedown delivery).
- `rustls` / `tokio-rustls` / `rustls-pemfile` -- the HTTPS + WebSocket client
  drivers (same `ring` provider the dist TLS path links, so harness and VM
  agree on crypto backends).
- `erly-symbols` / `erly-etf` -- canonical identity + ETF term shapes.

All are test-only; none link into a published binary, so the crate stays
test-infra and exempt from the layer map.

## No-mocking discipline (ADR 0008 spirit)

Every process, socket, certificate, and handshake here is real: real `epmd`,
three real daemon processes, real `rcgen` certs, a real DREAM TLS initiator for
the dist handshake probe, a real provisioned Phoenix tree. The OS-process suite
has no "3 logical nodes" *mock* (rejected in the plan as a mock-the-VM
anti-pattern). The companion in-process mesh oracle (`tests/tls_mesh.rs`) is
NOT such a mock: it runs three real `DreamNode`s -- the actual runtime crate --
over real loopback mutual-TLS sockets against a real private EPMD, mocking
nothing; it lives in-process only because reading a node's pool (`nodes/0`)
needs direct access the spawned daemons do not yet expose over a control-plane
RPC.

## What G1a proves

- **Cluster formation (over TLS dist).** Three daemons boot, each configured
  with `[dist]` mutual-TLS material (the banner shows `+tls`), bind a TLS-dist
  listener, and register with EPMD. The `formation` test asserts EPMD lists all
  three nodes -- the EPMD *registration* set (a node registered a name + port
  with `epmd`), read via the `epmd -names` oracle. This is distinct from the
  live dist-connection set: `erl_epmd:names/0` reports who registered with EPMD,
  while `erlang:nodes()` / `net_kernel:monitor_nodes` reports who has an
  established dist connection. A node can be EPMD-registered without being
  connected. The `nodes/0`-mesh-level assertion is carried separately by the
  in-process `tls_mesh` oracle (below).
- **Crash handling (C4 nodedown, end to end).** `kill -9` one daemon; the dead
  node drops out of EPMD and its dist port stops accepting TCP, while the
  surviving two stay alive, EPMD-registered, and accepting. The *internal*
  `{nodedown, Node}` signal delivery to a `monitor_nodes` subscriber is proven
  separately by `dreamvm-node`'s `nodedown_fanout` integration test; the daemon
  exposes no control-plane RPC to observe it from outside yet.

## G1a / Phase 6.2 boundary (endpoint-listens)

`g1a_endpoint_listens_on_each_node` is named "G1a" but its load-bearing
assertion is Phase 6.2 functionality: each daemon's Phoenix endpoint binds its
per-node HTTPS port and completes a TLS handshake. The cluster-formation +
crash assertions are the original G1a milestone scope; the HTTPS endpoint bind
+ TLS handshake is the Phase 6.2 crypto-BIF gap closure (`crypto:supports/{0,1}`
+ `ssl:sockname/1`) exercised *within* the acceptance suite. They share the
`g1a_*` prefix because they run against the same spawned cluster, but the reader
should treat endpoint-listens as Phase-6.2 functionality verified here, not part
of the original formation+crash G1a definition. (The test name is kept rather
than renamed -- it asserts against the G1a cluster shape, and a rename would
churn the harness for no behavioural gain.)

## TLS dist handshake into the daemon (C8 fix -- now passing)

The `tls_dist_handshake_into_daemon` test (a real DREAM TLS initiator dialing
each daemon over mTLS) is un-`#[ignore]`d after the C8 daemon fix. The earlier
Z1 daemon budgeted a 1ms window per 50ms tick for the *entire* inbound handshake
(`accept_loop(Some(1), Some(1ms))`), so a multi-round-trip TLS handshake never
completed inside it and the initiator saw a TLS EOF. The daemon now drives each
inbound handshake OFF the tick budget on its own task
(`DreamNode::detach_acceptor` + `InboundAcceptor::accept`, the
single-scheduler-friendly take on `erly-node-tokio`'s
`accept_handshake`/`complete` split), so the handshake runs to completion. This
3-process variant now proves it end to end into the spawned daemon,
complementing C5's in-crate `tls_mutual_auth_roundtrip`.

## Cluster mesh + private EPMD (C8/C9/#53)

The daemons now form a real dist mesh, not just three EPMD registrations: each
per-node `dream.toml` carries `[cluster] seed_nodes = [the other two]`, so on
boot each daemon dials its peers (`DreamNode::dial_seeds`) and reconnects to any
dropped seed on a timer. The daemon stdout shows `connected to seed nX` /
`accepted inbound peer nX` as the mesh forms.

The full dist-link MESH assertion (each node's `nodes/0` listing the other two
over the wire + `{nodedown, Node}` at the net_kernel level) is proven by the
in-process `tests/tls_mesh.rs` oracle: three real `DreamNode`s over loopback
mutual-TLS against a private EPMD. It lives in-process because the spawned
daemons expose no control-plane RPC to read their pool from outside yet; it can
read a `DreamNode`'s pool directly. This upgrades G1a's formation+crash
assertions from registration-level to mesh-level.

Every daemon is pointed at a PRIVATE EPMD on an ephemeral port via
`--epmd-address` (#53), so this suite no longer seizes the well-known 4369 and
no longer contends with sibling dist tests or a developer's system epmd. The
`epmd -names` formation oracle targets the same private port.

## G1b -- live-endpoint assertions (CLOSED, GREEN)

LiveView mount over HTTPS, cross-node PubSub broadcast, cross-node Presence
diff, and rolling hot reload with no dropped session all pass against the
3-daemon cluster. They run as active `#[test]` items under `--cfg acceptance`
(no `#[ignore]` attribute); they are gated only by the `acceptance` cfg and
self-skip green when the release binary / provisioned ebins / `epmd` are
unavailable.

The path to green ran through a multi-phase substrate program, all closed:

1. **File I/O** (`file:*` / `prim_file:*` via the erly-file-host seam) -- so
   `application:load/1`'s `file:consult` of the `.app` resolves and
   `ensure_all_started/1` can compute dependency start order.
2. **OTP C-BIF gap-fill** -- functions OTP implements in C (across
   lists/maps/binary/erlang/ets/unicode/...) now have native `#[bif]` impls, so
   the boot does not hit `undef` bodies.
3. **Elixir + Phoenix runtime** -- `:elixir`, `:logger`, and the Phoenix/bandit
   HTTP+TLS listener stack boot to `{ok, [...]}` (proven in the regular
   preflight by `crates/dreamvm/tests/phase5_phoenix_boot.rs`).
4. **HTTPS endpoint bind + TLS handshake** (Phase 6.2: `crypto:supports/{0,1}`
   + `ssl:sockname/1`; the `ssl:listen/2` nested-`block_on` +
   `tls_listener_accept` deadlock fixed).
5. **The request-handling layer** (Phase 6.3): HTTP routing, the Plug pipeline,
   the WebSocket upgrade to `/live`, the LiveView channel mount, and pg-backed
   PubSub delivery for the cross-node assertions.

The full close-out record lives in the bottom-of-file note in
`tests/cluster.rs`. The harness HTTPS seam (`tls_client::https_connect`) and the
provisioning recipe (`just acceptance-fixtures`) carried through to green.

## Layout

- `src/lib.rs` -- crate doc + `pub mod pki`.
- `src/pki.rs` -- `ClusterPki` (CA + per-node dist leaves + HTTPS leaf), with
  unit tests (generation, drop-cleanup, PEM shape).
- `tests/cluster.rs` -- the `#![cfg(acceptance)]` OS-process integration test:
  formation, crash, the TLS-handshake-into-daemon proof, the plaintext-prober
  sanity, the Phase 6.2 endpoint-listens check, and the four now-passing G1b
  seams (LiveView/PubSub/Presence/rolling-reload) plus the single-daemon `GET /`
  bisection probes.
- `tests/channels.rs` -- the `#![cfg(acceptance)]` Phoenix Channel raw-WS test.
- `tests/perf.rs` -- the `#![cfg(acceptance)]` cold-start measurement.
- `tests/tls_mesh.rs` -- the in-process dist-link MESH oracle (NOT cfg-gated;
  runs under the default `cargo test`, self-skips without epmd): three real
  `DreamNode`s over loopback mutual-TLS forming a full mesh, asserting `nodes/0`
  convergence, a cross-node broadcast, and dist-link `{nodedown, Node}`.
- `tests/dynamic_member.rs`, `tests/multi_peer_remote_monitor.rs`,
  `tests/partition_heal.rs` -- in-process `DreamNode` scenarios (NOT cfg-gated;
  self-skip without epmd): dynamic join/leave + pg convergence, remote-monitor
  DOWN delivery, partition/heal.
- `tests/dist_spawn_link_monitor.rs` -- distributed-spawn `[link]` / `[monitor]`
  differential (NOT cfg-gated; self-skips without epmd): a live `DreamNode` +
  a real erly initiator peer driving a real `DOP_SPAWN_REQUEST` over the wire,
  asserting the reply flag bit and the reverse `DOP_EXIT` / `DOP_MONITOR_P_EXIT`
  on child exit. The erly peer is the differential oracle.
- `tests/harness/` -- orchestration support: `mod.rs` (private-EPMD guard on an
  ephemeral port, daemon spawn/teardown guards, the `Cluster`, `dream.toml` +
  `sys.config` writers threading the seed list + `--epmd-address`, toolchain
  discovery + self-skip), `epmd_names.rs` (the `epmd -names -port` formation
  oracle), `probe.rs` (`cluster ping`), `tls_client.rs` (the DREAM TLS-initiator
  dist probe + the G1b HTTPS / WebSocket client).

## Open questions

- Reading a *spawned daemon's* `nodes/0` / `{nodedown}` from outside the
  process (rather than the in-process `tls_mesh` oracle) needs a daemon
  control-plane RPC surface, which does not exist yet. Until it lands, the
  OS-process suite asserts at the EPMD-registration + dist-port level and the
  in-process `tls_mesh` oracle carries the `nodes/0`-mesh-level assertion.
- The throughput half of the v0.5 performance bar (vs C BEAM on the Phoenix
  workload) lives in a companion harness, not here -- the C BEAM oracle needs a
  separate spawn / measurement / aggregation shape.
