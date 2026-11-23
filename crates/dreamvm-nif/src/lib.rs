//! Direct zero-AST conversion between Rust values and BEAM terms.
//!
//! [`Encode`] ([`BeamEncode`]) writes Rust values directly into a monomorphic
//! [`TermSink`] (`BifCtxSink`, `HeapMutSink`, `InlineWordsSink`, or
//! `DetachedTermSlab`). [`Decode`] ([`BeamDecode`]) reads values directly from
//! a `'turn`-branded [`TurnDecoder`] with `FlatMapFieldCache` 1-slot inline
//! caching and zero-copy `&'turn str` / `&'turn [u8]` binary borrows.
//!
//! Application code normally accesses this codec through `dreamvm-native`.

extern crate self as dreamvm_nif;

pub mod core_codec;
pub mod imports;
pub mod types;

pub use core_codec::*;
pub use core_codec::{
    BeamDecode as Decode, BeamEncode as Encode, CoreDecodeError as DecodeError,
    CoreEncodeError as EncodeError,
};
pub use imports::ImportError;
pub use types::*;

#[doc(hidden)]
pub use inventory;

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
