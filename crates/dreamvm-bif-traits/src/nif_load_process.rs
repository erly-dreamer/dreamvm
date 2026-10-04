//! Source-free process operations available to Rustler callbacks.

use std::sync::Arc;

use dreamvm_term::{Pid, Ref};
use erly_symbols::Atom;

use crate::{LocalPidDomain, NifCallTermDocument, NifResourceAtomAdmissionFailure};

/// Process-bound operations available during a native callback.
///
/// The callback retains no resident word or process table. Module-load sends
/// remain staged until initialization commits. Ordinary callbacks settle each
/// source-free send before returning its result to the callback body.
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
    /// Return the process that entered the callback, if this environment has one.
    ///
    /// Process-independent callbacks return `None`, matching OTP's `enif_self`
    /// refusal. Consumers must not substitute a tracee or scheduler identity.
    fn self_pid(&self) -> Option<Pid>;
    /// Return VM membership proof for retained Rustler local pids.
    fn local_pid_domain(&mut self) -> LocalPidDomain;
    /// Admit one UTF-8 atom name into this VM.
    fn intern_atom_utf8(&mut self, name: &str) -> Result<Atom, NifResourceAtomAdmissionFailure>;
    /// Admit one Latin-1 atom name into this VM.
    fn intern_atom_latin1(&mut self, bytes: &[u8])
    -> Result<Atom, NifResourceAtomAdmissionFailure>;
    /// Look up a Latin-1 atom without admitting it.
    fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<Atom>;
    /// Normalize a local pid and reject a remote or foreign pid.
    fn canonical_local_pid(&mut self, pid: &Pid) -> Option<Pid>;
    /// Observe whether a local process is alive.
    fn is_process_alive(&mut self, pid: &Pid) -> bool;
    /// Resolve a process-only local registered name.
    fn whereis(&mut self, name: &Atom) -> Option<Pid>;
    /// Send a source-free message using the callback publication contract.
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
    /// Raise catchable `error:nif_panicked` after a Rust callback panic.
    Panicked,
}

/// Lend existing VM callback capabilities to a process-independent NIF call.
///
/// Atom admission, identity minting, decoding and no-sender message delivery
/// retain the supplied resource callback environment's authority. No caller
/// process, resident storage, or reductions are acquired by this adapter.
#[doc(hidden)]
pub struct ProcessIndependentNifEnv<'env> {
    environment: &'env mut dyn crate::NifResourceCallbackEnv,
}

impl<'env> ProcessIndependentNifEnv<'env> {
    /// Borrow the exact VM callback environment for one invocation.
    pub fn new(environment: &'env mut dyn crate::NifResourceCallbackEnv) -> Self {
        Self { environment }
    }
}

impl NifLoadProcessEnv for ProcessIndependentNifEnv<'_> {
    fn make_ref(&mut self) -> Ref {
        self.environment.make_ref()
    }
    fn decode_nif_external_term_selected(
        &mut self,
        data: &[u8],
        safe: bool,
    ) -> Option<(Arc<NifCallTermDocument>, usize)> {
        self.environment
            .decode_nif_external_term_selected(data, safe)
    }
    fn self_pid(&self) -> Option<Pid> {
        None
    }
    fn local_pid_domain(&mut self) -> LocalPidDomain {
        self.environment.local_pid_domain()
    }
    fn intern_atom_utf8(&mut self, name: &str) -> Result<Atom, NifResourceAtomAdmissionFailure> {
        self.environment.intern_atom_utf8(name)
    }
    fn intern_atom_latin1(
        &mut self,
        bytes: &[u8],
    ) -> Result<Atom, NifResourceAtomAdmissionFailure> {
        self.environment.intern_atom_latin1(bytes)
    }
    fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<Atom> {
        self.environment.existing_atom_latin1(bytes)
    }
    fn canonical_local_pid(&mut self, pid: &Pid) -> Option<Pid> {
        self.environment.canonical_local_pid(pid)
    }
    fn is_process_alive(&mut self, pid: &Pid) -> bool {
        self.environment.is_process_alive(pid)
    }
    fn whereis(&mut self, name: &Atom) -> Option<Pid> {
        self.environment.whereis(name)
    }
    fn nif_send_selected(&mut self, target: &Pid, msg: Arc<NifCallTermDocument>) -> bool {
        self.environment.nif_send_selected(target, msg)
    }
}
