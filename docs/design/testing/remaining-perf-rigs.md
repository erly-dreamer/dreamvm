# Performance rigs: design

Status: Closed. Every rig below has landed. They were designed around the
v0.6 workload classes and 1.5x ratio from ADRs 0019 and 0020; ADR 0023
replaced that with a C BEAM parity goal, and the rigs still report DREAM/OTP
ratios against it.

The performance measurement infrastructure is mostly landed. The exact
C-BEAM-relative compute/memory harnesses
(`scripts/perf-throughput.sh`, `scripts/perf-process-density.py`) exist; the
contention-class criterion rigs
(`crates/dreamvm-ets/benches/ets_ops.rs`,
`crates/dreamvm/benches/sched_contention.rs`) and the Class-4 cold-start
rig (`crates/dreamvm/benches/cold_start.rs`) have shipped. The
remaining workload-class harness status from the v0.6 classes:

- **Class-3 distribution throughput**: LANDED.
  `scripts/perf-dist-throughput.sh` (the 2-node network rig) +
  `crates/dreamvm-cli/examples/dist_storm.rs` (the driver) +
  `crates/dreamvm-etf/benches/dist_codec.rs` (the in-process codec
  floor, 1.6). See "Status: LANDED" at the end of Section 1 for what it
  measures, the bounded-smoke numbers, and the two findings it
  surfaced.
- **Class-1 Phoenix LiveView under load**: LANDED. The cold-start half is
  `crates/dreamvm-acceptance/tests/perf.rs`'s `g3a_cold_start...`; the
  *under-load* half shipped as `scripts/perf-phoenix-liveview-load.sh`
  (per-class isolated) + `scripts/perf-app-latency.sh` (the ADR-0019
  weighted mixed basket) + `perf_app_latency_verdict.py`. The application-latency aggregate gate
  was first run 2026-06-30; see `docs/perf/status.md`
  (`## Application-latency aggregate gate`) + the dated provenance artifact.

This document specified how to build both under resource guards. Both the
Class-3 rig (Section 1) and the Class-1 Phoenix-under-load rig (Section 2) are
now LANDED. The rigs are
2-node / full-Phoenix heavy, and the dispatch-perf cliff makes heavy
runs dangerous (a sibling typer run just hit ~10GB / ~32min). The
resource-guard discipline (Section 4) is non-negotiable and is
specified before either rig so the impl cannot run away.

The shipped rigs are the pattern to copy. Every one of them: is a
MEASUREMENT rig not a pass/fail test, hard-codes NO numbers and asserts
NO pass/fail number (the rig reports; ADR 0023 owns the goal),
self-skips green when its prerequisites are absent, drives REAL pieces
(no mock VM), tears its processes down on drop, and documents in its
header how to read the numbers and which trigger/bar each case informs.
Both new rigs inherit that discipline verbatim.

---

## 1. Distribution-throughput rig (Class-3)

### 1.1 Bar + triggers

the v0.6 bar (ADR 0019), workload class 3 (distribution throughput):

> - Raw dist message throughput (small messages; large messages with
>   fragmentation; bursts).
> - `:erpc` round-trip latency.
> - Cluster formation time (N nodes joining cold).
> Bar: within 1.5x of C BEAM on each. Fragmentation correctness is a
> hard prerequisite (v0.6-IN backlog item).

**Bar threshold:** each measured quantity within 1.5x of C BEAM on the
pinned OTP (29.0.1). The compute-ratio honesty rule from
`perf-throughput.sh` applies: report the startup-subtracted steady-state
figure, not the cold raw wall-clock, as the bar verdict (raw is shown
too as the honest operator number but is NOT the bar).

**CONTINGENT triggers it unblocks** (the v0.6 bar, ADR 0019, "The
CONTINGENT items"):

- **JIT Tier 2** (DEFER per ADR 0017/0018). Tier 2 arms only if a
  workload class still misses 1.5x *and* a profile attributes the
  residual to interpreter dispatch. This rig is what supplies the
  Class-3 miss-or-not signal for that gate; without it the dist hot path
  has no measured residual to attribute.
- **Lock-free atom-table read path.** Cross-node REG_SEND decodes atoms
  on every inbound control message; if atom-intern throughput appears in
  the dist-storm profile under multi-scheduler load, the hazard-pointer
  rewrite trigger arms. This rig is the workload that would surface it.
- It feeds the per-release regression gate ("Regression discipline"):
  a Class-3 regression beyond 1.5x blocks the release.

### 1.2 Setup: two DREAM nodes (reuse the existing peer harness)

DREAM already has two real 2-node harness shapes; reuse them, do not
invent a third:

- **The OS-process cluster harness**
  (`crates/dreamvm-acceptance/tests/harness/mod.rs`): `EpmdGuard` (private
  epmd on an ephemeral port, killed on drop), `DaemonGuard` (a
  `dreamvm-cli daemon` child, killed on drop), `Cluster` owning the
  guards and dropping them in declaration order. `start_cluster()` brings
  up the dist-only 3-node TLS mesh (`NODE_NAMES = n1/n2/n3@127.0.0.1`,
  shared `COOKIE`). This is the production wire path end to end (EPMD
  register + dist handshake + TLS + the real `DistTransport`
  encode/decode + the `NodeSubstrate` seam). It is also the heaviest
  shape.
- **The in-process live-node harness**
  (`crates/dreamvm-node/tests/live_node.rs`,
  `crates/dreamvm-distribution/tests/live_node.rs`): `DreamNode::start` +
  `node.connect(peer).await` + `node.poll_all(&tx)` drive the handshake
  and the REG_SEND receive loop against a peer named by `TEST_ERL_SNAME`
  / `TEST_ERL_HOST` / `TEST_ERL_COOKIE`, self-skipping green when
  `TEST_ERL_SNAME` is unset.

**Decision: a standalone load script driving two release daemons, NOT a
criterion bench.** Rationale, consistent with how `perf-throughput.sh`
already split itself out of the `perf.rs` test binary:

- The bar is C-BEAM-RELATIVE. A criterion bench measures DREAM in
  isolation; the Class-3 bar needs DREAM-vs-C-BEAM side by side, which
  needs spawning `erl`/`mix` next to `dreamvm-cli`, the exact shape
  `perf.rs` says "does not fit cleanly inside one Rust test binary" and
  routed to `scripts/perf-throughput.sh`.
- Two daemons + EPMD + TLS is OS-process orchestration, not an
  in-process criterion closure. criterion's iteration model (warm up,
  many samples) fights a multi-second cluster-formation setup.

So: **`scripts/perf-dist-throughput.sh`** (sibling to
`perf-throughput.sh`), plus an OPTIONAL thin in-process criterion
companion (Section 1.6) for the encode/decode + NodeSubstrate-seam
micro-cost that does NOT need a second node.

The script's two-DREAM-node leg reuses the harness primitives by calling
the release `dreamvm-cli daemon` directly with the same config shape the
acceptance harness writes (private epmd via `--epmd-address`, node name,
cookie, dist TLS cert/key, `port_min`/`port_max` pinned). The
DREAM<->C-BEAM leg points the DREAM node at an `erl -sname` peer started
by the script via `otp_command("erl")` (the `mise exec` wrapper the
harness already uses).

### 1.3 Workload: a bounded message/RPC storm over dist

Three workloads, mirroring the three bar bullets, each driven by a small
committed `.beam` fixture (real fixtures are the spine; no constructed
DistMessage). The driver MFA is spawned on node A with the peer node
name passed as a runtime arg (per the erlc constant-folding lesson:
pass the peer node atom as a spawn arg so erlc emits a `call_ext`
dispatch site, not a folded literal).

1. **`dist_msg_small`**: raw small-message throughput. Node A sends
   `COUNT` small messages (a 3-tuple `{seq, From, payload}`, payload a
   short binary) to a registered echo proc on node B; B replies; A
   counts replies. Measure: messages/sec at steady state, and
   round-trip latency p50/p95/p99 for the matched replies. Exercises the
   `DistTransport` encode/decode hot path + REG_SEND routing
   (`router::route_message`) + the per-message atom decode.
2. **`dist_msg_large`**: large-message + fragmentation throughput.
   Same shape, payload a binary large enough to cross the dist
   fragmentation threshold (so the fragmentation path, the v0.6-IN
   hard prerequisite, is on the hot path). Fewer, bigger messages;
   measure bytes/sec and per-message latency.
3. **`dist_erpc_rtt`**: `:erpc` round-trip latency. Node A issues
   `erpc:call(B, Mod, Fun, Args)` `COUNT` times sequentially (latency,
   not throughput) and in a bounded concurrent batch (throughput).
   Exercises the `SupervisedErpcHost` over the `NodeSubstrate` seam,
   the exact resolve-not-hang path `erpc_spawn_reply_roundtrip.rs`
   proves the correctness of.
4. **`dist_cluster_form`** (script-level, not in-VM): cold
   cluster-formation time: spawn N daemons cold, time until all N are
   mutually reachable (the `probe::wait_reachable` shape already in the
   harness), bounded N (2, then 3).

### 1.4 What to measure

Per workload, startup-subtracted (the `perf-throughput.sh` floor-
subtraction methodology):

- **msgs/sec** (small) and **bytes/sec** (large) at steady state.
- **round-trip latency** p50/p95/p99, from in-VM `erlang:monotonic_time`
  timestamps carried in the message (so the figure is the dist
  round-trip, not the script's polling jitter).
- **erpc RTT** p50/p95/p99.
- **cluster-formation wall-clock** for N=2 and N=3.
- The **DREAM/C-BEAM ratio** for each, the bar verdict line.

The encode/decode + NodeSubstrate-seam cost is isolated by the in-process
companion (1.6), which times the codec without a socket so the network
RTT does not mask the per-message CPU cost.

### 1.5 Not-flaky + not-runaway

- **Bounded message count.** `COUNT` is a fixed, modest constant
  (start ~10k small / ~1k large), NOT "run for T seconds"; a count is
  reproducible and cannot run away. Mirrors `sched_contention.rs`'s
  fixed `SLOTS_PER_THREAD`.
- **Per-leg timeout.** Every await/poll has a deadline
  (`tokio::time::timeout` in-VM, a wall-clock deadline + per-attempt
  `connect_timeout` in the script, exactly as the acceptance harness
  does). On timeout the leg fails fast and reports, never hangs.
- **Teardown on drop.** Reuse `EpmdGuard` / `DaemonGuard` (Drop kills
  the child); the `erl` peer is killed by the script's `trap ... EXIT`.
  No leaked daemons or held EPMD port; the test-epmd-orphan-fix
  discipline (Drop must actually kill the child).
- **Self-skip green** when `dreamvm-cli` release binary, the pinned OTP
  (`mise` 29.0.1), or epmd are absent; print why, exit 0. Never fail a
  headless box.
- Run under the Section 4 guards (timeout + `MemoryMax`), MANDATORY.

### 1.6 In-process codec companion (criterion): LANDED

A thin criterion bench that times ONLY the encode + decode of a range of
distribution message shapes (small atom-tagged tuple, medium proplist /
map, large binary / list, and the dist-specific pid / ref / port identity
forms) through the real codec; NO socket, NO second node. This is the
per-message CPU floor beneath the network RTT, the dist analogue of
`cold_start.rs`'s `scheduler_init` floor. It is in-process, deterministic,
cheap, and safe to run in CI; it does NOT need the Section 4 OS-level
guards (no daemon spawn). It informs the same atom-table / dispatch
triggers by attributing the per-message cost.

**Landed** as `crates/dreamvm-etf/benches/dist_codec.rs`, run with
`cargo bench -p dreamvm-etf --bench dist_codec` (`-- --quick` for a fast
smoke). It lives in `dreamvm-etf`, not `dreamvm-distribution` as this doc
originally named: the real `term_to_binary` / `binary_to_term` codec (and
the `dream_to_etf` / `etf_to_dream` conversion beneath it) moved down to
`dreamvm-etf` (layer 5) so the layer-6 BIFs could reach it;
`dreamvm-distribution`'s `term_conv.rs` is now a thin delegating wrapper.
The bench measures the codec where it actually lives and avoids dragging
the TLS / tokio dist dep tree into a micro-bench. The 2-node network
script (Sections 1.2-1.5) is the gate for the Class-3 bar; this
companion isolates the codec share of that figure.

### 1.7 Status: LANDED

`scripts/perf-dist-throughput.sh` + the `dist_storm` driver
(`crates/dreamvm-cli/examples/dist_storm.rs`) ship the 2-node network
rig. What landed deviates from the 1.2-1.3 sketch in two principled,
documented ways, both forced by the levers DREAM actually exposes today
(not by convenience):

- **Roles (vs the 1.3 "echo proc on DREAM node B" picture).** Driving an
  arbitrary in-VM responder MFA into a *running* daemon needs either an
  OTP-release boot (a `rex`/echo gen_server up) or an erpc method on the
  `erly-rpc-tokio` `AsyncClient` (it exposes only the legacy rex
  `run_rpc` today; the DREAM daemon answers the *erpc spawn* path, the
  one `dreamvm-host-runtime`'s `erpc_spawn_reply_roundtrip` proves, not
  legacy rex). Both are out of scope for a measurement rig. So the rig
  measures DREAM's dist **client** against a real responder: the
  RESPONDER is a C-BEAM `erl` node (runs rex), the DREAM-DRIVER
  (`dist_storm`, DREAM's real dist client over `erly-erldist-tokio`)
  storms it, and a plain `erl` rpc loop is the C-BEAM-DRIVER baseline
  against the *same* responder. The ratio (C-BEAM-driver msgs/sec over
  DREAM-driver's) isolates DREAM's dist-client cost, the honest,
  achievable Class-3 client signal. The DREAM-as-responder gap is
  recorded as a FINDING leg (below), not faked.
- **Workload MFA.** `rpc:call(Peer, erlang, byte_size, [Bin])`, a core
  BIF identical on both VMs, so the reply (the payload size) is also the
  correctness oracle (a corrupted round-trip returns the wrong size). No
  `.beam` fixture is needed; the term is a binary the driver builds. The
  three modes (small / large / erpc) are the same round-trip differing
  in payload size + reporting emphasis.

The rig keeps the full discipline: in-process round-trip timing (node
boot outside the bracket, the perf-throughput.sh honesty), bounded
counts, per-call + global deadlines, kill-on-drop teardown (one EXIT
trap reaps the daemons + the `erl` peer + the private epmd),
self-skip-green on absent prereqs, NOT in `just preflight`.

**Resource guard.** `systemd-run --user` is preferred but unavailable on
the headless dev box (no user DBus session), so the rig falls back to
`ulimit -v` (VSZ) + `timeout`. A release DREAM daemon reserves ~2.6 GiB
*virtual* address space while resident is only ~17 MiB, and a C-BEAM
`erl` heap needs room on the large leg, so the VSZ-cap fallback uses a
SEPARATE, larger knob (`VSZ_CAP`, default 8 GiB) than the RSS-oriented
`MemoryMax`/`MEM_CAP` (default 4 GiB): 8 GiB clears both VSZ floors yet
still bounds a true runaway far below the ~10 GiB the typer disaster
hit. The systemd path caps RSS via `MEM_CAP` and is unaffected.

**Bounded-smoke result (2026-06-13, this box, ulimit fallback,
small=500 / large=30 / erpc=150):**

- `small`: DREAM-driver ~62k msgs/sec vs C-BEAM-driver ~71k; **C/D
  = 1.15x, WITHIN the 1.5x bar.** DREAM RTT p50=15us / p95=18us /
  p99=38us (C-BEAM p50=13us).
- `erpc`: DREAM RTT p50=21us / p95=27us / p99=143us.
- `formation`: 2 DREAM daemons cold to EPMD-registered +
  dist-listening: ~106 ms.

**Two findings the rig surfaced (the point of a measurement rig):**

1. **Outbound dist FRAGMENTATION breaks at the 64 KiB boundary.** The
   DREAM dist client (`dist_storm` over `erly-erldist-tokio`) sends
   cleanly at 32 KiB but the connection dies ("async driver task ended
   unexpectedly") at exactly 65536 bytes and up; the dist
   fragmentation threshold. The C-BEAM baseline sends the same 256 KiB
   payload fine. Fragmentation correctness is a v0.6-IN hard
   prerequisite (the v0.6 bar, ADR 0019, class 3); this is the bisected
   evidence. Routed to the backlog as a v0.6-IN dist defect.
2. **A bare daemon runs no `rex`.** A rex `rpc:call` to a `dreamvm-cli
   daemon` (no `--boot`) times out: the handshake + dist LISTENER work
   (the daemon logs "accepted inbound peer"), but no rex server replies.
   DREAM-as-responder throughput needs an OTP-release boot or an erpc
   method on the `erly-rpc-tokio` client. Recorded; not a regression
   (the daemon is lazy-load-only by design), it bounds what the
   responder leg can measure today.

Run it: `scripts/perf-dist-throughput.sh` (build + measure);
`SKIP_CBEAM=1` for DREAM-driver-only; `COUNT_SMALL=... VSZ_CAP=...
DEADLINE=...` to tune. Header documents every knob + how to read the
numbers.

---

## 2. Phoenix-under-load rig (Class-1): LANDED

> Status: LANDED as `scripts/perf-phoenix-liveview-load.sh` (per-class
> isolated DREAM-vs-CBEAM) + `scripts/perf-app-latency.sh` (the
> ADR-0019 weighted mixed basket) + `scripts/perf_app_latency_verdict.py`. The design
> below is the spec it was built to; what shipped follows it with the
> attribution stage extended to live-VM in-VM counters (no `perf` on the dev
> host). First gate run: 2026-06-30 (`docs/perf/status.md`).

### 2.1 Bar + triggers

the v0.6 bar (ADR 0019), workload class 1 (Phoenix LiveView under load):

> - Concurrent HTTP/WS sessions (target: matches C BEAM's session count
>   per node within 1.5x at saturation).
> - Cross-node Presence churn (target: matches OTP within 1.5x latency).
> - Cross-node PubSub broadcast throughput (target: matches OTP within
>   1.5x messages per second).
> - Rolling reload mid-traffic with no dropped sessions (correctness +
>   latency variance; target: matches OTP).

**Bar threshold:** within 1.5x of C BEAM on the pinned OTP for sessions,
Presence churn latency, and PubSub throughput; rolling-reload matches OTP
on correctness (no dropped sessions) + latency variance.

**CONTINGENT triggers it unblocks:**

- **HAMT large-map trigger** (the backlog's named blocker). Phoenix
  Presence is a CRDT-replicated map; at scale it is the large-map
  workload that exercises the map representation's large-N path. Driving
  Presence under concurrent join/leave churn is what triggers (or clears)
  the HAMT-large-map work. This rig is its gating measurement.
- **X-register file scale** (NaN-boxing / tagged-pointer rep). At
  saturation this rig holds thousands of concurrent LiveView sessions =
  thousands of processes; if it measures spawn / per-process memory
  footprint as the gating factor, the X-register rep trigger arms.
- **JIT Tier 2**: the headline application workload's residual is the
  primary Tier-2 evidence; a Class-1 miss with a dispatch-attributable
  profile is the strongest arming signal of all the classes.
- Feeds the per-release regression gate as the headline application bar.

### 2.2 Setup: drive the existing Phoenix acceptance app

Reuse, do not rebuild:

- The BEAM-side app is `acceptance/phoenix_app/` (LiveView `PageLive`
  with `increment` + `reload_sentinel` events, Phoenix.PubSub via pg
  cross-node, Phoenix.Presence CRDT). Provisioned by
  `just acceptance-fixtures`.
- The cluster comes up via
  `harness::start_cluster_with_acceptance_app()` (3 daemons, TLS mesh,
  `[boot] start_apps = ["dream_acceptance"]`, each daemon's
  `endpoint_port` populated).
- The WS/HTTP client is already in the harness:
  `tls_client.rs` has `ws_connect` / `open_tls`, a `WsClient` with
  `send_text` / `send_frame` / `read_frame(timeout)` (auto Ping/Pong),
  and `https_get`, enough to drive the LiveView phx_join + phx_event
  protocol directly. The existing cluster tests
  (`channels.rs`, `cluster.rs`) already drive this protocol; the load
  rig fans it out concurrently.
- The C-BEAM oracle is the SAME `acceptance/phoenix_app/` ebins run under
  `mix phx.server` on the mise-pinned OTP+Elixir, exactly the oracle
  `perf.rs`'s deferred-harness note specifies.

**Decision: a standalone load script
(`scripts/perf-phoenix-load.sh`), NOT a criterion bench**, for the same
reasons as Class-3 (C-BEAM-relative, OS-process orchestration, multi-
second cluster setup), and reinforced here because the workload is
HEAVY (thousands of WS sessions, cross-node CRDT churn) and MUST run
under hard OS-level resource caps (Section 4) that a criterion in-process
closure cannot impose on itself. The script drives both the DREAM cluster
and the `mix phx.server` oracle, aggregates, and prints the ratio line.

The Rust-side concurrent WS driver (open N sessions, drive M events
each, collect latencies) can live as a small `#![cfg(acceptance)]`
helper binary under `crates/dreamvm-acceptance` reusing `tls_client.rs`,
invoked by the script against either endpoint, so the WS protocol logic
is shared with the acceptance tests rather than reimplemented in shell.

### 2.3 Workload: concurrent connection / event load

Four sub-workloads matching the four bar bullets, all bounded:

1. **`sessions`**: ramp concurrent WS LiveView sessions from a small
   floor toward a bounded ceiling `N_MAX` (start modest, e.g. 200,
   NOT "until it falls over"; the ceiling is a hard cap, see guards).
   Each session does phx_join + a steady trickle of `increment` events.
   Measure: sustained session count at which p95 event-RTT stays under a
   threshold (the "session count per node at saturation" figure).
2. **`pubsub_throughput`**: a fixed `BROADCASTS` count of cross-node
   PubSub broadcasts (publish on node A, count deliveries on sessions
   connected to nodes B/C). Measure: messages/sec delivered cross-node.
3. **`presence_churn`**: a bounded count of Presence join/leave cycles
   across nodes; measure join->diff-observed latency p50/p95/p99. This is
   the HAMT-large-map-trigger workload.
4. **`rolling_reload`**: drive steady event traffic, fire the
   `reload_sentinel` rolling-reload path mid-traffic (the existing
   `rolling_reload_keeps_sessions` mechanism), assert zero dropped
   sessions + bounded latency-variance spike. Correctness-plus-latency,
   matches OTP.

### 2.4 What to measure

- **sessions:** max sustained concurrent sessions with p95 event-RTT
  under threshold; the DREAM/C-BEAM ratio.
- **pubsub:** cross-node broadcast messages/sec; ratio.
- **presence:** join->diff latency p50/p95/p99; ratio.
- **rolling reload:** dropped-session count (must be 0) + latency-
  variance during reload; matches-OTP verdict.
- Per-process memory footprint / RSS at saturation (feeds the
  X-register-scale trigger); reuse the `perf-process-density.py` sampling
  approach.

### 2.5 Not-flaky + not-runaway

- **Bounded session ceiling + broadcast/churn counts**: fixed
  constants, never open-ended. The ramp stops at `N_MAX` regardless of
  headroom; the bar question is "is DREAM within 1.5x at a fixed
  representative load," not "what is the absolute breaking point" (which
  is an unbounded, dangerous question on the dispatch-cliff box).
- **Per-session + global timeout**: every WS op uses
  `read_frame(timeout)`; the whole rig has a global wall-clock deadline
  after which it tears down and reports partial results.
- **Teardown on drop**: `start_cluster_with_acceptance_app` returns a
  `Cluster` whose `DaemonGuard`s + `EpmdGuard` kill on drop; the `mix`
  oracle is killed by the script's EXIT trap. The daemon SIGTERM
  boot-window + drain discipline applies (the daemon installs handlers
  pre-boot).
- **Self-skip green** when the release binary, acceptance ebins, or the
  mise OTP/Elixir toolchain are absent.
- Run under the Section 4 guards. For THIS rig the guards are not
  optional belt-and-braces; they are the only thing standing between a
  saturation run and a 10GB/32min box-killing runaway. `MemoryMax` is the
  hard backstop the bounded ceiling backs up.

---

## 3. Why standalone scripts (both) + where the in-process rigs fit

The landed criterion rigs (`cold_start`, `sched_contention`, `ets_ops`)
all answer a SELF-RELATIVE, in-process, single-node question and are safe
to run in CI. Both remaining rigs answer a C-BEAM-RELATIVE,
multi-process, OS-spawning question that does not fit criterion's model,
the same boundary `perf-throughput.sh` and `perf-process-density.py`
already sit on. So both new headline rigs are standalone scripts in
`scripts/`, run in the release-readiness walk, NOT in `just preflight`.

The only criterion piece is the in-process dist-codec companion (1.6,
LANDED as `crates/dreamvm-etf/benches/dist_codec.rs`): in-process,
deterministic, CI-safe, no second node, no OS guards needed; it isolates
the per-message encode/decode CPU floor the network script cannot.

---

## 4. Resource-guard discipline (MANDATORY for both)

The dispatch-perf cliff makes heavy runs dangerous: a sibling typer run
hit ~10GB RSS / ~32min. Neither rig may be runnable without these
guards. This section is the contract the impl chunk must satisfy.

### 4.1 Hard OS-level caps via `systemd-run` (the backstop)

Both scripts wrap each spawned VM (DREAM daemon, `erl`, `mix
phx.server`) in a transient systemd scope with HARD caps:

```sh
systemd-run --user --scope \
  -p MemoryMax=4G \
  -p MemorySwapMax=0 \
  -p RuntimeMaxSec=300 \
  -- <command>
```

- **`MemoryMax`**: the hard memory backstop. If a run breaches it the
  cgroup OOM-kills the scope, not the box. Pick a cap that fits the box
  with headroom for concurrent builds (a workspace build can already consume
  substantial memory). 4G per VM is a starting
  point; the impl tunes it against the box and documents the chosen value
  in the script header.
- **`MemorySwapMax=0`**: no swap; a memory runaway dies fast instead of
  thrashing the box into a 32-minute crawl.
- **`RuntimeMaxSec`**: a hard wall-clock kill for the WHOLE scope,
  independent of the application-level timeouts (defense in depth: if the
  in-script deadline logic itself wedges, systemd still reaps).

Fallback when `systemd-run --user` is unavailable: `ulimit -v` (address-
space cap) + a `timeout(1)` wrapper around each VM invocation. Document
the fallback in the script; `systemd-run` is preferred because it caps
RSS not just VSZ and reaps the whole process tree.

### 4.2 Application-level bounds (defense in depth)

Independent of the OS caps, baked into the rig logic:

- **Bounded counts, never open-ended duration.** Fixed message counts,
  fixed session ceiling, fixed churn counts (Sections 1.5, 2.5). A count
  cannot run away; "run for T seconds under increasing load" can.
- **Per-operation timeouts.** Every await/poll/connect has a deadline
  (`tokio::time::timeout`, `connect_timeout`, `read_frame(timeout)`),
  exactly as the acceptance harness already does throughout.
- **Global wall-clock deadline** per rig, after which it tears down and
  reports partial results rather than hanging.

### 4.3 Teardown + skip discipline (no orphans, no false failures)

- **Kill-on-drop guards.** Reuse `EpmdGuard` / `DaemonGuard` /
  `Cluster`; the `erl`/`mix` oracle dies on the script's `trap '...'
  EXIT`. The test-epmd-orphan-fix lesson: Drop must ACTUALLY kill the
  child (the daemon child PID, not a `-daemon` detached grandchild).
- **Self-skip green** on absent prerequisites (release binary, mise OTP/
  Elixir, epmd); print why, exit 0.
- **Not in `just preflight` / CI.** Both scripts run only in the release-
  readiness walk (like `perf-throughput.sh`), never in the default gate,
  so a heavy run is always an explicit, supervised invocation.

### 4.4 Concurrent-workload safety

`/tmp` is RAM-backed tmpfs on the development host, so loaded rigs must keep
their output and daemon working directories on the home filesystem. A
`MemoryMax`-capped rig can run alongside another workspace build without one
saturation process consuming the machine's remaining memory. The cap protects
other work as well as the rig itself.

---

## 5. Summary: the rigs

| Rig | Form | Reuses | Guards |
| --- | ---- | ------ | ------ |
| Dist throughput (Class-3): **LANDED** | `scripts/perf-dist-throughput.sh` + `dreamvm-cli` `dist_storm` example driver + `dreamvm-etf/benches/dist_codec.rs` criterion | acceptance EPMD/daemon shapes (private epmd, plaintext-dist daemon); `erly-erldist-tokio` + `erly-rpc-tokio` connect/RPC (the `cluster status` path); `mise` `erl` responder + baseline | `systemd-run MemoryMax`/`RuntimeMaxSec` preferred; `ulimit -v VSZ_CAP` + `timeout` fallback; bounded counts + timeouts + kill-on-drop EXIT trap |
| Phoenix under load (Class-1): **LANDED** | `scripts/perf-phoenix-liveview-load.sh` (per-class) + `scripts/perf-app-latency.sh` (mixed basket) + `perf_app_latency_verdict.py` + the `ws_load.rs` / `ws-load-client` driver | `start_cluster_with_acceptance_app`; `tls_client.rs` WS client; `phoenix_app/`; `mise` `erl` + acceptance ebins oracle | systemd-run `MemoryMax`/`RuntimeMaxSec` preferred; `ulimit -v VSZ_CAP` + `timeout` fallback + bounded counts + kill-on-drop |

Both: MEASUREMENT rigs (no asserted numbers; the goal lives in
ADR 0023), C-BEAM-relative ratio, startup-subtracted
compute-ratio verdict, self-skip green, real pieces (no mock VM),
release-readiness-walk only.

Triggers unblocked: Class-3 -> JIT Tier 2 evidence (dist arm), lock-free
atom-table read-path trigger, dist regression gate. Class-1 -> HAMT
large-map trigger (Presence churn), X-register-scale trigger (session
saturation footprint), JIT Tier 2 evidence (headline arm), application
regression gate.
