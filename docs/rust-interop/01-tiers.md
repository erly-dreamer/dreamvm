# 01 -- Tiers: where native code runs

One substrate, four process homes, two call-entry shapes. The homes
differ in exactly one load-bearing dimension -- **who owns the stack**
(VM / tokio / OS / none) -- and everything else (pid, mailbox, links,
monitors, supervision, introspection) is identical by construction.
Teams pick a home per process type, not per project.

## The two call-entry shapes (not processes)

Native code that runs *inside someone else's process* -- a BIF call --
has two entry shapes, unchanged from the shipped substrate:

- **Fast bare-`Term` entry.** A pure BIF (reads args, returns a value)
  compiles to a body returning `Term` with no `Env` constructed. The
  boundary adds zero cost to this path; a dispatch micro-bench guards
  it. This is a hard gate, not an aspiration.
- **Full entry.** Anything that raises, traps, or drives a closure.
  The author writes `Result<Term, Exception>` (or returns a trap via
  the I/O seam); the macro lowers it onto the internal outcome
  protocol. Authors do not see or name `NativeOutcome` -- it is an
  interpreter-internal type (see `03-env-and-suspend.md` for the
  author-facing surface).

`#[bif]` bodies receive `&mut BifEnv` (the non-suspending `Env` pole)
and cannot suspend -- misuse is a compile error, not a runtime fault.
Waiting is expressed through the return value (a trap future), never by
parking.

## The four process homes

### Home 1 -- erly-hosted service (the DEFAULT)

A supervised, service-shaped Rust process: implement the erly
`GenServer` trait (init / handle_call / handle_cast / handle_info /
handle_sys / terminate) and run it on DREAM's substrate transport. This
is **wiring, not new design**: the cores (`erly-genserver-core`,
`erly-supervisor-host-core`) exist, are substrate-generic, carry
cross-substrate differential tests, and DREAM's `DreamSubstrateTx`
already passes their conformance battery (seven first-party hosts run
this way in production today, across eight supervised task spawns).

Properties: runs as a tokio-side task with a real pid; reduction-fair
by construction (never occupies a scheduler thread); pays slot-boundary
latency per VM interaction. Full OTP semantics -- all four restart
strategies, shutdown escalation, `sys` answering -- come from the erly
cores, already validated against OTP source. An Elixir supervisor
supervises it with an ordinary child spec; an Elixir caller reaches it
with an ordinary `GenServer.call`.

Use it for: pool managers, bridges, protocol servers, long-lived
service logic. When in doubt, start here.

Two callback-tier honesty notes from the ergonomics walk: (1) replying
is a two-step (`from.reply(env, v)` then `Flow::NoReply`) rather than
OTP's inline `{reply, R, State}` -- an accepted wrinkle, because the
side-effect `ReplyTo` is precisely what makes per-request-variant
typed replies work; and (2) OUTBOUND calls from a callback need a
threaded `ServiceClient` handle -- a `NoSuspend` callback env
deliberately has no call verb, so "call another service from
handle_call" is served by the client handle + the defer discipline
(`04`), and threading that handle into the callback context is a named
C1/C2 design task, not an accident. Registered service types carry a
`const NAME` (walk-adopted; `IntoDest` accepts it) so addressing is
one source of truth instead of a stringly-typed whereis.

### Home 2 -- fiber (the headline: blocking-looking Rust)

A closure running on a VM-owned stack that suspends at every waiting
point and frees its scheduler thread:

```rust
ProcessSpec::sync("planner", |fib: &mut Fiber| -> Result<(), ExitReason> {
    let mut arena = Arena::new();          // !Send scratch, a plain local
    loop {
        match fib.recv::<Inbound>() {      // parks the FIBER, not the thread
            Delivery::Call { msg, from } => {
                let policy = rules::corridor_policy(fib.env(), zone)?; // suspends
                from.reply(fib.env(), plan(&mut arena, msg, policy))?;
            }
            ...
        }
    }
})
```

No `async`/`await`, no `Send` bounds, borrows across suspends governed
by the borrow law (`03-env-and-suspend.md`), plain `?` error flow. The
suspend verbs (the canonical set lives in `03`) and the `Fiber` receive
verbs each park the fiber and register a wake source; the scheduler
thread moves on. Fiber processes run with OTP's
`message_queue_data = off_heap` set at spawn -- part of the tier
contract; it is what makes received-message borrows suspend-safe (`03`).

Mechanically: a stackful coroutine wrapped as a trap future living in
the process's existing trap slot; each poll resumes the fiber to its
next suspend. The load-bearing claims were **spike-verified against the
real coroutine crate** (2026-07-11): forced cancellation of a suspended
fiber unwinds and runs destructors; a panic propagates cleanly across
the stack switch (mapping to the `{rust_panic, Msg}` exit); the
fiber-as-future shape works with a suspend/resume round trip measured
in single-digit ns (release); coroutines are `!Send` by construction,
so thread migration is type-forbidden. And the COMPOSITION was proven
against the real scheduler (`spikes/fiber-integration`): a fiber parked
in the shipped trap slot frees its scheduler thread while siblings
run, resumes through the normal trap path, runs its stack destructors
under the real kill path, isolates its panics, and homes resume-built
terms correctly under the copying-collector flip -- zero new VM seams;
D3's four named work items are in `10-increments.md`. One timing note
from the proof: the fiber body first executes at its first poll (one+
slots after spawn installs the trap), so pre-first-suspend compute is
charged in-slot then, not at spawn.

**Pinning.** A fiber is pinned to its home scheduler for life, and the
work-stealing path respects a non-stealable flag (substrate delta R5).
Pinning is what makes the tier sound: "no TLS-cached address survives a
migration" is statically unprovable for arbitrary Rust, so the design
removes migration instead (the ecosystem's goroutine-style crates make
spawn `unsafe` over exactly this hazard; DREAM does not). Two stated
consequences: fiber code must not stash VM/scheduler context in ambient
thread-locals (there is no reason to -- state lives in locals and
`Env`), and a pathological fleet of CPU-bound fibers cannot be
load-balanced after spawn -- placement happens at spawn time only. Both
are documented sharp edges of the tier, not surprises. The opt-in
escape is the mobility contract (`05-lifecycle.md`): a fiber that
implements `Hibernate` can be asked to yield its state at a quiescent
point and be respawned on another scheduler (state moves by value; the
stack is dropped, never moved) -- pinning stays absolute for the stack,
while opted-in processes regain rebalanceability the BEAM way.

**Stacks.** Reserve generously, commit lazily. Spike data: 1000 idle
fibers with reserved stacks commit ~4 KB RSS each -- idle cost tracks
touched depth, not reserved size -- so the default reservation is large
(1 MiB-class) and deep recursion gets headroom instead of an abort.
Per-spec `stack_size(..)` tunes it. At v1, guard-page overflow still
aborts the VM: mitigated by the generous default, a debug-build
red-zone probe (the interpreter's existing recursion-guard pattern),
and loud documentation; a per-fiber overflow kill via the coroutine
crate's trap handler is the evidence-gated hardening step (v0.9). One
more documented edge from the spike: a panic inside a user `Drop`
during a fiber's forced-unwind cancellation is a double panic and
aborts -- destructors must not panic (the same class every BEAM
deployment accepts for C NIFs, stated because the fiber kill path makes
it more reachable).

**GC invariant.** A suspended fiber's stack must never hold a bare
young-heap term: the public API makes this structural -- borrowed views
are lifetime-invalidated at suspends, and everything ownable across a
suspend is detached (`OwnedTerm`). This is stated as a soundness
checklist item, not a convention (a mainstream WASM runtime shipped
exactly this bug: suspended fiber stacks invisible to the collector).

Stability: the fiber tier ships in v0.8 at **experimental** stability
tier, sequenced after the async/thread tiers (see `10-increments.md`);
async + thread provide full capability parity, so the fiber tier's
schedule risk is quarantined from the milestone's.

### Home 3 -- async task

`ProcessSpec::async_fn`: a tokio task that IS a pid. Any async crate
works; fairness is free (it never occupies a scheduler thread); the
cost is slot-boundary latency and async coloring. This is the natural
home for I/O-fan-out shapes (socket ingest, HTTP clients) and for teams
already fluent in async Rust. Replies from off-VM context go through
the `Node` handle (`from.reply_via(&node, ..)`).

### Home 4 -- OS thread

`ProcessSpec::thread`: a real OS thread with a pid. Genuine blocking is
legal; zero magic; bring-your-own-everything. The home for FFI-heavy
code and blocking C libraries. The `Node` handle's `*_blocking` twins
exist for exactly this tier.

**The data-plane pattern (Homes 3/4 below the fabric).** For
streaming/switch-shaped systems, the per-packet path should cross NO
process hop at all -- a hop costs 2+ orders of magnitude even in raw
tokio (`15-performance.md`). The blessed architecture: the CONTROL
plane lives on the process fabric (Home 1 services or BEAM code --
session setup, routing tables, orchestration), and the DATA plane runs
as thread/async-tier pids whose packet loop never sends a message --
sharing state with the control plane through ETS / persistent_term /
atomics, and remaining supervised, introspectable, memory-budgeted
citizens the whole time. This is the classic control/data split (how
telecom switches were always built), with both halves finally in one
node and one supervision tree.

**Correctness bound:** the thread tier runs on a bounded pool with a
hard ceiling and backpressure at spawn -- never thread-per-call. The
cgo lesson is taken as design input: unbounded blocking-thread growth
is a crash mode, not a tuning knob.

### The specialist: in-scheduler `NativeProcess`

The trait home (`init` / `handle_message(&mut Env, Term) -> Flow` /
`terminate`) for latency-coupled, VM-internal shapes -- driver loops,
dispatch replacements -- that must run on the scheduler thread with raw
terms and hand-rolled reduction charging. It is deliberately the
narrow door: if the process is service-shaped, Home 1 wants it; the
specialist exists so VM-adjacent machinery has a first-class home
without dragging the whole service API onto the hot path.

## The two-home rule (ratified)

Earlier drafts left "where does a Rust gen_server run?" half-open. It
is now ratified: **the default home for supervised Rust services is the
erly-hosted tier (Home 1); the in-scheduler specialist exists only for
latency-coupled VM-internal shapes.** DREAM does not grow a second
gen_server implementation over `NativeProcess` -- the erly cores are the
single behaviour layer (duplication there is exactly what ADR 0012
retired), and the run-queue-integration substrate delta applies to the
specialist only.

## The scheduler-guarantee ladder

What "native code cannot starve BEAM" actually means, rung by rung:

1. **Structural isolation (the defaults).** Homes 1/3/4 never occupy a
   scheduler thread; the fiber suspends at every platform interaction;
   dirty work offloads to the blocking pool. A default-shaped native
   process cannot stall a scheduler.
2. **Suspension at every waiting point.** Every suspend verb and every
   trap frees the scheduler thread; there is no blocking wait on any
   in-scheduler path.
3. **Retroactive accounting (substrate delta R3).** The native drive
   pass gains timing + reduction attribution -- buying earlier in-turn
   yield and honest attribution, NOT cross-turn penalties (deficit
   scheduling would be a real BEAM deviation and is not requested).
4. **Watchdog attribution.** A long-schedule event names the native
   type and function, so the one thing the ladder cannot prevent
   (a tight native loop between checkpoints) is at least loudly
   attributed.

Transparent preemption is rejected as unsound (no safepoints in
arbitrary Rust); this ladder is the honest contract, and it is the same
contract OTP offers its own dirty/native code, made legible.
