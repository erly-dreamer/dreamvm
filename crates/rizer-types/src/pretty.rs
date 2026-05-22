//! Erlang-canonical rendering of a lattice type.
//!
//! Chunk 5 ports the full pretty-printer (the `Display`-style rendering
//! of a BDD back to a readable Erlang-canonical type). Until then the
//! entry point is a deliberate `todo!` so no half-rendered string can
//! leak.

use crate::ctx::{Type, TypeCtx};

/// Render `t` as an Erlang-canonical type string. Implemented in chunk 5.
pub fn render(_ctx: &TypeCtx, _t: Type) -> String {
    todo!("Erlang-canonical pretty-printer lands in chunk 5")
}
