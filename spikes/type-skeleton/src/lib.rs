//! dreamvm-native -- compile-skeleton spike of the v0.8 Rust<->BEAM interop
//! public API.
//!
//! Every body is `todo!()`. There is no runtime. The point is to hand the
//! PUBLIC type/trait/borrow geometry to rustc and see whether the design's
//! pass/fail claims (03-env-and-suspend.md borrow law, the typestate, the
//! ownership triangle) actually type-check. Internal VM machinery (the `Proc`
//! generic, the second `'e` lifetime, the real term word) is collapsed to
//! honest placeholders; the public borrow story is preserved exactly.
//!
//! Simplifications vs the shipped substrate, called out so nobody mistakes
//! this for the real tree:
//!   - `Env<'a, S>` elides the shipped `'e` lifetime and `Proc` generic
//!     (03 says the real type is `Env<'e, 'a, Proc, S>`); only the lifetime +
//!     marker that carry the new semantics are modelled.
//!   - the VM-internal `Term(u64)` word is never public; `TermRef`/`OwnedTerm`
//!     hold placeholder payloads.

#![allow(dead_code, unused_variables, clippy::needless_lifetimes)]

use std::marker::PhantomData;

// ===========================================================================
// Identity and scalar placeholders (erly-symbols-wrapped in the real tree)
// ===========================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Pid(u64);
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Ref(u64);
#[derive(Clone, Copy)]
pub struct Millis(pub i64);

#[derive(Clone)]
pub struct NodeName(String);
#[derive(Clone)]
pub struct Mfa {
    pub module: &'static str,
    pub function: &'static str,
    pub arity: u32,
}
#[derive(Clone, Copy)]
pub struct FunHandle(u64);
#[derive(Clone)]
pub struct NodeInfo {
    pub reason: OwnedTerm,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Sig {
    Term,
    Hup,
    Usr1,
}

/// A voluntary-cancellation token handed to `offload` closures.
pub struct CancelToken(());
impl CancelToken {
    pub fn is_cancelled(&self) -> bool {
        todo!()
    }
}

/// Selective-receive deadline.
#[derive(Clone, Copy)]
pub struct Deadline(Millis);
impl Deadline {
    pub fn ms(_ms: u64) -> Deadline {
        todo!()
    }
    pub fn never() -> Deadline {
        todo!()
    }
}

// ===========================================================================
// Terms and the codec (02-terms-and-codec.md)
// ===========================================================================

/// Placeholder for the detached, immovable off-heap backing an `OwnedTerm`
/// (and a message-backed `Delivery`) owns. `Send` by construction -- it is the
/// one storage class that may cross threads / a suspend.
#[derive(Clone)]
pub struct OffHeapRoot(u64);

/// THE borrowed view. `Copy`, word-sized, read-only. `'a` == the lifetime of
/// its BACKING (a call slot / current heap => &Env; a message => &Delivery; a
/// detached term => &OwnedTerm).
///
/// Deliberately `!Send` + `!Sync`: the phantom carries `'a` (via `&'a ()`) AND a
/// raw pointer (`*const ()`, which is neither `Send` nor `Sync`), modelling "a
/// view points into thread-local heap." This is the type-level spelling of 02's
/// law "the only term shape that may cross threads is `OwnedTerm`."
#[derive(Clone, Copy)]
pub struct TermRef<'a> {
    word: u64,
    _backing: PhantomData<(&'a (), *const ())>,
}

/// Owning, heap-independent (detached off-heap), `Send`. The only term shape
/// that may cross threads or live across a suspend.
#[derive(Clone)]
pub struct OwnedTerm {
    root: OffHeapRoot, // Send => OwnedTerm: Send by auto-derivation
}
impl OwnedTerm {
    /// Borrow a detached term as a view. `'a` ties to `&self`.
    pub fn as_ref<'a>(&'a self) -> TermRef<'a> {
        todo!()
    }
}

// BEAM's heterogeneous total order -- expressible because OwnedTerm is one type
// (02 "term services"). Just the shape; the comparator body is runtime.
impl PartialEq for OwnedTerm {
    fn eq(&self, _other: &Self) -> bool {
        todo!()
    }
}
impl Eq for OwnedTerm {}
impl PartialOrd for OwnedTerm {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for OwnedTerm {
    fn cmp(&self, _other: &Self) -> std::cmp::Ordering {
        todo!()
    }
}

/// The opaque public construction sink. The internal term word never appears
/// in a public signature -- keeping the "no public bare term" rule airtight.
pub struct TermBuilder {
    _priv: (),
}
impl TermBuilder {
    pub fn tuple(&mut self, _arity: u32) -> &mut Self {
        todo!()
    }
    pub fn atom(&mut self, _name: &'static str) -> &mut Self {
        todo!()
    }
    pub fn int(&mut self, _n: i64) -> &mut Self {
        todo!()
    }
    pub fn bytes(&mut self, _b: &[u8]) -> &mut Self {
        todo!()
    }
}

/// Owned output -- tier-portable. A handler generic over `Decode` runs
/// unchanged on fiber, async, and thread tiers.
pub trait Decode: Sized {
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError>;
}

/// Borrowed output -- zero-copy. Honestly tier-bound: you can only borrow where
/// a backing exists.
pub trait DecodeRef<'a>: Sized {
    fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError>;
}

/// Ambient-arena construction into the opaque `TermBuilder`.
pub trait Encode {
    fn encode(&self, b: &mut TermBuilder);
}

/// `Raw` marks an undecoded delivery payload (`recv_refs` yields
/// `Delivery<Raw>`); decode the specific reply out of it afterward.
pub struct Raw;
impl Decode for Raw {
    fn decode(_t: TermRef<'_>) -> Result<Self, ConvError> {
        todo!()
    }
}

// -- hand-written representative codec impls (no derive; geometry only) ------

impl Decode for () {
    fn decode(_t: TermRef<'_>) -> Result<Self, ConvError> {
        todo!()
    }
}
impl Decode for u32 {
    fn decode(_t: TermRef<'_>) -> Result<Self, ConvError> {
        todo!()
    }
}
impl Decode for bool {
    fn decode(_t: TermRef<'_>) -> Result<Self, ConvError> {
        todo!()
    }
}
impl Decode for String {
    fn decode(_t: TermRef<'_>) -> Result<Self, ConvError> {
        todo!()
    }
}
impl Encode for u32 {
    fn encode(&self, _b: &mut TermBuilder) {
        todo!()
    }
}
impl Encode for () {
    fn encode(&self, _b: &mut TermBuilder) {
        todo!()
    }
}
impl Encode for bool {
    fn encode(&self, _b: &mut TermBuilder) {
        todo!()
    }
}
impl Encode for String {
    fn encode(&self, _b: &mut TermBuilder) {
        todo!()
    }
}

// The zero-copy borrows. Their `DecodeRef<'a>` output carries `'a`.
impl<'a> DecodeRef<'a> for &'a str {
    fn decode_ref(_t: TermRef<'a>) -> Result<Self, ConvError> {
        todo!()
    }
}
impl<'a> DecodeRef<'a> for &'a [u8] {
    fn decode_ref(_t: TermRef<'a>) -> Result<Self, ConvError> {
        todo!()
    }
}
impl<'a> DecodeRef<'a> for TermRef<'a> {
    fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError> {
        Ok(t)
    }
}

/// A representative user struct exercised through the codec by hand
/// (stands in for `#[derive(Encode, Decode, DecodeRef)]`).
pub struct Waypoint {
    pub x: u32,
    pub y: u32,
    pub name: String,
}
impl Decode for Waypoint {
    fn decode(_t: TermRef<'_>) -> Result<Self, ConvError> {
        todo!()
    }
}
impl Encode for Waypoint {
    fn encode(&self, _b: &mut TermBuilder) {
        todo!()
    }
}

// ===========================================================================
// The typestate: CanSuspend / NoSuspend + the sealed IsSuspendable bound
// (03-env-and-suspend.md "The typestate")
// ===========================================================================

mod sealed {
    pub trait Sealed {}
}

/// The sealed marker gating the six suspend verbs. Only `CanSuspend` implements
/// it. A `#[bif]` body holds `Env<NoSuspend>` and therefore cannot name a
/// suspend verb -- the `on_unimplemented` note explains why.
///
/// NB (signature delta, see the report): the docs sketch the suspend verbs on a
/// CONCRETE `impl<'a> Env<'a, CanSuspend>` block. That spelling compiles but
/// yields a bare "method not found" on misuse -- no custom hint. To deliver the
/// documented diagnostic, the verbs live on `impl<'a, S: IsSuspendable>` and the
/// bound carries the message.
#[diagnostic::on_unimplemented(
    message = "a `#[bif]` body cannot suspend",
    label = "this is a `BifEnv` (`Env<NoSuspend>`); it has no suspend verbs",
    note = "a BIF expresses waiting through its RETURN VALUE (a trap future), never by parking the scheduler thread.",
    note = "move suspending work (`call`/`eval`/`sleep`/...) into a fiber body or an in-scheduler native-receive context, whose `Env` is `CanSuspend`."
)]
pub trait IsSuspendable: sealed::Sealed {}

/// The suspendable pole. Constructible only inside a suspendable activation.
pub struct CanSuspend;
/// The non-suspending pole (the shipped `Env`, unchanged).
pub struct NoSuspend;

impl sealed::Sealed for CanSuspend {}
impl sealed::Sealed for NoSuspend {}
impl IsSuspendable for CanSuspend {}
// NoSuspend deliberately does NOT implement IsSuspendable.

// ===========================================================================
// E4 -- the real carrier. The CanSuspend pole owns the coroutine yield handle;
// modelled as a `&mut`-borrow-shaped `Yielder<'y>` (the shape a corosensei
// yielder has -- a mutable borrow of coroutine-scope state, hence INVARIANT
// over 'y). The `Pole` sealed trait associates a carrier per pole via a GAT:
// NoSuspend carries `()`, CanSuspend carries `Yielder<'y>`. The carrier lifetime
// is UNIFIED with Env's activation lifetime 'a (the yielder is body-scoped, so
// 'y == 'a is the honest model). This is the stress test for "does a
// mutable-borrow-shaped lifetime inside Env re-entangle the disjointness story?"
pub struct Yielder<'y>(PhantomData<&'y mut ()>);

pub trait Pole: sealed::Sealed {
    type Carrier<'y>;
}
impl Pole for NoSuspend {
    type Carrier<'y> = ();
}
impl Pole for CanSuspend {
    type Carrier<'y> = Yielder<'y>;
}

// ===========================================================================
// Env -- the single privileged handle (03)
// ===========================================================================

/// The single privileged handle. `S` selects the pole; `'a` is the activation
/// lifetime that slot-backed borrows tie to AND the carrier's borrow scope.
/// The `carrier` field is `()` for NoSuspend and the `Yielder<'a>` for
/// CanSuspend -- the suspend verbs park through it.
pub struct Env<'a, S: Pole = CanSuspend> {
    carrier: S::Carrier<'a>,
    _life: PhantomData<&'a mut ()>,
}

/// The non-suspending pole handed to `#[bif]` bodies.
pub type BifEnv<'a> = Env<'a, NoSuspend>;

impl<'a, S: Pole> Env<'a, S> {
    // -- identity / time / correlation (time flows through Env; 03) ----------
    pub fn self_pid(&self) -> Pid {
        todo!()
    }
    pub fn monotonic_time(&self) -> Millis {
        todo!()
    }
    pub fn system_time(&self) -> Millis {
        todo!()
    }
    pub fn make_ref(&mut self) -> Ref {
        todo!()
    }
    pub fn unique_integer(&mut self) -> i64 {
        todo!()
    }

    // -- non-suspending VM effects, every context ----------------------------
    pub fn send(&mut self, to: impl IntoDest, msg: impl Encode) -> Result<(), SendError> {
        todo!()
    }
    pub fn link(&mut self, to: Pid) {
        todo!()
    }
    pub fn monitor(&mut self, to: Pid) -> Ref {
        todo!()
    }
    pub fn demonitor(&mut self, r: Ref) {
        todo!()
    }
    /// `exit/2` -- an exit SIGNAL to a peer (trap_exit-able). Exiting YOURSELF
    /// is the closure's `Err(ExitReason)` return (`exit/1`).
    pub fn exit(&mut self, pid: Pid, reason: ExitReason) {
        todo!()
    }
    pub fn charge(&mut self, n: u32) {
        todo!()
    }
    pub fn should_yield(&self) -> bool {
        todo!()
    }

    // -- timers (local dest only; a fired timer is an ordinary message) ------
    pub fn start_timer(&mut self, dest: impl IntoDest, ms: u64, msg: impl Encode) -> Ref {
        todo!()
    }
    pub fn send_after(&mut self, dest: impl IntoDest, ms: u64, msg: impl Encode) -> Ref {
        todo!()
    }
    pub fn cancel_timer(&mut self, r: Ref) -> Option<Millis> {
        todo!()
    }
    pub fn read_timer(&mut self, r: Ref) -> Option<Millis> {
        todo!()
    }

    // -- system events as messages, opt-in (04) ------------------------------
    pub fn trap_signal(&mut self, sig: Sig) -> Result<(), SendError> {
        todo!()
    }
    pub fn monitor_nodes(&mut self) -> Result<(), SendError> {
        todo!()
    }
    pub fn pg_monitor(&mut self, group: &str) -> Result<(), SendError> {
        todo!()
    }

    // -- slot access: borrowed views tie their lifetime to `&self` (the
    //    activation). Holding one across a `&mut self` suspend is the compile
    //    error the borrow law wants. Available on both poles (a BIF reads args).
    pub fn arg_ref<'s, T: DecodeRef<'s>>(&'s self, i: usize) -> Result<T, ConvError> {
        todo!()
    }
    pub fn term_ref<'s>(&'s self, i: usize) -> Result<TermRef<'s>, ConvError> {
        todo!()
    }

    /// Non-suspending in-process re-entry (both poles). A callee that suspends
    /// raises `error:{inline_apply_suspended, MFA}` -- runtime, not a type error.
    pub fn apply<T: Decode>(&mut self, f: FunHandle, args: &[OwnedTerm]) -> Result<T, Exception> {
        todo!()
    }
}

// THE six suspend verbs (03 "canonical suspend-verb set").
//
// CRITICAL ENCODING (a signature delta from the docs -- see the report): the
// verbs live on the COMMON `impl<'a, S>` block, each gated by a per-METHOD
// `where S: IsSuspendable` clause -- NOT on a separate `impl<'a, S:
// IsSuspendable>` block and NOT the docs' literal `impl<'a> Env<'a,
// CanSuspend>`. Reason, spike-measured: a bound on the IMPL block filters
// method resolution, so misuse on a `BifEnv` yields a terse E0599 ("method
// exists but `NoSuspend: IsSuspendable` is not satisfied") and the
// `#[diagnostic::on_unimplemented]` message DOES NOT render. A bound on the
// METHOD keeps the method always-resolvable, so the failure is a predicate
// obligation (E0277) and the curated hint fires. Same &mut self => same
// borrow-law effect (F2/F3 still fail; P1 still passes).
impl<'a, S: Pole> Env<'a, S> {
    pub fn call<R: Request>(&mut self, to: impl IntoDest, req: R) -> Result<R::Reply, CallError>
    where
        S: IsSuspendable,
    {
        todo!()
    }
    pub fn call_nb<R: Request>(&mut self, to: impl IntoDest, req: R) -> PendingReply<R::Reply>
    where
        S: IsSuspendable,
    {
        todo!()
    }
    pub fn eval<T: Decode>(&mut self, mfa: Mfa, args: impl EncodeArgs) -> Result<T, EvalError>
    where
        S: IsSuspendable,
    {
        todo!()
    }
    pub fn offload<T: Send>(
        &mut self,
        f: impl FnOnce(&CancelToken) -> T + Send,
    ) -> Result<T, EvalError>
    where
        S: IsSuspendable,
    {
        todo!()
    }
    pub fn sleep(&mut self, ms: u64)
    where
        S: IsSuspendable,
    {
        todo!()
    }
    pub fn checkpoint(&mut self)
    where
        S: IsSuspendable,
    {
        todo!()
    }
}

impl<'a> Env<'a, CanSuspend> {
    /// The carrier is load-bearing, not phantom: the suspend verbs park through
    /// the yielder, and this helper actually touches it (ties `&mut Yielder<'a>`
    /// to `&mut self`). Real bodies of call/sleep/... call this.
    fn park(&mut self) -> &mut Yielder<'a> {
        &mut self.carrier
    }
}

/// Argument packs for `eval` (any tuple of `Encode`).
pub trait EncodeArgs {
    fn encode_args(&self, b: &mut TermBuilder);
}
impl EncodeArgs for () {
    fn encode_args(&self, _b: &mut TermBuilder) {
        todo!()
    }
}
impl<A: Encode> EncodeArgs for (A,) {
    fn encode_args(&self, _b: &mut TermBuilder) {
        todo!()
    }
}
impl<A: Encode, B: Encode> EncodeArgs for (A, B) {
    fn encode_args(&self, _b: &mut TermBuilder) {
        todo!()
    }
}

// ===========================================================================
// Messaging: Delivery, From, Request, PendingReply (04-messaging.md)
// ===========================================================================

/// One `Request` impl per call shape; consumed by every caller and by Elixir
/// as a plain `GenServer.call`.
///
/// E3: `Reply: Encode + Decode` (both). The caller DECODES the reply; the server
/// ENCODES it. Putting both on the trait means a generic server over `R:
/// Request` can `from.reply(env, r)` with no extra `where R::Reply: Encode`
/// bound. Cost: a decode-only reply (server is Elixir, we never encode it) must
/// still derive an unused `Encode` -- cheap for a derived type.
pub trait Request: Encode {
    type Reply: Encode + Decode;
}

/// The reply capability -- DATA. Stash it, move it, reply later. Consumed on
/// reply (you answer once).
pub struct ReplyTo {
    _reply_to: OffHeapRoot, // alias-From on the wire; owned, movable
}
impl ReplyTo {
    /// Reply is a SEND, not a suspend -- so it takes EITHER pole (walk-caught:
    /// a Home-1 callback holds a `NoSuspend` env and must be able to reply, and
    /// a `CanSuspend` env replies too). Pole-generic, not `CanSuspend`-only.
    pub fn reply<S: Pole>(
        self,
        env: &mut Env<'_, S>,
        value: impl Encode,
    ) -> Result<(), SendError> {
        todo!()
    }
    pub fn reply_via(self, node: &Node, value: impl Encode) -> Result<(), SendError> {
        todo!()
    }
}

/// The scatter half of scatter-gather; gathered via `recv_refs` on the ref.
pub struct PendingReply<R> {
    pub reply_ref: Ref,
    _reply: PhantomData<R>,
}

/// What `recv` returns: the OTP envelope classified exactly once. Matching an
/// Elixir `GenServer.call` and a Rust `.call()` land in the SAME arm, and the
/// payload enum destructures IN the arm (04's marquee shape). `Foreign` is the
/// mandatory open-world arm.
///
/// WINNING SHAPE (E2 rejected): flat payload + whole-Delivery `borrow`. The
/// Delivery owns its backing and `borrow` re-borrows it, tied to `&self` --
/// disjoint from the `&mut Fiber`, so a borrow survives a suspend (P1).
pub enum Delivery<T> {
    Call { msg: T, from: ReplyTo },
    Cast(T),
    Info(T),
    Down(Ref, Pid, OwnedTerm),
    Exit(Pid, OwnedTerm),
    // kernel-as-messages (04): opt-in system events in the same receive
    Signal(Sig),
    NodeDown(NodeName, NodeInfo),
    PgLeave(String, Vec<Pid>),
    // the open world
    Foreign(OwnedTerm),
}

impl<T> Delivery<T> {
    /// Zero-copy borrow of the message backing, tied to `&self`. Fallible on
    /// decode AND on a no-payload variant (Delta 4's residual wart -- accepted
    /// as cheaper than E2's two-level-match cure).
    pub fn borrow<'d, R: DecodeRef<'d>>(&'d self) -> Result<R, ConvError> {
        todo!()
    }
}

// ===========================================================================
// The Fiber handle -- the mailbox verbs (03 "The two handles")
// ===========================================================================

/// The one argument a fiber body receives. Owns the mailbox verbs; the Env
/// surface is reached by auto-deref (E1: `fib.call(..)` resolves to
/// `Env::call`, no shim methods).
///
/// `!Send` in the real tree (stackful coroutine, pinned). Modelled here with a
/// `PhantomData<*mut ()>` so thread-migration of the handle is type-forbidden,
/// matching 01-tiers "coroutines are `!Send` by construction."
///
/// E1 CAVEAT (see report): owning the `Env` by value makes `'a` a per-FIBER
/// lifetime. In the real tree the CanSuspend pole carries a per-RESUME yield
/// handle whose lifetime is SHORTER than the fiber; a by-value field cannot
/// model that. The skeleton's Env is context-owning, so it compiles here.
pub struct Fiber<'a> {
    env: Env<'a, CanSuspend>,
    _pin: PhantomData<*mut ()>,
}

impl<'a> Fiber<'a> {
    /// Consumes one message from the mailbox and moves its backing root into
    /// the returned owned `Delivery`. Borrows nothing from `self`.
    pub fn recv<T: Decode>(&mut self) -> Delivery<T> {
        todo!()
    }
    /// Selective receive by reference equality, deadline-bounded.
    pub fn recv_refs(&mut self, refs: &[Ref], d: Deadline) -> Result<Delivery<Raw>, RecvTimeout> {
        todo!()
    }
    pub fn try_recv<T: Decode>(&mut self) -> Option<Delivery<T>> {
        todo!()
    }
    /// S2 (ADOPT): deadline on plain recv -- the fiber analog of gen_server
    /// `{noreply, State, Timeout}`. `recv_for(d)` reads better than overloading
    /// `recv(Deadline)` with an Infinity default: it keeps the common `recv()`
    /// argument-free and makes the timeout arm an explicit `Err(Idle)`.
    pub fn recv_for<T: Decode>(&mut self, d: Deadline) -> Result<Delivery<T>, Idle> {
        todo!()
    }
    /// Explicit handle access, still available for `from.reply(fib.env(), ..)`.
    pub fn env(&mut self) -> &mut Env<'a, CanSuspend> {
        &mut self.env
    }
}

impl<'a> std::ops::Deref for Fiber<'a> {
    type Target = Env<'a, CanSuspend>;
    fn deref(&self) -> &Self::Target {
        &self.env
    }
}
impl<'a> std::ops::DerefMut for Fiber<'a> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.env
    }
}

// ===========================================================================
// Destinations (04 "Sending")
// ===========================================================================

pub trait IntoDest {}
impl IntoDest for Pid {}
impl IntoDest for &str {} // registered name
impl IntoDest for (&str, NodeName) {} // {name, node}

// ===========================================================================
// Lifecycle: spawn, exit, mobility (05-lifecycle.md)
// ===========================================================================

/// The closure's return value IS the exit reason. `Ok(_)` => normal;
/// `Err(reason)` => that reason; suspend-verb errors convert `Into<ExitReason>`.
#[derive(Clone)]
pub enum ExitReason {
    Normal,
    Shutdown(OwnedTerm),
    Abnormal(OwnedTerm),
}
impl ExitReason {
    pub fn shutdown(_tag: &'static str) -> ExitReason {
        todo!()
    }
}

/// A mobile fiber is spawned state-in/state-out; the closure's return type
/// carries the handoff (05). The plain immobile fiber uses `-> Result<(),
/// ExitReason>` instead.
pub enum Outcome<S> {
    Done,       // exit normal
    Handoff(S), // yield state; runtime owns the move
}

/// Home-1 (callback service) mobility: callback state IS the hibernatable state.
pub trait Hibernate: Sized {
    type State: Encode + Decode + Send; // map-shaped by convention
    fn hibernate(self) -> Self::State;
    fn resume(state: Self::State) -> Result<Self, ResumeError>;
}

/// A spawnable native process. `sync`/`sync_mobile` are the fiber tier;
/// `async_fn`/`thread` the other homes.
pub struct ProcessSpec {
    _priv: (),
}

impl ProcessSpec {
    /// Fiber tier, immobile (pinned for life).
    pub fn sync<F>(name: &'static str, body: F) -> ProcessSpec
    where
        F: FnOnce(&mut Fiber<'_>) -> Result<(), ExitReason> + Send + 'static,
    {
        todo!()
    }

    /// Fiber tier, mobile: state-in/state-out. The distinct return type is why
    /// mobility does not overload `ExitReason` (05).
    pub fn sync_mobile<F, S>(name: &'static str, body: F) -> ProcessSpec
    where
        F: FnOnce(&mut Fiber<'_>, S) -> Result<Outcome<S>, ExitReason> + Send + 'static,
        S: Encode + Decode + Send + 'static,
    {
        todo!()
    }

    /// Async tier: a tokio task that IS a pid.
    pub fn async_fn<F, Fut>(name: &'static str, body: F) -> ProcessSpec
    where
        F: FnOnce(AsyncCtx) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(), ExitReason>> + Send + 'static,
    {
        todo!()
    }

    /// OS-thread tier: genuine blocking is legal.
    pub fn thread<F>(name: &'static str, body: F) -> ProcessSpec
    where
        F: FnOnce(ThreadCtx) -> Result<(), ExitReason> + Send + 'static,
    {
        todo!()
    }

    pub fn stack_size(self, _bytes: usize) -> ProcessSpec {
        todo!()
    }
    pub fn link_to_parent(self) -> ProcessSpec {
        todo!()
    }
    pub fn trap_exit(self) -> ProcessSpec {
        todo!()
    }
}

/// Off-VM async-tier context: replies route through `Node` / the channel-backed
/// alias, never the native-await seam (03 "Who may suspend").
pub struct AsyncCtx {
    _priv: (),
}
/// Off-VM thread-tier context.
pub struct ThreadCtx {
    _priv: (),
}

// ===========================================================================
// Home 1 -- the erly-hosted service callback tier (01-tiers.md). A gen_server
// shaped over an erly core. Callbacks get a NoSuspend Env (a Home-1 task never
// parks a scheduler stack); outbound work is async/message-shaped. State is
// threaded by &mut (rustier than OTP's return-new-state).
// ===========================================================================

/// A continuation token -- the `{continue, C}` handshake (handle_continue).
pub struct Continue(pub OwnedTerm);

/// Control-flow outcome of a cast/info/continue callback.
pub enum Flow {
    NoReply,
    /// S2 callback-tier analog: `{noreply, State, Timeout}` -- fire a timeout
    /// message after `Millis` idle. The fiber analog is `Fiber::recv_for`.
    NoReplyTimeout(Millis),
    Continue(Continue),
    Stop(ExitReason),
}

/// init outcome: `{ok, State}` | `{ok, State, {continue, C}}` | `{stop, R}`.
pub enum InitResult<S> {
    Ok(S),
    Continue(S, Continue),
    Stop(ExitReason),
}

/// The Home-1 callback trait (erly-genserver-core shape). Replies go through
/// `ReplyTo` (inline or deferred), unifying with the fiber model and sidestepping
/// the per-call-variant reply-type problem.
pub trait Service: Sized + Send + 'static {
    /// S6 (ADOPT): the registered name as an associated const -- one source of
    /// truth, referenced as `Twin::NAME` at call sites instead of a bare "twin"
    /// literal. Kills whereis typos; spawn registers it. `IntoDest` already
    /// accepts `&'static str`, so `call(Twin::NAME, ..)` just works.
    const NAME: &'static str;

    type State;
    type Call: Decode;
    type Cast: Decode;

    fn init(env: &mut Env<'_, NoSuspend>) -> InitResult<Self::State>;
    fn handle_call(
        state: &mut Self::State,
        msg: Self::Call,
        from: ReplyTo,
        env: &mut Env<'_, NoSuspend>,
    ) -> Flow;
    fn handle_cast(state: &mut Self::State, msg: Self::Cast, env: &mut Env<'_, NoSuspend>) -> Flow;
    fn handle_info(state: &mut Self::State, msg: OwnedTerm, env: &mut Env<'_, NoSuspend>) -> Flow;
    fn handle_continue(state: &mut Self::State, cont: Continue, env: &mut Env<'_, NoSuspend>)
        -> Flow;
    fn terminate(_state: &mut Self::State, _reason: &ExitReason, _env: &mut Env<'_, NoSuspend>) {}
}

// ===========================================================================
// Test facade -- Vm::headless (07-assembly.md). Same Decode/Request types as
// production; signatures only.
// ===========================================================================

/// The headless test VM. Boots a minimal substrate, speaks the same protocol
/// types as production.
pub struct Vm {
    _priv: (),
}
impl Vm {
    pub fn headless() -> Vm {
        todo!()
    }
    /// Register a stub server under a name with a closure handler over a Request.
    pub fn stub_server<R, F>(&self, name: &'static str, handler: F) -> Pid
    where
        R: Request,
        F: FnMut(R) -> R::Reply + Send + 'static,
    {
        todo!()
    }
    pub fn spawn(&self, spec: ProcessSpec) -> Result<Pid, SpawnError> {
        todo!()
    }
    /// Typed call from the test harness -- same `Request` surface as callers.
    pub fn call_typed<R: Request>(&self, to: impl IntoDest, req: R) -> Result<R::Reply, CallError> {
        todo!()
    }
    /// Assert-style helper: the reply equals `expected` (Reply: PartialEq).
    pub fn assert_reply<R: Request>(&self, to: impl IntoDest, req: R, expected: R::Reply)
    where
        R::Reply: PartialEq + std::fmt::Debug,
    {
        todo!()
    }

    /// S3 (ADOPT): the expansion target for a `#[dreamvm::test]` attribute.
    /// `#[dreamvm::test] fn t(vm: &Vm) { .. }` lowers to
    /// `#[test] fn t() { Vm::boot_test(|vm| { .. }) }` -- the tokio::test
    /// pattern, removing the `let vm = Vm::headless();` line from every test.
    pub fn boot_test(body: impl FnOnce(&Vm)) {
        todo!()
    }
}

// ===========================================================================
// Imports: calling BEAM from Rust (06-imports.md)
// ===========================================================================

/// An imported `Result<T, E>` surfaces as `Result<T, ImportError<E>>`: domain
/// errors stay matchable while one `?` propagates both.
pub enum ImportError<E> {
    Business(E),
    Eval(EvalError),
}

// ===========================================================================
// Embedding: DREAM as a crate (14-embedding.md)
// ===========================================================================

/// The off-VM handle. Off-process contexts spawn/call/reply through it.
pub struct Node {
    _priv: (),
}
impl Node {
    pub fn spawn(&self, spec: ProcessSpec) -> Result<Pid, SpawnError> {
        todo!()
    }
    pub fn spawn_on(&self, peer: NodeName, spec: ProcessSpec) -> Result<Pid, SpawnError> {
        todo!()
    }
    pub fn call<R: Request>(&self, to: impl IntoDest, req: R) -> Result<R::Reply, CallError> {
        todo!()
    }
    pub fn call_blocking<R: Request>(
        &self,
        to: impl IntoDest,
        req: R,
    ) -> Result<R::Reply, CallError> {
        todo!()
    }
    pub fn eval<T: Decode>(&self, mfa: Mfa, args: impl EncodeArgs) -> Result<T, EvalError> {
        todo!()
    }
}

/// The embedding constructor -- DREAM links INTO a Rust binary like SQLite.
pub struct Dream {
    _priv: (),
}
pub struct DreamConfig {
    _priv: (),
}
impl DreamConfig {
    pub fn headless() -> DreamConfig {
        todo!()
    }
    pub fn node(name: &str, cookie: &str) -> DreamConfig {
        todo!()
    }
    pub fn schedulers(self, _n: usize) -> DreamConfig {
        todo!()
    }
    pub fn tokio_handle(self, _h: TokioHandle) -> DreamConfig {
        todo!()
    }
}
/// Placeholder for a lent `tokio::runtime::Handle`.
pub struct TokioHandle(());
impl Dream {
    pub fn start(_cfg: DreamConfig) -> Result<Dream, BootError> {
        todo!()
    }
    pub fn node(&self) -> Node {
        todo!()
    }
    pub fn stop(self) -> Result<(), BootError> {
        todo!()
    }
}

// ===========================================================================
// Errors + the `?`-is-let-it-crash conversions (03/05/06)
// ===========================================================================

// Error types derive Debug, as real error types do (and so `?`/`.unwrap()`
// callers do not trip an unrelated `E: Debug` obligation).
#[derive(Debug)]
pub struct ConvError;
#[derive(Debug)]
pub struct SendError;
#[derive(Debug)]
pub struct CallError;
#[derive(Debug)]
pub struct EvalError;
#[derive(Debug)]
pub struct RecvTimeout;
/// S2: the timeout arm of `Fiber::recv_for` -- "no message before the deadline."
#[derive(Debug)]
pub struct Idle;
#[derive(Debug)]
pub struct ResumeError;
#[derive(Debug)]
pub struct SpawnError;
#[derive(Debug)]
pub struct BootError;
/// A `#[bif]`-body error (raise/badarg). Not an exit reason.
#[derive(Debug)]
pub struct Exception;

// ===========================================================================
// A shared demo protocol so the tribunal + example files stay short. Stands in
// for what `#[derive(Encode, Decode, DecodeRef)]` on a protocol crate emits and
// what `#[beam_module]` lowers an import module to.
// ===========================================================================

pub mod demo {
    use super::*;

    // -- request/reply shapes (04) ------------------------------------------
    pub struct Notify {
        pub who: u32,
    }
    impl Encode for Notify {
        fn encode(&self, _b: &mut TermBuilder) {
            todo!()
        }
    }
    impl Request for Notify {
        type Reply = ();
    }

    pub struct Validate {
        pub zone: u32,
    }
    impl Encode for Validate {
        fn encode(&self, _b: &mut TermBuilder) {
            todo!()
        }
    }
    impl Request for Validate {
        type Reply = bool;
    }

    pub struct GetQuote {
        pub sku: u32,
    }
    impl Encode for GetQuote {
        fn encode(&self, _b: &mut TermBuilder) {
            todo!()
        }
    }
    impl Request for GetQuote {
        type Reply = Quote;
    }
    pub struct Quote {
        pub price: u32,
    }
    impl Decode for Quote {
        fn decode(_t: TermRef<'_>) -> Result<Self, ConvError> {
            todo!()
        }
    }
    impl Encode for Quote {
        fn encode(&self, _b: &mut TermBuilder) {
            todo!()
        }
    }

    // -- planner inbound protocol (matched at recv) -------------------------
    pub struct PlanRoute {
        pub zone: u32,
    }
    impl Decode for PlanRoute {
        fn decode(_t: TermRef<'_>) -> Result<Self, ConvError> {
            todo!()
        }
    }
    pub struct PlannerMsg;
    impl Decode for PlannerMsg {
        fn decode(_t: TermRef<'_>) -> Result<Self, ConvError> {
            todo!()
        }
    }
    pub enum Inbound {
        Plan(PlanRoute),
        Ctl(PlannerMsg),
    }
    impl Decode for Inbound {
        fn decode(_t: TermRef<'_>) -> Result<Self, ConvError> {
            todo!()
        }
    }

    // -- mobile-fiber handoff state (05) ------------------------------------
    pub struct PlannerState {
        pub seq: u64,
    }
    impl Encode for PlannerState {
        fn encode(&self, _b: &mut TermBuilder) {
            todo!()
        }
    }
    impl Decode for PlannerState {
        fn decode(_t: TermRef<'_>) -> Result<Self, ConvError> {
            todo!()
        }
    }

    // -- a typed import module: the expansion of `#[beam_module]` (06) -------
    pub struct Policy {
        pub max_speed: u32,
    }
    impl Decode for Policy {
        fn decode(_t: TermRef<'_>) -> Result<Self, ConvError> {
            todo!()
        }
    }
    pub enum RulesError {
        Denied,
    }

    pub mod rules {
        use super::*;
        /// Rung 0 (eval-backed): composite error `ImportError<E>`, one `?`.
        pub fn corridor_policy(
            env: &mut Env<'_, CanSuspend>,
            zone: u32,
        ) -> Result<Policy, ImportError<RulesError>> {
            todo!()
        }
        /// Rung 1 (`#[import(inline)]`): reads like a function call.
        pub fn speed_limit(env: &mut Env<'_, CanSuspend>, class: u32) -> u32 {
            todo!()
        }
    }
}

// Every suspend-verb / codec error converts into an exit reason, so `?` reads
// as "exit with this failure" -- the let-it-crash default with zero ceremony.
impl From<ConvError> for ExitReason {
    fn from(_: ConvError) -> Self {
        todo!()
    }
}
impl From<SendError> for ExitReason {
    fn from(_: SendError) -> Self {
        todo!()
    }
}
impl From<CallError> for ExitReason {
    fn from(_: CallError) -> Self {
        todo!()
    }
}
impl From<EvalError> for ExitReason {
    fn from(_: EvalError) -> Self {
        todo!()
    }
}
impl From<RecvTimeout> for ExitReason {
    fn from(_: RecvTimeout) -> Self {
        todo!()
    }
}
impl<E> From<ImportError<E>> for ExitReason {
    fn from(_: ImportError<E>) -> Self {
        todo!()
    }
}
