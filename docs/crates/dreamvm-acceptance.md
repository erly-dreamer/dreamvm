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
the dist handshake probe. There is no in-process "3 logical nodes" mock (that
was rejected in the plan as a mock-the-VM anti-pattern). The harness self-skips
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

## G1 finding: the daemon accept-loop budget blocks a TLS handshake

The `tls_dist_handshake_into_daemon` test (a real DREAM TLS initiator dialing
each daemon over mTLS) is `#[ignore]`d on a genuine finding, not a harness gap.
The Z1 daemon's accept loop budgets a 1ms window per 50ms tick for the *entire*
inbound handshake (`accept_loop(Some(1), Some(1ms))` in `daemon_cmd.rs`). A
plaintext dist handshake squeaks through that window on loopback, but a
multi-round-trip TLS handshake never completes inside 1ms, so the acceptor
cancels it mid-handshake and the initiator sees a TLS EOF. The fix is a daemon
change (drive each accepted handshake off the tick budget -- e.g. spawn it on
its own task via the `erly-node-tokio` `accept_handshake`/`complete` split), out
of scope for this chunk (`dreamvm-cli` is an in-flight crate G1 does not touch).
The authoritative DREAM-over-mTLS handshake proof today is C5's in-crate
`dreamvm-distribution::tls_dist::tls_mutual_auth_roundtrip` (DREAM-dials-DREAM,
full round-trip). The 3-process variant flips on once the daemon fix lands.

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
- `tests/cluster.rs` -- the `#![cfg(acceptance)]` integration test: formation,
  crash, the plaintext-prober sanity, the `#[ignore]`d TLS-handshake finding,
  and the four `#[ignore]`d G1b seams.
- `tests/harness/` -- orchestration support: `mod.rs` (EPMD guard, daemon
  spawn/teardown guards, the `Cluster`, `dream.toml` writer, toolchain
  discovery + self-skip), `epmd_names.rs` (the `epmd -names` formation oracle),
  `probe.rs` (`cluster ping`), `tls_client.rs` (the DREAM TLS-initiator dist
  probe + the G1b HTTPS client).

## Open questions

- The dist-TLS-handshake-into-daemon assertion and the four G1b assertions are
  blocked on, respectively, the daemon accept-loop fix and B1b. Both are
  pre-wired and `#[ignore]`d; neither is a deferral-without-reason (ADR scope
  discipline).
