//! Typed, destination-neutral conversion between Rust values and BEAM terms.
//!
//! [`Encode`] prepares an owner recipe; [`Decode`] advances a bounded
//! semantic read from an exact [`OwnedTerm`] source. A caller retains that
//! source on every capacity, pending, and failure result. Resident execution
//! words and process-heap borrows never appear in this public codec.
//!
//! `#[derive(Encode, Decode)]` builds protocol maps, tuples, lists, binaries,
//! and scalar values through the same contract. Application code
//! normally uses these derives through `dreamvm-native`.

extern crate self as dreamvm_nif;

pub mod core_codec;
pub mod decode;
pub mod encode;
mod exception_format;
pub mod imports;
pub mod semantic_document;
pub mod traits;
pub mod types;

#[cfg(test)]
mod tests;

pub use core_codec::{
    BeamDecode, BeamEncode, BifCtxSink, CachedAtomKey, ColdTableMut, ColdTableRef,
    CoreDecodeError, CoreEncodeError, EncodedPayload, FlatMapFieldCache, HeapMutSink, InlineWords,
    InlineWordsSink, TermSink, TurnByteScratch, TurnDecoder, beam_decode_struct_ic_probe,
    beam_encode_tuple_probe, encode_inline_or_slab, encode_to_bif_ctx, encode_to_detached_slab,
    encode_to_inline_words,
};
pub use decode::*;
pub use encode::*;
pub use semantic_document::*;
pub use traits::*;
pub use types::*;

pub use crate::imports::ImportError;
pub use dreamvm_error::Class as ExceptionClass;
pub use dreamvm_term::{CanonicalMapBuildBudget, OwnedTerm, Pid, Port, Ref, ResourceRef};
#[doc(hidden)]
pub use inventory;

#[cfg(feature = "derive")]
pub use dreamvm_nif_derive::{BeamDecode, BeamEncode, Decode, Encode, beam_module, resource};
pub use dreamvm_resources::{
    NifResource, OnOwnerDown, Resource, ResourceError, ResourceOwner, ResourceOwnerError,
    ResourceState, resource_info_all, resource_info_one,
};
pub use num_bigint::BigInt;

pub use dreamvm_bif_traits::TermDocument;
pub use dreamvm_bif_traits::TermFunHeader as FunHeader;
pub use dreamvm_bif_traits::TermNodeId as NodeId;
pub use dreamvm_bif_traits::TermNodeKind as NodeKind;
pub use dreamvm_bif_traits::{
    TermDocumentCapacityRequest as OwnedTermDocumentCapacityRequest,
    TermDocumentProgress as OwnedTermDocumentProgress,
    TermDocumentSession as OwnedTermDocumentSession, TermFunHeader, TermNodeId, TermNodeKind,
};

/// Trait-only path for facades that re-export derives separately.
#[doc(hidden)]
pub mod selected_traits {
    pub use crate::traits::{Decode, Encode};
}
