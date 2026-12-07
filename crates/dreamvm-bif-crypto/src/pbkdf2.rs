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

use crate::cipher_selected::DirectBinOut;
use dreamvm_core_heap::OriginAlloc;
use dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT;
use dreamvm_core_heap::region::TrackedBinVec;
use hmac::digest::OutputSizeUser;
use hmac::digest::core_api::BlockSizeUser;
use hmac::digest::typenum::Unsigned;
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

/// One digest's HMAC, from password normalization through the rounds.
///
/// Setup is incremental so a long password or salt is hashed in budgeted
/// chunks rather than in one unbudgeted call: a password longer than the
/// digest's block is hashed into the HMAC key chunk by chunk (the RFC 2104
/// key normalization `HMAC` performs itself for such keys), and the salt is
/// absorbed once into a keyed state that every output block then clones to
/// append its own counter.
trait Prf: Send {
    /// Bytes of the digest's output.
    fn digest_len(&self) -> usize;
    /// Advances setup by at most `compressions` hash compressions and returns
    /// those spent; a call makes progress while setup is incomplete.
    fn setup(&mut self, compressions: u64) -> u64;
    /// Whether setup is complete and the rounds may run.
    fn is_ready(&self) -> bool;
    /// `U_1 = HMAC(P, S || INT(counter))` into `u` and `t`.
    fn first_round(&self, counter: u32, u: &mut [u8], t: &mut [u8]);
    /// `n` rounds of `U_j = HMAC(P, U_{j-1})`, folding each into `t`.
    fn rounds(&self, n: u32, u: &mut [u8], t: &mut [u8]);
}

macro_rules! prf {
    ($name:ident, $digest:ty) => {
        struct $name {
            /// The password while a long one is being hashed into the key.
            password: Vec<u8>,
            salt: Vec<u8>,
            /// Bytes of `password` or `salt` already absorbed.
            at: usize,
            stage: Stage,
            key_hasher: $digest,
            /// The HMAC keyed by the password.
            keyed: Option<Hmac<$digest>>,
            /// `keyed` with the salt absorbed.
            salted: Option<Hmac<$digest>>,
        }

        impl $name {
            const BLOCK: usize = <<$digest as BlockSizeUser>::BlockSize as Unsigned>::USIZE;

            fn new(password: &[u8], salt: Vec<u8>) -> Result<Self, WorkError> {
                let mut machine = Self {
                    password: Vec::new(),
                    salt,
                    at: 0,
                    stage: Stage::Salt,
                    key_hasher: <$digest as hmac::digest::Digest>::new(),
                    keyed: None,
                    salted: None,
                };
                if password.len() > Self::BLOCK {
                    machine.password = copy_fallibly(password)?;
                    machine.stage = Stage::Key;
                } else {
                    // A key within one block is keyed directly: two compressions.
                    machine.keyed = Some(Hmac::new_from_slice(password).map_err(key_error)?);
                    machine.salted = machine.keyed.clone();
                }
                Ok(machine)
            }
        }

        impl Drop for $name {
            fn drop(&mut self) {
                p256::elliptic_curve::zeroize::Zeroize::zeroize(&mut self.password);
            }
        }

        impl Prf for $name {
            fn digest_len(&self) -> usize {
                <<$digest as OutputSizeUser>::OutputSize as Unsigned>::USIZE
            }

            fn setup(&mut self, compressions: u64) -> u64 {
                let chunk = usize::try_from(compressions)
                    .unwrap_or(usize::MAX)
                    .saturating_mul(Self::BLOCK)
                    .max(Self::BLOCK);
                match self.stage {
                    Stage::Key => {
                        let end = self.password.len().min(self.at.saturating_add(chunk));
                        hmac::digest::Digest::update(
                            &mut self.key_hasher,
                            &self.password[self.at..end],
                        );
                        let spent = ((end - self.at) / Self::BLOCK) as u64;
                        self.at = end;
                        if end == self.password.len() {
                            p256::elliptic_curve::zeroize::Zeroize::zeroize(&mut self.password);
                            self.password = Vec::new();
                            let key = hmac::digest::Digest::finalize_reset(&mut self.key_hasher);
                            // The digest is within one block, so HMAC takes it as is.
                            self.keyed = Hmac::new_from_slice(&key).ok();
                            self.at = 0;
                            self.stage = Stage::Salt;
                        }
                        spent
                    }
                    Stage::Salt => {
                        let Some(keyed) = &self.keyed else {
                            self.stage = Stage::Ready;
                            return 0;
                        };
                        let salted = self.salted.get_or_insert_with(|| keyed.clone());
                        let end = self.salt.len().min(self.at.saturating_add(chunk));
                        Mac::update(salted, &self.salt[self.at..end]);
                        let spent = ((end - self.at) / Self::BLOCK) as u64;
                        self.at = end;
                        if end == self.salt.len() {
                            self.salt = Vec::new();
                            self.stage = Stage::Ready;
                        }
                        spent
                    }
                    Stage::Ready => 0,
                }
            }

            fn is_ready(&self) -> bool {
                self.stage == Stage::Ready
            }

            fn first_round(&self, counter: u32, u: &mut [u8], t: &mut [u8]) {
                let mut mac = self.salted.clone().expect("setup complete");
                Mac::update(&mut mac, &counter.to_be_bytes());
                u.copy_from_slice(&mac.finalize().into_bytes());
                t.copy_from_slice(u);
            }

            fn rounds(&self, n: u32, u: &mut [u8], t: &mut [u8]) {
                let keyed = self.keyed.as_ref().expect("setup complete");
                for _ in 0..n {
                    let mut mac = keyed.clone();
                    Mac::update(&mut mac, u);
                    let next = mac.finalize().into_bytes();
                    for ((u, t), next) in u.iter_mut().zip(t.iter_mut()).zip(next) {
                        *u = next;
                        *t ^= next;
                    }
                }
            }
        }
    };
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Hashing a password longer than the block into the HMAC key.
    Key,
    /// Absorbing the salt into the keyed HMAC.
    Salt,
    Ready,
}

prf!(PrfSha1, Sha1);
prf!(PrfSha224, Sha224);
prf!(PrfSha256, Sha256);
prf!(PrfSha384, Sha384);
prf!(PrfSha512, Sha512);
prf!(PrfSha512_224, Sha512_224);
prf!(PrfSha512_256, Sha512_256);

/// A fallible copy: a request's password and salt are bounded by the binaries
/// that hold them, but the copy must fail the call rather than the process.
fn copy_fallibly(bytes: &[u8]) -> Result<Vec<u8>, WorkError> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len())
        .map_err(|_| WorkError::Allocation)?;
    copy.extend_from_slice(bytes);
    Ok(copy)
}

/// A PBKDF2 derivation that runs in bounded steps (RFC 8018 section 5.2).
///
/// OTP hands a request over [`Self::DIRECT_MAX_ITERATIONS`] iterations or
/// [`Self::DIRECT_MAX_LENGTH`] bytes to a dirty CPU scheduler; this runtime
/// instead advances the job a bounded amount of work per scheduler turn. Work
/// is counted in rounds, one round being two hash compressions: an HMAC round,
/// or two compressions of the password or salt being hashed. The output is
/// reserved in full before any work runs. A key over the on-heap binary limit is
/// tracked binary memory, so it counts against the isolate while the job is
/// parked and moves into the heap without a copy; a smaller key is an ordinary
/// buffer, as it becomes a heap binary and never an off-heap quota charge.
pub(crate) struct Job {
    prf: Box<dyn Prf>,
    rounds: u32,
    /// The key, filled one finished block at a time into its reserved space.
    out: KeyBuf,
    out_len: usize,
    /// Index of the output block being derived.
    block: usize,
    /// HMAC rounds already run for `block`; `0` before its first round.
    done: u32,
    /// `U_done` of the current block.
    u: [u8; MAX_DIGEST_LEN],
    /// Running XOR of the current block's `U` values.
    t: [u8; MAX_DIGEST_LEN],
}

const MAX_DIGEST_LEN: usize = 64;

/// The key under construction.
enum KeyBuf {
    /// At most [`ON_HEAP_BIN_LIMIT`] bytes: published as a heap binary.
    Heap(Vec<u8>),
    /// Larger: the quota-charged backing the published binary keeps.
    Tracked(TrackedBinVec),
}

impl KeyBuf {
    fn with_capacity(len: usize) -> Result<Self, WorkError> {
        if len <= ON_HEAP_BIN_LIMIT {
            let mut out = Vec::new();
            out.try_reserve_exact(len)
                .map_err(|_| WorkError::Allocation)?;
            return Ok(Self::Heap(out));
        }
        let mut out: TrackedBinVec = Vec::new_in(OriginAlloc::new());
        out.try_reserve_exact(len)
            .map_err(|_| WorkError::Allocation)?;
        Ok(Self::Tracked(out))
    }

    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Heap(v) => v,
            Self::Tracked(v) => v,
        }
    }
}

impl Job {
    /// A request of at most this many iterations and bytes of output runs on
    /// the calling turn in OTP too (`pbkdf2_hmac.c`).
    pub(crate) const DIRECT_MAX_ITERATIONS: u64 = 100;
    pub(crate) const DIRECT_MAX_LENGTH: u64 = 64;
    /// OTP does not weigh the password or salt; this runtime runs a request
    /// inline only when hashing them stays within a few hundred compressions.
    pub(crate) const DIRECT_MAX_INPUT: usize = 16 * 1024;

    /// Whether the request runs in the call: OTP runs it without leaving the
    /// ordinary scheduler and its password and salt are small.
    pub(crate) fn is_direct(iterations: u64, out_len: u64, input_len: usize) -> bool {
        iterations <= Self::DIRECT_MAX_ITERATIONS
            && out_len <= Self::DIRECT_MAX_LENGTH
            && input_len <= Self::DIRECT_MAX_INPUT
    }

    /// Validates the request and reserves its output; no round has run. The
    /// caller has admitted `out_len` against the isolate's binary quota, which
    /// this reservation consumes.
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
        let out = KeyBuf::with_capacity(out_len)?;
        let salt = copy_fallibly(salt)?;
        let prf: Box<dyn Prf> = match digest {
            Digest::Sha1 => Box::new(PrfSha1::new(password, salt)?),
            Digest::Sha224 => Box::new(PrfSha224::new(password, salt)?),
            Digest::Sha256 => Box::new(PrfSha256::new(password, salt)?),
            Digest::Sha384 => Box::new(PrfSha384::new(password, salt)?),
            Digest::Sha512 => Box::new(PrfSha512::new(password, salt)?),
            Digest::Sha512_224 => Box::new(PrfSha512_224::new(password, salt)?),
            Digest::Sha512_256 => Box::new(PrfSha512_256::new(password, salt)?),
        };
        Ok(Self {
            prf,
            rounds: rounds as u32,
            out,
            out_len,
            block: 0,
            done: 0,
            u: [0; MAX_DIGEST_LEN],
            t: [0; MAX_DIGEST_LEN],
        })
    }

    /// Whether every output byte has been derived.
    pub(crate) fn is_done(&self) -> bool {
        self.out.as_slice().len() >= self.out_len
    }

    /// Runs at most `max_rounds` rounds of work and returns how many it ran.
    /// A finished job runs none.
    pub(crate) fn advance(&mut self, max_rounds: u64) -> u64 {
        let mut ran = 0;
        while ran < max_rounds && !self.is_done() {
            if !self.prf.is_ready() {
                let compressions = self.prf.setup((max_rounds - ran).saturating_mul(2));
                ran += compressions.div_ceil(2);
                continue;
            }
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
        let len = self.prf.digest_len();
        let (u, t) = (&mut self.u[..len], &mut self.t[..len]);
        let mut remaining = n;
        if self.done == 0 {
            // U_1 = HMAC(P, S || INT(i)), INT being 32-bit big-endian from 1.
            self.prf.first_round(self.block as u32 + 1, u, t);
            self.done = 1;
            remaining -= 1;
        }
        self.prf.rounds(remaining, u, t);
        self.done += remaining;
        u64::from(n)
    }

    /// Appends the finished block's `T` to the output and starts the next.
    fn finish_block(&mut self) {
        let len = self
            .prf
            .digest_len()
            .min(self.out_len - self.out.as_slice().len());
        let block = &self.t[..len];
        match &mut self.out {
            KeyBuf::Heap(v) => v.extend_from_slice(block),
            KeyBuf::Tracked(v) => v.extend_from_slice(block),
        }
        self.block += 1;
        self.done = 0;
    }

    /// The derived key. Complete only once [`Self::is_done`].
    pub(crate) fn key(&self) -> &[u8] {
        self.out.as_slice()
    }

    /// Moves the derived key out, leaving the job empty.
    pub(crate) fn take_key(&mut self) -> DirectBinOut {
        match core::mem::replace(&mut self.out, KeyBuf::Heap(Vec::new())) {
            KeyBuf::Heap(v) => DirectBinOut::Owned(v),
            KeyBuf::Tracked(v) => DirectBinOut::Tracked(v),
        }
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
                    assert_eq!(
                        ran,
                        u64::from(rounds) * blocks as u64,
                        "short inputs cost no setup rounds"
                    );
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
        assert!(Job::is_direct(100, 64, 0));
        assert!(!Job::is_direct(101, 64, 0));
        assert!(!Job::is_direct(100, 65, 0));
        assert!(!Job::is_direct(600_000, 32, 0));
        // OTP ignores the password and salt; a large input is sliced here.
        assert!(Job::is_direct(100, 64, Job::DIRECT_MAX_INPUT));
        assert!(!Job::is_direct(1, 1, Job::DIRECT_MAX_INPUT + 1));
    }

    /// A password longer than the digest's block and a salt of several blocks
    /// derive what the `pbkdf2` crate does, however finely the work is stepped,
    /// and the hashing of both is billed by the bytes it covers.
    #[test]
    fn long_password_and_salt_are_hashed_in_budgeted_steps() {
        let password: Vec<u8> = (0..1000_u32).map(|i| (i % 251) as u8).collect();
        let salt: Vec<u8> = (0..700_u32).map(|i| (i % 241) as u8).collect();
        for digest in [Digest::Sha1, Digest::Sha256, Digest::Sha512] {
            let mut expected = [0u8; 40];
            match digest {
                Digest::Sha1 => pbkdf2::pbkdf2_hmac::<Sha1>(&password, &salt, 3, &mut expected),
                Digest::Sha256 => {
                    pbkdf2::pbkdf2_hmac::<Sha256>(&password, &salt, 3, &mut expected);
                }
                _ => pbkdf2::pbkdf2_hmac::<Sha512>(&password, &salt, 3, &mut expected),
            }
            for step in [1_u64, 5, 1_000] {
                let mut job = Job::new(digest, &password, &salt, 3, 40).unwrap();
                let mut setup_steps = 0;
                while !job.prf.is_ready() {
                    let n = job.advance(step);
                    assert!((1..=step).contains(&n), "{digest:?} step {step} ran {n}");
                    setup_steps += 1;
                }
                // Both inputs together span a dozen or more compressions even for
                // SHA-512, so a one-round step needs several steps to get through them.
                if step == 1 {
                    assert!(setup_steps > 4, "{digest:?}: {setup_steps} setup steps");
                }
                job.advance(u64::MAX);
                assert_eq!(job.key(), expected, "{digest:?} step {step}");
            }
        }
    }
}
