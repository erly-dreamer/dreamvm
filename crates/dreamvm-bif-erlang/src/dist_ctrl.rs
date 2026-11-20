//! `erlang:dist_ctrl_*` and `erlang:dist_get_stat/1` for a node whose
//! distribution carriers are native.
//!
//! OTP lets an Erlang process drive a distribution connection through a
//! *dist handle*: `erts_internal:create_dist_channel/3` hands the controller
//! process a handle, and the BIFs below read and write that connection's
//! frames (`erts/emulator/beam/dist.c`). DREAM terminates its connections in
//! Rust, so no Erlang process is ever a dist controller and no valid dist
//! handle exists. Every call therefore takes the branch OTP takes when the
//! handle does not resolve to the caller's distribution entry, whatever the
//! arguments are:
//!
//! | BIF | OTP check that fails | Exception |
//! |-----|----------------------|-----------|
//! | `dist_ctrl_input_handler/2` | `erts_dhandle_to_dist_entry` is `NULL` | `error:notsup` |
//! | `dist_ctrl_get_data/1`, `dist_ctrl_get_data_notification/1` | caller has no dist entry | `error:notsup` |
//! | `dist_ctrl_get_opt/2`, `dist_ctrl_set_opt/3` | caller has no dist entry | `error:notsup` |
//! | `dist_ctrl_put_data/2` | `erts_dhandle_to_dist_entry` is `NULL` | `error:badarg` |
//! | `dist_get_stat/1` | `erts_dhandle_to_dist_entry` is `NULL` | `error:badarg` |
//!
//! `dist_ctrl_put_data/2` with an iolist traps to
//! `erts_internal:dist_ctrl_put_data/2`, which flattens the list and calls the
//! BIF again, so a list argument ends in `badarg` as well (from the flatten or
//! from the unresolved handle).

use dreamvm_core_bif::compat_v1_shim::{
    CompatBifArgs, CompatExceptionSpec, CompatNativeCall, CompatOutcome,
};

/// Declares one `erlang:$name/$arity` BIF that raises `$spec` for every call.
macro_rules! unresolved_dist_handle {
    ($entry:ident, $name:literal, $arity:literal, $spec:expr) => {
        mod $entry {
            use super::*;

            fn raise<'call>(
                call: &mut CompatNativeCall<'call>,
                _args: CompatBifArgs<'call>,
            ) -> CompatOutcome<'call> {
                call.raise($spec)
            }

            stateless_bif!(entry, raise, "erlang", $name, $arity);

            pub(super) fn retained() -> *const () {
                entry as *const ()
            }
        }
    };
}

const NOTSUP: CompatExceptionSpec = CompatExceptionSpec::ErrorName("notsup");

unresolved_dist_handle!(input_handler, "dist_ctrl_input_handler", 2, NOTSUP);
unresolved_dist_handle!(get_data, "dist_ctrl_get_data", 1, NOTSUP);
unresolved_dist_handle!(
    get_data_notification,
    "dist_ctrl_get_data_notification",
    1,
    NOTSUP
);
unresolved_dist_handle!(get_opt, "dist_ctrl_get_opt", 2, NOTSUP);
unresolved_dist_handle!(set_opt, "dist_ctrl_set_opt", 3, NOTSUP);
unresolved_dist_handle!(
    put_data,
    "dist_ctrl_put_data",
    2,
    CompatExceptionSpec::Badarg
);
unresolved_dist_handle!(get_stat, "dist_get_stat", 1, CompatExceptionSpec::Badarg);

/// Link anchor retaining the `dist_ctrl_*` registrations in the assembled VM.
pub(crate) fn link_anchor() -> usize {
    let entries = [
        input_handler::retained(),
        get_data::retained(),
        get_data_notification::retained(),
        get_opt::retained(),
        set_opt::retained(),
        put_data::retained(),
        get_stat::retained(),
    ];
    core::hint::black_box(entries).len()
}
