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
//! the ordinary scheduler. Larger requests run as dirty CPU work. DREAM uses
//! the same threshold: larger derivations park the BEAM process and run on the
//! VM's bounded blocking-worker pool. The worker returns plain bytes and the
//! resumed process constructs the binary term.
//!
//! ## Digest eligibility (OTP-29 contract)
//!
//! OTP's `pbkdf2_hmac` NIF gates the digest on the `PBKDF2_ELIGIBLE_DIGEST`
//! flag, which is set on exactly the SHA-1 + SHA-2 family:
//! `sha, sha224, sha256, sha384, sha512, sha512_224, sha512_256`.
//! Every other digest (`sha3_*`, `md5`, `md4`, `ripemd160`, `sm3`,
//! `blake2b`, `blake2s`, the SHAKE XOFs) raises `error:badarg` ("Not
//! eligible digest type"). The `sha1` alias is also rejected: OTP's C digest
//! decoder only registers the atom `sha`, so `sha1` raises `error:badarg`
//! "Bad digest type". DREAM is restricted to OTP's eligible set, probed
//! live against OTP 29.0.5.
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
//! - `error:error` when a positive `uint64` cannot be executed by OpenSSL's
//!   narrower iteration parameter or the output binary cannot be allocated.
//!
//! OTP validates `Iterations` and `Length` before the digest, password, and
//! salt. DREAM preserves that order. Its RustCrypto backend fills one output
//! allocation in place; it does not allocate a digest-sized `Vec` per round.

use num_traits::ToPrimitive;
use sha1::Sha1;
use sha2::{Sha224, Sha256, Sha384, Sha512, Sha512_224, Sha512_256};

use dreamvm_error::{Exception, NativeOutcome};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
use dreamvm_resources::CancelToken;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedBinaryBytes;
use dreamvm_term::{ReprView, Term};

use crate::hash::atom_badarg;

/// OTP's direct-call ceiling from `lib/crypto/c_src/pbkdf2_hmac.c`.
const DIRECT_ITERATIONS_MAX: u64 = 100;
const DIRECT_KEY_LENGTH_MAX: u64 = 64;

/// `crypto:pbkdf2_hmac(HashAlgo, Password, Salt, Iterations, Length) -> binary()`
///
/// # Errors
///
/// Raises `error:badarg` when `HashAlgo` is not a digest atom `crypto`
/// recognises, when `Password` or `Salt` is not `iodata()`, or when
/// `Iterations` or `Length` is not a positive integer.
#[dreamvm_bif_macro::bif(module = "crypto", name = "pbkdf2_hmac", arity = 5, cost = 100)]
pub fn bif_pbkdf2_hmac_5(
    hash_algo: Term,
    password: Term,
    salt: Term,
    iterations: Term,
    length: Term,
) -> Result<NativeOutcome, Exception> {
    // `pbkdf2_hmac_nif/5` validates these two scalar arguments before it
    // chooses the direct or dirty-CPU path. OTP's native body then validates
    // digest, password, and salt in that order; DREAM preserves the observable
    // order before scheduling so invalid calls never consume worker capacity.
    let iter_count = positive_u64(&iterations).ok_or_else(badarg)?;
    let out_len = positive_u64(&length).ok_or_else(badarg)?;
    let digest = match hash_algo.view() {
        ReprView::Atom(a) => Digest::public(a.atom().as_str()).ok_or_else(badarg)?,
        _ => return Err(badarg()),
    };
    let pw = binary_bytes(&password)?;
    let salt_bytes = binary_bytes(&salt)?;
    // The worker needs owned bytes after this call frame returns. Passwords and
    // salts are ordinarily small; preserving the existing one-time copies is
    // proportionate here. The unbounded cost fixed below is the iteration loop,
    // not an elaborate cross-thread transport for two binary arguments.

    let work = move |cancel| derive_key(digest, &pw, &salt_bytes, iter_count, out_len, &cancel);
    if !needs_blocking_worker(iter_count, out_len) {
        return finish_work(work(CancelToken::never())).map(NativeOutcome::Return);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        dreamvm_resources::native_trap::trap_blocking_with(work, finish_work, rust_panic_dead)
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        dreamvm_resources::native_trap::trap_blocking_resume_with(
            work,
            finish_work,
            |result| Box::new(Pbkdf2ResumeRecipe { result }),
            || Box::new(Pbkdf2ResumeRecipe::worker_dead()),
        )
    }
}

fn needs_blocking_worker(iterations: u64, out_len: u64) -> bool {
    iterations > DIRECT_ITERATIONS_MAX || out_len > DIRECT_KEY_LENGTH_MAX
}

fn badarg() -> Exception {
    Exception::error(Term::atom(atom_badarg().clone()))
}

fn error_atom_exception() -> Exception {
    let atom = erly_symbols::Atom::from_utf8(b"error").expect("static atom");
    Exception::error(Term::atom(atom))
}

fn rust_panic_exception() -> Exception {
    let atom = erly_symbols::Atom::from_utf8(b"rust_panic").expect("static atom");
    Exception::error(Term::atom(atom))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn rust_panic_dead() -> Result<Term, Exception> {
    Err(rust_panic_exception())
}

/// Decode the positive unsigned integer contract enforced by
/// `enif_get_uint64`.
fn positive_u64(term: &Term) -> Option<u64> {
    match term.view() {
        ReprView::Int(value) if value > 0 => Some(value as u64),
        ReprView::BigInt(value) => value.to_u64().filter(|value| *value > 0),
        _ => None,
    }
}

/// Extract the bytes of an actual `binary()` term, raising `badarg` otherwise.
///
/// OTP's `pbkdf2_hmac` wrapper does NOT `iolist_to_binary` Pass/Salt, so a
/// charlist or iolist raises `error:badarg` "Not binary". An empty binary is
/// accepted.
fn binary_bytes(term: &Term) -> Result<Vec<u8>, Exception> {
    match term.view() {
        ReprView::Binary(v) => Ok(v.to_vec()),
        _ => Err(badarg()),
    }
}

/// The SHA-1 + SHA-2 digests OTP marks as PBKDF2-eligible.
#[derive(Clone, Copy, Debug)]
enum Digest {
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
    fn public(name: &str) -> Option<Self> {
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

    /// Parse the internal PBES2 spelling, where `sha1` names the default PRF.
    fn internal(name: &str) -> Option<Self> {
        if name == "sha1" {
            Some(Self::Sha1)
        } else {
            Self::public(name)
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WorkError {
    /// OpenSSL reports a low-level failure when its signed iteration parameter
    /// cannot represent the validated `uint64`.
    LowLevel,
    /// The requested output binary cannot be allocated on this host.
    Allocation,
    /// The parked caller disappeared before or during the uninterruptible
    /// cryptographic primitive.
    Cancelled,
}

type WorkResult = Result<Vec<u8>, WorkError>;

#[cfg(feature = "term-heap-kernel-migration")]
struct Pbkdf2ResumeRecipe {
    result: WorkResult,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Pbkdf2ResumeRecipe {
    fn worker_dead() -> Self {
        Self {
            result: Err(WorkError::Cancelled),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for Pbkdf2ResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        match self.result {
            Ok(bytes) => context.return_term(|builder, roots| {
                debug_assert!(roots.is_empty());
                let binary = builder.binary(OwnedBinaryBytes::from_vec(bytes))?;
                builder.select_result(binary)
            }),
            Err(WorkError::LowLevel | WorkError::Allocation) => {
                crate::trap_resume::raise_atom(context, erly_symbols::Atom::known("error"))
            }
            Err(WorkError::Cancelled) => {
                crate::trap_resume::raise_atom(context, erly_symbols::Atom::known("rust_panic"))
            }
        }
    }
}

fn finish_work(result: WorkResult) -> Result<Term, Exception> {
    result.map(Term::binary).map_err(work_error_exception)
}

fn work_error_exception(error: WorkError) -> Exception {
    match error {
        WorkError::LowLevel | WorkError::Allocation => error_atom_exception(),
        WorkError::Cancelled => rust_panic_exception(),
    }
}

/// Fill the derived key in one allocation.
///
/// RustCrypto's implementation keeps each HMAC digest in fixed-size generic
/// arrays, eliminating the former per-round `Vec` allocation. The primitive
/// itself is not interruptible, so cancellation is checked immediately before
/// and after it, matching the crate's other wrapped cryptographic library
/// calls.
fn derive_key(
    digest: Digest,
    password: &[u8],
    salt: &[u8],
    iterations: u64,
    out_len: u64,
    cancel: &CancelToken,
) -> WorkResult {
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

/// Per-algorithm PBKDF2 helper used by the public BIF and PBES2.
///
/// Only the SHA-1 + SHA-2 family is wired -- the exact set OTP's
/// `pbkdf2_hmac` NIF accepts. The `sha1` alias is accepted *here* because the
/// internal PBES2 caller (`pki.rs`) uses it as the RFC-8018 default PRF; the
/// public BIF parser rejects that alias.
pub(crate) fn pbkdf2_hmac(
    algo: &str,
    pw: &[u8],
    salt: &[u8],
    iter: u32,
    out_len: usize,
) -> Result<Vec<u8>, Exception> {
    let digest = Digest::internal(algo).ok_or_else(badarg)?;
    derive_key(
        digest,
        pw,
        salt,
        u64::from(iter),
        out_len as u64,
        &CancelToken::never(),
    )
    .map_err(work_error_exception)
}

#[cfg(test)]
mod tests {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    use std::task::{Context, Poll};
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    use std::time::{Duration, Instant};

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    use dreamvm_resources::{async_bif, blocking_pool};

    use super::*;

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_recipe_exhausts_success_failure_cancel_and_death() {
        use dreamvm_error::ResumeContextTerminal;

        let rows = [
            (
                Pbkdf2ResumeRecipe {
                    result: Ok(vec![0x42; 96]),
                },
                true,
            ),
            (
                Pbkdf2ResumeRecipe {
                    result: Err(WorkError::LowLevel),
                },
                false,
            ),
            (
                Pbkdf2ResumeRecipe {
                    result: Err(WorkError::Allocation),
                },
                false,
            ),
            (
                Pbkdf2ResumeRecipe {
                    result: Err(WorkError::Cancelled),
                },
                false,
            ),
            (Pbkdf2ResumeRecipe::worker_dead(), false),
        ];
        for (recipe, returns) in rows {
            let (terminal, return_count, raise_count) = crate::trap_resume::probe_recipe(recipe);
            assert_eq!(terminal == ResumeContextTerminal::Returned, returns);
            assert_eq!(return_count, usize::from(returns));
            assert_eq!(raise_count, usize::from(!returns));
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn test_pid() -> dreamvm_term::Pid {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("static atom");
        dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 1, 0, 0))
    }

    fn public_call(iterations: i64, length: i64) -> Result<NativeOutcome, Exception> {
        bif_pbkdf2_hmac_5_inner(
            Term::atom(erly_symbols::Atom::from_utf8(b"sha256").unwrap()),
            Term::binary(b"password".to_vec()),
            Term::binary(b"salt".to_vec()),
            Term::int(iterations),
            Term::int(length),
        )
    }

    /// RFC 6070 test vector 1 for PBKDF2-HMAC-SHA1.
    #[test]
    fn rfc6070_sha1_vector1() {
        let dk = pbkdf2_hmac("sha", b"password", b"salt", 1, 20).unwrap();
        let expected = [
            0x0c, 0x60, 0xc8, 0x0f, 0x96, 0x1f, 0x0e, 0x71, 0xf3, 0xa9, 0xb5, 0x24, 0xaf, 0x60,
            0x12, 0x06, 0x2f, 0xe0, 0x37, 0xa6,
        ];
        assert_eq!(dk, expected);
    }

    /// RFC 6070 test vector 2 for PBKDF2-HMAC-SHA1.
    #[test]
    fn rfc6070_sha1_vector2() {
        let dk = pbkdf2_hmac("sha", b"password", b"salt", 2, 20).unwrap();
        let expected = [
            0xea, 0x6c, 0x01, 0x4d, 0xc7, 0x2d, 0x6f, 0x8c, 0xcd, 0x1e, 0xd9, 0x2a, 0xce, 0x1d,
            0x41, 0xf0, 0xd8, 0xde, 0x89, 0x57,
        ];
        assert_eq!(dk, expected);
    }

    /// RFC 7914 PBKDF2-HMAC-SHA256 test vector.
    #[test]
    fn pbkdf2_hmac_sha256_smoke() {
        let dk = pbkdf2_hmac("sha256", b"passwd", b"salt", 1, 64).unwrap();
        // Known good output from openssl PKCS5_PBKDF2_HMAC.
        // Generated locally; spot-checked against `python -m hashlib`.
        let expected_hex = "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc49ca9cccf179b645991664b39d77ef317c71b845b1e30bd509112041d3a19783";
        let actual_hex: String = dk.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(actual_hex, expected_hex);
    }

    /// Match OTP's `pbkdf2_hmac.c` direct/dirty threshold and prove that the
    /// dirty arm returns before doing the derivation on a scheduler thread.
    #[test]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn attributed_large_request_traps_and_small_request_stays_direct() {
        assert!(!needs_blocking_worker(100, 64));
        assert!(needs_blocking_worker(101, 64));
        assert!(needs_blocking_worker(100, 65));

        let accounting = std::sync::Arc::new(
            blocking_pool::BlockingPoolAccounting::with_known_pool_size(1),
        );
        blocking_pool::set_current(std::sync::Arc::clone(&accounting));
        async_bif::set_current_pid(test_pid());

        let small = public_call(100, 64).expect("small PBKDF2 request");
        assert!(
            matches!(small, NativeOutcome::Return(_)),
            "OTP keeps iter<=100 and keylen<=64 on the ordinary scheduler"
        );

        let large = public_call(101, 32).expect("large PBKDF2 admission");
        async_bif::clear_current_pid();
        blocking_pool::clear_current();

        let NativeOutcome::Trap(mut trap) = large else {
            panic!("scheduler-attributed PBKDF2 above OTP's threshold must trap");
        };
        let waker = std::task::Waker::noop();
        let mut context = Context::from_waker(waker);
        let deadline = Instant::now() + Duration::from_secs(2);
        let result = loop {
            match trap.as_mut().poll(&mut context) {
                Poll::Ready(result) => break result.expect("PBKDF2 completion"),
                Poll::Pending if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Poll::Pending => panic!("PBKDF2 trap did not complete"),
            }
        };
        assert!(
            matches!(result.view(), ReprView::Binary(bytes) if bytes.len() == 32),
            "resumed call must build the requested binary"
        );
        assert_eq!(
            accounting.in_flight(),
            0,
            "blocking-pool accounting must drain after completion"
        );
    }

    #[test]
    fn bad_iterations_returns_badarg() {
        let err = bif_pbkdf2_hmac_5_inner(
            Term::atom(erly_symbols::Atom::from_utf8(b"sha256").unwrap()),
            Term::binary(b"p".to_vec()),
            Term::binary(b"s".to_vec()),
            Term::int(0),
            Term::int(32),
        );
        assert!(err.is_err());
    }

    #[test]
    fn bad_length_returns_badarg() {
        let err = bif_pbkdf2_hmac_5_inner(
            Term::atom(erly_symbols::Atom::from_utf8(b"sha256").unwrap()),
            Term::binary(b"p".to_vec()),
            Term::binary(b"s".to_vec()),
            Term::int(1),
            Term::int(0),
        );
        assert!(err.is_err());
    }

    /// OTP-29 rejects an unknown digest with `error:badarg` (NOT `notsup`):
    /// pbkdf2 has no `notsup` path. `pbkdf2_hmac.c:36` "Bad digest type".
    #[test]
    fn unknown_algo_returns_badarg() {
        let err = bif_pbkdf2_hmac_5_inner(
            Term::atom(erly_symbols::Atom::from_utf8(b"unknown_algo").unwrap()),
            Term::binary(b"p".to_vec()),
            Term::binary(b"s".to_vec()),
            Term::int(1),
            Term::int(32),
        )
        .expect_err("unknown digest must raise");
        assert!(
            matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "reason must be badarg, got {:?}",
            err.value
        );
    }

    /// A real-but-ineligible digest (sha3 / md5 / blake2 / sm3) raises badarg,
    /// matching OTP 29's `PBKDF2_ELIGIBLE_DIGEST` gate. An earlier DREAM
    /// version derived a key here -- a claimed-but-wrong KDF.
    #[test]
    fn ineligible_real_digest_returns_badarg() {
        for algo in ["sha3_256", "md5", "blake2b", "sm3", "ripemd160", "sha1"] {
            let err = bif_pbkdf2_hmac_5_inner(
                Term::atom(erly_symbols::Atom::from_utf8(algo.as_bytes()).unwrap()),
                Term::binary(b"password".to_vec()),
                Term::binary(b"salt".to_vec()),
                Term::int(1),
                Term::int(20),
            )
            .expect_err(&format!("{algo} must raise badarg (ineligible digest)"));
            assert!(
                matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
                "{algo} reason must be badarg, got {:?}",
                err.value
            );
        }
    }
}
