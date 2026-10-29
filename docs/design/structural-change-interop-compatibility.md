# Structural performance changes and Rust interop

Status: Selected. Owned by the
[performance recovery plan](../plans/otp-performance-gap-closure.md).
Date: 2026-10-18.

What each structural change (S1 to S5) does to the Rust and BEAM interop
capabilities, which mechanism each capability depends on, and what each
design must change so that both the performance and the capability survive.
Verdicts are against the current code at the cited lines. "Unchanged" means
the capability keeps its contract and its code path needs no edit beyond
mechanical signature changes. "Adapt" means a named edit is required in the
stage, usually because the design's file fence omitted an interop caller.
"Conflict" means the design as written removes or degrades a capability, with
the alternative structure given.

## Capabilities and what they rest on

| Capability | Mechanism it rests on |
| --- | --- |
| Same-pid Rust processes and native hosts | `drive_rust_host_with` admits the original `RunLease`, then separates Process, term scope and Store metadata. `ResidentOps` owns that exclusive Process borrow alongside `ProcessTermContext`; binding verifies identity and the original physical body. `RustProcess::take_message_owned`, `TaskBridge` and `take_native_message_with_residents` use this same bound receiver. Their existing explicit PID parameters still retain their validation. |
| Borrow law | `TermRef<'view>` borrows a `RegionSetTermRef` and is `!Send` (`crates/dreamvm-bif-traits/src/selected.rs:152`); `NativeCall` builds results by argument index, not through a held view (`:1938`). Rust bodies and user `Decode` run after every resident and heap borrow ends ([ProcessHome mailbox](process/process-home-mailbox.md)). No `RunLease`, machine frame or heap borrow crosses a handoff ([process contract](process/rust-beam-process-convergence.md)). |
| Fibers and thread affinity | The Store claims one home thread; every lease, fiber poll, close and drop stays there; the hard thread stamp checks every poll and drop ([ADR 0033](../decisions/0033-fiber-tier-unsafe-send-and-park-arms.md)). Fibers are immovable: owner transfer admits attachments and fibers through `admit_beam_owner_transfer_inventory` (`crates/dreamvm-sched/src/process_kernel/kernel/owner_transfer.rs:76`). Fiber receivers are excluded from direct same-owner delivery (`process.flags.is_fiber`, `crates/dreamvm-sched/src/process_kernel/send.rs:640`). Fiber bootstrap tasks are built under a prepublication term scope (`crates/dreamvm-process/src/table.rs:13729`). |
| Typed mailboxes | `ctx.recv::<T>()` decodes from the one resident mailbox through the native detach session; replies go through the host send path (`drive_rust_host_selected_send`, `rust_host.rs:1696`; `accept_selected_rust_host_reply_source`, `:2171`). |
| Embedding API and SDK | `Vm::start_blocking`, `Node::with_process` (`crates/dreamvm-host-runtime/src/node.rs:3645`), `VmConfig::virtual_clock_capable` (`crates/dreamvm-host-runtime/src/embed.rs:654`). Exact `erlang:memory` for an embedder that installs `dreamvm_alloc::Allocator<A>` around any `GlobalAlloc` and calls `observe_global` (`crates/dreamvm-alloc/src/provider.rs:25-49`, `:217`; [crate scope](../crates/dreamvm-alloc.md)). |
| `rust/2` doubles and virtual time | Per-VM BIF table presence by capability, with `BifRef` indices stable across capability sets (`BifTable::with_capabilities`, `crates/dreamvm-bif-erlang/src/dispatch.rs:539`; [ADR 0036](../decisions/0036-biftable-capability-axis.md)). The virtual clock is installed per scheduler thread (`crates/dreamvm-timer/src/lib.rs:1465`), advanced from any holder of the `Arc` (`:1332`), read for deadlines (`crates/dreamvm-sched/src/run_loop/mod.rs:12060`) and compressed when idle (`:12125`). |
| `dreamvm:spawn_native` | A `wants_process` BIF that selects a `NativeSpawn` process-BIF effect (`crates/dreamvm-bif-erlang/src/dreamvm_mod.rs:597`); the scheduler settles it and waits for the child's initialization acknowledgement (`crates/dreamvm-sched/src/selected_native_spawn.rs:46`). |
| Rustler NIF shim | `Env<'call>` carries call capabilities and builds immutable semantic documents that the scheduler constructs and publishes after the call (`crates/dreamvm-rustler-shim/src/env.rs:28`); dirty scheduling and `consume_timeslice` go through the selected NIF call protocol. |
| Distribution | Remote arrivals stage through `open_arrival_ingress` (`crates/dreamvm-process/src/live_set.rs:1530`) and never change a cell's phase; the distribution router encodes through `dreamvm_etf` on detached values (`crates/dreamvm-distribution/src/router.rs`, `term_conv.rs`), not through the `term_to_binary` BIF continuation. |

## Summary

| Capability | S1 | S2 | S3 | S4 | S5 |
| --- | --- | --- | --- | --- | --- |
| Same-pid Rust processes, native hosts | Adapt | Adapt | Adapt | Adapt | Unchanged |
| Borrow law | Unchanged | Unchanged (enforced by the borrow checker) | Unchanged | Adapt | Unchanged |
| Fibers, ADR 0033 | Unchanged | Adapt | Unchanged | Adapt | Unchanged |
| Typed mailboxes | Adapt | Unchanged | Adapt | Unchanged | Adapt |
| Embedding API, SDK | Unchanged | Unchanged | **Conflict** | Adapt | Unchanged |
| `rust/2` doubles, virtual time | Unchanged | **Conflict** (narrow) | Unchanged | Adapt | Unchanged |
| `dreamvm:spawn_native` | Unchanged | Unchanged | Unchanged | Adapt | Unchanged |
| Rustler NIF shim | Unchanged | Unchanged | Unchanged | Adapt | Unchanged |
| Distribution | Unchanged | Unchanged | Unchanged | Unchanged | Unchanged |

The two conflicts are resolvable without giving up the measured gain; the
alternatives are below. No S1 to S3 design breaks the borrow law, fiber
thread affinity, or the one-mailbox contract.

## S1: the run lease is the custody proof

**Native hosts: adapt.** The host drive is a lease holder like any other, so it
inherits the claim, but three of its sites are outside the S1 fence:

- The ordinary host drive reads the directory generation, and
  `release_runtime_host_gate_for_effect` repeats that observation. Its extra
  qualifying lease is conditional on an `ActiveGated` attachment whose latch
  is already released, not a cost on every host drive. Removing the repeated
  proof needs a coherent ordering change: gated entries are excluded before
  the present drive closure, and request service between gate release and
  drive can itself access residents. A lease cannot simply span that service.
  Qualification under the original generation claim must preserve successful
  restoration, exact attachment key/gate matching, ready/close/migration and
  cancellation races, and idempotent queued `ReleaseDrive`. Neither a copied
  generation nor a presumed per-drive lease saving establishes this cut.
- `CurrentResident::new` joins the supplied PID/key/VM to the mutable Process
  borrow. Facade binding matches the body recorded by the actual lease split.
  The claim stays in Process; construction does not move or clone it.
- Normal owned receive is current-bound, so its hidden PID argument can be
  reconsidered through `RustProcess::take_message_owned` and
  `take_native_message_with_residents`. The existing foreign-PID rejection
  remains part of that API until its consumers change together. Cancellation
  also has a genuine unleased target operation: `service_cancelled_receive`
  uses the PID and ends resident access before endpoint retirement and wakes.
  Do not make that path current-only or retain a heap lease through cleanup.
  Any PID-argument cleanup must keep this separate boundary, or split its
  phases explicitly. The direct Process-borrow adaptation alone does not
  remove those parameters.

Add these files to the S1 fence and the host paths to the mirror-audit model
(a Rust host and a fiber among the 2 to 8 residents).

**Typed mailboxes: adapt** through the same bound receive and unleased
cancellation boundaries; the receive contract is unchanged.

**Fibers: unchanged.** The claim moves with the body only through owner
transfer, which already refuses fibers and attached hosts through
`admit_beam_owner_transfer_inventory`. Claim conservation adds one fiber case
to the panic-recovery fault test.

**Embedding, `Node::with_process`: unchanged.** External process scopes reuse
Async admission; owner drop and VM stop terminalize through the owner's close
path, never through a pid-keyed directory close from the caller's thread. The
deleted pid-keyed close entry points have no host-runtime caller.

**`dreamvm:spawn_native`: unchanged.** The child's claim is minted when its
generation publishes; the requester witness that observes another
generation's activation stays a directory read (S1 design, section 1E).

**Distribution: unchanged.** Remote signals and spawns stage through the
arrival ingress, and `admit_selected_dist_spawn_child` loses only its
redundant current-resident re-proof.

**Rustler, doubles, virtual time: unchanged.**

## S2: slot-scoped storage access

**Borrow law: unchanged, and enforced.** `TermRef` keeps its API and now
borrows the segment, so the borrow checker ends every view before a mutation
guard or an append can run. `NativeCall` construction uses argument indexes,
so a BIF that holds argument views while building its result still compiles:
the build happens through the backend after the views' callbacks return.
General reentry (a process-aware BIF calling BEAM) already publishes and
unwinds before child dispatch; the child opens its own segment.

**Native hosts: current boundary.** Prepublication admission scopes build
BEAM, fiber and host tasks in their original term domain. `with_term_scope`
lends the existing heap segment and policy without an extra lease argument.
Native-host callbacks share that typed heap lender and use a facade-local
request cell. Borrowed resident request state and dispatcher slot-entry
clearing belong to active BEAM and generated native-entry consumers. Host
monitoring retains its existing immediate acknowledgement and owner-service
contract.

**Fibers: adapt.** The segment is thread-bound (`PhantomData<Rc<()>>`) and
lives inside one projection, so it cannot survive a fiber park or a scheduler
move. Bootstrap admission retains its original term-domain qualification. The
thread stamp and deferred-poll rules remain unchanged.

**Virtual time: conflict (narrow).** S2 section 7 observes `VmClock` once per
slot and reuses it "by in-slot timestamp needs that tolerate slot
granularity". Under the virtual clock, a test process can call
`dreamvm_test:advance/1` and then start a timer or enter `receive ... after`
in the same slot. A deadline computed from the slot's cached observation is
then earlier than virtual now and fires immediately. Alternative: reuse the
per-slot observation only for microstate and scheduler accounting; timer
deadlines, `erlang:monotonic_time/0,1`, `erlang:system_time/0,1` and
receive-after keep their own reads, which under the virtual clock are one
atomic load. This keeps the whole M9 gain, since the measured observes come
from accounting. Add a virtual-clock test: advance, then `start_timer` and a
`receive after` in the same process and slot, compared against the same
sequence across two slots.

**Typed mailboxes, embedding, doubles, spawn_native, Rustler,
distribution: unchanged.** Rust-side decode runs after borrows end; Rustler
terms are semantic documents built off the heap; wire identity stays a
per-operation observation, so a node rename mid-slot is seen by the next
identity operation (S2 J7).

## S3: bounded effects commit in place

**Embedding: conflict.** S3 replaces the origin index with per-origin jemalloc
arenas and makes every non-jemalloc backend report `erlang:memory` as
`notsup`. Today `dreamvm_alloc::Allocator<A>` observes exactly over any
`GlobalAlloc` (`provider.rs:25-49`), and the crate scope documents that path
for embedders (`docs/crates/dreamvm-alloc.md`, "An embedder that wants the
query must install the allocator"). An embedder on `System` or mimalloc
loses exact memory reporting.

Alternative that keeps both: two placement strategies behind the one
`Allocator<A>` type, chosen by type at compile time, not by a runtime
selector. `Allocator<Jemalloc>` uses origin arenas and the chunk map, as
designed. Generic `Allocator<A>` keeps an exact sharded index in the slim
form S3's probe measured (one hash, no reference count; +196 instructions per
pair against +221 for arenas). The current heavyweight index is deleted
either way. The CLI and the recommended embedding stay on jemalloc and get
the full gain; generic embedders keep exactness at a cost below today's.

**Embedding, many VMs: adapt.** Arena identities are bounded, so unrecycled
arenas can exhaust the process-wide budget. Long-lived
embedders that restart VMs, multi-VM cluster tests and the test harness under
`cargo test` (one process per test binary) can cross that. Recycle an origin's
arena when its VM's accounting is dropped and its live bytes reach zero:
with `dalloc = NULL` every chunk stays in its arena, so reassigning the arena
to a new origin is exact once no block of the old origin is live. An origin
with live blocks after VM drop (a leaked cross-thread value) stays retired.

**Thread homes and tcaches: adapt.** Explicit tcaches are limited to 4093 per
process, one per thread per origin. Scheduler and dirty threads are bounded,
but admitted Thread homes and Tokio workers that allocate under a VM scope
multiply that count. Create explicit tcaches only for scheduler and dirty
threads; other threads allocate with `MALLOCX_TCACHE_NONE` (exact, slower),
and the density qualification at the Thread-home pool bound measures the
cost.

**Native hosts and typed mailboxes: adapt.** Two points:

- Direct application to a quiet receiver must end with the receiver's
  existing wake: the owner-local arrival action the fitting send commits
  today (`try_dispatcher_owner_local_send`, `send.rs:396`, through
  `prepare_owner_local_message_copy`, `crates/dreamvm-process/src/table.rs:3660`).
  For a native host that wake nominates its owner service; skipping it is a
  lost wake, observed as a hang. The S3 law for every new effect kind (alias,
  self, monitor) is "applied and woken exactly as the drain would". The
  script differential gains Async, Thread and serialized-service receivers,
  plus a lost-wake test: a host blocked in `recv` receives an inline alias
  reply.
- The inline envelope is dispatcher-only, so a Rust host's sends and replies
  (`ctx.reply`, typed service replies) stay on settlement. A mixed-language
  call then keeps its extra slots. Lend the same `DispatcherEffects`
  implementation to the host send path (`drive_rust_host_selected_send`,
  `rust_host.rs:1696`), so a host replying to a same-owner BEAM caller takes
  the same direct application. This is one implementation with a second
  caller, not a second path.

**Fibers: unchanged.** Fiber receivers stay excluded from direct application
and take the lane append and trap republication, as today. A later widening
needs its own republication proof.

**`dreamvm:spawn_native`: unchanged.** `NativeSpawn` is an attachment-changing
process-BIF effect and stays on settlement (S3 E11).

**Rustler: unchanged.** `Env::send` same-VM delivery is published by the
scheduler after the call and keeps its path.

**Distribution: unchanged.** Cross-owner and remote targets keep settlement and
Fragment staging.

**Doubles, virtual time: unchanged.**

## S4: native frames and native links

Requirements on the S4 design (the [outline](s4-native-frames-and-links.md)
carries them):

- **No machine frame crosses a handoff.** Native frames stay on the scheduler's
  machine stack only while the slot continues. Every real slot end, general
  reentry, suspension or fiber park publishes the logical state exactly as
  today. This keeps the process contract and means no native frame can be
  resumed on another thread, so ADR 0033's pin needs no new rule.
- **Generated code never runs on a fiber's coroutine stack.** A fiber that
  applies BEAM parks first; the child runs through ordinary dispatch on the
  scheduler stack.
- **The in-slot quiet predicate covers every other producer of runnable
  work.** Continue past budget expiry only when the scheduler has no runnable
  resident, no nominated host owner-service work, no republished fiber trap, no
  staged cross-owner arrival for any of its residents, no due timer (read
  through the installed clock, so virtual time is honored), no I/O readiness or
  dirty completion awaiting delivery, and no system task. One scheduler-level
  pending-work word that every cross-thread producer bumps answers the
  remote part with one load. OTP's `schedule()` checks timers and I/O on the
  same occasion. Without this, Rust hosts, fibers and ports starve behind a
  busy BEAM process.
- **Helpers classify, never guess.** The per-VM helper table admits only
  stateless and env BIFs, binary match commands and allocation. Process BIFs
  with effects (`dreamvm:spawn_native` among them), `wants_process`
  process-aware callbacks, Rustler NIFs (dirty scheduling, `consume_timeslice`,
  module-generation lifetime) and anything that may reenter BEAM are exit-only.
- **Capability presence stays per VM.** Link cells and per-site facts are
  resolved against the executing VM's BIF table. The helper table is a per-VM
  data table reached through the runtime context pointer, not relocations baked
  into text, so a `dreamvm_test` or `dream_extensions` BIF absent from one VM
  can never be reached through text compiled for another, and AOT objects
  carry no VM addresses.
- **Tracing and `save_calls` invalidate.** A trace-pattern change bumps the
  epoch that link cells and per-site facts compare. Per-process call tracing
  is tested in the callee prologue through the S2 obligations word, as OTP's
  breakpoint prologue tests the process's trace flags.
- **Native frame records use the one parent schema.** In-slot frame records
  that GC and introspection walk are the statepoint parent records already
  used for publication; Rust parents and generated parents do not get
  separate stacks.

Verdicts: native hosts adapt (the quiet predicate includes their owner
service); borrow law adapts (helper views are scoped borrows that cannot
enter a future, trap or resource); fibers adapt (the two rules above);
embedding adapts (AOT objects reference the helper table through the context;
the ejected link probe and feature-skew stage cover the new ABI);
doubles and virtual time adapt (per-VM resolution, clock-read quiet check);
`spawn_native` and Rustler adapt (exit-only classification); distribution
unchanged (remote sends refuse to the host).

## S5: bounded data operations

Requirements on the S5 design (the [outline](s5-bounded-data-operations.md)
carries them):

- **Fencing covers every mover.** While a codec continuation holds raw words,
  the owning process's heap must not move: no collection, no growth, and no
  inbox import into the heap. Arrivals stay in their Fragment or ingress until
  the fence lifts; `erlang:garbage_collect/1,2` requests are deferred and
  answered afterwards, as OTP delays them while `erts_set_gc_state` is off; an
  exit drops the continuation without unfencing work.
- **Preserving minor collection roots everything the current one roots,** plus
  S4's in-slot native frame records: Rust parent records, the native mailbox
  detach session's partial owners, yielding root slabs that remain, Fragment
  attachments and pins.
- **Literal purge scans every holder of a literal word**: process heaps,
  inbox Fragments with literal sidecars, parked Rust and generated parents,
  and persistent terms. `OwnedTerm` values are detached copies and never name
  the literal range.
- **Promotion changes observables toward OTP.** `heap_size`,
  `total_heap_size`, `garbage_collection` and `garbage_collection_info` become
  OTP-shaped; each is differential-tested.

Verdicts: typed mailboxes adapt (detach-session roots are named in the
preserving collector's root set, and Rust-side decode is unaffected); all other
capabilities unchanged. Distribution encodes off-heap through `dreamvm_etf`
already and is not fenced; S5 may let it share the bounded codec core later.

## Changes this analysis requires of S1 to S3

These are folded into the S1 to S3 designs and ADRs 0060 and 0061, which are
the source of truth; the table records where each came from.

| Design | Change |
| --- | --- |
| S1 | Add the host drive (`rust_host.rs:2793`, `:2824`, `:2849`), the host gate release (`process_kernel.rs:3363`), `RustProcess::take_message_owned`, `take_native_message_with_residents` and `TaskBridge` to the fence and to the C7 binding cutover. Mint and consume the claim in one cutover; drop the shadow-proof hook. Add a Rust host and a fiber to the mirror-audit model. |
| S2 | Thread the scheduler term lease to the prepublication admission scopes (`table.rs:13715`, `:13729`) and the host drive binding. Restrict the per-slot clock observation to accounting. Add the virtual-clock same-slot test. |
| S3 | Keep an exact slim index for generic `Allocator<A>` backends; recycle drained origin arenas; explicit tcaches only for scheduler and dirty threads. Require the receiver wake in direct application, add native-host receivers to the script differential and a lost-wake test, and lend the effect interface to the host send path. |

## Interop checks per stage

Each stage's acceptance adds these to its own laws:

- the process-homes example and `fiber_integration`, `fiber_thread_pin` and
  `tokenboard_fiber_tier` acceptance;
- same-pid apply from Async, Thread, Fiber and a serialized service, with
  queued mail inspected before, during and after the switch;
- typed `call` and `reply` between a Rust host and a BEAM gen_server on the
  same scheduler and across schedulers;
- `Node::with_process` with cancellation and VM stop;
- `beam_veneer` absence and presence, and `virtual_clock` tests;
- the Rustler stock-NIF differential, linked-callback lifecycle consumer and
  external-facade UI tests;
- a remote-node send, monitor, exit and spawn to a busy process;
- the SDK consumer modes (default, native-only, feature-unified) and the
  feature-skew stage.
