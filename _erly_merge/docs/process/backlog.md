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

- **Status-accuracy + readiness fleet pass -- host-tier closed.** Every
  host family (`file-host`, `pg-host`, `supervisor-host`, `global-host`,
  `code-host`, `genserver`, `io-host`, `erpc-host`) ships at
  `Status: ready (v0.1)` with ADR-0005-conformant scope docs; the
  ADR-0036 exemplar table covers every shipped host crate. Remaining:
  the CI-gate enhancement -- extend `check-roadmap-status` to flag
  `Status: anticipated` crates whose `src/` is non-stub (would have
  caught the wave-1 starting condition). Trigger: an
  `anticipated`-with-shipped-`src/` crate surfaces in the next audit.

- **Small follow-ups (live items).** Two surviving items from the
  MonitorP/Link chunk; sweep together when a forcing function appears.
  - *Inbound `DistMessage::Link` records on a dead local pid (both
    nodes).* When a peer sends `LINK` and the local `to` pid does not
    exist, both nodes unconditionally call `link_registry.add(from, to)`,
    leaving an orphan link entry. OTP replies with an immediate
    `EXIT(noproc)` signal back to the peer's linking pid and records
    nothing (`erl_proc_sig_queue.c`). The leak is bounded by peer link
    attempts per active connection (peer-disconnect cleanup removes
    them), but the *peer-side* consequence is real: the remote linking
    pid never receives the noproc EXIT and the link is silently
    orphaned on its side. Worth folding in alongside an `inbound
    MonitorP` noproc-reply implementation when that lands. Reference:
    `erly-node-blocking::node.rs` DistMessage::Link arm, and the tokio
    sibling on `erly-node-tokio::src/conn.rs`.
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
  - *Conformance battery as a stewardship-tier spec doc.* The battery
    pins 24 OTP-cited rules cross-substrate; it is the de facto
    OTP-fidelity baseline for new `NodeSubstrate` implementors (DREAM
    post-v0.5). Worth elevating in `docs/stewardship/` as "the
    conformance battery is the spec; new substrate implementors must
    pass it." Writing task; forcing function is the DREAM bring-up.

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

- **`erly-dist-pool-blocking` thread-per-peer re-architecture** (ADR 0030):
  adapter `waker()` + per-peer thread + remove `tick` + add `with_peer` /
  `fan_out` / `poll_events` / `shutdown`. Consumer migration affects
  `erly-cluster-fanout`, `erly-cover-blocking`, `erly-anchor`, possibly
  `erly-node-blocking`. **Trigger:** before promoting the blocking pool to
  `Status: ready`.

- **Tokio sibling-tier readiness fleet pass -- closed (capability
  siblings) / partial (Wave 2 remaining).** Eight capability-tokio
  sibling crates flipped to `Status: ready (v0.1)` across three rounds
  (`erly-code-tokio`, `erly-instrument-tokio`, `erly-msacc-tokio`,
  `erly-persistent-term-tokio`, `erly-process-info-tokio`,
  `erly-global-tokio`, `erly-pg-tokio`, `erly-supervisor-tokio`).
  `erly-cover` flipped to `ready (v0.1)` for the parser scope with the
  BIF-codec relocation moved into a Deferred entry with concrete
  engineering reason. `erly-app-control` confirmed to stay
  `anticipated` (0 `src/`, DREAM as named future consumer);
  `erly-fprof` was already at `Status: ready` and the XS sweep-tail
  batch cleaned up its stale Deferred entries. Remaining: the three
  Wave-2 in-progress crates' DoD walks (see the next entry). The
  CI-gate enhancement (cross-check `Status: anticipated` against
  non-stub `src/`) stays queued behind the Wave-2 walks so the gate
  doesn't fire on in-flight work; trigger remains an
  `anticipated`-with-shipped-`src/` crate surfacing in the next audit.

- **Wave 2 in-progress tokio DoD walks.** The three Wave-2 crates
  (`erly-erldist-tokio`, `erly-erldist-tls-tokio`, `erly-rpc-tokio`)
  sit at `Status: in progress (Wave 2 of the concurrency buildout)`
  with substantial scope docs (~250-340 lines each) and substantial
  shipped `src/` (~750-3700 lines). Their ADR-0005 DoD walks and
  Status flips are pending. Bigger walks than the Wave-4
  capability-tokio-sibling flips that closed in the 2026-06 readiness
  pass: these are wire-protocol / transport crates whose DoD walks
  may surface real scope-doc-vs-code drift (like the audit-followup
  wave's two-pass sweep) requiring code fixes, not just doc edits.
  **Trigger:** maintainer-pulled chunk after the weak-deferral and
  harness-pending rounds (which both feed into more reliable DoD-walk
  findings on these wire-protocol crates).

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
  - **`MockAdapter` mode 6: multi-peer factory /
    `MultiMockAdapter`** -- adds a new factory type
    `MockAdapter::pair(n_peers)` returning
    `Vec<MockAdapter>` plus a shared
    `Rc<RefCell<HashMap<PeerInfo, Vec<DistMessage>>>>` keyed by
    peer. Cleanest shape: a new `MultiMockAdapter` struct that
    wraps a `MockAdapter` + a per-peer recording-buffer
    interceptor on `send`. Blocks
    `erly-dist-pool-blocking` multi-peer unit tests.
  - **`MockAdapter` mode 7: `with_handshake_cert`** -- TLS
    cert verifier hook scenarios. Needs context from the TLS
    adapter (`erly-erldist-tls-blocking::ServerCertVerifier` /
    `ClientCertVerifier`); the mock must accept a verifier
    callback + drive it with a known cert chain. Cross-crate
    dependency.
  - **`MockAdapter` mode 8: `with_panicking_handler`** -- runs
    consumer's event handler under `catch_unwind`, asserts
    `NodeEvent::HandlerPanicked` fires. Beyond the
    `Adapter` trait; needs a wrapper around event dispatch at
    the consumer-event level.
  - **`OtpFixture` extensions (4 remaining):**
    - `with_companion_library()` -- adds `erly_companion` to
      the started node's code path; needed by `erly-anchor`,
      `erly-cluster::ets::first_keys`,
      `erly-cover-blocking`'s form-patch path.
    - `with_tls(TlsConfig)` -- starts node with `inet_tls_dist`
      enabled; needed by `erly-erldist-tls-blocking::tests/realotp.rs`.
    - `start_cluster(n)` -- returns `Vec<OtpFixture>` with peers
      pre-connected via `net_kernel:connect_node/1`; needed by
      `erly-cluster-fanout`, `erly-dist-pool-blocking`,
      `erly-node-blocking` multi-peer tests.
    - `with_coverage_support()` -- ensures BEAMASM build is
      started so `code:coverage_support/0` returns non-empty;
      needed by `erly-cover-blocking`'s native-path realotp tests.

  **Trigger:** maintainer-pulled per remaining item; the pilot
  pattern (1 commit per mode, serial sonnet dispatch, partial-
  strikethrough scope-doc convention) is proven and applies
  cleanly to modes 6 and 7. Modes 5 and 8 need a design pass first
  (recorded in `by-design.md`). OtpFixture extensions each carry
  their own setup complexity (TLS cert config, BEAMASM build probe,
  multi-node coordination).

  Pilot follow-ups (cosmetic, batch when convenient):
  - **`Mode::WithExit` / `Mode::Fanout` / `Mode::InboundCall` are
    one-shot; switch the inline fields to `Option<...>` and use
    `Option::take()` in the `poll` arm** so the one-shot semantics
    are structurally visible and the owned fields don't stay dead
    after emission. Fresh-eyes review concern C2 on the `with_exit`
    pilot; applies equally to the other one-shot modes.
  - **`with_inbound_call` companion round-trip test in
    `erly-node-blocking`.** The harness test
    `with_inbound_call_send_captures_reply` hand-rolls an
    `AliasSend` rather than driving `Node::reply_gen_call` to
    produce one. The cross-crate round-trip belongs in
    `erly-node-blocking::tests`, not the mock crate.
  - **`with_slow_drain` wall-clock decoupling note in the harness
    scope doc.** The mock's `pending_polls` counter decrements per
    `poll` regardless of wall-time; consumers using
    `send_blocking(deadline=100ms)` need to be aware -- the mock
    does not model real wall-time, only poll-count latency. Worth
    one sentence in `erly-otp-harness.md` `Test strategy`.
  - **OtpFixture extensions numbering gap.** Items 1, 2, 4, 5, 6
    in the *Pending implementation (foundation buildout)* list
    (item 3 was removed at some point). Renumber on next touch.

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

- **Wave 4 remaining (2 crates):** `erly-eprof-tokio` (gleader-discipline
  async wrapper; an earlier attempt left borrow-checker errors on the
  `tokio::sync::Mutex` guard's double-`&mut` -- re-attempt with `adapter` and
  `rpc` in separate `Mutex` cells, or take-then-put, not one wrapping
  `Mutex<(adapter, rpc)>`); `erly-cover-tokio` (capstone lifecycle wrapper;
  native-path async session can ship now, form-patch + `ClusterCoverSession`
  wait on `erly-anchor-tokio` and async `erly-cluster-fanout`).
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

- **`erly-node-tokio`:** outbound `MonitorP` / `DemonitorP` / `Link` /
  `UnlinkId` wire-send + nodedown link EXIT (the *local* link subsystem
  landed); local-name monitor DOWN on local exit; alias registry + cluster
  alias path (OTP-28+ alias-targeted replies on the node-hosted mailbox).
  Detail: `docs/crates/erly-node-tokio.md` Deferred. **Trigger:** next
  node-tokio fidelity pass.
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
- **`erly-types`:** `ImproperList` structural invariant (soundness depends on
  the raw atom always being wrapped by the ctx constructors -- convention, not
  structure; investigate a crate-private raw ctor / newtype). Detail:
  `docs/crates/erly-types.md` Deferred.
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
- **`erly-cluster-mutate`:** explicit stub scope doc; the *Open questions*
  block names four unresolved design decisions (full vs curated mutation
  surface; flag set; application start type; etc.). Not implementable
  until a scope-doc design session resolves the open questions. Trigger:
  pull when a cluster-mutating consumer surfaces a concrete need.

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
