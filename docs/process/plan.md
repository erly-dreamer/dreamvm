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

>>> BOTH PHASES COMPLETE (2026-05-29). Phase 1 (`~/dreamvm-post-v0.4.md`)
and Phase 2 (the independent `~/audits/dreamvm/` audit) are done. Phase 2:
all 27 findings files triaged AND resolved (~159 accepts implemented, 42
declines recorded in `~/audits/dreamvm/false-positives.md`, deferrals
documented); the findings dir is empty (the completion signal). 50 more
commits since v0.4.0's post-ship pass; full `just preflight` green. The
audit went deeper than Phase 1 on gc/sched/jit/asn1/distribution/node --
notably it caught `DFLAG_V4_NC` missing (DREAM couldn't connect to any
OTP 26+ node). See `~/audits/dreamvm/triage/_MASTER-REPORT.md` and memory
`project_v0_4_phase2_audit_triage`. No agents in flight; main is green.
Next: the v0.5 milestone plan -- fold in the deferred v0.5-substrate set
below + the audit's documented deferrals (K3 reduction-accounting
sub-project; no-.beam-float-execution; idle-process timer wakeup; >64-bit
inline-literal loader; send-to-down-node node-layer contract).

**LANDED this pass (49 commits, all gated, final preflight green):** every
real bug and missing BIF closed -- erly drift fix; A.6 exact int/float;
A.7/A.8; A.10/A.11 jit; F.3+A.2 (Ctx GAT, apply_fun unsafe + BifCtx
gone, interp `forbid(unsafe_code)`, ETS ctx); B.4 name registry; B.8
apply/2 + send-by-name; A.16; signal cluster (A.15 fix + A.3 preempt +
A.15-completeness + A.1/A.13/A.14/B.10 verified); A.12 hibernate roots;
A.18 recursion depth-guard; 5 data BIFs + io:format + phash2 (OTP-28
verified) + term_to_binary/binary_to_term (new `dreamvm-etf` crate,
distribution deduped) (B.5/B.6/B.7/B.11/B.12); catch-stacktrace shape +
process_info self-stacktrace (A.9/#43); float Display (OTP Ryu,
fuzz-verified); tokio-runtime safety (#41); E.10 extend hardening;
hygiene/verify (D.1/D.3/D.7/E.2/E.3/E.4/E.5); proptests (C.6/C.7/B.1);
ETS stress (C.5); behaviour failure tests (C.3 + C.4 partial); ETF
DRIFT-1 fix (E.7); F.1 dispatch modularization; F.2 layer-8; timer
wheel (A.4/A.5/F.4). Section G erly concerns handed off.

Also landed (the "address everything positive, even minor" pass):
C.1 oracle entries (un-deferred via scheduler-driven oracle); D.2
fixture rename; D.4 verified (DREAMVM_DEBUG_SCHED env-gated, clean);
D.5 (g1d_sup_probe confirmed live); D.6/D.8 (stray debug eprintln
removed + stale doc field-names fixed); D.9/D.10 (status audit clean +
CHANGELOG); Term::nil(); send_after/3,4; io:format ~i/~t directives;
get/put dual-reg documented (load-bearing for IR lowering); #44 JIT
cache-key on canonical atom; verifies #5 (atom-packing safe) / #6
(process_info dual-dispatch safe) / #9 (Pid+Ref roundtrip; Port
deferred). 49 commits total since v0.4.0; final preflight green;
2 ignored tests (both documented substrate gaps).

**RESIDUAL (genuinely can't move cheaply now):**
- **C.2** -- HO BIF oracle-driver extension (oracle entries for
  maps:map/filter/fold/foreach). Meaty oracle-infra work; queued for a
  fresh context window. The one addressable item deliberately deferred.
- **E.1** -- REASON_CODE_MASK retro-audit; LOW / likely-moot (the mask
  fix landed at G2-main, so any test depending on the old mask would
  have been caught then). A quick confirm-only.
- **Substrate-blocked v0.5** (need infra, not laziness): timer
  idle-wakeup + timed-`receive` wall-clock (scheduler park loop);
  remote-process stacktrace (per-proc saved stacks); `binary_to_term
  [safe]` (multi-tenant); long-HO-BIF preemption/trapping + the full
  apply_fun trampoline (>256 recursive closures); io:format
  group-leader routing + `~p` pretty-print + `~g` tighten; Port
  serialization (V4_PORT_EXT); supervisor max_restarts (cascade LOGIC
  unverified -- the c4 test is one of the 2 ignored, blocked on
  timed-receive); phash2 fun/resource; Signal::Down producer;
  Vm::load_bytes silent-replace; timer ref counter; F.1-remainder
  (no forcing function -- net-negative per simplicity.md).
All recorded in post-v0.4.md; fold into the v0.5 plan.

**Erly drift watch.** `../erly` changes under us; build breaks on
upstream API drift (removed variants/new fields/changed sigs) are
expected -- accommodate minimally on the dreamvm side, don't fix erly,
route genuine erly concerns to Section G. Seen: `DistEvent::Unsupported`
removal; `pending_signal_wakeups` rename.

**Worktree gotchas (recurring -- two confirmed incidents this audit pass):**

- **Always rebase onto LOCAL `main`, not `origin/main`.** The remote is never
  pushed; `origin/main` is stale by definition. Run `git rebase main` (not
  `git rebase origin/main`) inside the worktree before the first commit.
  Rebasing onto a stale base caused cherry-pick conflicts and silently dropped
  commits during the post-v0.4 audit wave.

- **Verify commit count before deleting a worktree branch.** Before the
  coordinator runs `git branch -d` on a merged worktree branch, verify:
  (a) `git status` inside the worktree is clean -- no uncommitted files, no
  stash entries; (b) `git log main..BRANCH` shows 0 commits (all commits
  have landed on main). A silent fast-forward failure or a dropped commit bit
  us twice in the audit pass.

- **cwd drift**: always verify `pwd` starts with the expected worktree path
  before any Edit/Write; cherry-pick and git operations from the wrong cwd
  can corrupt unrelated worktrees.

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

**Prior v0.4 chunk detail**: See `CHANGELOG.md` `[0.4.0]` entry and
`git log v0.3.0..v0.4.0 --oneline` for the canonical per-chunk history.
(Per-chunk SHAs removed from this plan per the no-SHA-in-durable-docs rule.)

See `git log v0.4.0..HEAD --oneline` for the full post-v0.4 commit list.
See `CHANGELOG.md` `[Unreleased]` for the Phase-2 audit summary.

## Up next

v0.5 milestone plan. See `docs/design/02-roadmap.md` for the
milestone arc. Fold in the deferred substrate set below + the
audit-documented v0.5 deferrals before starting the first v0.5 chunk.

### v0.5 named work items (from audit deferrals)

These are documented with engineering reasons; each needs a scope doc
entry before implementation starts (ADR 0005).

- **Float-opcode execution**: `fmove`/`fadd`/`fsub`/`fmul`/`fdiv` family
  + FP exception model (`erts/emulator/beam/instrs.tab`). DREAM cannot
  execute float arithmetic from bytecode today. Coherent sub-project;
  partial implementation without the exception model produces wrong output.

- **Idle-process timer wakeup**: scheduler park/unpark loop integration
  with the timer wheel. Processes in `receive ... after Timeout` do not
  wake when the timer fires. Requires a "timer fires -> unpark process"
  hook in the scheduler; the timer wheel shipped but the integration point
  is missing.

- **`>64-bit` inline-literal loader**: `erly-beam-disasm` raises
  `IntegerTooWide` for inline integers beyond i64; the IR loader does
  not yet promote these to `Repr::BigInt`. Erly-coordinated fix (the
  disasm crate must expose the raw bignum bytes, not just the error).

- **`erlang:error/3`** (EEP-54 `error_info` map): 3-arg form adds
  `{error_info, Map}` to the exception. No current Phoenix-path consumer;
  the 2-arg form covers the v0.5 acceptance test. BIF-surface sweep item.

- **Distribution malformed-peer-reason validation**: incoming EXIT / DOWN
  reason terms not validated for shape; malformed peers can propagate junk.
  Cookie-authenticated peers are partially trusted at v0.3-v0.4; full
  validation is a trust/resilience item for v0.5 multi-tenant scope.
  See `docs/crates/dreamvm-distribution.md` "Post-v0.4 deferrals".

- **Send-to-registered-port delivery**: `erlang:send/2` (and `!`) to a
  registered port name queues but the port driver does not deliver it;
  requires real port mailboxes in `dreamvm-port` (v0.5 port-mailbox work).

- **Oracle generators as true regenerators**: `gen-*-oracle` xtask
  subcommands are spot-checkers (verify a subset against live OTP), not
  full regenerators. Deferred ADR-0008 design decision on whether to make
  them full regenerators; provenance headers are honest today.

### K3 reduction-accounting sub-project (deferred from audit)

One coherent v0.5 chunk: per-BIF reduction costs proportional to input
size (crypto/lists/io), JIT reduction decrement (fcalls in JIT shims),
GC reduction charge, BIF trapping convention, fcalls carry-forward in
scheduler. Do NOT implement piecemeal; design the full reduction model
first, then land as a unit.

### Substrate-blocked items (carried from post-v0.4 residual)

- HO BIF oracle entries (needs `.beam` fixtures with real funs; C.2).
- REASON_CODE_MASK retro-audit (E.1; low, likely moot -- mask fix landed).
- Timer idle-wakeup (see float/idle-process items above).
- Remote-process stacktrace (per-proc saved stacks).
- `binary_to_term [safe]` (multi-tenant path).
- Long-HO-BIF preemption + full apply_fun trampoline (>256 recursive closures).
- io:format group-leader routing + `~p` pretty-print tightening.
- Port serialization (V4_PORT_EXT).
- supervisor max_restarts cascade (blocked on timed-receive).
- phash2 for funs and resources.
- Signal::Down producer.
- Vm::load_bytes silent-replace.

## Soon

v0.5 begins next. The headline acceptance test: a 3-node DREAM cluster
running Phoenix LiveView with Phoenix.PubSub + Phoenix.Presence across
nodes, TLS, hot code reload. New crates: `dreamvm-config`,
`dreamvm-logging`, expanded pg host-side (scope server),
ThroughputPolicy (second `SchedulingPolicy`), visible-real-node
distribution (inbound acceptor + EPMD registration), Tier 2 JIT
specialization. Depends on erly-concurrency Wave 6 + Wave 8.

## Eventually

See `docs/design/02-roadmap.md` for the v0.5+ milestone arc.
v0.5 ships the Phoenix LiveView clustered acceptance test (the headline
goal). 1.0 sweep follows per ADR 0007.

## Recent discoveries

(empty -- post-v0.4 audit complete; all findings routed.)

## Open questions

- **Oracle generators: spot-checkers vs true regenerators.** All `xtask
  gen-*-oracle` subcommands are OTP-driven spot-checkers by design today,
  not TOML regenerators. Whether to build true live-OTP regenerators is a
  deferred workspace-wide ADR-0008 decision (no forcing function yet).

- **Pre-v0.5 independent audit re-run (recommended).** 60 commits of new
  surface landed since the last audit; a fresh independent audit against
  the current tree is the highest-value external check before v0.5 build
  begins (especially the new oracle `expected_reason` values). Maintainer
  call.

RESOLVED since this section was last written: the `--features unsafe-jit`
CI gate (now in `cargo xtask preflight`) and the signal-drain
consolidated review + 13-cell composition-matrix property test (review
came back clean; matrix test landed).
