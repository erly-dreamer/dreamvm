# DREAM plan

The rolling plan: *Now* plus the immediately-next item. Past items
are pruned; the doc stays small because the loop reads it every
session.

The **durable queue** -- decided-but-not-yet-done work behind *Now*
-- lives in `backlog.md`, not here. **Per-crate engineering detail**
lives in each crate's `docs/crates/<name>.md`. This doc carries
neither; it names the current work-unit and points at the others.

Target: <=250 lines. A growing backlog is `backlog.md`'s problem,
not a reason to bloat this doc.

See `loop.md` for how to update this file.

## Update protocol

- *Now* is **only** in-progress work plus the immediately-next
  item. Not a running history of the milestone.
- *Last completed* is **capped at one item** and overwritten on
  each chunk completion -- not appended to. The git log is the
  canonical history.
- A "chunk" is the DoD-reaching unit, not the commit.
- *Recent discoveries* gets distilled and emptied at each loop
  step. A non-empty section after a commit means the loop was not
  followed.
- Queued work behind *Now* goes to `backlog.md`. *Open questions*
  is for genuinely-undecided items only.

## Where DREAM is

**v0.6 shipped** (v0.6.0 tagged 2026-06-30, internal milestone gate). Full OTP
parity (no known incompatibilities), multi-node Phoenix LiveView with cross-node
presence (`just acceptance` 23/23), empty BEAM-shaped parity backlog. Perf was a
REPORT, not a gate.

**v0.7 is the current target: the performance + native-code release.** The goal
is parity-or-better (ADR 0023, dropping the 1.5x ceiling). The program -- goal,
meter, experiment lab notebook, deeper-investigation queue -- lives in
`docs/perf/`; the forward backlog is in `docs/process/backlog.md` (now the
v0.7-and-beyond queue). 1.0 follows v0.6 after the API soak per ADR 0007. See
`docs/design/02-roadmap.md` for the milestone arc.

## Now

**(No active work -- clean stopping point, 2026-07-05, origin/main `ab06294e`,
full-workspace-green 726 suites / 0 FAILED.)** The steward asked to pause for a
couple of days.

**v0.7 = FULL OTP PARITY, "NO SURPRISES" BAR**: anything a standard OTP 29 build
does, DREAM does too -- no `notsup`/`badarg`/stub where the reference succeeds;
behavioral parity AND performance parity. v0.7 is **complete and verified except
one localized+parked serving item**:

- **Behavioral-parity surface VERIFIED-CLOSED**: `bif-gap-sweep` ZERO, a latent-gap
  sweep found no hidden gaps, the 3 it surfaced resolved (dist_exit_link, both ssh
  gaps via the general active-mode framing fix, rolling_upgrade re-classified NORTHSTAR). NIF
  surface complete; exotic crypto is ADR 0026 (`pure-Rust OR +C`, sole residual
  SLH-DSA on the stable crate); `re` PCRE2-exotic is ADR 0009 (libpcre2 feature).
- **Deep substrate SHIPPED** (all were "documented-blocked", all buildable): off_heap
  message fragments, mid-run JIT preemption, `+stbt` real affinity + full topology/
  7-spread/`cpu_topology` parity, multi-scheduler `statistics` run-queue/active-task
  keys, `schedulers_online` surplus-thread parking, busy_dist_port TRUE process-suspend
  ACTIVATED (erly `enqueue`/`try_flush` producer, erly main advanced), never-reading-peer
  serve-loop wedge fixed (erly non-blocking `poll_inner`).
- **Perf-half is a REPORT** (ADR 0019/0020/0023), re-measured 2026-07-05 no-regression
  (fib 16.1x, sieve 9.1x, factorial 0.36x faster; `docs/perf/status.md`). The dispatch
  cliff (interp vs BeamAsm-JIT) is the documented co-equal lever.
- **THE ONE PARKED ITEM -- the serving steal-ON core-scale flip.** Serving is
  CORRECT at steal-OFF (shipped, compute-steal default-ON); steal-off is a legitimate
  v0.7 state since the perf-half is a report. The ~1/36k orphan was driven through
  14 hops: HOPs 1-10 (executable proofs + teeth, incl. HOP 8's 320k-migration
  real-thread fault-inject rig) FALSIFIED the scheduler/migration/save_ptr/wakeup/
  ref-match line; HOPs 11-14 (REPRODUCE-AND-INSTRUMENT in the real +S4 daemon)
  LOCALIZED it to a finite-timeout `gen:do_call/4` clause-B alias abandoned in the
  mint->pre-park window under steal-on, before its `demonitor` -> alias leaks + reply
  orphans to `handle_info`. NOT flipped (unpinned bug; never flip on an unreproduced
  race). The HOP 15 lead + the instruments are research assets on the
  `lane/serving-async-request` branch; do NOT re-chase the falsified seams.
  Full 14-hop narrative: `docs/perf/experiments/serving-multisched-stall.md`.

Small open follow-ups (parked, not started): compare_refs ignoring `creation` (a
latent cross-node ref-equality edge), and the serving HOP 15 flip. The forward queue is
`backlog.md`; per-crate detail in `docs/crates/`.

---

**v0.6 keystone history** (C4 copying collector, Chain-A `file_server_2`
boot, the R1-R7 release-handling series) is durable in the design docs:
`docs/design/c4-copying-collector.md` (S0-S5 + C2-C15),
`docs/design/release-handling-and-dist-applications.md` (R-series), and the
probe/test files they cite. Pruned from this doc per the update protocol
(2026-07-03); git history carries the full arc.


## Remaining / next (forward-looking)

The forward queue behind *Now* is `backlog.md` (the v0.7-and-beyond queue)
plus `docs/perf/investigate-later.md` (unmeasured perf levers). The
v0.7 differential-tail worklist below is the parallel-fan-out INDEX into
backlog anchors; it fills sessions the NIF track cannot parallelize into.

(The v0.7 forward queue is `backlog.md` `# v0.7`; the ranked parity-tail
worklist that used to live here is retired -- everything landed, stale-retired,
or ADR-decided.)

## Last completed

**v0.7 substrate + serving-localization stretch (2026-07-05), origin/main
`ab06294e`, full-workspace-green.** Shipped every "documented-blocked" substrate
item (off_heap fragments, mid-run JIT preemption, `+stbt` full topology/spread
parity, multi-scheduler `statistics` keys, `schedulers_online` parking, busy_dist
TRUE process-suspend activated via the erly `enqueue`/`try_flush` producer);
verified the behavioral-parity surface closed (bif-gap-sweep zero + a latent sweep);
fixed real gaps the review discipline surfaced (`msacc:print` crash, never-reading-peer
serve-loop wedge, `code:get_doc/1`, the sieve harness `~p`-wrap, fixture-provenance
escript path); re-measured the compute microbench (no regression). Drove the serving
steal-ON flip through 14 hops to a precise LOCALIZATION (a `gen:do_call/4` clause-B
alias abandoned in the mint->pre-park window under steal-on) -- not flipped, parked
with the instruments + fault-inject rig committed as research assets;
serving stays correct at steal-off. Gates: `just gate`, full workspace (726 suites/0
FAILED), `check-fixture-provenance`. Full serving narrative: `serving-multisched-stall.md`.


## Scope decisions (v0.5 -> v0.6 carry-forward)

- **OTP-AC is the boot driver** (ADR 0012). The Rust-AC was
  retired from main; preserved on `rust-ac` branch. Revival
  requires a fresh ADR with a real trigger.
- **File I/O + io_lib are erly-first**
  (`docs/stewardship/erly-boundary.md`): consume `erly-file-host`
  + `erly-io-lib`.
- **Acceptance harness extends to v0.6**: from "Phoenix boots"
  to "Phoenix runs production-grade under load" -- concurrent
  sessions, cross-node Presence churn, rolling reload mid-traffic,
  partition+heal, BEAM-developer first-day flow.

## Known landmines

Surface when a chunk reaches them. Detail in `backlog.md`.
(Dispatch/worktree landmines live in `orchestration.md`.)

- **Bit-syntax non-ASCII correctness sweep.** The `Inspect.Reference`
  non-ASCII codepath + `json:decode` non-ASCII still want a bit-syntax
  correctness sweep against the `Repr::BitBinary` interpreter (probed
  clean in isolation; see backlog).
- **C4 collector flag-day is the `Term`-rep exclusion window.** No other
  `Term`-touching chunk may run concurrent with the C4 cons-variant
  ownership flip (the RAII-cons -> GC-owned young-heap flag-day). The
  remaining Term-rep work (N4 bignum/float guard, native-record)
  serializes around it (ADR 0013 / the N3 playbook).
- **Multi-scheduler / serving steal-on.** Cross-table migration + socket-follow
  LANDED (the R6 keystone); the ADR-0014 loom DoD + the R6 seam-repair are green. The one
  remaining seam is the serving steal-ON flip -- serving runs steal-OFF (correct,
  the compute-steal half is default-on); the ~1/36k orphan is localized+parked
  (do NOT flip on it, do NOT re-chase the falsified seams). See
  `docs/perf/experiments/serving-multisched-stall.md`.
- **Phase 1b pty test race.** One path hangs on the dev-container pty's
  master-to-slave forwarding limit. `#[ignore]`'d; un-ignore once the
  substrate change is confirmed sound under the multi_thread runtime.
- **`Inspect.Reference` non-ASCII node-name residual.** The production
  `ref_to_list` divergence is fixed (numeric channel_no); the remaining
  low-priority residual is non-ASCII node names hitting ArgumentError via
  Elixir's `IO.iodata_to_binary`.
- **CLI panic on user-supplied input** -- UX failure; partially
  addressed (too-long app name now returns usage error).

## Recent discoveries

(Empty per the update protocol. Discoveries get distilled into
durable destinations: scope docs, backlog, memory, ADRs.)

## Open questions

Genuinely-undecided items only. Decided-but-not-done is
`backlog.md`; per-crate questions live in each crate's scope-doc
*Open questions* section. Resolved questions are removed -- the
decision's durable home is its ADR + the design / scope doc, not a
"DECIDED" record left in place here.

(None open. The recent narrow-`Term`, JIT-Tier-2, NodeSubstrate-seam,
multi-scheduler, and observability decisions are settled in ADRs
0013-0017 and the design docs they cite.)

## North star (post-v0.6)

The `dreamvm-node-substrate` seam converges DREAM onto erly's
OTP-service hosts (ADR 0011, `docs/stewardship/erly-boundary.md`).
v0.6 ships on the OTP-faithful path; convergence is a 1.x or 2.0
program. Erly side (`erly-node-substrate`,
`erly-node-substrate-conformance`) is already in flight.
