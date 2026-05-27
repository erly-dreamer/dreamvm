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

**A3 / A4 / B2 in-flight** (parallel worktrees). After they close,
dispatch A5 (sequential, depends on the BIF crates A3/A4 just touched)
and C1/C2/C3 (C2 unblocked since B3 + A6 landed).

## Last completed

**A6 landed at `10139be`** (2026-05-27, worktree cherry-pick).
`dreamvm-bif-inet` ships 13 BIFs (`gen_tcp:listen/2`, `accept/1,2`,
`connect/3`, `send/2`, `recv/2,3`, `close/1`, plus 6 `inet:*` BIFs).
Erly-consumption decision: no `erly-inet-tokio` exists, so consume
`tokio::net` directly. v0.4 blocking stance: `Handle::block_on`
synchronous; trap-resume deferred to v0.5. 9 integration tests.
Recovered cleanly after a worktree-isolation leak (files were
written into main instead of the worktree; coordinator relocated
them, agent rebased + finished).

**A2 landed at `5b33025`** (2026-05-27, worktree cherry-pick).
`dreamvm-bif-crypto` algorithm sweep: 14 hash algorithms total
(adds sha224/384/512_224/512_256, sha3_224/384, ripemd160, sm3)
+ `crypto:hash_xof/3` for shake128/256 + `crypto:mac/4` HMAC across
all 14 algos + streaming hash (`hash_init/update/final`) via
`Repr::Resource`. Adds `ErasedResource::as_any()` to enable typed
downcast from the term. 30 new oracle entries (44 total).

**B3 landed at `9583bc5`** (2026-05-27, worktree cherry-pick).
`dreamvm-bif-asn1` ships 3 BIFs (`decode_ber_tlv/1`, `encode_ber_tlv/1`,
`encode_per_complete/1`) via hand-rolled BER TLV codec transcribed
from OTP 28.3 `asn1_erl_nif.c`. 22 unit tests + 8-entry oracle.
Backing-crate decision: hand-roll over `asn1-rs` (less code, more
auditable than a shim).

**B1 landed at `08e8e8c`** (2026-05-27, worktree merge).
`dreamvm-types` ships `Type` lattice + `classify`/`meet`/`join`/
`satisfies` operations for JIT type-guarded entries. Open question
resolved: defines `Type` from scratch against `dreamvm-term::Repr`
rather than adapting erly-types' arena BDD lattice (erly-types is
the right tool for full set-theoretic inference but too heavy for
the flat `Copy` descriptors a JIT guard table needs). 31 unit
tests + 4 doctests.

**A1c follow-up at `af51d57`** (2026-05-27). Per the opus A1c+A1d
review (verdict NEEDS-FIX), the `Apply`/`ApplyLast` dispatch arms
now check the module operand against the loaded module and raise
catchable `error:undef` instead of the non-catchable
`InterpError::FunctionNotFound`. Adds `Exception::undef_no_interner()`.
Two constructed-IR regression tests pin the contract.

**A1 (a/b/c/d) done end-to-end** -- see prior plan-sync commits.
The 31-opcode v0.4 floor from `docs/crates/dreamvm-interp.md` is
landed in the IR + interp (some `bs_*` arms runtime-stub pending
`BinaryMatchContext` term type).

Gates: fmt + clippy + check-layers all green; 1130 passed / 0
failed / 2 ignored (pre-existing `dreamvm-bif-macro` doctests).

## Up next

v0.4 chunk list, in dependency order. Synthesised from
`docs/design/02-roadmap.md` v0.4 section + project memory
[[project_v0_4_substrate_gaps]] + [[project_v0_3_post_mortem_v0_4_pickup]]
+ `~/projects/dreamvm-docs/roadmap/discussion.md` v0.4 section.
Per-crate detail belongs in `docs/crates/<name>.md`; this names
work units and points at canonical detail.

**Pre-foundation** (sequence on `dreamvm-term` match-arm sweeps;
not parallelizable across each other):
- **P1** (done): see *Last completed*.
- **P2** (done): see *Last completed*.
- **P3** (done): see *Last completed*.

**Opcode coverage** (split into A1a-d sub-chunks during execution
after the first A1 agent context-exhausted):
- **A1a** (done): commit `2a09b77`.
- **A1b** (done): commit `173348c`.
- **A1c** (done): commit `47c5aba` -- see *Last completed*.
- **A1d** (done): commit `cbf52da` -- see *Last completed*.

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
