# DREAM plan

The rolling-resolution plan. Forward-looking. Detail decreases with
distance from *Now*.

See `loop.md` for how to update this file. Per ADR 0005, per-crate
detail lives in `docs/crates/<name>.md`; this doc names work units
and points at the canonical detail rather than duplicating it.

## Update protocol

- *Now* holds the in-progress chunk plus its DoD. One chunk at a
  time per loop.md's single-stream rule.
- *Last completed* is capped at one item and overwritten on each
  chunk completion. Git log is the canonical history.
- A chunk is the DoD-reaching unit (the cohesive buildout commit
  per loop.md), not the commit count.
- *Recent discoveries* gets distilled and emptied at each loop
  step.
- *Eventually* points at the roadmap; do not duplicate the
  roadmap here.

## Now

**v0.5 mid-execution -- parallel worktree chunks.** The milestone runs as
multiple worktree-isolated agents in parallel (implement -> opus fresh-eyes
review -> rebase onto LOCAL `main` -> ff-only merge). The live per-chunk
status is the harness task list and `git log --oneline` is the canonical
history; the single-stream Now/Last-completed model is superseded for v0.5
by that task list. This block is a periodic snapshot.

- **Merged (11):** S0, W0, A1, A2, A3, A4, A6, A7, C1, C2, B3. Plus ERLY-2
  on erly `main` (bignum disasm bytes).
- **In flight:** B1 (application boot), D1 (runtime code path), A5 (bignum
  loader), C3 (multi-peer pool); ERLY-1 (pg peer-broadcast) in fresh-eyes
  review.
- **Remaining:** B2 (config), C4 (nodedown + creation-word follow-up), C5
  (TLS dist), C6/C7 (host-runtime + pg host -- consume ERLY-1), D2/D3 (hot
  reload 2PC + canary), B3b (logger boot MFAs +
  metadata read-path), A8 (async-IO idle-poll/leak hardening), H1 (hygiene),
  G1/G2 (3-node acceptance + smoke personas), Z1-Z6 (CLI, CBOR crashdump,
  oracle pass, perf, readiness walks, tag). K1 (run-loop + reductions/trapping)
  landed.
- **Discovered mid-flight:** A7 (active socket->mailbox delivery -- hard
  blocker, landed), A8/B3b (tracked above). The C2 creation-word follow-up
  landed as C4b (EPMD-assigned creation adopted into the handshake identity);
  its local-pid encode-time node+creation wireup landed as **C4c** (resolve a
  local pid/port/ref to the registered node + creation at wire-encode time, the
  OTP `erts_this_node` model) -- the G1-blocking cross-node-`From` mis-route is
  resolved.

## v0.5 chunk list

The headline acceptance test: a 3-node DREAM cluster runs Phoenix
LiveView with PubSub + Presence cross-node, TLS, hot code reload, and
crash handling. Canonical milestone arc: `docs/design/02-roadmap.md`.
Per-chunk detail lives in the named scope docs (ADR 0005); this list
names the work and points at the doc, it does not inline scope detail.

Dependency-ordered; up to 4 worktree-isolated agents where deps allow,
sequential for chunks that cargo-build the workspace.

- **S0** -- scope docs + ADR 0010 + reconciliation. [merged]
- **W0** -- new-crate stubs + workspace deps (`tracing`,
  `tracing-subscriber`, `ciborium`, `toml`). [merged]
- **ERLY-1** -- pg cross-node peer-broadcast in `erly-pg-host-tokio`.
  [in review] erly is unblocked; landed via erly worktree + rebase-merge.
  Unblocks C6/C7.
- **ERLY-2** -- bignum disasm: surface inline `i`-tag bignums as
  `Operand::BigInteger`. [merged to erly main] Unblocks A5.

A-tier (substrate; load-bearing foundation):
- **A1** -- binary pattern matching (`BinaryMatchContext` term +
  `bs_match` command set). Hard blocker; gates the OTP boot path.
- **A2** -- binary construction (`bs_create_bin` + legacy `bs_init*`/
  `bs_put_*`); shares the term-level binary substrate with A1.
- **A3** -- float-opcode execution + FP exception model.
- **A4** -- idle-process timer wakeup (scheduler park/unpark +
  timer-fires->unpark hook); unblocks `receive..after`.
- **A5** -- `>64-bit` inline-literal loader (BigInt promotion);
  depends on ERLY-2.
- **A6** -- `controlling_process/2` real ownership transfer + inet
  read/write split + ResourceDropHook + async DNS.
- **A7** -- active-mode socket->mailbox delivery pump (DISCOVERED during
  A6; confirmed hard blocker for LiveView WebSocket). `{tcp/ssl,Socket,
  Data}` delivery to the owner mailbox + scheduler wakeup; also wires the
  currently-uncalled `PortTable::drain_port_messages` (ports don't deliver
  async messages either). Passive `recv` already covers the HTTP request
  leg; active:once delivery is the WebSocket/LiveView path. Depends on
  A6 + A4. Sequence before B1/G1.

B-tier (boot/config/logging; B1->B2, B3 parallel):
- **B1** -- `dreamvm-application` (needs A1 to run `proc_lib`). See
  `docs/crates/dreamvm-application.md`.
- **B1b** -- application-master-as-scheduler-process boot protocol. [landed]
  Resolved B1's deferral #1 (the single hard G1 blocker): `start_application/2`
  no longer runs the callback via synchronous `apply_fun` (which cannot park a
  blocking receive). It redirects the caller into the BEAM-side
  `dreamvm_app_master:boot/4` protocol -- the callback runs in a spawned master
  process, so a real OTP app's `start/2` (`proc_lib:start_link(Sup)` + blocking
  receive) parks/resumes normally. The master records `{ok, SupPid}` and the
  start-type exit policy is now live (master<->controller link ->
  `RunResult::NodeTerminated` on a `permanent`/`transient` master exit).
  Scope-doc flipped to `ready`. Substrate touch points (additive): interp
  redirect + `register_started/4`/`erlang:hibernate/0` intercepts; sched
  `RunResult::NodeTerminated` + `apply_app_master_exit_policy`; controller
  `master_exited`. See `docs/crates/dreamvm-application.md`.
- **B2** -- `dreamvm-config` (depends on B1's env table). See
  `docs/crates/dreamvm-config.md`.
- **B3** -- `dreamvm-logging` core. See
  `docs/crates/dreamvm-logging.md`.

C-tier (dist/cluster; C1->C2->C3 sequential; C4,C5 parallel):
- **C1** -- inbound acceptor + handshake-as-receiver
  (`dreamvm-distribution`). See `docs/crates/dreamvm-distribution.md`.
- **C2** -- EPMD `ALIVE2_REQ` registration + `DFlag::Published`.
- **C3** -- multi-peer pool + broadcast fan-out (`dreamvm-node`). See
  `docs/crates/dreamvm-node.md`.
- **C4** -- peer-disconnect fan-out (nodedown); crash-handling
  criterion.
- **C5** -- TLS distribution (`erly-erldist-tls-tokio`, mTLS).
- **C4b** -- adopt the EPMD-assigned creation into the node identity
  (the C2 creation-word follow-up). Dual-repo: erly's `bind` adopts the
  `ALIVE2_X_RESP` creation into the handshake identity +
  `DistListener`/`TlsDistListener::creation()` accessors; dreamvm adds
  `DistListenerHandle::creation()` + `DreamNode::node_creation()`. Lands the
  handshake-advertised / `local_creation` correctness. See
  `docs/crates/dreamvm-distribution.md` (v0.5 C4b) + `dreamvm-node.md`.
- **C4c** -- resolve a local pid/port/ref's node + creation from the registered
  node identity at wire-encode time (the C4b local-pid follow-up; was
  G1-blocking, now landed). OTP `erts_this_node` model: a `LocalNodeIdentity`
  (registered node atom + EPMD-assigned creation) rewrites any pid/port/ref whose
  node is the `nonode@nohost` boot sentinel before erly serialises an outbound
  frame; threaded from `DreamNode::local_identity()` (L9) into the
  `PeerConnection` send primitives (L8). `dreamvm-process` untouched (encode-time
  value rewrite, avoids the B1b seam). See `docs/crates/dreamvm-distribution.md`
  (v0.5 C4c) + `dreamvm-node.md`.
- **C6** -- `dreamvm-host-runtime` adapter; depends on ERLY-1 + C3.
  See `docs/crates/dreamvm-host-runtime.md`.
- **C7** -- pg host-side scope server + peer-broadcast wiring + local
  pg BIFs; depends on C6 + C4. See `docs/crates/dreamvm-bif-pg.md`.
- **ERLY-4** -- close the pg cross-node convergence loop. erly adds a Mode-A
  outbound-capture seam (`Node::enable_outbound_capture` /
  `drain_captured_outbound`, `CapturedSend`) + `PgHost::self_pid`;
  `dreamvm-host-runtime` drains it each cycle and surfaces `PgOutbound` over a
  new `PgOutboundEvents` channel; `dreamvm-node` re-emits each as a REG_SEND to
  the scope name on the peer in its drive paths (`flush_pg_outbound` in
  `connect` / `accept*` / `poll_all`). Closes the leg C7 left dropping silently
  (the host's self-initiated `discover`/`local_data`/`update` sends had no
  Mode-A transport). Two-live-DREAM-node convergence proven over the wire in
  `dreamvm-node/tests/pg_cross_node_convergence.rs` (both join-then-connect and
  connect-then-join). Unblocks G1 (Phoenix.PubSub + Presence cross-node).
- **C8/C9/#53** -- daemon cluster node-runner (one cohesive chunk; three siblings
  that all touch the daemon loop + node + dist, so bundled to avoid 3-way
  `daemon_cmd.rs` conflicts; built ON K1's drive loop). [landed]
  - **C9 (#49) cluster mesh.** `[cluster] seed_nodes` (B2 `VmConfig::cluster`);
    `DreamNode::dial_seeds` dials each unconnected seed (skipping self/live) +
    returns connected/failed; the daemon dials on boot + re-dials dropped seeds
    on a periodic timer in the drive loop (the libcluster static-seed + reconnect
    pattern; OTP `sync_nodes_optional`). Three seeded daemons now form a real
    dist mesh, not just three EPMD registrations.
  - **C8 (#45) off-tick TLS handshake.** `DreamNode::detach_acceptor` +
    `InboundAcceptor::accept` move the listener onto the caller's own task and run
    the full handshake (TLS included) to completion off the per-tick budget; the
    daemon spawns it and folds the peer back via `reattach_acceptor` /
    `register_inbound_peer`. Fixes the G1a finding that a multi-round-trip TLS
    handshake could not complete inside the prior 1ms-per-tick `accept_loop`
    budget (the peer saw a TLS EOF). The registered identity is cached on the
    node so send paths keep working while the listener is detached. The net-tick
    keeps firing on the loop's idle timer throughout, so an idle cluster stays
    connected.
  - **#53 EPMD knob.** `--epmd-address` / `[dist] epmd` (`VmConfig::dist.epmd`,
    validated `host:port`); threaded into `DreamNode::with_epmd`. The acceptance
    harness + the in-process mesh test now use a PRIVATE EPMD on an ephemeral
    port, ending the well-known-4369 contention flake (the per-crate dist tests
    already did this).
  - **Proof.** The acceptance `tls_dist_handshake_into_daemon` test is
    un-`#[ignore]`d and passing; a new in-process `tls_mesh` oracle stands up
    three real TLS `DreamNode`s and asserts `nodes/0` convergence over the wire +
    a cross-node broadcast + dist-link `{nodedown, Node}` -- the G1a
    formation/crash upgrade from registration-level to mesh-level. See
    `docs/crates/dreamvm-cli.md` / `dreamvm-node.md` / `dreamvm-distribution.md` /
    `dreamvm-acceptance.md`. GATES G1b (the 3-node TLS Phoenix cluster).

D-tier (code loading + reload):
- **D1** -- runtime code search path + on-disk lazy loading +
  precedence + acceptance-app provisioning recipe (ADR 0010).
  *Consume* erly's artifact parsers (`erly-config` for sys.config/
  vm.args, `erly-app-resource` for `.app`, `erly-boot-script` for
  `.boot`) rather than reimplement; migrate the existing hand-rolled
  `boot.rs` parser onto `erly-boot-script`. See
  `docs/crates/dreamvm-code-server.md`.
- **D2** -- cross-node hot reload 2PC (layer-9 coordinator); depends
  on C2 + C3. [landed] New L9 crate `dreamvm-code-server-cluster`: the
  sans-io `ClusterReload` 2PC state machine (prepare/commit/abort +
  bounded-prepare self-abort), the term codec for the gossip messages,
  and the `DreamNode::send_reg` directed-reply transport leg. The full
  live 3-node rolling-reload-no-dropped-session assertion is G1's. See
  `docs/crates/dreamvm-code-server-cluster.md`.
- **D3** -- canary routing + rollback + reverse-migration enforcement;
  LiveView-sessions-survive bar. [landed] Builds on D2's `dreamvm-code-server-
  cluster`. Canary = per-process pin onto the OLD generation (additive
  `Process::pinned_code_gen` field + the two-version registry retaining `old`
  across a commit -- an in-flight process is not force-migrated). Rollback = a
  reverse 2PC (`submit_rollback` -> `RollbackCommit` re-promotes `old` -> `curr`
  via the new `CodeServer::rollback_to_old`). Reverse-migration enforcement =
  fail loud (`ReverseMigrationFailed` + error vote) when a node has no prior
  generation. Also CLOSED D2's commit-time `NotPurged` partial-commit hole by
  threading the driver's `SlotStatus` into `on_message` so a forward prepare on a
  not-purgeable slot votes `{error, not_purged}` before staging. The live
  active-LiveView-session-across-rolling-reload assertion is G1's (needs 3 real OS
  processes + a WebSocket). B1b merge seam: the single additive process field.

K-tier:
- **K1** -- the unified single-scheduler node run-loop + reduction-accounting
  sub-project as one unit. [landed] Delivered as one design unit
  (`docs/design/03-concurrency-run-loop.md`):
  - **BIF trap-and-resume.** New L5 registry `dreamvm_resources::async_bif`: a
    blocking I/O BIF (`gen_tcp`/`ssl` accept/recv/send/connect) spawns a tokio
    driver task + arms a result channel + flags a trap instead of `block_on`-ing
    the single scheduler thread. The interp surfaces `InterpError::Trapped`
    (CallExt/CallExtOnly/Apply/ApplyLast sites); `run_one` parks the caller and
    `resume_completed_traps` writes the result into `X[0]` + unparks it (the
    A4/A7 substrate). The inet/ssl resource tables moved thread-local ->
    `OnceLock<Mutex<HashMap>>` so the worker-thread driver can register sockets;
    `trap_io` is shared from `dreamvm-bif-inet` to `dreamvm-bif-ssl`.
  - **Combined node drive loop.** `daemon_cmd::run_until_signal` is now the
    event-driven loop: interleaves a bounded batch of `scheduler.run_one()`
    (reductions; drains traps/sockets/timers each slot) with dist accept/poll,
    blocking on the next event when idle (no busy-spin) and yielding briefly
    when BEAM work or a trap is in flight. Localized to the daemon (no
    `node.rs` edits) -- the deep version of the C8/C9/#53 daemon-loop siblings.
  - **Reduction accounting (K3).** Per-BIF declared-cost charging at the interp
    dispatch sites (policy-scaled, `#[bif]`-macro formula) and ETS-scan-family
    charging proportional to table size (B5). JIT `fcalls` decrement left to
    Z4/perf (documented deferral -- the JIT crate already reserves the field and
    documents the per-shim-overhead reason for not decrementing).
  - **Proof (real fixtures, no mocks):** `dreamvm-sched/tests/async_bif_trap.rs`
    -- a blocking accept parks while a worker runs; recv parks until data; 100
    parked acceptors do not wedge the VM (the G1b-relevant proof).
  - Long-HO-BIF / `apply_fun` trampoline: the `apply_fun` re-entry already
    exists (A1c); the trap convention covers the blocking-yield case it could
    not. A standalone closure-recursion-depth cap was not needed on the
    acceptance path and is deferred with the JIT fcalls item.

G-tier (headline):
- **G1a** -- 3-OS-process acceptance harness + cluster-formation/crash-handling
  (`just acceptance`). [landed] New test-infra crate `dreamvm-acceptance`
  (excluded from the layer map; scope doc `docs/crates/dreamvm-acceptance.md`):
  in-harness `rcgen` PKI (CA + per-node dist certs + a client-facing HTTPS cert),
  a private `epmd` guard, three real `dreamvm-cli daemon` OS processes over
  TLS-dist, all torn down on drop (no leaks on success or panic). Assertions
  proven green: cluster formation (all three nodes EPMD-registered + processes
  alive, configured `+tls`) and crash handling (`kill -9` one -> it drops from
  EPMD + its dist port stops accepting; survivors stay registered + accepting --
  C4 nodedown end to end across real processes). Gated behind `--cfg acceptance`
  (a separate nightly/dispatch CI stage, never the per-push `cargo test`). **G1
  finding (now fixed by C8):** the Z1 daemon accept loop budgeted 1ms/tick for
  the *whole* inbound handshake, which a multi-round-trip TLS handshake could not
  complete (plaintext squeaked through); the C8/C9/#53 chunk drives each inbound
  handshake off the tick budget (`detach_acceptor`/`InboundAcceptor::accept`), so
  the 3-process DREAM-over-mTLS *handshake into the daemon* test is now
  un-`#[ignore]`d and passing, and a new in-process `tls_mesh` oracle proves the
  full dist-link mesh. See `docs/crates/dreamvm-acceptance.md`.
- **#56** -- unified node-wide Ref counter + `erlang:monotonic_time/0`
  (pull-forward-before-G1b correctness). [landed] Three independent Ref
  allocators (`make_ref/0`'s `AtomicU64`, `fresh_ref`'s `AtomicU32`, the timer
  crate's `AtomicU32`) each started at 1, so early in a node's life they minted
  byte-identical `nonode@nohost`/creation-0 refs across spaces -- silent
  corruption on the `gen_server` path (a `make_ref/0` call tag and a monitor ref
  flow through the same mailbox and are matched against each other in `receive`,
  so a colliding pair mis-routes a `{'DOWN', Ref, ...}` as a call reply).
  Resolved with a single node-wide `AtomicU64` in `dreamvm-term`
  (`next_ref_counter`/`ref_counter_words`, the common downward dependency of all
  three callers -- no layer-DAG edge added), feeding `make_ref/0`, monitor/
  `spawn_monitor`, and timer refs; the timer crate's own "unify at v0.5" note
  pulled forward and extended to cover the make_ref space. Collision regression
  in `dreamvm-bif-erlang/src/process.rs` interleaves all three and asserts
  global uniqueness. Also added `erlang:monotonic_time/0` (native time unit ==
  `monotonic_time(native)`; Elixir `System.monotonic_time/0` + `:telemetry`
  span timing -- a latent `undef` on the LiveView/telemetry path) and tightened
  the `unique_integer` `[positive]` doc (the guarantee holds only until the
  `u64` counter crosses `i64::MAX`, where `as i64` wraps; academic but the
  comment overstated it) + noted the unwired `multi_time_warp`/`time_offset`
  monitor path. See `docs/crates/dreamvm-term.md`, `dreamvm-bif-erlang.md`,
  `dreamvm-timer.md`.
- **G1b** -- Phoenix-boot assertions: LiveView mount over HTTPS, cross-node
  PubSub broadcast, cross-node Presence diff, rolling hot reload with no dropped
  session. **Blocked on B1b** (`application:start/2` -> endpoint supervisor
  boot). The harness is pre-wired (client-facing HTTPS cert minted, the
  `tls_client::https_connect` seam ready, daemons already spawned) and the four
  assertions are `#[ignore]`d with the B1b reason -- not faked. Flipping them on
  once B1b boots the app (and the acceptance app sets `server: true` + fills the
  `https:` cert block) is a small change.
- **G2** -- smoke-test personas before declaring ready.

Z/H-tier (cross-cutting + release):
- **H1** -- hygiene. [partly built: the disjoint scope landed]
  Landed in this pass (the part that does not collide with the in-flight B1b
  interp chunk):
  - **pg `join/3` / `leave/3` error reasons (BEAM-compat).** A non-pid/non-list
    PidOrPids -> `error:function_clause` (head-guard miss); a non-local pid (or
    non-pid list element) -> `error:{nolocal, Bad}`. The offending pid threads
    through the typed `HostRuntimeError::PidNotLocal { pid }` (the host-runtime
    task identifies it via node identity); the `.contains("local")` string-match
    smell is gone. The two Z3 `#[ignore]`d `host_bif_dispatch.rs` tripwires are
    now active passing guards; the `pg_oracle.toml` divergence notes are cleared.
  - **pg `leave/3` list semantics** delegate to erly `PgHost::leave_many` /
    `join_many` (OTP-atomic `not_joined` only when all pids weren't members).
  - **f16 round-to-nearest-even (BEAM-compat).** `dreamvm-term::binary_builder`
    now ports OTP's `f64->f32->f16` (`f32_to_f16`, erl_bits.c 426-492) bit-for-
    bit. The interp `interp_oracle.toml` `float16` `known_divergence` marker is
    removed -> normal passing match; tie-case unit tests added in `binary_builder`.
  - **inet/ssl `parse_active_value` alignment (A7).** A bad `{active, BadVal}`
    no longer silently drops (ssl) or raises badarg (inet): inet returns
    `{error, einval}`, ssl `{error, {options, {socket_options, Entry, einval}}}`
    (OTP wraps the inet einval). `socket_delivery.rs` OTP citations corrected
    (3963->3966, 4186->4190, macro-def 1554->1552).
  - **tracing-init test flake (Z2).** The scoped-subscriber bridge test and the
    global subscriber-init test share a crate-level test guard (handler.rs
    `serialize` pattern); verified green over 30 repeats.
  - **CLI dep cleanup + daemon doc (Z1).** Dropped unused `dreamvm-application`
    / `dreamvm-ets` direct deps (transitive via sched); documented the
    second-SIGTERM-during-drain hard-kill in `run_until_signal`.
  - **SASL report-shape audit:** no divergence found. error_logger level
    mappings (error/warning/notice), titles, and all cited OTP line numbers
    verified against OTP 28.3. DREAM renders generic `{report, _}` terms via its
    formatter rather than synthesizing OTP crash/supervisor/progress proplist
    shapes (no synthesis path exists at v0.5; documented additive-gap, not a
    divergence).
  - **Gates:** fmt/clippy(-Dwarnings)/build/check-layers green; `gen-all-oracles`
    all 15 OTP-backed oracles PASS against pinned OTP 28.3.

  **H1b (remains, post-B1b):** the interp-wide `InterpError::UnsupportedInstruction
  { name }` rename and the `bs_set_position` bounds fix were held OUT of this
  pass -- they touch `dreamvm-interp`'s instruction-dispatch/error enums, which
  collide with the in-flight B1b chunk. They land as a separate follow-up once
  B1b merges.
- **Z1** -- CLI growth (daemon/node-runner, `cluster`/`crashdump`
  subcommands, `dream.toml` loading, banner). [built] `dreamvm-cli daemon`
  resolves `VmConfig` via B2's precedence chain, inits logging, boots a
  `Scheduler` substrate, seeds `.app`/`sys.config` env at boot order (the
  pending B2 consumer -- flips B2 to ready; added `Scheduler::application_env_mut`),
  brings up `DreamNode` distribution (EPMD register, optional TLS via the C5
  `with_tls` seam built from `dream.toml [dist]` cert/key/CA), and runs the
  accept+poll loop until SIGTERM/SIGINT -> orderly shutdown. `--check` is the
  G1 health-check dry-run. Forward-compat OTP `erl`-style flags
  (`-name`/`-setcookie`/`-pa`/`-proto_dist`/`-boot`/...) route through B2's
  `from_vm_args`; `cluster ping`/`nodes` probe a peer (net_adm:ping shape).
  Deferred to G1 (honestly): executing `.boot` + `application:start` of the
  release app tree on the booted scheduler, and the full 3-node assertion. A
  `cluster` attach-to-live-daemon RPC needs a node-local control socket not
  yet exposed.
- **Z2** -- CBOR crashdump writer (`dreamvm-logging`) + reader. [built]
  Versioned/self-describing `CrashDump` serde model (OTP `erl_crash.dump`
  section set), `ciborium` writer, and `dream crashdump` CBOR->JSON reader.
  Ring-buffer section captured today; process/scheduler/ETS/module/dist sections
  modelled-optional pending introspection accessors on the owning crates. Z1
  absorbs the one-variant CLI seam (`crashdump_cmd`). See
  `docs/crates/dreamvm-logging.md` Z2 subsection.
- **Z3** -- differential oracle coverage pass (ADR 0008). [built; scoped to
  merged+stable surface]
  Added oracle coverage for the already-merged BEAM-observable surface:
  - **A1 (binary match):** `bin_match` `ws_header/1` (the carried entry: a WS
    frame header parsed as five sub-byte fields + binary tail) and `skip_first/1`
    (the `skip` bs_match command). NOTE: utf8/float SEGMENT MATCHING
    (`bs_get_utf8` / `bs_get_float2`) is NOT covered -- A1 deliberately did not
    model those standalone opcodes (dreamvm-ir bs_match command set is
    integer/binary/=:=/skip/get_tail). Adding them is A-tier feature work, not Z3.
  - **A2 (binary construct):** `bin_construct` `float16/1` (the carried f16
    RNE-fix entry -- arg-driven so the runtime f64->f16 path actually runs),
    `float16_little` / `float64_little` (LE float flag), `utf16_char` /
    `utf16_char_little` / `utf32_char` (the carried LE/utf entries).
  - **A3 (float opcodes):** `float_arith` `bignum_fconv_roundtrip/1` +
    `bignum_fconv_arith/1` (the carried bignum-fconv entry -- `(B + 0.0)` drives
    `fconv` on a >i64 bignum operand; avoids the unregistered float/1, trunc/1
    BIFs).
  - **B1 (application env):** new `dreamvm-application/tests/oracles/
    application_env_oracle.toml` + test (drives the real `ApplicationController`):
    get_env/2-3 (present / stored-undefined / absent / default), set_env
    round-trip, get_key-vs-get_env distinction.
  - **B3 (:logger level dispatch):** new `dreamvm-logging/tests/oracles/
    logger_oracle.toml` + test: severity ordering (vs `logger:compare_levels/2`)
    + the allow-gate set at notice/warning thresholds.
  - **C7 (pg host BIFs):** extended `pg_oracle.toml` + `gen-pg-oracle`
    spot-checks for the join/3 arg-validation reasons and demonitor/2.
  New xtask spot-checkers: `gen-application-oracle`, `gen-logger-oracle` (both
  wired into `gen-all-oracles`); `gen-pg-oracle` gained spot-checks 8-10.
  **Three genuine DREAM-vs-OTP divergences exposed (routed to H1, oracles encode
  OTP truth per ADR 0008, never DREAM's wrong output) -- ALL FIXED in H1:**
  - **pg join/3 non-pid arg:** was `error:badarg`; OTP 28.3 raises
    `error:function_clause` (join/3 head-guard miss, kernel-10.5 pg.erl). Pinned
    in `pg_oracle.toml`. **[H1: FIXED]** `host_bif_dispatch.rs`
    `join_non_pid_arg_reason_matches_otp_function_clause` is now an active guard.
  - **pg join/3 non-local pid:** was `error:badarg`; OTP raises
    `error:{nolocal, Pid}` (`ensure_local/1`). Pinned. **[H1: FIXED]**
    `..._matches_otp_nolocal` is now an active guard.
  - **f16 round-to-nearest-even:** `dreamvm-term::binary_builder::
    f64_to_f16_bits` TRUNCATED the mantissa instead of RNE, so `float16(3)`
    (a tie) yielded `<<60,1>>` where OTP yields `<<60,2>>`. **[H1: FIXED]** now
    ports OTP's `f32_to_f16`; the interp oracle `known_divergence` marker is
    removed -> normal passing match.
  - **(non-divergence) pg demonitor/2:** on the simple cancel-then-unknown path
    DREAM matches OTP (ok then false); the `flush/1`-tied return only differs
    with queued update messages, which the read-only single-node path has none
    of -- recorded so a future change cannot silently regress it. The
    flush-tied refinement stays a deferred open question.
  **Deliberate Z3 boundary (deferred to a post-C5/D3 mini-pass, NOT an
  omission):** the dist-acceptor-wire oracle and any cross-node hot-reload
  oracle are OUT of this Z3. C5 (TLS dist) and D3 (canary/rollback) are
  in flight on the same workspace; their wire/coordinator surface is not yet
  merged-and-stable, so oracle coverage for it would churn against their
  branches. A follow-on mini-pass picks them up once C5 + D3 land.
- **Z4** -- perf chunk (gates the tag, not function): `<=1.5x` C BEAM
  + cold start; iterate on misses only.
- **Z5** -- release-readiness walks (ADR 0005); flip statuses.
- **Z6** -- tag v0.5.0 (done directly, not via agent).

Dependency notes: A5 depends on ERLY-2; C6/C7 depend on ERLY-1; A7
depends on A6 + A4 (both landed) and is a hard blocker for G1.

## Scope decisions (v0.5)

- **JIT Tier 2 (type-specialized) -> v0.6.** The v0.5 headline is
  functional; acceptance-test-passes is the tag gate. Measure on Tier 1;
  revisit Tier 2 on a real miss.
- **ThroughputPolicy (second SchedulingPolicy) -> v0.6.** No CPU-bound
  forcing consumer; the LiveView workload is IO/latency-bound
  (LatencyPolicy territory). Removes scheduler rework from the path.
- **pg cross-node peer-broadcast built in erly (ERLY-1), consumed by
  DREAM.** The `erly-pg` codec already encodes the wire messages, so
  `erly-pg-host-tokio` is the natural home and DREAM is the documented
  triggering consumer. Fallback: DREAM builds the sync state machine on
  the codec if erly stalls.
- **Acceptance = representative committed LiveView fixture, DB-free, 3
  real OS processes.** Counter + PubSub + Presence; deps built (not
  committed) per ADR 0010; `just acceptance` spawns three `dreamvm-cli`
  processes. In-process "3 logical nodes" rejected (mock-the-VM
  anti-pattern).

Also mechanical/in-scope: OTP stays pinned at 28.3 (bump only if a
Phoenix dep forces it); cross-node reload is `code:load_file`-style
(`relup`/`appup`/`release` off the critical path).

## Deferrals (engineering reasons in scope docs)

Tier 2 JIT, ThroughputPolicy (decisions above). Plus not on the
acceptance critical path: `erlang:error/3` EEP-54; distribution
malformed-peer-reason validation (multi-tenant/v0.6);
send-to-registered-port delivery; remote-process stacktrace;
`binary_to_term [safe]` (multi-tenant/v0.6); Port serialization
(V4_PORT_EXT); `phash2` for funs/resources; `Signal::Down` producer;
`Vm::load_bytes` silent-replace; `io:format` `~p`/`~g` + group-leader
polish; E.1 REASON_CODE_MASK retro-audit. **Perf/scale -> v0.6:**
X-register file scale (NaN-boxing/tagged-pointer rep) and true
multi-scheduler execution (v0.4 is single-scheduler + `block_on`;
functional acceptance runs on single-scheduler + K1 trapping;
multi-core matters for the perf number, not the gate).

## Last completed

**A7 -- active-mode socket -> mailbox delivery (2026-05-29).** `setopts({active,
once|true|N})` now arms a tokio reader task (over A6's split read half) that
feeds a process-global `dreamvm_resources::socket_delivery` registry (L5, the
layer-correct home below the L6/L7 socket BIF crates and the L7 scheduler); the
scheduler's `run_one` drains it each slot, renders `{tcp/ssl, S, Data}` /
`{tcp/ssl_closed, S}` / `{tcp/ssl_error, S, R}` (+ `{*_passive, S}` for
active:N), delivers to the controlling process, and unparks it (A4 contract).
Also wired the previously-uncalled `PortTable::drain_port_messages` so ports
finally deliver `{Port, {data, _}}` etc. into mailboxes. `close/1` deregisters +
signals a shutdown `Notify` so close-while-reading does not deadlock on the
read-half lock. Step-5 owner-check / `tcp_sync_input` flush deferred (caller pid
not threaded through the `fn(&[Term])` BIF surface). Real-socket + real-TLS
producer tests in inet/ssl; cross-crate scheduler tests in
`dreamvm-sched/tests/async_io_delivery.rs`. Canonical detail: scope docs
`dreamvm-bif-inet` / `dreamvm-bif-ssl` / `dreamvm-port` / `dreamvm-sched` /
`dreamvm-resources`.

## Erly drift watch

`../erly` changes under us; build breaks on upstream API drift
(removed variants / new fields / changed sigs) are expected --
accommodate minimally on the dreamvm side, do not fix erly, route
genuine erly concerns to the erly workspace via the erly-side execution
model. Seen: `DistEvent::Unsupported` removal; `pending_signal_wakeups`
rename. NOTE: an agent is active in erly during v0.5; ERLY-1/ERLY-2 are
PAUSED awaiting user go-ahead.

## Erly-consumption review (v0.5 findings; gated on erly pause)

A v0.5 architecture pass found DREAM surface that the layered-toolbox
model says belongs in / should consume erly. All gated on the erly
pause (another agent is active there); promote to chunks when cleared.

- **Artifact parsers** (actionable; folded into D1): consume
  `erly-boot-script`/`erly-config`/`erly-app-resource` instead of the
  hand-rolled `dreamvm-code-server/src/boot.rs` parser.
- **io_lib / float formatting**: `erly-io-lib` (float/format/write)
  already does OTP number/float/`~p` formatting; consume it for the
  deferred `io:format ~p`/`~g` work and retire
  `dreamvm-term/src/float_fmt.rs` on contact.
- **phash2** (promote-to-erly): pure OTP-spec hash in
  `dreamvm-bif-erlang/src/phash2.rs`; toolbox-shaped and erly has no
  hashing crate. No churn without a forcing function; erly is its home.
- **binary bit-math** (promote-on-contact): the pure read/write-N-bits
  helper from A1, if it proves non-trivial and reused.
- **ASN.1 BER/TLV codec** (lower priority): pure format codec in
  `dreamvm-bif-asn1`; one consumer today, a new-crate ask.

## Worktree gotchas (recurring)

- **Always rebase onto LOCAL `main`, not `origin/main`.** The remote is
  never pushed; `origin/main` is stale by definition. Run `git rebase
  main` inside the worktree before the first commit. Rebasing onto a
  stale base caused cherry-pick conflicts and silently dropped commits
  during the post-v0.4 audit wave.
- **Verify commit count before deleting a worktree branch.** Before
  `git branch -d` on a merged worktree branch: (a) `git status` inside
  the worktree is clean -- no uncommitted files, no stash entries; (b)
  `git log main..BRANCH` shows 0 commits. A silent fast-forward failure
  or a dropped commit bit us twice in the audit pass.
- **cwd drift**: always verify `pwd` starts with the expected worktree
  path before any Edit/Write; git operations from the wrong cwd can
  corrupt unrelated worktrees.

## Recent discoveries

(empty)

## Open questions

- pg `data_publisher` (OTP-29) vs legacy `sync` (OTP 23-28) wire-form
  compat -- resolve in ERLY-1.
- Whether D2 needs `erly-node-tokio` `MailboxEvent::GenCall` (ERLY-3) --
  RESOLVED (D2): no. The 2PC control messages travel as plain REG_SEND
  casts (`DreamNode::broadcast` / `send_reg` -> `DistMessage::RegSend`)
  with explicit `prepared` reply messages, not synchronous
  `gen_server:call`s, so the existing REG_SEND inbound path suffices.
  ERLY-3 only becomes relevant if a future chunk wants the cluster-server
  reachable by synchronous call from BEAM (e.g. a blocking
  `code:load_file_cluster/1` BIF). See
  `docs/crates/dreamvm-code-server-cluster.md` open questions.
- OTP 28.3 -> 29 coordination with erly (DREAM bumps deliberately).
- Oracle generators as true regenerators vs spot-checkers -- deferred
  ADR-0008 decision; no forcing function this milestone.
