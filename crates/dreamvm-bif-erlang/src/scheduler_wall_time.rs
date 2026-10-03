//! Scheduler wall clocks owned by actual home phases and dirty execution seats.
//!
//! Active time includes scheduler work and dispatch, excluding Sleep and
//! paused outer invocations. Enabling starts a fresh wall epoch; disabling
//! settles and freezes prefixes. The preloaded `kernel_refc` process owns
//! public per-caller enable reference counts. This module is its low-level
//! writer, not a replacement for that BEAM ownership protocol.
//!
//! Enabled statistics include normal homes and stable logical dirty-CPU seats;
//! the all-family query also includes dirty IO. Actual callback execution starts
//! dirty active spans on the existing blocking backend. Idle seats retain their
//! elapsed total clock. All records settle at the same snapshot instant.

use crate::vm_registries::{VmRegistries, current_or_fallback};

/// Whether the exact VM is accumulating scheduler wall time.
pub fn is_enabled_on(vm: &VmRegistries) -> bool {
    vm.wall_time_enabled
        .load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether the current VM is accumulating scheduler wall time.
pub fn is_enabled() -> bool {
    is_enabled_on(&current_or_fallback())
}

/// Set the current VM's low-level wall accounting mode.
///
/// # Panics
///
/// Panics if an accounting owner lock is poisoned.
pub fn set_enabled(enable: bool) -> bool {
    set_enabled_on(&current_or_fallback(), enable)
}

/// Set the exact VM's low-level mode after its prior result is published.
///
/// # Panics
///
/// Panics if an accounting owner lock is poisoned.
pub fn set_enabled_on(vm: &VmRegistries, enable: bool) -> bool {
    crate::msacc::set_wall_time_enabled(vm, enable)
}
