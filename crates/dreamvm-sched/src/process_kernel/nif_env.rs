//! Process environments handed to Rustler NIF loading and calls.

use crate::process_kernel::*;

#[cfg(feature = "beam")]
pub(crate) struct RustlerWorkerProcessEnv {
    pub(crate) caller: dreamvm_term::Pid,
    pub(crate) services: ProcessServices,
    pub(crate) atoms: Arc<AtomTable>,
    pub(crate) exports: Option<Arc<dyn dreamvm_bif_traits::ExportLookup>>,
    pub(crate) sender: std::sync::mpsc::Sender<SubstrateQuery>,
    pub(crate) wake: Arc<tokio::sync::Notify>,
}

#[cfg(feature = "beam")]
impl RustlerWorkerProcessEnv {
    fn query<T>(
        &self,
        request: impl FnOnce(std::sync::mpsc::Sender<T>) -> SubstrateQuery,
    ) -> Option<T> {
        let (reply, receipt) = std::sync::mpsc::channel();
        self.sender.send(request(reply)).ok()?;
        self.wake.notify_one();
        receipt.recv().ok()
    }
}

#[cfg(feature = "beam")]
impl dreamvm_bif_traits::NifLoadProcessEnv for RustlerWorkerProcessEnv {
    fn make_ref(&mut self) -> dreamvm_term::Ref {
        self.services.mint_ref()
    }

    fn self_pid(&self) -> Option<dreamvm_term::Pid> {
        Some(self.caller.clone())
    }

    fn local_pid_domain(&mut self) -> dreamvm_bif_traits::LocalPidDomain {
        self.services.local_pid_domain()
    }

    fn decode_nif_external_term_selected(
        &mut self,
        data: &[u8],
        safe: bool,
    ) -> Option<(Arc<dreamvm_bif_traits::NifCallTermDocument>, usize)> {
        dreamvm_bif_erlang::decode_nif_external_term_selected(
            data,
            safe,
            &self.atoms,
            self.exports.as_deref(),
            self.services.identity_domain(),
        )
    }

    fn intern_atom_utf8(
        &mut self,
        name: &str,
    ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        self.atoms
            .intern(name)
            .map(|atom| atom.atom().clone())
            .map_err(|_| dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit)
    }

    fn intern_atom_latin1(
        &mut self,
        bytes: &[u8],
    ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        self.atoms
            .intern_latin1(bytes)
            .map(|atom| atom.atom().clone())
            .map_err(|_| dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit)
    }

    fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
        self.atoms
            .existing_latin1(bytes)
            .map(|atom| atom.atom().clone())
    }

    fn canonical_local_pid(&mut self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
        pid.local_parts(self.services.identity_domain())?;
        self.query(|reply| SubstrateQuery::CanonicalLocalPid {
            pid: pid.clone(),
            reply,
        })
        .expect("an admitted dirty PID query retains its exact scheduler route")
    }

    fn is_process_alive(&mut self, pid: &dreamvm_term::Pid) -> bool {
        if pid.local_parts(self.services.identity_domain()).is_none() {
            return false;
        }
        self.query(|reply| SubstrateQuery::IsProcessAlive {
            pid: pid.clone(),
            reply,
        })
        .expect("an admitted dirty liveness query retains its exact scheduler route")
    }

    fn whereis(&mut self, name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
        self.query(|reply| SubstrateQuery::Whereis {
            name: name.clone(),
            reply,
        })
        .expect("an admitted dirty name query retains its exact scheduler route")
    }

    fn nif_send_selected(
        &mut self,
        target: &dreamvm_term::Pid,
        source: Arc<dreamvm_bif_traits::NifCallTermDocument>,
    ) -> bool {
        if target
            .local_parts(self.services.identity_domain())
            .is_none()
        {
            return false;
        }
        self.query(|reply| SubstrateQuery::RustlerNifSend {
            caller: self.caller.clone(),
            target: target.clone(),
            msg: dreamvm_nif::SelectedEncodeSource::from_owned(source),
            reply,
        })
        .unwrap_or(false)
    }
}

#[cfg(feature = "beam")]
pub(crate) struct RustlerWorkerTimeslice;

#[cfg(feature = "beam")]
impl dreamvm_resources::NativeLoadTimeslice for RustlerWorkerTimeslice {
    fn consume_timeslice(&mut self, _percent: i32) -> bool {
        // OTP erl_nif.c enif_consume_timeslice returns zero on dirty schedulers.
        false
    }
}

#[cfg(feature = "beam")]
pub(crate) struct RustlerWorkerResume(pub(crate) dreamvm_error::RustlerCallResumeRequest);

#[cfg(feature = "beam")]
impl dreamvm_error::ResumeRecipe for RustlerWorkerResume {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        context.resume_rustler_call(self.0)
    }
}

#[cfg(feature = "beam")]
pub(crate) struct ResidentNifInitTimeslice<'borrow> {
    pub(crate) interp: &'borrow mut dreamvm_interp::ProcessImpl<crate::LatencyPolicy>,
}

#[cfg(feature = "beam")]
impl dreamvm_resources::NativeLoadTimeslice for ResidentNifInitTimeslice<'_> {
    fn consume_timeslice(&mut self, percent: i32) -> bool {
        let reductions = 40u32.saturating_mul(percent.clamp(1, 100) as u32);
        self.interp.charge_resident_nif_init_reductions(reductions);
        self.interp.fcalls <= 0
    }
}

#[cfg(feature = "beam")]
pub(crate) struct ResidentNifInitProcessEnv<'borrow, 'scope> {
    pub(crate) resident: &'borrow mut ActiveBeamKernelResidentScope<'scope>,
    pub(crate) effects: Vec<dreamvm_interp::ResidentNifInitEffect>,
}

#[cfg(feature = "beam")]
impl ResidentNifInitProcessEnv<'_, '_> {
    pub(crate) fn into_effects(self) -> Vec<dreamvm_interp::ResidentNifInitEffect> {
        self.effects
    }
}

#[cfg(feature = "beam")]
impl dreamvm_bif_traits::NifLoadProcessEnv for ResidentNifInitProcessEnv<'_, '_> {
    fn make_ref(&mut self) -> dreamvm_term::Ref {
        self.resident.services().mint_ref()
    }

    fn decode_nif_external_term_selected(
        &mut self,
        data: &[u8],
        safe: bool,
    ) -> Option<(
        std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>,
        usize,
    )> {
        dreamvm_bif_erlang::decode_nif_external_term_selected(
            data,
            safe,
            self.resident.context.state.atom_table(),
            self.resident
                .context
                .state
                .export_lookup()
                .map(std::sync::Arc::as_ref),
            self.resident.context.state.identity_domain(),
        )
    }

    fn self_pid(&self) -> Option<dreamvm_term::Pid> {
        Some(self.resident.process().pid.clone())
    }

    fn local_pid_domain(&mut self) -> dreamvm_bif_traits::LocalPidDomain {
        self.resident.services().local_pid_domain()
    }

    fn intern_atom_utf8(
        &mut self,
        name: &str,
    ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        self.resident
            .context
            .state
            .atom_table()
            .intern(name)
            .map(|atom| atom.atom().clone())
            .map_err(|_| dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit)
    }

    fn intern_atom_latin1(
        &mut self,
        bytes: &[u8],
    ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        self.resident
            .context
            .state
            .atom_table()
            .intern_latin1(bytes)
            .map(|atom| atom.atom().clone())
            .map_err(|_| dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit)
    }

    fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
        self.resident
            .context
            .state
            .atom_table()
            .existing_latin1(bytes)
            .map(|atom| atom.atom().clone())
    }

    fn canonical_local_pid(&mut self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
        self.resident.services().canonical_local_pid(pid)
    }

    fn is_process_alive(&mut self, pid: &dreamvm_term::Pid) -> bool {
        self.resident.context.is_alive_observed(pid)
    }

    fn whereis(&mut self, name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
        let name = self
            .resident
            .context
            .state
            .atom_table()
            .existing(name.as_str())?;
        match self.resident.services().whereis_name(&name) {
            Some(dreamvm_process::RegName::Pid(pid)) => {
                self.resident.services().canonical_local_pid(&pid)
            }
            Some(dreamvm_process::RegName::Port(_)) | None => None,
        }
    }

    fn nif_send_selected(
        &mut self,
        target: &dreamvm_term::Pid,
        source: std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>,
    ) -> bool {
        if self
            .resident
            .services()
            .canonical_local_pid(target)
            .is_none()
            || !self.resident.context.is_alive_observed(target)
            || self.resident.process().has_pending_fatal_exit()
            || self.effects.try_reserve(1).is_err()
        {
            return false;
        }
        self.effects
            .push(dreamvm_interp::ResidentNifInitEffect::new(
                target.clone(),
                source,
            ));
        true
    }
}

#[cfg(feature = "beam")]
pub(crate) struct RustlerNormalProcessEnv<'borrow, 'task, 'heap, 'scope> {
    pub(crate) base: ResidentNifInitProcessEnv<'borrow, 'scope>,
    pub(crate) task: &'borrow std::cell::RefCell<&'task mut crate::Task<crate::LatencyPolicy>>,
    pub(crate) heap: &'borrow mut dreamvm_gc::ProcessTermScope<'heap>,
    pub(crate) ports: &'borrow mut dreamvm_port::PortTable,
    pub(crate) failure: Option<dreamvm_interp::SelectedSendFailure>,
}

#[cfg(feature = "beam")]
pub(crate) struct RustlerNormalTimeslice<'borrow, 'task> {
    pub(crate) task: &'borrow std::cell::RefCell<&'task mut crate::Task<crate::LatencyPolicy>>,
}

#[cfg(feature = "beam")]
impl dreamvm_resources::NativeLoadTimeslice for RustlerNormalTimeslice<'_, '_> {
    fn consume_timeslice(&mut self, percent: i32) -> bool {
        let mut task = self.task.borrow_mut();
        task.interp
            .charge_resident_nif_init_reductions(percent.clamp(1, 100) as u32 * 40);
        task.interp.fcalls <= 0
    }
}

#[cfg(feature = "beam")]
impl dreamvm_bif_traits::NifLoadProcessEnv for RustlerNormalProcessEnv<'_, '_, '_, '_> {
    fn make_ref(&mut self) -> dreamvm_term::Ref {
        self.base.make_ref()
    }

    fn decode_nif_external_term_selected(
        &mut self,
        data: &[u8],
        safe: bool,
    ) -> Option<(Arc<dreamvm_bif_traits::NifCallTermDocument>, usize)> {
        self.base.decode_nif_external_term_selected(data, safe)
    }

    fn self_pid(&self) -> Option<dreamvm_term::Pid> {
        self.base.self_pid()
    }

    fn local_pid_domain(&mut self) -> dreamvm_bif_traits::LocalPidDomain {
        self.base.local_pid_domain()
    }

    fn intern_atom_utf8(
        &mut self,
        name: &str,
    ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        self.base.intern_atom_utf8(name)
    }

    fn intern_atom_latin1(
        &mut self,
        bytes: &[u8],
    ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        self.base.intern_atom_latin1(bytes)
    }

    fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
        self.base.existing_atom_latin1(bytes)
    }

    fn canonical_local_pid(&mut self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
        self.base.canonical_local_pid(pid)
    }

    fn is_process_alive(&mut self, pid: &dreamvm_term::Pid) -> bool {
        self.base.is_process_alive(pid)
    }

    fn whereis(&mut self, name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
        self.base.whereis(name)
    }

    fn nif_send_selected(
        &mut self,
        target: &dreamvm_term::Pid,
        source: Arc<dreamvm_bif_traits::NifCallTermDocument>,
    ) -> bool {
        if self.failure.is_some()
            || self.base.resident.process().has_pending_fatal_exit()
            || self.base.canonical_local_pid(target).is_none()
        {
            return false;
        }
        let recipe = match dreamvm_nif::SelectedEncodeRecipe::try_from_borrowed(&source) {
            Ok(recipe) => recipe,
            Err(failure) => {
                let (owned, rejection, incident) = failure.into_parts();
                let resource = incident.is_none()
                    && matches!(
                        rejection,
                        Some(dreamvm_nif::SelectedEncodeRejection::Storage)
                            | Some(dreamvm_nif::SelectedEncodeRejection::Plan(
                                dreamvm_term::RegionSetTermBuildRejection::Allocation
                                    | dreamvm_term::RegionSetTermBuildRejection::Capacity
                            ))
                    );
                drop(owned);
                drop(incident);
                if !resource {
                    self.failure = Some(dreamvm_interp::SelectedSendFailure::Detach);
                }
                return false;
            }
        };
        let (reply, receipt) = std::sync::mpsc::channel();
        let mut pending =
            crate::task::PendingResidentSend::rustler_nif(target.clone(), recipe, reply);
        loop {
            let mut disposition = crate::task::SelectedPortTracePending::ResourceRefusal;
            let settled = {
                let mut task = self.task.borrow_mut();
                self.base
                    .resident
                    .settle_running_selected_send_with_progress(
                        &mut task,
                        self.heap,
                        self.ports,
                        pending,
                        &mut disposition,
                    )
            };
            match settled {
                RunningResidentSendSettlement::Installed(
                    crate::task::PendingResidentSendOutcome::RustlerNifComplete,
                ) => {
                    return match receipt.try_recv() {
                        Ok(sent) => sent,
                        Err(_) => {
                            self.failure = Some(dreamvm_interp::SelectedSendFailure::Publication);
                            false
                        }
                    };
                }
                RunningResidentSendSettlement::Retry(next) => match disposition {
                    crate::task::SelectedPortTracePending::Work => pending = next,
                    crate::task::SelectedPortTracePending::ResourceRefusal => {
                        next.reject_rustler_nif();
                        return false;
                    }
                },
                RunningResidentSendSettlement::Fatal(failure) => {
                    self.failure = Some(failure);
                    return false;
                }
                RunningResidentSendSettlement::PrimitivePortConnect(_)
                | RunningResidentSendSettlement::PortHome(_) => {
                    unreachable!("a Rustler source has no original BEAM bang request")
                }
                RunningResidentSendSettlement::Installed(_) => {
                    self.failure = Some(dreamvm_interp::SelectedSendFailure::Publication);
                    return false;
                }
            }
        }
    }
}
