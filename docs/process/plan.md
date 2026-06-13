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
   half: **S0 (rootset), S1 (copy-into seam), S2 (the isolated Cheney
   kernel), S3a (the scheduler arena seam), and S3a' (the slot-stable-arena
   prerequisite) are LANDED.** S2 is the reachability-tracing copying
   kernel behind `unsafe-arena` (default OFF) -- `Region` / `evacuate` /
   the two-cursor `cheney_collect` scan / `bulk_reclaim` in
   `dreamvm-gc::collector`, over the raw-cons primitives (`ConsPtr`, the
   `TAG_MOVED` forwarding mark, the region-private `Slab`) in
   `dreamvm-term::arena_kernel`. ISOLATED (NOT wired to the live GC) +
   Miri-gated (copy-once / improper / 50k deep / multi-slab / dead-cells /
   cyclic, all GREEN). S3a installs/clears the per-process `Region`'s
   `current_arena` pointer on context-IN/OUT.

   **S3a' (the slot-stable-arena prerequisite) is now LANDED -- the
   section-8.1 blocker is CLEARED.** The young `Region` is now
   `Box<Region>` on `ProcessHeap` (section 8.1 option B): the boxed arena's
   heap allocation is move-stable, so a mid-slot `ProcessTable` rehash (or a
   migration-via-inbox `Process` move) memcpies the `Box`'s pointer and
   leaves the `Region` put. `young_region_ptr` returns the heap address
   (`&raw mut *self.young_region`); `dreamvm_gc::region_is_empty_via_ptr`
   is the typed deref side (`dreamvm-term` cannot name `Region`). A
   rehash-survival test (`dreamvm-process::boxed_young_region_survives_table_rehash`,
   behind a `dreamvm-process/unsafe-arena` passthrough) forces the exact
   `HashMap` rehash the blocker named and asserts the pointer is unchanged +
   still derefs -- Miri-green; reverting to an inline `Region` fails it (the
   address moves), so the `Box` is load-bearing. SAFE + INERT with the flip
   OFF; ADR-0014-preserving (the PCB stays by value, one field gains a heap
   box); the default build is byte-identical.

   **S3b C1 (the `Region` layer move) is now LANDED; S3b C2 (the atomic
   flip) is BLOCKED on a fifth coupled component the model omits.** C1 moved
   `Region` (+ `region_is_empty_via_ptr`, + the new `region_bump`) down into
   `dreamvm-term::arena_kernel` (layer 4), leaving the Cheney scan
   (`evacuate`/`cheney_collect`) in `dreamvm-gc::collector` importing the
   relocated type. SAFE + INERT (both behind `unsafe-arena`, default OFF;
   `cons_alloc` does not yet consult the arena), `check-layers` green (no
   upward `dreamvm-term -> dreamvm-gc` edge -- SE-1 resolved), the default
   build byte-identical. **C2 is BLOCKED: section 9 omits boxed-interior cons
   scanning.** A boxed payload (`Tuple`/`SortedMap`/`Fun`/`HamtMap`) can hold
   cons Terms whose cells are arena-resident (the ubiquitous `{ok, [1,2,3]}`
   / map-with-list-value shape, reachable only *through* the box). The
   implemented `cheney_collect`/`evacuate_word` skip boxed words
   (`ConsWord::Other => word`) -- they never scan *into* a box to evacuate +
   rewrite its interior cons, so under the flip those interior cons cells are
   bulk-reclaimed while the still-RAII box dangles: a use-after-free. This is
   a real fifth coupled component (a boxed-interior scan-and-rewrite, needing
   new mutable-interior `arena_kernel` primitives + recursion through nested
   boxed), absent from both the S2 kernel and section 9's enumeration, and
   its **`HamtMap` (imbl persistent/structurally-shared) case has no sound
   in-place-rewrite design** (mutating a shared cons word aliases every
   clone). Per the project discipline (a correct "blocked, here is the
   precise reason" beats an unsound forced flip), C2 is not landed; the
   criterion is moot (no sound flip to bench -- benching the unsound path is
   fabrication). The next attempt must design the boxed-interior trace
   (including the HamtMap sharing resolution) before the flip. Full analysis
   in `docs/design/c4-copying-collector.md` section 9.8.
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
