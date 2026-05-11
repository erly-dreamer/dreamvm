//! OTP behaviour declaration discovery and callback-surface validation.
//!
//! Three concerns, three entry points:
//!
//! - [`discover_behaviours`]: which behaviours does an implementation module
//!   claim? Walks `-behaviour(M).` / `-behavior(M).` attributes.
//! - [`extract_callback_surface`]: what callbacks does a behaviour module
//!   declare, and which are optional? Walks `-callback` attributes and the
//!   `-optional_callbacks([Name/Arity, ...])` wild attribute.
//! - [`validate`]: given an implementation [`Module`] and a
//!   [`CallbackSurface`], are all required callbacks exported with the right
//!   arities? Which optional callbacks are present?
//!
//! The crate is generic over *any* behaviour -- not only OTP's standard set.
//! Tool builders pass in a parsed [`Module`] value (via `rizer-beam-format` +
//! `rizer-erl-ast`); this crate extracts the canonical surface from the
//! behaviour module's own `-callback` attributes. No hardcoded OTP table;
//! version-accurate by construction.
//!
//! Layer 4 per ADR 0001 (depends on `rizer-symbols`, `rizer-erl-ast`).
//! Sans-io per ADR 0002. No oracle per ADR 0010 (view-crate inheritance;
//! the abstract-format oracle in `rizer-erl-ast` carries wire-shape coverage).
//!
//! See `docs/crates/rizer-behaviours.md` for the full scope, performance
//! budget, test strategy, and open questions.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod discovery;
mod surface;
mod validation;

pub mod types;

pub use types::{CallbackDecl, CallbackSurface, DeclaredBehaviour, Validation};

// Re-exports so consumers do not need a direct dep on rizer-erl-ast.
pub use rizer_erl_ast::{FunRef, FunctionType, Module};

/// Discover all OTP behaviour declarations in an implementation module.
///
/// Walks `-behaviour(M).` and `-behavior(M).` attributes in declaration order.
/// Returns an empty `Vec` when the module declares no behaviour; that is not
/// an error condition.
pub fn discover_behaviours(module: &Module) -> Vec<DeclaredBehaviour> {
    discovery::discover(module)
}

/// Extract the callback surface declared by a behaviour module.
///
/// Walks `-callback Name(...) -> ...` attributes and the
/// `-optional_callbacks([Name/Arity, ...])` wild attribute. Malformed entries
/// in an `-optional_callbacks` list are skipped silently (per OTP compiler
/// posture). Multiple `-optional_callbacks` declarations are merged.
///
/// Returns a [`CallbackSurface`] with `callbacks` empty when the module
/// declares no `-callback` attributes; that is not an error condition.
pub fn extract_callback_surface(behaviour_module: &Module) -> CallbackSurface {
    surface::extract(behaviour_module)
}

/// Validate an implementation module against a behaviour's callback surface.
///
/// Checks which required callbacks are present in (or absent from) the impl's
/// `-export` attributes, and which optional callbacks are present or absent.
/// The validator does not check that functions are actually defined -- the
/// `-export` attribute is the load-time contract; an exported-but-undefined
/// function fails at compile time and never reaches `Dbgi`.
///
/// Use [`Validation::is_complete`] for a simple yes/no completeness check.
pub fn validate(impl_module: &Module, surface: &CallbackSurface) -> Validation {
    validation::validate(impl_module, surface)
}
