//! `dreamvm_test:`: the virtual-time test veneer.
//!
//! The BEAM-facing door onto the testing-experience virtual clock: Erlang-visible
//! `dreamvm_test:*` functions backed by Rust, the same scheduler-owned
//! `VirtualClock` the Rust `TestClock` handle drives. One substrate, two doors.
//!
//! Every verb is `capability = "clock"`: on a VM constructed without the `clock`
//! capability the whole module is absent from the BIF table,
//! `function_exported/3` is false, `call_ext` lowering never resolves it, and a
//! call raises `undef`. A production VM cannot observe the surface. Enabling the
//! capability at construction admits these verbs and installs the virtual clock
//! they read, so the two are one decision.
//!
//! The verbs run on the caller's scheduler slot, reaching the current VM's clock
//! through the same `current_or_fallback()` thread-local every stateful BIF
//! uses. They need no cross-thread wake (unlike the off-thread Rust handle): the
//! scheduler is already active, so an armed `receive ... after` expires on a
//! subsequent slot in the same VM.

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, RegionSetIntegerSignMagnitude,
};

use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};

use erly_symbols::Atom;

fn selected_failure<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected test-clock call leaves the exception terminal available")
}

fn selected_ok<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(NativeCallInstallRejection::Allocation)
        | Err(NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        )) => selected_failure(call, ExceptionSpec::SystemLimit),
        Err(_) => selected_failure(call, ExceptionSpec::RustPanic),
    }
}

/// The capability tags whose verbs live under a native-exported test module,
/// or `&[]` if `module` is not one.
///
/// A native-exported test module is a full Rust-backed Erlang module with no
/// `.beam` (`dreamvm_test`). Its verbs may span several capabilities (`clock`
/// for the clock, `doubles` for `rust/2`), so it is advertised as present when
/// any of them is enabled. Kept a small explicit map for the current single
/// module; a broader inventory-populated registry is deferred.
fn native_module_tags(module: &str) -> &'static [&'static str] {
    match module {
        "dreamvm_test" => &["clock", "doubles"],
        _ => &[],
    }
}

/// Whether `module` is a native-exported test module present -- i.e. at least
/// one of its capabilities is enabled -- on the current VM. Used by the `code:*`
/// L2 advertisement path so a capability-gated native module answers as
/// preloaded on a capable VM and as absent (`{error, nofile}` / `false`) on
/// production.
#[must_use]
pub fn native_module_present(module: &str) -> bool {
    let vm = crate::vm_registries::current_or_fallback();
    native_module_tags(module)
        .iter()
        .any(|tag| vm.has_test_capability(tag))
}

/// Freeze the current VM's virtual clock, returning `ok`.
/// Available only with the `clock` test capability.
///
/// stability: experimental
#[dreamvm_bif_macro::bif(
    module = "dreamvm_test",
    name = "freeze",
    arity = 0,
    cost = 10,
    capability = "clock"
)]
pub fn freeze_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let outcome = selected_ok(call, args);
    if matches!(&outcome, NativeOutcome::Return(_)) {
        crate::vm_registries::current_or_fallback()
            .virtual_clock
            .freeze();
    }
    outcome
}

/// Advance the current VM's virtual clock by nonnegative milliseconds.
/// Returns `ok`, or raises `badarg` when the argument is outside `0..=i64::MAX`.
/// Available only with the `clock` test capability.
///
/// stability: experimental
#[dreamvm_bif_macro::bif(
    module = "dreamvm_test",
    name = "advance",
    arity = 1,
    cost = 10,
    capability = "clock"
)]
pub fn advance_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let milliseconds = match args.with_term_ref(0, |value| value.integer_sign_magnitude()) {
        Ok(Ok(RegionSetIntegerSignMagnitude::Nonnegative(value))) => match i64::try_from(value) {
            Ok(value) => value as u64,
            Err(_) => return selected_failure(call, ExceptionSpec::Badarg),
        },
        Ok(Ok(_)) => return selected_failure(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_failure(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return selected_failure(call, ExceptionSpec::RustPanic),
    };
    let outcome = selected_ok(call, args);
    if matches!(&outcome, NativeOutcome::Return(_)) {
        crate::vm_registries::current_or_fallback()
            .virtual_clock
            .advance(milliseconds.saturating_mul(1_000_000));
    }
    outcome
}

/// Unfreeze the current VM's virtual clock, returning `ok`.
/// Available only with the `clock` test capability.
///
/// stability: experimental
#[dreamvm_bif_macro::bif(
    module = "dreamvm_test",
    name = "unfreeze",
    arity = 0,
    cost = 10,
    capability = "clock"
)]
pub fn unfreeze_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let outcome = selected_ok(call, args);
    if matches!(&outcome, NativeOutcome::Return(_)) {
        crate::vm_registries::current_or_fallback()
            .virtual_clock
            .unfreeze();
    }
    outcome
}

/// Freeze the current VM's virtual clock and enable time compression.
/// Returns `ok`; available only with the `clock` test capability.
///
/// stability: experimental
#[dreamvm_bif_macro::bif(
    module = "dreamvm_test",
    name = "compress",
    arity = 0,
    cost = 10,
    capability = "clock"
)]
pub fn compress_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let outcome = selected_ok(call, args);
    if matches!(&outcome, NativeOutcome::Return(_)) {
        let vm = crate::vm_registries::current_or_fallback();
        vm.virtual_clock.freeze();
        vm.virtual_clock.set_compression(true);
    }
    outcome
}

// ---------------------------------------------------------------------------
// Pillar 9: user-registered Rust doubles callable from BEAM
// ---------------------------------------------------------------------------
