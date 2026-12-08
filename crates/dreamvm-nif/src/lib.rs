//! Direct zero-AST conversion between Rust values and BEAM terms.
//!
//! [`Encode`] ([`BeamEncode`]) writes Rust values directly into a monomorphic
//! [`TermSink`] (`BifCtxSink`, `HeapMutSink`, or `DetachedTermSlab`). [`Decode`] ([`BeamDecode`]) reads values directly from
//! a `'turn`-branded [`TurnDecoder`] with `FlatMapFieldCache` 1-slot inline
//! caching, zero-copy `&'turn str` / `&'turn [u8]` borrows from directly
//! borrowable binary backing, and scratch pinning (which allocates on first
//! use) for inline and shifted binaries.
//!
//! Application code normally accesses this codec through `dreamvm`.

#![forbid(unsafe_code)]

extern crate self as dreamvm_nif;

mod bif_env;
pub mod core_codec;
pub mod imports;
pub mod term_cursor;
pub use term_cursor::{AtomView, BytesView, TermCursor, TermKind, TermView, TupleView};
pub mod typed_bif;
pub mod types;

pub use bif_env::{BifEnv, BifFailure, BifTestHarness, RawBifReturn};
pub use core_codec::*;
pub use core_codec::{
    BeamDecode as Decode, BeamEncode as Encode, CoreDecodeError as DecodeError,
    CoreEncodeError as EncodeError,
};
pub use imports::{
    BeamExportMismatch, BeamExportVerificationError, BeamModuleImportDeclaration, ImportError,
    ImportResultPolicy, registered_beam_module_imports,
};
pub use types::*;

#[doc(hidden)]
pub use erly_symbols::Mfa as __Mfa;

/// Construct a compile-time-bounded [`erly_symbols::Mfa`] (`mfa!("Elixir.Enum", "join", 2)`).
#[macro_export]
macro_rules! mfa {
    ($module:expr, $function:expr, $arity:expr $(,)?) => {{
        let __arity: u32 = $arity;
        ::core::assert!(__arity <= 255, "BEAM MFA arity must be in 0..=255");
        $crate::__Mfa::new(
            $crate::Atom::from_static($module),
            $crate::Atom::from_static($function),
            __arity,
        )
    }};
}

#[doc(hidden)]
pub use inventory;

pub use dreamvm_core_bif::{AtomMapSchema, FlatMapValues, IntView, ListIter, ListView, MapView};
pub use dreamvm_core_heap::bigint::BigIntView;
#[cfg(feature = "derive")]
pub use dreamvm_nif_derive::{
    BeamDecode, BeamEncode, Decode, Encode, Inspect, Request, beam_module, resource,
};
pub use dreamvm_resources::{
    ExitReasonView, NifResource, OnOwnerDown, OwnerDownCtx, Resource, ResourceError, ResourceOwner,
    ResourceOwnerError, ResourceState, resource_detailed_info_all, resource_detailed_info_one,
    resource_info_all, resource_info_one,
};
pub use erly_symbols::{Atom, Pid, Port, Ref};
pub use num_bigint::BigInt;

/// Trait-only path for facades that re-export derives separately.
#[doc(hidden)]
pub mod selected_traits {
    pub use crate::core_codec::{BeamDecode as Decode, BeamEncode as Encode, Inspect};
}
