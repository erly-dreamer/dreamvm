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

No item is pulled into *Now*. Maintainer-directed work queue is clear
(branch reverse-mapping + `rizer-elixir-spec` both shipped). Next is a
maintainer decision. The standout candidate surfaced by the broad
consolidation audit: **unify the duplicated `expect_*` / `decode_string`
ETF-decode helpers** copied verbatim across ~18 phase-9.5 BIF-codec
crates (differ only in the `Err` arm's error-type name; `decode_string`
is real binary-or-charlist + codepoint-validation OTP logic copied
wholesale). Proposed home: generic helpers in `rizer-etf` returning
`Result<T, TermDescription>`, each crate `.map_err`-ing to its own error.
No new crate, no layer violation; medium effort (touches many crates),
low risk (pre-1.0). Confirm per-helper that the bodies are truly
identical before unifying (a few may carry crate-specific shape checks).
Other audit items were cosmetic (boot-script's local `Mfa` name collides
with `rizer_symbols::Mfa` -- different concept, consider `ApplyMfa`;
process-info's `MonitorTarget` extension is the blessed cluster-style
pattern, add a doc note). The pullable-now coverage follow-ups
(`rizer-cover-report`) remain available too.

## Last completed

**`rizer-elixir-spec` v0.1 buildout + flip.** A thin
`ElixirDbgi -> rizer_spec::SpecDb` adapter (layer 3): `parse(&ElixirDbgi)
-> Result<SpecDb, ElixirSpecError>`. The crate's whole point is REUSE, not
reimplementation -- Elixir compiles `@spec`/`@type`/`@callback` to the same
Erlang absform Erlang does, so it reuses `rizer-erl-ast`'s
`parse_function_type`/`parse_type_expr` (the differential-tested grammar)
and `rizer-spec`'s public `SpecDb`/`Spec`/`TypeDecl`/`Callback` output
types. This is strictly better than diarizer's two-parser ~95%-duplicated
approach (the duplication the maintainer's steer targets, avoided before
writing it). Fail-loud (`ParseFailed`/`UnexpectedShape` with
`TermDescription`; rejects diarizer's silent `any()` substitution). ADR
0008 oracle is **cross-language**: an Elixir module and a
semantically-equivalent Erlang module with the same specs parse (via
`rizer-elixir-spec` vs `rizer-spec`) to identical `FunctionType`/`TypeExpr`
after anno + var-name normalisation -- validates the reuse premise
end-to-end. 23 tests. Fresh-eyes review: no BLOCKERs; two nits fixed
(canonicalise the oracle's `Annotated.name`; dedupe a `TermDescription`
re-export). Footgun recorded: Elixir silently drops *unused* `@typep` from
Dbgi (compile-time warning only) -- the fixture references its private
type so it survives. The first builder exhausted context after committing
the crate; a fresh agent finished the oracle (diagnosing the dropped-`@typep`
test failure as real Elixir behavior, not an adapter bug).

Follow-up (small): the oracle's `TypeExpr::Annotated` normalisation is now
correct but untested -- no fixture uses an annotated-argument spec (`foo(X
:: integer())`). Add one to the shared `.ex`/`.erl` fixtures to exercise
the path when next touching the crate.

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
