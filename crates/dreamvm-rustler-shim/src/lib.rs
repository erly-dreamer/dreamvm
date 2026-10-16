//! Run an unchanged Rustler 0.37 NIF crate on DREAM.
//!
//! This package carries the `rustler` crate name so an existing high-level
//! Rustler NIF crate compiles and runs without source changes. Mark each NIF
//! with [`nif`] and bind its wrapper module with [`init!`], exactly as in an
//! ordinary Rustler crate. A DREAM build patches this package over the
//! `crates-io` `rustler`, so one source runs on stock BEAM (with real Rustler)
//! and on DREAM (with this shim). The shim lowers those declarations onto
//! DREAM's native-function registrations; it does not load a shared library.
//!
//! A minimal normal-call term pass-through keeps the same source on both
//! runtimes:
//!
//! ```no_run
//! fn echo_term(term: rustler::Term<'_>) -> rustler::Term<'_> {
//!     let env = term.get_env();
//!     term.in_env(env)
//! }
//! ```
//!
//! Mark that function with `#[rustler::nif]` and bind the wrapper module with
//! `rustler::init!("Elixir.MyApp.Native")`, as in an ordinary Rustler crate.
//! The destination lifetime on [`Term::in_env`] and [`Reference::in_env`] is
//! generic, as it is in Rustler 0.37.4, so generic helpers compile unchanged.
//! DREAM creates one environment per supported callback. The source and
//! destination must therefore name that same callback arena; passing an
//! environment from another callback panics instead of rebinding a borrowed
//! term to unrelated storage.
//!
//! # Background: Rustler on DREAM
//!
//! [Rustler](https://github.com/rusterlium/rustler) is the Rust crate for
//! writing Erlang NIFs at a high level: safe term types, derive-based codecs,
//! and a `#[nif]` macro that decodes arguments and encodes the return. A
//! Rustler crate normally compiles to a shared library that BEAM loads with
//! `erlang:load_nif/2`.
//!
//! DREAM does not load shared libraries. It compiles each `#[nif]` body as a
//! linked native function, so the NIFs live inside the executable. This shim
//! provides the `rustler` crate surface that Rustler source expects (the
//! re-exported macros, types, and codec traits) and lowers the declarations
//! onto DREAM's native registrations. Cargo's `[patch.crates-io]` redirects a
//! crate that depends on `rustler` to this package, which is why the package
//! name is `rustler` rather than `dreamvm-...`.
//!
//! # Main entry points
//!
//! - [`nif`] and [`init!`]: attribute a NIF and bind its wrapper module.
//! - [`Term`]: a copyable handle to one BEAM term, valid for one call.
//! - [`Env`]: the call-scoped environment, carrying the term arena and the
//!   supported process capabilities.
//! - [`Encoder`] and [`Decoder`]: Rustler's value codec, used by the generated
//!   `#[nif]` glue for arguments and returns.
//! - Value types: [`Atom`], [`Binary`], [`NewBinary`], [`OwnedBinary`],
//!   [`LocalPid`], [`Reference`], and [`ResourceArc`].
//! - Derive codecs: [`NifMap`], [`NifTuple`], [`NifRecord`], [`NifStruct`],
//!   [`NifException`], [`NifUnitEnum`], [`NifTaggedEnum`], [`NifUntaggedEnum`].
//! - [`schedule::SchedulerFlags`] and [`schedule::consume_timeslice`] for
//!   scheduling class and timeslice accounting.
//!
//! # Related crates
//!
//! `dreamvm-rustler-macros` supplies the `#[nif]`, `init!`, `#[resource_impl]`,
//! and derive macros; this package re-exports them. `dreamvm-nif` provides the
//! lower-level term codec DREAM uses underneath. Each shim type documents its
//! own representation and compatibility details; there is no blanket
//! representation equivalence between Rustler terms and DREAM terms.
//!
//! # Runtime stance and limits
//!
//! Normal NIFs route arguments and returns through one live call arena.
//! `DirtyCpu` and `DirtyIo` scheduling detach arguments before scheduler
//! handoff and rehydrate them in a worker-local arena that supports
//! call-scoped [`Term`], [`Binary`], and [`Reference`], borrowed and
//! application codecs, serde, and fallible outcomes. When the VM dispatch
//! table admits a dirty NIF, its worker-local environment also carries that
//! exact VM's narrow atom, reference, and portable-ETF operations. An
//! unchanged dirty NIF body runs to completion as on stock BEAM; cooperative
//! cancellation is not retrofitted into it. Calling the generated shim
//! directly remains synchronous and authority-free, so VM-dependent
//! operations fail loudly outside admitted runtime dispatch.
//! The optional module-load callback runs in a private term arena bound to the
//! real process which called `load_nif/2`, matching OTP's `erts_pre_nif`
//! setup. It can use caller/local-pid inspection, atoms, references, portable
//! ETF, registered-process lookup, and local-pid send. Destructors use a
//! different process-independent environment. Resource process-down callbacks
//! use the same bounded callback profile and operational monitor tokens.
//! That profile roots immutable semantic
//! documents for atoms, booleans, integers, finite floats, unit and tuples,
//! UTF-8 strings and whole binaries, local pids, references, decoded ETF
//! subtrees, resource references, and resource-backed binaries. Dynamic
//! predicates and typed projection over those values are supported.
//! Lists, maps, tuple helpers and scalar codecs share that document arena.
//! Serialization, portable term hashing, and checked subbinary construction
//! use the same immutable documents and retained binary backing.
//! Linking these functions is not activation authority. Before a local call,
//! ordinary MFA dispatch, or synchronous external-fun re-entry can decode
//! arguments or enter a shimmed body, the declaring native crate's BEAM module
//! generation must have committed `load_nif/2` in that VM. Local interception
//! uses the exact current or retained-old generation; fully-qualified MFAs and
//! named external funs always use committed current code. Vetoed, unactivated
//! replacement, and same-named foreign-VM generations cannot borrow another
//! generation's activation or resource capability; the call raises
//! `nif_not_loaded`.
//!
//! With the `serde` Cargo feature, `SerdeTerm` and the `serde` module provide
//! Rustler 0.37.4's high-level conversion table; the `big_integer` feature
//! enables `BigInt`. Resource types may implement [`Resource`], use
//! [`resource_impl`], register through [`Env::register`], and run an optional
//! `init!(..., load = callback)` in the module-load transaction.
//! [`thread::is_scheduler_thread`] reports `true` inside normal NIF bodies,
//! dirty CPU/I/O worker bodies, the module-load callback, and resource
//! destructor/down callbacks, and `false` elsewhere.
//!
//! Permanently declined, by design: the general C `erl_nif` ABI, dynamic
//! shared-library loading, the raw `sys`, `wrapper`, and `codegen_runtime`
//! modules, the ERTS-backed `allocator` Cargo feature, handleless
//! `OwnedEnv`/`SavedTerm`, and the worker-spawn family. DREAM can host
//! multiple VMs in one OS process, so off-thread native code must retain an
//! explicit `Node` or `ProcessHandle` and detach stored values. A declined
//! feature fails at compile time with migration guidance rather than
//! misbehaving. Copying a term between independently owned Rustler
//! environments is part of that same boundary: no supported shim API creates
//! the second environment. `Term::get_erl_type` is also absent (its result is
//! a C-facing type); use [`Term::get_type`] and [`TermType`] instead.

use std::cell::RefCell;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

mod call_arena;
mod codec;
mod document_codec;
#[doc(hidden)]
pub mod dynamic;
mod init_resource_allocation {
    std::thread_local! {
        static VIOLATIONS: std::cell::RefCell<Vec<bool>> = const {
            std::cell::RefCell::new(Vec::new())
        };
    }

    pub(crate) fn with_scope<R>(body: impl FnOnce() -> R) -> (R, bool) {
        let guard = InitResourceAllocationGuard::install();
        let result = body();
        let violated = guard.finish();
        (result, violated)
    }

    pub(crate) fn mark_attempt() -> bool {
        VIOLATIONS.with(|violations| {
            let mut violations = violations.borrow_mut();
            let active = !violations.is_empty();
            for violated in violations.iter_mut() {
                *violated = true;
            }
            active
        })
    }

    struct InitResourceAllocationGuard {
        depth: usize,
        active: bool,
        _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
    }

    impl InitResourceAllocationGuard {
        fn install() -> Self {
            let depth = VIOLATIONS.with(|violations| {
                let mut violations = violations.borrow_mut();
                let depth = violations.len();
                violations.push(false);
                depth
            });
            Self {
                depth,
                active: true,
                _thread_bound: std::marker::PhantomData,
            }
        }

        fn pop(&self) -> bool {
            VIOLATIONS.with(|violations| {
                let mut violations = violations.borrow_mut();
                assert_eq!(
                    violations.len(),
                    self.depth + 1,
                    "init resource-allocation scopes must leave in same-thread LIFO order"
                );
                violations
                    .pop()
                    .expect("the installed init resource-allocation scope must exist")
            })
        }

        fn finish(mut self) -> bool {
            let violated = self.pop();
            self.active = false;
            violated
        }
    }

    impl Drop for InitResourceAllocationGuard {
        fn drop(&mut self) {
            if self.active {
                self.pop();
            }
        }
    }
}
mod resource;
#[cfg(feature = "serde")]
pub mod serde;
/// Call-scoped environment compatibility path.
pub mod env {
    pub use crate::{Env, SendError};
}
/// Scheduler-context inspection for portable Rustler source.
pub mod thread {
    /// Check whether this call is running in an ERTS-style scheduler context.
    ///
    /// DREAM reports `true` only while dispatching a Rustler-compatible normal
    /// NIF, dirty CPU/I/O worker body, module-load callback, or resource
    /// destructor/down callback. Unmanaged host threads and direct off-slot
    /// shim calls report `false`.
    #[inline]
    pub fn is_scheduler_thread() -> bool {
        dreamvm_bif_traits::scheduler_thread::is_scheduler_thread()
    }
}
/// NIF error compatibility path.
pub mod error {
    pub use crate::Error;
}
/// NIF return-value compatibility path.
pub mod r#return {
    pub use crate::Return;
}
pub mod types;

use call_arena::{CallScope, RootHandle};

type CallTerm = Arc<SelectedCallTerm>;

type SelectedCallTerm = dreamvm_bif_traits::NifCallTermDocument;

pub use codec::{Decoder, Encoder};
pub use dreamvm_rustler_macros::{
    NifException, NifMap, NifRecord, NifStruct, NifTaggedEnum, NifTuple, NifUnitEnum,
    NifUntaggedEnum, init, nif, resource_impl,
};
pub use dynamic::TermType;
pub use resource::ResourceArc;
pub use schedule::SchedulerFlags;
#[cfg(feature = "serde")]
pub use serde::SerdeTerm;
pub use types::{ErlOption, ListIterator, MapIterator};

/// A copyable handle to one BEAM term for the duration of a NIF call.
///
/// The handle points into a safe call-scoped root arena. Its invariant
/// lifetime prevents it from escaping the call or crossing threads. A term
/// may be returned directly, through [`NifResult`], or through [`Return`]; the
/// generated wrapper promotes one immutable document after the brand ends.
/// [`get_env`](Self::get_env) and [`in_env`](Self::in_env) support the same arena.
///
/// Scalar, tuple, list, map, whole-binary, and iodata codecs and helpers use
/// immutable semantic documents. Dynamic predicates, exact comparison, Rust
/// [`Hash`], and [`hash_internal`](Self::hash_internal) are available in every
/// supported call arena. Resource references retain their exact registered
/// generation; decoding requires its resource lease. Dirty workers receive
/// detached arguments and construct their own arena. Arena handles never
/// cross threads, and copying into an independently owned environment is
/// unsupported.
///
/// [`to_binary`](Self::to_binary), [`hash_phash2`](Self::hash_phash2), and checked
/// subbinary construction operate on that same immutable document.
///
/// Equality is exact BEAM equality. Ordering adds an exact tie-breaker where
/// Rustler's coercing comparison treats integer `1` and float `1.0` as equal,
/// preserving Rust's `Eq`/`Ord` contract. `Debug` is a DREAM diagnostic rather
/// than ERTS printed-term syntax. Internal hashes are implementation values,
/// unsuitable for persistence or comparisons with another runtime.
pub struct Term<'call> {
    root: RootHandle<'call, CallTerm>,
    env: Env<'call>,
}

// Rustler's raw `(NIF_TERM, Env)` handle is `RefUnwindSafe`, and its blanket
// NifReturnable contract exposes that bound. DREAM's handle points into an
// append-only OnceLock arena: a shared Term cannot mutate or invalidate an
// initialized root, and the entire arena is discarded after an unwind. The
// explicit marker preserves the observable Rustler bound without claiming the
// mutable Env capability itself is generally unwind-safe.
impl std::panic::RefUnwindSafe for Term<'_> {}

impl Copy for Term<'_> {}

impl Clone for Term<'_> {
    fn clone(&self) -> Self {
        *self
    }
}

impl fmt::Debug for Term<'_> {
    #[inline]
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.root.get(), formatter)
    }
}

impl PartialEq for Term<'_> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.root.get() == other.root.get()
    }
}

impl Eq for Term<'_> {}

impl PartialOrd for Term<'_> {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Term<'_> {
    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.root.get().cmp(other.root.get())
    }
}

impl Hash for Term<'_> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u32(self.hash_internal(0));
    }
}

impl<'call> Term<'call> {
    /// Return the call environment that owns this term handle.
    #[inline]
    pub fn get_env(self) -> Env<'call> {
        self.env
    }

    /// Return this term associated with `env`.
    ///
    /// The destination lifetime is independent of the source lifetime, matching
    /// Rustler 0.37.4 and allowing generic helpers to compile unchanged. DREAM
    /// creates one environment for each supported NIF or resource callback, so
    /// both handles must still name that same arena. This is a checked lifetime
    /// rebrand, not a copy into independently owned storage.
    ///
    /// ```
    /// fn rebrand<'source, 'destination>(
    ///     term: &rustler::Term<'source>,
    ///     env: rustler::Env<'destination>,
    /// ) -> rustler::Term<'destination> {
    ///     term.in_env(env)
    /// }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when `env` belongs to a different NIF or resource-callback arena.
    /// Rustler reaches its distinct-environment copy branch through
    /// process-independent environments such as `OwnedEnv`; DREAM permanently
    /// declines that handleless ownership model. Retain cross-context values
    /// with DREAM-native owned terms and explicit VM or process handles.
    #[inline]
    pub fn in_env<'to>(&self, env: Env<'to>) -> Term<'to> {
        self.in_call_env(env)
    }

    /// Decode this term through Rustler's call-scoped codec contract.
    ///
    /// Generated normal and dirty `#[nif]` glue uses this same trait contract
    /// for every argument, so application-defined codecs compose with the
    /// built-in value implementations.
    ///
    /// # Errors
    ///
    /// Returns whatever `T`'s [`Decoder::decode`] returns for this term;
    /// the built-in implementations return `Error::BadArg` when the term's
    /// runtime shape does not match `T`.
    #[inline]
    pub fn decode<T>(self) -> NifResult<T>
    where
        T: Decoder<'call>,
    {
        Decoder::decode(self)
    }

    /// Borrow a registered resource value carried by this term.
    ///
    /// The borrow remains valid for this normal NIF call because the call arena
    /// roots the term and therefore retains its erased resource owner. A term
    /// from another VM, module generation, or registered Rust type returns
    /// `None`. A selected resource reference retains the same exact allocation
    /// in its source-free call document. Non-resource selected values return
    /// `None` without entering the retired raw-term projection.
    #[inline]
    pub fn try_get_resource<T: Resource>(&self) -> Option<&'call T> {
        resource::borrow_resource(*self)
    }

    /// Return this atom term's Unicode string representation.
    ///
    /// Atom identities are stored canonically as UTF-8 even when they were
    /// created through Rustler's Latin-1 constructors. A non-atom term is
    /// [`Error::BadArg`], matching Rustler 0.37.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadArg`] when this term is not an atom.
    pub fn atom_to_string(&self) -> NifResult<String> {
        self.root
            .get()
            .atom()
            .map(|atom| atom.as_str().to_owned())
            .ok_or(Error::BadArg)
    }

    /// Serialize this term into an independently owned Erlang external-format binary.
    ///
    /// # Panics
    ///
    /// Panics if serialization storage cannot be allocated, matching the
    /// infallible Rustler method signature.
    #[inline]
    pub fn to_binary(self) -> OwnedBinary {
        OwnedBinary(
            document_codec::encode_document(self.selected())
                .expect("Rustler term serialization failed"),
        )
    }

    /// Hash this term using the VM-local Rustler hash contract.
    ///
    /// Equal terms and equal salts produce the same value throughout one
    /// DREAM VM. Like ERTS's internal hash, the numeric result is deliberately
    /// not a cross-runtime, cross-version, or persistence format. Rust's
    /// [`Hash`] implementation writes `hash_internal(0)` as one `u32` to the
    /// supplied [`Hasher`], matching Rustler's call shape.
    #[inline]
    pub fn hash_internal(&self, salt: u32) -> u32 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        hasher.write_u32(salt);
        self.selected().hash(&mut hasher);
        hasher.finish() as u32
    }

    /// Compute the portable 27-bit `erlang:phash2/1` value.
    ///
    /// # Panics
    ///
    /// Panics if portable-hash traversal storage cannot be allocated.
    #[inline]
    pub fn hash_phash2(&self) -> u32 {
        document_codec::phash2_document(self.selected())
            .expect("Rustler portable term hashing failed")
    }

    #[inline]
    fn in_call_env<'other>(&self, env: Env<'other>) -> Term<'other> {
        let scope = env
            .scope
            .expect("rustler::Term requires a NIF call or initialization arena");
        let root = scope
            .rebrand(self.root)
            .expect("rustler::Term::in_env requires the term's own call environment");
        Term { root, env }
    }

    #[inline]
    fn from_selected(env: Env<'call>, selected: Arc<SelectedCallTerm>) -> Self {
        let scope = env
            .scope
            .expect("rustler::Term construction requires a NIF call or initialization arena");
        Self {
            root: scope.root(selected),
            env,
        }
    }

    /// Retain an exact-VM recovered magic payload in this call's existing arena.
    /// Ordinary, expired, foreign, and unrelated references remain ordinary.
    fn retained_magic_payload(self) -> Option<&'call dreamvm_term::MagicPayload> {
        let document = self.selected();
        if let SelectedCallTerm::MagicReference { payload, .. } = document.as_ref() {
            return Some(payload);
        }
        let identity = document.reference()?.clone();
        let capability = dreamvm_resources::current_loaded_resource_call()?;
        let payload = capability
            .identity_domain()
            .recover_magic_reference(&identity)?;
        let retained = Self::from_selected(
            self.env,
            Arc::new(SelectedCallTerm::MagicReference { identity, payload }),
        );
        let SelectedCallTerm::MagicReference { payload, .. } = retained.selected().as_ref() else {
            unreachable!("the exact recovered payload was rooted as a magic reference")
        };
        Some(payload)
    }

    #[inline]
    fn selected(self) -> &'call Arc<SelectedCallTerm> {
        self.root.get()
    }
}

/// The call-scoped Rustler environment accepted by supported `#[nif]` bodies.
///
/// This surface is narrower than Rustler's general environment: it carries the
/// live call arena used by the documented term helpers and the scheduling
/// capability needed by [`schedule::consume_timeslice`]. The `#[nif]` macro
/// constructs it for one call; application code cannot construct or retain one.
/// Fresh reference creation, caller identity, local-pid codecs/liveness,
/// registered-process lookup, and same-VM [`LocalPid`] delivery through
/// [`Env::send`] are supported in ordinary process calls, admitted dirty
/// calls, and module-load callbacks. A resource destructor/down callback
/// receives a no-caller environment that supports reference minting, ETF
/// decoding, atom, boolean, integer, finite-float, unit and tuple, UTF-8 string
/// and whole-binary, local-pid, and reference codecs, local-pid liveness and
/// lookup, resource-backed binary selection, and same-VM delivery. It does not
/// support [`Env::pid`] or timeslice accounting. Supported values remain
/// immutable semantic documents until the scheduler constructs and publishes
/// them for the target process. General send targets and the remaining
/// Rustler `Env` verbs are not supported.
#[derive(Clone, Copy)]
pub struct Env<'call> {
    timeslice: &'call dyn TimesliceCapability,
    registration: Option<&'call dyn RegistrationCapability>,
    reference: Option<&'call dyn ReferenceCapability>,
    process: Option<&'call dyn ProcessCapability>,
    send: Option<&'call dyn SendCapability>,
    resource_binary_domain: Option<&'call std::sync::Arc<dreamvm_resources::NativeResourceDomain>>,
    scope: Option<CallScope<'call, CallTerm>>,
    process_caller: bool,
    // Match Rustler's invariant call lifetime. In particular, safe code cannot
    // widen a short call capability into an environment that appears to live
    // longer.
    call_id: PhantomData<*mut &'call u8>,
}

impl<'other> PartialEq<Env<'other>> for Env<'_> {
    fn eq(&self, other: &Env<'other>) -> bool {
        match (self.scope, other.scope) {
            (Some(left), Some(right)) => left.same_call(right),
            (None, None) => std::ptr::eq(self.timeslice, other.timeslice),
            _ => false,
        }
    }
}

impl Eq for Env<'_> {}

/// Rustler's opaque failure from [`Env::send`].
///
/// Upstream intentionally exposes no reason field: a process-call send
/// fails when ERTS cannot admit delivery, including a dead local target or an
/// exiting current process.
#[derive(Clone, Copy, Debug)]
pub struct SendError;

impl<'call> Env<'call> {
    #[inline]
    fn make_badarg_term(self) -> Term<'call> {
        let scope = self
            .scope
            .expect("Rustler enif_make_badarg compatibility requires a term environment");
        scope.mark_badarg();
        // ERTS marks the environment's pending exception and returns a
        // non-value. Safe Rustler code still expects a branded Term, so keep a
        // private placeholder rooted in the call. The sticky marker turns an
        // ordinary generated-NIF term return into badarg; a later explicit
        // raise can replace it, and initialization callbacks use their own
        // bool/panic contract, matching ERTS in both cases.
        Term::from_selected(self, Arc::new(SelectedCallTerm::Nil))
    }

    #[inline]
    fn consume_timeslice(self, percent: i32) -> bool {
        self.timeslice.consume_timeslice(percent)
    }

    #[inline]
    fn process_capability(self) -> &'call dyn ProcessCapability {
        self.process
            .expect("Rustler process Env operation requires a scheduled process NIF call")
    }

    #[inline]
    fn intern_atom_latin1(self, bytes: &[u8]) -> Result<erly_symbols::Atom, ()> {
        self.process_capability().intern_atom_latin1(bytes)
    }

    #[inline]
    fn intern_atom_identity(self, atom: &erly_symbols::Atom) -> Result<erly_symbols::Atom, ()> {
        let mut latin1 = [0_u8; 255];

        let mut len = 0usize;
        let mut is_latin1 = true;
        for ch in atom.as_str().chars() {
            if len == latin1.len() || u32::from(ch) > u32::from(u8::MAX) {
                is_latin1 = false;
                break;
            }
            latin1[len] = ch as u8;
            len += 1;
        }
        if is_latin1 {
            return self.intern_atom_latin1(&latin1[..len]);
        }

        self.process_capability().intern_atom_utf8(atom.as_str())
    }

    #[inline]
    fn existing_atom_latin1(self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
        self.process_capability().existing_atom_latin1(bytes)
    }

    #[inline]
    fn mint_reference(self) -> dreamvm_term::Ref {
        if let Some(reference) = self.reference {
            reference.make_ref()
        } else {
            self.process
                .expect(
                    "DREAM supports Rustler Env::make_ref only in ordinary, admitted dirty, and initialization calls",
                )
                .make_ref()
        }
    }

    #[inline]
    fn has_process_caller(self) -> bool {
        self.process_caller
    }

    #[inline]
    fn canonical_local_pid(self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
        self.process_capability().canonical_local_pid(pid)
    }

    #[inline]
    fn is_local_process_alive(self, pid: &dreamvm_term::Pid) -> bool {
        self.process_capability().is_process_alive(pid)
    }

    #[inline]
    fn local_pid_domain(self) -> dreamvm_bif_traits::LocalPidDomain {
        self.process_capability().local_pid_domain()
    }

    /// Return the pid of the process executing this NIF call.
    ///
    /// Normal calls and module-load callbacks read the live process
    /// environment. An admitted dirty call carries the same caller identity
    /// into its worker-local environment. A direct off-slot shim call has no
    /// caller.
    ///
    /// # Panics
    ///
    /// Panics at the shim boundary when this environment has no calling
    /// process, matching Rustler's process-independent environment contract.
    /// No tracee or scheduler identity is substituted.
    #[inline]
    pub fn pid(self) -> LocalPid {
        let process = self.process_capability();
        LocalPid::bound(process.pid(), process.local_pid_domain())
    }

    /// Check whether a local process is alive in this VM.
    ///
    /// A retained pid from another in-process DREAM VM is never considered
    /// alive, even when its visible pid bits collide with a local process.
    #[inline]
    pub fn is_process_alive(self, pid: LocalPid) -> bool {
        pid.belongs_to(&self.local_pid_domain()) && self.is_local_process_alive(&pid.0)
    }

    /// Create a fresh BEAM reference in this environment.
    ///
    /// The live VM supplies the canonical local node identity and the counter
    /// shared by all of its reference sources. Ordinary calls and module-load
    /// callbacks and resource destructor/down callbacks carry this narrow
    /// capability; no caller pid is required. An admitted dirty call mints
    /// through its exact VM. A direct generated shim has no selected VM and
    /// fails loudly.
    ///
    /// # Panics
    ///
    /// Panics when this environment carries no reference-minting authority,
    /// such as a direct authority-free generated-shim call. An admitted
    /// selected resource callback is certified and does not require a caller
    /// process.
    #[inline]
    pub fn make_ref(self) -> Reference<'call> {
        let reference = self.mint_reference();
        Reference(Term::from_selected(
            self,
            Arc::new(SelectedCallTerm::Reference(reference)),
        ))
    }

    /// Decode the first external-format term in `data` without admitting new
    /// atoms or inactive `fun M:F/A` references.
    ///
    /// The returned byte count includes the ETF version byte and the complete
    /// first term but excludes arbitrary trailing bytes. Malformed input and
    /// `COMPRESSED_EXT` return `None`, matching Rustler 0.37.4's
    /// `enif_binary_to_term` wrapper. DREAM applies no default size or
    /// nesting-depth policy ceiling. ETF wire widths, checked lengths, and
    /// allocation refusal still constrain decoding; its scanner, constructor,
    /// and cleanup are iterative. This operation is available in ordinary NIF
    /// calls, module-load callbacks, resource destructor/down callbacks, and
    /// admitted dirty calls. Decoding retains an immutable semantic document.
    /// Its supported projections can inspect that document, and
    /// [`Env::send`] can publish the complete decoded subtree as the same BEAM value.
    #[inline]
    pub fn binary_to_term(self, data: &[u8]) -> Option<(Term<'call>, usize)> {
        {
            let (term, consumed) = self.timeslice.decode_external_term_selected(data, true)?;
            Some((Term::from_selected(self, term), consumed))
        }
    }

    /// Decode the first external-format term in `data`, admitting every atom
    /// and accepting inactive `fun M:F/A` references carried by that term.
    ///
    /// Malformed input and `COMPRESSED_EXT` still return `None`; trailing bytes
    /// are accepted and excluded from the returned consumed count. The same
    /// size, allocation, and iterative depth contract as
    /// [`Env::binary_to_term`] applies. This operation is available in ordinary
    /// NIF calls, module-load callbacks, resource destructor/down callbacks,
    /// and admitted dirty calls. Selected resource callbacks receive the same
    /// immutable semantic-document representation described by the safe form.
    ///
    /// # Safety
    ///
    /// The caller must trust the input's atom vocabulary. Atoms admitted by a
    /// successful decode are permanent VM state and unbounded attacker-chosen
    /// atom names can exhaust the VM's atom capacity.
    #[allow(unsafe_code)]
    #[inline]
    pub unsafe fn binary_to_term_trusted(self, data: &[u8]) -> Option<(Term<'call>, usize)> {
        {
            let (term, consumed) = self.timeslice.decode_external_term_selected(data, false)?;
            Some((Term::from_selected(self, term), consumed))
        }
    }

    /// Resolve a local pid or a registered process name.
    ///
    /// This matches Rustler 0.37.4's two-stage behavior: a pid term is decoded
    /// directly as [`LocalPid`] without checking whether the process is alive;
    /// an atom is resolved through the VM's process-only name registry and is
    /// returned only while the selected local process is live. Missing/dead
    /// names, names registered to ports, and other term shapes return `None`.
    /// This operation requires a normal, admitted dirty, module-load, or
    /// resource-callback Env. Callback lookup is still local to the VM but has
    /// no current caller.
    ///
    /// # Panics
    ///
    /// Upstream first recognizes any pid term and then unwraps local-pid
    /// decoding, so a remote pid panics and becomes `error:nif_panicked` at
    /// Rustler's NIF boundary rather than returning `None`. DREAM preserves
    /// that edge.
    #[inline]
    pub fn whereis_pid(self, name_or_pid: impl Encoder) -> Option<LocalPid> {
        // Acquire this before inspecting the term so every input shape obeys
        // the same process-bound Env boundary. In particular, a direct
        // off-slot environment must not turn a non-atom into a silent `None`.
        let process = self.process_capability();
        let name_or_pid = name_or_pid.encode(self);
        if name_or_pid.is_pid() {
            return Some(name_or_pid.decode().unwrap());
        }

        let name = name_or_pid.decode::<Atom>().ok()?;
        let pid = process.whereis(&name.0)?;
        let pid = process.canonical_local_pid(&pid)?;
        process
            .is_process_alive(&pid)
            .then(|| LocalPid::bound(pid, process.local_pid_domain()))
    }

    /// Send a message to a local process from this normal, dirty, module-load,
    /// or resource-callback NIF environment.
    ///
    /// The message is encoded in this call's environment. `Err(SendError)` is
    /// returned when the retained pid belongs to another DREAM VM, when the
    /// destination has exited before delivery admission, or when a process-call
    /// sender is exiting. A resource callback sends without a current sender.
    /// Its immutable document is sealed and built only after the destination
    /// scheduler admits it. Resource-callback messages have the undefined
    /// message token and no sender identity or sender-side send trace.
    /// This is Rustler/ERTS `enif_send` behavior, not BEAM `!`'s
    /// success-on-dead-pid contract.
    ///
    /// # Errors
    ///
    /// Returns `Err(SendError)` when `pid` names a process in another DREAM
    /// VM, or when the underlying `nif_send` admission fails. Admission may
    /// fail because the destination or current process-call sender is exiting;
    /// selected callback delivery may also fail while sealing, constructing,
    /// admitting, or publishing the semantic document.
    ///
    /// # Panics
    ///
    /// Panics when `self` was not constructed with a send capability. Only
    /// the normal, dirty, module-load, and resource-callback environments
    /// listed above carry one; an off-slot query environment does not, and
    /// calling `send` on one is a caller error. An encoder panic is contained
    /// by the enclosing NIF or resource-callback boundary.
    #[inline]
    pub fn send(self, pid: &LocalPid, message: impl Encoder) -> Result<(), crate::env::SendError> {
        // D2-process queries do not grant D2-process effects. Gate before
        // encoding so an unsupported off-slot send cannot admit atoms,
        // allocate resources, or run application encoder side effects.
        let send = self
            .send
            .expect("Rustler Env::send requires an admitted process-bound NIF environment");
        let domain = send.local_pid_domain();
        if !pid.belongs_to(&domain) {
            return Err(SendError);
        }
        let message = message.encode(self);
        let delivered = send.nif_send_selected(&pid.0, Arc::clone(message.root.get()));
        delivered.then_some(()).ok_or(SendError)
    }

    /// Build Rustler's conventional `{error, reason}` return tuple.
    ///
    /// # Panics
    ///
    /// Never panics. `"error"` is a fixed ASCII literal, which
    /// `Atom::from_name` always accepts.
    #[inline]
    pub fn error_tuple(self, reason: impl Encoder) -> Term<'call> {
        let error = Atom::from_name("error").expect("the static error atom is valid");
        (error, reason).encode(self)
    }

    /// Register one resource type during this module's load callback.
    ///
    /// Like Rustler, registration is valid only in the initialization
    /// environment. Calling it from an ordinary or dirty NIF returns
    /// [`ResourceInitError`]. Custom destructors, process-down callbacks, and
    /// ordinary Rust [`Drop`] run as scheduler auxiliary work owned by this VM.
    ///
    /// This method registers type metadata only. ERTS defines no supported
    /// resource-allocation behavior in load/upgrade contexts, so
    /// [`ResourceArc::new`] is valid only in a later normal NIF call.
    ///
    /// # Errors
    ///
    /// Returns [`ResourceInitError`] when `self` was not built from a
    /// module-load environment (`self.registration` is `None`), or when
    /// the load-callback registration call itself fails (for example, `T`
    /// was already registered by this module generation).
    pub fn register<T: Resource>(&self) -> Result<(), ResourceInitError> {
        let capability = self.registration.ok_or(ResourceInitError)?;
        capability
            .register(__private::resource_registration::<T>())
            .map_err(|_| ResourceInitError)
    }

    /// Monitor a live local process on behalf of `resource`.
    ///
    /// In an ordinary process NIF, the current caller's VM domain must match
    /// `pid`. A resource destructor/down callback has no caller, so its callback
    /// environment supplies only the resource and VM authority needed for the
    /// monitor. See [`ResourceArc::monitor`] for direct callback usage.
    #[inline]
    pub fn monitor<T: Resource>(
        &self,
        resource: &ResourceArc<T>,
        pid: &LocalPid,
    ) -> Option<Monitor> {
        resource.monitor(Some(*self), pid)
    }

    /// Remove one exact process monitor from `resource`.
    ///
    /// A resource destructor/down callback has no caller-domain filter. The
    /// exact resource, VM, and monitor identities still have to match. See
    /// [`ResourceArc::demonitor`] for direct callback usage.
    #[inline]
    pub fn demonitor<T: Resource>(&self, resource: &ResourceArc<T>, monitor: &Monitor) -> bool {
        resource.demonitor(Some(*self), monitor)
    }
}

trait RegistrationCapability {
    fn register(
        &self,
        registration: dreamvm_resources::NativeResourceRegistration,
    ) -> Result<(), dreamvm_resources::NativeResourceRegistrationError>;
}

struct InitRegistration<'transaction> {
    transaction: RefCell<&'transaction mut dreamvm_resources::NativeResourceTransaction>,
}

impl RegistrationCapability for InitRegistration<'_> {
    fn register(
        &self,
        registration: dreamvm_resources::NativeResourceRegistration,
    ) -> Result<(), dreamvm_resources::NativeResourceRegistrationError> {
        self.transaction.borrow_mut().register(registration)
    }
}

trait TimesliceCapability {
    fn consume_timeslice(&self, percent: i32) -> bool;

    fn decode_external_term_selected(
        &self,
        _data: &[u8],
        _safe: bool,
    ) -> Option<(Arc<SelectedCallTerm>, usize)> {
        panic!(
            "DREAM supports selected Rustler Env::binary_to_term only in admitted callback environments"
        )
    }
}

trait ReferenceCapability {
    fn make_ref(&self) -> dreamvm_term::Ref;
}

trait ProcessCapability: ReferenceCapability {
    fn pid(&self) -> dreamvm_term::Pid;
    fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain;
    fn whereis(&self, name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid>;

    fn intern_atom_utf8(&self, name: &str) -> Result<erly_symbols::Atom, ()>;
    fn intern_atom_latin1(&self, bytes: &[u8]) -> Result<erly_symbols::Atom, ()>;
    fn existing_atom_latin1(&self, bytes: &[u8]) -> Option<erly_symbols::Atom>;
    fn canonical_local_pid(&self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid>;
    fn is_process_alive(&self, pid: &dreamvm_term::Pid) -> bool;
}

trait SendCapability {
    fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain;

    fn nif_send_selected(&self, _target: &dreamvm_term::Pid, msg: Arc<SelectedCallTerm>) -> bool {
        drop(msg);
        false
    }
}

struct SelectedProcessTimeslice<'capability> {
    capability: RefCell<&'capability mut dyn dreamvm_resources::NativeLoadTimeslice>,
    process: RefCell<&'capability mut dyn dreamvm_bif_traits::NifLoadProcessEnv>,
}

struct ResourceCallbackCapabilities<'capability> {
    capability: RefCell<&'capability mut dyn dreamvm_bif_traits::NifResourceCallbackEnv>,
}

impl TimesliceCapability for ResourceCallbackCapabilities<'_> {
    fn consume_timeslice(&self, _percent: i32) -> bool {
        panic!("Rustler resource callback environments have no caller timeslice")
    }

    fn decode_external_term_selected(
        &self,
        data: &[u8],
        safe: bool,
    ) -> Option<(Arc<SelectedCallTerm>, usize)> {
        self.capability
            .borrow_mut()
            .decode_nif_external_term_selected(data, safe)
    }
}

impl ReferenceCapability for ResourceCallbackCapabilities<'_> {
    fn make_ref(&self) -> dreamvm_term::Ref {
        self.capability.borrow_mut().make_ref()
    }
}

impl ProcessCapability for ResourceCallbackCapabilities<'_> {
    fn pid(&self) -> dreamvm_term::Pid {
        panic!("Rustler resource callback environments have no caller pid")
    }

    fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain {
        self.capability.borrow_mut().local_pid_domain()
    }

    fn whereis(&self, name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
        self.capability.borrow_mut().whereis(name)
    }

    fn intern_atom_utf8(&self, name: &str) -> Result<erly_symbols::Atom, ()> {
        self.capability
            .borrow_mut()
            .intern_atom_utf8(name)
            .map_err(|_| ())
    }

    fn intern_atom_latin1(&self, bytes: &[u8]) -> Result<erly_symbols::Atom, ()> {
        self.capability
            .borrow_mut()
            .intern_atom_latin1(bytes)
            .map_err(|_| ())
    }

    fn existing_atom_latin1(&self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
        self.capability.borrow_mut().existing_atom_latin1(bytes)
    }

    fn canonical_local_pid(&self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
        self.capability.borrow_mut().canonical_local_pid(pid)
    }

    fn is_process_alive(&self, pid: &dreamvm_term::Pid) -> bool {
        self.capability.borrow_mut().is_process_alive(pid)
    }
}

impl SendCapability for ResourceCallbackCapabilities<'_> {
    fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain {
        self.capability.borrow_mut().local_pid_domain()
    }

    fn nif_send_selected(&self, target: &dreamvm_term::Pid, msg: Arc<SelectedCallTerm>) -> bool {
        self.capability.borrow_mut().nif_send_selected(target, msg)
    }
}

impl TimesliceCapability for SelectedProcessTimeslice<'_> {
    #[inline]
    fn consume_timeslice(&self, percent: i32) -> bool {
        self.capability.borrow_mut().consume_timeslice(percent)
    }

    #[inline]
    fn decode_external_term_selected(
        &self,
        data: &[u8],
        safe: bool,
    ) -> Option<(Arc<SelectedCallTerm>, usize)> {
        self.process
            .borrow_mut()
            .decode_nif_external_term_selected(data, safe)
    }
}

impl ReferenceCapability for SelectedProcessTimeslice<'_> {
    #[inline]
    fn make_ref(&self) -> dreamvm_term::Ref {
        self.process.borrow_mut().make_ref()
    }
}

impl ProcessCapability for SelectedProcessTimeslice<'_> {
    #[inline]
    fn pid(&self) -> dreamvm_term::Pid {
        self.process
            .borrow()
            .self_pid()
            .expect("environment is process-independent")
    }

    #[inline]
    fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain {
        self.process.borrow_mut().local_pid_domain()
    }

    #[inline]
    fn whereis(&self, name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
        self.process.borrow_mut().whereis(name)
    }

    #[inline]
    fn intern_atom_utf8(&self, name: &str) -> Result<erly_symbols::Atom, ()> {
        self.process
            .borrow_mut()
            .intern_atom_utf8(name)
            .map_err(|_| ())
    }

    #[inline]
    fn intern_atom_latin1(&self, bytes: &[u8]) -> Result<erly_symbols::Atom, ()> {
        self.process
            .borrow_mut()
            .intern_atom_latin1(bytes)
            .map_err(|_| ())
    }

    #[inline]
    fn existing_atom_latin1(&self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
        self.process.borrow_mut().existing_atom_latin1(bytes)
    }

    #[inline]
    fn canonical_local_pid(&self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
        self.process.borrow_mut().canonical_local_pid(pid)
    }

    #[inline]
    fn is_process_alive(&self, pid: &dreamvm_term::Pid) -> bool {
        self.process.borrow_mut().is_process_alive(pid)
    }
}

impl SendCapability for SelectedProcessTimeslice<'_> {
    #[inline]
    fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain {
        self.process.borrow_mut().local_pid_domain()
    }

    #[inline]
    fn nif_send_selected(&self, target: &dreamvm_term::Pid, msg: Arc<SelectedCallTerm>) -> bool {
        self.process.borrow_mut().nif_send_selected(target, msg)
    }
}

enum CompletedNifCall {
    Return,
    Raise,
    BadArg,
}

/// Rustler scheduling helpers supported by DREAM's call-scoped [`Env`].
pub mod schedule {
    use super::Env;

    /// The scheduler class selected for a Rustler NIF.
    ///
    /// The numeric values match Rustler 0.37 and OTP's NIF scheduler flags.
    pub enum SchedulerFlags {
        /// Run on a normal scheduler thread.
        Normal = 0,
        /// Run on a dirty CPU scheduler thread.
        DirtyCpu = 1,
        /// Run on a dirty I/O scheduler thread.
        DirtyIo = 2,
    }

    /// Charge a percentage of the calling process's scheduling timeslice.
    ///
    /// Normal NIFs clamp `percent` to `1..=100`, charge 40 reductions per
    /// percentage point, and return whether the live call budget is exhausted.
    /// Like OTP, dirty NIFs treat this as a no-op and return `false`.
    #[inline]
    pub fn consume_timeslice(env: Env<'_>, percent: i32) -> bool {
        env.consume_timeslice(percent)
    }
}

/// An arbitrary-precision integer (Rustler's feature-gated `BigInt`).
///
/// As in Rustler 0.37.4, both this root alias and [`types::BigInt`] exist only
/// when the `big_integer` Cargo feature enables the optional `num-bigint`
/// dependency.
#[cfg(feature = "big_integer")]
pub use num_bigint::BigInt;

/// A local process identifier (Rustler's `LocalPid`).
///
/// Retains DREAM's local-pid provenance together with an opaque same-VM
/// membership proof, so a pid argument or return flows through `#[bif]`
/// without reducing local authority to visible node/id fields. Rustler
/// decoding accepts only a pid owned by the current VM; remote pids are
/// `BadArg`.
///
/// Upstream Rustler's raw pid handle is `Copy`. DREAM's provenance-bearing
/// identity is `Clone`, not `Copy`; retained values therefore cannot be reused
/// accidentally by another in-process DREAM VM.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct LocalPid(dreamvm_term::Pid, dreamvm_bif_traits::LocalPidDomain);

impl PartialOrd for LocalPid {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for LocalPid {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // The wrapper implements BEAM PID ordering directly and the retained
        // domain keeps equal visible bits from distinct in-process VMs
        // separate in Rust collections.
        self.1.cmp(&other.1).then_with(|| self.0.cmp(&other.0))
    }
}

impl LocalPid {
    #[inline]
    fn bound(pid: dreamvm_term::Pid, domain: dreamvm_bif_traits::LocalPidDomain) -> Self {
        Self(pid, domain)
    }

    #[inline]
    fn belongs_to(&self, domain: &dreamvm_bif_traits::LocalPidDomain) -> bool {
        self.1.same_vm(domain) && domain.contains(&self.0)
    }

    /// Whether this local pid is alive as observed by the ordinary NIF call.
    ///
    /// Upstream takes this receiver by value, but its raw handle is `Copy`.
    /// DREAM borrows its non-`Copy` domain-bearing representation so unchanged
    /// source can make the same liveness check and then reuse the pid.
    /// Ordinary method-call syntax is compatible. Direct by-value UFCS calls
    /// and explicitly by-value function pointers need method syntax or a
    /// closure instead.
    #[inline]
    pub fn is_alive(&self, env: Env<'_>) -> bool {
        env.is_process_alive(self.clone())
    }
}

/// Opaque resource-monitor token used by Rustler resource callback signatures.
///
/// Tokens compare by their exact opaque monitor identity. Copying or dropping
/// the handle does not change the active monitor; use
/// [`ResourceArc::demonitor`] or [`Env::demonitor`] to remove it.
#[derive(Clone, Copy)]
pub struct Monitor {
    inner: dreamvm_resources::NativeResourceMonitor,
}

impl Monitor {
    fn from_native(inner: dreamvm_resources::NativeResourceMonitor) -> Self {
        Self { inner }
    }
}

impl PartialEq for Monitor {
    fn eq(&self, other: &Self) -> bool {
        self.inner == other.inner
    }
}

/// Registration failed in a Rustler module load transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceInitError;

/// A Rust type that may be registered as a Rustler resource.
///
/// [`ResourceArc`] supports allocation, exact-generation resource-reference
/// codecs, and resource-backed binaries in admitted process and resource
/// callbacks. Module-load callbacks veto resource allocation. Custom destructors,
/// process-down callbacks, and ordinary Rust [`Drop`] run as scheduler
/// auxiliary work owned by the allocation's VM. The callback receives a fresh
/// no-caller [`Env`]: reference minting, ETF decode, local-pid lookup/liveness,
/// supported semantic codecs, same-VM send, and resource-backed binaries are
/// available, while caller identity and timeslice accounting are not.
pub trait Resource: Sized + Send + Sync + 'static {
    /// Whether this implementation supplies [`destructor`](Self::destructor).
    const IMPLEMENTS_DESTRUCTOR: bool = false;
    /// Whether this implementation supplies [`down`](Self::down).
    const IMPLEMENTS_DOWN: bool = false;

    /// Callback immediately before a resource object is dropped.
    #[allow(unused_variables)]
    fn destructor(self, env: Env<'_>) {}

    /// Callback when a process monitored by the resource exits.
    #[allow(unused_variables)]
    fn down<'a>(&'a self, env: Env<'a>, pid: LocalPid, monitor: Monitor) {}
}

/// Deprecated Rustler resource-registration helper.
///
/// New code should use `#[rustler::resource_impl]`; this remains for unchanged
/// Rustler sources that manually register a type from their load callback.
#[deprecated(since = "0.30.0", note = "Use `#[rustler::resource_impl]` instead.")]
#[macro_export]
macro_rules! resource {
    ($resource_type:ty, $env:ident) => {{
        impl ::rustler::Resource for $resource_type {}
        $env.register::<$resource_type>().is_ok()
    }};
}

/// An environment-scoped BEAM reference term (Rustler's `Reference<'a>`).
///
/// This is the Rustler 0.37.4 wrapper shape: a copyable [`Term`] handle tied
/// to one normal call, dirty worker call, initialization callback, or resource
/// destructor/down callback. Use [`Env::make_ref`] in any of those admitted
/// environments, or decode an existing reference argument in any call. It
/// cannot escape the environment's arena.
#[derive(PartialEq, Eq, Clone, Copy)]
pub struct Reference<'a>(Term<'a>);

impl Reference<'_> {
    /// Return this reference represented in `env`.
    ///
    /// The destination lifetime is independent of the source lifetime,
    /// matching Rustler 0.37.4. DREAM supports only the checked same-arena
    /// rebrand described by [`Term::in_env`]; a different call or callback
    /// panics rather than rebinding the reference.
    #[inline]
    pub fn in_env<'b>(&self, env: Env<'b>) -> Reference<'b> {
        Reference(self.0.in_env(env))
    }
}

impl<'a> Deref for Reference<'a> {
    type Target = Term<'a>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'a> From<Reference<'a>> for Term<'a> {
    #[inline]
    fn from(reference: Reference<'a>) -> Self {
        reference.0
    }
}

impl<'a> TryFrom<Term<'a>> for Reference<'a> {
    type Error = Error;

    #[inline]
    fn try_from(term: Term<'a>) -> Result<Self, Self::Error> {
        if term.is_ref() {
            Ok(Reference(term))
        } else {
            Err(Error::BadArg)
        }
    }
}

/// A newly allocated mutable binary tied to one normal or dirty NIF call.
///
/// Fill the buffer, then consume it into [`Binary`] or [`Term`] before
/// returning it to BEAM:
///
/// ```no_run
/// # fn make<'a>(env: rustler::Env<'a>) -> rustler::Binary<'a> {
/// let mut output = rustler::NewBinary::new(env, 4);
/// output.copy_from_slice(b"beam");
/// output.into()
/// # }
/// ```
///
/// Like Rustler 0.37, `NewBinary` is neither an [`Encoder`] nor a [`Decoder`]
/// and cannot be resized or retained after its call. Consuming conversion is
/// the ownership boundary: DREAM keeps the bytes mutable only in this builder,
/// then freezes and roots an immutable term after mutable access has ended.
///
/// Upstream Rustler leaves newly allocated binary bytes unspecified. DREAM
/// zero-initializes them because safe Rust cannot expose uninitialized bytes,
/// but portable source must still write every byte it later observes. DREAM's
/// current representation copies completed nonempty bytes into immutable term
/// backing at freeze time. That is an implementation detail: this API promises
/// the resulting bytes and call lifetime, not zero-copy or ERTS small-binary
/// placement.
pub struct NewBinary<'a> {
    bytes: Vec<u8>,
    env: Env<'a>,
}

impl<'a> NewBinary<'a> {
    /// Allocate a mutable binary builder in `env`.
    ///
    /// # Panics
    ///
    /// Panics when the allocation request exceeds Rust's buffer limits or when
    /// `env` has no term arena. Out-of-memory behavior follows the global Rust
    /// allocator. Normal and dirty NIF bodies both have a call arena.
    #[inline]
    pub fn new(env: Env<'a>, size: usize) -> Self {
        assert!(
            env.scope.is_some(),
            "rustler::NewBinary requires a NIF call environment"
        );
        Self {
            bytes: vec![0_u8; size],
            env,
        }
    }

    /// Borrow the complete buffer.
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        &self.bytes
    }

    /// Mutably borrow the complete buffer.
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.bytes
    }
}

impl<'a> From<NewBinary<'a>> for Term<'a> {
    #[inline]
    fn from(new_binary: NewBinary<'a>) -> Self {
        Term::from_selected(
            new_binary.env,
            Arc::new(SelectedCallTerm::Binary(Arc::from(new_binary.bytes))),
        )
    }
}

impl<'a> From<NewBinary<'a>> for Binary<'a> {
    #[inline]
    fn from(new_binary: NewBinary<'a>) -> Self {
        let term = Term::from(new_binary);
        Binary::from_term(term).expect("a newly frozen binary term is a binary")
    }
}

impl Deref for NewBinary<'_> {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl DerefMut for NewBinary<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.as_mut_slice()
    }
}

/// A borrowed BEAM binary (Rustler's `Binary<'a>`).
///
/// A directly decoded binary aliases its call-scoped term backing. An iolist
/// is flattened into a separately rooted binary term, matching Rustler 0.37.4:
/// [`to_term`](Self::to_term), [`From<Binary> for Term`](Term), and normal
/// encoding all produce that flattened binary. This type dereferences to
/// `[u8]`, so `binary.iter()`, `binary.len()`, indexing, and slice methods work
/// unchanged.
#[derive(Clone, Copy)]
pub struct Binary<'a> {
    bytes: &'a [u8],
    term: Term<'a>,
}

impl<'a> Binary<'a> {
    /// Transfer an [`OwnedBinary`] into the current call arena.
    ///
    /// # Panics
    ///
    /// Never panics. The bytes are rooted immediately in the active call
    /// backend, so [`Self::from_term`] always finds a whole-binary shape.
    #[inline]
    pub fn from_owned(owned: OwnedBinary, env: Env<'a>) -> Self {
        let term = Term::from_selected(
            env,
            Arc::new(SelectedCallTerm::Binary(Arc::from(owned.into_vec()))),
        );
        Self::from_term(term).expect("a freshly rooted binary is a binary")
    }

    /// Copy this borrowed binary into independently owned mutable storage.
    #[inline]
    pub fn to_owned(&self) -> Option<OwnedBinary> {
        OwnedBinary::from_unowned(self)
    }

    /// Inspect a term as one binary, rejecting lists and other term shapes.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when `term` is not a binary.
    #[inline]
    pub fn from_term(term: Term<'a>) -> Result<Self, Error> {
        let bytes = term.selected().binary_bytes().ok_or(Error::BadArg)?;
        Ok(Binary { bytes, term })
    }

    /// Flatten byte iodata in the current call arena.
    ///
    /// Nested proper lists and binary tails are accepted. Integer tails and
    /// integers outside the byte range return `BadArg`.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` for invalid byte iodata, or raises
    /// `system_limit` if flattening scratch cannot be reserved.
    ///
    pub fn from_iolist(term: Term<'a>) -> NifResult<Self> {
        let env = term.get_env();
        let mut pending = Vec::new();
        pending
            .try_reserve(1)
            .map_err(|_| Error::RaiseAtom("system_limit"))?;
        pending.push((term.selected().clone(), false));
        let mut bytes = Vec::new();
        while let Some((value, head)) = pending.pop() {
            if let Some(binary) = value.binary_bytes() {
                bytes
                    .try_reserve(binary.len())
                    .map_err(|_| Error::RaiseAtom("system_limit"))?;
                bytes.extend_from_slice(binary);
            } else if value.kind_name() == "nil" {
                continue;
            } else if let Some((first, tail)) = value.cons_head_tail() {
                pending
                    .try_reserve(2)
                    .map_err(|_| Error::RaiseAtom("system_limit"))?;
                pending.push((tail, false));
                pending.push((first, true));
            } else if head {
                let byte = u32::decode(Term::from_selected(env, value))?;
                let byte = u8::try_from(byte).map_err(|_| Error::BadArg)?;
                bytes
                    .try_reserve(1)
                    .map_err(|_| Error::RaiseAtom("system_limit"))?;
                bytes.push(byte);
            } else {
                return Err(Error::BadArg);
            }
        }
        Self::from_term(Term::from_selected(
            env,
            Arc::new(SelectedCallTerm::Binary(Arc::from(bytes))),
        ))
    }

    /// Return this binary as a term in the supplied call environment.
    #[inline]
    pub fn to_term<'other>(&self, env: Env<'other>) -> Term<'other> {
        self.term.in_call_env(env)
    }

    /// The inspected bytes, either borrowed directly or from a rooted iolist
    /// flattening in the same call arena.
    #[inline]
    pub fn as_slice(&self) -> &'a [u8] {
        self.bytes
    }

    /// Select `length` bytes beginning at `offset`.
    ///
    /// Results through 64 bytes copy when installed in BEAM; larger results
    /// retain the original binary backing, including nested and unaligned
    /// source windows.
    ///
    /// # Errors
    ///
    /// Returns `BadArg` if the byte range overflows or exceeds this binary,
    /// or raises `system_limit` if backing ownership cannot be admitted.
    #[inline]
    pub fn make_subbinary(&self, offset: usize, length: usize) -> NifResult<Binary<'a>> {
        offset
            .checked_add(length)
            .filter(|end| *end <= self.bytes.len())
            .ok_or(Error::BadArg)?;
        let source = match self.term.selected().as_ref() {
            SelectedCallTerm::RetainedBinary(range) => range.clone(),
            SelectedCallTerm::Binary(bytes) => {
                dreamvm_term::RetainedBinaryRange::try_from_shared_bytes(Arc::clone(bytes))
                    .map_err(|_| Error::RaiseAtom("system_limit"))?
            }
            SelectedCallTerm::NativeResourceBinary(lease) => {
                dreamvm_term::RetainedBinaryRange::try_from_native_resource(lease.clone())
                    .map_err(|_| Error::RaiseAtom("system_limit"))?
            }
            SelectedCallTerm::Bounded { document, node } => match document.kind(*node) {
                Some(dreamvm_bif_traits::NifLoadTermNodeKind::RetainedBinary(range)) => {
                    range.clone()
                }
                _ => {
                    dreamvm_term::RetainedBinaryRange::try_from_shared_bytes(Arc::from(self.bytes))
                        .map_err(|_| Error::RaiseAtom("system_limit"))?
                }
            },
            _ => return Err(Error::BadArg),
        };
        let range = source
            .checked_byte_subrange(offset, length)
            .ok_or(Error::BadArg)?;
        Self::from_term(Term::from_selected(
            self.term.get_env(),
            Arc::new(SelectedCallTerm::RetainedBinary(range)),
        ))
    }
}

impl<'a> From<Binary<'a>> for Term<'a> {
    #[inline]
    fn from(binary: Binary<'a>) -> Self {
        binary.term
    }
}

impl std::borrow::Borrow<[u8]> for Binary<'_> {
    #[inline]
    fn borrow(&self) -> &[u8] {
        self.as_slice()
    }
}

impl Deref for Binary<'_> {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        self.bytes
    }
}

impl Hash for Binary<'_> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

impl PartialEq for Binary<'_> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for Binary<'_> {}

/// An owned, mutable BEAM binary buffer (Rustler's `OwnedBinary`).
///
/// Encodes as a BEAM binary. A `Vec<u8>` in DREAM's codec is a *list* of
/// integers, not a binary, so owned binary data must go through this type. It
/// is backed by an owned, growable buffer so the Rustler mutation surface
/// (`new` + zeroed alloc, `as_mut_slice`, `realloc`) works; the bytes become a
/// DREAM [`Bytes`](dreamvm_nif::Bytes) at encode time.
///
/// Construct a portable Rustler value with the upstream `new` plus mutable
/// slice surface:
///
/// ```
/// let bytes = b"beam";
/// let mut binary = rustler::OwnedBinary::new(bytes.len()).unwrap();
/// binary.as_mut_slice().copy_from_slice(bytes);
/// ```
pub struct OwnedBinary(Vec<u8>);

impl OwnedBinary {
    /// Allocate a zero-filled owned binary of `size` bytes (Rustler's
    /// `OwnedBinary::new`). Returns `None` only on the (practically
    /// unreachable) allocation-request overflow, matching Rustler's fallible
    /// signature.
    #[inline]
    pub fn new(size: usize) -> Option<Self> {
        Some(OwnedBinary(vec![0_u8; size]))
    }

    /// Copy a borrowed binary into independently owned mutable storage.
    #[inline]
    pub fn from_unowned(src: &Binary<'_>) -> Option<Self> {
        Some(OwnedBinary(src.as_slice().to_vec()))
    }

    /// View the bytes.
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    /// Mutable view of the bytes (Rustler's `OwnedBinary::as_mut_slice`).
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.0
    }

    /// Resize the buffer (new bytes zero-filled), Rustler's
    /// `OwnedBinary::realloc`. Always succeeds on DREAM's owned buffer.
    #[inline]
    pub fn realloc(&mut self, size: usize) -> bool {
        self.0.resize(size, 0);
        true
    }

    /// Resize, always succeeding (an owned buffer never needs the copy
    /// fallback); Rustler's `OwnedBinary::realloc_or_copy`.
    #[inline]
    pub fn realloc_or_copy(&mut self, size: usize) {
        self.0.resize(size, 0);
    }

    /// Transfer this owned buffer into the supplied call environment.
    #[inline]
    pub fn release(self, env: Env<'_>) -> Binary<'_> {
        Binary::from_owned(self, env)
    }

    #[inline]
    fn into_vec(self) -> Vec<u8> {
        self.0
    }
}

impl Deref for OwnedBinary {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl std::ops::DerefMut for OwnedBinary {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

impl std::borrow::Borrow<[u8]> for OwnedBinary {
    #[inline]
    fn borrow(&self) -> &[u8] {
        self.as_slice()
    }
}

impl std::borrow::BorrowMut<[u8]> for OwnedBinary {
    #[inline]
    fn borrow_mut(&mut self) -> &mut [u8] {
        self.as_mut_slice()
    }
}

impl Hash for OwnedBinary {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

impl PartialEq for OwnedBinary {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for OwnedBinary {}

impl PartialEq<Binary<'_>> for OwnedBinary {
    #[inline]
    fn eq(&self, other: &Binary<'_>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl PartialEq<OwnedBinary> for Binary<'_> {
    #[inline]
    fn eq(&self, other: &OwnedBinary) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl FromIterator<u8> for OwnedBinary {
    #[inline]
    fn from_iter<T: IntoIterator<Item = u8>>(iter: T) -> Self {
        OwnedBinary(iter.into_iter().collect())
    }
}

/// A BEAM atom (Rustler's `Atom`).
///
/// Wraps the canonical, env-free [`erly_symbols::Atom`]. Decoding preserves
/// that identity; encoding first admits its name through the ordinary call's
/// VM atom table, so an accessor may be shared across VMs without bypassing
/// either VM's atom quota.
///
/// Rustler's `Atom` is `Copy` (a `NIF_TERM` handle); DREAM's atom identity is
/// an `Arc<str>`, so this newtype is `Clone`, not `Copy`. Source that moves an
/// atom into two positions needs a `.clone()`. The common case, calling an
/// `atoms!` accessor at each use site, is unaffected, since each call returns a
/// fresh value.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Atom(erly_symbols::Atom);

impl Atom {
    #[inline]
    pub(crate) fn from_name(name: &str) -> Result<Self, erly_symbols::AtomError> {
        erly_symbols::Atom::from_utf8(name.as_bytes()).map(Atom)
    }

    #[inline]
    pub(crate) fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// Inspect `term` as an atom.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when `term` is not an atom.
    #[inline]
    pub fn from_term(term: Term<'_>) -> NifResult<Self> {
        Decoder::decode(term)
    }

    /// Convert this atom to a term in `env`.
    ///
    /// The receiver matches Rustler's consuming signature. DREAM atoms are
    /// intentionally not `Copy`; clone the atom first when it is needed again.
    #[inline]
    pub fn to_term<'call>(self, env: Env<'call>) -> Term<'call> {
        self.encode(env)
    }

    /// Intern a Latin-1 atom in the VM owning this ordinary NIF call.
    ///
    /// More than 255 bytes is `BadArg`. Atom-table capacity exhaustion raises
    /// `system_limit`, preserving DREAM's typed runtime failure instead of
    /// aborting the VM.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when `bytes` is longer than 255 bytes, and
    /// `Error::RaiseAtom("system_limit")` when the VM's atom table is full.
    pub fn from_bytes(env: Env<'_>, bytes: &[u8]) -> NifResult<Self> {
        if bytes.len() > 255 {
            return Err(Error::BadArg);
        }
        env.intern_atom_latin1(bytes)
            .map(Atom)
            .map_err(|()| Error::RaiseAtom("system_limit"))
    }

    /// Look up a Latin-1 atom without creating it.
    ///
    /// More than 255 bytes is `BadArg`; a valid absent name is `Ok(None)`.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when `bytes` is longer than 255 bytes.
    pub fn try_from_bytes(env: Env<'_>, bytes: &[u8]) -> NifResult<Option<Self>> {
        if bytes.len() > 255 {
            return Err(Error::BadArg);
        }
        Ok(env.existing_atom_latin1(bytes).map(Atom))
    }

    /// Intern a Rust string using Rustler's Latin-1 atom contract.
    ///
    /// Every codepoint must fit in Latin-1 and the name may contain at most 255
    /// codepoints. This deliberately rejects a valid Unicode atom outside
    /// Latin-1 because upstream `Atom::from_str` uses `ERL_NIF_LATIN1`.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when `name` contains a codepoint outside
    /// Latin-1, or more than 255 codepoints; and (via [`Self::from_bytes`])
    /// `Error::RaiseAtom("system_limit")` when the VM's atom table is full.
    pub fn from_str(env: Env<'_>, name: &str) -> NifResult<Self> {
        if name.is_ascii() {
            return Self::from_bytes(env, name.as_bytes());
        }

        let mut latin1 = Vec::with_capacity(name.len().min(255));
        for ch in name.chars() {
            if latin1.len() == 255 || u32::from(ch) > u32::from(u8::MAX) {
                return Err(Error::BadArg);
            }
            latin1.push(ch as u8);
        }
        Self::from_bytes(env, &latin1)
    }
}

impl fmt::Debug for Atom {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut rendered = String::new();
        erly_symbols::push_atom_name(&mut rendered, self.as_str());
        formatter.write_str(&rendered)
    }
}

impl PartialEq<Term<'_>> for Atom {
    #[inline]
    fn eq(&self, other: &Term<'_>) -> bool {
        {
            let selected = other.selected();
            selected.atom() == Some(&self.0)
        }
    }
}

/// Rustler's `atoms!` macro: generate cached atom accessors.
///
/// `atoms! { ok, error, custom = "custom.name" }` expands to `pub fn ok()`,
/// `pub fn error()`, `pub fn custom()`, each returning the interned [`Atom`].
/// Same shape as Rustler's macro (a shared `RustlerAtoms` cell plus per-atom
/// accessor), but interning is env-free, so no `OwnedEnv` is needed. Custom
/// expressions are evaluated once in declaration order during the shared
/// initialization. Names must fit Rustler's Latin-1 and 255-codepoint limits;
/// a failed initialization panics and the next access retries it.
#[macro_export]
macro_rules! atoms {
    {
        $(
            $( #[$attr:meta] )*
            $name:ident $( = $str:expr )?
        ),* $(,)?
    } => {
        #[allow(non_snake_case, dead_code)]
        struct RustlerAtoms {
            $( $name: $crate::Atom ),*
        }
        impl RustlerAtoms {
            fn get() -> &'static Self {
                use ::std::sync::OnceLock;
                static RUSTLER_ATOMS: OnceLock<RustlerAtoms> = OnceLock::new();
                RUSTLER_ATOMS.get_or_init(|| RustlerAtoms {
                    $( $name: $crate::atoms!(@make $name $( = $str )?) ),*
                })
            }
        }
        $(
            $( #[$attr] )*
            pub fn $name() -> $crate::Atom {
                RustlerAtoms::get().$name.clone()
            }
        )*
    };
    (@make $name:ident) => { $crate::atoms!(@make $name = ::core::stringify!($name)) };
    (@make $name:ident = $str:expr) => {{
        let name: &str = $str;
        $crate::__private::atom_from_name(name)
    }};
}

/// A NIF result (Rustler's `NifResult<T> = Result<T, Error>`).
///
/// Generated normal and dirty `#[nif]` glue applies [`Error`]'s Rustler
/// return/raise semantics inside the live call Env. Admitted dirty calls carry
/// explicit VM atom-admission authority. Outcomes are selected inside the call
/// arena before the runtime publishes its return or exception terminal.
pub type NifResult<T> = Result<T, Error>;

/// A pre-encoded term or Rustler error returned from a NIF body.
///
/// This matches Rustler 0.37's public `Return<'a>` surface. Most NIFs return
/// ordinary encodable values or [`NifResult`]; `Return` is useful when a helper
/// has already selected either a call-scoped term or a semantic Rustler error.
pub enum Return<'a> {
    /// Return this term directly from the current normal call.
    Term(Term<'a>),
    /// Apply Rustler's semantic error conversion with the current call Env.
    Error(Error),
}

/// Rustler's `Error`: the ways a NIF signals failure.
///
/// The raise variants select an error exception in the live call arena:
///
/// - `BadArg` -> `error:badarg`.
/// - `RaiseAtom(name)` -> raises the atom (`error:name`).
/// - `RaiseTerm(term)` -> raises the encoded term (`error:Term`).
///
/// The two **return** variants are returns in stock Rustler, not raises:
/// `Error::Atom(name)` makes the NIF *return* the bare atom, and `Error::Term(t)`
/// makes it *return* `{error, t}`.
///
/// Generated normal and admitted dirty `#[nif]` calls apply every variant
/// semantically inside their live call arena. `RaiseTerm` and `Term` carry Rustler's
/// `Box<dyn Encoder>` payload contract. Dirty argv and completion values cross
/// the scheduler boundary only in detached storage; arena handles do not. A
/// call environment without VM atom-admission authority rejects an
/// atom-admitting variant at the enclosing panic boundary.
pub enum Error {
    /// The NIF was called with the wrong number or type of arguments.
    BadArg,
    /// Return the atom `name` from a NIF.
    Atom(&'static str),
    /// Raise the atom `name` as an exception.
    RaiseAtom(&'static str),
    /// Raise the encoded term as an exception.
    RaiseTerm(Box<dyn Encoder>),
    /// Return `{error, term}` from a NIF.
    Term(Box<dyn Encoder>),
}

impl std::fmt::Debug for Error {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::BadArg => write!(fmt, "{{error, badarg}}"),
            Error::Atom(value) => write!(fmt, "{{error, {value}}}"),
            Error::RaiseAtom(value) => write!(fmt, "throw({value})"),
            Error::RaiseTerm(_) => write!(fmt, "throw(<term>)"),
            Error::Term(_) => write!(fmt, "{{error, {{:error, <term>}}}}"),
        }
    }
}

// The public high-level profile and its permanent boundaries are classified in
// the crate scope document. Keep generated-only runtime glue below out of the
// supported application facade.

/// Hidden runtime glue used by the compatibility macros.
///
/// A Rustler crate depends only on `rustler`, so `#[bif]`'s facade rewrite
/// cannot name DREAM's component crates directly; it rewrites generated paths
/// to `::rustler::__private::<alias>`. Each alias below contains only the
/// items emitted by `#[nif]`, `init!`, `#[resource_impl]`, or the resulting
/// Rustler-authored `#[bif]`; this is deliberately not a second public route
/// into DREAM's implementation crates. These public-but-hidden names are a
/// trusted generated ABI, not an authority or hostile-native-code boundary:
/// Rust cannot authenticate proc-macro provenance, so code which deliberately
/// depends on low-level DREAM implementation crates can reproduce inventory
/// rows. Supported Rustler code cannot construct or install the exact-VM dirty
/// capability, and the facade exposes only the companion ABI names generated
/// code must reference.
#[doc(hidden)]
pub mod __private {
    use super::Encoder as _;

    /// Intern one validated atom name for code emitted by [`crate::atoms!`].
    #[doc(hidden)]
    pub fn atom_from_name(name: &str) -> super::Atom {
        // Upstream atoms! evaluates each expression once, then interns it
        // through Atom::from_str. Enforce that public Latin-1/255-codepoint
        // boundary in the generated ABI itself, including when deliberately
        // called without going through the macro arm.
        let mut codepoints = 0_usize;
        for ch in name.chars() {
            codepoints += 1;
            if codepoints > 255 || u32::from(ch) > u32::from(u8::MAX) {
                panic!("rustler::atoms!: bad atom string");
            }
        }
        super::Atom::from_name(name).expect("rustler::atoms!: bad atom string")
    }

    pub use dreamvm_bif_macro::bif;

    /// Exact process-environment types emitted by normal Rustler NIF glue.
    #[doc(hidden)]
    pub mod bif_traits {

        pub use dreamvm_bif_traits::{
            BifArgs, BifCostFn, BifCostMetadata, BifCostModel, BifDeclaration, BifRegistration,
            BifSchedule, BifVisibility, DeclaredBifCostKind, DeclaredBifCostProvenance,
            ExceptionSpec, NativeAuthoringSurface, NativeCall, NativeCallInstallRejection,
            NativeOutcome, ReductionChargeOwner, bif_cost_arg_len,
        };
        pub use dreamvm_bif_traits::{
            NifCallTermDocument, NifLoadProcessEnv, NifLoadTermDocument, NifResourceCallbackEnv,
        };

        /// Scheduler marker installed around Rustler-authored calls.
        #[doc(hidden)]
        pub mod scheduler_thread {
            pub use dreamvm_bif_traits::scheduler_thread::with_scheduler_thread;
        }
    }

    /// Exact load-interception rows emitted by `init!`.
    #[doc(hidden)]
    pub mod code_server {
        /// `load_nif` interception descriptors generated by `init!`.
        #[doc(hidden)]
        pub mod nif_interception {
            pub use dreamvm_code_server::nif_interception::{
                ModuleNifInterception, SelectedModuleNifLoadInterception, VerifiedAgainst,
            };
        }
    }

    /// Exact outcome and registration vocabulary emitted by `#[bif]`.
    #[doc(hidden)]
    pub mod error {

        pub use dreamvm_bif_traits::{
            BifCostMetadata, BifCostModel, BifDeclaration, BifSchedule, BifVisibility,
            DeclaredBifCostKind, DeclaredBifCostProvenance, NativeAuthoringSurface, NativeOutcome,
            ReductionChargeOwner,
        };
    }

    /// Exact typed-codec operations emitted for dirty Rustler arguments/results.
    #[doc(hidden)]
    pub mod nif {
        pub use dreamvm_nif::{Decode, OwnedTerm};
    }

    /// Exact process registration vocabulary emitted by `#[bif]`.
    #[doc(hidden)]
    pub mod process {
        pub use dreamvm_process::__dreamvm_selected_process_bif;
        pub use dreamvm_process::process_bif::SelectedRustlerCall;

        #[doc(hidden)]
        pub mod process_bif {
            pub use dreamvm_process::process_bif::SelectedRustlerCall;
        }
        pub use dreamvm_process::{ProcessBifContext, SelectedProcessBifRegistration};
    }

    /// Exact resource-registration and dirty-dispatch vocabulary emitted by
    /// the compatibility macros.
    #[doc(hidden)]
    pub mod resources {
        pub use dreamvm_resources::{
            CaughtDispatch, NativeLoadTimeslice, NativeNifCallCallback, NativeResourceDeclaration,
            NativeResourceDomain, NativeResourceTransaction,
        };

        /// Rustler-authored dirty-call attribution check.
        #[doc(hidden)]
        pub mod async_bif {
            pub use dreamvm_resources::async_bif::owning_pid_attribution;
        }

        /// Bounded dirty worker dispatch emitted by `#[bif]`.
        #[doc(hidden)]
        pub mod blocking_pool {
            pub use dreamvm_resources::blocking_pool::{current, run_tracked, spawn_fallback};
        }

        /// Cancellation plumbing synthesized around a Rustler dirty body.
        #[doc(hidden)]
        pub mod cancel {
            pub use dreamvm_resources::cancel::{CancelOnDrop, CancelToken};
        }
    }

    /// Raw term types required by the generated dispatch function signature.
    #[doc(hidden)]
    pub mod term {
        pub use dreamvm_term::Pid;
    }

    /// Atom type used only to build the generated dirty-panic exception.
    #[doc(hidden)]
    pub mod symbols {
        pub use erly_symbols::Atom;
    }

    /// Inventory submission macro used by generated registration rows.
    #[doc(hidden)]
    pub mod inventory {
        pub use inventory::submit;
    }

    /// Tokio operations emitted by the dirty-call adapter.
    #[doc(hidden)]
    pub mod tokio {
        /// Runtime detection for selecting the tracked blocking pool.
        #[doc(hidden)]
        pub mod runtime {
            pub use tokio::runtime::Handle;
        }

        /// The one task helper used by dirty dispatch.
        #[doc(hidden)]
        pub mod task {
            pub use tokio::task::unconstrained;
        }
    }

    /// Build the one registration descriptor used by automatic and manual
    /// Rustler resource registration.
    ///
    /// Reading the trait constants after `#[resource_impl]` expands preserves
    /// upstream's explicit-constant override: a callback method accompanied by
    /// `IMPLEMENTS_* = false` is not installed.
    #[doc(hidden)]
    pub const fn resource_registration<T: super::Resource>()
    -> dreamvm_resources::NativeResourceRegistration {
        dreamvm_resources::NativeResourceRegistration::new::<T>()
            .with_destructor(if T::IMPLEMENTS_DESTRUCTOR {
                Some(run_resource_destructor::<T>)
            } else {
                None
            })
            .with_down_callback(if T::IMPLEMENTS_DOWN {
                Some(run_resource_down::<T>)
            } else {
                None
            })
    }

    fn run_resource_destructor<T: super::Resource>(
        value: Box<dyn std::any::Any + Send>,
        callback: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
        lease: dreamvm_resources::NativeResourceTypeLease,
    ) {
        let value = *value
            .downcast::<T>()
            .expect("registered Rustler destructor received the wrong resource type");
        with_resource_callback_env(callback, lease, |env| value.destructor(env));
    }

    fn run_resource_down<T: super::Resource>(
        value: &dyn std::any::Any,
        callback: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
        lease: dreamvm_resources::NativeResourceTypeLease,
        pid: dreamvm_term::Pid,
        pid_domain: dreamvm_bif_traits::LocalPidDomain,
        monitor: dreamvm_resources::NativeResourceMonitor,
    ) {
        let value = value
            .downcast_ref::<T>()
            .expect("registered Rustler down callback received the wrong resource type");
        let pid = super::LocalPid::bound(pid, pid_domain);
        let monitor = super::Monitor::from_native(monitor);
        let identity_domain = callback.resource_identity_domain();
        let allocation = dreamvm_resources::LoadedResourceCallCapability::for_resource_callback(
            lease.module(),
            std::sync::Arc::clone(lease.resource_set()),
            identity_domain,
            lease,
        );
        let callback_capabilities = super::ResourceCallbackCapabilities {
            capability: std::cell::RefCell::new(callback),
        };
        let env_capabilities: (
            &dyn super::TimesliceCapability,
            &dyn super::ReferenceCapability,
        ) = (&callback_capabilities, &callback_capabilities);

        dreamvm_resources::with_loaded_resource_call(Some(allocation), || {
            dreamvm_bif_traits::scheduler_thread::with_scheduler_thread(|| {
                super::call_arena::with_call_scope_and::<_, super::CallTerm, _>(
                    &env_capabilities,
                    |capabilities, scope, _| {
                        let env = super::Env {
                            timeslice: capabilities.0,
                            registration: None,
                            reference: Some(capabilities.1),
                            process: Some(&callback_capabilities),
                            send: Some(&callback_capabilities),
                            resource_binary_domain: None,
                            scope: Some(scope),
                            process_caller: false,
                            call_id: std::marker::PhantomData,
                        };
                        super::resource::with_resource_callback_context(|| {
                            value.down(env, pid, monitor);
                        });
                    },
                )
                .body
            })
        });
    }

    fn with_resource_callback_env(
        callback: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
        lease: dreamvm_resources::NativeResourceTypeLease,
        body: impl for<'call> FnOnce(super::Env<'call>),
    ) {
        let identity_domain = callback.resource_identity_domain();
        let allocation = dreamvm_resources::LoadedResourceCallCapability::for_resource_callback(
            lease.module(),
            std::sync::Arc::clone(lease.resource_set()),
            identity_domain,
            lease,
        );
        let callback_capabilities = super::ResourceCallbackCapabilities {
            capability: std::cell::RefCell::new(callback),
        };
        let env_capabilities: (
            &dyn super::TimesliceCapability,
            &dyn super::ReferenceCapability,
        ) = (&callback_capabilities, &callback_capabilities);

        dreamvm_resources::with_loaded_resource_call(Some(allocation), || {
            dreamvm_bif_traits::scheduler_thread::with_scheduler_thread(|| {
                super::call_arena::with_call_scope_and::<_, super::CallTerm, _>(
                    &env_capabilities,
                    |capabilities, scope, _| {
                        let env = super::Env {
                            timeslice: capabilities.0,
                            registration: None,
                            reference: Some(capabilities.1),
                            process: Some(&callback_capabilities),
                            send: Some(&callback_capabilities),
                            resource_binary_domain: None,
                            scope: Some(scope),
                            process_caller: false,
                            call_id: std::marker::PhantomData,
                        };
                        super::resource::with_resource_callback_context(|| body(env));
                    },
                )
                .body
            })
        });
    }

    /// Run a Rustler `init!` callback over one source-free selected load-info
    /// document.
    ///
    /// The callback receives resource, timeslice, identity, and real-caller
    /// capabilities. Its branded terms contain
    /// only immutable host semantic nodes and cannot expose an owning DREAM
    /// term or a resident process word.
    #[doc(hidden)]
    pub fn run_selected_init_callback(
        transaction: &mut dreamvm_resources::NativeResourceTransaction,
        resource_domain: &std::sync::Arc<dreamvm_resources::NativeResourceDomain>,
        timeslice: &mut dyn dreamvm_resources::NativeLoadTimeslice,
        process: &mut dyn dreamvm_bif_traits::NifLoadProcessEnv,
        load_info: dreamvm_bif_traits::NifLoadTermDocument,
        callback: impl for<'call> FnOnce(super::Env<'call>, super::Term<'call>) -> bool,
    ) -> bool {
        let timeslice = super::SelectedProcessTimeslice {
            capability: std::cell::RefCell::new(timeslice),
            process: std::cell::RefCell::new(process),
        };
        let registration = super::InitRegistration {
            transaction: std::cell::RefCell::new(transaction),
        };
        let capabilities: (
            &dyn super::TimesliceCapability,
            &dyn super::RegistrationCapability,
            &dyn super::ReferenceCapability,
        ) = (&timeslice, &registration, &timeslice);
        let load_info = std::sync::Arc::new(load_info);

        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (accepted, allocation_attempted) =
                super::init_resource_allocation::with_scope(|| {
                    dreamvm_resources::with_loaded_resource_call(None, || {
                        dreamvm_bif_traits::scheduler_thread::with_scheduler_thread(|| {
                            super::call_arena::with_call_scope_and::<_, super::CallTerm, _>(
                                &capabilities,
                                |capabilities, scope, _| {
                                    let env = super::Env {
                                        timeslice: capabilities.0,
                                        registration: Some(capabilities.1),
                                        reference: Some(capabilities.2),
                                        process: Some(&timeslice),
                                        send: Some(&timeslice),
                                        resource_binary_domain: Some(resource_domain),
                                        scope: Some(scope),
                                        process_caller: true,
                                        call_id: std::marker::PhantomData,
                                    };
                                    let node = load_info.root();
                                    let load_info = super::Term::from_selected(
                                        env,
                                        std::sync::Arc::new(super::SelectedCallTerm::Bounded {
                                            document: std::sync::Arc::clone(&load_info),
                                            node,
                                        }),
                                    );
                                    callback(env, load_info)
                                },
                            )
                            .body
                        })
                    })
                });
            accepted && !allocation_attempted
        }))
        .unwrap_or(false)
    }

    /// The safe DREAM analogue of Rustler's doc-hidden `NifReturned`.
    ///
    /// Upstream stores raw `NIF_TERM` words and therefore marks its conversion
    /// trait unsafe. DREAM stores branded safe term handles; there is no C
    /// pointer validity contract for an unsafe marker to express.
    #[doc(hidden)]
    pub enum NifReturned<'call> {
        Term(super::Term<'call>),
        Raise(super::Term<'call>),
        BadArg,
    }

    /// One completed selected NIF body before process-owned terminal install.
    ///
    /// The caller installs the returned document exactly once. A caught Rust
    /// panic is distinguished from Rustler's explicit `BadArg` result.
    #[doc(hidden)]
    pub use dreamvm_bif_traits::NifCallOutcome as SelectedNifCallOutcome;

    /// Admit the internal control terminal for one linked Rustler callback.
    /// The runtime consumes this marker and installs the callback's actual result.
    #[doc(hidden)]
    pub fn stage_selected_nif_call<'call>(
        call: &mut dreamvm_bif_traits::NativeCall<'call>,
        args: dreamvm_bif_traits::BifArgs<'call>,
        process: &mut dreamvm_process::ProcessBifContext<'_>,
        selected: dreamvm_process::process_bif::SelectedRustlerCall,
    ) -> dreamvm_bif_traits::NativeOutcome<'call> {
        use dreamvm_bif_traits::{ExceptionSpec, NativeCallInstallRejection, NativeOutcome};
        use dreamvm_term::RegionSetTermBuildRejection;
        let outcome = call
            .return_atom(args, erly_symbols::Atom::known("ok"))
            .unwrap_or_else(|rejection| {
                let reason = match rejection {
                    NativeCallInstallRejection::Allocation
                    | NativeCallInstallRejection::Build(
                        RegionSetTermBuildRejection::Allocation
                        | RegionSetTermBuildRejection::Capacity,
                    ) => ExceptionSpec::SystemLimit,
                    _ => ExceptionSpec::RustPanic,
                };
                call.raise(reason)
                    .expect("a rejected control terminal remains available")
            });
        if matches!(&outcome, NativeOutcome::Return(_)) {
            process
                .select_rustler_call(selected)
                .expect("one admitted process BIF selects one effect");
        }
        outcome
    }

    /// Run one normal or admitted dirty NIF body over source-free arguments.
    ///
    /// The owning lexical/worker boundary projects arguments before this call
    /// and installs the completed document afterward. The body and its effects
    /// run once even when destination installation later needs capacity.
    #[doc(hidden)]
    pub fn with_selected_nif_call(
        process: &mut dyn dreamvm_bif_traits::NifLoadProcessEnv,
        timeslice: &mut dyn dreamvm_resources::NativeLoadTimeslice,
        args: &[std::sync::Arc<super::SelectedCallTerm>],
        body: impl for<'call> FnOnce(super::Env<'call>, &[super::Term<'call>]) -> NifReturned<'call>,
    ) -> SelectedNifCallOutcome {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let process_caller = process.self_pid().is_some();
            let capabilities = super::SelectedProcessTimeslice {
                capability: std::cell::RefCell::new(timeslice),
                process: std::cell::RefCell::new(process),
            };
            super::call_arena::with_call_scope_and::<_, super::CallTerm, _>(
                &capabilities,
                |capabilities, scope, completion| {
                    let env = super::Env {
                        timeslice: capabilities,
                        registration: None,
                        reference: None,
                        process: Some(capabilities),
                        send: Some(capabilities),
                        resource_binary_domain: None,
                        scope: Some(scope),
                        process_caller,
                        call_id: std::marker::PhantomData,
                    };
                    let args: Vec<_> = args
                        .iter()
                        .map(|argument| {
                            super::Term::from_selected(env, std::sync::Arc::clone(argument))
                        })
                        .collect();
                    match body(env, &args) {
                        NifReturned::Term(term) => {
                            if scope.badarg_marked() {
                                return super::CompletedNifCall::BadArg;
                            }
                            completion
                                .promote(term.root)
                                .expect("selected Rustler NIF selected more than one return root");
                            super::CompletedNifCall::Return
                        }
                        NifReturned::Raise(term) => {
                            completion.promote(term.root).expect(
                                "selected Rustler NIF selected more than one exception root",
                            );
                            super::CompletedNifCall::Raise
                        }
                        NifReturned::BadArg => super::CompletedNifCall::BadArg,
                    }
                },
            )
        }));
        let Ok(outcome) = outcome else {
            return SelectedNifCallOutcome::Panicked;
        };
        match (outcome.body, outcome.promoted) {
            (super::CompletedNifCall::Return, Some(term)) => SelectedNifCallOutcome::Return(term),
            (super::CompletedNifCall::Raise, Some(term)) => SelectedNifCallOutcome::Raise(term),
            (super::CompletedNifCall::BadArg, None) => SelectedNifCallOutcome::BadArg,
            _ => SelectedNifCallOutcome::Panicked,
        }
    }

    /// Semantic normal-NIF return conversion.
    ///
    /// This deliberately mirrors Rustler 0.37's implementation set while
    /// remaining safe: ordinary encoders, `Result<T, Error>`, `Error`,
    /// `OwnedBinary`, and `Return<'a>` are disjoint by trait coherence.
    #[doc(hidden)]
    pub trait NifReturnable {
        fn into_returned<'call>(self, env: super::Env<'call>) -> NifReturned<'call>;
    }

    impl<T> NifReturnable for T
    where
        T: super::Encoder + std::panic::RefUnwindSafe,
    {
        #[inline]
        fn into_returned<'call>(self, env: super::Env<'call>) -> NifReturned<'call> {
            NifReturned::Term(self.encode(env))
        }
    }

    impl<T> NifReturnable for Result<T, super::Error>
    where
        T: NifReturnable,
    {
        #[inline]
        fn into_returned<'call>(self, env: super::Env<'call>) -> NifReturned<'call> {
            match self {
                Ok(value) => value.into_returned(env),
                Err(error) => error.into_returned(env),
            }
        }
    }

    impl NifReturnable for super::OwnedBinary {
        #[inline]
        fn into_returned<'call>(self, env: super::Env<'call>) -> NifReturned<'call> {
            NifReturned::Term(super::Term::from_selected(
                env,
                std::sync::Arc::new(super::SelectedCallTerm::Binary(std::sync::Arc::from(
                    self.into_vec(),
                ))),
            ))
        }
    }

    impl NifReturnable for super::Error {
        fn into_returned<'call>(self, env: super::Env<'call>) -> NifReturned<'call> {
            match self {
                super::Error::BadArg => NifReturned::BadArg,
                super::Error::Atom(name) => {
                    let atom = super::Atom::from_str(env, name).expect("Error::Atom: bad atom");
                    NifReturned::Term(atom.encode(env))
                }
                super::Error::RaiseAtom(name) => {
                    let atom =
                        super::Atom::from_str(env, name).expect("Error::RaiseAtom: bad argument");
                    NifReturned::Raise(atom.encode(env))
                }
                super::Error::RaiseTerm(payload) => {
                    NifReturned::Raise(payload.as_ref().encode(env))
                }
                super::Error::Term(payload) => {
                    let payload = payload.as_ref().encode(env);
                    let error =
                        super::Atom::from_name("error").expect("the static error atom is valid");
                    NifReturned::Term((error, payload).encode(env))
                }
            }
        }
    }

    impl NifReturnable for super::Return<'_> {
        #[inline]
        fn into_returned<'call>(self, env: super::Env<'call>) -> NifReturned<'call> {
            match self {
                super::Return::Term(term) => NifReturned::Term(term.encode(env)),
                super::Return::Error(error) => error.into_returned(env),
            }
        }
    }
}

#[cfg(test)]
mod tests;
