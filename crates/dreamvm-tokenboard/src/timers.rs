//! A Rust API for arming timers on DREAM's BEAM timer wheel.
//!
//! ## The two directions, and why they are one wheel
//!
//! Tokenboard uses timers from both sides of the Rust/BEAM boundary. Both use
//! the same VM-owned timer wheel:
//!
//! 1. **Rust calls `send_after`.** A
//!    `#[bif(wants_env = true)]` body calls [`EnvOps::send_after`], which is
//!    `Env::send_after`, which is `erlang:send_after/3`'s own verb: the message
//!    is queued on the VM's wheel and delivered to the target's mailbox when it
//!    fires. There is no separate Rust timer thread.
//!
//! 2. **The pool manager returns a receive timeout.** Its `handle_info` returns
//!    `TypedAction::ContinueTimeout`, OTP's receive-timeout: if no other message
//!    arrives before the returned `Duration`, the gen_server home synthesises
//!    the atom
//!    `timeout` into `handle_info`. That timeout is armed through the same
//!    substrate op onto the same wheel.
//!
//! The LiveView arms a reap timer against the Rust pool manager. When that
//! message arrives, the manager reclaims an abandoned admission slot and arms
//! its receive timeout. `GenServer.call(:pool_manager, :timers)` reports how
//! many of each timer have fired.

use dreamvm_bif_macro::bif;
use dreamvm_bif_traits::EnvOps;
use dreamvm_error::Exception;
use dreamvm_term::{Ref as TermRef, ReprView, Term};

/// The message an armed reap timer delivers: the bare atom `reap`, decoded by
/// the pool manager as [`crate::pool_manager::PoolInfo::Reap`].
fn reap_message() -> Term {
    Term::atom(erly_symbols::Atom::known("reap"))
}

/// `ExTokenize.arm_reap/2`: arm a reap timer against `dest`, from Rust.
///
/// `dest` is any `erlang:send/2` target (the demo passes the registered atom
/// `:pool_manager`); `delay_ms` is a non-negative millisecond delay. Returns the
/// timer reference, exactly as `erlang:send_after/3` does, so the caller can
/// `erlang:cancel_timer/1` it: the reference is a real wheel entry, not a token
/// this module minted.
///
/// The `wants_env` option makes this possible: a plain `#[bif]` body has no
/// `Env`, and therefore no way to reach the VM's timer wheel. It is also the
/// option's limit: a BIF may not suspend, and arming a timer does not. It
/// returns immediately with the reference and the message arrives later, in the
/// target's mailbox, like every other BEAM timer.
///
/// stability: experimental (demo surface, not a `dreamvm:*` API)
///
/// # Errors
///
/// Returns `badarg` if `delay_ms` is not a non-negative integer.
#[bif(
    module = "Elixir.ExTokenize",
    name = "arm_reap",
    arity = 2,
    cost = 10,
    wants_env = true
)]
fn arm_reap(env: &mut dyn EnvOps, dest: Term, delay_ms: Term) -> Result<Term, Exception> {
    let ms = match delay_ms.view() {
        ReprView::Int(n) if n >= 0 => n as u64,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let timer_ref = env.send_after(&dest, ms, reap_message())?;
    Ok(Term::reference(TermRef::new(timer_ref)))
}
