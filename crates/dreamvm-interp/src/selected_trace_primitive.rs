//! Canonical BIF invocation for selected TRACE expression primitives.
//!
//! The caller retains and inventories the argument seats and owns settlement
//! of the returned terminal. Invocation never owns an interpreter or advances
//! its instruction pointer.

use crate::ProcessWord;
use crate::{
    BifArgs, LatencyPolicy, NativeCall, NativeCallBrand, ResidentStatelessBifCallBackend,
    ResidentStatelessBifInvocation, ResidentStatelessBifTermBackend,
    SelectedCallTraceEmissionFailure, SelectedNativeOutcome, TermScope,
};

/// Invoke one admitted TRACE primitive through the canonical BIF table.
///
/// Argument seats must remain in their original process root inventory until
/// the caller settles the returned terminal. `invoked` belongs to that same
/// pending primitive and prevents callback replay across settlement retries.
/// This function preserves the caller's instruction and continuation state.
///
/// # Errors
///
/// Returns the existing trace refusal if table lookup, argument access or
/// native terminal extraction fails. A dispatched callback remains invoked
/// even when terminal extraction refuses.
#[doc(hidden)]
pub fn invoke_selected_trace_primitive(
    opcode: dreamvm_ets::SelectedTraceCallOpcode,
    arguments: &[ProcessWord],
    invoked: &mut bool,
    fcalls: &mut i32,
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    table: &dreamvm_bif_erlang::BifTable,
) -> Result<Option<ResidentStatelessBifInvocation>, SelectedCallTraceEmissionFailure> {
    if *invoked {
        return Ok(None);
    }
    let bif = table
        .lookup(
            "erlang",
            opcode.operator_name(),
            u32::try_from(arguments.len())
                .map_err(|_| SelectedCallTraceEmissionFailure::ProgramGeneration)?,
        )
        .ok_or(SelectedCallTraceEmissionFailure::ProgramGeneration)?;
    let backend = ResidentStatelessBifTermBackend {
        arguments,
        scope: std::cell::RefCell::new(scope),
    };
    let brand = NativeCallBrand::new();
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
    let raw_cost = table
        .reduction_cost(bif, args)
        .map_err(|_| SelectedCallTraceEmissionFailure::Publication)?;
    let scaled = raw_cost
        .saturating_mul(LatencyPolicy::COST_MULTIPLIER_NUMERATOR)
        .checked_div(LatencyPolicy::COST_MULTIPLIER_DENOMINATOR)
        .unwrap_or(0)
        .min(i32::MAX as u32) as i32;
    *fcalls = fcalls.saturating_sub(scaled);
    *invoked = true;
    let mut call_backend = ResidentStatelessBifCallBackend::new(true);
    let mut call = NativeCall::from_backend(&brand, &mut call_backend);
    let dispatch = table.dispatch(bif, &mut call, args);
    let extra = call
        .take_extra_reductions()
        .saturating_mul(LatencyPolicy::COST_MULTIPLIER_NUMERATOR)
        .checked_div(LatencyPolicy::COST_MULTIPLIER_DENOMINATOR)
        .unwrap_or(0)
        .min(i32::MAX as u32) as i32;
    *fcalls = fcalls.saturating_sub(extra);
    let asynchronous = match dispatch {
        Ok(SelectedNativeOutcome::Return(_) | SelectedNativeOutcome::Except(_)) => None,
        Ok(SelectedNativeOutcome::YieldingBifStart(start)) => {
            Some(ResidentStatelessBifInvocation::Yielding(start))
        }
        Ok(SelectedNativeOutcome::TrapFuture(future)) => {
            Some(ResidentStatelessBifInvocation::Trap(future))
        }
        _ => return Err(SelectedCallTraceEmissionFailure::Publication),
    };
    // End the callback's exclusive backend borrow before terminal extraction.
    #[allow(clippy::drop_non_drop)]
    drop(call);
    Ok(Some(match asynchronous {
        Some(invocation) => invocation,
        None => ResidentStatelessBifInvocation::Synchronous {
            terminal: call_backend
                .terminal
                .take()
                .ok_or(SelectedCallTraceEmissionFailure::Publication)?,
            retained_pins: call_backend.retained_pins,
        },
    }))
}

/// Bind the original TRACE action parser to an already inventoried argument bank.
/// The caller qualifies the exact program session and retains every argument
/// until the returned start binds to that same bank's yielding root slab.
///
/// # Errors
/// Returns the original action argument or program-generation rejection.
#[doc(hidden)]
pub fn start_selected_trace_action(
    arguments: &[ProcessWord],
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    vm: &dreamvm_bif_erlang::VmRegistries,
    session: (u64, u64),
    caller: &dreamvm_term::Pid,
    action: dreamvm_bif_erlang::trace::SelectedMatchTraceAction,
) -> Result<dreamvm_error::YieldingBifStart, dreamvm_bif_traits::ExceptionSpec> {
    let backend = ResidentStatelessBifTermBackend {
        arguments,
        scope: std::cell::RefCell::new(scope),
    };
    let brand = NativeCallBrand::new();
    let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
    dreamvm_bif_erlang::trace::selected_match_trace_start(
        vm, session.0, session.1, caller, action, args,
    )
}
