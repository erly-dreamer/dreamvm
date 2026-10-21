//! Retained custom tracer event callbacks through the ordinary event holders.

use std::sync::{Arc, Mutex};

use dreamvm_bif_erlang::{BifTable, ProcessBifTable};
use dreamvm_bif_traits::{NifCallOutcome, NifResourceCallbackEnv, SelectedTracerCallbackOperation};
use dreamvm_code_server::CodeServer;
use dreamvm_process::inbox::ResidentTracePortParts;
use dreamvm_term::{OwnedTerm, VmIdentityDomain};
use erly_symbols::Atom;

use crate::selected_tracer_callback::{
    SelectedTracerCallbacks, SelectedTracerQualificationFailure, invoke_selected_tracer_callback,
    invoke_selected_tracer_status, qualify_selected_tracer_callback_family,
};
use crate::selected_tracer_event_document::{
    SelectedTracerEventDocumentProgress, SelectedTracerEventDocumentSession,
};

/// Canonical runtime handles, with no independent callback registry or cache.
pub(crate) struct SelectedTracerEventContext {
    code: Arc<Mutex<CodeServer>>,
    bifs: Arc<BifTable>,
    process_bifs: Arc<ProcessBifTable>,
    vm: VmIdentityDomain,
    registries: Arc<dreamvm_bif_erlang::VmRegistries>,
}

impl SelectedTracerEventContext {
    pub(crate) fn bifs(&self) -> &BifTable {
        &self.bifs
    }

    pub(crate) fn registries(&self) -> &dreamvm_bif_erlang::VmRegistries {
        &self.registries
    }

    pub(crate) fn admit_trace_transaction(
        &self,
    ) -> std::thread::Result<super::selected_tracer_callback::SelectedTracerAdmissionProgress> {
        super::selected_tracer_callback::admit_selected_trace_transaction(
            &self.code,
            &self.bifs,
            &self.process_bifs,
            &self.vm,
        )
    }

    pub(crate) fn new(environment: &crate::Environment) -> Self {
        let vm = environment
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .vm_identity_domain()
            .clone();
        Self {
            code: Arc::clone(&environment.code_server),
            bifs: Arc::clone(&environment.bifs.bif_table),
            process_bifs: Arc::clone(&environment.bifs.process_bif_table),
            vm,
            registries: Arc::clone(&environment.vm_registries),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum SelectedTracerEventProgress {
    Pending { work: usize },
    Complete { work: usize },
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum SelectedTracerEventFailure {
    Document,
    ForeignVm,
    Closed,
}

#[derive(Clone, Copy)]
enum Phase {
    Preparing,
    Prepared,
    Enabled,
    MetaStatusObserved,
    MetaProbeAccepted,
    Complete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectedMetaTraceProbeDecision {
    Accepted,
    Discard,
    Remove,
}

/// One event owns its sources and one freshly selected callback generation.
/// The ordinary send or receive holder remains its sole scheduling owner.
pub(crate) struct SelectedTracerEvent {
    session_id: Option<u64>,
    module: Atom,
    documents: SelectedTracerEventDocumentSession,
    callbacks: Option<SelectedTracerCallbacks>,
    status_result: Option<NifCallOutcome>,
    meta_probe: bool,
    meta_row: Option<(u64, Arc<dreamvm_trace::registry::MfaKey>, u64)>,
    meta_decision: Option<SelectedMetaTraceProbeDecision>,
    enabled_result: Option<NifCallOutcome>,
    trace_result: Option<NifCallOutcome>,
    phase: Phase,
}

impl SelectedTracerEvent {
    pub(crate) fn new(
        module: Atom,
        state: OwnedTerm,
        parts: ResidentTracePortParts,
        flags: u32,
        scheduler_id: u32,
    ) -> Self {
        Self {
            session_id: None,
            module,
            documents: SelectedTracerEventDocumentSession::new(state, parts, flags, scheduler_id),
            callbacks: None,
            status_result: None,
            meta_probe: false,
            meta_row: None,
            meta_decision: None,
            enabled_result: None,
            trace_result: None,
            phase: Phase::Preparing,
        }
    }

    pub(crate) fn with_session_id(mut self, session_id: u64) -> Self {
        self.session_id = Some(session_id);
        self
    }

    pub(crate) fn into_meta_probe(
        mut self,
        row: (u64, Arc<dreamvm_trace::registry::MfaKey>, u64),
    ) -> Self {
        self.meta_probe = true;
        self.meta_row = Some(row);
        self
    }

    pub(crate) fn meta_probe_decision(&self) -> Option<SelectedMetaTraceProbeDecision> {
        self.meta_decision
    }

    /// Admit argument documents without invoking callbacks or publishing effects.
    pub(crate) fn prepare(
        &mut self,
        budget: usize,
    ) -> Result<SelectedTracerEventProgress, SelectedTracerEventFailure> {
        if !matches!(self.phase, Phase::Preparing) {
            return Ok(SelectedTracerEventProgress::Complete { work: 0 });
        }
        match self
            .documents
            .resume(budget.max(1))
            .map_err(|_| SelectedTracerEventFailure::Document)?
        {
            SelectedTracerEventDocumentProgress::Pending { work } => {
                Ok(SelectedTracerEventProgress::Pending { work })
            }
            SelectedTracerEventDocumentProgress::Ready { work } => {
                self.phase = Phase::Prepared;
                Ok(SelectedTracerEventProgress::Complete { work })
            }
        }
    }

    /// Advance one callback outside code, trace, heap and resident guards.
    /// Completed effects remain recorded even if the holder must later retry.
    pub(crate) fn advance(
        &mut self,
        context: &SelectedTracerEventContext,
        environment: &mut dyn NifResourceCallbackEnv,
        budget: usize,
    ) -> std::thread::Result<Result<SelectedTracerEventProgress, SelectedTracerEventFailure>> {
        use SelectedTracerEventProgress as Progress;
        if !context.vm.same_vm(&environment.resource_identity_domain()) {
            return Ok(Err(SelectedTracerEventFailure::ForeignVm));
        }
        let work = match self.prepare(budget) {
            Ok(Progress::Pending { work }) => return Ok(Ok(Progress::Pending { work })),
            Ok(Progress::Complete { work }) => work,
            Err(failure) => return Ok(Err(failure)),
        };
        if matches!(self.phase, Phase::Complete | Phase::MetaProbeAccepted) {
            return Ok(Ok(Progress::Complete { work }));
        }
        let c_p = environment.current_pid();
        let tracee_pid = self.documents.parts().process_tracee_pid();
        let is_executing_on_tracee = tracee_pid.is_some() && tracee_pid.as_ref() == c_p.as_ref();
        if self.meta_probe
            && matches!(self.phase, Phase::Prepared)
            && self
                .meta_row
                .as_ref()
                .is_some_and(|(session, key, revision)| {
                    !dreamvm_bif_erlang::trace::selected_meta_pattern_is_current(
                        &context.registries,
                        *session,
                        key,
                        *revision,
                    )
                })
        {
            self.phase = Phase::Complete;
            self.meta_decision = Some(SelectedMetaTraceProbeDecision::Discard);
            return Ok(Ok(Progress::Complete { work }));
        }
        if self.callbacks.is_none() {
            let selected = {
                let code = context
                    .code
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if code.is_closed() {
                    return Ok(Err(SelectedTracerEventFailure::Closed));
                }
                qualify_selected_tracer_callback_family(
                    &code,
                    &context.bifs,
                    &context.process_bifs,
                    &self.module,
                    &context.vm,
                    Some(self.documents.event_kind()),
                )
            };
            self.callbacks = match selected {
                Ok(callbacks) => Some(callbacks),
                Err(SelectedTracerQualificationFailure::ForeignVm) => {
                    return Ok(Err(SelectedTracerEventFailure::ForeignVm));
                }
                Err(SelectedTracerQualificationFailure::Closed) => {
                    return Ok(Err(SelectedTracerEventFailure::Closed));
                }
                Err(
                    SelectedTracerQualificationFailure::Unloaded
                    | SelectedTracerQualificationFailure::Unregistered,
                ) => {
                    // OTP discards an ordinary event when lookup finds no tracer NIF.
                    self.phase = Phase::Complete;
                    if self.meta_probe {
                        self.meta_decision = Some(SelectedMetaTraceProbeDecision::Remove);
                    }
                    if is_executing_on_tracee {
                        if let Some(tracee_pid) = tracee_pid.as_ref() {
                            let session_id = self
                                .session_id
                                .unwrap_or(dreamvm_trace::registry::SESSION_DEFAULT);
                            environment
                                .remove_selected_process_tracer_on_status(session_id, tracee_pid);
                        }
                    }
                    return Ok(Ok(Progress::Complete { work }));
                }
            };
        }
        let callbacks = self
            .callbacks
            .as_ref()
            .expect("one event pins its callback cohort");
        let (enabled, trace) = self
            .documents
            .arguments()
            .expect("prepared events retain every callback argument");
        if self.meta_probe && matches!(self.phase, Phase::Prepared) {
            let status = [
                Arc::new(dreamvm_bif_traits::NifCallTermDocument::Atom(Atom::known(
                    "trace_status",
                ))),
                Arc::clone(&enabled[1]),
                Arc::clone(&enabled[2]),
            ];
            self.phase = Phase::Complete;
            let outcome = invoke_selected_tracer_status(callbacks, environment, &status)?;
            // erl_trace.c call_enabled_tracer normalizes status to trace
            // unless the callback returns the exact remove atom.
            let decision = matches!(&outcome, NifCallOutcome::Return(value)
                if value.atom().is_some_and(|atom| atom.as_str() == "remove"))
            .then_some(SelectedMetaTraceProbeDecision::Remove);
            self.status_result = Some(outcome);
            if let Some(decision) = decision {
                self.meta_decision = Some(decision);
                return Ok(Ok(Progress::Complete {
                    work: work.saturating_add(1),
                }));
            }
            self.phase = Phase::MetaStatusObserved;
            return Ok(Ok(Progress::Pending {
                work: work.saturating_add(1),
            }));
        }
        if matches!(self.phase, Phase::Prepared | Phase::MetaStatusObserved) {
            // An owned invocation incident is terminal, so it cannot replay.
            self.phase = Phase::Complete;
            let outcome = invoke_selected_tracer_callback(
                callbacks,
                SelectedTracerCallbackOperation::Enabled,
                environment,
                enabled,
            )?;
            let is_remove = match &outcome {
                NifCallOutcome::Return(value) => {
                    value.atom().map_or(true, |a| a.as_str() == "remove")
                }
                _ => true,
            };
            let deliver = matches!(&outcome, NifCallOutcome::Return(value)
                if value.atom().is_some_and(|atom| atom.as_str() == "trace"));
            self.enabled_result = Some(outcome);
            if is_executing_on_tracee && is_remove {
                if let Some(tracee_pid) = tracee_pid.as_ref() {
                    let session_id = self
                        .session_id
                        .unwrap_or(dreamvm_trace::registry::SESSION_DEFAULT);
                    environment.remove_selected_process_tracer_on_status(session_id, tracee_pid);
                    if self.meta_probe {
                        self.meta_decision = Some(SelectedMetaTraceProbeDecision::Remove);
                    }
                    return Ok(Ok(Progress::Complete {
                        work: work.saturating_add(1),
                    }));
                }
            }
            if !deliver {
                if self.meta_probe {
                    self.meta_decision = Some(SelectedMetaTraceProbeDecision::Discard);
                }
                return Ok(Ok(Progress::Complete {
                    work: work.saturating_add(1),
                }));
            }
            if self.meta_probe {
                self.meta_decision = Some(SelectedMetaTraceProbeDecision::Accepted);
                self.phase = Phase::MetaProbeAccepted;
                return Ok(Ok(Progress::Complete {
                    work: work.saturating_add(1),
                }));
            }
            self.phase = Phase::Enabled;
            return Ok(Ok(Progress::Pending {
                work: work.saturating_add(1),
            }));
        }
        self.phase = Phase::Complete;
        self.trace_result = Some(invoke_selected_tracer_callback(
            callbacks,
            SelectedTracerCallbackOperation::Trace,
            environment,
            trace,
        )?);
        Ok(Ok(Progress::Complete {
            work: work.saturating_add(1),
        }))
    }

    /// Retire callback output and sources before releasing their loaded cohort.
    pub(crate) fn retire(self) -> std::thread::Result<()> {
        let Self {
            session_id: _,
            module,
            documents,
            callbacks,
            status_result,
            meta_probe: _,
            meta_row: _,
            meta_decision: _,
            enabled_result,
            trace_result,
            phase: _,
        } = self;
        let mut first = None;
        for result in [
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(trace_result))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(enabled_result))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(status_result))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(documents))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(module))),
            callbacks.map_or(Ok(()), SelectedTracerCallbacks::retire),
        ] {
            if let Err(incident) = result {
                if first.is_none() {
                    first = Some(incident);
                } else {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
        }
        first.map_or(Ok(()), Err)
    }
}

impl dreamvm_bif_traits::SelectedMetaTraceCallbackOwner for SelectedTracerEvent {
    fn emit_trace(
        &mut self,
        environment: &mut dyn NifResourceCallbackEnv,
        arguments: &[Arc<dreamvm_bif_traits::NifCallTermDocument>; 5],
    ) -> dreamvm_bif_traits::SelectedTracerCallbackResult {
        if !matches!(self.phase, Phase::MetaProbeAccepted) {
            return Ok(Err(
                dreamvm_bif_traits::SelectedTraceAdmissionFailure::InvalidArguments,
            ));
        }
        if !self
            .callbacks
            .as_ref()
            .expect("accepted meta probe pins its cohort")
            .belongs_to_vm(&environment.resource_identity_domain())
        {
            return Ok(Err(
                dreamvm_bif_traits::SelectedTraceAdmissionFailure::ForeignVm,
            ));
        }
        // The accepted probes retain this one exact callback/resource cohort.
        // Mark the effect terminal before entering foreign code.
        self.phase = Phase::Complete;
        invoke_selected_tracer_callback(
            self.callbacks
                .as_ref()
                .expect("accepted meta probe pins its cohort"),
            SelectedTracerCallbackOperation::Trace,
            environment,
            arguments,
        )
        .map(Ok)
    }

    fn retire(self: Box<Self>) -> std::thread::Result<()> {
        SelectedTracerEvent::retire(*self)
    }
}
