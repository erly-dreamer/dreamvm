use crate::{
    Atom, CallScope, CallTerm, Encoder, LocalPid, Monitor, Reference, Resource, ResourceArc,
    ResourceInitError, SelectedCallTerm, Term,
};
use std::cell::RefCell;
use std::marker::PhantomData;
use std::sync::Arc;

/// The call-scoped Rustler environment accepted by supported `#[nif]` bodies.
///
/// This surface is narrower than Rustler's general environment: it carries the
/// live call arena used by the documented term helpers and the scheduling
/// capability needed by [`crate::schedule::consume_timeslice`]. The `#[nif]` macro
/// constructs it for one call; application code cannot construct or retain one.
/// Fresh reference creation, caller identity, local-pid codecs/liveness,
/// registered-process lookup, and same-VM [`LocalPid`] delivery through
/// [`Env::send`] are supported in ordinary process calls, admitted dirty
/// calls, and module-load callbacks. A resource destructor/down callback
/// receives a no-caller environment that supports reference minting, ETF
/// decoding, atom, boolean, integer, finite-float, unit and tuple, UTF-8 string
/// and whole-binary, local-pid, and reference codecs, local-pid liveness and
/// lookup, resource-backed binary selection, and same-VM delivery. It does not
/// support [`Env::pid`] or timeslice accounting. Supported values remain
/// immutable semantic documents until the scheduler constructs and publishes
/// them for the target process. General send targets and the remaining
/// Rustler `Env` verbs are not supported.
#[derive(Clone, Copy)]
pub struct Env<'call> {
    pub(crate) timeslice: &'call dyn TimesliceCapability,
    pub(crate) registration: Option<&'call dyn RegistrationCapability>,
    pub(crate) reference: Option<&'call dyn ReferenceCapability>,
    pub(crate) process: Option<&'call dyn ProcessCapability>,
    pub(crate) send: Option<&'call dyn SendCapability>,
    pub(crate) resource_binary_domain:
        Option<&'call std::sync::Arc<dreamvm_resources::NativeResourceDomain>>,
    pub(crate) scope: Option<CallScope<'call, CallTerm>>,
    pub(crate) process_caller: bool,
    // Match Rustler's invariant call lifetime. In particular, safe code cannot
    // widen a short call capability into an environment that appears to live
    // longer.
    pub(crate) call_id: PhantomData<*mut &'call u8>,
}

impl<'other> PartialEq<Env<'other>> for Env<'_> {
    fn eq(&self, other: &Env<'other>) -> bool {
        match (self.scope, other.scope) {
            (Some(left), Some(right)) => left.same_call(right),
            (None, None) => std::ptr::eq(self.timeslice, other.timeslice),
            _ => false,
        }
    }
}

impl Eq for Env<'_> {}

/// Rustler's opaque failure from [`Env::send`].
///
/// Upstream intentionally exposes no reason field: a process-call send
/// fails when ERTS cannot admit delivery, including a dead local target or an
/// exiting current process.
#[derive(Clone, Copy, Debug)]
pub struct SendError;

impl<'call> Env<'call> {
    #[inline]
    pub(crate) fn make_badarg_term(self) -> Term<'call> {
        let scope = self
            .scope
            .expect("Rustler enif_make_badarg compatibility requires a term environment");
        scope.mark_badarg();
        // ERTS marks the environment's pending exception and returns a
        // non-value. Safe Rustler code still expects a branded Term, so keep a
        // private placeholder rooted in the call. The sticky marker turns an
        // ordinary generated-NIF term return into badarg; a later explicit
        // raise can replace it, and initialization callbacks use their own
        // bool/panic contract, matching ERTS in both cases.
        Term::from_selected(self, Arc::new(SelectedCallTerm::Nil))
    }

    #[inline]
    pub(crate) fn consume_timeslice(self, percent: i32) -> bool {
        self.timeslice.consume_timeslice(percent)
    }

    #[inline]
    fn process_capability(self) -> &'call dyn ProcessCapability {
        self.process
            .expect("Rustler process Env operation requires a scheduled process NIF call")
    }

    #[inline]
    pub(crate) fn intern_atom_latin1(self, bytes: &[u8]) -> Result<erly_symbols::Atom, ()> {
        self.process_capability().intern_atom_latin1(bytes)
    }

    #[inline]
    pub(crate) fn intern_atom_identity(
        self,
        atom: &erly_symbols::Atom,
    ) -> Result<erly_symbols::Atom, ()> {
        let mut latin1 = [0_u8; 255];

        let mut len = 0usize;
        let mut is_latin1 = true;
        for ch in atom.as_str().chars() {
            if len == latin1.len() || u32::from(ch) > u32::from(u8::MAX) {
                is_latin1 = false;
                break;
            }
            latin1[len] = ch as u8;
            len += 1;
        }
        if is_latin1 {
            return self.intern_atom_latin1(&latin1[..len]);
        }

        self.process_capability().intern_atom_utf8(atom.as_str())
    }

    #[inline]
    pub(crate) fn existing_atom_latin1(self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
        self.process_capability().existing_atom_latin1(bytes)
    }

    #[inline]
    fn mint_reference(self) -> dreamvm_term::Ref {
        if let Some(reference) = self.reference {
            reference.make_ref()
        } else {
            self.process
                .expect(
                    "DREAM supports Rustler Env::make_ref only in ordinary, admitted dirty, and initialization calls",
                )
                .make_ref()
        }
    }

    #[inline]
    pub(crate) fn has_process_caller(self) -> bool {
        self.process_caller
    }

    #[inline]
    pub(crate) fn canonical_local_pid(self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
        self.process_capability().canonical_local_pid(pid)
    }

    #[inline]
    fn is_local_process_alive(self, pid: &dreamvm_term::Pid) -> bool {
        self.process_capability().is_process_alive(pid)
    }

    #[inline]
    pub(crate) fn local_pid_domain(self) -> dreamvm_bif_traits::LocalPidDomain {
        self.process_capability().local_pid_domain()
    }

    /// Return the pid of the process executing this NIF call.
    ///
    /// Normal calls and module-load callbacks read the live process
    /// environment. An admitted dirty call carries the same caller identity
    /// into its worker-local environment. A direct off-slot shim call has no
    /// caller.
    ///
    /// # Panics
    ///
    /// Panics at the shim boundary when this environment has no calling
    /// process, matching Rustler's process-independent environment contract.
    /// No tracee or scheduler identity is substituted.
    #[inline]
    pub fn pid(self) -> LocalPid {
        let process = self.process_capability();
        LocalPid::bound(process.pid(), process.local_pid_domain())
    }

    /// Check whether a local process is alive in this VM.
    ///
    /// A retained pid from another in-process DREAM VM is never considered
    /// alive, even when its visible pid bits collide with a local process.
    #[inline]
    pub fn is_process_alive(self, pid: LocalPid) -> bool {
        pid.belongs_to(&self.local_pid_domain()) && self.is_local_process_alive(&pid.0)
    }

    /// Create a fresh BEAM reference in this environment.
    ///
    /// The live VM supplies the canonical local node identity and the counter
    /// shared by all of its reference sources. Ordinary calls and module-load
    /// callbacks and resource destructor/down callbacks carry this narrow
    /// capability; no caller pid is required. An admitted dirty call mints
    /// through its exact VM. A direct generated shim has no selected VM and
    /// fails loudly.
    ///
    /// # Panics
    ///
    /// Panics when this environment carries no reference-minting authority,
    /// such as a direct authority-free generated-shim call. An admitted
    /// selected resource callback is certified and does not require a caller
    /// process.
    #[inline]
    pub fn make_ref(self) -> Reference<'call> {
        let reference = self.mint_reference();
        Reference(Term::from_selected(
            self,
            Arc::new(SelectedCallTerm::Reference(reference)),
        ))
    }

    /// Decode the first external-format term in `data` without admitting new
    /// atoms or inactive `fun M:F/A` references.
    ///
    /// The returned byte count includes the ETF version byte and the complete
    /// first term but excludes arbitrary trailing bytes. Malformed input and
    /// `COMPRESSED_EXT` return `None`, matching Rustler 0.37.4's
    /// `enif_binary_to_term` wrapper. DREAM applies no default size or
    /// nesting-depth policy ceiling. ETF wire widths, checked lengths, and
    /// allocation refusal still constrain decoding; its scanner, constructor,
    /// and cleanup are iterative. This operation is available in ordinary NIF
    /// calls, module-load callbacks, resource destructor/down callbacks, and
    /// admitted dirty calls. Decoding retains an immutable semantic document.
    /// Its supported projections can inspect that document, and
    /// [`Env::send`] can publish the complete decoded subtree as the same BEAM value.
    #[inline]
    pub fn binary_to_term(self, data: &[u8]) -> Option<(Term<'call>, usize)> {
        {
            let (term, consumed) = self.timeslice.decode_external_term_selected(data, true)?;
            Some((Term::from_selected(self, term), consumed))
        }
    }

    /// Decode the first external-format term in `data`, admitting every atom
    /// and accepting inactive `fun M:F/A` references carried by that term.
    ///
    /// Malformed input and `COMPRESSED_EXT` still return `None`; trailing bytes
    /// are accepted and excluded from the returned consumed count. The same
    /// size, allocation, and iterative depth contract as
    /// [`Env::binary_to_term`] applies. This operation is available in ordinary
    /// NIF calls, module-load callbacks, resource destructor/down callbacks,
    /// and admitted dirty calls. Selected resource callbacks receive the same
    /// immutable semantic-document representation described by the safe form.
    ///
    /// # Safety
    ///
    /// The caller must trust the input's atom vocabulary. Atoms admitted by a
    /// successful decode are permanent VM state and unbounded attacker-chosen
    /// atom names can exhaust the VM's atom capacity.
    #[allow(unsafe_code)]
    #[inline]
    pub unsafe fn binary_to_term_trusted(self, data: &[u8]) -> Option<(Term<'call>, usize)> {
        {
            let (term, consumed) = self.timeslice.decode_external_term_selected(data, false)?;
            Some((Term::from_selected(self, term), consumed))
        }
    }

    /// Resolve a local pid or a registered process name.
    ///
    /// This matches Rustler 0.37.4's two-stage behavior: a pid term is decoded
    /// directly as [`LocalPid`] without checking whether the process is alive;
    /// an atom is resolved through the VM's process-only name registry and is
    /// returned only while the selected local process is live. Missing/dead
    /// names, names registered to ports, and other term shapes return `None`.
    /// This operation requires a normal, admitted dirty, module-load, or
    /// resource-callback Env. Callback lookup is still local to the VM but has
    /// no current caller.
    ///
    /// # Panics
    ///
    /// Upstream first recognizes any pid term and then unwraps local-pid
    /// decoding, so a remote pid panics and becomes `error:nif_panicked` at
    /// Rustler's NIF boundary rather than returning `None`. DREAM preserves
    /// that edge.
    #[inline]
    pub fn whereis_pid(self, name_or_pid: impl Encoder) -> Option<LocalPid> {
        // Acquire this before inspecting the term so every input shape obeys
        // the same process-bound Env boundary. In particular, a direct
        // off-slot environment must not turn a non-atom into a silent `None`.
        let process = self.process_capability();
        let name_or_pid = name_or_pid.encode(self);
        if name_or_pid.is_pid() {
            return Some(name_or_pid.decode().unwrap());
        }

        let name = name_or_pid.decode::<Atom>().ok()?;
        let pid = process.whereis(&name.0)?;
        let pid = process.canonical_local_pid(&pid)?;
        process
            .is_process_alive(&pid)
            .then(|| LocalPid::bound(pid, process.local_pid_domain()))
    }

    /// Send a message to a local process from this normal, dirty, module-load,
    /// or resource-callback NIF environment.
    ///
    /// The message is encoded in this call's environment. `Err(SendError)` is
    /// returned when the retained pid belongs to another DREAM VM, when the
    /// destination has exited before delivery admission, or when a process-call
    /// sender is exiting. A resource callback sends without a current sender.
    /// Its immutable document is sealed and built only after the destination
    /// scheduler admits it. Resource-callback messages have the undefined
    /// message token and no sender identity or sender-side send trace.
    /// This is Rustler/ERTS `enif_send` behavior, not BEAM `!`'s
    /// success-on-dead-pid contract.
    ///
    /// # Errors
    ///
    /// Returns `Err(SendError)` when `pid` names a process in another DREAM
    /// VM, or when the underlying `nif_send` admission fails. Admission may
    /// fail because the destination or current process-call sender is exiting;
    /// selected callback delivery may also fail while sealing, constructing,
    /// admitting, or publishing the semantic document.
    ///
    /// # Panics
    ///
    /// Panics when `self` was not constructed with a send capability. Only
    /// the normal, dirty, module-load, and resource-callback environments
    /// listed above carry one; an off-slot query environment does not, and
    /// calling `send` on one is a caller error. An encoder panic is contained
    /// by the enclosing NIF or resource-callback boundary.
    #[inline]
    pub fn send(self, pid: &LocalPid, message: impl Encoder) -> Result<(), crate::env::SendError> {
        // D2-process queries do not grant D2-process effects. Gate before
        // encoding so an unsupported off-slot send cannot admit atoms,
        // allocate resources, or run application encoder side effects.
        let send = self
            .send
            .expect("Rustler Env::send requires an admitted process-bound NIF environment");
        let domain = send.local_pid_domain();
        if !pid.belongs_to(&domain) {
            return Err(SendError);
        }
        let message = message.encode(self);
        let delivered = send.nif_send_selected(&pid.0, Arc::clone(message.root.get()));
        delivered.then_some(()).ok_or(SendError)
    }

    /// Build Rustler's conventional `{error, reason}` return tuple.
    ///
    /// # Panics
    ///
    /// Never panics. `"error"` is a fixed ASCII literal, which
    /// `Atom::from_name` always accepts.
    #[inline]
    pub fn error_tuple(self, reason: impl Encoder) -> Term<'call> {
        let error = Atom::from_name("error").expect("the static error atom is valid");
        (error, reason).encode(self)
    }

    /// Register one resource type during this module's load callback.
    ///
    /// Like Rustler, registration is valid only in the initialization
    /// environment. Calling it from an ordinary or dirty NIF returns
    /// [`ResourceInitError`]. Custom destructors, process-down callbacks, and
    /// ordinary Rust [`Drop`] run as scheduler auxiliary work owned by this VM.
    ///
    /// This method registers type metadata only. ERTS defines no supported
    /// resource-allocation behavior in load/upgrade contexts, so
    /// [`ResourceArc::new`] is valid only in a later normal NIF call.
    ///
    /// # Errors
    ///
    /// Returns [`ResourceInitError`] when `self` was not built from a
    /// module-load environment (`self.registration` is `None`), or when
    /// the load-callback registration call itself fails (for example, `T`
    /// was already registered by this module generation).
    pub fn register<T: Resource>(&self) -> Result<(), ResourceInitError> {
        let capability = self.registration.ok_or(ResourceInitError)?;
        capability
            .register(crate::__private::resource_registration::<T>())
            .map_err(|_| ResourceInitError)
    }

    /// Monitor a live local process on behalf of `resource`.
    ///
    /// In an ordinary process NIF, the current caller's VM domain must match
    /// `pid`. A resource destructor/down callback has no caller, so its callback
    /// environment supplies only the resource and VM authority needed for the
    /// monitor. See [`ResourceArc::monitor`] for direct callback usage.
    #[inline]
    pub fn monitor<T: Resource>(
        &self,
        resource: &ResourceArc<T>,
        pid: &LocalPid,
    ) -> Option<Monitor> {
        resource.monitor(Some(*self), pid)
    }

    /// Remove one exact process monitor from `resource`.
    ///
    /// A resource destructor/down callback has no caller-domain filter. The
    /// exact resource, VM, and monitor identities still have to match. See
    /// [`ResourceArc::demonitor`] for direct callback usage.
    #[inline]
    pub fn demonitor<T: Resource>(&self, resource: &ResourceArc<T>, monitor: &Monitor) -> bool {
        resource.demonitor(Some(*self), monitor)
    }
}

pub(crate) trait RegistrationCapability {
    fn register(
        &self,
        registration: dreamvm_resources::NativeResourceRegistration,
    ) -> Result<(), dreamvm_resources::NativeResourceRegistrationError>;
}

pub(crate) struct InitRegistration<'transaction> {
    pub(crate) transaction: RefCell<&'transaction mut dreamvm_resources::NativeResourceTransaction>,
}

impl RegistrationCapability for InitRegistration<'_> {
    fn register(
        &self,
        registration: dreamvm_resources::NativeResourceRegistration,
    ) -> Result<(), dreamvm_resources::NativeResourceRegistrationError> {
        self.transaction.borrow_mut().register(registration)
    }
}

pub(crate) trait TimesliceCapability {
    fn consume_timeslice(&self, percent: i32) -> bool;

    fn decode_external_term_selected(
        &self,
        _data: &[u8],
        _safe: bool,
    ) -> Option<(Arc<SelectedCallTerm>, usize)> {
        panic!(
            "DREAM supports selected Rustler Env::binary_to_term only in admitted callback environments"
        )
    }
}

pub(crate) trait ReferenceCapability {
    fn make_ref(&self) -> dreamvm_term::Ref;
}

pub(crate) trait ProcessCapability: ReferenceCapability {
    fn pid(&self) -> dreamvm_term::Pid;
    fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain;
    fn whereis(&self, name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid>;

    fn intern_atom_utf8(&self, name: &str) -> Result<erly_symbols::Atom, ()>;
    fn intern_atom_latin1(&self, bytes: &[u8]) -> Result<erly_symbols::Atom, ()>;
    fn existing_atom_latin1(&self, bytes: &[u8]) -> Option<erly_symbols::Atom>;
    fn canonical_local_pid(&self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid>;
    fn is_process_alive(&self, pid: &dreamvm_term::Pid) -> bool;
}

pub(crate) trait SendCapability {
    fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain;

    fn nif_send_selected(&self, _target: &dreamvm_term::Pid, msg: Arc<SelectedCallTerm>) -> bool {
        drop(msg);
        false
    }
}

pub(crate) struct SelectedProcessTimeslice<'capability> {
    pub(crate) capability: RefCell<&'capability mut dyn dreamvm_resources::NativeLoadTimeslice>,
    pub(crate) process: RefCell<&'capability mut dyn dreamvm_bif_traits::NifLoadProcessEnv>,
}

pub(crate) struct ResourceCallbackCapabilities<'capability> {
    pub(crate) capability: RefCell<&'capability mut dyn dreamvm_bif_traits::NifResourceCallbackEnv>,
}

impl TimesliceCapability for ResourceCallbackCapabilities<'_> {
    fn consume_timeslice(&self, _percent: i32) -> bool {
        panic!("Rustler resource callback environments have no caller timeslice")
    }

    fn decode_external_term_selected(
        &self,
        data: &[u8],
        safe: bool,
    ) -> Option<(Arc<SelectedCallTerm>, usize)> {
        self.capability
            .borrow_mut()
            .decode_nif_external_term_selected(data, safe)
    }
}

impl ReferenceCapability for ResourceCallbackCapabilities<'_> {
    fn make_ref(&self) -> dreamvm_term::Ref {
        self.capability.borrow_mut().make_ref()
    }
}

impl ProcessCapability for ResourceCallbackCapabilities<'_> {
    fn pid(&self) -> dreamvm_term::Pid {
        panic!("Rustler resource callback environments have no caller pid")
    }

    fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain {
        self.capability.borrow_mut().local_pid_domain()
    }

    fn whereis(&self, name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
        self.capability.borrow_mut().whereis(name)
    }

    fn intern_atom_utf8(&self, name: &str) -> Result<erly_symbols::Atom, ()> {
        self.capability
            .borrow_mut()
            .intern_atom_utf8(name)
            .map_err(|_| ())
    }

    fn intern_atom_latin1(&self, bytes: &[u8]) -> Result<erly_symbols::Atom, ()> {
        self.capability
            .borrow_mut()
            .intern_atom_latin1(bytes)
            .map_err(|_| ())
    }

    fn existing_atom_latin1(&self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
        self.capability.borrow_mut().existing_atom_latin1(bytes)
    }

    fn canonical_local_pid(&self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
        self.capability.borrow_mut().canonical_local_pid(pid)
    }

    fn is_process_alive(&self, pid: &dreamvm_term::Pid) -> bool {
        self.capability.borrow_mut().is_process_alive(pid)
    }
}

impl SendCapability for ResourceCallbackCapabilities<'_> {
    fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain {
        self.capability.borrow_mut().local_pid_domain()
    }

    fn nif_send_selected(&self, target: &dreamvm_term::Pid, msg: Arc<SelectedCallTerm>) -> bool {
        self.capability.borrow_mut().nif_send_selected(target, msg)
    }
}

impl TimesliceCapability for SelectedProcessTimeslice<'_> {
    #[inline]
    fn consume_timeslice(&self, percent: i32) -> bool {
        self.capability.borrow_mut().consume_timeslice(percent)
    }

    #[inline]
    fn decode_external_term_selected(
        &self,
        data: &[u8],
        safe: bool,
    ) -> Option<(Arc<SelectedCallTerm>, usize)> {
        self.process
            .borrow_mut()
            .decode_nif_external_term_selected(data, safe)
    }
}

impl ReferenceCapability for SelectedProcessTimeslice<'_> {
    #[inline]
    fn make_ref(&self) -> dreamvm_term::Ref {
        self.process.borrow_mut().make_ref()
    }
}

impl ProcessCapability for SelectedProcessTimeslice<'_> {
    #[inline]
    fn pid(&self) -> dreamvm_term::Pid {
        self.process
            .borrow()
            .self_pid()
            .expect("environment is process-independent")
    }

    #[inline]
    fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain {
        self.process.borrow_mut().local_pid_domain()
    }

    #[inline]
    fn whereis(&self, name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
        self.process.borrow_mut().whereis(name)
    }

    #[inline]
    fn intern_atom_utf8(&self, name: &str) -> Result<erly_symbols::Atom, ()> {
        self.process
            .borrow_mut()
            .intern_atom_utf8(name)
            .map_err(|_| ())
    }

    #[inline]
    fn intern_atom_latin1(&self, bytes: &[u8]) -> Result<erly_symbols::Atom, ()> {
        self.process
            .borrow_mut()
            .intern_atom_latin1(bytes)
            .map_err(|_| ())
    }

    #[inline]
    fn existing_atom_latin1(&self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
        self.process.borrow_mut().existing_atom_latin1(bytes)
    }

    #[inline]
    fn canonical_local_pid(&self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
        self.process.borrow_mut().canonical_local_pid(pid)
    }

    #[inline]
    fn is_process_alive(&self, pid: &dreamvm_term::Pid) -> bool {
        self.process.borrow_mut().is_process_alive(pid)
    }
}

impl SendCapability for SelectedProcessTimeslice<'_> {
    #[inline]
    fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain {
        self.process.borrow_mut().local_pid_domain()
    }

    #[inline]
    fn nif_send_selected(&self, target: &dreamvm_term::Pid, msg: Arc<SelectedCallTerm>) -> bool {
        self.process.borrow_mut().nif_send_selected(target, msg)
    }
}

pub(crate) enum CompletedNifCall {
    Return,
    Raise,
    BadArg,
}
