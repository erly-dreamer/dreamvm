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

**W0** -- workspace-wide foundation chunk for v0.4. Lands the stub
burst for the 7 new v0.4 crates + a bundle of cheap, coordinated
post-mortem cleanups that benefit from a single workspace touch.

Stub burst (new crate skeletons + `[workspace.members]` + workspace
deps; scope docs declare deliverables but not yet implemented):
`dreamvm-types`, `dreamvm-rust-process`, `dreamvm-jit-cranelift`,
`dreamvm-bif-asn1`, `dreamvm-bif-ssl`, `dreamvm-bif-pg`,
`dreamvm-bif-inet`.

Coordinated cleanups (per `project_v0_3_post_mortem_v0_4_pickup`,
sequencing G + L + N + V + P + T + S + #14):
- `Process` alias replaces explicit `ProcessImpl<LatencyPolicy>` at
  every test + BIF call site (unblocks v0.4 ThroughputPolicy).
- `impl Display for Term` in `dreamvm-term`; `dreamvm-cli` switches
  to it.
- `#[bif]` macro marks generated inner / shim fns `#[doc(hidden)]`.
- `InterpError::UnsupportedInstruction { name: &'static str }`
  replaces the `String` Debug-format.
- Workspace lints (`[workspace.lints]` in root + `[lints]
  workspace = true` in all 28+7 crate manifests; lifts
  `#![forbid(unsafe_code)]` + `#![warn(missing_docs)]` to the
  workspace).
- `.provenance.toml` adds `sha256` of every `.erl` next to its
  `.beam`; `gen-fixtures` idempotency tightened to only touch the
  file when bytes change.
- Workspace-dep audit lift: every external dep declared once at
  `[workspace.dependencies]`; per-crate version pins removed
  (`tiny-keccak`, `md-5`, any tokio-version drift).
- **S (time-sensitive):** capture criterion baselines against the
  `v0.3.0` tag; commit `benches/baselines/v0.3.0.json`. Must land
  before any v0.4 perf-affecting change touches a benchmarked path.

DoD: workspace builds clean, `just preflight` green, the 7 new
crates registered (empty lib.rs stubs are fine), baseline JSON
committed, scope docs for new crates exist at `Status: in progress`
with a deliverable section. Per loop's review-post-commit pattern,
fresh-eyes review follows the buildout commit.

## Last completed

**v0.3.0 tagged** (2026-05-27). All 21 chunks landed: W0 + D1 + D2
+ E1 + E2 + F1 + A1 + A2 + A3 + B1 + B2 + B3 + B4 + B5 + C1 + C2
+ G1 + Z1 + Z2 + Z3 + Z4. Per-chunk buildout commit + review-
driven fix-pass(es) per the loop's review-post-commit pattern.
The v0.3 surface:

- 10 new crates: bif-lists, bif-maps, persistent-term, ets,
  code-server, port, bif-crypto, bif-jiffy, distribution, node.
- Process model extensions: signal queue (E2), process BIF
  expansion (F1), GC trigger wireup (D2), ring.beam fix (D1).
- Distribution: initiator-only client + per-node coordinator
  with SEND-wakeup propagation.
- OTP behaviour substrate: callback-body verification ships
  (gen_server / supervisor / application). Full behaviour-loop
  end-to-end + cross-node round-trip defer to v0.4 alongside the
  ~30-opcode interp-coverage chunk + sibling-erl-spawn acceptance
  test.

See `CHANGELOG.md` for the full v0.3.0 entry.

## Up next

v0.4 chunk list, in dependency order. Synthesised from
`docs/design/02-roadmap.md` v0.4 section + project memory
[[project_v0_4_substrate_gaps]] + [[project_v0_3_post_mortem_v0_4_pickup]]
+ `~/projects/dreamvm-docs/roadmap/discussion.md` v0.4 section.
Per-crate detail belongs in `docs/crates/<name>.md`; this names
work units and points at canonical detail.

**Pre-foundation** (sequence on `dreamvm-term` match-arm sweeps;
not parallelizable across each other):
- **P1**: `Repr::Resource(ResourceRef)` extension to
  `dreamvm-term`; workspace-wide match-arm sweep; audit every
  `gc_minor(.., None)` call site for the `ResourceDropHook` (per
  post-mortem #5). See `docs/crates/dreamvm-term.md` +
  `~/projects/dreamvm-docs/c-nif-compat/`.
- **P2**: `Repr::BigInt(num_bigint::BigInt)` extension; arith
  BIFs auto-promote on `i64` overflow. See
  `~/projects/dreamvm-docs/term-representation/`.
- **P3**: `Dispatcher::apply_fun` surface (layer-7-callable-from-
  layer-6 trait indirection in `dreamvm-bif-traits`). See
  `docs/crates/dreamvm-bif-traits.md` + `dreamvm-interp.md`.

**Opcode coverage** (independent; can run parallel to later
P chunks via worktree isolation):
- **A1**: ~30 BEAM opcodes for gen_server / supervisor /
  proc_lib / gen.beam; per-opcode `.beam` fixture + oracle
  entry. Per `docs/crates/dreamvm-interp.md` v0.4 opcode-
  coverage section + post-mortem #13 (full disassembly walk to
  enumerate the guard-BIF surface beyond the current floor).

**Foundation BIF + ETS hardening** (parallelizable after
P-chunks; worktree-isolated per
[[feedback_parallel_agents_share_build_state]]):
- **A2**: `dreamvm-bif-crypto` algorithm sweep + HMAC
  (`crypto:mac/4`) + streaming hash via P1. Per
  `docs/crates/dreamvm-bif-crypto.md`.
- **A3**: `dreamvm-ets` production hardening --
  `update_element/3`, `update_counter/3-4`, `lookup_element/4`,
  `foldl/3`, `foldr/3`, higher-order via P3, CATree backend.
  Per `docs/crates/dreamvm-ets.md` Deferred list.
- **A4**: higher-order `lists:*` + `maps:*` BIFs via P3; switch
  `==` vs `=:=` flagged sites to `Term::cmp_equiv_eq` per
  post-mortem #3. See `docs/crates/dreamvm-bif-lists.md` +
  `dreamvm-bif-maps.md`.
- **A5**: `#[bif]` dispatch shim sweep -- `ets:*`,
  `persistent_term:*`, `code:*` MFA entries callable from
  bytecode. May extend `dreamvm-bif-macro` with
  `wants_context = true`.
- **A6**: `dreamvm-bif-inet` (new crate) -- `gen_tcp`, `inet`,
  `socket` BIFs for HTTP/HTTPS transport. See open question
  below re erly-consumption shape.

**Mid-stack new crates** (depend on P-chunks):
- **B1**: `dreamvm-types` -- erly-types adapter for JIT type-
  guarded entries. Consumed by C1.
- **B2**: `dreamvm-rust-process` -- Rust-as-process; first real
  consumer of `dreamvm-resources` per post-mortem #9.
- **B3**: `dreamvm-bif-asn1` -- DER encode/decode for
  `:public_key`. Depends on P2.

**Hard new crates** (sequence carefully; each may split):
- **C1**: `dreamvm-jit-cranelift` (Tier 1, non-specialized).
  See `~/projects/dreamvm-docs/jit-cranelift/`. JIT pre-
  foundation sequence ([[project_v0_4_substrate_gaps]] #8)
  lands here if not earlier.
- **C2**: `dreamvm-bif-ssl` -- rustls-backed `:ssl` API.
  Depends on B3 + A6.
- **C3**: `dreamvm-bif-pg` -- client-side pg membership
  consuming `erly-pg-tokio`. pg-host defers to v0.5.

**OTP behaviour + cross-node end-to-end + post-mortem**:
- **G1**: full gen_server / supervisor / gen_statem /
  application end-to-end via standard OTP modules; sibling-
  `erl`-spawn cross-node acceptance. Closes v0.3 G1 callback-
  body-only result with full behaviour loop. Depends on A1.
- **G2**: consolidated post-mortem follow-ups -- stacktrace
  machinery (#I), exception class audit (#J), port owner-EOL
  scheduler hook (#4), on_load `repr` restoration (#2),
  `pending_wakeups` rename (#6), same-layer DAG acyclicity
  check (#8), layer-8 fragility restructure (#7),
  `impl Display for Term` (#L; routed from W0 with audit-against-
  OTP `io_lib:format("~p", _)` semantics required), and
  `.provenance.toml` sha256 source hashes + `gen-fixtures`
  idempotency tightening (#T + #16; routed from W0 to bundle with
  the `gen-fixtures` machinery touched here).
- **G3**: hot reload polish -- cluster-wide 2PC behaviour
  reload per `~/projects/dreamvm-docs/hot-reload-protocol/`;
  async module loading (replace `std::fs` per post-mortem #X);
  `code_change/3` callback wiring.

**Cross-cutting + release (Z-chunks)**:
- **Z1**: differential oracle coverage pass per ADR 0008 --
  consolidated for all v0.4 BEAM-observable additions.
- **Z2**: smoke-test discipline -- 2 personas (day-1 v0.5
  Phoenix-LiveView-clustered implementor + Phoenix-on-DREAM
  evaluator). Findings -> project memory for v0.5 bootstrap.
- **Z3**: release-readiness walks per ADR 0005; update at-a-
  glance table in `docs/design/02-roadmap.md`.
- **Z4**: tag `v0.4.0` -- version bump, CHANGELOG, README,
  reflection + memory capture.

## Soon

After v0.4 ships, v0.5 begins: the headline acceptance test --
3-node DREAM cluster running Phoenix LiveView with Phoenix.PubSub
+ Phoenix.Presence cross-node, TLS, hot code reload. Crates:
`dreamvm-config`, `dreamvm-logging`, expanded pg host-side,
ThroughputPolicy (the second `SchedulingPolicy`), visible-real-
node distribution, Tier 2 JIT specialization. Depends on
erly-concurrency Wave 6 (`erly-node-tokio`) + Wave 8 (full host
crates for pg, erpc, code).

## Eventually

See `docs/design/02-roadmap.md` for the v0.4-v0.5 milestone arc.
v0.5 ships the Phoenix LiveView clustered acceptance test (the
headline goal). 1.0 sweep triggers post-v0.5 per ADR 0007.

## Recent discoveries

(empty -- v0.3 reflection items routed to scope-doc Open Questions
+ project memory at Z4 tag time; v0.4 plan synthesised from those
durable destinations.)

## Open questions

- **pg host-side scope at v0.4 vs v0.5**: roadmap defers
  multi-node pg host (DREAM-scheduler hosting groups for
  visible-node membership) to v0.5. v0.4 C3 ships client-side
  membership only (DREAM joins/leaves a pg group hosted on a C
  BEAM peer). Confirm during C3 buildout that
  client-only-against-C-BEAM-host is the correct scope.

- **JIT register pinning + stack-map granularity**: v0.4 roadmap
  open questions per `~/projects/dreamvm-docs/jit-cranelift/
  open-questions.md`. Decide during C1 spike: does Cranelift
  pin a register for the reduction counter, or is it threaded
  via the call ABI? What stack-map granularity (per-call-site
  vs per-basic-block) gives an acceptable GC pause? Both
  reversible at v0.5 Tier 2 if measurements force a revisit.

- **A6 (`-bif-inet`) layer + erly-consumption shape**: decide
  at chunk start whether to consume an erly host-tier-1 crate
  (which?) or `tokio::net` directly. `tokio::net` directly is
  simpler but means DREAM owns more of the surface; an erly
  crate (if one exists in the right shape) keeps the toolbox
  model intact per `~/projects/erly/CLAUDE.md`. If no fitting
  erly crate exists, this is a "Working on erly directly"
  trigger per `bootstrap-next-release-plan.md` -- build it
  there first.

- **Hot reload of behaviour modules cluster-wide (G3)**:
  v0.4 roadmap open question. `code_change/3` semantics across
  nodes; how 2PC interacts with active gen_server calls
  mid-flight; rollback on partial cluster acknowledgement.
  Resolve at G3.

- **Tier 2 timing**: roadmap defers Tier 2 (type-specialized
  JIT) to v0.5+. Confirm at C1 buildout that Tier 1 alone meets
  the v0.4 success criterion (JIT compiles a hot function and
  benchmarks show <=2x C BEAM `beam_asm` performance) -- if
  Tier 1 alone misses 2x, Tier 2 surfaces earlier.
