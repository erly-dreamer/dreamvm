//! Small numeric helpers shared by `arith` and `bitwise`.
//!
//! Kept crate-local so it cannot accidentally become public API: the
//! integer/bignum split is a `Term` internal, and BIF callers should use
//! `Term::is_integer` / `Term::int` / `Term::bigint` at the public surface.

/// OTP's maximum representable bignum magnitude, measured as the bit length
/// of `erlang:system_info(max_integer)`. On 64-bit BEAM (every OTP the
/// `mise.toml` pin covers) `max_integer` is `2^4_194_240 - 1`, i.e.
/// 65,535 64-bit digits. Any integer-result BIF whose result magnitude
/// exceeds this raises `error:system_limit` instead of producing an
/// unrepresentable value.
///
/// OTP source: `erts/emulator/beam/erl_term.h` (`BIG_ARITY_MAX`) and
/// `erts/emulator/beam/big.h` (`ErtsDigit`, `D_EXP`),
/// `erts/emulator/beam/erl_arith.c` (`erts_bxor`/`erts_bnot` set
/// `freason = SYSTEM_LIMIT` when the result overflows the bignum capacity).
/// The `bxor` path was fixed in OTP 29.0.5 (`6f14f3bc50`): it previously
/// returned the internal `[]` sentinel instead of raising.
pub(crate) const MAX_BIGNUM_BITS: u64 = 65_535 * 64;

/// Limb count of `erlang:system_info(max_integer)`: `BIG_ARITY_MAX = (1 << 16) - 1`.
pub(crate) const MAX_INTEGER_LIMBS_COUNT: usize = 65_535;

/// Pre-allocated magnitude limbs for `erlang:system_info(max_integer)`.
/// Avoids 524 KB heap allocation on every `system_info(max_integer)` call.
pub(crate) static MAX_INTEGER_LIMBS: [u64; MAX_INTEGER_LIMBS_COUNT] =
    [u64::MAX; MAX_INTEGER_LIMBS_COUNT];
