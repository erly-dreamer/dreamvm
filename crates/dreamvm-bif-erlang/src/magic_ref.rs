//! Minting node-local MAGIC references for compiled-object BIFs.
//!
//! `re:compile/1` and `binary:compile_pattern/1` (and ETS's
//! `match_spec_compile/1`, which mints its own via the registry) return real
//! `reference()`s that carry an opaque compiled program. This helper mints a
//! fresh node-local ref and wraps it as a magic ref (see
//! [`dreamvm_term::Term::magic_reference`]).
//!
//! The reference is minted by the active VM identity domain through the BIF
//! environment. It therefore shares the VM's node-wide reference allocator
//! with ordinary references while retaining its local provenance.

use dreamvm_bif_traits::EnvOps;
use dreamvm_term::{MagicPayload, Term};

/// Mint a fresh node-local MAGIC reference carrying `program`.
pub(crate) fn mint_magic_ref(env: &mut dyn EnvOps, program: MagicPayload) -> Term {
    Term::magic_reference(env.make_magic_ref(), program)
}
