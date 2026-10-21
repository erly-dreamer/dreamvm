//! Source-free callback operations for Rustler resource finalizers and DOWN.

use std::sync::Arc;

use dreamvm_term::{Pid, Ref, VmIdentityDomain};
use erly_symbols::Atom;

use crate::{LocalPidDomain, NifCallTermDocument};

/// Atom admission failure in a resource callback.
///
/// Both UTF-8 and Latin-1 admission failures become `system_limit` at the
/// Rustler boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NifResourceAtomAdmissionFailure {
    /// The VM cannot admit another atom or the supplied name is invalid.
    SystemLimit,
}

/// The operations available while a Rustler resource destructor or DOWN
/// callback runs without a calling BEAM process.
///
/// The callback can mint identities and publish a detached message. It cannot
/// borrow a resident word, acquire a caller, or take scheduler reductions.
#[doc(hidden)]
pub trait NifResourceCallbackEnv {
    /// Mint a reference in this VM.
    fn make_ref(&mut self) -> Ref;

    /// Decode one external term into an immutable source document.
    fn decode_nif_external_term_selected(
        &mut self,
        data: &[u8],
        safe: bool,
    ) -> Option<(Arc<NifCallTermDocument>, usize)>;

    /// Canonical local node used by callback-created resource references.
    fn local_node(&self) -> Atom;
    /// Return the VM membership proof for retained Rustler local pids.
    fn local_pid_domain(&mut self) -> LocalPidDomain;
    /// Return the VM identity authority for exact-generation allocation.
    fn resource_identity_domain(&mut self) -> VmIdentityDomain;

    /// Admit one UTF-8 atom name into this VM.
    fn intern_atom_utf8(&mut self, name: &str) -> Result<Atom, NifResourceAtomAdmissionFailure>;
    /// Admit one Latin-1 atom name into this VM.
    fn intern_atom_latin1(&mut self, bytes: &[u8])
    -> Result<Atom, NifResourceAtomAdmissionFailure>;
    /// Look up a Latin-1 atom without admitting it.
    fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<Atom>;

    /// Normalize a pid owned by this VM and reject a foreign or remote pid.
    fn canonical_local_pid(&mut self, pid: &Pid) -> Option<Pid>;
    /// Observe whether a local process is alive.
    fn is_process_alive(&mut self, pid: &Pid) -> bool;
    /// Resolve a process-only local registered name.
    fn whereis(&mut self, name: &Atom) -> Option<Pid>;

    /// Deliver a detached callback document with no sender or sequence token.
    fn nif_send_selected(&mut self, target: &Pid, msg: Arc<NifCallTermDocument>) -> bool;

    /// The current process executing on this scheduler, if any.
    fn current_pid(&self) -> Option<Pid> {
        None
    }

    /// Remove a selected tracer session association for a process upon status callback returning `remove`.
    fn remove_selected_process_tracer_on_status(&mut self, _session_id: u64, _tracee: &Pid) {}
}
