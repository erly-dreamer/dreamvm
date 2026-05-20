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

**Elixir-AST pair buildout -- second half: `rizer-elixir-dbgi`.**
`rizer-elixir-quoted` shipped `ready (v0.1)` (see *Last completed*).
Next is `rizer-elixir-dbgi` (layer 2, sibling of `rizer-erl-ast` per
ADR 0009): a Term decoder lifting the Elixir-Dbgi `metadata` + `specs`
payload (`rizer-beam-format::DebugInfo::Elixir`) into a typed
`ElixirDbgi` (module, definitions, attributes, struct, specs, types,
callbacks, compile_opts; clause bodies as raw `Term` at v0.1). Unlike
quoted, this crate **requires a differential oracle** per ADR 0008
(`gen-elixir-dbgi-oracle`, same pattern as rizer-erl-ast's), real
`.beam` fixtures compiled from hand-rolled `.ex` via the pinned Elixir,
and forward-compat `UnknownVersion` handling. Reject the diarizer
silent-Nil-substitution pattern (by-design.md). Scope:
`docs/crates/rizer-elixir-dbgi.md`. Not yet dispatched.

## Last completed

**`rizer-elixir-quoted` v0.1 buildout + flip.** The source-text
structural scanner for Elixir (layer 3, over tree-sitter-elixir via
`rizer-source`; template sibling `rizer-exdoc`). `extract(&str) ->
ElixirSource` + `probe(&str) -> bool`, both total; surfaces module
defs (nested preserved, not flattened), the six function-flavored
definition kinds with kind/visibility, both body shapes (`do:`
short-form -> `body_span None`), syntactic default-arg arity, and the
four module-relationship calls (`use`/`import`/`alias`/`require`),
with `alias Foo.{Bar,Baz}` multi-entry expansion. Non-literal-dotted
names silently skipped (not coerced). 86 unit/integration tests + 1
doctest; two hand-rolled fixtures compile under the pinned toolchain.
No differential oracle by design (running `Code.string_to_quoted/2`
would conflate scanning with macro-expansion-tier semantics). Probe
node-shapes recorded in the scanner doc-comments (`alias A.B.C` is a
single token split on `.`; `defguard ... when` has no `do_block`;
multi-alias uses a `dot`+`tuple` shape). Fresh-eyes review found no
BLOCKERs; two nits fixed (early-exit `?` -> `continue` for keyword-pair
error-recovery resilience; dropped dead `expand_multi_alias` params).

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

- **`rizer-elixir-dbgi` buildout.** Active -- the second half of
  the Elixir-AST pair is the current *Now* item (see above).
  `rizer-elixir-quoted` half landed `ready (v0.1)`. This entry
  retires when dbgi lands.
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

(empty -- the elixir-quoted buildout surfaced one out-of-scope flake,
routed to *Open questions* below: `rizer-eprof-live::realotp
manual_named_profiling_observes_workload` failed once in preflight
with `NothingToAnalyze` and passed clean on immediate re-run.)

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
