//! The one-shot pending-fiber registry and the capture-free bootstrap BIF.
//!
//! A fiber process is an ordinary BEAM process whose SYNTHETIC entry
//! (`dreamvm_fiber:boot/1`) calls this bootstrap BIF, which pops the built
//! [`FiberFuture`] and returns it as the trap future -- so the process parks
//! `TrapWaiting` on its own body and its exit rides bytecode (the trap
//! resolves, `X[0]` holds the result, `Return` runs, the process exits through
//! the SHIPPED normal/abnormal paths). No new resolution seam (ADR 0032; the
//! composition the fiber-integration spike proved).
//!
//! # Why a token, not a pid
//!
//! A `BifFn` is a bare `fn(&[Term]) -> NativeOutcome`: it receives ONLY its
//! arguments, never the caller pid (`current_pid()` is not installed at
//! dispatch -- the async I/O BIFs identify their target through the socket
//! resource, not an ambient pid). So the spawn factory mints a one-shot
//! `token`, deposits the built fiber under it, and the synthetic entry passes
//! the token AS ITS ARGUMENT. The bootstrap BIF reads `args[0]` and pops the
//! matching fiber. The token travels as data; no ambient-pid magic.
//!
//! # Thread confinement
//!
//! The registry is a `thread_local`: a [`FiberFuture`] is thread-affine (its
//! `Send` is the pinning-justified `unsafe impl` of ADR 0032, sound only while
//! it never changes threads). Deposit and take BOTH run on the owning
//! scheduler thread -- the spawn factory runs on the scheduler that will host
//! the fiber (R5-pinned), and the bootstrap BIF runs in that scheduler's slot.
//! Keeping the map thread-local makes that confinement structural rather than
//! a convention over a shared `Mutex`.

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
/// Call on the owning scheduler thread, BEFORE the fiber process runs its
/// first slot (the body first runs inside the first trap poll, one+ slots
/// after spawn -- so the deposit always precedes the bootstrap).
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
/// state travels through the token argument + the thread-local registry, so it
/// registers as a plain `BifFn` pointer.
///
/// A missing token or a non-integer argument is a spawn-factory wiring bug; it
/// surfaces as a loud `{dreamvm_fiber_bootstrap, _}` error (a typed exception,
/// not a VM crash -- resilience: a bad bootstrap kills the one process).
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
