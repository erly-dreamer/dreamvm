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
//! (`pbkdf2_hmac.c`). DREAM runs the same small requests in the call and
//! derives a larger one as a [`Job`] in bounded steps over the calling
//! process's own scheduler turns, publishing the key when the last step ends.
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
//! salt. DREAM preserves that order. The job allocates its output once, before
//! the first round, and reuses fixed digest-sized buffers for every round.

use hmac::{Hmac, Mac};
use sha1::Sha1;
use sha2::{Sha224, Sha256, Sha384, Sha512, Sha512_224, Sha512_256};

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
}

/// The HMAC key schedule for each eligible digest.
enum Prf {
    Sha1(Hmac<Sha1>),
    Sha224(Hmac<Sha224>),
    Sha256(Hmac<Sha256>),
    Sha384(Hmac<Sha384>),
    Sha512(Hmac<Sha512>),
    Sha512_224(Hmac<Sha512_224>),
    Sha512_256(Hmac<Sha512_256>),
}

/// A PBKDF2 derivation that runs in bounded steps (RFC 8018 section 5.2).
///
/// OTP hands a request over [`Self::DIRECT_MAX_ITERATIONS`] iterations or
/// [`Self::DIRECT_MAX_LENGTH`] bytes to a dirty CPU scheduler; this runtime
/// instead advances the job a bounded number of HMAC rounds per scheduler turn.
/// The job holds the HMAC key schedule, not the password, and the output buffer
/// is allocated in full before any round runs.
pub(crate) struct Job {
    prf: Prf,
    salt: Vec<u8>,
    rounds: u32,
    out: Vec<u8>,
    /// Index of the output block being derived.
    block: usize,
    /// HMAC rounds already run for `block`; `0` before its first round.
    done: u32,
    /// `U_done` of the current block.
    u: Vec<u8>,
    /// Running XOR of the current block's `U` values.
    t: Vec<u8>,
}

impl Job {
    /// A request of at most this many iterations and bytes of output runs on
    /// the calling turn in OTP too (`pbkdf2_hmac.c`).
    pub(crate) const DIRECT_MAX_ITERATIONS: u64 = 100;
    pub(crate) const DIRECT_MAX_LENGTH: u64 = 64;

    /// Whether OTP runs this request without leaving the ordinary scheduler.
    pub(crate) fn is_direct(iterations: u64, out_len: u64) -> bool {
        iterations <= Self::DIRECT_MAX_ITERATIONS && out_len <= Self::DIRECT_MAX_LENGTH
    }

    /// Validates the request and allocates its output; no round has run.
    pub(crate) fn new(
        digest: Digest,
        password: &[u8],
        salt: &[u8],
        iterations: u64,
        out_len: u64,
    ) -> Result<Self, WorkError> {
        // OTP validates an ErlNifUInt64, then passes it to OpenSSL's signed C
        // `int` parameter. Preserve the pinned Linux build's low-32-bit narrowing:
        // a non-positive narrowed value is a low-level failure, while (for
        // example) 2^32+1 executes one round.
        let rounds = iterations as u32 as i32;
        if rounds <= 0 {
            return Err(WorkError::LowLevel);
        }
        let out_len = usize::try_from(out_len).map_err(|_| WorkError::Allocation)?;
        let mut out = Vec::new();
        out.try_reserve_exact(out_len)
            .map_err(|_| WorkError::Allocation)?;
        out.resize(out_len, 0);
        // HMAC accepts a key of any length.
        let prf = match digest {
            Digest::Sha1 => Prf::Sha1(Hmac::new_from_slice(password).map_err(key_error)?),
            Digest::Sha224 => Prf::Sha224(Hmac::new_from_slice(password).map_err(key_error)?),
            Digest::Sha256 => Prf::Sha256(Hmac::new_from_slice(password).map_err(key_error)?),
            Digest::Sha384 => Prf::Sha384(Hmac::new_from_slice(password).map_err(key_error)?),
            Digest::Sha512 => Prf::Sha512(Hmac::new_from_slice(password).map_err(key_error)?),
            Digest::Sha512_224 => {
                Prf::Sha512_224(Hmac::new_from_slice(password).map_err(key_error)?)
            }
            Digest::Sha512_256 => {
                Prf::Sha512_256(Hmac::new_from_slice(password).map_err(key_error)?)
            }
        };
        let mut salt_copy = Vec::new();
        salt_copy
            .try_reserve_exact(salt.len())
            .map_err(|_| WorkError::Allocation)?;
        salt_copy.extend_from_slice(salt);
        Ok(Self {
            prf,
            salt: salt_copy,
            rounds: rounds as u32,
            out,
            block: 0,
            done: 0,
            u: Vec::new(),
            t: Vec::new(),
        })
    }

    /// Whether every output byte has been derived.
    pub(crate) fn is_done(&self) -> bool {
        self.block * self.digest_len() >= self.out.len()
    }

    fn digest_len(&self) -> usize {
        match &self.prf {
            Prf::Sha1(_) => 20,
            Prf::Sha224(_) | Prf::Sha512_224(_) => 28,
            Prf::Sha256(_) | Prf::Sha512_256(_) => 32,
            Prf::Sha384(_) => 48,
            Prf::Sha512(_) => 64,
        }
    }

    /// Runs at most `max_rounds` HMAC rounds and returns how many it ran.
    /// A finished job runs none.
    pub(crate) fn advance(&mut self, max_rounds: u64) -> u64 {
        let mut ran = 0;
        while ran < max_rounds && !self.is_done() {
            let remaining = u64::from(self.rounds - self.done);
            let n = (max_rounds - ran).min(remaining);
            // `n <= remaining <= u32::MAX`
            ran += self.run_rounds(n as u32);
            if self.done == self.rounds {
                self.finish_block();
            }
        }
        ran
    }

    /// Runs `n` rounds of the current block, starting it first when `done == 0`.
    fn run_rounds(&mut self, n: u32) -> u64 {
        macro_rules! run {
            ($prf:expr) => {{
                let mut remaining = n;
                if self.done == 0 {
                    // U_1 = HMAC(P, S || INT(i)), INT being 32-bit big-endian from 1.
                    let mut mac = $prf.clone();
                    mac.update(&self.salt);
                    mac.update(&(self.block as u32 + 1).to_be_bytes());
                    self.u = mac.finalize().into_bytes().to_vec();
                    self.t = self.u.clone();
                    self.done = 1;
                    remaining -= 1;
                }
                for _ in 0..remaining {
                    // U_j = HMAC(P, U_{j-1}); T ^= U_j.
                    let mut mac = $prf.clone();
                    mac.update(&self.u);
                    let next = mac.finalize().into_bytes();
                    for ((u, t), next) in self.u.iter_mut().zip(self.t.iter_mut()).zip(next) {
                        *u = next;
                        *t ^= next;
                    }
                }
                self.done += remaining;
            }};
        }
        match &self.prf {
            Prf::Sha1(prf) => run!(prf),
            Prf::Sha224(prf) => run!(prf),
            Prf::Sha256(prf) => run!(prf),
            Prf::Sha384(prf) => run!(prf),
            Prf::Sha512(prf) => run!(prf),
            Prf::Sha512_224(prf) => run!(prf),
            Prf::Sha512_256(prf) => run!(prf),
        }
        u64::from(n)
    }

    /// Moves the finished block's `T` into the output and starts the next.
    fn finish_block(&mut self) {
        let start = self.block * self.t.len();
        let len = self.t.len().min(self.out.len() - start);
        self.out[start..start + len].copy_from_slice(&self.t[..len]);
        self.block += 1;
        self.done = 0;
    }

    /// The derived key. Complete only once [`Self::is_done`].
    pub(crate) fn key(&self) -> &[u8] {
        &self.out
    }
}

/// HMAC takes keys of any length, so this cannot occur; it fails the call
/// instead of panicking if a dependency ever changes that.
fn key_error(_: hmac::digest::InvalidLength) -> WorkError {
    WorkError::LowLevel
}

/// Derives the whole key in one call.
#[cfg(test)]
pub(crate) fn derive_key(
    digest: Digest,
    password: &[u8],
    salt: &[u8],
    iterations: u64,
    out_len: u64,
) -> Result<Vec<u8>, WorkError> {
    let mut job = Job::new(digest, password, salt, iterations, out_len)?;
    job.advance(u64::MAX);
    Ok(job.key().to_vec())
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
            let derived = derive_key(digest, b"password", b"salt", 4096, 32)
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
            derive_key(digest, b"p", b"s", 1_u64 << 32, 1),
            Err(WorkError::LowLevel),
        );
        assert_eq!(
            derive_key(digest, b"p", b"s", (1_u64 << 32) + 1, 1),
            Ok(vec![0x84]),
        );
    }

    /// A job advanced in uneven steps derives exactly what the `pbkdf2` crate
    /// does for the same request, whatever the digest size, output length
    /// (below, at, and above one or several blocks) and step size.
    #[test]
    fn stepped_job_matches_the_pbkdf2_crate_for_every_digest() {
        fn reference(digest: Digest, rounds: u32, out: &mut [u8]) {
            let (p, s) = (b"pass\x00word".as_slice(), b"NaCl".as_slice());
            match digest {
                Digest::Sha1 => pbkdf2::pbkdf2_hmac::<Sha1>(p, s, rounds, out),
                Digest::Sha224 => pbkdf2::pbkdf2_hmac::<Sha224>(p, s, rounds, out),
                Digest::Sha256 => pbkdf2::pbkdf2_hmac::<Sha256>(p, s, rounds, out),
                Digest::Sha384 => pbkdf2::pbkdf2_hmac::<Sha384>(p, s, rounds, out),
                Digest::Sha512 => pbkdf2::pbkdf2_hmac::<Sha512>(p, s, rounds, out),
                Digest::Sha512_224 => pbkdf2::pbkdf2_hmac::<Sha512_224>(p, s, rounds, out),
                Digest::Sha512_256 => pbkdf2::pbkdf2_hmac::<Sha512_256>(p, s, rounds, out),
            }
        }
        for digest in [
            Digest::Sha1,
            Digest::Sha224,
            Digest::Sha256,
            Digest::Sha384,
            Digest::Sha512,
            Digest::Sha512_224,
            Digest::Sha512_256,
        ] {
            for out_len in [1_usize, 20, 28, 32, 33, 64, 65, 130] {
                for (rounds, step) in [(1_u32, 1_u64), (2, 1), (7, 3), (50, 7), (50, 1_000)] {
                    let mut expected = vec![0; out_len];
                    reference(digest, rounds, &mut expected);
                    let mut job = Job::new(
                        digest,
                        b"pass\x00word",
                        b"NaCl",
                        u64::from(rounds),
                        out_len as u64,
                    )
                    .unwrap();
                    let mut ran = 0;
                    while !job.is_done() {
                        let n = job.advance(step);
                        assert!(
                            n >= 1 && n <= step,
                            "a step runs 1..={step} rounds, ran {n}"
                        );
                        ran += n;
                    }
                    let blocks = out_len.div_ceil(match digest {
                        Digest::Sha1 => 20,
                        Digest::Sha224 | Digest::Sha512_224 => 28,
                        Digest::Sha256 | Digest::Sha512_256 => 32,
                        Digest::Sha384 => 48,
                        Digest::Sha512 => 64,
                    });
                    assert_eq!(ran, u64::from(rounds) * blocks as u64);
                    assert_eq!(job.advance(10), 0, "a finished job runs no more rounds");
                    assert_eq!(
                        job.key(),
                        expected.as_slice(),
                        "{digest:?} len={out_len} rounds={rounds} step={step}"
                    );
                }
            }
        }
    }

    #[test]
    fn small_requests_match_otps_direct_threshold() {
        assert!(Job::is_direct(100, 64));
        assert!(!Job::is_direct(101, 64));
        assert!(!Job::is_direct(100, 65));
        assert!(!Job::is_direct(600_000, 32));
    }
}
