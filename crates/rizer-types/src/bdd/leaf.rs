//! Per-kind emptiness rules at the BDD leaves.
//!
//! Chunk 3 implements the full per-kind emptiness machinery (cross-kind
//! disjointness, integer-range gcd, tuple component recursion, the Frisch
//! arrow tally, bitstring gcd, list / map structural rules, user-type /
//! opaque body resolution). Until then the entry point is a deliberate
//! `todo!` so no fabricated emptiness answer can leak.

use std::collections::HashMap;

use rizer_symbols::ModuleRef;

use crate::ctx::{Type, TypeCtx};

/// Decide emptiness for a BDD-encoded type. Implemented in chunk 3.
pub fn is_empty_bdd(_ctx: &TypeCtx, _t: Type, _current_module: Option<&ModuleRef>) -> bool {
    todo!("per-kind emptiness walk lands in chunk 3")
}

/// Variant of [`is_empty_bdd`] that seeds assumptions for in-flight
/// recursive-type queries. Implemented in chunk 3.
pub(crate) fn is_empty_with_assumptions(
    _ctx: &TypeCtx,
    _t: Type,
    _assumptions: &HashMap<Type, bool>,
    _current_module: Option<&ModuleRef>,
) -> bool {
    todo!("per-kind emptiness walk lands in chunk 3")
}

/// Subtype-with-assumptions helper used by the per-kind checks.
/// Implemented in chunk 3.
pub(crate) fn is_subtype_with_assumptions(
    _ctx: &TypeCtx,
    _a: Type,
    _b: Type,
    _assumptions: &HashMap<Type, bool>,
    _current_module: Option<&ModuleRef>,
) -> bool {
    todo!("subtype-with-assumptions lands in chunk 3")
}
