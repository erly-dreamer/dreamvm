//! Current-generation qualification for selected custom tracer callbacks.
//!
//! Admission retains one code permission across caller and target ownership.
//! Ordinary events independently select and pin their current loaded callbacks.

use dreamvm_bif_erlang::{BifTable, ProcessBifTable};
use dreamvm_bif_traits::{
    SelectedTraceAdmissionCohort, SelectedTraceAdmissionFailure, SelectedTracePublicationResult,
    SelectedTracerCallbackOperation, SelectedTracerCallbackResult,
};
use dreamvm_code_server::{
    CallableGenerationLease, CodePermission, CodePermissionAdmission, CodePermissionPurpose,
    CodePermissionRetry, CodeServer,
};
use dreamvm_process::process_bif::SelectedRustlerCall;
use dreamvm_resources::LoadedResourceCallCapability;
use dreamvm_term::VmIdentityDomain;
use erly_symbols::Atom;
use std::sync::{Arc, Mutex};

/// One callback cohort, never a persistent module-keyed cache.
pub(crate) struct SelectedTracerCallbacks {
    generation: CallableGenerationLease,
    pub(crate) resources: LoadedResourceCallCapability,
    pub(crate) status: SelectedRustlerCall,
    pub(crate) enabled: SelectedRustlerCall,
    pub(crate) trace: SelectedRustlerCall,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SelectedTracerQualificationFailure {
    Closed,
    Unregistered,
    Unloaded,
    ForeignVm,
}

/// One source-free transaction, shared only across its caller and target work.
pub(crate) struct SelectedTracerAdmission {
    module: Option<Atom>,
    vm: VmIdentityDomain,
    code: Arc<Mutex<CodeServer>>,
    permission: Arc<CodePermission>,
    callbacks: Option<SelectedTracerCallbacks>,
    bifs: Arc<BifTable>,
    process_bifs: Arc<ProcessBifTable>,
}

pub(crate) enum SelectedTracerAdmissionProgress {
    Busy(CodePermissionRetry),
    Rejected,
    Admitted(Arc<SelectedTracerAdmission>),
}

/// Acquire one tracer transaction before parsing or selecting a callback module.
/// Busy admission leaves every parser, State and target source with its caller.
pub(crate) fn admit_selected_trace_transaction(
    code: &Arc<Mutex<CodeServer>>,
    bifs: &Arc<BifTable>,
    process_bifs: &Arc<ProcessBifTable>,
    vm: &VmIdentityDomain,
) -> std::thread::Result<SelectedTracerAdmissionProgress> {
    let admission = {
        let registry = code
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !registry.vm_identity_domain().same_vm(vm) {
            return Ok(SelectedTracerAdmissionProgress::Rejected);
        }
        registry.try_code_permission(CodePermissionPurpose::TracerAdmission)
    };
    Ok(match admission {
        CodePermissionAdmission::Closed => SelectedTracerAdmissionProgress::Rejected,
        CodePermissionAdmission::Busy(retry) => SelectedTracerAdmissionProgress::Busy(retry),
        CodePermissionAdmission::Acquired(permission) => {
            SelectedTracerAdmissionProgress::Admitted(Arc::new(SelectedTracerAdmission {
                module: None,
                vm: vm.clone(),
                code: Arc::clone(code),
                permission: Arc::new(permission),
                callbacks: None,
                bifs: Arc::clone(bifs),
                process_bifs: Arc::clone(process_bifs),
            }))
        }
    })
}

impl SelectedTracerAdmission {
    /// Replace a repeated module option within the same admitted transaction.
    /// The existing exclusion remains owned while both callback cohorts retire
    /// or transfer. This is parser-local ownership, not a module callback cache.
    pub(crate) fn qualify_next_module(
        &self,
        bifs: &BifTable,
        process_bifs: &ProcessBifTable,
        module: &Atom,
    ) -> Result<Arc<Self>, SelectedTracerQualificationFailure> {
        let callbacks = {
            let code = self
                .code
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if code.is_closed() || !code.owns_code_permission(&self.permission) {
                return Err(SelectedTracerQualificationFailure::Closed);
            }
            if module.as_str() == "erl_tracer" {
                None
            } else {
                Some(qualify_selected_tracer_callbacks(
                    &code,
                    bifs,
                    process_bifs,
                    module,
                    &self.vm,
                )?)
            }
        };
        Ok(Arc::new(Self {
            module: callbacks.as_ref().map(|_| module.clone()),
            vm: self.vm.clone(),
            code: Arc::clone(&self.code),
            permission: Arc::clone(&self.permission),
            callbacks,
            bifs: Arc::clone(&self.bifs),
            process_bifs: Arc::clone(&self.process_bifs),
        }))
    }

    fn qualify_current(&self, code: &CodeServer) -> Result<(), SelectedTraceAdmissionFailure> {
        if code.is_closed() {
            return Err(SelectedTraceAdmissionFailure::Closed);
        }
        if !code.owns_code_permission(&self.permission)
            || self.permission.purpose() != CodePermissionPurpose::TracerAdmission
        {
            return Err(SelectedTraceAdmissionFailure::StaleGeneration);
        }
        match (&self.callbacks, &self.module) {
            (Some(callbacks), Some(module)) if callbacks.is_current(code, module) => Ok(()),
            (None, None) => Ok(()),
            _ => Err(SelectedTraceAdmissionFailure::StaleGeneration),
        }
    }
}

impl SelectedTraceAdmissionCohort for SelectedTracerAdmission {
    fn module(&self) -> Option<&Atom> {
        self.module.as_ref()
    }

    fn qualify_old_module(
        &self,
        module: &Atom,
    ) -> Result<Option<Arc<dyn SelectedTraceAdmissionCohort>>, SelectedTraceAdmissionFailure> {
        match self.qualify_next_module(&self.bifs, &self.process_bifs, module) {
            Ok(admission) => Ok(Some(admission)),
            Err(
                SelectedTracerQualificationFailure::Unregistered
                | SelectedTracerQualificationFailure::Unloaded,
            ) => Ok(None),
            Err(SelectedTracerQualificationFailure::Closed) => {
                Err(SelectedTraceAdmissionFailure::Closed)
            }
            Err(SelectedTracerQualificationFailure::ForeignVm) => {
                Err(SelectedTraceAdmissionFailure::ForeignVm)
            }
        }
    }

    fn retire(self: Arc<Self>) -> std::thread::Result<()> {
        let Some(admission) = Arc::into_inner(self) else {
            return Ok(());
        };
        let Self {
            module,
            vm,
            code,
            permission,
            callbacks,
            bifs,
            process_bifs,
        } = admission;
        let (generation, resources) = callbacks.map_or((None, None), |callbacks| {
            (Some(callbacks.generation), Some(callbacks.resources))
        });
        let mut first = None;
        for result in [
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(resources))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(generation))),
            Arc::into_inner(permission).map_or(Ok(()), CodePermission::release),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(module))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(vm))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(code))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(bifs))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(process_bifs))),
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

    fn invoke(
        &self,
        operation: SelectedTracerCallbackOperation,
        environment: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
        arguments: &[Arc<dreamvm_bif_traits::NifCallTermDocument>],
    ) -> SelectedTracerCallbackResult {
        if !self.vm.same_vm(&environment.resource_identity_domain()) {
            return Ok(Err(SelectedTraceAdmissionFailure::ForeignVm));
        }
        let Some(callbacks) = self.callbacks.as_ref() else {
            return Ok(Err(SelectedTraceAdmissionFailure::StaleGeneration));
        };
        let arity = match operation {
            SelectedTracerCallbackOperation::Enabled => callbacks.enabled.arity,
            SelectedTracerCallbackOperation::Trace => callbacks.trace.arity,
        };
        if usize::try_from(arity).ok() != Some(arguments.len()) {
            return Ok(Err(SelectedTraceAdmissionFailure::InvalidArguments));
        }
        {
            let code = self
                .code
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Err(reason) = self.qualify_current(&code) {
                return Ok(Err(reason));
            }
        }
        // The owned permission spans this out-of-lock call. Canonical writers
        // must honor it before producer activation; a lease alone is insufficient.
        invoke_selected_tracer_callback(callbacks, operation, environment, arguments).map(Ok)
    }

    fn with_publication_permission(
        &self,
        vm: &VmIdentityDomain,
        publication: &mut dyn FnMut(),
    ) -> SelectedTracePublicationResult {
        if !self.vm.same_vm(vm) {
            return Ok(Err(SelectedTraceAdmissionFailure::ForeignVm));
        }
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let code = self
                .code
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.qualify_current(&code)?;
            publication();
            Ok(())
        }))
    }
}

impl SelectedTracerCallbacks {
    /// Qualify the pinned cohort without selecting a newer callback generation.
    pub(crate) fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.generation.module().belongs_to_vm(vm)
    }

    /// Release the event's loaded resource and generation owners outside guards.
    pub(crate) fn retire(self) -> std::thread::Result<()> {
        let Self {
            generation,
            resources,
            status: _,
            enabled: _,
            trace: _,
        } = self;
        let resources = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(resources)));
        let generation =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(generation)));
        match (resources, generation) {
            (Err(first), Err(later)) => {
                crate::host_attachment::retire_panic_contained(later);
                Err(first)
            }
            (Err(first), Ok(())) | (Ok(()), Err(first)) => Err(first),
            (Ok(()), Ok(())) => Ok(()),
        }
    }

    /// Check current code while the caller still holds the code-server lock.
    /// A successful check grants no guarantee after that lock is released.
    pub(crate) fn is_current(&self, code: &CodeServer, module: &Atom) -> bool {
        code.current_module(module)
            .is_some_and(|current| std::ptr::eq(current, self.generation.module()))
    }
}

/// Select mandatory OTP tracer NIFs from the same loaded module generation.
/// The caller lends the code server under its canonical registry lock; returned
/// handles are retired outside that lock. Missing declarations and uncommitted
/// loads stay distinct from a foreign VM qualification failure.
pub(crate) fn qualify_selected_tracer_callbacks(
    code: &CodeServer,
    bifs: &BifTable,
    process_bifs: &ProcessBifTable,
    module: &Atom,
    vm: &VmIdentityDomain,
) -> Result<SelectedTracerCallbacks, SelectedTracerQualificationFailure> {
    qualify_selected_tracer_callback_family(code, bifs, process_bifs, module, vm, None)
}

/// Prefer declared event-specific callbacks, as OTP's tracer template does.
/// Admission still requires both mandatory callbacks from this generation.
pub(crate) fn qualify_selected_tracer_callback_family(
    code: &CodeServer,
    bifs: &BifTable,
    process_bifs: &ProcessBifTable,
    module: &Atom,
    vm: &VmIdentityDomain,
    family: Option<(&str, &str)>,
) -> Result<SelectedTracerCallbacks, SelectedTracerQualificationFailure> {
    use SelectedTracerQualificationFailure as Failure;
    let interception = dreamvm_code_server::nif_interception::module_interception(module.as_str())
        .ok_or(Failure::Unregistered)?;
    let generation = code.admit_current_module(module).ok_or(Failure::Unloaded)?;
    if !generation.module().belongs_to_vm(vm) {
        return Err(Failure::ForeignVm);
    }
    let qualify =
        |descriptor: &dreamvm_code_server::ActivatedNifDescriptor, function: &str, arity: u32| {
            let bif = dreamvm_ir::BifResolver::resolve_nif_intercept(
                bifs,
                module,
                descriptor.name().atom(),
                arity,
            )
            .ok_or(Failure::Unregistered)?;
            let index = bifs.process_bif_index(bif).ok_or(Failure::Unregistered)?;
            let entry = process_bifs
                .entry_view(index)
                .ok_or(Failure::Unregistered)?;
            if entry.module != module.as_str()
                || entry.function != function
                || entry.arity != arity
                || entry.native_impl != interception.native_impl
                || entry.cost_metadata.authoring_surface
                    != dreamvm_bif_traits::NativeAuthoringSurface::Rustler
            {
                return Err(Failure::Unregistered);
            }
            let callback = process_bifs
                .rustler_call(index)
                .ok_or(Failure::Unregistered)?;
            if callback.arity != arity {
                return Err(Failure::Unregistered);
            }
            Ok(callback)
        };
    let select = |function: &str, arity: u32| {
        let descriptor = generation
            .module()
            .nif_descriptors()
            .iter()
            .find(|descriptor| {
                descriptor.name().atom().as_str() == function && descriptor.arity() == arity
            })
            .ok_or(Failure::Unregistered)?;
        qualify(descriptor, function, arity)
    };
    let status = select("enabled", 3)?;
    let mut enabled = status;
    let mut trace = select("trace", 5)?;
    if let Some((enabled_name, trace_name)) = family {
        // A missing optional declaration falls back independently. A declared
        // callback must qualify against the same canonical registration rows.
        let find = |function: &str, arity: u32| {
            generation
                .module()
                .nif_descriptors()
                .iter()
                .find(|descriptor| {
                    descriptor.name().atom().as_str() == function && descriptor.arity() == arity
                })
        };
        if let Some(descriptor) = find(enabled_name, 3) {
            enabled = qualify(descriptor, enabled_name, 3)?;
        }
        if let Some(descriptor) = find(trace_name, 5) {
            trace = qualify(descriptor, trace_name, 5)?;
        }
    }
    let resources = code
        .module_nif_resources(generation.module())
        .ok_or(Failure::Unloaded)?;
    Ok(SelectedTracerCallbacks {
        generation,
        resources: LoadedResourceCallCapability::new(interception.module, resources, vm.clone()),
        status,
        enabled,
        trace,
    })
}

/// Invoke one qualified callback outside code, trace, and resident guards.
/// Cleanup panic ownership is returned to the caller for contained retirement.
/// This helper performs no callback scheduling or association publication.
pub(crate) fn invoke_selected_tracer_callback(
    callbacks: &SelectedTracerCallbacks,
    operation: SelectedTracerCallbackOperation,
    environment: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
    arguments: &[std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>],
) -> std::thread::Result<dreamvm_bif_traits::NifCallOutcome> {
    let callback = match operation {
        SelectedTracerCallbackOperation::Enabled => callbacks.enabled,
        SelectedTracerCallbackOperation::Trace => callbacks.trace,
    };
    invoke_selected_tracer_call(callbacks, callback, environment, arguments)
}

pub(crate) fn invoke_selected_tracer_status(
    callbacks: &SelectedTracerCallbacks,
    environment: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
    arguments: &[std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>; 3],
) -> std::thread::Result<dreamvm_bif_traits::NifCallOutcome> {
    invoke_selected_tracer_call(callbacks, callbacks.status, environment, arguments)
}

fn invoke_selected_tracer_call(
    callbacks: &SelectedTracerCallbacks,
    callback: SelectedRustlerCall,
    environment: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
    arguments: &[std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>],
) -> std::thread::Result<dreamvm_bif_traits::NifCallOutcome> {
    let mut environment = dreamvm_bif_traits::ProcessIndependentNifEnv::new(environment);
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        dreamvm_resources::with_loaded_resource_call(Some(callbacks.resources.clone()), || {
            (callback.callback)(
                &mut environment,
                &mut ProcessIndependentTimeslice,
                arguments,
            )
        })
    }))
}

struct ProcessIndependentTimeslice;

impl dreamvm_resources::NativeLoadTimeslice for ProcessIndependentTimeslice {
    fn consume_timeslice(&mut self, _percent: i32) -> bool {
        // OTP's enif_consume_timeslice requires a process-bound environment.
        // Keep the existing shim callback refusal instead of charging a tracee.
        panic!("Rustler process-independent environments have no caller timeslice")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_process::SpawnOpts;
    use erly_etf::Term;

    fn activate(
        scheduler: &mut Scheduler,
        name: &str,
    ) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse committed custom tracer dependency");
        let module = dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
            .expect("lower committed custom tracer dependency");
        scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate exact custom tracer module owner")
    }

    fn run_module_entry(
        scheduler: &mut Scheduler,
        module: Arc<dreamvm_code_server::ActivatedExecutionModule>,
        function: &str,
    ) -> Term {
        let function = scheduler
            .atom_table()
            .intern(function)
            .expect("intern real entry");
        let entry = scheduler.spawn_activated_module(
            module,
            EntryPoint {
                function,
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        for _ in 0..100_000 {
            match scheduler.run_one() {
                RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                    return dreamvm_etf::owned_to_etf(value).expect("project real tracer result");
                }
                RunResult::Exception(pid, err) if pid == entry => {
                    panic!("test entry failed: {err:?}");
                }
                _ => {}
            }
        }
        panic!("test entry did not finish within 100,000 steps");
    }

    #[test]
    fn custom_tracer_callback_family_qualification_and_fallback() {
        let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
        let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
        let _ = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut scheduler =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        for name in ["otp/erlang", "otp/erts_internal", "otp/lists"] {
            activate(&mut scheduler, name);
        }
        let native = activate(&mut scheduler, "Elixir.PortedNif.Native");
        let native_atom = scheduler
            .atom_table()
            .intern("Elixir.PortedNif.Native")
            .expect("intern native module name");

        // 1. Unregistered module fails qualification
        let unknown = scheduler
            .atom_table()
            .intern("unknown_tracer_module")
            .expect("intern unknown module");
        let err = qualify_selected_tracer_callback_family(
            &scheduler.code_server(),
            scheduler.arc_environment().bifs.bif_table.as_ref(),
            &scheduler.arc_environment().bifs.process_bif_table,
            unknown.atom(),
            scheduler.vm_identity_domain(),
            Some(("enabled_call", "trace_call")),
        );
        assert!(matches!(
            err,
            Err(SelectedTracerQualificationFailure::Unregistered)
        ));

        // 2. Before NIF load: module is loaded but NIF resources are not registered
        let err_unloaded = qualify_selected_tracer_callback_family(
            &scheduler.code_server(),
            scheduler.arc_environment().bifs.bif_table.as_ref(),
            &scheduler.arc_environment().bifs.process_bif_table,
            native_atom.atom(),
            scheduler.vm_identity_domain(),
            Some(("enabled_call", "trace_call")),
        );
        assert!(matches!(
            err_unloaded,
            Err(SelectedTracerQualificationFailure::Unloaded)
        ));

        // 3. Load NIF resources
        assert!(matches!(
            run_module_entry(&mut scheduler, Arc::clone(&native), "load"),
            Term::Atom(ref atom) if atom.as_str() == "ok"
        ));

        // 4. Qualify optional send callback family: ("enabled_send", "trace_send")
        // Elixir.PortedNif.Native declares both enabled_send/3 and trace_send/5.
        let send_callbacks = qualify_selected_tracer_callback_family(
            &scheduler.code_server(),
            scheduler.arc_environment().bifs.bif_table.as_ref(),
            &scheduler.arc_environment().bifs.process_bif_table,
            native_atom.atom(),
            scheduler.vm_identity_domain(),
            Some(("enabled_send", "trace_send")),
        )
        .expect("qualify send callback family");
        assert_eq!(send_callbacks.status.arity, 3);
        assert_eq!(send_callbacks.enabled.arity, 3);
        assert_eq!(send_callbacks.trace.arity, 5);

        // 5. Qualify optional call callback family: ("enabled_call", "trace_call")
        // Elixir.PortedNif.Native declares enabled/3 and trace/5, but not enabled_call/3
        // or trace_call/5. DREAM independently falls back to enabled/3 and trace/5.
        let call_callbacks = qualify_selected_tracer_callback_family(
            &scheduler.code_server(),
            scheduler.arc_environment().bifs.bif_table.as_ref(),
            &scheduler.arc_environment().bifs.process_bif_table,
            native_atom.atom(),
            scheduler.vm_identity_domain(),
            Some(("enabled_call", "trace_call")),
        )
        .expect("qualify call callback family with fallback");
        assert_eq!(call_callbacks.status.arity, 3);
        assert_eq!(call_callbacks.enabled.arity, 3);
        assert_eq!(call_callbacks.trace.arity, 5);

        // 6. Mandatory qualification without event-specific family
        let mandatory = qualify_selected_tracer_callback_family(
            &scheduler.code_server(),
            scheduler.arc_environment().bifs.bif_table.as_ref(),
            &scheduler.arc_environment().bifs.process_bif_table,
            native_atom.atom(),
            scheduler.vm_identity_domain(),
            None,
        )
        .expect("qualify mandatory callbacks");
        assert_eq!(mandatory.status.arity, 3);
        assert_eq!(mandatory.enabled.arity, 3);
        assert_eq!(mandatory.trace.arity, 5);
    }
}
