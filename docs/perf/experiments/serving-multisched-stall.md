# Multi-scheduler serving stall -- work-stealing leaked onto the serving path (RESOLVED -- serving steal-on flipped, HOP 15)

- **What**: under WebSocket serving load at `+S > 1`, individual clients stall
  forever after TCP/TLS connect (no channel-join reply or no first ping reply
  -- both are `read_frame` timeouts in the load client). On the pre-fix binary
  the per-client trip probability is ~100% (every client of 32 stalls, 0 rt/s);
  on other binaries it is ~2% (1 of 64). `+S 1` never trips. C BEAM never trips.
- **Status**: RESOLVED (2026-07-05, HOP 15) -- serving steal-on FLIPPED (see the HOP 15
  RESOLVED bullet + section). The historical narrative below (ROOT-CAUSED + MITIGATED 2026-07-03,
  then 15 hops of localisation) is preserved as the discovery trail. The residual +S4 steal-on
  misroute was a spurious `noproc` DOWN for a live migrated monitor target, fixed by the
  directory-authoritative monitor route; the gate is deterministically clean 5/5. The original
  MITIGATION status follows. See "Root cause" below. The
  "per-client race / layout-modulated" framing in the original characterisation
  was the *timing signature of an intermittent migration*, not a distinct
  join-path race -- the real bug is that steal-on-idle (the compute DEFAULT since
  the R6 decoupled-delivery merge) was also active on the SERVING path, where the
  migration-delivery seam is broken. The fix carves serving out of steal: it
  REMOVES THE TRIGGER (serving no longer migrates), it does NOT repair the seam.
  Seam repair (ADR 0022 follow-through) is the tracked follow-up that re-enables
  serving scale-out. A SEPARATE, still-OPEN arena UAF under migration churn (not
  masked for compute) is recorded below. **UPDATE (2026-07-03): the MESSAGE-class
  seam is now repaired -- the single-visibility-point ingest-before-push mechanism,
  loom-proven + wired for the message path; signal sites + socket-follow +
  env-blocked throughput gate still owed before serving flips steal-ON. See
  "## SEAM REPAIR" at the end.**
- **UPDATE (2026-07-05): the RECEIVER-SIDE alias model (OTP `handle_altact_msg`) is
  now LANDED -- alias-tagged sends convert-or-drop at the owner's signal-queue
  drain, not sender-side. It is a real BEAM-compat fix but does NOT close the gate:
  the +S4 steal-on misroute SURVIVES it (~1/36k, deterministic across 3 runs), so
  HOP 3's alias-deactivation diagnosis is NOT the flip blocker -- the residual is
  the serving-orphan selective-receive/wakeup skip. Flip stays BLOCKED. See "## HOP 4".**
- **UPDATE (2026-07-05, HOP 5): BOTH HOP-4 candidates executably closed. (b) the
  save_ptr-after-fold: PROVEN unreachable via the live flow (the tail theorem, now
  a regression guard), and the underlying `convert_signal_in_place` fold gap --
  real, the twin of `push_priority_message`'s `FS_SET_SAVE_INFO_FIRST` correction --
  is FIXED with a deterministic RED->GREEN. (a) the migration-transit re-arm:
  PROVEN robust (a consuming-receiver strand test wakes + consumes the buffered
  reply). Neither is the ~1/36k orphan; the flip stays BLOCKED. See "## HOP 5".**
- **UPDATE (2026-07-05, HOP 6): HOP 5's STRONGEST lead -- the decoupled-producer
  stale-home-wake path -- is FALSIFIED. Two deterministic tests now drive the
  producer-stage + post_wake-to-stale-home pair in the losing order (stage AFTER the
  migration completes; wake to the left home): BOTH GREEN. The stale-home wake is
  neither dropped nor mis-buffered -- three independent covers (install unconditional
  re-ingest+re-wake; forward-on-miss following the ALWAYS-published override; pack
  leaves the directory entry intact). No RED. The 1/36k orphan is NOT in the
  process/sched producer/wake/forward model; the prime remaining suspect is a
  genuine multi-thread status-vs-wakeup TOCTOU (the `Running`/`_ => {}` silent-drop
  arm of `drain_table_signal_wakeups`), a LOOM target. Flip stays BLOCKED. See
  "## HOP 6".**
- **UPDATE (2026-07-05, HOP 7): the status-vs-wakeup TOCTOU is now LOOM-PROVEN
  ROBUST. Scenario H (`loom_decoupled_inbox.rs`) models the cross-scheduler
  stage+wake racing the owner's park/dispatch status cycle, applying the wake
  against the full `drain_table_signal_wakeups` match (the `_ => {}` arm included);
  across every interleaving the parked receiver dispatches and consumes the reply.
  The `_ => {}` `Running` arm is architecturally unreachable for a live wake -- the
  wake-apply and the dispatch that sets `Running` are the SAME serial owner thread
  (both `drain_table_signal_wakeups` calls run before `pool.dequeue`/`status=Running`),
  and migration is a MOVE (no cross-thread status window). A negative control that
  FORCES the swallowed flip finds the orphan (teeth). NOTE: the first cut modelled
  the wake as a bare `AtomicBool` and went RED -- a LOOM ARTIFACT (reader-side RMW
  view-staleness), NOT a VM bug; the real wake is a queued channel signal, and the
  channel-faithful model is GREEN. Seven hops, no reproducible orphan. The honest
  perf-lever state is serving-steal-OFF; the flip needs a real multi-thread
  stress-repro rig or acceptance as research-grade. Flip stays BLOCKED. See
  "## HOP 7".**
- **UPDATE (2026-07-05, HOP 8): the REAL multi-thread stress-repro rig HOP 7 asked
  for is BUILT (`crates/dreamvm-sched/tests/serving_realthread_stress.rs` +
  `dreamvm_resources::fault_inject`) and the migration/reply/wake seam is ROBUST: 3
  real schedulers on 3 real OS threads driving the production steal + producer-wake
  handoff, with fault injection at every suspect seam, over **320,000 real
  cross-thread migrations -> 0 orphans**. A negative control that swallows the
  migration wakeup orphans **300/300 & 500/500** with the exact bug signature
  (reply in mailbox, receiver parked, never woken), so the rig has TEETH and the
  null is not vacuous. Eight hops -- five strand slices, loom G+H, and now real
  threads + fault injection -- none reproduce it. The residual is NOT in the
  `-process`/`-sched`/`-resources` machinery; the one remaining non-crate candidate
  is the interp NESTED selective-receive `save_ptr` path (out of this rig's scope).
  Flip stays BLOCKED; recommendation firmed: ship serving-steal-off, re-file
  core-scale as bounded research. See "## HOP 8".**
- **UPDATE (2026-07-05, HOP 9): the LAST concrete modeled candidate -- the interp
  NESTED selective-receive `save_ptr` path (HOP 5's out-of-crate, tail-theorem-latent
  lead) -- is now closed with a DETERMINISTIC real-`.beam` repro through the live
  interp Dispatcher (`nested_receive_saveptr` fixture, `dreamvm-interp`). A message
  matching the OUTER receive that is skipped while the process is parked in a NESTED
  inner receive is matched by the resumed OUTER receive, not orphaned -- GREEN,
  byte-matching the OTP 29.0.1 oracle (`probe -> late_payload`, `probe_multi -> [a,b]`).
  The single per-process save pointer is reset to the head on the inner match
  (`op_remove_message -> consume_current_message` sets `save_ptr = 0`, OTP
  `erts_msgq_set_save_first`), so the outer resume re-scans the whole queue. Teeth
  verified: breaking the reset (`save_ptr = i`) turns both probes RED with the exact
  `orphaned` symptom. No RED under correct code. The conversion-during-inner-receive
  vector is the composition of this interp sequencing with HOP 5's tail theorem
  (append-at-tail is depth-independent) -- both halves independently proven. Every
  modeled + real-thread candidate is now EXHAUSTED; serving-steal-off is fully
  substantiated. Flip stays BLOCKED (default-OFF); the live 1/36k race needs a
  full-daemon injection rig or acceptance, not another model. See "## HOP 9".**
- **UPDATE (2026-07-05, HOP 11): the orphan is now REPRODUCED in the REAL +S4 daemon
  and its full-state per-ref timeline CAPTURED (new instrument `dreamvm_resources::alias_trace`,
  env-gated + zero-cost default, 5 hooks: stage/convert/consume/deactiv/down). Caught
  5x deterministically. The snapshot OVERTURNS the HOPs 5-10 line: the reply is delivered,
  routed correctly, and CONVERTS with the alias ACTIVE at a tail-consistent slot
  (`slot == save_ptr`), then is consumed 8-20ms later by a HEAD-scan receive
  (`save_ptr == 0`, the gen_server MAIN LOOP -> `handle_info`), NOT a parked gen:call
  receive (which consumes in ~1us) -- the owner is RUNNING its main loop the whole time,
  with NO monitor DOWN and the alias NEVER deactivated. So it is an ALIAS-LIFETIME miss,
  NOT a lost wakeup / save_ptr skip: the migration/wakeup/save_ptr machinery is robust
  (correctly, per 10 hops) but was the WRONG seam. Reoriented root cause: the gen:call
  owner leaves its receive without deactivating the alias (OTP demonitors on success AND
  timeout to prevent exactly this), so a promptly-delivered reply becomes a mailbox
  message. Exact gen:call-exit mechanism is the one OPEN question -> next hop instruments
  the interp receive-resume + success-path demonitor. Flip stays BLOCKED. See "## HOP 11".**
- **UPDATE (2026-07-05, HOP 12): the interp receive-resume seam is now INSTRUMENTED
  (`alias_trace` gains `rcv-park`/`rcv-scan`/`rcv-timeout`/`demon`/`unalias`/`resolve`/
  `down-msg`/`consume-any`, env-gated + zero-cost) and the orphaned ref's full life story
  captured 5x in the real +S4 daemon. The orphan is a LEAKED `{alias, demonitor}` alias:
  the owner IS parked in a selective gen:call receive that PEEKS the reply (`rcv-scan
  held=true`) but re-parks because it is awaiting a DIFFERENT ref, and the alias is NEVER
  deactivated -- ALL FOUR OTP deactivation paths FALSIFIED with real data (no demonitor, no
  receive-timeout, no DOWN-signal, no DOWN-message). This HARDENS HOP 11's alias-lifetime
  diagnosis and REVISES its "not parked" detail (the owner cycles selective-receive + main
  loop). `compare_refs` ignoring `creation` is EXONERATED as the cause (it is more lenient
  than the `held` check, so a peeked held ref would still bytecode-match). The FIFTH abandon
  path -- how a freshly-minted alias becomes stale -- is UNPINNED: the same owner completes
  normal alias do_calls in the same run, so it is a rare per-ref migration/timing race, and
  the owner resumes at a COHERENT but WRONG receive frame. NO fix guess-landed (the discipline
  eleven hops earned); flip stays BLOCKED. HOP 13 = a gen.erl-frame + parked-caller resume-IP
  instrument. See "## HOP 12".**
- **UPDATE (2026-07-05, HOP 13): hypothesis (a) -- that the migration MOVE corrupts a
  parked selective-receive caller's `resume_ip` / Y-register frame -- is FALSIFIED with a
  deterministic executable artifact (`serving_resume_frame_snapshot.rs`). A REAL caller
  parked in a selective `receive Ref -> Ref` (the awaited `Mref` bound in `Y(0)`, gated by a
  real `IsEqExact(X0,Y0)` -- the discriminator HOP 8's match-ANY receiver lacked) is
  snapshotted, migrated through the REAL machinery (`MigrateRequest` -> `grant_migration` ->
  `pack_for_migration` + `pack_task` -> `Migrate` -> `install_migration`), and re-snapshotted:
  the resume frame is BIT-IDENTICAL (`ip 3 / y_top 1 / y_len 1 / x_len 16 / call_frames [] /
  Y0=Ref[3207]` before == after) AND on resume it matches the awaited `Mref` and EXITS with it
  (the orphan symptom inverted); a teeth control proves the receive genuinely gates on `Y(0)`.
  Root reason: the interp state (`ip`, `x_regs`, `y_stack`, `call_stack`) lives ON the `Task`,
  every field an owned value (no raw pointers, `ReturnFrame` carries only offsets + shared
  `Arc<DreamModule>`), `resume_ip` is persisted into `task.interp.ip` at park
  (`run_loop/mod.rs` `WaitingForMessage` arm), and the `(Process, Task)` pair is packed +
  installed together under one `&mut` -- so a verbatim `HashMap` remove/insert cannot corrupt
  it. Combined with HOP 8 (320k real-thread migrations, concurrency robust), (a) is closed
  from both angles: the MOVE is faithful AND its timing is robust. The HOP 12 evidence
  (owner HOLDS the ref while running its main loop) fits hypothesis (b) far better: gen.erl's
  ASYNC `send_request`/`check_response`, which mints the same `{alias, demonitor}` alias but
  DECOUPLES the mint from the await. No RED, no fix, no flip -- flip stays BLOCKED. HOP 14 =
  instrument which gen.erl API (`do_call` vs `send_request`) minted the leaked ref in the
  daemon capture. See "## HOP 13".**
- **UPDATE (2026-07-05, HOP 14): the mint API is CONFIRMED from real-daemon data --
  `gen:do_call/4` (synchronous `gen_server:call`), NOT `send_request`. Hypothesis (b) is
  FALSIFIED: a mint-site instrument (names the gen.erl caller of `erlang:monitor/3` via
  `function_at_ip`) tagged EVERY one of 1210 alias mints across a +S4 gate run as
  `mint_site=gen:do_call/4`; ZERO `do_send_request/3`. The true orphan is SINGULAR and rare
  (exactly 1 per run: 406 alias replies matched healthily at `gen:do_call/4` + `demon` fired;
  exactly 1 surfaced at `gen_server:loop/5` `handle_info` with 0 demons -- the `~1/36k`).
  Its shape: `<Owner>` mints an alias in `do_call` CLAUSE B (finite-timeout, `[{alias,demonitor}]`),
  but is then observed running CLAUSE A (`ip 388`, plain-monitor `{Mref,Reply}` receive) and its
  `gen_server:loop/5` main loop (`ip 1476`) while HOLDING the leaked alias -- so the clause-B
  `do_call` that minted it was ABANDONED without ever reaching its `demonitor(Mref,[flush])`
  (no `demon` for the ref, ever). The reply converts (alias still active) and orphans to
  `handle_info`. The task's premise (an async-collect deactivation gap) does NOT apply: there is
  no `send_request`, and DREAM's `demonitor(_,[flush])` deactivates correctly on the 406 healthy
  do_call collects. The abandon OPCODE is not yet pinned (smoking gun: `do_call` is seen
  `consume`-ing a bare `atom` message 5us after mint -- a shape NO do_call receive clause can
  match -- pointing at a mis-match / mis-removal in the mint->pre-park window, a NARROW seam
  prior hops never exercised; the abandon is steal-ON-only, so it is NOT a plain app-level
  exception). No fix, no flip -- guess-landing an alias-deactivation change without the pinned
  abandon violates the 13-hop discipline. HOP 15 = pin how a finite-timeout `do_call` to a local
  pid is abandoned without `demonitor` under steal-on. See "## HOP 14".**
- **RESOLVED (2026-07-05, HOP 15): the abandon is PINNED + FIXED, and serving steal-on is
  FLIPPED.** The `do_call` did not "mis-match a bare atom" -- the mint->pre-park instrument
  (`rcv-loop`/`MIS-REMOVE`/`MIS-DETAIL`) caught the singular orphan removing its OWN
  `{'DOWN', Mref, _, _, noproc}` (`removed_ref == held Mref`), for a target that LATER REPLIES
  (so it is ALIVE). ROOT: `gen:do_call/4`'s `erlang:monitor(_, _, [{alias,demonitor}])` fires a
  SPURIOUS `noproc` DOWN for a live target that MIGRATED off its pure `home_of` scheduler and is
  monitored FROM that scheduler -- `home_is_local`/`try_route_cross_sched` trust the pure `id % N`
  resolver over the authoritative inbox directory, so the sibling-route is skipped and
  local-only `is_alive` reports the migrated pid dead. FIX: `ProcessTable::route_delivery_via_directory`
  -- the monitor BIF routes the `CrossSchedSignal::Monitor` via the DIRECTORY (published at
  spawn AND migration) when the target is directory-live-but-not-resident, exactly
  `deliver_alias_msg_routed`'s liveness-oracle rule; only a directory-absent target still
  noproc's. Gate `serving_saturation_steal_on` deterministically clean 5/5 (0 misroutes, ~13-17k
  migrations/run) -> `serving_steal_enabled()` DEFAULTS ON, the gate is un-`#[ignore]`d, and the
  HOP 11-15 instruments are behind the `dreamvm-resources/alias-trace` feature (default off,
  nm-verified hook-free shipped binary). See "## HOP 15".**

## Root cause (2026-07-03): steal-on-idle re-enabled behind the serve loop

The dist-less daemon boot builds its sibling schedulers through the erl-shim
scaler `run_erl_shim_flags_scaled` (`daemon_cmd.rs`), which hardcoded
`SchedulerSet::build_siblings_for(scheduler, n, /* enable_steal */ true)`. On the
dist-less path (`config.node.is_none()`) those siblings are NOT torn down after
the shim -- they are handed to `run_until_signal` as `shim_siblings` and REUSED
as-is by the serve loop's reuse branch. So the SERVING workload ran with
steal-on-idle ON. Steal-on is the correct *compute* default (the R6
decoupled-delivery merge made it so), but the serve loop's own fresh-build path
already carved SERVING out of it (`steal_on = false`) because migrating a
connection handler is unsafe: the handler carries scheduler-pinned socket I/O (its
active-mode reader registration + any in-flight `ssl:send` trap are bound to the
origin scheduler), and the per-scheduler-inbox transport breaks per-sender-pair
message FIFO across the move (ADR 0022). The reuse path missed that carve-out, so
under 32-client load an idle sibling steals a handler mid-flight and the socket /
channel-reply plumbing is severed.

**Evidence (live-daemon, +S4, 32 saturation clients):**
- Reproduced ~100%: 32 clients all stall `{"pong-read": 32}`, 0 rt/s; 1 client
  works (3522 rt/s) -- the bug needs enough processes for an idle sibling to
  steal.
- The daemon is ALIVE during the stall and all 4 scheduler threads are pegged at
  ~95% CPU (state `R`) -- a busy livelock, NOT a parked lost-wakeup.
- The inbound path WORKS: `HANDLED ping INCOMING ON ping:satN ... in Nus` is
  logged for the stalled clients -- `handle_in` runs. The REPLY never reaches the
  client.
- The smoking gun: `PingChannel <0.NNN.0> received unexpected message in
  handle_info/2: {[alias|#Ref<...>], ok}` -- an OTP gen_server:call *reply* (the
  `[alias|Ref]` reply tag) delivered to the WRONG process. Replies to the real
  waiters go astray => the round-trip never completes (the stall), and a stray
  reply eventually lands on the `application_controller`, whose handle_info then
  crashes in `logger` (`badarg` in `ets:lookup([{response,#{<<"pong">>=>true}},
  '$primary_config$'])`) and takes the node down.
- **Collector-independent** (rules out the moving GC): the `--no-default-features`
  flip-OFF (Box-RAII reference collector) binary stalls AND crashes with the SAME
  `application_controller` `badarg`. So this is message routing, not an arena UAF.
  (A separate, rarer moving-collector abort -- `memory allocation of ~3PB failed`
  -- was also seen on the flip-ON binary under this load; that is a distinct
  latent arena UAF the migration churn provokes, out of scope for this fix and
  worth a follow-up.)
- **JIT-independent**: matches the original doc's interp+jit exoneration.

## Fix (2026-07-03): PHASE-SCOPED steal (ON for the shim compute phase, OFF for serving)

A blanket `enable_steal = false` at the shim sibling builder fixes serving but
regresses ESCRIPT / `-eval` parallel compute, which ALSO runs through
`run_erl_shim_flags_scaled` and relies on steal as its parallelism lever (measured
`parscale.escript 16/3/400K` ~4x slower: steal is safe there -- the shim's
children are runnable, CPU-bound, socket-free). So the fix is phase-scoped:

- Steal stays ON for the SHIM run (`build_siblings_for(scheduler, n, /* enable_steal */
  true)`) -- the compute phase, where migrating a runnable compute child is safe.
- Steal is flipped OFF at the shim->serve HANDOFF, before the serve loop starts,
  in `drive_scheduler_until_signal`'s reuse branch, via `ShimSiblings::disable_steal()`.

Mechanics: the per-scheduler steal gate `Scheduler::steal_enabled` becomes a
SHARED `Arc<AtomicBool>` (was a plain `bool`); `new_sibling` CLONES the Arc so one
gate governs the whole `SchedulerSet`. The siblings are already running on their
own OS threads at handoff, so the flag MUST be shared to flip them from outside.
`set_steal_enabled(&mut self)` keeps its signature but writes through the Arc (the
settle-to-fixpoint + steal harnesses that call it iterate every scheduler setting
the same value -- idempotent under a shared gate). `ShimSiblings` holds a clone of
the gate (captured via `Scheduler::steal_enabled_handle`); its `disable_steal()`
stores `false` and every scheduler (primary + siblings) observes it `Relaxed` in
the idle-arm steal probe on its next trip.

An escript / `-eval` HALTS inside the shim (never reaches the serve loop), so it
keeps steal ON throughout -- compute scaling preserved. A serving daemon does NOT
halt; it hands the siblings to the serve loop, which flips steal OFF -- serving
correctness restored.

**Posture (2026-07-03): this REMOVES THE TRIGGER, it does not REPAIR THE SEAM.**
Steal-on-idle is the *compute default* and STAYS (the R6 decoupled-delivery merge
made it default-on for compute -- flat-`+S` curve closed, ~2.3x at +S4, mnesia
48/48; `status.md`, `scheduler-decoupled-delivery.md`). This fix does NOT walk that
back. What it does is carve the SERVING path out of steal, because the evidence
above proves the migration-delivery seam is BROKEN for serving specifically: a
migrated connection handler's replies are misrouted (the `{[alias|Ref], _}`
gen_call replies landing on the wrong process). The seam has several candidate
break points, none yet isolated to a line:
- the alias / cross-scheduler reply-routing path (`ProcessTable::resolve_alias`
  + `deliver_to_local_pid_routed` + the `CrossSchedSignal::Send` drain);
- the active-socket-readiness residency filter
  (`deliver_async_io_messages` / `SocketDeliveryRegistry::drain_where`);
- the `pack_for_migration` strand class (the lost-`TimerWheel`-entry mechanism
  that root-caused the mnesia steal wedge -- `scheduler-decoupled-delivery.md`).

So this is a **correctness MITIGATION for serving, not a repair**: it stops
serving from migrating so the broken seam is never exercised there. +S serving
consequently does not scale across scheduler threads yet -- +S4 saturation sits at
the S1 dispatch floor (~1750-1900 rt/s); the intermittent ~7600 rt/s rode the very
migration that corrupts delivery. **Repairing the seam (the ADR 0022
decoupled-per-process-delivery follow-through) is what re-enables serving
scale-out, and is the tracked follow-up** -- when a handler can migrate with
FIFO-safe, correctly-routed delivery, the serving-path `disable_steal()` is
removed and serving joins the compute scaling curve.

**Validation**:
- Serving oracle (`+S4 MODE=saturation CLIENTS=32 DURATION_MS=5000`),
  default-feature binary: 5/5 PASS (nonzero rt/s, 0 errors, daemon alive, siblings
  idle state `S`); layout-shaken rebuild: 3/3 PASS.
- Escript compute (`parscale.escript 16 3 400000`): ~205 ms on the phase-scoped
  binary vs ~2800 ms with steal blanket-OFF on the same binary -- a ~13x contrast
  confirming steal scaling is preserved for the compute phase.
- `dreamvm-sched` steal harnesses `steal_on_idle` / `fairness_redistribution_oracle`
  / `migration_handoff`: all green (the shared-Arc `set_steal_enabled` semantics).
- `just gate` green; `dreamvm-node-substrate --test conformance` 5/5 (signal tier).
- (Pre-existing, NOT this change: `dreamvm-sched` `signal_drain::system_task_signal_drain_delivers_reply_to_requester`
  fails on the branch's pristine sched == main -- a deterministic single-scheduler
  `run_one` test independent of the steal flag; confirmed by stashing the fix.)

## CLOSED (was OPEN, separate bug): arena use-after-free under migration churn (flip-ON)

**Triaged + closed 2026-07-03 (round 3, below).** The ~3PB abort described in
this section WAS the ETS tid_term UAF (root-caused + fixed in round 2); the
"migration term-sharing" framing here was a red herring. See "## Migration-churn
UAF triage -- CLOSED" at the end of this doc for the analytic migration-state
audit + the post-fix ASan matrix that confirm it. The historical narrative
below is preserved as the discovery trail.

Surfaced while reproducing the serving stall; a DISTINCT bug from the delivery
misroute above, and **NOT masked by this fix** -- the steal-off is scoped to
serving, so any COMPUTE workload (escript / `-eval` / `-run` / Gleam / mix), where
steal stays ON, still churns migrations and can hit this.

**What I saw:** on the default-feature (moving collector, `unsafe-arena`) binary
under +S4 / 32-saturation-client load, one run aborted the whole process with
`memory allocation of 3374679844451328 bytes failed` (~3 PB) -- a corrupted length
/ capacity word, the classic moving-collector UAF signature (a `Term` retained by
`clone` across a step whose source arena moved/freed, vs the required
`OffHeapTerm::detach`). It reproduced intermittently (some runs hung on the
delivery misroute instead; one aborted here). The `--no-default-features`
(Box-RAII reference collector) binary did NOT abort with the ~3 PB alloc -- so this
specific abort IS moving-collector-dependent (unlike the delivery-misroute stall +
the `application_controller` `badarg`, which are collector-INdependent).

**Relation to the C15 close:** `dreamvm/Cargo.toml` records a prior arena UAF
(`dialyzer_debug_info_probe`, the SE-3 post-GC arena re-install dangling
`current_arena` across process exit) root-caused + ASan-clean-closed in C15. This
looks like a DIFFERENT instance of the same class, triggered by cross-scheduler
migration term-sharing rather than process-exit arena re-install.

**Needs:** an ASan (or Miri where feasible) session under a migration-STRESS
harness -- steal ON, N>=4, many short-lived processes migrating while cross-sending
heap terms -- to catch the retained-across-migration term. Prime suspects are the
cross-scheduler delivery seams that ship a `Term` between arenas
(`CrossSchedSignal::Send`'s `detach_remote_msg`, the `InboxDirectory` staged
producer, the socket-delivery `message_term`), auditing every one for a `clone`
where an off-heap detach is required.

## Discovery (2026-07-03, the first-ever +S serving curve)

`SCHEDULERS={1,4,8,16} MODE=saturation CLIENTS=32
scripts/perf-phoenix-liveview-load.sh`: S1 = 1911 rt/s (the known dispatch
cliff, 24x off OTP); S4/8/16 = **0.0 rt/s, errors: DREAM=32/32**, wall
overruns by ~11s (client timeouts). The acceptance battery cannot see this:
light load, no saturation joins.

## The statistics (each row = fresh build, N runs of the oracle)

| binary | verdict |
|---|---|
| `99c9b597~1` (pre-socket-pin-relax) | 5/5 PASS at S4/C32 (~5-7.6k rt/s); at C64: 1/64 CLIENTS stall; S8/S16 PASS ~10.6-10.8k rt/s |
| `99c9b597` (the socket-pin relax) | 2/4 FAIL |
| `d154fe13` | PASS; **`834001db` (its DOCS-ONLY child, identical code) FAIL** |
| `22dedf20~1` | 2/2 FAIL; **`22dedf20` itself 2/2 PASS (8.2k rt/s)** |
| `20387f51` (pre-batch main) | FAIL (interp AND jit builds) |
| current main | 8/8 FAIL |
| main + revert of `99c9b597` | 0/4 |

## What the statistics prove

1. **Not a code regression in any bisectable sense.** A docs-only commit flips
   the verdict; a parent/child pair inverts it. The per-BINARY outcome is
   near-deterministic, set by code layout / timing luck.
2. **The race predates the whole range** -- the "good" pre-relax binary trips
   at 1/64 clients under higher load. Every binary carries it; layout moves
   the per-client probability between ~2% and ~100%.
3. **JIT and the 2026-07-02 batch are exonerated** (interp + pre-batch builds
   fail). The socket-pin relax is NOT the cause (its correlation was layout
   luck; reverting it on main fixes nothing).
4. **Serving scaling itself is fine when the race does not trip**: 1911 ->
   7600 -> 10800 rt/s across S1 -> S4 -> S8/16 on a lucky binary (that is the
   R6 socket-pin-relax curve, incidentally: ~5.6x at S16).

## Symptom localisation

Clients complete TCP+TLS (the daemon's HTTPS accept works; the rig's
readiness probe passes). The load client then either never receives the
`phx_join` reply or never receives its first ping reply
(`crates/dreamvm-acceptance/src/ws_load.rs:234-265` -- both paths are
`read_frame` timeout errors, currently indistinguishable in the error
counter). The stall is permanent (17.5s wall vs 6s window), not slow.

## Localisation round 1 (DONE 2026-07-03): the stall is POST-JOIN delivery

The error counter is now phase-split (ws_load.rs prefixes `connect:` /
`join-send:` / `join-reply:` / `pong-read:`; the aggregate prints a phase
histogram). On failing main at S4/C32: **error phases: {"pong-read": 32}** --
every client CONNECTS, its channel JOIN ROUND-TRIPS SUCCESSFULLY (spawn,
registration, first reply all work), and then the 8 pipelined pings receive
ZERO replies. The race is therefore in steady-state inbound-or-outbound
message delivery under burst at multi-scheduler -- NOT in connection setup,
join spawn, or registration. The join reply traverses the same WS in/out
machinery once and works; the pipelined burst right after gets nothing.

## Next steps (the fix session's warm start)

1. ~~Split the error counter~~ DONE (above).
2. **Reproduce by hand and inspect the hung daemon**: current main trips
   per-client at ~100%, so ONE client suffices. Boot the daemon at +S4 as the
   rig does, connect one client, and while it hangs inspect daemon-side state.
   Narrowed by round 1 to the post-join burst-delivery window; the questions,
   in order: do the pings reach the channel process's mailbox (inbound WS
   frame -> connection process -> Phoenix.Channel message)? does the channel
   run handle_in (its process state / reductions moving)? do the replies reach
   the connection process? does the WS write happen? Each is one cross-
   scheduler delivery seam; `message_queue_len` + status of the connection +
   channel processes while hung will name the broken hop. NOTE the join reply
   works -- the FIRST message through each hop is fine; the burst right after
   stalls, which smells like a wakeup/readiness edge (a process parked with a
   non-empty inbox, or an active-socket readiness event lost when it fires
   during a slot boundary).
3. The oracle for any candidate fix: the failure-rate table above --
   `SCHEDULERS=4 MODE=saturation CLIENTS=32` at N>=4 on the fix binary AND
   one deliberately-perturbed rebuild (add a dummy function) to shake the
   layout, since a single lucky build can masquerade as a fix.
4. When fixed: the +S serving curve joins the standard validation set for
   scheduler-touching changes (this is the THIRD scheduler-class bug the
   functional suite missed: N=CPU flip, mnesia steal wedge, this).

## Arena-UAF hunt round 1 (2026-07-03): ASan clean on the compute stress rig

Built the nightly `-Zsanitizer=address` binary at current main (escript shim
keeps steal ON post-fix, so the rig migrates) and ran
`mscheduler_stress.escript` 8x with `detect_leaks=0`: **8/8 clean, checksum
correct every run**. So the compute-shaped churn does not reproduce the ~3PB
abort under ASan -- consistent with (a) the abort having come from the
SERVING-shaped churn (32 TLS WebSocket handlers + steal, the exact config the
fix now prevents) and/or (b) ASan's ~5-10x slowdown suppressing the timing
window.

Refined repro recipe for the focused session: in a WORKTREE (never main),
locally patch `ShimSiblings::disable_steal` to a no-op (or gate it behind a
debug env var in the worktree build only -- do NOT land such a bypass), build
that with ASan, and drive `SCHEDULERS=4 MODE=saturation CLIENTS=32` with
DURATION_MS stretched ~4x for the ASan slowdown; `detect_leaks=0`,
`abort_on_error=1`. If ASan still suppresses the window, fall back to the
corrupted-length signature hunt: run the same non-ASan and catch the abort in
a debugger (the bogus-length read site names the seam).

Incidental observation from round 1 (probably benign, one grep from settled):
LeakSanitizer reports ~575MB / 12M allocations unreclaimed at VM halt on the
stress run -- consistent with deliberate fast-exit (halt without running
destructors); confirm intent once, then set `detect_leaks=0` permanently in
any ASan recipe docs.

## Arena-UAF ROOT-CAUSED (2026-07-03, round 2): ETS tid_term is a missed arc-A shared source

The worktree-local steal-on-serving ASan build (diagnostic `disable_steal`
no-op, DREAM_BIN override so the rig can't rebuild over it) caught it on run 1.
NOT the migration term-shipping seam predicted -- it is **ETS**, a
heap-use-after-free with exact sites:

- **alloc** (T0): `EtsRegistry::new_table` -> `Term::reference(DreamRef::new)`
  -> `boxed_alloc` (registry.rs:308). Under the `unsafe-arena` flip
  `boxed_alloc` is non-atomic `Rc`.
- **free** (T36): a scheduler dropping its `Term` via `tagged::drop_word` in
  `dispatch_instr`.
- **use-after-free** (T37): a DIFFERENT scheduler cloning the SAME tid_term in
  `EtsRegistry::tid_term_for` -> `shim_whereis_1` -> `Term::clone`.

Root cause: the ETS tid_term (the reference `ets:new/2` returns, cloned by
`whereis`/`all`/`info`) lives in the process-independent `EtsRegistry`
(`tid_refs` map, shared across ALL scheduler threads), but is minted with a
plain `Term::reference` -- so its box is `Rc` under the flip while genuinely
shared cross-thread. Two schedulers concurrently clone/drop it -> non-atomic
refcount race -> premature free -> UAF. This is the SAME class arc-A already
fixed for module literals + off-heap terms; the tid_term is a MISSED shared
source in that enumeration (the arc-A doc names this as the completeness-
critical risk). The freed 72-byte box reused with a garbage length word is
exactly how the lane saw the ~3PB alloc abort.

**Fix**: wrap the tid_term construction in `with_shared_boxes(|| ...)` (arc-A's
existing helper that tags boxes ATOMIC; registry.rs:308) so the box is `Arc`
and every subsequent clone/drop uses the atomic refcount. One site; every
clone inherits the atomic flag from the box word.

**Scope**: the free/use stacks carry NO migration frame -- just two schedulers
touching the shared tid_term -- so this is NOT steal-gated: it is shipped UB on
ANY multi-scheduler ETS-heavy workload (all of Phoenix). The serving steal-off
fix does NOT cover it. (Scope confirmed by the steal-OFF real-main ASan run --
see below.) This is a memory-safety bug, priority above the stall itself.

## Arena-UAF FIXED + ASan-validated (2026-07-03)

Fix landed: `EtsRegistry::new_table` mints the tid_term through
`with_shared_boxes` (registry.rs:308), so the shared box is atomic `Arc` and
concurrent clone/drop across schedulers uses the atomic refcount. One site,
no-op under the RAII flip.

**ASan validation** (the reproducing config -- steal-on serving, which hit the
UAF on run 1 pre-fix): **0 ASan aborts across 5 rounds** (`diag_active=1`
confirming the steal-on diagnostic fired each time). Plus `just gate` green,
full workspace 636/0, dreamvm-ets 181/0. The registry's other shared Term
stores were audited: `compiled_ms` is only BORROWED (`.get()`), never
cloned-out, so it is not the same concurrent-refcount pattern;
`named`/`ref_to_id` hold no boxed Terms.

This closes the arena-UAF item. NOTE the two bugs were independent: the serving
STALL (misrouted replies, collector-independent, fixed by phase-scoped
steal-off) and this UAF (moving-collector-only, fixed by the atomic tid_term).
The stall investigation surfaced the UAF, but the steal-off stall fix did NOT
cover it -- the UAF is shipped UB on any multi-scheduler ETS-heavy workload
regardless of the serving path, now fixed on the box side.

## arc-A shared-source completeness audit (2026-07-03, post-fix)

Because the tid_term was a MISSED shared source, swept the other cross-thread
term holders for the same shape (a PLAIN `Term` -- not `OffHeapTerm`/atom --
held in a process-independent store and `.clone()`d out by concurrent
schedulers). Result: no additional hole found.

- **ETS registry** (the crate that had the bug): `tid_refs` FIXED (atomic);
  `ets:all/0`'s `name_term` is always an ATOM (atomic/immediate) so its clone
  is safe; the ETS-TRANSFER message now carries the fixed atomic tid_term; the
  `heir` pid is transferred on a single owner-exit event, not concurrently
  cloned; `compiled_ms` is BORROWED (`.get()`), never cloned-out;
  `named`/`ref_to_id` hold no boxed Terms. Row DATA already uses
  `Stored::detach` (off-heap atomic).
- **persistent_term**: keys `copy_into(off_heap)`, values `OffHeapTerm::detach`
  -- both atomic by construction.
- **Module literals**: lowered under `with_shared_boxes` (the original arc-A
  fix). **Atoms/interned**: atomic/immediate.
- **io-reply cells** (`Arc<Mutex<Option<Term>>>`): a single-use handoff, Mutex-
  serialized (no concurrent refcount race).

**Durable completeness mechanism**: a grep audit is suggestive; the GROUND
TRUTH is ASan under a workload that exercises the source. The tid_term hole was
invisible to the arc-A validation (four stress rigs, `-S8`) because none hit
`ets:whereis` concurrently -- the SERVING workload did. Recommendation: run the
nightly `-Zsanitizer=address` binary under a BROADER matrix (serving +
ETS-churn + dist + pg), not just the compute stress rigs, as the periodic
arc-A completeness check. The recipe (DREAM_BIN override so the rig can't
rebuild over the ASan binary; KEEP_TMP=1; read the daemon's dream.log; the
steal-on diagnostic to force migration churn) is now proven.

## Completeness check EXECUTED (2026-07-03): ASan matrix 9/9 clean post-fix

Ran the documented broader-matrix check on the escript-reachable surface (the
ASan binary + steal-on migration churn via the escript shim): `ets_stress`,
`mscheduler_stress`, `spawn_stress` x 3 rounds each = **9/9 clean, rc=0, 0 ASan
aborts**. `ets_stress` (a shared named ETS table under concurrent boxed-payload
insert/lookup) exercises the exact path the tid_term fix lives on, so this is
also the fix's regression guard: it HOLDS under sustained ETS churn. No
additional arc-A shared-source hole on this surface.

Remaining completeness slice (deferred -- needs cluster infra, not escript-
drivable): dist + pg under ASan (the 3-node acceptance cluster with the ASan
binary). That is the one part of the matrix a single escript cannot reach;
queued with the same proven recipe. The serving + ETS + compute + spawn slices
are now ASan-clean post-fix.

## Completeness -- ANALYTIC closure (2026-07-03): tid_term was the unique violator

The hazard is precise: a RUST-SIDE global registry that stores a boxed `Term`
and CLONES THE SHARED BOX concurrently from multiple scheduler threads (so a
non-atomic `Rc` count is RMW'd in parallel). Enumerating every Rust-side
shared-Term surface against that pattern:

- **ETS `tid_refs`**: stored a boxed `Term`, cloned the shared box (`tid_term_for`)
  -> THE BUG (fixed: atomic via `with_shared_boxes`).
- **Named-process registry** (`register`/`whereis`, the other obvious
  candidate): stores the IDENTITY types (`RegName` = `ErlPid`/`ErlPort`, NOT a
  boxed `Term`) and `whereis` mints a FRESH `Term::pid(pid.clone())` per call
  (table.rs:5288) -- the SAFE store-identity/construct-fresh pattern, no shared
  box. SAFE by construction.
- **ETS row data / persistent_term**: `Stored::detach` / `OffHeapTerm::detach`
  (off-heap ATOMIC). **Module literals**: `with_shared_boxes`. **Atoms**:
  atomic/immediate. **ETS `name_term`**: an atom. **pg**: runs as OTP `pg.beam`
  bytecode -- its group state is an Erlang PROCESS heap (process-local `Rc`,
  crossed only by message-copy), not a Rust shared registry, so it is outside
  the class entirely.

So across the whole Rust-side shared-Term surface, EVERY holder uses a safe
pattern (identity+construct-fresh / off-heap detach / with_shared_boxes /
atomic atom) -- tid_term was the lone site that stored-and-cloned a plain box.
Combined with the ASan matrix (9/9 clean post-fix), the concurrent-shared-box
UAF class is closed. The only surface an escript+ASan run cannot reach is
CROSS-NODE dist (ETF decode delivering terms across a 2+-node boundary); that
remains the one queued ASan slice (needs a cluster), but note dist inbound
terms are delivered via the normal message path (mailbox copy), so the same
identity/detach discipline applies -- a future cluster-ASan run confirms it.

## Migration-churn UAF triage -- CLOSED (2026-07-03, round 3)

Re-opened the "OPEN (separate bug)" migration-churn arena UAF above to answer
one question: does it still reproduce post-`tid_term`-fix under the SHIPPED
DEFAULTS (steal-on compute, moving collector), or was it the same root cause
wearing another hat? Conclusion: it does NOT reproduce; it was the `tid_term`
bug. No distinct migration-specific violator exists.

**Analytic audit of the migration-specific state** (the class flagged as a
possible missed shared source: `pack_for_migration` / `install_migrated` /
producer staging / migration overrides):

- **The handoff is a MOVE, not a share.** `Pool::pack_task` *removes* the
  `Task` from the victim pool (`tasks.remove`) and returns it owned;
  `install_migrated` *inserts* it into the thief pool. The process's whole arena
  (its `Rc`-bearing boxes) moves with it, exclusive-ownership transferred at the
  handoff -- no box is aliased cross-thread. This is the safe pattern arc-A
  option (a) relies on; it cannot be the concurrent-shared-box class.
- **`MigrationOverride`** stores only `pid -> usize` (identity keys + a home
  index) -- no boxed `Term`.
- **`MigratePayload`** is an opaque `Box<dyn MigrationPayload>` moved once;
  `clone_box` exists only to satisfy a derive and is never called in production.
- **The cross-scheduler SEND path** (which migration churn exercises hardest)
  detaches via `copy_into(&mut Arena::off_heap())` at the drain seams -- atomic
  off-heap boxes, the safe pattern.

So the migration surface has no plain-boxed-`Term`-shared-cross-thread holder.

**Empirical (ASan, shipped defaults, +S8 steal-on):** built the nightly
`-Zsanitizer=address` release binary at the post-`tid_term`-fix base and ran the
escript-reachable migration-churn matrix -- `mscheduler_stress` x10 (64 procs
exchanging boxed terms cross-scheduler, the migration-churn-shaped rig),
`ets_stress` x6, `spawn_stress` x6 = **22/22 clean, rc=0, stable checksums, 0
ASan aborts** (binary confirmed instrumented: 1583 `__asan_` symbols). This is
consistent with round 1/round 2: the ~3PB abort came from the `tid_term` shared
box, not migration term-sharing.

## NEW UAF found + FIXED during this triage: system_monitor / system_profile store raw process-heap terms

The migration audit came up clean, but the arc-A completeness lens turned up a
DISTINCT, previously-unenumerated violator on the **trace-config** surface --
the class the "analytic closure" above claimed was fully swept (it enumerated
ETS / persistent_term / module literals / atoms / pg, but NOT the
`system_monitor` / `system_profile` stores).

- **Sites:** `erlang:system_monitor/2` (`trace.rs::set_system_monitor`) and
  `erlang:system_profile/2` (`trace.rs::bif_system_profile_2`) stored their
  boxed opts `Term` (a cons list of `{long_gc, N}` / `{large_heap, N}` tuples,
  bignums, atoms) DIRECTLY into a process-independent Rust `static`
  (`SYSTEM_MONITOR` / `SYSTEM_PROFILE`, `RwLock<Option<(ErlPid, Term)>>`) with
  NO off-heap detach.
- **The UAF (ASan-confirmed, 5/5 abort):** the stored term points into the
  SETTER process's arena. Its next MAJOR GC (`ProcessHeap::gc_major_arena`)
  frees that arena slab, and a subsequent reader
  (`get_system_monitor_snapshot` / `read_system_monitor` /
  `system_profile_target`, called on the scheduler slot path by the profile /
  monitor emitters) dereferences the freed box in `tagged::view` ->
  heap-use-after-free. Note the cruel irony: `large_heap` monitoring exists to
  observe exactly the GC that frees the term. This is the C15
  stored-term-outlives-arena class, NOT steal/migration-gated. There is also a
  latent concurrent-clone angle (readers `opts.clone()` under the RwLock READ
  lock -- simultaneous readers RMW a non-atomic `Rc` count), but ASan fired on
  the deterministic dangling path first.
- **Reachability:** the standard `erlang:system_monitor/2` production monitoring
  API (long_gc / large_heap / long_schedule alerts -- observer, recon, custom
  telemetry). Shipped UB on the default moving-collector build whenever a
  monitor/profiler is set. Not exercised by pure compute/serving rigs, which is
  why the arc-A ASan matrix (compute/serving/ETS/spawn) missed it.
- **Fix:** detach the opts off-heap at both store sites
  (`opts.copy_into(&mut Arena::off_heap())`), making the box heap-independent
  (fixes the dangle) AND atomic (fixes the concurrent-clone race) -- the same
  rule ETS / persistent_term / the timer wheel already follow. No-op-shaped
  under the Box-RAII flip. **Validation:** the repro rig (set a monitor with a
  boxed opts list, churn the setter's heap under `garbage_collect` while 16
  reader procs spin `system_monitor/0` at +S8) went 5/5 ASan-abort pre-fix ->
  7/7 clean post-fix.

**Correction to the "unique violator / analytic closure" claim above (the
"tid_term was the lone site" / "the concurrent-shared-box UAF class is closed"
paragraphs):** that closure is FALSIFIED. The enumeration did not consider the
`system_monitor` / `system_profile` config stores, which are a genuine
additional stored-and-cloned-plain-box surface. So the analytic closure was
enumeration-complete only over the surfaces it LISTED (ETS / persistent_term /
module literals / atoms / pg / named-process registry) -- not over the whole
Rust-side shared-Term surface, which it claimed.

**The durable rule (this is what to trust, not any enumeration):** ANY `Term`
stored in process-independent state (a Rust `static` / global registry / shared
`Arc`) and read back by schedulers MUST be off-heap-detached (`copy_into(off_heap)`
/ `OffHeapTerm::detach`) so it is heap-independent AND atomic -- the ETS /
persistent_term / timer-wheel pattern. Enumerations of "all such places" have now
been wrong TWICE (the original arc-A audit missed module literals until ASan named
them; this analytic closure missed the trace-config stores). Ground truth is ASan
under a workload that exercises the source, never a grep or an analytic sweep.

**Residual (ASan matrix coverage after this fix):** compute (`mscheduler` /
`parscale`) + ETS + spawn + **monitor/profile-set** are now ASan-clean
post-fix. Cross-node dist ASan (ETF decode delivering terms across a 2+-node
boundary) remains the one queued slice -- cluster-gated, unchanged by this work.
The periodic arc-A ASan check should keep the monitor/profile-enabled slice
permanently (neither compute nor serving sets a system monitor, which is exactly
why this hid).

## SEAM REPAIR (2026-07-03): the single-visibility-point mechanism -- message path landed

The "candidate break points, none isolated" list above is resolved for the
message class. The seam defect is precise, and it is a REORDER (per-sender FIFO
break), not a routing loss: ADR 0022 point 4 ("no second delivery path") was NOT
enforced for SAME-scheduler resident sends.

**The mechanism.** Every process has a migration-stable `Arc<InboxProducer>` and a
single consumer-side `ingest` fold (ADR 0022, landed). A cross-scheduler send
STAGES into that producer; a same-scheduler resident send took
`ProcessTable::deliver_to_local_pid_routed`'s direct-push arm (`send_with_token` ->
`push_with_token`) WITHOUT folding the producer first. So when a sender reaches a
receiver cross-scheduler (an un-ingested entry sits in the producer) and then
becomes CO-RESIDENT via migration, its next same-scheduler send is direct-pushed
AHEAD of the earlier staged entry; the receiver's next `ingest` folds the older
entry at the tail -- BEHIND the newer -- reordering that sender's stream. That is
the co-residency-flip FIFO break, and gen_server:call replies (the `{[alias|Ref],
_}` payload) are exactly the order-sensitive messages that smoking-gun evidence
showed landing on the wrong process.

**The fix (message path).** `deliver_to_local_pid_routed` now folds the producer
(`ingest`) BEFORE the resident direct push, gated on a directory being installed
(N>1) so `+S 1` is byte-identical. One ordered queue, one visibility point,
regardless of how the pair's residency flipped mid-stream. Single site (all local
`!` / `send/2` / registered-name / `{Name,Node}` sends funnel through it).

**Proven in-repo:**
- **Failing-test-first regression** (`dreamvm-process`,
  `resident_send_folds_staged_producer_first_preserving_sender_fifo`): stages a
  cross-sched message into a resident receiver's producer, then does a resident
  send; mailbox is `[2,1]` pre-fix (verified by toggling the fold off) and `[1,2]`
  post-fix.
- **Loom DoD-#6** (decoupled model, `loom_decoupled_inbox.rs`):
  `dual_path_stage_races_direct_push_no_loss_no_dup` (racy no-loss/no-dup),
  `coresidency_flip_ingest_before_push_preserves_sender_fifo` (the fix, [1,2] under
  every interleaving with the migration happens-before edge), and
  `coresidency_flip_without_fold_reorders_sender_stream` (negative control, [2,1] --
  the reorder the fold closes). All green under `RUSTFLAGS="--cfg loom"`.
- **Differential**: `dream_mnesia_contended_txn_cross_scheduler_matches_otp`
  (steal-on) byte-matches OTP; full `dreamvm-sched` suite 0-FAILED; `just gate`
  green.

**Signal path LANDED (2026-07-03, second commit).** The same ingest-before-push
now runs at every resident signal-delivery site that enqueues into a *different*
target's inbox, so a sender's signals stay FIFO w.r.t. its messages across the
flip (BEAM keeps messages AND signals in ONE per-sender arrival stream):
- **exit-walk link-EXIT propagation** + **monitor-DOWN** (`table.rs`);
- the **link / unlink / exit-2 BIFs** (`dreamvm-bif-erlang/process.rs`), each
  restructured to fold the producer before the resident `get_mut`, N>1-gated via
  the new `ProcessTable::inbox_directory_installed()`.
- NOT hazards (verified, left untouched): live-local `link`/`unlink`/`monitor`/
  `demonitor` are synchronous link/monitor-SET bookkeeping (`table.link` etc.) --
  they enqueue NO inbox signal; `group_leader/2` local is a direct field write;
  the dead-target link-EXIT is a self-delivery to the caller. A direct KILL is
  exempt by design (it preempts via the high-priority lane -- guarded by a model
  test) and the fold does not touch it.

**The signal-vs-message fold order at ingest (the prior dead-end) is NAILED, not
papered.** `Inbox::push_signal` appends a non-kill signal to the SAME
arrival-ordered deque tail messages use, so folding staged entries (via
`ingest`) before the resident signal push places the staged message ahead of the
signal in one queue -- `['m','s']`, never `['s','m']`. Proven three ways: a
table-level exit-walk regression (`exit_walk_monitor_down_folds_staged_message_first_preserving_fifo`,
verified `['s','m']` pre-fix by toggling the fold off), deterministic model unit
tests (`ingest_before_direct_signal_keeps_message_ahead_of_signal` + its negative
control + a kill-preemption guard), and a loom scenario
(`coresidency_flip_mixed_message_then_signal_stays_ordered`).

**Socket-follow analysis (2026-07-04): already correct by construction; the
delivery-residency portion is now loom-proven.** The "reader registration + in-flight
`ssl:send` trap must re-bind" concern was over-stated -- nothing is scheduler-bound
that needs re-binding:

- **Active-mode reader registration.** The reader future is `handle.spawn`ed onto
  the ONE shared multi-thread tokio runtime (scheduler threads only
  `Handle::enter()` it; no scheduler owns an I/O driver), and it pushes into the
  per-VM `SocketDeliveryRegistry`. Delivery is drained per-scheduler filtered on
  PHYSICAL residency -- `drain_where(|owner| table.contains(owner.inner()))`
  (`run_loop/drain.rs`), NOT the `home_of` override. So a socket's data is drained
  only by the scheduler whose table physically holds the owner: it FOLLOWS the
  process across a re-home automatically, and the migration transit window (owner
  removed from V, not yet installed on T -> present in NEITHER table) is safe by
  construction -- neither scheduler drains, the data stays buffered in the channel
  until T installs the owner and drains it next slot. No re-bind, no loss, no
  mis-delivery. `holds_scheduler_bound_io` therefore pins on PORT ownership only
  (`PortTable::any_owned_by`); the inet/UDP/TLS socket pins were correctly removed.
  Now loom-proven: `dreamvm-resources/tests/loom_socket_delivery.rs` scenario 3
  (`socket_delivery_follows_owner_across_migration_residency_flip`) models the
  shared-registry drain racing an ordered V->T residency flip and asserts
  exactly-once delivery over every interleaving (guards the "drain a socket you do
  not own -> consume-and-drop -> lost forever" hazard the drain comment names).
- **In-flight `ssl:send` / `recv` / `accept` trap.** A process mid-trap is
  `TrapWaiting`, and `Process::is_migratable()` excludes `TrapWaiting` (ADR 0014
  invariant #5), so a trapping handler is never a steal candidate -- the trap
  future never crosses schedulers. Belt-and-suspenders: the trap future is a
  `JoinHandle` on the shared tokio runtime stored in `Process.pending_trap` (moves
  with the process record), so even if it did cross, any scheduler polls it to
  completion. Nothing to re-bind.

**Still owed before serving steal-ON:**
1. **Hot-path lookup fold**: the resident-signal + message sites pay a second
   `processes` lookup inside `ingest`; fold it into the existing lookup (a perf,
   not correctness, follow-up).
2. **End-to-end serving validation -- EXECUTED 2026-07-04, and it FAILED on
   CORRECTNESS.** See "## GATE EXECUTED" below. The loom-proven message/signal FIFO
   folds + socket-follow are necessary but NOT sufficient: the steal-on +S4 serving
   gate reproduced a MISROUTED `gen_server:call` reply (`{[alias|Ref], _}` to the
   wrong process), so the earlier framing that "only the quiet-host MEASUREMENT
   remains, NOT any correctness work" is FALSIFIED. There is a remaining CORRECTNESS
   bug -- the alias cross-scheduler reply-ROUTING hop, distinct from the FIFO folds
   -- and the flip is blocked on it. Serving stays steal-OFF by default;
   `DREAM_SERVING_STEAL=on` opts in for the repro.

**Quiet-host runbook for gate (c)+(d):** the exact flip procedure, the +S4
saturation commands, and the four green criteria (nonzero rt/s above the S1
floor, 0 errors, siblings actually migrate, holds across a layout-shake) are in
`docs/perf/quiet-host-measurement.md` Part C -- turnkey for when a quiet box is free.

**Re-enable checklist (drop `disable_steal` for serving):** (a) signal + message
sites folded + their FIFO regressions green -- DONE (loom `loom_decoupled_inbox.rs`
#6); (b) socket-follow on migration -- DONE (safe by construction, loom
`loom_socket_delivery.rs` scenario 3; see the analysis above); (c) the +S4 serving
gate on a quiet host -- EXECUTED 2026-07-04, **FAILED**: nonzero rt/s ✓ (~8.3k, 5.5x
the S1 floor), siblings migrate ✓ (2600+ migrations), but 0 errors ✗ (a misrouted
gen_call reply, see below); (d) the +S serving curve joins the scheduler-touching
validation set -- the test exists as an `#[ignore]`d repro
(`serving_saturation_steal_on.rs`) that un-ignores when (c) passes. **(a)+(b) are
complete but NOT sufficient; a NEW correctness gate (c') is now the blocker: the
alias cross-scheduler reply-routing hop must stop misrouting.**

## GATE EXECUTED (2026-07-04): steal-on serving STILL misroutes gen_call replies -- flip BLOCKED

A quiet box came free (load ~0.1, 32 cores, acceptance fixtures present), so the
env-blocked +S4 serving gate was RUN with steal-on (`DREAM_SERVING_STEAL=on`,
`scripts/perf-phoenix-liveview-load.sh SCHEDULERS=4 MODE=saturation CLIENTS=32`).
Verdict: **do NOT flip.** Steal-on serving DOES scale (correctness gates b/c/d
strong) but STILL misroutes a `gen_server:call` reply -- the exact smoking gun this
doc root-caused. The message + signal FIFO folds did NOT close the alias
reply-ROUTING hop.

**Evidence (two steal-on runs vs one steal-off baseline, same box/rig):**

| serving steal | rt/s (+S4) | migrations | misrouted replies | `removed_failing_handler` | client errors |
|---|---|---|---|---|---|
| ON (run 1)  | 8484 | 2635 | 1 | 11 | 0 |
| ON (run 2)  | 8247 | 2647 | 1 | 24 | **1** (`join-reply`) |
| OFF (baseline) | 1552 | 0 | 0 | 0 | 0 |

- The misroute log line is verbatim the documented defect:
  `PingChannel <0.NNN.0> received unexpected message in handle_info/2:
  {[alias|#Ref<...>], ok}` -- an OTP `gen_server:call` reply (the `[alias|Ref]`
  reply tag) delivered to the WRONG process. It cascades into repeated
  `Logger - error: {removed_failing_handler,default}` (a stray reply crashes the
  default logger handler, which is then removed), and intermittently surfaces
  client-visibly (run 2's single `join-reply` error).
- **Steal-OFF is CLEAN** (0 migrations, 0 misroutes) and sits at the S1 dispatch
  floor (~1552 rt/s), confirming (i) the bug is steal/migration-gated, exactly as
  the phase-scoped carve-out predicts, and (ii) the default (shipped) serving path
  is unaffected -- `channels.rs` parity green on the same binary.
- Reproduced on the committed `#[ignore]`d test path too
  (`serving_saturation_steal_on.rs` via the harness, `DREAM_SERVING_STEAL=on`):
  49528 rt at 11784 rt/s, 1 `join-reply` error -- same signature.

**What this narrows.** The "SEAM REPAIR" above closed the MESSAGE-class FIFO reorder
(same-scheduler resident send vs staged producer, the co-residency flip). But a
gen_call reply routes to an ALIAS, and the misroute is a wrong-DESTINATION error,
not a reorder -- so the culprit is one of the still-un-isolated routing hops this
doc's "candidate break points" listed, most likely the **alias / cross-scheduler
reply-routing path**: `ProcessTable::resolve_alias` +
`deliver_to_local_pid_routed`'s cross-sched arm (`try_route_cross_sched` ships a
`CrossSchedSignal::Send` to the STATIC home `pid.id() % N`, which is stale for a
STOLEN alias owner) + the receiving scheduler's `CrossSchedSignal::Send` drain
(does it re-check live residency / the directory before pushing, or push to
whatever pid the static home now holds?). The alias owner migrating between arming
the alias and the reply arriving is the race window; at ~1 misroute per ~40k
roundtrips / 2600 migrations it is a rare interleaving, but a hard BEAM-compat
violation. The next session should instrument the alias reply delivery under this
rig (or a loom model of `deliver_to_local_pid_routed` racing an alias-owner
migration) to isolate the hop, fix it (FIFO-safe + correctly-routed alias reply
across migration), then the `#[ignore]`d test passes and `serving_steal_enabled()`
default flips to true.

**Landed this session (do NOT re-derive):** serving stays steal-OFF by DEFAULT
(byte-identical to shipped main); `DREAM_SERVING_STEAL=on` opts serving into
steal-on-idle (both the reuse/dist-less and fresh-build/distributed serve paths in
`daemon_cmd.rs`), the repro/measurement gate that replaces the doc's old
worktree-local `disable_steal` no-op hack. A teardown-time wind-down line reports
the cross-scheduler migration total (gate-(c) observability, emitted only under
`DREAM_SERVING_STEAL=on` at N>1). The `#[ignore]`d saturation test is the
executable gate for the fix.

## ROOT-CAUSE CORRECTION (2026-07-05): the alias reply-ROUTING seam is CORRECT -- the miss is downstream in the selective `receive`

The "GATE EXECUTED" section above names the alias cross-scheduler reply-ROUTING
hop (`resolve_alias` + `deliver_to_local_pid_routed`'s cross-sched arm routing to
the stale static home `pid.id() % N`) as the flip blocker. **That root-cause is
FALSIFIED.** Re-running the `#[ignore]`d gate on a fresh binary (the prior gate
almost certainly ran a stale one -- the release binary rebuilt interp/sched/jit on
a clean `cargo build --release`) reproduced the misroute, and live instrumentation
of the routing hop shows the routing is CORRECT:

- The misroute log line is
  `PingChannel <0.213.0> received unexpected message ... {[alias|#Ref<0.0.0.10526>], dropped}`.
- Instrumenting the alias arm of `deliver_send` (`resolve_alias` -> owner) AND the
  final mailbox-insertion funnel (`send_msg_token_prio`) on the live +S4 daemon:
  for the misrouted ref, `resolve_alias(Ref)` returns the CORRECT owner (owner ==
  the receiving pid), and the reply is pushed into that owner's mailbox EXACTLY
  ONCE (`status=Waiting`, the reply lands at `save_ptr == mailbox tail`, identical
  to the ~35k SUCCESSFUL deliveries in the same run). So it is **not a wrong-process
  misroute and not a DREAM-side duplicate** -- the ADR-0022 override-wrapped
  `home_of` + the decoupled `InboxDirectory` producer path route the reply to the
  right owner's migration-stable producer correctly.
- Why "unexpected", then: the correctly-delivered gen_call reply is NOT consumed by
  the owner's selective `receive` (the `gen` call's `{[alias|Ref], Reply}` clause).
  It sits at the mailbox tail and surfaces ~27ms later in `handle_info` (NOT the 5s
  gen timeout -- the owner keeps running gen_calls throughout). This is a rare
  (~1 per ~35k roundtrips, ~1900-2000 migrations) selective-receive / wakeup
  interleaving under migration where a delivered reply is skipped by the `receive`
  scan and orphaned. It is **collector-independent, steal/migration-gated**
  (steal-OFF is clean), and lives DOWNSTREAM of alias routing -- in the receive-scan
  / cross-scheduler-wakeup path (`dreamvm-interp`'s `loop_rec`/`wait` + the
  ingest-wakeup seam), not in `try_route_cross_sched` / `resolve_alias`.

**Regression guard landed (`dreamvm-process`):**
`alias_reply_to_migrated_owner_routes_to_current_home_not_arming_scheduler` and
`alias_reply_static_home_here_but_migrated_reroutes_via_directory` pin the routing
seam correct across a migrated alias owner in both stale-home shapes (they FAIL
only under a pid-collision, i.e. independent per-table pid generators -- the
production shape shares one generator, so they PASS). **The flip stays BLOCKED**;
the next session should instrument the OWNER's `receive`/`loop_rec` resumption +
the `save_ptr` vs cross-scheduler `ingest`/wakeup ordering to isolate the skipped
scan, NOT the alias routing hop (which is proven correct here).

## ORDERING HYPOTHESIS FALSIFIED (2026-07-05): the ingest-before-wake / scan-re-arm slice is loom-proven robust -- the serving-orphan miss is NOT there

The natural next hypothesis after the routing correction was an INGEST-vs-WAKE
ORDERING hole on the cross-scheduler delivery path: a parked receiver re-scans
only when a wake re-enters its scheduler slot, so a staged message whose wake is
dropped (or published before the stage is visible) would leave the parked scan
un-re-armed and the reply orphaned. That hypothesis is now FALSIFIED for the
modeled delivery slice, the same way the routing hypothesis was.

**Static audit (the whole receive/ingest/wake/park path).** Every park decision
INGESTS before it observes: `op_loop_rec`, `op_wait`, and `op_wait_timeout` all
call `drain_signals` (which folds the migration-stable `InboxProducer` via
`ProcessTable::ingest`) BEFORE peeking the mailbox, and a resumed process re-enters
at the `LoopRec` label and ingests again -- the universal pre-observation hook. The
sender STAGES into the producer and only THEN posts the wake (`post_wake`, stage-
before-wake, `Release`). The owning scheduler's `Wake`-drain arm ingests + pushes
`pending_wakeups`; `drain_table_signal_wakeups` flips the target `Waiting ->
Runnable` (gated on `wake_eligible`). The resident direct-push path
(`deliver_to_local_pid_routed`) ingests before the push and appends at the tail
(`save_ptr <= entries.len()`), so a message delivered to a receiver parked at
`save_ptr == tail` lands AT the save pointer, not behind it. No single-message
interleaving I could construct skips a matching message.

**Loom proof (`dreamvm-resources`, `loom_decoupled_inbox.rs` scenario G).** Added
`parked_receive_always_rescans_staged_message_on_wake`: a receiver PARKED in a
selective receive whose ONLY re-scan trigger is a wake, racing a producer stage +
wake, modelled against the REAL ordering (stage-before-wake; drain-wake-then-ingest;
a no-match scan parks and re-runs only on a pending wake). Across EVERY interleaving
the staged message is found -- never skipped. A negative control
(`wake_before_stage_strands_parked_receiver_negative_control`, `#[should_panic]`)
REVERSES the ordering and loom finds the stranding interleaving, so the harness has
teeth and the stage-before-wake ordering (`post_wake`) is proven load-bearing. Green
under `RUSTFLAGS="--cfg loom"`.

**Conclusion.** The the serving-orphan reply miss is NOT an ingest-before-wake ordering
hole -- that ordering is correct and loom-proven. Combined with the earlier routing
correction (routing is correct) and the FIFO/socket-follow loom DoD, the remaining
hop is narrowed further: it is a migration-gated interleaving OUTSIDE the modeled
producer-stage / wake / parked-rescan slice. The two candidates not yet closed by a
model are (a) the migration-TRANSIT window (owner removed from V, not yet installed
on T; the staged reply + its wake arriving during transit -- `pending_migration_arrivals`
buffering + the forward-on-miss re-route), and (b) the gen/OTP-level alias/monitor
deactivation timing relative to the reply's arrival (a reply delivered in the window
between the selective receive returning and `demonitor(Ref, [flush])` deactivating
the alias would land in the mailbox and surface in `handle_info` -- a
demonitor-flush-vs-alias-deactivation question, not a receive-scan bug). The next
session should instrument BOTH under the +S4 rig; the interp receive-scan slice is
now ruled out and should not be re-chased.

**Gate re-run (2026-07-05, quiet box, fresh binary, `DREAM_SERVING_STEAL=on`,
`serving_saturation_steal_on` `#[ignore]`d gate).** Three runs: two at 0 client
errors (~8.3-9.3k rt/s, ~5x the S1 floor), one with **1 `join-reply` client error**
at 35024 roundtrips -- the serving-orphan reply surfacing client-visibly, matching the
documented ~1-per-35k signature. **The flip stays BLOCKED** (bug unfixed; the ordering
hypothesis was wrong, not a missing fix).

**Gate HARDENED against a vacuous pass (this session, `dreamvm-acceptance`):**
- the misroute assertion now also counts the `removed_failing_handler` cascade
  signature (a second, independent witness of the same orphaned-reply defect);
- an explicit `!log.trim().is_empty()` tripwire fails LOUDLY on an empty captured
  log rather than letting the `misroutes == 0` assertion pass on suppressed logging;
- the harness launches the daemon with `DREAM_LOG=info` so the `info`-level
  migration wind-down line is emitted.

**KNOWN GATE-USABILITY DEFECT surfaced by the tripwire (follow-up):** on the
serve-loop / `--sys-config` / endpoint path the harness-captured daemon log
(`daemon.log`, `sh -c 'exec dreamvm daemon ... > log 2>&1'`) comes back EMPTY -- the
daemon's own `println!` boot notes AND the `daemon_note!` migration wind-down line
do not reach the redirected fd (Rust stdout is line-buffered, so this is NOT a
flush/`process::exit` loss; fd 1 is simply not the log file in that path, likely the
embedded-OTP io-tree / `--sys-config` boot reopening it, and the Elixir Logger output
goes to DREAM's "discard sink" io device). The minimal-config `dreamvm daemon`
captures stdout fine, so the divergence is in the serve-loop/endpoint boot. Until
this is fixed the gate can only FAIL (correctly, via the client-error arm or the
empty-log tripwire) -- it cannot PASS even once the serving-orphan is fixed, because the misroute
log arm has no log to read. The fix is to route the migration wind-down line + a
misroute-detection signal through a capturable sink (`DREAM_LOG_FILE` tracing, with
the wind-down line demoted to `tracing::info!`) and confirm the Elixir warning
reaches it rather than the discard sink.

## HOP 3 (2026-07-05): gate-capture FIXED + candidate (b) CONFIRMED as a DREAM divergence -- flip escalated, NOT flipped

Two things this session: the gate-capture defect is fixed (certification now
possible), and the two open candidates from "ORDERING HYPOTHESIS FALSIFIED" are
resolved -- **(b) is the defect and it is a DREAM-vs-OTP divergence, not
OTP-faithful** (correcting an earlier "alias/demonitor-flush is OTP-faithful"
read that checked only the explicit-`demonitor` path). The load-bearing fix is
architectural, so the flip is **ESCALATED, not landed** -- a hot serving path is
not flipped on a fix no deterministic gate can validate here.

### Gate-capture defect: FIXED

Root: the wind-down migration line was a `daemon_note!` = `println!` (daemon
mode), and the harness captured via `sh -c '... > log 2>&1'`. On the serve-loop /
`--sys-config` / endpoint boot fd 1 is reopened, so the redirect came back EMPTY.
Fix (two sites, no runtime-path logic touched):
- `daemon_cmd.rs` wind-down line -> `tracing::info!` (was `daemon_note!`). The
  subscriber writes the `DREAM_LOG_FILE` sink directly (opened in Rust, not fd 1),
  so `parse_migration_count` has a line and the non-vacuous tripwire passes.
- `tests/harness/mod.rs` `start_captured_serving_daemon_at` -> a direct spawn with
  `DREAM_LOG_FILE=<tempdir>/daemon.log` (was the `sh -c '> log 2>&1'` wrapper).
  This captures BOTH the `tracing::info!` wind-down line AND the bridged OTP/Elixir
  Logger events (the misroute `handle_info` warning + `removed_failing_handler`
  route through `backend::emit -> bridge_to_tracing -> tracing::warn!/error!`,
  `dreamvm-logging/src/backend.rs:237-286`), so the misroute log arm is no longer
  vacuous. The client-error arm (`run_saturation`) is unchanged and remains the
  primary correctness witness.

### Candidate (a) migration-transit window: DEFENDED (not the drop)

The producer rides with the process by value; `install_migration` unconditionally
re-`ingest`s + `pending_wakeups.push` (`run_loop/drain.rs:1893-1894`); a stale-home
wake is forward-on-miss re-routed and buffered in `pending_migration_arrivals`
(`drain.rs:853-889`). No drop found in the producer-staged reply path. Residual
thin spot only: an M3 re-home with `publish_override == false` where
`is_inbound_migration_target` keys on the absent override -- not the observed shape
(the reply is delivered, exactly once, correctly routed).

### Candidate (b) alias deactivation racing cross-sched reply delivery: THE DIVERGENCE

DREAM resolves and COMMITS an alias-message SENDER-SIDE at send time; OTP defers
the alias-active check to the RECEIVER's signal-queue processing, in signal order.
That difference is benign single-stream but is exactly what the migration reorder
exposes.

- **Sender-side commit (DREAM):** `ProcessTable::deliver_send` calls
  `resolve_alias(&inner)` at `table.rs:2331`; on a hit the reply is handed straight
  to `deliver_to_local_pid_routed` and committed to the owner's mailbox; on a miss
  it returns `Ok(None)` (dropped, `table.rs:2346`). There is NO receiver-side
  re-check when the owner later ingests/consumes the message.
- **Receiver-side check (OTP):** an alias message is a SIGNAL; `handle_altact_msg`
  (`erts/emulator/beam/erl_proc_sig_queue.c:6026-6046`) checks the alias state at
  signal->message CONVERSION and drops it if the alias is no longer active. So a
  DOWN processed first (which deactivates the alias) causes the later reply signal
  to be dropped -- the reply never becomes a mailbox message.
- **Compounding gap -- no deactivation on monitor DOWN auto-removal:**
  `parse_monitor_opts` (`crates/dreamvm-bif-erlang/src/process.rs:3943-3944`)
  collapses every `{alias, _}` to `has_alias` and DISCARDS the
  `explicit_unalias` / `demonitor` / `reply_demonitor` distinction (its own
  doc-comment admits it, `:3905-3908`); the observer's DOWN drain
  (`crates/dreamvm-interp/src/lib.rs:23334-23336`) removes `monitors_out` but never
  `remove_alias`. So a `{alias,demonitor}` alias -- exactly what `gen:call` uses --
  stays ACTIVE after its monitor fires DOWN. OTP deactivates it:
  `erl_proc_sig_queue.c:6458-6484` (the `ERTS_ML_STATE_ALIAS_DEMONITOR` /
  `ALIAS_ONCE` arms fall to `default:` -> `erts_monitor_tree_delete` with no alias
  node re-inserted; only `ALIAS_UNALIAS` survives).

**Why this is the observed orphan.** `gen:call` = `monitor(process, P,
[{alias,demonitor}])`, send tagged `[alias|Mref]`, `receive {[alias|Mref],Reply} ->
demonitor(Mref,[flush]); {'DOWN',Mref,_,_,R} -> exit(R)` (`stdlib/src/gen.erl:252-281`).
The DOWN clause returns WITHOUT demonitor, relying on `{alias,demonitor}` having
auto-deactivated the alias. In DREAM, when the monitored server replies-then-exits
and the migration reorder makes the DOWN visible to the owner BEFORE the reply,
`gen:call` matches the DOWN, returns to the gen_server main loop, and the alias is
NOT deactivated. The reply (sent while the alias was active -> committed sender-side)
then lands in the mailbox and the main loop's catch-all delivers it to
`handle_info` as `{[alias|Ref], _}`. This matches every element of the 2026-07-05
corrected symptom: reply delivered exactly once, correctly routed, at
`save_ptr == tail`, but surfacing in `handle_info` ~27ms late while the owner keeps
running -- because the receive-scan and the routing ARE correct; the reply simply
should never have been a mailbox message OTP-side. OTP has TWO robustness layers
(message-before-DOWN ordering AND receiver-side alias drop); DREAM lacks both, and
fixing EITHER closes the symptom OTP-faithfully.

**One empirical link still owed (honest gap):** that a monitor DOWN (or a short
`gen:call` timeout) actually fires in the Phoenix ping path was inferred from the
symptom (it is the only OTP mechanism that makes `gen:call` return before the
reply), NOT observed on the live rig. Live instrumentation of the monitor/DOWN
traffic under the +S4 rig (or a differential `gen:call`-to-a-dying-server test with
a forced DOWN-before-reply ordering) would confirm it.

### Fix direction + why ESCALATED (do NOT flip)

Two fixes, both OTP-faithful:
1. **Bounded (deterministically testable, does NOT alone flip the gate):** thread
   the `{alias,_}` sub-option through per-monitor state and, on monitor
   auto-removal (the DOWN drain + the immediate-`noproc`-DOWN sites), call
   `remove_alias` iff the sub-option is `demonitor`/`reply_demonitor` (mirror OTP's
   `ERTS_ML_STATE_ALIAS_MASK` switch). Testable via a `{alias,demonitor}`-monitor
   differential: target dies, then a send to the alias -> OTP DROPS, DREAM currently
   DELIVERS. This closes the DOWN-then-send ordering but NOT the serving case (the
   reply is committed sender-side BEFORE the owner's DOWN-deactivation).
2. **Load-bearing (architectural):** make the alias-active decision RECEIVER-SIDE --
   defer the convert-or-drop to when the owner ingests/consumes the alias-tagged
   message (OTP's signal-queue model), so a reply sent-while-active is still dropped
   if the alias deactivated before the owner processes it. This changes the alias
   delivery model (sender-side commit -> receiver-side ordered convert-or-drop) on
   the hot message path -> ADR-level, material beyond the crate, and the +S4
   1/35k repro is not deterministically reproducible off a quiet box. Per the
   disciplines ("do NOT flip unless 0-errors DETERMINISTIC"; the v0.6 non-serving
   path MUST NOT regress) this is escalated to Daniel, not guess-landed on the
   serving path.

`serving_steal_enabled()` stays default-OFF; the `#[ignore]`d gate stays ignored.
The gate is now CAPTURE-CORRECT (non-vacuous on a clean run), so when fix (2) lands
the gate can PASS deterministically and the flip follows.

## HOP 4 (2026-07-05): the RECEIVER-SIDE alias model is LANDED + OTP-faithful -- but it does NOT close the gate; the residual orphan is the serving-orphan, not alias deactivation

Fix (2) above -- the load-bearing receiver-side convert-or-drop -- is now BUILT and
correct, and the gate RE-RUN with it in place FALSIFIES HOP 3's diagnosis that the
alias-deactivation divergence is the serving flip blocker. It is a real divergence
(now fixed OTP-faithfully), but it is NOT the (dominant) serving orphan mechanism.

### What landed (the alias delivery model change)

A local alias-tagged send (`AliasRef ! Msg`, the `[alias|Ref]` reply target) no
longer resolves-and-COMMITS the message sender-side. The sender resolves the alias
ONLY to find the OWNER to route to and enqueues a new `Signal::AliasMsg { alias,
msg, token, priority }` into the owner's arrival-ordered inbox (the ADR-0022
migration-stable producer at N>1 -- the SAME single visibility point the monitor
DOWN rides, staged as `Signal::Down` by `deliver_cross_sched_via_producer`, so the
reply and the DOWN share ONE ordered queue). The owner's drain
(`dreamvm-interp::drain_signals`, the `Signal::AliasMsg` arm) re-checks
`resolve_alias` at CONVERSION, in arrival order relative to the DOWN:

- alias still active -> convert to the `msg` mailbox message at the signal's arrival
  slot (OTP `convert_to_msg`);
- alias deactivated (a DOWN drained first, which removes a `{alias,demonitor}`
  alias via the alias-DOWN deactivation) -> DROP.

This is OTP's `handle_altact_msg` (`erl_proc_sig_queue.c:6012-6046`) model exactly,
and it serialises with the alias-DOWN deactivation correctly (the DOWN's `remove_alias` and the AliasMsg's
`resolve_alias` re-check run in the same drain loop, in deque order). Sites:
`dreamvm-process` (`Signal::AliasMsg`, `deliver_send_prio`'s Ref arm ->
`deliver_alias_msg_routed`, `detach_terms`), `dreamvm-interp` (the drain arm).
Proven by three interp drain tests: active->convert, DOWN-before-reply->DROP (the
reorder), reply-before-DOWN->deliver-both. All process/interp/sched/node/bif-erlang
suites green; check-layers + clippy -D warnings clean.

### The gate result (do NOT flip): the orphan SURVIVES the receiver-side fix

+S4 `serving_saturation_steal_on` with `DREAM_SERVING_STEAL=on` on this (LOADED,
load avg ~7-11 -- NOT a quiet box) host, 3 runs, fresh release binary carrying the
fix:

| run | round1 rt/s | round2 rt/s | migrations | client errors | misroutes (log) |
|---|---|---|---|---|---|
| 1 | 8639 | 7572 | 4030 | 0 | **1** |
| 2 | 6904 | 8687 | 4891 | 0 | **1** |
| 3 | (same shape) | | | 0 | **1** |

Scaling (b/c/d) is strong -- ~7-8.7k rt/s (~5x the S1 floor), 4000+ migrations, 0
client errors. But gate (a) still shows exactly **1 misrouted `gen_server:call`
reply per ~36k roundtrips**, DETERMINISTICALLY across all 3 runs -- the SAME rate
the pre-fix binary showed (~1/35k). The receiver-side model is verifiably ACTIVE on
the reply path (`op_send` -> `deliver_send` -> the Ref arm -> `AliasMsg` signal), so
this is not a bypass: the orphan simply is not the alias-active-at-conversion
divergence.

### Root-cause refinement: HOP 3 (b) was NOT the blocker -- it is the serving-orphan receive-scan skip

That the orphan survives an OTP-faithful receiver-side convert-or-drop rules out
candidate (b) as the flip blocker and re-confirms the earlier "ROOT-CAUSE
CORRECTION" reading (the section above HOP 3): the reply is **delivered exactly
once, correctly routed, alias still active at conversion -> it legitimately becomes
a mailbox message**, and is then **SKIPPED by the owner's selective `receive` scan**
under a migration-gated wakeup/`save_ptr` interleaving (the serving-orphan), surfacing late in
`handle_info`. HOP 3 over-attributed the symptom to the alias deactivation because a
`{alias,demonitor}` DOWN is the only mechanism that makes `gen:call` return before
its reply -- but the empirical link "a DOWN actually fires in the ping path" was
noted as inferred-not-observed, and this gate run is the disproof: if (b) were the
mechanism, the receiver-side drop would have closed it.

So the alias divergence (b) was REAL and is now fixed on BEAM-compat grounds (a
send-while-active reply whose alias deactivates before the owner converts it is now
dropped receiver-side, matching OTP -- strictly more than the alias-DOWN deactivation's send-side removal),
but it is ORTHOGONAL to the serving flip. The remaining flip blocker is the serving-orphan
selective-receive / cross-scheduler-wakeup skip: a delivered-and-converted reply
that the parked `receive` scan misses. The "ORDERING HYPOTHESIS FALSIFIED" section
loom-proved the MODELED ingest/wake/parked-rescan slice is robust, so the live skip
is in a migration interleaving OUTSIDE that model -- most likely the migration
TRANSIT window (owner removed from V, not yet installed on T) racing the reply's
arrival + its wake, or the converted-message-vs-`save_ptr` position after an
`AliasMsg`/`Down` in-place fold at a reduction-boundary drain (not a LoopRec).

### Posture

`serving_steal_enabled()` stays default-OFF; the `#[ignore]`d gate stays ignored.
The receiver-side alias model is KEPT (it is the OTP-faithful model + a real
BEAM-compat fix, correct + tested + no regression), but it is NOT sufficient to flip
-- and the box here is loaded, so even a hypothetical 0-misroute run could not
certify the flip. Next session: instrument the OWNER's `receive`/`loop_rec`
resumption + `save_ptr` vs the cross-scheduler `ingest`/wake ordering under the +S4
rig with a LIVE monitor/DOWN trace to confirm whether a DOWN fires at all, and
isolate the serving-orphan skip (the alias routing AND the alias resolution model are now both
proven correct + OTP-faithful; do not re-chase either).

## HOP 5 (2026-07-05): BOTH HOP-4 candidates executably closed -- (b) proven UNREACHABLE (tail theorem) + a latent fold gap hardened; (a) transit re-arm proven ROBUST. Flip stays BLOCKED

HOP 4 left two unmodeled candidates for the serving-orphan orphan: (a) the migration-TRANSIT
window racing the reply's wake, and (b) the converted-message-vs-`save_ptr`
position after an in-place fold at a reduction-boundary drain. Strategy this hop
was DETERMINISTIC-FIRST (the four prior hops inferred from the 1/36k live rate).
Both candidates are now settled with executable artifacts, and neither is the
serving flip's blocker -- the orphan lives in an even finer interleaving than
either models.

### Candidate (b): a REAL latent fold gap, but PROVEN unreachable via the live flow

`Inbox::convert_signal_in_place_with_residency` (`dreamvm-process/src/inbox.rs`)
re-inserts the converted message at the drained signal's slot but did NOT pull the
`save_ptr` back when that slot sits strictly BEFORE the pointer -- unlike its twin
`push_priority_message`, which applies exactly that `FS_SET_SAVE_INFO_FIRST`
correction (`if i < save_ptr { save_ptr = i }`, OTP `erl_proc_sig_queue.c`: "We
must set the save pointer otherwise we might miss to match out this ... message").
So a message folded in behind a parked selective-receive scan floor is ORPHANED --
the exact the serving-orphan symptom shape. This is a genuine method-level invariant gap.

FIXED: `convert_signal_in_place` now pulls `save_ptr` back to the insertion index
when `index < save_ptr` (the twin of the priority-insert adjustment; no-op at
`index >= save_ptr`). Deterministic RED->GREEN regression
(`convert_behind_a_parked_save_pointer_stays_scannable`, `dreamvm-process`):
pre-fix the fold leaves `save_ptr` past the reply and the re-scan returns `Suspend`
(orphaned); post-fix the pointer pulls back and the reply is `Consumed`. Verified
RED by reverting the one-line guard.

BUT this gap is NOT the live orphan -- it is UNREACHABLE via the interp flow. The
**tail theorem** (now an executable guard,
`convert_in_place_via_live_ingest_flow_stays_at_or_after_save_ptr`): every scan
point (`op_loop_rec` / `op_wait`) calls `drain_signals` BEFORE it peeks, and
`ingest` folds a cross-scheduler arrival at the TAIL (ordinary message via
`push_message`; signal via `push_signal`; a priority message folds to the front
but self-corrects `save_ptr`). Since ingest and the converting drain are the SAME
`drain_signals` call, a signal is always converted at an index `>= entries.len()`
before the append `>= save_ptr`, and a full-drain leaves no signal to persist into
a later, further-advanced scan. So a live conversion always lands AT OR AFTER the
scan floor -- visible without any pull-back. The fold gap is therefore latent
hardening for every present/future caller, not the serving-orphan mechanism.

### Candidate (a): the transit window DOES re-arm the parked scan (executable)

The existing `migration_mailbox_strand.rs` deterministic two-scheduler harness
proved the racing reply REACHES the migrated receiver's mailbox, but only checked
mailbox PRESENCE -- necessary but not sufficient for the serving-orphan, whose symptom is a reply
that lands correctly yet the parked selective `receive` never consumes it. Added
`transit_buffered_reply_rearms_the_parked_receive_scan`: a CONSUMING receiver
(LoopRec/RemoveMessage/Return) parked `Waiting`, driven through the same
reply-Send-racing-Migrate strand, must WAKE and CONSUME the buffered reply (the
process runs to exit), not merely receive it. GREEN: `install_migration`'s
unconditional re-ingest + `pending_wakeups.push` flips the freshly-installed
receiver `Waiting -> Runnable` and its scan consumes the reply. So the transit
buffer re-arms the scan for the modeled strand interleaving -- candidate (a) is
executably defended for that slice, consistent with HOP 3's static "candidate (a):
DEFENDED (not the drop)".

### Where that leaves it

Five hops now each close a slice WITH PROOF: alias routing, receive-scan /
wakeup ordering (loom scenario G), alias-DOWN deactivation, receiver-side
alias resolution, and now the save_ptr-after-fold arithmetic (tail theorem +
the hardened fold gap) AND the transit re-arm (the consuming-receiver strand test).
The inbox arithmetic, the alias model, the FIFO/socket folds, the wake re-arm, and
the migration transit are ALL proven correct for their modeled interleavings. The
~1/36k orphan persists in an interleaving none of these capture. The strongest
remaining lead is a MULTI-signal / cross-path interaction the single-inbox and
single-strand models do not cover (e.g. a reply staged via the decoupled producer
whose `post_wake` targets the STALE pre-migration home and is dropped, racing
`install_migration`'s compensating re-ingest at a boundary the strand harness does
not step through, OR a reply converted while a DIFFERENT selective receive has
`save_ptr` advanced past it and then abandoned) -- to be reproduced by EXTENDING
the strand harness to drive the producer-stage + stale-home-wake path and a nested
selective receive, deterministically, before any further live-rig inference.

**Posture: the flip stays BLOCKED.** `serving_steal_enabled()` default-OFF, the
`#[ignore]`d gate stays ignored. The convert_signal_in_place hardening is a real
BEAM-compat correctness fix (kept), but the tail theorem proves it does not reach
the live orphan, so it does NOT certify the flip. No live gate was run (the box is
loaded; a 0-misroute run could not certify anyway per HOP 4). Do NOT re-chase
candidate (b)'s save_ptr arithmetic (proven correct) or the modeled transit re-arm
(proven robust); the next hop is the finer producer-stale-wake / nested-receive
interleaving above.

## HOP 6 (2026-07-05): the decoupled-producer STALE-HOME-WAKE path is executably ROBUST -- HOP 5's strongest lead FALSIFIED. Flip stays BLOCKED

HOP 5 named its strongest remaining lead precisely: "a reply staged via the
decoupled producer whose `post_wake` targets the STALE pre-migration home and is
dropped, racing `install_migration`'s compensating re-ingest at a boundary the
strand harness does not step through." This hop drove that exact path
DETERMINISTICALLY (the deliverable HOP 5 asked for -- a repro, not another
inference) and it does NOT drop. The stale-home-wake hypothesis is FALSIFIED at the
`dreamvm-process` / `dreamvm-sched` level.

### What was built (the coverage gap HOP 5 flagged, now closed)

The prior strand tests deliver the racing reply via the per-scheduler INBOX
(`CrossSchedSignal::Send` routed to the thief) -- they never exercise the PRODUCTION
N>1 delivery, which STAGES the message into the owner's migration-stable
`InboxProducer` and posts only a payload-free `Wake` to the home resolved AT SEND
(`ProcessTable::deliver_cross_sched_via_producer`: `dir.get(target).home` +
`post_wake`). Two deterministic tests now drive the producer-stage + stale-home-wake
pair in the LOSING order (`dreamvm-sched/tests/migration_mailbox_strand.rs`):

- `producer_staged_reply_with_stale_home_wake_rearms_after_migration`: the reply is
  staged into the producer AFTER the owner has FULLY migrated V->T (so T's
  `install_migration` re-ingest already ran on an EMPTY producer and missed it), and
  only then does the stale-home `Wake` land on V. The consuming receiver must still
  wake + consume.
- `producer_staged_reply_stale_wake_targets_a_left_home_reroutes`: the strongest
  mis-target the two-scheduler harness can drive -- the stale wake lands on a home
  the owner has LEFT ENTIRELY (mid-hop of a T->V move). Forward-on-miss must follow
  the override to the current home.

BOTH are GREEN. The stale-home wake is neither dropped nor mis-buffered.

### Why it is robust (three independent covers, verified in source)

1. **`install_migration` unconditionally re-ingests + re-wakes** (`run_loop/drain.rs`
   `install_migration`: `table.ingest(&key)` + `pending_wakeups.push(key)` after
   seating the records) -- any message already in the producer at seat time is folded
   and the receiver woken.
2. **Forward-on-miss follows the ALWAYS-published override** to the process's current
   home. A stale-home `Wake` for an absent-here owner resolves `home_of` = the
   override (or the pure resolver), and `try_route_cross_sched` re-routes the `Wake`
   (a coordination signal) onto the true home's inbox AND pokes it; that home ingests
   the migration-stable producer and consumes. Critically, the override is published
   on EVERY genuine migration: all four `pack_and_route_migration` call sites pass
   `publish_override = true` (`grant_migration`, the M5 push, the M3 spawn re-home).
   The `publish_override = false` arm is documented-but-unreached, so `home_of` can
   never resolve to a scheduler the owner has left -- forward-on-miss cannot drop or
   mis-buffer a stale-home wake in the single-owner model.
3. **`pack_for_migration` leaves the directory entry intact** (it removes only the
   `Process` record + cancels the receive timer; the `InboxDirectory` entry and its
   stable producer `Arc` persist). So `dir.get(owner)` during transit returns
   `Some((old_home, producer))`, never `None` -- there is no window where a live
   migrating owner is mistaken for a dead pid and its staged reply dropped by
   `deliver_cross_sched_via_producer`'s directory-absence dead-target arm.

### The 6th narrowing (precise)

Every crate-level mechanism on the producer / wake / forward / install / transit path
now has a deterministic proof or a source-verified cover; combined with the loom DoD
(scenario G, socket-follow) and the HOP-5 tail theorem, the single-owner,
single-threaded model is exhausted -- there is no permanent-loss interleaving in it.
The lone silent-drop arm in `drain_table_signal_wakeups` (the `_ => {}` fallthrough
for a target that is `Running` / not `wake_eligible` when its wakeup is processed)
CANNOT fire in the deterministic model: a process is dispatched and its inbox drained
by the SAME home scheduler, serially between slots, so it is never `Running` at the
instant that scheduler applies its own wakeup. That arm is therefore the prime
suspect for the live 1/36k orphan, but only under GENUINE multi-thread timing -- a
status-vs-wakeup TOCTOU where the ingest lands the message in the mailbox while the
`Waiting -> Runnable` flip is swallowed against a transiently-non-`Waiting` view.
That is a LOOM target (model the real `pending_wakeups.push` + `drain_table_signal_wakeups`
status read racing the owner's own park/dispatch transition), NOT a single-step
strand target, and it is the recommended next hop. The alternative residual is the
interp NESTED selective-receive `save_ptr` path (HOP 5 candidate, out of this crate's
scope, tail-theorem-latent) -- to be probed only if the loom status/wakeup model
comes back robust too.

**Posture: the flip stays BLOCKED.** `serving_steal_enabled()` default-OFF, the
`#[ignore]`d gate stays ignored. No RED was produced -- because the mechanism HOP 5's
lead named is already defended in code (three covers above) and is now regression-
guarded by two deterministic tests. Do NOT re-chase the producer stale-home-wake
path (proven robust here); the next hop is the multi-thread status/wakeup TOCTOU
loom model.

## HOP 7 (2026-07-05): the status-vs-wakeup TOCTOU is LOOM-PROVEN ROBUST -- the `_ => {}` arm is architecturally unreachable for a live wake. Flip stays BLOCKED

HOP 6's prime suspect -- the `_ => {}` silent-drop fallthrough of
`drain_table_signal_wakeups` firing for a transiently-`Running`/non-`wake_eligible`
target under genuine multi-thread timing -- is now the target of a LOOM model
(scenario H, `dreamvm-resources/tests/loom_decoupled_inbox.rs`). The exhaustive
interleaving search comes back ROBUST: no swallowed-wakeup interleaving exists in
the faithful model. Six single-stepped hops could not reproduce the orphan; the
seventh, using loom (the right tool for a TOCTOU), also cannot -- and it says why.

### What the loom model proves

Scenario H (`status_vs_wakeup_owner_applies_wake_serially_never_orphans`) models the
exact mechanism: a cross-scheduler sender thread stages the reply into the
migration-stable producer and posts the payload-free `Wake` AFTER the stage
(`post_wake`, stage-before-wake), racing the OWNING scheduler's own park/dispatch
status cycle (`Waiting -> Runnable -> Running -> scan -> park Waiting`). Each owner
slot drains the wake (`ingest` + `pending_wakeups.push`), applies it against the
LIVE status via the full `drain_table_signal_wakeups` match -- the `_ => {}` arm
reproduced verbatim -- then dispatches. Across EVERY interleaving loom explores, the
parked receiver ends dispatched and consumes the reply. The wake is never swallowed.

The load-bearing reason (now an executable proof, not an argument): the
wake-application and the dispatch that sets `Running` are the SAME serial owner
thread. In `run_one` the two `drain_table_signal_wakeups` calls
(`run_loop/mod.rs:504` and `:626`) run STRICTLY BEFORE `pool.dequeue` +
`status = Running` (`:775`), and the dispatch-result handler returns the receiver to
`Waiting` at the slot tail before the next slot's drain. So the owner's receiver is
`Waiting` (`wake_eligible`) -- never `Running` -- at every wake-apply point. The
`_ => {}` `Running` arm is unreachable for a live wake. Migration does not open a
cross-thread window either: the handoff is a MOVE (`pack_task` removes from the
victim before `install_migration` seats on the thief), so no two threads ever hold
the receiver's status/`pending_wakeups` concurrently, and the wake routes to the
current home via the ALWAYS-published override (HOP 6's forward-on-miss).

A negative control (`status_vs_wakeup_swallowed_flip_orphans_parked_receiver_negative_control`,
`#[should_panic]`) FORCES the swallowed `Waiting -> Runnable` flip (routes a
`Waiting` target through `_ => {}`) and loom finds the orphan on every interleaving
-- so the harness has teeth and the `Waiting` classification is proven load-bearing.

### The bare-atomic RED was a loom artifact, not a VM bug (documented so it is not re-chased)

The FIRST cut of scenario H modelled the wake as a bare `AtomicBool` (swap on the
owner, `Release` store on the sender) and went RED -- the reply orphaned. That RED
is a LOOM MODELING ARTIFACT, not a VM defect: a reader-side RMW (`swap(false)`)
executed BEFORE the sender's store leaves loom's relaxed-memory view stale, so
subsequent swaps miss the store even across `join` (reduced to a two-line probe:
a pre-`join` `swap` + a post-`join` `swap` can BOTH read `false`). The real VM never
exhibits this because the wake is NOT a swapped flag -- it is a queued
`CrossSchedSignal::Wake` on the per-scheduler `cross_sched::Channel` (an
`Arc<Mutex<Vec<_>>>`), drained under a Mutex every slot by `drain_scheduler_inbox`.
Re-modelling the wake through that real channel (whose Mutex-backed `drain`
synchronises-with the sender's post-stage `send`) makes scenario H GREEN across
every interleaving. Scenario G (the serving-orphan) already used the bare bool safely only because
its unconditional mutex-backed `ingest` refreshes the view each slot; scenario H's
gated ingest exposed the artifact, which the channel model retires. Lesson for
future loom work on this seam: model a wake as a channel drain, never a bare atomic.

### Validation

- `RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources --test loom_decoupled_inbox
  --release`: **11/11 green** (scenarios A-H + both negative controls; scenario G and
  the HOP-5/6 socket-follow / co-residency loom DoD unchanged).
- `cargo test -p dreamvm-process -p dreamvm-sched -p dreamvm-resources -p dreamvm-interp`:
  **0 FAILED** (139 `test result: ok`), incl. the HOP-5/6 guards
  (`convert_in_place_via_live_ingest_flow_stays_at_or_after_save_ptr`,
  `convert_behind_a_parked_save_pointer_stays_scannable`,
  `transit_buffered_reply_rearms_the_parked_receive_scan`,
  `producer_staged_reply_with_stale_home_wake_rearms_after_migration`,
  `producer_staged_reply_stale_wake_targets_a_left_home_reroutes`,
  `alias_reply_to_migrated_owner_routes_to_current_home_not_arming_scheduler`).
- `cargo xtask check-layers`: ok. Clippy `-D warnings` clean on the loom test target
  (incl. `--cfg loom`) and on `dreamvm-resources --tests` (normal cfg). (A
  pre-existing `--cfg loom --tests` compile error in `socket_delivery.rs`'s inline
  test module is unrelated -- the loom integration tests build via `--test <name>`,
  not `--tests`.)

### Posture: 7 hops in, the flip stays BLOCKED -- and this is a decisive finding

`serving_steal_enabled()` stays default-OFF; the `#[ignore]`d gate stays ignored. No
live +S4 gate was run: loom is the tool for this TOCTOU (a single-stepped run passes,
as six hops did), the box here is loaded (a 0-misroute run could not certify anyway
per HOP 4), and -- critically -- loom found no RED, so there is no fix to validate.

Every crate-level and modeled slice on the serving delivery/wakeup path is now proven
robust with an executable artifact: alias routing, receive-scan/wakeup
ordering (loom G), alias-DOWN deactivation, receiver-side alias resolution
, save_ptr-after-fold (tail theorem + the hardened fold gap), migration transit
re-arm, the producer stale-home-wake path (HOP 6), and now the multi-thread
status-vs-wakeup TOCTOU (loom H). The single-owner serialisation of status +
`pending_wakeups` is the invariant that closes the last modeled hole.

The honest state of the perf lever: **serving stays steal-OFF**. The residual ~1/36k
orphan is not reproducible in any deterministic or exhaustive model built across
seven hops. The two remaining, non-crate-modeled possibilities are (a) the interp
NESTED selective-receive `save_ptr` path (HOP 5's out-of-crate tail-theorem-latent
candidate) and (b) a genuinely research-grade multi-thread race that only a REAL
multi-thread stress-repro rig (a controlled +S4 harness driving the exact migration +
reply-arrival interleaving under a deterministic scheduler injection, not the load
rig's statistical 1/36k) could surface. Recommendation to escalate: either build that
stress rig or accept serving-steal-off as the shipped posture and re-file serving
core-scale as a bounded research item -- do NOT flip on an unreproduced race, and do
NOT re-chase the status/wakeup TOCTOU (loom-proven robust here).

## HOP 8 (2026-07-05): the REAL-THREAD fault-injection rig -- the migration/reply/wake seam is ROBUST under 320k real migrations. Flip stays BLOCKED (research-limit finding hardened, now with a committed repro harness)

HOP 7 recommended exactly one of two next moves: build a REAL multi-thread
stress-repro rig, or accept steal-off and re-file serving core-scale as bounded
research. This hop built the rig -- the tool the seven prior hops did NOT try (they
used single-thread strand models and `loom`, an exhaustive model of a SIMPLIFIED
thread/memory model; HOP 7's own lesson was that the model abstracts away the real
timing). The rig reproduces the orphan on demand under a negative control but finds
ZERO orphans in the real code across 320,000 real cross-thread migrations with
fault injection at every suspect seam. That is a STRONGER research-limit finding
than the models gave, and it ships with the harness for any future attempt.

### What was built (`crates/dreamvm-sched/tests/serving_realthread_stress.rs`)

Three REAL `Scheduler`s on three REAL OS threads, wired exactly as production
(`SchedulerSet::build_with_home_of` installs the cross-scheduler outbox + the
ADR-0022 inbox directory + the migration-stable producers + the steal state + the
wakers). Per iteration it drives the exact live shape with each actor on its own
thread so they genuinely race:

- the victim (sched 0) spawns a fresh CONSUMING receiver `A` parked in a `receive`
  (the gen-call caller awaiting its reply, published into the directory);
- the thief (sched 1) issues the REAL steal (`route_migration_to` enqueues a
  `MigrateRequest` -> the victim's `grant_migration` packs `A` + publishes the
  override + routes the `Migrate` handoff -> the thief's `install_migration` seats
  it) -- the whole production handoff, executed across the X and Y threads;
- the replier (sched 2) sends the reply via the REAL producer path
  (`try_route_cross_sched` -> `deliver_cross_sched_via_producer`: stage into `A`'s
  migration-stable producer + post the payload-free `Wake` to `A`'s resolved home);

all three fired concurrently so the reply/wake races the handoff. Then it drives
every scheduler to GLOBAL QUIESCENCE and checks the orphan directly and
timing-free: at true quiescence a correctly-delivered reply must have woken `A`, so
`A` ran its `receive`, consumed the reply, and EXITED. `A` still resident + parked
(`Waiting`) with the reply stranded in its mailbox == a lost wakeup == the orphan
(no 27ms threshold, no flake -- absence/presence is the oracle).

### Fault injection widens the 1/36k window (`dreamvm_resources::fault_inject`)

A new test-only module (behind the off-by-default `fault-inject` cargo feature on
`dreamvm-resources`, propagated to `-process`/`-sched`; every call site is
`#[cfg(feature = "fault-inject")]` so the DEFAULT release compiles the hooks out
ENTIRELY -- not even a relaxed atomic load: `nm` shows 0 `fault_inject` code symbols
in the default `dreamvm-sched`/`-process` rlibs, the shipped scheduler hot path is
hook-free) stalls -- never reorders -- the calling thread at the exact seams the
prior hops flagged: `AfterStageBeforeWake` (stage-vs-wake, HOP 6's
stale-home window), `MigrationTransit` (packed-off-V-not-yet-on-T, HOP 5's transit),
`AfterStatusFlipBeforeWake` (the `Waiting->Runnable`-flip-vs-`pool.wake` TOCTOU,
HOP 7), and `BeforeWakeIngest`. The sweep arms each point, and three cross-seam
combinations, at high intensity. A correct implementation must be robust to
arbitrary delays here; a delay that produced an orphan would reveal a real ordering
bug.

### The result: 320,000 real migrations, ZERO orphans

`[baseline] / [stage-before-wake] / [migration-transit] / [status-flip-before-wake]
/ [before-wake-ingest] / [transit+stage] / [transit+statusflip] / [stage+statusflip]`
= 8 configs x 40,000 iterations, **40,000/40,000 migrations, 0 orphans on every
one** (plus the committed default sweep 8 x 800 and multiple intensity settings).
The real code wakes the migrated parked receiver correctly on every interleaving
the rig could force.

### The rig has TEETH (the decisive control, why the null is not vacuous)

The negative control (`teeth_check_swallowed_migration_wake_orphans_the_parked_receiver`,
`fault_inject::set_swallow_migration_wakes`) SWALLOWS the migration wakeup push
(`install_migration`'s unconditional re-wake + the `Wake`-drain arm's re-wake) while
keeping the ingest -- re-creating the exact lost-wakeup orphan. Armed, the rig
orphans **300/300 and 500/500** iterations with the precise bug signature
(`present: true, waiting: true, mailbox_len: 1` -- reply in the mailbox, receiver
parked, never woken). So the detector fires reliably AND every reply in the rig
genuinely rides the migration re-ingest/wake seam under suspicion -- the green sweep
exercises the suspect path 100% of the time and it holds. This is the real-thread
analogue of HOP 7's loom `#[should_panic]` swallowed-flip control that proved that
harness had teeth.

### Faithfulness note (what the rig does and does not model)

The rig force-migrates a parked (`Waiting`) receiver via a real `MigrateRequest`;
organic steal only SELECTS runnable tasks, but selection is not where a lost-wakeup
lives -- the pack/route/install + producer-stage + `Wake` DELIVERY seam is exercised
byte-identically regardless of the victim's status, and migrating a
parked-awaiting-reply process is the tightest stress of that seam (a runnable
migration cannot orphan -- the process runs and self-ingests at its next
`LoopRec`). So the rig targets exactly the seam the orphan would inhabit.

### Posture: the flip stays BLOCKED -- and this is now the strongest form of the finding

`serving_steal_enabled()` stays default-OFF; the `#[ignore]`d gate stays ignored. No
live +S4 gate was run (loom + real-thread rig both find no RED, so there is no fix to
validate, and the box is loaded). Eight hops -- five deterministic strand slices, two
loom scenarios (G + H), and now a real-thread + fault-injection rig over 320k
migrations -- each close the serving delivery/wakeup seam with an executable artifact
and none reproduce the orphan. The residual ~1/36k live-serving orphan is NOT in the
`dreamvm-process`/`-sched`/`-resources` migration/reply/wake machinery. The ONE
remaining non-crate candidate is HOP 5's out-of-crate interp NESTED
selective-receive `save_ptr` path (tail-theorem-latent, needs an interp-level rig,
not this scheduler-level one). Recommendation UNCHANGED and now decisively evidenced:
accept serving-steal-off as the shipped posture and re-file serving core-scale as a
bounded research item; do NOT flip on an unreproduced race. The rig
(`serving_realthread_stress.rs` + `fault_inject`) is the committed deliverable for
the next attempt -- run it with
`cargo test -p dreamvm-sched --features fault-inject --test serving_realthread_stress`
(`RT_STRESS_ITERS` / `RT_STRESS_INTENSITY` env-tunable; default build is an empty
binary, hook-free) -- point it at the interp nested-receive path (drive `A` through
a multi-clause selective receive that advances `save_ptr` past a slot) rather than
re-running the scheduler seam (robust here). Do NOT re-chase the migration/reply/wake
seam.
## HOP 9 (2026-07-05): the interp NESTED selective-receive `save_ptr` is DETERMINISTICALLY ROBUST -- the last concrete modeled candidate closed. Flip stays BLOCKED

HOP 5/6/7 each named the same lone out-of-crate residual: the interpreter's NESTED
selective-receive `save_ptr` save/restore (HOP 5: "a reply converted while a
DIFFERENT selective receive has `save_ptr` advanced past it and then abandoned...
a nested selective receive"; HOP 6/7: "the interp NESTED selective-receive
`save_ptr` path -- out of this crate's scope, tail-theorem-latent"). This hop drove
that exact path DETERMINISTICALLY through the LIVE interp Dispatcher with a real
`.beam` fixture (the deliverable the prior hops deferred), and it does NOT orphan.

### The nested gen:call shape, reproduced

`crates/dreamvm-test-fixtures/sources/nested_receive_saveptr.erl` +
`crates/dreamvm-interp/tests/nested_receive_saveptr.rs` (driven via
`Harness::run_scheduled`, the real interp scheduler with live mailboxes):

- A server runs an OUTER receive; its matched clause body enters an INNER selective
  receive (the nested gen:call: a gen_server whose `handle_call` makes a nested
  `gen:call`, parking in an inner receive for the sub-reply).
- The driver hands the server `outer_start`, waits for an `inner_ready` handshake
  (proving `outer_start` was consumed and the mailbox drained), then sends the
  OUTER-matching `{outer_late, _}` FIRST and the INNER `{inner, _}` SECOND. FIFO
  message ordering from the single driver guarantees `{outer_late, _}` sits BEHIND
  `{inner, _}`, so the inner scan is FORCED to skip it (advancing the save pointer)
  before matching `{inner, _}`. No timing race: whether the server is already parked
  in the inner receive or still executing toward it, the save-pointer sequence is
  identical.
- On resume the OUTER receive must match the skipped `{outer_late, _}`.

`probe/0` returns `late_payload`; `probe_multi/0` (two outer-matching messages
interleaved with non-matching noise) returns `[a,b]` in mailbox order. Both
byte-match the OTP 29.0.1 oracle (verified live, `erlc` + `mise exec -- escript`).

### Why it is robust (single save pointer + reset-on-consume, matching OTP)

The per-process save pointer is SINGLE and shared by every nested receive
(`Inbox::save_ptr`). Every receive that COMPLETES does so via a match or a timeout,
and BOTH reset it to the head:

1. **Match**: `op_remove_message -> Inbox::consume_current_message` sets
   `save_ptr = 0` (`crates/dreamvm-process/src/inbox.rs`). OTP:
   `remove_message -> erts_msgq_set_save_first(c_p)`.
2. **Timeout**: `op_timeout -> Inbox::reset_save` sets `save_ptr = 0`. OTP:
   `timeout() -> erts_msgq_set_save_first(c_p)`.

So when the inner receive matches its own message it resets the pointer, and the
resumed outer receive re-scans the WHOLE queue from the head -- the message the
inner scan skipped is at its original slot, ahead of the reset floor, and is found.
DREAM's `recv_marker_*` opcodes are no-ops (`op_recv_marker_reserve/bind/use/clear`
never touch `save_ptr`), so every receive is a full-queue scan from the head -- the
conservative, always-correct behaviour (it never skips a matchable message).

**Teeth verified**: temporarily breaking the reset (`save_ptr = i` instead of `0`
in `consume_current_message`) turns BOTH probes RED with the exact `orphaned`
symptom (the outer resume's `after 2000` clause fires -- the skipped reply
mis-routed to a later receive, the live the serving-orphan shape). Reverted; no RED under correct
code.

### The conversion-during-inner-receive vector is the composition of two proven halves

The one thing a single-scheduler `.beam` fixture does not exercise is the
cross-scheduler signal->message CONVERSION fold DURING the inner receive. That vector
is exactly the composition of (a) this hop's interp nested-receive `save_ptr`
sequencing and (b) HOP 5's tail theorem -- and the tail theorem's append-at-tail
invariant is DEPTH-INDEPENDENT: `ingest` folds a cross-scheduler arrival at
`entries.len()`, and `save_ptr <= entries.len()` holds no matter how far an inner
receive has advanced the pointer, so a converted message always lands AT OR AFTER
the inner scan floor. If it matches the inner pattern it is consumed; if it matches
the outer it is skipped and survives the inner match's `save_ptr = 0` reset for the
outer resume. Both halves are independently proven
(`convert_in_place_via_live_ingest_flow_stays_at_or_after_save_ptr` +
`convert_behind_a_parked_save_pointer_stays_scannable` in `dreamvm-process`; this
hop's fixture in `dreamvm-interp`). No un-modeled interleaving remains in the
single-owner model.

### Validation

- `cargo test -p dreamvm-interp`: **0 FAILED** (incl. the two new
  `nested_receive_saveptr` probes; all receive-semantics tests green).
- `cargo test -p dreamvm-process -p dreamvm-sched -p dreamvm-resources`: **0 FAILED**
  (112 `test result: ok`), incl. the HOP-5 tail-theorem guard, the
  `convert_behind_a_parked_save_pointer_stays_scannable` fold guard, the HOP-5
  transit re-arm (`transit_buffered_reply_rearms_the_parked_receive_scan`), and the
  HOP-6 producer stale-home-wake strands.
- `cargo test -p dreamvm-jit-cranelift --test equivalence --features unsafe-jit`:
  **66 passed, 0 failed** (interp vs JIT parity intact).
- `cargo xtask check-layers`: ok. Clippy `-D warnings` clean on `dreamvm-interp` +
  `dreamvm-test-fixtures` (`--all-targets`); `cargo fmt --check` clean. The loom G/H
  DoD is untouched (this hop adds only a fixture + an interp test; no
  `dreamvm-resources` change).

### Posture: 9 hops in, the flip stays BLOCKED -- and the candidate space is now EXHAUSTED

`serving_steal_enabled()` stays default-OFF; the `#[ignore]`d
`serving_saturation_steal_on` gate stays ignored. No bug was found and there is
therefore no fix to validate -- the nested-receive `save_ptr` is robust exactly as
the scheduler machinery (HOP 8's 320k-migration real-thread rig) and every prior
modeled slice were. This closes the LAST concrete modeled candidate. The residual
~1/36k orphan is not reproducible in any deterministic, exhaustive, real-thread, OR
interp-level model built across nine hops. Recommendation (unchanged from HOP 7, now
fully substantiated): accept serving-steal-off as the shipped posture and re-file
serving core-scale as a bounded research item requiring a real full-daemon
scheduler-injection rig (a controlled `+S4` harness driving the exact migration +
reply-arrival + nested-receive interleaving under deterministic injection) -- do NOT
flip on an unreproduced race, and do NOT re-chase the nested-receive `save_ptr`
(proven robust here, with teeth).

## HOP 10 (2026-07-05): the alias-tag REF PATTERN-MATCH under migration is ROBUST -- the logically-primary "delivered-but-not-matched" mechanism, closed with teeth. Flip stays BLOCKED

Ten hops in, the symptom (delivered + scannable + wakeup-fires but NOT consumed)
logically implies a *pattern-match* failure -- and none of HOPs 1-9 tested whether the
delivered `[alias|Ref]` reply tag term-equals (`=:=`) the parked receive pattern's
`Ref` after migration/copy (loom G *assumed* the match). HOP 10 tested exactly that and
it is ROBUST, traced in source: a `Ref` is a value type (`erly_symbols::Ref` =
node+creation+id) deep-cloned faithfully by `copy_into` in both flip states; migration
is a whole-`Process` MOVE so the mailbox rides along verbatim. (`=:=` routes
`compare_refs`; the local alias refs here are all creation-0 so the tag match is
unaffected by the later cross-node creation-comparison fix.) Deliverables
(`dreamvm-term/tests/ref_copy_repr.rs`, a `dreamvm-process` migration-MOVE test, and
`dreamvm-interp/tests/ref_reply_match.rs` driving the real `receive {[alias|Ref],R}`
against a ref that made the full cross-process copy round-trip -- `probe_alias_tag ->
done`, byte-matching the OTP 29.0.1 oracle). Teeth: `probe_mismatch -> orphaned`, so the
GREEN is not vacuous. This closed the last TERM-level candidate; the reframe to
real-daemon reproduce-and-instrument (HOP 11+) followed. Do NOT re-chase ref-equality.

## HOP 11 (2026-07-05): REPRODUCED in the REAL daemon + captured the full-state per-ref timeline -- the orphan is an ALIAS-LIFETIME miss, NOT a lost wakeup / save_ptr skip. The HOPs 5-10 line is FALSIFIED by real data. Flip stays BLOCKED

HOPs 5-10 recommended a real full-daemon injection rig or acceptance. This hop did
the thing every prior hop avoided: it INSTRUMENTED THE REAL +S4 Phoenix serving
daemon to capture a per-ref alias-reply timeline, ran the live `serving_saturation_steal_on`
gate REPEATEDLY, and caught the orphan **5 times, deterministically (1 per run)**.
The captured snapshot -- the ordered (event, slot, save_ptr, mailbox_len, home,
deactivation, DOWN) sequence at the actual failure -- is the one thing ten modeling
hops could not produce, and it OVERTURNS the working root-cause.

### The instrument (`dreamvm_resources::alias_trace`, env-gated, zero-cost default)

A per-ref timeline map keyed on `erly_symbols::Ref`, gated on `DREAM_ALIAS_TRACE=<sink>`
(read once into a relaxed atomic at daemon boot; every call site is
`if alias_trace::enabled()` -- one relaxed load, predictable-not-taken, when off; the
default binary that never sets the env var pays only the branch). Hooks at the real
seams:
- **stage** -- `ProcessTable::deliver_alias_msg_routed` (both arms: cross-scheduler
  producer-stage with the wake-target home, and resident push with owner status);
- **convert** -- the interp `Signal::AliasMsg` drain arm, recording the post-fold
  `save_ptr` / slot / mailbox length and the driving scheduler;
- **consume** -- `op_remove_message`, recognising the `{[alias|Ref], _}` gen:call
  reply tag in X[0] and recording the matched `save_ptr`;
- **deactiv** -- `ProcessTable::remove_alias` (the single deactivation chokepoint:
  demonitor / unalias / DOWN auto-removal);
- **down** -- the interp `Signal::Down` arm (a monitor DOWN drained for the ref).
A consume whose latency from the first event exceeds `DREAM_ALIAS_TRACE_THRESHOLD_US`
(default 3ms) DUMPS the full timeline. The sink is a plain Rust-opened file, immune to
the HOP-3 `DREAM_LOG_FILE` / discard-sink capture divergence.

### The captured orphan (5 deterministic reproductions, one representative)

```
==== ORPHAN alias reply #Ref<0.6788.0.0> : consumed 20500us after stage ====
  [ 8441246us] stage    home=0            staged-producer   (owner absent here -- cross-sched)
  [ 8441632us] convert  save_ptr=6 slot=6 mbox_len=7        (386us after stage; alias ACTIVE -> converted)
  [ 8461746us] consume  save_ptr=0        mbox_len=1        (20114us after convert)
```
Every one of the five (gaps 8.5ms / 10.1ms / 11.2ms / 15.7ms / 20.1ms) shows the same
shape, and it is decisive:

1. **The reply is delivered, routed correctly, and CONVERTS with the alias ACTIVE**
   (it converts, not drops) within 0.4-4ms. Delivery / routing / the receiver-side
   convert are CORRECT -- re-confirming the routing-correct finding.
2. **The convert is tail-consistent** (`slot == save_ptr`): the reply lands AT the
   scan floor, immediately scannable. The HOP-5(b) save_ptr-behind-slot fold gap does
   NOT occur live.
3. **It is consumed 8-20ms later by a HEAD-scan receive** (`save_ptr == 0`, matched at
   the head), i.e. the gen_server MAIN LOOP's catch-all (-> `handle_info`), **NOT** a
   parked gen:call selective receive -- which would consume in ~1us AT `save_ptr == slot`
   (proven by the 100+ non-orphan dumps in the same run, whose convert->consume gap is
   1-2us). Between convert and consume the mailbox drains 7->1 and `save_ptr` resets
   repeatedly: **the owner is actively RUNNING its main loop the whole time, not parked.**
4. **NO monitor DOWN is drained for the ref**, and **the alias is NEVER deactivated**
   (`remove_alias` never fires for it).

### What this FALSIFIES (with real-daemon evidence)

The entire HOPs 5-10 hypothesis line -- "a delivered reply is orphaned because the
PARKED selective receive skips it under a migration-gated wakeup/save_ptr interleaving"
-- is **FALSIFIED**: the receiver is demonstrably NOT parked (a parked receiver consumes
in ~1us; the orphan owner runs its main loop for 8-20ms). There is no lost wakeup and
no save_ptr skip. Every mechanism those hops proved robust (migration transit, producer
stale-home wake, status-vs-wakeup TOCTOU, the 320k real-thread rig, nested-receive
save_ptr, the tail theorem) is robust -- they were testing the WRONG seam. The bug was
never in the migration/reply/wake machinery.

### What this POINTS TO (the reoriented root cause)

An **alias-LIFETIME divergence**, i.e. HOP 3's candidate (b) class, but a form HOP 4's
receiver-side convert-or-drop did NOT close. OTP `gen:call` mints `{alias, demonitor}`
and calls `erlang:demonitor(Mref, [flush])` on BOTH its success and timeout paths
(`stdlib/src/gen.erl` do_call, line 257: "Using alias to prevent responses after
'noconnection' and timeouts"), which deactivates the alias -- so any reply arriving
after the caller leaves gen:call is DROPPED at the receiver-side alias check. In the
DREAM orphan the alias is still active when the promptly-delivered reply converts (so it
becomes a mailbox message) AND is never deactivated (no demonitor, no DOWN), so the reply
surfaces in the main loop's `handle_info`. The owner is not consuming its own reply at
the gen:call receive, yet its alias-deactivation never runs.

### The precise OPEN question (next hop = interp receive-resume instrumentation)

The captured events (stage/convert/consume/deactiv/down) leave one contradiction the
5-event instrument cannot resolve: the owner runs its MAIN LOOP (so gen:call must have
returned), yet none of gen:call's three exits fired -- no reply-success demonitor, no
timeout demonitor, no DOWN. The next hop must instrument the INTERP receive-resume seam
(the parked gen:call `loop_rec` IP + `save_ptr` transitions + the wakeup that resumes it)
and the gen:call success-path `demonitor`, correlated by ref, to pin WHY the owner leaves
its gen:call receive without consuming the active, tail-consistent reply and without
deactivating the alias. Only then is the OTP-faithful fix (the receive-side alias
once-deactivation / the gen:call-exit deactivation ordering) determined -- an alias-model
change on the hot message path, ADR-level, NOT to be guess-landed on the serving path
(the v0.6 non-serving path must not regress; HOP 3 already escalated this class).

### Validation

- Instrument built into the release binary; `serving_saturation_steal_on` gate run 5x
  with `DREAM_SERVING_STEAL=on` + `DREAM_ALIAS_TRACE`: the gate FAILS all 5 (misroute
  reproduced, 3673-4754 cross-scheduler migrations each), and the instrument captures
  exactly ONE large-convert->consume-gap orphan per run (the true the serving-orphan) plus slow-ingest
  noise (large stage->convert, ~1us convert->consume -- the owner simply not scheduled
  for a few ms; NOT orphans).
- `cargo test -p dreamvm-interp -p dreamvm-process -p dreamvm-sched -p dreamvm-resources`:
  **0 FAILED** (~1539 passed), incl. every prior HOP guard. `cargo clippy -D warnings`
  clean on the three touched runtime crates (`--all-targets`); `cargo xtask check-layers`:
  ok. The instrument is zero-cost in the default build (env-gated, single relaxed load).

### Posture: 11 hops in, the flip stays BLOCKED -- but the search is REORIENTED with hard data

`serving_steal_enabled()` stays default-OFF; the `#[ignore]`d gate stays ignored. No fix
landed (the exact mechanism needs the interp receive-resume hop; an architectural
alias-model change is not guess-landed on the hot path). The decisive deliverable is the
committed instrument (`dreamvm_resources::alias_trace` + the 5 hooks) and the captured
real-daemon timeline, which -- for the first time in eleven hops -- shows the orphan is an
alias-lifetime miss on a NOT-parked owner, closing the door on the migration/wakeup/save_ptr
line and opening the interp gen:call-exit / alias-deactivation door. Do NOT re-chase the
scheduler/wakeup seam (proven robust AND now shown to be the wrong seam by live capture);
the next hop instruments the interp gen:call receive-resume + success-path demonitor.

## HOP 12 (2026-07-05): the interp receive-resume seam is instrumented -- the orphan is a LEAKED `{alias, demonitor}` alias; all four OTP deactivation paths FALSIFIED with real data; HOP 11's "not parked" REVISED. Flip stays BLOCKED (no guess-landed fix)

HOP 11 left one open contradiction: the owner's gen:call had returned (main-loop consume)
yet none of gen:call's exits fired (no success/timeout demonitor, no DOWN). This hop built
the interp receive-resume instrumentation HOP 11 called for and ran the real +S4 serving
gate five times, capturing the orphaned ref's FULL life story. The contradiction is
resolved into a precise, evidence-backed picture -- and it REVISES HOP 11.

### The instrument (added to `dreamvm_resources::alias_trace`, env-gated, zero-cost default)

Standalone, PRUNING-IMMUNE lines (survive the consume-prune that hides
`record_deactivate`/`record_down`), all keyed on the ref so a leaked alias is
reconstructable across the whole run:
- **`rcv-park` / `rcv-parkT`** (interp `op_wait` / `op_wait_timeout`): a process parks in
  (infinity / timed) `receive` while holding gen:call aliases -- names the pid, resume IP,
  and every held ref.
- **`rcv-scan`** (interp `op_loop_rec`): an alias-holder PEEKS an alias-reply tuple --
  the scan floor (`save_ptr`) and whether the peeked ref is one it holds (`held`).
- **`rcv-timeout`** (interp `op_timeout`): a receive-after fires while holding aliases.
- **`demon`** (`demonitor_impl`) / **`unalias`** (`unalias/1`): the gen:call-exit
  deactivations, with `mon_active` + `alias_in_table` (was the alias still registered?).
- **`resolve`** (`ProcessTable` alias send): every routing of a reply to an alias.
- **`down-msg`** / **`consume-any`** (interp `op_remove_message`): an alias-holder consumes
  a `{'DOWN',Ref,...}` for a held alias, resp. ANY message it matches out (with shape).

### The captured orphan (representative, five deterministic reproductions)

Owner `<0.226.0>`, orphaned alias `#Ref<0.3207.0.0>` (alias 3207 minted just before):
```
consume-any 3207 save_ptr=7 consumed=non-alias-msg   (owner matches OTHER msgs, holds 3207)
rcv-park    3207 ip=388                                (parked in a SELECTIVE gen:call receive)
resolve     3207 -> owner=<0.226.0>                    (the 3207 reply routes to the owner)
rcv-scan    3207 save_ptr=7 held=true                  (loop_rec PEEKS the 3207 reply...)
rcv-park    3207 ip=388                                (...and RE-PARKS: the receive did NOT match it)
consume-any 3207 save_ptr=8 consumed=non-alias-msg     (the ip-388 receive matches a DIFFERENT msg)
demon       3235 alias_in_table=false                  (a DIFFERENT ref's gen:call demonitors)
consume-any 3207 save_ptr=0 consumed=alias-reply=3207  (the 3207 reply finally consumed at HEAD == main loop)
... 651x rcv-parkT 3207 ip=1476                         (3207 stays HELD forever -- LEAKED)
```

### What this proves (real-daemon evidence, all four OTP deactivation paths falsified)

1. **The reply is routed correctly and converts with the alias ACTIVE, tail-consistent**
   (`slot == save_ptr`) -- re-confirming routing/convert are correct.
2. **The owner IS parked in a selective gen:call receive (`ip 388`) and PEEKS the reply**
   (`rcv-scan held=true`), then RE-PARKS without matching it. This REVISES HOP 11's "the
   owner is not parked / runs its main loop": the owner CYCLES between a selective gen:call
   receive (awaiting a DIFFERENT ref) and its main loop; the orphaned reply is peeked by the
   selective receive but rejected because that receive is not awaiting THAT ref.
3. **The rejection is NOT a ref-equality bug.** `compare_refs` (the bytecode `is_eq_exact`
   for refs, `dreamvm-term::term.rs`) compares node + ids and IGNORES `creation` -- strictly
   MORE lenient than `erly_symbols::Ref` Eq (which `held=true` uses). So `held=true` implies
   the bytecode WOULD match if the pattern's bound `Mref` were 3207. The receive re-parks, so
   its bound `Mref` is NOT 3207 -> the current receive is not gen:call-3207's. Alias 3207 is
   STALE. (Latent aside: `compare_refs` ignoring `creation` is a cross-node ref-equality
   footgun -- harmless single-node where `creation == 0`, worth a dist-mode follow-up.)
4. **Alias 3207 is LEAKED.** It is held in `alias_monitors_out` for the rest of the run
   (651 subsequent parks) and NEVER deactivated. Every OTP deactivation path is FALSIFIED
   for the orphaned ref with real data: no `demon` (success/timeout demonitor), no
   `rcv-timeout`, no `down` (DOWN signal), no `down-msg` (DOWN consumed as a message). The
   `{alias, demonitor}` alias its gen:call minted was abandoned without deactivation.

So HOP 11's alias-lifetime DIAGNOSIS holds and is now hardened: the orphan is a leaked
`{alias, demonitor}` alias whose reply, converting against the still-active registry entry,
surfaces in the gen_server main loop's catch-all -> the documented
`received unexpected message in handle_info` misroute.

### The precise OPEN question (unpinned -- so NO fix guess-landed)

WHY does a freshly-minted gen:call `{alias, demonitor}` alias become stale -- i.e., by what
interp control-flow does the owner leave the reply-await for that ref without any of the four
deactivations firing? The four candidate exits are all falsified, so the abandon path is a
FIFTH one not yet named. Two hard constraints on it, from the capture:
- **It is RARE and per-ref, not systematic.** The SAME owner (`<0.226.0>`) completes a normal
  alias do_call in the same run (`demon 1952 alias_in_table=true` -- matched + demonitored
  while active) yet LEAKS two other aliases (`3207` + one more). So `do_call` works; the leak
  is a timing/migration-gated race on specific refs, matching the ~1/run, steal-on-only
  reproduction.
- **The abandon lands the owner at a COHERENT but WRONG receive** (`ip 388`, which then
  matches other messages and completes other gen:calls) -- not garbage. So the parked
  do_call-3207 caller appears to RESUME into a different receive frame than the one awaiting
  3207, abandoning that await while the alias stays registered.
Two leads to separate next: (a) a MIGRATION-RESUME corruption -- a do_call caller parked in
its reply-await is stolen and resumes at the wrong `resume_ip` / receive frame (the
scheduler/migration seam HOPs 5-8 declared robust, but never with a parked-do_call-caller
resume-IP instrument); (b) gen.erl's ASYNCHRONOUS request API (`send_request` +
`check_response`, `gen.erl:300-490`), which mints the same `{alias, demonitor}` alias but
DECOUPLES the await from the mint. HOP 13 = a gen.erl-frame + parked-caller resume-IP
instrument (which API minted the leaked ref, and where its await resumed after any migration).
Only then is the OTP-faithful deactivation hook determined -- an alias-model / resume-frame
change on the hot path, NOT guess-landed (the v0.6 non-serving path must not regress; HOP 3
escalated this class).

### Validation + posture

- Instrument built into the release binary; `serving_saturation_steal_on` gate run 5x with
  `DREAM_SERVING_STEAL=on` + `DREAM_ALIAS_TRACE`: FAILS all 5 (misroute reproduced, ~4400
  cross-scheduler migrations/run), the true orphan (large convert->consume gap) captured
  every run with the full leaked-alias timeline above.
- `cargo test -p dreamvm-interp -p dreamvm-process -p dreamvm-resources`: **0 FAILED**
  (~490 passed) incl. every prior HOP guard; `cargo clippy` clean on the touched runtime
  crates; the instrument is env-gated (one relaxed load when off), same discipline as HOP 11.
- `serving_steal_enabled()` stays default-OFF; the `#[ignore]`d gate stays ignored. **No fix
  landed and the flip is NOT flipped** -- the exact abandon path is unpinned, and landing an
  alias-deactivation hook without it would be a guess (the discipline eleven hops earned).
  HOP 13 = the gen.erl-frame / send_request-vs-do_call instrument to name the fifth exit.

## HOP 13 (2026-07-05): the migration MOVE preserves a REAL parked selective-receive caller's resume frame BIT-IDENTICALLY -- hypothesis (a) FALSIFIED with a deterministic artifact, the lead sharpens to gen.erl's async API. Flip stays BLOCKED

HOP 12 named two leads for the FIFTH abandon path: (a) a MIGRATION-RESUME corruption --
a `do_call` caller parked in its reply-await is stolen and resumes at the wrong
`resume_ip` / receive frame (the seam HOP 8's synthetic receiver never exercised with a
REAL parked selective-receive caller); (b) gen.erl's async `send_request`/`check_response`.
This hop built the deterministic artifact for (a) -- the untested seam -- and it comes back
GREEN: the migration MOVE is faithful. So (a) is closed and the lead sharpens to (b).

### The artifact (`crates/dreamvm-sched/tests/serving_resume_frame_snapshot.rs`)

A REAL interp caller parked in a genuine SELECTIVE receive, `await(Ref) -> receive Ref -> Ref
end`, built from real `Allocate` / `LoopRec` / `IsEqExact(X0, Y0)` / `LoopRecEnd` / `Wait`
opcodes so the match GATES on `Ref =:= Y(0)` -- the reference-in-a-Y-register discriminator
HOP 8's match-ANY `receive Msg -> ok` lacked. It is driven through real `Scheduler`s (steal
ON, `build_with_home_of`) and migrated by the REAL machinery (`MigrateRequest` ->
`grant_migration` -> `pack_for_migration` + `pack_task` -> route `Migrate` ->
`install_migration`). Two oracles bracket the migration:

1. **Raw frame snapshot** (new `#[doc(hidden)] Scheduler::debug_resume_frame` +
   `ResumeFrameSnapshot`): the continuation IP, the Y-frame shape (`y_top` / `y_len`), the
   X-file length, the call-stack `(return_ip, caller_y_top)` shape, and the `Y(0)` reference
   are snapshotted on the victim just before the steal and on the thief just after the install,
   and asserted byte-identical.
2. **Behavioural resume** (the orphan symptom itself): the reply for THAT ref is delivered
   post-migration and the thief driven to quiescence -- a faithful resume matches the awaited
   `Mref` and EXITS with it; a corrupted frame would await a different ref and strand the reply.

### The result: BIT-IDENTICAL across the move, resumes + matches (both oracles GREEN)

```
before (victim): ip=3 y_top=1 y_len=1 x_len=16 call_frames=[] Y0=Ref[3207]
after  (thief) : ip=3 y_top=1 y_len=1 x_len=16 call_frames=[] Y0=Ref[3207]   (== before)
resume         : delivered Ref[3207] -> receive matches -> process EXITS with Ref[3207]
```

The teeth control (`migrated_awaiter_does_not_match_a_different_ref_proving_the_gate`)
migrates a second awaiter, delivers a DIFFERENT ref, and asserts it does NOT match (the
awaiter stays parked with the reply stranded -- the exact orphan shape) and STILL holds the
original awaited ref in `Y(0)`; then the correct ref is delivered and matches. So the GREEN
headline is not vacuous: the receive genuinely gates on the `Y(0)` reference across the move.

### Why this is faithful by construction (the structural reason the artifact confirms)

The interp execution state -- `ip`, `x_regs`, `y_stack`, `y_top`, `call_stack`,
`catch_stack` -- lives ON the `Task` (`dreamvm-sched::task::Task::interp: ProcessImpl`),
NOT on the layer-6 `Process` (which holds mailbox / links / monitors / `save_ptr`). Every
interp field is an OWNED value: `ip`/`y_top` are `usize`, `y_stack`/`x_regs` are `Vec<Term>`,
and `ReturnFrame` carries only a `return_ip` offset + an `Option<Arc<DreamModule>>` (shared
immutable code) + a `caller_y_top` -- no raw pointers, no scheduler-local index. `resume_ip`
is persisted into `task.interp.ip` at park (`run_loop/mod.rs`, the `WaitingForMessage` /
`WaitingForTimeout` arms). The victim's `pack_and_route_migration` packs the `Process`
(`pack_for_migration`) AND the `Task` (`pack_task`) together under ONE `&mut`, with no interp
run between, and the thief's `install_migration` seats both under its `&mut`. A verbatim
`HashMap` remove -> move -> insert of an owned `Task` cannot corrupt the moved value -- so
the resume frame is preserved by construction, and the artifact is the executable proof.

### What this closes, and where the lead goes

Combined with HOP 8 (320k real-thread migrations with fault injection, the concurrent
migrate/reply/wake timing ROBUST), hypothesis (a) is now closed from BOTH angles: the MOVE
is faithful (HOP 13, deterministic) AND its concurrent timing is robust (HOP 8). The HOP 12
capture -- the owner HOLDS the leaked alias `3207` while RUNNING its main loop (`ip 388`,
matching OTHER messages) and only collects the reply much later at `save_ptr=0` -- fits
hypothesis (b) far better than a migrated-and-corrupted parked `do_call` caller: it is the
signature of gen.erl's ASYNCHRONOUS request API (`send_request` mints the `{alias,
demonitor}` alias but DECOUPLES the await from the mint; `check_response`/`receive_response`
collect later), where a reply that arrives before the collect sits in the mailbox. HOP 14 =
the gen.erl-frame instrument that names which API (`do_call` vs `send_request`) minted the
leaked ref in the daemon capture -- the fifth exit, now the only live lead.

### Validation + posture

- `serving_resume_frame_snapshot.rs`: **2/2 GREEN** (headline + teeth), deterministic,
  ~0.01s. Snapshot before == after (values above); resume matches + exits.
- `cargo test -p dreamvm-interp -p dreamvm-process -p dreamvm-sched`: **0 FAILED** (136
  `test result: ok` summaries, every prior HOP guard included). `cargo clippy -p
  dreamvm-sched --all-targets`: clean (`-D warnings`). `cargo xtask check-layers`: ok.
- The only production-code change is a `#[doc(hidden)]` read-only `Scheduler::debug_resume_frame`
  accessor (reuses the existing `pub Pool::get_task`; the `render_process_snapshot` neighbour)
  + the `ResumeFrameSnapshot` value type -- zero hot-path cost (never called on the serving
  path), additive, so the +S4 gate is behaviour-identical to HOP 12 (still reproduces the
  orphan; not re-run because the change cannot affect it).
- `serving_steal_enabled()` stays default-OFF; the `#[ignore]`d gate stays ignored. **No fix
  landed and the flip is NOT flipped** -- a GREEN falsification of the leading lead does not
  authorize a flip. HOP 14 = the gen.erl `do_call`-vs-`send_request` mint instrument.

## HOP 14 (2026-07-05): the mint API is CONFIRMED = `gen:do_call/4` (SYNC gen_server:call), NOT `send_request` -- hypothesis (b) FALSIFIED from real-daemon data. The true orphan is a leaked do_call CLAUSE-B alias abandoned before its demonitor. Flip stays BLOCKED (abandon opcode unpinned)

HOP 13 sharpened the lead to gen.erl's ASYNC `send_request`/`check_response` (b), on the
strength of the HOP 12 fingerprint (owner holds the ref while running its main loop). This hop
built the mint-site instrument HOP 13 called for, ran the real +S4 serving gate three times,
and the data **FALSIFIES (b)**: the leaked ref is minted by SYNCHRONOUS `gen:do_call/4`, and
there is no `send_request` anywhere in the capture. The lead is redirected with hard data --
the exact discipline "instrument, do not guess" exists to produce.

### The instrument (`alias_trace::record_mint` + MFA/shape on the HOP 12 hooks)

Three additions to the env-gated `dreamvm_resources::alias_trace` (zero-cost off, one relaxed
load; same discipline as HOP 11-13):
- **`# mint <ref> mint_site=<M:F/A>`** (interp `op_call_ext` ProcessBif return arm): when
  `erlang:monitor/3` returns a ref that registered as a demonitor-class alias
  (`alias_monitors_out`), name the gen.erl CALLER via `cur_module.function_at_ip(process.ip)`
  -- `gen:do_call/4` (sync) vs `gen:do_send_request/3` (async). This is THE datum that names
  the fifth abandon path's origin.
- **`at=<M:F/A>`** appended to every `rcv-park`/`rcv-parkT`/`consume-any` line
  (`alias_trace_mfa_at`) -- names ip 388/450/1476 (the two `do_call/4` receive clauses vs
  `gen_server:loop/5`).
- **`consumed=non-alias-msg[<shape>]`** (`alias_trace_term_shape`) -- a one-token shape of
  what a leaking receive matched out (a clause-A `{Mref,Reply}` = `tuple/2 e0=ref`, an `atom`,
  ...).

### The captured mint histogram (decisive)

```
1210 mint_site=gen:do_call/4          <- EVERY alias mint
   0 mint_site=gen:do_send_request/3  <- NONE
```
`send_request` is not on the serving path at all (the PingChannel is trivial; the alias traffic
is Phoenix/OTP-internal `gen_server:call`). Hypothesis (b) is FALSIFIED.

### The true orphan is SINGULAR (the `~1/36k`), and it is a leaked CLAUSE-B alias

Across a run: **406 alias replies consumed at `gen:do_call/4`** (healthy -- matched at do_call's
own receive, immediately followed by `demon ... mon_active=true alias_in_table=true`), and
**exactly 1 consumed at `gen_server:loop/5`** (`handle_info`) with **0 demons for its ref** --
the leaked orphan. The other ~20 blocks the 3ms threshold flags are slow-INGEST noise (matched
+ demonitored healthily at do_call, just not scheduled for a few ms), NOT orphans. Representative
true orphan (`<Owner>` = `<0.227.0>`, ref `#Ref<0.4494.0.0>`):
```
mint       4494 mint_site=gen:do_call/4                              (CLAUSE B: [{alias,demonitor}])
consume-any 4494 sp=6 consumed=non-alias-msg[atom]  at=gen:do_call/4  (5us later -- a BARE ATOM, matches no do_call clause)
rcv-park    4494 ip=388                              at=gen:do_call/4  (parked in CLAUSE A, {Mref,Reply} plain-monitor receive)
resolve     4494 -> <0.227.0>                                         (the reply routes correctly to its owner)
rcv-scan    4494 sp=6 held=true                                       (clause A PEEKS the [alias|4494] reply...)
rcv-park    4494 ip=388                              at=gen:do_call/4  (...and RE-PARKS: clause A awaits a bare ref, not [alias|4494])
consume-any 4494 sp=7 consumed=non-alias-msg[tuple/2 e0=ref] at=gen:do_call/4  (clause A matches its OWN {Mref,Reply})
consume-any 4494 sp=0 consumed=alias-reply=4494    at=gen_server:loop/5  (the 4494 reply ORPHANS to handle_info)
... 4494 stays HELD in alias_monitors_out for the rest of the run (LEAKED, never demonitored)
```

### What this proves (and where it leaves the root cause)

1. **Mint = SYNC `gen:do_call/4`.** Not async. The task's premise (an async-collect
   deactivation gap) does not apply -- there is no `send_request`, and DREAM's
   `demonitor(_,[flush])` deactivates correctly on all 406 healthy collects.
2. **The orphan is a do_call CLAUSE-B alias abandoned BEFORE its demonitor.** `do_call/4`
   clause B (finite timeout, the `gen_server:call` default) mints `[{alias,demonitor}]`, and on
   EVERY return-to-caller path (reply match OR `after Timeout`) it runs `demonitor(Mref,[flush])`.
   For the orphan, `demon` NEVER fires for the ref -- so the clause-B `do_call` that minted it
   never reached either exit. The owner then runs clause A (`ip 388`) and its main loop
   (`ip 1476`) holding the leaked alias; the reply converts (alias still active) and surfaces at
   `handle_info` -- the documented misroute.
3. **The abandon is steal-ON-only** (steal-off is 0 orphans), so it is NOT a plain app-level
   exception (which would abandon do_call steal-off too). It is a scheduling-gated abandon in the
   `do_call` mint->send->pre-park window -- a NARROW seam prior hops never exercised (HOP 13
   tested an ALREADY-PARKED caller's migration; this is the not-yet-parked window). Smoking gun:
   `do_call` `consume`-ing a bare `atom` 5us after mint, a shape no `do_call` receive clause can
   match -- a mis-match / mis-removal, not a clean control-flow exit.

### Validation + posture

- `serving_saturation_steal_on` gate run 3x with `DREAM_SERVING_STEAL=on` + `DREAM_ALIAS_TRACE`:
  FAILS all 3 (misroute reproduced, ~4200 cross-scheduler migrations/run), the mint histogram
  (1210 `do_call/4`, 0 `send_request`) + the singular leaked-alias timeline captured each run.
- `cargo test -p dreamvm-interp -p dreamvm-process -p dreamvm-sched`: **0 FAILED** (every prior
  HOP guard included). `cargo clippy -p dreamvm-interp -p dreamvm-resources`: clean
  (`-D warnings`). `cargo xtask check-layers`: ok. The instrument is env-gated (one relaxed load
  when off).
- `serving_steal_enabled()` stays default-OFF; the `#[ignore]`d gate stays ignored. **No fix
  landed and the flip is NOT flipped** -- the abandon OPCODE is unpinned, and landing an
  alias-deactivation change without it would be a guess (the async-collect fix the task described
  is inapplicable -- there is no async collect). The decisive deliverable is the mint-site
  confirmation (`do_call/4`, not `send_request`) + the singular-orphan characterization. HOP 15 =
  pin how a finite-timeout `do_call` to a LOCAL PID is abandoned without `demonitor` under
  steal-on (the mint->pre-park mis-match window; the bare-atom consume is the entry point).

## HOP 15 (2026-07-05): PINNED to a spurious `noproc` DOWN for a LIVE migrated target -- FIXED (directory-authoritative monitor route). Gate deterministically clean 5/5 -> serving steal-on FLIPPED, instruments feature-gated

HOP 14 pinned the orphan to a `gen:do_call/4` clause-B alias abandoned before its
`demonitor`, with the mint->pre-park "bare-atom consume" as the entry point but the
abandon OPCODE unpinned. This hop instrumented that exact window and pinned the
mechanism to the OPCODE + ROOT, fixed it to match OTP, and -- on a deterministically
clean gate -- flipped serving to steal-on.

### The instrument (added to the env-gated `alias_trace`, then feature-gated)

Three finer hooks, correlated by ref against the HOP 11-14 timeline:
- **`rcv-loop`** (interp `op_loop_rec`): for every alias-holder scan iteration, the
  scan floor (`save_ptr`), the physical slot peeked, the `dst` register, and the peeked
  shape -- the full save_ptr trajectory across the mint->pre-park window.
- **`MIS-REMOVE`** (interp `op_remove_message`): fires when the message `remove_message`
  is about to excise (at `first_message_index_from(save_ptr)`) is not shape-consistent
  with `X[0]` -- the desync detector.
- **`MIS-DETAIL`**: the removed message's ref + the `X[0]` value, the decisive datum.

### The captured mechanism (real +S4 daemon, singular orphan, reproduced every run)

Across a gate run exactly ONE `MIS-REMOVE` carries a non-empty `held` (a process holding
a fresh `do_call` alias). Representative (`<221.0>`, alias `4788`):
```
mint       4788 mint_site=gen:do_call/4
rcv-loop   4788 save_ptr=0..4 dst=X(0) peek=[other]            (scan past Phoenix maps)
rcv-loop   4788 save_ptr=4 dst=X(0) peek=[tuple/5 e0=atom:DOWN] (peek a DOWN at slot 4)
MIS-REMOVE by=<221.0> save_ptr=4 removing=[tuple/5 DOWN] mfa=gen:do_call/4 held=["4788"]
MIS-DETAIL removed_ref=#Ref<...4788...>  x0=Atom("noproc")      (DECISIVE)
... process RE-SCANS from save_ptr=0, still HOLDS 4788, later returns to gen_server:loop/5
... [alias|4788] reply arrives -> ORPHANS to handle_info (gen_server:loop/5)
```
`removed_ref == held Mref == 4788` and the target LATER replies (`[alias|4788]`), so the
target is ALIVE -- yet a `{'DOWN', 4788, process, _, noproc}` was generated and consumed by
the `do_call`. The alias is never deactivated; the real reply converts and orphans to
`handle_info`. This is the documented misroute.

### The ROOT (pinned to a line): a spurious `noproc` DOWN from the monitor cross-scheduler fall-through

`gen:do_call/4` clause B opens with `erlang:monitor(process, Target, [{alias,demonitor}])`.
The monitor BIF (`dreamvm-bif-erlang::process` `monitor_setup`) decides local-vs-sibling via
`home_is_local` + `try_route_cross_sched`, BOTH of which trust the PURE `home_of` (`id % N`)
resolver. A `Target` that has MIGRATED AWAY from its pure-home scheduler and is monitored FROM
that same scheduler resolves `home_is_local == true` (its `home_of` still names this scheduler),
so the sibling-routing branch is skipped; the fall-through `is_alive(Target)` (local-table only)
reports the live-but-migrated pid DEAD and fires an immediate `noproc` DOWN. Steal-on-only: the
migration is what makes `Target` non-resident while `home_of` still points here (steal-off = the
pid never leaves its home = 0 orphans, matching every prior observation). The `send` in the same
`do_call` routes cross-scheduler correctly (so the reply arrives), but the monitor noproc's --
an INCONSISTENT view of the same live target under migration.

### The FIX (OTP-faithful, localized): route the monitor by the AUTHORITATIVE directory, not the pure resolver

New `ProcessTable::route_delivery_via_directory` (`dreamvm-process::table`): route a delivery
signal to a target using the inbox DIRECTORY (published synchronously at spawn AND migration,
so authoritative post-migration) as the residency + liveness oracle, independent of `home_of`.
The monitor BIF gains a branch, BEFORE the `noproc` fall-through, that routes the
`CrossSchedSignal::Monitor` via the directory when the target is not physically resident here
but the directory has a live entry for it -- exactly `deliver_alias_msg_routed`'s existing
"directory absence is the liveness oracle" rule, applied to the monitor path. A genuinely dead
target (no directory entry) still noproc's; a live migrated target now routes cross-scheduler
and monitoring SUCCEEDS -- so the `do_call` waits for and matches its real reply, demonitors,
and nothing leaks. OTP monitors a live process without ever producing `noproc`; this restores
that. Byte-identical at N=1 (no directory) and for resident targets.

### Validation

- **`serving_saturation_steal_on` gate**, `+S4`, `DREAM_SERVING_STEAL=on`, quiet box, timeout-
  wrapped: **5/5 PASS deterministic, 0 misroutes, ~13-17k cross-scheduler migrations/run** (the
  seam is heavily exercised). Pre-fix it reproduced the orphan EVERY run (the singular
  `MIS-REMOVE`-with-`held` + the `gen_server:loop/5` alias-reply consume); post-fix both are ZERO.
  Re-run 5x on the SHIPPED binary (instruments compiled out, steal-on default) -- also 5/5, even
  under heavy concurrent box load.
- `cargo test -p dreamvm-interp -p dreamvm-process -p dreamvm-sched -p dreamvm-resources`: **0
  FAILED** (~1541 passed), every prior HOP guard included (`serving_resume_frame_snapshot`,
  `nested_receive_saveptr`, `ref_reply_match`, `loom_decoupled_inbox`). `dreamvm-bif-erlang`:
  **0 FAILED** (~2359 passed -- monitor / alias / demonitor / EEP-76). `clippy -D warnings` clean
  (feature OFF and ON); `cargo xtask check-layers` ok.

### Flip + instrument feature-gate

- `serving_steal_enabled()` (`daemon_cmd.rs`) now DEFAULTS ON; `DREAM_SERVING_STEAL=off` is the
  escape hatch. `serving_saturation_steal_on` is un-`#[ignore]`d and runs in the default
  acceptance sweep -- the permanent regression guard (it reproduced the exact orphan and is now
  green).
- The HOP 11-15 `alias_trace` instruments are behind a new `dreamvm-resources/alias-trace` Cargo
  feature (default OFF, like `fault-inject`): with it off, `alias_trace::enabled()` is a
  compile-time `false` served by an inline-no-op stub module, so every call site DCEs and the
  shipped binary carries ZERO instrument symbols (nm-verified: 0 `alias_trace` symbols, 0 hot-path
  calls). Turn it on with `--features dreamvm-resources/alias-trace` + `DREAM_ALIAS_TRACE=<sink>`.

## THIRD STRIKE (2026-07-03): three MORE trace-config statics stored raw boxes -- FIXED + PERMANENT rig added

The durable rule ("ANY Term stored in process-independent state must be
off-heap-detached") predicted more of the same class, and a sweep of
`erlang:system_flag/2`'s remaining term-storing arms found THREE additional
violators, identical shape to the `system_monitor`/`system_profile` pair:
`let prev = std::mem::replace(&mut *guard, value)` storing the caller's RAW
process-heap `Term` into a process-independent `static`, no `copy_into`.

- **Sites (`crates/dreamvm-bif-erlang/src/stdlib.rs`, `bif_system_flag_2`):**
  `cpu_topology` (`CPU_TOPOLOGY: OnceLock<Mutex<Term>>`, stores topology LISTS),
  `error_logger` (`ERROR_LOGGER`, the whitelisted `{file, Filename}` 2-tuple),
  `system_logger` (`SYSTEM_LOGGER`, accepts any term). All three are honest
  read-back stubs (DREAM has no CPU binding / kernel error_logger routing), but
  the store is real UB under the moving-collector default.
- **Fix:** `let value = value.copy_into(&mut dreamvm_term::Arena::off_heap());`
  immediately before each `mem::replace` -- the exact trace.rs
  `set_system_monitor` idiom. No-op-shaped under the Box-RAII flip.
- **ASan before/after (nightly `-Zsanitizer=address`, `--no-default-features
  --features unsafe-arena`, escript rig below):** pre-fix **SIGABRT,
  heap-use-after-free** at `dreamvm-term::term::raw_word` (`term.rs:482`) reached
  through the read-back compare (`bif_exact_eq_inner` -> `Term::view`), freed by
  the setter child's arena teardown; post-fix **3/3 rounds clean, 0 ASan, all 5
  sites survive with correct values**.
- **CRITICAL rig lesson (why the first repro drafts falsely passed):** a boxed
  value written as a source LITERAL is constant-folded into a MODULE LITERAL
  (baked into the shared `Arc<DreamModule>`, already off-heap + atomic under
  arc-A) and never dangles -- masking the bug. The stored term must be a genuine
  runtime CHILD-arena box: the rig forces it via
  `binary_to_term(term_to_binary(_))`, and frees the arena via CHILD-PROCESS
  EXIT (a bare `garbage_collect/0` only RESETS the bump arena and leaves the
  stale box readable, so it does NOT surface the dangle).

**PERMANENT arc-A ASan-matrix slice added:** `docs/perf/rigs/trace_config_uaf.escript`
drives all FIVE trace-config stores (cpu_topology / error_logger / system_logger /
system_monitor / system_profile) with runtime-fresh boxed values from a child that
exits, then reads each back and dereferences it. This is the monitor/profile-enabled
slice the residual above said to keep permanently -- now a committed, self-checking
rig (exit 0 + "all 5 sites survived" = clean; any ASan abort / non-zero exit = a live
static-store UAF). Recipe:
```
ASAN_OPTIONS=detect_leaks=0:abort_on_error=1 \
  DREAM_OTP_ROOT=<mise-otp> DREAM_BIN=<asan-dreamvm> \
  <asan-dreamvm> escript docs/perf/rigs/trace_config_uaf.escript
```
Build the ASan binary: `RUSTFLAGS="-Zsanitizer=address" cargo +nightly build
-p dreamvm-cli --bin dreamvm --no-default-features --features unsafe-arena
--target x86_64-unknown-linux-gnu` (lean: `unsafe-arena` is the flip that triggers
the UAF; JIT/embed dropped for build speed, OTP supplied via `DREAM_OTP_ROOT`).

**Enumerations have now been wrong THREE times.** The rule stands, and it is the
only thing to trust: any `Term` stored in a Rust `static` / global registry /
shared `Arc` and read back MUST be `copy_into(off_heap)` / `OffHeapTerm::detach`.
Ground truth is the ASan rig, run with a runtime-fresh (non-literal) box.
