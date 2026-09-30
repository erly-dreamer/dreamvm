//! Read the running VM's module visibility without loading code.
//!
//! `erlang:module_loaded(Module)` reports callable current code.
//! `erlang:loaded()` enumerates names with current or old code, including
//! native preloaded modules. A module can remain in that list after its
//! current code is deleted. `erlang:check_old_code(Module)` reports whether
//! its old generation remains logically visible.
//!
//! Module predicates require an atom and raise `badarg` for other values.
//! These queries retain no module generation and do not load code.

use dreamvm_bif_traits::{
    BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection, NativeOutcome,
};
use dreamvm_process::ProcessBifContext;
use dreamvm_process::process_bif::{
    SelectedCodeVisibilityQuery as Query, SelectedCodeVisibilitySnapshot as Snapshot,
};
use dreamvm_term::RegionSetTermBuildRejection;

#[derive(Clone, Copy)]
enum VisibilityKind {
    ModuleLoaded,
    Loaded,
    CheckOldCode,
}

fn visibility_call<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &ProcessBifContext<'_>,
    kind: VisibilityKind,
) -> NativeOutcome<'call> {
    let query = match kind {
        VisibilityKind::Loaded => Ok(Query::Loaded),
        VisibilityKind::ModuleLoaded | VisibilityKind::CheckOldCode => args
            .with_term_ref(0, |value| value.as_atom())
            .map_err(|_| ExceptionSpec::RustPanic)
            .and_then(|result| {
                result.map_err(|rejection| match rejection {
                    dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
                        ExceptionSpec::SystemLimit
                    }
                    _ => ExceptionSpec::RustPanic,
                })
            })
            .and_then(|module| module.ok_or(ExceptionSpec::Badarg))
            .map(|module| match kind {
                VisibilityKind::ModuleLoaded => Query::ModuleLoaded(module),
                VisibilityKind::CheckOldCode => Query::CheckOldCode(module),
                VisibilityKind::Loaded => unreachable!("loaded has no module argument"),
            }),
    };
    let snapshot = query.and_then(|query| process.code_visibility(query));
    let snapshot = match snapshot {
        Ok(snapshot) => snapshot,
        Err(spec) => {
            return call
                .raise(spec)
                .expect("visibility retains its exception seat");
        }
    };
    let result = match (kind, snapshot) {
        (VisibilityKind::ModuleLoaded | VisibilityKind::CheckOldCode, Snapshot::Boolean(value)) => {
            call.return_atom(
                args,
                erly_symbols::Atom::known(if value { "true" } else { "false" }),
            )
        }
        (VisibilityKind::Loaded, Snapshot::Modules(names)) => {
            call.return_built(args, &[], move |builder| {
                let mut result = builder.nil()?;
                for name in names.into_iter().rev() {
                    let name = builder.atom(name)?;
                    result = builder.cons(name, result)?;
                }
                builder.select(result)
            })
        }
        _ => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("visibility rejects a mismatched snapshot");
        }
    };
    result.unwrap_or_else(|rejection| {
        let spec = match rejection {
            NativeCallInstallRejection::Allocation
            | NativeCallInstallRejection::Build(
                RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
            ) => ExceptionSpec::SystemLimit,
            _ => ExceptionSpec::RustPanic,
        };
        call.raise(spec)
            .expect("visibility build refusal preserves its exception seat")
    })
}

/// Report whether the named module has callable current code.
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "module_loaded",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_module_loaded_1_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    visibility_call(call, args, process, VisibilityKind::ModuleLoaded)
}

/// Enumerate canonical module names with visible current or old code.
///
/// Ordering is unspecified. Each name appears once; native preloaded modules
/// remain included. A pending load alone does not make its module visible.
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "loaded",
    arity = 0,
    cost = 1,
    wants_process = true
)]
pub fn bif_loaded_0_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    visibility_call(call, args, process, VisibilityKind::Loaded)
}

/// Report whether the named module retains logically visible old code.
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "check_old_code",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_check_old_code_1_selected<'call>(
    _caller: &dreamvm_term::Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    visibility_call(call, args, process, VisibilityKind::CheckOldCode)
}
