# `dreamvm-sched` god-object decomposition

How the 8063-line `Scheduler` struct is broken into `Scheduler` (run
loop) + `Environment` (VM state) + `ControllerSet` (OTP services), in
phased commits, such that the multi-scheduler substrate (threaded pool,
multi-pool, work-stealing) can land without re-touching the run-loop
core.

Status: design accepted, Phase 1 in flight. Phases 2-5 queued.

## Why this decomposition exists

`crates/dreamvm-sched/src/lib.rs` is 8063 lines and `Scheduler` holds
26 fields spanning four unrelated concerns:

- the **run loop**: `pool`, `table`, BIF tables, dispatch, the slot
  budget logic, signal/timer/dist-inbox draining;
- the **VM environment**: `atom_table`, `code_path`, `code_server`,
  `module_table`, `export_registry`, `bif_table`, `ets_registry`,
  `persistent_term_table`, `vm_registries`, `socket_delivery_registry`,
  `async_bif_vm_state`, `init_args`, `boot_mode`, `dist_buf_busy_limit`;
- the **OTP services**: `application_controller`, the embedded boot
  fixtures (`dreamvm_app_master`, `dreamvm_boot_driver`,
  `dreamvm_dist_ac`, `dreamvm_log_handler`, `dreamvm_user_io`), the
  `BootExecutor`'s driver-loop;
- the **I/O glue**: `port_table`, `dist_inbox_tx`/`_rx`/`_notify`,
  `pending_dist_replies`, `pending_halt`.

Multi-scheduler execution -- the v0.6 perf-parity gate -- needs to
share the *environment* (atoms, code, ETS, persistent terms) across
several `Scheduler`s while each scheduler owns its own pool, table,
and inbox. Today every cross-scheduler value sits in fields that the
run-loop methods reach for via `self.x` directly; without the seam,
"share the atom table" turns into a dozen `pub` accessors and a
refactor in every call site. With an `Arc<Environment>` field, the
sharing is one line.

Likewise, `ControllerSet` separates the OTP-service surface (AC + boot
executor + preloaded fixtures + the kernel-shutdown hook plumbing) from
the run loop so a future ADR that reshapes the OTP boot path (or
re-introduces a Rust-AC variant per ADR 0011 amendments) does not need
to touch run-loop code.

The backlog entry that triggered this is:

> Split `Scheduler` from VM environment. God-object holds run loop +
> application controller + code server + module table + ets registry
> + atom table + BIF tables. Decompose into `Scheduler` (run loop) +
> `Environment` (code/atoms/modules/ets) + `ControllerSet` (OTP
> services). Land **before** multi-scheduler -- it will lock more state
> than it should without this decomposition.

## Current state (June 2026)

```
crates/dreamvm-sched/src/
├── lib.rs                        8063 lines
│   ├── pub struct Scheduler      26 fields
│   ├── impl Scheduler            ~70 methods (run_one, run, run_entry,
│   │                              spawn, ensure_module_loaded,
│   │                              apply_dist_events, drain_*,
│   │                              deliver_*, application_env_mut, ...)
│   ├── embedded fixtures         5 preloaded `.beam`s (app_master,
│   │                              boot_driver, dist_ac, log_handler,
│   │                              user_io) + OnceLock parse caches
│   └── 30+ tests                 mostly run-loop semantics
├── application_controller.rs     2511 lines (AC state + AC-Bif dispatch)
├── boot_executor.rs              657 lines (BootExecutor driver loop)
├── pool.rs                       364 lines (Pool<P>)
├── queue.rs                      548 lines (PriorityQueue)
└── task.rs                       102 lines (Task<P>)
```

External callers of `Scheduler`:
- `dreamvm-cli` / daemon: `Scheduler::with_node`, `set_init_args`,
  `register_module`, `code_path_mut`, `application_env_mut`,
  `dist_inbox_sender`, `dist_inbox_notify`, `vm_registries`,
  `set_dist_buf_busy_limit`, `set_boot_mode`,
  `init_otp_logger_ets`, `init_otp_ac_tab_ets`, `run`, `run_entry`,
  `process_table`, `port_table_mut`.
- `dreamvm` (top-level VM): `register_module`, `run_scheduled`.
- `dreamvm-bif-*`: nothing direct -- BIFs reach the environment via
  `ProcessBifCtx` (the per-slot context constructed inside `run_one`).
- Test code: `process_table`, `process_count`, `persistent_term_table`.

The `ProcessBifCtx` already centralises the per-slot view of the VM
state (atom table, ETS registry, module table, persistent terms, ...).
The decomposition lines up with what `ProcessBifCtx` already
materialises every slot.

## Target shape

```
crates/dreamvm-sched/src/
├── lib.rs                        ~500 lines
│   ├── pub struct Scheduler {
│   │       pool: Pool<LatencyPolicy>,
│   │       table: ProcessTable,
│   │       env: Arc<Environment>,           // shared across schedulers
│   │       controllers: ControllerSet,      // per-scheduler at v0.6
│   │       io: SchedulerIo,                 // dist inbox, port table,
│   │   }                                    //   pending halt/replies
│   └── re-exports of Environment, ControllerSet, BootExecutor, etc.
├── environment.rs                ~400 lines
│   └── pub struct Environment {
│           atom_table: Arc<AtomTable>,
│           bif_table: BifTable,
│           process_bif_table: ProcessBifTable,
│           lists_ho_bif_table: ListsHoBifTable,
│           maps_ho_bif_table: MapsHoBifTable,
│           ets_bif_table: EtsBifTable,
│           ets_ho_bif_table: EtsHoBifTable,
│           ets_registry: Mutex<EtsRegistry>,        // multi-sched: locked
│           module_registry: Mutex<ModuleRegistry>,  // module_table +
│                                                    //   export_registry
│           code_server: Mutex<CodeServer>,
│           code_path: Mutex<CodePath>,
│           persistent_term_table: Arc<PtTable>,
│           vm_registries: Arc<VmRegistries>,
│           socket_delivery_registry: Arc<SocketDeliveryRegistry>,
│           async_bif_vm_state: Arc<AsyncBifVmState>,
│           init_args: Mutex<InitArgs>,
│           boot_mode: AtomicCell<BootMode>,
│           dist_buf_busy_limit: AtomicU64,
│       }
├── controllers/                  the OTP-services subsystem
│   ├── mod.rs                    pub struct ControllerSet { ac, fixtures }
│   ├── application.rs            ApplicationController (moved from
│   │                              application_controller.rs, no rename)
│   ├── boot_executor.rs          BootExecutor (moved)
│   └── fixtures.rs               preloaded `.beam`s + OnceLock caches
│                                  (moved out of lib.rs)
├── run_loop/                     the scheduler's hot path
│   ├── mod.rs                    Scheduler::run_one, run, run_entry
│   ├── drain.rs                  drain_dist_inbox, drain_spawn_intents,
│   │                              deliver_async_io_messages,
│   │                              resume_completed_traps,
│   │                              drain_table_signal_wakeups
│   ├── exit_policy.rs            apply_app_master_exit_policy,
│   │                              deliver_node_teardown, exit-trace
│   │                              emission
│   └── module_load.rs            ensure_module_loaded,
│                                  run_on_load_for_module (the
│                                  on-demand loader)
├── io.rs                         pub struct SchedulerIo {
│                                  port_table, dist_inbox_tx/rx/notify,
│                                  pending_dist_replies, pending_halt
│                                 }
├── pool.rs                       (unchanged)
├── queue.rs                      (unchanged)
└── task.rs                       (unchanged)
```

`lib.rs` shrinks from ~8000 to ~500 lines. The run-loop is in
`run_loop/`, the environment is one struct shareable across schedulers,
and the OTP services are factored out so a future Rust-AC revival or
boot-protocol rework lands in `controllers/` only.

## Phase breakdown

Five phases, each landing as one or more commits. Each phase passes
`just gate` standalone; the test suite stays green throughout.

### Phase 1: `ModuleRegistry` extraction (this session)

The smallest non-trivial seam: extract `{module_table, export_registry}`
into a `ModuleRegistry` struct in `module_registry.rs`. These two
fields are the cross-module dispatch + `function_exported/3` answer-set
respectively; they are always paired in `preload_embedded_modules` and
`register_module`. Eight internal `self.X` references in `lib.rs`
become `self.modules.X`. No public API change; tests stay green.

Why this first: it is the minimum viable seam. It proves the pattern
(extract a cohesive sub-struct, route `self.X` through `self.field.X`)
without touching the run loop, without moving any heavy code into new
files, and without changing the construction order in `build()`. Phase
2 follows the same pattern at higher scope.

DoD: `cargo test -p dreamvm-sched` passes; `module_registry.rs` exists
with `pub struct ModuleRegistry`; `lib.rs` references it via
`self.modules`; `Scheduler::module_table()` accessor delegates.
Acceptance: `just gate` green.

Single commit: `refactor(sched): extract ModuleRegistry from Scheduler`.

### Phase 2: fixtures + boot-fixture preload into `controllers/fixtures.rs`

Move the five embedded-`.beam` constants + their `OnceLock` parse
caches + `preload_embedded_modules` + the `*_repr()` helpers out of
`lib.rs` into `controllers/fixtures.rs`. These are ~250 lines of
self-contained code; `lib.rs::build()` calls one `preload_dream_fixtures()`
function instead of inlining the fixture list.

Why second: pure code-move, zero state-coupling change, zero borrow
churn. Brings `lib.rs` under 7800 lines and creates the `controllers/`
directory the next phases populate.

DoD: `lib.rs` no longer mentions `APP_MASTER_BEAM` etc. by name;
`controllers/fixtures.rs` owns them. Tests green.

Single commit: `refactor(sched): move embedded fixtures into controllers/fixtures.rs`.

### Phase 3: `Environment` struct introduction

Introduce `pub struct Environment` in `environment.rs`. Move the
following fields off `Scheduler` and into `env: Environment`:

- `atom_table`, `bif_table`, `process_bif_table`,
  `lists_ho_bif_table`, `maps_ho_bif_table`, `ets_bif_table`,
  `ets_ho_bif_table` (the BIF tables);
- `ets_registry`;
- `modules` (the Phase 1 `ModuleRegistry`);
- `code_server`, `code_path`;
- `persistent_term_table`, `vm_registries`,
  `socket_delivery_registry`, `async_bif_vm_state`;
- `init_args`, `boot_mode`, `dist_buf_busy_limit`.

At Phase 3, `Environment` is owned directly (no `Arc`, no `Mutex` --
single-scheduler semantics unchanged). Every `self.X` reference in
`lib.rs` becomes `self.env.X`. Public accessors (`atom_table()`,
`code_path()`, `ets_registry_mut()`, ...) delegate one level.

Why third: requires Phase 1 + 2 to be done so the move is mostly
field-renames; the run-loop methods are still inline in `lib.rs` (only
their field accessors change). This is the largest single mechanical
commit -- ~150 LOC churn across the file -- but every line is a
predictable `self.X` -> `self.env.X` rewrite.

DoD: `pub struct Environment` exists; `Scheduler` carries one
`env: Environment` field plus the run-loop-only fields (`pool`,
`table`, controllers, io); accessors delegate; tests green.

Risk: the `application_env_mut(&mut self) -> (&mut AC, &mut EtsRegistry)`
split borrow. Solution: `application_env_mut` becomes
`(&mut self.controllers.ac, &mut self.env.ets_registry)`. The borrow
checker is happy because the two reach into disjoint fields.

Single commit: `refactor(sched): bundle VM state into Environment`.

### Phase 4: `ControllerSet` + module relocation

Introduce `pub struct ControllerSet` in `controllers/mod.rs`. Move
`application_controller` off `Scheduler` and into `controllers: ControllerSet`.
At the same time, move `application_controller.rs` -> `controllers/application.rs`
and `boot_executor.rs` -> `controllers/boot_executor.rs` (the latter
already only depends on the `Scheduler` public API surface, so no
internal-coupling churn).

`Scheduler` field set at end of Phase 4:

```
pub struct Scheduler {
    pool: Pool<LatencyPolicy>,
    table: ProcessTable,
    env: Environment,
    controllers: ControllerSet,
    io: SchedulerIo,
}
```

The `kernel-shutdown-hooks` path (`apply_kernel_shutdown_hooks`) stays
on `Scheduler` because it walks `table` + `pool` + `controllers`; it is
a run-loop method that *uses* `ControllerSet`, not a method of it.

DoD: `crates/dreamvm-sched/src/application_controller.rs` no longer
exists; `controllers/{application,boot_executor,fixtures,mod}.rs` do;
tests green.

Single commit: `refactor(sched): extract ControllerSet`.

### Phase 5: `SchedulerIo` + run-loop module split

Final shape pass. Introduce `pub struct SchedulerIo` for the I/O glue
(`port_table`, `dist_inbox_*`, `pending_dist_replies`, `pending_halt`).
Split the run-loop methods out of `lib.rs` into `run_loop/{mod,drain,
exit_policy,module_load}.rs` as `impl Scheduler` blocks across files.

This is the bulk file-move: `run_one`, `run`, `run_entry`,
`apply_dist_events`, the drain helpers, the on-demand loader. Each
moved method is unchanged; only its containing file is new. `lib.rs`
drops to ~500 lines (struct definition, `build()`, the simple accessors
and the `pub use` re-exports).

DoD: `lib.rs` <= 600 lines; `run_loop/` exists; every test passes
unchanged; `just preflight` green.

Single commit (large mechanical diff): `refactor(sched): split run loop into run_loop/ submodules`.

### After Phase 5: multi-scheduler can land

With `Environment` factored, the multi-scheduler change is the
narrowly-scoped diff it should be:

- Wrap `Environment`'s mutable interior fields in the appropriate
  synchronisation primitives (`Mutex` for the registries, `AtomicU64`
  for the busy limit, `AtomicCell<BootMode>`).
- Change `Scheduler::env: Environment` to `env: Arc<Environment>`.
- Spawn N schedulers in N OS threads, each cloning the `Arc`.

None of that diff touches the run loop, the AC, or the boot machinery
-- which is the whole point of doing the decomposition first.

## Migration strategy

- One commit per phase. Each commit is independently revertable.
- `just gate` after each commit; `just preflight` at the end of Phase 5.
- No public API breakage during Phases 1-5: accessors (`atom_table()`,
  `code_path()`, ...) keep the same signatures; callers stay unchanged.
  Pre-1.0 means we *could* rename them, but the diff is already big
  enough; cleanup-renames are Phase 6+ work tracked in the backlog.
- The scope doc (`docs/crates/dreamvm-sched.md`) gets a "Composition"
  section update at the end of Phase 4 once the field set has settled.

## Open questions

1. **Should the `BIF tables` (`bif_table`, `process_bif_table`,
   `lists_ho_bif_table`, `maps_ho_bif_table`, `ets_bif_table`,
   `ets_ho_bif_table`) live inside `Environment` or be a peer
   `BifDispatch` struct?** They are conceptually static per-VM (built
   once, never mutated). At Phase 3 they fit `Environment` because
   they share the same lifetime; if multi-scheduler shows a hot-path
   cost to going through `Arc<Environment>` for BIF dispatch, peeling
   them into a peer `Arc<BifDispatch>` is a one-commit follow-up. The
   answer can wait until benchmark data forces it.

2. **Does `init_otp_logger_ets` / `init_otp_ac_tab_ets` belong on
   `Scheduler` or `ControllerSet`?** Both methods seed ETS tables that
   the OTP boot path expects to exist. They walk `module_table` (now
   `env.modules`) to detect whether `logger.beam` is loaded, then mutate
   `env.ets_registry`. At Phase 4 they stay on `Scheduler` as
   convenience wrappers; the body becomes `self.env.ensure_logger_ets()`
   and `self.controllers.ensure_ac_tab(&mut self.env.ets_registry)`. No
   behaviour change.

3. **`SchedulerIo` vs threading the inbox into `Environment`.** The
   dist inbox is per-scheduler (one consumer drains it; multi-scheduler
   means N inboxes, not one shared). Same for `pending_dist_replies`
   and `pending_halt`. Keep them on `SchedulerIo`, per-scheduler.
   `port_table` is more subtle: at v0.5 it is one table; once
   multi-scheduler lands, ports likely need to migrate with their
   owning process. Defer the port-table sharing decision to the
   multi-scheduler design pass; for now, keep it on `SchedulerIo`.

4. **`vm_registries`, `socket_delivery_registry`, `async_bif_vm_state`
   thread-local install/clear.** These are `Arc`-wrapped today and
   installed into per-thread slots around each dispatch step. The
   install/clear is run-loop code that reads `self.env.vm_registries`,
   `self.env.socket_delivery_registry`, `self.env.async_bif_vm_state`.
   At Phase 3 the access pattern is unchanged; at multi-scheduler the
   per-thread slot install is per-scheduler-thread anyway, so cloning
   the `Arc` out of the shared `Environment` is the natural fit.

## Acceptance

Phase 1 lands behind a single commit. Phases 2-5 land sequentially
behind one commit each; they may be batched across sessions as long
as each phase passes `just gate` and the order is preserved (each
phase depends on the seam introduced by the previous one).

The whole decomposition is a prerequisite for multi-scheduler;
multi-scheduler itself does not appear in this plan. The backlog
entry "Threaded `Pool<LatencyPolicy>` per OS thread" picks up after
Phase 5 lands.
