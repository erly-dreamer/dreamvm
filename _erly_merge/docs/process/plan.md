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

**Wave 4: `rizer-node` Mode B (hidden) + Mode C (visible).** The
heaviest single foundation-buildout piece; benefits from Wave 3
landing first. See `docs/crates/rizer-node.md` for scope. Open
question on `rizer-node` Mode C concurrency model when
`SpawnHandler` is long-running (dedicated executor / per-peer task /
block read loop) is captured in *Open questions* below; resolve as
part of the buildout.

## Last completed

**`rizer-erl-rewrite` v0.1.** AST-rewriter framework over
`rizer_erl_ast::Module`. Four passes (`DesugarBooleanOps`,
`RenumberForBranches`, `Instrument`, `Uninstrument`) plus a `Pass`
trait, `run_passes` runner, `BranchMap` side output, and a typed
`RewriteError`. Sans-io per ADR 0002; identity types via
`rizer_symbols::FunctionRef` per ADR 0004; layer 3 in xtask
`layer_map`.

Desugar follows `sys_coverage.erl::bool_switch/5`: three-arm
`case` rewrite with the `erlang:error({badarg, X})` catch-all
flagged `generated=true` on the synthetic clause's anno; aux-var
collision avoidance over the module-wide variable set mirrors
`sys_coverage.erl::aux_var/2`; guard positions are skipped (and
left intact at every nested clause depth, not just top-level
function clauses). Renumber emits only `BranchLabel::Clause` at
v0.1 -- the canonical pipeline runs desugar first, and the
deferred-with-rationale boolean-op / GuardArm variants will land
with the consumer that drives them rather than as unexercised
scaffolding. Instrument carries `CounterAdd` (modern OTP cover
shape: `counters:add(Cref, Idx, 1)`) and `Custom(CustomBumpArgs)`
templates; both produce calls discarded for their side effect.
Uninstrument removes calls structurally by callee atoms;
round-trips with Instrument when the original module did not call
the bump M:F.

Differential discipline is the realfixture differential test
(per the ADR 0016 adapter-crate pattern, no committed oracle
TOML): pretty-print the rewritten Module via
`rizer_erl_ast::print_module`, drive
`crates/xtask/oracles/erl-rewrite/probe.erl` through `escript` to
compile and apply both original and rewritten with the same
inputs, assert observed return values match. Five fixtures
(`bool_ops`, `case_if`, `guards`, `comprehensions`, `nested`)
committed as `.erl` + `.beam` (compiled on the mise-pinned BEAM
toolchain).

Two `rizer-erl-ast::print` bugs surfaced via the rewriter's
compile-and-execute path and landed as a separate fix commit:
case / if / receive / try / maybe multi-clause nodes lacked `;`
between clauses (OTP `erl_parse` rejected the output), and `if`
clauses carried a spurious `when` prefix. The existing
`printer_unit` tests only `contains()`-checked bodies; dedicated
separator-assertion tests were added.

Review-fix commit closed two BLOCKERs: `Instrument` silently
coerced arity > 255 to `u8::MAX` (now `InvariantViolation`); the
renumber pass skipped comprehension qualifiers, leaving inner
`case` / `if` / lambda nodes unentered in the `BranchMap`
(regression test locks in the fix). The walker's `skip_guards:
bool` knob was collapsed in the same commit -- only `true` was
ever passed at the entry, but `walk_clauses_full` was passing
`false` for nested lambda / case / try / receive / maybe
sub-clauses, leaking the "rewrite guards" path the public
surface promised to avoid.


## Up next

### Foundation buildout, Waves 2-5

Scope docs for nine new crates plus four widened crates landed
end-to-end: dist / cluster / node / live-coverage foundation.
New crates: `rizer-anchor`, `rizer-dist-pool`, `rizer-cluster-
strategy`, `rizer-cluster-fanout`, `rizer-erldist-tls-blocking`,
`rizer-node`, `rizer-erl-rewrite`, `rizer-cover-live`, plus the
`rizer_companion` Erlang library. Widened in place: `rizer-
erldist`, `rizer-erldist-blocking`, `rizer-rpc`, `rizer-cluster`.
Pre-1.0 widening; no version bumps. Per-crate detail in
`docs/crates/<name>.md`; implementation runs in five waves with
Wave 4 now in *Now* (Waves 1-3 done).

**Wave 3: Fanout, TLS, rewriter.** Done.
`rizer-cluster-fanout` composes pool + strategy + cluster into
multi-node fan-out with per-target failure isolation.
`rizer-erldist-tls-blocking` ships rustls-backed TLS dist (sibling
of plaintext, same `Adapter` trait). `rizer-erl-rewrite` ships the
AST-rewriter framework downstream of `rizer-erl-ast` with
desugar / renumber / instrument / uninstrument passes; no
dist-tier dependency.

**Wave 4: Node participation.** `rizer-node` Mode B (hidden) +
Mode C (visible with honest-stub global). Heaviest single
piece; benefits from earlier waves first. Now in *Now*.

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
- **Foundation-buildout open questions.** Two load-bearing
  ones live in the new scope docs: `rizer-node` Mode C
  concurrency model when `SpawnHandler` is long-running
  (dedicated executor / per-peer task / block read loop);
  `rizer-dist-pool` parallel fan-out trigger (which workload
  makes the benchmark fair). The third -- `rizer_companion`
  deployment story -- is resolved: bundled `.beam` matrix per
  peer-OTP major via new `rizer-companion-beams` crate, with
  rebar3 / mix.exs publication of the `.erl` source as a
  parallel path for consumers who explicitly want it. See
  `docs/crates/rizer-companion-beams.md` and the bundled-matrix
  section in `docs/stewardship/peer-otp-range.md`.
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
- **`LocalCaller::try_from_raw` deferred decision.** Only
  consumers today are test helpers using literal `1`. Delete
  pre-1.0 if no real consumer surfaces by the end of Wave 3.

Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.
