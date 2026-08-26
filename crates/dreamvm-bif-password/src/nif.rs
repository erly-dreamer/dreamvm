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

use std::sync::OnceLock;

use argon2::{Algorithm, Argon2, Block, Params, Version};
use base64::Engine;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    Class, ExceptionFlags, OwnedException, OwnedExceptionTermLayout, ResumeContext,
    ResumeDisposition, ResumeFailure, ResumeFailureKind, ResumeRecipe, StackTrace,
};
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::CancelToken;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    BuiltTerm, OwnedBinaryBytes, OwnedTerm, OwnedTermCohort, RegionSetTermBuildRejection,
    TermBuilder,
};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Cached atoms
// ---------------------------------------------------------------------------

fn atom_badarg() -> Term {
    static ATOM: OnceLock<Atom> = OnceLock::new();
    Term::atom(
        ATOM.get_or_init(|| Atom::from_utf8(b"badarg").expect("badarg is valid ASCII"))
            .clone(),
    )
}

fn badarg() -> Exception {
    Exception::error(atom_badarg())
}

fn rust_panic() -> Exception {
    Exception::error(Term::atom(
        Atom::from_utf8(b"rust_panic").expect("rust_panic is valid ASCII"),
    ))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn rust_panic_dead() -> Result<Term, Exception> {
    Err(rust_panic())
}

#[derive(Debug)]
enum PasswordWorkError {
    Badarg,
    Cancelled,
}

type PasswordWork<T> = Result<T, PasswordWorkError>;

fn finish_password_work<T>(
    result: PasswordWork<T>,
    build: impl FnOnce(T) -> Term,
) -> Result<Term, Exception> {
    match result {
        Ok(value) => Ok(build(value)),
        Err(PasswordWorkError::Badarg) => Err(badarg()),
        // Cancellation is normally observed by dropping the parked future, so
        // this branch has no live caller. Keep a loud typed fallback for a
        // cancellation that races with an explicit final poll.
        Err(PasswordWorkError::Cancelled) => Err(rust_panic()),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn run_password_work<T, Op, Build>(op: Op, build: Build) -> Result<NativeOutcome, Exception>
where
    T: Send + 'static,
    Op: FnOnce(CancelToken) -> PasswordWork<T> + Send + 'static,
    Build: FnOnce(T) -> Term + Send + 'static,
{
    dreamvm_resources::native_trap::trap_blocking_with(
        op,
        move |result| finish_password_work(result, build),
        rust_panic_dead,
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
fn run_password_work<T, Op, OffSlot, Build>(
    op: Op,
    off_slot: OffSlot,
    build: Build,
) -> Result<NativeOutcome, Exception>
where
    T: Send + 'static,
    Op: FnOnce(CancelToken) -> PasswordWork<T> + Send + 'static,
    OffSlot: FnOnce(T) -> Term + Send + 'static,
    Build: FnOnce(T) -> PasswordResumeResult + Send + 'static,
{
    dreamvm_resources::native_trap::trap_blocking_resume_with(
        op,
        move |result| finish_password_work(result, off_slot),
        move |result| Box::new(PasswordResumeRecipe::from_work(result, build)),
        || Box::new(PasswordResumeRecipe::worker_dead()),
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
enum PasswordResumeResult {
    Binary(Vec<u8>),
    Integer(i64),
    Argon2Hash(Argon2HashOutcome),
    Exception(PasswordResumeException),
}

#[cfg(feature = "term-heap-kernel-migration")]
enum PasswordResumeException {
    Badarg,
    RustPanic,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct PasswordResumeRecipe {
    result: PasswordResumeResult,
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn resume_build_failure() -> ResumeFailure {
    ResumeFailure::new(ResumeFailureKind::Build, false)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn owned_generic_error(atom: Atom) -> Result<OwnedException, ResumeFailure> {
    let layout = OwnedExceptionTermLayout::new(false, false, false, false, false, false)
        .map_err(|_| resume_build_failure())?;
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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
// Term marshalling helpers
// ---------------------------------------------------------------------------

/// Read a `binary()` term into bytes, or `None` if it is not a whole-byte
/// binary. (`enif_inspect_binary` rejects bitstrings and non-binaries.)
fn binary_bytes(term: &Term) -> Option<Vec<u8>> {
    match term.view() {
        ReprView::Binary(b) => Some(b.to_vec()),
        _ => None,
    }
}

/// Read a LATIN1 charlist (`[byte()]`) into bytes, or `None` if the term is
/// not a proper list of integers in `0..=255`. Mirrors `enif_get_string`
/// with `ERL_NIF_LATIN1`, which the bcrypt + argon2 NIFs use for their string
/// arguments (the wrappers pass `:binary.bin_to_list/1` results).
#[cfg(test)]
fn charlist_bytes(term: &Term) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut cursor = term.clone();
    loop {
        match cursor.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(head, tail) => {
                match head.view() {
                    ReprView::Int(n) if (0..=255).contains(&n) => out.push(n as u8),
                    _ => return None,
                }
                let next = tail.clone();
                cursor = next;
            }
            _ => return None,
        }
    }
}

/// Read the fixed-buffer C strings used by the pinned password NIFs.
///
/// The package tests `enif_get_string` with `!`. A too-small buffer returns a
/// negative truncation result, which C treats as success, so the observable
/// contract is truncation to `capacity - 1`, not `badarg`. Embedded NUL also
/// ends the C string.
fn fixed_c_string(term: &Term, capacity: usize) -> Option<Vec<u8>> {
    let limit = capacity.checked_sub(1)?;
    let mut bytes = Vec::with_capacity(limit);
    let mut cursor = term.clone();
    loop {
        match cursor.view() {
            ReprView::Nil => break,
            ReprView::Cons(head, tail) => {
                let byte = match head.view() {
                    ReprView::Int(value) if (0..=255).contains(&value) => value as u8,
                    _ => return None,
                };
                // `enif_get_string` validates and copies this one extra byte,
                // replaces it with NUL, then returns immediately. It does not
                // inspect the rest of an oversized list.
                if bytes.len() == limit {
                    break;
                }
                bytes.push(byte);
                cursor = tail.clone();
            }
            _ => return None,
        }
    }
    if let Some(nul) = bytes.iter().position(|byte| *byte == 0) {
        bytes.truncate(nul);
    }
    Some(bytes)
}

/// Build a LATIN1 charlist (`[byte()]`) term from bytes. The bcrypt/argon2
/// NIFs return strings via `enif_make_string(..., ERL_NIF_LATIN1)`, which the
/// Elixir wrappers normalise with `:binary.list_to_bin/1`.
fn charlist_of(bytes: &[u8]) -> Term {
    bytes
        .iter()
        .rev()
        .fold(Term::nil(), |acc, &b| Term::cons(Term::int(b as i64), acc))
}

/// Read an unsigned integer in `enif_get_uint` range, or `None`.
fn uint(term: &Term) -> Option<u32> {
    match term.view() {
        ReprView::Int(n) if (0..=u32::MAX as i64).contains(&n) => Some(n as u32),
        _ => None,
    }
}

/// Read a (possibly negative) machine integer, `enif_get_int` style.
fn int(term: &Term) -> Option<i64> {
    match term.view() {
        ReprView::Int(n) => Some(n),
        _ => None,
    }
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
pub fn bif_bcrypt_gensalt_nif_3(
    csalt: Term,
    log_rounds: Term,
    minor: Term,
) -> Result<Term, Exception> {
    let csalt = binary_bytes(&csalt).ok_or_else(badarg)?;
    if csalt.len() != 16 {
        return Err(badarg());
    }
    let log_rounds = uint(&log_rounds).ok_or_else(badarg)?;
    let minor = uint(&minor).ok_or_else(badarg)?;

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
    Ok(Term::binary(salt))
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
pub fn bif_bcrypt_hash_nif_2(password: Term, salt: Term) -> Result<NativeOutcome, Exception> {
    let password = fixed_c_string(&password, 256).ok_or_else(badarg)?;
    let salt = fixed_c_string(&salt, 30).ok_or_else(badarg)?;
    let salt_str = std::str::from_utf8(&salt).map_err(|_| badarg())?;

    // Salt shape: "$2{minor}${NN}${22-char-b64}". Split into version + cost +
    // base64 salt and decode the 16-byte raw salt.
    let (minor_char, cost, raw_salt) = parse_bcrypt_salt(salt_str).ok_or_else(badarg)?;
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        run_password_work(op, Term::binary)
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        run_password_work(op, Term::binary, PasswordResumeResult::Binary)
    }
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
pub fn bif_bcrypt_checkpass_nif_2(
    password: Term,
    stored_hash: Term,
) -> Result<NativeOutcome, Exception> {
    let password = fixed_c_string(&password, 256).ok_or_else(badarg)?;
    let stored = fixed_c_string(&stored_hash, 61).ok_or_else(badarg)?;
    let stored_str = std::str::from_utf8(&stored).map_err(|_| badarg())?;
    // The C NIF returns -1 on any hash failure (e.g. malformed stored hash),
    // never raises; mirror that (a malformed stored hash is a non-match).
    let stored = stored_str.to_owned();
    let op = move |cancel| {
        run_uninterruptible(cancel, || {
            Ok(crate::verify_bcrypt(&password, &stored).unwrap_or(false))
        })
    };
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        run_password_work(op, |matched| Term::int(if matched { 0 } else { -1 }))
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        run_password_work(
            op,
            |matched| Term::int(if matched { 0 } else { -1 }),
            |matched| PasswordResumeResult::Integer(if matched { 0 } else { -1 }),
        )
    }
}

/// Parse a 29-byte bcrypt salt string `$2{minor}${NN}${22-char-b64}` into
/// `(minor_char, cost, raw_16_byte_salt)`.
fn parse_bcrypt_salt(salt: &str) -> Option<(u8, u32, [u8; 16])> {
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
pub fn bif_argon2_hash_nif_10(
    t_cost: Term,
    m: Term,
    parallelism: Term,
    password: Term,
    salt: Term,
    raw: Term,
    hashlen: Term,
    encodedlen: Term,
    argon2_type: Term,
    version: Term,
) -> Result<NativeOutcome, Exception> {
    let t_cost = uint(&t_cost).ok_or_else(badarg)?;
    let m = uint(&m).ok_or_else(badarg)?;
    let parallelism = uint(&parallelism).ok_or_else(badarg)?;
    let password = binary_bytes(&password).ok_or_else(badarg)?;
    let salt = binary_bytes(&salt).ok_or_else(badarg)?;
    let raw = uint(&raw).ok_or_else(badarg)?;
    let hashlen = uint(&hashlen).ok_or_else(badarg)?;
    let encodedlen = uint(&encodedlen).ok_or_else(badarg)?;
    let type_int = uint(&argon2_type).ok_or_else(badarg)?;
    let version = uint(&version).ok_or_else(badarg)?;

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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        run_password_work(op, argon2_hash_term)
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        run_password_work(op, argon2_hash_term, PasswordResumeResult::Argon2Hash)
    }
}

enum Argon2HashOutcome {
    Success(Argon2HashResult),
    Error(i64),
}

struct Argon2HashResult {
    raw_hex: Option<Vec<u8>>,
    encoded: Vec<u8>,
}

fn argon2_hash_term(outcome: Argon2HashOutcome) -> Term {
    match outcome {
        Argon2HashOutcome::Success(result) => {
            let hash_elem = result
                .raw_hex
                .as_deref()
                .map_or_else(Term::nil, charlist_of);
            Term::tuple(vec![hash_elem, charlist_of(&result.encoded)])
        }
        Argon2HashOutcome::Error(code) => Term::int(code),
    }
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
pub fn bif_argon2_verify_nif_3(
    stored_hash: Term,
    password: Term,
    argon2_type: Term,
) -> Result<NativeOutcome, Exception> {
    let stored = fixed_c_string(&stored_hash, 1024).ok_or_else(badarg)?;
    let password = binary_bytes(&password).ok_or_else(badarg)?;
    let type_int = uint(&argon2_type).ok_or_else(badarg)?;
    let algo = match argon2_algo(type_int) {
        Some(algo) => algo,
        None => return Ok(NativeOutcome::Return(Term::int(ARGON2_INCORRECT_TYPE))),
    };
    let stored = match String::from_utf8(stored) {
        Ok(stored) => stored,
        Err(_) => return Ok(NativeOutcome::Return(Term::int(ARGON2_DECODING_FAIL))),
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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        run_password_work(op, Term::int)
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        run_password_work(op, Term::int, PasswordResumeResult::Integer)
    }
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

fn validate_argon2_hash(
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

struct ParsedArgon2Phc {
    version: u32,
    m_cost: u32,
    t_cost: u32,
    parallelism: u32,
    salt: Vec<u8>,
    expected: Vec<u8>,
}

fn parse_argon2_phc(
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

fn encode_argon2_base64(value: &[u8]) -> Result<Vec<u8>, i64> {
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

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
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

fn argon2_compute_error(error: argon2::Error) -> i64 {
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
pub fn bif_argon2_error_nif_1(error_code: Term) -> Result<Term, Exception> {
    let code = int(&error_code)
        .filter(|code| (i32::MIN as i64..=i32::MAX as i64).contains(code))
        .ok_or_else(badarg)?;
    let msg = argon2_error_message(code);
    Ok(charlist_of(msg.as_bytes()))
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
pub fn bif_argon2_encodedlen_nif_6(
    t_cost: Term,
    m: Term,
    parallelism: Term,
    saltlen: Term,
    hashlen: Term,
    argon2_type: Term,
) -> Result<Term, Exception> {
    let t_cost = uint(&t_cost).ok_or_else(badarg)?;
    let m = uint(&m).ok_or_else(badarg)?;
    let parallelism = uint(&parallelism).ok_or_else(badarg)?;
    let saltlen = uint(&saltlen).ok_or_else(badarg)?;
    let hashlen = uint(&hashlen).ok_or_else(badarg)?;
    let type_int = uint(&argon2_type).ok_or_else(badarg)?;
    let m_cost = 1u32.checked_shl(m).ok_or_else(badarg)?;
    let len = argon2_encodedlen(t_cost, m_cost, parallelism, saltlen, hashlen, type_int);
    Ok(Term::int(len as i64))
}

// ---------------------------------------------------------------------------
// argon2 helpers
// ---------------------------------------------------------------------------

fn argon2_algo(type_int: u32) -> Option<Algorithm> {
    match type_int {
        0 => Some(Algorithm::Argon2d),
        1 => Some(Algorithm::Argon2i),
        2 => Some(Algorithm::Argon2id),
        _ => None,
    }
}

fn hex_lower(bytes: &[u8]) -> Result<Vec<u8>, ()> {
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
fn argon2_encodedlen(
    t_cost: u32,
    m_cost: u32,
    parallelism: u32,
    saltlen: u32,
    hashlen: u32,
    type_int: u32,
) -> u32 {
    // Reference formula (encoding.c:argon2_encodedlen):
    //   strlen("$$v=$m=,t=,p=$$") + numlen(t) + numlen(m) + numlen(p)
    //   + b64len(saltlen) + b64len(hashlen) + numlen(version) + strlen(type)
    // We reproduce its arithmetic exactly so the length matches the C NIF.
    fn b64len(len: u32) -> u32 {
        let olen = len.div_ceil(3) * 4;
        // The reference strips '=' padding.
        match len % 3 {
            1 => olen.saturating_sub(2),
            2 => olen.saturating_sub(1),
            _ => olen,
        }
    }
    fn numlen(mut n: u32) -> u32 {
        let mut l = 1;
        while n >= 10 {
            n /= 10;
            l += 1;
        }
        l
    }
    let type_str_len = match type_int {
        0 => "argon2d".len() as u32,
        1 => "argon2i".len() as u32,
        _ => "argon2id".len() as u32,
    };
    // "$" + type + "$v=" + numlen(version=19=2) + "$m=" + numlen(m) + ",t="
    //   + numlen(t) + ",p=" + numlen(p) + "$" + b64(salt) + "$" + b64(hash)
    1 + type_str_len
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
        + 1 // trailing NUL in argon2_encodedlen's C buffer size
}

/// Complete argon2 reference error-message table (`argon2_error_message`).
fn argon2_error_message(code: i64) -> &'static str {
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
    #[cfg(feature = "term-heap-kernel-migration")]
    use dreamvm_error::{ResumeContextTerminal, ResumeDestination};

    #[cfg(feature = "term-heap-kernel-migration")]
    #[derive(Default)]
    struct ResumeProbe {
        returns: usize,
        raises: usize,
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    impl ResumeDestination for ResumeProbe {
        fn install_return_term(
            &mut self,
            _plan: dreamvm_term::PreparedTermBuildPlan,
        ) -> Result<(), ResumeFailure> {
            self.returns += 1;
            Ok(())
        }

        fn install_raise_term(
            &mut self,
            _class: Class,
            _plan: dreamvm_term::PreparedTermBuildPlan,
        ) -> Result<(), ResumeFailure> {
            self.raises += 1;
            Ok(())
        }

        fn install_raise_owned_exception(
            &mut self,
            _exception: OwnedException,
        ) -> Result<(), ResumeFailure> {
            self.raises += 1;
            Ok(())
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn resume_recipe(recipe: PasswordResumeRecipe) -> (ResumeContextTerminal, ResumeProbe) {
        let mut destination = ResumeProbe::default();
        let mut context = ResumeContext::new(&mut destination);
        let _disposition = Box::new(recipe).resume(&mut context).unwrap();
        let terminal = context.into_terminal();
        (terminal, destination)
    }

    fn cl(s: &[u8]) -> Term {
        charlist_of(s)
    }

    fn returned(outcome: NativeOutcome) -> Term {
        match outcome {
            NativeOutcome::Return(term) => term,
            other => panic!("off-slot password call must return directly, got {other:?}"),
        }
    }

    // -- term helpers -------------------------------------------------------

    #[test]
    fn charlist_round_trips() {
        let bytes = b"$2b$04$abcdefghijklmnopqrstuv";
        let term = charlist_of(bytes);
        assert_eq!(charlist_bytes(&term).unwrap(), bytes.to_vec());
    }

    #[test]
    fn charlist_rejects_non_byte() {
        let t = Term::cons(Term::int(300), Term::nil());
        assert!(charlist_bytes(&t).is_none());
    }

    #[test]
    fn fixed_c_string_stops_only_after_a_valid_overflow_byte() {
        let bad_tail = Term::atom(Atom::from_utf8(b"bad_tail").expect("atom"));
        let oversized = Term::cons(
            Term::int(1),
            Term::cons(
                Term::int(2),
                Term::cons(Term::int(3), Term::cons(Term::int(4), bad_tail.clone())),
            ),
        );
        assert_eq!(fixed_c_string(&oversized, 4), Some(vec![1, 2, 3]));

        let invalid_overflow = Term::cons(
            Term::int(1),
            Term::cons(
                Term::int(2),
                Term::cons(Term::int(3), Term::cons(bad_tail.clone(), Term::nil())),
            ),
        );
        assert_eq!(fixed_c_string(&invalid_overflow, 4), None);

        let improper_at_limit = Term::cons(
            Term::int(1),
            Term::cons(Term::int(2), Term::cons(Term::int(3), bad_tail)),
        );
        assert_eq!(fixed_c_string(&improper_at_limit, 4), None);
    }

    #[test]
    fn fallible_argon2_buffer_helper_surfaces_reservation_failure() {
        let result = try_default_vec_with::<Block>(8, |_values, _additional| Err(()));
        assert!(result.is_err());
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_recipe_exhausts_binary_integer_and_argon2_return_shapes() {
        for recipe in [
            PasswordResumeRecipe::from_work(Ok(vec![0x42; 60]), PasswordResumeResult::Binary),
            PasswordResumeRecipe::from_work(Ok(-35_i64), PasswordResumeResult::Integer),
            PasswordResumeRecipe::from_work(
                Ok(Argon2HashOutcome::Success(Argon2HashResult {
                    raw_hex: Some(b"0123".to_vec()),
                    encoded: b"$argon2id$v=19$fixture".to_vec(),
                })),
                PasswordResumeResult::Argon2Hash,
            ),
            PasswordResumeRecipe::from_work(
                Ok(Argon2HashOutcome::Error(ARGON2_MEMORY_ALLOCATION_ERROR)),
                PasswordResumeResult::Argon2Hash,
            ),
        ] {
            let (terminal, destination) = resume_recipe(recipe);
            assert_eq!(terminal, ResumeContextTerminal::Returned);
            assert_eq!(destination.returns, 1);
            assert_eq!(destination.raises, 0);
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_recipe_routes_badarg_cancel_and_worker_death_to_owned_exceptions() {
        let badarg =
            PasswordResumeRecipe::from_work(Err::<u8, _>(PasswordWorkError::Badarg), |_| {
                unreachable!("a rejected worker result has no value")
            });
        let cancelled =
            PasswordResumeRecipe::from_work(Err::<u8, _>(PasswordWorkError::Cancelled), |_| {
                unreachable!("a cancelled worker result has no value")
            });
        for recipe in [badarg, cancelled, PasswordResumeRecipe::worker_dead()] {
            let (terminal, destination) = resume_recipe(recipe);
            assert_eq!(terminal, ResumeContextTerminal::Raised);
            assert_eq!(destination.returns, 0);
            assert_eq!(destination.raises, 1);
        }
    }

    #[test]
    fn selected_password_source_keeps_legacy_traps_out_of_the_selected_boundary() {
        let source = include_str!("nif.rs");
        let production = source
            .split("#[cfg(test)]\nmod tests")
            .next()
            .expect("production password source");
        assert_eq!(production.matches("trap_blocking_resume_with(").count(), 1);
        assert_eq!(production.matches("trap_blocking_with(").count(), 1);
        assert!(production.contains(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nfn run_password_work"
        ));
        let recipe = production
            .split("struct PasswordResumeRecipe")
            .nth(1)
            .and_then(|tail| tail.split("fn run_uninterruptible").next())
            .expect("selected recipe source section");
        for forbidden in [
            "Term::atom",
            "Term::binary",
            "Term::cons",
            "Term::int",
            "Term::nil",
            "Term::tuple",
            "&Term",
            ": Term",
            "OffHeapTerm",
            "ExecutionWord",
            "ProcessTermScope",
        ] {
            assert!(
                !recipe.contains(forbidden),
                "selected recipe retained forbidden authority: {forbidden}"
            );
        }
    }

    // -- bcrypt -------------------------------------------------------------

    #[test]
    fn bcrypt_gensalt_then_hash_then_check_round_trips() {
        // 16-byte salt (deterministic for the test), log_rounds 4, minor 'b'.
        let csalt = Term::binary(vec![0x42u8; 16]);
        let salt_term =
            bif_bcrypt_gensalt_nif_3_inner(csalt, Term::int(4), Term::int(b'b' as i64)).unwrap();
        let salt_bytes = binary_bytes(&salt_term).unwrap();
        assert_eq!(salt_bytes.len(), 29, "salt must be 29 bytes");
        assert!(salt_bytes.starts_with(b"$2b$04$"));

        // hash_nif takes charlists for password + salt.
        let hash_term = returned(
            bif_bcrypt_hash_nif_2_inner(cl(b"password"), charlist_of(&salt_bytes)).unwrap(),
        );
        let hash_bytes = binary_bytes(&hash_term).unwrap();
        assert_eq!(hash_bytes.len(), 60, "bcrypt hash must be 60 bytes");
        assert!(hash_bytes.starts_with(b"$2b$04$"));

        // checkpass_nif: correct password -> 0, wrong -> -1.
        let ok = returned(
            bif_bcrypt_checkpass_nif_2_inner(cl(b"password"), charlist_of(&hash_bytes)).unwrap(),
        );
        assert_eq!(int(&ok).unwrap(), 0);
        let bad = returned(
            bif_bcrypt_checkpass_nif_2_inner(cl(b"wrong"), charlist_of(&hash_bytes)).unwrap(),
        );
        assert_eq!(int(&bad).unwrap(), -1);
    }

    #[test]
    fn bcrypt_gensalt_rejects_wrong_salt_len() {
        let csalt = Term::binary(vec![0u8; 15]);
        assert!(
            bif_bcrypt_gensalt_nif_3_inner(csalt, Term::int(12), Term::int(b'b' as i64)).is_err()
        );
    }

    #[test]
    fn bcrypt_fixed_buffers_truncate_like_the_pinned_c_nif() {
        let csalt = Term::binary(vec![0x42; 16]);
        let cast_minor = bif_bcrypt_gensalt_nif_3_inner(csalt, Term::int(4), Term::int(353))
            .expect("uint minor is cast to uint8");
        assert!(binary_bytes(&cast_minor).unwrap().starts_with(b"$2a$04$"));

        let salt = b"$2b$04$OiHAOiHAOiHAOiHAOiHAOe";
        let mut extended_salt = salt.to_vec();
        extended_salt.extend_from_slice(b"trailing");
        let expected =
            returned(bif_bcrypt_hash_nif_2_inner(cl(b"password"), charlist_of(salt)).unwrap());
        let truncated = returned(
            bif_bcrypt_hash_nif_2_inner(cl(b"password"), charlist_of(&extended_salt)).unwrap(),
        );
        assert_eq!(truncated, expected);
    }

    #[test]
    fn bcrypt_checkpass_known_2a_hash() {
        // Known $2a$ hash from the bcrypt crate test suite: password "password".
        let known = b"$2a$04$UuTkLRZZ6QofpDOlMz32MuuxEHA43WOemOYHPz6.SjsVsyO1tDU96";
        let ok = returned(
            bif_bcrypt_checkpass_nif_2_inner(cl(b"password"), charlist_of(known)).unwrap(),
        );
        assert_eq!(int(&ok).unwrap(), 0);
    }

    // -- argon2 -------------------------------------------------------------

    #[test]
    fn argon2_hash_nif_encoded_round_trips_with_verify() {
        // t=1, m=8 (256 KiB), p=1, type=2 (Argon2id), version 0 -> 0x13.
        // raw=0 (encoded format), hashlen=32, encodedlen includes the C NUL.
        let result = returned(
            bif_argon2_hash_nif_10_inner(
                Term::int(1),
                Term::int(8),
                Term::int(1),
                Term::binary(b"password".to_vec()),
                Term::binary(b"somesalt16bytes!".to_vec()),
                Term::int(0),
                Term::int(32),
                Term::int(96),
                Term::int(2),
                Term::int(0),
            )
            .unwrap(),
        );
        let elems = match result.view() {
            ReprView::Tuple(t) => t.to_vec(),
            _ => panic!("expected a 2-tuple"),
        };
        assert_eq!(elems.len(), 2);
        let encoded = charlist_bytes(&elems[1]).unwrap();
        let encoded_str = std::str::from_utf8(&encoded).unwrap();
        assert!(
            encoded_str.starts_with("$argon2id$v=19$"),
            "expected PHC prefix, got {encoded_str}"
        );

        // verify_nif: correct -> 0, wrong -> -35.
        let ok = returned(
            bif_argon2_verify_nif_3_inner(
                charlist_of(&encoded),
                Term::binary(b"password".to_vec()),
                Term::int(2),
            )
            .unwrap(),
        );
        assert_eq!(int(&ok).unwrap(), 0);
        let bad = returned(
            bif_argon2_verify_nif_3_inner(
                charlist_of(&encoded),
                Term::binary(b"wrong".to_vec()),
                Term::int(2),
            )
            .unwrap(),
        );
        assert_eq!(int(&bad).unwrap(), ARGON2_VERIFY_MISMATCH);
    }

    #[test]
    fn argon2_hash_nif_raw_format_returns_hex() {
        // raw=1 -> first element is lowercase-hex of the 32-byte raw hash.
        let result = returned(
            bif_argon2_hash_nif_10_inner(
                Term::int(1),
                Term::int(8),
                Term::int(1),
                Term::binary(b"password".to_vec()),
                Term::binary(b"somesalt16bytes!".to_vec()),
                Term::int(1),
                Term::int(32),
                Term::int(0),
                Term::int(2),
                Term::int(0),
            )
            .unwrap(),
        );
        let elems = match result.view() {
            ReprView::Tuple(t) => t.to_vec(),
            _ => panic!("expected a 2-tuple"),
        };
        let hex = charlist_bytes(&elems[0]).unwrap();
        assert_eq!(hex.len(), 64, "32-byte hash -> 64 hex chars");
        assert!(hex.iter().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn unsupported_raw_argon2_version_is_a_loud_temporary_divergence() {
        // The reference accepts v=17, but RustCrypto's public model is closed
        // over v=16 and v=19. Keep this explicit until the backlog item lands.
        let result = returned(
            bif_argon2_hash_nif_10_inner(
                Term::int(1),
                Term::int(8),
                Term::int(1),
                Term::binary(b"password".to_vec()),
                Term::binary(b"0123456789abcdef".to_vec()),
                Term::int(0),
                Term::int(32),
                Term::int(96),
                Term::int(2),
                Term::int(17),
            )
            .unwrap(),
        );
        assert_eq!(int(&result), Some(ARGON2_INCORRECT_TYPE));
    }

    #[test]
    fn argon2_encodedlen_matches_actual_encoding() {
        // The reported length must equal the actual encoded PHC string length.
        let len_term = bif_argon2_encodedlen_nif_6_inner(
            Term::int(1),
            Term::int(8),
            Term::int(1),
            Term::int(16),
            Term::int(32),
            Term::int(2),
        )
        .unwrap();
        let reported = int(&len_term).unwrap() as usize;

        let result = returned(
            bif_argon2_hash_nif_10_inner(
                Term::int(1),
                Term::int(8),
                Term::int(1),
                Term::binary(b"password".to_vec()),
                Term::binary(b"0123456789abcdef".to_vec()),
                Term::int(0),
                Term::int(32),
                Term::int(reported as i64),
                Term::int(2),
                Term::int(0),
            )
            .unwrap(),
        );
        let elems = match result.view() {
            ReprView::Tuple(t) => t.to_vec(),
            _ => panic!("expected a 2-tuple"),
        };
        let encoded = charlist_bytes(&elems[1]).unwrap();
        assert_eq!(
            encoded.len() + 1,
            reported,
            "argon2_encodedlen includes the C string's trailing NUL"
        );
    }

    #[test]
    fn argon2_error_nif_matches_the_complete_reference_table() {
        let expected = [
            "OK",
            "Output pointer is NULL",
            "Output is too short",
            "Output is too long",
            "Password is too short",
            "Password is too long",
            "Salt is too short",
            "Salt is too long",
            "Associated data is too short",
            "Associated data is too long",
            "Secret is too short",
            "Secret is too long",
            "Time cost is too small",
            "Time cost is too large",
            "Memory cost is too small",
            "Memory cost is too large",
            "Too few lanes",
            "Too many lanes",
            "Password pointer is NULL, but password length is not 0",
            "Salt pointer is NULL, but salt length is not 0",
            "Secret pointer is NULL, but secret length is not 0",
            "Associated data pointer is NULL, but ad length is not 0",
            "Memory allocation error",
            "The free memory callback is NULL",
            "The allocate memory callback is NULL",
            "Argon2_Context context is NULL",
            "There is no such version of Argon2",
            "Output pointer mismatch",
            "Not enough threads",
            "Too many threads",
            "Missing arguments",
            "Encoding failed",
            "Decoding failed",
            "Threading failure",
            "Some of encoded parameters are too long or too short",
            "The password does not match the supplied hash",
        ];
        for (magnitude, expected) in expected.iter().enumerate() {
            let code = -(magnitude as i64);
            let term = bif_argon2_error_nif_1_inner(Term::int(code)).unwrap();
            assert_eq!(charlist_bytes(&term).unwrap(), expected.as_bytes());
        }
    }
}
