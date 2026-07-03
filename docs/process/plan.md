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

**PIVOT 2026-07-03: the NIF track (the native-code half of v0.7) is the
active program.** R6 serving scale-out (ADR 0022 FIFO-safe migration) is
PARKED as the next headline lever behind it: serving stays steal-off for
correctness, and the R6 gate is a multi-daemon timing property needing a
serving-load rig + quiet env this box lacks, while the NIF track is CT-gated
and fits the sandbox. The NIF design program is fully resolved (fork
decision, boundary contracts, sequencing, bench gates) --
`docs/perf/experiments/nif-abi.md` is the track home; the NIF-0 ADR is the
first chunk.

Execution sequence (updated 2026-07-03 after the first lane batch):

1. DONE -- **UAF triage**: the migration-churn UAF does NOT reproduce (it
   was the tid_term bug; 22/22 ASan clean under shipped defaults) AND the
   arc-A lens found + fixed a NEW shipped UAF (system_monitor/profile opts
   stored in process-independent statics without off-heap detach). The
   "unique violator" completeness claim is falsified TWICE now --
   proactive Term-in-static sweep queued in backlog `## Other resilience`.
2. DONE -- **P1+P2 panic fixes**: RustProcess panics contained as
   `rust_panic` abnormal exits (VM survives); host-task panics surfaced via
   `spawn_supervised` (all 8 spawn sites). P3-P7 land with their owning
   chunks.
3. DONE -- **NIF-0**: ADR 0025 adopted. Also done in parallel: the NIF-1
   de-risking prototype (zero-cost Env CONFIRMED; layer-5 generic
   refinement; 18-site wake inventory; B1 bench skeleton -- all on
   `perf/nif1-env-prototype`) and the `dreamvm-test` facade (merged).
4. DONE -- **NIF-1** (the native boundary). Checkpoints 1+2 landed earlier
   (wake consolidation `Process::wake_eligible()` + reserved
   `trap_wants_mailbox`; the dormant layer-5 Env facade; the NativeOutcome
   fold -- `BifReturn` GONE, B1 measured fib -3.3%/sieve -1.3%). The C slice
   landed 2026-07-03 (`feat(nif1): unify process-BIF registry onto the
   inventory path`): the 118-entry hand-wired `PROCESS_BIF_REGISTRY` arrays
   (bif-erlang + bif-ssl) folded onto the `inventory::submit!`/collect path,
   shared `ProcessBifRegistration`/`ProcessBifFn` homed once in
   `dreamvm-process`, macro emits the submit for `wants_process` (suppression
   gone), and `ProcessBifTable::new` builds from inventory with a LOUD
   duplicate-MFA collision naming BOTH origins (constructed-input
   `#[should_panic]` test). D was ALREADY SATISFIED (BifRef bakes at module
   load; 5 genuinely-dynamic intercept arms stay per-call). Gates cleared:
   transitional audit reconstructs the retired 118 entries EXACTLY (0
   divergences), clean workspace 639/0, `just gate`, conformance 11/11,
   full `just acceptance` 23/23. Net -972 lines.
5. DONE -- **NIF-2** (typed conversion: `FromTerm`/`IntoTerm` + derives in
   the new `dreamvm-nif` + `dreamvm-nif-derive` crates, Env-free both
   directions, atom-table-free decode, real-`.beam` dogfood; merged
   852055aa) and **NIF-3** (resources round two -- typed `Resource<T>`
   downcast via `FromTerm`, `on_owner_down` hook fired in the exit sweep
   before GC force_close via a Weak registry, `dream:resource_info/0,1`,
   P3 poison + P7 drop-catch; merged 242999e4, workspace 671/0 + acceptance
   23/23).
6. DONE -- **NIF-4 + NIF-5 first surface** (merged bd8515ba). NIF-4a: the
   cancel-on-drop token + unifying the file `trap_io` helpers into
   `trap_io_cancellable`, gated by `should_offload()` (offload only under a
   MULTI-thread runtime; inline under current-thread `run_scheduled` /
   no-runtime epp -- one predicate that subsumed the epp no-runtime panic fix,
   [[project_interp_two_execution_modes_trap_runtime]]) with a SECOND axis for
   cheap high-frequency ops (`read_pos` seek/truncate run inline via
   `run_io_inline`, never park -- folding them into the parking path regressed
   DETS both on perf and ordering, caught pre-push by acceptance,
   [[project_dirty_bif_traps_dont_resolve_in_run_scheduled]]). NIF-4b: the
   `#[bif(schedule="dirty_cpu"|"dirty_io")]` macro (per-arg owned `FromTerm`
   marshaling before spawn_blocking, borrowed-param + schedule/wants_process
   compile_fail, panic->`error:rust_panic`). NIF-5: `dreamvm-bif-zstd`
   (`zstd:compress/1` + `decompress/1`) via **Route A** (native-BIF-wins over
   loaded `zstd.beam`, the crypto precedent -- no interp surgery) over the C
   `zstd` crate (**libzstd 1.5.7, Daniel-ratified** -- no sound pure-Rust
   encoder, so ADR 0021 necessary-FFI like `ring`; byte-match by construction).
   Differential (ADR 0008) green BOTH paths: sync facade + a daemon-offload
   harness; decompress byte-exact vs OTP frames, compress cross-impl round-trip
   (non-byte-compared output is a documented principled divergence). Gates:
   workspace 676/0, acceptance green incl. the DETS diffs, B7-by-construction.
   **The core NIF track (NIF-0..NIF-5 first consumer) is COMPLETE.**
7. **NIF-5 follow-ons (incremental, optional).** Round out the specced first
   zstd surface: `compress/2` (`#{compressionLevel=>N}`) + `decompress/2`;
   then the larger `Resource<T>` streaming/context + dictionary surface, the
   `term_to_binary(T,[{compressed,zstd}])` erts path, and the crypto streaming
   surface (the second `Resource<T>` consumer). esock stays consumer-gated
   (out of the first wave). Parallel fillers done 2026-07-03:
   known-limitations sweep (12 fixed), EEP-76 = real gap (backlog), time-warp =
   non-gap (backlog). Erly-side v0.8 head start DONE (timer contract +
   gen_server timeout leg, erly main).

**v0.7 state (compact).** `unsafe-jit` is DEFAULT-ON (ADR 0024): self +
mutual recursion native, Tier-2 fixnum arith/comparison/Y-operand fast
paths, PGO release recipe (`just release-pgo`, ~11-22% on top); fib
70x -> 19.3x, sieve ~8.1x vs OTP; the PGO'd JIT binary beats the old
interpreter build on pure message-passing (carrying cost erased). R6 compute
half landed (steal-on-idle default ON; the +S8 regression was the trace-gate
Arc RMW, fixed); serving runs steal-OFF pending ADR 0022 FIFO-safe migration
(the 10.8k rt/s curve rode unsafe migration and is VOID -- real serving
scale-out is the parked R6 work). Two shipped correctness bugs found by the
first +S serving curve, both fixed + acceptance-validated (steal-leak
serving stall; ETS tid_term UAF). Full detail: `docs/perf/status.md`, ADR
0023/0024, and `docs/perf/experiments/{jit-recursion-deopt,jit-net-win,
pgo-release-build,serving-multisched-stall}.md`. Remaining v0.7 behind the
NIF track: R6 serving scale-out, cross-node dist ASan (cluster-gated),
fun-closure lazy-detach (meter landed), BOLT (env-blocked), the zeek MAYBE
tail, and `docs/perf/investigate-later.md`'s attributed levers.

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
v0.6-residual worklist below is the parallel-fan-out INDEX into backlog
anchors for differential-tail work; it fills sessions the NIF track cannot
parallelize into.

## v0.6-IN worklist (ranked)

The parallel-fan-out driver. Ranked biggest/hardest first. This is an INDEX --
full detail lives in `backlog.md` at the named section anchor (no duplicated
descriptions). Gate: **CT** = `cargo test --workspace` (+`cbeam_peer`); **ACC** =
`just acceptance` / 2-node-daemon / liveview; **ERLY** = erly worktree; **DOCS**.
Effort: S/M/L/XL. Every lane writes a FAILING-FIRST test and confirms it fails on
origin before fixing (a passing failing-first = already-fixed -> groom, don't
double-fix). `[*]` = a code lane is already in flight.

### T1 -- keystones (gate the headline)
1. Chain A `file_server_2` sole front door (erly `get_until` + retire intercept) -- [ERLY+ACC | L] -- `## Application / OTP`
2. Phoenix.Tracker.Shard 3-daemon noproc race -- [ACC | L] -- `## pg`
3. Minor/major-GC young/old-limit runaway (latent) -- [CT | L] -- `## GC + reduction model`
4. user_drv interactive edit-chord differential + job-control verify `[*]` -- [ACC | S] -- `## Observability / introspection` -- stack SHIPPED (OTP user_drv/group/edlin on the prim_tty NIF surface); residual coverage only, no longer headline-gating
5. rpc:call/4 end-to-end + dist group-leader I/O routing -- [ERLY+ACC | L] -- `## Distribution`

### T2 -- substantial, mostly CT
6. pg per-scope host-isolation BIF-dispatch wiring -- [CT/ACC | M] -- `### BEAM-compat divergences`
8. native-record repr (`Repr::NativeRecord`) + put_record/6 -- [CT | XL, trigger-gated] -- `# Concrete v0.6-IN`
9. inet recv packet named modes / `{mode,list}` / active delivery `[*]` -- [CT | M] -- `### BEAM-compat divergences`
11. code-server boot-preloaded protocol registry `[*]` -- [CT | M] -- `## Code loading`

### T3 -- 2-node / cluster difftests to add (ACC)
17. pg dist-acceptor-wire oracle + `Signal::Down` cleanup -- [ACC/CT | M] -- `## pg`

### T4 -- medium code/wire (CT)
19. pg demonitor/2 self-mailbox flush -- [CT | M] -- `### BEAM-compat divergences`
20. export dual-source-of-truth (`function_exported/3`) -- [CT | M] -- `### BEAM-compat divergences`
21. process-flags stored-but-ignored audit -- [CT | M] -- `## Process model + signals`
22. fprof `return_to`/`{cp}` + IP-tracer port wiring -- [CT/ACC | M] -- `## BIF surface gap-fill` / `## Observability / introspection`
23. system_profile event hook points -- [CT | M] -- `## Production monitor hooks`
24. zlib:deflateParams/3 stream continuity -- [CT | M] -- `### Stdlib coverage gaps`
25. native coverage BIFs (`code:coverage_*`) -- [CT | M] -- `## Stdlib BIFs`
26. `.erlang` startup file (Chain C) -- [ACC | M] -- `## Compat-binary tree`
27. code_change/3 in hot reload -- [CT | M] -- `## Application / OTP`
28. rex gen_server auto-start on dist boot -- [ACC | S/M] -- `## Compat-binary tree`
29. ERTS break-menu info keys -- [CT | S/M] -- `## Observability / introspection`
30. mix test meck/`code:load_binary` + telemetry -- [ACC | M] -- `# Migration documentation`
31. erts_debug:flat_size big-map HAMT residual -- [CT | M] -- `## Term representation`
32. allocation-pressure per-BIF GC budget -- [CT | M] -- `## GC + reduction model`

### T5 -- small / cleanup (CT), parallel filler
33. fun `erlang:halt/0` via native HO BIF flush-drain -- [CT | S] -- `### BEAM-compat divergences`
34. `*_existing_atom` `.beam` end-to-end differential -- [CT | S/M] -- `### BEAM-compat divergences`
35. dynamic-apply Steps 3-4 residual -- [CT | S] -- `### BEAM-compat divergences`
36. inet strict-unknown-option flip -- [ACC | S] -- `### BEAM-compat divergences`
37. inet `+fnl`/`+fnu`/`+fna` warning-mode suffix -- [CT | S] -- `### BEAM-compat divergences`
38. re `{offset,N}` option -- [CT | S] -- `### Stdlib coverage gaps`
39. process_flag(error_handler) Elixir coverage -- [CT | S/M] -- `## Process model + signals`
40. old-gen initial capacity (BEAM starts at 0) -- [CT | S] -- `## Arena`
41. dispatch-trace consolidating helper -- [CT | S] -- `## Observability / introspection`
42. crash-report stacktrace depth/shape (investigate) -- [CT | S] -- `## Observability / introspection`
43. -eval/escript boot-tail stacktrace fidelity -- [CT | M] -- `## Observability / introspection`
44. retire put_chars/setopts/getopts intercepts -- [CT | S] -- `## Stdlib BIFs`
45. daemon banner `NodeTerminated` eprintln gating -- [CT | S] -- `### BEAM-compat divergences`
46. workspace Cargo version 0.4.0 bump -- [CT | S] -- `### BEAM-compat divergences`
47. bindings-aware oracle assertion + centralize test-fixtures dep -- [CT | S] -- `### Test-infra + oracle discipline`
48. sequential_trace_token live 5-tuple -- [CT | L] -- `## Process model + signals`
49. SASL reports + logger_olp full smoke (Chain A) -- [ACC | M] -- `## Observability / introspection`
50. reconnect backoff for `reconnect_dropped` -- [CT | S] -- `## Distribution`

### Fan-out grouping (non-conflicting lanes)
- **dreamvm-gc/term**: 3, 7, 31, 32, 40 (term-rep #7 SERIALIZES -- one at a time)
- **dreamvm-bif-inet/network**: 9, 16, 36, 37
- **dreamvm-bif-pg/host-runtime**: 6, 17, 19 (+ #2 tracker = own hard lane)
- **dreamvm-interp/sched (signals)**: 20, 21, 33, 34, 35, 41, 42, 48
- **dreamvm-cli/boot (App/OTP)**: 11, 26, 27, 28, 29, 43, 45, 46
- **observability/trace**: 12, 22, 23, 25
- **distribution/cluster (ACC)**: 13 -> 14/15, 5
- **erly worktrees**: 1 (`get_until`), 5 (rpc), 6 (cross-node scope tag)
- **test-infra**: 10 (loom), 47

Excluded (principled scope, NOT this worklist): the two scheduler run-queue
ordering FIDELITY items, B1/`net_kernel` + mnesia oracle residuals, the liveview
env-degradation entry, and the `# v0.6-CONTINGENT` / `# v0.6-OUT` / v0.7-perf tail.

## Last completed

**NIF-4 + NIF-5 first surface: the dirty scheduler + zstd, the core NIF track
closer (2026-07-03, merged bd8515ba).** NIF-4 = the cancel-on-drop token +
`trap_io_cancellable`, gated by a TWO-axis rule: `should_offload()` (offload
only under a multi-thread daemon; inline under `run_scheduled`/no-runtime) AND
park-only-for-long-blocking-ops (`read_pos` seek/truncate run inline via
`run_io_inline`, never park). The macro `#[bif(schedule="dirty_cpu")]`
(owned-arg `FromTerm` marshaling, borrowed-param compile_fail). NIF-5 =
`dreamvm-bif-zstd` (`zstd:compress/1` + `decompress/1`) over libzstd 1.5.7
(ADR 0021 necessary-FFI, Daniel-ratified -- no pure-Rust encoder), Route A
native-BIF-wins (crypto precedent, no interp surgery), differential green both
the sync facade and a daemon-offload harness (decompress byte-exact vs OTP
frames). TWO regressions caught pre-push by MY validation and fixed: the epp
no-runtime trap panic, and the DETS perf+ordering regression from parking
cheap file ops. Gates: workspace 676/0, acceptance green incl. DETS diffs.
**Closes the core NIF track (NIF-0..NIF-5 first consumer).** Prior *Last
completed* (NIF-1 39f4f357, NIF-2 852055aa, NIF-3 242999e4) are in git +
`nif-abi.md`.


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
- **`apply_fun` external-fun trap path -- DONE.** Multi-item
  `ets:foldl/foldr` (and the native lists/maps HO BIFs) now trap+resume
  across every item: `ApplyFunContinuation::EtsFold` carries the
  iteration state, `resume_ets_fold` re-`setup_closure_entry`s the next
  item, and a `.beam` callback that parks on a `receive` parks+resumes
  per item. Proven by `dreamvm/tests/ets_foldl_receive_park.rs`
  (5 items, 5 park+resume cycles) and `ho_bif_preempt.rs`. The sync
  fallback remains only for callbacks `setup_closure_entry` cannot lay
  out (native-BIF MFAs run inline / unloadable modules), which cannot
  park anyway.
- **Multi-scheduler residuals.** Cross-table process migration
  mid-flight is NOT wired (the `Stealer` seam is in place; the
  migration-FIFO-flush loom harness is owed), and the per-seam loom
  harnesses named in ADR 0014's DoD still owe coverage. Ports pin to
  their owner scheduler until migration lands. See
  `docs/design/multi-scheduler-runtime.md`.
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
