//! Public conversion traits for Rust values and BEAM terms.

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

    /// Whether this decoder may retain the exact current source node.
    ///
    /// Opaque leaves such as [`OwnedTerm`] and [`Resource`] request this before
    /// the cursor visits children. Containers normally return `false` and
    /// request retention only through their active child decoder.
    const RETAINS_CURRENT_NODE: bool = false;

    /// Create the move-only state for one new value.
    fn begin_decode() -> Self::State;

    /// Advance typed decoding from the current pull cursor under a positive
    /// work budget.
    fn resume_decode(
        state: &mut Self::State,
        cursor: &mut DecodeCursor,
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

