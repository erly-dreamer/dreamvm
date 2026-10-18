//! Bounded, non-yielding exact decisions over one immutable read loan.

#![forbid(unsafe_code)]

use super::term_ref::map_live_semantic_rejection;
use super::*;

use crate::execution_word::persistent_map_store::{
    INLINE_EXACT_WORK, InlineWork, semantic_values_equal_bounded,
};

impl RegionSetTermRef<'_> {
    /// Decide BEAM `=:=` against another resident value without yielding.
    ///
    /// Returns `Ok(None)` when the decision needs more than a fixed amount of
    /// work; nothing is retained, so the caller continues with the resumable
    /// comparison. A decided answer is exactly the answer that comparison
    /// would give.
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when either resident graph is malformed.
    pub fn exact_equal_bounded(
        &self,
        other: &RegionSetTermRef<'_>,
    ) -> Result<Option<bool>, RegionSetTermProjectionRejection> {
        if core::ptr::eq(self.owner, other.owner) && self.word == other.word {
            return Ok(Some(true));
        }
        let left = self
            .semantic_source()
            .map_err(map_live_semantic_rejection)?;
        let right = other
            .semantic_source()
            .map_err(map_live_semantic_rejection)?;
        let mut work = InlineWork::new(INLINE_EXACT_WORK);
        semantic_values_equal_bounded(
            &left,
            left.root_value().map_err(map_live_semantic_rejection)?,
            &right,
            right.root_value().map_err(map_live_semantic_rejection)?,
            SemanticEquality::Exact,
            &mut work,
        )
        .map_err(map_live_semantic_rejection)
    }

    /// Decide BEAM `=:=` against an activated module literal without yielding.
    ///
    /// The contract is that of [`Self::exact_equal_bounded`].
    ///
    /// # Errors
    ///
    /// Returns a projection rejection when either graph is malformed.
    pub fn exact_equal_activated_bounded(
        &self,
        other: &ActivatedModuleLiteralTermRef<'_>,
    ) -> Result<Option<bool>, RegionSetTermProjectionRejection> {
        let left = self
            .semantic_source()
            .map_err(map_live_semantic_rejection)?;
        let mut work = InlineWork::new(INLINE_EXACT_WORK);
        semantic_values_equal_bounded(
            &left,
            left.root_value().map_err(map_live_semantic_rejection)?,
            other,
            other.root_value().map_err(map_live_semantic_rejection)?,
            SemanticEquality::Exact,
            &mut work,
        )
        .map_err(map_live_semantic_rejection)
    }
}
