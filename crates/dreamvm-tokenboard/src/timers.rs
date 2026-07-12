//! `timers` -- the RUST half of acceptance element 5, "timers both ways"
//! (`docs/rust-interop/09-acceptance.md`).
//!
//! ## The two directions, and why they are one wheel
//!
//! Element 5 asks for a timer armed from each side of the boundary, both landing
//! on the SAME timer wheel:
//!
//! 1. **`Env`-armed `send_after` on the Rust side** -- this module. A
//!    `#[bif(wants_env = true)]` body calls [`EnvOps::send_after`], which is
//!    `Env::send_after`, which is `erlang:send_after/3`'s own verb: the message
//!    is queued on `dreamvm-timer`'s wheel and delivered to the target's mailbox
//!    when it fires. No Rust-side timer thread, no `tokio::time` -- the native
//!    arms a BEAM timer.
//!
//! 2. **`{noreply, State, Timeout}` sugar on the erly-core side** -- the pool
//!    manager ([`crate::pool_manager`]). Its `handle_info` returns
//!    `InfoReply::ContinueTimeout`, OTP's receive-timeout: if no other message
//!    arrives within `after_ms`, the gen_server home synthesises the atom
//!    `timeout` into `handle_info`. That timeout is armed through the same
//!    substrate op onto the same wheel.
//!
//! The demo shape ties them together: the LiveView arms a REAP timer from Rust
//! against the Rust pool manager (direction 1); the reap message makes the pool
//! manager reclaim the leaked admission slot and arm its IDLE timeout (direction
//! 2); the idle timeout fires and the manager counts it. Both counters are
//! readable with a plain `GenServer.call(:pool_manager, :timers)`, so the
//! acceptance test proves each timer FIRED rather than merely being armed.
//!
//! ## Why a reap timer is load-bearing rather than decorative
//!
//! The pool manager is an admission gate ([`crate::pool_manager`]): a slot
//! reserved and never released is a slot leaked, and after `capacity` leaks the
//! dashboard can never start another job. A reap timer is the standard OTP
//! answer -- arm it when the slot is handed out, and if nobody released the slot
//! by the time it fires, take it back. Delete the timer and the demo wedges.

use dreamvm_bif_macro::bif;
use dreamvm_bif_traits::EnvOps;
use dreamvm_error::Exception;
use dreamvm_term::{Ref as TermRef, ReprView, Term};

/// The message an armed reap timer delivers: the bare atom `reap`, decoded by
/// the pool manager as [`crate::pool_manager::PoolInfo::Reap`].
fn reap_message() -> Term {
    Term::atom(erly_symbols::Atom::known("reap"))
}

/// `ExTokenize.arm_reap/2` -- arm a reap timer against `dest`, from Rust.
///
/// `dest` is any `erlang:send/2` target (the demo passes the registered atom
/// `:pool_manager`); `delay_ms` is a non-negative millisecond delay. Returns the
/// timer reference, exactly as `erlang:send_after/3` does, so the caller can
/// `erlang:cancel_timer/1` it -- the reference is a real wheel entry, not a
/// token this module minted.
///
/// The `wants_env` pole is what makes this possible: a plain `#[bif]` body has
/// no `Env`, and therefore no way to reach the VM's timer wheel. It is also the
/// pole's limit -- a BIF may not suspend, and arming a timer does not: it
/// returns immediately with the reference and the message arrives later, in the
/// target's mailbox, like every other BEAM timer.
///
/// stability: experimental (demo surface, not a `dreamvm:*` API)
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
