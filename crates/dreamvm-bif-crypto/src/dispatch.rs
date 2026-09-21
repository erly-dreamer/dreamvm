//! BIF registry and runtime dispatch table for `dreamvm-bif-crypto`.
//!
//! [`BIF_REGISTRY`] is the static array of native `crypto:*` and
//! `public_key:*` entries owned by this crate.
//! [`BifTable`] is built once at VM startup by walking the registry and
//! indexing entries by MFA (`(module, function, arity)`).
//!
//! Pattern mirrors `dreamvm-bif-lists::dispatch` exactly so the interpreter
//! can hold both registries without a shared trait dependency.

use std::collections::HashMap;

use dreamvm_term::{BifRef, BifResolver, Term};
use erly_symbols::Atom;

use crate::cacerts::{
    bif_cacerts_clear_0_shim, bif_cacerts_get_0_shim, bif_cacerts_load_0_shim,
    bif_cacerts_load_1_shim,
};
use crate::cipher::{
    bif_crypto_final_1_shim, bif_crypto_get_data_1_shim, bif_crypto_init_3_shim,
    bif_crypto_init_4_shim, bif_crypto_one_time_4_shim, bif_crypto_one_time_5_shim,
    bif_crypto_one_time_aead_6_shim, bif_crypto_one_time_aead_7_shim, bif_crypto_update_2_shim,
};
use crate::exor::bif_exor_2_shim;
use crate::generate_key::{
    bif_compute_key_4_shim, bif_generate_key_2_shim, bif_generate_key_3_shim,
};
use crate::hash::{bif_hash_2_shim, bif_hash_xof_3_shim};
use crate::hash_equals::bif_hash_equals_2_shim;
use crate::info::{bif_cipher_info_1_shim, bif_hash_info_1_shim};
use crate::mac::bif_mac_4_shim;
use crate::mlkem::{bif_decapsulate_key_3_shim, bif_encapsulate_key_2_shim};
use crate::pbkdf2::bif_pbkdf2_hmac_5_shim;
use crate::pki::{
    bif_der_decode_2_shim, bif_der_encode_2_shim, bif_pem_decode_1_shim, bif_pem_encode_1_shim,
    bif_pem_entry_decode_1_shim, bif_pem_entry_decode_2_shim, bif_pem_entry_encode_2_shim,
    bif_pem_entry_encode_3_shim, bif_pk_sign_3_shim, bif_pk_sign_4_shim, bif_pk_verify_4_shim,
    bif_pk_verify_5_shim,
};
use crate::pubkey::{
    bif_bytes_to_integer_1_shim, bif_mod_pow_3_shim, bif_private_decrypt_4_shim,
    bif_private_encrypt_4_shim, bif_public_decrypt_4_shim, bif_public_encrypt_4_shim,
    bif_sign_4_shim, bif_sign_5_shim, bif_verify_5_shim, bif_verify_6_shim,
};
use crate::rand::{
    bif_rand_uniform_2_shim, bif_strong_rand_bytes_1_shim, bif_strong_rand_range_1_shim,
};
use crate::streaming::{
    bif_hash_final_1_shim, bif_hash_final_xof_2_shim, bif_hash_init_1_shim, bif_hash_update_2_shim,
};
use crate::supports::{bif_info_fips_0_shim, bif_supports_0_shim, bif_supports_1_shim};

// ---------------------------------------------------------------------------
// BifFn
// ---------------------------------------------------------------------------

/// The BIF function pointer type shared with the runtime dispatch layer.
pub use dreamvm_error::BifFn;

// ---------------------------------------------------------------------------
// Reduction costs
// ---------------------------------------------------------------------------

/// Baseline cost for a one-shot hash BIF.
const CRYPTO_HASH_COST: u32 = 10;

/// Baseline cost for `hash_xof/3` (same as hash/2 for now).
const CRYPTO_HASH_XOF_COST: u32 = 10;

/// Baseline cost for HMAC (two hash passes over the data).
const CRYPTO_MAC_COST: u32 = 20;

/// Baseline cost for `hash_init` (allocates resource).
const CRYPTO_HASH_INIT_COST: u32 = 5;

/// Baseline cost for `hash_update` (clone + hash chunk).
const CRYPTO_HASH_UPDATE_COST: u32 = 10;

/// Baseline cost for `hash_final` (clone + finalize).
const CRYPTO_HASH_FINAL_COST: u32 = 8;

/// Baseline cost for `hash_final_xof` (XOF finalize, output length variable).
const CRYPTO_HASH_FINAL_XOF_COST: u32 = 10;

/// Baseline cost for `strong_rand_bytes`. OS syscall-backed; higher cost.
const CRYPTO_RAND_COST: u32 = 15;

/// Baseline cost for `supports/0` and `supports/1`. Discovery; cheap.
const CRYPTO_SUPPORTS_COST: u32 = 3;

/// Admission cost for `pbkdf2_hmac/5`. OTP-sized small requests run directly;
/// requests above 100 iterations or 64 output bytes park on the bounded
/// blocking-worker pool, so their CPU time no longer monopolizes a scheduler.
const CRYPTO_PBKDF2_HMAC_COST: u32 = 100;

/// Baseline cost for `crypto_init/{3,4}` (state allocation + key schedule).
const CRYPTO_CIPHER_INIT_COST: u32 = 10;

/// Baseline cost for `crypto_update/2` (block cipher operation per chunk).
const CRYPTO_CIPHER_UPDATE_COST: u32 = 15;

/// Baseline cost for `crypto_final/1` (flush; cheap on no-padding path).
const CRYPTO_CIPHER_FINAL_COST: u32 = 8;

/// Baseline cost for reading four scalar cipher-state fields.
const CRYPTO_CIPHER_GET_DATA_COST: u32 = 3;

/// Baseline cost for `crypto_one_time/{4,5}` (init + encrypt/decrypt in one call).
const CRYPTO_ONE_TIME_COST: u32 = 20;

/// Baseline cost for `crypto_one_time_aead/{6,7}` (GCM / ChaCha20-Poly1305 AEAD).
const CRYPTO_ONE_TIME_AEAD_COST: u32 = 30;

/// OTP keeps `mod_exp_nif` direct. This is its baseline descriptor charge, not
/// a proportional model for arbitrary bignum sizes.
const CRYPTO_MOD_POW_COST: u32 = 50;

/// Baseline for OTP-direct RSA encrypt/decrypt.
const CRYPTO_RSA_CRYPT_COST: u32 = 100;

/// Baseline for ordinary OTP-direct sign algorithms, including ML-DSA. OTP's
/// separate heavy entry currently covers only SLH-DSA, which DREAM does not
/// yet implement.
const CRYPTO_SIGN_COST: u32 = 100;

/// Baseline for OTP-direct public-key verification, including ML-DSA.
const CRYPTO_VERIFY_COST: u32 = 80;

/// Admission cost for `generate_key/{2,3}`. OTP keeps curve, DH, ML-KEM, and
/// ML-DSA generation direct, while RSA parks on the bounded blocking pool for
/// its prime search.
const CRYPTO_GENERATE_KEY_COST: u32 = 200;

/// Baseline cost for `exor/2`. Pure byte-level XOR; cost scales linearly with
/// input size but is cheap per byte. Flat charge of 5 matches OTP's reduction
/// accounting for similarly-priced NIF one-shots.
const CRYPTO_EXOR_COST: u32 = 5;

// ---------------------------------------------------------------------------
// public_key:* BIF costs (#pk-1 / #pk-2 / #pk-3)
// ---------------------------------------------------------------------------

/// PEM decode: base64 scan + section-kind mapping; cost scales with input size.
/// Fixed baseline of 20 reductions (proportional cost deferred to perf bar measurement).
const PK_PEM_DECODE_COST: u32 = 20;

/// DER decode: ASN.1 parse of a single entry; moderate cost.
const PK_DER_DECODE_COST: u32 = 50;

/// public_key:verify/4: thin wrapper over crypto:verify/5; same cost class.
const PK_VERIFY_COST: u32 = 80;

/// DER encode: ASN.1 serialise of a single record; same class as decode.
const PK_DER_ENCODE_COST: u32 = 50;

/// PEM encode / pem_entry_encode: base64 + framing; same class as decode.
const PK_PEM_ENCODE_COST: u32 = 80;

/// public_key:sign/3,4: thin wrapper over crypto:sign/4,5; signing cost class.
const PK_SIGN_COST: u32 = 100;

/// public_key:cacerts_get/0 + cacerts_load/0,1: read + PEM-decode the OS trust
/// store (~100+ certs). Fixed baseline; the load itself is one-shot and cached.
const PK_CACERTS_COST: u32 = 50;

/// public_key:cacerts_clear/0: cache drop only; trivial.
const PK_CACERTS_CLEAR_COST: u32 = 5;

// ---------------------------------------------------------------------------
// BifEntry
// ---------------------------------------------------------------------------

/// A single native BIF registration entry.
pub struct BifEntry {
    /// The Erlang module (`"crypto"`).
    pub module: &'static str,
    /// The function name.
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost charged to the calling process.
    pub cost: u32,
    /// The BIF body function pointer (via per-arity shim).
    pub func: BifFn,
}

// ---------------------------------------------------------------------------
// BIF_REGISTRY
// ---------------------------------------------------------------------------

/// Native `crypto:*` and `public_key:*` entries supplied by this crate.
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "crypto",
        function: "hash",
        arity: 2,
        cost: CRYPTO_HASH_COST,
        func: bif_hash_2_shim,
    },
    BifEntry {
        module: "crypto",
        function: "hash_xof",
        arity: 3,
        cost: CRYPTO_HASH_XOF_COST,
        func: bif_hash_xof_3_shim,
    },
    BifEntry {
        module: "crypto",
        function: "mac",
        arity: 4,
        cost: CRYPTO_MAC_COST,
        func: bif_mac_4_shim,
    },
    // crypto:hash_equals/2 -- constant-time compare of two equal-length
    // binaries. Plug.Crypto / Phoenix.Token verify recomputed MACs with this.
    BifEntry {
        module: "crypto",
        function: "hash_equals",
        arity: 2,
        cost: CRYPTO_HASH_COST,
        func: bif_hash_equals_2_shim,
    },
    BifEntry {
        module: "crypto",
        function: "strong_rand_bytes",
        arity: 1,
        cost: CRYPTO_RAND_COST,
        func: bif_strong_rand_bytes_1_shim,
    },
    // crypto:strong_rand_range/1 -- uniform random in [0, N).
    // New in OTP 29 as the recommended replacement for rand_uniform/2.
    // OTP source: lib/crypto/src/crypto.erl:strong_rand_range/1.
    BifEntry {
        module: "crypto",
        function: "strong_rand_range",
        arity: 1,
        cost: CRYPTO_RAND_COST,
        func: bif_strong_rand_range_1_shim,
    },
    // crypto:rand_uniform/2 -- deprecated since OTP 29 but still exported.
    // Used by SSH key exchange and older crypto code.
    // OTP source: lib/crypto/src/crypto.erl:rand_uniform/2.
    BifEntry {
        module: "crypto",
        function: "rand_uniform",
        arity: 2,
        cost: CRYPTO_RAND_COST,
        func: bif_rand_uniform_2_shim,
    },
    // crypto:supports/0 + supports/1 -- TLS-1.3 discovery surface.
    // Required by ssl:versions/0 which Bandit invokes during HTTPS
    // endpoint setup. See `supports.rs` for the TLS-1.3 gate atoms.
    BifEntry {
        module: "crypto",
        function: "supports",
        arity: 0,
        cost: CRYPTO_SUPPORTS_COST,
        func: bif_supports_0_shim,
    },
    BifEntry {
        module: "crypto",
        function: "supports",
        arity: 1,
        cost: CRYPTO_SUPPORTS_COST,
        func: bif_supports_1_shim,
    },
    // crypto:info_fips/0 -- FIPS-mode probe. NIF stub in OTP; DREAM has no
    // FIPS provider so it answers `not_supported`. Required by
    // ssh_transport:default_algorithms/0 at ssh:start/1.
    BifEntry {
        module: "crypto",
        function: "info_fips",
        arity: 0,
        cost: CRYPTO_SUPPORTS_COST,
        func: bif_info_fips_0_shim,
    },
    // crypto:cipher_info/1 -- algorithm metadata map (type, mode, prop_aead,
    // key_length, iv_length, block_size). OTP source: api_ng.c:cipher_info_nif.
    BifEntry {
        module: "crypto",
        function: "cipher_info",
        arity: 1,
        cost: CRYPTO_SUPPORTS_COST,
        func: bif_cipher_info_1_shim,
    },
    // crypto:hash_info/1 -- hash algorithm metadata map (size, type, block_size).
    // OTP source: hash.c:hash_info_nif.
    BifEntry {
        module: "crypto",
        function: "hash_info",
        arity: 1,
        cost: CRYPTO_SUPPORTS_COST,
        func: bif_hash_info_1_shim,
    },
    BifEntry {
        module: "crypto",
        function: "pbkdf2_hmac",
        arity: 5,
        cost: CRYPTO_PBKDF2_HMAC_COST,
        func: bif_pbkdf2_hmac_5_shim,
    },
    // ---------------------------------------------------------------------------
    // v0.6 streaming cipher API (OTP 22+; replaces deprecated block_encrypt/decrypt)
    // ---------------------------------------------------------------------------
    BifEntry {
        module: "crypto",
        function: "crypto_init",
        arity: 3,
        cost: CRYPTO_CIPHER_INIT_COST,
        func: bif_crypto_init_3_shim,
    },
    BifEntry {
        module: "crypto",
        function: "crypto_init",
        arity: 4,
        cost: CRYPTO_CIPHER_INIT_COST,
        func: bif_crypto_init_4_shim,
    },
    BifEntry {
        module: "crypto",
        function: "crypto_update",
        arity: 2,
        cost: CRYPTO_CIPHER_UPDATE_COST,
        func: bif_crypto_update_2_shim,
    },
    BifEntry {
        module: "crypto",
        function: "crypto_final",
        arity: 1,
        cost: CRYPTO_CIPHER_FINAL_COST,
        func: bif_crypto_final_1_shim,
    },
    BifEntry {
        module: "crypto",
        function: "crypto_get_data",
        arity: 1,
        cost: CRYPTO_CIPHER_GET_DATA_COST,
        func: bif_crypto_get_data_1_shim,
    },
    BifEntry {
        module: "crypto",
        function: "crypto_one_time",
        arity: 4,
        cost: CRYPTO_ONE_TIME_COST,
        func: bif_crypto_one_time_4_shim,
    },
    BifEntry {
        module: "crypto",
        function: "crypto_one_time",
        arity: 5,
        cost: CRYPTO_ONE_TIME_COST,
        func: bif_crypto_one_time_5_shim,
    },
    BifEntry {
        module: "crypto",
        function: "crypto_one_time_aead",
        arity: 6,
        cost: CRYPTO_ONE_TIME_AEAD_COST,
        func: bif_crypto_one_time_aead_6_shim,
    },
    BifEntry {
        module: "crypto",
        function: "crypto_one_time_aead",
        arity: 7,
        cost: CRYPTO_ONE_TIME_AEAD_COST,
        func: bif_crypto_one_time_aead_7_shim,
    },
    // ---------------------------------------------------------------------------
    // v0.6 public-key BIFs
    // ---------------------------------------------------------------------------
    BifEntry {
        module: "crypto",
        function: "mod_pow",
        arity: 3,
        cost: CRYPTO_MOD_POW_COST,
        func: bif_mod_pow_3_shim,
    },
    // crypto:bytes_to_integer/1 -- big-endian unsigned integer from a binary.
    // Pure Erlang helper in OTP; DREAM serves the crypto surface as BIFs.
    // Required by ssh_transport:compute_key/4 (the ECDH kex shared secret).
    BifEntry {
        module: "crypto",
        function: "bytes_to_integer",
        arity: 1,
        cost: CRYPTO_MOD_POW_COST,
        func: bif_bytes_to_integer_1_shim,
    },
    BifEntry {
        module: "crypto",
        function: "public_encrypt",
        arity: 4,
        cost: CRYPTO_RSA_CRYPT_COST,
        func: bif_public_encrypt_4_shim,
    },
    BifEntry {
        module: "crypto",
        function: "private_decrypt",
        arity: 4,
        cost: CRYPTO_RSA_CRYPT_COST,
        func: bif_private_decrypt_4_shim,
    },
    // crypto:private_encrypt/4 + public_decrypt/4 -- the RSA legacy pair
    // (sign-with-private-key / recover-with-public-key, PKCS#1 v1.5 block type 1).
    // OTP source: lib/crypto/src/crypto.erl:private_encrypt/4, public_decrypt/4.
    BifEntry {
        module: "crypto",
        function: "private_encrypt",
        arity: 4,
        cost: CRYPTO_RSA_CRYPT_COST,
        func: bif_private_encrypt_4_shim,
    },
    BifEntry {
        module: "crypto",
        function: "public_decrypt",
        arity: 4,
        cost: CRYPTO_RSA_CRYPT_COST,
        func: bif_public_decrypt_4_shim,
    },
    BifEntry {
        module: "crypto",
        function: "sign",
        arity: 4,
        cost: CRYPTO_SIGN_COST,
        func: bif_sign_4_shim,
    },
    BifEntry {
        module: "crypto",
        function: "verify",
        arity: 5,
        cost: CRYPTO_VERIFY_COST,
        func: bif_verify_5_shim,
    },
    // crypto:sign/5 + verify/6 -- RSA padding options (PKCS#1 v1.5 + PSS).
    // OTP source: lib/crypto/src/crypto.erl:sign/5, verify/6.
    BifEntry {
        module: "crypto",
        function: "sign",
        arity: 5,
        cost: CRYPTO_SIGN_COST,
        func: bif_sign_5_shim,
    },
    BifEntry {
        module: "crypto",
        function: "verify",
        arity: 6,
        cost: CRYPTO_VERIFY_COST,
        func: bif_verify_6_shim,
    },
    // ---------------------------------------------------------------------------
    // v0.6 key generation: crypto:generate_key/{2,3}
    // OTP source: lib/crypto/src/crypto.erl:generate_key/{2,3}
    // Types: ecdh (secp256r1/secp384r1), rsa, dh.
    // ---------------------------------------------------------------------------
    BifEntry {
        module: "crypto",
        function: "generate_key",
        arity: 2,
        cost: CRYPTO_GENERATE_KEY_COST,
        func: bif_generate_key_2_shim,
    },
    BifEntry {
        module: "crypto",
        function: "generate_key",
        arity: 3,
        cost: CRYPTO_GENERATE_KEY_COST,
        func: bif_generate_key_3_shim,
    },
    // crypto:compute_key/4 -- ECDH shared-secret derivation (x25519 + NIST curves).
    // OTP source: lib/crypto/src/crypto.erl:compute_key/4.
    BifEntry {
        module: "crypto",
        function: "compute_key",
        arity: 4,
        cost: CRYPTO_GENERATE_KEY_COST,
        func: bif_compute_key_4_shim,
    },
    // ---------------------------------------------------------------------------
    // ML-KEM (FIPS 203 post-quantum KEM): encapsulate_key/2 + decapsulate_key/3.
    // generate_key(mlkem*, []) is served by the generate_key/{2,3} entries above
    // (dispatched to crate::mlkem). OTP source: lib/crypto/src/crypto.erl:
    // encapsulate_key/2, decapsulate_key/3. OTP registers all three underlying
    // EVP NIF entries with flags 0, so these are deliberately direct rather
    // than blocking traps.
    // ---------------------------------------------------------------------------
    BifEntry {
        module: "crypto",
        function: "encapsulate_key",
        arity: 2,
        cost: CRYPTO_GENERATE_KEY_COST,
        func: bif_encapsulate_key_2_shim,
    },
    BifEntry {
        module: "crypto",
        function: "decapsulate_key",
        arity: 3,
        cost: CRYPTO_GENERATE_KEY_COST,
        func: bif_decapsulate_key_3_shim,
    },
    // ---------------------------------------------------------------------------
    // #pk-1: public_key:pem_decode/1
    // ---------------------------------------------------------------------------
    BifEntry {
        module: "public_key",
        function: "pem_decode",
        arity: 1,
        cost: PK_PEM_DECODE_COST,
        func: bif_pem_decode_1_shim,
    },
    // ---------------------------------------------------------------------------
    // #pk-1/#pk-2: public_key:pem_entry_decode/1,2
    // ---------------------------------------------------------------------------
    BifEntry {
        module: "public_key",
        function: "pem_entry_decode",
        arity: 1,
        cost: PK_DER_DECODE_COST,
        func: bif_pem_entry_decode_1_shim,
    },
    BifEntry {
        module: "public_key",
        function: "pem_entry_decode",
        arity: 2,
        cost: PK_DER_DECODE_COST,
        func: bif_pem_entry_decode_2_shim,
    },
    // ---------------------------------------------------------------------------
    // #pk-2: public_key:der_decode/2
    // ---------------------------------------------------------------------------
    BifEntry {
        module: "public_key",
        function: "der_decode",
        arity: 2,
        cost: PK_DER_DECODE_COST,
        func: bif_der_decode_2_shim,
    },
    // ---------------------------------------------------------------------------
    // #pk-3: public_key:verify/4 + verify/5.
    // OTP: public_key:verify/4 delegates to verify/5 with empty options.
    // verify/5 forwards to crypto:verify/6 with the caller-supplied options
    // (e.g. [{rsa_padding, rsa_pkcs1_pss_padding}]).
    // ---------------------------------------------------------------------------
    BifEntry {
        module: "public_key",
        function: "verify",
        arity: 4,
        cost: PK_VERIFY_COST,
        func: bif_pk_verify_4_shim,
    },
    BifEntry {
        module: "public_key",
        function: "verify",
        arity: 5,
        cost: PK_VERIFY_COST,
        func: bif_pk_verify_5_shim,
    },
    // ---------------------------------------------------------------------------
    // public_key:der_encode/2 -- the inverse of der_decode/2.
    // ---------------------------------------------------------------------------
    BifEntry {
        module: "public_key",
        function: "der_encode",
        arity: 2,
        cost: PK_DER_ENCODE_COST,
        func: bif_der_encode_2_shim,
    },
    // ---------------------------------------------------------------------------
    // public_key:pem_entry_encode/2,3 + pem_encode/1 -- PEM/DER serialise.
    // ---------------------------------------------------------------------------
    BifEntry {
        module: "public_key",
        function: "pem_entry_encode",
        arity: 2,
        cost: PK_PEM_ENCODE_COST,
        func: bif_pem_entry_encode_2_shim,
    },
    BifEntry {
        module: "public_key",
        function: "pem_entry_encode",
        arity: 3,
        cost: PK_PEM_ENCODE_COST,
        func: bif_pem_entry_encode_3_shim,
    },
    BifEntry {
        module: "public_key",
        function: "pem_encode",
        arity: 1,
        cost: PK_PEM_ENCODE_COST,
        func: bif_pem_encode_1_shim,
    },
    // ---------------------------------------------------------------------------
    // public_key:cacerts_get/0 + cacerts_load/0,1 + cacerts_clear/0 --
    // the OS trust store. Backs `ssl`'s `{cacerts, public_key:cacerts_get()}`.
    // OTP: lib/public_key/src/pubkey_os_cacerts.erl.
    // ---------------------------------------------------------------------------
    BifEntry {
        module: "public_key",
        function: "cacerts_get",
        arity: 0,
        cost: PK_CACERTS_COST,
        func: bif_cacerts_get_0_shim,
    },
    BifEntry {
        module: "public_key",
        function: "cacerts_load",
        arity: 0,
        cost: PK_CACERTS_COST,
        func: bif_cacerts_load_0_shim,
    },
    BifEntry {
        module: "public_key",
        function: "cacerts_load",
        arity: 1,
        cost: PK_CACERTS_COST,
        func: bif_cacerts_load_1_shim,
    },
    BifEntry {
        module: "public_key",
        function: "cacerts_clear",
        arity: 0,
        cost: PK_CACERTS_CLEAR_COST,
        func: bif_cacerts_clear_0_shim,
    },
    // ---------------------------------------------------------------------------
    // public_key:sign/3,4 -- digest-and-delegate over crypto:sign/4,5.
    // ---------------------------------------------------------------------------
    BifEntry {
        module: "public_key",
        function: "sign",
        arity: 3,
        cost: PK_SIGN_COST,
        func: bif_pk_sign_3_shim,
    },
    BifEntry {
        module: "public_key",
        function: "sign",
        arity: 4,
        cost: PK_SIGN_COST,
        func: bif_pk_sign_4_shim,
    },
    // ---------------------------------------------------------------------------
    // crypto:exor/2 -- pairwise XOR of two equal-length binaries.
    // Used by WebSocket mask handling (RFC 6455 §5.3) and custom crypto wrapping.
    // OTP source: lib/crypto/c_src/math.c:do_exor
    // ---------------------------------------------------------------------------
    BifEntry {
        module: "crypto",
        function: "exor",
        arity: 2,
        cost: CRYPTO_EXOR_COST,
        func: bif_exor_2_shim,
    },
];

/// Streaming hash NIF leaves reachable only from `crypto.beam`'s local stubs.
///
/// Keeping these rows separate from [`BIF_REGISTRY`] prevents the aggregate
/// facade from publishing OTP's private implementation MFAs as ordinary BIFs.
/// The public `crypto:hash_*` wrappers remain bytecode and enter these leaves
/// through `NifStartBifIntercept`.
pub static PRIVATE_NIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "crypto",
        function: "hash_init_nif",
        arity: 1,
        cost: CRYPTO_HASH_INIT_COST,
        func: bif_hash_init_1_shim,
    },
    BifEntry {
        module: "crypto",
        function: "hash_update_nif",
        arity: 2,
        cost: CRYPTO_HASH_UPDATE_COST,
        func: bif_hash_update_2_shim,
    },
    BifEntry {
        module: "crypto",
        function: "hash_final_nif",
        arity: 1,
        cost: CRYPTO_HASH_FINAL_COST,
        func: bif_hash_final_1_shim,
    },
    BifEntry {
        module: "crypto",
        function: "hash_final_xof_nif",
        arity: 2,
        cost: CRYPTO_HASH_FINAL_XOF_COST,
        func: bif_hash_final_xof_2_shim,
    },
];

// ---------------------------------------------------------------------------
// BifTable
// ---------------------------------------------------------------------------

/// The runtime BIF dispatch table for `crypto:*`.
///
/// Built once at VM startup from [`BIF_REGISTRY`]. Maps MFA triples to
/// [`BifRef`] handles.
pub struct BifTable {
    by_mfa: HashMap<(String, String, u32), BifRef>,
}

impl BifTable {
    /// Build the dispatch table from [`BIF_REGISTRY`].
    ///
    /// # Panics
    ///
    /// Panics in debug builds if the same module/function/arity appears twice in
    /// the registry.
    pub fn new() -> Self {
        let mut by_mfa = HashMap::with_capacity(BIF_REGISTRY.len());
        for (idx, entry) in BIF_REGISTRY.iter().enumerate() {
            let key = (
                entry.module.to_string(),
                entry.function.to_string(),
                entry.arity,
            );
            let bif_ref = BifRef::new(idx as u32);
            let existing = by_mfa.insert(key, bif_ref);
            debug_assert!(
                existing.is_none(),
                "duplicate crypto BIF registration for {}:{}/{} at index {idx}",
                entry.module,
                entry.function,
                entry.arity,
            );
        }
        Self { by_mfa }
    }

    /// Look up a BIF by MFA.
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<BifRef> {
        let key = (module.to_string(), function.to_string(), arity);
        self.by_mfa.get(&key).copied()
    }

    /// Retrieve the `BifEntry` for a resolved [`BifRef`].
    pub fn entry(&self, bif: BifRef) -> Option<&'static BifEntry> {
        BIF_REGISTRY.get(bif.index() as usize)
    }

    /// Dispatch a BIF call by [`BifRef`].
    ///
    /// # Panics
    ///
    /// Panics if `bif` was not produced by this table (index out of range).
    ///
    /// # Errors
    ///
    /// Returns the [`Exception`](dreamvm_error::Exception) the BIF body raised.
    /// Across this table that is `error:badarg` for a malformed argument,
    /// `error:notsup` for an algorithm the build does not carry, and
    /// `error:low_entropy` when the OS CSPRNG fails.
    pub fn dispatch(
        &self,
        bif: BifRef,
        args: &[Term],
    ) -> Result<dreamvm_error::NativeOutcome, dreamvm_error::Exception> {
        let entry = BIF_REGISTRY.get(bif.index() as usize).unwrap_or_else(|| {
            panic!(
                "BifRef({}) out of range (crypto registry len {})",
                bif.index(),
                BIF_REGISTRY.len()
            )
        });
        match (entry.func)(args) {
            dreamvm_error::NativeOutcome::Except(e) => Err(e),
            other => Ok(other),
        }
    }
}

impl Default for BifTable {
    fn default() -> Self {
        Self::new()
    }
}

impl BifResolver for BifTable {
    fn resolve_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        self.lookup(module.as_str(), function.as_str(), arity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The new `public_key` encode/sign BIFs must be registered and resolvable
    /// through the dispatch table (the registration contract, alongside the
    /// debug-assert that catches duplicate MFAs at table build).
    #[test]
    fn public_key_encode_sign_bifs_are_registered() {
        let table = BifTable::new();
        for (func, arity) in [
            ("der_encode", 2),
            ("pem_entry_encode", 2),
            ("pem_entry_encode", 3),
            ("pem_encode", 1),
            ("sign", 3),
            ("sign", 4),
            ("verify", 5),
        ] {
            assert!(
                table.lookup("public_key", func, arity).is_some(),
                "public_key:{func}/{arity} must resolve"
            );
        }
    }
}
