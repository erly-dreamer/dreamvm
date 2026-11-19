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
/// Call-scoped environment compatibility path.
pub mod env;
mod resource;
#[cfg(feature = "serde")]
pub mod serde;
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

mod term;
pub use term::Term;

use env::{
    CompletedNifCall, InitRegistration, ReferenceCapability, RegistrationCapability,
    ResourceCallbackCapabilities, SelectedProcessTimeslice, TimesliceCapability,
};
pub use env::{Env, SendError};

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

mod pid;
pub use pid::LocalPid;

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

mod reference;
pub use reference::Reference;

mod binary;
pub use binary::{Binary, NewBinary, OwnedBinary};

mod atom;
pub use atom::Atom;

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
pub mod __private;

#[doc(hidden)]
pub mod core_rustler;

#[cfg(test)]
mod tests;
