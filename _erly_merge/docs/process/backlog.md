# erly backlog

The durable queue: decided-but-not-yet-done work that is **not** the
current focus. The rolling plan -- *Now* plus the immediately-next item --
lives in `plan.md`; this doc holds everything queued behind it.

Division of labour:

- **Per-crate engineering detail** lives in each crate's
  `docs/crates/<name>.md` *Deferred* / *Out of scope* section. That is
  the source of truth and where an agent working the crate will find it
  in context. This doc carries a one-line **survey pointer** per such
  item so there is a single place to triage "what is queued," without
  duplicating the detail (and letting it drift).
- **Cross-cutting work** (no single scope-doc home) lives here in full.
- **Genuine open questions** (undecided, not yet committed work) stay in
  `plan.md` *Open questions*; this doc is decided-not-done only.

Grooming rides `docs/process/periodic-audit.md` (the backlog-hygiene
axis): close done, delete stale, promote ripe, and force the question on
anything parked N audits running with no movement and no trigger -- it is
either out-of-domain-permanent or it gets scheduled. Closed entries are
removed entirely; git log carries the history.

## Cross-cutting work

- **`Node::start_X_blocking` sweep (ADR 0025).** The Node-bound
  constructor surface ships its pilot pair today
  (`Node::start_rpc` + `Node::start_process_info_blocking`) over
  the `NodePeerHandle` adapter-borrow primitive in
  `erly-node-blocking`. The remaining owned-adapter `-blocking`
  capability families enumerated in ADR 0025's *Scope* section
  each take one `Node::start_X_blocking` method per the pilot
  shape: `supervisor`, `sys`, `system-info`, `persistent-term`,
  `pg`, `global`, `net-kernel`, `code`, `file`, `port-info`,
  `app-runtime`, `cprof`, `eprof`, `fprof`, `trace`,
  `instrument`, `msacc`. Each method is ~50-100 lines
  (`NodeCore::allocate_client_pid`; bind the `NodePeerHandle`;
  call the family's `with_adapter`; return
  `(Client, Pid, Mailbox)`). Engineering reason for queueing:
  the sweep is a coherent ~17-crate chunk with identical shape,
  not a per-family decision -- ADR 0025 already settled the
  design. **Trigger:** a focused sweep pass. No per-family
  forcing function needed.

- **erly-sys oracle.** 11 of 12 BIF codecs that owe an ADR-0008 oracle
  have committed oracles; erly-sys is the remainder. Engineering
  reason: setup-then-read fixture orchestration for write/mutating sys
  BIFs (log, statistics) is not yet supported by the xtask oracle
  framework. **Trigger:** xtask gains write-BIF fixture setup, or a
  consumer surfaces a wire-shape divergence. Chunk shape:
  `cargo xtask gen-sys-oracle` + escript probe + committed
  `tests/fixtures/sys_oracle.toml` + `tests/oracle.rs`.

- **Small follow-ups (live items).** Sweep together when a forcing
  function appears.
  - *xtask `check-scope-docs` block-comment edge case.* The test-count
    heuristic strips `//`-prefixed lines but would still inflate on
    block-commented `#[test]` (inside `/* ... */`). No instances
    currently in the tree; revisit if a test file gains one.
  - *Conformance battery `find_name_for_pid` O(N) per `register_name`.*
    Toolbox-scale fine; quadratic for a host registering many named
    children. **Trigger:** a host with hundreds of named children
    surfaces a scaling concern.
  - *Conformance battery is one big test.* All scenarios run in
    `run_all`; first failing assertion stops the whole battery.
    **Trigger:** a chunk where a battery failure obscures multiple
    unrelated regressions.

- **`erly-otp-harness` `MockAdapter` modes 5, 7, 8 (design-blocked).**
  Layering rationale recorded in `docs/by-design.md`:
  - *Mode 5: `with_lifecycle_script`* -- `DistConnectionEvent` lives at
    `erly-erldist-blocking`'s tier, not the sans-io `Adapter` tier.
    Implementation requires either a new `MockDistConnection` type or
    broadening the adapter abstraction; design call needed.
  - *Mode 7: `with_handshake_cert`* -- TLS cert-verifier hooks fire
    inside the handshake, before the dist channel exists. Right
    scaffolding is a `MockCertVerifier` impl in
    `erly-erldist-tls-blocking`'s tests or a future
    `erly-otp-harness::mock_tls` module.
  - *Mode 8: `with_panicking_handler`* -- needs a wrapper around event
    dispatch at the consumer-event level, beyond the `Adapter` trait.

  v2 enhancements on `OtpClusterFixture` (per-node specs via
  `from_specs(Vec<OtpNodeSpec>)`, lifting the size cap above 5) deferred
  until a consumer needs them.

- **Multi-toolchain fixture regeneration.** Workspace pins one OTP
  version in `mise.toml`; per-row fixture regeneration is deferred
  consistently across `erly-beam-format` (Open Q5: pre-OTP-28 compressed
  `LitT`), `erly-beam-diff` (compiler-version-bump fixture pair),
  `erly-appup` (multi-OTP fixture coverage), and individual scope docs.
  Infrastructure (`otp-matrix.toml` + `just preflight-matrix`) is wired
  per the standing-background-threads entry; per-crate adoption awaits
  a fixture family that needs row-specific artifacts. **Trigger:** an
  OTP-version-drift finding lands that single-version fixtures cannot
  reproduce.

## Known bugs (latent)

- **realotp tests: cross-binary EPMD port contention residual.** Within
  a single test binary, `FIXTURE_START_LOCK` serialises and the
  `SHARED_EPMD` OnceLock collapses N spawns to 1. Cross-binary spawn
  contention (M binaries each spawning one EPMD, each retried up to 5x)
  is significantly reduced but not eliminated. Remaining robust-fix
  design options:
  - **System EPMD on 4369:** rely on the system's default-port EPMD if
    present; first test that finds 4369 unreachable spawns one under a
    file-lock; subsequent binaries block briefly then re-probe. Trade-
    off: tests depend on a daemon outside the test process; CI
    sandboxing may not tolerate it.
  - **Workspace-coordinator process:** a small `erly-test-epmd` binary
    launched by `xtask preflight` that owns one EPMD on a port written
    to a file in `target/`; test binaries read the port file. Cleaner
    cleanup, more orchestration.
  **Trigger:** the retry budget is exhausted in a preflight run, or
  cross-binary residual surfaces in CI in a way the current mitigation
  cannot absorb.

- **`erly-erldist-tls-tokio::TlsConnectOptions::alive_resolution`
  default flipped to `Decline` (was accept-by-default).** The audit fix
  (F-0002) replaced the hardcoded `resolve_alive -> true` with an
  OTP-faithful `is_pending`-driven decision, exposed via the new
  `AliveResolution` config. Default is `Decline`. Downstream consumers
  that relied on accept-by-default behaviour must set
  `AliveResolution::Replace`. Documented in the scope doc.

- **Blocking `is_process_alive` reports `true` for a killed-but-
  undrained slot.** The blocking node lets a killed mailbox slot linger
  (so the kill reason stays readable as a slot-death error), so
  `is_process_alive` returns `true` for a just-killed non-trapping pid
  until the slot is drained. Mailbox-lifecycle question, not a signal-
  rule one. The conformance battery sidesteps it (asserts the kill
  through the mailbox). Latent and low-stakes (`is_process_alive` is
  racy in OTP too). When addressing the reap timing, re-check
  `erly-node-blocking/tests/unit.rs::exit_kill_to_trapping_bypasses_trap`
  -- its liveness gate is implicitly coupled to the current
  lingering-slot behaviour.

## Wave buildout (concurrency waves, remaining)

- **`erly-dist-pool-tokio-local`** (Pattern G: per-core `LocalSet` /
  `LocalAsyncAdapter`). Deferred-with-trigger: a thread-per-core
  consumer surfaces a concrete shape.
- **Wave 8 / Wave 9 scope-reductions** (documented per-crate):
  global-host's cluster-wide lock-set protocol; io-host's extended
  group-leader behaviour; erpc-host's alias-reply / abandon /
  noconnection; code-host's load_module mutation; pg-host's cluster-
  wide CRDT broadcast.
- **Wave 10 deferred-with-trigger:** `tokio-console` integration polish;
  single-threaded async pool variant refinements.

## Per-crate deferrals (survey pointers; detail in each scope doc)

- **`erly-node-tokio`:** alias registry + cluster alias path (OTP-28+
  alias-targeted replies on the node-hosted mailbox). Detail:
  `docs/crates/erly-node-tokio.md` Deferred. **Trigger:** consumer that
  hosts the reply target as a Node mailbox pid (the rpc-tokio client
  path already correlates alias replies independently).
- **`erly-supervisor-host-core`:** `substrate.exit` failure propagation
  from `pump_next` / `escalate_in_flight` -- currently
  `let _ = substrate.exit(...)` (fire-and-forget per OTP `exit/2`
  semantics), which is correct for "target gone" but discards "substrate
  machinery broke." Reachable only for foreign substrates; shipped
  substrates are infallible here. **Trigger:** a foreign substrate
  surfaces.
- **`erly-erpc-host-blocking`:** pool-death observability (if all worker
  threads exit, the host accepts + refuses forever with no signal;
  `JoinHandle`s never observed). Detail:
  `docs/crates/erly-erpc-host-blocking.md` Out of scope.
- **`erly-mnesia`:** differential-oracle coverage for a *populated*
  `snmp` ustruct and `Storage::External` per-node classification --
  both toolchain-blocked (need the `snmp` app configured at table
  creation / a committed backend plugin module), not authoring-effort
  gaps. Detail: `docs/crates/erly-mnesia.md` Deferred.
- **`erly-etf`:** `Term::AtomCacheRef` forces non-dist consumers to
  write match arms for a distribution-only artifact (Open Q1). Pre-1.0
  decision: commit to the shape, or refactor (separate `DistTerm` /
  cache-resolving decoder) before 1.0 stabilises it as a backcompat
  hazard. **Trigger:** 1.0 readiness review.

## Standing background threads

Ongoing context for a cold pickup; each awaits a forcing function.

- **Periodic cross-cutting audit (standing).** `docs/process/periodic-audit.md`
  is the maintainer-triggered sweep. Honest deferrals parked with real
  blockers: `erly-erldist-tls-blocking` native-certs (CI-matrix),
  `erly-epmd-blocking` auto-reconnect (creation drift).
- **Phase 9.5 residual.** Two BIFs deferred with unblock triggers
  (`supervisor:which_child/2` -- OTP-28+; `net_kernel:nodes_info/0` --
  opaque internal record); `erly-crashdump-trigger` parked on the peer-
  crashdump-channel design conversation.
- **Multi-OTP fixture follow-through.** `otp-matrix.toml`,
  harness/Elixir version selection, companion-beam matrix, `just
  preflight-matrix` are wired. Remaining: per-crate adoption when a
  fixture family needs row-specific artifacts (see
  `docs/stewardship/multi-otp-fixtures.md`).
- **Serde adoption (ADR 0014).** Shipped on erly-symbols,
  erly-crashdump, erly-etf, erly-trace-events, fprof's siblings.
  Remaining candidates wait for a non-test consumer.
- **Analysis substrate.** `erly-types` + `erly-spec-lower` +
  `erly-types-stdlib` are ready. The tier above (`erly-ir`,
  IR-callgraph, signature inference) is shaped-now / built-at-wiring
  per design doc 04; unscheduled, awaits forcing function.
  `erly-beam-disasm` resolves the external `Type` chunk summary;
  lowering into full `beam_types` semantics is its own work-unit.
