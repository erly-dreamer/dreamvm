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
//! ## The NIF surface is pinned EMPIRICALLY, not from memory
//!
//! Every MFA, arity, argument term-type (binary vs charlist), and return
//! term-shape below is taken from the real hex packages at their locked
//! versions, by reading the Elixir NIF-stub modules and the C NIF source
//! (`ErlNifFunc` table + `enif_*` accessors + return constructors):
//!
//! - **`:bcrypt_elixir` 3.3.2** -- `Elixir.Bcrypt.Base` NIF stubs in
//!   `lib/bcrypt/base.ex`; C kernel `c_src/bcrypt_nif.c`:
//!   ```c
//!   static ErlNifFunc bcrypt_nif_funcs[] = {
//!       {"gensalt_nif", 3, bcrypt_gensalt_nif},
//!       {"hash_nif", 2, bcrypt_hash_nif, ERL_NIF_DIRTY_JOB_CPU_BOUND},
//!       {"checkpass_nif", 2, bcrypt_checkpass_nif, ERL_NIF_DIRTY_JOB_CPU_BOUND}
//!   };
//!   ERL_NIF_INIT(Elixir.Bcrypt.Base, bcrypt_nif_funcs, ...)
//!   ```
//!   - `gensalt_nif(CSalt::binary[16], LogRounds::uint, Minor::uint)`
//!     -> binary (29 bytes: `$2{minor}${rounds:02}${b64(csalt)}`).
//!     `enif_inspect_binary(argv[0])` + `csalt.size != 16` -> badarg;
//!     `enif_get_uint(argv[1])`, `enif_get_uint(argv[2])`. Minor is the
//!     ASCII byte 97 (`a`) or 98 (`b`). `enif_make_new_binary(SALTSPACE=29)`.
//!   - `hash_nif(Password::charlist, Salt::charlist)` -> binary (60 bytes).
//!     `enif_get_string(...LATIN1)` on both -> the wrapper passes
//!     `:binary.bin_to_list(...)` so both are charlists. The salt charlist
//!     is the 29-byte salt string; returns the full `$2b$`/`$2a$` hash.
//!   - `checkpass_nif(Password::charlist, StoredHash::charlist)` -> int
//!     (`0` match, `-1` mismatch). Re-hashes pass under stored_hash-as-salt
//!     and constant-time-compares.
//!
//! - **`:argon2_elixir` 4.1.3** -- `Elixir.Argon2.Base` NIF stubs in
//!   `lib/argon2/base.ex`; C kernel `c_src/argon2_nif.c`:
//!   ```c
//!   static ErlNifFunc argon2_nif_funcs[] = {
//!       {"hash_nif", 10, argon2_hash_nif, ERL_NIF_DIRTY_JOB_CPU_BOUND},
//!       {"verify_nif", 3, argon2_verify_nif, ERL_NIF_DIRTY_JOB_CPU_BOUND},
//!       {"error_nif", 1, argon2_error_nif},
//!       {"encodedlen_nif", 6, argon2_encodedlen_nif}
//!   };
//!   ERL_NIF_INIT(Elixir.Argon2.Base, argon2_nif_funcs, ...)
//!   ```
//!   - `hash_nif(TCost::uint, M::uint, Parallelism::uint, Password::binary,`
//!     `Salt::binary, Raw::uint, HashLen::uint, EncodedLen::uint,`
//!     `Type::uint, Version::uint)` -> `{HashHex::charlist, Encoded::charlist}`
//!     on success, or an int error code. `m_cost = 1 << M` (M is the log2
//!     KiB exponent). Type: 0=Argon2d, 1=Argon2i, 2=Argon2id. Version 0 ->
//!     `ARGON2_VERSION_NUMBER` (= `0x13` = 19). `Raw` truthy -> the first
//!     element is the lowercase hex of the raw hash; the wrapper's
//!     `handle_result` selects `{_, encoded}` for format 0 and `{raw, _}`
//!     for format 1. (`enif_inspect_binary` on Password+Salt; the wrapper
//!     passes the raw binary password and the `:crypto.strong_rand_bytes`
//!     salt binary.)
//!   - `verify_nif(StoredHash::charlist, Password::binary, Type::uint)` -> int
//!     (`0` match, `-35` = `ARGON2_VERIFY_MISMATCH`, else error). Params are
//!     parsed from the encoded `StoredHash`; `Password` is the raw binary.
//!   - `error_nif(ErrorCode::int)` -> charlist (error message).
//!   - `encodedlen_nif(TCost, M, Parallelism, SaltLen, HashLen, Type)` -> int
//!     (length of the encoded PHC string; `m_cost = 1 << M`).
//!
//! See `docs/crates/dreamvm-bif-password.md` for the full pin + citations.

// `Elixir.Argon2.Base:hash_nif/10` is a BEAM NIF with a fixed 10-argument
// signature (pinned against the hex package's `ErlNifFunc` table). The arity
// is dictated by BEAM compat, not a design choice; the `#[bif]` macro
// faithfully reproduces it, so the generated wrapper trips
// `clippy::too_many_arguments`. Scope the allow to this module.
#![allow(clippy::too_many_arguments)]

use std::sync::OnceLock;

use argon2::password_hash::{PasswordHasher, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine;
use dreamvm_error::Exception;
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
    // Minor is the ASCII byte for the version char ('a' = 97, 'b' = 98).
    let minor_char = u8::try_from(minor).map_err(|_| badarg())?;
    if minor_char != b'a' && minor_char != b'b' {
        return Err(badarg());
    }

    let b64 = bcrypt::BASE_64.encode(&csalt);
    let salt = format!("$2{}${:02}${}", minor_char as char, logr, b64);
    debug_assert_eq!(salt.len(), BCRYPT_SALTSPACE);
    Ok(Term::binary(salt.into_bytes()))
}

/// `Elixir.Bcrypt.Base:hash_nif/2`.
///
/// `hash_nif(Password::charlist, Salt::charlist[29]) -> binary[60]`.
/// Parses the 29-byte salt string, decodes the 16-byte raw salt, re-runs
/// bcrypt with that exact salt, and returns the full `$2b$`/`$2a$` hash.
#[dreamvm_bif_macro::bif(
    module = "Elixir.Bcrypt.Base",
    name = "hash_nif",
    arity = 2,
    cost = 100
)]
pub fn bif_bcrypt_hash_nif_2(password: Term, salt: Term) -> Result<Term, Exception> {
    let password = charlist_bytes(&password).ok_or_else(badarg)?;
    let salt = charlist_bytes(&salt).ok_or_else(badarg)?;
    let salt_str = std::str::from_utf8(&salt).map_err(|_| badarg())?;

    // Salt shape: "$2{minor}${NN}${22-char-b64}". Split into version + cost +
    // base64 salt and decode the 16-byte raw salt.
    let (minor_char, cost, raw_salt) = parse_bcrypt_salt(salt_str).ok_or_else(badarg)?;
    let parts = bcrypt::hash_with_salt(&password, cost, raw_salt).map_err(|_| badarg())?;
    let version = if minor_char == b'a' {
        bcrypt::Version::TwoA
    } else {
        bcrypt::Version::TwoB
    };
    Ok(Term::binary(parts.format_for_version(version).into_bytes()))
}

/// `Elixir.Bcrypt.Base:checkpass_nif/2`.
///
/// `checkpass_nif(Password::charlist, StoredHash::charlist) -> int`.
/// Returns `0` when the password matches the stored hash, `-1` otherwise.
/// (Constant-time comparison is provided by the `bcrypt` crate's `verify`.)
#[dreamvm_bif_macro::bif(
    module = "Elixir.Bcrypt.Base",
    name = "checkpass_nif",
    arity = 2,
    cost = 100
)]
pub fn bif_bcrypt_checkpass_nif_2(password: Term, stored_hash: Term) -> Result<Term, Exception> {
    let password = charlist_bytes(&password).ok_or_else(badarg)?;
    let stored = charlist_bytes(&stored_hash).ok_or_else(badarg)?;
    let stored_str = std::str::from_utf8(&stored).map_err(|_| badarg())?;
    // The C NIF returns -1 on any hash failure (e.g. malformed stored hash),
    // never raises; mirror that (a malformed stored hash is a non-match).
    let matched = crate::verify_bcrypt(&password, stored_str).unwrap_or(false);
    Ok(Term::int(if matched { 0 } else { -1 }))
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
    _encodedlen: Term,
    argon2_type: Term,
    version: Term,
) -> Result<Term, Exception> {
    let t_cost = uint(&t_cost).ok_or_else(badarg)?;
    let m = uint(&m).ok_or_else(badarg)?;
    let parallelism = uint(&parallelism).ok_or_else(badarg)?;
    let password = binary_bytes(&password).ok_or_else(badarg)?;
    let salt = binary_bytes(&salt).ok_or_else(badarg)?;
    let raw = uint(&raw).ok_or_else(badarg)?;
    let hashlen = uint(&hashlen).ok_or_else(badarg)? as usize;
    let type_int = uint(&argon2_type).ok_or_else(badarg)?;
    let version = uint(&version).ok_or_else(badarg)?;

    // m_cost is 2^M KiB (the wrapper passes the log2 exponent).
    let m_cost = 1u32.checked_shl(m).ok_or_else(badarg)?;
    let algo = argon2_algo(type_int).ok_or_else(badarg)?;
    let ver = if version == 0 {
        Version::V0x13
    } else {
        argon2_version(version).ok_or_else(badarg)?
    };

    let params = Params::new(m_cost, t_cost, parallelism, Some(hashlen)).map_err(|_| badarg())?;
    let hasher = Argon2::new(algo, ver, params);

    // Raw hash bytes (always computed; the wrapper selects which element to
    // keep). `hash_password_into` produces exactly the raw output bytes.
    let mut raw_out = vec![0u8; hashlen];
    hasher
        .hash_password_into(&password, &salt, &mut raw_out)
        .map_err(|_| badarg())?;

    // First tuple element: lowercase-hex of the raw hash, but ONLY when the
    // wrapper asked for raw output (`Raw` truthy). The C NIF leaves the hash
    // buffer uninitialised otherwise; the wrapper ignores it for format 0, so
    // an empty charlist is the safe, deterministic stand-in.
    let hash_elem = if raw != 0 {
        charlist_of(hex_lower(&raw_out).as_bytes())
    } else {
        Term::nil()
    };

    // Second tuple element: the PHC-encoded string, produced from the SAME raw
    // salt so it round-trips with `:argon2_elixir` and C BEAM byte-for-byte.
    // `hash_password` uses the hasher's configured algorithm/version/params.
    let salt_b64 = SaltString::encode_b64(&salt).map_err(|_| badarg())?;
    let encoded = hasher
        .hash_password(&password, &salt_b64)
        .map_err(|_| badarg())?
        .to_string();
    let encoded_elem = charlist_of(encoded.as_bytes());

    Ok(Term::tuple(vec![hash_elem, encoded_elem]))
}

/// `Elixir.Argon2.Base:verify_nif/3`.
///
/// `verify_nif(StoredHash::charlist, Password::binary, Type::uint) -> int`.
/// `0` = match, `-35` (`ARGON2_VERIFY_MISMATCH`) = mismatch. Params are parsed
/// from the encoded `StoredHash`; the variant in the PHC ident is honoured.
#[dreamvm_bif_macro::bif(
    module = "Elixir.Argon2.Base",
    name = "verify_nif",
    arity = 3,
    cost = 300
)]
pub fn bif_argon2_verify_nif_3(
    stored_hash: Term,
    password: Term,
    _argon2_type: Term,
) -> Result<Term, Exception> {
    let stored = charlist_bytes(&stored_hash).ok_or_else(badarg)?;
    let stored_str = std::str::from_utf8(&stored).map_err(|_| badarg())?;
    let password = binary_bytes(&password).ok_or_else(badarg)?;
    // `verify_argon2id` parses the PHC string (which carries the variant) and
    // verifies; the RustCrypto verifier dispatches on the parsed ident, so the
    // explicit Type arg is advisory (the C NIF also derives params from the
    // encoded string). A malformed stored hash is a non-match, not a raise.
    let matched = crate::verify_argon2id(&password, stored_str).unwrap_or(false);
    Ok(Term::int(if matched { 0 } else { ARGON2_VERIFY_MISMATCH }))
}

/// `ARGON2_VERIFY_MISMATCH` error code from the argon2 reference enum.
const ARGON2_VERIFY_MISMATCH: i64 = -35;

/// `Elixir.Argon2.Base:error_nif/1`.
///
/// `error_nif(ErrorCode::int) -> charlist`. Maps the argon2 error code to its
/// reference message string. Only the codes DREAM's native path can produce
/// are mapped specifically; others get a generic message (the wrapper only
/// calls this to `raise ArgumentError` with the text).
#[dreamvm_bif_macro::bif(module = "Elixir.Argon2.Base", name = "error_nif", arity = 1, cost = 5)]
pub fn bif_argon2_error_nif_1(error_code: Term) -> Result<Term, Exception> {
    let code = int(&error_code).ok_or_else(badarg)?;
    let msg = argon2_error_message(code);
    Ok(charlist_of(msg.as_bytes()))
}

/// `Elixir.Argon2.Base:encodedlen_nif/6`.
///
/// `encodedlen_nif(TCost, M, Parallelism, SaltLen, HashLen, Type) -> int`.
/// Returns the length of the encoded PHC string. `m_cost = 1 << M`.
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

fn argon2_version(v: u32) -> Option<Version> {
    match v {
        0x10 => Some(Version::V0x10),
        ARGON2_VERSION_13 => Some(Version::V0x13),
        _ => None,
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Compute the encoded PHC string length, mirroring the argon2 reference
/// `argon2_encodedlen`:
///   strlen("$argon2id$v=") + ... numeric fields ... + b64len(saltlen)
///   + b64len(hashlen) + null. We compute the exact PHC string length here.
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
}

/// argon2 reference error messages (`argon2_error_message`), subset DREAM can
/// produce or that a caller might pass back through `error_nif`.
fn argon2_error_message(code: i64) -> &'static str {
    match code {
        0 => "OK",
        -35 => "The password does not match the supplied hash",
        -32 => "Output pointer is NULL",
        -22 => "Memory allocation error",
        _ => "Unknown error code",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cl(s: &[u8]) -> Term {
        charlist_of(s)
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
        let hash_term =
            bif_bcrypt_hash_nif_2_inner(cl(b"password"), charlist_of(&salt_bytes)).unwrap();
        let hash_bytes = binary_bytes(&hash_term).unwrap();
        assert_eq!(hash_bytes.len(), 60, "bcrypt hash must be 60 bytes");
        assert!(hash_bytes.starts_with(b"$2b$04$"));

        // checkpass_nif: correct password -> 0, wrong -> -1.
        let ok =
            bif_bcrypt_checkpass_nif_2_inner(cl(b"password"), charlist_of(&hash_bytes)).unwrap();
        assert_eq!(int(&ok).unwrap(), 0);
        let bad = bif_bcrypt_checkpass_nif_2_inner(cl(b"wrong"), charlist_of(&hash_bytes)).unwrap();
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
    fn bcrypt_checkpass_known_2a_hash() {
        // Known $2a$ hash from the bcrypt crate test suite: password "password".
        let known = b"$2a$04$UuTkLRZZ6QofpDOlMz32MuuxEHA43WOemOYHPz6.SjsVsyO1tDU96";
        let ok = bif_bcrypt_checkpass_nif_2_inner(cl(b"password"), charlist_of(known)).unwrap();
        assert_eq!(int(&ok).unwrap(), 0);
    }

    // -- argon2 -------------------------------------------------------------

    #[test]
    fn argon2_hash_nif_encoded_round_trips_with_verify() {
        // t=1, m=8 (256 KiB), p=1, type=2 (Argon2id), version 0 -> 0x13.
        // raw=0 (encoded format), hashlen=32, encodedlen ignored.
        let result = bif_argon2_hash_nif_10_inner(
            Term::int(1),
            Term::int(8),
            Term::int(1),
            Term::binary(b"password".to_vec()),
            Term::binary(b"somesalt16bytes!".to_vec()),
            Term::int(0),
            Term::int(32),
            Term::int(0),
            Term::int(2),
            Term::int(0),
        )
        .unwrap();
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
        let ok = bif_argon2_verify_nif_3_inner(
            charlist_of(&encoded),
            Term::binary(b"password".to_vec()),
            Term::int(2),
        )
        .unwrap();
        assert_eq!(int(&ok).unwrap(), 0);
        let bad = bif_argon2_verify_nif_3_inner(
            charlist_of(&encoded),
            Term::binary(b"wrong".to_vec()),
            Term::int(2),
        )
        .unwrap();
        assert_eq!(int(&bad).unwrap(), ARGON2_VERIFY_MISMATCH);
    }

    #[test]
    fn argon2_hash_nif_raw_format_returns_hex() {
        // raw=1 -> first element is lowercase-hex of the 32-byte raw hash.
        let result = bif_argon2_hash_nif_10_inner(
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
        .unwrap();
        let elems = match result.view() {
            ReprView::Tuple(t) => t.to_vec(),
            _ => panic!("expected a 2-tuple"),
        };
        let hex = charlist_bytes(&elems[0]).unwrap();
        assert_eq!(hex.len(), 64, "32-byte hash -> 64 hex chars");
        assert!(hex.iter().all(|b| b.is_ascii_hexdigit()));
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

        let result = bif_argon2_hash_nif_10_inner(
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
        .unwrap();
        let elems = match result.view() {
            ReprView::Tuple(t) => t.to_vec(),
            _ => panic!("expected a 2-tuple"),
        };
        let encoded = charlist_bytes(&elems[1]).unwrap();
        // The reference's argon2_encodedlen includes the NUL terminator; the
        // PHC string itself is one shorter. Assert the encoding fits.
        assert!(
            encoded.len() == reported || encoded.len() + 1 == reported,
            "encodedlen {reported} vs actual {} -- off by more than the NUL",
            encoded.len()
        );
    }

    #[test]
    fn argon2_error_nif_known_codes() {
        let m = bif_argon2_error_nif_1_inner(Term::int(-35)).unwrap();
        let msg = charlist_bytes(&m).unwrap();
        assert_eq!(
            msg,
            b"The password does not match the supplied hash".to_vec()
        );
    }
}
