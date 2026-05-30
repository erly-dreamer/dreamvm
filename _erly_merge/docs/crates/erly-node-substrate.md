# erly-node-substrate

**Status:** anticipated (Wave-5 prerequisite of the concurrency
buildout; ADR 0034). Lands -- with the de-risking spike -- *before*
the first OTP-service host (`erly-supervisor-host-blocking` /
`erly-genserver-blocking`).

**Layer:** 6 (sans-io trait crate; below `erly-node-{blocking,tokio}`
at layer 7 so both Node siblings *and* the layer-8 host crates can
depend on it without an upward edge -- finalized against the real dep
graph in `crates/xtask/src/main.rs::layer_map` at build time).

**Dependencies:** `erly-symbols` (identity types: `Pid`, `Reference`,
`Atom`, `NodeName`, `MonitorTarget`), `erly-etf` (`Term` for message /
reason payloads). No `erly-node-*`, no `erly-erldist`, no runtime
(`tokio` / threads / `nix`). Sans-io per ADR 0002.

**Peer-OTP:** n/a (no wire surface; this crate is a pure abstraction
boundary).

## What this crate is

The seam ADR 0034 introduces: a single **sans-io** trait,
`NodeSubstrate`, that the OTP-service host crates target instead of a
concrete `&mut Node`. It is *sans-io applied to the process substrate*
-- the trait exposes only the **non-blocking** operations the host
logic performs (spawn, send, monitor, link, exit, register, timers,
reply); **all *waiting* is driver-supplied** (the consumer polls its own
substrate and feeds events into the host). The trait carries no `recv`,
no `poll(timeout)`, no `await`.

Three runtime shapes implement it from one synchronous definition:

- `erly-node-blocking` -- the driver blocks on `node.poll(timeout)`;
  trait ops are direct `NodeCore` (`Rc<RefCell<…>>`) mutations.
- `erly-node-tokio` -- the driver `await`s its async mailbox / accept
  loop; trait ops mutate the actor / `Arc<Mutex<NodeCore>>` state. The
  `await` lives in the consumer's loop, not behind a trait method, so
  the sync trait suffices.
- A **bring-your-own cooperative scheduler** (DREAM) -- the VM's
  scheduler runs the host logic on the owning thread and yields at
  reduction boundaries; trait ops map onto the VM's process table, and
  the impl charges reductions / yields *inside itself*, invisible to
  the host.

The host crate is the consumer; this crate is the contract. A
BYO-runtime gets erly's supervisor / gen_server / pg / global / code /
io / net_kernel / erpc host-service logic for free by implementing this
one trait (the host-tier analogue of ADR 0029's "what the BYO-scheduler
consumer gets for free" at the codec tier).

## Scope

### In scope

The trait, its associated types, and the value types the operations
take and return that are not already owned by `erly-symbols` /
`erly-etf`. The operation surface is the coarse per-message /
per-lifecycle set the host crates already call on `erly-node-blocking`
(the implementer finalizes the exact signatures against the real Node
API in `docs/crates/erly-node-blocking.md`):

- **Associated types** the host treats opaquely:
  - `Mailbox` -- the inbound-event handle a spawned local pid owns
    (bounded by a small `MailboxLike` trait or surfaced through the
    event-feed model -- decided at build time; the host names it by
    bound, never by concrete type).
  - `ReplyHandle` -- the `Send + Sync` deferred-reply side-channel
    (the `NodeReplyHandle` analogue, ADR 0023).
  - `Error` -- the substrate's typed error
    (`std::error::Error + Send + Sync + 'static`); the host maps it
    into its own error enum via `#[from]`.

- **Identity / allocation** (non-blocking):
  - `self_pid(&self) -> Pid` -- the substrate-owner's own pid.
  - `local_pid(&mut self) -> Pid`, `local_ref(&mut self) -> Reference`
    -- fresh identity allocation.

- **Spawn** (non-blocking):
  - `spawn_local(&mut self, options) -> (Pid, Self::Mailbox)`.
  - `spawn_local_named(&mut self, name: Atom, options)
    -> Result<(Pid, Self::Mailbox), Self::Error>` -- atomic
    allocate-and-register (the operation `erly-genserver-blocking`'s
    `spawn_genserver` already names).

- **Send** (non-blocking, fire-and-forget per OTP `!`):
  - `send(&mut self, target: SendTarget, message: Term)
    -> Result<(), Self::Error>` -- subsumes `send_reg` (the
    `SendTarget::LocalName` / `RemoteName` variants).

- **Monitor / link** (non-blocking):
  - `monitor(&mut self, from: Pid, target: MonitorTarget)
    -> Result<Reference, Self::Error>`,
    `demonitor(&mut self, from: Pid, ref_: Reference)
    -> Result<(), Self::Error>`.
  - `link(&mut self, from: Pid, to: LinkTarget)`,
    `unlink(&mut self, from: Pid, to: LinkTarget)`.

- **Exit** (non-blocking):
  - `exit(&mut self, to: Pid, reason: Term)
    -> Result<(), Self::Error>`.

- **Name registry** (non-blocking):
  - `register(&mut self, name: Atom, pid: Pid)`,
    `unregister(&mut self, name: Atom)`,
    `whereis(&self, name: &Atom) -> Option<Pid>`.

- **Timers** (non-blocking; arm / disarm only, the firing is a
  driver-supplied mailbox event):
  - `start_timer(&mut self, after: Duration, dest: Pid, msg: Term)
    -> Reference`,
    `cancel_timer(&mut self, ref_: Reference) -> Option<Duration>`.
  - These surface the gen_server-timeout and supervisor
    `try_again_restart` back-off needs. (Not yet on the blocking Node
    surface; lands as a Node API extension when the first host needs
    it, per ADR 0031's "Required Node API extensions".)

- **gen_call reply** (non-blocking):
  - `reply_gen_call(&mut self, envelope: &GenCallEnvelope, reply: Term)
    -> Result<(), Self::Error>`.
  - `reply_handle(&self) -> Self::ReplyHandle` -- the `Send + Sync`
    side-channel for deferred replies from a worker thread / task /
    follow-up process (ADR 0023).

- **The `MailboxEvent` delivery model (as a contract, not a `recv`).**
  The host consumes events the *driver feeds in*: `Message(Term)`,
  `Exit { from, reason }`, `MonitorDown { ref_, target, reason }`,
  `NodeUp(NodeName)`, `NodeDown { node, reason }`, and the ADR-0031
  gen_call / sys enrichments (`GenCall { envelope }`,
  `SysCall { from_pid, message }`). The trait specifies the *event
  type* the host handles; it does NOT own a blocking `recv` that
  produces them. The consumer's loop produces events (by blocking,
  awaiting, or yielding on its own substrate) and hands them to the
  host's `handle_mailbox_event`. This is the load-bearing line: keeping
  the wait in the driver is what lets one sync trait serve all three
  runtimes.

- **Owned value types** not already in `erly-symbols` / `erly-etf`:
  `SendTarget`, `LinkTarget`, `GenCallEnvelope` / `GenCallTag` (lifted
  from / re-exported to match `erly-node-blocking`'s shapes so a
  single canonical definition serves both). Where a type already lives
  in `erly-node-blocking`, the canonical home is decided at build time
  to avoid an identity fork (ADR 0004 spirit) -- most likely lifted
  here and re-exported by the Node crates.

### Out of scope

- **Any waiting primitive** (out-of-domain, the whole point). No
  `recv`, no `poll(timeout)`, no `await`, no `select`. Waiting is the
  driver's job; the trait is non-blocking by construction. A host
  operation that genuinely needs to wait inside the trait is the
  signal to revisit the seam (the spike exists to surface this before
  the fleet commits).
- **The VM / scheduler hot path** (out-of-domain). Instruction
  dispatch, the reduction loop, term packing, GC -- those never cross
  this seam. The substrate impl may *charge* reductions inside an op,
  but the loop itself is the consumer's, untouched.
- **Wire encoding / dist protocol** (out-of-domain; that is
  `erly-erldist` and the Node crates). The trait is above the wire:
  `send` takes a `SendTarget` + `Term`, not bytes.
- **Outbound peer management** (`connect` / `disconnect` / pool
  reconnect) (out-of-domain). Establishing peer connections is a Node
  concern, not a host-service-logic concern; the host operates over
  already-connected peers the substrate exposes.
- **`async` trait variants** (out-of-domain per ADR 0034's
  alternatives): an async `NodeSubstrate` would force a function-colour
  split and defeat the cooperative-scheduler consumer. One sync trait.
- **Salsa, tokio, threads** (ADR 0002 / 0003 -- sans-io trait crate).

## Design notes

### Why one sync trait, not an async family

The adapter tier (`erly-erldist`) needs the `trait-variant`
sync-vs-async split because *its* operations (`send` / `poll` over a
socket) intrinsically wait on I/O. `NodeSubstrate` operations do not
wait: they are state mutations against an in-process structure. The
only thing that waits is the consumer's outer loop, and that loop is the
consumer's own code, not a trait method. So the function-colour problem
never arises here, and a single sync trait is correct for the blocking,
tokio, and yielding drivers alike. This is the core asymmetry between
this crate and `erly-erldist`'s adapter traits.

### Generic, not `dyn` (but object-safe where cheap)

Host crates take `&mut impl NodeSubstrate` (or `S: NodeSubstrate` on the
host struct), monomorphizing to the same code the concrete `&mut Node`
path compiles to today -- zero dispatch overhead. The associated types
make full object-safety awkward (associated `Mailbox` / `ReplyHandle`),
so the default consumption form is generic. Where a `dyn`-able subset is
cheap and useful it can be exposed, but the trait is not contorted for
object-safety: the ops are coarse enough that even `dyn` would be lost
in allocation / term-copy noise, so generics are the no-compromise
default.

### Single-threaded on the owning thread

Every op is called single-threaded on the substrate-owning thread,
matching both `erly-node-blocking`'s `!Send` `Rc<RefCell<…>>` model and
DREAM's single-scheduler-per-node model. The trait therefore forces no
locking the concrete path did not already pay. Cross-thread deferred
replies go through the `Send + Sync` `ReplyHandle`, exactly as ADR 0023
specifies for `erly-node-blocking` today.

### Relationship to `erly-node-blocking`'s public surface

The operation surface is a near-mechanical lift of
`erly-node-blocking`'s `impl Node { … }` methods (`local_pid`,
`register_name`, `subscribe`, `send`, `monitor`, `link`, `exit`,
`reply_gen_call`, `reply_handle`) onto trait methods, plus the
spawn / timer extensions ADR 0031 already flags as "Required Node API
extensions." The Node crates' `impl NodeSubstrate for Node` is thin
because **most** operations already exist on today's surface (the sends,
monitors, links, exit, register/whereis, `reply_gen_call` /
`reply_handle`, and the `local_pid` / `local_ref` / `allocate_client_pid`
allocators). The genuinely **new** Node surface is small:
`spawn_local` / `spawn_local_named` (today only the lower-level
`local_pid` + `register_name` exist; `erly-genserver-blocking` already
names `spawn_local_named` as a needed extension) and
`start_timer` / `cancel_timer` (not on the Node surface yet at all).
These land as Node API extensions when the first host needs them.

## Performance budget

**Workload.** Coarse per-message / per-lifecycle operations: one call
per spawn, per monitor, per message reply. Realistic N per second is
bounded by process / message throughput, not by this trait.

**Budget.** Effectively nil overhead (ADR 0034). Built as generics it
monomorphizes to the concrete-`Node` code; even `dyn` would be lost in
the noise of process allocation and ETF term copying. No benchmark
earned at v0.1 (ADR 0015 deferred-with-trigger: a measured per-op
dispatch cost that shows up against a realistic host workload).

## Test strategy

This is a trait-definition crate; its correctness is exercised by its
implementors and the de-risking spike (ADR 0034):

- **The spike's minimal foreign-scheduler stub** -- an in-memory
  `NodeSubstrate` impl with a process table and a fed-in event queue
  (the DREAM shape in miniature) -- lives here (or in the spike's host
  crate) as the canonical "BYO-runtime" reference impl. One trivial
  gen_server host driven by both this stub and `erly-node-blocking`'s
  real impl, unchanged, proves the abstraction.
- **Compile-time guarantees**: doc-tests pin the trait shape (the
  non-blocking signatures, the associated-type bounds) so a future
  edit that sneaks a `recv` / `async` onto the trait fails the
  doc-test, not just review.
- No ADR-0008 differential oracle: this crate has no wire or format
  surface to differentially test. The wire fidelity lives in the Node
  crates and the codec crates beneath them.

## Runtime stance

Sans-io. No threads, no async executor, no I/O handles. A pure
abstraction boundary over `erly-symbols` identity types and `erly-etf`
terms.

## Open questions

1. **Canonical home for `SendTarget` / `GenCallEnvelope` / `LinkTarget`.**
   These exist in `erly-node-blocking` today. To avoid an identity fork
   (ADR 0004 spirit), the obvious move is to lift them here and have the
   Node crates `pub use` them; finalized at build time against the real
   types.
2. **`Mailbox` as an associated type vs an event-feed callback.** Two
   viable shapes for the inbound side (matching ADR 0031's
   "generic handler trait" vs "enriched mailbox" choice). The
   enriched-mailbox / event-feed shape composes more naturally with the
   consumer-drives pattern the hosts already use; decided in the spike.
3. **Timer-op placement.** `start_timer` / `cancel_timer` are not yet on
   the blocking Node surface. Whether they enter the trait at v1 or
   arrive with the first host that needs them is a sequencing call the
   spike settles.
