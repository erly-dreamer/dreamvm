# 03 -- Env and suspension: the typestate, the verbs, the borrow law

`Env` is the single handle through which native code reaches privileged
VM effects. There is no ambient authority: no `Env`, no VM access. v0.8
widens the shipped `Env` (which is already the non-suspending pole)
with a typestate parameter and a suspend surface.

## The typestate

```rust
pub struct Env<'a, S = CanSuspend> { .. }    // S: sealed marker
pub type BifEnv<'a> = Env<'a, NoSuspend>;

impl<'a, S> Env<'a, S> {                     // common surface, every context
    fn self_pid(&self) -> Pid;
    fn send(&mut self, to: impl IntoDest, msg: impl Encode) -> Result<(), SendError>;
    fn link(&mut self, ..); fn monitor(&mut self, ..) -> Ref; fn demonitor(&mut self, ..);
    fn exit(&mut self, ..);
    fn start_timer(&mut self, ..) -> Ref;    // + send_after / cancel_timer / read_timer
    fn charge(&mut self, n: u32); fn should_yield(&self) -> bool;
    fn apply(&mut self, f: FunHandle, args: ..) -> Result<Term_, Exception>; // non-suspending re-entry
}

impl<'a> Env<'a, CanSuspend> {               // fiber tier only
    fn call<R: Request>(&mut self, to: impl IntoDest, req: R) -> Result<R::Reply, CallError>;
    fn call_nb<R: Request>(&mut self, ..) -> PendingReply<R::Reply>;   // scatter half
    fn eval<T: Decode>(&mut self, mfa: Mfa, args: impl EncodeArgs) -> Result<T, EvalError>;
    fn offload<T: Send>(&mut self, f: impl FnOnce(&CancelToken) -> T + Send) -> Result<T, EvalError>;
    fn sleep(&mut self, ms: u64);
    fn checkpoint(&mut self);                // voluntary yield point
}
```

- A `#[bif]` body receives `&mut BifEnv` and **cannot name** a suspend
  verb -- misuse is a compile error (a sealed `IsSuspendable` bound with
  a `#[diagnostic::on_unimplemented]` message explains why: a BIF
  expresses waiting through its return value, never by parking). The
  marker monomorphizes away; the `NoSuspend` pole is byte-for-byte the
  shipped `Env`.
- The suspend verbs are the fiber tier's product: each parks the fiber
  (freeing the scheduler thread), registers its wake source, and
  resumes with a typed result. Verb errors convert `Into<ExitReason>`
  so `env.call(..)?` reads as "exit with this failure" -- the
  let-it-crash default with zero ceremony.
- `apply` exists on BOTH poles and on both it is the non-suspending
  in-process re-entry: a callee that suspends raises the catchable
  `error:{inline_apply_suspended, MFA}` (substrate delta R6, shipped
  with the first inline consumer). Inline apply runs on YOUR process,
  YOUR reductions, YOUR fate -- capability does not change with tier.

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
  its message's detached off-heap backing (the send path detaches every
  cross-process message; receive moves that root out of the inbox into
  the `Delivery`). These borrows are sound across suspends -- no
  collection moves detached storage -- and the borrow checker permits
  them, because `&Delivery` does not conflict with `&mut Env`:

  ```rust
  let d = fib.recv::<Inbound>()?;       // Delivery owns its backing
  let body: &[u8] = d.borrow()?;        // borrows &Delivery, not env
  env.call(peer, Validate { .. })?;     // ok -- AND sound
  process(body);                        // still valid after resume
  ```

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
