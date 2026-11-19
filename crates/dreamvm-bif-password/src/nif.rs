//! Community-NIF-stub BIFs for the Elixir password-hashing libraries.
//!
//! DREAM has no C-NIF ABI. The dominant Phoenix/Elixir auth path
//! (`mix phx.gen.auth`) depends on `:bcrypt_elixir` and `:argon2_elixir`,
//! both of which ship a thin pure-Elixir wrapper (`Bcrypt.Base`,
//! `Argon2.Base`) over a C NIF kernel. DREAM loads the wrapper `.beam`
//! normally and replaces *only the NIF kernel* by intercepting the wrapper's
//! NIF-stub MFAs at the interpreter dispatch level (see
//! `dreamvm-interp::try_intercept_password_nif`) and routing them to the
//! native BIFs registered here. This is the same posture as intercepting
//! `prim_file`'s NIF surface rather than reimplementing `file.erl`.
//!
//! ## Pinned contracts
//!
//! Each MFA, argument term type (binary versus charlist), and return shape
//! matches the locked hex packages (`:bcrypt_elixir` 3.3.2 and
//! `:argon2_elixir` 4.1.3), so the upstream wrappers run unchanged. The
//! per-function docs below give the exact argument and return contract.
//!
//! The bcrypt and argon2 NIFs take some arguments as LATIN1 charlists (the
//! wrappers pass `:binary.bin_to_list/1` results) and copy strings into fixed
//! C buffers. A list longer than the buffer truncates rather than raising
//! `badarg`, matching the pinned C NIF's `enif_get_string` behaviour. This is
//! the executable package contract, not a bug to fix.

// `Elixir.Argon2.Base:hash_nif/10` is a BEAM NIF with a fixed 10-argument
// signature (pinned against the hex package's `ErlNifFunc` table). The arity
// is dictated by BEAM compat, not a design choice; the `#[bif]` macro
// faithfully reproduces it, so the generated wrapper trips
// `clippy::too_many_arguments`. Scope the allow to this module.
#![allow(clippy::too_many_arguments)]

use argon2::{Algorithm, Argon2, Block, Params, Version};
use base64::Engine;
use dreamvm_bif_traits::{
    BifArgs, ExceptionSpec, NativeBuild, NativeBuilt, NativeCall, NativeOutcome,
    RegionSetListVisit, TermRef, TermRefListItem,
};
use dreamvm_error::{
    Class, ExceptionFlags, OwnedException, OwnedExceptionTermLayout, ResumeContext,
    ResumeDisposition, ResumeFailure, ResumeFailureKind, ResumeRecipe, StackTrace,
};
use dreamvm_resources::CancelToken;
use dreamvm_resources::native_trap::trap_blocking_resume_future_with;
use dreamvm_term::{
    BuiltTerm, OwnedBinaryBytes, OwnedTerm, OwnedTermCohort, RegionSetTermBuildRejection,
    TermBuilder,
};
use erly_symbols::Atom;

#[derive(Debug)]
enum PasswordWorkError {
    Badarg,
    Cancelled,
}

type PasswordWork<T> = Result<T, PasswordWorkError>;

fn run_password_work<'call, T, Op, Build>(
    call: &mut NativeCall<'call>,
    op: Op,
    build: Build,
) -> NativeOutcome<'call>
where
    T: Send + 'static,
    Op: FnOnce(CancelToken) -> PasswordWork<T> + Send + 'static,
    Build: FnOnce(T) -> PasswordResumeResult + Send + 'static,
{
    match trap_blocking_resume_future_with(
        op,
        move |result| -> Box<dyn ResumeRecipe + Send> {
            Box::new(PasswordResumeRecipe::from_work(result, build))
        },
        || -> Box<dyn ResumeRecipe + Send> { Box::new(PasswordResumeRecipe::worker_dead()) },
    ) {
        Ok(future) => NativeOutcome::TrapFuture(future),
        Err(_) => selected_raise(call, ExceptionSpec::SystemLimit),
    }
}

enum PasswordResumeResult {
    Binary(Vec<u8>),
    Integer(i64),
    Argon2Hash(Argon2HashOutcome),
    Exception(PasswordResumeException),
}

enum PasswordResumeException {
    Badarg,
    RustPanic,
}

struct PasswordResumeRecipe {
    result: PasswordResumeResult,
}

impl PasswordResumeRecipe {
    fn from_work<T>(
        result: PasswordWork<T>,
        build: impl FnOnce(T) -> PasswordResumeResult,
    ) -> Self {
        let result = match result {
            Ok(value) => build(value),
            Err(PasswordWorkError::Badarg) => {
                PasswordResumeResult::Exception(PasswordResumeException::Badarg)
            }
            Err(PasswordWorkError::Cancelled) => {
                PasswordResumeResult::Exception(PasswordResumeException::RustPanic)
            }
        };
        Self { result }
    }

    fn worker_dead() -> Self {
        Self {
            result: PasswordResumeResult::Exception(PasswordResumeException::RustPanic),
        }
    }
}

fn resume_build_failure() -> ResumeFailure {
    ResumeFailure::new(ResumeFailureKind::Build, false)
}

fn owned_generic_error(atom: Atom) -> Result<OwnedException, ResumeFailure> {
    let layout = OwnedExceptionTermLayout::default();
    let terms = OwnedTermCohort::new(vec![OwnedTerm::portable_atom(atom)])
        .map_err(|_| resume_build_failure())?;
    OwnedException::from_term_cohort(
        Class::Error,
        ExceptionFlags::generic_error(),
        StackTrace::empty(),
        false,
        layout,
        terms,
    )
    .map_err(|_| resume_build_failure())
}

fn build_charlist<'build>(
    builder: &mut TermBuilder<'build>,
    bytes: Vec<u8>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut tail = builder.nil()?;
    for byte in bytes.into_iter().rev() {
        let head = builder.small(i64::from(byte))?;
        tail = builder.cons(head, tail)?;
    }
    Ok(tail)
}

impl ResumeRecipe for PasswordResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        match self.result {
            PasswordResumeResult::Binary(bytes) => context.return_term(|builder, roots| {
                debug_assert!(roots.is_empty());
                let binary = builder.binary(OwnedBinaryBytes::from_vec(bytes))?;
                builder.select_result(binary)
            }),
            PasswordResumeResult::Integer(value) => context.return_term(|builder, roots| {
                debug_assert!(roots.is_empty());
                let integer = builder.small(value)?;
                builder.select_result(integer)
            }),
            PasswordResumeResult::Argon2Hash(outcome) => context.return_term(|builder, roots| {
                debug_assert!(roots.is_empty());
                match outcome {
                    Argon2HashOutcome::Success(result) => {
                        let hash = match result.raw_hex {
                            Some(bytes) => build_charlist(builder, bytes)?,
                            None => builder.nil()?,
                        };
                        let encoded = build_charlist(builder, result.encoded)?;
                        let tuple = builder.tuple(&[hash, encoded])?;
                        builder.select_result(tuple)
                    }
                    Argon2HashOutcome::Error(code) => {
                        let integer = builder.small(code)?;
                        builder.select_result(integer)
                    }
                }
            }),
            PasswordResumeResult::Exception(reason) => {
                let atom = match reason {
                    PasswordResumeException::Badarg => {
                        Atom::from_utf8(b"badarg").expect("badarg is valid ASCII")
                    }
                    PasswordResumeException::RustPanic => {
                        Atom::from_utf8(b"rust_panic").expect("rust_panic is valid ASCII")
                    }
                };
                context.raise_owned_exception(owned_generic_error(atom)?)
            }
        }
    }
}

fn run_uninterruptible<T>(
    cancel: CancelToken,
    op: impl FnOnce() -> PasswordWork<T>,
) -> PasswordWork<T> {
    if cancel.is_cancelled() {
        return Err(PasswordWorkError::Cancelled);
    }
    let result = op()?;
    if cancel.is_cancelled() {
        Err(PasswordWorkError::Cancelled)
    } else {
        Ok(result)
    }
}

fn try_default_vec<T: Clone + Default>(len: usize) -> Result<Vec<T>, ()> {
    try_default_vec_with(len, |values, additional| {
        values.try_reserve_exact(additional).map_err(|_| ())
    })
}

fn try_empty_vec<T>(capacity: usize) -> Result<Vec<T>, ()> {
    let mut values = Vec::new();
    values.try_reserve_exact(capacity).map_err(|_| ())?;
    Ok(values)
}

fn try_default_vec_with<T: Clone + Default>(
    len: usize,
    reserve: impl FnOnce(&mut Vec<T>, usize) -> Result<(), ()>,
) -> Result<Vec<T>, ()> {
    let mut values = Vec::new();
    reserve(&mut values, len)?;
    values.resize(len, T::default());
    Ok(values)
}

// ---------------------------------------------------------------------------
// Lexical argument projection
// ---------------------------------------------------------------------------

fn selected_raise<'call>(
    call: &mut NativeCall<'call>,
    reason: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(reason)
        .expect("password lexical rejection leaves one exception terminal available")
}

fn selected_return_small<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    value: i64,
) -> NativeOutcome<'call> {
    call.return_small(args, value)
        .unwrap_or_else(|_| selected_raise(call, ExceptionSpec::SystemLimit))
}

fn build_native_charlist<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    bytes: &[u8],
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let mut list = builder.nil()?;
    for byte in bytes.iter().rev() {
        let head = builder.small(i64::from(*byte))?;
        list = builder.cons(head, list)?;
    }
    Ok(list)
}

fn binary_arg(args: BifArgs<'_>, index: usize) -> Result<Vec<u8>, ExceptionSpec> {
    match args.with_term_ref(index, |value| {
        value.with_binary_bytes(|bytes| {
            let mut copy = Vec::new();
            copy.try_reserve_exact(bytes.len()).map_err(|_| ())?;
            copy.extend_from_slice(bytes);
            Ok(copy)
        })
    }) {
        Ok(Ok(Some(Ok(bytes)))) => Ok(bytes),
        Ok(Ok(Some(Err(())))) => Err(ExceptionSpec::SystemLimit),
        Ok(Ok(None)) => Err(ExceptionSpec::Badarg),
        Ok(Err(reason)) => Err(projection_reason(reason)),
        Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

fn uint_arg(args: BifArgs<'_>, index: usize) -> Result<u32, ExceptionSpec> {
    match args.with_term_ref(index, |value| value.as_small()) {
        Ok(Some(value)) => u32::try_from(value).map_err(|_| ExceptionSpec::Badarg),
        Ok(None) => Err(ExceptionSpec::Badarg),
        Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

fn int_arg(args: BifArgs<'_>, index: usize) -> Result<i32, ExceptionSpec> {
    match args.with_term_ref(index, |value| value.as_small()) {
        Ok(Some(value)) => i32::try_from(value).map_err(|_| ExceptionSpec::Badarg),
        Ok(None) => Err(ExceptionSpec::Badarg),
        Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

/// Collect the pinned C NIF's LATIN1 buffer contract. The capacity-th byte is
/// validated but omitted, and no list cell beyond it is inspected.
fn fixed_c_string_arg(
    args: BifArgs<'_>,
    index: usize,
    capacity: usize,
) -> Result<Vec<u8>, ExceptionSpec> {
    let projected = args.with_term_ref(index, |value| fixed_c_string(value, capacity));
    match projected {
        Ok(Ok(Some(bytes))) => Ok(bytes),
        Ok(Ok(None)) => Err(ExceptionSpec::Badarg),
        Ok(Err(reason)) => Err(projection_reason(reason)),
        Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

fn projection_reason(reason: dreamvm_term::RegionSetTermProjectionRejection) -> ExceptionSpec {
    match reason {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

fn fixed_c_string(
    value: TermRef<'_>,
    capacity: usize,
) -> Result<Option<Vec<u8>>, dreamvm_term::RegionSetTermProjectionRejection> {
    let limit = capacity.saturating_sub(1);
    let mut bytes = Vec::new();
    let mut valid = true;
    let mut allocation = false;
    let visited = value.visit_list(capacity, |item| {
        let TermRefListItem::Element(element) = item else {
            valid = false;
            return false;
        };
        let Some(byte) = element
            .as_small()
            .and_then(|value| u8::try_from(value).ok())
        else {
            valid = false;
            return false;
        };
        if bytes.len() == limit {
            return false;
        }
        if bytes.try_reserve(1).is_err() {
            allocation = true;
            return false;
        }
        bytes.push(byte);
        true
    })?;
    if allocation {
        return Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation);
    }
    if !valid
        || !matches!(
            visited,
            RegionSetListVisit::Proper { .. } | RegionSetListVisit::Stopped { .. }
        )
    {
        return Ok(None);
    }
    if let Some(nul) = bytes.iter().position(|byte| *byte == 0) {
        bytes.truncate(nul);
    }
    Ok(Some(bytes))
}

// ===========================================================================
// :bcrypt_elixir -- Elixir.Bcrypt.Base
// ===========================================================================

/// bcrypt salt string length: `7 + (16*4 + 2)/3 = 29` (matches the C NIF's
/// `BCRYPT_SALTSPACE`).
const BCRYPT_SALTSPACE: usize = 29;

/// `Elixir.Bcrypt.Base:gensalt_nif/3`.
///
/// `gensalt_nif(CSalt::binary[16], LogRounds::uint, Minor::uint) -> binary[29]`.
/// Formats the standard bcrypt salt string `$2{minor}${rounds:02}${b64(csalt)}`
/// using bcrypt's custom base64 alphabet. `LogRounds` is clamped to `4..=31`
/// exactly as the C NIF (`bcrypt_initsalt`) does.
///
/// # Errors
///
/// Raises `error:badarg` when `CSalt` is not a binary of exactly 16 bytes, or
/// when `LogRounds` or `Minor` is not a non-negative integer. An out-of-range
/// `LogRounds` is clamped rather than rejected, as the C NIF does.
#[dreamvm_bif_macro::bif(
    module = "Elixir.Bcrypt.Base",
    name = "gensalt_nif",
    arity = 3,
    cost = 10
)]
pub fn bif_bcrypt_gensalt_nif_3<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let csalt = match binary_arg(args, 0) {
        Ok(bytes) => bytes,
        Err(reason) => return selected_raise(call, reason),
    };
    if csalt.len() != 16 {
        return selected_raise(call, ExceptionSpec::Badarg);
    }
    let log_rounds = match uint_arg(args, 1) {
        Ok(value) => value,
        Err(reason) => return selected_raise(call, reason),
    };
    let minor = match uint_arg(args, 2) {
        Ok(value) => value,
        Err(reason) => return selected_raise(call, reason),
    };

    // C NIF clamps: <4 -> 4, >31 -> 31.
    let logr = log_rounds.clamp(4, 31);
    // bcrypt_initsalt receives `(uint8_t)minor`, including values other than
    // the usual wrapper-supplied `a` and `b`.
    let minor_char = minor as u8;

    let b64 = bcrypt::BASE_64.encode(&csalt);
    let mut salt = Vec::with_capacity(BCRYPT_SALTSPACE);
    salt.extend_from_slice(b"$2");
    salt.push(minor_char);
    salt.extend_from_slice(format!("${logr:02}$").as_bytes());
    salt.extend_from_slice(b64.as_bytes());
    debug_assert_eq!(salt.len(), BCRYPT_SALTSPACE);
    call.return_binary(args, salt)
        .unwrap_or_else(|_| selected_raise(call, ExceptionSpec::SystemLimit))
}

/// `Elixir.Bcrypt.Base:hash_nif/2`.
///
/// `hash_nif(Password::charlist, Salt::charlist[29]) -> binary[60]`.
/// Parses the 29-byte salt string, decodes the 16-byte raw salt, re-runs
/// bcrypt with that exact salt, and returns the full `$2b$`/`$2a$` hash.
///
/// # Errors
///
/// Raises `error:badarg` when either argument is not a charlist of bytes, or
/// when the salt does not parse as `$2[ab]$NN$` followed by 22 base64
/// characters. The C NIF truncates rather than rejects at its fixed buffer
/// sizes (256 bytes of password, 30 of salt), and so does this.
#[dreamvm_bif_macro::bif(
    module = "Elixir.Bcrypt.Base",
    name = "hash_nif",
    arity = 2,
    cost = 100
)]
pub fn bif_bcrypt_hash_nif_2<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let password = match fixed_c_string_arg(args, 0, 256) {
        Ok(bytes) => bytes,
        Err(reason) => return selected_raise(call, reason),
    };
    let salt = match fixed_c_string_arg(args, 1, 30) {
        Ok(bytes) => bytes,
        Err(reason) => return selected_raise(call, reason),
    };
    let salt_str = match std::str::from_utf8(&salt) {
        Ok(value) => value,
        Err(_) => return selected_raise(call, ExceptionSpec::Badarg),
    };

    // Salt shape: "$2{minor}${NN}${22-char-b64}". Split into version + cost +
    // base64 salt and decode the 16-byte raw salt.
    let (minor_char, cost, raw_salt) = match parse_bcrypt_salt(salt_str) {
        Some(value) => value,
        None => return selected_raise(call, ExceptionSpec::Badarg),
    };
    let version = if minor_char == b'a' {
        bcrypt::Version::TwoA
    } else {
        bcrypt::Version::TwoB
    };
    let op = move |cancel| {
        run_uninterruptible(cancel, || {
            bcrypt::hash_with_salt(&password, cost, raw_salt)
                .map(|parts| parts.format_for_version(version).into_bytes())
                .map_err(|_| PasswordWorkError::Badarg)
        })
    };
    run_password_work(call, op, PasswordResumeResult::Binary)
}

/// `Elixir.Bcrypt.Base:checkpass_nif/2`.
///
/// `checkpass_nif(Password::charlist, StoredHash::charlist) -> int`.
/// Returns `0` when the password matches the stored hash, `-1` otherwise.
/// (Constant-time comparison is provided by the `bcrypt` crate's `verify`.)
///
/// # Errors
///
/// Raises `error:badarg` when either argument is not a charlist of bytes, or
/// when the stored hash is not UTF-8. A stored hash that is well-formed UTF-8
/// but not a valid bcrypt string is `-1`, not an error: the C NIF returns -1
/// for any hash failure and never raises.
#[dreamvm_bif_macro::bif(
    module = "Elixir.Bcrypt.Base",
    name = "checkpass_nif",
    arity = 2,
    cost = 100
)]
pub fn bif_bcrypt_checkpass_nif_2<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let password = match fixed_c_string_arg(args, 0, 256) {
        Ok(bytes) => bytes,
        Err(reason) => return selected_raise(call, reason),
    };
    let stored = match fixed_c_string_arg(args, 1, 61) {
        Ok(bytes) => bytes,
        Err(reason) => return selected_raise(call, reason),
    };
    let stored_str = match std::str::from_utf8(&stored) {
        Ok(value) => value,
        Err(_) => return selected_raise(call, ExceptionSpec::Badarg),
    };
    // The C NIF returns -1 on any hash failure (e.g. malformed stored hash),
    // never raises; mirror that (a malformed stored hash is a non-match).
    let stored = stored_str.to_owned();
    let op = move |cancel| {
        run_uninterruptible(cancel, || {
            Ok(crate::verify_bcrypt(&password, &stored).unwrap_or(false))
        })
    };
    run_password_work(call, op, |matched| {
        PasswordResumeResult::Integer(if matched { 0 } else { -1 })
    })
}

/// Parse a 29-byte bcrypt salt string `$2{minor}${NN}${22-char-b64}` into
/// `(minor_char, cost, raw_16_byte_salt)`.
pub(crate) fn parse_bcrypt_salt(salt: &str) -> Option<(u8, u32, [u8; 16])> {
    let b = salt.as_bytes();
    // "$2x$NN$" prefix is 7 bytes, then 22 base64 chars = 29 total.
    if b.len() != BCRYPT_SALTSPACE || b[0] != b'$' || b[1] != b'2' || b[3] != b'$' || b[6] != b'$' {
        return None;
    }
    let minor_char = b[2];
    if minor_char != b'a' && minor_char != b'b' {
        return None;
    }
    let cost: u32 = salt.get(4..6)?.parse().ok()?;
    let raw = bcrypt::BASE_64.decode(salt.get(7..)?).ok()?;
    let arr: [u8; 16] = raw.try_into().ok()?;
    Some((minor_char, cost, arr))
}

// ===========================================================================
// :argon2_elixir -- Elixir.Argon2.Base
// ===========================================================================

/// `ARGON2_VERSION_NUMBER` from the bundled argon2 reference (= 0x13 = 19).
const ARGON2_VERSION_13: u32 = 0x13;

/// `Elixir.Argon2.Base:hash_nif/10`.
///
/// `hash_nif(TCost, M, Parallelism, Password::binary, Salt::binary, Raw,`
/// `HashLen, EncodedLen, Type, Version) -> {HashHex::charlist, Encoded::charlist}`.
/// `m_cost = 1 << M`. Type 0/1/2 = Argon2d/i/id. Version 0 -> 0x13.
///
/// # Errors
///
/// Raises `error:badarg` when any of the eight integer arguments is not a
/// non-negative integer, or when `Password` or `Salt` is not a binary. Every
/// other rejection is a normal return: an unusable parameter combination, an
/// unsupported version, an unknown type, or a failed allocation comes back as
/// the reference implementation's negative error code, which the wrapper hands
/// to `error_nif/1`.
#[dreamvm_bif_macro::bif(
    module = "Elixir.Argon2.Base",
    name = "hash_nif",
    arity = 10,
    cost = 300
)]
pub fn bif_argon2_hash_nif_10<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let mut numbers = [0_u32; 8];
    for (slot, index) in [0, 1, 2, 5, 6, 7, 8, 9].into_iter().enumerate() {
        numbers[slot] = match uint_arg(args, index) {
            Ok(value) => value,
            Err(reason) => return selected_raise(call, reason),
        };
    }
    let [
        t_cost,
        m,
        parallelism,
        raw,
        hashlen,
        encodedlen,
        type_int,
        version,
    ] = numbers;
    let password = match binary_arg(args, 3) {
        Ok(bytes) => bytes,
        Err(reason) => return selected_raise(call, reason),
    };
    let salt = match binary_arg(args, 4) {
        Ok(bytes) => bytes,
        Err(reason) => return selected_raise(call, reason),
    };

    // The C package computes this with a u32 shift. `wrapping_shl` reproduces
    // the executable target's masked shift count without introducing a Rust
    // debug-build panic for direct calls outside the wrapper's normal range.
    let m_cost = 1u32.wrapping_shl(m);
    let effective_version = if version == 0 {
        ARGON2_VERSION_13
    } else {
        version
    };
    let validation = if !matches!(effective_version, 0x10 | ARGON2_VERSION_13) {
        Some(ARGON2_INCORRECT_TYPE)
    } else {
        validate_argon2_hash(t_cost, m_cost, parallelism, salt.len(), hashlen, type_int)
    };
    let algo = argon2_algo(type_int);

    let op = move |cancel| {
        run_uninterruptible(cancel, || {
            if let Some(code) = validation {
                return Ok(Argon2HashOutcome::Error(code));
            }
            let algo = algo.expect("validated Argon2 type");
            let ver = if effective_version == 0x10 {
                Version::V0x10
            } else {
                Version::V0x13
            };
            let params = Params::new(m_cost, t_cost, parallelism, Some(hashlen as usize))
                .expect("reference-compatible Argon2 params were validated");
            let block_count = params.block_count();
            let hasher = Argon2::new(algo, ver, params);
            let mut raw_out = match try_default_vec(hashlen as usize) {
                Ok(output) => output,
                Err(()) => {
                    return Ok(Argon2HashOutcome::Error(ARGON2_MEMORY_ALLOCATION_ERROR));
                }
            };
            let mut memory = match try_default_vec::<Block>(block_count) {
                Ok(memory) => memory,
                Err(()) => {
                    return Ok(Argon2HashOutcome::Error(ARGON2_MEMORY_ALLOCATION_ERROR));
                }
            };
            if let Err(error) =
                hasher.hash_password_into_with_memory(&password, &salt, &mut raw_out, &mut memory)
            {
                return Ok(Argon2HashOutcome::Error(argon2_compute_error(error)));
            }

            let encoded = if encodedlen == 0 {
                Vec::new()
            } else {
                let salt_b64 = match encode_argon2_base64(&salt) {
                    Ok(encoded) => encoded,
                    Err(code) => return Ok(Argon2HashOutcome::Error(code)),
                };
                let hash_b64 = match encode_argon2_base64(&raw_out) {
                    Ok(encoded) => encoded,
                    Err(code) => return Ok(Argon2HashOutcome::Error(code)),
                };
                let prefix = format!(
                    "${}$v={}$m={},t={},p={}$",
                    algo.ident(),
                    effective_version,
                    m_cost,
                    t_cost,
                    parallelism,
                );
                let required = prefix
                    .len()
                    .saturating_add(salt_b64.len())
                    .saturating_add(1)
                    .saturating_add(hash_b64.len())
                    .saturating_add(1);
                if required > encodedlen as usize {
                    return Ok(Argon2HashOutcome::Error(ARGON2_ENCODING_FAIL));
                }
                let mut encoded = match try_empty_vec(encodedlen as usize) {
                    Ok(encoded) => encoded,
                    Err(()) => {
                        return Ok(Argon2HashOutcome::Error(ARGON2_MEMORY_ALLOCATION_ERROR));
                    }
                };
                encoded.extend_from_slice(prefix.as_bytes());
                encoded.extend_from_slice(&salt_b64);
                encoded.push(b'$');
                encoded.extend_from_slice(&hash_b64);
                encoded
            };

            let raw_hex = if raw != 0 {
                match hex_lower(&raw_out) {
                    Ok(hex) => Some(hex),
                    Err(()) => {
                        return Ok(Argon2HashOutcome::Error(ARGON2_MEMORY_ALLOCATION_ERROR));
                    }
                }
            } else {
                None
            };
            Ok(Argon2HashOutcome::Success(Argon2HashResult {
                raw_hex,
                encoded,
            }))
        })
    };
    run_password_work(call, op, PasswordResumeResult::Argon2Hash)
}

enum Argon2HashOutcome {
    Success(Argon2HashResult),
    Error(i64),
}

struct Argon2HashResult {
    raw_hex: Option<Vec<u8>>,
    encoded: Vec<u8>,
}

/// `Elixir.Argon2.Base:verify_nif/3`.
///
/// `verify_nif(StoredHash::charlist, Password::binary, Type::uint) -> int`.
/// `0` = match, `-35` (`ARGON2_VERIFY_MISMATCH`) = mismatch. Params are parsed
/// from the encoded `StoredHash`; the variant in the PHC ident is honoured.
///
/// # Errors
///
/// Raises `error:badarg` when `StoredHash` is not a charlist of bytes,
/// `Password` is not a binary, or `Type` is not a non-negative integer. A
/// non-UTF-8, unparseable, or non-matching stored hash is a negative error
/// code in the return value, not an exception.
#[dreamvm_bif_macro::bif(
    module = "Elixir.Argon2.Base",
    name = "verify_nif",
    arity = 3,
    cost = 300
)]
pub fn bif_argon2_verify_nif_3<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let stored = match fixed_c_string_arg(args, 0, 1024) {
        Ok(bytes) => bytes,
        Err(reason) => return selected_raise(call, reason),
    };
    let password = match binary_arg(args, 1) {
        Ok(bytes) => bytes,
        Err(reason) => return selected_raise(call, reason),
    };
    let type_int = match uint_arg(args, 2) {
        Ok(value) => value,
        Err(reason) => return selected_raise(call, reason),
    };
    let algo = match argon2_algo(type_int) {
        Some(algo) => algo,
        None => return selected_return_small(call, args, ARGON2_INCORRECT_TYPE),
    };
    let stored = match String::from_utf8(stored) {
        Ok(stored) => stored,
        Err(_) => return selected_return_small(call, args, ARGON2_DECODING_FAIL),
    };
    let op = move |cancel| {
        run_uninterruptible(cancel, || {
            let parsed = match parse_argon2_phc(&stored, algo, password.len()) {
                Ok(parsed) => parsed,
                Err(code) => return Ok(code),
            };
            let params = Params::new(
                parsed.m_cost,
                parsed.t_cost,
                parsed.parallelism,
                Some(parsed.expected.len()),
            )
            .expect("reference-compatible Argon2 PHC params were validated");
            let block_count = params.block_count();
            let version = if parsed.version == 0x10 {
                Version::V0x10
            } else {
                Version::V0x13
            };
            let hasher = Argon2::new(algo, version, params);
            let mut computed = match try_default_vec(parsed.expected.len()) {
                Ok(output) => output,
                Err(()) => return Ok(ARGON2_MEMORY_ALLOCATION_ERROR),
            };
            let mut memory = match try_default_vec::<Block>(block_count) {
                Ok(memory) => memory,
                Err(()) => return Ok(ARGON2_MEMORY_ALLOCATION_ERROR),
            };
            if let Err(error) = hasher.hash_password_into_with_memory(
                &password,
                &parsed.salt,
                &mut computed,
                &mut memory,
            ) {
                return Ok(argon2_compute_error(error));
            }
            Ok(if constant_time_eq(&computed, &parsed.expected) {
                0
            } else {
                ARGON2_VERIFY_MISMATCH
            })
        })
    };
    run_password_work(call, op, PasswordResumeResult::Integer)
}

/// Error codes from the argon2 reference enum used by `argon2_elixir`.
const ARGON2_OUTPUT_TOO_SHORT: i64 = -2;
const ARGON2_OUTPUT_TOO_LONG: i64 = -3;
const ARGON2_SALT_TOO_SHORT: i64 = -6;
const ARGON2_SALT_TOO_LONG: i64 = -7;
const ARGON2_TIME_TOO_SMALL: i64 = -12;
const ARGON2_MEMORY_TOO_LITTLE: i64 = -14;
const ARGON2_LANES_TOO_FEW: i64 = -16;
const ARGON2_LANES_TOO_MANY: i64 = -17;
const ARGON2_MEMORY_ALLOCATION_ERROR: i64 = -22;
const ARGON2_INCORRECT_TYPE: i64 = -26;
const ARGON2_ENCODING_FAIL: i64 = -31;
const ARGON2_DECODING_FAIL: i64 = -32;
/// `ARGON2_VERIFY_MISMATCH` error code from the argon2 reference enum.
const ARGON2_VERIFY_MISMATCH: i64 = -35;

pub(crate) fn validate_argon2_hash(
    t_cost: u32,
    m_cost: u32,
    parallelism: u32,
    salt_len: usize,
    hash_len: u32,
    type_int: u32,
) -> Option<i64> {
    if hash_len < Params::MIN_OUTPUT_LEN as u32 {
        return Some(ARGON2_OUTPUT_TOO_SHORT);
    }
    if salt_len < 8 {
        return Some(ARGON2_SALT_TOO_SHORT);
    }
    if m_cost < Params::MIN_M_COST || m_cost < parallelism.wrapping_mul(8) {
        return Some(ARGON2_MEMORY_TOO_LITTLE);
    }
    if t_cost == 0 {
        return Some(ARGON2_TIME_TOO_SMALL);
    }
    if parallelism == 0 {
        return Some(ARGON2_LANES_TOO_FEW);
    }
    if parallelism > Params::MAX_P_COST {
        return Some(ARGON2_LANES_TOO_MANY);
    }
    if argon2_algo(type_int).is_none() {
        return Some(ARGON2_INCORRECT_TYPE);
    }
    None
}

pub(crate) struct ParsedArgon2Phc {
    pub(crate) version: u32,
    pub(crate) m_cost: u32,
    pub(crate) t_cost: u32,
    pub(crate) parallelism: u32,
    pub(crate) salt: Vec<u8>,
    pub(crate) expected: Vec<u8>,
}

pub(crate) fn parse_argon2_phc(
    encoded: &str,
    algorithm: Algorithm,
    password_len: usize,
) -> Result<ParsedArgon2Phc, i64> {
    let fields: Vec<&str> = encoded.split('$').collect();
    if fields.first() != Some(&"") {
        return Err(ARGON2_DECODING_FAIL);
    }
    let expected_ident = match algorithm {
        Algorithm::Argon2d => "argon2d",
        Algorithm::Argon2i => "argon2i",
        Algorithm::Argon2id => "argon2id",
    };
    if fields.get(1) != Some(&expected_ident) {
        return Err(ARGON2_DECODING_FAIL);
    }

    let (version, params_index, salt_index, hash_index) = match fields.as_slice() {
        [_, _, version, _, _, _] if version.starts_with("v=") => {
            (parse_argon2_decimal(&version[2..])?, 3, 4, 5)
        }
        [_, _, _, _, _] => (0x10, 2, 3, 4),
        _ => return Err(ARGON2_DECODING_FAIL),
    };
    if !matches!(version, 0x10 | ARGON2_VERSION_13) {
        return Err(ARGON2_INCORRECT_TYPE);
    }
    let mut params = fields[params_index].split(',');
    let m_cost = parse_argon2_parameter(params.next(), "m=")?;
    let t_cost = parse_argon2_parameter(params.next(), "t=")?;
    let parallelism = parse_argon2_parameter(params.next(), "p=")?;
    if params.next().is_some() {
        return Err(ARGON2_DECODING_FAIL);
    }

    let salt = decode_argon2_base64(fields[salt_index])?;
    let expected = decode_argon2_base64(fields[hash_index])?;
    if password_len > u32::MAX as usize {
        return Err(-5);
    }
    if let Some(code) = validate_argon2_hash(
        t_cost,
        m_cost,
        parallelism,
        salt.len(),
        u32::try_from(expected.len()).map_err(|_| ARGON2_OUTPUT_TOO_LONG)?,
        algorithm as u32,
    ) {
        return Err(code);
    }

    Ok(ParsedArgon2Phc {
        version,
        m_cost,
        t_cost,
        parallelism,
        salt,
        expected,
    })
}

fn parse_argon2_parameter(field: Option<&str>, prefix: &str) -> Result<u32, i64> {
    let field = field
        .and_then(|field| field.strip_prefix(prefix))
        .ok_or(ARGON2_DECODING_FAIL)?;
    parse_argon2_decimal(field)
}

fn parse_argon2_decimal(value: &str) -> Result<u32, i64> {
    if value.is_empty() || (value.starts_with('0') && value.len() != 1) {
        return Err(ARGON2_DECODING_FAIL);
    }
    value.parse().map_err(|_| ARGON2_DECODING_FAIL)
}

fn decode_argon2_base64(value: &str) -> Result<Vec<u8>, i64> {
    let capacity = value
        .len()
        .checked_mul(3)
        .and_then(|len| len.checked_div(4))
        .and_then(|len| len.checked_add(3))
        .ok_or(ARGON2_MEMORY_ALLOCATION_ERROR)?;
    let mut decoded = try_default_vec(capacity).map_err(|()| ARGON2_MEMORY_ALLOCATION_ERROR)?;
    let length = base64::engine::general_purpose::STANDARD_NO_PAD
        .decode_slice(value, &mut decoded)
        .map_err(|_| ARGON2_DECODING_FAIL)?;
    decoded.truncate(length);
    Ok(decoded)
}

pub(crate) fn encode_argon2_base64(value: &[u8]) -> Result<Vec<u8>, i64> {
    let capacity = value
        .len()
        .checked_add(2)
        .and_then(|len| len.checked_div(3))
        .and_then(|len| len.checked_mul(4))
        .ok_or(ARGON2_MEMORY_ALLOCATION_ERROR)?;
    let mut encoded = try_default_vec(capacity).map_err(|()| ARGON2_MEMORY_ALLOCATION_ERROR)?;
    let length = base64::engine::general_purpose::STANDARD_NO_PAD
        .encode_slice(value, &mut encoded)
        .map_err(|_| ARGON2_ENCODING_FAIL)?;
    encoded.truncate(length);
    Ok(encoded)
}

pub(crate) fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0_u8, |difference, (left, right)| {
            difference | (left ^ right)
        })
        == 0
}

pub(crate) fn argon2_compute_error(error: argon2::Error) -> i64 {
    match error {
        argon2::Error::MemoryTooLittle => ARGON2_MEMORY_TOO_LITTLE,
        argon2::Error::MemoryTooMuch => -15,
        argon2::Error::OutputTooShort => ARGON2_OUTPUT_TOO_SHORT,
        argon2::Error::OutputTooLong => ARGON2_OUTPUT_TOO_LONG,
        argon2::Error::PwdTooLong => -5,
        argon2::Error::SaltTooShort => ARGON2_SALT_TOO_SHORT,
        argon2::Error::SaltTooLong => ARGON2_SALT_TOO_LONG,
        argon2::Error::ThreadsTooFew => -28,
        argon2::Error::ThreadsTooMany => -29,
        argon2::Error::TimeTooSmall => ARGON2_TIME_TOO_SMALL,
        argon2::Error::AlgorithmInvalid => ARGON2_INCORRECT_TYPE,
        // These cannot arise from the package-facing context, which supplies
        // no secret, associated data, or key id.
        _ => ARGON2_MEMORY_ALLOCATION_ERROR,
    }
}

/// `Elixir.Argon2.Base:error_nif/1`.
///
/// `error_nif(ErrorCode::int) -> charlist`. Maps the argon2 error code to its
/// reference message string.
///
/// # Errors
///
/// Raises `error:badarg` when `ErrorCode` is not an integer that fits `i32`.
/// A code the reference table does not define is not an error; it maps to the
/// reference's own unknown-code message.
#[dreamvm_bif_macro::bif(module = "Elixir.Argon2.Base", name = "error_nif", arity = 1, cost = 5)]
pub fn bif_argon2_error_nif_1<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let code = match int_arg(args, 0) {
        Ok(value) => value,
        Err(reason) => return selected_raise(call, reason),
    };
    let bytes = argon2_error_message(i64::from(code)).as_bytes();
    call.return_built(args, &[], |builder| {
        let result = build_native_charlist(builder, bytes)?;
        builder.select(result)
    })
    .unwrap_or_else(|_| selected_raise(call, ExceptionSpec::SystemLimit))
}

/// `Elixir.Argon2.Base:encodedlen_nif/6`.
///
/// `encodedlen_nif(TCost, M, Parallelism, SaltLen, HashLen, Type) -> int`.
/// Returns the length of the encoded PHC string. `m_cost = 1 << M`.
///
/// # Errors
///
/// Raises `error:badarg` when any argument is not a non-negative integer, or
/// when `M` is large enough that `1 << M` overflows `u32`.
#[dreamvm_bif_macro::bif(
    module = "Elixir.Argon2.Base",
    name = "encodedlen_nif",
    arity = 6,
    cost = 5
)]
pub fn bif_argon2_encodedlen_nif_6<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let mut values = [0_u32; 6];
    for (index, slot) in values.iter_mut().enumerate() {
        *slot = match uint_arg(args, index) {
            Ok(value) => value,
            Err(reason) => return selected_raise(call, reason),
        };
    }
    let [t_cost, m, parallelism, saltlen, hashlen, type_int] = values;
    let m_cost = match 1u32.checked_shl(m) {
        Some(value) => value,
        None => return selected_raise(call, ExceptionSpec::Badarg),
    };
    let len = argon2_encodedlen(t_cost, m_cost, parallelism, saltlen, hashlen, type_int);
    selected_return_small(call, args, len)
}

// ---------------------------------------------------------------------------
// argon2 helpers
// ---------------------------------------------------------------------------

pub(crate) fn argon2_algo(type_int: u32) -> Option<Algorithm> {
    match type_int {
        0 => Some(Algorithm::Argon2d),
        1 => Some(Algorithm::Argon2i),
        2 => Some(Algorithm::Argon2id),
        _ => None,
    }
}

pub(crate) fn hex_lower(bytes: &[u8]) -> Result<Vec<u8>, ()> {
    use std::fmt::Write;

    let capacity = bytes.len().checked_mul(2).ok_or(())?;
    let mut s = String::from_utf8(try_empty_vec(capacity)?).expect("empty UTF-8 string");
    for b in bytes {
        write!(&mut s, "{b:02x}").expect("writing to a String cannot fail");
    }
    Ok(s.into_bytes())
}

/// Compute the encoded PHC string length, mirroring the argon2 reference
/// `argon2_encodedlen`. It combines the fixed PHC fields, decimal parameters,
/// base64 salt and hash lengths, and the trailing NUL required by the C buffer.
///
/// The reference sums in `size_t` and the NIF returns it through `int`, so the
/// sum cannot overflow and the result is truncated to its low 32 bits.
pub(crate) fn argon2_encodedlen(
    t_cost: u32,
    m_cost: u32,
    parallelism: u32,
    saltlen: u32,
    hashlen: u32,
    type_int: u32,
) -> i64 {
    // Reference formula (encoding.c:argon2_encodedlen):
    //   strlen("$$v=$m=,t=,p=$$") + numlen(t) + numlen(m) + numlen(p)
    //   + b64len(saltlen) + b64len(hashlen) + numlen(version) + strlen(type)
    // We reproduce its arithmetic exactly so the length matches the C NIF.
    fn b64len(len: u32) -> u64 {
        let olen = u64::from(len.div_ceil(3)) * 4;
        // The reference strips '=' padding.
        match len % 3 {
            1 => olen - 2,
            2 => olen - 1,
            _ => olen,
        }
    }
    fn numlen(mut n: u32) -> u64 {
        let mut l = 1;
        while n >= 10 {
            n /= 10;
            l += 1;
        }
        l
    }
    let type_str_len = match type_int {
        0 => "argon2d".len() as u64,
        1 => "argon2i".len() as u64,
        _ => "argon2id".len() as u64,
    };
    // "$" + type + "$v=" + numlen(version=19=2) + "$m=" + numlen(m) + ",t="
    //   + numlen(t) + ",p=" + numlen(p) + "$" + b64(salt) + "$" + b64(hash)
    let total = 1
        + type_str_len
        + 3
        + numlen(ARGON2_VERSION_13)
        + 3
        + numlen(m_cost)
        + 3
        + numlen(t_cost)
        + 3
        + numlen(parallelism)
        + 1
        + b64len(saltlen)
        + 1
        + b64len(hashlen)
        + 1; // trailing NUL in argon2_encodedlen's C buffer size
    i64::from(total as i32)
}

/// Complete argon2 reference error-message table (`argon2_error_message`).
pub(crate) fn argon2_error_message(code: i64) -> &'static str {
    match code {
        0 => "OK",
        -1 => "Output pointer is NULL",
        -2 => "Output is too short",
        -3 => "Output is too long",
        -4 => "Password is too short",
        -5 => "Password is too long",
        -6 => "Salt is too short",
        -7 => "Salt is too long",
        -8 => "Associated data is too short",
        -9 => "Associated data is too long",
        -10 => "Secret is too short",
        -11 => "Secret is too long",
        -12 => "Time cost is too small",
        -13 => "Time cost is too large",
        -14 => "Memory cost is too small",
        -15 => "Memory cost is too large",
        -16 => "Too few lanes",
        -17 => "Too many lanes",
        -18 => "Password pointer is NULL, but password length is not 0",
        -19 => "Salt pointer is NULL, but salt length is not 0",
        -20 => "Secret pointer is NULL, but secret length is not 0",
        -21 => "Associated data pointer is NULL, but ad length is not 0",
        -22 => "Memory allocation error",
        -23 => "The free memory callback is NULL",
        -24 => "The allocate memory callback is NULL",
        -25 => "Argon2_Context context is NULL",
        -26 => "There is no such version of Argon2",
        -27 => "Output pointer mismatch",
        -28 => "Not enough threads",
        -29 => "Too many threads",
        -30 => "Missing arguments",
        -31 => "Encoding failed",
        -32 => "Decoding failed",
        -33 => "Threading failure",
        -34 => "Some of encoded parameters are too long or too short",
        -35 => "The password does not match the supplied hash",
        _ => "Unknown error code",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bcrypt_salt_parser_preserves_pinned_shape() {
        let salt = bcrypt::BASE_64.encode([0x42_u8; 16]);
        let parsed = parse_bcrypt_salt(&format!("$2b$04${salt}"));
        assert_eq!(parsed, Some((b'b', 4, [0x42; 16])));
        assert!(parse_bcrypt_salt("$2x$04$invalid").is_none());
    }

    #[test]
    fn argon2_encoded_length_includes_c_terminator() {
        let length = argon2_encodedlen(2, 256, 1, 16, 32, 2);
        // The PHC text includes the separator after p=1, before the salt.
        let phc = format!(
            "$argon2id$v=19$m=256,t=2,p=1${}${}",
            "A".repeat(22),
            "A".repeat(43)
        );
        assert_eq!(length as usize, phc.len() + 1);
    }

    #[test]
    fn argon2_encoded_length_sums_without_overflow_and_truncates_to_int() {
        let base = argon2_encodedlen(1, 256, 1, 0, 32, 2);
        // b64len(u32::MAX) is 5_726_623_060; the C NIF returns the low 32 bits.
        assert_eq!(
            argon2_encodedlen(1, 256, 1, u32::MAX, 32, 2),
            base + 1_431_655_764
        );
        // Both at u32::MAX leave the low 32 bits above i32::MAX: a negative int.
        assert!(argon2_encodedlen(1, 256, 1, u32::MAX, u32::MAX, 2) < 0);
        assert_eq!(
            argon2_error_message(ARGON2_VERIFY_MISMATCH),
            "The password does not match the supplied hash"
        );
    }
}
