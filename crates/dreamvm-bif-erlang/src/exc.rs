//! Exception-raising BIFs: `error/1`, `throw/1`, `exit/1`.
//!
//! All three take a single argument (the exception value or reason) and
//! always return `Err(Exception)`. The interpreter's dispatch loop receives
//! the `Exception` and initiates stack unwinding.
//!
//! ## OTP sources
//!
//! - `erts/emulator/beam/bif.c` lines 1426-1529.
//! - `error_1` (line 1426):
//!   ```c
//!   BIF_P->fvalue = BIF_ARG_1;
//!   BIF_ERROR(BIF_P, EXC_ERROR);
//!   ```
//!   Sets `fvalue` to the reason term and raises `EXC_ERROR` (class Error).
//!
//! - `exit_1` (line 1526):
//!   ```c
//!   BIF_P->fvalue = BIF_ARG_1;
//!   BIF_ERROR(BIF_P, EXC_EXIT);
//!   ```
//!   Sets `fvalue` and raises `EXC_EXIT` (class Exit).
//!
//! - `throw_1` (line 4122, `bif.c`):
//!   ```c
//!   BIF_P->fvalue = BIF_ARG_1;
//!   BIF_ERROR(BIF_P, EXC_THROWN);
//!   ```
//!   Sets `fvalue` and raises `EXC_THROWN` (class Throw).

use dreamvm_error::{AtomInterner, Exception};
use dreamvm_term::Term;

/// Reduction cost for exception-raising BIFs.
///
/// Matches the v0.1 hard-coded value in `docs/crates/dreamvm-bif-erlang.md`.
/// At v0.2 this becomes `#[bif(cost = 1)]`.
pub const EXC_COST: u32 = 1;

// ---------------------------------------------------------------------------
// erlang:error/1
// ---------------------------------------------------------------------------

/// `erlang:error/1` -- raises `error:Reason`.
///
/// Always returns `Err`. The caller is the interpreter dispatch loop; it
/// receives the `Exception` and initiates unwinding.
///
/// OTP source: `bif.c` line 1426 (`error_1`). Sets `fvalue = BIF_ARG_1`
/// and raises `EXC_ERROR` (class Error, flags `EXF_SAVETRACE | EXF_LOG`).
pub fn bif_error(args: &[Term], _interner: &dyn AtomInterner) -> Result<Term, Exception> {
    Err(Exception::error(args[0].clone()))
}

// ---------------------------------------------------------------------------
// erlang:throw/1
// ---------------------------------------------------------------------------

/// `erlang:throw/1` -- raises `throw:Value`.
///
/// Always returns `Err`. If the throw escapes all catch frames, the
/// interpreter promotes it to `error:{nocatch, Value}` per
/// `beam_common.c:512-515`.
///
/// OTP source: `bif.c` line 4122 (`throw_1`). Sets `fvalue = BIF_ARG_1`
/// and raises `EXC_THROWN` (class Throw, flags `EXF_SAVETRACE | EXF_THROWN`).
pub fn bif_throw(args: &[Term], _interner: &dyn AtomInterner) -> Result<Term, Exception> {
    Err(Exception::throw(args[0].clone()))
}

// ---------------------------------------------------------------------------
// erlang:exit/1
// ---------------------------------------------------------------------------

/// `erlang:exit/1` -- raises `exit:Reason`.
///
/// Always returns `Err`. This is the in-process exit; it does not send exit
/// signals to linked processes (that is the scheduler's concern at v0.2+).
///
/// OTP source: `bif.c` line 1526 (`exit_1`). Sets `fvalue = BIF_ARG_1`
/// and raises `EXC_EXIT` (class Exit, flags `EXF_SAVETRACE`; no `EXF_LOG`).
pub fn bif_exit(args: &[Term], _interner: &dyn AtomInterner) -> Result<Term, Exception> {
    Err(Exception::exit(args[0].clone()))
}
