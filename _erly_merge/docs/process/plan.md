# rizer plan

The rolling-resolution plan. Detail decreases with distance from
*Now*. Past items are pruned; the doc is forward-looking.

Target: <=150 lines. Far-term sections stay short by design --
detail in *Eventually* is a smell.

See `loop.md` for how to update this file.

## Update protocol

- Work moves *out* of *Now* when complete (deleted, not struck
  through).
- Items move *into* *Now* from *Up next* when work begins.
- *Recent discoveries* gets distilled and emptied at each loop
  step. A non-empty discoveries section after a commit means the
  loop was not followed.
- *Eventually* mostly points at the roadmap; do not duplicate
  the roadmap here.

## Now

**`rizer-diagnostics` (phase 10, layer 2).** Shared diagnostic
data model. Infrastructure that makes all analysis-shaped outputs
composable; lands before rizer-callgraph so the pattern is
established.

Definition of done:
- Scope doc written and reviewed (ADR 0005).
- `Diagnostic`, `DiagnosticCode`, `Span`, `Severity`, and at
  least one plain-text renderer implemented.
- rizer-hcr-safety refactored to emit `Diagnostic` values (or a
  clear migration shim if the refactor scope is too large for
  one commit).
- Layer check, clippy, fmt, tests green.
- No salsa, no tokio, no I/O (ADR 0002); depends on
  `rizer-symbols` only.

## Up next

Next four chosen chunks (in dependency order):

1. **`rizer-callgraph` (phase 10, layer 5).** Call graph from
   Core Erlang ASTs. rizer-core-erlang is done; this is the
   first static analysis primitive. DoD: scope doc, inter- and
   intra-module call graph builder over `rizer_core_erlang::Expr`,
   reachability query surface, findings via rizer-diagnostics,
   real fixtures from the rizer-core-erlang oracle corpus.

2. **`rizer-config` (phase 9, layer 3).** sys.config /
   app.config / vm.args parser and structural validator. Sits
   above rizer-erl-term. DoD: scope doc, parse + validate entry
   points, differential oracle against OTP `config` module,
   real fixture from an OTP release tarball.

3. **`rizer-dets` (phase 9, layer 2).** DETS table reader.
   DoD: scope doc, open/read/close for `.DCD` and `.DCL` file
   formats, differential oracle against `dets:to_ets/2`,
   committed binary fixtures from OTP.

4. **`rizer-disk-log` (phase 9, layer 2).** disk_log segment
   reader. DoD: scope doc, chunk reader for wrap-log and halt-log
   formats, differential oracle against `disk_log:chunk/2`,
   committed binary fixtures.

Remaining candidates after these five: rizer-mnesia (after dets
+ disk-log), rizer-ttb + rizer-tracer-client (after
trace-events, already done), rizer-fprof, rizer-project-probe,
Core Erlang text parser (in-crate rizer-core-erlang completion),
rizer-types (after diagnostics + callgraph). See roadmap.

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

- **First foundation crate to hit 1.0.** All foundation and
  protocol crates now at v0.1 ready. `rizer-etf` is the
  confirmed leading 1.0 candidate: exercised without surface
  gaps across phases 3, 6, and 7. Trigger is a consumer that
  wants the SemVer / Hyrum's Law contract ADR 0007 names; none
  exists yet. Revisit when one appears.
- **`LowLevelInstruction` consolidation.** rizer-relup
  defines a strict-subset enum to type-enforce the relup
  invariant; rizer-appup defines a unified enum carrying
  both high-level and low-level. Reconciliation
  (probably splitting rizer-appup::Instruction into
  HighLevel + LowLevel + a sum) earns its place when
  rizer-hcr-safety confirms which representation
  consumers prefer. Not earned at v0.1.
- **Deferred-benchmark ADR.** All three protocol crates and
  most format crates v0.1-readied with workload-described
  performance budgets and Criterion benchmarks deferred.
  Pattern is consistent across most crates. ADR not yet
  earned -- a future crate that breaks the pattern (must
  measure at first release because a consumer's latency
  budget forces it) is the contrast point that earns the
  ADR.

- **rizer-spec-diff per-position consumer-facing data.** The
  internal classification compares per-position to produce
  the `ParameterNarrowed` verdict, but the consumer-facing
  variant is per-function. Per-position exposure lands when
  `rizer-types` provides typed-lattice support. Details in
  `docs/crates/rizer-spec-diff.md` Deferred section.
Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.

## Recent discoveries

(empty)
