//! `dreamvm_test:` -- the pillar-3 virtual-time test veneer.
//!
//! The BEAM-facing door onto the testing-experience pillar-3 clock
//! (`docs/design/beam-test-veneer.md`): Erlang-visible `dreamvm_test:*`
//! functions backed by Rust, the same scheduler-owned `VirtualClock` the Rust
//! `TestClock` handle drives. One substrate, two doors.
//!
//! Every verb is `capability = "clock"` (ADR 0036): on a VM constructed without
//! the `clock` capability the whole module is absent from the BIF table --
//! `function_exported/3` is false, `call_ext` lowering never resolves it, and
//! a call raises `undef`. A production VM cannot observe the surface. Enabling
//! the capability at construction admits these verbs AND installs the virtual
//! clock they read, so the two are one decision.
//!
//! The verbs run on the caller's scheduler slot, reaching the current VM's clock
//! through the same `current_or_fallback()` thread-local every stateful BIF
//! uses. They need no cross-thread wake (unlike the off-thread Rust handle): the
//! scheduler is already active, so an armed `receive ... after` expires on a
//! subsequent slot in the same VM.

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

/// The `ok` return shared by the infallible verbs.
fn ok() -> Term {
    Term::atom(Atom::known("ok"))
}

/// Native-module-export Layer 2 (ADR 0036): the capability tag that admits a
/// given native-exported test module, or `None` if `module` is not one.
///
/// A native-exported test module is a full Rust-backed Erlang module with no
/// `.beam` (`dreamvm_test`). It is "loaded" (advertised by
/// `code:ensure_loaded/1`, `code:is_loaded/1`) only on a VM that enabled its
/// capability, so advertisement agrees with the BIFs' actual presence. Kept a
/// small explicit map for the current single module; a broader
/// inventory-populated registry is the deferred general L2
/// (`docs/design/native-module-export.md`).
#[must_use]
pub fn native_module_capability(module: &str) -> Option<&'static str> {
    match module {
        "dreamvm_test" => Some("clock"),
        _ => None,
    }
}

/// Whether `module` is a native-exported test module present -- i.e. its
/// capability is enabled -- on the current VM. Used by the `code:*` L2
/// advertisement path so a capability-gated native module answers as preloaded
/// on a capable VM and as absent (`{error, nofile}` / `false`) on production.
#[must_use]
pub fn native_module_present(module: &str) -> bool {
    native_module_capability(module)
        .is_some_and(|tag| crate::vm_registries::current_or_fallback().has_test_capability(tag))
}

/// `dreamvm_test:freeze()` -- capture the current monotonic instant and hold it.
/// Subsequent time reads on this VM return a constant until `advance` moves it
/// or `unfreeze` restores real time.
/// stability: experimental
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

/// `dreamvm_test:advance(Milliseconds)` -- advance virtual time by a
/// non-negative duration, freezing first if the clock was running. A parked
/// `receive ... after` whose virtual deadline this crosses fires on its next
/// slot. Raises `badarg` on a negative duration (virtual time never rewinds).
/// stability: experimental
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
        .advance(ms.saturating_mul(1_000_000));
    Ok(ok())
}

/// `dreamvm_test:unfreeze()` -- release the freeze: time reads resume from the
/// real OS monotonic clock. Also leaves timeout-compression mode.
/// stability: experimental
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

/// `dreamvm_test:compress()` -- engage timeout compression: freeze time, then
/// let an idle scheduler jump virtual now straight to the next timer deadline.
/// A retry loop that sleeps 30 s per attempt collapses to milliseconds with no
/// explicit `advance`.
/// stability: experimental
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
