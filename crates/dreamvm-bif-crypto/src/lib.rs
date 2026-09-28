//! Native implementations of OTP's `crypto` and `public_key` built-in
//! functions.
//!
//! Supply the native leaves behind OTP's `crypto` and `public_key` modules:
//! hash functions and MACs, random generation, symmetric and AEAD ciphers, key
//! derivation, public-key and post-quantum operations, DER conversion,
//! and certificate helpers. The pure Erlang halves of
//! OTP's `crypto` and `public_key` modules remain part of the implementation;
//! this crate fills the native role those modules normally delegate to OpenSSL
//! NIFs.
//!
//! ```no_run
//! # #[cfg(not(feature = "term-heap-kernel-migration"))]
//! # {
//! use dreamvm_bif_crypto::BifTable;
//!
//! // Built once when a VM starts; the interpreter resolves every `crypto:*`
//! // and `public_key:*` call through this table.
//! let table = BifTable::new();
//! let hash = table.lookup("crypto", "hash", 2).expect("hash/2 registered");
//! assert!(table.entry(hash).is_some());
//! # }
//! ```
//!
//! ## Background: the crypto BIFs and the backend split
//!
//! On OTP, `crypto` is a NIF application backed by OpenSSL. Erlang, Elixir,
//! and Gleam code calls `crypto:hash(sha, Data)`, `crypto:strong_rand_bytes/1`,
//! `public_key:der_decode/2`, and so on. OTP BEAM wrappers call native NIF
//! leaves for the work they cannot perform themselves. This crate supplies
//! those leaves for a DREAM VM so BEAM code can keep the OTP wrapper behavior.
//!
//! The default build is pure safe Rust, backed by `ring` and the RustCrypto
//! family. The optional `c-openssl` Cargo feature adds an OpenSSL backend for
//! the algorithms that have no mature pure-Rust implementation: Ed448, the
//! brainpool and binary elliptic-curve families, DSS/DSA, SRP, and RSA X9.31.
//! See [Runtime stance and features](#runtime-stance-and-features).
//!
//! ## Main entry points
//!
//! - `BIF_REGISTRY`: the default static table of ordinary `crypto:*` and
//!   `public_key:*` native entries.
//! - `BifTable`: the default runtime dispatch table, built from the registry
//!   once per VM and queried by module, function, and arity.
//! - [`ocsp`]: OCSP staple validation mirroring OTP's
//!   `public_key:pkix_ocsp_validate/5`, used by the TLS stack.
//! - `decode_otp_certificate_deep_etf`: render the deep OTP certificate
//!   callback argument from DER in the selected runtime.
//!
//! ## Related crates
//!
//! `dreamvm-bif-erlang` holds the `erlang:*` BIF family and follows the same
//! registry and dispatch shape. The VM runtime (`dreamvm-node`) and the
//! embedding facade (`dreamvm-native`) consume the active stateless inventory
//! at startup; the TLS stack (`dreamvm-bif-ssl`) consumes the [`ocsp`] validator.
//!
//! ## Runtime stance and features
//!
//! Most bounded work here is synchronous CPU computation charged through
//! reduction costs. PBKDF2 follows OTP's own scheduling threshold, and RSA key
//! generation always uses the shared bounded blocking-trap seam just as OTP
//! always schedules it as dirty CPU work. Both build result terms only after
//! resume. OTP keeps modular exponentiation, RSA encrypt/decrypt, ordinary
//! signing, verification, and every ML-KEM/ML-DSA operation direct; DREAM does
//! the same instead of adding worker handoff to calls OTP leaves on an ordinary
//! scheduler. ML-DSA is not OTP's heavy signing case: that separate entry is
//! selected only for SLH-DSA. The crate owns no async runtime of its own.
//!
//! The crate forbids unsafe Rust. The default build links no C and needs no C
//! toolchain: every algorithm it advertises is backed by `ring` or a
//! RustCrypto crate. The optional `c-openssl` feature turns on an additive
//! OpenSSL backend for the exotic tail named above. It is purely additive:
//! default builds keep their pure-Rust behaviour, and feature builds only fill
//! sites that return `notsup` in the default build. Algorithms with no backend
//! in the current build return `notsup` and are omitted from
//! `crypto:supports/0,1`, so the capability surface never advertises an
//! algorithm it cannot execute.
//! `crypto:hash_info/1` and `crypto:cipher_info/1` cover that same advertised
//! hash and cipher inventory. Their fixed map shapes and values match the
//! pinned OTP build in both the default and `c-openssl` feature shapes; the
//! optional backend does not widen these two metadata categories.
//!
//! Error class, argument validation order, encoded key and record shapes, and
//! `crypto:supports/*` output are BEAM-visible contracts preserved against the
//! pinned OTP release.

mod backend;
mod certificate_result;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod cipher;
#[cfg(feature = "term-heap-kernel-migration")]
mod cipher_selected;
mod der;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod dispatch;
#[cfg(feature = "term-heap-kernel-migration")]
mod exor;
mod extensions;
#[cfg(feature = "term-heap-kernel-migration")]
mod generate_key;
mod hash;
#[cfg(feature = "term-heap-kernel-migration")]
mod hash_equals;
#[cfg(feature = "term-heap-kernel-migration")]
mod info;
#[cfg(feature = "term-heap-kernel-migration")]
mod info_fips;
#[cfg(feature = "term-heap-kernel-migration")]
mod mac;
mod mldsa;
#[cfg(feature = "term-heap-kernel-migration")]
mod mlkem;
#[cfg(feature = "term-heap-kernel-migration")]
mod mod_exp_selected;
pub mod ocsp;
#[cfg(feature = "term-heap-kernel-migration")]
mod pbkdf2;
#[cfg(feature = "term-heap-kernel-migration")]
mod pkey_selected;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod pki;
#[cfg(feature = "term-heap-kernel-migration")]
mod pki_selected;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod pubkey;
#[cfg(feature = "term-heap-kernel-migration")]
mod rand_selected;
#[cfg(feature = "term-heap-kernel-migration")]
mod rsa_crypt_selected;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod srp;
mod streaming;
#[cfg(feature = "term-heap-kernel-migration")]
mod streaming_selected;
#[cfg(feature = "term-heap-kernel-migration")]
mod supports;
#[cfg(feature = "term-heap-kernel-migration")]
mod trap_resume;

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use pki::{decode_otp_certificate, decode_otp_certificate_deep};
#[cfg(feature = "term-heap-kernel-migration")]
pub use pki_selected::decode_otp_certificate_deep_etf;

/// Retain the selected lexical streaming-hash NIF provider in the final binary.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use]
pub fn selected_stateless_bif_link_anchor() -> usize {
    let providers = [
        cipher_selected::bif_ng_crypto_init_nif_4_selected_shim as *const (),
        cipher_selected::bif_ng_crypto_update_nif_2_selected_shim as *const (),
        cipher_selected::bif_ng_crypto_final_nif_1_selected_shim as *const (),
        cipher_selected::bif_ng_crypto_get_data_nif_1_selected_shim as *const (),
        cipher_selected::bif_ng_crypto_one_time_nif_5_selected_shim as *const (),
        cipher_selected::bif_aead_cipher_nif_7_selected_shim as *const (),
        cipher_selected::bif_aead_cipher_init_nif_4_selected_shim as *const (),
        cipher_selected::bif_aead_cipher_nif_4_selected_shim as *const (),
        streaming_selected::bif_hash_nif_2_selected_shim as *const (),
        streaming_selected::bif_hash_init_nif_1_selected_shim as *const (),
        streaming_selected::bif_hash_update_nif_2_selected_shim as *const (),
        streaming_selected::bif_hash_final_nif_1_selected_shim as *const (),
        streaming_selected::bif_hash_final_xof_nif_2_selected_shim as *const (),
        hash_equals::bif_hash_equals_nif_2_selected_shim as *const (),
        exor::bif_do_exor_2_selected_shim as *const (),
        info_fips::bif_info_fips_0_selected_shim as *const (),
        info_fips::bif_enable_fips_mode_nif_1_selected_shim as *const (),
        info::bif_cipher_info_nif_1_selected_shim as *const (),
        info::bif_hash_info_1_selected_shim as *const (),
        rand_selected::bif_strong_rand_bytes_nif_1_selected_shim as *const (),
        rand_selected::bif_strong_rand_range_nif_1_selected_shim as *const (),
        rand_selected::bif_rand_uniform_nif_2_selected_shim as *const (),
        supports::bif_hash_algorithms_0_selected_shim as *const (),
        supports::bif_pubkey_algorithms_0_selected_shim as *const (),
        supports::bif_cipher_algorithms_0_selected_shim as *const (),
        supports::bif_kem_algorithms_nif_0_selected_shim as *const (),
        supports::bif_mac_algorithms_0_selected_shim as *const (),
        supports::bif_curve_algorithms_0_selected_shim as *const (),
        supports::bif_rsa_opts_algorithms_0_selected_shim as *const (),
        mod_exp_selected::bif_mod_exp_nif_4_selected_shim as *const (),
        pbkdf2::bif_pbkdf2_hmac_nif_5_selected_shim as *const (),
        mac::bif_mac_nif_4_selected_shim as *const (),
        generate_key::bif_rsa_generate_key_nif_2_selected_shim as *const (),
        generate_key::bif_dh_generate_key_nif_4_selected_shim as *const (),
        generate_key::bif_dh_compute_key_nif_3_selected_shim as *const (),
        generate_key::bif_ec_generate_key_nif_2_selected_shim as *const (),
        generate_key::bif_ecdh_compute_key_nif_3_selected_shim as *const (),
        generate_key::bif_evp_generate_key_nif_2_selected_shim as *const (),
        generate_key::bif_evp_compute_key_nif_3_selected_shim as *const (),
        mlkem::bif_encapsulate_key_nif_2_selected_shim as *const (),
        mlkem::bif_decapsulate_key_nif_3_selected_shim as *const (),
        pkey_selected::bif_pkey_sign_nif_5_selected_shim as *const (),
        pkey_selected::bif_pkey_verify_nif_6_selected_shim as *const (),
        rsa_crypt_selected::bif_pkey_crypt_nif_6_selected_shim as *const (),
    ];
    core::hint::black_box(providers).len()
}
