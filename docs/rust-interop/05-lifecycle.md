# 05 -- Lifecycle: spawn, exit, panics, supervision

## Spawn

`ProcessSpec::{fiber, async_task, thread}` and the in-scheduler registration
(`01-tiers.md`) all mint real pids in one name registry. Pass every typed spec
to `Node::spawn_process`; the home cannot be mismatched at runtime. Common
builders include `link_to_parent`, `trap_exit`, and `init_timeout`.
`stack_size` exists only on fiber specs. Registration of
spawnable types happens via link-time inventory -- no init order, no
manual wiring, name collisions fail at boot, loudly.

The spawn result is a `ProcessHandle`, not a bare off-VM pid. It provides typed
call and send methods while retaining the canonical pid through `pid()` and
`Encode`. This scope exists only at the Rust host boundary; the process itself
still has an ordinary BEAM pid and mailbox.

**Remote native spawn (the homogeneous-cluster superpower).** BEAM can
`spawn(Node, M, F, A)` because code loads anywhere; DREAM can promise
something C BEAM cannot: in a DREAM cluster every node runs the same
binary, so every native TYPE is identically compiled in on every node.
`Node::spawn_on(peer, spec)` is a spawn request against the remote
inventory, gated by the same `build_info` identity check the handoff
uses (mixed-version roll window: schema-gate, refuse-with-reason,
caller falls back). Combined with pg registration and the handoff
contract, native fleets span the cluster and move with deploys --
Orleans-shaped operational reach from three small pieces, none of
which is virtual-actor machinery.

**The init handshake (proc_lib's contract, kept).** OTP's
`proc_lib:start_link` BLOCKS the spawner until the child acks init
success or reports a typed init failure -- it is what lets a
supervisor distinguish "init failed" from "crashed immediately," and
`:transient` restart semantics depend on it. Native specs keep the
contract: a supervised spawn completes only when the process acks init
(Home 1 gets this from the erly core's `init` protocol; fiber/async/
thread specs carry an explicit init phase -- the closure's code before
its first `recv`/loop entry, bounded by the spawner's init timeout,
with failure surfacing as a typed init error to the supervisor, not a
generic crash). This is a spec-level requirement on the D-phase
increments, stated here so no tier ships fire-and-forget spawn.

**The closure's return value IS the exit reason.**

```rust
let spec = ProcessSpec::fiber("signer".parse()?, |fib| -> Result<(), ExitReason> {
    let hsm = Hsm::connect().map_err(|_| ExitReason::shutdown("hsm_unavailable".to_owned()))?;
    ..
    Ok(())        // exit reason: normal
});
node.spawn_process(spec)?;
```

`Ok(_)` exits `normal`; `Err(reason)` exits with that reason (and the
supervisor's restart policy reads it: `:transient` +
`{:shutdown, :hsm_unavailable}` behaves exactly as an Elixir child
would); suspend-verb errors convert `Into<ExitReason>` so `?` is the
let-it-crash default. A panic exits `{rust_panic, Msg}` (below). The
exit-reason variant is the supervisor contract, same as BEAM.

## The panic contract (let-it-crash, honestly)

The guarantees: a native failure kills exactly one process; its state
dies with it; the reason reaches supervisors/loggers; cleanup cannot
escalate to VM death. Status against the shipped tree:

- A `#[bif]` body panic surfaces as `error:rust_panic` to the caller.
- A native-process body panic is caught at its drive boundary and
  becomes an abnormal `{rust_panic, Msg}` exit through the BEAM-
  faithful exit path -- link propagation, monitor DOWN, VM survives.
  `Msg` is a bounded binary (256B cap -- a correctness bound, since
  every linked process receives it).
- A fiber panic propagates cleanly across the stack switch to the same
  contract (spike-verified), and a killed fiber's stack unwinds running
  destructors (also spike-verified).
- Poisoned resources serve `closed`, never torn state; destructor
  panics are caught, logged, and leaked rather than aborted; crash-path
  backtraces are captured; isolated panics keep the daemon quiet.

**The v0.8 close: exit-to-peers (P2).** The one shipped gap: a panic in
a host's tokio drive-task is caught and logged loudly but not yet
translated into a BEAM exit signal -- linked peers see closed channels
instead of `{'EXIT', .., rust_panic}`. This is v0.8-blocking (the
supervision story is not honest without it) and small, with the design
verified against the tree: the supervising watcher already owns the
JoinHandle and the host pid is in scope at every spawn site; on panic
it sends the existing host-op drain a widened terminate op carrying
`Abnormal(rust_panic_reason)`, which runs the same full exit sequence
the in-scheduler path uses (links + monitors fire with the right
reason, within one slot). The queued-signal path is explicitly NOT used
-- hosts do not drain signals. One two-phase spawn site (pg) reorders to
mint its pid first.

**What still kills the VM** (irreducible for full-trust native code,
same classes every BEAM deployment accepts for C NIFs -- strictly safer,
same category): unsafe/FFI memory corruption; allocation-failure abort;
fiber guard-page overflow (v1 -- see the mitigation ladder in
`01-tiers.md`); deliberate `process::exit` or a panic inside a user
`Drop` during unwind (double panic). The last one is more reachable on
the fiber kill path than authors expect: **destructors must not panic**
is documented at the tier, not buried in a footnote.

**Native memory budgets (`max_heap_size` for Rust state) -- the opt-in
that shrinks the second class.** BEAM's answer to a memory-runaway
process is `max_heap_size`: the PROCESS dies, not the VM. The native
analog rides the same counting-allocator instrumentation the
observability design sketches for `rust_memory`: an opted-in process
whose attributed native allocations exceed its declared budget is
killed with a truthful `{memory_exceeded, Bytes}` exit through the
normal path -- supervisor restarts it, VM survives. Guardrails explain
themselves: every runtime self-defense event (this kill, a
bounded-ingress refusal) carries WHAT was limited, WHY, and a
remediation pointer -- never a bare reason atom. This converts the
unbounded-allocation VM-fatal class into ordinary let-it-crash for
every process that opts in. Enforcement is only as honest as
attribution (per-process allocation tagging is straightforward for
fiber/in-scheduler homes, subtler for shared tokio-side tasks -- the
design work of increment F2); accounting is never default-on (the
counting allocator is an opt-in build, per the observability doc).

Build prerequisite: `panic = "unwind"`. The assembly generator refuses
a manifest that sets `panic = "abort"`; embedded hosts carry the same
requirement in their contract.

## Supervision from the Elixir tree

A native process is an ordinary child:

```elixir
children = [
  SkutterWeb.Endpoint,
  # The SHIPPED spelling: `dreamvm:spawn_native/3` is start_link-shaped,
  # so a native process is an ordinary MFA child spec -- no shim, no
  # package dependency, and it works in a stock daemon today.
  %{id: :skutter_planner,
    start: {:dreamvm, :spawn_native, [:skutter_planner, [], :skutter_planner]},
    restart: :permanent},
  {Skutter.Fleet.Twin, []}
]
Supervisor.init(children, strategy: :rest_for_one)
```

The `{DreamVM.Native, type: :skutter_planner}` sugar above it is
DEFERRED, not dropped: it is a two-line `child_spec/1` wrapper around
exactly the MFA above, and it needs a home -- DREAM ships NO
Elixir-facing package today (verified 2026-07-12: every `.ex` in the
tree is a test fixture or the acceptance demo). Shipping one is a
PACKAGING decision (hex name, versioning, release coupling), not an
interop one, so the interop layer stands on the MFA spelling and the
sugar rides whenever/if DREAM ships an Elixir package. Nothing is
blocked by its absence: restart strategies, shutdown escalation, and
intensity limits all work on the MFA child spec.

Restart strategies, shutdown escalation, intensity limits -- all the
supervisor's, unchanged; the native process participates through the
same exit-signal fabric as every other pid. Rust-side, service
processes get the full behaviour treatment from the erly cores (Home 1
in `01-tiers.md`): `init` failure semantics, `terminate` on shutdown
with the BrutalKill/Timeout/Infinity ladder, `handle_sys` so `:sys`
tooling works.

**Rust as supervisor:** build a `SupervisorSpec`, add gen-server children or
restartable process-home children with `Child::process`, and start it through
`Node::spawn_supervisor`. The returned `ProcessHandle` belongs to the same VM as
the `Node`. A process-home child is a factory, not a single `ProcessSpec`,
because every restart needs a fresh `FnOnce` body:

```rust
let worker = Child::process(worker_id, move || {
    ProcessSpec::thread(worker_name.clone(), move |mut ctx| {
        // ... blocking receive loop ...
        Ok(())
    })
})
.restart(RestartType::Transient);

let supervisor = node.spawn_supervisor(
    SupervisorSpec::new(RestartStrategy::OneForOne).child(worker),
)?;
```

Process-home init acknowledgements are awaited by the supervisor task, not by
the scheduler thread. Thread children share the `DreamConfig::thread_ceiling`
configured for their `Node`. Rust-authored supervisors do not require an OTP
code path. Supervising arbitrary BEAM `{M, F, A}` children is not yet exposed;
the erly core makes that reachable later without a second supervisor engine.

## Restart-time state (the code_change question)

Native crate upgrades roll via supervised restart + rolling deploy
(`06-imports.md` and `07-assembly.md` carry the reload story). On
restart there is no live in-memory state to migrate -- so there is no
native `code_change`, and that is BEAM-faithful: OTP runs `code_change`
only on in-place hot upgrade, never on crash-restart. (Related trap
worth one sentence: OTP supervisors do NOT re-run `init/1` on a hot
reload either -- child specs are frozen at startup; a Rust-hosted
supervised subtree inherits exactly that semantics, and spec changes
take an explicit update, not a reload.) The migration
story is **init-from-durable-state**: the process reconstructs from
persistent_term / ETS / its supervisor's handoff in `init`, exactly as
a restarted gen_server does. A `#[migrate]`-style
typed state migration belongs to a future in-place-swap tier (dev
reload / WASM), where old state actually survives a code change.

## Hibernation and handoff (opt-in mobility)

The pinning and node-locality rules say a native process's STACK never
moves -- across threads (unsound: TLS, `!Send` locals) or across nodes
(impossible: the code is in the binary). BEAM's own answer to both was
never to move stacks either: `erlang:hibernate/3` DISCARDS the stack
and keeps a continuation + state, and cross-node mobility in OTP has
always been state handoff (distributed-application takeover, the
gen_server successor idiom), not process migration. The opt-in mobility
contract rides exactly those precedents: **the state moves, never the
stack.**

The contract has one concept and two tier-shaped faces (the state
type's bounds are the whole contract: `Encode + Decode` so it can
cross versions and nodes as a term; `Send` so the same-VM rung can
move the Rust value directly):

```rust
// Home-1 face: struct-shaped, for callback-style processes.
pub trait Hibernate: Sized {
    type State: Encode + Decode + Send;       // map-shaped by convention
    fn hibernate(self) -> Self::State;        // at a quiescent point
    fn resume(state: Self::State) -> Result<Self, ResumeError>;
}

// A future mobile-fiber API would make state explicit at the closure
// boundary. The current fiber API remains pinned and returns ExitReason.
pub enum Outcome<S> { Done,                   // exit normal
                      Handoff(S) }            // yield state; runtime owns the move
```

- **Service tier (Home 1): nearly free.** A gen_server callback module
  holds no stack between callbacks BY CONSTRUCTION -- its callback
  state IS the hibernatable state, and it implements `Hibernate`
  directly. Hibernate = encode + drop; resume = init-with-state. This
  is the tier where mobility lands first and cheapest.
- **Fiber tier: opt-in shape.** A mobile fiber uses the
  state-in/state-out spawn shape: its loop is factored around an explicit
  state value, and a handoff request (observed at `recv`, like any control
  message) is
  answered by returning `Ok(Outcome::Handoff(state))` -- the typed
  state rides the return value, which is why the mobile closure has
  its own signature rather than overloading `ExitReason`. The runtime
  then owns the move; the stack is simply dropped
  (cancellation-unwinds-destructors is spike-verified). Fibers that do
  not opt in stay pinned for life, exactly as `01-tiers.md` documents.
  Reaching quiescence is the author's obligation -- the same
  obligation `erlang:hibernate` has always placed on BEAM code.

What the runtime does with a yielded state, by distance:

1. **Same-VM rebalance (cross-scheduler).** No encoding at all:
   `State: Send` moves by value; respawn the closure on the target
   scheduler with the state. This is the opt-in escape from the
   pinned-hot-fiber load-imbalance edge -- cheap enough for actual
   rebalancing.
2. **RAM reclaim (the classic hibernate).** Encode-or-hold the state,
   drop the stack, park as a stub; resume on next message. The
   BEAM-parity use (`erlang:hibernate`'s original purpose), relevant
   for large idle fiber fleets.
3. **Cross-node handoff (the rolling-deploy story).** The takeover
   choreography, BEAM-faithful at every step: spawn the successor on
   the target node in resuming mode; origin reaches quiescence and
   yields its state term (canonical ETF across dist -- the encodings
   were already wire-canonical); successor `resume(state)`; the
   registered/global/pg identity re-registers to the successor; origin
   exits `{shutdown, {handoff, Node}}` -- links and monitors fire with
   a truthful reason, and in-flight messages to the OLD pid are lost
   exactly as BEAM loses sends to any dead pid (name-addressed callers
   re-resolve; pid-holding callers observe DOWN and retry, the same
   contract every OTP takeover has). No forwarding tail at v1: OTP's
   own takeover does not forward either, and the drain-before-yield
   idiom covers the rest.

**Version skew (the rolling-deploy wrinkle).** During a roll, origin
runs crate v1.2 and target v1.3, so the state term crosses versions.
The map-shaped state convention is the first line (field addition
tolerant by construction); an optional `#[migrate(from = ..)]`-style
upcast hook on `resume` is the second (this is where the deferred
typed-state-migration idea finds its real consumer -- handoff, not
in-place reload). The gate is honest: `build_info`/`verified_against`
schema-checks the target before handing off, and a refused handoff
FALLS BACK to the supervisor restart path (init-from-durable-state) --
so opting in is strictly additive, never a new failure mode.

**Epoch fencing (the zombie-origin case).** The choreography above
assumes the origin reaches quiescence cleanly. The failure the design
must survive is the origin that DOESN'T -- a partition, a stuck fiber,
a supervisor-forced takeover after the handoff timeout -- leaving a
still-alive ZOMBIE that writes to the shared durable state
(persistent_term/ETS/DB) after the successor has resumed. The
precedented fix ships with the contract: every activation carries a
monotonic EPOCH token, minted at spawn/resume and carried on its
durable-state writes; the store-facing write path refuses a stale
epoch (`{error, stale_epoch}`), so a zombie's late writes bounce
instead of corrupting. Forced takeover = successor resumes at epoch
N+1 and the zombie is fenced the moment it next touches state, whether
or not it ever learns it lost. (Same mechanism Orleans uses for
grain-activation fencing; here it is one token + one comparison on the
opt-in mobility path only -- non-mobile processes never see it.)

**Scope boundary vs OTP's distributed applications.** The handoff
contract is RUNTIME-DRIVEN peer handoff; it deliberately does NOT make
a native process a distributed-application root. dist_ac's protocol
(the application restarting on another node with
`{takeover, Node}` / `{failover, Node}` start types) stays a BEAM-side
concern: a native process participating in such an application is
started by its (BEAM) application's supervision tree and recovers via
init-from-durable-state; it does not receive StartType. If a real
consumer ever needs a native dist-app root, surfacing StartType to
native init is a small additive step -- named here so the gap is a
decision, not an omission.

**Perf honesty.** A handoff costs encode + transfer + respawn -- a
large message send plus a spawn. That is seconds-irrelevant for its
use cases (rolling deploys, drain-before-maintenance, RAM reclaim) and
wrong for hot-path load balancing across nodes; the same-VM rung is
the only one cheap enough to call rebalancing. Slower than moving
native memory would be -- and the BEAM way: the OTP building blocks,
supercharged, rather than a bespoke unsound migration.

## What F1 actually established (BUILT -- v0.8)

The design above was written before the tiers were measured. Building it moved
three things from opinion to fact; they are recorded here because they change
what the remaining rungs are for.

**1. The BEAM half of a native hibernate is a NO-OP, and that is now a
measurement.** A native process's messages are `off_heap` (forced at
`spawn_rust_process`), so its BEAM-side heap holds exactly zero cells no matter
how much traffic it consumes. There is no BEAM-side memory for a hibernate to
reclaim -- not "a little", none. (That flag is not a tuning choice: it closed a
real unbounded leak. A native process runs no bytecode, so it never reaches the
interpreter's slot-boundary GC -- DREAM's only collection point -- and under the
default `on_heap` residency every message copied into its young region stayed
there forever. Measured before the fix: 5000 messages consumed, mailbox empty,
200_000 cells retained, on every native pid on the node.)

So a native hibernate is ENTIRELY about the Rust state. That is the half no
BEAM-level hibernate has ever been able to reach, and it is the half that
matters.

**2. Rung 1 (same-VM rebalance) is a FIBER-ONLY problem.** A service-tier process
is a tokio task on a work-stealing runtime: it is already rebalanced across
threads, continuously, by tokio, without anyone asking. The rung exists solely to
unpin a hot FIBER (R5-pinned to its scheduler for the life of the process). It is
not a service-tier feature that happens to land there first; it is a fiber
feature, and it does not exist for the tier that shipped first.

**3. Hibernate is UNREPRESENTABLE for the fiber tier as fibers are shaped today,
and the reason is structural.** A fiber's state is not a value the runtime can
ask for -- it is spread across a live coroutine stack (locals, borrows, the
suspend point itself). "Hibernate" means "discard the stack, keep a small
continuation", and a live Rust stack cannot be reduced to a continuation: there
is no `hibernate(self)` to call, because there is no `self` -- the state IS the
stack frames. The only sound way to discard that stack is to unwind it, which is
cancellation, not hibernation.

This is why a future state-in/state-out API is required for
the fiber tier: it would not hibernate the fiber; it would prevent it from
holding un-yieldable state, by making the loop's state an explicit value that
crosses the closure boundary. That is the honest shape, and it is a fiber-crate
change plus runtime respawn-with-state support. It is not a public API today.

**What shipped (rung 2, service tier).** `dreamvm_host_runtime::{Hibernate,
HibernateAfter, spawn_hibernating_gen_server}`: at a quiescent point the working
state is traded for a dormant one and dropped (Rust frees its allocations), the
process parks on its mailbox, and the next message rebuilds it. `HibernateAfter`
is OTP's `hibernate_after` option and keeps its rule -- the idle deadline lives
on the `infinity` loop only (`gen_server.erl:2320-2325`); a server with a
receive-timeout armed is not idle. A failed `resume` exits through the ordinary
path, so the supervisor restarts it. Opt-in, additive, invisible to a pure-BEAM
observer.

**The one thing rung 2 cannot yet spell.** OTP has two ways to hibernate a
gen_server: the `hibernate_after` OPTION (built) and the `hibernate` ACTION
returned from a callback -- `{noreply, State, hibernate}` (not built). The action
rides the same slot as the receive-timeout in OTP's return tuple, whose Rust home
is `erly_genserver_core::Timeout`. That enum lives in erly and is shared by every
erly substrate, so a `Timeout::Hibernate` variant is erly's call, not DREAM's --
and inventing a DREAM-only side channel for it would fork the behaviour layer
that ADR 0012 exists to keep single. It is one additive variant; it belongs in an
erly increment.

**Rung 3 (cross-node handoff) is unbuilt and unchanged.** Nothing learned above
weakens it; the choreography, the version-skew gate, and the epoch fencing stand
as designed. It needs remote native spawn + the epoch-fenced write path, which is
a program, not an increment.

## Native memory: what can be counted, and what cannot (F2)

`native_info/1` reports `rust_memory => unknown` and `resources => []`. The
question F2 asks is whether those can become real. The answer is not the same for
both halves of it, and the honest version is worth stating plainly.

**What became real: blocking-pool accounting.** Each VM owns its active DREAM
offload count and carries that accounting handle across the blocking boundary.
The daemon and DREAM-owned embedded runtime also set `max_blocking_threads` and
record that exact value, so `pool_size` is their real ceiling. A host-lent or
shared runtime remains `unknown` unless the host provides a trustworthy cap:
Tokio exposes its momentary blocking-worker population, not its configured
ceiling. `in_flight` excludes ordinary async waits and unrelated host jobs, so
it describes this VM's pressure without pretending to describe the whole shared
runtime.

**What cannot be counted from the VM: `rust_memory` and `resources`.** Both are
the same question wearing two hats -- *what is inside this process's Rust state* --
and the VM cannot see inside it. A native process's state is Rust values, not
BEAM terms; nothing the process table holds describes it.

There are exactly three ways to get a number, and each has a real price:

1. **A tagging global allocator.** Record the owner IN each allocation (a header),
   read the owner from a thread-local set around each native callback, and
   increment/decrement a per-process counter on alloc/dealloc. This is the only
   design that produces a truthful always-on byte count, because it is the only
   one where the FREE finds the same counter the ALLOC incremented -- and a free
   can happen on a different thread, later, in a different process's callback.
   The price is paid by the whole VM, not by the processes that opted in: a header
   on EVERY allocation in the binary (interpreter, scheduler, tokio internals --
   30-100% overhead on small allocations) plus atomics on the hottest path there
   is. It also carries a semantic wart that must be stated rather than papered
   over: attribution is by ALLOCATING CONTEXT, not by ownership, so a buffer
   allocated by process A and moved into process B's state stays billed to A
   forever. For the common case (a server builds its own state) the two coincide;
   for anything that hands structures around, they do not. This is why the
   accounting build can only ever be non-default -- which is what
   `08-observability.md` already said, now with the cost worked out. It needs its
   own ADR (it is a global-allocator change, and it interacts with the jemalloc
   default of ADR 0028) and a perf lane to hold it to its evidence.
2. **jemalloc arenas.** DREAM defaults to jemalloc, which can bind an arena per
   THREAD and report per-arena `stats.allocated`. But the service / async tiers
   share tokio worker threads across many processes, so an arena is not a process.
   It maps cleanly onto exactly one tier -- `thread` (one OS thread per process) --
   the least-used one. Not a general answer; noted so it is not rediscovered.
3. **Self-report from where the state lives.** The state answers for itself:
   `fn rust_memory(&self) -> usize` on the state, rendered at the process's next
   quiescent point. Zero cost when nobody asks, no allocator tax, no cross-thread
   attribution puzzle -- and it answers the question an operator actually has
   ("how big is this server's state"), rather than the one the allocator can
   answer ("what did this callback allocate and not free"). It is a self-report,
   so it is only as good as the author's impl -- but it cannot lie BY
   CONSTRUCTION, and it degrades to the honest sentinel for anyone who does not
   implement it.

The third is the one that fits DREAM, and it is not a new seam: it is exactly the
`Inspect` / `dreamvm_native:get_state/1` seam (`08-observability.md`) -- rendering
runs WHERE the state lives, never by another thread poking `!Send` state, with a
`'$busy'` sentinel for a process that does not reach a suspend point. `resources`
falls out of the same mechanism for the same reason: a resource held in Rust state
is not a term the VM can see, so the only pid that can count it is the pid that
holds it.

**The memory-budget kill (`{memory_exceeded, Bytes}`) needs design 1, and only
design 1.** A budget must catch the runaway allocation the author did not intend
-- which is precisely the allocation a self-report does not know about. So the
budget rides the tagging build or it does not exist; it cannot be bolted onto the
self-report. That is the honest dependency, and it is why the budget is not part
of what shipped: it is downstream of an ADR that has not been written.

## The two-home rule, restated

Service-shaped Rust runs erly-hosted (default); latency-coupled
VM-internal shapes run in-scheduler (specialist). One behaviour layer
(erly's), one substrate, no second gen_server implementation. See
`01-tiers.md` for the ratification and its reasoning.
