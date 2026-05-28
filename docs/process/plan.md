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

**Post-v0.4 cleanup pass** (pre-v0.5; user-directed). Two sources, in
order: (1) `~/dreamvm-post-v0.4.md` -- the live tracker, items marked
DONE in place; (2) **then** the independent DREAM audit at
`~/audits/dreamvm/` (Phase 2; ~27 non-empty per-crate findings files;
PM-triage per `~/audits/dreamvm/triage.md` -- classify/cite/dispatch/
verify/record-declines/delete-file; expect heavy ALREADY-DONE overlap
since it was filed 2026-05-28 19:27, before this cleanup). NOTE: the
earlier "rizer" reference was a mistake -- it's `~/audits/dreamvm/`.

>>> COMPACTION HANDOFF (2026-05-29). Read `~/dreamvm-post-v0.4.md`
end-to-end first (Part 1 letter + the completed-list + the "Surfaced
during the cleanup pass (queued)" section + remaining A-G items).

**ONE AGENT IN FLIGHT at compaction:** `a45627c...` (worktree-agent-
a45627cac07521ff7) -- interp+sched, doing A.3 (yield-preempt: dispatch
loop honors reduction budget + returns a Yielded outcome; yield/0
zeroes fcalls) and A.15-completeness (signal-queue check at reduction
boundaries so non-receiving linked procs die). When it completes:
cherry-pick its commit(s) onto main (interp/sched, disjoint from
everything landed), `just preflight`, then remove its worktree +
branch. If it reports a backed-out change (it was told to back out
anything risking the scheduler invariant), queue the remainder.

**LANDED this pass (all gated; preflight green; ~27 commits):** erly
DistEvent drift fix; A.6 exact int/float compare + C.6/C.7/B.1
proptests; A.7/A.8; A.10/A.11 (jit); F.3+A.2 (Ctx GAT -- apply_fun
unsafe + BifCtx deleted, interp `forbid(unsafe_code)`, ETS ctx); B.4
name registry; B.8 apply/2; send-by-name Send opcode; A.16; signal
cluster (A.15 fix + A.1/A.13/A.14/B.10 verified, E.8/E.9 documented);
5 data BIFs (B.11/B.12); io:format + E.10 (B.7); Section G erly
handoff (`~/dreamvm-post-v0.4-sectionG-erly.md`); hygiene/verify (D.1
0-ignored-doctests, D.3, E.3 verify-fixtures, E.2); C.5 ETS stress;
E.4 module-reload test; E.7 ETF round-trip + DRIFT-1 fix; F.1
(guards/maps/data dispatch submodules); F.2 layer-8; timer wheel
(A.4/A.5/F.4, new dreamvm-timer crate).

**REMAINING tail (Phase 1):** phash2 (exact OTP hash -- bif-erlang,
needs oracle verification); term_to_binary/binary_to_term (B.5 --
needs a layering decision: where Term<->etf conversion lives <=layer
6; a designed unit, do whole); A.18 trampoline (interp, hard, latent);
A.12 hibernate (latent); B.9 drain-order; A.9+D.7 process_info
stacktrace (bif-erlang+interp); remaining C/D/E (C.1-C.4 oracle/test
gaps, D.2/D.4/D.5/D.6-rest/D.9/D.10, E.1/E.5-fixes). Plus the SURFACED
queue (see post-v0.4.md): #41 tokio-runtime panic (HIGH; MODIFY not
`#[tokio::main]` -- runtime Handle entered on the sync scheduler
thread + typed error), #42 float Display (BEAM-compat), timer
idle-wakeup, send_after, Term::nil(), etc. Then Phase 2: the
`~/audits/dreamvm/` triage.

**Erly drift watch.** `../erly` changes under us; build breaks on
upstream API drift (removed variants/new fields/changed sigs) are
expected -- accommodate minimally on the dreamvm side, don't fix erly,
route genuine erly concerns to Section G. Seen: `DistEvent::Unsupported`
removal; `pending_signal_wakeups` rename.

**Worktree gotchas (recurring):** the harness sometimes cuts agent
worktrees from a STALE base (a mid-v0.4 commit) -> cherry-picks
conflict as unions; once left a stash-pop conflict in `dreamvm-port`
Cargo.toml+lib.rs on main (resolve to HEAD). MITIGATION (works): every
agent brief now says "FIRST `git rebase main` in your worktree" -- this
eliminated the stale-base pain. Always cherry-pick onto main from the
main dir (watch cwd drift into a worktree), verify registry counts.

## Last completed

**v0.4.0 tagged** (2026-05-28). All 23 chunks landed across two
sessions: P1-P3 (substrate), A1a-d (31 opcodes), A2-A6 (BIF crates),
B1-B3 (mid-stack new crates), C1-C3 (hard new crates), G1-G3 (OTP
behaviour end-to-end + post-mortem + hot reload), Z1-Z4 (release).
1379 tests passing / 0 failed / 2 ignored (pre-existing macro
doctests). See `CHANGELOG.md` `[0.4.0]` entry for the canonical
summary; `git log v0.3.0..v0.4.0 --oneline` for the commit list.

Headline: `g1b_gen_server_full_lifecycle` and
`g1d_supervisor_restart_end_to_end` both pass end-to-end through
real OTP `gen_server.beam` and `supervisor.beam`.

**Prior chunk detail consolidated into the CHANGELOG.** Earlier
sessions of this plan kept a per-chunk Last-completed log; that
detail is now in `CHANGELOG.md`'s `[0.4.0]` entry. Use git log
(`git log v0.3.0..v0.4.0 --oneline`) for the canonical commit list.

### Prior detail (kept for traceability; supersedes the per-chunk log)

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

(empty -- v0.4.0 shipped; all routed items closed.)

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
