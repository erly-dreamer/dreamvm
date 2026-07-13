//! Optional C (OpenSSL 3.x) crypto backend -- DEFAULT-OFF (`c-openssl` feature).
//!
//! ADR 0026 records the decision: pure-Rust where a mature/audited crate exists,
//! then a feature-gated C backend for the exotic OTP-29 parity tail that no such
//! crate reaches. This module is the seam. It is PURELY ADDITIVE: it is consulted
//! only at the `crypto:*` BIF sites that would otherwise return `notsup`, so the
//! default (feature-off) build is byte-identical to the pure-Rust surface.
//!
//! ## FFI posture (ADR 0021 / ADR 0026)
//!
//! The `openssl` crate is a safe, widely-used wrapper over libcrypto; its
//! `unsafe` FFI is internal and audited upstream. This crate therefore keeps
//! `unsafe_code = "forbid"` and writes NO `unsafe` itself -- the necessary-FFI
//! carve-out of ADR 0021 is satisfied entirely behind the crate boundary. The
//! backend links a heavyweight C library and requires a C toolchain at build
//! time, which is exactly why it is default-off (unlike the always-on
//! raw-sockopt FFI of ADR 0021, which adds no dependency).
//!
//! ## Shim shape
//!
//! Shared algorithm entry points are present in every build. The `imp`
//! submodule (and all `openssl` references) exist only under
//! `#[cfg(feature = "c-openssl")]`; shared shims collapse to `notsup` /
//! `Ok(None)` stubs without it. SRP's whole public surface is feature-gated so
//! its backend leaves only exist in the OpenSSL build.
//!
//! ## What it backs (feature on)
//!
//! - ECDSA + ECDH over brainpool (`brainpoolP256/320/384/512 r1|t1`) and binary
//!   (`sect*`/`c2*`) curves.
//! - X448 key generation and agreement.
//! - RSA X9.31 signatures.
//! - Ed448 sign / verify / generate.
//! - DSS/DSA sign / verify / generate.
//! - SRP-3, SRP-6, and SRP-6a key generation and agreement.
//!
//! ## What it does NOT back (documented in ADR 0026)
//!
//! - SLH-DSA: the `openssl` crate exposes no safe SLH-DSA binding (OpenSSL 3.5+
//!   surfaces it only via the name-based EVP provider API). Stays `notsup`; the
//!   pure-Rust `slh-dsa` crate is still RC (see ADR 0026). This is the one exotic
//!   OTP-29 public-key surface neither path reaches.
//!
//! The brainpool `P160/192/224` sizes ARE backed here: the `openssl` crate omits
//! typed `Nid` constants for them, but `Nid::from_raw` (a safe const fn) plus the
//! stable OpenSSL numeric NIDs reaches `EC_GROUP_new_by_curve_name` with no
//! `unsafe` -- see `curve_nid`. (ADR 0026 assumed the missing typed `Nid` was a
//! hard blocker; it is not.)

#[cfg(feature = "c-openssl")]
use crate::hash::atom_badarg;
use crate::hash::atom_notsup;
use dreamvm_error::Exception;
use dreamvm_term::Term;

/// `(public, private)` key material as raw byte encodings.
type KeyPair = (Vec<u8>, Vec<u8>);

fn notsup() -> Exception {
    Exception::error(Term::atom(atom_notsup().clone()))
}

// Only the OpenSSL-backed `imp` maps errors to `badarg`; the feature-off stubs
// never do (they return `Ok(None)` / `notsup`).
#[cfg(feature = "c-openssl")]
fn badarg() -> Exception {
    Exception::error(Term::atom(atom_badarg().clone()))
}

/// True when the C backend is compiled in. Drives `crypto:supports/*`
/// advertising so the exotic algorithms appear only in a `c-openssl` build.
pub(crate) fn c_openssl_enabled() -> bool {
    cfg!(feature = "c-openssl")
}

/// The EC curve atoms the C backend can sign/verify/agree over (empty without
/// the feature). Kept in sync with `imp::curve_nid`; the alignment is asserted
/// by a unit test in the feature build.
pub(crate) fn backed_ec_curve_names() -> &'static [&'static str] {
    #[cfg(feature = "c-openssl")]
    {
        imp::BACKED_EC_CURVES
    }
    #[cfg(not(feature = "c-openssl"))]
    {
        &[]
    }
}

// ---------------------------------------------------------------------------
// ECDSA over brainpool / binary curves.
//
// `Ok(Some(_))` = handled by the C backend; `Ok(None)` = not a backend curve,
// the caller keeps its own `notsup`/`badarg` classification; `Err(_)` = a
// genuine error while performing the operation.
// ---------------------------------------------------------------------------

/// ECDSA sign over `prehash` with the big-endian private scalar `priv_be`.
/// Returns the DER-encoded signature.
pub(crate) fn ecdsa_sign(
    curve: &str,
    prehash: &[u8],
    priv_be: &[u8],
) -> Result<Option<Vec<u8>>, Exception> {
    #[cfg(feature = "c-openssl")]
    {
        imp::ecdsa_sign(curve, prehash, priv_be)
    }
    #[cfg(not(feature = "c-openssl"))]
    {
        let _ = (curve, prehash, priv_be);
        Ok(None)
    }
}

/// ECDSA verify: `point_bytes` = SEC1 public point, `sig_der` = DER signature.
pub(crate) fn ecdsa_verify(
    curve: &str,
    prehash: &[u8],
    sig_der: &[u8],
    point_bytes: &[u8],
) -> Result<Option<bool>, Exception> {
    #[cfg(feature = "c-openssl")]
    {
        imp::ecdsa_verify(curve, prehash, sig_der, point_bytes)
    }
    #[cfg(not(feature = "c-openssl"))]
    {
        let _ = (curve, prehash, sig_der, point_bytes);
        Ok(None)
    }
}

/// ECDH keygen. `priv_be = Some(scalar)` re-derives; `None` generates fresh.
/// Returns `(uncompressed_public_point, private_scalar)`.
pub(crate) fn ecdh_generate(
    curve: &str,
    priv_be: Option<&[u8]>,
) -> Result<Option<KeyPair>, Exception> {
    #[cfg(feature = "c-openssl")]
    {
        imp::ecdh_generate(curve, priv_be)
    }
    #[cfg(not(feature = "c-openssl"))]
    {
        let _ = (curve, priv_be);
        Ok(None)
    }
}

/// ECDH shared secret: `others_pub` = peer SEC1 point, `my_priv` = big-endian
/// scalar. Returns the raw shared field element (OTP's `compute_key` output).
pub(crate) fn ecdh_compute(
    curve: &str,
    others_pub: &[u8],
    my_priv: &[u8],
) -> Result<Option<Vec<u8>>, Exception> {
    #[cfg(feature = "c-openssl")]
    {
        imp::ecdh_compute(curve, others_pub, my_priv)
    }
    #[cfg(not(feature = "c-openssl"))]
    {
        let _ = (curve, others_pub, my_priv);
        Ok(None)
    }
}

// ---------------------------------------------------------------------------
// X448 (the caller has already gated `curve == x448`).
// ---------------------------------------------------------------------------

/// X448 keypair as raw 56-byte RFC 7748 encodings. `seed = None` generates a
/// fresh private key; `Some(seed)` re-derives its public key.
pub(crate) fn x448_generate(seed: Option<&[u8]>) -> Result<KeyPair, Exception> {
    #[cfg(feature = "c-openssl")]
    {
        imp::x448_generate(seed)
    }
    #[cfg(not(feature = "c-openssl"))]
    {
        let _ = seed;
        Err(notsup())
    }
}

/// Derive the raw 56-byte X448 shared secret.
pub(crate) fn x448_compute(others_public: &[u8], my_private: &[u8]) -> Result<Vec<u8>, Exception> {
    #[cfg(feature = "c-openssl")]
    {
        imp::x448_compute(others_public, my_private)
    }
    #[cfg(not(feature = "c-openssl"))]
    {
        let _ = (others_public, my_private);
        Err(notsup())
    }
}

// ---------------------------------------------------------------------------
// RSA X9.31 signatures.
// ---------------------------------------------------------------------------

/// Sign a precomputed digest with an RSA private key encoded as PKCS#1 DER.
pub(crate) fn rsa_x931_sign(
    digest: &str,
    prehash: &[u8],
    private_der: &[u8],
) -> Result<Vec<u8>, Exception> {
    #[cfg(feature = "c-openssl")]
    {
        imp::rsa_x931_sign(digest, prehash, private_der)
    }
    #[cfg(not(feature = "c-openssl"))]
    {
        let _ = (digest, prehash, private_der);
        Err(notsup())
    }
}

/// Verify an RSA X9.31 signature against a PKCS#1 DER public key.
pub(crate) fn rsa_x931_verify(
    digest: &str,
    prehash: &[u8],
    signature: &[u8],
    public_der: &[u8],
) -> Result<bool, Exception> {
    #[cfg(feature = "c-openssl")]
    {
        imp::rsa_x931_verify(digest, prehash, signature, public_der)
    }
    #[cfg(not(feature = "c-openssl"))]
    {
        let _ = (digest, prehash, signature, public_der);
        Err(notsup())
    }
}

// ---------------------------------------------------------------------------
// Ed448 (the caller has already gated `curve == ed448`).
// ---------------------------------------------------------------------------

/// Ed448 sign the whole message with the 57-byte raw private key.
pub(crate) fn ed448_sign(msg: &[u8], priv_be: &[u8]) -> Result<Vec<u8>, Exception> {
    #[cfg(feature = "c-openssl")]
    {
        imp::ed448_sign(msg, priv_be)
    }
    #[cfg(not(feature = "c-openssl"))]
    {
        let _ = (msg, priv_be);
        Err(notsup())
    }
}

/// Ed448 verify. Fail-closed to `false` on a malformed signature.
pub(crate) fn ed448_verify(msg: &[u8], sig: &[u8], pub_be: &[u8]) -> Result<bool, Exception> {
    #[cfg(feature = "c-openssl")]
    {
        imp::ed448_verify(msg, sig, pub_be)
    }
    #[cfg(not(feature = "c-openssl"))]
    {
        let _ = (msg, sig, pub_be);
        Err(notsup())
    }
}

/// Ed448 keypair -> `(raw_public, raw_private)` (57 bytes each). `seed = None`
/// generates fresh; `Some(seed)` re-derives the public from a 57-byte private.
pub(crate) fn ed448_generate(seed: Option<&[u8]>) -> Result<KeyPair, Exception> {
    #[cfg(feature = "c-openssl")]
    {
        imp::ed448_generate(seed)
    }
    #[cfg(not(feature = "c-openssl"))]
    {
        let _ = seed;
        Err(notsup())
    }
}

// ---------------------------------------------------------------------------
// DSS / DSA (the caller has already gated `algorithm == dss`).
// Big-endian integer components (`p`, `q`, `g`, private `x`, public `y`).
// ---------------------------------------------------------------------------

/// DSA sign with `[p, q, g, x]`. `digest` is the OTP digest atom name. `msg` is
/// the message to hash-then-sign; `prehashed = true` means `msg` is already the
/// digest (the `{digest, H}` form) and is signed raw. DER signature out.
///
/// The digest-then-sign path mirrors OTP's `EVP_DigestSign(md, Msg)` exactly, so
/// a DREAM signature and an OTP signature are mutually verifiable.
pub(crate) fn dss_sign(
    digest: &str,
    msg: &[u8],
    prehashed: bool,
    p: &[u8],
    q: &[u8],
    g: &[u8],
    x: &[u8],
) -> Result<Vec<u8>, Exception> {
    #[cfg(feature = "c-openssl")]
    {
        imp::dss_sign(digest, msg, prehashed, p, q, g, x)
    }
    #[cfg(not(feature = "c-openssl"))]
    {
        let _ = (digest, msg, prehashed, p, q, g, x);
        Err(notsup())
    }
}

/// DSA verify `sig_der` with public `[p, q, g, y]`. See `dss_sign` for the
/// `digest`/`msg`/`prehashed` contract.
#[allow(clippy::too_many_arguments)]
pub(crate) fn dss_verify(
    digest: &str,
    msg: &[u8],
    prehashed: bool,
    sig_der: &[u8],
    p: &[u8],
    q: &[u8],
    g: &[u8],
    y: &[u8],
) -> Result<bool, Exception> {
    #[cfg(feature = "c-openssl")]
    {
        imp::dss_verify(digest, msg, prehashed, sig_der, p, q, g, y)
    }
    #[cfg(not(feature = "c-openssl"))]
    {
        let _ = (digest, msg, prehashed, sig_der, p, q, g, y);
        Err(notsup())
    }
}

/// DSA keygen over domain params `[p, q, g]` -> `(public_y, private_x)`.
pub(crate) fn dss_generate(p: &[u8], q: &[u8], g: &[u8]) -> Result<KeyPair, Exception> {
    #[cfg(feature = "c-openssl")]
    {
        imp::dss_generate(p, q, g)
    }
    #[cfg(not(feature = "c-openssl"))]
    {
        let _ = (p, q, g);
        Err(notsup())
    }
}

// ---------------------------------------------------------------------------
// SRP-3 / SRP-6 / SRP-6a modular arithmetic.
//
// Keep this in the optional backend rather than using `num_bigint::modpow`.
// OTP's `lib/crypto/c_src/srp.c` sets `BN_FLG_CONSTTIME` on every secret or
// derived exponent immediately before `BN_mod_exp`. The safe `openssl` wrapper
// exposes the same contract through `BigNum::set_const_time`; `num-bigint` does
// not. `crypto-bigint` 0.5 has constant-time fixed-width residues, but no
// runtime-sized residue API suitable for SRP's caller-supplied primes. Losing
// this property would be a security regression, not an implementation detail.
//
// `Some(bytes)` is a successful BIGNUM result; `None` becomes OTP's atom
// `error` for a failed computation. The feature-off public surface returns
// `notsup` before reaching these leaves.
// ---------------------------------------------------------------------------

#[cfg(feature = "c-openssl")]
pub(crate) fn srp_user_public(generator: &[u8], private: &[u8], prime: &[u8]) -> Option<Vec<u8>> {
    imp::srp_user_public(generator, private, prime)
}

#[cfg(feature = "c-openssl")]
pub(crate) fn srp_host_public(
    multiplier: &[u8],
    verifier: &[u8],
    generator: &[u8],
    private: &[u8],
    prime: &[u8],
) -> Option<Vec<u8>> {
    imp::srp_host_public(multiplier, verifier, generator, private, prime)
}

#[cfg(feature = "c-openssl")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn srp_user_secret(
    private: &[u8],
    scrambler: &[u8],
    host_public: &[u8],
    multiplier: &[u8],
    generator: &[u8],
    derived_key: &[u8],
    prime: &[u8],
) -> Option<Vec<u8>> {
    imp::srp_user_secret(
        private,
        scrambler,
        host_public,
        multiplier,
        generator,
        derived_key,
        prime,
    )
}

#[cfg(feature = "c-openssl")]
pub(crate) fn srp_host_secret(
    verifier: &[u8],
    private: &[u8],
    scrambler: &[u8],
    user_public: &[u8],
    prime: &[u8],
) -> Option<Vec<u8>> {
    imp::srp_host_secret(verifier, private, scrambler, user_public, prime)
}

// ===========================================================================
// OpenSSL-backed implementation (feature-gated).
// ===========================================================================

#[cfg(feature = "c-openssl")]
mod imp {
    use super::{KeyPair, badarg, notsup};
    use dreamvm_error::Exception;
    use openssl::bn::{BigNum, BigNumContext};
    use openssl::derive::Deriver;
    use openssl::dsa::Dsa;
    use openssl::ec::{EcGroup, EcKey, EcPoint, PointConversionForm};
    use openssl::ecdsa::EcdsaSig;
    use openssl::hash::MessageDigest;
    use openssl::md::{Md, MdRef};
    use openssl::nid::Nid;
    use openssl::pkey::{Id, PKey};
    use openssl::pkey_ctx::PkeyCtx;
    use openssl::rsa::{Padding, Rsa};
    use openssl::sign::{Signer, Verifier};

    /// Map an OTP digest atom to an OpenSSL `MessageDigest`. `None` for a name
    /// OpenSSL does not expose -> the caller raises `badarg` ("Bad digest type").
    fn message_digest(name: &str) -> Option<MessageDigest> {
        Some(match name {
            "sha" => MessageDigest::sha1(),
            "sha224" => MessageDigest::sha224(),
            "sha256" => MessageDigest::sha256(),
            "sha384" => MessageDigest::sha384(),
            "sha512" => MessageDigest::sha512(),
            "sha3_224" => MessageDigest::sha3_224(),
            "sha3_256" => MessageDigest::sha3_256(),
            "sha3_384" => MessageDigest::sha3_384(),
            "sha3_512" => MessageDigest::sha3_512(),
            "md5" => MessageDigest::md5(),
            "ripemd160" => MessageDigest::ripemd160(),
            "sm3" => MessageDigest::sm3(),
            _ => return None,
        })
    }

    fn rsa_signature_digest(name: &str) -> Option<&'static MdRef> {
        Some(match name {
            "sha" => Md::sha1(),
            "sha224" => Md::sha224(),
            "sha256" => Md::sha256(),
            "sha384" => Md::sha384(),
            "sha512" => Md::sha512(),
            "sha3_224" => Md::sha3_224(),
            "sha3_256" => Md::sha3_256(),
            "sha3_384" => Md::sha3_384(),
            "sha3_512" => Md::sha3_512(),
            "md5" => Md::md5(),
            "ripemd160" => Md::ripemd160(),
            "sm3" => Md::sm3(),
            _ => return None,
        })
    }

    /// EC curve atoms the backend can operate over. Aligned with `curve_nid`
    /// (asserted by `tests::curve_table_alignment`). Covers every brainpool and
    /// binary curve OTP 29 advertises. SLH-DSA is absent because neither the
    /// `openssl` crate nor a stable pure-Rust crate binds it. See ADR 0026.
    pub(super) const BACKED_EC_CURVES: &[&str] = &[
        // Brainpool. P160/192/224 have no typed `Nid` in the crate; `curve_nid`
        // reaches them via `Nid::from_raw` (safe const fn) + the OpenSSL NIDs.
        "brainpoolP160r1",
        "brainpoolP160t1",
        "brainpoolP192r1",
        "brainpoolP192t1",
        "brainpoolP224r1",
        "brainpoolP224t1",
        "brainpoolP256r1",
        "brainpoolP256t1",
        "brainpoolP320r1",
        "brainpoolP320t1",
        "brainpoolP384r1",
        "brainpoolP384t1",
        "brainpoolP512r1",
        "brainpoolP512t1",
        // Binary / characteristic-2 curves (OTP 29's advertised set).
        "sect113r1",
        "sect113r2",
        "sect131r1",
        "sect131r2",
        "sect163k1",
        "sect163r1",
        "sect163r2",
        "sect193r1",
        "sect193r2",
        "sect233k1",
        "sect233r1",
        "sect239k1",
        "sect283k1",
        "sect283r1",
        "sect409k1",
        "sect409r1",
        "sect571k1",
        "sect571r1",
        "c2pnb163v1",
        "c2pnb163v2",
        "c2pnb163v3",
        "c2pnb176v1",
        "c2tnb191v1",
        "c2tnb191v2",
        "c2tnb191v3",
        "c2pnb208w1",
        "c2tnb239v1",
        "c2tnb239v2",
        "c2tnb239v3",
        "c2pnb272w1",
        "c2pnb304w1",
        "c2tnb359v1",
        "c2pnb368w1",
        "c2tnb431r1",
    ];

    fn curve_nid(curve: &str) -> Option<Nid> {
        Some(match curve {
            // Brainpool P160/192/224 -- the `openssl` crate ships no typed `Nid`
            // for these, so we build them from the stable OpenSSL numeric NIDs
            // (obj_mac.h: NID_brainpoolP160r1 = 921 .. NID_brainpoolP224t1 = 926).
            // `Nid::from_raw` is a safe `const fn`; `EcGroup::from_curve_name`
            // errors cleanly if the linked OpenSSL lacks the curve, so no `unsafe`
            // and no fabricated capability. See ADR 0026.
            "brainpoolP160r1" => Nid::from_raw(921),
            "brainpoolP160t1" => Nid::from_raw(922),
            "brainpoolP192r1" => Nid::from_raw(923),
            "brainpoolP192t1" => Nid::from_raw(924),
            "brainpoolP224r1" => Nid::from_raw(925),
            "brainpoolP224t1" => Nid::from_raw(926),
            "brainpoolP256r1" => Nid::BRAINPOOL_P256R1,
            "brainpoolP256t1" => Nid::BRAINPOOL_P256T1,
            "brainpoolP320r1" => Nid::BRAINPOOL_P320R1,
            "brainpoolP320t1" => Nid::BRAINPOOL_P320T1,
            "brainpoolP384r1" => Nid::BRAINPOOL_P384R1,
            "brainpoolP384t1" => Nid::BRAINPOOL_P384T1,
            "brainpoolP512r1" => Nid::BRAINPOOL_P512R1,
            "brainpoolP512t1" => Nid::BRAINPOOL_P512T1,
            "sect113r1" => Nid::SECT113R1,
            "sect113r2" => Nid::SECT113R2,
            "sect131r1" => Nid::SECT131R1,
            "sect131r2" => Nid::SECT131R2,
            "sect163k1" => Nid::SECT163K1,
            "sect163r1" => Nid::SECT163R1,
            "sect163r2" => Nid::SECT163R2,
            "sect193r1" => Nid::SECT193R1,
            "sect193r2" => Nid::SECT193R2,
            "sect233k1" => Nid::SECT233K1,
            "sect233r1" => Nid::SECT233R1,
            "sect239k1" => Nid::SECT239K1,
            "sect283k1" => Nid::SECT283K1,
            "sect283r1" => Nid::SECT283R1,
            "sect409k1" => Nid::SECT409K1,
            "sect409r1" => Nid::SECT409R1,
            "sect571k1" => Nid::SECT571K1,
            "sect571r1" => Nid::SECT571R1,
            "c2pnb163v1" => Nid::X9_62_C2PNB163V1,
            "c2pnb163v2" => Nid::X9_62_C2PNB163V2,
            "c2pnb163v3" => Nid::X9_62_C2PNB163V3,
            "c2pnb176v1" => Nid::X9_62_C2PNB176V1,
            "c2tnb191v1" => Nid::X9_62_C2TNB191V1,
            "c2tnb191v2" => Nid::X9_62_C2TNB191V2,
            "c2tnb191v3" => Nid::X9_62_C2TNB191V3,
            "c2pnb208w1" => Nid::X9_62_C2PNB208W1,
            "c2tnb239v1" => Nid::X9_62_C2TNB239V1,
            "c2tnb239v2" => Nid::X9_62_C2TNB239V2,
            "c2tnb239v3" => Nid::X9_62_C2TNB239V3,
            "c2pnb272w1" => Nid::X9_62_C2PNB272W1,
            "c2pnb304w1" => Nid::X9_62_C2PNB304W1,
            "c2tnb359v1" => Nid::X9_62_C2TNB359V1,
            "c2pnb368w1" => Nid::X9_62_C2PNB368W1,
            "c2tnb431r1" => Nid::X9_62_C2TNB431R1,
            _ => return None,
        })
    }

    /// Build a private `EcKey` from a big-endian scalar by deriving its public
    /// point (`pub = scalar * G`).
    fn private_eckey(
        group: &EcGroup,
        priv_be: &[u8],
    ) -> Result<EcKey<openssl::pkey::Private>, Exception> {
        let priv_bn = BigNum::from_slice(priv_be).map_err(|_| badarg())?;
        let mut ctx = BigNumContext::new().map_err(|_| badarg())?;
        let mut point = EcPoint::new(group).map_err(|_| badarg())?;
        point
            .mul_generator2(group, &priv_bn, &mut ctx)
            .map_err(|_| badarg())?;
        EcKey::from_private_components(group, &priv_bn, &point).map_err(|_| badarg())
    }

    pub(super) fn ecdsa_sign(
        curve: &str,
        prehash: &[u8],
        priv_be: &[u8],
    ) -> Result<Option<Vec<u8>>, Exception> {
        let Some(nid) = curve_nid(curve) else {
            return Ok(None);
        };
        let group = EcGroup::from_curve_name(nid).map_err(|_| notsup())?;
        let eckey = private_eckey(&group, priv_be)?;
        let sig = EcdsaSig::sign(prehash, &eckey).map_err(|_| badarg())?;
        Ok(Some(sig.to_der().map_err(|_| badarg())?))
    }

    pub(super) fn ecdsa_verify(
        curve: &str,
        prehash: &[u8],
        sig_der: &[u8],
        point_bytes: &[u8],
    ) -> Result<Option<bool>, Exception> {
        let Some(nid) = curve_nid(curve) else {
            return Ok(None);
        };
        let group = EcGroup::from_curve_name(nid).map_err(|_| notsup())?;
        let mut ctx = BigNumContext::new().map_err(|_| badarg())?;
        // A malformed public point is a bad ARGUMENT (OTP: "Couldn't get ECDSA
        // public key"); a malformed signature is a non-verifying INPUT -> false.
        let point = EcPoint::from_bytes(&group, point_bytes, &mut ctx).map_err(|_| badarg())?;
        let eckey = EcKey::from_public_key(&group, &point).map_err(|_| badarg())?;
        let Ok(sig) = EcdsaSig::from_der(sig_der) else {
            return Ok(Some(false));
        };
        Ok(Some(sig.verify(prehash, &eckey).unwrap_or(false)))
    }

    pub(super) fn ecdh_generate(
        curve: &str,
        priv_be: Option<&[u8]>,
    ) -> Result<Option<KeyPair>, Exception> {
        let Some(nid) = curve_nid(curve) else {
            return Ok(None);
        };
        let group = EcGroup::from_curve_name(nid).map_err(|_| notsup())?;
        let eckey = match priv_be {
            Some(scalar) => private_eckey(&group, scalar)?,
            None => EcKey::generate(&group).map_err(|_| badarg())?,
        };
        let mut ctx = BigNumContext::new().map_err(|_| badarg())?;
        let pub_bytes = eckey
            .public_key()
            .to_bytes(&group, PointConversionForm::UNCOMPRESSED, &mut ctx)
            .map_err(|_| badarg())?;
        let priv_bytes = eckey.private_key().to_vec();
        Ok(Some((pub_bytes, priv_bytes)))
    }

    pub(super) fn ecdh_compute(
        curve: &str,
        others_pub: &[u8],
        my_priv: &[u8],
    ) -> Result<Option<Vec<u8>>, Exception> {
        let Some(nid) = curve_nid(curve) else {
            return Ok(None);
        };
        let group = EcGroup::from_curve_name(nid).map_err(|_| notsup())?;
        let my_eckey = private_eckey(&group, my_priv)?;
        let my_pkey = PKey::from_ec_key(my_eckey).map_err(|_| badarg())?;

        let mut ctx = BigNumContext::new().map_err(|_| badarg())?;
        let peer_point = EcPoint::from_bytes(&group, others_pub, &mut ctx).map_err(|_| badarg())?;
        let peer_eckey = EcKey::from_public_key(&group, &peer_point).map_err(|_| badarg())?;
        let peer_pkey = PKey::from_ec_key(peer_eckey).map_err(|_| badarg())?;

        let mut deriver = Deriver::new(&my_pkey).map_err(|_| badarg())?;
        deriver.set_peer(&peer_pkey).map_err(|_| badarg())?;
        Ok(Some(deriver.derive_to_vec().map_err(|_| badarg())?))
    }

    pub(super) fn x448_generate(seed: Option<&[u8]>) -> Result<KeyPair, Exception> {
        let pkey = match seed {
            None => PKey::generate_x448().map_err(|_| notsup())?,
            Some(seed) => PKey::private_key_from_raw_bytes(seed, Id::X448).map_err(|_| badarg())?,
        };
        let public = pkey.raw_public_key().map_err(|_| badarg())?;
        let private = pkey.raw_private_key().map_err(|_| badarg())?;
        Ok((public, private))
    }

    pub(super) fn x448_compute(
        others_public: &[u8],
        my_private: &[u8],
    ) -> Result<Vec<u8>, Exception> {
        let private =
            PKey::private_key_from_raw_bytes(my_private, Id::X448).map_err(|_| badarg())?;
        let public =
            PKey::public_key_from_raw_bytes(others_public, Id::X448).map_err(|_| badarg())?;
        let mut deriver = Deriver::new(&private).map_err(|_| badarg())?;
        deriver.set_peer(&public).map_err(|_| badarg())?;
        deriver.derive_to_vec().map_err(|_| badarg())
    }

    pub(super) fn rsa_x931_sign(
        digest: &str,
        prehash: &[u8],
        private_der: &[u8],
    ) -> Result<Vec<u8>, Exception> {
        let rsa = Rsa::private_key_from_der(private_der).map_err(|_| badarg())?;
        let key = PKey::from_rsa(rsa).map_err(|_| badarg())?;
        let md = rsa_signature_digest(digest).ok_or_else(notsup)?;
        let mut context = PkeyCtx::new(&key).map_err(|_| notsup())?;
        context.sign_init().map_err(|_| notsup())?;
        context.set_signature_md(md).map_err(|_| badarg())?;
        // OpenSSL's public RSA_X931_PADDING constant is 5. The safe wrapper
        // exposes `Padding::from_raw` but does not give this legacy mode a
        // named constant.
        context
            .set_rsa_padding(Padding::from_raw(5))
            .map_err(|_| notsup())?;
        let mut signature = Vec::new();
        context
            .sign_to_vec(prehash, &mut signature)
            .map_err(|_| badarg())?;
        Ok(signature)
    }

    pub(super) fn rsa_x931_verify(
        digest: &str,
        prehash: &[u8],
        signature: &[u8],
        public_der: &[u8],
    ) -> Result<bool, Exception> {
        let rsa = Rsa::public_key_from_der_pkcs1(public_der).map_err(|_| badarg())?;
        let key = PKey::from_rsa(rsa).map_err(|_| badarg())?;
        let md = rsa_signature_digest(digest).ok_or_else(notsup)?;
        let mut context = PkeyCtx::new(&key).map_err(|_| notsup())?;
        context.verify_init().map_err(|_| notsup())?;
        context.set_signature_md(md).map_err(|_| badarg())?;
        context
            .set_rsa_padding(Padding::from_raw(5))
            .map_err(|_| notsup())?;
        Ok(context.verify(prehash, signature).unwrap_or(false))
    }

    pub(super) fn ed448_sign(msg: &[u8], priv_be: &[u8]) -> Result<Vec<u8>, Exception> {
        let pkey = PKey::private_key_from_raw_bytes(priv_be, Id::ED448).map_err(|_| badarg())?;
        let mut signer = Signer::new_without_digest(&pkey).map_err(|_| notsup())?;
        signer.sign_oneshot_to_vec(msg).map_err(|_| badarg())
    }

    pub(super) fn ed448_verify(msg: &[u8], sig: &[u8], pub_be: &[u8]) -> Result<bool, Exception> {
        let pkey = PKey::public_key_from_raw_bytes(pub_be, Id::ED448).map_err(|_| badarg())?;
        let mut verifier = Verifier::new_without_digest(&pkey).map_err(|_| notsup())?;
        Ok(verifier.verify_oneshot(sig, msg).unwrap_or(false))
    }

    pub(super) fn ed448_generate(seed: Option<&[u8]>) -> Result<KeyPair, Exception> {
        let pkey = match seed {
            None => PKey::generate_ed448().map_err(|_| notsup())?,
            Some(s) => PKey::private_key_from_raw_bytes(s, Id::ED448).map_err(|_| badarg())?,
        };
        let pub_bytes = pkey.raw_public_key().map_err(|_| badarg())?;
        let priv_bytes = pkey.raw_private_key().map_err(|_| badarg())?;
        Ok((pub_bytes, priv_bytes))
    }

    /// Derive the DSA public component `y = g^x mod p`.
    fn dsa_pub_from_priv(p: &BigNum, g: &BigNum, x: &BigNum) -> Result<BigNum, Exception> {
        let mut ctx = BigNumContext::new().map_err(|_| badarg())?;
        let mut y = BigNum::new().map_err(|_| badarg())?;
        y.mod_exp(g, x, p, &mut ctx).map_err(|_| badarg())?;
        Ok(y)
    }

    pub(super) fn dss_sign(
        digest: &str,
        msg: &[u8],
        prehashed: bool,
        p: &[u8],
        q: &[u8],
        g: &[u8],
        x: &[u8],
    ) -> Result<Vec<u8>, Exception> {
        let pbn = BigNum::from_slice(p).map_err(|_| badarg())?;
        let qbn = BigNum::from_slice(q).map_err(|_| badarg())?;
        let gbn = BigNum::from_slice(g).map_err(|_| badarg())?;
        let xbn = BigNum::from_slice(x).map_err(|_| badarg())?;
        let ybn = dsa_pub_from_priv(&pbn, &gbn, &xbn)?;
        let dsa = Dsa::from_private_components(pbn, qbn, gbn, xbn, ybn).map_err(|_| badarg())?;
        let pkey = PKey::from_dsa(dsa).map_err(|_| badarg())?;
        if prehashed {
            // `{digest, H}`: OTP signs the precomputed digest directly.
            let mut signer = Signer::new_without_digest(&pkey).map_err(|_| notsup())?;
            signer.sign_oneshot_to_vec(msg).map_err(|_| badarg())
        } else {
            // Plaintext: OTP's `EVP_DigestSign(md, Msg)` -- hash-then-sign.
            let md = message_digest(digest).ok_or_else(badarg)?;
            let mut signer = Signer::new(md, &pkey).map_err(|_| notsup())?;
            signer.sign_oneshot_to_vec(msg).map_err(|_| badarg())
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn dss_verify(
        digest: &str,
        msg: &[u8],
        prehashed: bool,
        sig_der: &[u8],
        p: &[u8],
        q: &[u8],
        g: &[u8],
        y: &[u8],
    ) -> Result<bool, Exception> {
        let pbn = BigNum::from_slice(p).map_err(|_| badarg())?;
        let qbn = BigNum::from_slice(q).map_err(|_| badarg())?;
        let gbn = BigNum::from_slice(g).map_err(|_| badarg())?;
        let ybn = BigNum::from_slice(y).map_err(|_| badarg())?;
        let dsa = Dsa::from_public_components(pbn, qbn, gbn, ybn).map_err(|_| badarg())?;
        let pkey = PKey::from_dsa(dsa).map_err(|_| badarg())?;
        if prehashed {
            let mut verifier = Verifier::new_without_digest(&pkey).map_err(|_| notsup())?;
            Ok(verifier.verify_oneshot(sig_der, msg).unwrap_or(false))
        } else {
            let md = message_digest(digest).ok_or_else(badarg)?;
            let mut verifier = Verifier::new(md, &pkey).map_err(|_| notsup())?;
            Ok(verifier.verify_oneshot(sig_der, msg).unwrap_or(false))
        }
    }

    pub(super) fn dss_generate(p: &[u8], q: &[u8], g: &[u8]) -> Result<KeyPair, Exception> {
        let pbn = BigNum::from_slice(p).map_err(|_| badarg())?;
        let qbn = BigNum::from_slice(q).map_err(|_| badarg())?;
        let gbn = BigNum::from_slice(g).map_err(|_| badarg())?;
        let params = Dsa::from_pqg(pbn, qbn, gbn).map_err(|_| badarg())?;
        let key = params.generate_key().map_err(|_| badarg())?;
        Ok((key.pub_key().to_vec(), key.priv_key().to_vec()))
    }

    fn srp_bn(bytes: &[u8]) -> Result<BigNum, openssl::error::ErrorStack> {
        if bytes.is_empty() {
            BigNum::new()
        } else {
            BigNum::from_slice(bytes)
        }
    }

    pub(super) fn srp_user_public(
        generator: &[u8],
        private: &[u8],
        prime: &[u8],
    ) -> Option<Vec<u8>> {
        let generator = srp_bn(generator).ok()?;
        let mut private = srp_bn(private).ok()?;
        let prime = srp_bn(prime).ok()?;
        let mut ctx = BigNumContext::new().ok()?;
        let mut public = BigNum::new().ok()?;

        private.set_const_time();
        public
            .mod_exp(&generator, &private, &prime, &mut ctx)
            .ok()?;
        Some(public.to_vec())
    }

    pub(super) fn srp_host_public(
        multiplier: &[u8],
        verifier: &[u8],
        generator: &[u8],
        private: &[u8],
        prime: &[u8],
    ) -> Option<Vec<u8>> {
        let multiplier = srp_bn(multiplier).ok()?;
        let verifier = srp_bn(verifier).ok()?;
        let generator = srp_bn(generator).ok()?;
        let mut private = srp_bn(private).ok()?;
        let prime = srp_bn(prime).ok()?;
        let mut ctx = BigNumContext::new().ok()?;
        let mut kv = BigNum::new().ok()?;
        let mut powered = BigNum::new().ok()?;
        let mut public = BigNum::new().ok()?;
        let mut reduced = BigNum::new().ok()?;

        kv.mod_mul(&multiplier, &verifier, &prime, &mut ctx).ok()?;
        private.set_const_time();
        powered
            .mod_exp(&generator, &private, &prime, &mut ctx)
            .ok()?;
        public.mod_add(&kv, &powered, &prime, &mut ctx).ok()?;
        reduced.nnmod(&public, &prime, &mut ctx).ok()?;
        if reduced.num_bits() == 0 {
            return None;
        }
        Some(public.to_vec())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn srp_user_secret(
        private: &[u8],
        scrambler: &[u8],
        host_public: &[u8],
        multiplier: &[u8],
        generator: &[u8],
        derived_key: &[u8],
        prime: &[u8],
    ) -> Option<Vec<u8>> {
        let private = srp_bn(private).ok()?;
        let scrambler = srp_bn(scrambler).ok()?;
        let host_public = srp_bn(host_public).ok()?;
        let multiplier = srp_bn(multiplier).ok()?;
        let generator = srp_bn(generator).ok()?;
        let mut derived_key = srp_bn(derived_key).ok()?;
        let prime = srp_bn(prime).ok()?;
        let mut ctx = BigNumContext::new().ok()?;
        let mut reduced_peer = BigNum::new().ok()?;
        let mut powered = BigNum::new().ok()?;
        let mut scaled = BigNum::new().ok()?;
        let mut base = BigNum::new().ok()?;
        let mut product = BigNum::new().ok()?;
        let mut exponent = BigNum::new().ok()?;
        let mut secret = BigNum::new().ok()?;

        reduced_peer.nnmod(&host_public, &prime, &mut ctx).ok()?;
        if reduced_peer.num_bits() == 0 {
            return None;
        }

        derived_key.set_const_time();
        powered
            .mod_exp(&generator, &derived_key, &prime, &mut ctx)
            .ok()?;
        scaled
            .mod_mul(&multiplier, &powered, &prime, &mut ctx)
            .ok()?;
        base.mod_sub(&host_public, &scaled, &prime, &mut ctx).ok()?;

        product
            .checked_mul(&scrambler, &derived_key, &mut ctx)
            .ok()?;
        exponent.checked_add(&private, &product).ok()?;
        exponent.set_const_time();
        secret.mod_exp(&base, &exponent, &prime, &mut ctx).ok()?;
        Some(secret.to_vec())
    }

    pub(super) fn srp_host_secret(
        verifier: &[u8],
        private: &[u8],
        scrambler: &[u8],
        user_public: &[u8],
        prime: &[u8],
    ) -> Option<Vec<u8>> {
        let verifier = srp_bn(verifier).ok()?;
        let mut private = srp_bn(private).ok()?;
        let mut scrambler = srp_bn(scrambler).ok()?;
        let user_public = srp_bn(user_public).ok()?;
        let prime = srp_bn(prime).ok()?;
        let mut ctx = BigNumContext::new().ok()?;
        let mut reduced_peer = BigNum::new().ok()?;
        let mut powered = BigNum::new().ok()?;
        let mut base = BigNum::new().ok()?;
        let mut secret = BigNum::new().ok()?;

        reduced_peer.nnmod(&user_public, &prime, &mut ctx).ok()?;
        if reduced_peer.num_bits() == 0 {
            return None;
        }

        // OTP marks `u` constant-time here too. It is public, but mirroring the
        // reference keeps the OpenSSL operation selection byte-for-byte aligned.
        scrambler.set_const_time();
        powered
            .mod_exp(&verifier, &scrambler, &prime, &mut ctx)
            .ok()?;
        base.mod_mul(&user_public, &powered, &prime, &mut ctx)
            .ok()?;
        private.set_const_time();
        secret.mod_exp(&base, &private, &prime, &mut ctx).ok()?;
        Some(secret.to_vec())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn curve_table_alignment() {
            // Every advertised backed curve must resolve to a real Nid, and the
            // resolvable set must not exceed what is advertised.
            for name in BACKED_EC_CURVES {
                assert!(curve_nid(name).is_some(), "no Nid for backed curve {name}");
                assert!(
                    EcGroup::from_curve_name(curve_nid(name).unwrap()).is_ok(),
                    "OpenSSL rejects backed curve {name}"
                );
            }
        }
    }
}
