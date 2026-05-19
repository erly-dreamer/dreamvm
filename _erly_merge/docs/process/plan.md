# rizer plan

The rolling-resolution plan. Detail decreases with distance from
*Now*. Past items are pruned; the doc is forward-looking.

Target: <=250 lines. Far-term sections stay short by design --
detail in *Eventually* is a smell. The budget guards against
dumping-ground use; losing genuinely useful detail to make a
number is the wrong trade.

See `loop.md` for how to update this file.

## Update protocol

- *Now* is **only** in-progress work plus the immediately-next
  item. Not a running history of the phase. Once a chunk reaches
  DoD, its narrative moves to *Last completed*.
- *Last completed* is **capped at one item** and overwritten
  on each chunk completion -- not appended to. The git log is
  the canonical history; this section is just the most-recent
  hand-off for an agent picking up cold.
- A "chunk" is the DoD-reaching unit, not the commit -- a
  buildout that ships across buildout + review-fix +
  status-flip commits is one chunk; replace *Last completed*
  when the chunk lands, not after each commit within it.
- Items move *into* *Now* from *Up next* when work begins.
- *Recent discoveries* gets distilled and emptied at each loop
  step. A non-empty discoveries section after a commit means the
  loop was not followed.
- *Eventually* mostly points at the roadmap; do not duplicate
  the roadmap here.
- Per-crate detail belongs in `docs/crates/<name>.md`; this doc
  names work-units and cross-references the scope docs.

## Now

**Pre-Wave-5 cleanup chunk.** A cluster of focused work that
should land before `rizer-cover-live`. Each item is small and
independent; sequence in whatever order works:

- **Simultaneous-connect tiebreak fix.** v0.1 is strictly
  wrong against strict peers: OTP's tiebreak is lexicographic
  on node-name atom (`net_kernel.erl:1500-1542`); on the
  receiver of `accept_pending` with an existing pending
  connection, `MyNode > Node` rejects the inbound with
  `nok_pending` -- otherwise the inbound displaces the
  pending owner and replies `ok_pending` (wire
  `ok_simultaneous` per `dist_util.erl:336`). v0.1's "second
  arrival displaces first" gets the displaces-pending case
  half-right (does displace) but emits the wrong wire status
  and never recognises `ok_simultaneous` on outbound. Touches
  rizer-erldist + rizer-erldist-blocking + rizer-node;
  closes Open Q 5 in `rizer-node.md`.
- **`rpc:block_call` reachability on `dispatch_rex`.**
  `try_decode_rpc_call` in rizer-node matches only the
  `{call, M, F, A, GL}` shape; `rpc:block_call/5` sends
  `{block_call, M, F, A, GL}` via the same `gen_server:call`
  to rex (`rpc.erl:201, 531-535, 565-575`) and is silently
  dropped today. One extra atom-match in the decoder; one
  realotp test exercising the path; doc the reachability in
  the responder section.
- **Wishlist follow-up cleanups (1-4 from *Up next*).**
  Realotp tests for the destructive verbs in `rizer-sys-live`
  + `rizer-supervisor-live`; chained-`compile_and_load`
  self-test in `rizer-otp-harness`; `rizer-eprof-live` ->
  `rizer-file` dep migration (deletes a duplicate
  `file:read_file/1` decoder); `LocalCaller` construction
  alignment in `OtpFixture::compile_and_load`. Each is one
  file's worth of churn; bundle or sequence as suits.
- **Sibling-flake `try_with_retry` adoption (opportunistic).**
  Per the design-note finding, no new helper -- use
  `try_with_retry` directly. Wrap
  `link_across_nodes_delivers_exit` and
  `trap_exit_delivers_exit_event` (rizer-node) and any
  flaking tests in `rizer-trace-live` when the next flake
  signature confirms parallel-load timing, not a real bug.
  Stewardship-doc paragraph in
  `docs/stewardship/test-discipline.md` captures the
  pattern.

After this chunk: Wave 5 (`rizer-cover-live`).

## Last completed

**rizer-node Open Q research + synthesis pass.** Walked the
nineteen Open Qs in `rizer-node.md` against OTP 28 source.
Pruned six resolved entries (Q4 SpawnHandler, Q7 MailboxConfig,
Q8 overflow diagnostics, Q11 strict init_connect_ack moved to
*Notes on design choices* with the verifying OTP cites, Q14
alias-reply bug whose bit-pattern detail lives in
`docs/upstream-footguns.md`, Q17 RemoteName-over-inbound which
turned out not to be a bug -- regression test
`outbound_reg_send_over_inbound_connection` shipped). Q5
**rewritten from scratch**: the premise "expose the dist
controller pid" was wrong -- OTP's controller is a `port()`,
not a pid, not addressable from the peer side. Q6 (simultaneous
connect) discovered to be a **real bug** rather than just an
Open Q -- promoted to *Now* as a concrete chunk. Q18
(`process_info` via `spawn_request`) sharpened: the previous
framing of "small built-in pre-recognizer + reply via spawn
machinery" was wrong about the wire mechanism -- `erpc:call`
reads the value out of a monitor `DOWN` reason via
`{Ref, return, Value}`, not a value-bearing `spawn_reply`, so
the hook crosses into the monitor / link signal layer. Other
Qs (Q1, Q3, Q9, Q10, Q12, Q13) tightened with concrete OTP
cites and engineering-bounded triggers. One scope-doc
correction landed alongside: the `process_info` responder
reachability caveat now covers `rpc:block_call` too (still
silently dropped today; promoted to *Now*).

**Realotp test residuals (post-Wave-4 cleanups).** Both
post-Wave-4 audit follow-ups closed:

- `process_info_responder_supported_key` re-enabled. The
  test's `#[ignore]` comment misattributed the blocker (claimed
  rex `features_request` prelude); the actual root cause is
  that modern OTP `rpc:call` delegates to `erpc:call` which
  uses `spawn_request`, not rex -- the rex responder is
  unreachable via `rpc:call` on OTP 25+. Rewrote the fixture
  script to use `gen_server:call({rex, OurNode}, {call, M, F,
  A, GL})` directly, which is the wire shape `dispatch_rex`
  expects; passed inline as a spawn arg to avoid depending on
  outbound REG_SEND. Scope-doc reachability claim
  (`docs/crates/rizer-node.md` *process_info responder
  semantics*) trimmed to match reality. Two new Open Qs in
  rizer-node.md: `Node::send(RemoteName)` apparently fails
  over peer-initiated (inbound) connections (surfaced during
  the test rewrite, not diagnosed); responder reachability
  via `spawn_request`/`SpawnHandler` for modern-rpc clients
  is deferred.
- `mailbox_exit_noconnection_on_fixture_kill` no longer flakes
  under workspace-parallel load. Wrapped the entire set-up +
  observe sequence in `try_with_retry` with a retry-any-error
  classifier and three attempts. Verified stable across ten
  full-crate runs (was flaking ~1 in 8 before).

**ADR 0025: `with_node` placement resolved.** The deferred
implementation question from ADR 0024 closes with option 3
(Node owns the entry points). `Rpc::with_node(&Node, ...)`
and the 15 anticipated `XLive::with_node(&Node, ...)`
constructors are rewritten across all 22 affected scope docs
as `Node::start_rpc` / `Node::start_X_live` -- methods on
`rizer-node` (layer 7) that take a downward dep on each
client crate. Option 1 (feature-gated dep) was dead on
arrival: Cargo cycle (`rizer-node` already deps `rizer-rpc`)
plus layer-rule violation regardless of feature gating.
Option 2 (sibling `rizer-X-live-node` adapter crate per
family) was rejected under the CLAUDE.md shapeless-new-crates
non-goal -- ~16 thin single-file constructor-shim crates with
no independent responsibility, no oracle, no consumer profile
distinct from the underlying `-live` crate. ADR 0025 carries
the decision and rationale; the scope-doc sweep updated 22
files (rizer-rpc.md, rizer-node.md, 20 -live scope docs
including the four not-yet-landed ones). No code change yet;
the actual `Node::start_X` surface lands when the first
Node-hosted consumer (the rizer-tools project's multi-family
RPC wishlist entry) asks for it.

**Post-Wave-4 bug fix + audit pass.** The
`reply_gen_call` alias-path delivery bug (scope-doc Open
Q 14) is closed: `rizer-symbols::Ref::new` stripped trailing
zero ids, corrupting OTP's 5-word alias-pid-refs (where
`refn[3] | (refn[4] << 32)` encodes the alias-owner pid as a
64-bit value, with `refn[4] = 0` for small pids). OTP's
`erts_pid_ref_lookup` rejects refs whose `len !=
ERTS_PID_REF_NUMBERS` (5 on 64-bit); the message dropped
silently. Fix: preserve `ids.len()` exactly. Also found and
fixed during the investigation: `classify_system_message`
only matched tuple-shaped requests but `sys.erl`'s bare-atom
shapes (get_state, get_status, resume, suspend) didn't
route; `wait_for_registered_name(_, Duration::from_millis(0))`
always returns false (latent harness bug, partial fix
applied). 11 realotp tests pass live by default; 1 ignored
(process_info / rex features_request gap); 1 known flake.

The audit pass that preceded the bug fix walked the ADR-0005
release-readiness checklist (which had been skipped before
the Status flip), caught Public surface drift the self-walk
missed (the dispatched fresh-eyes review found a phantom
`NodeConfig.tls` field, a phantom `EpmdRegistrationFailed`
variant, the `BindFailed` field name, and fake dependencies),
reconciled DoD bullets honestly, added Open questions 14-16
with explicit triggers, deleted 10 chunk-4 in-process TCP
unit tests superseded by realotp coverage, dropped `#[ignore]`
from the realotp suite, and added a `thiserror` `source`
field-detection entry to `docs/upstream-footguns.md`.

**Wave 4: `rizer-node` Mode B + Mode C.** Five chunks across
the full crate buildout (scaffold + lifecycle + message-plane
+ handlers + realotp). Status flipped to `ready (v0.1)` with
Open questions 14-16 documenting bounded gaps.


## Up next

### Foundation buildout, Wave 5

Waves 1-4 done. Remaining capstone is `rizer-cover-live` plus
the wishlist-sweep follow-ups that benefit from rizer-node now
existing as a consumer.

**Deferred wishlist-sweep follow-ups.** Trivially-actionable
items (sys/supervisor destructive realotp tests, chained
`compile_and_load` self-test, eprof-live -> rizer-file dep
migration, `LocalCaller` alignment in
`OtpFixture::compile_and_load`) are bundled into the
pre-Wave-5 cleanup chunk in *Now*. Two items remain genuinely
deferred:

- **Anchor-backed safe-destructive-verb wrapper.** The
  destructive verbs (`suspend`, `terminate_child`, `purge`)
  have no built-in dead-man's-switch -- if the caller dies
  the peer stays in the half-mutated state. The `rizer-anchor`
  linked-anchor pattern is the missing piece; candidate scope
  on `rizer-anchor` or as a sibling crate.
- **`supervisor:start_child/2`.** The one un-shipped
  supervisor mutating verb. Trigger: typed `ChildSpec`
  decoding earns its place (a consumer profile that
  pattern-matches spec fields rather than passing raw `Term`).

**Eprof / fprof `#[ignore]` reverification.** The diagnostic
comments on the eprof / fprof realotp ignores
(`crates/rizer-eprof-live/tests/realotp.rs:232`,
`crates/rizer-fprof-live/tests/realotp.rs:64,97,128`) name
specific OTP mechanics ("`io:format` dual-write to default
group_leader blocking on `user_drv` on `-noshell` nodes").
The process_info case showed how a confident `#[ignore]`
comment can be load-bearing-wrong. Reverify against OTP 28
before 1.0; small soak chunk.

**Wave 5: Live-coverage capstone.** `rizer-cover-live` composes
all prior waves: existing `rizer-cover` codec plus `rizer-rpc`
(BIF calls), `rizer-erl-rewrite` (form-patch path),
`rizer-anchor` (cleanup-on-disconnect), `rizer-dist-pool` +
`rizer-cluster-fanout` (fleet-wide surveys), widened `rizer-
cluster`. Single-crate lifecycle-oriented; ADR 0017's sans-io /
`-live` split does not apply (codec lives in `rizer-cover`).

Cross-wave first steps (workspace `Cargo.toml` additions, xtask
`layer_map`, `rizer-companion-beams` crate scaffold with the
`gen-companion-beams` / `check-companion-beams` xtask targets,
oracle probes, harness extensions, multi-OTP CI matrix)
detailed in `docs/design/02-roadmap.md` "First steps" section.

### Other active threads (parked behind the buildout)

- **`rizer-elixir-quoted` + `rizer-elixir-dbgi` buildout.** Two
  scope docs landed in the Elixir-AST design pass. Both remain
  `anticipated` and land when the foundation buildout creates
  breathing room. Scope: `docs/crates/rizer-elixir-quoted.md`,
  `docs/crates/rizer-elixir-dbgi.md`.
- **Phase 9.5 sequence.** Nine ADR-0017 BIF-query pairs +
  three lifecycle wrappers shipped. Two BIFs deferred with
  documented unblock triggers (`supervisor:which_child/2` --
  OTP-28+ only; `net_kernel:nodes_info/0` -- opaque internal
  record). `rizer-crashdump-trigger` parked on peer-crashdump-
  channel design conversation.
- **Multi-OTP fixture infrastructure + CI matrix.** Shared
  helpers landed; adoption opt-in per crate via `--otp <vsn>`
  pattern in `docs/stewardship/multi-otp-fixtures.md`. Drift
  findings accumulated across edoc, behaviours, supervisor,
  exdoc. The deferred multi-version CI matrix (needs
  `.github/workflows/matrix.yml`, a `just preflight-matrix`
  recipe, a per-version `oracles/fixture-compile/` oracle) is
  likely to be promoted by the foundation buildout itself.
- **Serde adoption (ADR 0014).** Shipped on rizer-symbols,
  rizer-crashdump, rizer-etf, rizer-trace-events, plus
  fprof's siblings. Remaining candidates wait for a non-test
  consumer.
- **`rizer-project-probe/gleam_demo` third-party drift.**
  Committed `build/packages/glisten` uses `list.range/2`
  which no longer exists in `gleam_stdlib`; filtered out by
  `check-fixtures-compile` today. Needs an upstream-version-
  pinned regeneration pass eventually. Not blocking.

## Recent discoveries

(empty -- distilled to scope docs + stewardship after the
TlsConfig refactor + driver-extract chunk; the foundation-tier
realotp `rex`-readiness race is now absorbed by an inline
5-attempt retry loop in both `rizer-erldist-blocking` and
`rizer-erldist-tls-blocking` realotp tests.)

## Eventually

Phases 7-11 of `docs/design/02-roadmap.md`. Detail there, not
here. Pull items into *Now* as they come into view.

## End state

`rizer` is "as far as we want to take it" when the foundations
have proved solid through real use, the applications worth
building exist (cluster explorer, HCR safety, possibly more),
and the maintenance burden is sustainable. There is no formal
finish line; the maintainer declares done. Until then, the loop
runs.

## Open questions

- **First foundation crate to hit 1.0.** `rizer-etf` is the
  confirmed leading candidate (exercised without surface gaps
  across phases 3, 6, and 7). Trigger: a consumer that wants
  the SemVer / Hyrum's Law contract ADR 0007 names. Revisit
  when one appears.
- **Foundation-buildout open questions.** `rizer-dist-pool`
  parallel fan-out trigger (which workload makes the benchmark
  fair) remains the only load-bearing one. `rizer-node` Mode C
  concurrency is resolved per ADR 0023 (consumer-controlled
  deferred replies; rizer-node owns no executor). `rizer_companion`
  deployment is resolved: bundled `.beam` matrix per peer-OTP
  major via `rizer-companion-beams`, with rebar3 / mix.exs `.erl`
  publication for consumers who want the source path.
- **`LowLevelInstruction` consolidation.** rizer-relup defines
  a strict-subset enum; rizer-appup defines a unified enum.
  Reconciliation earns its place when rizer-hcr-safety confirms
  which representation consumers prefer.
- **`DistEvent::Closed` reason payload + post-handshake error
  consolidation.** Today `Closed` is payload-free; consumers
  call `Adapter::poll` again to get the reason. A
  `Closed { reason: ClosedReason }` variant would surface the
  reason at event-emission time AND collapse the per-shape
  `DistBlockingError` post-handshake variants. ADR-tier API
  change; earns its place when a consumer pattern surfaces
  that matches on specific channel-down variants frequently
  enough that variant-count surface is friction. Touches
  rizer-erldist, rizer-erldist-blocking, rizer-rpc, harness
  mock, plus phase-9.5 live wrappers' `NodeDown` variants.
  Third data point landed with the anchor buildout:
  `drive_install_pending` silently discards the adapter `Err`
  into `OrphanedInstall { DisconnectFired }` because there is
  no typed-source slot to carry it.
- **rizer-spec-diff per-position consumer-facing data.** Lands
  when `rizer-types` provides typed-lattice support. Detail in
  `docs/crates/rizer-spec-diff.md`.
- **`rizer-logger-events` shape.** Candidate phase-9 crate for
  parsing OTP `logger` event maps + SASL reports + legacy
  `error_logger` formats. Earns its place when the boundary is
  settled; add to roadmap once the scope is named.
- **erldist oracle residual variance in 4 scenarios.** The four
  non-deterministic oracle scenarios are a known deferred item.
  Detail in `docs/crates/rizer-erldist.md` Open Q8 and
  `crates/xtask/src/oracle/erldist_canon.rs`.
Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.
