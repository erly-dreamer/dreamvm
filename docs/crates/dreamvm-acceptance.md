# dreamvm-acceptance

Status: ready (G1a; G1b assertions pending B1b)
Milestone: v0.5 (G1)
Layer: test-infra (excluded from the xtask layer map -- see below)

## What this crate is

The v0.5 headline acceptance harness. It drives the milestone's headline test:
a 3-node DREAM cluster, formed from three real `dreamvm-cli daemon` OS
processes, over TLS distribution, against a real `epmd`. It is the
whole-system tier of the test pyramid -- above the per-crate integration tests,
it asserts that the shipped binary, spawned three times and wired to a private
PKI + EPMD, forms a cluster and survives the crash of a member.

The reusable, side-effect-free building blocks live in the library
(`src/pki.rs`): the in-harness PKI (a CA, per-node dist certs, and a
client-facing HTTPS cert, all `rcgen`-generated into a throwaway temp dir). The
OS-process orchestration -- starting `epmd`, spawning three daemons, probing
the cluster, and asserting nodedown on `kill -9` -- lives in the integration
tests under `tests/`, gated behind `--cfg acceptance` so the default `cargo
test` never spawns processes or binds the EPMD port. `just acceptance` builds
the release `dreamvm-cli` and runs the gated test; CI runs it as a separate
nightly / on-dispatch stage, never the per-push gate.

## Why this is test-infra (ADR 0005 / layer-map exclusion)

The crate links no runtime crate into a shipped artifact. It drives the
`dreamvm-cli` *binary* as OS processes and speaks the wire over real sockets.
The one runtime dependency -- `dreamvm-distribution` + `dreamvm-atom-table`,
used to bring up a real DREAM TLS *initiator* for the dist-TLS handshake probe
-- is a `[dev-dependency]` only (test code, no link into a published binary).
So the crate sits outside the runtime layer graph exactly like
`dreamvm-test-harness` and `dreamvm-test-fixtures`, and is in the xtask
`excluded` set (`crates/xtask/src/main.rs`). ADR 0005's scope-doc requirement is
satisfied by this file; there is no layer assignment because the crate is not a
layer-graph node.

## No-mocking discipline (ADR 0008 spirit)

Every process, socket, certificate, and handshake here is real: real `epmd`,
three real daemon processes, real `rcgen` certs, a real DREAM TLS initiator for
the dist handshake probe. The OS-process suite has no "3 logical nodes" *mock*
(rejected in the plan as a mock-the-VM anti-pattern). The companion in-process
mesh oracle (`tests/tls_mesh.rs`) is NOT such a mock: it runs three real
`DreamNode`s -- the actual runtime crate -- over real loopback mutual-TLS
sockets against a real private EPMD, mocking nothing; it lives in-process only
because reading a node's pool (`nodes/0`) needs direct access the spawned
daemons do not yet expose over a control-plane RPC. The harness self-skips
green -- printing why -- when `epmd` or the mise OTP toolchain is unavailable,
matching the `dreamvm-distribution` dist tests.

## What G1a proves now

- **Cluster formation (over TLS dist).** Three daemons boot, each configured
  with `[dist]` mutual-TLS material (the banner shows `+tls`), bind a TLS-dist
  listener, and register with EPMD. The `formation` test asserts EPMD lists all
  three nodes (the `nodes/0`-visible set) and the three processes are alive.
- **Crash handling (C4 nodedown, end to end).** `kill -9` one daemon; the dead
  node drops out of EPMD and its dist port stops accepting TCP, while the
  surviving two stay alive, EPMD-registered, and accepting. The *internal*
  `{nodedown, Node}` signal delivery to a `monitor_nodes` subscriber is proven
  separately by `dreamvm-node`'s `nodedown_fanout` integration test; the daemon
  exposes no control-plane RPC to observe it from outside yet.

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

## G1b seams (pending B1b application boot)

LiveView mount over HTTPS, cross-node PubSub broadcast, cross-node Presence
diff, and rolling hot reload with no dropped session all require the Phoenix app
to BOOT (`application:start/2` -> endpoint supervisor), which is the in-flight
B1b chunk. The `g1b_*` tests are `#[ignore]`d with that reason, NOT faked. The
harness is pre-wired: the PKI already mints a client-facing HTTPS cert, and
`tests/harness/tls_client.rs::https_connect` is the ready TLS client (it returns
the connect error today, since the acceptance app's endpoint runs `server:
false`). Flipping a `g1b_*` test on, once B1b boots the app and the acceptance
app sets `server: true` with the `https:` cert block filled, is a small change.

## Layout

- `src/lib.rs` -- crate doc + `pub mod pki`.
- `src/pki.rs` -- `ClusterPki` (CA + per-node dist leaves + HTTPS leaf), with
  unit tests (generation, drop-cleanup, PEM shape).
- `tests/cluster.rs` -- the `#![cfg(acceptance)]` OS-process integration test:
  formation, crash, the now-passing TLS-handshake-into-daemon proof, the
  plaintext-prober sanity, and the four `#[ignore]`d G1b seams.
- `tests/tls_mesh.rs` -- the in-process dist-link MESH oracle (NOT cfg-gated;
  runs under the default `cargo test`, self-skips without epmd): three real
  `DreamNode`s over loopback mutual-TLS forming a full mesh, asserting `nodes/0`
  convergence, a cross-node broadcast, and dist-link `{nodedown, Node}`.
- `tests/harness/` -- orchestration support: `mod.rs` (private-EPMD guard on an
  ephemeral port, daemon spawn/teardown guards, the `Cluster`, `dream.toml`
  writer threading the seed list + `--epmd-address`, toolchain discovery +
  self-skip), `epmd_names.rs` (the `epmd -names -port` formation oracle),
  `probe.rs` (`cluster ping`), `tls_client.rs` (the DREAM TLS-initiator dist
  probe + the G1b HTTPS client).

## Open questions

- The four G1b assertions are blocked on B1b application boot; they are
  pre-wired and `#[ignore]`d, not a deferral-without-reason (ADR scope
  discipline). Reading a *spawned daemon's* `nodes/0` / `{nodedown}` from outside
  the process (rather than the in-process `tls_mesh` oracle) needs a daemon
  control-plane RPC surface, which does not exist yet.
