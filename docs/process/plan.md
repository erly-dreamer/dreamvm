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

**G1** -- full gen_server / supervisor / gen_statem / application
end-to-end via standard OTP modules; sibling-`erl`-spawn cross-node
integration test. Closes v0.3 G1's callback-body-only result with the
full mailbox round-trip through `gen:do_call`. Per
`docs/crates/dreamvm-interp.md`'s v0.4 opcode coverage table (now
fully landed) + `docs/process/smoke-test-discipline.md`'s personas.

All v0.4 A/B/C implementation chunks (P1-P3, A1a-d, A2-A6, B1-B3,
C1-C3) have landed; gates green at 1285 tests. G2 (post-mortem
consolidation) and G3 (hot reload polish) follow after G1; then
Z1-Z4 for release.

## Last completed

**C1 landed at `f53497e`** (2026-05-27). `dreamvm-jit-cranelift`
Tier 1 (non-specialized) JIT: compiles leaf functions to native via
Cranelift; `Call`/`CallOnly` opcodes deopt to the interpreter
(by design at Tier 1). Reduction counter threaded via call ABI;
stack-map granularity per-basic-block. Native execution is gated
behind the `unsafe-jit` Cargo feature (default off) per ADR 0009;
the Tier 1 `arith:add/2` leaf path verified runnable. Bench harness
ready for `<=2x C BEAM` measurement once `unsafe-jit` runs in CI.
5 integration tests + criterion bench.

**A5 landed at `6ace429`** (2026-05-27). `#[bif]` dispatch shim
sweep: extends `BifTable` with `ExtBifEntry`/`extend()` and merges
38 `lists:*` + 16 `maps:*` + 7 `crypto:*` + 7 `persistent_term:*` +
3 `asn1rt_nif:*` + 13 `gen_tcp:*/inet:*` MFAs into the static
`BifTable`. New `EtsBifTable` (context-bearing analogue of
`ProcessBifTable`; needs `&mut EtsRegistry`) wired into
`ProcessBifCtx` and the interp `CallExt`/`CallExtOnly` fallback
chain. `code:*` deferred (needs `CodeBifCtx` with `Arc<DreamModule>`
+ IR pipeline). `dreamvm-bif-ssl` deferred at A5 because its
`BIF_REGISTRY` shipped on C2's branch concurrently; route to G2.

**C3 landed at `6829ee1`** (2026-05-27). `dreamvm-bif-pg` client-side:
3 BIFs (`which_groups`, `get_members`, `get_local_members`) via
`erly-pg-tokio`. `join`/`leave`/`monitor_*` correctly deferred to v0.5
-- OTP's `pg:join/3` calls `ensure_local` against the local
`data_publisher` (`pg.erl:236`), so client-side support requires DREAM
to host a local scope server (v0.5 pg host-side). 21 unit tests via
`erly-otp-harness::MockAsyncAdapter`.

**Other v0.4 implementation chunks landed since the last consolidated
sync** (see `git log --oneline` for the canonical list):
- C2 (`46de429`): bif-ssl rustls-backed, 14 BIFs.
- A4 (`a1dd752`): higher-order lists/maps (16 BIFs) + `Term::cmp_equiv_eq`
  for BEAM `==` numeric coercion + post-mortem #3 cleanup.
- A3 (`b7371b8`): ets hardening (`update_element`, `update_counter`,
  `lookup_element`, `foldl`, `foldr`); CATree backend deferred to v0.5.
- B2 (`36899df`): rust-process trait + `RustProcessHost<T>` + replaces
  `NoopResourceDropHook` -> `ForceCloseResourceDropHook` at sched+process
  (closes post-mortem #5 / #9).
- A6 (`10139be`): bif-inet, 13 TCP/socket BIFs via `tokio::net`.
- A2 (`5b33025`): bif-crypto algorithm sweep, 14 hashes + HMAC + streaming.
- B3 (`9583bc5`): bif-asn1, BER TLV codec for `:public_key`.
- B1 (`08e8e8c`): dreamvm-types lattice for JIT type-guarded entries.
- A1c follow-up (`af51d57`): apply opcodes raise catchable `error:undef`
  + reject cross-module dispatch (post-A1c opus-review NEEDS-FIX).
- A1 (a/b/c/d) -- 31-opcode v0.4 floor in IR + interp; bs_* arms
  runtime-stub pending `BinaryMatchContext` term.

Gates: fmt + clippy + check-layers all green; 1250 passed / 0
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

Items surfaced from in-flight v0.4 opus reviews. Each routes to a
specific chunk; clear this section before the next plan sync.

- **G1 + G1b shipped substrate + 6-ignored partial.** G1b (commit
  `65d7417`) added ~1500 LoC of real-process-dictionary + scheduler-
  integration + 4 stdlib BIFs + new fixture (`g1b_driver`), but the
  headline `g1b_gen_server_full_lifecycle` test fails (gen_server's
  bytecode hits a `get_tuple_element` opcode on `Nil` at ip=1475
  during `gen_server:call`). Test is `#[ignore]`'d with the concrete
  blocker pointer; 3 diagnostic-only tests also `#[ignore]`'d as
  debug scaffolding for G1c. Original G1b agent crashed on
  "API Error: Overloaded" after 698 tool uses; the substrate was
  salvaged from the worktree by the coordinator (per the
  context-exhaustion protocol).  Routes to **G1c**: trace the
  register flow into ip=1475, identify the off-by-one or unhandled
  case, then finish supervisor / gen_statem / application / cross-
  node coverage.
- **B2 opus review NEEDS-FIX** (3 items):
  1. `SignalDispatch::hibernate` passes `&[]` as GC roots to
     `heap.hibernate(...)`; OTP's `garbage_collect_hibernate` uses
     `arg_reg + arity` so the resume MFA's argument terms survive.
     Latent (no `hibernate/3` caller yet) -> route to G2-main.
  2. `RustProcessHost<T>` has no `Drop` impl -> dropping without
     calling `host.exit(&mut table)` leaks the process-table entry.
     ~15 LoC fix -> B2-fixup chunk after G1b lands.
  3. `RustProcessHost::exit()` doc claims "removes the process from
     the table" but only flips status to Exited. Doc-vs-code drift
     -> same B2-fixup.
- **B1 opus review READY** but DoD gap: scope doc promises
  "round-trip TypeTag -> Repr -> TypeTag is identity" property test
  not actually shipped. ~10 LoC -> fold into Z1 oracle pass.
- **JIT wildcard arm** (`ac6d404`): C1's `unsupported_name` match
  enumerated all known IR variants and broke when G1 added
  TryCaseEnd/IfEnd/HasMapFields. Fixed with a wildcard `_ =>
  Some("OtherUnsupported")` arm so future IR additions land
  without forcing a lockstep JIT update.
- **C1 opus review NEEDS-FIX** (7 items): Y-register silent mis-
  compile via `encode_cmp_operand`/`materialize_*`/Swap arms;
  `Exception` box leak on guarded-BIF non-fail-label path;
  `--features unsafe-jit` clippy failures (`unused_variable: arity`,
  `clippy::box_default`); ADR 0009 §4 violation (default build is
  not `forbid(unsafe_code)` -- shims.rs has unsafe always-compiled);
  ADR 0009 §5 (bench evidence) deferred but unsafe path landed;
  `fcalls` reduction counter is dead code (scope doc lies);
  rust-toolchain.toml pin 1.85 vs cranelift-jit's required 1.92.
  Fix-pass in flight; touches JIT crate + Cargo.toml + toolchain only.
- **A4 + A5 opus review NEEDS-FIX** (5 items, sequencing-blocked
  on G1b):
  1. `apply_fun` passes `proc_ctx=None` to the recursive
     dispatch_loop, so funs called from `lists:map`/`foldl` can't
     reach `self()/spawn/send/ets:*/lists:*/maps:*`. BEAM-compat
     divergence. Threading ProcessBifCtx through the trait is a
     refactor; defer to A4-fixup after G1b.
  2. HO `lists:*`/`maps:*` BIFs don't `charge_reductions` per
     fun-call invocation -> scheduler can't preempt a 10k-element
     `lists:foldl`. One-line fix per loop body.
  3. `EtsBifTable` is never constructed at the top-level Vm site;
     `ets:*` calls from interpreted bytecode silently
     `UnsupportedInstruction`. A5 commit-message claim is wrong;
     wiring needed.
  4. `bif-ssl::BIF_REGISTRY` not wired into `build_bif_table`
     (A5 deferred this because C2 hadn't merged yet; C2 has now,
     so the deferral reason is stale). ~6 LoC.
  5. `ets:foldl/3` / `ets:foldr/3` not in `ETS_BIF_REGISTRY`
     (A3 shipped them at the EtsRegistry API but the BIF-dispatch
     shim is missing); needs an HO-bif shape since they take a fun.
  Plus scope-doc drift in `dreamvm-ets.md` (still claims no
  ets:* BIF dispatch exists; A5 shipped 22 entries).
- **A2 + A3 + G2-prep opus review** (verdicts: A2 READY,
  A3 NEEDS-FIX, G2-prep NEEDS-FIX):
  - **A3**: `update_counter` uses `wrapping_add` on `i64` -> values
    above `i64::MAX/2` silently wrap. Rejects `Repr::BigInt`
    counter fields and bigint `Incr` args with `badarg`. OTP
    accepts both small and big integers. Real BEAM-compat
    divergence (Principle 4) with no oracle coverage. ~80 LoC
    fix + new oracle vectors for overflow + bigint.
  - **G2-prep**: atom-control-char escaping gap (DREAM only
    escapes `'` and `\\`; OTP also escapes `\n \r \t` via
    `write_string1` in quoted atoms). `dreamvm-term.md` scope
    doc still lists Display + Resource-Display-format as
    queued. Test gaps (NaN float, Fun, Resource, NonValue,
    deeply-nested tuples). ~60 LoC fix.
- **B2-fixup retry needed.** First B2-fixup agent crashed on
  "API Error: Overloaded" after 3 tool uses (didn't write
  anything). Re-dispatch the same brief (3 items: Drop impl,
  exit() doc reconciliation, hibernate-roots routes to G2-main).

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
