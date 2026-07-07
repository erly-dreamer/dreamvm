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

**v0.7 perf campaign, next pickup (2026-07-07).** Continue the
performance-parity program from the completed next-wave batch. Behavioral
parity is verified closed; the remaining v0.7 half is still performance parity
under ADR 0023's parity-or-better bar. The measured gap remains structural:
interpreter dispatch plus Cranelift native-path breadth vs BeamAsm.

Current lane: refresh the profiles for the remaining compute-heavy native rows
before choosing the next JIT lever. The static-BIF append lane is no longer the
largest integrated row after the JIT static `erlang:++/2` `CallExt` lowering,
and the next `tailchain` profile closed the old `shim_store_int` top symbol.
The latest branch oracle before W26 (REPS=5, 2026-07-07) showed: `tailchain`
10.94x, `mutual` 10.89x, `fib` 9.29x, `ring` 7.30x, `callext` 6.63x,
`gen_server` 6.41x, `sieve` 5.98x, `callext_bif` 4.91x, and `factorial` 0.39x
PASS. The W26 normal release oracle matched OTP on every covered workload; its
small OTP compute timings were noisy, so the focused frame-pointer A/B is the
performance evidence for that chunk.

The post-fix `callext_bif` path has the generic intercept chain,
`BifTable::dispatch`, the short-list append `Vec` allocation, the repeated
call-profile registry probes, the generated cost-function walk, and the
unconditional no-trace arg array removed. The non-tail `CallExt` opcode also
bypasses the shared MFA-resolution funnel for this exact static BIF when
debugger and breakpoint reroutes are inactive. The nil-RHS append case now
validates and returns the original LHS rather than copying it, following OTP's
append fast lane. The hot type-test and comparison guards now branch through
the loop-local `ip`, removing the old guard-helper/canonical-state flush from
the top profile. The hot successful dispatch path now returns `Ok(())` instead
of materialising `DispatchStep::Continue`, moving same-run drop glue from 10.16%
to 1.05% self time. The untraced, no-`save_calls` static append opcode path now
also stays on loop-local `ip` and `fcalls`, removing the canonical bridge from
that hot call. The JIT now treats the cached static append `CallExt` as a local
BIF-shaped opcode inside self-tail loops, lowering it through a narrow native
append shim and deopting on failure so the canonical `CallExt` exception path
still owns errors. Raw integer stores now inline the hot fixnum-over-fixnum case
and fall back to `shim_store_int` only for bignum promotion or heap-slot
replacement. The next lane should profile the post-W26 compute rows before
changing code; plausible suspects remain native tail-cycle accumulator
propagation across SCC members, Tier-2 coverage holes, slab-observing shims,
residual `Term` drop/clone, or dense select lowering if fresh evidence puts
those paths on top. Avoid re-pulling the borrowed-key / cached-miss experiment
unless a fresh profile explains its prior static-BIF regression.

The residual scheduler candidate is now narrower: the post-fix `ring` profile
has the direct value scans themselves on top (`pids_with_pending_introspect`,
`pids_with_pending_traps`, and `pids_with_spawn_intents`). A pending-work index
or counter could skip those scans entirely on no-op slots, but it needs a
mutation-site audit before implementation. A conservative counter prototype
exists in a side worktree, but it is not landed and should not be counted until
it has release A/B, docs, and gate evidence.

The v0.8 conflict check for the current JIT store work remains clear: the landed
change uses the already-public `dreamvm_term::fixnum` constants, does not freeze
new `Term` layout details, does not touch `#[bif]` macro codegen, and does not
expand `ProcessBifCtx` or `BifReturn` surfaces.

Recently closed perf lanes that should not be re-picked: large dense
small-integer `select_val` indexing, scheduler code-change Vec reuse,
binary-match u64 reader reuse, atom-name compares without BIF-local cache locks,
ETS table object counts for `info(size)`, the JIT recursion-mode segment
lattice, JIT exact small-integer branch / select lowering, the
`cranelift_jit::backend` release-log suppression, the static `erlang:++/2`
call_ext early BIF path, the direct static append dispatch path, the combined
call-profile gate, the direct append single-walk cost path, the direct
`CallExt` append opcode path, the nil-RHS append fast lane, local hot-guard
dispatch, the hot continue return-channel split, the append local-state split,
the JIT static append `CallExt` lowering, the JIT fixnum store drop skip, and
the JIT inline fixnum store, and the ring pending-scan scheduler drain fix.

Avoid re-pulling the `call_ext` borrowed-key / cached-miss fastpath until its
static-BIF regression is root-caused. The allocation target remains valid, but
the 2026-07-07 attempt was reverted after `callext_bif` A/B.

Definition of done for the next lane:

- Measure before changing, preferably with both the focused Criterion row and a
  release-binary interleaved A/B when the row can affect `perf-throughput`.
- Keep the change self-contained, fresh-eyes-review non-trivial code, and run
  the relevant focused tests before integration.
- Update the matching experiment / scope docs and route found-but-not-fixed
  items before moving another candidate into *Now*.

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

**Inline JIT fixnum stores (2026-07-07).** The post-W25 `tailchain` profile put
`shim_store_int` at 33.50% self time. Tier-2 raw integer stores now range-check
the result, verify the old X slot is a fixnum, and write the tagged word inline;
bignum promotion and heap-slot replacement still fall back to the existing
drop-safe shim. Focused frame-pointer release A/B moved
`jit_tailchain:run/1 100000000` 1.215s -> 982.6ms, a 1.24x speedup, with `fib`
and `rec_mutual` positive and `ring` neutral. The normal release throughput
oracle matched OTP on every covered workload.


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
