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

use std::collections::HashMap;
use std::sync::OnceLock;

use dreamvm_error::{Exception, RustDoubleRegistration};
use dreamvm_term::{ReprOwned, ReprView, Term};
use erly_symbols::Atom;

/// The `ok` return shared by the infallible verbs.
fn ok() -> Term {
    Term::atom(Atom::known("ok"))
}

/// Native-module-export Layer 2 (ADR 0036): the capability tags whose verbs
/// live under a native-exported test module, or `&[]` if `module` is not one.
///
/// A native-exported test module is a full Rust-backed Erlang module with no
/// `.beam` (`dreamvm_test`). Its verbs may span several capabilities (`clock`
/// for the pillar-3 clock, `doubles` for `rust/2`), so it is advertised as
/// present when ANY of them is enabled. Kept a small explicit map for the
/// current single module; a broader inventory-populated registry is the
/// deferred general L2 (`docs/design/native-module-export.md`).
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

// ---------------------------------------------------------------------------
// Pillar 9: user-registered Rust doubles callable from BEAM
// ---------------------------------------------------------------------------

/// Look a registered Rust double up by name. The map is built once from the
/// `inventory`-collected registrations (link-time, like the LiveView view
/// registry), so late registrations cannot exist.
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
