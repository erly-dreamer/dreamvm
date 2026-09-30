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
mod from_list;
mod iteration;
mod next;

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
