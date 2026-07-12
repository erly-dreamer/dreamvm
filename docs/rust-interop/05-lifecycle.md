# 05 -- Lifecycle: spawn, exit, panics, supervision

## Spawn

`ProcessSpec::{sync, async_fn, thread}` + the in-scheduler registration
(`01-tiers.md`) all mint real pids in one name registry. Builders:
`stack_size` (fiber), `link_to_parent`, `trap_exit`. Registration of
spawnable types happens via link-time inventory -- no init order, no
manual wiring, name collisions fail at boot, loudly.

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
ProcessSpec::sync("signer", |fib| -> Result<(), ExitReason> {
    let hsm = Hsm::connect().map_err(|_| ExitReason::shutdown("hsm_unavailable".to_owned()))?;
    ..
    Ok(())        // exit reason: normal
})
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

**Rust as supervisor:** v0.8 ships Rust processes as *children* of BEAM
supervisors and, through the erly supervisor-host core, supervision
*of* Rust service trees where the whole subtree is Rust. A Rust process
supervising arbitrary BEAM children is not a v0.8 surface (the erly
core makes it reachable later without new seam capability; trigger: a
real consumer).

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
a restarted gen_server does. (This is why native persistent_term read
access is in the v0.8 scope -- `10-increments.md`.) A `#[migrate]`-style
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

// Fiber face: a mobile fiber is SPAWNED state-in/state-out; the
// closure's return type carries the handoff. (The plain immobile
// fiber keeps FnOnce(&mut Fiber) -> Result<(), ExitReason>.)
pub enum Outcome<S> { Done,                   // exit normal
                      Handoff(S) }            // yield state; runtime owns the move
ProcessSpec::sync_mobile("planner",
    |fib: &mut Fiber, state: PlannerState|
        -> Result<Outcome<PlannerState>, ExitReason> { .. });
```

- **Service tier (Home 1): nearly free.** A gen_server callback module
  holds no stack between callbacks BY CONSTRUCTION -- its callback
  state IS the hibernatable state, and it implements `Hibernate`
  directly. Hibernate = encode + drop; resume = init-with-state. This
  is the tier where mobility lands first and cheapest.
- **Fiber tier: opt-in shape.** A mobile fiber uses the
  `sync_mobile` spawn: its loop is factored state-in/state-out, and a
  handoff request (observed at `recv`, like any control message) is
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

Design status: the contract shapes the state-trait surface now (it is
why `Hibernate::State` reuses the codec and why the `Inspect` and
`Hibernate` renderings must not diverge); the build lands as the
post-acceptance stretch increment (`10-increments.md` F1), service
tier first.

## The two-home rule, restated

Service-shaped Rust runs erly-hosted (default); latency-coupled
VM-internal shapes run in-scheduler (specialist). One behaviour layer
(erly's), one substrate, no second gen_server implementation. See
`01-tiers.md` for the ratification and its reasoning.
