# rizer plan

The rolling-resolution plan. Detail decreases with distance from
*Now*. Past items are pruned; the doc is forward-looking.

Target: <=250 lines. Far-term sections stay short by design --
detail in *Eventually* is a smell. The budget guards against
dumping-ground use; losing genuinely useful detail to make a
number is the wrong trade.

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

**rizer-trace-live scope doc landed** (anticipated). First
crate of phase 9.5 (live runtime adapters). Layer 5; composes
`rizer-rpc` (control plane) + `rizer-erldist-blocking`
(transport) + `rizer-tracer-client` (event stream) +
`rizer-trace-events` (typing). Wraps OTP `dbg` with redbug-style
safety guardrails: bounded sessions (`max_events` /
`max_duration`), recipe-builder API, typed match-spec patterns.
Cleanup story is **naive RPC + graceful Drop**: empirical
verification against mise-pinned OTP 28 confirmed the legacy
`dbg:start/1` path does not install a parent monitor (only the
OTP 27+ `session_create/1` path does), so naive
`rpc:call(Target, dbg, tracer/tp/p, ...)` followed by Drop-time
`dbg:stop_clear()` is sufficient for the dominant graceful-exit
case. `kill -9` of the local process leaks remote trace state
(documented limitation, falls under same-access caveat); a
linked-anchor pattern that propagates dist-EXIT into
`dbg:stop_clear()` is queued as a deferred enhancement when an
unattended consumer surfaces. Targets legacy `dbg` for the full
supported OTP range (incl. OTP 26 LTS); OTP 27+ session-based
`trace:*` BIFs deferred-with-engineering-reason. Test strategy:
golden-ETF recipe-encoding unit tests + integration test pair
against mise-pinned OTP 28 (iterate-to-completion + explicit
stop scenarios); no separate oracle file per ADR 0016
(adapter-crate oracle carve-out). Implementation queued; next session
pulls v0.1 buildout into Now per ADR 0005.

Recently shipped:

- rizer-app-resource `vsn` typing widened from
  `Option<String>` to a typed `Vsn` enum
  (`Literal | Vcs | Cmd | File | VcsTagged`) so rebar3
  ecosystem `.app.src` files parse cleanly. Mix-style
  fixtures continue to work via `Vsn::Literal`; rebar3
  directives (`{cmd, _}`, `{file, _}`, `{git, short|long}`,
  bare VCS atoms per `rebar_utils:vcs_vsn_cmd/3`) now decode
  to typed variants. Pre-1.0 breaking-change extension per
  ADR 0007; pairs with declining rizer-app-src as a separate
  crate (the gap that would have justified it). Synthetic
  `rebar3_style.app.src` fixture committed; 5 new unit tests
  for the directive shapes; proptest extended over the new
  `Vsn` variants.

- rizer-instrument v0.1 (`instrument:allocations/0,1` and
  `instrument:carriers/0,1` ETF reader). Layer 3.
  Drift-tolerant ADR 0008 oracle (histogram dimensions
  exact, counts compared as lower bound). 29 unit tests.
- rizer-msacc v0.1 (`erlang:statistics(microstate_accounting)`
  / `msacc:stats/0,2` ETF reader). Layer 3. Two-form
  acceptance, structural-shape oracle (counters drift).
- rizer-cover v0.1 (.coverdata reader). Layer 3 view-crate;
  custom 1-byte-prefix-with-`{'$size', N}`-overflow framing.
  ADR 0008 oracle reimplementing `cover.erl::get_term/1`.
- rizer-crashdump-resolver v0.1 + rizer-crashdump-diff v0.1
  (Layer 4 view-crates; phase 7.5 cluster complete).
- ADR 0013 MD5 retrofits across rizer-dets (v9(c) header)
  and rizer-beam-format (module_md5 per beam_lib:md5/1).

## Up next

The roadmap at-a-glance table at the bottom of `02-roadmap.md`
is the source of truth for shipped / anticipated / candidate.

**v0.2 follow-ons:** rizer-core-erlang (text parser),
rizer-fprof (aggregator), rizer-xref (functions-mode).

**Anticipated:** rizer-types (the BDD lattice), plus the
phase 8 batch -- rizer-behaviours, rizer-edoc, rizer-exdoc,
rizer-elixir-ast, rizer-project-lock.

**Candidates** (well-shaped, deps ready, sequencing open):

- Static format coverage: rizer-beam-disasm (BEAM Code chunk
  -- the largest single gap, multi-week chunk). rizer-cover,
  rizer-msacc, and rizer-instrument shipped at v0.1.
- Phase 9.5 live family: rizer-trace-live scope doc landed
  (see *Now*); v0.1 implementation is the next-up
  buildout. After that: rizer-{c,e,f}prof-live,
  rizer-msacc-live, rizer-instrument-live (each a thin
  trigger-and-collect over the static parser), runtime-only
  queries (rizer-process-info, rizer-system-info, rizer-pg,
  rizer-global, rizer-net-kernel, rizer-supervisor,
  rizer-app-runtime, rizer-persistent-term),
  rizer-crashdump-trigger (live trigger + capture, pairs
  with the resolver).

**Multi-OTP fixture infrastructure** -- design and plumbing
landed in `docs/stewardship/multi-otp-fixtures.md` plus the
`oracle::shared::mise_exec` / `otp_release_for` xtask
helpers. Per-crate rollouts (rizer-trace-events /
rizer-beam-format / rizer-crashdump pre-OTP-26 fixtures,
rizer-crashdump-diff cross-OTP-version diff) are opt-in via
the documented `--otp <vsn>` pattern; each crate adopts the
layout under its `tests/fixtures/multi-otp/otp-<major>/`
subdirectory when the deferred entry's consumer surfaces.
The CI lane earns its place when the second crate adopts
multi-OTP fixtures (single-crate regen runs locally).

**Serde adoption follow-ons** (per ADR 0014). The
crashdump expansion landed `serde` features on
rizer-symbols and rizer-crashdump. Cross-crate audit
(2026-05-10) found these crates as natural next
candidates *when a consumer surfaces*: rizer-erl-ast
(AST -> JSON for tools / lsp output), rizer-trace-events
(trace event JSON), rizer-spec (type spec JSON),
rizer-fprof (profile JSON), rizer-beam-format
(parsed BEAM JSON), rizer-disk-log / rizer-dets /
rizer-ets-snapshot (parsed-file JSON). Each follows the
same pattern: optional feature, validating constructors
on deserialize. None ships speculatively -- the trigger
is a non-test consumer that needs serialize/deserialize.

**Cross-crate audit notes (2026-05-10).** Beyond serde,
the crashdump-specific patterns mostly do not apply
broadly: format-reader crates already lazy-iterate
(rizer-disk-log, rizer-fprof, rizer-trace-events),
identity types are already `Arc<str>`-backed, and byte
offsets / line-column info are already preserved where
relevant (rizer-source ByteRange, rizer-erl-ast Anno,
rizer-disk-log payload offsets). The lazy-on-demand-by-id
shape in rizer-crashdump (`cd.parse_proc_heap(pid)`) is
unique to that domain; it is not a missing feature
elsewhere. The atom-search bloom-filter hint is similarly
specific. No retrofit is queued from this audit.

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
