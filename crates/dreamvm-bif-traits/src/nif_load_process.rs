//! Source-free operations available to a Rustler module-load callback.

use std::sync::Arc;

use dreamvm_term::{Pid, Ref};
use erly_symbols::Atom;

use crate::{LocalPidDomain, NifCallTermDocument, NifResourceAtomAdmissionFailure};

/// Process-bound operations available while `load_nif/2` runs.
///
/// The callback retains no resident word or process table. Sends are staged
/// as immutable documents for the scheduler to settle after the callback.
#[doc(hidden)]
pub trait NifLoadProcessEnv {
    /// Mint one VM-local reference.
    fn make_ref(&mut self) -> Ref;
    /// Decode one external term into an immutable source document.
    fn decode_nif_external_term_selected(
        &mut self,
        data: &[u8],
        safe: bool,
    ) -> Option<(Arc<NifCallTermDocument>, usize)>;
    /// Return the process that called `load_nif/2`.
    fn self_pid(&self) -> Pid;
    /// Return VM membership proof for retained Rustler local pids.
    fn local_pid_domain(&mut self) -> LocalPidDomain;
    /// Admit one UTF-8 atom name into this VM.
    fn intern_atom_utf8(&mut self, name: &str) -> Result<Atom, NifResourceAtomAdmissionFailure>;
    /// Admit one Latin-1 atom name into this VM.
    fn intern_atom_latin1(
        &mut self,
        bytes: &[u8],
    ) -> Result<Atom, NifResourceAtomAdmissionFailure>;
    /// Look up a Latin-1 atom without admitting it.
    fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<Atom>;
    /// Normalize a local pid and reject a remote or foreign pid.
    fn canonical_local_pid(&mut self, pid: &Pid) -> Option<Pid>;
    /// Observe whether a local process is alive.
    fn is_process_alive(&mut self, pid: &Pid) -> bool;
    /// Resolve a process-only local registered name.
    fn whereis(&mut self, name: &Atom) -> Option<Pid>;
    /// Stage a source-free message for post-callback settlement.
    fn nif_send_selected(&mut self, target: &Pid, msg: Arc<NifCallTermDocument>) -> bool;
}

/// Completed Rustler callback result retained before destination installation.
///
/// Documents carry detached semantic ownership. Retrying destination capacity
/// does not invoke the callback again or replay its process effects.
#[doc(hidden)]
pub enum NifCallOutcome {
    /// Install the callback's returned value.
    Return(Arc<NifCallTermDocument>),
    /// Raise the callback's explicit exception value.
    Raise(Arc<NifCallTermDocument>),
    /// Raise Rustler's explicit bad argument result.
    BadArg,
    /// Contain a Rust panic separately from an explicit bad argument result.
    Panicked,
}
