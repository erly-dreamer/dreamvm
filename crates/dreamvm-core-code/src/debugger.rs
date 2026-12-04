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
    /// per registration. `is_alive` runs while the registration lock is held
    /// and must not re-enter this type.
    pub fn register(
        &self,
        pid: RawWord,
        session: u32,
        is_alive: impl Fn(RawWord) -> bool,
    ) -> Result<u32, AlreadyRegistered> {
        let mut registered = self.lock();
        if registered.is_some_and(|(holder, _)| is_alive(holder)) {
            return Err(AlreadyRegistered);
        }
        *registered = Some((pid, session));
        Ok(session)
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
