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
//! Every other registered digest (`sha3_*`, `md5`, `md4`, `ripemd160`, `sm3`,
//! `blake2b`, `blake2s`, the SHAKE XOFs) raises the structured `badarg`
//! reason "Not eligible digest type". The `sha1` alias is also rejected:
//! OTP's C digest decoder only registers the atom `sha`, so `sha1` raises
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

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, TermNumber,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{Class, ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::native_trap::trap_blocking_resume_future_with;
use dreamvm_resources::CancelToken;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    OwnedBinaryBytes, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
};

/// OTP's direct-call ceiling from `lib/crypto/c_src/pbkdf2_hmac.c`.
const DIRECT_ITERATIONS_MAX: u64 = 100;
const DIRECT_KEY_LENGTH_MAX: u64 = 64;

#[cfg(feature = "term-heap-kernel-migration")]
fn raise<'call>(call: &mut NativeCall<'call>, reason: ExceptionSpec) -> NativeOutcome<'call> {
    call.raise(reason)
        .expect("a rejected PBKDF2 call leaves its exception terminal available")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn nif_badarg(line: i64, argument: i64, message: &'static str) -> ExceptionSpec {
    ExceptionSpec::CryptoNifError {
        file: "pbkdf2_hmac.c",
        kind: "badarg",
        line,
        argument,
        message,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn nif_error(line: i64, message: &'static str) -> ExceptionSpec {
    ExceptionSpec::CryptoNifError {
        file: "pbkdf2_hmac.c",
        kind: "error",
        line,
        argument: -1,
        message,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn projection_error(error: BifArgAccessRejection) -> ExceptionSpec {
    match error {
        BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation) => {
            ExceptionSpec::SystemLimit
        }
        _ => ExceptionSpec::RustPanic,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn read_positive_u64(
    args: BifArgs<'_>,
    index: usize,
    not_integer_line: i64,
    zero_line: i64,
) -> Result<u64, ExceptionSpec> {
    match args.with_term_ref(index, |value| value.as_number()) {
        Ok(Ok(Some(TermNumber::Integer(value)))) => match value.to_u64() {
            Some(0) => Err(nif_badarg(zero_line, index as i64, "Must be > 0")),
            Some(value) => Ok(value),
            None => Err(nif_badarg(not_integer_line, index as i64, "Not integer")),
        },
        Ok(Ok(_)) => Err(nif_badarg(not_integer_line, index as i64, "Not integer")),
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => Err(ExceptionSpec::SystemLimit),
        Ok(Err(_)) => Err(ExceptionSpec::RustPanic),
        Err(error) => Err(projection_error(error)),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn read_binary(args: BifArgs<'_>, index: usize) -> Result<Option<Vec<u8>>, ExceptionSpec> {
    match args.with_term_ref(index, |value| value.as_binary_bytes()) {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => Err(ExceptionSpec::SystemLimit),
        Ok(Err(_)) => Err(ExceptionSpec::RustPanic),
        Err(error) => Err(projection_error(error)),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn return_binary<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    bytes: Vec<u8>,
) -> NativeOutcome<'call> {
    match call.return_binary(args, bytes) {
        Ok(outcome) => outcome,
        Err(
            NativeCallInstallRejection::Allocation
            | NativeCallInstallRejection::Build(
                RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
            ),
        ) => raise(call, ExceptionSpec::SystemLimit),
        Err(_) => raise(call, ExceptionSpec::RustPanic),
    }
}

/// The private OTP NIF behind `crypto.beam:pbkdf2_hmac/5`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "pbkdf2_hmac_nif",
    arity = 5,
    cost = 100,
    visibility = "private_nif"
)]
pub fn bif_pbkdf2_hmac_nif_5_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    // `pbkdf2_hmac_nif/5` validates these two scalar arguments before it
    // chooses the direct or dirty-CPU path. OTP's native body then validates
    // digest, password, and salt in that order; DREAM preserves the observable
    // order before scheduling so invalid calls never consume worker capacity.
    let iter_count = match read_positive_u64(args, 3, 77, 79) {
        Ok(value) => value,
        Err(reason) => return raise(call, reason),
    };
    let out_len = match read_positive_u64(args, 4, 82, 84) {
        Ok(value) => value,
        Err(reason) => return raise(call, reason),
    };
    let digest = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(atom))) => match Digest::public(atom.as_str()) {
            Some(digest) => digest,
            None if Digest::registered_but_ineligible(atom.as_str()) => {
                return raise(call, nif_badarg(40, 0, "Not eligible digest type"));
            }
            None => return raise(call, nif_badarg(36, 0, "Bad digest type")),
        },
        Ok(Ok(None)) => return raise(call, nif_badarg(36, 0, "Bad digest type")),
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) => return raise(call, ExceptionSpec::RustPanic),
        Err(error) => return raise(call, projection_error(error)),
    };
    let pw = match read_binary(args, 1) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return raise(call, nif_badarg(43, 1, "Not binary")),
        Err(reason) => return raise(call, reason),
    };
    let salt_bytes = match read_binary(args, 2) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return raise(call, nif_badarg(46, 2, "Not binary")),
        Err(reason) => return raise(call, reason),
    };
    // The worker needs owned bytes after this call frame returns. Passwords and
    // salts are ordinarily small; preserving the existing one-time copies is
    // proportionate here. The unbounded cost fixed below is the iteration loop,
    // not an elaborate cross-thread transport for two binary arguments.

    if !needs_blocking_worker(iter_count, out_len) {
        return match derive_key(
            digest,
            &pw,
            &salt_bytes,
            iter_count,
            out_len,
            &CancelToken::never(),
        ) {
            Ok(bytes) => return_binary(call, args, bytes),
            Err(WorkError::LowLevel) => raise(call, nif_error(63, "Low-level call failed")),
            Err(WorkError::Allocation) => raise(call, nif_error(56, "Can't allocate binary")),
            Err(WorkError::Cancelled) => raise(call, ExceptionSpec::RustPanic),
        };
    }
    let work = move |cancel| derive_key(digest, &pw, &salt_bytes, iter_count, out_len, &cancel);
    match trap_blocking_resume_future_with(
        work,
        |result| -> Box<dyn ResumeRecipe + Send> { Box::new(Pbkdf2ResumeRecipe { result }) },
        || -> Box<dyn ResumeRecipe + Send> { Box::new(Pbkdf2ResumeRecipe::worker_dead()) },
    ) {
        Ok(future) => NativeOutcome::TrapFuture(future),
        Err(_) => raise(call, ExceptionSpec::SystemLimit),
    }
}

fn needs_blocking_worker(iterations: u64, out_len: u64) -> bool {
    iterations > DIRECT_ITERATIONS_MAX || out_len > DIRECT_KEY_LENGTH_MAX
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

    /// Registered by `digest.c`, but excluded by its PBKDF2 eligibility flag.
    fn registered_but_ineligible(name: &str) -> bool {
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
            Err(WorkError::LowLevel) => {
                raise_nif_error_on_resume(context, 63, "Low-level call failed")
            }
            Err(WorkError::Allocation) => {
                raise_nif_error_on_resume(context, 56, "Can't allocate binary")
            }
            Err(WorkError::Cancelled) => {
                crate::trap_resume::raise_atom(context, erly_symbols::Atom::known("rust_panic"))
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn raise_nif_error_on_resume(
    context: &mut ResumeContext<'_>,
    line: i64,
    message: &'static str,
) -> Result<ResumeDisposition, ResumeFailure> {
    fn charlist<'build>(
        builder: &mut dreamvm_term::TermBuilder<'build>,
        text: &'static str,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let mut list = builder.nil()?;
        for byte in text.bytes().rev() {
            let byte = builder.small(i64::from(byte))?;
            list = builder.cons(byte, list)?;
        }
        Ok(list)
    }

    context.raise_term(Class::Error, move |builder, roots| {
        debug_assert!(roots.is_empty());
        let kind = builder.atom(erly_symbols::Atom::known("error"))?;
        let file = charlist(builder, "pbkdf2_hmac.c")?;
        let line = builder.small(line)?;
        let argument = builder.small(-1)?;
        let details = builder.ordered_atom_map(&[
            (erly_symbols::Atom::known("c_file_line_num"), line),
            (erly_symbols::Atom::known("c_file_name"), file),
            (erly_symbols::Atom::known("c_function_arg_num"), argument),
        ])?;
        let message = charlist(builder, message)?;
        let reason = builder.tuple(&[kind, details, message])?;
        builder.select_result(reason)
    })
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

#[cfg(test)]
mod tests {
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

    #[test]
    fn direct_worker_boundary_matches_otp() {
        assert!(!needs_blocking_worker(100, 64));
        assert!(needs_blocking_worker(101, 64));
        assert!(needs_blocking_worker(100, 65));
    }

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
