//! Source-compatible shim for the high-level `rustler` 0.37.4 API supported by
//! static DREAM builds. When `dreamvm build` links a crate that uses this API,
//! it patches the `rustler` dependency and links the natively implemented
//! functions (NIFs) into the executable. The same Rust source can use upstream
//! Rustler on Erlang/OTP.
//!
//! Mark each function that BEAM code can call with [`nif`], then use [`init!`]
//! at the crate root to name the module that exports it.
//!
//! ```no_run
//! #[rustler::nif]
//! fn byte_count(bytes: rustler::Binary<'_>) -> usize {
//!     bytes.len()
//! }
//!
//! rustler::init!("Elixir.MyApp.Native");
//! # fn main() {}
//! ```
//!
//! A [`Term`] is a BEAM value in a call's [`Env`]. [`Decoder`] reads a Rust
//! value from a term, and [`Encoder`] converts a Rust value back into a term.
//!
//! - Work with named constants ([`Atom`]), process identifiers ([`LocalPid`]),
//!   unique references ([`Reference`]), and shared Rust resources ([`ResourceArc`]).
//! - Read bytes with [`Binary`] or allocate them with [`NewBinary`] and [`OwnedBinary`].
//! - Derive conversions for structs with [`NifMap`], [`NifTuple`], [`NifRecord`],
//!   [`NifStruct`], or [`NifException`], and for enums with [`NifUnitEnum`],
//!   [`NifTaggedEnum`], or [`NifUntaggedEnum`].
//! - Choose a scheduling class with [`schedule::SchedulerFlags`] and report
//!   time used with [`schedule::consume_timeslice`].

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

/// Zero-staging Rustler `0.37.4` engine over `BifCtx` and `SharedColdResourceTable`.
#[doc(hidden)]
pub mod core_rustler;

/// Hidden runtime glue referenced by macro expansions.
#[doc(hidden)]
pub mod __private;

/// Scheduler-context inspection for portable Rustler source.
pub mod thread {
    /// Check whether this call is running in an ERTS-style scheduler context.
    #[inline]
    pub fn is_scheduler_thread() -> bool {
        dreamvm_core_bif::scheduler_thread::is_scheduler_thread()
    }
}

/// Call-scoped environment compatibility path.
pub mod env {
    pub use crate::{Env, SendError};
}

/// Dynamic BEAM term classification compatibility path.
#[doc(hidden)]
pub mod dynamic {
    pub use crate::TermType;

    /// Return the Rustler category for `term`.
    #[inline]
    pub fn get_type(term: crate::Term<'_>) -> crate::TermType {
        term.get_type()
    }
}

pub use core_rustler::{
    Atom, Binary, Decoder, Encoder, Env, ErlOption, Error, ListIterator, LocalPid, MapIterator,
    Monitor, NewBinary, NifResult, OwnedBinary, Reference, Resource, ResourceArc,
    ResourceInitError, Return, SchedulerFlags, SendError, Term, TermType, error, r#return,
    schedule, types,
};

#[cfg(feature = "serde")]
pub use core_rustler::{SerdeTerm, serde};

/// Arbitrary-precision integer (`feature = "big_integer"`).
#[cfg(feature = "big_integer")]
pub use num_bigint::BigInt;

pub use dreamvm_rustler_macros::{
    NifException, NifMap, NifRecord, NifStruct, NifTaggedEnum, NifTuple, NifUnitEnum,
    NifUntaggedEnum, init, nif, resource_impl,
};

/// Generate cached [`Atom`] accessors (`atoms! { ok, error, custom = "custom.name" }`).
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

/// Deprecated Rustler resource-registration helper.
#[deprecated(since = "0.30.0", note = "Use `#[rustler::resource_impl]` instead.")]
#[macro_export]
macro_rules! resource {
    ($resource_type:ty, $env:ident) => {{
        impl ::rustler::Resource for $resource_type {}
        $env.register::<$resource_type>().is_ok()
    }};
}

/// Compiles the Rust snippets in the Rustler reference pages.
///
/// Each page becomes one item whose documentation is the page, so rustdoc runs
/// every `rust` block as a doctest. Filter one page with, for example,
/// `cargo test -p rustler --doc --all-features doc_pages::RustlerFunctions`.
#[cfg(doctest)]
mod doc_pages {
    #[doc = include_str!("../../../docs/reference/rust-sdk/rustler-functions.md")]
    pub struct RustlerFunctions;

    #[doc = include_str!("../../../docs/reference/rust-sdk/rustler-resources.md")]
    pub struct RustlerResources;

    #[cfg(feature = "serde")]
    #[doc = include_str!("../../../docs/reference/rust-sdk/rustler-serde.md")]
    pub struct RustlerSerde;
}
