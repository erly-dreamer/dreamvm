//! `RustProcess` trait -- the interface a Rust struct must implement to act
//! as a BEAM process.

use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// RustProcess
// ---------------------------------------------------------------------------

/// A Rust struct that participates in the BEAM actor model as a process.
///
/// Implementors receive messages from their mailbox via `handle_message` and
/// return zero or more reply terms. The host (`RustProcessHost`) drives the
/// trait and integrates with the process table.
///
/// ## BEAM analogy
///
/// The closest OTP equivalent is a scheduled NIF (`enif_schedule_nif`) or a
/// port driver's `output` callback: a Rust function called by the VM when a
/// message arrives, with access to a term heap for producing results.
/// OTP source: `erts/emulator/beam/erl_nif.c` -- `enif_schedule_nif`
/// (lines around 3720 in OTP 26). DREAM's `RustProcess` is simpler: it is
/// not a NIF (no C ABI) and it does not need to schedule sub-tasks; it just
/// consumes messages.
///
/// ## Bounds
///
/// - `Send + Sync`: the host may be moved to a scheduler thread, and the
///   `Resource<T>` wrapper requires `Sync` so that `ResourceRef` clones
///   held by multiple processes can coexist safely.
/// - `'static`: no borrows from the call stack.
///
/// ## v0.4 scope
///
/// The trait surface is intentionally minimal. Process linking, monitoring,
/// and message sending from within the trait body are deferred to the
/// milestone that requires them (G1). At v0.4 the impl receives a message,
/// may mutate its state, and returns terms that become reply messages.
pub trait RustProcess: Send + Sync + 'static {
    /// Called once per message delivered to this process's mailbox.
    ///
    /// `msg` is the arriving term. The return value is a (possibly empty)
    /// list of reply terms; the host enqueues each reply into the indicated
    /// target mailbox (see `RustProcessHost::drive`).
    ///
    /// ## Contract
    ///
    /// - Must not panic; panics propagate to the scheduler and terminate the
    ///   process abnormally (same as an un-trapped exit in BEAM).
    /// - Must not perform blocking I/O on the caller thread unless the caller
    ///   is known to be async-aware (e.g. a `tokio::spawn` context).
    fn handle_message(&mut self, msg: Term) -> Vec<Term>;
}
