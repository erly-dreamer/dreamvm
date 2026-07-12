# Known issues, quirks, and things that don't feel right yet

The live register for everything lane exit-sweeps and integration
reviews surface that is NOT yet fixed: bugs, parity quirks, API
papercuts, design warts we accepted with reservations, and latent
couplings. Each entry names its severity, where it came from, and what
addresses it. Fixed entries are DELETED (the git log is the history --
the backlog's no-tombstone rule applies here too).

This file is part of the integration loop: when a lane's exit sweep
reports a finding that is not fixed on the spot, it lands HERE, not
only in the lane's transcript. `open-questions.md` holds genuinely
undecided design questions; this file holds known-and-accepted-for-now
defects and warts.

## Bugs / parity divergences (fix; these are wrong, not just ugly)

- **An A5 deadline resolved inside a `proc_lib` gen_server raises `badarg`
  instead of `timeout`.** The same `config_fetch("black_hole", 300)` resolves
  `:timeout` correctly in a plain spawned process, and the sched-level unit
  test is green, so the timeout machinery is not broken in general. Not a
  race: 300ms and 3000ms both fail. The tell: before the demo wrapped it in a
  `try`, the crash's stacktrace carried `{proc_lib, wake_up, 3}` as its TOP
  frame -- impossible above `view_handle_event` -- so **the process resumed at
  the wrong IP**.
  WHERE TO LOOK (the lane's diagnosis, not yet confirmed by a fix): the wakeup
  drain (`dreamvm-sched/src/run_loop/drain.rs`) calls `resume_after_timeout(&pid)`
  on EVERY wakeup, overwriting `task.interp.ip` with the process's
  `receive_timed_out` resume IP; and the `AwaitTimeout` arm of `expire_timers`
  (`dreamvm-process/src/table.rs`) pushes the awaiting pid onto that same
  `pending_wakeups` path. A gen_server has a `receive ... after` loop; a freshly
  spawned process does not -- which is exactly the asymmetry the symptom shows.
  A regression test asserting the CORRECT behaviour is committed `#[ignore]`d
  (`crates/dreamvm-acceptance/tests/tokenboard_native_gen_call.rs`): un-ignore it
  to work the fix. [from: E5 element 4b]

- **A BIF-tier native await has no RESUME.** `AwaitMailbox` resolves into the
  CALLER's `X[0]`, so the awaiting native body never sees its own reply. It
  therefore cannot decode a typed `Reply`, cannot populate a cache, cannot strip
  the wire tag (`{ok, {Mref, Value}}` reaches BEAM verbatim), and **cannot
  demonitor** -- the BEAM caller must. Consequence: 09-acceptance's "config-CACHE"
  shape is NOT buildable at the BIF tier at all; it needs the `CanSuspend` (fiber)
  pole. The await seam as shipped is a *call-through*, not a *suspend-and-resume*,
  and the docs should say so. [from: E5 element 4b]

- **`validate_registered_imports` has NO caller**, so `dreamvm:native_info`'s
  `dangling_imports` is structurally `0` -- it reports health it never checks.
  Either wire it into daemon boot (an honest boot-time validation) or stop
  publishing the field. Publishing an unchecked `0` is the worst of both.
  [from: E5 element 6]


- **A fiber spawned during the daemon's synchronous `-eval`/`-s`/`-run`
  shim does not run until the serve loop takes over -- and never, if the
  shim halts the VM.** The residual of the boot-thread pin fix (ADR 0033's
  amendment). Fiber polls are DEFERRED across the daemon's boot phase,
  because the dist-less daemon moves the whole `Scheduler` onto a new OS
  thread after boot and a fiber pins to the thread of its FIRST poll. The
  synchronous erl-shim runs on the boot thread, inside that deferred
  window. So an `-eval` expression that spawns a fiber and then CALLS it
  blocks until the drive loop starts -- and `dreamvm -eval '...' -s init
  stop` halts before that ever happens.

  Not a regression in practice, and NOT on the supervised path:
  `dreamvm:spawn_native` does not await a fiber's init ack (it cannot --
  the factory runs on the scheduler that would have to poll the body), so
  an ordinary supervised fiber child starts fine and is merely idle for the
  few milliseconds until the drive loop claims its thread. Acceptance
  element 8 proves that end to end. Only the boot-thread-synchronous shim
  is affected, and BEFORE the fix that same shim path was worse: it ran the
  fiber on the boot thread and then aborted (or silently mis-resumed) the
  moment the drive loop touched it.

  Closing it means running boot ON the scheduler's final OS thread, which
  is a daemon threading-model change (the `std::thread` split exists
  because driving the scheduler from the `block_on` thread starves mio --
  see `drive_scheduler_until_signal`'s header), not a fiber change.
  [from: lane-fiberpin; owner: the daemon / R6]

- **THE REACHABILITY GAP: the two mechanisms LANDED; the last mile is
  E1's.** The `wants_env` BIF pole and the daemon native-spawn seam are in
  (`dreamvm:spawn_native/2,3`, `dreamvm:native_types/0`, the
  `NativeChildType` inventory registry, `install_native_spawner` at daemon
  boot). The `Env` facade has production callers. What REMAINS of the gap:
  - **No native child type is compiled into the SHIPPED binary.** The
    registry is inventory-collected, and the stock `dreamvm` binary links no
    native crate, so `dreamvm:native_types/0` answers `[]` there and
    `spawn_native` raises `unknown_native_type`. Getting a type INTO the
    binary is `dreamvm build` (E1 assembly). Until an E1-built binary exists,
    acceptance element 2 is proved one layer down: `dreamvm-host-runtime`'s
    `native_spawn_seam` test runs the whole chain (link-time registration ->
    erased hook -> C1 seam -> registered + linked pid -> answered `$gen_call`)
    against a real `Scheduler`, and `dreamvm-interp`'s
    `wants_env_bif_dispatches_through_the_production_path_and_sends` proves
    the BIF-side half. The BEAM-bytecode-in-a-real-daemon rung is the one
    untested link.
  - **No `DreamVM.Native` child-spec shim (05-lifecycle specifies one
    verbatim).** DELIBERATE, not an oversight: the workspace ships NO
    Elixir-facing surface at all -- every `.ex` in the tree is a test fixture
    or the `acceptance/phoenix_app` demo. There is no shipped Elixir library,
    hex package, or `lib/` for the module to live in, and inventing one is a
    packaging decision above a lane's pay grade. It is ALSO not blocking:
    `spawn_native` is start_link-shaped, so a supervision-tree entry works
    today with a plain MFA child spec --
    `%{id: :planner, start: {:dreamvm, :spawn_native, [:planner, [], :planner]}}`.
    The shim is sugar over that. DECIDE: does DREAM ship an Elixir package?
    If yes, that package is the shim's home and 05-lifecycle stands; if no,
    05-lifecycle's verbatim spec should be rewritten around the MFA child spec.

- **The `wants_env` body holds `&mut dyn EnvOps`, not the concrete
  `&mut Env<'_, '_, P, NoSuspend>` the design sketches.** FORCED by the layer
  DAG, not a shortcut: `Env`'s `Proc` is the interpreter's `ProcessImpl<P>` and
  its `Ctx` is `ProcessBifCtx` -- layer-7 types a BIF crate (layer 6) cannot
  name -- and `inventory` collects only CONCRETE values, so a generic body is
  not a registrable function pointer. An object-safe erasure that layer 5 owns
  is the only shape satisfying both. Consequences, all acceptable but worth
  naming: (a) `EnvOps` duplicates `Env`'s verb signatures as forwarding
  one-liners, so a new `Env` verb must be added in two places (a compile error
  if you forget, not a silent gap); (b) the messaging vocabulary
  (`gen_call_send`, `ReplyTo::reply`, `Dest::resolve`) is still generic over
  the CONCRETE `Env<P, S>`, so a `dyn EnvOps` BIF body cannot call it -- see
  the next entry; (c) B3's no-suspend law is enforced structurally (the trait
  carries no suspend verb) rather than by the `IsSuspendable` diagnostic, which
  is stronger but means the rendered-diagnostic tribunal case only guards the
  concrete-`Env` contexts. If the C/D-tier work ever wants ONE spelling across
  BIF and fiber bodies, the fix is to make the vocabulary generic over
  `E: EnvOps + ?Sized`.

- **The C2 messaging vocabulary STILL has no production caller.**
  `gen_call_send` / `ReplyTo::reply` are generic over `Env<'_, '_, P, S>`, and
  the only production `Env`-holder is now a `#[bif]`, which holds the erased
  `dyn EnvOps` (above) and is `NoSuspend` anyway -- it cannot await a reply. So
  the vocabulary's real home is the IN-SCHEDULER SPECIALIST (a `CanSuspend`
  context), which is not built yet. This is the design's own answer
  (03-env-and-suspend: the CanSuspend contexts are the fiber tier and the
  in-scheduler native-receive context), so it is not a regression -- but the
  reachability lane did NOT give C2 its first caller, and any note claiming
  otherwise is wrong. [from: lane-reach]

- **`dreamvm:blocking_pool_info/0`'s `in_flight` does not measure the
  blocking pool.** It is `pending_trap_count()` -- EVERY process on
  ANY pending trap, socket reads included (a Phoenix daemon idles at
  5). E3's "REAL in_flight counts" is true that the number is
  unsentineled but over-claims WHAT is counted. Fix: filter the scan
  to dirty/offload traps, or rename the key to say what it is.
  [from: E5 Stage 1]

- **Tier-0 interception has no registration API.** `NIF_INTERCEPTIONS`
  is a hardcoded static in `dreamvm-code-server`; adding a package
  means editing first-party VM source. 07-assembly's "declared by the
  native crate" over-states the shipped mechanism. [from: E5 Stage 1]

- **A native gen_server cannot offload.** `#[bif(schedule="dirty_*")]`
  + `wants_process` is a compile error, and `RustProcess::handle_message`
  has no offload verb. So 09-acceptance's "the pool manager offloads"
  was never buildable as written; a dirty `#[bif]` called from BEAM is
  the honest shape. [from: E5 Stage 1]

- **seq_trace receive-side token application is missing for Rust-tier
  processes.** The SEND event + token stamping landed (C6); the token
  is delivered into the inbox entry but `try_receive` drops it, and the
  native RECEIVE event needs machinery above the rust-process layer. A
  traced request's chain breaks at a native RECEIVER. [severity:
  observability gap; owner: named C6 residual, likely rides E3]

- **`erlang:trace/3` `receive` event is missing for native pids.** The
  SEND side is verified target-agnostic and CLAIMED (E3:
  `send_trace_fires_when_the_target_is_a_native_process` in
  `dreamvm-sched/tests/trace_hooks.rs` -- the hook fires on the sender's
  `send` opcode before the shared `deliver_send`). The RECEIVE side is
  interp-only: `emit_recv_event` fires from the interpreter's
  `op_remove_message` (`dreamvm-interp/src/lib.rs`), which native
  receivers never run. A native process's message CONSUMPTION therefore
  produces no `{trace, Pid, receive, Msg}`. The recv seams are the native
  drive/recv sites (`RustProcessHost::drive_counted` in
  `dreamvm-rust-process/src/host.rs`; the tier recv points in
  `process_tier.rs` at `classify`); the honest fix routes an
  `emit_recv_event` from the SCHEDULER-THREAD drive path (the async/thread
  tiers recv off-thread, so a correct hook must marshal the event back to
  a table-holding context, not emit cross-thread). The `:sys.trace`-style
  "log every Delivery in/out" hook shares this seam (the single choke
  point is `Delivery::classify` in `dreamvm-messaging/src/delivery.rs`).
  [severity: observability gap; owner: E3 residual, pairs with the
  seq_trace receive-side entry above]

- **C1 non-trap teardown loses the exact exit reason at the
  RustProcess boundary.** A non-trapping native process killed by an
  exit signal observes only channel-close; the reason is applied
  VM-side but the task body cannot see it (gen_server_host.rs notes
  the reason-sentinel follow-up). Accepted for D1/D2 (the trapping
  path carries the reason via Delivery::Exit); still a wart for
  cleanup-that-wants-the-reason. [severity: API gap; owner: bounded
  follow-up, revisit when a real consumer needs the reason]

## API papercuts (address opportunistically; each is small)

- **`#[beam_module]` cannot parse a doc comment on its `mod` item** ("expected
  `mod`"), so an imported module's prose has to live outside the macro. [from:
  E5 element 6]

- **`LiveVm` has no `code_server` process**, so `code:load_binary/3` `badarg`s
  there. `erlang:load_module/2` is self-contained and works, which is what
  `Node::compile_and_load` uses. Fine as-is, but it will surprise someone.
  [from: the test-ergonomics lane]


- **`Request` lives in `dreamvm-messaging` while `Encode`/`Decode`
  live in `dreamvm-nif`.** Authors working against raw crates (not the
  SDK prelude) reflexively import `Request` from the wrong crate. The
  layering is correct; the ergonomics sting. Candidates: re-export
  `Request` from `dreamvm-nif`? No -- wrong direction (nif is below
  messaging). The SDK prelude is the sanctioned cure; a
  compiler-error-quality note in 11-coming-from-rust is the cheap
  improvement. [from: C2b exit sweep]

- **`CastReply`/`InfoReply` are reachable via two re-export paths**
  (`dreamvm_host_runtime::typed_gen_server` re-exports the
  erly-genserver-core types). Same item, two spellings; pre-1.0
  polish (v0.9 crate-splitting pass). [from: C2b exit sweep]

- **The typed gen_server layer leans on the doc-hidden
  `encode_to_term` seam** (as dreamvm-messaging's reply.rs already
  did). Consistent precedent, but the typed layer's correctness now
  depends on an internal seam staying stable -- if that seam ever
  tightens, both consumers move together. [from: C2b exit sweep;
  watch-point, no action until the seam changes]

- **`Node` has no host_op door.** Its only scheduler-mutating channel
  is the child-spawn seam, so the D1 init-timeout kill rides a
  throwaway kill-factory. Decide door-vs-factories deliberately when
  the NEXT Node lifecycle verb lands (exit/2, demonitor, ...) --
  recorded as a D2 STATUS watch-point; repeated here because it is
  easy to accrete past. [from: D1 exit sweep]

## Missing mechanisms (not defects -- seams we have not built yet)

- **A Home-1 (`TypedGenServer`) callback cannot obtain a `Node`.** The callbacks
  are static `(state, request)` and `init(args: EtfTerm)` is handed no `Node`, so
  a service-tier native process cannot call BEAM back out. This BLOCKS acceptance
  element 4a. The physics 4a wants is right (a channel-alias reply bypasses the
  blocked drive loop; a mailbox reply would deadlock it) -- there is simply no
  seam to reach it. THE WAY IN, already demonstrated by the fiber arm:
  `spawn_native_fiber` builds a `Node` from `sched` inside the factory. So add
  `TypedGenServer::init_with_node(node, args)` (defaulting to `init(args)`) and
  split `spawn_gen_server` so a pre-built state can be handed to the drive loop;
  the callback then blocks via `tokio::task::block_in_place(|| node.call_blocking(..))`.
  That last step -- BLOCKING INSIDE THE C1 DRIVE TASK -- is a real design
  decision and wants an explicit adjudication, not a drive-by commit.
  [from: E5 element 4a]

- **The `:elixir` application never boots, so `defmodule` / `Code.compile_string`
  cannot work.** Elixir's EVALUATOR runs fine on DREAM (`Enum`, bindings,
  interpolation, pids, and a `GenServer.call` straight into a native Rust
  server, all measured green). But `defmodule` reads an `elixir_config` ETS table
  that the **`:elixir` application** creates, and starting an application needs an
  application controller that no profile boots
  (`application:ensure_all_started(elixir)` -> `noproc` in
  `gen_server:call(application_controller, ..)`).
  This is a BOOT-PROFILE gap, NOT a DREAM capability gap -- DREAM demonstrably
  runs Elixir's compiler machinery. It deserves its own lane: "an embedded DREAM
  that cannot start OTP applications" is a surprise, and NO SURPRISES is the bar.
  The Erlang path (`compile:forms` + `erlang:load_module`, i.e.
  `Node::compile_and_load`) has no such dependency and is proven end to end.
  [from: the test-ergonomics lane]

- **`Timeout::Hibernate` is missing from `erly-genserver-core`.** A
  callback-returned `hibernate` action (`{noreply, State, hibernate}`) rides the
  receive-timeout slot, whose Rust home is erly's shared enum. One additive
  variant. **erly's call, not DREAM's** -- needs an erly worktree (never edit
  erly in place under running dreamvm agents). [from: Phase F]

- **The `{memory_exceeded, Bytes}` budget kill needs a tagging allocator, and
  only that.** A budget must catch the allocation the author did NOT intend,
  which is precisely what a self-report cannot know about. This is a
  global-allocator change; it interacts with ADR 0028's jemalloc default and
  taxes every allocation in the binary. It needs its OWN ADR and a perf lane.
  Named as a DEPENDENCY, not a deferral. [from: Phase F]

- **UNREPRESENTABLE: hibernation for the fiber tier.** A fiber's state IS its
  live coroutine stack; there is no `hibernate(self)` because there is no `self`.
  The only sound way to discard that stack is to unwind it -- which is
  cancellation, not hibernation. `sync_mobile` does not hibernate a fiber; it
  FORBIDS the fiber from holding un-yieldable state. Recorded as a pin, not a
  gap: this one is not going to be built, and that is the correct answer.
  [from: Phase F]

## Accepted-with-reservations design points (revisit triggers named)

- **`Delivery::borrow` is fallible** (`Result<_, ConvError>`) because
  the kernel-event variants have no borrowable body. The prototyped
  cure (per-variant `Msg<T>` wrappers) taxed the marquee
  classify-and-destructure pattern and was REJECTED; if the wart
  itches in practice, the narrow fix is scoping `borrow` to the
  raw-bearing arms (03 records the adjudication). [revisit: author
  feedback post-first-external-consumer]

- **A foreign `$gen_call` (undecodable inner Msg) classifies as
  `Foreign` with the WHOLE term -- the ReplyTo is not extracted, so
  the caller times out.** BEAM-faithful (an unhandled call times out
  there too) and deliberate; but a server that WANTS to reply
  `{error, unknown}` to garbage cannot, because the capability was
  never split out. [revisit: if a real service needs
  answer-the-unanswerable, add a classify variant carrying (ReplyTo,
  Foreign) -- additive]

- **ETS facade `select_where` is honest O(n) decode-then-filter.**
  Typed match-spec pushdown needs a Rust-predicate -> match-spec-AST
  builder that does not exist. The honesty is documented at the API;
  the wart is the performance cliff versus native ets:select.
  [revisit: E3-era or first perf complaint; C6 STATUS names it]

- **The typed gen_server pays a DREAM->ETF->DREAM conversion round
  trip** (the price of staying additive over the C1 erly-term
  boundary). One codec decode, not a double-decode; eliminating it
  forks the drive loop. [revisit: v0.8-parallel perf pass; 04 records
  it]

- **`dreamvm:build_info/0` hash fields are binaries, natives list is
  maps** -- chosen for atom-table hygiene (64-char hex must not intern).
  Fine, but it means pattern-matching on the BEAM side uses binaries
  where an Elixir dev might expect atoms/strings; the 12-coming-from-
  erlang guide should show the match shape. [from: E1 review; doc task]

## Latent couplings (tripwires, not defects)

- **Process-global statics assume nextest (process-per-test).** Three
  known members: the C4 dangling-imports table + STRICT flag, and
  E1's build-info OnceLock (both lanes flagged it independently; the
  tests carry in-place comments). Plain `cargo test` or a doctest
  that stamps shared state would flip assertions. The repo standard
  is nextest (CLAUDE.md names it); this entry exists so the day
  someone adds a doctest-with-state, the failure is recognizable.

- **`finite_init_timeout` (D2) is a named first suspect if CI ever
  flakes under heavy oversubscription** -- but the audit (2026-07-12)
  found it already convergence-shaped: it asserts a spawn returns
  `InitTimeout` when the body never acks, which load can only delay,
  never invert. Its sibling `thread_pool_saturates` DID carry a
  timing race (a fixed 250ms permit-hold before the PoolSaturated
  assertion) and was hardened to an explicit release channel. The
  env-fragile subprocess-differential cap class is the related,
  distinct phenomenon (see the class summary below + .config/nextest.toml).

- **mnesia driver scripts crash on a mnesia-internal abort instead of
  tagging it as a row.** Under extreme load a mnesia op can abort
  (an internal timeout); the strict `{atomic,_}` match in the driver
  then crashes, truncating the transcript. The class audit landed the
  DIAGNOSIS half -- `support::assert_result_lines_match` now reports a
  shorter DREAM side as "DREAM run truncated (N of M rows)" + stderr
  rather than a bare list diff (applied to `mnesia_deep` +
  `mnesia_disc_persistence`). Still open: the driver scripts could tag
  aborts AS rows so a load-induced abort compares equal instead of
  vanishing. Meta-lesson (unchanged): integration sweeps racing
  multiple LANE sweeps on one box is the contention source; serialize
  when a red looks load-shaped. [from: 2026-07-12 integration sweeps]

- **Env-fragile subprocess-differential cap class -- audit complete
  (2026-07-12).** The systematic audit right-sized every internal
  differential wall cap toward ~10x-isolation and added scoped nextest
  overrides wherever `isolation x 10` (or an existing internal cap)
  exceeds the 180s harness default, so the internal caps stay the real
  watchdog and the harness only backstops a true hang. Members closed:
  `code_reload`, `time_calendar`, `plug_crypto_pubsub`,
  `protocol_consolidation`, `mnesia_deep` (pre-existing overrides);
  `elixir_concurrency` + `elixir_metaprogramming` (internal DREAM caps
  120s->300s after measuring 32s/28s isolated vs ~103s/~95s contended,
  + overrides); `self_exit_signal` (fixed-offset `alive?` sample ->
  bounded wait-for-survival); `peer_start_standard_io` (round-trip
  `.timeout` 60s->120s); `rebar3_compile_and_eunit` (NEW: TIMED OUT at
  the 180s hard cap -- 6.8s isolated but ~26x-inflated by nested DREAM
  subprocess boots; override added); `mix_project` otp_zoo + eex
  (latent: internal caps at/above the 180s default; overrides added).
  Discipline held: NO retries (failure = bug); the fixes make the
  tests honest under load, not retried-until-green. The class detail
  now lives in .config/nextest.toml's per-override comments.

- **`std::sync::mpsc::Sender` IS `Sync` (probe-verified on the pinned
  toolchain)** -- the D2 thread bridge's `Mutex<Sender>` is dead
  weight. The mechanical simplification (drop the Mutex in
  `process_tier.rs`) is deferred until the in-flight E7 host-runtime
  lane lands to avoid churn under it. [from: D1 exit sweep; verdict
  2026-07-12]

- **Fiber park is busy-poll (first cut).** The D3 poll wrap keeps a
  parked fiber's trap PUBLISHED and re-checks readiness each slot.
  Correct (resume_completed_traps runs every run_one) and
  spike-faithful, but a fully-idle node with one sleeping fiber never
  idle-parks. Follow-up: event-driven wake -- re-publish the fiber
  trap on message-arrival / timer-fire; blocked on the shipped wake
  sites (drain_table_signal_wakeups, expire_timers) waking to the RUN
  QUEUE, not the trap-poll set, so it needs a trap-re-publish hook
  for is_fiber processes at the wakeup choke point. [from: D3 inc-3
  lane; owner: a D3 follow-up increment before the tier drops its
  experimental banner]

- **Fiber effect surface is PARTIAL (`self_pid`/`send`/`call`/
  `multi_call`/`pg_monitor` landed; `eval`/`monitor`/timers/`reply`
  still deferred).** `03` specifies `Fiber` deriving to an owned
  `Env<CanSuspend>`; the landed resume machinery gives the coroutine
  body NO process access, so an owned `Env` is inexpressible on the seam
  and the effect verbs take the same per-verb-shim shape the receive
  verbs do -- each records an effect `Desire` and yields, and the poll
  wrap resolves it with the process's real VM access (D3 inc 6). LANDED:
  `self_pid` (cached), `send` (the full `Dest` pid/name cut), the marquee
  `call` (the gen_call wire-out -- mint ref, monitor, `{'$gen_call',
  {self, Mref}, Req}` send, A5 reply await, post-reply demonitor -- all
  hand-rolled scheduler-side, exactly as `gen_call_send` would against an
  `Env`), `multi_call` (a scheduler-side scatter/gather; no standalone
  `call_nb` -- the poller wires out one gen_call per server and
  accumulates the whole ref set across polls under one shared deadline),
  and `pg_monitor` (arm the PG kernel mask + `call` the registered
  data_publisher scope with OTP-29's real `{subscribe, {group, Group}}`
  protocol -- NOT the pre-OTP-25 `{monitor, Group}` the design prose
  assumed -- decoding the `{Ref, [Pids]}` snapshot; deltas classify as
  `PgJoin`/`PgLeave`). As part of `pg_monitor`, the fiber RECEIVE verbs
  are now mask-aware (`classify_with_kernel` with a fiber-local
  `KernelMask` mirror, armed by the fiber's own verbs) -- previously they
  used plain `classify`, so NO kernel event (Signal/NodeUp/PgJoin) could
  ever classify for a fiber. STILL DEFERRED: `eval` (needs the C3
  `HostOp::Eval` + a FiberPark eval-completion arm), `monitor`/
  `demonitor`/timers and `monitor_nodes`/`trap_signal` as standalone
  fiber verbs, and the Env-pole `reply` (03 keeps it out -- a fiber
  replies via a captured `Node`'s `ReplyTo::reply_via`). `multi_call`/
  `pg_monitor` are pid/name-addressed via the plain-Mref scatter; the
  resolver-addressed grammar is the follow-up. The pg HEADLESS-host half
  (P6 mint-first + `HostExitRoute` + the persistent-headless boot-install
  + the `PgHostEvents` drain + the A1 panic->exit closure) is CONFIRMED
  its own increment, not this rider.
  [from: D3 inc-6 lane; owner: a D3 follow-up before the tier drops its
  experimental banner]

- **`apply`/inline-import has NO fiber home (retargets to the
  in-scheduler specialist).** `Env::apply` is a synchronous in-interp
  re-entry (`proc.apply_fun(fun, args, ctx)` -- the callee on YOUR
  bytecode stack, YOUR reductions, value inline). A fiber body is a
  coroutine parked as a trap: it has no in-interp execution frame, and
  the poll wrap holds `&mut Scheduler`/`&mut Process` but not the
  `BifProcess`+`ProcessBifCtx` context `apply_fun` needs. Making it a
  park+resume Desire would be `eval` wearing `apply`'s name (async, off
  your reductions) -- worse than absent. Adjudicated (D3 inc 6): a fiber
  does NOT get synchronous apply; the fiber's in-process capability set
  is `call`/`eval`. The C5 `#[import(inline)]` end-to-end proof
  (10-increments residual (d)) RETARGETS to the in-scheduler specialist
  home -- the other `CanSuspend` context, which holds a real `Env` and
  traverses the bytecode apply path where the R6
  `{inline_apply_suspended, MFA}` fault lives. `03`'s "apply exists on
  both poles" needs the carve-out (the pole reaches apply only where an
  `Env` exists -- specialist, not the coroutine tier); the integrator
  folds the doc correction.
  [from: D3 inc-6 lane; owner: the in-scheduler specialist increment]

- **Fiber `send`/`self_pid` cost a one-slot park (effect-route
  latency).** They are non-suspending in BEAM, but the ambient-channel
  effect route makes them yield: the verb records its `Desire`, the
  poller applies the effect under `&mut Scheduler`, and the fiber
  resumes on the NEXT poll. `call` parks regardless (it awaits), so its
  wire-out folds in for free -- but a `send`-heavy fiber pays a
  scheduler round-trip per send. The zero-yield cure is a captured
  ingress `Sender<HostOp>` (a `Send { from, dest, msg }` enqueue at
  next-drain latency, no coroutine yield), which needs a dependency
  inversion so `dreamvm-fiber` stays below `dreamvm-node-substrate`.
  [from: D3 inc-6 lane; owner: a bounded fiber-throughput follow-up]

- **Fiber panic-path monitor-DOWN e2e gap (minor).** The inc-3 test
  observes the {rust_panic, Msg} abnormal exit via RunResult; the
  DOWN delivery to a monitoring peer rides the shipped monitor
  machinery, separately tested but not asserted end-to-end from a
  fiber. Small test follow-up. [from: D3 inc-3 lane]

- **`dreamvm-cli` sets `#[global_allocator]` in its LIB (lib.rs), not
  its bin.** Harmless today (the lib's only consumers are the bin +
  the E1-generated crates, both of which WANT jemalloc), but if that
  lib ever becomes a public embedding surface, the allocator takeover
  violates 14-embedding's contract ("a CLI-binary default, not a
  library imposition") -- move it to main.rs then. E7's Dream was
  homed in host-runtime partly to sidestep exactly this. [from: E7
  exit report]

- **async/thread ctx.recv uses PLAIN classify -- correct today,
  a tripwire tomorrow.** Those ctxs have no kernel-arming verbs, so
  no kernel event can be subscribed and plain classify is exactly
  right ("nothing arrives unrequested"). The moment D-tier arming
  verbs land (trap_signal/monitor_nodes/pg_monitor on
  AsyncCtx/ThreadCtx), their recv paths need the fiber-style
  KernelMask mirror + classify_with_kernel (the inc-6 fiber fix is
  the template) or armed events silently classify as Foreign. [from:
  D3 inc-6 integration review]

- **`get_state` for a FIBER's state is not expressible on the landed
  D3 seam (STOP-reported, not forced).** The gen_server / typed-gen_server
  render path is fully landed (handle_sys renders the `Inspect` map
  synchronously in the drive task; `sys:get_state` returns
  `{ok, RenderedMap}`). The fiber render arm is NOT, for a structural
  reason: per ADR-0033 Decision 2 + the D3 inc-5 adjudication
  (`10-increments.md`), the poller has NO access to the coroutine body or
  its state -- the ambient channel carries only a `Desire` out and a
  `Resume` in. So only the body can render (it alone holds `&self`), which
  needs a `Resume::RenderRequest` the body reads at each suspend verb AND
  a `Desire::RenderedState(Term)` it emits -- exactly the DEFERRED fiber
  VM-effect surface (the "VM-EFFECT surface DEFERRED to a follow-up"
  entry). A fiber `get_state` rides that tier, returning `'$busy'` when the
  fiber does not reach a suspend within the timeout. [from: E3-completion
  lane; owner: the fiber VM-effect tier]

- **`inspect_state` is a one-line manual opt-in, not auto-wired from
  `#[derive(Inspect)]`.** `TypedGenServer::inspect_state` defaults to the
  `'$opaque'` sentinel; a service whose `State` derives `Inspect` opts in
  with `fn inspect_state(s) -> Term { s.inspect() }`. It cannot be
  auto-wired because stable Rust cannot detect a trait impl at the generic
  render site (`TypedAdapter<T>` is monomorphized, but method resolution
  runs at type-check time with `T::State` abstract -- autoref
  specialization through a generic helper always resolves to the fallback,
  verified). A `TypeId`-keyed `inventory` registry emitted by the derive
  (render fn looked up by the concrete state's `TypeId`, `'$opaque'` when
  absent) would auto-wire it on stable; deferred as disproportionate to
  the one-line override. [from: E3-completion lane]

- **`dreamvm_native:get_state/1` DREAM-native BEAM verb: transport landed,
  the client wrapper is a bounded follow-up.** The RENDER path is complete
  and tested -- OTP `sys:get_state/1` already works against a native typed
  gen_server (handle_sys answers `GetState` with the `Inspect` `{ok, Map}`),
  so the introspection is reachable today. The DREAM-native
  `dreamvm_native:get_state/1` verb's ONLY delta is the `'$busy'`-on-timeout
  softening (`sys:get_state` EXITS on timeout; the verb degrades). That is a
  client-side trapping BIF -- send `{system, {alias, Ref}, get_state}` and
  await `{Ref, {ok, State}}` over the A5 `AwaitMailbox` seam with a
  deadline, `'$busy'` on expiry -- which rides the in-scheduler gen_call /
  A5 trap tier (the C2 specialist machinery). Not landed here: a new
  trapping BIF with alias-reply + timeout is disproportionate to this pass,
  and a rushed one risks a runaway restart loop. Cost class when it lands:
  a control round trip + timeout. [from: E3-completion lane; owner: a
  bounded get_state-verb increment]

- **mnesia_frag: 8th env-fragile member observed post-audit**
  (2026-07-12 E3-completion sweep): DREAM escript died AT STARTUP
  under saturation (EMPTY output vs OTP's ~60 rows; passes isolated
  11.6s). The shared truncation-aware helper is now applied (it was
  on deep + disc_persistence only), so the NEXT occurrence reports
  "DREAM run truncated (0 of N)" + the captured stderr instead of a
  blind bare diff -- the stderr is the investigative payload for the
  startup-death root cause (suspected mnesia-boot-internal timeout
  under load, the family signature). [from: the E3-completion
  covering sweep]

- **Prior "known dets flake" lore is RETIRED** (2026-07-12): the
  trap-seam TOCTOU fix (spurious {error, closed} from the shared
  slot+wake discipline discarding real results under contention)
  retroactively explains the dets-family intermittents previously
  written off as environmental (dets_probe on the C7 sweep, the
  mnesia startup deaths, premature_eof/file_error shapes). The seam
  serves socket/ssl/pg/prim_file, so ANY offloaded I/O could return
  a spurious close under load pre-fix. If an old flake note
  attributes a dets/socket intermittent to "environment", re-examine
  before trusting it. [the landed-fixes-invalidate-prior-caps rule]

- **`dream_internal:*` + `dream_log_handler` still carry the pre-A0
  name** (found by the E3b surface inventory, 2026-07-12): the naming
  law makes every Erlang-visible name `dreamvm*`, and increment A0
  renamed the `dream:*` BIF module -- but only that one. The logging
  bridge kept its old spelling: the BIF `dream_internal:emit_log_event/1`
  (`dreamvm-logging/src/bifs.rs`) and the OTP-side handler shim
  `dream_log_handler.erl` that calls it. They are the last `dream_*`
  Erlang-visible names in the tree; everything else is `dreamvm_*`
  (verified against the whole first-party BEAM surface -- the inventory
  page lists all 8 verbs). Both are `internal` tier and nobody outside
  the VM calls them, so this is cosmetic, not a compat break. NOT fixed
  here (route-don't-fix): the rename touches the logger-backend boot path
  and needs the `.erl` shim's `.beam` fixture regenerated, which is a
  deliberate increment, not a drive-by in a docs lane. [E3b exit sweep]

## E5 (Tokenboard acceptance) findings

- **A BIF-backed module is never LOADED by being called -- so a ported NIF
  package's `@on_load` never runs.** DREAM's loader resolves a cross-module
  call to a BIF-backed MFA into a direct `BifRef` when it lowers the CALLER,
  so `ExTokenize.version()` reaches its Rust body without `ex_tokenize.beam`
  ever being read. Measured on a live daemon that had been tokenizing
  happily: `erlang:module_loaded('Elixir.ExTokenize')` and
  `code:is_loaded/1` both answered `false`. Two consequences, one of them a
  parity divergence:
  - **BEAM divergence.** On stock BEAM, calling an unloaded module traps to
    `error_handler:undefined_function/3`, which loads it -- so after the
    first call `code:is_loaded/1` answers `{file, _}`. On DREAM it answers
    `false`, indefinitely. Anything that reasons about loadedness
    (`Code.ensure_loaded?`, `function_exported?/3`, release tooling,
    LiveDashboard's module list) sees a different world. NOT fixed here:
    forcing a `.beam` load on every BIF-backed call is a loader/perf
    decision well outside a demo lane.
  - **The `load_nif/2` fake-ok was never exercised by the demo**, and
    `tokenboard_seams.rs` claimed otherwise ("reaching a token proves the
    `@on_load` committed"). It does not: the tokens come from the BifRef
    dispatch and would arrive identically with the interception entry
    deleted. Corrected in that file's docs. The demo now loads the wrapper
    deliberately -- `Code.ensure_loaded!(ExTokenize)` in
    `DreamAcceptance.Application.start/2` -- which DOES exercise it: a
    dishonest `load_nif` would fail the `@on_load`, roll the module back,
    and stop the app from starting.
  - **Knock-on:** `dreamvm:native_info`'s `nif_interceptions` field is fed
    by the code server's load-time observations, so on any node that merely
    CALLS ported packages it stays `[]` -- which is what element 7's panel
    showed until the boot-time load was added. The field is honest but, as
    shipped, structurally near-unreachable.
  [from: E5 Stage 2 lane; owner: the loader / E2]

- **A fiber spawned from BEAM is spawn-shaped, not `start_link`-shaped: its
  init handshake cannot be awaited.** `spawn_native_fiber` runs its
  factory ON the scheduler thread, under `&mut Scheduler`, inside
  `drain_spawn_child_requests` -- and a fiber is polled BY that same
  scheduler. The body physically cannot reach its first receive verb until
  the factory returns, so awaiting the init ack there is a guaranteed
  deadlock, not a missing feature. `dreamvm:spawn_native` therefore answers
  `{ok, Pid}` as soon as the fiber's pid exists, is named and is linked,
  where the gen_server arm runs `init` inline and can fail the start. A fiber
  body that dies before its first receive surfaces as an EXIT on the link an
  instant later, so a supervisor sees a child that started and immediately
  crashed rather than a start that failed -- an OTP `init/1` contract
  deviation, scoped to an experimental tier. `Node::spawn_sync` (off-VM) is
  unaffected: it is not on the scheduler thread, so it awaits the ack
  normally. Closing this needs the scheduler to hold the spawn reply open
  across a poll, which is a run-loop change.
  [from: E5 Stage 2 lane; owner: D3 / the scheduler]

- **`exit(Pid, kill)` does NOT kill a process parked on a dirty-BIF trap;
  it RESUMES it.** Observed end-to-end by `tokenboard_seams.rs`: a worker
  parked on a `schedule = "dirty_cpu"` trap is killed with
  `Process.exit(pid, :kill)`. The scheduler's
  `interrupt_trap_with_exit_signal` abandons the pending trap and the
  process resumes with the interrupt's `{error, closed}` as the BIF's
  return value -- then runs its CONTINUATION (in the demo, a `send/2` that
  reached the LiveView) before exiting. On OTP, `exit(Pid, kill)` is
  unconditional and untrappable: no further user code runs in the target.
  The `{error, closed}` deviation is documented in `dreamvm-bif-file`'s
  `trap.rs` for FILE ops with `trap_exit` survivors, but it is applying to
  an unconditional `:kill` of an ordinary (non-trapping) process, which is
  a different and louder thing. Cooperative cancellation itself is
  unaffected (the token still flips and the pool thread is still freed),
  which is precisely why this is easy to miss. NOT fixed here: it is
  scheduler exit-signal semantics, not demo construction.
  [from: E5 Stage 1 lane; owner: the scheduler/trap increment]

- **`dreamvm:blocking_pool_info/0`'s `in_flight` does not measure the
  blocking pool.** It is `ProcessTable::pending_trap_count()`, which counts
  every process parked on ANY pending trap -- async socket reads, TLS
  accepts, file I/O -- not just blocking-pool offloads. A daemon serving
  Phoenix over TLS reads a steady `in_flight` of 5 with zero native work in
  flight, so the gauge has a non-zero floor and cannot answer the question
  its name poses ("how many blocking-pool threads are busy"). The
  acceptance demo therefore asserts the DELTA across an offload rather than
  an absolute. E3's "REAL in_flight counts" claim is true about the count
  being unsentineled, but over-claims what is being counted. Either rename
  the key or filter the scan to offload traps.
  [from: E5 Stage 1 lane; owner: E3 / the observability surface]

- **`dreamvm build` cannot resolve its own generated crate.** The bin crate
  it emits pins `dreamvm-cli = "=<version>"` as a REGISTRY dependency, but
  every workspace crate is `publish = false`, so `cargo generate-lockfile`
  on the generated crate cannot resolve `dreamvm-cli` from crates.io. No
  `dream.build.toml` exists anywhere in the tree and no integration test
  ever runs the generator, so this has never been exercised end-to-end. The
  E5 demo's native crate (`dreamvm-tokenboard`) is therefore linked by hand
  at the same place the generator would link it -- `dreamvm-cli`, the
  assembly crate, via a dependency plus an explicit `BIF_REGISTRY` extend in
  `dreamvm_cli::build_bif_table` -- which is what the generated `use <crate>
  as _;` achieves. Its inventory registrations (`#[bif]` bodies AND the
  `register_native_typed_gen_server!` child type) reach the daemon from
  there. The generator path itself remains unproven.
  [from: E5 Stage 1 lane; updated: E5 Stage 1b; owner: E1]

- **WATCH: one unreproduced failure of the element-2 restart beat.** During
  E5 Stage 1b, `tokenboard_native_gen_server` failed ONCE, on a run that
  raced a concurrent `cargo` rebuild. It got through every printed beat --
  including the supervisor restart and the `incarnation` 1 -> 2 check -- and
  failed on the LAST assertion, the post-restart `pool_reserve`. It did not
  reproduce in ~25 subsequent runs, six of them under saturating CPU load,
  and no panic message was captured, so this is a lead rather than a
  diagnosis. The plausible mechanism, worth checking if it recurs: a native
  gen_server's name is registered atomically BEFORE `init` (the BIF relies on
  this for `{already_started, Pid}`), but its mailbox is drained by a tokio
  drive task. A caller that resolves the fresh name and calls immediately
  could, in principle, land a `$gen_call` before that task is scheduled --
  and a `GenServer.call` that waits out its 5s timeout crashes the caller.
  If real, this is a substrate race (registration visible before the service
  is consuming), not a demo bug; the fix would be to register only once the
  drive task is live. Do NOT paper over it in the test with a retry.
  [from: E5 Stage 1b lane; owner: C1/C2b]
  ORCHESTRATOR ANALYSIS (2026-07-12, sharpening not dismissal): the
  hypothesized interleave should NOT be possible on the synchronous
  spawn path -- `spawn_gen_server` registers the name (gen_server_host
  .rs:164), runs init, installs the host (222) and spawns the drive
  task (237) all inside ONE function holding `&mut Scheduler` on the
  scheduler thread, so no BEAM code can run between the registration
  and the install; and messages that DO land meanwhile sit in the
  ProcessTable mailbox and are flushed through `handle_message` once
  `drive_rust_hosts` runs. If this recurs, the cause is therefore
  ELSEWHERE (candidates: the tokio drive task not polled within the
  caller's 5s window under extreme load; an alias-reply route dropping
  under contention). Do NOT paper over with a retry -- capture the
  failing run's daemon stderr, which is the missing evidence.

- **A native crate carrying SERVICES cannot sit below `dreamvm`.** Layer
  fact worth stating once, because it decides where a native crate lives: a
  crate that registers a native gen_server depends on `dreamvm-host-runtime`
  (L8, for `TypedGenServer` + the registration macro), while the `dreamvm`
  VM library is L7. So the VM library can never name such a crate, and every
  native crate -- first-party demo or third-party -- must be linked at the
  assembly layer (`dreamvm-cli`, L9) or above. This is not a limitation to
  work around; it is the same shape `dreamvm build` already assumes. E5
  Stage 1b moved `dreamvm-tokenboard` from L6 (a `crates/dreamvm` dep) to L9
  (a `dreamvm-cli` dep) for exactly this reason. A native crate carrying
  ONLY `#[bif]` bodies has no such constraint and may still sit low.
  [from: E5 Stage 1b lane; owner: E1/E5]

- **Tier-0 NIF interception has no registration API.**
  `NIF_INTERCEPTIONS` (`dreamvm-code-server/src/nif_interception.rs`) is a
  hardcoded `static` slice with a test asserting its exact shipped set. A
  native crate cannot declare its own interception, so `07-assembly.md`'s
  "declared by the native crate" over-states what ships: adding a package
  means editing first-party VM source. `ex_tokenize` was added that way.
  The MFA-dispatch half needs no entry (the loader resolves any MFA in the
  `BifTable`); only the `load_nif` fake-ok does.
  [from: E5 Stage 1 lane; owner: E2]

## Process quirks already institutionalized elsewhere

Agent-orchestration lessons (name-collision routing, worktree-leak
masking, pipe-masked exit codes) live in the operator memory, not
here -- they are about how the work is run, not about the interop
surface. The env-fragile differential cap class was audited to
completion 2026-07-12 (see the Latent-couplings entry above); its
per-test detail lives in .config/nextest.toml's override comments.
