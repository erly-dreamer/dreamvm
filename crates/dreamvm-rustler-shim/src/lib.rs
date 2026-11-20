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
//! ```no_run
//! fn echo_term(term: rustler::Term<'_>) -> rustler::Term<'_> {
//!     let env = term.get_env();
//!     term.in_env(env)
//! }
//! ```
//!
//! # Main entry points
//!
//! - [`nif`] and [`init!`]: attribute a NIF and bind its wrapper module.
//! - [`Term`]: a `16 B` copyable handle to one BEAM term, valid for one call.
//! - [`Env`]: the `8 B` call-scoped environment carrying heap and process capabilities.
//! - [`Encoder`] and [`Decoder`]: Rustler's value codec used by generated `#[nif]` glue.
//! - Value types: [`Atom`], [`Binary`], [`NewBinary`], [`OwnedBinary`],
//!   [`LocalPid`], [`Reference`], and [`ResourceArc`].
//! - Derive codecs: [`NifMap`], [`NifTuple`], [`NifRecord`], [`NifStruct`],
//!   [`NifException`], [`NifUnitEnum`], [`NifTaggedEnum`], [`NifUntaggedEnum`].
//! - [`schedule::SchedulerFlags`] and [`schedule::consume_timeslice`] for
//!   scheduling class and timeslice accounting.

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
