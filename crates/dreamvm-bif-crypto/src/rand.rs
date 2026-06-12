//! `crypto:strong_rand_bytes/1` -- cryptographically secure random bytes.
//!
//! ## OTP semantics
//!
//! ```erlang
//! crypto:strong_rand_bytes(N) -> <<...N bytes...>>
//! ```
//!
//! Returns a binary of exactly N random bytes sourced from the OS CSPRNG.
//! Raises `error:badarg` if N is not a non-negative integer.
//! Raises `error:low_entropy` if the OS entropy source fails (OTP semantics;
//! `lib/crypto/src/crypto.erl:2031-2032`).
//!
//! OTP source: `lib/crypto/src/crypto.erl:strong_rand_bytes/1`
//! C NIF:      `lib/crypto/c_src/rand.c:strong_rand_bytes_nif`
//!             wraps `RAND_priv_bytes` / `RAND_bytes` from OpenSSL.
//!
//! DREAM uses `ring::rand::SystemRandom`, which delegates to the OS
//! entropy source (`/dev/urandom` on Linux, `BCryptGenRandom` on Windows).
//! This is behaviourally equivalent to OTP's `RAND_bytes` for
//! byte-level unpredictability.

use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
use erly_symbols::Atom;
use ring::rand::{SecureRandom, SystemRandom};

// ---------------------------------------------------------------------------
// Cached atoms
// ---------------------------------------------------------------------------

fn atom_badarg() -> &'static Atom {
    static ATOM: OnceLock<Atom> = OnceLock::new();
    ATOM.get_or_init(|| Atom::from_utf8(b"badarg").expect("badarg is valid ASCII"))
}

/// `low_entropy` -- raised when the OS CSPRNG fails to produce bytes.
///
/// OTP: `crypto:strong_rand_bytes/1` converts the NIF's `false` return into
/// `erlang:error(low_entropy)` (`lib/crypto/src/crypto.erl:2031-2032`). The
/// NIF itself only raises `badarg` for invalid arguments (non-uint, >INT_MAX),
/// never for entropy failure (`lib/crypto/c_src/rand.c`).
fn atom_low_entropy() -> &'static Atom {
    static ATOM: OnceLock<Atom> = OnceLock::new();
    ATOM.get_or_init(|| Atom::from_utf8(b"low_entropy").expect("low_entropy is valid ASCII"))
}

// ---------------------------------------------------------------------------
// Shared SystemRandom instance
// ---------------------------------------------------------------------------

fn system_random() -> &'static SystemRandom {
    static RNG: OnceLock<SystemRandom> = OnceLock::new();
    RNG.get_or_init(SystemRandom::new)
}

// ---------------------------------------------------------------------------
// Public BIF body
// ---------------------------------------------------------------------------

/// `crypto:strong_rand_bytes(N) -> binary()`
///
/// Returns a binary of N random bytes sourced from the OS CSPRNG.
///
/// OTP source: `lib/crypto/src/crypto.erl:strong_rand_bytes/1`
/// C NIF:      `lib/crypto/c_src/rand.c:strong_rand_bytes_nif`
///
/// Raises `error:badarg` if N is not a non-negative integer or is negative.
#[dreamvm_bif_macro::bif(module = "crypto", name = "strong_rand_bytes", arity = 1, cost = 10)]
pub fn bif_strong_rand_bytes_1(n: Term) -> Result<Term, Exception> {
    let len = match n.0 {
        Repr::Int(i) if i >= 0 => i as usize,
        _ => {
            let atom = atom_badarg().clone();
            return Err(Exception::error(Term::atom(atom)));
        }
    };

    let rng = system_random();
    let mut buf = vec![0u8; len];
    rng.fill(&mut buf).map_err(|_| {
        // ring::error::Unspecified -- OS entropy source failed. OTP raises
        // error:low_entropy (not badarg) for this path.
        // OTP source: lib/crypto/src/crypto.erl:2031-2032.
        let atom = atom_low_entropy().clone();
        Exception::error(Term::atom(atom))
    })?;

    Ok(Term(Repr::Binary(Box::new(buf))))
}
