//! Generated stdlib signature corpus.
//!
//! Everything under this module (except this dispatch file's hand-written
//! `signature` / `build_signature` shells) is emitted by
//! `cargo xtask gen-types-stdlib`. Do not edit the per-module files by
//! hand; regenerate instead. The regenerate-and-diff round-trip
//! (`gen-types-stdlib` into a temp tree, byte-compare) is the regression
//! gate for the corpus.
//!
//! Pilot coverage: `lists`, `maps`. Functions without a `-spec` in their
//! `.beam` are absent from the corpus and resolve to `None`.

use rizer_symbols::Mfa;
use rizer_types::TypeCtx;

use crate::signature::{SigBuilder, Signature};

mod lists;
mod maps;

/// Look up the signature builder for an [`Mfa`].
///
/// Returns the generated `fn(&TypeCtx) -> Signature` for the function, or
/// `None` if the function is outside the corpus's coverage or had no
/// `-spec` in its `.beam`. The caller runs the builder against its own
/// [`TypeCtx`] to materialise the signature there.
pub fn signature(mfa: &Mfa) -> Option<SigBuilder> {
    let module = mfa.module.as_str();
    let name = mfa.function.as_str();
    let arity = mfa.arity;
    match module {
        "lists" => lists::lookup(name, arity),
        "maps" => maps::lookup(name, arity),
        _ => None,
    }
}

/// Convenience wrapper: look up and immediately build the signature into
/// `ctx`. Returns `None` when [`signature`] does.
pub fn build_signature(ctx: &TypeCtx, mfa: &Mfa) -> Option<Signature> {
    signature(mfa).map(|build| build(ctx))
}
