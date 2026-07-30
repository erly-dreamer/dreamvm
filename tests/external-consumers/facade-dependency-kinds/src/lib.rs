//! Compile proof for normal facade and development-only component dependencies.

use sdk::prelude::*;

/// Message whose derives must resolve through the normal SDK dependency.
#[derive(Debug, Decode, Encode)]
pub struct LibraryMessage {
    /// Monotonic sequence carried across the codec boundary.
    pub sequence: u64,
}
