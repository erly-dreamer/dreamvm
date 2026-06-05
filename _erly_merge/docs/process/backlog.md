# erly backlog

The durable queue: decided-but-not-yet-done work that is **not** the
current focus. The rolling plan -- *Now* plus the immediately-next item --
lives in `plan.md`; this doc holds everything queued behind it.

Division of labour:

- **Per-crate engineering detail** lives in each crate's
  `docs/crates/<name>.md` *Deferred* / *Out of scope* section. That is the
  source of truth and where an agent working the crate will find it in
  context. This doc carries a one-line **survey pointer** per such item so
  there is a single place to triage "what is queued," without duplicating
  the detail (and letting it drift).
- **Cross-cutting work** (no single scope-doc home) lives here in full.
- **Genuine open questions** (undecided, not yet committed work) stay in
  `plan.md` *Open questions*; this doc is decided-not-done only.

**Grooming rides `docs/process/periodic-audit.md`** (the backlog-hygiene
axis): close done, delete stale, promote ripe, and force the question on
anything parked N audits running with no movement and no trigger -- it is
either out-of-domain-permanent or it gets scheduled. Without that grooming
this doc becomes a graveyard.

## Cross-cutting work

- **Template-copy ADR-citation drift -- meta-discipline.** Three
  distinct workspace patterns this session show that when a NEW
  scope doc is copied from a SIBLING template, ADR citations get
  copied without per-instance validation. Evidence: (a) 7 phase-9.5
  BIF codec crates miscited ADR 0016 ("adapter-crate oracle
  carve-out") to defer their own ADR 0008 oracle obligations, despite
  ADR 0016's "What this does not say" section explicitly excluding
  BIF reply parsing; (b) 10 phase-9.5 client crates shipped ADR 0024
  `with_adapter` constructors without documenting them in scope
  docs; (c) 23 phase-9.5 client crates lacked rpc_timeout doc
  coverage. `check-scope-docs` catches error-table drift but not
  citation-misuse. Options: (1) brief sibling-copy buildouts to
  validate each ADR citation against the target ADR's scope
  section; (2) add an xtask check parsing `"per ADR XXXX"` patterns
  against ADR file content (would require ADR-side machine-readable
  metadata or a Naive grep heuristic). Currently a periodic-audit
  catches these; the meta-discipline could prevent them at write
  time. Worth a `docs/process/loop.md` discipline note + a memory
  entry for subagent briefs.

- **Phase-9.5 BIF-codec oracle implementation -- closed 2026-06
  (11 crates); erly-sys queued as follow-up.**
  All 11 queued oracles shipped 2026-06: the 8 BIF-codec sans-io
  crates (erly-persistent-term pilot, then supervisor, process-info,
  system-info, app-runtime, net-kernel, pg, global), plus the 2
  layer-6 inline-parsing cases (erly-cluster's ets parsers and
  erly-cluster-mutate's verb parsers; lifecycle-mutating fixture
  setup landed via probe helpers compiled at probe-time), plus
  erly-code (a BIF-codec sans-io crate whose deferral was honest
  but unqueued; surfaced by axis-4-b5 audit and dispatched in the
  same wave). Each chunk shipped xtask `gen-<crate>-oracle` +
  escript probe + committed TOML + `tests/oracle.rs`. Round-trip
  proptest gap for system-info, process-info, app-runtime, code
  closed in the same wave; app-runtime BadRpc-test gap also closed
  per fresh-eyes review.
  **Follow-up (axis-4-b10, 2026-06):** erly-sys was reframed from
  incorrect ADR 0016 cite to honest deferred-with-engineering-reason
  posture -- making 12 total BIF codecs that owned the obligation, of
  which 11 have committed oracles. erly-sys oracle is queued with
  engineering reason: setup-then-read fixture orchestration for
  write/mutating sys BIFs (log, statistics) is not yet supported by
  the xtask oracle framework. Trigger: xtask gains write-BIF fixture
  setup, or a consumer surfaces a wire-shape divergence. Oracle
  chunk shape: `cargo xtask gen-sys-oracle` + escript probe +
  committed `tests/fixtures/sys_oracle.toml` + `tests/oracle.rs`.

- **Scope-doc-vs-code coherence sweep (post-audit follow-up).** The
  2026-06-03 audit round surfaced scope-doc-vs-code drift in eight
  crates as incidental finds (eprof-blocking's Pids variant + behaviour
  guarantee + FileRead shape, erldist-tls-tokio's dropped
  `TlsHandshake(rustls::Error)` variant still in the scope-doc error
  table, mnesia's dcd_log header shape + temp-file extensions,
  process-info's missing `DictionaryKey (OTP 26.2+)` Peer-OTP entry,
  io-host-core's batch contract claim, supervisor-host-core/blocking
  scope/code divergence on `Completion::RetainEntry` / `StartOutcome`,
  dist-pool-blocking's public-surface ADR 0030 leakage). All eight
  closed in the round, but each was found by the auditor reading one
  crate at a time. Per `feedback_periodic_cross_cutting_audits`: when a
  pattern surfaces in N siblings, sweep all siblings. ADR 0005 + the
  `check-scope-docs` / `check-roadmap-status` xtask gates cover error-
  table coherence and ready/must-build coherence but not the wider
  "scope doc claims X behaviour, code does Y" axis. Worth a single
  cross-cutting sweep pass via `docs/process/periodic-audit.md` -- one
  iteration per crate, axis-1 (claims vs code state) only.

- **Cross-substrate behavioural differential -- battery landed.** The
  `erly-node-substrate-conformance` battery pins identity/registry plus
  the full exit/link/monitor/terminate signal rule set against
  `erly-node-blocking` and `erly-node-tokio` (and, post-v0.5, DREAM).
  Remaining coverage (in the conformance scope doc Deferred): `send` /
  `reply_gen_call` / `reply_spawn_request` round-trips, monitor-by-name.

- **Status-accuracy + readiness fleet pass -- closed.** Every
  host family ships at `Status: ready (v0.1)`. The
  `cargo xtask check-anticipated-stub` gate landed 2026-06 and
  is now wired into the default `preflight` (the 6 flagged
  tokio + substrate crates from the anticipated-stub survey
  were all walked through ADR-0005 and flipped to ready;
  `erly-app-control` remains as the only genuine stub and
  passes the check). Survey doc at
  `docs/process/audit-findings/anticipated-stub-survey-2026-06.md`
  is now historical.

- **Small follow-ups (live items).** Surviving items from the
  MonitorP/Link chunk; sweep together when a forcing function appears.
  - ~~*Inbound `DistMessage::Link` records on a dead local pid (both
    nodes).*~~ **Shipped 2026-06.** Both `erly-node-blocking` and
    `erly-node-tokio` now check local-pid liveness on inbound LINK
    and emit `DOP_EXIT { from: dead_local, to: remote_linker,
    reason: noproc }` when the target is dead; nothing recorded.
    OTP-faithful per `dist.c:2244-2271`. Per-crate unit tests cover
    the path; `docs/by-design.md` carries the rationale entry.
  - *xtask `check-scope-docs` block-comment edge case.* The test-count
    heuristic strips `//`-prefixed lines but would still inflate on
    block-commented `#[test]` (inside `/* ... */`). No instances
    currently in the tree; revisit if a test file gains one.
  - *Conformance battery `find_name_for_pid` O(N) per `register_name`.*
    Toolbox-scale fine; quadratic for a host registering many named
    children (100 named children -> 5000 atom compares). Add a
    `pid -> name` reverse map to `NamedProcessRegistry` if a scaling
    concern surfaces. No current consumer.
  - *Conformance battery is one big test.* All 27 pinned scenarios run
    in `run_all`; first failing assertion stops the whole battery.
    Future ergonomics: per-scenario test methods (macro-based or hand-
    rolled per-substrate `tests/conformance.rs`). Trigger: a chunk
    where a battery failure obscures multiple unrelated regressions.
  - ~~*Conformance battery as a stewardship-tier spec doc.*~~
    **Closed 2026-06.** `docs/stewardship/substrate-conformance.md`
    states the discipline: "A `NodeSubstrate` impl is not considered
    correct -- not just 'new' but 'correct' -- until it passes
    `run_all`." Covers why the battery is the spec rather than just
    an extra test, what passing means for an implementor, and the
    shared-bug-vs-divergence trade-off. The DREAM bring-up forcing
    function will exercise it directly; the doc no longer needs
    elevation.

- **Host-fleet `NodeSubstrate` retrofit -- closed.** Every host family
  (`erpc-host`, `genserver`, `supervisor-host`, `file-host`, `code-host`,
  `pg-host`, `io-host`, `global-host`) ships a sans-io `-core` generic
  over `NodeSubstrate` (ADR 0034) with thin `-blocking`/`-tokio` bridges;
  `net-kernel-host` was deleted as shapeless rather than retrofitted (see
  `by-design.md` "Why isn't there an `erly-net-kernel-host` crate?").
  Pattern guidance for future host crates: mailbox-owning hosts
  parameterize by `M` (mailbox type), not `S` -- the tokio
  `NodeSubstrateGuard` is transient; free-function-based hosts can take
  `&mut S` directly. See `by-design.md` "Why is `erly-file-host`'s
  `FileHost` parameterized by the mailbox type, not the substrate?"
  for the exemplar derivation.

- ~~**`erly-dist-pool-blocking` thread-per-peer re-architecture** (ADR
  0030).~~ **Shipped 2026-06.** Pool rebuilt around thread-per-peer
  workers + crossbeam-channel cmd/event/reply channels; `tick`/`get`/
  `get_or_connect` removed; `with_peer`/`fan_out`/`poll_events`/
  `shutdown` added; `PeerDownReason::WorkerPanicked` variant added.
  Consumers migrated: `erly-cluster-fanout::FleetSession` and
  `erly-cover-blocking::ClusterCoverSession`. `MockAdapter` flipped
  workspace-wide from `Rc<RefCell>` to `Arc<Mutex>` for thread-per-peer
  use (27 test files swept). Pool flipped to `Status: ready (v0.1)`.
  Followed up 2026-06: `DistConnection::poll` and
  `TlsDistConnection::poll` migrated to `select(2)` over socket
  + wakeup-pipe FDs; wakes now honoured mid-poll. The 100ms
  `WORKER_POLL_TIMEOUT` is retained as a mock-test perf floor
  (MockAdapter has no real waker), with an accurate doc comment
  replacing the workaround framing.

- **Tokio sibling-tier readiness fleet pass -- closed (capability
  siblings + Wave 2 wire-protocol crates).** Eight capability-tokio
  sibling crates flipped to `Status: ready (v0.1)` in the prior 2026-06
  rounds; the three Wave-2 wire-protocol crates (`erly-erldist-tokio`,
  `erly-erldist-tls-tokio`, `erly-rpc-tokio`) flipped in the Wave-D
  pass with scope-doc-vs-code drift fixes (detail in plan.md *Last
  completed* and in git log). `erly-cover` parser scope ready;
  BIF-codec relocation queued as a per-crate Deferred entry.
  `erly-app-control` confirmed `anticipated` (0 `src/`, DREAM-pending).
  `erly-fprof` was already ready. Remaining: the CI-gate enhancement
  (cross-check `Status: anticipated` against non-stub `src/`), no
  longer blocked by in-flight Wave-2 work; trigger is now just an
  `anticipated`-with-shipped-`src/` crate surfacing in the next audit.

- **Weak-deferral tool-builder-test sweep -- closed (doc-only).**
  14 scope-doc *Deferred* entries triaged across four parallel
  subagent batches plus a fresh-eyes-review-fix commit. Outcomes:
  (a) in-domain deferred-with-engineering-reason + concrete Trigger,
  or (b) out-of-domain with principled OTP-citation reason. Detail
  in plan.md *Last completed*. Remaining: the "in-domain" sites
  whose actual code work was named as the Trigger -- those become
  per-crate code chunks (see plan.md *Up next* "Weak-deferral
  sweep follow-on").

- **`erly-otp-harness` pending-implementation backlog -- partial.**
  Four of the eight `MockAdapter` modes shipped in the 2026-06
  pilot chunk (`with_exit`, `with_inbound_call`, `with_fanout`,
  `with_slow_drain` -- see plan.md *Last completed*). Remaining:
  - **`MockAdapter` mode 5: `with_lifecycle_script`** --
    DELIBERATELY SKIPPED in the pilot. The scoped event type
    (`DistConnectionEvent`) lives at `erly-erldist-blocking`'s
    tier, not the sans-io `Adapter` tier the mock implements.
    Implementing this mode requires either (a) a new
    `MockDistConnection` type alongside `MockAdapter`, or (b)
    broadening the adapter abstraction to span both tiers.
    Design call needed before implementation.
  - ~~**SHIPPED 2026-06 -- `MockAdapter` mode 6:
    `MultiMockAdapter`.**~~ `MultiMockAdapter::new(peers:
    Vec<PeerInfo>)` shipped in `erly_otp_harness::multi_mock`
    (under the `mock` feature). Factory holds `Vec<MockAdapter>`
    plus a `Vec<(PeerInfo, Rc<RefCell<Vec<DistMessage>>>>)>` index;
    `sent_for(&peer)` returns the per-peer Rc clone for keyed
    lookup. Single-peer `MockAdapter` unchanged.
  - **`MockAdapter` mode 7: `with_handshake_cert`** -- TLS
    cert verifier hook scenarios. **Layering rationale recorded in
    `docs/by-design.md`** (same shape as modes 5 and 8): the
    `ServerCertVerifier` / `ClientCertVerifier` hooks fire inside
    the TLS handshake before the dist channel exists; `MockAdapter`
    operates post-handshake at the sans-io `Adapter` tier. Right
    test scaffolding is a separate `MockCertVerifier` impl in
    `erly-erldist-tls-blocking`'s own tests or a future
    `erly-otp-harness::mock_tls` module.
  - **`MockAdapter` mode 8: `with_panicking_handler`** -- runs
    consumer's event handler under `catch_unwind`, asserts
    `NodeEvent::HandlerPanicked` fires. Beyond the
    `Adapter` trait; needs a wrapper around event dispatch at
    the consumer-event level.
  - **`OtpFixture` extensions:**
    - ~~`with_companion_library()` -- adds `erly_companion` to
      the started node's code path.~~ **Shipped 2026-06:**
      `OtpNodeSpec::with_companion_library()` resolves the
      OTP-major-matching blob from `erly-companion-beams`,
      writes it to a per-fixture `tempfile::TempDir` as
      `erly_companion.beam`, and adds the dir to the boot args
      via `-pa <path>`. Unsupported OTP majors return
      `fixture_unavailable`. Realotp test verifies the load
      via `code:which/1`.
    - ~~`with_tls(TlsConfig)` -- starts node with `inet_tls_dist`
      enabled.~~ **Shipped 2026-06:**
      `OtpNodeSpec::with_tls(OtpTlsConfig)`. New `otp_tls`
      module exposes `OtpTlsConfig` (CA + server + client
      cert/key paths, `verify_peer` toggle, `tls_versions` list)
      and a sans-io `render_ssl_dist_conf`. Fixture writes the
      conf to a per-fixture tempdir and threads
      `-proto_dist inet_tls -ssl_dist_optfile <path>` into the
      boot args. Realotp test references committed
      `erly-erldist-tls-blocking/tests/fixtures/tls/` cert pair
      via relative path. Eventual migration target for
      `erly-erldist-tls-blocking::tests/realotp.rs`'s hand-rolled
      TLS boot sequence.
    - ~~`start_cluster(n)` -- returns `Vec<OtpFixture>` with
      peers pre-connected.~~ **Shipped 2026-06:**
      `OtpClusterSpec` builder + `OtpFixture::start_cluster(&spec)
      -> Option<OtpClusterFixture>`. Boots N nodes (2..=5) on a
      shared EPMD, then initiator-driven `connect_node/1` from
      node[0] followed by a full-mesh cross-connect pass.
      Cluster fixture's Drop tears down nodes then epmd. Realotp
      tests cover 2-node and 3-node clusters asserting
      `erlang:nodes/0` on each member sees the other N-1.
      Design at `docs/design/otp-fixture-start-cluster.md`. v2
      deferrals: `from_specs(Vec<OtpNodeSpec>)` per-node-spec
      form, lifting the size cap above 5.
    - ~~`with_coverage_support()` -- ensures BEAMASM build is
      started.~~ **Shipped 2026-06:**
      `OtpNodeSpec::with_coverage_support()` runs a short-lived
      `erl -noshell` probe at fixture creation;
      `code:coverage_support/0` returning `true` proceeds,
      anything else (`false`, missing function on pre-OTP-27)
      returns `None` -- the skip-fixture shape. Replaces the
      coarse `selected_otp_major() >= 27` heuristic
      `erly-cover-blocking::tests/realotp.rs` currently uses.

  **Trigger:** maintainer-pulled per remaining item. Modes 5, 7,
  and 8 are deferred with layering rationale in `by-design.md`.
  All four OtpFixture extensions shipped 2026-06; v2 enhancements
  on `OtpClusterFixture` (per-node specs, size > 5) are deferred
  until a consumer needs them.

  Pilot follow-ups (cosmetic, batch when convenient):
  - ~~**`with_inbound_call` companion round-trip test in
    `erly-node-blocking`.**~~ **Shipped 2026-06.** The unit test
    `reply_gen_call_emits_aliassend_for_inbound_call` in
    `crates/erly-node-blocking/tests/unit.rs` drives the
    `Node::reply_gen_call` path: harness fakes an inbound
    `$gen_call` envelope; the test calls `reply_gen_call(alias,
    term)` from the host; the recording adapter captures the
    outbound `AliasSend` carrying the matching alias + reply term.
    The cross-crate round-trip now lives where it belongs.

- **Multi-toolchain fixture regeneration infrastructure.** The
  workspace pins one OTP version in `mise.toml`; per-row fixture
  regeneration across OTP-version rows is deferred consistently
  across `erly-beam-format` (Open Q5: pre-OTP-28 compressed `LitT`),
  `erly-beam-diff` (Deferred: compiler-version-bump fixture pair),
  `erly-appup` (multi-OTP fixture coverage), and individual scope
  docs scattered through the workspace. The infrastructure piece
  (`otp-matrix.toml` + `just preflight-matrix`) is already wired
  per the Standing-background-threads entry; per-crate adoption
  awaits a fixture family that genuinely needs row-specific
  artifacts. The 2026-06 sweep confirms three crates share the
  same blocker -- the gap is workspace-level test-coverage debt,
  not a per-crate gap. **Trigger:** when an OTP-version-drift
  finding lands that the single-version fixtures cannot reproduce.

## Known bugs (latent)

- **realotp tests flake under workspace-parallel test execution.**
  Across this session multiple realotp tests intermittently failed
  in `just preflight` runs but passed in isolation or on second
  run: `erly-cover-blocking::native_function_mode_begin_snapshot_
  reset_end`, `erly-node-blocking::otp_tls_node_dials_erly_tls_
  listener`, `erly-dist-pool-blocking::fan_out_failed_peer_is_
  skipped` (latter fixed via pool rebuild). Cross-cutting pattern:
  EPMD port contention. `OtpFixture::start` allocates a free port
  via `free_port` and then spawns the EPMD daemon on it, but the
  bind isn't atomic with the allocation -- another test's
  `free_port` can return the same port between allocation and
  EpmdGuard spawn under heavy parallelism. The fix options: (a)
  reserve+bind atomically in the harness; (b) serialize realotp
  test execution via a workspace-level lock or a per-binary mutex;
  (c) use a single shared EPMD across the test binary (limits
  parallelism but eliminates contention); (d) retry with a fresh
  port if EpmdGuard::start fails on EADDRINUSE. Investigation +
  fix queued; recurrence is real and visible.

  **Partial mitigation 2026-06.** Implemented option (d) inside
  `erly-otp-harness`: `EpmdGuard::start_with_version` now probes
  the daemon via `port_please` (200ms budget) after spawn to
  detect a silent `EADDRINUSE` bind failure (hidden by
  `epmd -daemon`'s double-fork). `OtpFixture::start` retries
  port allocation + epmd spawn up to 5 times on `None`, each
  iteration calling `free_port()` for a fresh candidate. A
  concurrent fixture stress test was added at
  `tests/concurrent_start.rs`.

  **Residual (latent).** Option (d) is statistical, not robust:
  with N test binaries each retrying 5x, contention can still
  exhaust the budget under heavy load, and a successful start
  on an attempt is not provable to avoid a future race with a
  binary that hasn't yet attempted. Within a single test binary,
  `FIXTURE_START_LOCK` already serialises fixture creation, so
  the within-binary race is closed; the residual is purely
  cross-binary. The robust shape is a single shared EPMD across
  *all* parallel test binaries -- design options:
  - **System EPMD on 4369:** rely on the system's default-port
    EPMD if present; first test that finds 4369 unreachable
    spawns one under a file-lock (`/tmp/erly-test-epmd.lock`
    via `fs2::FileExt::try_lock_exclusive`); subsequent binaries
    block on the lock briefly then re-probe 4369. Last-tester
    cleanup via lock-file reference counting OR rely on the
    OS-level EPMD persistence (it doesn't need to die between
    runs). Trade-off: tests now depend on a daemon outside the
    test process; CI sandboxing may not tolerate it.
  - **Workspace-coordinator process:** a small `erly-test-epmd`
    binary launched by `xtask preflight` that owns one EPMD on
    a port written to a file in `target/`; test binaries read
    the port file. Cleaner cleanup, more orchestration.
  - **Per-binary OnceLock:** within a binary, share one
    `EpmdGuard` across all fixtures via `static EPMD: OnceLock`.
    Reduces per-binary EPMDs from N to 1; doesn't address the
    cross-binary case but lowers the total port-allocation
    pressure significantly (the cross-binary contention
    presumably scales with EPMD-spawn count, not fixture count).
  **Trigger:** option (d)'s retry budget is exhausted in a
  preflight run, or the cross-binary residual surfaces in CI in
  a way the current mitigation cannot absorb.

- **`erly-erldist-tls-tokio::TlsConnectOptions::alive_resolution`
  default flipped from accept-takeover (`true`) to `Decline`.** The
  2026-06-03 audit fix (F-0002) changed the hardcoded `resolve_alive
  -> true` to the OTP-faithful `is_pending`-driven decision, exposed
  via the new `AliveResolution` config. Default is `Decline` so the
  client rejects simultaneous-connect takeovers unless the consumer
  explicitly opts in to `Replace`. Behavioural change vs prior
  semantics; not yet a known regression, but downstream consumers
  may need to set `AliveResolution::Replace` if they relied on the
  old accept-by-default behaviour. Documented in the scope doc.

- **Blocking `is_process_alive` reports `true` for a killed-but-undrained slot.**
  The exit-signal kill/normal rules themselves are now FIXED (the unified
  exit-signal helper -- `normal` ignored, `kill` -> `killed`, `kill` bypasses
  trap -- landed on both nodes, the supervisor host's normal-completion tests
  moved onto `terminate_local`, and the conformance battery pins all three rules;
  the `reason`-carrying `terminate_local` the earlier framing fretted about was
  unnecessary -- for non-normal `R`, `exit(P, R)` and "completed with R" are
  observationally identical). The one residual: the blocking node lets a killed
  mailbox slot linger (so the kill reason stays readable as a slot-death error),
  so `is_process_alive` returns `true` for a just-killed non-trapping pid until
  the slot is drained / reaped. Whether that should read `false` immediately
  (erly processes the kill synchronously, so the process is gone) is a mailbox
  -lifecycle question, not a signal-rule one. The conformance battery sidesteps
  it (asserts the kill through the mailbox, not via liveness). **Latent** and
  low-stakes (`is_process_alive` is racy in OTP too); revisit if a consumer needs
  promptly-correct post-kill liveness. When addressing the reap timing, re-check
  `erly-node-blocking/tests/unit.rs::exit_kill_to_trapping_bypasses_trap`, whose
  liveness gate is implicitly coupled to the current lingering-slot behaviour.

- **`Killed -> Exit` on the tokio `From<MailboxEvent>` -- DECIDED (drivers
  intercept Killed).** The tokio node maps `MailboxEvent::Killed { from, reason }`
  to `SubstrateEvent::Exit { from, reason }` (wire-faithful: OTP's kill signal is
  the same `{'EXIT', From, Reason}` 3-tuple per `erl_proc_sig_queue.c`). The
  semantic hazard -- a host reading `Exit` as "a linked process died, I'm alive"
  when it actually means "my own mailbox is dead" -- is resolved by a canonical
  rule now pinned in `by-design.md` ("Killed-vs-Exit on the substrate seam"):
  every convenience drive loop intercepts `MailboxEvent::Killed` BEFORE the
  `From` conversion, so `SubstrateEvent::Exit` always means "host alive."
  `erly-genserver-tokio`'s `run_drive_loop` follows it; the **supervisor-host
  tokio retrofit MUST do the same** (it consumes the same `From` impl). If the
  convention proves fragile, the tightening is `TryFrom` (drop the `Killed`
  arm). Optionally pin the rule in the `erly-node-substrate-conformance` battery
  when the supervisor lands.

## Wave buildout (concurrency waves, remaining)

- **Wave 4 -- effectively closed.** ~~`erly-eprof-tokio`~~ shipped
  2026-06 at `ready (v0.1)`. ~~`erly-cover-tokio`~~ shipped
  2026-06 at `ready (v0.1)` (native-path only; form-patch +
  ClusterCoverSession deferred-with-trigger pending
  `erly-anchor-tokio`). No remainder: `erly-statistics-tokio`
  was named in earlier roadmap framing, but there is no
  `erly-statistics` codec crate to sibling (confirmed by axis-2
  batch-2 audit), so it is not a Wave-4 target.
- **`erly-dist-pool-tokio-local`** (Pattern G: per-core `LocalSet` /
  `LocalAsyncAdapter`). Deferred-with-trigger: a thread-per-core consumer
  surfaces a concrete shape.
- **Wave 8 / Wave 9 scope-reductions** (documented per-crate): global-host's
  cluster-wide lock-set protocol; io-host's extended group-leader behaviour;
  erpc-host's alias-reply / abandon / noconnection; code-host's load_module
  mutation; pg-host's cluster-wide CRDT broadcast.
- **Wave 10 deferred-with-trigger:** `tokio-console` integration polish;
  single-threaded async pool variant refinements.

## Per-crate deferrals (survey pointers; detail in each scope doc)

- **`erly-node-tokio`:** outbound link/monitor wire-send + nodedown
  link EXIT + local-name monitor DOWN -- all shipped 2026-06. Remaining
  deferral: alias registry + cluster alias path (OTP-28+ alias-targeted
  replies on the node-hosted mailbox). Detail:
  `docs/crates/erly-node-tokio.md` Deferred. **Trigger:** consumer that
  hosts the reply target as a Node mailbox pid (the rpc-tokio client
  path already correlates alias replies independently).
- **`erly-node-blocking`:** inbound-`Exit2` monitor propagation
  (`dispatch_exit2_to_local` returns early for an unsubscribed local pid before
  monitor/link propagation -- the `Exit2` counterpart of the
  `dispatch_exit_to_local` fix); OTP-`inet_tls` inbound differential (needs
  TLS-dist OTP-node support in `erly-otp-harness`); `spawn_defer_timeout`
  (`NodeConfig::spawn_defer_timeout` to auto-refuse stale stashed
  `SPAWN_REQUEST`s; a bare Node with no spawn consumer hangs the peer until its
  own timeout); the stale "anticipated Wave-5 gaps" scope-doc section (accuracy
  pass -- frames as anticipated work that has since landed). Detail:
  `docs/crates/erly-node-blocking.md` Deferred.
- **`erly-supervisor-host-{core,blocking,tokio}`:** all three at
  `Status: ready (v0.1)`. Remaining live item in the `-core` scope doc's
  Deferred section: `substrate.exit` failure propagation from
  `pump_next` / `escalate_in_flight` -- currently
  `let _ = substrate.exit(...)` (fire-and-forget per OTP `exit/2`
  semantics), which is correct for "target gone" but discards "substrate
  machinery broke." Reachable only for foreign substrates (shipped
  substrates are infallible here); revisit if a foreign substrate
  surfaces. Detail: `docs/crates/erly-supervisor-host-core.md` Deferred.
- **`erly-erpc-host-blocking`:** pool-death observability (if all worker
  threads exit, the host accepts + refuses forever with no signal;
  `JoinHandle`s never observed). Detail:
  `docs/crates/erly-erpc-host-blocking.md` Out of scope.
- ~~**`erly-types`:** `ImproperList` structural invariant.~~ **Shipped
  2026-06.** `pub struct ImproperListAtom { head, term }` newtype with
  crate-private constructor encapsulates the raw BDD atom previously
  exposed as `AtomKind::ImproperList(Type, Type)`. External
  construction structurally unreachable.
- **`erly-mnesia`:** differential-oracle coverage for a *populated* `snmp`
  ustruct and `Storage::External` per-node classification -- both toolchain
  -blocked (need the `snmp` app configured at table creation / a committed
  backend plugin module), not authoring-effort gaps. Detail:
  `docs/crates/erly-mnesia.md` Deferred.
- **`erly-etf`:** `Term::AtomCacheRef` forces non-dist consumers to write
  match arms for a distribution-only artifact (Open Q1). Pre-1.0 decision:
  either commit to the shape, or refactor (separate `DistTerm` /
  cache-resolving decoder) before 1.0 stabilises it as a backcompat
  hazard. Trigger: 1.0 readiness review.
- ~~**`erly-cluster-mutate`:** explicit stub scope doc; four
  unresolved open questions.~~ **Shipped 2026-06.** Six
  submodules implemented (process / code / app / name / flag /
  supervisor); `MutateSession<A>` exposes 19 verb methods; 70
  tests (56 unit, 11 mock session, 3 realotp). Status flipped
  to `ready (v0.1)`; layer 6 entry added to xtask layer map.

## Standing background threads

Ongoing context for a cold pickup; each awaits a forcing function.

- **Periodic cross-cutting audit (standing).** `docs/process/periodic-audit.md`
  is the maintainer-triggered sweep. Honest deferrals parked with real
  blockers: tls-blocking native-certs (CI-matrix), epmd-blocking
  auto-reconnect (creation drift).
- **Phase 9.5 residual.** Two BIFs deferred with unblock triggers
  (`supervisor:which_child/2` -- OTP-28+; `net_kernel:nodes_info/0` -- opaque
  internal record); `erly-crashdump-trigger` parked on the peer-crashdump
  -channel design conversation.
- **Multi-OTP fixture follow-through.** `otp-matrix.toml`, harness/Elixir
  version selection, companion-beam matrix, `just preflight-matrix` are wired.
  Remaining: per-crate adoption when a fixture family needs row-specific
  artifacts (`docs/stewardship/multi-otp-fixtures.md` pattern).
- **Serde adoption (ADR 0014).** Shipped on erly-symbols, erly-crashdump,
  erly-etf, erly-trace-events, fprof's siblings. Remaining candidates wait for
  a non-test consumer.
- **Analysis substrate.** `erly-types` + `erly-spec-lower` +
  `erly-types-stdlib` are ready. The tier above (`erly-ir`, IR-callgraph,
  signature inference) is shaped-now / built-at-wiring per design doc 04;
  unscheduled, awaits forcing function. `erly-beam-disasm` resolves the
  external `Type` chunk summary; lowering into full `beam_types` semantics is
  its own work-unit.
