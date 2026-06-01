# DREAM plan

The rolling plan: *Now* plus the immediately-next item, and the
forward-looking framing around them. Past items are pruned; the doc is
forward-looking and stays small because the loop reads it every session.

The **durable queue** -- decided-but-not-yet-done work behind *Now* --
lives in `backlog.md`, not here. **Per-crate engineering detail** lives
in each crate's `docs/crates/<name>.md` *Deferred* / *Out of scope*
section. This doc carries neither; it names the current work-unit and
points at the others.

Target: <=250 lines. A growing backlog is `backlog.md`'s problem, not a
reason to bloat this doc.

See `loop.md` for how to update this file.

## Update protocol

- *Now* is **only** in-progress work plus the immediately-next item.
  Not a running history of the phase. Once a chunk reaches DoD, its
  narrative moves to *Last completed*.
- *Last completed* is **capped at one item** and overwritten on each
  chunk completion -- not appended to. The git log is the canonical
  history; this section is the most-recent hand-off for an agent
  picking up cold.
- A "chunk" is the DoD-reaching unit, not the commit -- a buildout that
  ships across buildout + review-fix + status-flip commits is one
  chunk; replace *Last completed* when the chunk lands, not after each
  commit within it.
- *Recent discoveries* gets distilled and emptied at each loop step. A
  non-empty section after a commit means the loop was not followed.
- *Eventually* mostly points at the roadmap; do not duplicate it.
- Queued work behind *Now* goes to `backlog.md` (cross-cutting in full;
  per-crate as a one-line survey pointer whose detail lives in the
  crate's scope doc). It does NOT accumulate here. *Open questions* is
  for genuinely-undecided items only -- decided-not-done is backlog.

## Context: why this plan was rebuilt

The previous plan modelled v0.5 as a set of feature chunks (A/B/C/D/K/Z
tiers) bolted onto a working substrate. Running the *real* provisioned
Phoenix tree (OTP 28.3 / Elixir 1.19.4 / Phoenix 1.8.7) proved otherwise:
**booting a real Elixir/Phoenix OTP application is "the rest of being a
real BEAM node" -- a substrate program, not a test flip.** This plan
supersedes the chunk model with a **prereqs-first boot-substrate
program** (Phases 0-7), settled against the erly-prep assumptions in
ADR 0011 and `docs/stewardship/erly-boundary.md`.

## What already works (green on `main`)

The BEAM-node half: 3-node TLS distribution cluster, EPMD registration,
mesh formation, crash / nodedown at the dist-link level, on-demand code
loading from disk, the unified single-scheduler run-loop (reductions +
BIF trap/resume + node drive loop), the Rust `application_controller`
(`dreamvm-application` + the `dreamvm_app_master` boot protocol +, since
the Phase 3 design pass, the `dreamvm_boot_driver` BEAM-side script
driver), pg cross-node convergence, and the **G1a** cluster acceptance
(formation + crash handling across 3 real OS processes over mTLS).

Phase 0 (dispatch foundation) and Phase 1 (file I/O, erly-first) closed;
Phase 2 (dual-impl scaffolding + BIF gap-fill batches 1-5) closed. Phase 3
is the empirical boot loop, in flight; see *Now* below.

## What blocks the Phoenix headline (verified)

1. **The OTP kernel/stdlib boot.** The empirical loop's current target;
   each iteration surfaces one missing primitive.
2. **The Elixir + `:logger` + Phoenix/bandit runtime boot** on top of a
   booted OTP. Same loop, on a deeper stack; phases 4-5.

## The empirical loop (Phases 3-5)

The middle phases are not a fixed checklist; they are a serialized,
instrumented **boot -> observe next blocker -> implement -> repeat**
loop. The instrument is the probe at
`crates/dreamvm/tests/phase3_otp_boot.rs` (`#[ignore]`d so
`just preflight` stays green; run with `--ignored --nocapture` plus
`DREAMVM_TRACE_DISPATCH=1` to see the current surface). Single stream;
one missing primitive at a time.

## Verification gate (the tag bar)

The headline tags only when the real 3-node Phoenix acceptance passes on
the **real binary**:

```sh
cargo build --release -p dreamvm-cli && just acceptance
```

`just acceptance` runs the **6 G1b assertions** against three real
`dreamvm-cli daemon` OS processes over mTLS. No in-process "3 logical
nodes" shortcut (mock-the-VM anti-pattern).

---

## Now

**Phase 3 iteration 6 -- `apply/3` auto-load + `ets:whereis/1`.** The
probe's typed `BootExecError::KernelProcess` from
`logger_server:start_link/0` is currently `{error, undef}` with a
stacktrace that stops at the boot-driver frames. The structural cause:
`erlang:apply/3`'s intercept raises `undef` immediately when the target
module is missing from `ctx.module_table`, bypassing the auto-load hook
that regular `CallExt` uses. With auto-load wired in, `logger_server`
will load, the call chain will descend into it, and the next real BIF
gap (`ets:whereis/1`, named in the dispatch trace inside
`logger_config:new/1`) surfaces.

**Definition of done:** the probe's typed reason names a *different*
surface than the current `undef` (likely `ets:whereis/1` undef) AND the
captured stack includes at least one OTP frame
(`logger_server` / `gen_server` / `proc_lib`). When the probe's
`is_running("kernel")` assertion eventually goes green, drop `#[ignore]`
in the same commit and Phase 3 joins the regular gate.

## Last completed

**Phase 3 design pass (5 commits between iteration 5 and iteration 6).**
Six known design issues batched ahead of the loop so subsequent
iterations name *new* surfaces rather than re-discovering the same
structural ones. Detail in git log; collapsed per the overwrite rule.

- Dispatch trace fires on intercepts (`DispatchOutcome::Intercept`
  added; intercept arms emit).
- `dreamvm_app_master.beam` moved from `dreamvm-test-fixtures` to
  `dreamvm-application` as a production fixture; `Scheduler::new`
  lowers + registers it.
- `handle_load_application` emits OTP-shaped
  `{error, {Charlist, FName}}` errors so
  `application:ensure_all_started/1`'s explicit pattern-match fires.
- `AppKeys` covers OTP's full `get_key` surface (13 keys; batch-closes
  the `{badmatch, undefined}` iteration class).
- `BootExecutor` drives the new `dreamvm_boot_driver.beam` -- inline
  `apply` on a stable process with `trap_exit = true`, matching
  `init.erl::do_boot/2`. Closes the Phase 3 architectural blocker.
- `BuildStacktrace` opcode + boot-driver `Class:Reason:Stack` catches
  -- typed `BootExecError`s now carry OTP-shaped stacktrace lists.

**Earlier Phase 3 iterations 1-5** landed the probe + disk-based `.app`
loading + `optional_applications` + master pre-staging +
kernelProcess-pid extraction. Git log has the per-iteration narrative.

## Up next

Once iteration 6 lands and the next surface is named, that becomes
*Now*. The `backlog.md` *Phase 3 design-pass follow-ups* section carries
the queued items behind iteration 6 (small cleanups + opcode test +
documentation fixes) -- pull from there when iteration 6 is done.

## Soon

**Phase 4 -- Elixir + `:logger` boot (empirical loop; the long pole).**
Same loop, on top of a booted OTP. The Elixir runtime + `:logger`
surface the bulk of the missing C-BIFs.

**Phase 5 -- Phoenix + bandit boot (empirical loop).** Same loop, on
top of a booted Elixir. Endpoint supervisor, PubSub, Presence, bandit
HTTP.

## Eventually

**Phase 6 -- the 6 G1b assertions (task #25)** on the real binary (the
verification gate above). The G1b harness is pre-wired; flipping the
`#[ignore]`d assertions on once the app boots is a small change.

**Phase 7 -- release close-out.** G2 smoke personas (#26); Z4 perf
(#31, gates the tag, `<=1.5x` C BEAM + cold start); Z5 release-readiness
walks (#32); Z6 tag (#33). The quality tail (pg churn hardening, K1
robustness, match-spec loose-equality, pdict-through-HO-BIF,
async-IO delivery hardening) is in `backlog.md`.

See `docs/design/02-roadmap.md` for the milestone arc; the post-v0.5
north star (erly's OTP-service hosts on `NodeSubstrate` + DREAM's VM
substrate) is in `backlog.md`'s *Standing background threads*.

## Task-list reconciliation (the #1-72 map)

The open tasks map onto the phases as follows; the closed tasks built
the foundation ("what already works" above).

| Phase | Open tasks |
| ----- | ---------- |
| 0 -- Dispatch foundation | (done; #71 closed) |
| 1 -- File I/O | (done; #70 closed via 1A+1B+1C+1E+1F) |
| 2 -- Dual-impl + gap-fill | (done; setup + batches 1-5) |
| 3 -- OTP boot | #72 (empirical loop, OTP leg) |
| 4 -- Elixir/:logger boot | #72 (empirical loop, Elixir leg) |
| 5 -- Phoenix/bandit boot | #72 (empirical loop, Phoenix leg) |
| 6 -- G1b assertions | #25 (Phoenix-boot acceptance) |
| 7 -- close-out | #26, #31, #32, #33 + quality tail in `backlog.md` |

**#72** ("boot the Elixir + logger + Phoenix OTP application tree") is
the empirical loop itself; it spans Phases 3-5 and is not a single
chunk.

## Scope decisions (v0.5, carried)

- **OTP-AC is the v0.5 boot driver (ADR 0011).** The Rust
  `application_controller` (`dreamvm-application`) coexists as the
  selectable alternative + benchmark substrate;
  temporary-pending-convergence onto erly's OTP-service hosts.
- **File I/O + io_lib are erly-first**
  (`docs/stewardship/erly-boundary.md`): consume `erly-file-host` +
  `erly-io-lib`; DREAM keeps the thin registration / dispatch wrapper.
- **Acceptance = representative committed LiveView fixture, DB-free,
  3 real OS processes.** Counter + PubSub + Presence; deps built (not
  committed) per ADR 0010; `just acceptance` spawns three
  `dreamvm-cli` processes.
- OTP stays pinned at 28.3 (bump only if a Phoenix dep forces it);
  cross-node reload is `code:load_file`-style (`relup` / `appup` /
  `release` off the critical path).

## Recent discoveries

(empty -- the Phase 3 design pass routed prior discoveries to
`backlog.md` *Architecture follow-ups* and `backlog.md` *Phase 3
design-pass follow-ups*; see the *Update protocol* note above on the
loop's expected state for this section.)

## Open questions

Genuinely-undecided items only. Decided-but-not-done work is in
`backlog.md`; per-crate questions live in each crate's scope-doc *Open
questions* section.

- pg `data_publisher` (OTP-29) vs legacy `sync` (OTP 23-28) wire-form
  compat.
- OTP 28.3 -> 29 coordination with erly (DREAM bumps deliberately).
- Oracle generators as true regenerators vs spot-checkers -- deferred
  ADR-0008 decision; no forcing function this milestone.
- `erly-file-host` host-loop shape (driver-supplied waiting) vs DREAM's
  trap/resume convention -- confirm the seam matches the K1 async-BIF
  trap model when a Phase 3 iteration drives `file_server_2`.

## Erly drift watch

`../erly` changes under us; build breaks on upstream API drift are
expected -- accommodate minimally on the dreamvm side, do not fix erly,
route genuine erly concerns to the erly workspace. The erly-prep this
program assumes (`NodeSubstrate` seam, `erly-file-host`, `erly-io-lib`
consumption) is coordinated through the erly workspace.

**Verify erly-prep before consuming new erly surface.** Phase 0 (BIF
dispatch) was DREAM-only -- started regardless of erly. Before pulling
new erly surface, confirm the erly-prep actually landed on erly `main`
(check erly's `docs/process/plan.md` *Last completed* / erly `main`; do
not assume the prep is in place from this plan alone).
