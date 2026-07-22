//! Erlang external term format support for DREAM terms.
//!
//! Use [`term_to_binary`] and [`binary_to_term`] for the common 131-prefixed
//! wire format. The option-aware decoders add safe atom checking and explicit
//! resource limits. Distribution code can use [`dream_to_etf`] and
//! [`etf_to_dream`] when it needs an `erly_etf::Term` tree.
//!
//! ```
//! use dreamvm_etf::{binary_to_term, term_to_binary};
//! use dreamvm_term::Term;
//!
//! let original = Term::tuple(vec![Term::from(1_i64), Term::from(2_i64)]);
//! let bytes = term_to_binary(&original)?;
//! assert_eq!(binary_to_term(&bytes)?, original);
//! # Ok::<(), dreamvm_etf::EtfError>(())
//! ```

mod codec;
mod conv;
mod decode;
mod encode;
mod error;

pub use codec::{
    DecodeLimits, binary_to_term, binary_to_term_used, binary_to_term_used_trusted_with_hooks,
    binary_to_term_used_with_opts, binary_to_term_with_opts, intern_atoms, prescan_atoms_safe,
    term_to_binary, term_to_binary_opts,
};
// Rustler's NIF decoder needs a prevalidated one-term prefix and exact
// consumed-length semantics. Keep these adapter-only hooks out of ordinary
// generated documentation; native callers should use the option-aware public
// decoders above.
#[doc(hidden)]
pub use codec::{
    binary_to_term_used_structurally_validated_trusted_with_hooks,
    external_term_prefix_len_with_opts,
};
pub use conv::{
    dream_to_etf, dream_to_etf_for_format, etf_to_dream, etf_to_dream_unindexed,
    etf_to_dream_with_atom,
};
/// Re-exported from `erly-etf`: the ETF `minor_version` selector for
/// [`term_to_binary_opts`].
pub use erly_etf::MinorVersion;
pub use error::EtfError;
