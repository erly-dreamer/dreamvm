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

#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::collections::HashMap;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::sync::OnceLock;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, TermIntegerSignMagnitude,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::{Exception, RustDoubleRegistration};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprOwned, ReprView, Term};
use erly_symbols::Atom;

/// The `ok` return shared by the infallible verbs.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ok() -> Term {
    Term::atom(Atom::known("ok"))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_failure<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected test-clock call leaves the exception terminal available")
}

#[cfg(feature = "term-heap-kernel-migration")]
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

/// `dreamvm_test:freeze()` -- capture the current monotonic instant and hold it.
/// Subsequent time reads on this VM return a constant until `advance` moves it
/// or `unfreeze` restores real time.
/// stability: experimental
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "dreamvm_test",
    name = "freeze",
    arity = 0,
    cost = 10,
    capability = "clock"
)]
fn freeze() -> Result<Term, Exception> {
    crate::vm_registries::current_or_fallback()
        .virtual_clock
        .freeze();
    Ok(ok())
}

#[cfg(feature = "term-heap-kernel-migration")]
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

/// `dreamvm_test:advance(Milliseconds)` -- advance virtual time by a
/// non-negative duration, freezing first if the clock was running. A parked
/// `receive ... after` whose virtual deadline this crosses fires on its next
/// slot. Raises `badarg` on a negative duration (virtual time never rewinds).
/// stability: experimental
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "dreamvm_test",
    name = "advance",
    arity = 1,
    cost = 10,
    capability = "clock"
)]
fn advance(milliseconds: Term) -> Result<Term, Exception> {
    // A non-negative small integer of milliseconds. Decoded from the raw `Term`
    // (bif-erlang does not depend on the `Decode` codec crate): a bignum or
    // negative duration is `badarg`, since virtual time never rewinds.
    let ms = match milliseconds.view() {
        ReprView::Int(ms) if ms >= 0 => ms,
        _ => return Err(Exception::badarg_no_interner()),
    };
    crate::vm_registries::current_or_fallback()
        .virtual_clock
        .advance((ms as u64).saturating_mul(1_000_000));
    Ok(ok())
}

#[cfg(feature = "term-heap-kernel-migration")]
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
        Ok(Ok(TermIntegerSignMagnitude::Nonnegative(value))) => match i64::try_from(value) {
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

/// `dreamvm_test:unfreeze()` -- release the freeze: time reads resume from the
/// real OS monotonic clock. Also leaves timeout-compression mode.
/// stability: experimental
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "dreamvm_test",
    name = "unfreeze",
    arity = 0,
    cost = 10,
    capability = "clock"
)]
fn unfreeze() -> Result<Term, Exception> {
    crate::vm_registries::current_or_fallback()
        .virtual_clock
        .unfreeze();
    Ok(ok())
}

#[cfg(feature = "term-heap-kernel-migration")]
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

/// `dreamvm_test:compress()` -- engage timeout compression: freeze time, then
/// let an idle scheduler jump virtual now straight to the next timer deadline.
/// A retry loop that sleeps 30 s per attempt collapses to milliseconds with no
/// explicit `advance`.
/// stability: experimental
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "dreamvm_test",
    name = "compress",
    arity = 0,
    cost = 10,
    capability = "clock"
)]
fn compress() -> Result<Term, Exception> {
    let vm = crate::vm_registries::current_or_fallback();
    vm.virtual_clock.freeze();
    vm.virtual_clock.set_compression(true);
    Ok(ok())
}

#[cfg(feature = "term-heap-kernel-migration")]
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

/// Look a registered Rust double up by name. The map is built once from the
/// `inventory`-collected registrations (link-time, like the LiveView view
/// registry), so late registrations cannot exist.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn lookup_double(name: &str) -> Option<&'static RustDoubleRegistration> {
    static DOUBLES: OnceLock<HashMap<&'static str, &'static RustDoubleRegistration>> =
        OnceLock::new();
    DOUBLES
        .get_or_init(|| {
            dreamvm_error::inventory::iter::<RustDoubleRegistration>()
                .map(|registration| (registration.name, registration))
                .collect()
        })
        .get(name)
        .copied()
}

/// Collect a proper Erlang list `Term` into its element terms. `None` for a
/// non-list or improper list.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn list_to_vec(list: &Term) -> Option<Vec<Term>> {
    let mut out = Vec::new();
    let mut cursor = list.clone();
    loop {
        match cursor.into_repr_owned() {
            ReprOwned::Nil => return Some(out),
            ReprOwned::Cons(head, tail) => {
                out.push(head);
                cursor = tail;
            }
            _ => return None,
        }
    }
}

/// `dreamvm_test:rust(Name, Args)` -- call the Rust double registered under the
/// atom `Name` with the argument terms in the list `Args`, returning its result
/// term (or its raised exception). This is the BEAM-facing door onto Rust test
/// doubles (testing-experience pillar 9): the inverse of a typed import, the
/// same shape as the LiveView adapter's dispatch. `badarg` if `Name` is not an
/// atom, `Args` is not a proper list, or no double is registered under `Name`.
/// stability: experimental
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "dreamvm_test",
    name = "rust",
    arity = 2,
    cost = 50,
    capability = "doubles"
)]
fn rust(name: Term, args: Term) -> Result<Term, Exception> {
    let double_name = match name.view() {
        ReprView::Atom(atom) => atom.atom().as_str().to_owned(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let double = lookup_double(&double_name).ok_or_else(Exception::badarg_no_interner)?;
    let call_args = list_to_vec(&args).ok_or_else(Exception::badarg_no_interner)?;
    (double.call)(&call_args)
}
