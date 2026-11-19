//! Lexical `maps:*` BIF admissions for DREAM's resident term heap.
//!
//! `maps:get/2`, `put/3`, `update/3`, and `remove/2` resolve through this
//! crate's BIF inventory. The interpreter performs their point transactions
//! while the map and arguments retain resident roots. `maps:keys/1` and
//! `maps:values/1` start bounded snapshot continuations that build lists
//! through the process heap. `maps:from_list/1` validates a proper association
//! list and retains the last value for each exact duplicate key. Invalid map
//! arguments raise OTP's `{badmap, Map}`.
//!
//! Application code calls the ordinary Erlang `maps` module. This crate is a
//! runtime integration seam and owns no scheduler, loader, or I/O.

mod access;
#[doc(hidden)]
pub mod core_bifs;
mod from_list;

#[doc(hidden)]
pub use core_bifs::core_bif_link_anchor;
mod iteration;
mod next;

use dreamvm_bif_traits::{ExceptionSpec, NativeCall, NativeCallInstallRejection, NativeOutcome};
use dreamvm_term::RegionSetTermBuildRejection;

/// Raises `exception` as the admission's terminal outcome.
fn selected_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected map terminal leaves the exception slot available")
}

/// Maps a failed terminal install to `system_limit` for resource exhaustion
/// and to the internal-error exception for everything else.
fn selected_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_raise(call, exception)
}

/// Retain lexical map providers in the final binary.
#[doc(hidden)]
#[must_use]
pub fn selected_stateless_bif_link_anchor() -> usize {
    let providers = [
        access::maps_get_2_selected_shim as *const (),
        from_list::maps_from_list_selected_shim as *const (),
        from_list::maps_from_keys_selected_shim as *const (),
        from_list::maps_merge_selected_shim as *const (),
        access::maps_put_selected_shim as *const (),
        access::maps_update_selected_shim as *const (),
        access::maps_remove_selected_shim as *const (),
        access::maps_take_selected_shim as *const (),
        iteration::maps_keys_selected_shim as *const (),
        iteration::maps_values_selected_shim as *const (),
        next::map_next_selected_shim as *const (),
    ];
    core::hint::black_box(providers).len()
}
