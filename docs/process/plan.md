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

**v0.5 shipped.** Phoenix LiveView clustered (3 nodes, PubSub +
Presence, TLS, hot reload) passes on `main`. The headline
acceptance is green.

**v0.6 is the current target.** Production-grade BEAM replacement:
full OTP parity (no known incompatibilities), comparable-or-better
performance vs C BEAM on the named workloads, empty BEAM-shaped
backlog. 1.0 follows v0.6 per ADR 0007. See
`docs/design/02-roadmap.md` for the full v0.6 scope and
`docs/process/backlog.md` for the v0.6 work queue.

The v0.6 backlog was reshaped from the audit; ~200 cross-cutting +
per-crate items grouped into clusters (substrate / GC + reduction
model / term repr / distribution / process model / BIF surface /
stdlib BIFs / network+TLS / crypto / file I/O / code loading / ETS /
OTP application / port / compat-binary tree / observability / test
discipline / reduction-cost model). Some items are CONTINGENT on
the perf bar (JIT Tier 2, X-reg scale, CATree ETS, etc.); some are
explicitly OUT (multi-tenant, WASM, embedded, OTel stack).

## Now

**The two keystones of v0.6: build the C4 copying collector, and boot
`file_server_2` through the kernel supervisor (Chain-A AC boot).** The
substrate arcs (narrow `Term`, multi-scheduler runtime, the
NodeSubstrate seam, the observability surface) substantially landed; the
v0.6 readiness audit (`docs/process/v0.6-readiness-audit.md`) is the
authoritative inventory of what is done vs what remains. Two of the
three v0.6 gates are still materially open, and these two items lead:

1. **C4 copying collector (`docs/design/c4-copying-collector.md`, S0-S5).**
   The cons-cell slab pool (allocation half) is in. The *collection*
   half is now partly built: **S0 (rootset), S1 (copy-into seam), S2
   (the isolated Cheney kernel), and S3a (the scheduler arena seam) are
   LANDED.** S2 added the reachability-tracing copying kernel behind
   `unsafe-arena` (default OFF) -- `Region` / `evacuate` / the two-cursor
   `cheney_collect` scan / `bulk_reclaim` in `dreamvm-gc::collector`,
   over the raw-cons primitives (`ConsPtr`, the `TAG_MOVED` forwarding
   mark, the region-private `Slab`) in `dreamvm-term::arena_kernel`. It
   is ISOLATED (NOT wired to the live GC) + Miri-gated (copy-once /
   improper / 50k deep / multi-slab / dead-cells / cyclic, all GREEN);
   with the feature OFF the live VM is behaviour-identical.

   **S3a (the scheduler arena seam) is now LANDED -- the precondition the
   S3-attempt-1 analysis found was missing.** Each `ProcessHeap` owns a
   per-process young `Region` (behind `unsafe-arena`, `heap.rs`); the
   `dreamvm-term` `current_arena` thread-local was widened from the S1
   presence bool to a type-erased `Cell<*mut ()>` with
   `set_current_arena`/`clear_current_arena`/`current_arena_ptr`; the
   scheduler run loop installs the running process's `Region` on
   context-IN (`proc.heap.install_arena()`) and clears it on context-OUT
   (`dreamvm_gc::exit_arena()`), bracketing the slot like
   `set_current_pid`/`clear_current_pid`. **SAFE + INERT with the flip
   OFF**: `cons_alloc` does not consult `current_arena`, so cons still
   routes through the RAII slab pool and the `Region` stays empty (an
   explicit inert-with-flip-off test asserts it); with the feature OFF
   the heap carries no extra field, so the default build is
   byte-identical. Arena seam tests are Miri-green under the feature and
   the full `cargo test --workspace` differential suite is unchanged.

   **S3b (the atomic cons-ownership flip + boxed-trace reclamation) is
   BLOCKED.** The sharp edge S3a flagged turned out to be a real hazard,
   verified before any flip landed: the `current_arena` the flip would
   deref is installed as `&raw mut self.young_region`, the address of a
   field embedded inline in the running `Process`, which lives inline in
   `ProcessTable.processes: HashMap<ErlPid, Process>`. A mid-slot `spawn`
   inserts into that `HashMap` synchronously (the spawn BIFs call
   `table.try_spawn_*` -> `spawn_impl` -> `processes.insert` inside the
   dispatch block, NOT deferred) and can rehash, **moving the running
   process and dangling the installed `*mut Region`** -- a use-after-move
   the next `Term::cons` would hit. The table starts at capacity 0, so
   early spawns rehash routinely; this is the common shape, not a corner
   case. The obvious fix (box the whole `Process`) **violates ADR 0014's
   by-value `ProcessTable` invariant** (the lock-free per-instruction
   `get_mut` + move-via-inbox migration rest on it; the ADR rejects PCB
   indirection). So S3b needs a prerequisite chunk that gives the young
   `Region` a *slot-stable* address WITHOUT boxing the `Process`:
   recommended **`young_region: Box<Region>`** (heap-indirect the arena
   only -- address-stable across a `Process` move, ADR-0014-preserving,
   one alloc/process), or **move the active arena onto the
   scheduler-stable `Task`** (the dispatch loop already drives
   `task.interp` by stable `&mut` for the whole slot). Land that as a
   SAFE + INERT chunk (same posture as S3a), THEN re-attempt the flip.
   No code changed this pass beyond the blocker docs/comments; S2 + S3a
   remain green, default-OFF, byte-identical. Full analysis in
   `docs/design/c4-copying-collector.md` section 8.1. Gates for the
   eventual flip remain the full ADR-0008 differential + ADR-0009
   `unsafe-arena` >=20% sieve/ring criterion + Miri (deferred to the
   flip attempt; not measurable until the arena is stable).
2. **Chain-A `file_server_2` boot via the kernel supervisor.** The
   NodeSubstrate host seam is built and the file *surface* is closed;
   the remaining structural gate is booting `file_server_2` *through*
   the kernel supervisor. It un-ignores `net_adm:host_file` / `xmerl` /
   `dets` / the `peer` end-to-end test / `Config.Provider` / `RELEASES`
   and unblocks the largest slice of the application/OTP IN-backlog.

These two unblock the most downstream work; the rest of the v0.6 close
(perf-bar levers, the IN BIF/OTP surface drain, the perf rigs, the
push) is queued in `backlog.md` and sequenced in the readiness audit's
"to declare v0.6 done" checklist.

## Remaining / next (forward-looking)

The *Now*-adjacent slice behind the two keystones; full detail in
`backlog.md` + the readiness audit.

1. **Close the dispatch arc (A-series + N4) and re-measure fib.** Either
   it clears the 1.5x bar (unlikely alone) or it arms the ADR-0017
   Tier-2 trigger with the residual proven pure-dispatch -- the decision
   point ADR 0017 pre-specifies. Re-run `scripts/perf-throughput.sh` +
   `scripts/perf-spawn-rss.sh` under the multi-scheduler daemon.
2. **Scheduler/spawn + mailbox/messaging levers** for ring (~95x) and
   gen_server (~19x); fix the closure-spawn-child scheduling bug
   (`unlink_ack_protocol_passes`); land cross-table mid-flight migration
   + the remaining per-seam loom harnesses (ADR 0014 DoD).
3. **GC reduction-cost model (K3)** and the `garbage_collect/0`
   deferred-GC bug (gated on preemption wiring;
   `system_monitor_large_heap_fires` is `#[ignore]`'d for it).
4. **Narrow-`Term` N4 + N5** (bignum/float boxing perf guard; magic
   refs). Term-rep chunks serialize.
5. **Drain the v0.6-IN BIF/OTP-surface backlog**, prioritizing the known
   incompatibilities Gate 1 must surface (`process_limit`/`port_limit`
   defaults, `BangOpResult::Badsig` drop, `erlang:send/2` for ports,
   `Inspect.Reference` non-ASCII, the dispatch-shim `catch_unwind` /
   hard-`assert!` resilience gaps), then the larger
   surfaces (`release_handler`/relup, distributed applications, `re:`
   PCRE2, password hashing, mTLS residuals).
6. **Build the missing perf rigs** (Phoenix-under-load, distribution
   throughput, cold-start) and adjudicate the remaining bar classes.
7. **Push both mains** (DREAM + erly), respecting the erly/DREAM
   atomic-landing discipline for any trait-shape commit.

## Last completed

**The substrate-buildout session.** The narrow-`Term` tagged-word flip,
the N-thread multi-scheduler runtime, the NodeSubstrate-over-ProcessTable
seam, and the BEAM observability surface substantially landed, plus the
cons-cell slab pool (C4 allocation half) and ADRs 0013-0017. Git log is
the authoritative list; the design-doc status sections and
`docs/process/v0.6-readiness-audit.md` carry the per-arc landed-state.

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
  remaining Term-rep work (N4 bignum/float guard, N5 magic refs,
  native-record) serializes around it (ADR 0013 / the N3 playbook).
- **`apply_fun` external-fun trap path** still falls back to
  synchronous in the multi-item `ets:foldl/foldr` case. Single-item
  works via the `BifReturn::ApplyFunCall` substrate; multi-item
  needs the iteration state to survive a trap+resume. Required for
  `telemetry:*` intercept removal.
- **Chain A file_server_2 phase.** The Rust-AC intercept is retired
  and real OTP AC boots. The next hard gate is `file_server_2`
  booting via the kernel supervisor. Unblocks io_server Pid-device,
  dets, net_adm:host_file, xmerl, and several more.
- **Multi-scheduler residuals.** Cross-table process migration
  mid-flight is NOT wired (the `Stealer` seam is in place; the
  migration-FIFO-flush loom harness is owed), and the per-seam loom
  harnesses named in ADR 0014's DoD still owe coverage. Ports pin to
  their owner scheduler until migration lands. See
  `docs/design/multi-scheduler-runtime.md`.
- **Phase 1b pty test race.** One path hangs on the dev-container pty's
  master-to-slave forwarding limit. `#[ignore]`'d; un-ignore once the
  substrate change is confirmed sound under the multi_thread runtime.
- **`Inspect.Reference` format divergence.** DREAM's `ref_to_list`
  emits literal node-name codepoints vs OTP's numeric channel.
  ASCII-only "happens to work"; non-ASCII node names hit
  ArgumentError via Elixir's `IO.iodata_to_binary`. See
  `docs/process/inspect-reference-investigation.md`.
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
