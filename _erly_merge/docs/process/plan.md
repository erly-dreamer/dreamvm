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

**rizer-process-info v0.1 -- chunk-boundary review and status flip.**
Layer 5 typed wrapper over `erlang:process_info/1,2` and
`erlang:processes/0` covering all 41 items from
`pi_args[]` (`erts/emulator/beam/erl_bif_info.c:813-855`).
Buildout commit landed: `ProcessInfoLive` connection type with
`info` / `info_items` / `list_processes`; `Item` enum (closed,
parameterized only at `DictionaryKey(Term)`); typed
`ProcessInfo` struct of `Option<TypedShape>` fields; per-item
decoder dispatch by atom name (forward-compat: unknown atoms
ignored). 12 + 102 + 47 + 3 + 15 + 1 unit / decoding /
encoding / lifecycle / reply-unwrapping / doctest tests; 1
real-OTP integration test against mise-pinned OTP 28 (51 pids
enumerated, status / priority / message_queue_len / memory /
reductions / label decoded; dead-pid -> `Ok(None)`). No
separate oracle file per ADR 0016. Borrowed shapes and parser
patterns from `rizer-cluster::process` (the existing 23-item
prior art); cluster's process module stays as-is for now.
Consolidation tracked as an open question in the scope doc.

Next: dispatch the chunk-boundary code-review agent on the
buildout diff with the v0.1 DoD; address BLOCKERs in a fix
commit; then walk ADR 0005's release-readiness checklist and
flip Status to ready in the status-sync commit.

Recently shipped:

- rizer-msacc-live v0.1 (Layer 5 typed wrapper over
  `msacc:available/0`, `msacc:start/1`, `msacc:stats/0`).
  Composes rizer-rpc + rizer-erldist-blocking feeding
  rizer-msacc's static parser. `sample(duration)` delegates
  to OTP's self-cleaning `msacc:start(Tmo)` BIF; standalone
  `start`/`stop`/`reset` deferred since they flip a global
  system flag without per-instance ownership. Window-timeout
  arithmetic baked into `sample` (`DEFAULT_RPC_TIMEOUT +
  duration`) so windows above 5s do not trip the default
  envelope. 8 unit + 11 wire-encoding + 13 reply-unwrapping
  + 4 mock-adapter + 10 window-timeout tests; 1 real-OTP
  integration test (77 threads / 6 thread types observed
  against mise-pinned OTP 28). Chunk-boundary review caught
  two BLOCKERs: `duration_to_ms` truncating sub-ms windows
  to zero (silently bypassing the InvalidWindow guard), and
  the window-timeout test exercising a helper not on the
  production path. Both fixed.

- rizer-instrument-live v0.1 (Layer 5 typed wrapper over
  `instrument:allocations/0,1` and `instrument:carriers/0,1`).
  Composes rizer-rpc + rizer-erldist-blocking (control plane)
  feeding rizer-instrument's static parser. Pure read-only,
  no remote cleanup needed; sets the template for the rest of
  the trigger-and-collect family (msacc-live, {c,e,f}prof-live)
  and runtime-only queries (process-info, system-info,
  supervisor, ...). 28 unit + 19 golden-ETF + 9 reply-unwrapping
  + 3 mock-adapter tests; 1 real-OTP integration test (4 origins
  + 314 carriers observed against mise-pinned OTP 28). No
  separate oracle file per ADR 0016. Chunk-boundary review
  found no BLOCKERs; review fixes dropped an unused test seam
  and clarified the two-step envelope-handling design note for
  template followers.

- rizer-trace-live v0.1 (Layer 5 live tracer wrapping OTP `dbg`
  with redbug-style guardrails: bounded sessions, recipe
  builder, naive RPC + graceful Drop cleanup). Composes
  rizer-rpc + rizer-erldist-blocking (control plane) +
  rizer-tracer-client + rizer-trace-events (event stream).
  31 unit + 20 golden-ETF + 3 mock-adapter Drop tests; 2
  real-OTP integration tests against mise-pinned OTP 28. No
  separate oracle file per ADR 0016 (adapter-crate carve-out).
  Chunk-boundary review caught a critical encoding bug:
  PatternAction was emitting dbg's shorthand atoms (`c`/`x`/`cx`)
  whose expansions in `dbg.erl:2790-2811` are not what consumers
  expect (`c` is `caller_trace`, not "count call only"). Fix
  emits explicit match-spec lists.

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
- Phase 9.5 live family: rizer-trace-live v0.1 (bedrock
  primitive), rizer-instrument-live v0.1 (trigger-and-
  collect template), and rizer-msacc-live v0.1 (windowed
  sample analogue) shipped. Remaining:
  rizer-{c,e,f}prof-live (start / stop / collect lifecycle
  over the static parser, requires Rust-side Drop cleanup),
  runtime-only queries (rizer-process-info,
  rizer-system-info, rizer-pg, rizer-global,
  rizer-net-kernel, rizer-supervisor, rizer-app-runtime,
  rizer-persistent-term), rizer-crashdump-trigger (live
  trigger + capture, pairs with the resolver).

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
- **Real-OTP test-fixture readiness check.** Both
  `rizer-cluster/tests/realotp.rs` and
  `rizer-trace-live/tests/realotp.rs` use a fixed
  `thread::sleep` (500-800ms) to wait for the spawned `erl`
  node to register with EPMD before connecting. Brittle on CI
  under load. A workspace-wide helper that polls
  `epmd -names` or attempts a TCP connect with backoff would
  be more robust. Earns its place when CI flakes on the
  current pattern, or when a third realotp fixture surfaces
  the same shape.

Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.

## Recent discoveries

(empty)
