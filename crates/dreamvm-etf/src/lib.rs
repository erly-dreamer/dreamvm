#![warn(missing_docs)]

//! Encode and decode DREAM terms in Erlang's external term format (ETF).
//!
//! [`term_to_binary`] and [`binary_to_term`] move directly between
//! `dreamvm_term::Term` and the `131`-prefixed wire bytes used by
//! `erlang:term_to_binary/1,2` and `erlang:binary_to_term/1,2`. The
//! option-aware decoders add safe atom checking and explicit depth and size
//! limits. Distribution code that needs the generic `erly_etf::Term` tree uses
//! [`dream_to_etf`] and [`etf_to_dream`].
//!
//! This crate wraps `erly-etf`; it does not fork it. `erly-etf` owns the
//! generic wire representation (tags, tree types, and the low-level
//! encode/decode of each term). `dreamvm-etf` owns the bridge to DREAM's
//! `Term`, the direct codec that skips the intermediate tree, safe atom
//! admission, and the typed [`EtfError`] surface.
//!
//! # Example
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
//!
//! # Background
//!
//! ETF is the self-describing binary format OTP uses to serialise terms across
//! process, node, and persistence boundaries. A payload begins with the `131`
//! version byte followed by one tagged term. Atoms, pids, ports, and refs
//! carry the identity types defined in `erly-symbols`; maps are emitted in
//! BEAM term order so output is stable across processes and node restarts.
//!
//! # Main entry points
//!
//! - [`term_to_binary`] / [`term_to_binary_opts`] encode a term to ETF bytes.
//! - [`binary_to_term`] decodes the first term; [`binary_to_term_used`] also
//!   reports bytes consumed; the `_with_opts` forms add safe atom checking and
//!   caller-selected limits. Those option-aware forms default to a 32 MiB size
//!   bound and no nesting-depth ceiling.
//! - [`dream_to_etf`] / [`etf_to_dream`] convert between `dreamvm_term::Term`
//!   and the generic `erly_etf::Term` tree.
//! - [`DecodeLimits`] keeps the default size bound and lets a caller select a
//!   finite nesting-depth or smaller size bound.
//! - [`EtfError`] is the typed failure surface.
//!
//! # Related crates
//!
//! `erly-etf` owns the generic wire representation this crate wraps.
//! `dreamvm-term` supplies `Term`, and `dreamvm-atom-table` supplies the node
//! atom table used by the table-aware converters. Compression option handling
//! belongs to the Erlang BIF layer.
//!
//! # Runtime stance
//!
//! This crate is synchronous and performs no I/O; it transforms terms and
//! scans byte slices only. Malformed or truncated input returns [`EtfError`]
//! rather than panicking. DREAM-native resource records and internal sentinels
//! are not serialisable: a Rustler resource projects as a magic reference. An
//! actual encode publishes only a weak same-VM association, so a live
//! allocation can be recovered after decoding in that VM while portable bytes
//! never own or resurrect it. VM-bound APIs also support OTP's `LOCAL_EXT`
//! (tag 121); generic APIs reject it because its compact identities and block
//! hash are meaningful only in the exact VM that encoded them.

mod block_hash;
mod codec;
mod conv;
mod decode;
mod encode;
mod error;
#[cfg(feature = "term-heap-kernel-migration")]
mod selected_decode;
#[cfg(feature = "term-heap-kernel-migration")]
mod selected_encode;

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedBlockHash {
    total_len: usize,
    seen: usize,
    a: u32,
    b: u32,
    c: u32,
    buffer: [u8; 12],
    buffered: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedBlockHash {
    fn new(seed: u32, total_len: usize) -> Self {
        Self {
            total_len,
            seen: 0,
            a: 0x9e37_79b9,
            b: 0x9e37_79b9,
            c: seed,
            buffer: [0; 12],
            buffered: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.seen = self.seen.saturating_add(bytes.len());
        for byte in bytes {
            self.buffer[self.buffered] = *byte;
            self.buffered += 1;
            if self.buffered == self.buffer.len() {
                self.a = self.a.wrapping_add(u32::from_le_bytes(
                    self.buffer[0..4]
                        .try_into()
                        .expect("lookup2 word has exact width"),
                ));
                self.b = self.b.wrapping_add(u32::from_le_bytes(
                    self.buffer[4..8]
                        .try_into()
                        .expect("lookup2 word has exact width"),
                ));
                self.c = self.c.wrapping_add(u32::from_le_bytes(
                    self.buffer[8..12]
                        .try_into()
                        .expect("lookup2 word has exact width"),
                ));
                (self.a, self.b, self.c) = selected_lookup2_mix(self.a, self.b, self.c);
                self.buffered = 0;
            }
        }
    }

    fn finish(mut self) -> Option<u32> {
        if self.seen != self.total_len {
            return None;
        }
        self.c = self.c.wrapping_add(self.total_len as u32);
        let tail = &self.buffer[..self.buffered];
        if tail.len() >= 11 {
            self.c = self.c.wrapping_add((u32::from(tail[10])) << 24);
        }
        if tail.len() >= 10 {
            self.c = self.c.wrapping_add((u32::from(tail[9])) << 16);
        }
        if tail.len() >= 9 {
            self.c = self.c.wrapping_add((u32::from(tail[8])) << 8);
        }
        if tail.len() >= 8 {
            self.b = self.b.wrapping_add((u32::from(tail[7])) << 24);
        }
        if tail.len() >= 7 {
            self.b = self.b.wrapping_add((u32::from(tail[6])) << 16);
        }
        if tail.len() >= 6 {
            self.b = self.b.wrapping_add((u32::from(tail[5])) << 8);
        }
        if tail.len() >= 5 {
            self.b = self.b.wrapping_add(u32::from(tail[4]));
        }
        if tail.len() >= 4 {
            self.a = self.a.wrapping_add((u32::from(tail[3])) << 24);
        }
        if tail.len() >= 3 {
            self.a = self.a.wrapping_add((u32::from(tail[2])) << 16);
        }
        if tail.len() >= 2 {
            self.a = self.a.wrapping_add((u32::from(tail[1])) << 8);
        }
        if let Some(first) = tail.first() {
            self.a = self.a.wrapping_add(u32::from(*first));
        }
        Some(selected_lookup2_mix(self.a, self.b, self.c).2)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[allow(clippy::many_single_char_names)]
fn selected_lookup2_mix(mut a: u32, mut b: u32, mut c: u32) -> (u32, u32, u32) {
    a = a.wrapping_sub(b);
    a = a.wrapping_sub(c);
    a ^= c >> 13;
    b = b.wrapping_sub(c);
    b = b.wrapping_sub(a);
    b ^= a << 8;
    c = c.wrapping_sub(a);
    c = c.wrapping_sub(b);
    c ^= b >> 13;
    a = a.wrapping_sub(b);
    a = a.wrapping_sub(c);
    a ^= c >> 12;
    b = b.wrapping_sub(c);
    b = b.wrapping_sub(a);
    b ^= a << 16;
    c = c.wrapping_sub(a);
    c = c.wrapping_sub(b);
    c ^= b >> 5;
    a = a.wrapping_sub(b);
    a = a.wrapping_sub(c);
    a ^= c >> 3;
    b = b.wrapping_sub(c);
    b = b.wrapping_sub(a);
    b ^= a << 10;
    c = c.wrapping_sub(a);
    c = c.wrapping_sub(b);
    c ^= b >> 15;
    (a, b, c)
}

pub use codec::{
    DecodeLimits, binary_to_term, binary_to_term_in_domain, binary_to_term_used,
    binary_to_term_used_trusted_with_hooks, binary_to_term_used_trusted_with_hooks_in_domain,
    binary_to_term_used_with_opts, binary_to_term_used_with_opts_in_domain,
    binary_to_term_with_opts, intern_atoms, prescan_atoms_safe, term_to_binary,
    term_to_binary_local_in_domain, term_to_binary_opts,
};
// Rustler's NIF decoder needs a prevalidated one-term prefix and exact
// consumed-length semantics. Keep these adapter-only hooks out of ordinary
// generated documentation; native callers should use the option-aware public
// decoders above.
#[doc(hidden)]
pub use codec::{
    binary_to_term_used_structurally_validated_safe_in_domain,
    binary_to_term_used_structurally_validated_trusted_with_hooks,
    binary_to_term_used_structurally_validated_trusted_with_hooks_in_domain,
    external_size_local_in_domain, external_size_opts, external_term_prefix_len_with_opts,
    external_term_prefix_len_with_opts_in_domain,
};
#[cfg(feature = "term-heap-kernel-migration")]
pub use conv::owned_to_etf;
pub use conv::{
    dream_to_etf, dream_to_etf_for_format, etf_to_dream, etf_to_dream_in_domain,
    etf_to_dream_unindexed, etf_to_dream_with_atom,
};
/// Re-exported from `erly-etf`: the ETF `minor_version` selector for
/// [`term_to_binary_opts`].
pub use erly_etf::MinorVersion;
pub use error::EtfError;
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use selected_decode::{
    SelectedEtfDecodeAdmission, SelectedEtfDecodeEffect, SelectedEtfDecodeEffectRequest,
    SelectedEtfDecodeEffectResolution, SelectedEtfDecodeFailure, SelectedEtfDecodeOptions,
    SelectedEtfDecodeProgress, SelectedEtfDecodeProtocolFailure, SelectedEtfDecodeSession,
    SelectedEtfDecodedTerm, SelectedEtfTermBuildLimits, SelectedEtfTermBuildRecipe,
    SelectedEtfTermBuildRecipeFailure,
};
#[cfg(feature = "term-heap-kernel-migration")]
pub use selected_encode::{
    SelectedEtfCompression, SelectedEtfEncodeEvent, SelectedEtfEncodeFailure,
    SelectedEtfEncodeFinishProgress, SelectedEtfEncodeFinishSession, SelectedEtfEncodeOptions,
    SelectedEtfEncodeStream, SelectedEtfEncodedTerm, SelectedEtfMagicSaveCursor,
    SelectedEtfMagicSaveRequest, SelectedEtfMagicSaveStep, SelectedEtfMinorVersion,
    SelectedOwnedEtfEncodeProgress, SelectedOwnedEtfEncodeSession, SelectedOwnedEtfTerm,
};
