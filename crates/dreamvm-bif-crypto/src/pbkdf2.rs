//! `crypto:pbkdf2_hmac/5`: PBKDF2 password-based key derivation with HMAC.
//!
//! ## OTP semantics
//!
//! ```erlang
//! crypto:pbkdf2_hmac(HashAlgo, Password, Salt, Iterations, Length) -> binary()
//! ```
//!
//! Derives a `Length`-byte key from `Password` using `Salt`, running
//! `Iterations` rounds of HMAC-`HashAlgo` per output block (PKCS#5 v2.1 /
//! RFC 8018 section 5.2).
//!
//! Phoenix.Token uses `Plug.Crypto.KeyGenerator.generate/6` and then this BIF to
//! derive the per-endpoint signing key from the configured secret key base.
//! Without it the LiveView static-render path crashes when it tries to
//! sign the mount token.
//!
//! Bytes are algorithm-defined (RFC 8018) and identical between OpenSSL and
//! RustCrypto for the supported digests.
//!
//! ## Algorithm summary
//!
//! DK = T_1 || T_2 || ... || T_l where each block T_i = F(P, S, c, i):
//!
//! - F(P, S, c, i) = U_1 XOR U_2 XOR ... XOR U_c
//! - U_1 = HMAC(P, S || INT(i))    (INT is 32-bit big-endian)
//! - U_j = HMAC(P, U_{j-1})        (j = 2..c)
//!
//! Truncated to `Length` bytes.
//!
//! OTP keeps only small requests (`Iterations =< 100` and `Length =< 64`) on
//! the ordinary scheduler and hands larger ones to a dirty CPU scheduler
//! (`pbkdf2_hmac.c`). DREAM's selected callback runs every derivation
//! synchronously on the calling scheduler thread inside the NIF leaf, with no
//! worker handoff, and constructs the result binary on return.
//!
//! ## Digest eligibility (OTP-29 contract)
//!
//! OTP's `pbkdf2_hmac` NIF gates the digest on the `PBKDF2_ELIGIBLE_DIGEST`
//! flag, which is set on exactly the SHA-1 + SHA-2 family:
//! `sha, sha224, sha256, sha384, sha512, sha512_224, sha512_256`.
//! Every other registered digest (`sha3_*`, `md5`, `md4`, `ripemd160`, `sm3`,
//! `blake2b`, `blake2s`, the SHAKE XOFs) raises the structured `badarg`
//! reason "Not eligible digest type". The `sha1` alias is also rejected:
//! OTP's C digest decoder only registers the atom `sha`, so `sha1` raises
//! "Bad digest type". DREAM is restricted to OTP's eligible set, probed
//! live against the pinned OTP 29.1.2.
//!
//! ## Pass and Salt are binaries, not iodata
//!
//! Unlike `crypto:mac/4` (whose Erlang wrapper `iolist_to_binary`s the key),
//! the `crypto:pbkdf2_hmac/5` Erlang wrapper passes `Pass` and `Salt` straight
//! to the NIF, which `enif_inspect_binary`s them. So a
//! non-`binary()` Pass/Salt (charlist or iolist) raises `error:badarg` ("Not
//! binary"). An empty binary is accepted.
//!
//! ## Raises
//!
//! - `error:badarg` for a non-eligible or unknown `HashAlgo` (including `sha1`),
//!   a non-`binary()` `Password` or `Salt`, non-positive `Iterations`, or
//!   zero/negative `Length`. There is no `notsup` path in `pbkdf2_hmac`.
//! - `error:error` when the low-32-bit signed narrowing of `Iterations` is
//!   non-positive (the C parameter OpenSSL accepts is a signed `int` on the
//!   pinned build) or the output binary cannot be allocated.
//!
//! OTP validates `Iterations` and `Length` before the digest, password, and
//! salt. DREAM preserves that order. Its RustCrypto backend fills one output
//! allocation in place; it does not allocate a digest-sized `Vec` per round.

use sha1::Sha1;
use sha2::{Sha224, Sha256, Sha384, Sha512, Sha512_224, Sha512_256};

use dreamvm_resources::CancelToken;

/// The SHA-1 + SHA-2 digests OTP marks as PBKDF2-eligible.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Digest {
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
    Sha512_224,
    Sha512_256,
}

impl Digest {
    /// Parse the public OTP digest atom. `sha1` is deliberately not an alias.
    pub(crate) fn public(name: &str) -> Option<Self> {
        match name {
            "sha" => Some(Self::Sha1),
            "sha224" => Some(Self::Sha224),
            "sha256" => Some(Self::Sha256),
            "sha384" => Some(Self::Sha384),
            "sha512" => Some(Self::Sha512),
            "sha512_224" => Some(Self::Sha512_224),
            "sha512_256" => Some(Self::Sha512_256),
            _ => None,
        }
    }

    /// Registered by `digest.c`, but excluded by its PBKDF2 eligibility flag.
    pub(crate) fn registered_but_ineligible(name: &str) -> bool {
        matches!(
            name,
            "md4"
                | "md5"
                | "ripemd160"
                | "sha3_224"
                | "sha3_256"
                | "sha3_384"
                | "sha3_512"
                | "shake128"
                | "shake256"
                | "sm3"
                | "blake2b"
                | "blake2s"
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WorkError {
    /// The validated iteration count, narrowed to the signed `int` OpenSSL
    /// accepts on the pinned build, is non-positive.
    LowLevel,
    /// The requested output binary cannot be allocated on this host.
    Allocation,
    /// The supplied cancellation token read as cancelled at one of the two
    /// polling points around the uninterruptible primitive.
    Cancelled,
}

/// Fill the derived key in one allocation.
///
/// RustCrypto's implementation keeps each HMAC digest in fixed-size generic
/// arrays, eliminating the former per-round `Vec` allocation. The primitive
/// itself is not interruptible, so cancellation is checked immediately before
/// and after it, matching the crate's other wrapped cryptographic library
/// calls.
pub(crate) fn derive_key(
    digest: Digest,
    password: &[u8],
    salt: &[u8],
    iterations: u64,
    out_len: u64,
    cancel: &CancelToken,
) -> Result<Vec<u8>, WorkError> {
    if cancel.is_cancelled() {
        return Err(WorkError::Cancelled);
    }

    // OTP validates an ErlNifUInt64, then passes it to OpenSSL's signed C
    // `int` parameter. Preserve the pinned Linux build's low-32-bit narrowing:
    // a non-positive narrowed value is a low-level failure, while (for example)
    // 2^32+1 executes one round.
    let rounds = iterations as u32 as i32;
    if rounds <= 0 {
        return Err(WorkError::LowLevel);
    }
    let rounds = rounds as u32;
    let out_len = usize::try_from(out_len).map_err(|_| WorkError::Allocation)?;
    let mut output = Vec::new();
    output
        .try_reserve_exact(out_len)
        .map_err(|_| WorkError::Allocation)?;
    output.resize(out_len, 0);

    match digest {
        Digest::Sha1 => pbkdf2::pbkdf2_hmac::<Sha1>(password, salt, rounds, &mut output),
        Digest::Sha224 => pbkdf2::pbkdf2_hmac::<Sha224>(password, salt, rounds, &mut output),
        Digest::Sha256 => pbkdf2::pbkdf2_hmac::<Sha256>(password, salt, rounds, &mut output),
        Digest::Sha384 => pbkdf2::pbkdf2_hmac::<Sha384>(password, salt, rounds, &mut output),
        Digest::Sha512 => pbkdf2::pbkdf2_hmac::<Sha512>(password, salt, rounds, &mut output),
        Digest::Sha512_224 => {
            pbkdf2::pbkdf2_hmac::<Sha512_224>(password, salt, rounds, &mut output)
        }
        Digest::Sha512_256 => {
            pbkdf2::pbkdf2_hmac::<Sha512_256>(password, salt, rounds, &mut output)
        }
    }

    if cancel.is_cancelled() {
        Err(WorkError::Cancelled)
    } else {
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_otp_eligible_digest_vectors() {
        let vectors = [
            (
                Digest::Sha1,
                "4b007901b765489abead49d926f721d065a429c12e463f6c4cd79401085b03db",
            ),
            (
                Digest::Sha224,
                "218c453bf90635bd0a21a75d172703ff6108ef603f65bb821aedade1d6961683",
            ),
            (
                Digest::Sha256,
                "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a",
            ),
            (
                Digest::Sha384,
                "559726be38db125bc85ed7895f6e3cf574c7a01c080c3447db1e8a76764deb3c",
            ),
            (
                Digest::Sha512,
                "d197b1b33db0143e018b12f3d1d1479e6cdebdcc97c5c0f87f6902e072f457b5",
            ),
            (
                Digest::Sha512_224,
                "ed54af699cc307e08965098bda5ff4e41ea1931f46da771c1ea9128e52f91ade",
            ),
            (
                Digest::Sha512_256,
                "f2fbe5f8ec3618bb145279a8c6a8dfa476c282a3ed53d8c257d51ce021d3877d",
            ),
        ];
        for (digest, expected) in vectors {
            let derived = derive_key(
                digest,
                b"password",
                b"salt",
                4096,
                32,
                &CancelToken::never(),
            )
            .expect("pinned OTP digest vector derives");
            let got: String = derived.iter().map(|byte| format!("{byte:02x}")).collect();
            assert_eq!(got, expected, "{digest:?}");
        }
    }

    #[test]
    fn digest_eligibility_and_backend_narrowing_match_otp() {
        for name in [
            "sha",
            "sha224",
            "sha256",
            "sha384",
            "sha512",
            "sha512_224",
            "sha512_256",
        ] {
            assert!(Digest::public(name).is_some());
        }
        for name in ["sha1", "sha3_256", "md5", "sm3", "blake2b", "unknown"] {
            assert!(Digest::public(name).is_none());
        }
        let digest = Digest::Sha1;
        assert_eq!(
            derive_key(digest, b"p", b"s", 1_u64 << 32, 1, &CancelToken::never()),
            Err(WorkError::LowLevel),
        );
        assert_eq!(
            derive_key(
                digest,
                b"p",
                b"s",
                (1_u64 << 32) + 1,
                1,
                &CancelToken::never()
            ),
            Ok(vec![0x84]),
        );
    }
}
