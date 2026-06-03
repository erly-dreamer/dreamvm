//! The blocking-I/O BIF trapping helper (K1).
//!
//! A blocking socket BIF (`gen_tcp:accept/recv/send`, `ssl:*`) must not
//! `block_on` the single scheduler thread -- doing so wedges the entire VM (the
//! first scheduled Thousand-Island acceptor looping `gen_tcp:accept` at
//! `infinity` would freeze every other process forever). Instead it *traps*:
//! [`trap_io`] spawns a tokio task to drive the operation's future, registers
//! the result channel in `dreamvm_resources::async_bif`, flags the trap, and
//! returns a placeholder. The scheduler parks the caller and resumes it with the
//! real result when the task completes.
//!
//! This is shared by both socket BIF crates: `dreamvm-bif-inet` (this crate) and
//! `dreamvm-bif-ssl` (which re-uses it through the `dreamvm_bif_inet::trap_io`
//! re-export), so the trapping convention is implemented once.

use std::future::Future;

use dreamvm_error::Exception;
use dreamvm_resources::async_bif;
use dreamvm_term::Term;

/// Drive a blocking-I/O future as an async-BIF trap.
///
/// `fut` resolves to the term the BIF would have returned (`{ok, _}` /
/// `{error, _}` per OTP convention). On the normal in-scheduler path this:
///
/// 1. recovers the calling process pid from `async_bif::current_pid` (set by the
///    scheduler around the slot);
/// 2. spawns a tokio task that awaits `fut` and pushes the result onto a
///    one-shot-style channel;
/// 3. arms the trap (`async_bif::arm`) under the caller pid;
/// 4. raises the trap-intent flag (`async_bif::set_pending_trap`) so the
///    interpreter parks the caller;
/// 5. returns a placeholder `Ok` term that the scheduler discards on resume.
///
/// When no current pid is published (a pure-BIF unit test, or a BIF invoked
/// outside a scheduler slot) there is nothing to park, so the future is driven
/// synchronously via `block_on` -- the v0.4 stance, retained only for these
/// off-slot call sites. Production execution always runs under a scheduler slot
/// and takes the trap path.
///
/// Requires a tokio runtime; without one (no async context at all) it returns
/// `Err(badarg)` -- the same `no_runtime` failure the v0.4 BIFs surfaced.
pub fn trap_io<F>(fut: F) -> Result<Term, Exception>
where
    F: Future<Output = Term> + Send + 'static,
{
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(h) => h,
        Err(_) => {
            // No tokio runtime active. Cannot trap (nothing to drive the
            // future) and cannot block. Surface badarg, matching the v0.4
            // `no_runtime` stance.
            return Err(Exception::badarg_no_interner());
        }
    };

    match async_bif::current_pid() {
        Some(owner) => {
            // In a scheduler slot: trap. Spawn the driver task, arm the channel,
            // flag the park.
            let (tx, rx) = std::sync::mpsc::channel();
            let owner_for_trace = owner.clone();
            handle.spawn(async move {
                let result = fut.await;
                let send_result = tx.send(result);
                if async_bif::trap_trace_enabled() {
                    eprintln!(
                        "dreamvm-trap-future owner={owner_for_trace:?} send_ok={}",
                        send_result.is_ok()
                    );
                }
            });
            async_bif::arm(owner, rx);
            async_bif::set_pending_trap();
            // Placeholder: the scheduler overwrites X[0] with the real result on
            // resume, so this value is never observed by BEAM code.
            Ok(Term::atom(
                erly_symbols::Atom::from_utf8(b"trap").expect("static atom"),
            ))
        }
        None => {
            // Off-slot (unit test / HO-BIF re-entry): no process to park. Drive
            // synchronously. This path never runs in production execution.
            Ok(handle.block_on(fut))
        }
    }
}
