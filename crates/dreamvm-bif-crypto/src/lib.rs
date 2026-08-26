//! Native implementations of OTP's `crypto` and `public_key` built-in
//! functions.
//!
//! Supply the native leaves behind OTP's `crypto` and `public_key` modules:
//! hash functions and MACs, random generation, symmetric and AEAD ciphers, key
//! derivation, public-key and post-quantum operations, PEM/DER conversion,
//! certificate helpers, and OS CA-store loading. The pure Erlang halves of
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
//! `public_key:pem_decode/1`, and so on, and the runtime forwards each call to
//! a native C function. This crate fills that native role for a DREAM VM,
//! keyed by the same module, function, and arity triples, so BEAM code that
//! uses `crypto` or `public_key` runs unchanged.
//!
//! The default build is pure safe Rust, backed by `ring` and the RustCrypto
//! family. The optional `c-openssl` Cargo feature adds an OpenSSL backend for
//! the algorithms that have no mature pure-Rust implementation: Ed448, the
//! brainpool and binary elliptic-curve families, DSS/DSA, SRP, and RSA X9.31.
//! See [Runtime stance and features](#runtime-stance-and-features).
//!
//! ## Main entry points
//!
//! - `BIF_REGISTRY`: the default static table of every `crypto:*` and
//!   `public_key:*` entry this crate supplies. The selected stateless
//!   composition uses canonical macro inventory instead.
//! - `BifTable`: the default runtime dispatch table, built from the registry
//!   once per VM and queried by module, function, and arity.
//! - [`ocsp`]: OCSP staple validation mirroring OTP's
//!   `public_key:pkix_ocsp_validate/5`, used by the TLS stack.
//! - [`decode_otp_certificate`] and [`decode_otp_certificate_deep`]: helpers
//!   that decode a DER certificate into OTP record tuples.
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
//! resume. CA-store loading and deep certificate decoding use the same seam
//! because filesystem access and ASN.1 decoding are unbounded at the BIF
//! boundary. OTP keeps modular exponentiation, RSA encrypt/decrypt, ordinary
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
mod cacerts;
mod certificate_result;
mod cipher;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod dispatch;
mod exor;
mod extensions;
mod generate_key;
mod hash;
mod hash_equals;
mod info;
mod mac;
mod mldsa;
mod mlkem;
pub mod ocsp;
mod pbkdf2;
mod pki;
mod pubkey;
mod rand;
mod srp;
mod streaming;
mod supports;
#[cfg(feature = "term-heap-kernel-migration")]
mod trap_resume;

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
pub use pki::{decode_otp_certificate, decode_otp_certificate_deep};

#[cfg(test)]
mod selected_source_guards {
    #[test]
    fn selected_crypto_recipes_replace_legacy_trap_builders() {
        let rows = [
            (include_str!("pbkdf2.rs"), 1_usize, 1_usize),
            (include_str!("generate_key.rs"), 1, 1),
        ];
        for (source, resume_calls, legacy_calls) in rows {
            assert_eq!(
                source.matches("trap_blocking_resume_with(").count(),
                resume_calls
            );
            assert_eq!(source.matches("trap_blocking_with(").count(), legacy_calls);
            assert!(source.contains(
                "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    {\n        dreamvm_resources::native_trap::trap_blocking_with("
            ));
            assert!(source.contains(
                "#[cfg(feature = \"term-heap-kernel-migration\")]\n    {\n        dreamvm_resources::native_trap::trap_blocking_resume_with("
            ));
        }

        let cacerts = include_str!("cacerts.rs");
        assert_eq!(cacerts.matches("trap_blocking_resume_with(").count(), 2);
        assert_eq!(cacerts.matches("trap_blocking_with(").count(), 2);
        assert!(!cacerts.contains("OffHeapTerm"));
        assert!(!cacerts.contains("Arena::current"));
        assert!(!cacerts.contains("copy_into"));
        assert!(cacerts.contains("snapshot_or_lazy_fill"));
        assert!(cacerts.contains("explicit_replace"));

        let certificate = include_str!("certificate_result.rs");
        for rejected in ["PlainTerm", "Answer", "TermLike", "OffHeapTerm"] {
            assert!(
                !certificate.contains(rejected),
                "certificate result must not contain generic or detached term carrier {rejected}"
            );
        }
    }
}
