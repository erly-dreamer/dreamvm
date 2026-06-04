# DREAM backlog

The durable queue: decided-but-not-yet-done work that is **not** the
current focus. The rolling plan -- *Now* plus the immediately-next item --
lives in `plan.md`; this doc holds everything queued behind it.

Division of labour:

- **Per-crate engineering detail** lives in each crate's
  `docs/crates/<name>.md` *Deferred* / *Out of scope* section. This doc
  carries a one-line survey pointer per such item.
- **Cross-cutting work** lives here in full.
- **Genuine open questions** stay in `plan.md` *Open questions*; this
  doc is decided-not-done only.

**Grooming** rides chunk boundaries: close done (delete entries; the
git log is the canonical history), reclassify stale, promote ripe,
force the question on anything parked across multiple audits with no
movement and no trigger. Without that grooming this doc becomes a
graveyard.

## How items are classified

Per `docs/stewardship/scope-and-completeness.md`, an entry is either:

- **BEAM-compat bug** -- DREAM's observable behaviour diverges from
  C BEAM on a real `.beam` input. Real Erlang/Elixir/Gleam programs
  rely on the OTP behaviour; DREAM is wrong. **Must fix; "no
  internal consumer yet" does not clear the deferral bar.**
- **Performance gap** -- DREAM's *result* is BEAM-faithful; the
  *cost* differs from OTP. Per `performance-bar.md` + simplicity's
  premature-optimization guard, these wait for a profile or a Z4
  budget miss. Legitimate deferral.
- **Engineering blocker** -- a concrete dependency (upstream API
  drift, layer cycle, missing tooling, ambiguous OTP source).
  Legitimate deferral with a named blocker.
- **Milestone prep** -- scheduled work for the next milestone gate.
  Not deferred, just sequenced.

## BEAM-compat bugs (bounded)

Each is a "OTP returns X, DREAM returns Y" gap. A reasonable
`.beam` file from real OTP code would observe the divergence.
Bounded = single chunk of work, no substrate prerequisites.

## Substrate architecture cleanups (high-leverage)

The Phase 6.3 substrate session surfaced patches accumulated to make
the original substrate model coexist with tokio. The bills are coming
due. Each item below is "do this and a whole class of bugs goes away"
rather than "this specific bug needs fixing." Ranked by what unblocks
the most other work first.

- **Eliminate sync `Handle::block_on` from BIF bodies.** The
  trap+resume substrate (`async_bif::arm` + scheduler drain) is
  BEAM-correct: the parked process doesn't block other processes.
  The parallel sync `block_on` pattern (`run_blocking_io` in
  `dreamvm-bif-inet/src/tcp.rs`, the listen/close shims, the pg
  scope `block_on`, `dreamvm-port`'s many call sites) is NOT
  BEAM-correct: it blocks the scheduler thread for the duration
  of the async call, freezing every other BEAM process. **Most
  of these exist because the BIF uses tokio types for syscalls
  that are actually synchronous** (close, peer_addr,
  local_addr). The bif_listen shim already shows the cleanup
  shape: `std::net::TcpListener::bind` + `from_std`. Doing the
  same for close/peer_addr/local_addr lets us delete
  `run_blocking_io` entirely. **For genuine async (recv, send,
  accept, pg queries), use trap_io.** Single chunk of work per
  BIF crate; total ~6-10 BIF crates. Highest priority because
  Phase 6.3 specifically hit a deadlock class this would have
  prevented, and because it removes the deepest tokio/scheduler
  coexistence friction.

- **Move trap state onto the `Process`; kill the global
  `async_bif::registry`.** Today the trap registry is a global
  `HashMap<Pid, PendingTrap>` behind a Mutex. Every `arm` and
  every `drain` locks it. Cross-thread visibility of the trap
  slot is fragile (the substrate gap I couldn't fully isolate
  in Phase 6.3 lives in this seam). The `PENDING_TRAP`
  thread-local that signals trapped-ness from the BIF body to
  the dispatcher is also fragile under the scheduler-on-its-own-
  thread shape. **Fix:** the trap's `Future` + result slot live
  on the `Process` directly. `BifFn` returns
  `Result<BifReturn, Exception>` with `BifReturn = Term(t) |
  Trap(future)`. The dispatcher routes Trap up as `InterpError::
  Trapped { future }` and the scheduler installs the future on
  the `Process`. Slot-entry drain polls each trap-parked
  process's future directly. No global registry, no
  thread-local signalling. Substantial: touches
  dreamvm-process, dreamvm-resources, dreamvm-bif-inet,
  dreamvm-interp, dreamvm-sched, and every BIF that currently
  calls `arm`/`set_pending_trap` (the ~6 BIF crates above).
  Second-highest priority -- eliminates the cross-thread
  visibility class entirely.

- **Event-queue dist→scheduler delivery; kill the
  `Scheduler` mutex requirement.** Today
  `node.poll_all(scheduler.process_table_mut())` mutates
  ProcessTable inline, which is why splitting the scheduler off
  onto its own thread required wrapping it in a Mutex. **Fix:**
  collect inbound dist events on the dist side without touching
  ProcessTable, push them onto a thread-safe inbox (the same
  pattern `socket_delivery` and `async_bif::drain` already
  use!), and have the scheduler drain the inbox at slot entry.
  Then the dist coordinator never needs a scheduler reference
  -- both threads run independently with no shared mutex.
  Required precondition for cleanly splitting the scheduler
  thread (per Phase 6.3 *Up next*); also fixes the
  active-yield-vs-50ms-poll trade today's daemon makes.

- **Split `Scheduler` from "the rest of the VM environment."**
  Scheduler currently holds the run-loop state PLUS the
  application controller, code server, code path, init args,
  module table, ets registry, atom table, and per-tier BIF
  tables. Each addition was justified individually; the
  aggregate is a god object that's hard to reason about and
  forces the trap+dist refactors above to lock more than they
  should. **Fix:** Scheduler owns just the run-loop state (pool,
  table, BIF surface, timers); a parallel `Environment` owns
  code+atoms+modules+ets; a `ControllerSet` owns the OTP
  services. The dispatcher takes them as separate args via
  `ProcessBifCtx`. Each evolves independently. Touches every
  BIF crate's dispatch wiring; not a single-session chunk, but
  the right shape post-1.0.

- **Sunset the Rust-AC `ApplicationController` (ADR 0011).**
  We support OTP-AC (interpret real `application_controller.
  erl`) AND Rust-AC (`dreamvm-application`). The dual was
  "temporary pending convergence" but convergence requires
  erly-side work that may never get prioritized over the
  BEAM-compat critical path. Two paths means two debug stories
  and two BIF gap-fill priorities. **Fix:** move
  `dreamvm-application` to a `rust-ac` branch (preserve the
  shape for future revival), drop it from `main`, simplify
  ADR 0011 to "OTP-AC is the boot driver," simplify
  `dreamvm-cli/daemon_cmd.rs` boot logic to one path. Quick
  win; no substrate prereqs.

- **Adopt the `tracing` crate for substrate instrumentation.**
  Today every substrate-debugging session bolts on `eprintln!`
  guarded by env vars (`DREAMVM_TRACE_DISPATCH`,
  `DREAMVM_TRACE_TRAPS`). Phase 6.3 burned ~half a session on
  this. Structured spans + `tracing-subscriber`'s
  `EnvFilter` would make trap-arm/trap-future/trap-drain
  timing relationships first-class, and let the existing
  `dreamvm-logging` ring buffer hook into the same stream.
  Compounds: every substrate bug in the next year is cheaper
  by adopting this once.

- **Bias substrate-decision-time toward the smoke-test
  discipline.** `docs/process/smoke-test-discipline.md` is
  underused -- we apply it to chunky milestones but not to
  substrate refactors. "If I move trap state onto Process,
  what does a Phoenix-dev persona see differently?" pulls
  subtle UX/operator concerns up earlier than the empirical
  loop does. Methodology, not a chunk; bake into the loop
  doc.

- **Multi-scheduler-readiness audit on each substrate
  change.** v0.5 single-scheduler is deferred to v0.6, but
  every substrate decision today bakes in single-scheduler
  assumptions (global trap registry, thread-local
  pending-trap, single `current_pid`, etc). Each substrate
  refactor should ask "would this be different if I knew
  multi-scheduler was coming v0.6?" Bias the simpler
  refactors that way. Methodology, not a chunk.

- **Bias toward minimal-daemon test rigs alongside the
  empirical loop.** The Phase 6.3 substrate gap can't be
  reproduced in a unit test today because it needs the full
  Phoenix boot. A "minimal-daemon harness" that exercises the
  run-loop + a single trapping BIF + dist accept without
  booting LiveView would have caught the bug I chased this
  session in minutes instead of a full session. Build
  alongside the next substrate refactor.

- **Re-examine the BIF intercept-vs-auto-load boundary.**
  We intercept some (ssl:*, gen_tcp:*) and auto-load others
  (pg, logger). Each intercept is a future divergence risk:
  OTP changes its BIF, our intercept stays behind. **Fix:**
  intercept FEWER things; lean harder on auto-load + the
  trap substrate. Native intercepts for hot paths only, only
  when measured. Methodology, not a chunk; apply on every
  proposed new intercept.

## BEAM-compat bugs (substantial substrate)

Each is a real architecture chunk -- not blocked, just substantial.
Scope each before opening as a chunk; they need real per-crate
scope-doc updates.

- **nodedown delivery never fires for BIF-style subscribers.**
  `DreamNode::deliver_nodedown_to_subscribers` (production cascade
  path, called from the dist-link cleanup) iterates
  `self.node_monitors: Vec<NodeMonitor>` -- but `self.node_monitors`
  is ONLY populated by direct calls to `DreamNode::monitor_nodes`,
  which today are exclusively from in-process integration tests
  (`tls_mesh.rs`, `node::tests`). Real production processes that
  call `:net_kernel.monitor_nodes(true)` route through
  `process_flag(monitor_nodes, true)`, which increments
  `Process.flags.monitor_nodes_count` (and now also
  `monitor_nodes_with_info_count` per the v0.5 closure of #35) --
  but never touches `self.node_monitors`. Net effect: production
  subscribers get nodeup messages (via `drain_pending_nodeups`
  which reads ProcessTable flags) but NEVER nodedown messages.
  **Real BEAM-compat gap.** `:global` / `:global_group` / any
  Phoenix-style code relying on nodedown delivery silently misses
  it. **Fix:** unify the two tracking mechanisms. Either
  populate `self.node_monitors` from the BIF (the BIF would need a
  hook back to DreamNode) or rewrite
  `deliver_nodedown_to_subscribers` to walk the ProcessTable like
  `drain_pending_nodeups` does. The ProcessTable-walking shape is
  cleaner because it inherits the same per-pid subscription model
  used by nodeup. Pre-v0.5 G1a "crash handling" tests passed
  because they assert EPMD-level visibility, not subscriber
  delivery. Promote to active when any consumer needs nodedown
  semantics (likely first thing v0.6 substrate work).

- **`prim_tty.tty_create/1` undefined-function noise survives the
  `load_nif` stub.** The v0.5 `load_nif/2` stub (#33) closes the
  `on_load` gate, but the actual NIF-stub function bodies
  (`prim_tty.tty_create/1`, `prim_tty.read_signal/2`, etc.) still
  fall through to `nif_error(undef)` because DREAM has no native
  TTY surface. Under `nouser` mode the failing subtree is
  non-load-bearing, but `standard_error_sup` cascades 6+
  `gen_server:terminate` errors before giving up. Closes the
  log-noise diagnostic gap that #33's commit message claimed was
  fully closed; backlog entry corrects the claim. **Fix:** the
  backlog's original (b) -- wire the supervision tree to drop
  `prim_tty` / `standard_error` from the default child set when
  no user driver is configured.

- **Supervisor receives unexpected DOWN messages during Phoenix
  boot.** Observed in the Z4 cold-start trace
  (`crates/dreamvm-acceptance/tests/perf.rs`):

      [error] Supervisor received unexpected message: {:DOWN, ...}
      [info] [logger: :got_unexpected_message, message: {:DOWN, ...}]

  These are signals firing to processes that are no longer the
  intended watcher -- possibly a monitor-cleanup-on-supervisor-
  restart gap, possibly a missed nodedown-monitor wakeup, possibly
  the same root cause as `Inspect.Reference` ArgumentError noise.
  Diagnostic: trace `Signal::Down` at push time; cross-reference
  the receiver pid against its registered name + status. Real
  bug, but the supervisor restart logic absorbs it -- noise, not a
  blocker. Promote when investigating any signal-delivery
  divergence post-v0.5.

- **Match-spec `eval_expr` returns bare `Term`; arithmetic + BIF
  guards need `Option<Term>`.** v0.5's #39 close shipped the
  type-test + boolean short-circuit surface (`andalso`, `orelse`,
  `xor` + `is_reference` / `is_port` / `is_function` / `is_map` /
  `is_boolean`) but explicitly skipped arithmetic
  (`+`, `-`, `*`, `div`, `rem`) + bitwise + BIF guards
  (`size`, `length`, `tuple_size`, `byte_size`, `bit_size`,
  `map_size`, `hd`, `tl`, `node`, `self`, `abs`, `float`,
  `round`, `trunc`) because those can fail (badarg) and `eval_expr`
  needs to propagate that as guard-fail. **Fix:** `eval_expr ->
  Option<Term>` + `eval_guard`'s comparison arms short-circuit on
  `None`. Adds the missing surface incrementally per OTP's
  `erl_db_util.c::dmc_guard_bif`.

- **`apply_fun` cannot park on closure-side receive.** HO BIFs
  (`lists:foldl/foldr/map/foreach/...`, `maps:fold/map/filter/...`,
  `ets:foldl/foldr`) invoke the user fun via `BifProcess::apply_
  fun`, which runs a recursive `dispatch_loop` on the Rust stack.
  When the closure parks on a receive, the inner loop returns
  `Wait*` and `apply_fun_inner` converts it to
  `apply_fun_interp_fault`. **Fix:** trap-and-resume around
  `apply_fun`. When the inner loop returns `Wait*`, the HO BIF
  body saves its iteration state (current acc + remaining list/
  iter), returns a typed `Trap` up through `dispatch_loop`, the
  scheduler parks the process; on wake, `dispatch_loop` re-invokes
  the HO BIF with the saved state. Substantial: needs a new
  iteration-state shape per HO BIF, a Trap variant carrying the
  state, and `apply_fun` lifecycle integration with the scheduler.

- **`apply_fun_inner` runs with `preemptible = false`.** Closure
  bodies cannot honour `should_yield` at the reduction boundary
  -- a long-running fun monopolises a slot. Reduction *counting*
  fires; only the *yield action* is suppressed. **Fix:** same
  substrate as `apply_fun` trap+resume above; the trap path makes
  preemption safe inside HO BIFs because the BIF's iteration
  state is the saved continuation.

- **`bs_get_integer2` Unaligned deferral.** Non-byte-aligned
  binary inputs raise `UnsupportedInstruction` rather than
  failing the match. Real Erlang code using bit-syntax on
  sub-byte boundaries fails. Pinned by the "bitstring deferred"
  comment in `dispatch/binary.rs`. **Fix:** bit-level binary
  representation in `dreamvm-term` (see scope doc *Deferred*).

- **`telemetry:{attach,attach_many,detach,execute/{2,3},list_
  handlers}` are no-op intercepts.** Phoenix's request-logging
  handler, channel metrics, bandit's connection counters all
  silently see no events. **Fix:** either drop the intercepts
  and require `apply_fun` trap+resume (so the OTP telemetry
  handler chain runs), or replicate the handler dispatch inside
  the BIF (read the handler ETS table, invoke each handler's
  fun via apply_fun -- but apply_fun park is the same gap).
  Most BEAM-faithful: drop intercepts + land trap+resume.

- **`logger:macro_log/{3,4,5}` short-circuit -- CLOSED.** Option
  (a) landed: native `logger:*` chain-bypassing BIFs dropped,
  `logger.beam` drives the full handler chain, `dream_log_handler`
  installed at daemon/test startup. Phase 4 follow-up test
  `phase4_user_handler_fires_on_log_call` green.

- **`erlang:monitor(process, RemotePid)` is a no-op (no DOWN on
  remote process death or connection drop).** Closing the
  Phase 6.3 broadcast wedge required short-circuiting the
  remote-pid path before the local `is_alive()` check (was
  raising immediate `noproc` DOWN which pg interpreted as
  remote-scope death and torn down the entry, creating an
  add/remove storm). The fix returns a fresh ref without
  installing any monitor or signal-delivery hook -- so the
  DOWN message never fires when the remote process actually
  exits or the dist link goes down. **Real BEAM-compat gap.**
  Code that depends on remote monitors (`Task.async` /
  `Task.await` use remote-pid monitors when the spawned task
  is on a different node; `gen_server:call` with `{Name, Node}`
  uses monitors for timeout safety; `:erpc` likewise) will
  silently hang or miss failure detection. **Fix:** implement
  the dist monitor signal path (`DOP_MONITOR_P` for setup,
  `DOP_MONITOR_P_EXIT` for the DOWN), route via the existing
  `MonitorTarget` shape in `dreamvm-distribution`. Substantial:
  needs the dist signal queue plumbing, monitor-table state on
  ProcessTable, and the `nodedown` synthesis path that fires
  DOWNs for every outstanding monitor when a peer connection
  drops. v0.5 accepted the gap because pg.erl's monitor on the
  scope-pid is purely a cleanup hint (nodedown covers the same
  case); future consumers may be more sensitive. OTP source:
  `erts_proc_sig_send_monitor` (`erl_proc_sig_queue.c`); dist
  routing: `dist.c:DOP_MONITOR_P`.

- **`strip_creation()` zeros creation on every inbound dist
  pid used as a ProcessTable / DistLinkTable / DistMonitor-
  Table key.** Sites: SEND / SEND_SENDER (340b001), Link /
  UnlinkId / Exit / Exit2 / PayloadExit / PayloadExit2 /
  MonitorP / DemonitorP / MonitorPExit / PayloadMonitorPExit
  (340372a), plus the dist_links + dist_monitors connection-
  state insert / remove sites (3ba4037). Mirrors OTP
  `erts_pid2proc` semantics: DREAM mints local pids with
  creation=0, inbound pids carry the EPMD-assigned creation;
  without stripping, every cross-node link / exit / monitor /
  send silently dropped. v0.5 single-tenant is correct.
  Multi-tenant or production stale-pid-after-restart detection
  needs to compare creation against the EPMD-issued value
  rather than always succeed. Promote when multi-tenant
  primitives land (v0.6+ per `~/projects/dreamvm-docs/multi-
  tenant-security/`).

- **Match-spec guard surface is partial.** `compile_guard`
  supports `==` / `=:=` / `/=` / `=/=` / `<` / `>` / `=<` /
  `>=` / `is_integer` / `is_atom` / `is_float` / `is_list` /
  `is_tuple` / `is_binary` / `is_pid` / `is_number` / `not` /
  `and` / `or`. Missing common operators a real `.beam`
  consumer would emit: `andalso` / `orelse` (short-circuit
  boolean), `is_reference` / `is_port` / `is_function` /
  `is_map` / `is_boolean`, arithmetic (`+` / `-` / `*` / `div`
  / `rem`), bitwise (`band` / `bor` / `bxor` / `bnot` / `bsl`
  / `bsr`), BIF guards (`size` / `length` / `tuple_size` /
  `byte_size` / `bit_size` / `hd` / `tl` / `node` / `self`),
  `xor`. The `{const, V}` expr arm landed in `340b001` to
  unblock Phoenix.Tracker.State guards; the broader surface
  gap remains. **Fix:** sweep `erl_db_util.c::dmc_guard` for
  the full opcode set; bring across the arithmetic + bitwise +
  BIF arms incrementally. Promote when any next dep / fixture
  raises `BadArg` on ets:select/select_delete/match.


## Performance gaps (wait for profile / Z4 budget miss)

Result is BEAM-faithful; cost differs from OTP. Per
`performance-bar.md` + simplicity's premature-optimization guard.
Each names the trigger that promotes it.

- **`bs_init_writable` size hint dropped -> O(N^2) append.** Visible
  BEAM semantics still match -- result is the same binary. Trigger:
  Z4 perf-budget miss on `<<Acc/binary, X>>` workloads (Phoenix
  chunked encoder, ETF encode of large iolists, anything
  hot-looping writable optimisation). Fix needs a mutable binary
  repr in `dreamvm-term` (scope-doc Open Question) or a buffer-
  coalescing fast path in `BinaryBuilder`.

- **`cached_module_repr` uses `Mutex<HashMap>` keyed on
  byte-pointer.** Brief lookup hold, but every concurrent
  `Scheduler::new` serialises on it. Trigger: adding a third
  embedded fixture, or a profile showing contention in `cargo
  test`'s parallel harness. Fix: per-fixture `OnceLock<Arc<
  ModuleRepr>>`.

- **Iter-30's refresh does `Arc::clone(ctx.module_table)` on every
  dispatch entry.** O(1) atomic increment but per-slot. If slot
  count dominates over a long daemon (~10^9 slots), the atomic ops
  could be measurable. Defer until a profile points at it.

- **`prepare_apply2_dispatch` allocates owned strings on every call
  for `closure_mod_name` / `closure_fun_name`** (used only by
  `trace_dispatch`). Trace-disabled cold path pays dead allocs.
  `Cow<'_, str>` or lazy formatter. Defer until profiling shows it
  matters.

- **`user_drv.beam` cannot be IR-lowered** (opcode 139
  `bs_skip_utf8`). Phase 3 sidestepped by `{nouser, []}` in
  synthesised `init:get_arguments/0`. Real CLI tools (Elixir's
  `IO` user-driver path, `mix release`) would surface this.
  Trigger: a real consumer path. Fix: bs_skip_utf8 IR lowering.

## Internal cleanup (engineering blockers)

In-DREAM cleanup blocked on concrete dependencies.

- **`cached_atom!` macro allocates a temporary AtomTable per
  init.** The macro in `dreamvm-bif-erlang/src/process.rs:223`
  creates a fresh `dreamvm_atom_table::AtomTable::default()`
  inside the OnceLock init closure, calls `intern`, then drops
  the table -- 47 call sites and counting. The pattern works
  because `AtomIndex` equality is on the canonical
  `erly_symbols::Atom` string (not the per-table index), but
  the temporary-table dance is fragile and unidiomatic. The
  cleaner pattern is the one in `cmp.rs` / `type_tests.rs` /
  `io_format.rs` / `stdlib.rs`: a `OnceLock<erly_symbols::Atom>`
  built directly via `Atom::from_utf8(b"name")`, wrapped with
  `Term::atom(a.clone())`. One sweep replaces all sites with
  the simpler form; no observable behaviour change. Worth doing
  alongside the next `#[bif]` macro sweep or as a standalone
  small cleanup.

- **`bif_send_3` opt parser uses the fragile `cached_atom!`
  pattern for `noconnect` / `nosuspend`.** Same temp-AtomTable
  allocation per init, comparing against runtime atoms. Works
  by canonical-string equality but the smell is the same as
  the macro entry above. Fold into that sweep.

- **More hardcoded `nonode@nohost` checks may exist.** A search
  in non-test code found one in `dreamvm-bif-pg::term_conv` (the
  caller passes the live node atom, so it's correctly
  parameterised), one in `term_to_binary.rs` (test helper),
  and the legacy sentinel constant in `dreamvm-distribution::
  local_identity`. Worth a wider audit before v1.0: any check
  of the form `node.as_str() == "nonode@nohost"` that runs
  during normal operation (not just non-distributed startup)
  is a candidate for the live-identity treatment.

- **`BifTable::resolve_bif` only covers `BIF_REGISTRY`, not
  `PROCESS_BIF_REGISTRY`.** IR lowering's `require_bif` calls
  `bif_resolver.resolve_bif(...)`. The resolver is implemented
  only for the static `BifTable`. Today this is fine because
  the gc_bif / bif1 / bif2 / bif3 opcodes (which use
  `require_bif`) are never emitted for process-BIFs by OTP --
  they're for arithmetic, comparison, list ops, etc. The
  `bif0` opcode uses `require_ext_func` (no resolver
  requirement) which is why `erlang:node/0` works as a
  process-BIF. Latent risk: if a future OTP bump emits
  `gc_bif*` for any process-BIF, the lowering fails with
  `IrError::UnknownBif`. Worth tracking; the fix is to thread
  the `ProcessBifTable` through the resolver chain.

- **`#[bif]` macro registry entries still hand-listed.** The macro
  now emits the per-arity `_shim` wrapper (the
  `BifFn = fn(&[Term]) -> Result<Term, Exception>` sibling) so each
  BIF no longer needs a hand-written shim. The remaining boilerplate
  is the static `BifEntry { module, function, arity, cost, func }`
  array entry. Closing this fully needs `inventory` / `linkme`
  collection so each `#[bif]` emits the registry entry inline and
  `BifTable::new` walks the distributed-slice rather than the static
  array. Promote when the maintenance pain re-surfaces (next big BIF
  add) or when the registry grows past ~300 entries.


- **`dreamvm-term::float_fmt` retirement is blocked by a layer
  cycle.** `Display for Term` routes through `float_fmt` in
  `dreamvm-term`; the erly-side renderer would need
  `dreamvm-term -> dreamvm-etf -> erly-io-lib`, a real cycle.
  `io:format` already uses the erly renderer (Phase 1 DoD met).
  Retiring float_fmt proper needs the `Display` impl moved up the
  layer stack first.

- **`prim_file:get_cwd/0` calls `std::env::current_dir()` directly**
  rather than `erly_file_host_core::fs_ops`, because `fs_ops::get_
  cwd` takes a `FileRoot` and the daemon has no sandbox. Clean fix
  is an erly-side `fs_ops::cwd_raw()` helper. Not on the boot-path
  critical path; route to erly when erly is open for changes.


- **External-fun closure-resolution: BIF priority + autoload paths
  still duplicated.** The entry-IP-by-(function, arity) lookup is
  now shared via `find_function_entry_ip` (one place). The remaining
  duplication: the BIF-priority dispatch (apply_fun_inner +
  prepare_apply2_dispatch only check `bif_table`; dispatch_call_fun_term
  also checks `process_bif_table` -- a latent gap for
  `apply(fun erlang:spawn/3, [M,F,A])`-shaped calls). Consolidating
  is structurally awkward because the three sites return different
  shapes (`Result<Term, Exception>` vs `Apply2Setup` vs internal
  state-mutation + `DispatchStep`). Worth a real chunk; defer until
  the ProcessBif divergence forces it.

- **Six BIF crates still hand-roll their shims (no `#[bif]`
  macro).** `dreamvm-bif-pg`, `dreamvm-bif-crypto`,
  `dreamvm-bif-asn1`, `dreamvm-bif-inet`, `dreamvm-bif-ssl`,
  `dreamvm-bif-file` define `fn shim_X(args)` + hand-written
  registries directly; they never went through ADR 0003's `#[bif]`
  authoring surface. ~48 hand-written shims total. Migrating to
  the macro is per-BIF (annotate, rename `fn X` <- `fn shim_X`'s
  user-fn target, drop the explicit shim) and the macro's
  shim/cost emission would absorb the rest. Worthwhile: it makes
  the BIF surface uniform across the workspace and gets the new
  authors a single mental model. Scope: ~1-2 sessions for the
  6 crates; coordinate with the inventory work above so the
  migration target is the final shape.

- **`Repr::Map` sorted-key invariant still convention-only.** The
  `Repr::Map(Vec<(Term, Term)>)` variant relies on every
  construction site emitting pairs already in OTP map-key order.
  No `Term::map_sorted(pairs) -> Term` constructor exists; raw
  `Repr::Map(unsorted_vec)` is constructable anywhere. Cross-ref:
  `docs/crates/dreamvm-term.md` Open Questions. The risk is a
  future construction site (a new BIF, an ETF decode path, a test
  fixture) emitting unsorted pairs and silently breaking
  `maps:get/2` lookups. Real BEAM-compat hazard; the cost is one
  small constructor + a deprecation sweep of raw construction.

- **`run_blocking_io` duplicated across `dreamvm-bif-inet` +
  `dreamvm-bif-ssl`.** The Phase 6.1/6.2 fixes for the
  nested-block_on panic landed as identical 6-line helpers in
  `crates/dreamvm-bif-inet/src/tcp.rs:309` and
  `crates/dreamvm-bif-ssl/src/tls.rs:220` (the latter explicitly
  documents itself as a mirror). Pattern is "MultiThread runtime ->
  `block_in_place` + `block_on`; current-thread -> plain
  `block_on`". A third bif crate that needs the same blocking-IO
  pattern (likely `dreamvm-bif-file`-async-paths or a future
  blocking BIF) will copy it again. Promote when a third copy
  appears, or land proactively as a tiny `dreamvm-bif-runtime`-style
  layer-5 helper if the layer rules allow (bif-inet + bif-ssl are
  layer 6). Acceptable two-place duplication for now; tracked here
  so it doesn't go feral.

## Known issues (latent)

Test infra glitches and design characteristics worth recording so
a cold pickup sees them.

- **Z4 perf test does not detect daemon early-death.**
  `crates/dreamvm-acceptance/tests/perf.rs::g3a_cold_start_under_threshold`
  polls the endpoint port until success or `DEADLINE_MS` elapses;
  if the spawned daemon dies before the endpoint binds (panic,
  config error, supervisor cascade), the test hangs to the
  deadline (10s) instead of failing fast. The dropped `SingleDaemon`
  guard cleans up the orphaned child but the test wastes the
  deadline. Fix: poll `daemon.child.try_wait()` alongside the
  port-connect poll; treat an exited child as immediate failure.
  Low priority -- only matters when the daemon regresses, which
  the wider preflight surface usually catches first.

- **`acceptance/` has no README.** Persona 1's adversarial readout
  flagged this. The directory contains a Phoenix project but no
  description of what it proves or how to launch it on DREAM
  outside `just acceptance`. Closed in this session with a
  minimal README; cross-ref `acceptance/README.md`.



- **`Inspect.Reference.inspect/2` raises ArgumentError under
  the Phoenix logger crash translator -- TWO FIXES APPLIED,
  ROOT CAUSE STILL ELSEWHERE.** First fix: `ref/pid/port_to_list`
  emit OTP-shape (`0` in node slot). Second fix: moved to
  process-BIFs so the local check reads the live local node
  atom from ProcessTable (the sentinel comparison was wrong
  after the `Scheduler::with_node` plumbing landed). Despite
  both, the ArgumentError persists. The failure is either
  upstream of the BIF (a different invocation path, a
  non-Reference value hitting the same handler via a
  protocol-dispatch oddity) or downstream
  (`IO.iodata_to_binary` rejecting subtle data). Next
  investigation: env-gate a tracer at `bif_ref_to_list_proc`
  entry to log what gets passed -- if the impl is never called
  for the failing refs, the dispatch is going somewhere else.

- **`trap-driver task aborted on listener-close` is silent in
  trace.** When `tls_listener_close` (or any other listener
  teardown path) drops the listener `Mutex`, the parked
  `inner.lock().await -> l.accept().await` futures in sibling
  acceptor traps panic or get dropped; their `tx` senders die;
  the trap drain sees `TryRecvError::Disconnected`. Phase 6.3's
  new `dreamvm-trap-drain owner=... -> DISCONNECTED` trace line
  exposes the count, but the cause (which listener closed?
  which supervisor cascaded?) is still inferred. A pid-keyed
  "which listener close triggered this" log would close the
  loop. Pre-condition for catching "concurrent shutdown vs.
  in-flight handshake" races cleanly.

- **Phoenix-layer broadcast wedge -- CLOSED** by commit
  `340b001`. Four substrate bugs fixed:
  1. SEND_SENDER pid lookup miss on EPMD-stamped creation.
     `strip_creation()` mirrors OTP `erts_pid2proc` (internal
     pids ignore creation for slot-key lookup).
  2. `erlang:monitor(process, RemotePid)` fell through to
     `is_alive()` on local table -> immediate `noproc` DOWN ->
     pg perpetual add/remove. Skip `is_alive` for remote pids;
     dist-process-monitor signal deferred.
  3. `{const, Value}` unsupported in match spec compile path
     -> Phoenix.Tracker.State guards raised badarg ->
     Tracker.Shard restart-stormed presence_diffs ahead of
     `{:bump, 1}`. `compile_expr` recognises `{const, V}` as
     `Expr::Literal(V)` per OTP `dmc_expr`.
  4. `DREAMVM_TRACE_ETS_PG` durable diagnostic infra (mirrors
     `DREAMVM_TRACE_PG_PAYLOAD` shape; env-gated trace on
     `shim_insert_2` / `shim_lookup_2` / `shim_lookup_element_
     3` / `_4`). Primary diagnostic for all four bugs.

  `g1b_pubsub_broadcast_crosses_nodes` un-ignored and green.
  See `340b001` commit message for full attribution.

- **Scheduler ghost-pid: skip-instead-of-panic.** When
  `remove_task` runs ahead of a pending wake (multi-daemon
  signal race), a pid stays in `PriorityQueue` with no backing
  Task. The prior code panicked on the "scheduler invariant"
  message; closed this session by converting to skip-and-
  redequeue. The proper fix is to scrub the run queue at
  `remove_task` time (PriorityQueue currently has no remove-
  by-pid op); skip works today because a dead pid in the queue
  is an OTP-faithful no-op for scheduling.

- **`Pool::wake` can double-enqueue a pid.** `PriorityQueue::
  enqueue` is `push_back` with no dedup, and `Pool::wake` only
  checks task existence, not queue membership. Two signals
  landing on the same Waiting process in quick succession,
  where each path flips status Waiting->Runnable and pushes
  to `pending_wakeups` before the drain runs, would queue the
  pid twice. The ghost-pid skip above absorbs the symptom; the
  proper fix is queue-membership tracking (a `HashSet<ErlPid>`
  beside the queue, or a per-task `in_queue` bool checked by
  `wake`). Latent today because the status flip is gated by
  the `== Waiting` check (a single signal flips to Runnable
  then subsequent signals see Runnable and skip the push).
  Promote when a double-enqueue is observed.

- **`erlang:node/0` returns hardcoded `nonode@nohost` -- CLOSED**
  by this session's `Scheduler::with_node` plumbing.

- **OTP `unlink/1` is async (Signal::Unlink + UnlinkAck);
  DREAM is sync.** `bif_unlink` calls `table.unlink(caller,
  target)` synchronously, removing the link from both sides
  before returning. OTP queues a `Signal::Unlink` and waits
  for the acknowledgement. The sync path is simpler and
  passes every test we have today; the divergence is a latent
  BEAM-compat note. Real-OTP code that relies on the async
  window (e.g. testing for race conditions in supervisor
  shutdown) would observe the difference. Open question on
  whether this needs aligning before v1.0.

- **`dreamvm-exit-to` trace covers link prop + exit/2; kill
  signals from supervisor shutdown still uncovered.**
  `DREAMVM_TRACE_EXIT_TO=name` fires in
  `ProcessTable::exit_process` when iterating `proc.links`
  AND in `bif_exit_2` (`do_exit_2` in
  `dreamvm-bif-erlang/src/process.rs`). It does NOT cover
  supervisor-shutdown kill signals. Extending to cover all
  signal-based exits would close the diagnostic gap. Low
  effort; defer until
  the next round of substrate diagnostics work.

- **`BEAM_INTERP_STACK_SIZE = 32 MiB` is empirical, not
  justified.** Five call sites (tokio runtime worker, daemon
  scheduler thread, three test probes) reference this single
  `dreamvm-sched::BEAM_INTERP_STACK_SIZE` constant (extracted
  this session). 32 MiB was chosen because debug builds
  overflow at 16 MiB on the LiveView mount path; it might be
  too generous, or too tight for a deeper Phoenix request.
  When apply_fun trap+resume substrate lands the constant
  becomes deletable; until then a periodic perf-pass should
  measure actual worst-case stack depth so the number is
  evidence-backed.

- **`ProcessTable::deliver_external` pushes to `pending_wakeups`
  unconditionally.** The helper enqueues the wakeup whether the
  target is `Waiting` (parked, status-flipped to `Runnable`
  here), `Running` (already in slot, will get its wake via the
  in-slot `ctx.wakeups` path), or `Runnable` (already on the run
  queue). The unconditional push amplifies the `Pool::wake`
  double-enqueue concern already in this doc -- if the target
  is Runnable / Running, the wakeup is wasted (the scheduler
  dequeues, finds nothing new to do, re-parks). Today the cost
  is wasted slots, not correctness. A clean fix bundles with
  the queue-membership tracking for `Pool::wake`; the same
  `HashSet<ErlPid>` would gate `deliver_external`'s push too.

- **`prim_tty:load/0` NIF-stub error storm at every daemon
  boot.** `standard_error_sup` cascades `gen_server:terminate`
  6+ times on each daemon's boot because `prim_tty:load/0`
  calls `erlang:load_nif/2`, which is a NIF stub in DREAM and
  raises `undefined`. The supervisor restart logic eventually
  gives up and the boot proceeds (the test setup uses
  `nouser`, so the failing TTY sub-tree is non-load-bearing),
  but the log noise blindfolds any real boot-time crash
  diagnostic. Two fixes possible: (a) stub `erlang:load_nif/2`
  for `prim_tty` to return `ok` (the NIF is for line-editing
  which DREAM doesn't need; the stub is acceptably
  load-bearing wrong); (b) wire the supervision tree to drop
  `prim_tty` / `standard_error` from the default child set
  when no user driver is configured. (a) is one-line and
  closes the noise.

- **`Inspect.Reference.inspect/2` ArgumentError persists across
  both `ref_to_list` fixes.** First fix shaped the output as
  OTP `#Ref<0.id0.id1...>`; second fix moved the trio to
  process-BIFs so the local-vs-remote test reads the live local
  node atom from ProcessTable (the prior sentinel comparison
  was wrong post-`Scheduler::with_node`). Unit tests pass for
  all paths. Yet the runtime ArgumentError keeps appearing
  under the Phoenix logger crash translator. Either the BIF
  isn't being called for the failing values (Elixir-side
  protocol-dispatch oddity, or inline expansion of
  `:erlang.ref_to_list/1` in some hot path), or
  `IO.iodata_to_binary` rejects something subtle in `rest`
  (charlist contains a non-codepoint integer? a nested list?).
  Next: env-gate a tracer at `bif_ref_to_list_proc` entry
  during a failing test run to confirm dispatch.

- **Inspect.Algebra / Macro.inspect_atom recursion bombs the
  debug-test stack.** Worked around in
  `phase6_endpoint_bind{,_https}.rs` by running BootExecutor
  on a 32 MiB scoped thread (release builds collapse frames
  enough to fit in 8 MiB). The proper fix is `apply_fun`
  trap+resume per the substrate cleanups; until then, future
  Phase 6.x tests will repeat the workaround. Worth noting
  in the test-author rubric.

- **`y_stack` latent slots are never freed pre-process-
  termination.** The y_top watermark refactor keeps slots above
  `y_top` in the underlying `Vec<Term>` so an inner-catch shrink
  followed by an outer-catch fire restores the pre-shrink values.
  GC roots include `y_stack[..max(y_top, max_catch_depth)]`, so
  latent slots may stay rooted for the life of a covering catch
  frame; once all such catches pop the slots are eligible but
  still NOT physically truncated until process termination. For
  typical processes this is bounded by the high-water Y-stack
  depth (small); for a long-running process that grows once and
  shrinks, the memory characteristic is "max-seen" not "current."
  Acceptable; flag for future cleanup if a profile shows it.

- **JIT y_stack runs on a separate model.** The interp's `y_top`
  watermark applies only to `ProcessImpl::y_stack`. The JIT's
  per-function execution carries its own `y_regs` / `y_len`
  pointer pair in `dreamvm-jit-cranelift::shims.rs`. The JIT path
  is per-function and does not currently support cross-catch
  unwinding from JIT-compiled code back into JIT-compiled code,
  so the same data-loss class doesn't apply -- but if the JIT ever
  grows that path, the watermark contract needs porting.

- **Bare-`ProcessTable::new` test paths have `export_lookup = None`.**
  The per-Scheduler `ExportRegistry` lives on `ProcessTable` via
  `set_export_lookup`, installed by `Scheduler::new`. Test paths
  that construct a `ProcessTable` directly (`dreamvm-process`'s own
  tests, `dreamvm-cli/cluster_cmd.rs`, distribution-side doctests
  + integration tests) leave `export_lookup` as `None`, so
  `erlang:function_exported/3` returns `false` for any non-builtin
  MFA in those tests even if the module is "loaded". Acceptable for
  now (those paths don't exercise `function_exported/3`), but a
  future test that does will trip the hidden default and look like
  a regression. If the spread grows, plumb a default
  `Arc<ExportRegistry>` into `ProcessTable::new`.

- **`#[bif]` macro `BifEntry` array entries still hand-listed.** The
  shim auto-emission landed this session; `BIF_REGISTRY` /
  `PROCESS_BIF_REGISTRY` entries themselves still need a hand-typed
  `BifEntry { module, function, arity, cost, func }` line per BIF.
  Closing that fully needs `inventory` / `linkme` collection (the
  macro emits `inventory::submit!` per BIF; `BifTable::new` walks
  the distributed-slice instead of the static array). Cross-ref
  the duplicate entry in *Internal cleanup* above.

## v0.5 milestone prep (Phase 6.3 / Phase 7 scheduled work)

Not deferred; scheduled for the milestone gate. These open as
their phase opens. Phase 6.2 closed (HTTPS endpoint bind +
`g1a_endpoint_listens_on_each_node` driving TLS handshake green).

### Phase 6.3 readiness

- **G1b live-endpoint assertions.** Four `#[ignore]`-d tests in
  `crates/dreamvm-acceptance/tests/cluster.rs` flip one at a time
  as the live-endpoint surface comes online: LiveView mount over
  HTTPS, Phoenix.PubSub broadcast (cross-node), Presence diff
  (cross-node), rolling-reload session survival. Phase 6.2 closed
  the TLS handshake (the harness's `tls_client::https_connect`
  now succeeds against any daemon's endpoint); the remaining work
  is the request/response layer above the TLS stream -- HTTP
  routing + WebSocket upgrade for `g1b_liveview_mounts_over_https`,
  pg-backed PubSub delivery + `Phoenix.Presence` diffs for the
  cross-node assertions. Rolling reload sits on top of those.

### Phase 6.3 substrate (in-flight)

The request-handling layer above TLS is a real substrate program,
not a single chunk. Empirical loop instrumented this session:
`crates/dreamvm/tests/phase6_3_liveview_mount.rs` (`#[ignore]`-d)
boots the full Phoenix tree and drives an HTTP GET. Harness
helpers landed: HTTP/1.1 + WebSocket clients over TLS in
`crates/dreamvm-acceptance/tests/harness/tls_client.rs`.

Discovery batch (open):
- **Tokio runtime context for off-thread scheduler drive.** The
  in-process probes that drive `sched.run_one()` from a non-tokio
  thread must call `runtime.handle().enter()` first; otherwise
  every async-BIF trap (`ssl:transport_accept`, `gen_tcp:recv`,
  ...) hits `Handle::try_current() == Err` inside `trap_io` and
  returns badarg. Daemon side gets this for free via
  `runtime.block_on(run_node)`. Document the contract on the test
  helpers; lift into a shared helper if a third probe pulls the
  pattern.
- **Acceptor pool serialises on one mutex.**
  `dreamvm-bif-ssl/src/resource.rs::tls_listener_accept` holds
  `Arc<Mutex<TlsListenerInner>>` across `l.accept().await`. N
  parked acceptors queue on that single mutex. Phase 6.2 fixed
  the deadlock; what remains is whether the queue depth scales
  (Bandit defaults to ~100 acceptors per listener). Trigger:
  characterise under load when the GET path is otherwise green.
- **Plug pipeline / Bandit HTTP/1.1 read loop -- entirely
  untraversed.** Once an acceptor returns the SslSocket, Bandit's
  per-connection process drives the request through the Plug
  pipeline. The BIFs that path needs (`ssl:recv/setopts`,
  `ssl:send`, `Plug.Conn` body io, the router dispatch) are
  largely present but have not been exercised by a real client.
  Each gap that surfaces is a single-chunk fix; iterate against
  the in-process probe.
- **`apply_fun` trap+resume still open.** Bandit / Phoenix hit
  `telemetry:execute/3` at request-entry, plug-stop, channel
  events. Today these are no-op intercepts (handlers silently
  never fire). Watch the in-process probe trace: any test that
  fails because a telemetry-driven handler didn't fire is the
  trigger to land the trap+resume substrate fix.
- **Daemon-vs-probe scheduler-drive divergence (THE current G1b
  cluster-path blocker).** The in-process Phase 6.3 probe drives
  `sched.run_one()` on a `std::thread::spawn`'d thread that calls
  `runtime.handle().enter()`; it returns 200 OK with the rendered
  LiveView HTML reliably. The daemon drives `sched.run_one()`
  inside `runtime.block_on(run_node)` on a tokio worker; the same
  GET against a daemon-spawned cluster returns 0 bytes / times
  out (single-daemon bisection variant
  `g1b_single_daemon_get_returns_liveview_html` reproduces, so it
  is NOT cluster contention). Trace shows the TLS handshake
  completes in ~916us and the trap_io `tx.send` returns Ok, but
  the next `resume_completed_traps` does not pick up the trap
  before the test SIGTERMs the daemon. Fix shape: drive the
  scheduler on a dedicated OS thread; main thread runs
  `runtime.block_on(...)` for dist polling. Substantial because
  `poll_all` also borrows `&mut scheduler`; needs an ownership
  split. See plan.md *Now* + *Up next* for the bisection plan and
  three concrete next-iter candidates.
- **Phoenix.Logger crash-flood under failed requests.** Whenever
  a request fails (e.g. during empirical-loop iters before a BIF
  gap is filled), Phoenix's plug-stop telemetry handler chain
  attempts to log a crash report. The handler chain takes the
  `erlang:raise/3` + `logger:log/3` fan-out path many times per
  failed request, flooding the trace and slowing the loop. Two
  things to chase once `apply_fun` trap+resume lands: (a) the
  handler chain firing too eagerly (a real BEAM-faithful
  characterisation), (b) `error_logger`-side filtering that OTP
  applies under handler-failure that DREAM may not yet honour.
  Investigate as part of the next telemetry-related iter.
- **WebSocket-upgrade surface (g1b test 1's second leg).**
  Bandit accepts the WS upgrade via `ThousandIsland`'s
  upgrade-on-the-same-process pattern. Once GET / works, the WS
  upgrade exercises a few more frame-encode / handler-routing
  paths; each gap is a single-chunk fix.
- **Rolling-reload TOCTOU serialisation seam (g1b test 4).** Local
  `code:load_file` invocations must drain before a cluster prepare
  acks. The D2/D3 2PC machinery exists; the per-node serialisation
  point against in-flight local loads does not. Build alongside
  the test 4 assertion; do not start before test 1 is green.

- **Deferred crypto surface (low priority post-6.2).** The full
  crypto BIF lift the original 6.2 brief sketched
  (`crypto_one_time_aead/{6,7}`, `crypto:generate_key/{2,3}` +
  `compute_key/4`, ECDSA `sign/verify`, `hkdf_extract/expand`, and
  the X.509 / `public_key` chain) turned out NOT to be needed once
  we shimmed `ssl:listen/2` + `ssl:sockname/1` natively over
  rustls and advertised the minimum-credible `crypto:supports/*`
  proplist: the crypto math itself runs inside rustls, not BEAM.
  Re-open if a real `.beam` user-module path drives a code path
  that calls `crypto:crypto_one_time_aead` etc. directly
  (application-level encryption, not TLS). RustCrypto crates
  (`aes-gcm`, `chacha20poly1305`, `p256`, `x25519-dalek`,
  `ecdsa`, `hkdf`, `x509-parser`) remain the natural backing.

### Phase 7 prep

- **Cold-start benchmark harness for Z4 perf.** Z4 gates the tag
  on `<100ms cold start`. Spawn one `dreamvm-cli daemon`, time
  until the HTTPS endpoint accepts a connection, report the
  duration. Measure the release binary, not `cargo run`.

- **Z4 perf workload definition for `<=1.5x C BEAM`.** Per
  `~/projects/dreamvm-docs/roadmap/discussion.md`: Phoenix-stack
  workload. Counter + PubSub broadcast is one candidate;
  `n_clients * m_messages` synthetic is another. Decide before
  Z4 opens so the comparison is reproducible.

- **G2 smoke-persona scripts.** Phoenix dev adopting DREAM;
  embedded operator deploying a daemon; evaluator reading docs
  cold. Land the prompts before Z5 readiness walks.

- **Quality tail (task IDs from earlier task-list):** pg churn
  hardening (#59), K1 robustness follow-ups (#62), match-spec
  `==` loose-equality verify/fix (#64), pdict-through-HO-BIF
  visibility (#69), async-IO delivery hardening (#35).

- **Next bif-gap-sweep batch.** The previous round
  (`float_to_binary` family, `binary_to_integer`) landed; re-run
  the sweep against the Phase 6.3 empirical-loop trace to surface
  the next BIF cliff (Phoenix request handlers + LiveView channel
  handlers are the next code paths to characterise).

## Post-v0.5 doc gaps from G2 personas

Surfaced by the Z5 readiness walk's adversarial persona pass
(`docs/process/v0.5-readiness-walk.md`).  Personas 1 (Phoenix dev)
and 2 (SRE/operator) evaluated against external-adopter goals
which are NOT v0.5's stated audience; their findings are real
load-bearing gaps for v0.6+ when the 1.0-eligibility trigger
matures.  Persona 3 (evaluator) returned READY on the v0.5
audience; its two AMBIGUOUS findings (Comparable-to-alt-BEAMs,
Roadmap precision) close at v0.5 tag and with a small comparison-
table writeup respectively.

**Trigger to promote any of these from queued to active:** the
first external-consumer engagement (the 1.0 trigger per ADR 0007),
OR a v0.6 docs sprint that prioritises external adopter UX.

- **`mix release` -> DREAM runtime story.**  How does an Elixir
  team point their existing release flow at DREAM?  Needed: a
  walk-through covering ERTS_BIN/ROOTDIR swap, `bin/<app>` script
  replacement, `vm.args`/`rel/env.sh` flag translation table,
  whether `+S`/`+P`/`+K`/`-name`/`-setcookie` work verbatim.
  Source: Persona 1.
- **`dream.toml` schema reference.**  ADR 0011's example showed
  `[boot] controller`; ADR 0012 removed it; there is no current
  consolidated reference for what `dream.toml` accepts today.
  Needed: a schema doc covering every section + key + default +
  legal value range.  Source: Persona 2.
- **Deploy guide.**  systemd unit + k8s manifest examples,
  foreground/signal/exit-code contract, pidfile/working-dir/log-
  destination defaults, restart-on-crash story.  Source:
  Persona 2.
- **Operator observability surface.**  Today `DREAMVM_TRACE_*`
  env vars are the only knobs and they are developer-facing.
  Needed: a `/metrics` endpoint (or scrape-shape equivalent)
  with process count, MQ depth, dist-link health; a structured
  log to journald; a `:observer_cli`-shape introspection path.
  Cross-ref: backlog *Substrate architecture cleanups* "Adopt
  the `tracing` crate" item is the substrate foundation.  Source:
  Persona 2.
- **Diagnostic runbook.**  "Daemon is wedged" -> which knob to
  read first?  Today the answer is "consult the substrate trace
  catalogue"; an operator-facing first-look runbook is missing.
  Source: Persona 2.
- **BEAM-compat coverage matrix.**  Persona 1 could not tell from
  the v0.5-tag-facing docs whether their Phoenix app boots today.
  Needed: a matrix of stdlib + Phoenix-stack module coverage with
  per-module status (faithful / stubbed / unimplemented).
  Source: Persona 1.
- **Alt-BEAM comparison table.**  Persona 3 (the evaluator)
  noted that DREAM's overview dismisses Lumen/Erjang as "stalled"
  but does not characterise Lumen's MLIR/AOT vs DREAM's
  Cranelift JIT, nor GleamVM/Caramel.  A short table (~half page)
  comparing architectural choices closes this.  Source: Persona 3.
- **`acceptance/` README.**  The acceptance app directory has
  no README explaining how it is launched on DREAM, what it
  proves, or how to extend it.  A short README covering the
  Counter + PubSub + Presence assertions + run instructions
  closes this.  Source: Persona 1.
- **CONTRIBUTING + community surface.**  No issue tracker link,
  contributor guide, security contact, or maintainer-response
  SLA.  Trigger: external interest, which the 1.0 trigger names
  as the gate.  Source: Persona 1.
- **`dreamvm-cli --help` reference doc.**  CLI flag inventory
  with semantics + examples; today only `--help` itself is the
  reference.  Source: Persona 2.
- **Real measured v0.4 perf posture.**  Persona 3 noted that the
  v0.5 perf target ("within 1.5x of C BEAM on the cluster
  benchmark, <100ms cold start") has no published methodology
  or v0.4 baseline.  The cold-start harness (#57) is the first
  numbered measurement; the throughput half lands when the
  companion script does.  Until then "competitive by v0.5" is
  not citable for an academic survey.  Source: Persona 3.

## v0.6+ (out of v0.5 scope)

Genuine v0.6+ work per `docs/design/02-roadmap.md`. Named here so a
cold pickup knows it exists.

- **Tier 2 JIT + ThroughputPolicy.** Headline is functional; the
  LiveView workload is IO/latency-bound. Measure on Tier 1 /
  LatencyPolicy; revisit on a real miss.
- **X-register file scale** (NaN-boxing / tagged pointer rep) and
  **true multi-scheduler execution.** v0.5 is single-scheduler +
  K1 trapping; multi-core matters for the perf number, not the
  gate.
- `erlang:error/3` EEP-54 (stacktrace enrichment).
- Dist malformed-peer-reason validation (multi-tenant).
- Send-to-registered-port delivery.
- Remote-process stacktrace.
- `binary_to_term [safe]` (multi-tenant).
- Port serialization (V4_PORT_EXT).
- `phash2` for funs / resources.
- `Signal::Down` producer.
- `io:format` `~p` / `~g` + group-leader polish.
- **Multi-tenant hardening** per `~/projects/dreamvm-docs/multi-
  tenant-security/`: per-tenant resource limits, sandbox primitives,
  trust-model migration from per-crate-tier to runtime-enforced.

## Methodology / cross-session observations

Not work items; design lessons that should bias future decisions.

- **Intercept-shadows-real-code is a recurring design debt
  pattern.** Each new BIF intercept should declare its
  trigger-to-remove in the comment ("remove when math:* lands");
  each intercept-removal should measure that the boot stays green
  AFTER removal, not just before.

- **Intercepts can mask MISSING FIXTURES, not just substrate
  gaps.** Two cases this session were resolved this way: (1)
  dropping the `maps:fold/3` HO intercept surfaced what looked
  like a `gen_server:terminate/9` undef on the supervisor
  termination path, but the real cause was that
  `build_supervisor_vm` didn't preload `otp/maps.beam` -- the
  intercept hid the missing fixture. (2) The native logger BIFs
  hid the same gap for several OTP behaviour modules. **Rule:**
  before deferring an intercept removal as "blocked on
  substantial substrate work," try the removal against a test
  VM that has the OTP modules the intercept would otherwise
  call preloaded. Cheaper than profiling, often dispositive.

- **Parallel worktree dispatch needs a shared base commit.** Six
  worktree agents ran in parallel this session; each agent's
  worktree was forked from an outdated base (`1d78301`, which
  predated this session's backlog rewrite + Term::Drop work). Net
  effect: every cherry-pick into main hit a backlog.md conflict
  (six conflicts, all the same shape: agent had old backlog
  structure, HEAD had reorganised structure). Every cherry-pick
  also needed me to re-fix new `match X.0 {` partial-move sites
  the agent introduced. **For next parallel push:** rebase each
  worktree onto the current main HEAD before dispatching so the
  agents start from the same base as their target merge point.
  Run the Agent tool's `isolation: "worktree"` AFTER any
  refactor that touches many files is on main, not before.

- **Math agent went rogue.** The math:erf/erfc agent decided to
  `cd /home/devuser/projects/dreamvm` (main checkout) instead of
  its assigned worktree, landed its commit directly on main, and
  stashed the in-flight init_args agent's working-tree WIP to
  unblock its own build. Worked out (no lost work; clean commit),
  but the worktree-isolation contract is moot when agents
  unilaterally cd out of it. **Mitigation idea:** prompts should
  explicitly forbid `cd`-ing out of the worktree, OR the
  worktree should be set up with an env var the agent's prompt
  surfaces and re-checks before each Bash call.

- **Backlog grooming was happening in-place** (entries marked DONE
  but not deleted), turning the doc into a graveyard. Rule going
  forward: when an entry is done, delete it -- the git log is the
  history. This pass collapsed ~17 DONE-in-place entries.

- **"No internal consumer yet" is not a valid deferral reason for
  BEAM-compat behaviour.** Per `scope-and-completeness.md`: the
  audience is `.beam` files compiled by real Erlang / Elixir /
  Gleam, not DREAM's own roadmap. Watch for this anti-pattern
  reappearing.

- **Sync `Handle::block_on` in a BIF body is a substrate smell.**
  It blocks the scheduler thread for the duration of the async
  call, freezing every other BEAM process -- the exact thing
  trap+resume exists to avoid. Phase 6.3 surfaced this at
  scheduler-thread-placement; the deeper fix is to delete the
  pattern entirely. For sync syscalls, use `std::net` types; for
  genuine async, use `trap_io`. Watch for new BIFs accreting
  this pattern. See *Substrate architecture cleanups* above.

- **Substrate-decision-time smoke tests are underused.**
  `docs/process/smoke-test-discipline.md` is treated as
  milestone-only. Apply it to substrate refactors too: "if I
  move trap state onto Process, what does a Phoenix-dev persona
  see differently?" Pulls subtle UX/operator concerns up
  earlier than the empirical loop does.

- **Single-scheduler assumptions accrete silently.** Each
  substrate refactor today (global trap registry, thread-local
  `pending_trap`, single `current_pid`) bakes in a single-
  scheduler invariant. By v0.6 the cost of unwinding them is
  larger than the cost of designing for multi-scheduler from
  the start. Bias the simpler refactor that way.

- **Test-fixture identity must be cluster-unique, not VM-unique.**
  Phase 6.3 presence assertion failed because PageLive's user_id
  was `user-#{System.unique_integer([:positive])}` -- per-VM
  unique starts at the same integer on every daemon, so n1 and
  n3 produced the same key and Presence.merge collapsed them.
  Any test-fixture identity that crosses node boundaries must
  include `node()` or `System.system_time/1` to be globally
  unique. Sweep fixtures for the pattern; document in any new
  test-author rubric.

- **LV `handle_info` for `Phoenix.Socket.Broadcast` suppresses
  the channel auto-forward to WS.** When a LV intercepts a
  broadcast event (e.g. `def handle_info(%Phoenix.Socket.
  Broadcast{event: "presence_diff"}, _)`), the channel's
  fastlane registry entry is bypassed and the LV must push to
  WS via re-render or `Phoenix.LiveView.push_event/3`. The
  Phase 6.3 presence test originally asserted on `"presence_
  diff"` / `"\"joins\""` substrings expecting the auto-forward
  shape -- they never appeared because the LV consumed the
  broadcast. Cross-node assertion targets in LV tests should
  be the *rendered diff content* (changed assigns surfaced in
  the LV HTML), not the underlying Phoenix.Socket.Broadcast
  shape.

- **Bad-BIF-in-supervised-process cascade is a real diagnostic
  trap.** The Phase 6.3 broadcast wedge surfaced as "n1's WS
  is silent for 60+s" -- because Tracker.Shard restart-
  stormed (60+ restarts in 30s) on every cross-node heartbeat
  due to `{const, V}` match-spec gap raising badarg. The
  storm starved the WS write loop. Symptom looked like dist
  delivery breakage; root cause was 3-4 layers up in the
  supervision tree. **Rule:** when WS / response-path latency
  is the visible symptom and the dist layer traces clean,
  search the daemon log for repeated `[error]` from
  gen_server termination or `:DOWN` / `restart_loop` patterns
  in the trace before assuming substrate.

- **Match-spec gaps surface as restart-loop crashes, not as
  loud BIF failures.** OTP code that uses ets:select inside a
  gen_server's hot path crashes the gen_server on missing
  match-spec primitives; the supervisor restarts it; the next
  heartbeat / message triggers the same crash. The crash log
  is rate-limited by `[error] Failure while translating
  Erlang's logger event` blindfolds (see Inspect.Reference
  ArgumentError). Diagnostic: a clean `DREAMVM_TRACE_ETS_PG`
  on `shim_lookup` paired with the absence of
  matching `ets:select` returns identifies the gap quickly.

## Standing background threads

Ongoing context for a cold pickup; each awaits a forcing function.

- **Phase 3-5 empirical loop.** The probe at
  `crates/dreamvm/tests/phase{3,4,5}_*_boot.rs` drives the OTP /
  Elixir / Phoenix application tree. Phase 5 closed on the regular
  gate. Phase 6 probe (G1b) is the next.

- **Erly drift watch.** `../erly` changes under us; build breaks on
  upstream API drift are expected -- accommodate minimally on the
  dreamvm side, do not fix erly, route genuine erly concerns to
  the erly workspace.

- **North star (post-v0.5).** Pure-Rust single-binary DREAM =
  erly's OTP-service hosts (on the `NodeSubstrate` seam) + DREAM's
  VM substrate. The Rust OTP services
  (supervisor / gen_server / `application_controller`) converge
  into erly over time. See ADR 0011, `docs/stewardship/
  erly-boundary.md`, `docs/crates/dreamvm-node-substrate.md`.
