# erly backlog

> Agent-operational. Human contributors: start with `CONTRIBUTING.md`.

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

- **BIF codec mutation gap.** Seven codec crates defer in-domain
  mutation BIFs to hypothetical `-control` sibling crates that do
  not exist, are not in the roadmap, and have no scope docs. The
  `erly-supervisor` codec ships `start_child` / `terminate_child`
  / `delete_child` / `restart_child`; `erly-sys` ships `suspend`
  / `resume` / `change_code` / `replace` / `terminate`;
  `erly-system-info` ships `system_flag`; `erly-code` explicitly
  decided mutation belongs in the codec. These four are the
  precedent. The seven that got it wrong:

  Note: `erly-sys` partially got it right (ships suspend/resume)
  but still defers six other mutation BIFs with the same codec
  shape. Counted among the affected crates above.

  | Crate | Missing BIFs | Ghost routing target |
  |---|---|---|
  | erly-app-runtime | load, start, stop, ensure_all_started, ensure_started, takeover, permit, set_env, unset_env | erly-app-control (exists as a planned Wave 8 *local host*, not a remote-RPC codec; does not cover this use case) |
  | erly-global | register_name, unregister_name, re_register_name, register_name_external, unregister_name_external | erly-global-control (does not exist) |
  | erly-global | set_lock, del_lock | claimed "out of domain" (wrong; same codec shape) |
  | erly-pg | join, leave | erly-pg-control (does not exist) |
  | erly-persistent-term | put, erase | erly-persistent-term-control (does not exist) |
  | erly-process-info | process_flag | erly-process-control (does not exist) |
  | erly-net-kernel | start, stop, connect_node, disconnect, setopts, set_net_ticktime, allow | erly-net-kernel-control (does not exist) |
  | erly-sys | replace_state, install, remove, no_debug, change_code, terminate | claimed "no consumer profile" despite shipping suspend/resume in the same codec |

  Each missing BIF has the same codec shape as the shipped query
  BIFs: encode args, send RPC, parse typed reply. No engineering
  blocker on any of them. The crates claim `Status: ready` despite
  missing in-domain functionality. The scope docs now flag the
  tension; this entry tracks the implementation work.

  Legitimate out-of-domain items (different I/O model, not
  affected): `global:send/2` (fire-and-forget), `global:trans`
  (fun serialisation blocker), `pg:monitor` (async stream),
  `net_kernel:monitor_nodes` (async stream).

  `persistent_term:put_new/2` is OTP-28.4+ only and has a
  legitimate OTP-version blocker (same shape as the
  `supervisor:which_child/2` deferral).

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
  - *Test boilerplate (`atom_term`, `charlist`, `ok_reply`,
    `proper_list`) divergence across tests.* The axis-5 sweep flagged
    locally-divergent test helpers in `erly-app-runtime-tokio/tests/
    reply_unwrapping.rs` (uses `Term::SmallInteger(b)` for charlist
    bytes) vs canonical harness `charlist` (uses `Term::Integer(c as
    i32)`). These encode *differently* on the wire; tests that pass
    against the local helper would fail against a real OTP peer
    decoder. Real bug class -- the sweep found ~10 similar test-
    file-local helpers across `erly-{boot-script,appup,code,
    app-runtime,cprof-{blocking,tokio},eprof-{blocking,tokio},fprof-
    {blocking,tokio},instrument-blocking,core-erlang}/tests/`.
    **Trigger:** a test asserts on a charlist round-trip and the
    sibling diverges; or a periodic-audit sweep batches the test-
    helper consolidation. Sweep direction: imports of harness helpers
    where the file already depends on `erly-otp-harness`; keep local
    only where the harness genuinely doesn't model what the test
    needs.
  - *`erly-cover-blocking::native::atom` visibility audit.* Currently
    `pub fn`. The variant-named-atom sweep kept it as deliberate
    public surface; verify whether the cross-crate usage is real
    (only `erly-cover-tokio` is a candidate consumer) and demote to
    `pub(crate)` if not. Mechanical 1-line change. Trigger: an
    opportunistic touch of `erly-cover-blocking/src/native.rs`.
  - *`erly-node-blocking` symmetric `_test_inject_mailbox_event`.*
    The tokio sibling has `#[doc(hidden)] Node::_test_inject_mailbox_event`
    (added to drive structured `MailboxEvent::GenCall` etc. in
    tests after the genserver-tokio routing-test gap). The blocking
    Node has no analogue because no current test class needs it.
    Trigger: a `-blocking` test (genserver-blocking routing,
    supervisor-host-blocking event dispatch) wants to inject a
    structured event the wire-decode path produces but `Node::send`
    does not.
  - *ADR 0019 `EprofMfa` / `CprofMfa` alias removal.* Symmetric
    follow-up to the `FprofMfa` removal that landed in the
    2026-06-10 third-pass audit-followup. Same shape: `pub use
    erly_symbols::Mfa as EprofMfa` (resp. `CprofMfa`) in the
    sans-io codec's event.rs lives mid-transition, with
    re-exports through the `-blocking` and `-tokio` siblings.
    `rg "pub use erly_symbols::Mfa as"` enumerates the
    remaining hits. Trigger: opportunistic touch, or roll the
    sweep when one of the eprof/cprof families gets its next
    real fix.
  - *ADR-0024 `with_adapter` framing sibling sweep beyond the
    fprof family.* The cprof/eprof/fprof-tokio scope-doc +
    in-code framing was corrected in the third-pass round
    (removed `#[doc(hidden)]`, leads with production
    multi-family adapter-sharing use case). Other `-tokio`
    capability clients (anchor-tokio, app-runtime-tokio,
    code-tokio, file-tokio, msacc-tokio, persistent-term-tokio,
    process-info-tokio, port-info-tokio, supervisor-tokio,
    sys-tokio, system-info-tokio, trace-tokio, instrument-tokio,
    pg-tokio, net-kernel-tokio, global-tokio) likely still
    carry the template-copied "test-only entry point" framing.
    Mechanical sweep mirroring the fprof family's pattern.
    Trigger: opportunistic touch, or batch when the next
    `-tokio` capability gets a substantive fix.
  - *Redundant iter-level guard sibling sweep across `-blocking`
    session/iterator wrappers.* The `erly-trace-blocking::TraceSession`
    iter-level `if self.stopped { return None; }` was found to
    be defensive duplication of the `next_event` short-circuit
    (third-pass audit). Same shape is plausible across
    `erly-{cprof,eprof,fprof,cover}-blocking` session iterators
    that pair an `Iterator::next` impl with an inner `next_event`
    or equivalent. Mechanical: grep `if self.stopped` /
    `if self.ended` inside `Iterator::next` impls. Trigger:
    opportunistic touch.
  - *`ZeroCreation` per-crate unit-test sweep across the 17
    `-blocking` capability clients.* The shared
    `erly-rpc-blocking::BlockingClient::connect` reorder moved the
    `LocalCaller::try_from` check ahead of the network round-trip,
    so the `ZeroCreation` arm is now reachable from any standalone
    unit test without a real peer. `port-info-blocking` got the
    test as part of the audit-followup; siblings (`pg-blocking`,
    `supervisor-blocking`, `app-runtime-blocking`,
    `code-blocking`, `cprof-blocking`, `eprof-blocking`,
    `file-blocking`, `fprof-blocking`, `global-blocking`,
    `instrument-blocking`, `msacc-blocking`, `net-kernel-blocking`,
    `persistent-term-blocking`, `process-info-blocking`,
    `system-info-blocking`, `sys-blocking`) carry the variant +
    trait impl but no test. Mechanical: lift the port-info test
    pattern. Trigger: opportunistic touch, or a future audit
    flagging the gap on another sibling.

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
  is significantly reduced but not eliminated. Surfaced again during
  the 2026-06 sweep when low-`pids.max` environments hit `EAGAIN` on
  fork/exec mid-preflight (~3600 leaked epmd processes accumulated
  across sessions ate the cgroup pid budget).

  **Mechanism (verified 2026-06 by reading EpmdGuard's Drop):** the
  `Drop` impl for `EpmdGuard` calls `epmd -port X -kill` + `child.kill()`
  + `child.wait()` (graceful + SIGKILL fallback + reap), which is
  correct shape. But `SHARED_EPMD` is `OnceLock<EpmdGuard>` -- a
  `static`. **Rust does not call `Drop` on statics at process exit**;
  the destructor is dead code. The doc comment on `SHARED_EPMD`
  acknowledges "the static is never dropped until the OS reclaims
  the process," but `epmd -daemon` daemonizes (forks + detaches), so
  when the test binary exits, the daemonized epmd is reparented to
  init and survives. No cleanup pass runs unless an external process
  issues `epmd -kill` or `kill <pid>`. This is the leak source.

  **Decided direction (workspace-coordinator):** a small
  `erly-test-epmd` xtask subcommand launched by `xtask preflight`
  owns one EPMD on a port written to `target/erly-test-epmd.port`;
  test binaries read the port file via the `SHARED_EPMD` init path,
  falling back to spawn-own when the file is absent (preserves
  `cargo test` outside preflight). The system-EPMD-on-4369 alternative
  was declined: depending on a daemon outside the test process is
  hostile to CI sandboxing and to environments where 4369 is already
  bound. The Drop-on-static problem is avoided by having `xtask
  preflight` own the EPMD lifecycle explicitly (start on entry, kill
  on exit), rather than relying on Rust-level RAII through a static.
  Chunk shape: new `xtask test-epmd start/stop`, port-file handshake
  in `crates/erly-otp-harness/src/lib.rs`'s `SHARED_EPMD` init,
  explicit `xtask preflight` start/stop bracket.

  **Audit follow-up (low-priority):** the EpmdGuard's Drop impl is
  dead code at present -- a static lifetime defeats it. Either
  delete the Drop (acknowledge the leak by design until the
  coordinator ships) or extract the Guard to a non-static slot used
  by the cluster-path EpmdGuard (which IS short-lived and DOES
  benefit from Drop). The cluster-path's existing `EpmdGuard` use
  is the canonical short-lived shape.
  **Trigger:** the retry budget is exhausted in a preflight run, or
  cross-binary residual surfaces in CI in a way the current
  mitigation cannot absorb.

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
- **`erly-node-{blocking,tokio}`:** `Node::exit_self` lives on the
  concrete `Node` types, not on the `NodeSubstrate` trait. Models OTP
  `exit/2` BIF self-suicide semantics (rationale in
  `docs/by-design.md` "Why does `Node` have both `exit` and
  `exit_self`?"). **Trigger:** a foreign `NodeSubstrate` impl
  (a custom BEAM VM or otherwise) arrives and needs to express the same
  OTP-faithful semantics; cheap to hoist to the trait then. The
  `erly-node-substrate-conformance` battery should grow a scenario
  asserting exit-self observable behaviour on both backends at the
  same time.
- **`erly-node-{blocking,tokio}`:** per-exit-signal
  `ERTS_SIG_LNK_X_FLAG_CONNECTION_LOST` is not yet modelled. OTP sets
  this flag on exit signals arising from a lost dist connection
  (`erts/emulator/beam/erl_proc_sig_queue.c:1810`); erly currently
  conflates connection-lost exits with regular exit propagation. The
  per-signal flag plumbing in `dispatch_exit_to_local`
  (`force_kill_on_normal: bool`) is the obvious extension point if a
  consumer needs to distinguish. **Trigger:** a consumer surfaces who
  needs to differentiate connection-lost exits from peer-side
  `exit/2`-originated exits (a partition-resilience or audit-trail
  workload).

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
