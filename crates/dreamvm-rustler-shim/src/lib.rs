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
//! use the same bounded callback profile and operational monitor tokens. With
//! `term-heap-kernel-migration`, that profile roots immutable semantic
//! documents for atoms, booleans, integers, finite floats, unit and tuples,
//! UTF-8 strings and whole binaries, local pids, references, decoded ETF
//! subtrees, resource references, and resource-backed binaries. Dynamic
//! predicates and typed projection over those values are supported.
//! Legacy-only list, map, tuple-helper, serialization, Rustler term-hash,
//! and sub-binary operations panic before they can create or inspect a
//! mixed-backend term. The default backend
//! retains its existing legacy term behavior.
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
use dreamvm_term::Term as RawTerm;

#[derive(Clone)]
enum CallTerm {
    Legacy(RawTerm),
    Selected(Arc<SelectedCallTerm>),
}

type SelectedCallTerm = dreamvm_bif_traits::NifCallTermDocument;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CallTermBackend {
    Legacy,
    Selected,
}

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
/// The handle points into a safe call-scoped root arena. It can be copied
/// freely inside the call, but its invariant lifetime and call-local
/// backing prevent it from escaping or crossing threads. A `Term` argument may
/// be returned directly, through [`NifResult`], or through [`Return`]; the
/// generated `#[nif]` wrapper moves the selected owned root out only after the
/// branded call scope has ended. [`get_env`](Self::get_env) and the same-call
/// form of [`in_env`](Self::in_env) are supported. Inspection and the safe
/// list, tuple, map, binary, and iodata helpers live on this type where their
/// environment backend supports them. A selected resource callback supports
/// atom, boolean, integer, finite-float, unit and tuple, UTF-8 string and
/// whole-binary, local-pid, and reference codecs, plus a subtree returned by
/// [`Env::binary_to_term`] and a resource-backed binary returned by
/// [`ResourceArc::make_binary`]. Dynamic term predicates, direct whole-binary
/// inspection, semantic equality, ordering, and Rust [`Hash`] work for these
/// selected documents. Resource references retain the exact loaded module
/// generation and decode only through that generation's resource lease. List
/// and map codecs and helpers, the raw tuple-helper module,
/// [`to_binary`](Self::to_binary), [`hash_internal`](Self::hash_internal),
/// [`hash_phash2`](Self::hash_phash2), and checked sub-binaries remain
/// legacy-only. They panic before creating or inspecting a mixed-backend term.
/// Dirty calls construct the arena on their worker after detached argv
/// handoff; the handle itself never crosses threads. General VM-effectful
/// constructors and copies between independently owned Rustler environments
/// remain unsupported.
///
/// Equality is exact BEAM-term equality. Ordering adds an exact tie-breaker
/// where stock Rustler's coercing `enif_compare` treats values such as `1` and
/// `1.0` as equal, keeping this type's `Eq`/`Ord` contract sound. `Debug` is a
/// DREAM representation diagnostic rather than ERTS's printed-term format,
/// and the internal hash is stable only inside one runtime: neither runtime
/// promises identical internal hash values or distribution across
/// implementations. On the legacy backend,
/// [`hash_phash2`](Self::hash_phash2) is the portable BEAM hash when a
/// cross-runtime value is required. Selected callback documents implement
/// semantic Rust equality, ordering, and [`Hash`], but do not expose either
/// Rustler term-hash method.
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
        match self.root.get() {
            CallTerm::Legacy(raw) => raw.fmt(formatter),
            CallTerm::Selected(selected) => selected.fmt(formatter),
        }
    }
}

impl PartialEq for Term<'_> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        match (self.root.get(), other.root.get()) {
            (CallTerm::Legacy(left), CallTerm::Legacy(right)) => left == right,
            (CallTerm::Selected(left), CallTerm::Selected(right)) => left == right,
            _ => false,
        }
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
        match (self.root.get(), other.root.get()) {
            (CallTerm::Legacy(left), CallTerm::Legacy(right)) => left.cmp(right),
            (CallTerm::Selected(left), CallTerm::Selected(right)) => left.cmp(right),
            _ => panic!("Rustler terms from different call backends cannot be compared"),
        }
    }
}

impl Hash for Term<'_> {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self.root.get() {
            CallTerm::Legacy(_) => state.write_u32(self.hash_internal(0)),
            CallTerm::Selected(selected) => selected.hash(state),
        }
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
        match self.root.get() {
            CallTerm::Legacy(raw) => match raw.view() {
                dreamvm_term::ReprView::Atom(atom) => Ok(atom.atom().as_str().to_owned()),
                _ => Err(Error::BadArg),
            },
            CallTerm::Selected(selected) => selected
                .atom()
                .map(|atom| atom.as_str().to_owned())
                .ok_or(Error::BadArg),
        }
    }

    /// Encode this term in Erlang's external term format.
    ///
    /// This is Rustler's option-free `Term::to_binary`: the returned binary is
    /// independently owned and includes the external-format version byte.
    /// Decoding it reconstructs the same value. Raw bytes are not a portable
    /// canonical form for large maps: OTP may emit its internal HAMT order,
    /// while DREAM deliberately emits BEAM term order.
    /// Encoding failure is an implementation failure and therefore panics, as
    /// the upstream wrapper does when `enif_term_to_binary` fails.
    ///
    /// # Panics
    ///
    /// Panics for a selected resource-callback document. That callback profile
    /// may resend a document returned by [`Env::binary_to_term`], but does not
    /// serialize it through the legacy raw-term encoder.
    ///
    /// Panics when `dreamvm_etf::term_to_binary` returns `Err`: this term
    /// (or a value nested inside it) has no ETF representation, or carries
    /// a magic-reference or `LOCAL_EXT` identity that cannot be published
    /// during encoding. A term already rooted in a call arena is expected
    /// to always encode; hitting this indicates an encoder or identity bug
    /// rather than a caller mistake.
    #[inline]
    pub fn to_binary(self) -> OwnedBinary {
        OwnedBinary(
            dreamvm_etf::term_to_binary(self.raw())
                .expect("rustler::Term::to_binary failed to encode a term"),
        )
    }

    /// Hash this term using the VM-local Rustler hash contract.
    ///
    /// Equal terms and equal salts produce the same value throughout one
    /// DREAM VM. Like ERTS's internal hash, the numeric result is deliberately
    /// not a cross-runtime, cross-version, or persistence format. Use
    /// [`hash_phash2`](Self::hash_phash2) when portable BEAM semantics matter.
    ///
    /// # Panics
    ///
    /// Panics for a selected resource-callback document. Rust's [`Hash`]
    /// implementation remains available for semantic hashing within Rust.
    #[inline]
    pub fn hash_internal(&self, salt: u32) -> u32 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        hasher.write_u32(salt);
        self.raw().hash(&mut hasher);
        hasher.finish() as u32
    }

    /// Return the portable 27-bit `erlang:phash2/1` value for this term.
    ///
    /// DREAM and C BEAM produce the same value for the same supported BEAM
    /// term. This method intentionally reuses DREAM's differential-tested BIF
    /// implementation instead of maintaining a second hash algorithm.
    ///
    /// # Panics
    ///
    /// Panics for a selected resource-callback document. Resend the document
    /// when the portable BEAM value is needed by a BEAM process.
    #[inline]
    pub fn hash_phash2(&self) -> u32 {
        dreamvm_bif_erlang::phash2(self.raw())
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
    fn from_raw(env: Env<'call>, raw: RawTerm) -> Self {
        assert_eq!(
            env.term_backend,
            CallTermBackend::Legacy,
            "selected Rustler calls must not root owning RawTerm values",
        );
        let scope = env
            .scope
            .expect("rustler::Term construction requires a NIF call or initialization arena");
        Self {
            root: scope.root(CallTerm::Legacy(raw)),
            env,
        }
    }

    #[inline]
    fn from_selected(env: Env<'call>, selected: Arc<SelectedCallTerm>) -> Self {
        let scope = env
            .scope
            .expect("rustler::Term construction requires a NIF call or initialization arena");
        Self {
            root: scope.root(CallTerm::Selected(selected)),
            env,
        }
    }

    #[inline]
    fn selected(self) -> Option<&'call Arc<SelectedCallTerm>> {
        match self.root.get() {
            CallTerm::Selected(selected) => Some(selected),
            CallTerm::Legacy(_) => None,
        }
    }

    #[inline]
    fn raw(self) -> &'call RawTerm {
        match self.root.get() {
            CallTerm::Legacy(raw) => raw,
            CallTerm::Selected(_) => {
                panic!("selected Rustler call terms have no owning RawTerm representation")
            }
        }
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
/// support [`Env::pid`], timeslice accounting, or raw-term-only helpers. Under
/// `term-heap-kernel-migration`, supported values remain immutable semantic
/// documents until the scheduler constructs and publishes them for the target
/// process. The default backend retains its existing legacy term behavior.
/// General send targets, arbitrary term construction, and the remaining
/// Rustler `Env` verbs are not supported.
#[derive(Clone, Copy)]
pub struct Env<'call> {
    timeslice: &'call dyn TimesliceCapability,
    registration: Option<&'call dyn RegistrationCapability>,
    reference: Option<&'call dyn ReferenceCapability>,
    vm: Option<dreamvm_bif_erlang::dirty_rustler_vm::RustlerDirtyVm<'call>>,
    process: Option<&'call dyn ProcessCapability>,
    send: Option<&'call dyn SendCapability>,
    resource_binary_domain: Option<&'call std::sync::Arc<dreamvm_resources::NativeResourceDomain>>,
    scope: Option<CallScope<'call, CallTerm>>,
    term_backend: CallTermBackend,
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
        match self.term_backend {
            CallTermBackend::Legacy => Term::from_raw(self, RawTerm::nil()),
            CallTermBackend::Selected => Term::from_selected(self, Arc::new(SelectedCallTerm::Nil)),
        }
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
    fn intern_atom(self, name: &str) -> Result<RawTerm, ()> {
        if let Some(vm) = self.vm {
            vm.intern_atom(name).map_err(|_| ())
        } else {
            self.process_capability().intern_atom(name)
        }
    }

    #[inline]
    fn intern_atom_latin1(self, bytes: &[u8]) -> Result<erly_symbols::Atom, ()> {
        if let Some(vm) = self.vm {
            vm.intern_atom_latin1(bytes).map_err(|_| ())
        } else {
            self.process_capability().intern_atom_latin1(bytes)
        }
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

        if self.term_backend == CallTermBackend::Selected && self.vm.is_none() {
            return self.process_capability().intern_atom_utf8(atom.as_str());
        }

        match self.intern_atom(atom.as_str())?.view() {
            dreamvm_term::ReprView::Atom(admitted) => Ok(admitted.atom().clone()),
            _ => Err(()),
        }
    }

    #[inline]
    fn existing_atom_latin1(self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
        if let Some(vm) = self.vm {
            vm.existing_atom_latin1(bytes)
        } else {
            self.process_capability().existing_atom_latin1(bytes)
        }
    }

    #[inline]
    fn mint_reference(self) -> dreamvm_term::Ref {
        if let Some(reference) = self.reference {
            reference.make_ref()
        } else if let Some(vm) = self.vm {
            vm.make_ref()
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
    /// Panics at the shim boundary when called from a direct off-slot
    /// environment rather than fabricating an identity.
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
        match self.term_backend {
            CallTermBackend::Legacy => {
                Reference(Term::from_raw(self, RawTerm::reference(reference)))
            }
            CallTermBackend::Selected => Reference(Term::from_selected(
                self,
                Arc::new(SelectedCallTerm::Reference(reference)),
            )),
        }
    }

    /// Decode the first external-format term in `data` without admitting new
    /// atoms or inactive `fun M:F/A` references.
    ///
    /// The returned byte count includes the ETF version byte and the complete
    /// first term but excludes arbitrary trailing bytes. Malformed input and
    /// `COMPRESSED_EXT` return `None`, matching Rustler 0.37.4's
    /// `enif_binary_to_term` wrapper. DREAM bounds the first term to 32 MiB but
    /// applies no default nesting-depth ceiling; its scanner, constructor, and
    /// cleanup are iterative. This operation is available in ordinary NIF
    /// calls, module-load callbacks, resource destructor/down callbacks, and
    /// admitted dirty calls. Under `term-heap-kernel-migration`, a resource
    /// callback receives an immutable selected document rather than a legacy
    /// raw term. Its supported projections can inspect that document, and
    /// [`Env::send`] can publish the complete decoded subtree as the same BEAM value.
    #[inline]
    pub fn binary_to_term(self, data: &[u8]) -> Option<(Term<'call>, usize)> {
        match self.term_backend {
            CallTermBackend::Legacy => {
                let (term, consumed) = self.timeslice.decode_external_term(data, true)?;
                Some((Term::from_raw(self, term), consumed))
            }
            CallTermBackend::Selected => {
                let (term, consumed) = self.timeslice.decode_external_term_selected(data, true)?;
                Some((Term::from_selected(self, term), consumed))
            }
        }
    }

    /// Decode the first external-format term in `data`, admitting every atom
    /// and accepting inactive `fun M:F/A` references carried by that term.
    ///
    /// Malformed input and `COMPRESSED_EXT` still return `None`; trailing bytes
    /// are accepted and excluded from the returned consumed count. The same
    /// 32 MiB size bound and default-unbounded iterative depth contract as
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
        match self.term_backend {
            CallTermBackend::Legacy => {
                let (term, consumed) = self.timeslice.decode_external_term(data, false)?;
                Some((Term::from_raw(self, term), consumed))
            }
            CallTermBackend::Selected => {
                let (term, consumed) = self.timeslice.decode_external_term_selected(data, false)?;
                Some((Term::from_selected(self, term), consumed))
            }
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
    /// Under `term-heap-kernel-migration`, its immutable selected document is
    /// sealed and built only after the destination scheduler admits it. The
    /// resulting message has the undefined message token and no sender identity
    /// or sender-side send trace. The default backend retains its existing
    /// legacy term path.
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
    /// calling `send` on one is a caller error. A selected resource callback
    /// also panics when `message` uses a legacy-only encoder. This happens
    /// before any mixed-backend term can be published.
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
        let delivered = match message.root.get() {
            CallTerm::Legacy(raw) => send.nif_send(&pid.0, raw.clone()),
            CallTerm::Selected(document) => send.nif_send_selected(&pid.0, Arc::clone(document)),
        };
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

    fn decode_external_term(&self, _data: &[u8], _safe: bool) -> Option<(RawTerm, usize)> {
        panic!(
            "DREAM supports Rustler Env::binary_to_term only in ordinary and initialization calls"
        )
    }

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
    fn intern_atom(&self, name: &str) -> Result<RawTerm, ()>;
    fn intern_atom_utf8(&self, name: &str) -> Result<erly_symbols::Atom, ()> {
        let admitted = self.intern_atom(name)?;
        admitted.as_atom().map(|atom| atom.atom().clone()).ok_or(())
    }
    fn intern_atom_latin1(&self, bytes: &[u8]) -> Result<erly_symbols::Atom, ()>;
    fn existing_atom_latin1(&self, bytes: &[u8]) -> Option<erly_symbols::Atom>;
    fn canonical_local_pid(&self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid>;
    fn is_process_alive(&self, pid: &dreamvm_term::Pid) -> bool;
}

trait SendCapability {
    fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain;
    fn nif_send(&self, target: &dreamvm_term::Pid, msg: RawTerm) -> bool;

    fn nif_send_selected(&self, _target: &dreamvm_term::Pid, msg: Arc<SelectedCallTerm>) -> bool {
        drop(msg);
        false
    }
}

struct ProcessTimeslice<'ops> {
    ops: RefCell<&'ops mut dyn dreamvm_bif_traits::EnvOps>,
}

impl TimesliceCapability for ProcessTimeslice<'_> {
    #[inline]
    fn consume_timeslice(&self, percent: i32) -> bool {
        // OTP's release build clamps even though the documented contract says
        // 1..=100 (`erl_nif.c::enif_consume_timeslice`). CONTEXT_REDS is 4000,
        // hence exactly 40 reductions per percentage point.
        let reductions = 40 * percent.clamp(1, 100) as u32;
        let mut ops = self.ops.borrow_mut();
        ops.charge(reductions);
        ops.should_yield()
    }

    #[inline]
    fn decode_external_term(&self, data: &[u8], safe: bool) -> Option<(RawTerm, usize)> {
        self.ops.borrow_mut().decode_nif_external_term(data, safe)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[inline]
    fn decode_external_term_selected(
        &self,
        data: &[u8],
        safe: bool,
    ) -> Option<(Arc<SelectedCallTerm>, usize)> {
        self.ops
            .borrow_mut()
            .decode_nif_external_term_selected(data, safe)
    }
}

impl ReferenceCapability for ProcessTimeslice<'_> {
    #[inline]
    fn make_ref(&self) -> dreamvm_term::Ref {
        self.ops.borrow_mut().make_ref()
    }
}

impl ProcessCapability for ProcessTimeslice<'_> {
    #[inline]
    fn pid(&self) -> dreamvm_term::Pid {
        self.ops.borrow().self_pid()
    }

    #[inline]
    fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain {
        self.ops.borrow_mut().local_pid_domain()
    }

    #[inline]
    fn whereis(&self, name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
        self.ops.borrow_mut().whereis(name)
    }

    #[inline]
    fn intern_atom(&self, name: &str) -> Result<RawTerm, ()> {
        self.ops.borrow_mut().intern_atom(name).map_err(|_| ())
    }

    #[inline]
    fn intern_atom_latin1(&self, bytes: &[u8]) -> Result<erly_symbols::Atom, ()> {
        self.ops
            .borrow_mut()
            .intern_atom_latin1(bytes)
            .map_err(|_| ())
    }

    #[inline]
    fn existing_atom_latin1(&self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
        self.ops.borrow_mut().existing_atom_latin1(bytes)
    }

    #[inline]
    fn canonical_local_pid(&self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
        self.ops.borrow_mut().canonical_local_pid(pid)
    }

    #[inline]
    fn is_process_alive(&self, pid: &dreamvm_term::Pid) -> bool {
        self.ops.borrow_mut().is_process_alive(pid)
    }
}

impl SendCapability for ProcessTimeslice<'_> {
    #[inline]
    fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain {
        self.ops.borrow_mut().local_pid_domain()
    }

    #[inline]
    fn nif_send(&self, target: &dreamvm_term::Pid, msg: RawTerm) -> bool {
        self.ops.borrow_mut().nif_send(target, msg)
    }
}

struct DirtyTimeslice<'vm> {
    vm: Option<dreamvm_bif_erlang::dirty_rustler_vm::RustlerDirtyVm<'vm>>,
}

impl TimesliceCapability for DirtyTimeslice<'_> {
    #[inline]
    fn consume_timeslice(&self, _percent: i32) -> bool {
        // `enif_consume_timeslice` is a no-op on an OTP dirty scheduler.
        false
    }

    #[inline]
    fn decode_external_term(&self, data: &[u8], safe: bool) -> Option<(RawTerm, usize)> {
        self.vm
            .expect("Rustler dirty ETF decoding requires an admitted exact VM")
            .decode_external_term(data, safe)
    }
}

impl ReferenceCapability for DirtyTimeslice<'_> {
    #[inline]
    fn make_ref(&self) -> dreamvm_term::Ref {
        self.vm
            .expect("Rustler dirty reference creation requires an admitted exact VM")
            .make_ref()
    }
}

impl ProcessCapability for DirtyTimeslice<'_> {
    #[inline]
    fn pid(&self) -> dreamvm_term::Pid {
        self.vm
            .expect("Rustler dirty caller pid requires an admitted process call")
            .caller_pid()
    }

    #[inline]
    fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain {
        self.vm
            .expect("Rustler dirty local-pid domain requires an admitted process call")
            .local_pid_domain()
    }

    #[inline]
    fn whereis(&self, name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
        self.vm
            .expect("Rustler dirty whereis requires an admitted process call")
            .whereis_pid(name)
    }

    #[inline]
    fn intern_atom(&self, name: &str) -> Result<RawTerm, ()> {
        self.vm
            .expect("Rustler dirty atom admission requires an admitted exact VM")
            .intern_atom(name)
            .map_err(|_| ())
    }

    #[inline]
    fn intern_atom_latin1(&self, bytes: &[u8]) -> Result<erly_symbols::Atom, ()> {
        self.vm
            .expect("Rustler dirty atom admission requires an admitted exact VM")
            .intern_atom_latin1(bytes)
            .map_err(|_| ())
    }

    #[inline]
    fn existing_atom_latin1(&self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
        self.vm
            .expect("Rustler dirty atom lookup requires an admitted exact VM")
            .existing_atom_latin1(bytes)
    }

    #[inline]
    fn canonical_local_pid(&self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
        self.vm
            .expect("Rustler dirty local-pid decode requires an admitted process call")
            .canonical_local_pid(pid)
    }

    #[inline]
    fn is_process_alive(&self, pid: &dreamvm_term::Pid) -> bool {
        self.vm
            .expect("Rustler dirty liveness requires an admitted process call")
            .is_process_alive(pid)
    }
}

impl SendCapability for DirtyTimeslice<'_> {
    #[inline]
    fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain {
        self.vm
            .expect("Rustler dirty NIF send requires an admitted process call")
            .local_pid_domain()
    }

    #[inline]
    fn nif_send(&self, target: &dreamvm_term::Pid, msg: RawTerm) -> bool {
        self.vm
            .expect("Rustler dirty NIF send requires an admitted process call")
            .nif_send(target, msg)
    }

    #[inline]
    fn nif_send_selected(&self, target: &dreamvm_term::Pid, msg: Arc<SelectedCallTerm>) -> bool {
        self.vm
            .expect("Rustler dirty NIF send requires an admitted process call")
            .nif_send_selected(target, msg)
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

    fn decode_external_term(&self, _data: &[u8], _safe: bool) -> Option<(RawTerm, usize)> {
        panic!("selected Rustler resource callbacks cannot create owning terms")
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

    fn intern_atom(&self, name: &str) -> Result<RawTerm, ()> {
        let _ = name;
        panic!("selected Rustler resource callbacks cannot create owning atoms")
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

    fn nif_send(&self, _target: &dreamvm_term::Pid, _msg: RawTerm) -> bool {
        panic!("selected Rustler resource callbacks cannot send owning terms")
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
    fn decode_external_term(&self, _data: &[u8], _safe: bool) -> Option<(RawTerm, usize)> {
        panic!("selected Rustler process calls cannot create owning terms")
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
        self.process.borrow().self_pid()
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
    fn intern_atom(&self, name: &str) -> Result<RawTerm, ()> {
        let _ = name;
        panic!("selected Rustler process calls cannot create owning atoms")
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
    fn nif_send(&self, _target: &dreamvm_term::Pid, _msg: RawTerm) -> bool {
        panic!("selected Rustler process calls cannot send owning terms")
    }

    #[inline]
    fn nif_send_selected(&self, target: &dreamvm_term::Pid, msg: Arc<SelectedCallTerm>) -> bool {
        self.process.borrow_mut().nif_send_selected(target, msg)
    }
}

#[cfg(test)]
fn with_term_call(
    capability: &dyn TimesliceCapability,
    body: impl for<'call> FnOnce(Env<'call>) -> Term<'call>,
) -> RawTerm {
    with_term_call_capabilities(capability, None, body)
}

#[cfg(test)]
fn with_term_call_capabilities(
    timeslice: &dyn TimesliceCapability,
    process: Option<&dyn ProcessCapability>,
    body: impl for<'call> FnOnce(Env<'call>) -> Term<'call>,
) -> RawTerm {
    let outcome = call_arena::with_call_scope_and::<_, CallTerm, _>(
        &(timeslice, process),
        |capabilities, scope, completion| {
            let env = Env {
                timeslice: capabilities.0,
                registration: None,
                reference: None,
                vm: None,
                process: capabilities.1,
                send: None,
                resource_binary_domain: None,
                scope: Some(scope),
                term_backend: CallTermBackend::Legacy,
                process_caller: capabilities.1.is_some(),
                call_id: PhantomData,
            };
            let returned = body(env);
            completion
                .promote(returned.root)
                .expect("generated Rustler glue selected more than one return root");
        },
    );
    match outcome
        .promoted
        .expect("a direct-Term Rustler NIF must select one return root")
    {
        CallTerm::Legacy(raw) => raw,
        CallTerm::Selected(_) => {
            panic!("a legacy Rustler NIF returned a selected call term")
        }
    }
}

enum CompletedNifCall {
    Return,
    Raise,
    BadArg,
}

#[cfg(test)]
fn with_nif_call(
    capability: &dyn TimesliceCapability,
    body: impl for<'call> FnOnce(Env<'call>) -> __private::NifReturned<'call>,
) -> Result<RawTerm, dreamvm_error::Exception> {
    with_nif_call_capabilities(capability, None, None, body)
}

fn with_nif_call_capabilities(
    timeslice: &dyn TimesliceCapability,
    process: Option<&dyn ProcessCapability>,
    send: Option<&dyn SendCapability>,
    body: impl for<'call> FnOnce(Env<'call>) -> __private::NifReturned<'call>,
) -> Result<RawTerm, dreamvm_error::Exception> {
    with_nif_call_vm_capabilities(timeslice, None, process, send, body)
}

fn with_nif_call_vm_capabilities(
    timeslice: &dyn TimesliceCapability,
    vm: Option<dreamvm_bif_erlang::dirty_rustler_vm::RustlerDirtyVm<'_>>,
    process: Option<&dyn ProcessCapability>,
    send: Option<&dyn SendCapability>,
    body: impl for<'call> FnOnce(Env<'call>) -> __private::NifReturned<'call>,
) -> Result<RawTerm, dreamvm_error::Exception> {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        call_arena::with_call_scope_and::<_, CallTerm, _>(
            &(timeslice, vm, process, send),
            |capabilities, scope, completion| {
                let env = Env {
                    timeslice: capabilities.0,
                    registration: None,
                    reference: None,
                    vm: capabilities.1,
                    process: capabilities.2,
                    send: capabilities.3,
                    resource_binary_domain: None,
                    scope: Some(scope),
                    term_backend: CallTermBackend::Legacy,
                    process_caller: capabilities.2.is_some(),
                    call_id: PhantomData,
                };
                let returned = body(env);
                match returned {
                    __private::NifReturned::Term(term) => {
                        if scope.badarg_marked() {
                            return CompletedNifCall::BadArg;
                        }
                        completion
                            .promote(term.root)
                            .expect("Rustler NIF selected more than one return root");
                        CompletedNifCall::Return
                    }
                    __private::NifReturned::Raise(term) => {
                        completion
                            .promote(term.root)
                            .expect("Rustler NIF selected more than one exception root");
                        CompletedNifCall::Raise
                    }
                    __private::NifReturned::BadArg => CompletedNifCall::BadArg,
                }
            },
        )
    }));

    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(_) => return Err(__private::nif_panicked_exception()),
    };
    match outcome.body {
        CompletedNifCall::Return => match outcome
            .promoted
            .expect("Rustler return completion must promote one root")
        {
            CallTerm::Legacy(raw) => Ok(raw),
            CallTerm::Selected(_) => {
                panic!("a legacy Rustler NIF returned a selected call term")
            }
        },
        CompletedNifCall::Raise => {
            let reason = match outcome
                .promoted
                .expect("Rustler exception completion must promote one root")
            {
                CallTerm::Legacy(raw) => raw,
                CallTerm::Selected(_) => {
                    panic!("a legacy Rustler NIF raised a selected call term")
                }
            };
            Err(dreamvm_error::Exception::error(reason))
        }
        CompletedNifCall::BadArg => Err(dreamvm_error::Exception::badarg()),
    }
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
/// DREAM supports normal-call allocation and legacy-backend term codecs through
/// [`ResourceArc`]. Selected resource callbacks can construct a resource and
/// expose its bytes through [`ResourceArc::make_binary`], but they cannot
/// encode or decode the opaque resource reference itself. Custom destructors,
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
        match new_binary.env.term_backend {
            CallTermBackend::Legacy => {
                Term::from_raw(new_binary.env, RawTerm::binary(new_binary.bytes))
            }
            CallTermBackend::Selected => Term::from_selected(
                new_binary.env,
                Arc::new(SelectedCallTerm::Binary(Arc::from(new_binary.bytes))),
            ),
        }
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
        let term = match env.term_backend {
            CallTermBackend::Legacy => Term::from_raw(env, RawTerm::binary(owned.into_vec())),
            CallTermBackend::Selected => Term::from_selected(
                env,
                Arc::new(SelectedCallTerm::Binary(Arc::from(owned.into_vec()))),
            ),
        };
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
        let bytes = if let Some(selected) = term.selected() {
            selected.binary_bytes().ok_or(Error::BadArg)?
        } else {
            term.raw().as_binary().ok_or(Error::BadArg)?
        };
        Ok(Binary { bytes, term })
    }

    /// Flatten a binary or iolist into a call-scoped binary.
    ///
    /// DREAM delegates the shape walk to its OTP-pinned iodata decoder. The
    /// flattened bytes are rooted in this call's arena before the borrow is
    /// returned, including for nested lists and a binary improper tail.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when `term` is not valid iodata (a binary,
    /// or a possibly-nested list of bytes, binaries, and a binary improper
    /// tail).
    ///
    /// # Panics
    ///
    /// Never panics. The flattened bytes are rooted immediately above from
    /// `RawTerm::binary(..)`, so the trailing `as_binary()` always succeeds.
    #[inline]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn from_iolist(term: Term<'a>) -> Result<Self, Error> {
        let iodata = <dreamvm_nif::IoData as dreamvm_nif::Decode>::decode(
            dreamvm_nif::TermRef::new(term.raw()),
        )
        .map_err(|_| Error::BadArg)?;
        let term = Term::from_raw(term.get_env(), RawTerm::binary(iodata.into_vec()));
        let bytes = term
            .raw()
            .as_binary()
            .expect("a freshly rooted flattened iolist is a binary");
        Ok(Binary { bytes, term })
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

    /// A checked sub-binary of `length` bytes at `offset` (Rustler's
    /// `Binary::make_subbinary`); `badarg` when the range is out of bounds.
    ///
    /// Like OTP, DREAM copies ranges up to 64 bytes into small binary storage
    /// and lets larger ranges retain the source's shared root allocation. The
    /// same rule applies when the source is a whole-byte binary at an
    /// unaligned bit offset. The returned term owns that view in the call
    /// arena, so it remains valid if the source handle is dropped.
    /// `binary:referenced_byte_size/1` exposes the retained-root size; use
    /// `binary:copy/1` on the BEAM side when a small long-lived value should
    /// release a large parent. The unsafe unchecked variant is absent under
    /// DREAM's safe-Rust policy.
    ///
    /// # Errors
    ///
    /// Returns `Error::BadArg` when `offset + length` exceeds this binary's
    /// byte length.
    ///
    /// # Panics
    ///
    /// Panics for a binary in a selected resource callback. Checked sub-binary
    /// construction still depends on the legacy raw-term representation; the
    /// selected callback profile supports inspecting and sending the complete
    /// binary instead.
    #[inline]
    pub fn make_subbinary(&self, offset: usize, length: usize) -> NifResult<Binary<'a>> {
        let term = self
            .term
            .raw()
            .binary_subrange(offset, length)
            .ok_or(Error::BadArg)?;
        let term = Term::from_raw(self.term.get_env(), term);
        Binary::from_term(term)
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl dreamvm_nif::Encode for OwnedBinary {
    #[inline]
    fn encode(&self, builder: &mut dreamvm_nif::TermBuilder) {
        dreamvm_nif::Bytes::from(self.0.clone()).encode(builder);
    }

    #[inline]
    fn encode_owned(self, builder: &mut dreamvm_nif::TermBuilder) {
        dreamvm_nif::Bytes::from(self.0).encode_owned(builder);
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
        if let Some(selected) = other.selected() {
            return selected.atom() == Some(&self.0);
        }
        matches!(
            other.raw().view(),
            dreamvm_term::ReprView::Atom(atom) if atom.atom() == &self.0
        )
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
/// return/raise semantics inside the live call Env. In a dirty call, an
/// atom-naming error path (which requires VM atom admission) is
/// panic-contained as `nif_panicked`. The direct `From<Error> for Exception`
/// implementation exists only for non-shim transitional contexts.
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
/// The **raise** variants map onto DREAM's
/// [`Exception`](dreamvm_error::Exception):
///
/// - `BadArg` -> `error:badarg`.
/// - `RaiseAtom(name)` -> raises the atom (`error:name`).
/// - `RaiseTerm(term)` -> raises the encoded term (`error:Term`).
///
/// The two **return** variants are returns in stock Rustler, not raises:
/// `Error::Atom(name)` makes the NIF *return* the bare atom, and `Error::Term(t)`
/// makes it *return* `{error, t}`.
///
/// Generated `#[nif]` glue applies every variant semantically before `#[bif]`
/// sees a raw result. The direct `From` impl is the *raise* context: it covers
/// a `rustler::Error` produced outside that semantic path (for example, a
/// native `#[bif]` returning `Result<T, rustler::Error>` directly, which has no
/// return arm). There the shim raises a self-labelled
/// `error:{rustler_shim_return_error, Value}` rather than silently converting a
/// return into a raise.
///
/// Generated normal and admitted dirty `#[nif]` calls apply every variant
/// semantically inside their live call arena. `RaiseTerm` and `Term` carry Rustler's
/// `Box<dyn Encoder>` payload contract. Dirty argv and completion values cross
/// the scheduler boundary only in detached storage; arena handles do not. A
/// direct/off-slot dirty shim has no VM authority, so an atom-admitting variant
/// there becomes `nif_panicked` rather than selecting ambient state.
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

fn rustler_error_atom(name: &str) -> Result<erly_symbols::Atom, Error> {
    let mut latin1 = Vec::with_capacity(name.len());
    for character in name.chars() {
        if u32::from(character) >= 256 {
            return Err(Error::BadArg);
        }
        latin1.push(character as u8);
    }
    erly_symbols::Atom::from_latin1(&latin1).map_err(|_| Error::BadArg)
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

impl From<Error> for dreamvm_error::Exception {
    fn from(error: Error) -> Self {
        use dreamvm_error::Exception;
        let atom = |s: &str| RawTerm::atom(rustler_error_atom(s).expect("Error atom name"));
        match error {
            Error::BadArg => Exception::badarg(),
            Error::RaiseAtom(name) => Exception::error(atom(name)),
            Error::RaiseTerm(_) | Error::Term(_) => {
                Exception::error(atom("rustler_term_error_requires_normal_env"))
            }
            // Return-shaped in Rustler; raised loudly here (see the type note).
            Error::Atom(name) => Exception::error(RawTerm::tuple(vec![
                atom("rustler_shim_return_error"),
                atom(name),
            ])),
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

    /// Exact admission-aware dirty ABI names emitted by generated code.
    ///
    /// In particular, this is not a re-export of `dreamvm-bif-erlang`: its
    /// `BifTable`, VM binder, export registry, and unrelated APIs stay
    /// unreachable through the Rustler facade.
    #[doc(hidden)]
    pub mod bif_erlang {
        /// Call-bounded companion ABI emitted by the BIF macro.
        #[doc(hidden)]
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        pub mod dirty_rustler_vm {
            pub use dreamvm_bif_erlang::dirty_rustler_vm::{
                RustlerDirtyDispatch, RustlerDirtyRegistration, RustlerDirtyVm, run_admitted,
                run_unbound,
            };
        }
    }

    pub use dreamvm_bif_macro::bif;

    /// Exact process-environment types emitted by normal Rustler NIF glue.
    #[doc(hidden)]
    pub mod bif_traits {
        pub use dreamvm_bif_traits::{
            __dreamvm_legacy_stateless_bif, __dreamvm_selected_stateless_bif,
        };
        #[cfg(feature = "term-heap-kernel-migration")]
        pub use dreamvm_bif_traits::{
            BifArgs, BifCostFn, BifCostModel, BifRegistration, NativeCall, NativeOutcome,
            bif_cost_arg_len,
        };
        pub use dreamvm_bif_traits::{
            EnvBifRegistration, EnvOps, NifExternalTermDecoder, NifLoadProcessEnv,
            NifLoadTermDocument, NifReferenceMint, NifResourceCallbackEnv,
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
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        pub use dreamvm_error::BifRegistration;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        pub use dreamvm_error::OffHeapException;
        pub use dreamvm_error::{
            BifCostMetadata, BifCostModel, BifDeclaration, BifSchedule, BifVisibility,
            DeclaredBifCostKind, DeclaredBifCostProvenance, Exception, NativeAuthoringSurface,
            NativeOutcome, ReductionChargeOwner,
        };
    }

    /// Exact typed-codec operations emitted for dirty Rustler arguments/results.
    #[doc(hidden)]
    pub mod nif {
        pub use dreamvm_nif::{Decode, OwnedTerm};
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        pub use dreamvm_nif::{TermRef, encode_owned_to_term};
    }

    /// Exact process registration vocabulary emitted by `#[bif]`.
    #[doc(hidden)]
    #[cfg(feature = "term-heap-kernel-migration")]
    pub mod process {
        pub use dreamvm_process::__dreamvm_selected_process_bif;
        pub use dreamvm_process::{ProcessBifContext, SelectedProcessBifRegistration};
    }

    /// Exact resource-registration and dirty-dispatch vocabulary emitted by
    /// the compatibility macros.
    #[doc(hidden)]
    pub mod resources {
        pub use dreamvm_resources::{
            CaughtDispatch, NativeLoadTimeslice, NativeResourceDeclaration, NativeResourceDomain,
            NativeResourceTransaction,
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
        pub use dreamvm_term::{OffHeapTerm, Pid, Term};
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
                            vm: None,
                            process: Some(&callback_capabilities),
                            send: Some(&callback_capabilities),
                            resource_binary_domain: None,
                            scope: Some(scope),
                            term_backend: super::CallTermBackend::Selected,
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
                            vm: None,
                            process: Some(&callback_capabilities),
                            send: Some(&callback_capabilities),
                            resource_binary_domain: None,
                            scope: Some(scope),
                            term_backend: super::CallTermBackend::Selected,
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

    /// Run a Rustler `init!` load callback against one private resource
    /// transaction, the real `load_nif/2` caller, and a fresh term arena.
    ///
    /// The callback receives the exact second argument of `load_nif/2`.
    /// Panics are contained here and become a load veto, matching Rustler's
    /// native callback boundary. The caller capability is bounded to the
    /// callback and exposes neither `EnvOps` nor a process table. The code
    /// server lock is not involved in this function.
    #[doc(hidden)]
    pub fn run_init_callback(
        transaction: &mut dreamvm_resources::NativeResourceTransaction,
        resource_domain: &std::sync::Arc<dreamvm_resources::NativeResourceDomain>,
        timeslice: &mut dyn dreamvm_resources::NativeLoadTimeslice,
        process: &mut dyn dreamvm_bif_traits::NifLoadProcessEnv,
        load_info: super::RawTerm,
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

        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // ERTS `enif_alloc_resource` has an internal checked-build
            // assertion that a resource type already has its committed owner
            // links (`erl_nif.c`: "not allowed in load/upgrade"); upstream
            // defines no supported result here. Mask an outer normal NIF's
            // exact-generation capability so a re-entrant DREAM load callback
            // cannot allocate against that unrelated committed generation.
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
                                        vm: None,
                                        process: Some(&timeslice),
                                        send: Some(&timeslice),
                                        resource_binary_domain: Some(resource_domain),
                                        scope: Some(scope),
                                        term_backend: super::CallTermBackend::Legacy,
                                        process_caller: true,
                                        call_id: std::marker::PhantomData,
                                    };
                                    let load_info = super::Term::from_raw(env, load_info);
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

    /// Run a Rustler `init!` callback over one source-free selected load-info
    /// document.
    ///
    /// The callback gets the same resource, timeslice, identity, and
    /// real-caller capabilities as the legacy entry. Its branded terms contain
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
                                        vm: None,
                                        process: Some(&timeslice),
                                        send: Some(&timeslice),
                                        resource_binary_domain: Some(resource_domain),
                                        scope: Some(scope),
                                        term_backend: super::CallTermBackend::Selected,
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
    pub enum SelectedNifCallOutcome {
        Return(std::sync::Arc<super::SelectedCallTerm>),
        Raise(std::sync::Arc<super::SelectedCallTerm>),
        BadArg,
        Panicked,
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
                        vm: None,
                        process: Some(capabilities),
                        send: Some(capabilities),
                        resource_binary_domain: None,
                        scope: Some(scope),
                        term_backend: super::CallTermBackend::Selected,
                        process_caller: true,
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
            (super::CompletedNifCall::Return, Some(super::CallTerm::Selected(term))) => {
                SelectedNifCallOutcome::Return(term)
            }
            (super::CompletedNifCall::Raise, Some(super::CallTerm::Selected(term))) => {
                SelectedNifCallOutcome::Raise(term)
            }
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
            NifReturned::Term(match env.term_backend {
                super::CallTermBackend::Legacy => {
                    super::Term::from_raw(env, super::RawTerm::binary(self.into_vec()))
                }
                super::CallTermBackend::Selected => super::Term::from_selected(
                    env,
                    std::sync::Arc::new(super::SelectedCallTerm::Binary(std::sync::Arc::from(
                        self.into_vec(),
                    ))),
                ),
            })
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

    /// Run one normal NIF's decode, body, and semantic return conversion under
    /// a single call brand and panic boundary, then promote the selected root.
    #[doc(hidden)]
    pub fn with_process_nif_call(
        ops: &mut dyn dreamvm_bif_traits::EnvOps,
        body: impl for<'call> FnOnce(super::Env<'call>) -> NifReturned<'call>,
    ) -> Result<super::RawTerm, dreamvm_error::Exception> {
        let capability = super::ProcessTimeslice {
            ops: std::cell::RefCell::new(ops),
        };
        super::with_nif_call_capabilities(&capability, Some(&capability), Some(&capability), body)
    }

    /// Run one dirty NIF's Rustler codec boundary in a fresh worker-local arena.
    ///
    /// The scheduler has already detached every argv term into `OwnedTerm`.
    /// Rehydrating all of them here gives borrowed decoders and call-scoped
    /// term handles one stable lifetime without moving an arena handle across
    /// threads. The returned raw term or exception is detached immediately by
    /// the outer dirty-BIF worker adapter.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn with_dirty_nif_call<const N: usize>(
        vm: Option<dreamvm_bif_erlang::dirty_rustler_vm::RustlerDirtyVm<'_>>,
        args: [dreamvm_nif::OwnedTerm; N],
        body: impl for<'call> FnOnce(super::Env<'call>, &[super::Term<'call>]) -> NifReturned<'call>,
    ) -> Result<super::RawTerm, dreamvm_error::Exception> {
        let capability = super::DirtyTimeslice { vm };
        let process = vm.map(|_| &capability as &dyn super::ProcessCapability);
        let send = vm
            .filter(|vm| vm.supports_nif_send())
            .map(|_| &capability as &dyn super::SendCapability);
        super::with_nif_call_vm_capabilities(&capability, vm, process, send, move |env| {
            let args = args.map(|term| super::Term::from_raw(env, term.into_raw()));
            body(env, &args)
        })
    }

    /// Root one incoming raw DREAM term in `env`'s normal-call arena.
    ///
    /// Generated `#[nif]` glue owns this seam. The incoming term is cloned
    /// before it is moved into the arena. Production builds using DREAM's
    /// unsafe arena feature preserve shared backing for normal term graphs;
    /// the safe fallback may rebuild compound structures while retaining the
    /// same value semantics.
    #[doc(hidden)]
    #[inline]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn root_term<'call>(env: super::Env<'call>, raw: super::RawTerm) -> super::Term<'call> {
        let scope = env
            .scope
            .expect("rustler::Term arguments require a normal call environment");
        super::Term {
            root: scope.root(super::CallTerm::Legacy(raw)),
            env,
        }
    }

    /// The exact exception raised when a Rustler NIF body or return fold
    /// panics. DREAM's outer `rust_panic` boundary remains a last-resort guard
    /// for bugs outside this Rustler-owned boundary.
    #[doc(hidden)]
    #[inline]
    pub(crate) fn nif_panicked_exception() -> dreamvm_error::Exception {
        let atom = erly_symbols::Atom::from_utf8(b"nif_panicked")
            .expect("the static nif_panicked atom is valid");
        dreamvm_error::Exception::error(super::RawTerm::atom(atom))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_error::Exception;

    fn atom(s: &str) -> RawTerm {
        RawTerm::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn panic_message(payload: &(dyn std::any::Any + Send)) -> &str {
        payload
            .downcast_ref::<&'static str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .expect("the panic payload is a string")
    }

    struct TestTimeslice;

    impl TimesliceCapability for TestTimeslice {
        fn consume_timeslice(&self, _percent: i32) -> bool {
            false
        }
    }

    #[test]
    fn badarg_maps_to_error_badarg() {
        let exc: Exception = Error::BadArg.into();
        assert_eq!(exc.value, atom("badarg"));
    }

    #[test]
    fn direct_term_call_rebrands_and_moves_the_selected_root_out() {
        let raw = RawTerm::binary(vec![1, 2, 3, 4]);
        let before = match raw.view() {
            dreamvm_term::ReprView::Binary(bytes) => bytes.as_ptr(),
            _ => unreachable!(),
        };

        let returned = with_term_call(&TestTimeslice, move |env| {
            let term = __private::root_term(env, raw);
            assert!(term.get_env() == env);
            let copied = term;
            copied.in_env(env)
        });

        let after = match returned.view() {
            dreamvm_term::ReprView::Binary(bytes) => bytes.as_ptr(),
            _ => unreachable!(),
        };
        assert_eq!(after, before);
    }

    #[test]
    fn in_env_rejects_distinct_call_arenas_for_terms_and_references() {
        let returned = with_term_call(&TestTimeslice, |outer_env| {
            let reference = Reference(__private::root_term(
                outer_env,
                RawTerm::reference(dreamvm_term::Ref::external(
                    erly_symbols::Ref::new(
                        erly_symbols::Atom::known("nonode@nohost"),
                        0,
                        &[1, 2, 3],
                    )
                    .expect("test reference"),
                )),
            ));
            let term = __private::root_term(outer_env, RawTerm::int(42));
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = call_arena::with_call_scope_and::<_, CallTerm, _>(
                    &TestTimeslice,
                    |timeslice, scope, _completion| {
                        let inner_env = Env {
                            timeslice,
                            registration: None,
                            reference: None,
                            vm: None,
                            process: None,
                            send: None,
                            resource_binary_domain: None,
                            scope: Some(scope),
                            term_backend: CallTermBackend::Legacy,
                            process_caller: false,
                            call_id: PhantomData,
                        };
                        let _ = term.in_env(inner_env);
                    },
                );
            }));
            let payload = outcome.expect_err("a distinct NIF call arena must reject a term");
            assert_eq!(
                panic_message(payload.as_ref()),
                "rustler::Term::in_env requires the term's own call environment"
            );

            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = call_arena::with_call_scope_and::<_, CallTerm, _>(
                    &TestTimeslice,
                    |timeslice, scope, _completion| {
                        let inner_env = Env {
                            timeslice,
                            registration: None,
                            reference: None,
                            vm: None,
                            process: None,
                            send: None,
                            resource_binary_domain: None,
                            scope: Some(scope),
                            term_backend: CallTermBackend::Legacy,
                            process_caller: false,
                            call_id: PhantomData,
                        };
                        let _ = reference.in_env(inner_env);
                    },
                );
            }));
            let payload = outcome.expect_err("a distinct NIF call arena must reject a reference");
            assert_eq!(
                panic_message(payload.as_ref()),
                "rustler::Term::in_env requires the term's own call environment"
            );
            term
        });

        assert_eq!(returned.as_int(), Some(42));
    }

    #[test]
    fn raise_atom_raises_the_named_atom() {
        let exc: Exception = Error::RaiseAtom("boom").into();
        assert_eq!(exc.value, atom("boom"));
    }

    #[test]
    fn raise_term_raises_the_encoded_value() {
        let exc: Exception = Error::RaiseTerm(Box::new(42_i64)).into();
        assert_eq!(exc.value, atom("rustler_term_error_requires_normal_env"));
    }

    #[test]
    fn return_shaped_atom_raises_a_loud_labelled_error() {
        // Rustler *returns* the atom; DREAM cannot return from an Err arm, so it
        // raises a self-labelled error instead of diverging silently.
        let exc: Exception = Error::Atom("not_found").into();
        let expected = RawTerm::tuple(vec![atom("rustler_shim_return_error"), atom("not_found")]);
        assert_eq!(exc.value, expected);
    }

    #[test]
    fn term_payload_without_a_normal_env_is_loudly_unsupported() {
        let exc: Exception = Error::Term(Box::new(7_i64)).into();
        assert_eq!(exc.value, atom("rustler_term_error_requires_normal_env"));
    }

    #[test]
    fn error_debug_matches_rustler() {
        assert_eq!(format!("{:?}", Error::BadArg), "{error, badarg}");
        assert_eq!(format!("{:?}", Error::Atom("missing")), "{error, missing}");
        assert_eq!(format!("{:?}", Error::RaiseAtom("boom")), "throw(boom)");
        assert_eq!(
            format!("{:?}", Error::RaiseTerm(Box::new(1_i64))),
            "throw(<term>)"
        );
        assert_eq!(
            format!("{:?}", Error::Term(Box::new(1_i64))),
            "{error, {:error, <term>}}"
        );
    }

    #[test]
    fn semantic_normal_returns_cover_values_results_errors_binary_and_return() {
        use __private::NifReturnable as _;

        let value = with_nif_call(&TestTimeslice, |env| 42_i64.into_returned(env)).unwrap();
        assert_eq!(value, RawTerm::int(42));

        let value = with_nif_call(&TestTimeslice, |env| {
            Ok::<_, Error>(43_i64).into_returned(env)
        })
        .unwrap();
        assert_eq!(value, RawTerm::int(43));

        let binary = with_nif_call(&TestTimeslice, |env| {
            let mut binary = OwnedBinary::new(3).unwrap();
            binary.as_mut_slice().copy_from_slice(&[1, 2, 3]);
            binary.into_returned(env)
        })
        .unwrap();
        assert!(
            matches!(binary.view(), dreamvm_term::ReprView::Binary(bytes) if bytes == [1, 2, 3])
        );

        let returned = with_nif_call(&TestTimeslice, |env| {
            let term = 44_i64.encode(env);
            Return::Term(term).into_returned(env)
        })
        .unwrap();
        assert_eq!(returned, RawTerm::int(44));

        let process = AdmissionProcess::new(1);
        let returned = with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
            Return::Error(Error::Atom("returned_atom")).into_returned(env)
        })
        .unwrap();
        assert_eq!(returned, atom("returned_atom"));
        assert!(process.contains("returned_atom"));
    }

    #[test]
    fn ordinary_float_encoders_preserve_enif_make_double_badarg_semantics() {
        use __private::NifReturnable as _;

        for returned in [
            with_nif_call(&TestTimeslice, |env| f64::NAN.into_returned(env)),
            with_nif_call(&TestTimeslice, |env| f64::INFINITY.into_returned(env)),
            with_nif_call(&TestTimeslice, |env| f64::NEG_INFINITY.into_returned(env)),
            with_nif_call(&TestTimeslice, |env| f32::NAN.into_returned(env)),
            with_nif_call(&TestTimeslice, |env| f32::INFINITY.into_returned(env)),
            with_nif_call(&TestTimeslice, |env| f32::NEG_INFINITY.into_returned(env)),
        ] {
            assert_eq!(returned.unwrap_err().value, atom("badarg"));
        }

        assert_eq!(
            with_nif_call(&TestTimeslice, |env| 1.5_f64.into_returned(env)).unwrap(),
            RawTerm::float(1.5)
        );
        assert_eq!(
            with_nif_call(&TestTimeslice, |env| 2.5_f32.into_returned(env)).unwrap(),
            RawTerm::float(2.5)
        );

        let process = AdmissionProcess::new(4);
        let raised = with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
            let _discarded = f32::NAN.encode(env);
            Error::RaiseAtom("after_nonfinite").into_returned(env)
        })
        .unwrap_err();
        assert_eq!(raised.value, atom("after_nonfinite"));
    }

    #[test]
    fn semantic_normal_error_variants_match_rustler() {
        use __private::NifReturnable as _;

        let process = AdmissionProcess::new(16);

        let badarg = with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
            Error::BadArg.into_returned(env)
        })
        .unwrap_err();
        assert_eq!(badarg.value, atom("badarg"));

        let returned = with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
            Error::Atom("not_found").into_returned(env)
        })
        .unwrap();
        assert_eq!(returned, atom("not_found"));

        let raised = with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
            Error::RaiseAtom("boom").into_returned(env)
        })
        .unwrap_err();
        assert_eq!(raised.value, atom("boom"));

        let raised = with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
            Error::RaiseTerm(Box::new(45_i64)).into_returned(env)
        })
        .unwrap_err();
        assert_eq!(raised.value, RawTerm::int(45));

        let returned = with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
            Error::Term(Box::new(46_i64)).into_returned(env)
        })
        .unwrap();
        assert_eq!(
            returned,
            RawTerm::tuple(vec![atom("error"), RawTerm::int(46)])
        );
    }

    #[test]
    fn semantic_error_atoms_use_rustlers_latin1_and_length_boundary() {
        use __private::NifReturnable as _;

        let process = AdmissionProcess::new(2);
        let latin1 = with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
            Error::Atom("ÿ").into_returned(env)
        })
        .unwrap();
        assert!(
            matches!(latin1.view(), dreamvm_term::ReprView::Atom(value) if value.atom().as_str() == "ÿ")
        );

        let max: &'static str = Box::leak("x".repeat(255).into_boxed_str());
        assert!(
            with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
                Error::Atom(max).into_returned(env)
            })
            .is_ok()
        );

        for invalid in [
            "Ā",
            Box::leak("x".repeat(256).into_boxed_str()) as &'static str,
        ] {
            let error = with_nif_call_capabilities(&TestTimeslice, Some(&process), None, |env| {
                Error::Atom(invalid).into_returned(env)
            })
            .unwrap_err();
            assert_eq!(error.value, atom("nif_panicked"));
        }
    }

    #[test]
    fn semantic_normal_boundary_maps_decode_body_and_encode_panics() {
        use __private::NifReturnable as _;

        struct PanicEncoder;
        impl Encoder for PanicEncoder {
            fn encode<'a>(&self, _env: Env<'a>) -> Term<'a> {
                panic!("encode panic")
            }
        }

        for error in [
            with_nif_call(&TestTimeslice, |_env| panic!("decode panic")).unwrap_err(),
            with_nif_call(&TestTimeslice, |_env| panic!("body panic")).unwrap_err(),
            with_nif_call(&TestTimeslice, |env| PanicEncoder.into_returned(env)).unwrap_err(),
        ] {
            assert_eq!(error.value, atom("nif_panicked"));
        }
    }

    #[test]
    fn atom_round_trips_through_the_codec() {
        let a = Atom::from_name("ready").unwrap();
        let returned = with_term_call(&TestTimeslice, |env| {
            // A no-process call cannot fabricate VM atom admission. This
            // helper exercises only an already-rooted incoming atom; live
            // Atom encoding is covered through a process capability below.
            let term = __private::root_term(env, atom("ready"));
            assert_eq!(term.decode::<Atom>().unwrap(), a);
            term
        });
        assert_eq!(returned, atom("ready"));
    }

    #[test]
    fn atom_partial_eq_term() {
        let a = Atom::from_name("ready").unwrap();
        with_term_call(&TestTimeslice, |env| {
            let ready = __private::root_term(env, atom("ready"));
            assert!(a == ready);
            assert!(a != __private::root_term(env, atom("waiting")));
            assert!(a != __private::root_term(env, RawTerm::int(1)));
            ready
        });
    }

    #[test]
    fn atom_rejects_invalid_names() {
        assert!(Atom::from_name(&"x".repeat(256)).is_err());
    }

    #[test]
    fn hidden_atoms_helper_keeps_the_public_macro_validation_boundary() {
        assert_eq!(
            __private::atom_from_name("ÿ"),
            Atom::from_name("ÿ").unwrap()
        );
        for invalid in ["λ", &"x".repeat(256)] {
            assert!(std::panic::catch_unwind(|| __private::atom_from_name(invalid)).is_err());
        }
    }

    mod atoms_macro {
        crate::atoms! { ready, custom = "custom.name" }

        #[test]
        fn generates_named_env_free_accessors() {
            assert_eq!(ready().as_str(), "ready");
            assert_eq!(custom().as_str(), "custom.name");
            // Cached: repeated calls return equal atoms.
            assert_eq!(ready(), ready());
        }
    }

    mod atoms_macro_evaluation {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static FIRST: AtomicUsize = AtomicUsize::new(0);
        static SECOND: AtomicUsize = AtomicUsize::new(0);

        crate::atoms! {
            first = {
                FIRST.fetch_add(1, Ordering::SeqCst);
                "first"
            },
            second = {
                SECOND.fetch_add(1, Ordering::SeqCst);
                "second"
            },
        }

        #[test]
        fn evaluates_all_expressions_once_before_caching_accessors() {
            assert_eq!(FIRST.load(Ordering::SeqCst), 0);
            assert_eq!(SECOND.load(Ordering::SeqCst), 0);

            assert_eq!(second().as_str(), "second");
            assert_eq!(FIRST.load(Ordering::SeqCst), 1);
            assert_eq!(SECOND.load(Ordering::SeqCst), 1);

            assert_eq!(first().as_str(), "first");
            assert_eq!(second().as_str(), "second");
            assert_eq!(FIRST.load(Ordering::SeqCst), 1);
            assert_eq!(SECOND.load(Ordering::SeqCst), 1);
        }
    }

    mod admitted_atoms {
        crate::atoms! { per_vm_custom = "per_vm.custom" }
    }

    struct AdmissionProcess {
        admitted: std::sync::Mutex<std::collections::HashSet<String>>,
        capacity: usize,
        domain: dreamvm_bif_traits::LocalPidDomain,
    }

    impl AdmissionProcess {
        fn new(capacity: usize) -> Self {
            Self {
                admitted: std::sync::Mutex::new(std::collections::HashSet::new()),
                capacity,
                domain: dreamvm_bif_traits::LocalPidDomain::new(),
            }
        }

        fn contains(&self, name: &str) -> bool {
            self.admitted.lock().unwrap().contains(name)
        }
    }

    impl ReferenceCapability for AdmissionProcess {
        fn make_ref(&self) -> dreamvm_term::Ref {
            panic!("atom-admission test does not mint references")
        }
    }

    impl ProcessCapability for AdmissionProcess {
        fn pid(&self) -> dreamvm_term::Pid {
            panic!("atom-admission test has no caller pid")
        }

        fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain {
            self.domain.clone()
        }

        fn whereis(&self, _name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
            panic!("atom-admission test has no registry")
        }

        fn intern_atom(&self, name: &str) -> Result<RawTerm, ()> {
            let atom = erly_symbols::Atom::from_utf8(name.as_bytes()).map_err(|_| ())?;
            let mut admitted = self.admitted.lock().unwrap();
            if !admitted.contains(name) && admitted.len() == self.capacity {
                return Err(());
            }
            admitted.insert(name.to_owned());
            Ok(RawTerm::atom(atom))
        }

        fn intern_atom_latin1(&self, bytes: &[u8]) -> Result<erly_symbols::Atom, ()> {
            let atom = erly_symbols::Atom::from_latin1(bytes).map_err(|_| ())?;
            self.intern_atom(atom.as_str())?;
            Ok(atom)
        }

        fn existing_atom_latin1(&self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
            let atom = erly_symbols::Atom::from_latin1(bytes).ok()?;
            self.contains(atom.as_str()).then_some(atom)
        }

        fn canonical_local_pid(&self, _pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
            panic!("atom-admission test has no process table")
        }

        fn is_process_alive(&self, _pid: &dreamvm_term::Pid) -> bool {
            panic!("atom-admission test has no process table")
        }
    }

    impl SendCapability for AdmissionProcess {
        fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain {
            self.domain.clone()
        }

        fn nif_send(&self, _target: &dreamvm_term::Pid, _msg: RawTerm) -> bool {
            panic!("atom-admission test does not send")
        }
    }

    fn with_selected_term_call(
        process: &dyn ProcessCapability,
        body: impl for<'call> FnOnce(Env<'call>) -> Term<'call>,
    ) -> Arc<SelectedCallTerm> {
        let outcome = call_arena::with_call_scope_and::<_, CallTerm, _>(
            &(&TestTimeslice as &dyn TimesliceCapability, process),
            |capabilities, scope, completion| {
                let env = Env {
                    timeslice: capabilities.0,
                    registration: None,
                    reference: None,
                    vm: None,
                    process: Some(capabilities.1),
                    send: None,
                    resource_binary_domain: None,
                    scope: Some(scope),
                    term_backend: CallTermBackend::Selected,
                    process_caller: true,
                    call_id: PhantomData,
                };
                let returned = body(env);
                completion
                    .promote(returned.root)
                    .expect("selected Rustler test selected more than one return root");
            },
        );
        match outcome
            .promoted
            .expect("selected Rustler test must promote one root")
        {
            CallTerm::Selected(selected) => selected,
            CallTerm::Legacy(_) => panic!("selected Rustler test returned an owning RawTerm"),
        }
    }

    #[test]
    fn selected_call_arena_decodes_integer_and_builds_error_tuple_without_raw_terms() {
        let process = AdmissionProcess::new(2);
        let returned = with_selected_term_call(&process, |env| {
            let load_info = Term::from_selected(
                env,
                Arc::new(SelectedCallTerm::Integer(dreamvm_nif::BigInt::from(42))),
            );
            let value = load_info.decode::<i64>().expect("selected i64 load info");
            let ready = Atom::from_name("ready").expect("static test atom");
            env.error_tuple((ready, value))
        });

        let error = erly_symbols::Atom::from_utf8(b"error").expect("static error atom");
        let ready = erly_symbols::Atom::from_utf8(b"ready").expect("static ready atom");
        assert_eq!(
            returned.as_ref(),
            &SelectedCallTerm::Tuple(vec![
                Arc::new(SelectedCallTerm::Atom(error)),
                Arc::new(SelectedCallTerm::Tuple(vec![
                    Arc::new(SelectedCallTerm::Atom(ready)),
                    Arc::new(SelectedCallTerm::Integer(dreamvm_nif::BigInt::from(42))),
                ])),
            ])
        );
        assert!(process.contains("error"));
        assert!(process.contains("ready"));
    }

    #[test]
    fn selected_vector_codec_and_list_cells_use_one_flat_document() {
        let process = AdmissionProcess::new(0);
        let returned = with_selected_term_call(&process, |env| {
            let values = vec![7_i64, 8, 9];
            let term = values.encode(env);
            assert_eq!(term.list_length().expect("proper selected list"), 3);
            assert_eq!(term.decode::<Vec<i64>>().expect("selected vector"), values);
            let (head, tail) = term.list_get_cell().expect("first selected cell");
            assert_eq!(head.decode::<i64>().expect("first head"), 7);
            assert_eq!(tail.list_length().expect("remaining selected list"), 2);
            term
        });
        assert_eq!(returned.kind_name(), "cons");
        let (head, tail) = returned.cons_head_tail().expect("first list cell");
        assert_eq!(head.integer_value(), Some(7.into()));
        assert_eq!(tail.kind_name(), "cons");
    }

    #[test]
    fn selected_nif_call_arena_promotes_one_document_and_isolates_panics() {
        let mut external_term = TestExternalTermDecoder::default();
        let mut process = TestInitProcess::new(&mut external_term);
        let mut timeslice = TestInitTimeslice::default();
        let args = [Arc::new(SelectedCallTerm::Integer(42.into()))];
        let calls = std::cell::Cell::new(0_usize);

        let outcome =
            __private::with_selected_nif_call(&mut process, &mut timeslice, &args, |env, argv| {
                calls.set(calls.get() + 1);
                assert!(schedule::consume_timeslice(env, 7));
                let value = argv[0].decode::<i64>().expect("selected lexical argument");
                __private::NifReturned::Term((value, 8_i64).encode(env))
            });
        let __private::SelectedNifCallOutcome::Return(document) = outcome else {
            panic!("selected NIF must return one document");
        };
        assert_eq!(calls.get(), 1);
        assert_eq!(timeslice.consumed, vec![7]);
        assert_eq!(document.tuple_arity(), Some(2));
        assert_eq!(
            document
                .tuple_field(0)
                .and_then(|field| field.integer_value()),
            Some(42.into())
        );

        let badarg =
            __private::with_selected_nif_call(&mut process, &mut timeslice, &[], |_env, _| {
                __private::NifReturned::BadArg
            });
        assert!(matches!(badarg, __private::SelectedNifCallOutcome::BadArg));

        let panicked =
            __private::with_selected_nif_call(&mut process, &mut timeslice, &[], |_env, _| {
                panic!("selected NIF body panic")
            });
        assert!(matches!(
            panicked,
            __private::SelectedNifCallOutcome::Panicked
        ));
    }

    #[test]
    fn selected_atom_encoding_preserves_canonical_unicode_identity() {
        let process = AdmissionProcess::new(2);
        let latin1 = Atom::from_name("\u{ff}").expect("valid Latin-1 atom");
        let unicode = Atom::from_name("\u{3bb}").expect("valid Unicode atom");
        let expected_latin1 = latin1.clone();
        let expected_unicode = unicode.clone();

        let returned = with_selected_term_call(&process, |env| {
            let latin1_term = latin1.encode(env);
            let unicode_term = unicode.encode(env);
            assert_eq!(expected_latin1, latin1_term);
            assert_eq!(expected_unicode, unicode_term);
            (latin1_term, unicode_term).encode(env)
        });

        assert_eq!(returned.tuple_arity(), Some(2));
        assert_eq!(
            returned
                .tuple_field(0)
                .and_then(|term| term.atom().cloned()),
            Some(expected_latin1.0.clone())
        );
        assert_eq!(
            returned
                .tuple_field(1)
                .and_then(|term| term.atom().cloned()),
            Some(expected_unicode.0.clone())
        );
        assert!(process.contains("\u{ff}"));
        assert!(process.contains("\u{3bb}"));
    }

    #[cfg(feature = "big_integer")]
    #[test]
    fn selected_bigint_codec_round_trips_without_a_legacy_term() {
        let process = AdmissionProcess::new(0);
        let value: BigInt = BigInt::from(12_345_678_901_234_567_890_u128) << 64;
        let expected = value.clone();

        let returned = with_selected_term_call(&process, |env| {
            let term = value.encode(env);
            assert_eq!(term.decode::<BigInt>().expect("selected BigInt"), expected);
            term
        });

        assert_eq!(returned.integer_value(), Some(expected));
    }

    #[test]
    fn env_free_atom_accessors_admit_on_each_vm_and_obey_each_quota() {
        let first_vm = AdmissionProcess::new(1);
        let second_vm = AdmissionProcess::new(1);
        let custom = admitted_atoms::per_vm_custom();

        assert!(!first_vm.contains(custom.as_str()));
        assert!(!second_vm.contains(custom.as_str()));

        let first_term = with_term_call_capabilities(&TestTimeslice, Some(&first_vm), |env| {
            custom.clone().to_term(env)
        });
        assert_eq!(first_term, atom("per_vm.custom"));
        assert!(first_vm.contains("per_vm.custom"));
        assert!(!second_vm.contains("per_vm.custom"));

        let second_term = with_term_call_capabilities(&TestTimeslice, Some(&second_vm), |env| {
            custom.clone().to_term(env)
        });
        assert_eq!(second_term, atom("per_vm.custom"));
        assert!(second_vm.contains("per_vm.custom"));

        // Re-encoding an admitted atom succeeds at capacity; a new canonical
        // atom cannot bypass the same VM's atom limit through this shim.
        let repeated = with_term_call_capabilities(&TestTimeslice, Some(&first_vm), |env| {
            custom.clone().to_term(env)
        });
        assert_eq!(repeated, atom("per_vm.custom"));

        use __private::NifReturnable as _;
        let exhausted = with_nif_call_capabilities(&TestTimeslice, Some(&first_vm), None, |env| {
            Error::Atom("another.custom").into_returned(env)
        })
        .unwrap_err();
        assert_eq!(exhausted.value, atom("nif_panicked"));
        assert!(!first_vm.contains("another.custom"));

        // A decoded Unicode atom is a valid BEAM atom even though Rustler's
        // text constructor intentionally accepts only Latin-1. Re-encoding
        // the handle must preserve and admit that existing Unicode name.
        let unicode_vm = AdmissionProcess::new(1);
        let unicode = with_term_call_capabilities(&TestTimeslice, Some(&unicode_vm), |env| {
            let incoming = __private::root_term(env, atom("λ"));
            incoming.decode::<Atom>().unwrap().to_term(env)
        });
        assert_eq!(unicode, atom("λ"));
        assert!(unicode_vm.contains("λ"));
    }

    #[cfg(feature = "serde")]
    mod serde_tests {
        use super::*;
        use ::serde::de::{MapAccess, Visitor};
        use ::serde::ser::SerializeStruct;
        use ::serde::{Deserialize, Serialize};
        use std::collections::BTreeMap;
        use std::fmt;

        #[derive(Debug, PartialEq)]
        struct Profile<'a> {
            name: &'a str,
            scores: Vec<u64>,
        }

        impl Serialize for Profile<'_> {
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: ::serde::Serializer,
            {
                let mut state = serializer.serialize_struct("Elixir.Profile", 2)?;
                state.serialize_field("name", self.name)?;
                state.serialize_field("scores", &self.scores)?;
                state.end()
            }
        }

        impl<'de> Deserialize<'de> for Profile<'de> {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: ::serde::Deserializer<'de>,
            {
                struct ProfileVisitor;

                impl<'de> Visitor<'de> for ProfileVisitor {
                    type Value = Profile<'de>;

                    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                        formatter.write_str("an Elixir.Profile struct")
                    }

                    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
                    where
                        A: MapAccess<'de>,
                    {
                        let mut name = None;
                        let mut scores = None;
                        while let Some(key) = map.next_key::<String>()? {
                            match key.as_str() {
                                "name" => name = Some(map.next_value()?),
                                "scores" => scores = Some(map.next_value()?),
                                _ => {
                                    let _: ::serde::de::IgnoredAny = map.next_value()?;
                                }
                            }
                        }
                        Ok(Profile {
                            name: name.ok_or_else(|| ::serde::de::Error::missing_field("name"))?,
                            scores: scores
                                .ok_or_else(|| ::serde::de::Error::missing_field("scores"))?,
                        })
                    }
                }

                deserializer.deserialize_struct(
                    "Elixir.Profile",
                    &["name", "scores"],
                    ProfileVisitor,
                )
            }
        }

        struct BorrowedBytes<'a>(&'a [u8]);

        impl<'de> Deserialize<'de> for BorrowedBytes<'de> {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: ::serde::Deserializer<'de>,
            {
                struct BytesVisitor;

                impl<'de> Visitor<'de> for BytesVisitor {
                    type Value = BorrowedBytes<'de>;

                    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                        formatter.write_str("a borrowed BEAM binary")
                    }

                    fn visit_borrowed_bytes<E>(self, value: &'de [u8]) -> Result<Self::Value, E>
                    where
                        E: ::serde::de::Error,
                    {
                        Ok(BorrowedBytes(value))
                    }
                }

                deserializer.deserialize_bytes(BytesVisitor)
            }
        }

        #[test]
        fn high_level_serde_table_round_trips_normal_call_shapes_and_borrows() {
            let process = AdmissionProcess::new(16);
            with_term_call_capabilities(&TestTimeslice, Some(&process), |env| {
                for name in ["Elixir.Profile", "name", "scores", "ok"] {
                    Atom::from_bytes(env, name.as_bytes()).unwrap();
                }

                let profile = Profile {
                    name: "Ada",
                    scores: vec![3, 5, 8],
                };
                let profile_term = crate::serde::to_term(env, &profile).unwrap();
                assert_eq!(
                    crate::serde::from_term::<Profile<'_>>(profile_term).unwrap(),
                    profile
                );

                let result_term = crate::serde::to_term(env, Ok::<_, String>(21_u64)).unwrap();
                assert_eq!(
                    crate::serde::from_term::<Result<u64, String>>(result_term).unwrap(),
                    Ok(21)
                );

                let map = BTreeMap::from([("left".to_owned(), 1_u64), ("right".to_owned(), 2)]);
                let map_term = crate::serde::to_term(env, &map).unwrap();
                assert_eq!(
                    crate::serde::from_term::<BTreeMap<String, u64>>(map_term).unwrap(),
                    map
                );

                let none_term = crate::serde::to_term(env, None::<u64>).unwrap();
                assert_eq!(
                    crate::serde::from_term::<Option<u64>>(none_term).unwrap(),
                    None
                );

                let text_term = crate::serde::to_term(env, "borrowed").unwrap();
                let borrowed: &str = crate::serde::from_term(text_term).unwrap();
                assert_eq!(borrowed, "borrowed");
                let bytes: BorrowedBytes<'_> = crate::serde::from_term(text_term).unwrap();
                assert_eq!(bytes.0, b"borrowed");

                profile_term
            });
        }

        #[test]
        fn serde_errors_and_wrapper_panics_match_rustler() {
            let process = AdmissionProcess::new(8);
            with_term_call_capabilities(&TestTimeslice, Some(&process), |env| {
                assert!(matches!(
                    crate::serde::to_term(env, f64::NAN),
                    Err(crate::serde::Error::NonFiniteFloat)
                ));
                assert!(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        crate::SerdeTerm(f64::INFINITY).encode(env)
                    }))
                    .is_err()
                );

                let invalid = __private::root_term(env, RawTerm::binary(b"not-a-number".to_vec()));
                assert!(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        <crate::SerdeTerm<u64>>::decode(invalid)
                    }))
                    .is_err()
                );

                0_u64.encode(env)
            });
        }

        #[test]
        fn serde_nonfinite_float_taxonomy_matches_nif_return_conversion() {
            use crate::__private::NifReturnable as _;

            for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                let error = with_nif_call(&TestTimeslice, |env| {
                    crate::SerdeTerm(value).into_returned(env)
                })
                .unwrap_err();
                assert_eq!(error.value, atom("badarg"));
            }

            for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                let error = with_nif_call(&TestTimeslice, |env| {
                    crate::SerdeTerm(value).into_returned(env)
                })
                .unwrap_err();
                assert_eq!(error.value, atom("nif_panicked"));
            }

            let error = with_nif_call(&TestTimeslice, |env| {
                let _discarded = f32::NAN.encode(env);
                crate::SerdeTerm(f64::NAN).into_returned(env)
            })
            .unwrap_err();
            assert_eq!(error.value, atom("nif_panicked"));
        }
    }

    mod invalid_atoms_macro_evaluation {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static BEFORE: AtomicUsize = AtomicUsize::new(0);
        static INVALID: AtomicUsize = AtomicUsize::new(0);
        static AFTER: AtomicUsize = AtomicUsize::new(0);

        crate::atoms! {
            before = {
                BEFORE.fetch_add(1, Ordering::SeqCst);
                "before"
            },
            #[allow(dead_code)]
            invalid = {
                INVALID.fetch_add(1, Ordering::SeqCst);
                "λ"
            },
            #[allow(dead_code)]
            after = {
                AFTER.fetch_add(1, Ordering::SeqCst);
                "after"
            },
        }

        #[test]
        fn rejects_non_latin1_at_first_access_and_retries_the_whole_initializer() {
            for expected_attempts in 1..=2 {
                assert!(std::panic::catch_unwind(before).is_err());
                assert_eq!(BEFORE.load(Ordering::SeqCst), expected_attempts);
                assert_eq!(INVALID.load(Ordering::SeqCst), expected_attempts);
                assert_eq!(AFTER.load(Ordering::SeqCst), 0);
            }
        }
    }

    #[test]
    fn built_in_atoms_truthiness_and_one_way_equality_match_rustler() {
        let builtins = [
            (types::atom::nif_panicked(), "nif_panicked"),
            (types::atom::nil(), "nil"),
            (types::atom::undefined(), "undefined"),
            (types::atom::ok(), "ok"),
            (types::atom::error(), "error"),
            (types::atom::badarg(), "badarg"),
            (types::atom::false_(), "false"),
            (types::atom::true_(), "true"),
            (types::atom::__struct__(), "__struct__"),
            (types::atom::first(), "first"),
            (types::atom::last(), "last"),
            (types::atom::step(), "step"),
        ];
        for (value, expected) in builtins {
            assert_eq!(value.as_str(), expected);
        }

        let process = AdmissionProcess::new(16);
        let _ = with_term_call_capabilities(&TestTimeslice, Some(&process), |env| {
            let nil = types::atom::nil().encode(env);
            let empty_list = __private::root_term(env, RawTerm::nil());
            let false_term = types::atom::false_().encode(env);
            let zero = 0_i64.encode(env);
            let ready = Atom::from_name("ready").unwrap();
            let ready_term = ready.clone().encode(env);

            assert!(!types::atom::is_truthy(nil));
            assert!(!types::atom::is_truthy(false_term));
            assert!(types::atom::is_truthy(empty_list));
            assert!(types::atom::is_truthy(zero));
            assert!(ready == ready_term);
            zero
        });
    }

    #[test]
    fn term_binary_and_hash_services_keep_their_distinct_contracts() {
        struct CapturesU32(Option<u32>);

        impl Hasher for CapturesU32 {
            fn finish(&self) -> u64 {
                u64::from(self.0.unwrap_or_default())
            }

            fn write(&mut self, _bytes: &[u8]) {
                panic!("Term::hash must write its internal u32 hash")
            }

            fn write_u32(&mut self, value: u32) {
                self.0 = Some(value);
            }
        }

        let _ = with_term_call(&TestTimeslice, |env| {
            let term = 42_i64.encode(env);
            assert_eq!(term.to_binary().as_slice(), &[131, 97, 42]);
            assert_eq!(term.hash_internal(7), term.hash_internal(7));
            assert_eq!(term.hash_phash2(), dreamvm_bif_erlang::phash2(term.raw()));
            assert!(term.hash_phash2() < (1_u32 << 27));

            let mut captured = CapturesU32(None);
            term.hash(&mut captured);
            assert_eq!(captured.0, Some(term.hash_internal(0)));
            term
        });
    }

    #[test]
    fn make_subbinary_slices_or_badargs() {
        let _ = with_term_call(&TestTimeslice, |env| {
            let term = __private::root_term(env, RawTerm::binary(b"hello".to_vec()));
            let binary = Binary::from_term(term).unwrap();
            assert_eq!(binary.make_subbinary(1, 3).ok().unwrap().as_slice(), b"ell");
            assert_eq!(
                binary.make_subbinary(0, 5).ok().unwrap().as_slice(),
                b"hello"
            );
            assert!(matches!(binary.make_subbinary(3, 5), Err(Error::BadArg)));
            assert!(matches!(
                binary.make_subbinary(usize::MAX, 1),
                Err(Error::BadArg)
            ));

            let partial = __private::root_term(
                env,
                RawTerm::bitstring(std::sync::Arc::from([0b1010_1010].as_slice()), 0, 7),
            );
            assert!(matches!(Binary::from_term(partial), Err(Error::BadArg)));
            term
        });
    }

    #[test]
    fn make_subbinary_roots_large_backing_across_calls_and_copies_small_views() {
        let large = with_term_call(&TestTimeslice, |env| {
            let parent = __private::root_term(env, RawTerm::binary((0..=255).collect()));
            let binary = Binary::from_term(parent).unwrap();
            binary.make_subbinary(80, 100).unwrap().into()
        });
        assert_eq!(large.as_binary().unwrap()[..3], [80, 81, 82]);
        assert_eq!(large.binary_referenced_byte_size(), Some(256));

        let rerooted = with_term_call(&TestTimeslice, |env| {
            let term = __private::root_term(env, large);
            let binary = Binary::from_term(term).unwrap();
            assert_eq!(binary.as_slice()[..3], [80, 81, 82]);
            term
        });
        assert_eq!(rerooted.binary_referenced_byte_size(), Some(256));

        let small = with_term_call(&TestTimeslice, |env| {
            let parent = __private::root_term(env, RawTerm::binary(vec![7; 256]));
            let binary = Binary::from_term(parent).unwrap();
            binary.make_subbinary(80, 64).unwrap().into()
        });
        assert_eq!(small.as_binary(), Some(&[7; 64][..]));
        assert_eq!(small.binary_referenced_byte_size(), Some(64));
    }

    #[test]
    fn owned_binary_allocates_mutates_and_reallocs() {
        let mut bin = OwnedBinary::new(3).unwrap();
        bin.as_mut_slice().copy_from_slice(&[1, 2, 3]);
        assert_eq!(bin.as_slice(), &[1, 2, 3]);
        assert!(bin.realloc(5));
        assert_eq!(bin.as_slice(), &[1, 2, 3, 0, 0]);
        // Encodes as a BEAM binary, not a list.
        assert_eq!(
            dreamvm_nif::encode_to_term(&bin),
            dreamvm_nif::encode_to_term(&dreamvm_nif::Bytes::from(vec![1, 2, 3, 0, 0])),
        );
    }

    #[test]
    fn new_binary_mutates_then_freezes_into_binary_or_term() {
        let binary = with_term_call(&TestTimeslice, |env| {
            let mut output = NewBinary::new(env, 4);
            output.as_mut_slice().copy_from_slice(&[1, 2, 3, 4]);
            output[2] = 9;
            assert_eq!(output.as_slice(), &[1, 2, 9, 4]);

            let binary = Binary::from(output);
            assert_eq!(binary.as_slice(), &[1, 2, 9, 4]);
            binary.to_term(env)
        });
        assert!(
            matches!(binary.view(), dreamvm_term::ReprView::Binary(bytes) if bytes == [1, 2, 9, 4])
        );

        let term = with_term_call(&TestTimeslice, |env| {
            let mut output = NewBinary::new(env, 4);
            output.copy_from_slice(b"term");
            Term::from(output)
        });
        assert!(matches!(term.view(), dreamvm_term::ReprView::Binary(bytes) if bytes == b"term"));

        let empty = with_term_call(&TestTimeslice, |env| {
            let output = NewBinary::new(env, 0);
            assert!(output.is_empty());
            Term::from(output)
        });
        assert!(matches!(
            empty.view(),
            dreamvm_term::ReprView::Binary(bytes) if bytes.is_empty()
        ));

        let dirty = __private::with_dirty_nif_call(None, [], |env, _args| {
            let output = NewBinary::new(env, 0);
            __private::NifReturned::Term(Term::from(output))
        })
        .expect("dirty NewBinary uses the worker-local arena");
        assert!(matches!(
            dirty.view(),
            dreamvm_term::ReprView::Binary(bytes) if bytes.is_empty()
        ));
    }

    #[cfg(feature = "big_integer")]
    #[test]
    fn bigint_round_trips_through_the_codec() {
        let value = BigInt::from(12_345_678_901_234_567_890_u128) * BigInt::from(1_000_000_u64);
        let term = dreamvm_nif::encode_to_term(&value);
        let decoded =
            <BigInt as dreamvm_nif::Decode>::decode(dreamvm_nif::TermRef::new(&term)).unwrap();
        assert_eq!(decoded, value);
    }

    #[test]
    fn local_pid_order_matches_enif_serial_then_number_order() {
        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        let domain = dreamvm_bif_traits::LocalPidDomain::from_vm_domain(identity_domain.clone());
        let lower_serial_higher_number = LocalPid::bound(
            identity_domain.mint_pid(10, 0).expect("local test pid"),
            domain.clone(),
        );
        let higher_serial_lower_number = LocalPid::bound(
            identity_domain.mint_pid(1, 1).expect("local test pid"),
            domain,
        );

        assert!(lower_serial_higher_number < higher_serial_lower_number);
    }

    struct InitResource;

    impl Resource for InitResource {}

    fn init_resource_domain() -> std::sync::Arc<dreamvm_resources::NativeResourceDomain> {
        std::sync::Arc::new(dreamvm_resources::NativeResourceDomain::new())
    }

    struct InitAllocationProbe {
        drops: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Resource for InitAllocationProbe {}

    struct InitBinaryProbe {
        bytes: Vec<u8>,
    }

    impl Resource for InitBinaryProbe {}

    impl Drop for InitAllocationProbe {
        fn drop(&mut self) {
            self.drops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[derive(Default)]
    struct TestInitTimeslice {
        consumed: Vec<i32>,
    }

    impl dreamvm_resources::NativeLoadTimeslice for TestInitTimeslice {
        fn consume_timeslice(&mut self, percent: i32) -> bool {
            self.consumed.push(percent);
            true
        }
    }

    struct TestReferenceMint {
        next: u32,
        identity_domain: dreamvm_term::VmIdentityDomain,
    }

    impl dreamvm_bif_traits::NifReferenceMint for TestReferenceMint {
        fn make_ref(&mut self) -> dreamvm_term::Ref {
            let id = self.next;
            self.next += 1;
            self.identity_domain
                .mint_ref([id, 0, 0])
                .expect("test initialization reference")
        }
    }

    struct TestInitProcess<'decoder> {
        references: TestReferenceMint,
        external_term: &'decoder mut dyn dreamvm_bif_traits::NifExternalTermDecoder,
        identity_domain: dreamvm_term::VmIdentityDomain,
        caller: dreamvm_term::Pid,
        domain: dreamvm_bif_traits::LocalPidDomain,
        admitted: std::collections::HashSet<String>,
        live: std::collections::HashSet<dreamvm_term::Pid>,
        names: std::collections::HashMap<erly_symbols::Atom, dreamvm_term::Pid>,
        sent: Vec<(dreamvm_term::Pid, RawTerm)>,
    }

    impl<'decoder> TestInitProcess<'decoder> {
        fn new(
            external_term: &'decoder mut dyn dreamvm_bif_traits::NifExternalTermDecoder,
        ) -> Self {
            let identity_domain = dreamvm_term::VmIdentityDomain::new();
            let caller = identity_domain.mint_pid(1, 0).expect("test caller pid");
            Self {
                references: TestReferenceMint {
                    next: 1,
                    identity_domain: identity_domain.clone(),
                },
                external_term,
                caller: caller.clone(),
                domain: dreamvm_bif_traits::LocalPidDomain::from_vm_domain(identity_domain.clone()),
                identity_domain,
                admitted: std::collections::HashSet::new(),
                live: std::collections::HashSet::from([caller]),
                names: std::collections::HashMap::new(),
                sent: Vec::new(),
            }
        }

        fn add_named_process(&mut self, name: &str, id: u32) -> dreamvm_term::Pid {
            let atom = erly_symbols::Atom::from_utf8(name.as_bytes()).expect("test atom");
            self.admitted.insert(name.to_owned());
            let pid = self
                .identity_domain
                .mint_pid(id, 0)
                .expect("named test process pid");
            self.live.insert(pid.clone());
            self.names.insert(atom, pid.clone());
            pid
        }
    }

    impl dreamvm_bif_traits::NifReferenceMint for TestInitProcess<'_> {
        fn make_ref(&mut self) -> dreamvm_term::Ref {
            self.references.make_ref()
        }
    }

    impl dreamvm_bif_traits::NifExternalTermDecoder for TestInitProcess<'_> {
        fn decode_nif_external_term(
            &mut self,
            data: &[u8],
            safe: bool,
        ) -> Option<(RawTerm, usize)> {
            self.external_term.decode_nif_external_term(data, safe)
        }
    }

    impl dreamvm_bif_traits::NifLoadProcessEnv for TestInitProcess<'_> {
        fn self_pid(&self) -> dreamvm_term::Pid {
            self.caller.clone()
        }

        fn local_pid_domain(&mut self) -> dreamvm_bif_traits::LocalPidDomain {
            self.domain.clone()
        }

        fn intern_atom(&mut self, name: &str) -> Result<RawTerm, dreamvm_error::Exception> {
            let atom = erly_symbols::Atom::from_utf8(name.as_bytes())
                .map_err(|_| dreamvm_error::Exception::system_limit_no_interner())?;
            self.admitted.insert(name.to_owned());
            Ok(RawTerm::atom(atom))
        }

        fn intern_atom_latin1(
            &mut self,
            bytes: &[u8],
        ) -> Result<erly_symbols::Atom, dreamvm_error::Exception> {
            let atom = erly_symbols::Atom::from_latin1(bytes)
                .map_err(|_| dreamvm_error::Exception::system_limit_no_interner())?;
            self.admitted.insert(atom.as_str().to_owned());
            Ok(atom)
        }

        fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
            let atom = erly_symbols::Atom::from_latin1(bytes).ok()?;
            self.admitted.contains(atom.as_str()).then_some(atom)
        }

        fn canonical_local_pid(&mut self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
            self.domain.contains(pid).then(|| pid.clone())
        }

        fn is_process_alive(&mut self, pid: &dreamvm_term::Pid) -> bool {
            self.live.contains(pid)
        }

        fn whereis(&mut self, name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
            self.names.get(name).cloned()
        }

        fn nif_send(&mut self, target: &dreamvm_term::Pid, msg: RawTerm) -> bool {
            if !self.live.contains(&self.caller) || !self.live.contains(target) {
                return false;
            }
            self.sent.push((target.clone(), msg));
            true
        }
    }

    #[derive(Default)]
    struct TestExternalTermDecoder {
        safe_flags: Vec<bool>,
    }

    impl dreamvm_bif_traits::NifExternalTermDecoder for TestExternalTermDecoder {
        fn decode_nif_external_term(
            &mut self,
            data: &[u8],
            safe: bool,
        ) -> Option<(RawTerm, usize)> {
            self.safe_flags.push(safe);
            (data == [131, 97, 42, 0]).then(|| (RawTerm::int(42), 3))
        }
    }

    struct RealExternalTermDecoder {
        atoms: dreamvm_atom_table::AtomTable,
        identity_domain: dreamvm_term::VmIdentityDomain,
    }

    impl Default for RealExternalTermDecoder {
        fn default() -> Self {
            Self {
                atoms: dreamvm_atom_table::AtomTable::default(),
                identity_domain: dreamvm_term::VmIdentityDomain::new(),
            }
        }
    }

    impl dreamvm_bif_traits::NifExternalTermDecoder for RealExternalTermDecoder {
        fn decode_nif_external_term(
            &mut self,
            data: &[u8],
            safe: bool,
        ) -> Option<(RawTerm, usize)> {
            dreamvm_bif_erlang::decode_nif_external_term(
                data,
                safe,
                &self.atoms,
                None,
                &self.identity_domain,
            )
        }
    }

    #[derive(Default)]
    struct PersistentTestExternalTermDecoder {
        admitted_inputs: Vec<Vec<u8>>,
    }

    impl dreamvm_bif_traits::NifExternalTermDecoder for PersistentTestExternalTermDecoder {
        fn decode_nif_external_term(
            &mut self,
            data: &[u8],
            safe: bool,
        ) -> Option<(RawTerm, usize)> {
            if safe && !self.admitted_inputs.iter().any(|known| known == data) {
                return None;
            }
            if !safe && !self.admitted_inputs.iter().any(|known| known == data) {
                self.admitted_inputs.push(data.to_vec());
            }
            Some((RawTerm::int(42), data.len()))
        }
    }

    fn small_utf8_atom_etf(name: &str) -> Vec<u8> {
        assert!(name.len() <= u8::MAX as usize);
        let mut bytes = vec![131, 119, name.len() as u8];
        bytes.extend_from_slice(name.as_bytes());
        bytes
    }

    fn deep_unary_tuple_etf(depth: usize, leaf: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(1 + depth * 2 + leaf.len());
        bytes.push(131);
        for _ in 0..depth {
            bytes.extend_from_slice(&[104, 1]);
        }
        bytes.extend_from_slice(leaf);
        bytes
    }

    struct TestDecodeTimeslice<'decoder> {
        decoder: RefCell<&'decoder mut dyn dreamvm_bif_traits::NifExternalTermDecoder>,
    }

    impl TimesliceCapability for TestDecodeTimeslice<'_> {
        fn consume_timeslice(&self, _percent: i32) -> bool {
            false
        }

        fn decode_external_term(&self, data: &[u8], safe: bool) -> Option<(RawTerm, usize)> {
            self.decoder
                .borrow_mut()
                .decode_nif_external_term(data, safe)
        }
    }

    #[allow(unsafe_code)]
    #[test]
    fn init_callback_receives_load_info_registration_timeslice_and_process_env() {
        let mut transaction = dreamvm_resources::NativeResourceTransaction::new("mod", "owner");
        let mut timeslice = TestInitTimeslice::default();
        let mut external_term = TestExternalTermDecoder::default();
        let mut process = TestInitProcess::new(&mut external_term);
        let loaded = __private::run_init_callback(
            &mut transaction,
            &init_resource_domain(),
            &mut timeslice,
            &mut process,
            RawTerm::int(42),
            |env, load_info| {
                assert!(thread::is_scheduler_thread());
                assert_eq!(load_info.raw(), &RawTerm::int(42));
                let (safe_term, safe_used) = env.binary_to_term(&[131, 97, 42, 0]).unwrap();
                assert_eq!(safe_term.raw(), &RawTerm::int(42));
                assert_eq!(safe_used, 3);
                let (trusted_term, trusted_used) =
                    unsafe { env.binary_to_term_trusted(&[131, 97, 42, 0]) }.unwrap();
                assert_eq!(trusted_term.raw(), &RawTerm::int(42));
                assert_eq!(trusted_used, 3);
                env.register::<InitResource>().unwrap();
                assert!(schedule::consume_timeslice(env, 17));
                let first = env.make_ref();
                let second = env.make_ref();
                assert!(first.is_ref());
                assert!(first != second);
                assert!(Reference::try_from(Term::from(first)).unwrap() == first);
                true
            },
        );
        assert!(loaded);
        assert!(!thread::is_scheduler_thread());
        assert_eq!(timeslice.consumed, vec![17]);
        assert_eq!(process.references.next, 3);
        drop(process);
        assert_eq!(external_term.safe_flags, vec![true, false]);
        assert!(
            transaction
                .finish()
                .contains_name(std::any::type_name::<InitResource>())
        );
    }

    #[test]
    fn selected_init_callback_receives_source_free_load_info() {
        let root = dreamvm_bif_traits::NifLoadTermNodeId(0);
        let document = dreamvm_bif_traits::NifLoadTermDocument::from_bounded_visit(
            dreamvm_bif_traits::NifLoadTermDocumentParts {
                nodes: vec![dreamvm_bif_traits::NifLoadTermNode {
                    kind: dreamvm_bif_traits::NifLoadTermNodeKind::Small(42),
                    parent: None,
                    first_child: None,
                    last_child: None,
                    next_sibling: None,
                }],
                root,
                limbs: Vec::new(),
                bytes: Vec::new(),
                native_field_names: Vec::new(),
            },
        );
        let mut transaction = dreamvm_resources::NativeResourceTransaction::new("mod", "owner");
        let mut timeslice = TestInitTimeslice::default();
        let mut external_term = TestExternalTermDecoder::default();
        let mut process = TestInitProcess::new(&mut external_term);

        let loaded = __private::run_selected_init_callback(
            &mut transaction,
            &init_resource_domain(),
            &mut timeslice,
            &mut process,
            document,
            |env, load_info| {
                assert!(thread::is_scheduler_thread());
                assert_eq!(
                    load_info.decode::<i64>().expect("selected i64 load info"),
                    42
                );
                env.register::<InitResource>().unwrap();
                assert!(schedule::consume_timeslice(env, 11));
                true
            },
        );

        assert!(loaded);
        assert!(!thread::is_scheduler_thread());
        assert_eq!(timeslice.consumed, vec![11]);
        assert!(
            transaction
                .finish()
                .contains_name(std::any::type_name::<InitResource>())
        );
    }

    #[allow(unsafe_code)]
    #[test]
    fn binary_to_term_forwards_safe_and_trusted_modes_and_roots_the_result() {
        let mut decoder = TestExternalTermDecoder::default();
        let capability = TestDecodeTimeslice {
            decoder: RefCell::new(&mut decoder),
        };
        let returned = with_term_call_capabilities(&capability, None, |env| {
            let (safe_term, safe_used) = env.binary_to_term(&[131, 97, 42, 0]).unwrap();
            assert_eq!(safe_term.raw(), &RawTerm::int(42));
            assert_eq!(safe_used, 3);
            let (trusted_term, trusted_used) =
                unsafe { env.binary_to_term_trusted(&[131, 97, 42, 0]) }.unwrap();
            assert_eq!(trusted_used, 3);
            trusted_term
        });
        assert_eq!(returned, RawTerm::int(42));
        assert_eq!(decoder.safe_flags, vec![true, false]);
    }

    #[allow(unsafe_code)]
    #[test]
    fn binary_to_term_safe_and_trusted_defaults_accept_deep_etf_on_a_small_stack() {
        const DEPTH: usize = 20_000;
        let bytes = deep_unary_tuple_etf(DEPTH, &[97, 42]);

        std::thread::Builder::new()
            .name("deep-rustler-env-etf".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                let mut decoder = RealExternalTermDecoder::default();
                let capability = TestDecodeTimeslice {
                    decoder: RefCell::new(&mut decoder),
                };
                let returned = with_term_call_capabilities(&capability, None, |env| {
                    let (safe, safe_used) = env
                        .binary_to_term(&bytes)
                        .expect("safe Env decode has no default depth ceiling");
                    assert_eq!(safe_used, bytes.len());
                    let _ = safe;

                    let (trusted, trusted_used) = unsafe {
                        env.binary_to_term_trusted(&bytes)
                            .expect("trusted Env decode has no default depth ceiling")
                    };
                    assert_eq!(trusted_used, bytes.len());
                    trusted
                });
                drop(returned);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[allow(unsafe_code)]
    #[test]
    fn binary_to_term_is_loudly_gated_in_unadmitted_direct_dirty_calls() {
        let safe = __private::with_dirty_nif_call(None, [], |env, _args| {
            let _ = env.binary_to_term(&[131, 97, 42]);
            __private::NifReturned::BadArg
        })
        .expect_err("dirty ETF decoding needs the VM decoder capability");
        assert_eq!(
            safe.value.as_atom().unwrap().atom().as_str(),
            "nif_panicked"
        );

        let trusted = __private::with_dirty_nif_call(None, [], |env, _args| unsafe {
            let _ = env.binary_to_term_trusted(&[131, 97, 42]);
            __private::NifReturned::BadArg
        })
        .expect_err("trusted dirty ETF decoding needs the VM decoder capability");
        assert_eq!(
            trusted.value.as_atom().unwrap().atom().as_str(),
            "nif_panicked"
        );
    }

    #[test]
    fn init_callback_panic_is_a_load_veto() {
        let mut transaction = dreamvm_resources::NativeResourceTransaction::new("mod", "owner");
        let mut timeslice = TestInitTimeslice::default();
        let mut external_term = TestExternalTermDecoder::default();
        let mut process = TestInitProcess::new(&mut external_term);
        assert!(!__private::run_init_callback(
            &mut transaction,
            &init_resource_domain(),
            &mut timeslice,
            &mut process,
            RawTerm::nil(),
            |_env, _load_info| panic!("load callback panic"),
        ));
        assert!(!thread::is_scheduler_thread());
    }

    #[test]
    fn init_callback_ignores_a_discarded_badarg_when_it_accepts_the_load() {
        let mut transaction = dreamvm_resources::NativeResourceTransaction::new("mod", "owner");
        let mut timeslice = TestInitTimeslice::default();
        let mut external_term = TestExternalTermDecoder::default();
        let mut process = TestInitProcess::new(&mut external_term);
        assert!(__private::run_init_callback(
            &mut transaction,
            &init_resource_domain(),
            &mut timeslice,
            &mut process,
            RawTerm::nil(),
            |env, _load_info| {
                let _discarded = f32::NAN.encode(env);
                true
            },
        ));
        assert!(!thread::is_scheduler_thread());
    }

    #[test]
    fn load_callback_resource_allocation_is_vetoed_without_leaking_attempt_state() {
        use dreamvm_resources::{
            LoadedResourceCallCapability, NativeResourceDomain, NativeResourceOpenMode,
            NativeResourceRegistration, with_loaded_resource_call,
        };

        let mut outer_transaction =
            dreamvm_resources::NativeResourceTransaction::new("mod", "outer-owner");
        outer_transaction
            .register(NativeResourceRegistration::new::<InitAllocationProbe>())
            .unwrap();
        let outer_set = std::sync::Arc::new(
            outer_transaction
                .finish()
                .bind_to_domain(std::sync::Arc::new(NativeResourceDomain::new()), "mod"),
        );
        outer_set
            .open_resource_types(NativeResourceOpenMode::Create)
            .unwrap();
        assert!(outer_set.lease_for::<InitAllocationProbe>().is_some());
        let outer_capability = LoadedResourceCallCapability::new(
            "mod",
            std::sync::Arc::clone(&outer_set),
            dreamvm_term::VmIdentityDomain::new(),
        );

        let drops = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let constructor_panicked = std::cell::Cell::new(false);
        let mut rejected =
            dreamvm_resources::NativeResourceTransaction::new("mod", "attempt-owner");
        let mut timeslice = TestInitTimeslice::default();
        let mut external_term = TestExternalTermDecoder::default();
        let mut process = TestInitProcess::new(&mut external_term);

        let loaded = with_loaded_resource_call(Some(outer_capability), || {
            let loaded = __private::run_init_callback(
                &mut rejected,
                &init_resource_domain(),
                &mut timeslice,
                &mut process,
                RawTerm::nil(),
                |env, _load_info| {
                    env.register::<InitAllocationProbe>().unwrap();
                    let attempted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let _allocation = ResourceArc::new(InitAllocationProbe {
                            drops: std::sync::Arc::clone(&drops),
                        });
                    }));
                    constructor_panicked.set(attempted.is_err());
                    // User code caught the constructor panic and explicitly
                    // accepts, but the sticky initialization violation must
                    // still veto the load.
                    true
                },
            );
            assert!(
                dreamvm_resources::current_loaded_resource_call().is_some(),
                "the rejected initialization callback must restore outer call authority"
            );
            loaded
        });

        assert!(
            !loaded,
            "allocation during initialization must veto the load"
        );
        assert!(constructor_panicked.get());
        assert_eq!(
            drops.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the rejected constructor payload must drop exactly once"
        );
        assert!(dreamvm_resources::current_loaded_resource_call().is_none());

        let rejected = std::sync::Arc::new(rejected.finish());
        assert!(rejected.contains_name(std::any::type_name::<InitAllocationProbe>()));
        assert!(!rejected.is_bound());
        assert!(rejected.lease_for::<InitAllocationProbe>().is_none());
        assert!(
            !rejected.is_resource_type_searchable(std::any::type_name::<InitAllocationProbe>())
        );
        drop(rejected);

        // The sticky shim scope is gone after rejection, so an independent
        // registration can proceed. Same-VM abort/retry is covered by the
        // code-server lifecycle tests.
        let mut subsequent =
            dreamvm_resources::NativeResourceTransaction::new("mod", "subsequent-owner");
        assert!(__private::run_init_callback(
            &mut subsequent,
            &init_resource_domain(),
            &mut timeslice,
            &mut process,
            RawTerm::nil(),
            |env, _load_info| {
                env.register::<InitAllocationProbe>().unwrap();
                true
            },
        ));
        let subsequent = std::sync::Arc::new(
            subsequent
                .finish()
                .bind_to_domain(std::sync::Arc::new(NativeResourceDomain::new()), "mod"),
        );
        subsequent
            .open_resource_types(NativeResourceOpenMode::Create)
            .unwrap();
        assert!(
            subsequent.is_resource_type_searchable(std::any::type_name::<InitAllocationProbe>())
        );
        assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn initialization_env_accepts_same_vm_and_rejects_foreign_before_selector() {
        use dreamvm_resources::{
            LoadedResourceCallCapability, NativeResourceDomain, NativeResourceOpenMode,
            NativeResourceRegistration, with_loaded_resource_call,
        };

        let outer_domain = std::sync::Arc::new(NativeResourceDomain::new());
        let mut outer_transaction =
            dreamvm_resources::NativeResourceTransaction::new("mod", "outer-owner");
        outer_transaction
            .register(NativeResourceRegistration::new::<InitBinaryProbe>())
            .unwrap();
        let outer_set = std::sync::Arc::new(
            outer_transaction
                .finish()
                .bind_to_domain(std::sync::Arc::clone(&outer_domain), "mod"),
        );
        outer_set
            .open_resource_types(NativeResourceOpenMode::Create)
            .unwrap();
        let outer_capability = LoadedResourceCallCapability::new(
            "mod",
            std::sync::Arc::clone(&outer_set),
            dreamvm_term::VmIdentityDomain::new(),
        );
        let resource = with_loaded_resource_call(Some(outer_capability.clone()), || {
            ResourceArc::new(InitBinaryProbe {
                bytes: vec![1, 2, 3],
            })
        });

        let foreign_domain = std::sync::Arc::new(NativeResourceDomain::new());
        let mut foreign_transaction =
            dreamvm_resources::NativeResourceTransaction::new("mod", "foreign-owner");
        foreign_transaction
            .register(NativeResourceRegistration::new::<InitBinaryProbe>())
            .unwrap();
        let foreign_set = std::sync::Arc::new(
            foreign_transaction
                .finish()
                .bind_to_domain(foreign_domain, "mod"),
        );
        foreign_set
            .open_resource_types(NativeResourceOpenMode::Create)
            .unwrap();
        let foreign_capability = LoadedResourceCallCapability::new(
            "mod",
            foreign_set,
            dreamvm_term::VmIdentityDomain::new(),
        );
        let foreign_resource = with_loaded_resource_call(Some(foreign_capability), || {
            ResourceArc::new(InitBinaryProbe {
                bytes: vec![4, 5, 6],
            })
        });

        let same_vm_selector_calls = std::sync::atomic::AtomicUsize::new(0);
        let foreign_selector_calls = std::sync::atomic::AtomicUsize::new(0);
        let foreign_denied = std::cell::Cell::new(false);
        let mut transaction =
            dreamvm_resources::NativeResourceTransaction::new("mod", "attempt-owner");
        let mut timeslice = TestInitTimeslice::default();
        let mut external_term = TestExternalTermDecoder::default();
        let mut process = TestInitProcess::new(&mut external_term);

        let loaded = with_loaded_resource_call(Some(outer_capability), || {
            let loaded = __private::run_init_callback(
                &mut transaction,
                &outer_domain,
                &mut timeslice,
                &mut process,
                RawTerm::nil(),
                |env, _load_info| {
                    env.register::<InitBinaryProbe>().unwrap();
                    let binary = resource.make_binary(env, |resource| {
                        same_vm_selector_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        resource.bytes.as_slice()
                    });
                    assert_eq!(binary.as_slice(), &[1, 2, 3]);

                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let _ = foreign_resource.make_binary(env, |resource| {
                            foreign_selector_calls
                                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            resource.bytes.as_slice()
                        });
                    }));
                    foreign_denied.set(result.is_err());
                    true
                },
            );
            assert!(dreamvm_resources::current_loaded_resource_call().is_some());
            loaded
        });

        assert!(loaded);
        assert!(foreign_denied.get());
        assert_eq!(
            same_vm_selector_calls.load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert_eq!(
            foreign_selector_calls.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        assert!(dreamvm_resources::current_loaded_resource_call().is_none());
    }

    #[allow(unsafe_code)]
    #[test]
    fn trusted_decoder_state_survives_explicit_init_veto_while_resources_stay_unpublished() {
        let name = "rustler_init_veto_atom_xyzzy";
        let bytes = small_utf8_atom_etf(name);
        let mut transaction = dreamvm_resources::NativeResourceTransaction::new("mod", "owner");
        let mut timeslice = TestInitTimeslice::default();
        let mut external_term = PersistentTestExternalTermDecoder::default();

        // This shim-level seam test proves that decoder state is independent
        // from the resource transaction. The real validated atom-table
        // admission semantics are covered in dreamvm-bif-erlang.
        assert!(
            dreamvm_bif_traits::NifExternalTermDecoder::decode_nif_external_term(
                &mut external_term,
                &bytes,
                true,
            )
            .is_none()
        );

        let mut process = TestInitProcess::new(&mut external_term);
        assert!(!__private::run_init_callback(
            &mut transaction,
            &init_resource_domain(),
            &mut timeslice,
            &mut process,
            RawTerm::nil(),
            |env, _load_info| {
                env.register::<InitResource>().unwrap();
                assert!(unsafe { env.binary_to_term_trusted(&bytes) }.is_some());
                false
            },
        ));
        drop(process);

        assert!(
            dreamvm_bif_traits::NifExternalTermDecoder::decode_nif_external_term(
                &mut external_term,
                &bytes,
                true,
            )
            .is_some()
        );
        let staged = std::sync::Arc::new(transaction.finish());
        assert!(staged.contains_name(std::any::type_name::<InitResource>()));
        assert!(!staged.is_resource_type_searchable(std::any::type_name::<InitResource>()));
    }

    #[allow(unsafe_code)]
    #[test]
    fn trusted_decoder_state_survives_panicking_init_veto_while_resources_stay_unpublished() {
        let name = "rustler_init_panic_atom_xyzzy";
        let bytes = small_utf8_atom_etf(name);
        let mut transaction = dreamvm_resources::NativeResourceTransaction::new("mod", "owner");
        let mut timeslice = TestInitTimeslice::default();
        let mut external_term = PersistentTestExternalTermDecoder::default();

        assert!(
            dreamvm_bif_traits::NifExternalTermDecoder::decode_nif_external_term(
                &mut external_term,
                &bytes,
                true,
            )
            .is_none()
        );

        let mut process = TestInitProcess::new(&mut external_term);
        assert!(!__private::run_init_callback(
            &mut transaction,
            &init_resource_domain(),
            &mut timeslice,
            &mut process,
            RawTerm::nil(),
            |env, _load_info| {
                env.register::<InitResource>().unwrap();
                assert!(unsafe { env.binary_to_term_trusted(&bytes) }.is_some());
                panic!("load callback panic after trusted decode")
            },
        ));
        drop(process);

        assert!(
            dreamvm_bif_traits::NifExternalTermDecoder::decode_nif_external_term(
                &mut external_term,
                &bytes,
                true,
            )
            .is_some()
        );
        let staged = std::sync::Arc::new(transaction.finish());
        assert!(staged.contains_name(std::any::type_name::<InitResource>()));
        assert!(!staged.is_resource_type_searchable(std::any::type_name::<InitResource>()));
    }

    #[test]
    fn make_ref_is_loudly_gated_in_unadmitted_direct_dirty_environments() {
        let dirty = __private::with_dirty_nif_call(None, [], |env, _args| {
            let _ = env.make_ref();
            __private::NifReturned::BadArg
        })
        .expect_err("dirty make_ref needs the VM reference-mint capability");
        assert_eq!(
            dirty.value.as_atom().unwrap().atom().as_str(),
            "nif_panicked"
        );
    }

    #[test]
    fn whereis_pid_is_loudly_gated_in_unadmitted_dirty_environments() {
        let dirty = __private::with_dirty_nif_call(None, [], |env, _args| {
            let _ = env.whereis_pid(Atom::from_name("missing").unwrap());
            __private::NifReturned::BadArg
        })
        .expect_err("dirty whereis needs the VM process capability");
        assert_eq!(
            dirty.value.as_atom().unwrap().atom().as_str(),
            "nif_panicked"
        );
    }

    #[test]
    fn process_bound_init_env_supports_atoms_pids_liveness_names_and_error_tuple() {
        let mut transaction = dreamvm_resources::NativeResourceTransaction::new("mod", "owner");
        let mut timeslice = TestInitTimeslice::default();
        let mut external_term = TestExternalTermDecoder::default();
        let mut process = TestInitProcess::new(&mut external_term);
        let caller = process.caller.clone();
        let named = process.add_named_process("init_receiver", 2);
        let foreign_domain = dreamvm_bif_traits::LocalPidDomain::new();

        assert!(__private::run_init_callback(
            &mut transaction,
            &init_resource_domain(),
            &mut timeslice,
            &mut process,
            RawTerm::nil(),
            |env, _load_info| {
                let self_pid = env.pid();
                assert_eq!(self_pid.0, caller);
                assert!(self_pid.clone().is_alive(env));
                assert_eq!(self_pid.encode(env).decode::<LocalPid>().unwrap(), self_pid);

                let created = Atom::from_str(env, "init_atom_ÿ").unwrap();
                assert_eq!(created.as_str(), "init_atom_ÿ");
                assert_eq!(
                    Atom::try_from_bytes(env, b"init_atom_\xff")
                        .unwrap()
                        .unwrap(),
                    created
                );
                assert_eq!(
                    created.clone().encode(env).decode::<Atom>().unwrap(),
                    created
                );

                let named_pid = env
                    .whereis_pid(Atom::from_name("init_receiver").unwrap())
                    .unwrap();
                assert_eq!(named_pid.0, named);
                assert!(env.is_process_alive(named_pid.clone()));
                assert_eq!(env.whereis_pid(named_pid.clone()).unwrap(), named_pid);
                assert!(
                    env.whereis_pid(Atom::from_name("init_missing").unwrap())
                        .is_none()
                );
                assert!(env.whereis_pid(42_i64).is_none());

                let foreign = LocalPid::bound(caller.clone(), foreign_domain);
                assert!(!env.is_process_alive(foreign));

                let error = env.error_tuple("reason");
                let fields = error.raw().as_tuple().expect("error tuple");
                assert_eq!(fields[0].as_atom().unwrap().atom().as_str(), "error");
                assert_eq!(fields[1].as_binary(), Some(b"reason".as_slice()));
                true
            },
        ));
    }

    #[cfg(feature = "serde")]
    #[test]
    fn process_bound_init_env_supports_atom_bearing_serde() {
        let mut transaction = dreamvm_resources::NativeResourceTransaction::new("mod", "owner");
        let mut timeslice = TestInitTimeslice::default();
        let mut external_term = TestExternalTermDecoder::default();
        let mut process = TestInitProcess::new(&mut external_term);
        assert!(__private::run_init_callback(
            &mut transaction,
            &init_resource_domain(),
            &mut timeslice,
            &mut process,
            RawTerm::nil(),
            |env, _load_info| {
                let term = crate::serde::to_term(env, Some(17_u64)).unwrap();
                assert_eq!(
                    crate::serde::from_term::<Option<u64>>(term).unwrap(),
                    Some(17)
                );
                true
            },
        ));
    }

    #[test]
    fn init_send_uses_exact_process_authority_and_rejects_foreign_pids_before_encoding() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct ObservedEncoder(Arc<AtomicBool>);

        impl Encoder for ObservedEncoder {
            fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
                self.0.store(true, Ordering::SeqCst);
                1_i64.encode(env)
            }
        }

        let foreign_identity = dreamvm_term::VmIdentityDomain::new();
        let foreign_pid = LocalPid::bound(
            foreign_identity.mint_pid(1, 0).expect("foreign test pid"),
            dreamvm_bif_traits::LocalPidDomain::from_vm_domain(foreign_identity),
        );
        let dirty_encoded = Arc::new(AtomicBool::new(false));
        let dirty = __private::with_dirty_nif_call(None, [], |env, _args| {
            let _ = env.send(&foreign_pid, ObservedEncoder(Arc::clone(&dirty_encoded)));
            __private::NifReturned::BadArg
        })
        .expect_err("dirty process queries do not grant the send effect");
        assert_eq!(
            dirty.value.as_atom().unwrap().atom().as_str(),
            "nif_panicked"
        );
        assert!(
            !dirty_encoded.load(Ordering::SeqCst),
            "dirty send must reject before application encoding side effects"
        );

        let mut transaction = dreamvm_resources::NativeResourceTransaction::new("mod", "owner");
        let mut timeslice = TestInitTimeslice::default();
        let mut external_term = TestExternalTermDecoder::default();
        let mut process = TestInitProcess::new(&mut external_term);
        let target = process.add_named_process("init_send_target", 2);
        let foreign = LocalPid::bound(target.clone(), dreamvm_bif_traits::LocalPidDomain::new());
        let foreign_encoded = Arc::new(AtomicBool::new(false));
        assert!(__private::run_init_callback(
            &mut transaction,
            &init_resource_domain(),
            &mut timeslice,
            &mut process,
            RawTerm::nil(),
            |env, _load_info| {
                let target = env
                    .whereis_pid(Atom::from_name("init_send_target").unwrap())
                    .unwrap();
                assert!(env.send(&target, ("init", 1_i64)).is_ok());
                assert!(
                    env.send(&foreign, ObservedEncoder(Arc::clone(&foreign_encoded)))
                        .is_err()
                );
                true
            },
        ));
        assert!(!foreign_encoded.load(Ordering::SeqCst));
        assert_eq!(process.sent.len(), 1);
        assert_eq!(process.sent[0].0, target);
        let sent = process.sent[0].1.as_tuple().expect("sent tuple");
        assert_eq!(sent[0].as_binary(), Some(b"init".as_slice()));
        assert_eq!(sent[1], RawTerm::int(1));
    }

    #[test]
    fn init_send_side_effect_survives_callback_veto_and_panic() {
        let mut timeslice = TestInitTimeslice::default();
        let mut external_term = TestExternalTermDecoder::default();
        let mut process = TestInitProcess::new(&mut external_term);
        let caller = process.caller.clone();

        let mut vetoed = dreamvm_resources::NativeResourceTransaction::new("mod", "vetoed");
        assert!(!__private::run_init_callback(
            &mut vetoed,
            &init_resource_domain(),
            &mut timeslice,
            &mut process,
            RawTerm::nil(),
            |env, _load_info| {
                let caller = env.pid();
                env.send(&caller, "before-veto").unwrap();
                false
            },
        ));

        let mut panicked = dreamvm_resources::NativeResourceTransaction::new("mod", "panicked");
        assert!(!__private::run_init_callback(
            &mut panicked,
            &init_resource_domain(),
            &mut timeslice,
            &mut process,
            RawTerm::nil(),
            |env, _load_info| {
                let caller = env.pid();
                env.send(&caller, "before-panic").unwrap();
                panic!("veto after send")
            },
        ));

        assert_eq!(
            process.sent,
            vec![
                (caller.clone(), RawTerm::binary(b"before-veto".to_vec())),
                (caller, RawTerm::binary(b"before-panic".to_vec())),
            ]
        );
    }
}
