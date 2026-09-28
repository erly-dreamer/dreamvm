//! Native Rust implementations of the OTP `zstd` module's NIF primitives,
//! backed by libzstd.
//!
//! OTP's `zstd.beam` drives the low-level leaves for compression,
//! decompression, streaming contexts, dictionaries, and frame inspection.
//! The selected provider registers those leaves through the BIF inventory and
//! keeps every argument root and returned term under the process owner.
//!
//! Streaming leaves process one bounded output chunk per call. The four
//! dictionary operations that OTP marks dirty CPU copy their byte and resource
//! sources before entering the cancellable blocking pool. Context resources
//! retain their creating process identity and reject cross-process use.
//!
//! The native codec lives in `backend`. Its necessary libzstd FFI is limited
//! to frame-header decoding, which the safe wrapper does not expose.

mod backend;
mod selected;

#[doc(hidden)]
pub use selected::ZSTD_LEAF_COUNT;

/// Retain the selected Zstd lexical provider in the final binary.
///
/// Referencing an executable callback keeps generated inventory submissions
/// linked into the assembled VM.
#[doc(hidden)]
#[must_use]
pub fn selected_stateless_bif_link_anchor() -> usize {
    let providers = [
        selected::init_compress_nif_selected_shim as *const (),
        selected::get_frame_header_nif_selected_shim as *const (),
    ];
    debug_assert_eq!(ZSTD_LEAF_COUNT, 24);
    core::hint::black_box(providers).len()
}
