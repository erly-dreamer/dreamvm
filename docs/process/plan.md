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

**Phase 3 iteration 10 -- `os:system_time/1` + investigate "run queue
drained while boot driver still alive".** With iter 9 landed
(spawn_monitor/1 + the pdict /0 forms), the probe descends much
further: `kernel:start/2` runs `logger:internal_init_logger`,
`logger:set_primary_config/2`, `logger:allow/2`, then hits
`os:system_time/1 -> undef` (called from logger's macro_log machinery
to stamp the boot message) repeatedly. The driver then stalls with
`run queue drained while boot driver still alive` -- the boot driver
is parked waiting on a message from a process that has nothing more
to do.

Two surfaces to close in iter 10:

1. **`os:system_time/1`** -- OTP `bif.c::os_system_time_1`. Takes a time
   unit atom (`seconds`/`millisecond`/`microsecond`/`nanosecond`/
   `native`) or a positive integer (per-second resolution) and returns
   the wall-clock time in that unit. DREAM already has the time epoch
   infrastructure under `bif_erlang::stdlib::monotonic_time/1`; mirror
   it for `os:` with wall-clock-anchored rather than monotonic.

2. **Run-queue stall.** The driver's `handle_kernel_process` after the
   iter-7 register-drop returns immediately on `{ok, Pid}`. So the
   stall is most likely inside the *kernel apply* itself: `kernel:start
   /2`'s `supervisor:start_link({local, kernel_sup}, kernel, [])` spawns
   a supervisor child that waits in `proc_lib:init_ack` for the
   parent's `{Init, ok, Pid}` message. The DREAM scheduler runs the
   parent (boot driver) until it issues `receive`, then has no other
   runnable processes; the supervisor child never gets scheduled
   because its `spawn_intent` was never drained. Investigate whether
   the iter-7 spawn_opt/2 path correctly enqueues the new process for
   scheduling, vs only recording the intent.

**Definition of done:** the probe surfaces a different stall reason
than `run queue drained` AND the trace shows logger emitting at least
one `macro_log` -> backend dispatch (proving the kernel:start init
chain ran end-to-end). When the stall is fully resolved,
`ctrl.is_running("kernel")` will follow from the `start_application
/2` success path; if that requires extra wiring it becomes iter 11.

## Last completed

**Phase 3 iteration 9 -- `erlang:spawn_monitor/1` + the pdict /0
intercepts.** spawn_monitor/1 implemented as a thin shim over
`spawn_opt/2` with `[monitor]` synthesised inline; closes the
spawn-side gap for OTP behaviours that monitor their workers
atomically. The pdict /0 family (`get/0`, `erase/0`, `get_keys/0,1`)
landed as inline intercept arms next to `get/1` / `put/2` /
`erase/1` -- each /0 form needs the running process's pdict, which a
stateless BIF cannot reach, so the intercept is the right home.
The two together pushed the probe from the iter-8 controller-state
stall into a substantially deeper boot path (logger config + primary
config setup all green); the new surface is iteration 10's
`os:system_time/1` + run-queue stall.

**Iteration 8** never materialised as a standalone surface: the
iter-9 BIFs unblocked enough of `kernel:start/2` that the controller
state gap became a downstream symptom of the scheduling stall rather
than its own surface. Iter 10 picks up there.

## Up next

Once iter 10's two pieces land and the next surface is named, that
becomes *Now*. The `backlog.md` *Phase 3 design-pass follow-ups*
section carries the queued items behind iteration 6 (small cleanups +
opcode test + documentation fixes) -- pull from there when an
iteration window opens.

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
