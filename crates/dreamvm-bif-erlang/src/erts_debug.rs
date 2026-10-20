//! `erts_debug:*` BIFs: debug and inspection surface.
//!
//! # Coverage
//!
//! `flat_size/1` counts copied logical BEAM words, including repeated graph
//! edges and literals. HAMT container geometry follows the current VM
//! representation and binary shells retain their storage provenance.
//! `size_shared/1` counts unique logical BEAM words, counting shared subterms
//! once and excluding literals.
//! `same/2` compares exact tagged-word identity under the process's lexical
//! resident authority. Internal-state queries expose the supported emulator
//! test capabilities; unavailable keys raise `badarg` with the diagnostic
//! gate permanently available. Other debug operations raise `error:undef`.

use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};

use erly_symbols::Atom;

/// Count words in a flat copy, including repeated children and literals.
///
/// This observes the borrowed value without copying it. The count uses
/// logical BEAM word units, not Rust or process-heap allocation bytes.
/// Container geometry can depend on the VM representation and history.
#[dreamvm_bif_macro::bif(module = "erts_debug", name = "flat_size", arity = 1, cost = 0)]
pub fn bif_erts_debug_flat_size_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let words = match args.with_term_ref(0, |value| {
        value.with_joined(|value| value.flat_copy_words())
    }) {
        Ok(Ok(words)) => words,
        Ok(Err(error)) => {
            return call
                .raise(crate::arith::selected_projection_exception(error))
                .expect("a rejected copied-size projection retains its exception terminal");
        }
        Err(error) => {
            return call
                .raise(crate::arith::selected_access_exception(error))
                .expect("a rejected copied-size argument retains its exception terminal");
        }
    };
    call.return_built(args, &[], |builder| {
        let result = builder.unsigned_integer(words)?;
        builder.select(result)
    })
    .unwrap_or_else(|error| {
        call.raise(crate::arith::selected_install_exception(error))
            .expect("a rejected copied-size result retains its exception terminal")
    })
}

/// Count unique words used by a term, counting shared subterms once and excluding literals.
///
/// This observes the borrowed value without copying it. The count uses
/// logical BEAM word units, not Rust or process-heap allocation bytes.
#[dreamvm_bif_macro::bif(module = "erts_debug", name = "size_shared", arity = 1, cost = 0)]
pub fn bif_erts_debug_size_shared_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let words = match args.with_term_ref(0, |value| {
        value.with_joined(|value| value.shared_copy_words())
    }) {
        Ok(Ok(words)) => words,
        Ok(Err(error)) => {
            return call
                .raise(crate::arith::selected_projection_exception(error))
                .expect("a rejected shared-size projection retains its exception terminal");
        }
        Err(error) => {
            return call
                .raise(crate::arith::selected_access_exception(error))
                .expect("a rejected shared-size argument retains its exception terminal");
        }
    };
    call.return_built(args, &[], |builder| {
        let result = builder.unsigned_integer(words)?;
        builder.select(result)
    })
    .unwrap_or_else(|error| {
        call.raise(crate::arith::selected_install_exception(error))
            .expect("a rejected shared-size result retains its exception terminal")
    })
}

/// Compare exact resident word identity, as OTP's `BIF_ARG_1 == BIF_ARG_2`.
///
/// Both values remain borrowed under one process owner. Equal but separately
/// allocated compounds return false, while aliases and equal immediates
/// return true (`beam_debug.c::erts_debug_same_2`).

#[dreamvm_bif_macro::bif(module = "erts_debug", name = "same", arity = 2, cost = 1)]
pub fn bif_erts_debug_same_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let same = match args.with_term_ref_pair(0, 1, |left, right| left.same_tagged_word(right)) {
        Ok(Ok(same)) => same,
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected word comparison leaves an exception terminal");
        }
    };
    call.return_atom(args, Atom::known(if same { "true" } else { "false" }))
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("a rejected boolean return leaves an exception terminal")
        })
}

/// Read an emulator test capability.
///
/// `available_internal_state` returns `true`. `debugger_support` returns
/// whether the emulator was booted with or dynamically enabled debugger
/// support (`true` or `false`). Other keys raise `badarg`; unsupported keys
/// cannot promise an emulator barrier or process observation.
#[dreamvm_bif_macro::bif(
    module = "erts_debug",
    name = "get_internal_state",
    arity = 1,
    cost = 1
)]
pub fn bif_erts_debug_get_internal_state_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let key = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(atom))) => atom,
        Ok(Ok(None)) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("unsupported internal state retains its exception terminal");
        }
        Ok(Err(error)) => {
            return call
                .raise(crate::arith::selected_projection_exception(error))
                .expect("internal-state projection retains its exception terminal");
        }
        Err(error) => {
            return call
                .raise(crate::arith::selected_access_exception(error))
                .expect("internal-state access retains its exception terminal");
        }
    };
    let result = match key.as_str() {
        "available_internal_state" => "true",
        "debugger_support" => {
            let enabled =
                crate::vm_registries::with_current_or_fallback(|vm| vm.debugger_enabled());
            if enabled { "true" } else { "false" }
        }
        _ => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("unsupported internal state retains its exception terminal");
        }
    };
    call.return_atom(args, Atom::known(result))
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("internal-state return refusal retains its exception terminal")
        })
}

/// Set a supported emulator test capability.
///
/// Boolean `available_internal_state` requests return `true`, the previous
/// permanently available state. They do not disable diagnostic access.
/// `debugger_support` dynamically enables debugger support when passed `true`,
/// returning `ok`; any other value returns atom `badarg` (without raising an
/// exception), matching OTP.
/// `ets_force_trap` returns `notsup`, as an OTP build without force-trap
/// instrumentation does. Other keys raise `badarg` rather than claim an
/// unsupported synchronization effect.
#[dreamvm_bif_macro::bif(
    module = "erts_debug",
    name = "set_internal_state",
    arity = 2,
    cost = 1
)]
pub fn bif_erts_debug_set_internal_state_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let result = match args.with_term_ref_pair(0, 1, |key, value| {
        let key = key.as_atom()?;
        match key.as_ref().map(Atom::as_str) {
            Some("ets_force_trap") => Ok(Some("notsup")),
            Some("available_internal_state") => {
                let value = value.as_atom()?;
                Ok(value
                    .filter(|value| matches!(value.as_str(), "true" | "false"))
                    .map(|_| "true"))
            }
            Some("debugger_support") => {
                let is_true = match value.as_atom() {
                    Ok(Some(atom)) => atom.as_str() == "true",
                    _ => false,
                };
                if is_true {
                    crate::vm_registries::with_current_or_fallback(|vm| {
                        vm.set_debugger_enabled(true);
                    });
                    Ok(Some("ok"))
                } else {
                    Ok(Some("badarg"))
                }
            }
            _ => Ok(None),
        }
    }) {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => {
            return call
                .raise(crate::arith::selected_projection_exception(error))
                .expect("internal-state projection retains its exception terminal");
        }
        Err(error) => {
            return call
                .raise(crate::arith::selected_access_exception(error))
                .expect("internal-state access retains its exception terminal");
        }
    };
    let Some(result) = result else {
        return call
            .raise(ExceptionSpec::Badarg)
            .expect("unsupported internal state retains its exception terminal");
    };
    call.return_atom(args, Atom::known(result))
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("internal-state return refusal retains its exception terminal")
        })
}
