//! Current-generation qualification for selected custom tracer callbacks.
//!
//! This precursor does not invoke callbacks or publish trace associations.
//! A retained cohort pins its admitted code and resources, but does not prevent
//! replacement. Effect admission must separately serialize current-code
//! revalidation with its target transaction.

#![allow(
    dead_code,
    reason = "the exact callback qualifier awaits its selected tracer consumer"
)]

use dreamvm_bif_erlang::{BifTable, ProcessBifTable};
use dreamvm_code_server::{CallableGenerationLease, CodeServer};
use dreamvm_process::process_bif::SelectedRustlerCall;
use dreamvm_resources::LoadedResourceCallCapability;
use dreamvm_term::VmIdentityDomain;
use erly_symbols::Atom;

/// One callback cohort, never a persistent module-keyed cache.
pub(crate) struct SelectedTracerCallbacks {
    generation: CallableGenerationLease,
    pub(crate) resources: LoadedResourceCallCapability,
    pub(crate) enabled: SelectedRustlerCall,
    pub(crate) trace: SelectedRustlerCall,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SelectedTracerQualificationFailure {
    Unregistered,
    Unloaded,
    ForeignVm,
}

impl SelectedTracerCallbacks {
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
    use SelectedTracerQualificationFailure as Failure;
    let interception = dreamvm_code_server::nif_interception::module_interception(module.as_str())
        .ok_or(Failure::Unregistered)?;
    let generation = code.admit_current_module(module).ok_or(Failure::Unloaded)?;
    if !generation.module().belongs_to_vm(vm) {
        return Err(Failure::ForeignVm);
    }
    let select = |function: &str, arity: u32| {
        if !generation
            .module()
            .nif_descriptors()
            .iter()
            .any(|descriptor| {
                descriptor.name().atom().as_str() == function && descriptor.arity() == arity
            })
        {
            return Err(Failure::Unregistered);
        }
        let bif = bifs
            .lookup_nif_intercept(module.as_str(), function, arity)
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
    let enabled = select("enabled", 3)?;
    let trace = select("trace", 5)?;
    let resources = code
        .module_nif_resources(generation.module())
        .ok_or(Failure::Unloaded)?;
    Ok(SelectedTracerCallbacks {
        generation,
        resources: LoadedResourceCallCapability::new(interception.module, resources, vm.clone()),
        enabled,
        trace,
    })
}

pub(crate) enum SelectedTracerCallbackOperation {
    Enabled,
    Trace,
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
