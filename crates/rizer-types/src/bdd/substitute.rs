//! `Param` substitution and D-OPAQUE-VIEW opaque expansion.
//!
//! Chunk 4 implements parameter substitution (rewriting a user-type body
//! against supplied argument types) and the in-module opaque expansion
//! that the D-OPAQUE-VIEW rule needs. Until then the entry points are
//! deliberate `todo!`s so no fabricated substitution can leak.

use std::collections::HashMap;

use rizer_symbols::ModuleRef;

use crate::ctx::{Type, TypeCtx};
use crate::kind::ParamId;

/// Substitute `Param` atoms in `t` according to `subst`. Implemented in
/// chunk 4.
pub fn substitute_params(_ctx: &TypeCtx, _t: Type, _subst: &HashMap<ParamId, Type>) -> Type {
    todo!("param substitution lands in chunk 4")
}

/// Substitute `Param(ParamId(i))` by position from `args`. Implemented in
/// chunk 4.
pub(crate) fn substitute_params_at_indices(_ctx: &TypeCtx, _body: Type, _args: &[Type]) -> Type {
    todo!("positional param substitution lands in chunk 4")
}

/// Replace every in-module `Opaque(M, _)` with its resolved body
/// (D-OPAQUE-VIEW). Implemented in chunk 4.
pub fn substitute_in_module_opaques(_ctx: &TypeCtx, _t: Type, _current_module: &ModuleRef) -> Type {
    todo!("D-OPAQUE-VIEW opaque expansion lands in chunk 4")
}
