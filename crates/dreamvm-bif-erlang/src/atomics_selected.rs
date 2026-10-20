//! Selected atomics entry points over the resident argument and result owners.

use super::{AtomicsMode, AtomicsResource};
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, RegionSetIntegerSignMagnitude,
};
use dreamvm_term::RegionSetTermProjectionRejection;
use erly_symbols::Atom;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

fn ok_atom_ref() -> &'static Atom {
    static OK: OnceLock<Atom> = OnceLock::new();
    OK.get_or_init(|| Atom::known("ok"))
}

fn raise<'call>(call: &mut NativeCall<'call>, exception: ExceptionSpec) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("one atomics BIF installs at most one terminal")
}

fn projection_exception(rejection: RegionSetTermProjectionRejection) -> ExceptionSpec {
    match rejection {
        RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

fn access_exception(rejection: BifArgAccessRejection) -> ExceptionSpec {
    match rejection {
        BifArgAccessRejection::Projection(rejection) => projection_exception(rejection),
        _ => ExceptionSpec::RustPanic,
    }
}

fn install_exception(rejection: NativeCallInstallRejection) -> ExceptionSpec {
    match rejection {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            dreamvm_term::RegionSetTermBuildRejection::Allocation
            | dreamvm_term::RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

fn integer(
    args: BifArgs<'_>,
    index: usize,
) -> Result<RegionSetIntegerSignMagnitude, ExceptionSpec> {
    args.with_term_ref(index, |value| value.integer_sign_magnitude())
        .map_err(access_exception)?
        .map_err(projection_exception)
}

/// `atomics.erl` encodes options before calling this internal allocator.
/// OTP's C BIF reads only bit zero and accepts other nonnegative bits.
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "atomics_new", arity = 2, cost = 1)]
pub fn bif_erts_internal_atomics_new_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let size = match integer(args, 0) {
        Ok(RegionSetIntegerSignMagnitude::Nonnegative(size)) if size > 0 => size,
        Ok(RegionSetIntegerSignMagnitude::PositiveOverflow) => {
            return raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(_) => return raise(call, ExceptionSpec::Badarg),
        Err(exception) => return raise(call, exception),
    };
    let opts = match integer(args, 1) {
        Ok(RegionSetIntegerSignMagnitude::Nonnegative(opts)) => opts,
        Ok(_) => return raise(call, ExceptionSpec::Badarg),
        Err(exception) => return raise(call, exception),
    };
    let Ok(size) = usize::try_from(size) else {
        return raise(call, ExceptionSpec::SystemLimit);
    };
    if size > usize::MAX / std::mem::size_of::<std::sync::atomic::AtomicI64>() {
        return raise(call, ExceptionSpec::SystemLimit);
    }
    let mode = if opts & 1 == 0 {
        AtomicsMode::Unsigned
    } else {
        AtomicsMode::Signed
    };
    let allocation = match crate::vm_registries::with_current_or_fallback(|vm| {
        vm.atomics_magic_references.try_new(size, mode)
    }) {
        Ok(allocation) => allocation,
        Err(_) => return raise(call, ExceptionSpec::SystemLimit),
    };
    let identity = allocation.reference.clone();
    let payload = allocation.magic_payload();
    match call.return_built(args, &[], move |builder| {
        let reference = builder.magic_reference(identity, payload)?;
        builder.select(reference)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => raise(call, install_exception(rejection)),
    }
}

fn with_atomics<R>(
    args: BifArgs<'_>,
    read: impl for<'resource> FnOnce(&'resource AtomicsResource) -> Result<R, ExceptionSpec>,
) -> Result<R, ExceptionSpec> {
    args.with_term_ref(0, |value| {
        value.with_magic_ref(|reference| {
            reference
                .with_downcast::<AtomicsResource, _>(|allocation| {
                    if !reference.identity_matches(&allocation.reference) {
                        return Err(ExceptionSpec::Badarg);
                    }
                    read(allocation)
                })
                .unwrap_or(Err(ExceptionSpec::Badarg))
        })
    })
    .map_err(access_exception)?
    .map_err(projection_exception)?
    .ok_or(ExceptionSpec::Badarg)?
}

fn cell_index(value: RegionSetIntegerSignMagnitude, len: usize) -> Result<usize, ExceptionSpec> {
    let RegionSetIntegerSignMagnitude::Nonnegative(value) = value else {
        return Err(ExceptionSpec::Badarg);
    };
    let index = usize::try_from(value)
        .ok()
        .and_then(|value| value.checked_sub(1))
        .ok_or(ExceptionSpec::Badarg)?;
    (index < len).then_some(index).ok_or(ExceptionSpec::Badarg)
}

fn value_bits(
    mode: AtomicsMode,
    value: RegionSetIntegerSignMagnitude,
) -> Result<i64, ExceptionSpec> {
    match (mode, value) {
        (AtomicsMode::Signed, RegionSetIntegerSignMagnitude::Nonnegative(value))
            if value <= i64::MAX as u64 =>
        {
            Ok(value as i64)
        }
        (AtomicsMode::Signed, RegionSetIntegerSignMagnitude::Negative(magnitude))
            if magnitude <= (1_u64 << 63) =>
        {
            Ok(magnitude.wrapping_neg() as i64)
        }
        (AtomicsMode::Unsigned, RegionSetIntegerSignMagnitude::Nonnegative(value)) => {
            Ok(value as i64)
        }
        _ => Err(ExceptionSpec::Badarg),
    }
}

fn increment_bits(value: RegionSetIntegerSignMagnitude) -> Result<i64, ExceptionSpec> {
    match value {
        RegionSetIntegerSignMagnitude::Nonnegative(value) => Ok(value as i64),
        RegionSetIntegerSignMagnitude::Negative(magnitude) if magnitude <= (1_u64 << 63) => {
            Ok(magnitude.wrapping_neg() as i64)
        }
        _ => Err(ExceptionSpec::Badarg),
    }
}

fn return_value<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    mode: AtomicsMode,
    bits: i64,
) -> NativeOutcome<'call> {
    match call.return_built(args, &[], move |builder| {
        let value = match mode {
            AtomicsMode::Signed => builder.signed_integer(bits)?,
            AtomicsMode::Unsigned => builder.unsigned_integer(bits as u64)?,
        };
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => raise(call, install_exception(rejection)),
    }
}

/// Read a one-based atomic cell with the pinned OTP sequential ordering.
#[dreamvm_bif_macro::bif(module = "atomics", name = "get", arity = 2, cost = 1)]
pub fn bif_atomics_get_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let index = match integer(args, 1) {
        Ok(index) => index,
        Err(exception) => return raise(call, exception),
    };
    match with_atomics(args, |resource| {
        let index = cell_index(index, resource.cells.len())?;
        Ok((resource.mode, resource.cells[index].load(Ordering::SeqCst)))
    }) {
        Ok((mode, bits)) => return_value(call, args, mode, bits),
        Err(exception) => raise(call, exception),
    }
}

/// Store a checked signed or unsigned value after admitting the `ok` terminal.
#[dreamvm_bif_macro::bif(module = "atomics", name = "put", arity = 3, cost = 1)]
pub fn bif_atomics_put_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let index = match integer(args, 1) {
        Ok(index) => index,
        Err(exception) => return raise(call, exception),
    };
    let value = match integer(args, 2) {
        Ok(value) => value,
        Err(exception) => return raise(call, exception),
    };
    match with_atomics(args, |resource| {
        let index = cell_index(index, resource.cells.len())?;
        let bits = value_bits(resource.mode, value)?;
        let outcome = call
            .return_prepared_atom_ref(args, ok_atom_ref())
            .map_err(install_exception)?;
        resource.cells[index].store(bits, Ordering::SeqCst);
        Ok(outcome)
    }) {
        Ok(outcome) => outcome,
        Err(exception) => raise(call, exception),
    }
}

/// Add one 64-bit signed-or-unsigned increment with modular wrap.
#[dreamvm_bif_macro::bif(module = "atomics", name = "add", arity = 3, cost = 1)]
pub fn bif_atomics_add_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let index = match integer(args, 1) {
        Ok(index) => index,
        Err(exception) => return raise(call, exception),
    };
    let delta = match integer(args, 2).and_then(increment_bits) {
        Ok(delta) => delta,
        Err(exception) => return raise(call, exception),
    };
    match with_atomics(args, |resource| {
        let index = cell_index(index, resource.cells.len())?;
        let outcome = call
            .return_prepared_atom_ref(args, ok_atom_ref())
            .map_err(install_exception)?;
        resource.cells[index].fetch_add(delta, Ordering::SeqCst);
        Ok(outcome)
    }) {
        Ok(outcome) => outcome,
        Err(exception) => raise(call, exception),
    }
}

/// Add and return the new value from the single atomic RMW operation.
#[dreamvm_bif_macro::bif(module = "atomics", name = "add_get", arity = 3, cost = 1)]
pub fn bif_atomics_add_get_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let index = match integer(args, 1) {
        Ok(index) => index,
        Err(exception) => return raise(call, exception),
    };
    let delta = match integer(args, 2).and_then(increment_bits) {
        Ok(delta) => delta,
        Err(exception) => return raise(call, exception),
    };
    match with_atomics(args, |resource| {
        let index = cell_index(index, resource.cells.len())?;
        let previous = resource.cells[index].fetch_add(delta, Ordering::SeqCst);
        Ok((resource.mode, previous.wrapping_add(delta)))
    }) {
        Ok((mode, bits)) => return_value(call, args, mode, bits),
        Err(exception) => raise(call, exception),
    }
}

/// Exchange a checked value and return the previous one.
#[dreamvm_bif_macro::bif(module = "atomics", name = "exchange", arity = 3, cost = 1)]
pub fn bif_atomics_exchange_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let index = match integer(args, 1) {
        Ok(index) => index,
        Err(exception) => return raise(call, exception),
    };
    let desired = match integer(args, 2) {
        Ok(desired) => desired,
        Err(exception) => return raise(call, exception),
    };
    match with_atomics(args, |resource| {
        let index = cell_index(index, resource.cells.len())?;
        let desired = value_bits(resource.mode, desired)?;
        let previous = resource.cells[index].swap(desired, Ordering::SeqCst);
        Ok((resource.mode, previous))
    }) {
        Ok((mode, bits)) => return_value(call, args, mode, bits),
        Err(exception) => raise(call, exception),
    }
}

/// Compare and exchange one cell, returning `ok` or the observed value.
#[dreamvm_bif_macro::bif(module = "atomics", name = "compare_exchange", arity = 4, cost = 1)]
pub fn bif_atomics_compare_exchange_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let index = match integer(args, 1) {
        Ok(index) => index,
        Err(exception) => return raise(call, exception),
    };
    let expected = match integer(args, 2) {
        Ok(expected) => expected,
        Err(exception) => return raise(call, exception),
    };
    let desired = match integer(args, 3) {
        Ok(desired) => desired,
        Err(exception) => return raise(call, exception),
    };
    let result = with_atomics(args, |resource| {
        let index = cell_index(index, resource.cells.len())?;
        let expected = value_bits(resource.mode, expected)?;
        let desired = value_bits(resource.mode, desired)?;
        let result = resource.cells[index].compare_exchange(
            expected,
            desired,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
        Ok((resource.mode, result))
    });
    match result {
        Ok((_, Ok(_))) => match call.return_prepared_atom_ref(args, ok_atom_ref()) {
            Ok(outcome) => outcome,
            Err(rejection) => raise(call, install_exception(rejection)),
        },
        Ok((mode, Err(actual))) => return_value(call, args, mode, actual),
        Err(exception) => raise(call, exception),
    }
}

/// Report size, bounds, and OTP's magic-binary allocation size.
#[dreamvm_bif_macro::bif(module = "atomics", name = "info", arity = 1, cost = 1)]
pub fn bif_atomics_info_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let (mode, size, memory) = match with_atomics(args, |resource| {
        let size = u64::try_from(resource.cells.len()).map_err(|_| ExceptionSpec::SystemLimit)?;
        // OTP's magic binary accounts for five machine words before the
        // cells (pinned 64-bit OTP: 40 + 8 * size bytes).
        let header = std::mem::size_of::<usize>() * 5;
        let memory = resource
            .cells
            .len()
            .checked_mul(std::mem::size_of::<std::sync::atomic::AtomicI64>())
            .and_then(|cells| cells.checked_add(header))
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or(ExceptionSpec::SystemLimit)?;
        Ok((resource.mode, size, memory))
    }) {
        Ok(info) => info,
        Err(exception) => return raise(call, exception),
    };
    match call.return_built(args, &[], move |builder| {
        let max = match mode {
            AtomicsMode::Signed => builder.signed_integer(i64::MAX)?,
            AtomicsMode::Unsigned => builder.unsigned_integer(u64::MAX)?,
        };
        let min = match mode {
            AtomicsMode::Signed => builder.signed_integer(i64::MIN)?,
            AtomicsMode::Unsigned => builder.small(0)?,
        };
        let memory = builder.unsigned_integer(memory)?;
        let size = builder.unsigned_integer(size)?;
        let map = builder.ordered_atom_map(&[
            (Atom::known("max"), max),
            (Atom::known("memory"), memory),
            (Atom::known("min"), min),
            (Atom::known("size"), size),
        ])?;
        builder.select(map)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => raise(call, install_exception(rejection)),
    }
}
