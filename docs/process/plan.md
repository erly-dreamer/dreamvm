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

**S0 -- v0.5 scope-doc + reconciliation chunk (doc-only + one additive
xtask edit).** Lay the v0.5 foundation: four new scope docs
(`dreamvm-application`, `dreamvm-config`, `dreamvm-logging`,
`dreamvm-host-runtime`), the runtime-code-path ADR (0010), layer-map
entries for the new crates, a roadmap reconciliation (Tier 2 JIT +
ThroughputPolicy -> v0.6; cold-start <100ms target), stale-doc fixes
(bootstrap current-state; the distribution/node "erly acceptor bug"
deferral reason -- the acceptor ships in erly), and this v0.5 chunk
list ported into the plan.

DoD: four scope docs at `Status: in progress` matching the template;
ADR 0010 + README index entry; layer_map entries present and correct;
roadmap reconciled (table + v0.5/v0.6 sections); stale docs corrected;
plan ports the chunk list. Gates: `cargo fmt --check`, `cargo build -p
xtask`, `cargo xtask check-layers` green. Doc-only otherwise; no
preflight needed.

## v0.5 chunk list

The headline acceptance test: a 3-node DREAM cluster runs Phoenix
LiveView with PubSub + Presence cross-node, TLS, hot code reload, and
crash handling. Canonical milestone arc: `docs/design/02-roadmap.md`.
Per-chunk detail lives in the named scope docs (ADR 0005); this list
names the work and points at the doc, it does not inline scope detail.

Dependency-ordered; up to 4 worktree-isolated agents where deps allow,
sequential for chunks that cargo-build the workspace.

- **S0** (Now) -- this chunk. Scope docs + ADR 0010 + reconciliation.
- **W0** -- new-crate stubs + workspace deps (`tracing`,
  `tracing-subscriber`, `ciborium`, `toml`) ahead of the A-burst.
- **ERLY-1** (PAUSED) -- pg cross-node peer-broadcast in
  `erly-pg-host-tokio`. Another agent is active in erly; awaiting user
  go-ahead. Highest-risk dependency; do early once unpaused.
- **ERLY-2** (PAUSED) -- bignum disasm: expose raw bignum bytes from
  `erly-beam-disasm` for `Repr::BigInt` promotion. Awaiting go-ahead.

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
- **C6** -- `dreamvm-host-runtime` adapter; depends on ERLY-1 + C3.
  See `docs/crates/dreamvm-host-runtime.md`.
- **C7** -- pg host-side scope server + peer-broadcast wiring + local
  pg BIFs; depends on C6 + C4. See `docs/crates/dreamvm-bif-pg.md`.

D-tier (code loading + reload):
- **D1** -- runtime code search path + on-disk lazy loading +
  precedence + acceptance-app provisioning recipe (ADR 0010).
  *Consume* erly's artifact parsers (`erly-config` for sys.config/
  vm.args, `erly-app-resource` for `.app`, `erly-boot-script` for
  `.boot`) rather than reimplement; migrate the existing hand-rolled
  `boot.rs` parser onto `erly-boot-script`. See
  `docs/crates/dreamvm-code-server.md`.
- **D2** -- cross-node hot reload 2PC (layer-9 coordinator); depends
  on C2 + C3.
- **D3** -- canary routing + rollback; LiveView-sessions-survive bar.

K-tier:
- **K1** -- reduction-accounting sub-project as one unit (per-BIF
  costs, fcalls carry-forward, GC charge, BIF trapping convention,
  JIT fcalls decrement; folds the long-HO-BIF/`apply_fun` trampoline
  + closure-recursion cap).

G-tier (headline):
- **G1** -- 3-OS-process acceptance harness (`just acceptance`).
- **G2** -- smoke-test personas before declaring ready.

Z/H-tier (cross-cutting + release):
- **H1** -- hygiene (`InterpError::UnsupportedInstruction { name }` +
  v0.5-pickup mechanicals + SASL report-shape audit).
- **Z1** -- CLI growth (daemon/node-runner, `cluster`/`crashdump`
  subcommands, `dream.toml` loading, banner).
- **Z2** -- CBOR crashdump writer (`dreamvm-logging`) + reader.
- **Z3** -- differential oracle coverage pass (ADR 0008).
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
  confirm during D2.
- OTP 28.3 -> 29 coordination with erly (DREAM bumps deliberately).
- Oracle generators as true regenerators vs spot-checkers -- deferred
  ADR-0008 decision; no forcing function this milestone.
