# Scheduler / Environment / ControllerSet: multi-scheduler readiness

How DREAM's already-decomposed `Scheduler` is made *shareable* across N
scheduler threads -- the field-by-field synchronisation design that gates
the multi-scheduler substrate (threaded `Pool` per OS thread, multi-pool,
work-stealing).

Status: design accepted, not yet implemented. Gates the
"Threaded `Pool<LatencyPolicy>` per OS thread" backlog item and the
spawn-cost / ring-throughput perf-parity work that feeds it.

## Relationship to `sched-decomposition.md`

The **structural** three-way split is already done.
`docs/design/sched-decomposition.md` Phases 1-5 landed:
`crates/dreamvm-sched/src/lib.rs:334` now defines

```rust
pub struct Scheduler {
    pool: Pool<LatencyPolicy>,   // run-loop: run queues
    table: ProcessTable,         // run-loop: process registry
    env: Environment,            // VM-wide state (environment.rs)
    controllers: ControllerSet,  // OTP services (controllers/mod.rs)
    io: SchedulerIo,             // per-scheduler I/O glue (io.rs)
}
```

`Environment` (`crates/dreamvm-sched/src/environment.rs:37`),
`ControllerSet` (`crates/dreamvm-sched/src/controllers/mod.rs:27`), and
`SchedulerIo` (`crates/dreamvm-sched/src/io.rs:33`) all exist. The run
loop lives in `run_loop/`. `lib.rs` reaches VM state through `self.env.X`,
OTP services through `self.controllers.X`, I/O through `self.io.X`.

What that decomposition explicitly **deferred** (its "After Phase 5"
section and Open Questions 1, 3, 4) is the subject of *this* doc:

> Wrap `Environment`'s mutable interior fields in the appropriate
> synchronisation primitives [...]. Change `Scheduler::env: Environment`
> to `env: Arc<Environment>`. Spawn N schedulers in N OS threads, each
> cloning the `Arc`.

That one paragraph hides the entire hard problem. Today every
`Environment` field is reached via `self.env.X` with `&self` / `&mut self`
borrows. The moment `env` becomes `Arc<Environment>` shared by N threads,
every `&mut self.env.X` is a compile error: you cannot take `&mut` through
an `Arc`. Each such field needs interior mutability with a concurrency
discipline that preserves BEAM semantics. This doc is that discipline,
field by field, with a migration sequence that keeps the build green at
every step.

## OTP reference model

DREAM's target is C BEAM's split. The authority:

- **`ErtsSchedulerData` is per-scheduler.**
  `~/github/erlang/otp/erts/emulator/beam/erl_process.h:687` --
  `struct ErtsSchedulerData_` holds `current_process` (:698),
  `run_queue` (:706), `virtual_reds` (:707), `reductions` (:737),
  `atom_cache_map` (:710, the *dist-encode* atom cache, not the table),
  `rand_state`, `gc_info`. One of these per scheduler thread; never
  shared. These map to DREAM's `pool` + the per-slot `task.interp`
  cursor.

- **The atom table is one global, rwmutex-guarded.**
  `~/github/erlang/otp/erts/emulator/beam/atom.c:464` initialises a
  single `atom_table_lock` rwmutex named `"atom_tab"`. All schedulers
  intern into the one table under that lock. DREAM's `AtomTable` is
  *more* granular than this (see Hard parts).

- **Code is one global, accessed lock-free via a code index.**
  `~/github/erlang/otp/erts/emulator/beam/code_ix.h:23-50` documents the
  design: "changing the beam code (load, upgrade, delete) while allowing
  executing Erlang processes to access the code *without any locks*."
  A global atomic `the_active_code_index`
  (`~/github/erlang/otp/erts/emulator/beam/code_ix.c:48`) selects among
  logical copies; readers snapshot the active index, a loader stages into
  another, then flips the atomic. DREAM already mirrors this with the
  copy-on-write `Arc<HashMap>` swap in `ModuleRegistry::register`
  (`module_registry.rs:98`) -- see Hard part H2.

- **ETS tables are global; run queues are per-scheduler with
  migration.** `erl_process.c:4070` (`check_immigration_need`),
  `erl_process.c:4785` (`erts_migration_paths`) -- work-stealing across
  per-scheduler run queues. ETS tables themselves are global structures
  with per-table locking.

The throughline: **identity-and-content tables (atoms, code, ETS) are
shared VM-wide with their own internal locking; execution cursors (run
queue, current process, reductions) are per-scheduler.** DREAM's existing
crate-level designs already follow this -- the work here is wiring, not
re-architecting.

## Field inventory and multi-scheduler disposition

Every field DREAM's `Scheduler` (transitively, via its five sub-structs)
owns, with its current borrow shape and its target home under
multi-scheduler. "Current type" is the type as it sits today; "Mutator"
is who writes it on the hot path or boot path; "Disposition" is the
multi-scheduler category; "Target" is where it lands.

Dispositions:
- **PS** = per-scheduler (one per OS thread; never shared).
- **SV** = shared-VM (one per VM; in `Arc<Environment>`; needs `Sync`).
- **CTL** = controller (VM-level OTP service; see ControllerSet note).
- **ISO** = already isolated per-VM by sched-decomposition Phases 1/1.5/2
  (the thread-local-static eviction); `Arc`-wrapped, `Sync` already.

### `Scheduler` direct fields

| Field | Current type | Mutator | Disposition | Target home |
|---|---|---|---|---|
| `pool` | `Pool<LatencyPolicy>` | run loop (enqueue/dequeue every slot) | **PS** | stays on `Scheduler` |
| `table` | `ProcessTable` | run loop (spawn/exit/signal every slot) | **PS\*** | stays on `Scheduler` -- see H4 |
| `env` | `Environment` | (container) | **SV** | becomes `Arc<Environment>` |
| `controllers` | `ControllerSet` | boot + AC-call slots | **CTL** | `Arc<Mutex<ControllerSet>>` or owner-thread -- see H5 |
| `io` | `SchedulerIo` | run loop (dist drain, ports, halt) | **PS** | stays on `Scheduler` |

### `Environment` fields (`environment.rs:37`)

| Field | Current type | Mutator | Disposition | Target home |
|---|---|---|---|---|
| `atom_table` | `Arc<AtomTable>` | interning, hot path (`intern(&self)`) | **SV** | unchanged -- already `Sync`, sharded RwLock |
| `bif_table` | `BifTable` | built once in `build()`, then read-only | **SV** | `Arc<BifTable>`, no lock (frozen) |
| `process_bif_table` | `ProcessBifTable` | built once, read-only | **SV** | `Arc<...>`, no lock |
| `lists_ho_bif_table` | `ListsHoBifTable` | built once, read-only | **SV** | `Arc<...>`, no lock |
| `maps_ho_bif_table` | `MapsHoBifTable` | built once, read-only | **SV** | `Arc<...>`, no lock |
| `ets_bif_table` | `EtsBifTable` | built once, read-only | **SV** | `Arc<...>`, no lock |
| `ets_ho_bif_table` | `EtsHoBifTable` | built once, read-only | **SV** | `Arc<...>`, no lock |
| `ssl_ho_bif_table` | `SslHoBifTable` | built once, read-only | **SV** | `Arc<...>`, no lock |
| `ets_registry` | `EtsRegistry` | data ops `&self`; struct ops `&mut self` | **SV** | `Arc<RwLock<EtsRegistry>>` for structure; data already `&self` -- see H3 |
| `modules` | `ModuleRegistry` | `register` swaps `Arc<HashMap>`; reads `&self` | **SV** | `RwLock` on the `Arc` cell; readers snapshot -- see H2 |
| `code_server` | `CodeServer` | `load_module`/`purge` `&mut self` | **SV** | `Arc<Mutex<CodeServer>>` -- see H2 |
| `code_path` | `CodePath` | `code:add_path*` `&mut self`; reads `&self` | **SV** | `Arc<RwLock<CodePath>>` (read-mostly) |
| `persistent_term_table` | `Arc<PtTable>` | put/erase via interior mutability | **ISO** | unchanged -- already `Arc`, `Sync` |
| `vm_registries` | `Arc<VmRegistries>` | cookie/trace via interior mutability | **ISO** | unchanged -- already `Arc`, `Sync` |
| `socket_delivery_registry` | `Arc<SocketDeliveryRegistry>` | interior mutability | **ISO** | unchanged -- already `Arc`, `Sync` |
| `async_bif_vm_state` | `Arc<AsyncBifVmState>` | interior mutability | **ISO** | unchanged -- already `Arc`, `Sync` |
| `init_args` | `InitArgs` | `set_init_args` at boot; read each slot | **SV** | `Arc<InitArgs>` frozen after boot, or `RwLock` |
| `boot_mode` | `BootMode` (`Copy`) | `set_boot_mode` at boot; read each slot | **SV** | `AtomicU8`-backed cell, or frozen `Copy` in `Arc` |
| `dist_buf_busy_limit` | `u64` | `set_dist_buf_busy_limit` at boot; read each slot | **SV** | `AtomicU64` |

### `ControllerSet` fields (`controllers/mod.rs:27`)

| Field | Current type | Mutator | Disposition | Target home |
|---|---|---|---|---|
| `ac` | `ApplicationController` | AC-Bif call slots `&mut self` | **CTL** | see H5 |

### `SchedulerIo` fields (`io.rs:33`)

| Field | Current type | Mutator | Disposition | Target home |
|---|---|---|---|---|
| `port_table` | `PortTable` | open/close ports, owner-exit | **PS\*** | per-scheduler at v0.6 -- ports migrate with owner later; see H6 |
| `dist_inbox_tx` | `DistInboxSender` | cloned by dist threads (already `Send`) | **PS** | per-scheduler (N inboxes) |
| `dist_inbox_rx` | `DistInboxReceiver` | drained at slot entry | **PS** | per-scheduler |
| `dist_inbox_notify` | `Arc<tokio::Notify>` | signalled by daemon | **PS** | per-scheduler |
| `pending_dist_replies` | `Vec<NoprocReply>` | accumulated in `apply_dist_events` | **PS** | per-scheduler |
| `pending_halt` | `Option<i32>` | set by `dispatch_init` intercept | **PS\*** | per-scheduler set; halt is VM-global -- see H7 |
| `halt_drain` | `Option<HaltDrain>` | armed by run loop | **PS\*** | see H7 |

### Disposition summary

- **Per-scheduler (PS):** 11 fields -- `pool`, `table`, `io.*` (the
  dist-inbox quad, port table, the two halt fields). These are the
  execution cursor and per-thread I/O. They stay on `Scheduler` and are
  *not* shared. (`table`, `port_table`, `pending_halt`, `halt_drain`
  carry VM-global *semantics* that need cross-scheduler coordination --
  flagged `*` -- but the storage stays per-scheduler.)
- **Shared-VM (SV):** 18 fields -- the whole `Environment` minus the 4
  already-`Arc` registries. The 8 BIF tables are frozen-after-build
  (`Arc`, no lock). `atom_table` is already `Sync`. The mutable five
  (`ets_registry`, `modules`, `code_server`, `code_path`, plus the two
  scalars `boot_mode`/`dist_buf_busy_limit` and `init_args`) need the
  sync primitives below.
- **Controller (CTL):** 1 field -- `controllers.ac`. VM-level service;
  the hard one (H5).
- **Already-isolated (ISO):** 4 fields -- `persistent_term_table`,
  `vm_registries`, `socket_delivery_registry`, `async_bif_vm_state`.
  sched-decomposition Phases 1.5/2 already moved these off process-wide
  `OnceLock` statics into per-VM `Arc<...>` with interior mutability.
  They are *already* `Send + Sync` and shareable; multi-scheduler clones
  the `Arc` out of the shared `Environment` and installs it into the
  per-thread BIF slot exactly as the single-scheduler run loop does today
  (`run_loop/mod.rs:330,338,339`). Zero new work.

The ISO category is the quiet win: the per-VM isolation arc that evicted
the `OnceLock` statics was, in retrospect, the *first* multi-scheduler
chunk. Those four registries already pass the `Arc<Environment>: Sync`
bar.

## Target struct definitions (sketch)

`Environment` after this work. The frozen tables move behind a single
`Arc<BifDispatch>` (resolving sched-decomposition Open Question 1 in
favour of a peer struct -- it keeps the hot BIF-dispatch read off the
locked fields and makes the "frozen, no lock" contract explicit in the
type):

```rust
/// Built once in Scheduler::build, then immutable. No lock needed:
/// shared read-only across all schedulers via Arc.
pub struct BifDispatch {
    pub bif_table: BifTable,
    pub process_bif_table: ProcessBifTable,
    pub lists_ho_bif_table: ListsHoBifTable,
    pub maps_ho_bif_table: MapsHoBifTable,
    pub ets_bif_table: EtsBifTable,
    pub ets_ho_bif_table: EtsHoBifTable,
    pub ssl_ho_bif_table: SslHoBifTable,
}

pub struct Environment {
    // --- already-Sync, no new wrapper ---
    pub atom_table: Arc<AtomTable>,                 // sharded RwLock inside
    pub persistent_term_table: Arc<PtTable>,        // interior mutability
    pub vm_registries: Arc<VmRegistries>,           // interior mutability
    pub socket_delivery_registry: Arc<SocketDeliveryRegistry>,
    pub async_bif_vm_state: Arc<AsyncBifVmState>,

    // --- frozen after build: shared read-only ---
    pub bifs: Arc<BifDispatch>,

    // --- mutable VM-wide state: interior-locked ---
    pub ets_registry: Arc<RwLock<EtsRegistry>>,     // H3: struct lock only
    pub modules: RwLock<ModuleRegistry>,            // H2: snapshot reads
    pub code_server: Mutex<CodeServer>,             // H2: load/purge serialised
    pub code_path: RwLock<CodePath>,                // read-mostly

    // --- boot-time scalars: atomic or frozen ---
    pub init_args: ArcSwap<InitArgs>,               // or RwLock; rarely written
    pub boot_mode: AtomicBootMode,                  // AtomicU8 newtype
    pub dist_buf_busy_limit: AtomicU64,
}
```

```rust
pub struct Scheduler {
    pool: Pool<LatencyPolicy>,        // PS
    table: ProcessTable,              // PS (with cross-sched signal seam, H4)
    env: Arc<Environment>,            // SV: shared by N schedulers
    controllers: SharedControllers,   // CTL: H5
    io: SchedulerIo,                  // PS
    id: SchedulerId,                  // NEW: per-thread identity (1..=N)
}
```

`ArcSwap` is a stand-in for "lock-free read, occasional swap" -- if the
workspace does not want a new dep, `RwLock<Arc<T>>` gives the same
semantics with a cheap read lock (`init_args` is read once per slot to
build `ProcessBifCtx`, written only at boot, so even a plain `RwLock`
read is acceptable). Pick the dependency-free option unless a benchmark
shows the read-lock on the slot-entry path matters.

`scheduler_info` (`run_loop/mod.rs:314`) gains real values:
`scheduler_count: N`, `scheduler_id: self.id`, `smp_support: true`,
fixing the `multi_scheduling -> disabled` parity bug noted in
`docs/process/key-parity-sweep-2026-06-12.md:74`.

## Hard parts, ranked

Ranked by how much they resist the naive "wrap in a lock" move.

### H1 (hardest): the per-slot `ProcessBifCtx` borrows `&mut env.X`

`run_loop/mod.rs:289-320` builds a `ProcessBifCtx` every slot that takes
**exclusive mutable references into the environment**:

```rust
ets_registry: Some(&mut self.env.ets_registry),     // :300
code_server:  Some(&mut self.env.code_server),      // :304
code_path:    Some(&mut self.env.code_path),         // :305
port_table:   Some(&mut self.io.port_table),         // :311 (PS, fine)
```

Through `Arc<Environment>` these `&mut` borrows cannot exist. This is the
load-bearing problem -- every other hard part is a special case of it.

**Resolution.** `ProcessBifCtx` must hold *guards*, not `&mut` borrows,
for the SV fields. The slot acquires the locks at ctx-build time and
releases them at ctx-drop (the existing block scope at
`run_loop/mod.rs:289-320` already drops the ctx before the post-slot
`self.table` work, so the lifetime shape is already correct):

```rust
let mut ets_guard  = self.env.ets_registry.write().unwrap();
let mut code_guard = self.env.code_server.lock().unwrap();
let path_guard     = self.env.code_path.read().unwrap();
let mut proc_ctx = ProcessBifCtx {
    ets_registry: Some(&mut *ets_guard),
    code_server:  Some(&mut *code_guard),
    code_path:    Some(&*path_guard),
    ...
};
```

The cost: a process holding the ETS write lock for the *entire slot* (up
to `SLOT_BUDGET` reductions) blocks every other scheduler that touches
ETS. That is unacceptable contention. The real fix is **scope the lock to
the operation, not the slot**: the `ProcessBifCtx` should hold the
`Arc<RwLock<EtsRegistry>>` (cheap clone) and lock *inside* each ETS BIF
call, not for the whole slot. This is exactly why H3's finding -- that
ETS *data* ops are already `&self` -- matters: the per-table
`Arc<RwLock<Table>>` means the registry lock is only the
table-*directory* lock, held microseconds. Same for code: the
`code_server` lock is held only across a `load_module`, which is rare
(on-demand load miss), not per-slot.

The chunk that does this (Chunk 5 below) reshapes `ProcessBifCtx` from
"borrow the registry" to "hold an `Arc` to the registry and lock per
operation." That is the genuine engineering, and it is bounded to the
ctx-build site plus the ETS/code BIF call sites.

### H2: code loading mid-run (atomicity + reader snapshots)

Two coupled structures: `modules` (the dispatch `Arc<HashMap>`,
`module_registry.rs`) and `code_server` (the two-version registry,
`code-server/src/registry.rs:305`). On-demand load
(`run_loop/module_load.rs`) does: resolve on `code_path` -> parse/lower
-> `code_server.load_module` (`&mut`) -> `modules.register` (`&mut`, swaps
the `Arc<HashMap>`) -> re-run the slot.

**Resolution -- mirror OTP's code-index design** (`code_ix.h:23-50`).
The dispatch table is *already* copy-on-write: `ModuleRegistry::register`
(`module_registry.rs:98-114`) clones the `HashMap`, inserts, and swaps the
`Arc`. In-flight `ProcessBifCtx` snapshots keep their old `Arc` -- this is
DREAM's equivalent of "executing processes access code without locks via
the active code index." Under multi-scheduler:

- `modules` becomes `RwLock<ModuleRegistry>`, but readers take a *read*
  lock only long enough to `Arc::clone(dispatch_table())` -- the same
  clone-into-the-slot the code does today (`run_loop/mod.rs:303`). The
  process then runs against its `Arc` snapshot lock-free for the whole
  slot. Loaders take the write lock to swap the `Arc`. Readers never
  block readers; a load briefly blocks new snapshot-takers.
- `code_server` becomes `Mutex<CodeServer>` (load/purge are serialised
  VM-wide, which matches OTP -- code change is a global staging
  operation). Held only across a load, not per slot.

The invariant to preserve: a process that started a slot against dispatch
snapshot vN must not observe vN+1 mid-slot. The `Arc`-snapshot-at-ctx-build
already guarantees this. **Purge** is the subtle case: `hard_purge`
(`registry.rs:702`) takes `&mut ProcessTable` -- it must run when the
purged module has no live process executing it. Under multi-scheduler that
is a cross-scheduler check (every scheduler's `table`), the same
coordination OTP does via "wait for all schedulers to re-schedule"
(`code_ix.h:42-44`). Defer hard-purge-under-load coordination to the
multi-scheduler purge pass; document it as a known follow-on, not a
Chunk-5 blocker (single-stream tests do not exercise concurrent purge).

### H3: ETS visibility across schedulers

`EtsRegistry` (`ets/src/registry.rs:108`) is **already most of the way
there**: tables are `HashMap<TableId, Arc<RwLock<Table>>>` (:110), and the
*data* operations -- `insert` (:488), `lookup` (:565), `delete_key`
(:618), `member` (:600), the iteration cursors -- are all **`&self`**,
locking the per-table `RwLock` internally. Only the *directory* operations
(`new`/`register` install, `delete_table` :271, `set_max_tables` :146,
`handle_owner_exit` :327) take `&mut self`.

**Resolution.** `Arc<RwLock<EtsRegistry>>` where the lock guards only the
table *directory*. Data BIFs take a read lock on the registry (to resolve
`TableId -> Arc<RwLock<Table>>`), clone the table `Arc`, drop the registry
lock, then operate on the table under its own per-table lock. Two
schedulers writing different ETS tables never contend at the registry
level and contend at the table level only if they hit the same table --
which is correct BEAM behaviour (ETS is a concurrent shared store).
`handle_owner_exit` (called on process death, `&mut`) takes the write
lock. This is the cleanest of the hard parts because the crate was built
for it ("table-level RwLock", `ets/src/lib.rs:9`).

### H4: cross-scheduler signal/message delivery (`ProcessTable`)

`table` is per-scheduler (PS) for *storage* -- each scheduler owns the
processes it runs. But `erlang:send/2` to a pid owned by *another*
scheduler must cross threads. Today `bif_send` reaches `self.table`
directly (one table, one thread). The signal-wakeup drain
(`drain_table_signal_wakeups`, run_loop) assumes a single table.

**Resolution -- out of scope for *this* decomposition, but flagged as the
immediate successor.** This doc covers making the *Environment* shareable.
Cross-scheduler process placement, the send-to-remote-scheduler signal
queue, and work-stealing migration are the multi-scheduler *runtime*
design, which depends on this decomposition but is a separate chunk
series. The seam this doc must leave clean: `ProcessTable` stays per
scheduler; the `Environment` carries nothing process-specific, so sharing
`env` does not entangle the table. Noted here so the reader knows H4 is
deliberately deferred, not missed. OTP reference: per-scheduler run queues
with migration paths (`erl_process.c:4070,4785`).

### H5: `ControllerSet` / `ApplicationController`

The AC (`controllers/application.rs`) is a single VM-wide service: there
is one `application_controller` process, one `ac_tab`. AC-Bif call slots
take `&mut self.controllers.ac` (`lib.rs:1663` etc.), and
`application_env_mut` (`lib.rs:857`) hands out
`(&mut ac, &mut ets_registry)` together for the boot seeders.

**Resolution.** The AC is VM-global state but is touched far less than the
hot path (only on `application:*` calls and boot). Wrap as
`Arc<Mutex<ControllerSet>>`. The split-borrow `application_env_mut` is the
one wrinkle: under locks it becomes "lock the controller mutex, lock the
ets registry write -- in a fixed order to avoid deadlock." Establish a
**global lock-ordering rule**: `controllers` before `ets_registry` before
`code_server`, always. Document it on `Environment`. The boot seeders run
single-threaded before schedulers fan out, so they can even take the
locks uncontended. Lower-stakes than H1-H3 because AC traffic is cold.

### H6: `port_table` ownership under migration

Ports are owned by a process; the owner can be on any scheduler.
`port_table` is PS today (`io.rs:41`). When a process migrates between
schedulers (work-stealing), its ports must follow, or port BIFs must route
to the owning scheduler.

**Resolution -- deferred to the multi-scheduler runtime pass, with the
storage left per-scheduler** (matching `io.rs:13-15`'s existing note). Not
a blocker for sharing `Environment`. Listed for completeness so the
migration-design pass picks it up. The clean interim: pin a process's
ports to its current scheduler and migrate them together, or (simpler
first cut) make ports non-migratable until the port-migration design
lands.

### H7: halt is VM-global, stored per-scheduler

`pending_halt` / `halt_drain` (`io.rs:92,108`) are PS storage but
`init:stop` halts the *whole VM*. With N schedulers, one scheduler
receiving the halt must signal the others to drain and exit.

**Resolution.** A shared `AtomicI32` halt-code cell in `Environment` (or a
small VM-shutdown coordinator), set by whichever scheduler runs the
`init:stop` intercept, polled by all schedulers at slot boundaries. The
per-scheduler `halt_drain` slot-budget logic stays local (each scheduler
drains its own queue toward quiescence); the *trigger* goes shared. Small,
well-bounded; lands with the multi-scheduler runtime, not the Environment
sharing. Flagged so it is not forgotten.

## Migration sequence

Each chunk is one cohesive commit reaching a DoD with `just gate` green
and the full test suite passing. The build stays green throughout: the
trick is that every chunk except the last keeps `Scheduler::env:
Environment` owned (not `Arc`), introducing the *interior* sync primitives
one at a time behind unchanged accessor signatures. Single-scheduler
semantics are identical (`RwLock`/`Mutex` on a single thread is
uncontended); only the final chunk flips to `Arc` and is therefore the
only one that changes ownership.

Ordering is dependency-driven: freeze the easy (read-only) fields first,
then the self-Sync registries, then the genuinely-mutable ones, then the
ctx reshape (H1), then the `Arc` flip.

### Chunk 1: `BifDispatch` peer struct (frozen tables)

Extract the 7 BIF tables out of `Environment` into a `BifDispatch` struct,
held as `Arc<BifDispatch>` (resolves sched-decomposition OQ1). They are
built once in `build()` and never mutated, so this is a pure regrouping +
`Arc` wrap. Accessors (`self.env.bif_table` -> `self.env.bifs.bif_table`)
change at ~12 call sites. No lock, no behaviour change.

DoD: `BifDispatch` exists; `Environment` holds `bifs: Arc<BifDispatch>`;
the per-slot ctx reads through it; tests green.

Commit: `refactor(sched): group frozen BIF tables into Arc<BifDispatch>`.

### Chunk 2: scalar fields to atomics

`boot_mode -> AtomicBootMode` (an `AtomicU8` newtype),
`dist_buf_busy_limit -> AtomicU64`. The setters (`set_boot_mode`
`lib.rs:542`, `set_dist_buf_busy_limit` :520) become atomic stores; the
per-slot read (`run_loop/mod.rs:318`) becomes an atomic load. `init_args`
to `RwLock<InitArgs>` (or `Arc`-swap). These are leaf fields with no
borrow entanglement -- the smallest real sync change, proves the
"interior mutability behind unchanged accessor" pattern.

DoD: the three scalars are interior-mutable; accessor signatures
unchanged; tests green.

Commit: `refactor(sched): atomic boot-mode + busy-limit + init-args cell`.

### Chunk 3: `EtsRegistry` behind `RwLock` (directory lock)

Wrap `ets_registry: RwLock<EtsRegistry>` (still owned, not `Arc` yet). The
data BIFs already take `&self`, so the per-slot ctx takes a *read* guard
and the data ops lock the registry directory read-only + per-table
internally; `handle_owner_exit` and `delete_table` take the write guard.
This is where H1/H3 first bite: the `ProcessBifCtx` ets field changes from
`&mut EtsRegistry` to holding the guard (or the `Arc` once Chunk 6 lands).
Land the per-operation locking discipline here so ETS contention is
table-scoped from the start.

DoD: ETS registry is `RwLock`-wrapped; data ops lock per-operation not
per-slot; `application_env_mut` updated; tests green (the ETS oracle +
acceptance suite is the proof).

Commit: `refactor(sched): RwLock the ETS registry directory`.

### Chunk 4: `code_server` + `code_path` behind locks

`code_server: Mutex<CodeServer>`, `code_path: RwLock<CodePath>`. The
on-demand loader (`run_loop/module_load.rs`) takes the locks around
load/purge; `code:add_path*` BIFs take the `code_path` write lock; reads
take the read lock. Held per-operation, not per-slot.

DoD: code server/path are interior-locked; the on-demand load path and
`code:*` BIFs updated; module-load tests + on_load fixtures green.

Commit: `refactor(sched): lock the code server and code path`.

### Chunk 5: `modules` (`ModuleRegistry`) snapshot discipline -- LANDED

`modules: RwLock<ModuleRegistry>`. The per-slot ctx takes a read lock,
`Arc::clone`s the dispatch table, drops the lock -- the process runs
against its lock-free `Arc` snapshot for the entire slot. `register_module`
/ on-demand load take the write lock only across the `Arc<HashMap>` swap
(held for microseconds). All reads (`contains`, `get`, `iter`) hold the
read lock for the duration of the check / clone, then release before any
further work. This codifies the OTP code-index reader-snapshot invariant
(H2) in the lock structure.

`Scheduler::module_table()` now returns `Arc<HashMap<...>>` (owned clone)
instead of `&Arc<...>` (borrow) -- callers use `Arc::deref` transparently.
The lock ordering document on `Environment` is updated to include `modules`
as the terminal lock in the chain.

Two snapshot-consistency tests in `dreamvm-sched/tests/module_registry_snapshot.rs`
verify the invariant directly:

- `dispatch_snapshot_stable_across_register` -- a snapshot taken before
  `register_module` does not see the new module; a snapshot taken after does.
- `dispatch_snapshot_consistent_between_consecutive_registers` -- a snapshot
  between two consecutive registers sees exactly the first but not the second.

DoD met: dispatch reads are snapshot-based; `register` swaps under the write
lock; in-flight-snapshot invariant tested and green; all `dreamvm-sched` and
`dreamvm-interp` tests green; `just gate` clean.

Commit: `refactor(sched): module-registry snapshot discipline (decomposition chunk 5)`.

### Chunk 6: `ControllerSet` behind a mutex + lock ordering -- LANDED

`controllers: Mutex<ControllerSet>` on `Scheduler` (the `Arc<>` outer
wrap comes in Chunk 8 with the `Arc<Environment>` flip). AC-call slots
and the boot seeders lock it. The global lock order
(`controllers -> ets_registry -> code_server -> code_path -> modules`)
is now enforced by the type: `controllers` is the outermost lock and
must never be acquired while holding any `Environment` lock.

`application_env_mut` (`lib.rs`) now takes `&self` and returns
`(MutexGuard<ControllerSet>, &RwLock<EtsRegistry>)`. Callers access
the `ApplicationController` via `guard.ac`. The guard drop and
`ets_registry` write-lock acquisition always follow the documented
order. `exit_policy.rs::apply_app_master_exit_policy` drops the
`controllers` lock before calling `deliver_node_teardown` to avoid
re-entrant acquisition; `deliver_node_teardown` locks, extracts both
`masters` and `controller_pid`, drops the lock, then iterates.

The global lock ordering rule is documented on both the
`Scheduler::controllers` field and the `environment.rs` module doc.

DoD met: `ControllerSet` is mutex-wrapped; `application_env_mut`
takes `&self`; lock ordering documented; all in-lib.rs + sched tests
+ dreamvm crate integration tests updated; boot/acceptance suite green.

Commit: `refactor(sched): ControllerSet behind &self lock + global lock ordering (decomposition chunk 6)`.

### Chunk 7: `ProcessBifCtx` holds `Arc`s, not borrows (the H1 reshape) -- LANDED

The keystone. Change `ProcessBifCtx` from holding `&mut`/`&` borrows into
the environment to holding the `Arc<RwLock<...>>` / `Arc<...>` clones, and
move the lock acquisition *inside* the individual BIF call sites
(ETS/code/path) rather than at ctx-build. After this, building a
`ProcessBifCtx` is lock-free (just `Arc::clone`s); locks are held only for
the duration of the BIF that needs them. This is the change that makes
per-slot contention table/operation-scoped instead of slot-scoped.

The concrete shape chosen for this chunk: by the time Chunk 7 landed,
Chunks 3 and 4 had already converted `ets_registry` / `code_server` /
`code_path` from `&mut` borrows to `&RwLock<>` / `&Mutex<>` references with
per-op locking. The **last remaining slot-long Environment borrow** was
`init_args`: the ctx-build site held a `RwLockReadGuard<InitArgs>` for the
full slot to keep the `&InitArgs` in `ProcessBifCtx` valid. Chunk 7 removes
this by:

1. Changing `Environment::init_args` from `RwLock<InitArgs>` to
   `RwLock<Arc<InitArgs>>` (dependency-free per Open Question 1).
2. Changing `ProcessBifCtx::init_args` from `Option<&'a InitArgs>` to
   `Option<Arc<InitArgs>>` (owned, no lifetime constraint on this field).
3. At ctx-build, taking a brief read lock to `Arc::clone` the snapshot, then
   dropping the lock immediately. The slot holds the `Arc` for the rest of
   the slot without holding any `Environment` lock.
4. All BIF call sites that need `Option<&InitArgs>` use
   `ctx.init_args.as_deref()`.

`Scheduler::set_init_args` wraps the new value in `Arc` on write;
`Scheduler::init_args()` returns `RwLockReadGuard<Arc<InitArgs>>` -- callers
that do `.interactive_shell` / `.get("flag")` deref through automatically.

DoD met: ctx-build acquires no slot-long Environment locks; per-op locking
for all SV fields (`ets_registry`, `code_server`, `code_path`, `init_args`)
is now the discipline; full test suite green (`cargo test --workspace`);
`just gate` clean.

Commit: `refactor(interp,sched): ProcessBifCtx holds lock handles, locks per-op (decomposition chunk 7 / H1)`.

### Chunk 8: `env: Arc<Environment>` + `SchedulerId` -- LANDED

The flip. `Scheduler::env: Environment` became `env: Arc<Environment>`;
`build()` constructs the `Arc`; `id: SchedulerId` added (`SchedulerId::FIRST`
== 1 for the single scheduler the VM constructs today, matching OTP's 1-based
numbering). Still **one** scheduler constructed -- this chunk changed ownership,
not cardinality, and is fully testable single-stream. Accessors that returned
`&self.env.X` are unchanged: deref coercion handles `&Arc<Environment> ->
&Environment`, and the two `&RwLock<EtsRegistry>` accessors deref the inner
`Arc` transparently.

The three `ProcessBifCtx` fields that Chunk 7 left as `&'a RwLock<>` / `&'a
Mutex<>` shared-ref borrows of the lock objects (`ets_registry`, `code_server`,
`code_path`) became owned `Arc<RwLock<>>` / `Arc<Mutex<>>` clones, dropping the
`'a` lifetime constraint on those fields entirely. The matching `Environment`
fields are now `Arc<RwLock<EtsRegistry>>`, `Arc<Mutex<CodeServer>>`,
`Arc<RwLock<CodePath>>`; the per-slot ctx-build is a cheap `Arc::clone`. This is
the change that lets a future scheduler thread hold its own ctx with no borrow
of the shared `Environment`. At the BIF call sites the field-type change is
transparent: `&Arc<Lock<_>>` derefs to `&Lock<_>` so `.read()` / `.write()` /
`.lock()` resolve unchanged; sites that previously relied on the `Copy`-ness of
`&Lock` (`Option::map(|l| l.lock())`, `if let Some(l) = ctx.code_server`) switch
to `.as_deref()` (yielding `Option<&Lock>`), and the load-path sites that hold a
guard across a later `&mut ctx` (`splice_and_track_loaded`) clone the `Arc`
into a local first so the guard borrows the local, not `ctx`.

`Environment` is now provably `Send + Sync`: a dependency-free
`assert_send_sync::<Environment>()` compile-gate in `environment.rs` is the
precondition for the `Arc` share (every field reduces to `Arc<T: Send+Sync>` /
`RwLock<T: Send>` / `Mutex<T: Send>` / atomic; no `Send+Sync` gap had to be
fixed). `scheduler_info` now sources `scheduler_id` from `self.id` rather than a
literal `1`; `scheduler_count` stays 1 and `smp_support` stays false at N=1
(those flip to N / true with the multi-scheduler runtime, which supplies the
real cardinality -- not this chunk).

`code_path_mut` changed from `&mut self -> &mut CodePath` (which relied on
`RwLock::get_mut`, unavailable through `Arc`) to `&self -> RwLockWriteGuard<'_,
CodePath>` (a per-op write lock). All call sites use the chained
`code_path_mut().method(...)` form, transparent to the guard via `DerefMut`.

DoD met: `env` is `Arc`-wrapped; the three ctx lock-handle fields are owned
`Arc` clones (no `'a` borrow of `Environment`); `SchedulerId` wired; one
scheduler still constructed; `Environment: Send + Sync` asserted; full
`cargo test --workspace` green (5531 passed, 0 failed); `just gate` clean.
**The decomposition is complete (chunks 1-8 done); the multi-scheduler runtime
(ADR 0014 / R1-R6) is unblocked.**

Commit: `refactor(sched): Arc<Environment> + SchedulerId -- decomposition chunk 8 (shareable env)`.

### After Chunk 8: multi-scheduler runtime (separate series)

With `Arc<Environment>` shareable and the per-slot path lock-disciplined,
spawning N schedulers across N OS threads, each cloning the `Arc<Environment>`,
becomes the narrowly-scoped diff the decomposition promised. The remaining
work -- H4 (cross-scheduler send/signal), H6 (port migration), H7 (shared
halt trigger), work-stealing across per-scheduler run queues, fcalls
carry-forward -- is the multi-scheduler *runtime* program, which depends on
this chunk series but does not belong to it. Those are tracked in
`docs/process/plan.md` ("Multi-scheduler substrate is the load-bearing
v0.6 item").

## Correctness / BEAM-compat invariants across the split

These must hold at every chunk and especially after the `Arc` flip:

1. **Atom-table identity.** Every scheduler interns into the *one*
   `Arc<AtomTable>`; an atom interned on scheduler A compares equal to the
   same atom seen on scheduler B. The sharded `AtomTable` already
   guarantees this (`atom-table/src/lib.rs:190` -- all methods `&self`,
   one table). Never construct a second `AtomTable`. (OTP: one
   `atom_table_lock`, `atom.c:464`.)

2. **Code-load atomicity + reader snapshots.** A process that begins a
   slot dispatching against module-table snapshot vN must complete that
   slot against vN, even if another scheduler loads vN+1 mid-slot. The
   `Arc`-snapshot-at-ctx-build (Chunk 5) preserves this. A load is
   all-or-nothing: the `Arc` swap is a single atomic pointer store, so no
   scheduler ever sees a half-installed module. (OTP: the active code
   index flip, `code_ix.h:33-44`.)

3. **ETS visibility / ordering.** A write committed by scheduler A
   (table-lock released) is visible to a subsequent read by scheduler B
   that acquires the same table lock. The per-table `Arc<RwLock<Table>>`
   provides the happens-before edge. ETS's documented concurrency
   semantics (object-level atomicity, no cross-object transactionality)
   are preserved -- DREAM does not add ordering BEAM does not promise.

4. **Signal / message ordering.** BEAM guarantees per-sender-to-receiver
   FIFO message order. Cross-scheduler send (H4, deferred) must preserve
   it -- the receiving scheduler's mailbox enqueue must respect send
   order from a given sender. This decomposition does not touch the
   mailbox; it only ensures the shared `Environment` carries no
   process-mailbox state that could reorder. The invariant is *recorded
   here* as the H4 pass's acceptance bar.

5. **Single-scheduler behaviour is byte-identical through Chunk 7.**
   Chunks 1-7 add interior mutability but construct exactly one scheduler;
   an uncontended `RwLock`/`Mutex` on one thread changes no observable
   behaviour. The existing test suite (real `.beam` fixtures, the ETS /
   on_load / acceptance oracles) is the regression gate at every chunk --
   per ADR 0008, no behaviour may drift. Chunk 8 is the first ownership
   change and still single-scheduler, so the same suite gates it.

## Open questions

1. **`ArcSwap` vs `RwLock<Arc<T>>` for `init_args` / `modules`
   snapshots.** `ArcSwap` is lock-free on the read path but a new
   dependency. `RwLock<Arc<T>>` is dependency-free; the read lock is held
   only for the `Arc::clone`. Default to `RwLock<Arc<T>>` unless a
   slot-entry microbenchmark shows the read lock on `modules` matters
   (it is taken once per slot). Decide with data, not preference.

2. **Does `ControllerSet` need `Arc<Mutex<>>` or can it stay
   owner-thread-only?** If the AC always runs on scheduler 0 (a
   reasonable first cut -- OTP's AC is a single process), `controllers`
   could stay non-shared on scheduler 0 and other schedulers route AC
   calls via message. That trades a lock for a message hop. Resolve in
   the H5 pass; Chunk 6's mutex is the conservative default that keeps
   the door open.

3. **Per-scheduler ETS-registry read cache.** If the
   `RwLock<EtsRegistry>` directory read lock shows up hot under
   contention, a per-scheduler cache of recently-resolved
   `TableId -> Arc<RwLock<Table>>` would remove most registry-lock
   traffic (the table `Arc` is stable across the table's life). Premature
   now; revisit with a multi-scheduler ETS-contention benchmark (which
   `docs/process/perf-bar-measurement-2026-06-12.md:291` notes does not
   yet exist).

## Acceptance

Eight chunks, one commit each, `just gate` green per chunk and
`just preflight` green at Chunk 8. Each chunk is independently revertable
and preserves single-scheduler behaviour (real-`.beam`-fixture suite is
the gate). The series is the prerequisite for the multi-scheduler runtime
program; the runtime itself (H4/H6/H7 + work-stealing + fcalls
carry-forward) is a separate, dependent chunk series tracked in
`plan.md`. The crate scope doc (`docs/crates/dreamvm-sched.md`) gets its
"Composition" section updated at Chunk 8 once the field set and the
lock-ordering rule have settled.
