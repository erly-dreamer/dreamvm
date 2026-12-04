//! A VM's process-debugger support (`erl_debugger`, enabled by `+D`).
//!
//! OTP keeps the support flags and the one registered debugger in
//! `erl_debugger.c`: `erts_debugger_flags` holds `ENABLED` (set by `+D` or
//! `erts_debug:set_internal_state(debugger_support, true)`) and the
//! `LINE_BREAKPOINTS` instrumentation (`+Dibpl`, on by default), and
//! `debugger_pid` / `debugger_ref` the registered process and its session.

use core::sync::atomic::{AtomicU8, Ordering};
use std::sync::Mutex;

use dreamvm_core_word::RawWord;

const ENABLED: u8 = 1 << 0;
const LINE_BREAKPOINTS: u8 = 1 << 1;

/// Why [`DebuggerSupport::register`] refused a debugger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AlreadyRegistered;

/// Why [`DebuggerSupport::unregister`] refused: the pid is the registered
/// debugger but the session is not its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WrongSession;

/// The registered debugger, if any, and the flags of `erts_debugger_flags`.
pub struct DebuggerSupport {
    flags: AtomicU8,
    /// The registered pid and its session, kept after the pid exits as OTP
    /// keeps `debugger_pid`; liveness is checked where OTP checks it.
    registered: Mutex<Option<(RawWord, u32)>>,
}

impl Default for DebuggerSupport {
    fn default() -> Self {
        Self {
            flags: AtomicU8::new(LINE_BREAKPOINTS),
            registered: Mutex::new(None),
        }
    }
}

impl DebuggerSupport {
    /// Whether debugger support is on (`erl_debugger:supported/0`).
    pub fn enabled(&self) -> bool {
        self.flags.load(Ordering::Acquire) & ENABLED != 0
    }

    /// Turns debugger support on (`+D`); it is never turned off again.
    pub fn enable(&self) {
        self.flags.fetch_or(ENABLED, Ordering::AcqRel);
    }

    /// Whether modules loaded from now on are instrumented for line breakpoints.
    pub fn line_breakpoints(&self) -> bool {
        self.flags.load(Ordering::Acquire) & LINE_BREAKPOINTS != 0
    }

    /// Sets the line-breakpoint instrumentation (`+Dibpl`,
    /// `erl_debugger:toggle_instrumentations/1`).
    pub fn set_line_breakpoints(&self, on: bool) {
        if on {
            self.flags.fetch_or(LINE_BREAKPOINTS, Ordering::AcqRel);
        } else {
            self.flags.fetch_and(!LINE_BREAKPOINTS, Ordering::AcqRel);
        }
    }

    /// Registers `pid` with `session` unless a live debugger holds the
    /// registration (`erl_debugger_register_1`). `is_alive` answers for the
    /// current holder.
    ///
    /// The caller owns the inputs' provenance: `pid` is an untyped
    /// local-process word and `session` a plain caller-chosen number, so the
    /// Erlang wrapper checks the PID shape and supplies a fresh session token
    /// per registration. `is_alive` runs without this type's registration
    /// lock held, so it may take caller locks freely; the sampled
    /// holder/session pair is rechecked under the lock, an emptied slot
    /// installs the new registration, and a different pair is resampled.
    pub fn register(
        &self,
        pid: RawWord,
        session: u32,
        is_alive: impl Fn(RawWord) -> bool,
    ) -> Result<u32, AlreadyRegistered> {
        loop {
            let sampled = *self.lock();
            let Some((holder, holder_session)) = sampled else {
                let mut registered = self.lock();
                if registered.is_some() {
                    // A pair appeared while the lock was released: resample.
                    continue;
                }
                *registered = Some((pid, session));
                return Ok(session);
            };
            // Liveness runs without the registration lock held, so it may
            // take caller locks freely.
            let holder_live = is_alive(holder);
            let mut registered = self.lock();
            match *registered {
                // The callback emptied the slot: install under the lock.
                None => {
                    *registered = Some((pid, session));
                    return Ok(session);
                }
                Some((current, current_session))
                    if current == holder && current_session == holder_session =>
                {
                    if holder_live {
                        return Err(AlreadyRegistered);
                    }
                    // Replace the exact dead pair that was sampled.
                    *registered = Some((pid, session));
                    return Ok(session);
                }
                // A different pair occupies the slot: resample it.
                Some(_) => continue,
            }
        }
    }

    /// Unregisters `pid` if it is the registered debugger and `session` is its
    /// own; another pid leaves the registration alone (`erl_debugger_unregister_2`).
    pub fn unregister(&self, pid: RawWord, session: i64) -> Result<(), WrongSession> {
        let mut registered = self.lock();
        if let Some((holder, own)) = *registered
            && holder == pid
        {
            if i64::from(own) != session {
                return Err(WrongSession);
            }
            *registered = None;
        }
        Ok(())
    }

    /// The registered debugger and its session, whether or not it is alive.
    pub fn registered(&self) -> Option<(RawWord, u32)> {
        *self.lock()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<(RawWord, u32)>> {
        self.registered.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn a_dead_holder_is_replaced_and_a_live_holder_refuses() {
        let support = DebuggerSupport::default();
        let dead = RawWord::small(41);
        let live = RawWord::small(42);

        // No registration yet: the pid takes it.
        assert_eq!(support.register(dead, 7, |_| false), Ok(7));
        assert_eq!(support.registered(), Some((dead, 7)));

        // A live holder refuses, and the registration is untouched.
        assert_eq!(
            support.register(live, 8, |holder| holder == dead),
            Err(AlreadyRegistered)
        );
        assert_eq!(support.registered(), Some((dead, 7)));

        // A dead holder's exact sampled pair is replaced.
        assert_eq!(support.register(live, 9, |_| false), Ok(9));
        assert_eq!(support.registered(), Some((live, 9)));
    }

    #[test]
    fn liveness_sampling_runs_without_the_registration_lock() {
        let support = DebuggerSupport::default();
        let holder = RawWord::small(41);
        support
            .register(holder, 7, |_| false)
            .expect("first registration");
        let lock_free = AtomicBool::new(false);
        let observed = &lock_free;
        assert_eq!(
            support.register(RawWord::small(42), 8, |sampled| {
                observed.store(
                    sampled == holder && support.registered.try_lock().is_ok(),
                    Ordering::SeqCst,
                );
                false
            }),
            Ok(8)
        );
        assert!(
            lock_free.load(Ordering::SeqCst),
            "is_alive must sample the holder while the registration lock is free"
        );
        assert_eq!(support.registered(), Some((RawWord::small(42), 8)));
    }

    #[test]
    fn a_callback_that_unregisters_the_dead_holder_still_installs() {
        let support = DebuggerSupport::default();
        let holder = RawWord::small(41);
        support
            .register(holder, 7, |_| false)
            .expect("first registration");

        // The liveness callback unregisters the sampled pair itself and
        // answers false: the rechecked slot is empty, so the registration
        // installs instead of refusing with the slot still empty.
        assert_eq!(
            support.register(RawWord::small(42), 8, |sampled| {
                let _ = support.unregister(sampled, 7);
                false
            }),
            Ok(8)
        );
        assert_eq!(support.registered(), Some((RawWord::small(42), 8)));
    }
}
