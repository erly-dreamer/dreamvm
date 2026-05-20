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

**Elixir-AST pair COMPLETE.** Both halves shipped `ready (v0.1)`:
`rizer-elixir-quoted` (source-text scanner) and `rizer-elixir-dbgi`
(compiled-AST Term decoder, see *Last completed*). No item is pulled
into *Now*. Next is a maintainer decision -- candidates from
`docs/design/02-roadmap.md` "Upcoming": the pullable-now coverage
follow-ups (`rizer-cover-report` renders a `CoverageSnapshot`,
explicitly pullable since cover-live is `ready`), the trigger-gated
foundation/application crates (`rizer-cluster-mutate`, `rizer-rollout`,
`rizer-elixir-spec` -- now unblocked, it consumes the raw `Spec` /
`TypeDef` / `Callback` terms this crate surfaces), or the small Up-next
wishlist items. None pulled yet.

## Last completed

**`rizer-elixir-dbgi` v0.1 buildout + flip** (second half of the
Elixir-AST pair). Layer-2 sibling of `rizer-erl-ast`: `parse_module(
metadata, specs, version) -> Result<ElixirDbgi, DbgiError>` lifts the
`DebugInfo::Elixir` payload into typed module / definitions / attributes
/ struct / specs / types / callbacks; clause bodies + spec/type/callback
grammar surface as raw `Term` (typed parsing is the future
`rizer-elixir-spec`'s job). `probe()` per ADR 0018. Forward-compat:
unknown version atom -> `Err(UnknownVersion { raw: Box<Term> })`. ADR
0008 differential oracle is real (Elixir probe emits a structural
fingerprint from the compiled `.beam`; the Rust test recomputes it from
`parse_module` and diffs). 37 tests. A fresh-eyes review found 3
BLOCKERs, all fixed: a fabricated `TypeVisibility::Type` fallback;
silent-drop of malformed known-kind specs/types/callbacks (the
`try_decode_*` helpers now return `Result` and propagate -- fail-loud
per the resilience mandate); and a fabricated line number for a
malformed required field. Footgun recorded: `@macrocallback` has no
`:macrocallback` debug-info kind -- Elixir folds it into the `:callback`
stream as a `MACRO-`-prefixed name with arity+1; `Callback.is_macro` is
derived from that prefix (name kept verbatim, no demangling at this
tier). Buildout note: the first builder exhausted context at the finish
line; a fresh agent finalized (clippy + 3-arg signature reconciliation),
then review-fix, then this flip.

## Up next

**Genuinely deferred wishlist follow-ups.** Two items earn
their own consumer-driven triggers:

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

(The previous "eprof/fprof test re-enable" entry is closed
-- the `set_default_gleader` fix re-enabled all four tests
this loop. See *Last completed*.)

### Other active threads (parked behind the buildout)

- **`rizer-elixir-spec` (Elixir typespec grammar).** Now unblocked:
  `rizer-elixir-dbgi` surfaces `Spec.spec` / `TypeDef.definition` /
  `Callback.spec` as raw `Term`; this anticipated sibling consumes
  those and produces typed parses (the Elixir analogue of how
  `rizer-spec` sits beside `rizer-erl-ast`). Roadmap status
  `candidate`. Trigger: a consumer that wants typed Elixir specs.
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

(empty -- the Elixir-AST pair's findings are routed: the `@macrocallback`
debug-info encoding is in `docs/upstream-footguns.md`; the
`rizer-eprof-live::realotp manual_named_profiling_observes_workload`
flake is under *Open questions* below.)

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
- **`rizer-eprof-live::realotp manual_named_profiling_observes_workload`
  flake.** Failed once in a full preflight with `analyze():
  NothingToAnalyze` (the sampled profiling window observed no workload),
  passed clean on immediate re-run (saw `application_controller`
  traffic). Same eprof/fprof realotp timing-flake family the
  `set_default_gleader` + `try_with_retry` work touched, but this
  test apparently still races a quiet workload window. Candidate fix:
  busier/longer-pinned workload or a `try_with_retry` wrapper around
  the analyze assertion. Out of scope for the Elixir-AST pair; pick up
  when next in rizer-eprof-live.
Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.
