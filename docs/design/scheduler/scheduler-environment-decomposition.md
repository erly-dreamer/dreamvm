# Shared scheduler environment

Status: Current. Selected extensions follow the
[runtime delivery plan](../../plans/runtime-architecture-ceiling-removal.md).

Every BEAM scheduler in one DREAM VM owns its execution state and shares one
`Arc<Environment>`. This page explains how that shared state is synchronized.
For the complete scheduler ownership model, see the
[`dreamvm-sched` scope](../../crates/dreamvm-sched.md) and
[Multi-scheduler runtime](multi-scheduler-runtime.md).

## What the environment owns

The environment contains state whose identity or contents apply to the whole
VM:

- the atom table and immutable BIF dispatch tables;
- module dispatch snapshots, the two-generation code server, code paths, and
  code-load coordination;
- ETS and persistent terms;
- native import, resource, socket, metrics, and observability registries;
- VM environment, init settings, scheduler counts, halt state, and residency
  information shared by scheduler siblings.

It does not own a scheduler's `ProcessState`, `ResidentStore`, port table,
receiving channel halves, slot counters, or interpreter scratch state. The
Store owns resident bodies, BEAM tasks, and run-lane membership. Those values
stay on the scheduler that is allowed to mutate them.

## Synchronization choices

Shared fields use the narrowest synchronization that matches their access
pattern:

| State | Shape | Read and write discipline |
| --- | --- | --- |
| Atoms | `Arc<AtomTable>` | The atom table provides its own sharded synchronization. |
| BIF dispatch | `Arc<BifDispatch>` | Built once and read without locking. |
| Modules and exports | `RwLock<ModuleRegistry>` plus generation | Slots clone an immutable dispatch snapshot; publication briefly swaps the authoritative snapshot. |
| Code server | `Arc<Mutex<CodeServer>>` | Serializes load, reload, delete, purge, and generation changes. |
| Code path | `Arc<RwLock<CodePath>>` | Frequent resolution snapshots, infrequent path changes. |
| ETS directory | `Arc<RwLock<EtsRegistry>>` | Directory changes take the write lock; table data has its own per-table synchronization. |
| Persistent terms and registries | Shared service handles | Each service owns its internal synchronization and exposes snapshots or typed operations. |
| Scalar runtime facts | Atomics or immutable values | Reads do not take a broad environment lock. |

The environment itself has no catch-all mutex. A single lock would make
unrelated atoms, code, ETS, metrics, and configuration operations contend and
would make it easy to hold VM-wide state across a scheduler slot.

## Lock order

When an operation genuinely needs more than one shared directory, acquire them
in this order:

```text
ets_registry -> code_server -> code_path -> modules
```

Most operations should take only one. Do not hold a guard while interpreting
bytecode, running an `on_load` function, waiting for another scheduler, doing
filesystem I/O, or invoking application code. Take a short snapshot, release
the guard, and perform the longer work against the owned snapshot.

The module-load flight mutex is a rendezvous outside this order. It chooses one
leader for a missing module and records parked followers. It must be released
before code-path I/O, parsing, lowering, hook execution, waiting, publication,
or acquisition of the locks above.

## Code snapshots and publication

Interpreter and JIT slots use an immutable module-dispatch snapshot. A module
generation lets a scheduler reuse its cached snapshot until publication
changes it. This keeps the execution path free of a module-directory lock while
still giving each slot a coherent code view.

The scheduler-triggered module-miss path prepares bytes, parses the BEAM file,
and lowers code away from the scheduler thread. The scheduler then applies the
typed completion at a slot boundary. Publication updates the code server and
module registry in the declared order and advances the code-load epoch so
interpreter and JIT caches cannot keep stale targets.

`on_load` remains scheduled VM work. Prepared code is not made generally
visible until the hook succeeds; failure aborts the transaction and wakes
parked callers with the same terminal result. ADR 0034 defines the transaction
and the remaining loader authorities.

## ETS and other snapshots

The ETS registry lock protects directory structure, not an entire table
operation. A lookup obtains the table handle under the directory read lock,
then works through that table's own synchronization. Deletion and ownership
cleanup use the directory write path. Code must not re-enter the interpreter
while retaining the directory guard.

Node-wide introspection follows the owner of the state it reports. Shared
environment services can be sampled once. Process data is captured through
owner-local Store operations, and port data through the scheduler-local port
owner. Contributions are combined only after all siblings reply; a partial
response is an error, not a plausible VM snapshot.

## Rules for new fields

Before adding a field to `Environment`, ask:

- Is the value truly one-per-VM, or does one scheduler or process own it?
- Can it become immutable after construction?
- Can readers use an owned snapshot rather than retain a guard?
- Does a service already own the needed synchronization?
- What is the lock order if an operation must compose it with code or ETS?
- What wakes a parked scheduler when an off-thread producer changes it?

Document the answer in the field's Rust docs and in the crate scope when it
changes an ownership invariant. Tests should cover independent VMs, concurrent
schedulers, publication races, and failure paths that release every waiter.
