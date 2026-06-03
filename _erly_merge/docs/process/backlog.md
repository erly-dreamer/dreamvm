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

- **Cross-substrate behavioural differential -- DONE (battery landed).** Built
  as `erly-node-substrate-conformance`'s conformance battery (`run_all` over a
  `ConformanceSubject`): identity/registry + the full exit/link/monitor/terminate
  signal rule set, run against both `erly-node-blocking` and `erly-node-tokio`
  (and, post-v0.5, DREAM's own impl). Each scenario *pins* the OTP-correct value,
  so a shared regression fails too, not only a divergence -- which is exactly how
  the battery drove the exit-signal-rules fix (it caught both nodes sharing the
  wrong `exit(Pid, normal)` / `kill` answer; failing-first, then green). All
  three exit-signal rules (`normal` ignored, `kill` -> `killed`, `kill` bypasses
  trap) are now covered. Coverage not yet exercised (follow-up, in the scope
  doc's deferred list): `send` / `reply_gen_call` / `reply_spawn_request`
  round-trips and monitor-by-name.

- **Status-accuracy + readiness fleet pass.** Three facets of one
  workspace-wide concern: (a) several crates carry `Status: anticipated`
  despite having real `src/` (observed: `erly-global-tokio`,
  `erly-genserver-blocking`; likely more); (b) each needs the full ADR-0005
  readiness-checklist walk (DoD, oracle, scope-doc accuracy, performance
  framing) to flip to `ready` -- NOT a bulk status flip; (c) the sibling
  completeness audit -- verify each `ready` crate actually covers its
  declared domain (over-claimed), and which `anticipated`-with-`src/`
  crates are mid-buildout vs complete-but-mislabeled.
  `check-roadmap-status` validates ready/must-build coherence but does not
  flag anticipated-but-implemented; an enhancement that cross-checks
  `Status: anticipated` against a non-stub `src/` would catch the class.
  **DREAM-consumed crates are the sharp edge:** crates DREAM links
  (`erly-erldist-tokio`, `erly-pg-host-{core,blocking,tokio}`,
  `erly-global-host-*`, `erly-genserver-blocking`, `erly-erpc-host-*`) must
  have a Status that reflects reality.
  `docs/process/periodic-audit.md` is the natural runner.
  - **Wave 1 -- DONE.** `erly-file-host-{core,blocking,tokio}`,
    `erly-pg-host-{core,blocking,tokio}`,
    `erly-supervisor-host-{core,blocking,tokio}`, and
    `erly-global-host-{core,blocking,tokio}` -- twelve scope docs walked,
    template-conformed (ADR-0005 header block, Out-of-scope classified,
    explicit DoD / Performance budget / Runtime stance / Open questions),
    coherently flipped to `Status: ready (v0.1)`. Two deferred-with-trigger
    items sign-off under ADR 0036 (host-crate oracle carve-out:
    deferred-until-harness; landed in this chunk): supervisor-host's
    differential oracle (reclassified from must-build-before-ready) and the
    `substrate.exit` fire-and-forget path (documented as out-of-domain;
    OTP-faithful for `exit/2`, shipped substrates infallible).
    `erly-global-host-core`'s ADR-0008 oracle named "N/A at v0.1" -- HashMap
    state, no wire format. Roadmap at-a-glance table consolidated.
  - **Wave 2 -- DONE.** `erly-code-host-{core,blocking,tokio}` flipped;
    `erly-genserver-core` and `erly-genserver-tokio` flipped (blocking was
    already `ready`). code-host adopted the ADR-0036 deferred-with-trigger
    posture (interim pinning: `StubSubstrate` + bridge integration);
    genserver picked the ADR-0036 N/A posture (callback-dispatch state
    machine, no remote OTP `gen_server` to differential against -- matches
    `global-host-core`'s N/A framing). The tokio sibling gained the
    `handle_node_event` driver-helper subsection to match the blocking
    sibling, mirroring the wave-1 supervisor-host-tokio fix.
  - **Wave 3 -- DONE.** `erly-io-host-{core,blocking,tokio}` and
    `erly-erpc-host-{blocking,tokio}` flipped together; both adopted the
    ADR-0036 "Owns" posture (no codec sibling for the wire shape; the
    realotp tests in the bridge crates ARE the oracle). The io-host-tokio
    realotp test was the missing piece -- mirroring the blocking sibling
    closed the bridge-tier differential gap **and surfaced a real bug**:
    `erly-node-tokio::conn::route_message` silently dropped
    `DistMessage::SendSender` (OTP-25+ plain `!` sends via
    `DFLAG_SEND_SENDER`). Fixed in the same commit; blocking sibling
    already had parity. The erpc-host scope doc's historical
    `## Substrate seam retrofit (ADR 0035)` block moved to `by-design.md`
    per the route-to-natural-docs discipline.
  - **Wave 4 (polish) -- DONE.** `erly-genserver-blocking` brought into
    ADR-0005 template conformance (Status header in canonical form;
    What/Runtime/DoD/Open-questions/Test-strategy sections added;
    `handle_node_event` free function gained a `### Free-function driver
    helper` subsection mirroring the supervisor-host pattern; a garbled
    duplicate paragraph in the prior test listing repaired). No Status
    change (already `ready`). The wave-3 review-fix landed alongside:
    `erly-erpc-host-{blocking,tokio}` had a contradictory
    "deferred-with-trigger" Out-of-scope entry against the "Owns"
    Test-strategy declaration -- deleted; ADR-0036 exemplar table gained
    rows for `erly-genserver-core` (N/A), `erly-io-host-core` (Owns), and
    `erly-erpc-host-{blocking,tokio}` (Owns) so the audit-trail table
    covers every shipped host crate.
  - **Pass complete.** The host-tier readiness sweep is closed; every
    `ready candidate` and `anticipated`-with-shipped-`src/` host crate
    ships at `Status: ready (v0.1)` with ADR-0005-conformant scope docs;
    the ADR-0036 exemplar table reflects every host crate's posture.
  - **Subsequent waves.** Anything else surfaced by the
    `anticipated`-with-`src/` audit. The CI-gate enhancement (cross-check
    `Status: anticipated` against non-stub `src/`) would land here.

- **Dflag-aware outbound link-EXIT (parallel fix for both nodes) -- DONE.**
  `erly-node-blocking::propagate_exit_from_kill`'s remote-pid branch and
  `erly-node-tokio::send_remote_link_exit` now both check
  `entry.dflags.contains(DFlag::ExitPayload)` and send `PayloadExit` /
  plain `Exit` accordingly -- mirroring `send_remote_monitor_down`'s
  existing dflag-aware shape on each node. Mode-B regression tests on
  each node (`link_exit_outbound_uses_payload_exit_when_dflag_set` +
  `_plain_exit_when_dflag_unset`) verified via revert-and-restore that
  they fail on unfixed code with a precise "expected PayloadExit; got
  plain Exit" message. Open Q on `erly-node-tokio.md` removed.

- **Small follow-ups surfaced during the MonitorP/Link chunk.** Grouped
  here because each is too small to earn its own backlog entry; sweep
  together when a forcing function appears.
  - *Stale inbound named-monitor registry entries on both nodes --
    DONE.* Both nodes now match OTP (`dist.c:2405-2408`): an inbound
    `MonitorP` for a name that does not resolve records nothing
    (previously each leaked one HashMap slot per noproc-monitor
    request via an inert `MonitorTarget::Name` entry that was never
    indexed for firing). A `_test_monitor_registry_len` test seam
    plus Mode-B regression tests on each node guard the behaviour;
    both fail with the precise "size 0 -> 1" message on the
    pre-fix code path. The noproc wire-reply itself remains
    deferred -- a separate, larger item with no current consumer
    pull. Reference: `erly-node-blocking::node.rs` MonitorP arm
    Name branch + `tests/unit.rs::inbound_monitor_p_unresolvable_name_records_nothing`;
    `erly-node-tokio::src/conn.rs` ditto +
    `tests/mode_bc.rs::mode_b_inbound_monitor_p_unresolvable_name_records_nothing`.
  - *Inbound `DistMessage::Link` records on a dead local pid (both
    nodes).* When a peer sends `LINK` and the local `to` pid does not
    exist (or has been terminated), both nodes unconditionally call
    `link_registry.add(from, to)`, leaving an orphan link entry. OTP
    instead replies with an immediate `EXIT(noproc)` signal back to the
    peer's linking pid and records nothing (`erl_proc_sig_queue.c`).
    The leak is bounded by peer link attempts per active connection
    (peer-disconnect cleanup removes them), so the steady-state class
    is smaller than the unfixed monitor case, but the *peer-side*
    consequence is real: the remote linking pid never receives the
    noproc EXIT and the link is silently orphaned on its side. Worth
    folding in alongside an `inbound MonitorP` noproc-reply
    implementation when that lands. Reference:
    `erly-node-blocking::node.rs` DistMessage::Link arm and the tokio
    sibling on `erly-node-tokio::src/conn.rs`.
  - *xtask `check-scope-docs` block-comment edge case.* The test-count
    heuristic now strips `//`-prefixed lines, but block-comment
    occurrences of `#[test]` (e.g. inside `/* ... */`) would still
    inflate. No instances currently in the tree; revisit if any test
    file gains a block-commented `#[test]` reference.
  - *`SystemMessageHandler` fallback narrowed by the `register_name`
    fix -- but no dead branch to delete.* Audit found this is a
    documentation correction, not a code change. The
    `dispatch_reg_send` fall-through to `dispatch_system_message`
    handles two cases: unregistered name (still reachable) and
    registered-but-unsubscribed name (was reachable pre-fix, gone
    post-fix). Both go through the same `else` branch, so there is
    no separate "now-dead" arm to delete. The `SystemMessageHandler`
    remains reachable via three paths: pid-direct sys messages to
    unsubscribed pids (exercised by
    `unit.rs::system_message_suspend_replies_bare_ok`); name-routed
    sys messages to unregistered names (untested but reachable code
    path); and the now-unreachable third case the prior fix closed.
    Deleted test: `realotp.rs::system_message_handler_get_state`.
    No follow-up code action needed; this entry is documenting why
    a previously-claimed cleanup is a no-op.
  - *`unregister_client_pid` client_host teardown leaked a stale
    name->pid mapping -- DONE.* `NodeCore::unregister_client_pid` now
    calls `self.named_processes.unregister_pid(pid)` first so the
    "registered => subscribed" invariant the OTP-fidelity `register_name`
    fix relies on holds across both teardown paths
    (`terminate_local` already did this; `client_host` teardown
    reaches `unregister_client_pid` directly and previously left
    the name entry pointing at the now-dead pid). Tokio has no
    analogous path -- only `terminate_local` reaches teardown there,
    and it already unregisters_pid first.
  - *`register_name` `undefined`-atom rejection -- DONE.* Fourth
    OTP `register/2` rule landed on both nodes plus the stub
    (`NodeError::InvalidName`); pinned by the conformance
    `register_undefined_name_fails` scenario. The rule set now
    matches OTP `register.c::erts_register_name` exactly.
  - *Audit "invariants the recent fixes rely on" for other
    violators -- DONE.* Cross-cutting axis sweep across both nodes
    + `erly-node-substrate` found two real bypasses:
    (i) tokio `NodeCore::demonitor` skipped the
    `name_targeted_by_pid` reverse-index cleanup -- latent leak on
    monitor-by-name then demonitor against a long-lived target
    (no behavioural fault; `monitor_registry.remove` returned
    `None` for the stale ref). Mirrored `remove_inbound_monitor`'s
    cleanup. The blocking node was already correct via its
    `MonitorRegistry` wrapper. (ii) both nodes' `spawn_local_named`
    bypassed `NodeCore::register_name`'s `undefined`-name guard
    AND leaked the allocated pid + mailbox slot on
    `NameAlreadyRegistered` -- both fail-paths now run BEFORE
    allocation. Axis B (`named_processes`) and Axis C
    (`mailbox_manager.unsubscribe`) otherwise clean. New
    `_test_subscribed_pid_count` (tokio) +
    `_test_name_targeted_by_pid_len` (tokio) seams for future
    leak audits.
  - *`subscribe()` overwrites silently on double-subscribe -- DONE.*
    Both nodes' `Node::subscribe` / `subscribe_with_policy` /
    `subscribe_with_options` widened to
    `Result<Mailbox, NodeError>` and reject second-subscribe with
    `Err(NodeError::AlreadySubscribed { pid })`. The gate lives in
    `Core::subscribe*`; the freshly-allocated `spawn_local*` paths
    bypass by construction. Test on each node verifies error shape
    plus that the prior mailbox handle is undisturbed.
  - *Conformance battery `find_name_for_pid` O(N) per
    `register_name`.* Toolbox-scale fine; quadratic for a host
    that registers many children with explicit names (e.g. a
    supervisor with 100 named children -> 100*100/2 = 5000 atom
    compares). Add a `pid -> name` reverse map to
    `NamedProcessRegistry` if anyone surfaces a scaling concern.
    No current consumer.
  - *Conformance battery is one big test (`*_conforms_to_the_substrate_battery`).*
    All 27 pinned scenarios run in `run_all`; first failing
    assertion stops the whole battery. Future ergonomics:
    per-scenario test methods so failures surface individually.
    Bigger refactor -- either macro-based test generation, or
    hand-rolled per-scenario wrappers in each per-node
    `tests/conformance.rs`. Trigger: a chunk where a battery
    failure obscures multiple unrelated regressions.
  - *Conformance battery as a stewardship-tier spec doc.* The
    battery now pins 24 OTP-cited rules cross-substrate; it is the
    de facto OTP-fidelity baseline for `NodeSubstrate`
    implementors (the two nodes + DREAM post-v0.5). Worth
    elevating in `docs/stewardship/` as "the conformance battery
    is the spec; new substrate implementors must pass it."
    Writing task; no forcing function yet (the DREAM bring-up
    will be it).
  - *Periodic audit: scan realotp tests for the false-pass shape --
    DONE.* Full sweep across all 36 realotp test files. Zero new
    false-pass findings; zero `Ok(()) | Err(_)` silent-swallow
    findings. The original `realotp_inbound_monitor.rs` instance was
    the only one and is fixed. The dominant patterns
    (`receive _ -> ok after 60000 -> ok end` keep-alive +
    `wait_for_registered_name`; and the `persistent_term:put` +
    `assert_persistent_term_outcome` sentinel pair) are sound.
    Re-sweep when new realotp test files land in bulk; periodic
    discipline is the right cadence -- no per-commit gate justified.

- **Bridge-tier realotp coverage audit -- DONE (root-cause at the node-
  tokio routing layer).** The premise the audit was originally framed around
  ("blocking sibling has `tests/realotp.rs`, tokio sibling doesn't, recur
  across the fleet") was wrong: only `erly-io-host` had ever shipped a
  blocking realotp test; every other host bridge had no realotp on either
  side (deferred-with-trigger per ADR 0036 awaiting the
  real-OTP-as-client harness shape). The actual silent-drop class lived
  one layer down in `erly-node-tokio::route_message`, the inbound dist
  dispatch every host bridge inherits.

  Findings + fix shipped: HIGH-severity drops of `PayloadExit` (op 24),
  `PayloadExit2` (op 26), `PayloadMonitorPExit` (op 28) -- emitted by
  every default-`DFlag::ExitPayload`-configured OTP peer; every
  `gen_server:call` across nodes, every linked-process death, and every
  remote `exit(LocalPid, Reason)` were silently dropped on the tokio
  side. Plain-variant equivalents (Exit/Exit2/MonitorPExit) for non-
  default-flag peers fixed via the same code paths. `Link` inbound-
  record and `UnlinkId` ack-back also brought to blocking parity.
  Structural fix: the catch-all `_ => {}` replaced with explicit
  per-variant arms each carrying a `// Deferred: ...` comment; the next
  `DistMessage` variant addition cannot silently regress.
  Three realotp regression tests landed at `crates/erly-node-tokio/
  tests/realotp_exit_signals.rs` (Mode-B two-node injection for ops 24 +
  28, real-OTP differential for op 26 via `erlang:exit/2`); these live
  on `erly-node-tokio` directly so every host bridge inherits them.
  `GroupLeader` (op 7) remains the only deferred-with-trigger inbound
  variant; adding it needs a new `NodeEvent::IncomingGroupLeader`
  variant (public API addition) waiting on a real consumer ask.

  The deferred-posture host bridges (file-host, code-host, supervisor-
  host) inherit the routing-layer coverage. Adding per-bridge realotp
  tests now would duplicate the coverage already in place at the right
  layer; their full ADR-0008 oracle still waits on the real-OTP-as-
  client harness per ADR 0036's deferred posture.

  Discipline pointer: `feedback_periodic_cross_cutting_audits` (the
  buildout template propagated the SendSender hole; the structural
  catch-all fix is the durable prevention).

- ~~**`erly-io-lib` consolidation sweep.**~~ **CLOSED as out-of-domain.**
  Workspace-wide survey found six hand-rolled term-formatters
  (`erly-dialect/term_fmt`, `erly-appup/print`,
  `erly-app-resource/print`, `erly-erl-term/print`,
  `erly-core-erlang/print`, `erly-erl-ast/print`); zero candidates for
  delegation. Each formatter has a distinct contract: source-text
  printers target `file:consult/1` round-trips (different audience from
  `io_lib:write`'s shell-output form); domain-specific printers
  intentionally diverge from canonical `~w`/`~p` (dialect-aware Map
  open-brace, lossy Binary summaries, Core Erlang literal segment
  syntax). The three duplicated bigint-decimal helpers across
  dialect/core-erlang/erl-term are <20 LoC each with no cross-crate
  test exposure -- below the 3rd-use bar. `erly-io-lib` remains the
  canonical place for OTP shell output; no other crate is
  silently producing it. The `~p`/`~P` multi-line layout work
  remains a separate engineering item if a consumer surfaces a need.


- ~~**Tokio node: structured `MailboxEvent::GenCall` + `From<MailboxEvent>`.**~~
  **DONE.** `erly-node-tokio` now decodes inbound `'$gen_call'` and
  `{system,...}` messages into structured `MailboxEvent::GenCall` /
  `MailboxEvent::SysCall` variants before mailbox delivery (mirroring
  `erly-node-blocking`), and ships `From<MailboxEvent> for SubstrateEvent` in
  `erly-node-tokio::substrate_event`. The sys-message decode helpers were lifted
  to `erly-node-substrate` (shared by both node siblings). The tokio bridges
  (`erly-file-host-tokio`, `erly-code-host-tokio`) now call
  `SubstrateEvent::from(event)` without re-decoding, symmetric with the blocking
  bridges. `erly-genserver-tokio` added a `GenCall` arm. The `by-design.md`
  asymmetry entry is updated (historical note + dist-peer-only invariant
  preserved).

- **Host-fleet `NodeSubstrate` retrofit -- incomplete and under-tracked
  (DREAM-blocking).** ADR 0034 mandates every host be generic over
  `NodeSubstrate` so a BYO runtime (DREAM) consumes them by implementing the
  trait once. Only part of the fleet got there. Current matrix (verified by
  grepping `NodeSubstrate` in each `*-host-*/src`):
  - **Generic (done):** `erly-erpc-host-{blocking,tokio}`, and the
    `erly-genserver`, `erly-supervisor-host`, `erly-file-host`,
    `erly-code-host`, `erly-pg-host`, `erly-io-host`, and `erly-global-host`
    families (logic in a generic `-core`; the runtime crates are thin
    bridges).
    `code-host` was the first fleet retrofit after `file-host` -- it proved
    the `-core` pattern generalises. `pg-host` was the third (and first
    DREAM-pull-sequenced) -- it proved the `-core` extraction can *reconcile
    divergent runtime behaviour* (the tokio side's full OTP-29
    `data_publisher` peer-broadcast folded into the sans-io core, the blocking
    side's missing peer-broadcast gained), not just lift uniform dispatch.
    `genserver` was the fourth -- `erly-genserver-core` extracted (the
    blocking side was already substrate-generic; only `run_drive_loop` was
    concrete), and the previously-behind `erly-genserver-tokio` reconciled up
    to parity (added `handle_sys`, `SubstrateEvent` routing, `terminate_local`
    init teardown). Shared `classify` + `outcome_from_*` mappers kill
    sync/async reply-mapping drift. `supervisor-host` was the fifth --
    `erly-supervisor-host-core` extracted (a `SupervisorHost<M>` mailbox-
    parameterized core, with **closures lifted out to the bridges** via a
    `next_pending_start` / `apply_start_result` protocol -- the sync vs async
    closure shapes have no shared signature, and the substrate-generic
    `<S>`-method generic also rules out HRTB-typed storage of an async
    `NodeSubstrateGuard<'a>`-bound closure); the previously-behind
    `erly-supervisor-host-tokio` reconciled to full blocking parity in one
    rebuild (added the `Shutdown` enum, `Modules`, `significant`,
    `AutoShutdown`, `SupervisorEvent`, `PendingAwait`, `drive_retries`,
    `request_terminate_child`, `simple_one_for_one` shared-spec semantics,
    and the by-design.md Killed-vs-Exit intercept).
  - **Still concrete `&Node` (need retrofit):** none. `net-kernel-host`
    was deleted as shapeless rather than retrofitted (see below); the
    host-fleet ADR-0034 retrofit is closed.
  - **`global-host` -- DONE.** `erly-global-host-core`
    extracted (sans-io, generic over `NodeSubstrate`); both runtime crates
    are thin bridges (blocking is a re-export -- the blocking node implements
    `NodeSubstrate` directly per ADR 0035; tokio is an async shim acquiring
    `NodeSubstrateGuard` via `Node::substrate().await`). The tokio side had
    drifted to a degraded surface (Atom-only names, no liveness gating, no
    `PidAlreadyRegistered`, non-idempotent unregister) and reconciled up to
    blocking parity in the rebuild. `GlobalHost` holds no per-spec closures,
    so the supervisor-host closure-out protocol did not apply.
  - **`io-host` -- DONE.** `erly-io-host-core` extracted (sans-io, generic
    over `NodeSubstrate`); `-blocking`/`-tokio` are thin bridges. It was the
    clean `-core` candidate (plain-message group-leader host, no gen_call,
    no divergent dispatch) and proved out like `code-host`; the
    blocking-vs-tokio divergence (flat vs deep-iolist/latin1 chardata
    decoding) folded to the OTP-faithful superset in `-core`.
  - **`net-kernel-host` -- DELETED as shapeless.** Both crates were a
    `filter_map(events, NodeEvent::NetKernelQuery -> NetKernelEvent)` with
    no abstraction over the node's already-typed event variant (a 1:1
    copy of `NetKernelQueryKind` with `from` glued on, where `from` was
    already adjacent in the variant). Zero workspace consumers; the
    tokio side was a stub awaiting Mode B/C. Pre-1.0 with no consumers,
    deletion was cheaper than building a carve-out around an empty seam.
    The custom-reply-generation / `allowed/0`-policy host shape -- a
    crate with real responsibility (intercept replies, own policy
    state) -- earns its place on a trigger, not as scaffolding. See
    `docs/by-design.md` "Why isn't there an `erly-net-kernel-host`
    crate?". The seam-extension-vs-ADR-0034-carve-out decision the
    matrix previously owed evaporated with the deletion.
  **Impact + sequencing (DREAM-pull, decided at the DREAM-consumption
  research).** The seam's purpose is to run host *logic* synchronously on a BYO
  scheduler; DREAM is faking that today by wrapping `erly-pg-host-tokio` in a
  tokio task with channel bridges (`dreamvm-host-runtime`), the exact impedance
  the `-core` retrofit removes (see `by-design.md` "What does the `NodeSubstrate`
  seam abstract"). So sequence by DREAM's real pull, not by easiest-first:
  1. **`pg-host` -- DONE.** Extracted `erly-pg-host-core` (sans-io, generic over
     `NodeSubstrate`), folding `pg-host-tokio`'s OTP-29 `data_publisher` +
     legacy peer-broadcast into the sans-io core; `-blocking`/`-tokio` are thin
     bridges. `monitor_named` deleted in favour of `NodeUp`/`NodeDown` peer
     lifecycle; oracle moved to `-core`; two pre-existing OTP-fidelity bugs
     (`leave_many` batching, global subscription snapshots) fixed in passing.
  2. `genserver` **-- DONE.** `erly-genserver-core` extracted (sans-io, generic
     over `NodeSubstrate`); `-blocking`/`-tokio` are thin bridges; tokio
     reconciled to parity. Shared `classify` + `outcome_from_*` mappers prevent
     sync/async drift.
  3. `supervisor-host` **-- DONE.** `erly-supervisor-host-core` extracted as
     a mailbox-parameterized `SupervisorHost<M>` (mailbox-owning host, so the
     `<M>` shape mirrored `pg-host-core`); `-blocking`/`-tokio` are thin
     bridges; tokio reconciled to full blocking parity in one rebuild
     (`AutoShutdown` / `significant`, `SupervisorEvent` / `take_events`,
     `PendingAwait` + `escalate_in_flight`, `drive_retries` /
     `has_pending_retries`, `request_terminate_child`, the `Shutdown` enum,
     `Modules`, `simple_one_for_one` shared-spec semantics, and the
     by-design.md Killed-vs-Exit intercept). User closures live in the
     bridges, not the core (the sync vs async closure shapes share no
     signature; the `<S>`-method generic also rules out HRTB-typed storage of
     an async `NodeSubstrateGuard<'a>`-bound closure). The core exposes a
     `next_pending_start` / `apply_start_result` queue protocol the bridges
     drain.
  4. `io-host` **-- DONE.** See the matrix entry above.
  5. `global-host` **-- DONE this session.** `erly-global-host-core`
     extracted (sans-io, generic over `NodeSubstrate`); blocking is a thin
     re-export, tokio is an async shim acquiring `NodeSubstrateGuard` per
     call. The tokio side had drifted to a degraded surface (Atom-only
     names, no liveness gating, no `PidAlreadyRegistered`, non-idempotent
     unregister); reconciled to blocking parity in the rebuild. See the
     matrix entry above for the rest.
  6. `net-kernel-host` was DELETED as shapeless rather than retrofitted
     (see the matrix entry above). The host-fleet retrofit is closed.
  **Approach:** two shapes are proven -- erpc-style per-crate generic
  (non-generic struct, methods generic over `S`), and the file-host `-core`
  pattern (generic core + thin runtime bridges). Pick per crate; `-core` fits the
  DREAM-consumed hosts (DREAM drives the sync `-core` directly). Mind the
  mailbox-owning-host shape: a host holding a registered pid's mailbox
  parameterizes by the mailbox type `M`, not `S` (see `by-design.md`; the tokio
  guard is transient). Note `genserver` did NOT hit the `<M>` shape -- it is
  free-function based (`dispatch_event`/`apply_outcome` take `&mut S` per call),
  not a struct holding a mailbox. `supervisor-host` DID hit the `<M>` shape
  (struct-based, mailbox-owning) -- mirrored `pg-host-core`'s `PgHost<M>`.
  **Trigger:** closed. The host-fleet ADR-0034 retrofit is complete;
  `net-kernel-host` was deleted as shapeless rather than retrofitted.
  - **`pg-host-core` extraction -- DONE.** `erly-pg-host-core` shipped: the
    full OTP-29 `data_publisher` peer-broadcast folded into a sans-io
    `PgHost<M>` generic over `S: NodeSubstrate<Mailbox = M>` (mailbox type, not
    `S`); group key widened `Atom` -> `Term`; `protocol` + state machine in
    `-core`; the differential oracle moved to `-core` (driven over
    `StubSubstrate`). The seam choice landed as designed: peer lifecycle is
    `SubstrateEvent::NodeUp` (discover) / `NodeDown` (drop peer); the remote-
    named `monitor_named` is deleted (off the seam). `-blocking`/`-tokio` are
    thin bridges; the load-bearing asymmetry is that the blocking node carries
    peer lifecycle on its mailbox (`From<MailboxEvent>`) while the tokio node
    delivers it on the separate `NodeEvent` stream (so the tokio bridge adds a
    `handle_node_event`). `with_substrate` is fallible (`Result`) vs tokio's
    old infallible `with_node` -- the minor pre-1.0 public shift DREAM absorbs.
    Fresh-eyes review fixed two pre-existing tokio bugs in passing (`leave_many`
    batched notification; global subscription snapshots). Three scope docs
    shipped `ready candidate` (the `ready` flip rides the readiness fleet pass).
  - **Settled in passing (the `MonitorTarget::Name` seam question):** named
    monitoring on the seam is *local-only*; remote-named monitoring
    (`{Name, Node}`) is dist-tier, off the seam (off-trait `Node::monitor_named`;
    a VM's own dist layer). Every substrate-generic host monitors by `Pid`, none
    by name. Adding a node to `MonitorTarget::Name` was considered and DECLINED
    (zero-consumer surface). Documented on the type, the trait `monitor` op, and
    `by-design.md`. Not a retrofit task -- closed.

- **`erly-dist-pool-blocking` thread-per-peer re-architecture** (ADR 0030):
  adapter `waker()` + per-peer thread + remove `tick` + add `with_peer` /
  `fan_out` / `poll_events` / `shutdown`. Consumer migration affects
  `erly-cluster-fanout`, `erly-cover-blocking`, `erly-anchor`, possibly
  `erly-node-blocking`. **Trigger:** before promoting the blocking pool to
  `Status: ready`.

- **MSRV CI gate -- DONE.** `cargo xtask check-msrv` parses
  `[workspace.package].rust-version` from the workspace `Cargo.toml`, verifies
  the matching rustup toolchain is installed (exits with a clear `rustup
  toolchain install ...` hint otherwise), and runs `cargo +<msrv> check
  --workspace --exclude xtask`. Wired into `cmd_preflight` as a stage and
  exposed as `just check-msrv`. `xtask` is the single exemption: its
  `cargo_metadata` dep tracks the current stable rustc, and xtask is
  build-time tooling not part of the published surface. ADR 0033 amended
  with a follow-up note recording that the floor is now enforced, not
  asserted.

- **Scheduled deep lattice proptest run -- DONE.** `cmd_preflight_matrix` now
  runs `ERLY_TYPES_PROPTEST_CASES=20000 cargo test -p erly-types --test
  lattice_proptest` as a stage between the canonical preflight and the
  per-row live OTP tests; ~18s wall-clock on a typical dev machine.
  The default 4096-case run remains in `just preflight`; the 20000-case
  override is the periodic deep coverage the ADR-0008-N/A lattice earns
  in lieu of an OTP differential.

- **DREAM coordination (post-tokio-retrofit).** The retrofit deleted the
  `SpawnHandler` / `SpawnDecision` / `NodeReplyHandle` /
  `NodeConfig::spawn_handler` public API. DREAM consumes `erly-pg-host-tokio`
  on `erly_node_tokio::Node`, which uses only `SendTarget` (un-forked,
  source-compatible) and is unaffected. A future DREAM prototype that hosts an
  erpc/spawn path on the tokio node adopts the event model
  (`Node::reply_spawn_request` / `Node::substrate()` + `NodeSubstrate`), not
  the deleted handler install.

## Known bugs (latent)

- **`NodeDownReason::SendNetTickFailed` flattens its transport error.**
  Surfaced in the 2026-06-03 audit round (`dist-pool-blocking` F-0002),
  deferred during that close. The variant is `Copy` and used in ~30
  call sites across `erly-erldist` / `erly-dist-pool-*` / `erly-rpc` /
  `erly-cluster`. Widening it to carry the typed source loses `Copy`
  and ripples through `erly-erldist::signal_closed_or_err`, which today
  returns the event batch via `Ok(events)` and discards the
  `DriverError` before it reaches the pool. Resilience.md gap (typed
  source flattened to a unit variant); revisit as a coordinated
  `Copy`-removal sweep + driver lift, OR widen `NodeDownReason` /
  `PeerDownReason` independently if `Copy` is dropped for unrelated
  reasons (no current ergonomic cost is documented as load-bearing).
  Documented Deferred entry in `docs/crates/erly-dist-pool-blocking.md`.

- **`erly-erpc-host-tokio` reply channel is `mpsc::unbounded`, so a
  producer outpacing the consumer grows memory unbounded.** Surfaced
  in the 2026-06-03 audit (F-0002) under the "channel-full back-signal"
  framing; the audit's specific framing didn't apply (no `Full` case
  on unbounded channels), but the underlying back-pressure concern is
  real. The blocking sibling uses `crossbeam::bounded` and blocks until
  space is available -- different shape, no growth. Latent; revisit
  when a deployment shape calls for bounded back-pressure on the
  tokio adapter (typically: high-fanout erpc producers, slow consumer).

- **`erly-supervisor-host-core::apply_start_outcome` Temporary branch
  has no natural trigger path.** The branch at host.rs:597-598 is
  defensive: temporary children don't enter `pending_starts` via
  normal flow (they aren't restarted), so a Temporary spec reaching
  `apply_start_outcome(idx, Ok(Ignored))` is by construction
  unreachable. The natural Temporary + Ignored path is via
  `register_ignored_child` which IS tested. The fresh-eyes review
  on 2026-06-03 caught a misnamed test claiming to cover the branch;
  test was renamed (the rename is honest; the branch is still
  uncovered). Either delete the branch pre-1.0 (simplicity.md dead-
  code rule) or add a `pub(crate)` test seam to exercise it. Defer
  to the next time this code is opened.

- **`Status::Pending` semantic-meaning sweep across the
  RPC-using fleet.** The `erly-anchor` F-0003 fix replaced
  `AnchorError::Rpc(Status::Pending)` with a dedicated
  `AnchorError::Timeout { call }` because after a deadline fires
  and `rpc.cancel()` runs, the entry is a `Cancelled` tombstone --
  matching `Status::Pending` against a dead entry tells the
  caller "still in flight" when it isn't. The same shape may
  exist in every other crate that consumes `erly_rpc::Status` in
  a drive loop: today that's `erly-cluster` (3 sites in `lib.rs`),
  `erly-cluster-tokio` (2 sites in `client.rs`), `erly-cluster-fanout`
  (1 site in `session.rs`), `erly-fprof-tokio` (1 site in
  `client.rs`), and `erly-anchor` itself still matches at
  `anchor.rs:473` (likely the pre-timeout-cancel branch, which is
  fine). Per `feedback_review_grep_for_antipattern`, sweep the
  siblings when an antipattern surfaces in one. Each site needs
  one-question analysis: does this match see a `Status::Pending`
  only on still-in-flight calls (correct), or can it see one on a
  just-cancelled-by-timeout entry (lying)? Defer until a real
  consumer hits the wrong-status, or pick up as a one-axis
  periodic-audit sweep.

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

- **`erly-node-blocking` drive loops never poll node events, so node-level
  peer lifecycle never reaches a mailbox-only consumer.**
  RESOLVED -- fix: added `Node::poll` to `run_drive_loop` in
  `erly-genserver-blocking` and added `handle_node_event` free-function helpers
  to both `erly-genserver-blocking` and `erly-supervisor-host-blocking`,
  mirroring the `pg-host-blocking` pattern. `SubstrateEvent::NodeUp` /
  `NodeDown` dispatch arms are now reachable through the blocking convenience
  drivers.

- ~~**`erly-node-tokio` has no awaitable node-event signal, so a tokio host
  that needs BOTH mailbox messages and node events promptly must poll on a
  tick.**~~ **RESOLVED.** `Node::pending_events_notified()` (`Arc<Notify>`
  woken at every `pending_events.push_back` call) was added to
  `erly-node-tokio`; consumers `select!` over mailbox + `notified()` with no
  polling. `erly-genserver-tokio` drive loop, `erly-pg-host-tokio` and
  `erly-supervisor-host-tokio` doc sketches updated; `handle_node_event`
  added to `erly-genserver-tokio` and `erly-supervisor-host-tokio` (symmetric
  to their blocking siblings). `erly-erpc-host-tokio` doc sketch updated.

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
- **`erly-supervisor-host-{core,blocking,tokio}`:** buildout to `ready`. All
  three currently `ready candidate`; behaviour must-builds and the ADR-0034
  retrofit landed. Remaining gates: (a) the ADR-0008 differential oracle
  vs OTP `supervisor` (lives on `-core`, exercised across both bridges);
  (b) the ADR-0005 readiness walk per crate; (c) **decide how
  `substrate.exit` failures should propagate from `pump_next` /
  `escalate_in_flight`** -- currently `let _ = substrate.exit(...)`
  (fire-and-forget per OTP's `exit/2` semantics, which is correct for
  "target gone" but discards "substrate machinery broke"); the bridges'
  `drive_pending` would then spin via `DRIVE_SLICE` timeouts forever.
  Reachable only for foreign substrates (the shipped nodes are infallible
  here); propagating Err would let `drive_pending` bail rather than spin.
  Recommend during the readiness walk: a new `SupervisorHostError::Substrate`-
  surfacing variant from these paths, or a documented design decision that
  the discard is intentional. Detail:
  `docs/crates/erly-supervisor-host-core.md`,
  `docs/crates/erly-supervisor-host-blocking.md`,
  `docs/crates/erly-supervisor-host-tokio.md`.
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
