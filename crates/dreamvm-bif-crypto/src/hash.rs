//! Digest helpers retained for cryptographic key and certificate operations.
//!
//! OTP `crypto.beam` owns the public one-shot hash and XOF wrappers. The
//! selected private hash NIFs use the streaming digest state; the helpers here
//! serve key, MAC, and certificate code until those producers are cut over.


use std::sync::OnceLock;

use blake2::{Blake2b512, Blake2s256};
use digest::Digest;


use erly_symbols::Atom;
use md4::Md4;
use md5::Md5;
use ring::digest as ring_digest;
use ripemd::Ripemd160;
use sha2::{Sha224, Sha384, Sha512_224, Sha512_256};
use sha3::{Sha3_224, Sha3_256, Sha3_384, Sha3_512, Shake128, Shake256};
use sm3::Sm3;

// ---------------------------------------------------------------------------
// Cached atoms
// ---------------------------------------------------------------------------

pub(crate) fn atom_notsup() -> &'static Atom {
    static ATOM: OnceLock<Atom> = OnceLock::new();
    ATOM.get_or_init(|| Atom::from_utf8(b"notsup").expect("notsup is valid ASCII"))
}

pub(crate) fn atom_badarg() -> &'static Atom {
    static ATOM: OnceLock<Atom> = OnceLock::new();
    ATOM.get_or_init(|| Atom::from_utf8(b"badarg").expect("badarg is valid ASCII"))
}

// ---------------------------------------------------------------------------
// Helper: flatten an iodata() term into a flat byte vector or raise badarg
// ---------------------------------------------------------------------------









/// Compute a fixed-length digest by OTP algorithm-atom name for the
/// ECDSA/RSA plaintext-hash and certificate paths.
///
/// Returns the digest bytes for recognised algorithms, including OTP's
/// default widths for SHAKE128 and SHAKE256, or `None` for an unknown atom.
///
/// Key and certificate callers map `None` to the error class their context
/// requires, including ECDSA's `badarg` for an unknown digest type.
pub(crate) fn digest_fixed(algo: &str, bytes: &[u8]) -> Option<Vec<u8>> {
    let out = match algo {
        // ring-backed SHA-1. The canonical (and only) OTP atom is `sha`; OTP
        // rejects the `sha1` atom with error:badarg "Bad digest type"
        // (`lib/crypto/c_src/hash.c:111`). Callers that take a user-supplied
        // digest atom reject `sha1` before reaching here.
        // OTP: lib/crypto/c_src/hash.c, EVP_sha1 path.
        "sha" => {
            let d = ring_digest::digest(&ring_digest::SHA1_FOR_LEGACY_USE_ONLY, bytes);
            d.as_ref().to_vec()
        }
        // SHA-2 family via sha2 crate (ring only exposes 256 and 512).
        // OTP: lib/crypto/c_src/hash.c, EVP_sha224 path. OTP 24+.
        "sha224" => Sha224::digest(bytes).to_vec(),
        // ring-backed SHA-256.
        // OTP: lib/crypto/c_src/hash.c, EVP_sha256 path.
        "sha256" => {
            let d = ring_digest::digest(&ring_digest::SHA256, bytes);
            d.as_ref().to_vec()
        }
        // SHA-384 via sha2 crate (ring exposes 256/512 only).
        // OTP: lib/crypto/c_src/hash.c, EVP_sha384 path.
        "sha384" => Sha384::digest(bytes).to_vec(),
        // ring-backed SHA-512.
        // OTP: lib/crypto/c_src/hash.c, EVP_sha512 path.
        "sha512" => {
            let d = ring_digest::digest(&ring_digest::SHA512, bytes);
            d.as_ref().to_vec()
        }
        // SHA-512/224 truncation. OTP 24+.
        // OTP: lib/crypto/c_src/hash.c, EVP_sha512_224 path.
        "sha512_224" => Sha512_224::digest(bytes).to_vec(),
        // SHA-512/256 truncation. OTP 24+.
        // OTP: lib/crypto/c_src/hash.c, EVP_sha512_256 path.
        "sha512_256" => Sha512_256::digest(bytes).to_vec(),
        // SHA-3 family via sha3 crate (NIST FIPS 202). OTP 26+.
        // OTP: lib/crypto/c_src/hash.c, EVP_sha3_224 path.
        "sha3_224" => Sha3_224::digest(bytes).to_vec(),
        "sha3_256" => Sha3_256::digest(bytes).to_vec(),
        "sha3_384" => Sha3_384::digest(bytes).to_vec(),
        "sha3_512" => Sha3_512::digest(bytes).to_vec(),
        // RIPEMD-160.
        // OTP: lib/crypto/c_src/hash.c, EVP_ripemd160 path.
        "ripemd160" => Ripemd160::digest(bytes).to_vec(),
        // SM3 (Chinese national standard GM/T 0004-2012). OTP 25+.
        // OTP: lib/crypto/c_src/hash.c, EVP_sm3 path.
        "sm3" => Sm3::digest(bytes).to_vec(),
        // md-5 crate: RustCrypto compatible, same bytes as OpenSSL MD5.
        // OTP: lib/crypto/c_src/hash.c, EVP_md5 path.
        "md5" => Md5::digest(bytes).to_vec(),
        // md4 crate: RustCrypto digest-0.10-compatible MD4 (RFC 1320).
        // OTP: lib/crypto/c_src/hash.c, EVP_md4 path.
        // Deprecated in OTP 24+ but still present in the OTP crypto library.
        "md4" => Md4::digest(bytes).to_vec(),
        // BLAKE2b-512 and BLAKE2s-256.
        // OTP: lib/crypto/src/crypto.erl, -type blake2() :: blake2b | blake2s.
        // OTP 22+: lib/crypto/c_src/hash.c EVP_blake2b512 / EVP_blake2s256.
        // blake2 crate (RustCrypto): Blake2b512 = 64-byte output,
        //   Blake2s256 = 32-byte output (matching OpenSSL EVP defaults).
        "blake2b" => Blake2b512::digest(bytes).to_vec(),
        "blake2s" => Blake2s256::digest(bytes).to_vec(),
        // SHAKE128/256 via crypto:hash/2: OTP 29.0.5 accepts these atoms in
        // hash/2 (not just hash_xof/3) and returns a default-length digest:
        //   crypto:hash(shake128, Data) -> 16 bytes  (= hash_xof(shake128, D, 128))
        //   crypto:hash(shake256, Data) -> 32 bytes  (= hash_xof(shake256, D, 256))
        // OTP source: lib/crypto/c_src/hash.c; OpenSSL EVP_shake128 / EVP_shake256
        // use EVP_DigestFinalXOF with a fixed output length equal to the security
        // parameter when called from the non-XOF path (128-bit / 256-bit).
        // Probed live against OTP 29.0.5 (mise-pinned):
        //   crypto:hash(shake128, <<"abc">>) = <<0x58,0x81,...>> (16 bytes)
        //   crypto:hash(shake256, <<"abc">>) = <<0x48,0x33,...>> (32 bytes)
        // Both are in crypto:supports(hashs) in OTP 29.0.5.
        "shake128" => {
            use sha3::digest::ExtendableOutput;
            use sha3::digest::Update;
            let mut hasher = Shake128::default();
            Update::update(&mut hasher, bytes);
            hasher.finalize_boxed(16).to_vec()
        }
        "shake256" => {
            use sha3::digest::ExtendableOutput;
            use sha3::digest::Update;
            let mut hasher = Shake256::default();
            Update::update(&mut hasher, bytes);
            hasher.finalize_boxed(32).to_vec()
        }
        // Any other unrecognised atom yields None -- the caller decides the class.
        _ => return None,
    };
    Some(out)
}
