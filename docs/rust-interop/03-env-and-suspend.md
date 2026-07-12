# 03 -- Env and suspension: the typestate, the verbs, the borrow law

`Env` is the single handle through which native code reaches privileged
VM effects. There is no ambient authority: no `Env`, no VM access. v0.8
widens the shipped `Env` (which is already the non-suspending pole)
with a typestate parameter and a suspend surface.

## The typestate

```rust
pub struct Env<'a, S = CanSuspend> { .. }    // S: sealed marker
pub type BifEnv<'a> = Env<'a, NoSuspend>;
// Shorthand: the shipped type is Env<'e, 'a, Proc> (two lifetimes +
// the Proc generic whose cross-process verbs are BifProcess defaults;
// substrate doc 1.7). This design elides 'e/Proc throughout and shows
// only the lifetime + marker that carry the new semantics; the real
// signature gains S as a fourth parameter.

impl<'a, S> Env<'a, S> {                     // common surface, every context
    fn self_pid(&self) -> Pid;
    fn send(&mut self, to: impl IntoDest, msg: impl Encode) -> Result<(), SendError>;
    fn link(&mut self, ..); fn monitor(&mut self, ..) -> Ref; fn demonitor(&mut self, ..);
    fn exit(&mut self, ..);
    fn start_timer(&mut self, ..) -> Ref;    // + send_after / cancel_timer / read_timer
    fn monotonic_time(&self) -> Millis;      // + system_time -- time flows through Env
    fn make_ref(&mut self) -> Ref;           // + unique_integer -- correlation IDs, VM-consistent
    fn charge(&mut self, n: u32); fn should_yield(&self) -> bool;
    fn apply<T: Decode>(&mut self, f: FunHandle, args: ..) -> Result<T, Exception>; // non-suspending re-entry
}

impl<'a, S> Env<'a, S> {                     // suspend verbs: METHOD-level bounds
    fn call<R: Request>(&mut self, to: impl IntoDest, req: R)
        -> Result<R::Reply, CallError>       where S: IsSuspendable;
    fn call_nb<R: Request>(&mut self, ..)
        -> PendingReply<R::Reply>            where S: IsSuspendable;  // scatter half
    fn eval<T: Decode>(&mut self, mfa: Mfa, args: impl EncodeArgs)
        -> Result<T, EvalError>              where S: IsSuspendable;
    fn offload<T: Send>(&mut self, f: impl FnOnce(&CancelToken) -> T + Send)
        -> Result<T, EvalError>              where S: IsSuspendable;
    fn sleep(&mut self, ms: u64)             where S: IsSuspendable;
    fn checkpoint(&mut self)                 where S: IsSuspendable;  // voluntary yield
}
```

**The encoding is load-bearing (spike-verified, do not "simplify").**
The suspend verbs are declared on the GENERIC impl with a per-METHOD
`where S: IsSuspendable` bound -- NOT on an `impl Env<'a, CanSuspend>`
block. The two encodings are semantically equivalent but
diagnostically opposite: an impl-block/concrete-type encoding fails
misuse during METHOD RESOLUTION (a terse E0599 that never renders the
diagnostic), while the method-level bound keeps the method resolvable
so misuse fails as a PREDICATE OBLIGATION (E0277) -- which is what
makes the sealed `IsSuspendable` bound's
`#[diagnostic::on_unimplemented]` message ("a #[bif] body cannot
suspend...") actually appear. rustc-verified in the type-skeleton
spike; the borrow story is identical under both.

(B3 LANDED SHAPE, 2026-07-11: the typestate is on the REAL signature --
`Env<'e, 'a, Proc, S: Pole = CanSuspend>` with
`BifEnv<'e, 'a, Proc> = Env<.., NoSuspend>` constructed via
`Env::new_bif` (carrier `()`, byte-identical); the sealed `Pole` GAT +
`IsSuspendable` diagnostic live in `dreamvm-bif-traits::pole`. Until
C2's first real verb lands, a doc-hidden `__suspend_probe` pins the
method-level-bound encoding, and tribunal F1 is trybuild-promoted
against it; F2/F3 ride C2's arg-slot surface, F5 is promoted in
dreamvm-nif.)

**The canonical suspend-verb set** (stated once, used everywhere):
`call`, `call_nb`, `eval`, `offload`, `sleep`, `checkpoint` -- the six
methods of `impl Env<CanSuspend>` above. The receive verbs (`recv`,
`recv_refs`, `try_recv`) are NOT `Env` methods; they live on the
`Fiber` handle (below), because receiving consumes the mailbox, not
the VM-effect capability. Any doc phrase like "the suspend verbs"
means exactly this set. GOVERNANCE: this surface's central risk is
verb sprawl -- a new suspend verb requires the same walk-level
justification as a new outcome-protocol variant, argued in this doc,
not accreted in code review.

- A `#[bif]` body receives `&mut BifEnv` and **cannot name** a suspend
  verb -- misuse is a compile error (a sealed `IsSuspendable` bound with
  a `#[diagnostic::on_unimplemented]` message explains why: a BIF
  expresses waiting through its return value, never by parking). The
  marker monomorphizes away.
- **What the `CanSuspend` pole carries (the honest delta,
  spike-settled).** The `NoSuspend` pole is the shipped `Env`
  unchanged. The `CanSuspend` pole is NOT free: it can only be
  constructed inside a suspendable activation, and it carries the
  suspension seam -- the coroutine yield handle (fiber) or the
  internal-await producer (in-scheduler). The settled encoding is a
  sealed `Pole` trait with a GAT carrier --
  `NoSuspend::Carrier<'y> = ()`,
  `CanSuspend::Carrier<'y> = Yielder<'y>` (a `&mut`-shaped, invariant
  handle) -- so the carrier is type-level ABSENT on the `NoSuspend`
  pole, and the suspend verbs park through it. The carrier-lifetime
  stress test ran the full tribunal with a real invariant carrier in
  place: green under BOTH lifetime encodings (unified with `'a`, or a
  separate `'y`), and the borrow law's rejections unchanged. The
  reason it is robust is a named invariant (below).
- The suspend verbs each park the caller (freeing the scheduler
  thread), register their wake source, and resume with a typed result.
  Verb errors convert `Into<ExitReason>` so `env.call(..)?` reads as
  "exit with this failure" -- the let-it-crash default with zero
  ceremony.
- `apply` exists on BOTH poles WHERE AN ENV EXISTS and on both it is
  the non-suspending in-process re-entry (typed like `eval`: the result decodes to a
  plain value): a callee that suspends raises the catchable
  `error:{inline_apply_suspended, MFA}` (substrate delta R6, shipped
  with the first inline consumer). Inline apply runs on YOUR process,
  YOUR reductions, YOUR fate -- capability does not change with tier.
  CARVE-OUT (D3 inc 6 adjudication): the FIBER tier gets NO apply --
  apply's contract is the physics of an in-interp execution frame,
  which a coroutine-parked-as-trap structurally lacks; a park+resume
  Desire would be eval wearing apply's name. The fiber's in-process
  capability set is call/eval; the CanSuspend contexts that reach
  apply are the Env-holding ones (the in-scheduler specialist).

**Who may suspend (authoritative; other docs defer here).** The
suspendable contexts are exactly two: the FIBER tier (parks its own
stack) and the IN-SCHEDULER native-receive context (a specialist or
HO-BIF continuation that parks via the internal await outcome). The
async and thread tiers, and any off-VM `Node` caller, NEVER touch the
native-await seam: their `call`/`eval` replies route through the
channel-backed alias (substrate delta R1) and they wait in their own
idiom (`.await` / blocking). One seam per physics: stacks park on the
mailbox-await machinery; tasks and threads wait on channels.

## The two handles: `Fiber`, `Env`, and `Delivery` (the ownership triangle)

A fiber body receives ONE argument, `&mut Fiber`. Everything else
derives from it, and the derivation is what makes the borrow law below
check out rather than read as a double-borrow:

```rust
impl Fiber {
    pub fn recv<T: Decode>(&mut self) -> Delivery<T>;            // consumes from the mailbox
    pub fn recv_refs(&mut self, refs: &[Ref], d: Deadline) -> Result<Delivery<Raw>, RecvTimeout>;
    pub fn try_recv<T: Decode>(&mut self) -> Option<Delivery<T>>;
    pub fn env(&mut self) -> &mut Env<'_, CanSuspend>;           // disjoint reborrow
}
```

- `Fiber` owns the mailbox verbs; `Env` (via `fib.env()`) owns the VM
  effects and suspend verbs.
- `Delivery<T>` is **fully owned**: `recv` REMOVES the message from
  the inbox and moves its backing root into the `Delivery` value. It
  borrows nothing from `Fiber` -- which is precisely why holding
  `&Delivery` borrows while calling `fib.env().call(..)` compiles:
  the `&mut Fiber` reborrow behind `env()` is disjoint from the owned
  `Delivery` on your stack. (`Delivery::borrow` is FALLIBLE --
  `Result<_, ConvError>` -- because the non-message variants (Signal,
  NodeDown...) have no borrowable body. The cure was prototyped and
  REJECTED: moving the backing into per-variant `Msg<T>` wrappers
  kills the fallibility but taxes the marquee one-arm
  classify-and-destructure pattern with mandatory two-level matching
  -- one fallible arm is cheaper. If the wart ever itches, the narrow
  fix is scoping `borrow` to the raw-bearing arms, not wrapping every
  payload.)
- **`Fiber` derefs to its `Env`** (spike-adjudicated over forwarding
  shims: zero duplicated surface, one language mechanism). `Fiber<'a>`
  OWNS its `Env<'a, CanSuspend>` and implements `Deref`/`DerefMut` to
  it, so `fib.call(..)` / `fib.send(..)` / `fib.sleep(..)` resolve by
  auto-deref with no per-verb forwarding methods, and
  `from.reply(fib, value)` coerces at the argument site. This is a
  CONSCIOUS Deref-polymorphism call -- a fiber IS an env plus a
  mailbox, and the whole `Env` surface is deliberately reachable
  through it. Tribunal-verified: the deref borrow is exactly as
  disjoint from an owned `Delivery` as the method form, and the
  borrow-law rejections are unchanged. (D3 residual: if the real
  coroutine integration ever forces `Env` to be re-derived per RESUME
  rather than owned for the fiber's body, `Deref`-to-field becomes
  inexpressible and per-verb shims are the fallback -- the
  carrier-stress result says the body-scoped shape works.)
- Examples in these docs write `fib.recv()` / `fib.call()` freely;
  where they write `env`, it is the `&mut *fib` deref, never a second
  independently-stored handle.

**THE OWNED-DELIVERY INVARIANT (load-bearing; the carrier depends on
it).** Everything above is sound because `recv` returns a `Delivery`
that borrows NOTHING from the fiber or its `Env` -- it owns its
detached backing outright. The carrier-stress test showed this is not
just a design preference but the single fact the whole story rests on:
an invariant `&mut`-shaped carrier inside `Env`, under any lifetime
encoding, can never alias an owned `Delivery` -- but a future
"zero-copy `Delivery`" that BORROWED from the fiber ('a-tied) would
re-entangle them and break the marquee pattern. Any such proposal is
therefore rejected by construction; the ui-test suite guards this with
the carrier present.

This design is externally corroborated: it is the same shape the Python
embedding ecosystem converged on after shipping the ambient version and
proving it unsound (their heap-capability token is now a lifetime-bound
`Bound<'py>`, and their unresolved pain -- the token held across an
`await` -- is exactly what the borrow law below forbids at compile time).

## The borrow law (what makes suspension sound)

**Borrow lifetime == backing lifetime; suspend == unique `Env` borrow.**

Every suspend verb takes `&mut self`. Every borrowed decode ties its
lifetime to its backing:

- **Slot-backed borrows** (call args, terms built this activation)
  borrow `&'a Env`. Holding one across a suspend is a **compile
  error** -- the suspend needs `&mut Env`, and the borrow checker
  refuses. The escape is explicit: `.to_owned()` before suspending,
  one visible call.

  ```rust
  let name: &str = env.arg_ref(0)?;     // borrows &Env (slot backing)
  env.call(peer, Notify { .. })?;       // ERROR: name still borrows env
  let name = name.to_owned();           // the visible copy
  env.call(peer, Notify { .. })?;       // ok
  ```

- **Message-backed borrows** tie to the received `Delivery`, which OWNS
  its message's off-heap backing (receive removes the message from the
  inbox and moves its root into the `Delivery`). These borrows are
  sound across suspends -- no collection moves detached storage -- and
  the borrow checker permits them, because the owned `Delivery` does
  not conflict with the `&mut Fiber` reborrow behind `env`:

  ```rust
  let d = fib.recv::<Inbound>();        // Delivery owns its backing
  let body: &[u8] = d.borrow()?;        // borrows &Delivery, not fib/env
  fib.env().call(peer, Validate { .. })?;  // ok -- AND sound
  process(body);                        // still valid after resume
  ```

**How the message backing becomes off-heap (the honest mechanism).**
This is NOT universally true of the shipped tree and must not be
assumed: today, only cross-scheduler deliveries are detached off-heap
unconditionally; a same-scheduler local delivery is homed into the
receiver's MOVABLE young region unless the receiver runs with OTP's
`message_queue_data = off_heap` flag. The fiber tier therefore SETS
that flag at spawn, as part of the tier contract -- OTP's own storage
lever, shipped machinery, no new mechanism -- so every fiber delivery
is off-heap by construction and the borrow above is sound. (The flag's
OTP-documented trade -- allocate per message, never GC-scan the queue
-- is usually a win for message-driven processes anyway.) Non-fiber
tiers don't need it: they never hold borrows across suspends.

The asymmetry is not API taste; it mirrors the runtime exactly. A
process's own young heap is copying-collected, so a slot borrow held
across a park can dangle; detached message storage is immovable until
its owner drops. The type system forbids precisely the unsound set and
permits precisely the sound one.

**The GC-roots invariant (checklist item).** Because slot borrows
cannot cross suspends and everything ownable across a suspend is
`OwnedTerm`/`Delivery` (detached), a suspended fiber's stack never
holds a collectable heap reference. This is stated as an invariant the
implementation must keep true (and test), not an emergent property: a
mainstream WASM runtime shipped the corresponding bug -- suspended
fiber stacks untraced by the collector -- as a security issue. Any
future API that hands fiber code a rooted-but-movable term must either
root the fiber's frame or detach the term.

**No ambient TLS.** The companion discipline: fiber code must not cache
VM/scheduler context in thread-locals across a suspend. Pinning makes
stale-TLS resume-UB structurally impossible (the fiber never changes
threads), and the API gives no reason to reach for TLS -- state lives in
locals and `Env`. Documented as the tier's defining hazard with the
goroutine-crate precedent (their spawn is `unsafe` over exactly this).

## Timers

The wheel engine is shipped; v0.8 adds access, one contract for all
three consumers (Env verbs, the substrate ops erly cores use, and the
gen_server `{noreply, State, Timeout}` sugar):

- `start_timer(dest, ms, msg) -> Ref` (wrapped `{timeout, Ref, Msg}`),
  `send_after` (bare msg), `cancel_timer -> Option<remaining>`,
  `read_timer`. Local pid/name destinations only (remote arm is an
  error); names resolve at FIRE time; the message is detached at arm.
- **A fired timer is an ordinary message.** No new substrate event
  variant, no separate delivery path -- it arrives through the same
  message seam everything else uses, and `recv`/`recv_refs` see it like
  any other term. The gen_server timeout sugar is host-side over the
  same primitive.
- Native `receive ... after` = `recv_refs(&[], deadline)` -- the
  deadline arm of selective receive (`04-messaging.md`), backed by its
  own wheel kind (`AwaitTimeout`), symmetric with the interpreter's
  receive timer but migration-tracked independently.

## Time flows through Env (the time-warp + sim rule)

`Env::monotonic_time` / `system_time` are not conveniences -- they are
the discipline. Native code that reads OS clocks directly is invisible
to OTP's time-warp machinery (single-time-warp correctness) and
poisons the deterministic-simulation horizon chapter. The rule, stated
once: **native process code takes time (and, where it matters,
randomness) through `Env`/substrate seams, never ambiently.** The
verbs are trivial forwards today; they are what makes native code
time-warp-correct now and sim-mockable later without an API break.
(Utility crates doing their own internal timing are not the target --
the rule governs time that reaches BEAM-visible behavior.) One
documented hazard from OTP's time model: under multi-time-warp the
system/monotonic OFFSET jumps -- native code must never cache
`system_time - monotonic_time`; re-read through the verb (the offset
is monitorable on the BEAM side, and the verb is always current).

Two small identity verbs ride along: `make_ref()` and
`unique_integer()` mint VM-consistent correlation IDs (every
scatter-gather, dedup, and request-tagging pattern wants one; the
substrate already mints both internally -- this only exposes them).
And a precision note on exits: `Env::exit(pid, reason)` is
`exit/2` -- an exit SIGNAL to a peer (trap_exit-able); exiting
YOURSELF is the closure's `Err(ExitReason)` return, which is `exit/1`
semantics. Two different verbs on BEAM; two different spellings here.

## What authors never see

`NativeOutcome` -- the internal outcome protocol the dispatcher matches
on -- is reclassified as interpreter-internal (`pub(crate)`-equivalent
visibility posture). The author-facing surfaces are exactly:

- bif tier: `Result<Term, Exception>` bodies (+ the trap-producing I/O
  seam helpers),
- fiber tier: suspend verbs that return typed results,
- service/async/thread tiers: the erly callback traits and the `Node`
  handle.

The fold stays (one exhaustive dispatch match, no outer `Result`, no
`Clone` landmine), and the reserved `AwaitMailbox` variant becomes
inhabited internally when native selective receive lands -- with no
author-visible type taking a breaking change, which is what reserving
it was for.
