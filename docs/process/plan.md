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

**The substrate-buildout session has landed. Four substrate programs
are DONE or near-done; the single biggest remaining perf lever (the
narrow-`Term` tagged-word flip, N3 step 4) is the headline next item.**
A large multi-lane session cleared the substrate decomposition + most
of the substrate programs the perf numbers pointed at (git log is the
record):

- **Narrow-`Term` (ADR 0013): N0-N3 step 3 LANDED.** N0 (shrink-the-
  enum: box rare large `Repr` variants), N1 (constructor-wrapping
  pre-pass isolating the rep to `term.rs`), N2 (dense node-index table
  + immediate pid/port packing), and N3 steps 1-3 (golden-vector oracle
  + `ReprView`/`ReprViewMut`/`ReprOwned` projection API + migration of
  every `Repr`-match site onto the projection) are all in.
  **N3 step 4 -- the tagged-word flip (the unsafe kernel that takes
  `Term` 56 -> 8 bytes) -- is the headline IN FLIGHT / next item.** It
  is one commit on one crate (`dreamvm-term`), gated by the frozen
  golden-vector + property + `.beam` differential oracles per the
  `docs/design/narrow-term-n3-playbook.md`. This is the deepest single
  perf lever the session set up.
- **Multi-scheduler runtime (ADR 0014): R1-R6 COMPLETE.** The
  decomposition (chunks 1-8: `Arc<Environment>` + `SchedulerId`) plus
  the full N-thread runtime landed: R1 (pid-home routing +
  `CrossSchedSignal`), R2 (per-scheduler MPSC inbox + slot-boundary
  drain), R3 (work-stealing deque backing), R4 (`fcalls`
  carry-forward), R5 (shared halt cell + runtime scheduler count), R6
  (N-scheduler thread spawn + work-stealing). See
  `docs/design/multi-scheduler-runtime.md` (Status: COMPLETE).
- **NodeSubstrate-over-ProcessTable (ADR 0015): C1-C8 LANDED.** The
  Chain-A keystone seam (C1 `DreamSubstrateTx` + `HostOp`, C2 scheduler
  drain, C3 `SupervisedFileHost` drive, C4 real-`.beam` file
  differential, C5 erly-conformance hook + the C5 pidgen-collision gap
  closed by C6, C7 code host, C8 io/group_leader host). The file
  surface is CLOSED (OTP-faithful `file:*`); the Tier-1
  pure-`'$gen_call'` hosts (code, io) are wired.
- **BEAM observability surface (ADR 0016): O1-O4c LANDED.** O1
  (trace match-spec evaluation), O2 (trace timestamps + scheduler/proc
  events), O3 (`system_monitor` busy_port/busy_dist_port/
  long_message_queue), O4a-O4c (the cross-process `process_info`
  introspection-signal substrate + the snapshot keys: dictionary,
  stack_size, catchlevel, label, backtrace, current_function/location,
  garbage_collection_info).
- ADRs 0013 (narrow Term, Accepted), 0014 (multi-scheduler, Accepted),
  0015 (NodeSubstrate seam), 0016 (observability surface), 0017 (JIT
  Tier 2 -- DEFER, substrate-first) are all written and decided.

**The perf bar remains ADJUDICATED + EXACT (unchanged this session).**
`scripts/perf-throughput.sh` (DREAM-vs-`erl` wall-clock, in-process
erl timer so ratios are exact) + `scripts/perf-spawn-rss.sh`
(peak-RSS-at-N-idle-procs) give the C-BEAM-relative verdict on time and
memory. The pre-substrate baseline: **4 of 5 compute workloads FAIL the
1.5x bar** (factorial 0.68x PASS; gen_server 17.5x, ring 98x, fib 125x,
sieve 1513x FAIL); per-proc memory **248 kB vs C BEAM 2.4 kB (~103x)**.
The root cause the whole substrate program targets: **`Term` was a
56-byte boxed enum** (explains fib's boxed-Int clones, sieve's
Box-per-cons, and the per-proc word bloat). The dispatch wins (A1-A3)
+ memory wins (`Task.module`->Arc, young-heap-grow-on-demand) + the
multi-scheduler `Arc<Environment>` already landed; **the narrow-Term
flip (N3 step 4) is the lever that closes the representation cost.**

## Remaining / next (forward-looking)

The substrate programs above are not yet fully closed; these are the
named follow-ons. Detail lives in `backlog.md`; this is the *Now*-
adjacent slice.

1. **N3 step 4 -- the tagged-word `Term` flip (perf headline).** The
   single biggest remaining perf lever. One commit, `dreamvm-term`
   only, oracle-gated per the N3 playbook. No other `Term`-touching
   chunk may run concurrent with it (ADR 0013). After it lands, N4
   (bignum/float boxing perf guard) + N5 (magic refs) follow.
2. **Post-substrate perf re-measurement.** Re-run
   `scripts/perf-throughput.sh` + `scripts/perf-spawn-rss.sh` under the
   multi-scheduler daemon (NOT single-shot `dream run`) after N3 step 4
   lands. This is the gate that decides whether any JIT Tier 2 trigger
   fires (ADR 0017: re-measure, then Tier 2 only if a workload still
   misses 1.5x AND the residual is dispatch-attributable).
3. **Observability O4d-O4e + O5-O8.** O4d (`soft_purge` /
   `check_process_code` via the introspection-signal frame scan -- the
   audit false-negative fix; unblocks Phoenix rolling-reload purge
   safety), O4e (remaining cross-process snapshot keys), then O5
   (IP-tracer port + `:dbg` smoke), O7 (trace differential oracle), O8
   (`dreamvm-trace` crate extraction). **O6 (`seq_trace` cross-node
   token propagation) LANDED** -- the token rides the dist `_TT`
   opcodes, gated by 2-node wire round-trips in both directions. The
   `seq_trace` *event* surface (system seq tracer + `{seq_trace, ...}`
   messages, local + cross-node) remains a distinct unbuilt chunk.
4. **NodeSubstrate C9-C12 (cluster hosts).** **C9 erpc is the next and
   needs an ATOMIC erly+DREAM landing -- see the flagged backlog item.**
   Then C10 (global -- forces the `SubstrateQuery` request/reply escape
   hatch), C11 (net_kernel -- nodeup/nodedown `SubstrateEvent`), C12
   (supervisor + gen_server -- the convergence payoff).
5. **`erlang:garbage_collect/0` deferred-GC bug.** The BIF sets the
   flag and the slot reaps frame-rooted heap before GC runs; depends on
   completing preemption wiring (`erlang:yield/0` is a no-op stub).
   `system_monitor_large_heap_fires` is `#[ignore]`'d for it.
6. **Cross-table scheduler migration (R-series follow-on).** R6 spawns
   N threads + steals work but does not migrate a running process
   between scheduler tables mid-flight; the `Stealer` seam is in place,
   the migration-FIFO-flush loom harness is owed.

## Last completed

**The substrate-buildout session, 2026-06-12.** N0-N3 step 3 (narrow
`Term`), R1-R6 (multi-scheduler runtime, COMPLETE), C1-C8
(NodeSubstrate-over-ProcessTable seam), O1-O4c (observability surface),
and ADRs 0013-0017. Git log is the authoritative list; the design-doc
status sections carry the per-chunk landed-state.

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

- **Bit-level binary repr LANDED (chunks 1-5).** `Repr::BitBinary` +
  match + construct + the `bit_size`/`byte_size`/`is_bitstring` BIFs +
  ETF `BIT_BINARY_EXT` round-trip are all in; 9 `bs_*` opcodes
  unblocked. Residual: the `Inspect.Reference` non-ASCII codepath +
  `json:decode` non-ASCII may still want a bit-syntax correctness
  sweep (probed clean in isolation; see backlog). `uri_string`
  unblocked separately via `erlang:split_binary/2`.
- **N3 step 4 is the `Term`-rep exclusion window.** No other
  `Term`-touching chunk may run concurrent with the tagged-word flip
  (ADR 0013 / the N3 playbook). Bit-binary, native-record, and
  magic-ref (N5) work all serialize around it.
- **`apply_fun` external-fun trap path** still falls back to
  synchronous in the multi-item `ets:foldl/foldr` case. Single-item
  works via the `BifReturn::ApplyFunCall` substrate; multi-item
  needs the iteration state to survive a trap+resume. Required for
  `telemetry:*` intercept removal.
- **Chain A file_server_2 phase.** The Rust-AC intercept is retired
  and real OTP AC boots. The next hard gate is `file_server_2`
  booting via the kernel supervisor. Unblocks io_server Pid-device,
  dets, net_adm:host_file, xmerl, and several more.
- **Multi-scheduler substrate R1-R6 COMPLETE.** The N-thread runtime
  landed (decomposition chunks 1-8 + R1-R6): `Arc<Environment>`, the
  cross-scheduler MPSC inbox, work-stealing deque, `fcalls`
  carry-forward, shared halt cell, N-thread spawn. Residual landmine:
  cross-table process migration mid-flight is NOT wired (the `Stealer`
  seam is in place; the migration-FIFO-flush loom harness is owed), and
  the per-scheduler loom harnesses on each seam are still being filled
  in per ADR 0014's DoD. See `docs/design/multi-scheduler-runtime.md`.
- **Phase 1b pty test race.** The multi_thread runtime landed for one
  path; the second still hangs on the dev-container pty's
  master-to-slave forwarding limit. `#[ignore]`'d; un-ignore once the
  substrate change is confirmed sound under the new runtime.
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
*Open questions* section.

- **DECIDED (2026-06-12).** `erly-file-host` host-loop shape vs
  DREAM's trap/resume convention. The two conventions do **not**
  conflict -- they meet at two different boundaries. The erly
  `FileHost` host loop (`host.mailbox().recv().await` +
  `handle_event`, ADR-0034 substrate-generic) runs inside a tokio
  task supervised by a DREAM `RustProcess`, exactly the proven
  `dreamvm-host-runtime` pg-host pattern (this is the "second host
  consumer" that the host-runtime *Generic host-trait adapter
  (Option B)* deferred entry named as its forcing function). The
  trap/resume model lives on the **caller** side: a BEAM process
  doing `gen_server:call(file_server_2, ...)` parks on the reply,
  not on the host loop. The adapter lives in `dreamvm-host-runtime`
  (generalised from pg-only to a small host-supervision substrate).
  Full seam in `docs/crates/dreamvm-host-runtime.md` *Deferred ->
  decided* + `docs/crates/dreamvm-bif-file.md` *Open questions*;
  backlog reframed under File I/O. **Not** an open question; it is
  queued Chain-A implementation work.
- **DECIDED (ADR 0017).** JIT Tier 2 go/no-go is settled: **DEFER,
  substrate-first.** The perf bar is MEASURED (4/5 workloads FAIL;
  `docs/process/perf-throughput-2026-06-12.md`) and the three converging
  analyses (ADR 0013) pin the root cause to the 56-byte boxed `Term`,
  which the substrate program (narrow-Term N0-N5, multi-scheduler ADR
  0014, dispatch-loop A1-A5) targets directly. The decisive external
  evidence: C BEAM's own JIT (BeamAsm) is a load-time template/copy-patch
  JIT that buys only ~2x over the OTP interpreter (OTP's own figure),
  while DREAM's gap is 17x-1500x -- so the gap is an interpreter
  representation cost, not a missing JIT, and a template JIT cannot close
  it. Tier 2 + the `dreamvm-types` lattice stay CONTINGENT; the bar is
  RE-MEASURED under the multi-scheduler daemon after the substrate wins
  land, and Tier 2 triggers only if a workload still misses 1.5x *and*
  the residual is dispatch-attributable. The perf bar gets a framing note
  (the oracle is BeamAsm-C-BEAM; the path is the interpreter). Full
  reasoning + trigger + Tier 2 definition in ADR 0017; recorded in
  `docs/crates/dreamvm-jit-cranelift.md` + `dreamvm-types.md`. **Not an
  open question.**
- **DECIDED (ADR 0013).** The narrow `Term` representation, the
  foundation-tier unsafe posture, *and* the `os:putenv`/`os:unsetenv`
  forbid-unsafe blocker are all settled by ADR 0013 (Accepted,
  2026-06-12). The rep is a low-bit tagged `u64` (not NaN-boxing) with
  immediate small int / atom / nil / local pid / port; the unsafe is a
  canonical audited kernel in `dreamvm-term` (amends ADR 0009), and the
  same `forbid`->`deny` + audited-wrapper posture is sanctioned for the
  BIF-tier OS wrappers -- unblocking `os:putenv/2` + `os:unsetenv/1`.
  Roadmap chunks N0-N5 live in the ADR + `backlog.md`'s Term-
  representation section. (Implementation is queued work, not an open
  question.)
- **DECIDED (ADR 0013).** Id-word table keying to retire the ref-
  normalize helpers: ADR 0013 §2 derives `creation` from the node-index
  table rather than storing it per value, so the timer/monitor/alias
  tables key on id-words alone (the OTP posture) and the three
  `normalize_*_for_lookup` shims collapse -- folded into chunk N2's
  node-index work.

## North star (post-v0.6)

The `dreamvm-node-substrate` seam converges DREAM onto erly's
OTP-service hosts (ADR 0011, `docs/stewardship/erly-boundary.md`).
v0.6 ships on the OTP-faithful path; convergence is a 1.x or 2.0
program. Erly side (`erly-node-substrate`,
`erly-node-substrate-conformance`) is already in flight.
