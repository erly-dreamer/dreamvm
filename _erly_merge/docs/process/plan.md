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

**Buildout campaign in flight: three pullable-now crates, then the parked
wishlist (OTP-29 adoption excluded).** Order by dependency:
`rizer-beam-disasm` (DONE, ready) -> **`rizer-cover-report` (next)** ->
`rizer-cluster-live`. Then work the parked threads below (each
deferred-with-trigger; the maintainer asked to attempt them all bar OTP-29).
Stop and fix any bug / design issue surfaced along the way.

**Next: `rizer-cover-report`.** Pure consumer of `rizer-cover-live`'s
`CoverageSnapshot` and `rizer-cover`'s on-disk `CoverData`; renders to lcov /
cobertura / coveralls JSON / HTML. No live-node dep, oracle-light
(well-specified target formats). Scope doc first (ADR 0005), then buildout +
fresh-eyes review + status flip.

---

**The prior campaign is complete.** It shipped, in
order: the rizer-erldist honesty chunk, rizer-rpc-live (base + 17-crate
migration), rizer-childspec, `supervisor:start_child/2`, the encode-direction
differential oracle (#18), the anchor-backed safe-destructive-verb primitive
(#19 -- `Anchor::dismiss`), and the hcr-safety supervisor-child-spec-module
finding (#21). Plus two cleanups: the handshake `fail_closed` dedup and the
removal of the unverifiable `api_funs`/`ApiSurface` from rizer-app-resource (no
provenance in OTP-29 / rebar3 / relx / ecosystem; the cited `xref_parser.erl`
does not exist -- dropped per no-fabrication, routes via `other` if it ever
appears).

**Next:** pull from the roadmap or the re-verified parked threads below. The
parked items are all deferred-with-trigger (none triggered this session) -- see
their entries for the unblock condition.

Excluded by the maintainer: the OTP-29 adoption pass.

## Last completed

**rizer-beam-disasm -- BEAM Code-chunk disassembler (ready v0.1).** Decodes
the one structural chunk `rizer-beam-format` left raw: the generic
instruction stream (opcode table from `genop.tab` 1-184; full compact-term
operand decode incl. all extended tags; FunT decode; function chunking),
with operands resolved against the atom / import / literal / string / lambda
/ line tables. Faithful wire-order operands (rich `Operand` enum) rather than
`beam_disasm`'s per-instruction tuple regrouping; the ADR-0008 differential
oracle vs `beam_disasm:file/1` owns the mapping between the two models (266
instructions across two `+debug_info` corpus modules). Reviewed; review-fix
added `bs_create_bin` string-segment resolution (tightening the oracle),
fail-loud on a stray pre-`func_info` instruction, and `SourceLocation`
export. **Bug found and fixed along the way:** `rizer-beam-format`'s `Line`
decoder rejected wire file index 0 (the module source) as malformed -- it
would have failed to decode the `Line` chunk of essentially any normal
module; the existing fixtures hid it. Now modelled as
`LineFile::{Source, Named}`; two flipped regression tests; footgun documented.

**hcr-safety supervisor-child-spec-module finding (#21).** Unblocked now that
rizer-childspec exists. Mirrors Slice 1 (`ApplicationCallbackModuleUpgraded`):
a `Risky` `SupervisorChildModuleUpgraded { supervisor, module, via }` finding
fires when the module under upgrade is named in a supervisor's child spec --
as a child's start MFA module or in its `modules` list. New optional input
`HcrSafetyInput::supervisor_child_specs: Option<&[SupervisorModuleSpecs]>`
(consumer extracts via `rizer_childspec::extract_child_specs` per supervisor
module); absent -> `CheckSkippedMissingInput`. Conservative: `Resolved::Unknown`
and `Modules::Dynamic` never match. Dedup keyed on `(supervisor, via)` --
distinct supervisors are never collapsed. Reviewed; review-fix added the
distinct-supervisor + missing-input-label tests.

**Anchor-backed safe-destructive-verb primitive: `Anchor::dismiss` (#19).**
Resolved rizer-anchor Open Q4. The dead-man's-switch primitive already existed
(`Anchor` + `CleanupAction::Apply` reverts run on `{nodedown,_}`); the missing
piece was a way to terminate the anchor WITHOUT running its actions -- the
graceful-completion path for asymmetric destructive verbs (e.g.
`supervisor:start_child`: success keeps the child, caller-death reverts). Added
the native `dismiss_anchor` companion protocol op (vsn 3->4, beams regenerated
for OTP 26/27/28), `Anchor::dismiss(self, timeout)` mirroring `cleanup_now`, and
a "Recipe: anchor-guarded destructive verbs" documenting both the symmetric
(`suspend`->`resume`, use `cleanup_now`) and asymmetric (use `dismiss`) patterns.
Symmetric verbs need no new code -- `cleanup_now` already runs the revert.
Mock + realotp tests (realotp proves dismiss leaves the action un-run). No new
crate (the primitive belongs on rizer-anchor; a wrapper crate would overlap).

**Encode-direction differential oracle (rizer-erldist + rizer-rpc) (#18).**
Closed the ADR-0008 decode-only gap. erldist: `erldist_encoder_matches_otp_wire_bytes`
re-encodes each post-handshake `'p'` frame OTP emitted and byte-compares against
OTP's bytes (byte-faithful across RegSend / MonitorP / SpawnRequest; `'D'`
atom-cache path deferred -- run-dependent slot assignment). rpc:
`our_rpc_envelope_matches_otp_wire_bytes` canonicalises Pid/Ref identities and
byte-compares `Rpc::call`/`cast`/`server_call`/`erpc_call` envelopes through the
same encoder. The byte-compare surfaced and handled three findings: rizer-rpc
emits a 3-word ordinary alias ref where OTP's `gen_server:call` uses a 5-word
pid-reference (documented + pinned, deferred fidelity gap -- functionally
correct as caller; rpc Open Q6); GL-defaults-to-self is by-design; and a
server_call test-input bug the loose structural assertion masked (fixed). op-37
committed-fixture scenario deferred with engineering reason (decode + encode
already live-validated via rizer-node realotp; erldist Open Q11). Also did the
flagged handshake double-`DistError` dedup (-147 lines, fail_closed helper).

The prior completions (git log): `supervisor:start_child/2` (codec + live verb),
rizer-childspec (static supervisor child-spec extractor over cerl), rizer-rpc-live
(base + 17-crate migration), the rizer-erldist honesty chunk.

## Up next

The one remaining wishlist item is in *Now* (hcr-safety child-spec wiring
#21). Nothing else is queued ahead of it.

### Other active threads (parked behind the buildout)

- **Deferral-discipline scrub -- DONE; periodic cross-cutting audit --
  ESTABLISHED.** The scrub sharpened `scope-and-completeness.md` /
  `simplicity.md` / `AGENTS.md` (shape-uncertainty is an explicit
  non-blocker) and reclassified every in-domain costume; the standing
  follow-up is `docs/process/periodic-audit.md` (maintainer-triggered,
  not wired into the loop; axis 1's ready/must-build half is now
  CI-enforced by `check-roadmap-status`). Honest deferrals kept with
  real blockers: `-live` async loop (`rizer-erldist-tokio`), tls-blocking
  native-certs (CI-matrix), epmd-blocking auto-reconnect (creation drift).
  (Encode-direction oracle #18, the rizer-erldist honesty chunk, and the
  rizer-rpc-live base are all resolved/done. The erldist FRAGMENTS deferral +
  the typed-TraceToken out-of-domain note live in the erldist scope-doc Open
  questions; the encode oracle's `'p'`-byte-exact + `'D'`-functional
  coverage in erldist Open Q10 (byte-exact `'D'` is the wrong tool --
  encoder-private slots -- so a live-OTP-decodes-our-`'D'` realotp assertion
  covers it), the op-37 fixture deferral in Q11, and the rpc alias-ref
  fidelity gap in rpc Open Q6 (researched: byte-faithful pid-ref alias is
  unachievable for a non-VM peer; the 3-word ref is the terminal answer).)
- **OTP-`inet_tls` inbound differential test (rizer-node).** Deferred:
  the TLS-accept path is proven by a real rizer-TLS-client loopback test
  and the TLS/dist protocol is OTP-validated in `rizer-erldist-tls-blocking`,
  but an OTP-peer-dials-in-over-`inet_tls` differential needs TLS-dist
  OTP-node support in `rizer-otp-harness` (its own infra task). Trigger:
  that harness support lands. (In the rizer-node scope doc's Deferred.)
- **OTP 29 adoption (supported range 26-29).** Policy decision:
  rizer supports OTP 26-29 and fixes whatever surfaces from 29.
  Reactive fixes flow from the BEAM-fidelity audit (which now
  scopes findings to 26-29). The proactive deliberate-bump work
  is outstanding per the no-silent-OTP-drift discipline:
  `mise.toml` still pins 28.3, `rizer-companion-beams` ships only
  26/27/28 (needs an OTP-29 `.beam`), and oracles/fixtures are
  generated against 28. Bump the toolchain, add the OTP-29
  companion beam, and regenerate oracles when starting the
  adoption pass; until then 29 support is declared but not yet
  exercised in CI.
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

(empty)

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
- **Post-handshake `DistBlockingError` variant consolidation.**
  *The `DistEvent::Closed` reason-payload half is done* -- ADR 0026:
  `Closed { reason: NodeDownReason }` carries an OTP-faithful reason
  at event time, and the pool maps it onto `PeerDownReason`. What
  was deliberately *not* done (and remains a deferred candidate):
  collapsing the per-shape `DistBlockingError` post-handshake
  variants (`PeerNotResponding`, `Read`, `Write`,
  `DecodeAfterHandshake`). ADR 0026 declined it because those carry
  typed sources and are returned outside the closure path; revisit
  only if a consumer surfaces real friction from the variant count.
  Likewise, threading the reason through `rizer-rpc` ->
  `DriveError::NodeDown` -> the `-live` wrappers' `NodeDown` was
  scoped out (deep ripple, marginal value); revisit if a consumer
  needs to branch on the reason from inside a `-live` call.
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
