//! One-shot handoff from fiber construction to the bootstrap BIF.
//!
//! A fiber is an ordinary BEAM process whose synthetic
//! `dreamvm_fiber:boot/1` entry calls [`fiber_bootstrap`]. The bootstrap removes
//! its prepared [`FiberFuture`] from this registry and returns it as a trap
//! future. Normal process return and exit handling then applies when the body
//! completes.
//!
//! # Why a token, not a pid
//!
//! A BIF function receives its arguments but not an ambient caller pid. The
//! spawn factory therefore deposits the prepared future under a one-shot token,
//! and the synthetic entry passes that token to the bootstrap BIF.
//!
//! # Thread confinement
//!
//! The registry is thread-local because a started [`FiberFuture`] is
//! thread-affine. Construction and bootstrap run on the owning scheduler
//! thread, making the handoff local without a shared mutex.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};

use crate::future::FiberFuture;

thread_local! {
    /// Built-but-not-yet-installed fibers, keyed by their one-shot deposit
    /// token. Populated by [`deposit_pending_fiber`], drained by
    /// [`fiber_bootstrap`] on the same scheduler thread.
    static PENDING_FIBERS: RefCell<HashMap<u64, FiberFuture>> =
        RefCell::new(HashMap::new());

    /// Per-thread monotonic token source. A fiber's deposit token only needs
    /// to be unique among the fibers pending on THIS thread (the map is
    /// thread-local), so a plain per-thread counter suffices.
    static NEXT_TOKEN: Cell<u64> = const { Cell::new(1) };
}

/// Deposit a built [`FiberFuture`] for the fiber process about to be spawned,
/// returning the one-shot `token` the synthetic entry (`dreamvm_fiber:boot/1`)
/// must pass as its argument so [`fiber_bootstrap`] can pop it.
///
/// Call on the owning scheduler thread before the fiber process runs its first
/// slot.
pub fn deposit_pending_fiber(fiber: FiberFuture) -> u64 {
    let token = NEXT_TOKEN.with(|c| {
        let t = c.get();
        c.set(t.wrapping_add(1));
        t
    });
    PENDING_FIBERS.with(|m| {
        m.borrow_mut().insert(token, fiber);
    });
    token
}

/// Take (removing) the pending fiber deposited under `token`, or `None` if no
/// fiber is registered for it (a bootstrap-vs-spawn wiring bug).
pub fn take_pending_fiber(token: u64) -> Option<FiberFuture> {
    PENDING_FIBERS.with(|m| m.borrow_mut().remove(&token))
}

fn bootstrap_error(what: &[u8]) -> NativeOutcome {
    let atom = |s: &[u8]| Term::atom(erly_symbols::Atom::from_utf8(s).expect("static ascii atom"));
    NativeOutcome::Except(Exception::error(Term::tuple(vec![
        atom(b"dreamvm_fiber_bootstrap"),
        atom(what),
    ])))
}

/// The synthetic fiber-bootstrap BIF (`dreamvm_fiber:boot_trap/1`).
///
/// Its single argument is the deposit token (a small integer). It pops the
/// [`FiberFuture`] deposited under that token and returns it as the trap
/// future, so the calling process parks on its own body. Capture-free: all
/// state travels through the token argument and thread-local registry, so it
/// registers as a plain `BifFn` pointer.
///
/// A missing token or a non-integer argument is a spawn-factory wiring bug; it
/// becomes a `{dreamvm_fiber_bootstrap, _}` process exception rather than a VM
/// crash.
pub fn fiber_bootstrap(args: &[Term]) -> NativeOutcome {
    let token = match args.first().map(Term::view) {
        Some(ReprView::Int(n)) if n >= 0 => n as u64,
        _ => return bootstrap_error(b"bad_token"),
    };
    match take_pending_fiber(token) {
        Some(fiber) => NativeOutcome::Trap(Box::pin(fiber)),
        None => bootstrap_error(b"no_pending_fiber"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel;

    fn trivial_fiber() -> FiberFuture {
        // A body that completes immediately with `ok` on its first poll.
        let coroutine = corosensei::Coroutine::new(|_yielder, ()| {
            let _ = channel::take_resume();
            Ok(Term::atom(
                erly_symbols::Atom::from_utf8(b"ok").expect("ascii atom"),
            ))
        });
        FiberFuture::new(coroutine, "trivial".into())
    }

    #[test]
    fn deposit_then_bootstrap_traps_and_pops() {
        let token = deposit_pending_fiber(trivial_fiber());
        // The bootstrap pops the deposited fiber and hands back a trap future.
        let outcome = fiber_bootstrap(&[Term::int(token as i64)]);
        assert!(
            matches!(outcome, NativeOutcome::Trap(_)),
            "bootstrap must return the fiber as a trap future"
        );
        // The registry is one-shot: a second bootstrap for the same token fails
        // loud rather than re-trapping a spent fiber.
        let again = fiber_bootstrap(&[Term::int(token as i64)]);
        assert!(matches!(again, NativeOutcome::Except(_)));
    }

    #[test]
    fn bad_token_is_a_loud_except() {
        // No fiber was ever deposited under this token.
        let outcome = fiber_bootstrap(&[Term::int(999_999)]);
        assert!(matches!(outcome, NativeOutcome::Except(_)));
        // A non-integer argument is equally a wiring bug.
        let bad_shape = fiber_bootstrap(&[Term::atom(
            erly_symbols::Atom::from_utf8(b"not_a_token").expect("ascii atom"),
        )]);
        assert!(matches!(bad_shape, NativeOutcome::Except(_)));
    }
}
