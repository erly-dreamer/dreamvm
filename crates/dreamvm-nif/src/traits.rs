//! Public conversion traits for Rust values and BEAM terms.

use dreamvm_bif_traits::{TermDocument, TermNodeId as NodeId};
use dreamvm_resources::{Resource, ResourceState};
use dreamvm_term::{BuiltTerm, OwnedTerm, RegionSetTermBuildRejection};

use crate::decode::*;
use crate::encode::*;
use crate::types::ConvError;

/// Encode one Rust value into a destination-neutral selected build recipe.
pub trait Encode {
    /// Exact number of owned graph roles this value contributes.
    fn owned_role_count(&self) -> usize {
        0
    }

    /// Stage this value in one destination-neutral semantic plan.
    ///
    /// # Errors
    ///
    /// Returns a build rejection if the value cannot be represented or its
    /// destination-neutral plan storage cannot be admitted.
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection>;
}

impl<T: Encode + ?Sized> Encode for &T {
    fn owned_role_count(&self) -> usize {
        T::owned_role_count(*self)
    }

    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        T::encode(*self, context)
    }
}

/// Bounded selected decoder for one owned Rust output type.
pub trait Decode: Sized {
    /// Move-only resumable decoder state.
    type State;

    /// Decode a purpose-specific owned root before source-free visitation.
    ///
    /// Most types use the semantic document below. A native resource is an
    /// exact manifest owner and cannot enter that source-free document.
    #[doc(hidden)]
    fn decode_owned_root(_source: &OwnedTerm) -> Option<Result<Self, OwnedDecodeRejection>> {
        None
    }

    /// Start decoding one semantic node without source access.
    ///
    /// # Errors
    ///
    /// Returns a shape mismatch if the node cannot initialize this decoder.
    fn begin_decode(document: &TermDocument, node: NodeId) -> Result<Self::State, ConvError>;

    /// Advance typed decoding under a positive work budget.
    fn resume_decode(
        state: &mut Self::State,
        document: &TermDocument,
        work_budget: usize,
    ) -> DecodeProgress<Self>;
}

impl<T: ResourceState> Encode for Resource<T> {
    fn encode<'build>(
        &self,
        context: &mut EncodeContext<'build, '_>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        context.builder.resource(self.as_resource_ref())
    }
}

impl<T: ResourceState> Decode for Resource<T> {
    type State = std::convert::Infallible;

    fn decode_owned_root(source: &OwnedTerm) -> Option<Result<Self, OwnedDecodeRejection>> {
        let projected = source
            .as_resource_ref()
            .map_err(|_| OwnedDecodeRejection::Projection)
            .and_then(|resource| {
                let resource = resource.ok_or_else(|| {
                    OwnedDecodeRejection::Typed(ConvError::wrong_type(
                        std::any::type_name::<T>(),
                        "other",
                    ))
                })?;
                Resource::from_resource_ref(&resource).map_err(|_| {
                    OwnedDecodeRejection::Typed(ConvError::wrong_type(
                        std::any::type_name::<T>(),
                        "resource",
                    ))
                })
            });
        Some(projected)
    }

    fn begin_decode(_document: &TermDocument, _node: NodeId) -> Result<Self::State, ConvError> {
        Err(ConvError::wrong_type(std::any::type_name::<T>(), "other"))
    }

    fn resume_decode(
        state: &mut Self::State,
        _document: &TermDocument,
        _work_budget: usize,
    ) -> DecodeProgress<Self> {
        match *state {}
    }
}
