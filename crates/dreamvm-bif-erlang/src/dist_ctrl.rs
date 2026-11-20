//! `erlang:dist_ctrl_*` and `erlang:dist_get_stat/1` for a node whose
//! distribution carriers are native.
//!
//! OTP lets an Erlang process drive a distribution connection through a
//! *dist handle*: `erts_internal:new_connection/1` returns one for a pending
//! connection and `erts_internal:create_dist_channel/3` hands the controller
//! process the connected entry (`erts/emulator/beam/dist.c`). DREAM terminates
//! its connections in Rust, so no Erlang process is ever a dist controller and
//! no connection leaves the pending state. A handle can therefore resolve (it
//! names a pending entry from `new_connection/1`) or not, and the caller never
//! owns an entry:
//!
//! | BIF | Handle resolves | Handle does not resolve |
//! |-----|-----------------|--------------------------|
//! | `dist_ctrl_input_handler/2` | `badarg` (no controller port) | `notsup` |
//! | `dist_ctrl_get_data/1`, `dist_ctrl_get_data_notification/1` | `notsup` | `notsup` |
//! | `dist_ctrl_get_opt/2`, `dist_ctrl_set_opt/3` | `notsup` | `notsup` |
//! | `dist_ctrl_put_data/2` | `notsup` (caller is not the input handler) | `badarg` |
//! | `dist_get_stat/1` | `{ok, 0, 0, 0}` for the current connection, else `badarg` | `badarg` |
//!
//! `dist_ctrl_put_data/2` with a list first flattens it, as
//! `erts_internal:dist_ctrl_put_data/2` does, so a list that is not an iolist
//! raises `badarg` before the handle is looked at.

use dreamvm_core_bif::compat_v1_shim::{
    CompatBifArgs, CompatExceptionSpec, CompatNativeCall, CompatOutcome,
    CompatTermRef,
};
use dreamvm_core_bif::dist_entries::{self, DhandleEntry};

/// Resolves a dist handle `{ConnId, Ref}` against this VM's dist entries.
fn resolve_dhandle(call: &CompatNativeCall<'_>, handle: CompatTermRef<'_>) -> Option<DhandleEntry> {
    if handle.tuple_len()? != 2 {
        return None;
    }
    let conn_id = u32::try_from(handle.tuple_element(0)?.as_i64()?).ok()?;
    let ref_id = handle.tuple_element(1)?.local_ref_id()?;
    call.with_atoms(|atoms| dist_entries::resolve_dhandle(atoms, conn_id, ref_id))
}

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

unresolved_dist_handle!(get_data, "dist_ctrl_get_data", 1, NOTSUP);
unresolved_dist_handle!(
    get_data_notification,
    "dist_ctrl_get_data_notification",
    1,
    NOTSUP
);
unresolved_dist_handle!(get_opt, "dist_ctrl_get_opt", 2, NOTSUP);
unresolved_dist_handle!(set_opt, "dist_ctrl_set_opt", 3, NOTSUP);

mod input_handler {
    use super::*;

    fn run<'call>(
        call: &mut CompatNativeCall<'call>,
        args: CompatBifArgs<'call>,
    ) -> CompatOutcome<'call> {
        let resolves = args
            .get(0)
            .is_some_and(|handle| resolve_dhandle(call, handle).is_some());
        call.raise(if resolves {
            CompatExceptionSpec::Badarg
        } else {
            NOTSUP
        })
    }

    stateless_bif!(entry, run, "erlang", "dist_ctrl_input_handler", 2);

    pub(super) fn retained() -> *const () {
        entry as *const ()
    }
}

mod put_data {
    use super::*;
    use crate::core_bifs::flatten_iodata_ref;

    fn run<'call>(
        call: &mut CompatNativeCall<'call>,
        args: CompatBifArgs<'call>,
    ) -> CompatOutcome<'call> {
        let (Some(handle), Some(data)) = (args.get(0), args.get(1)) else {
            return call.raise(CompatExceptionSpec::Badarg);
        };
        // A list is flattened first; only an iolist reaches the handle check.
        if data.list_head_tail().is_some() && flatten_iodata_ref(data).is_none() {
            return call.raise(CompatExceptionSpec::Badarg);
        }
        call.raise(if resolve_dhandle(call, handle).is_some() {
            NOTSUP
        } else {
            CompatExceptionSpec::Badarg
        })
    }

    stateless_bif!(entry, run, "erlang", "dist_ctrl_put_data", 2);

    pub(super) fn retained() -> *const () {
        entry as *const ()
    }
}

mod get_stat {
    use super::*;

    fn run<'call>(
        call: &mut CompatNativeCall<'call>,
        args: CompatBifArgs<'call>,
    ) -> CompatOutcome<'call> {
        let current = args
            .get(0)
            .and_then(|handle| resolve_dhandle(call, handle))
            .is_some_and(|entry| entry.current);
        if !current {
            return call.raise(CompatExceptionSpec::Badarg);
        }
        // Nothing has been received, sent or queued on a pending connection.
        call.return_built(|b| {
            let ok = b.atom_str("ok")?;
            let zero = b.i64(0)?;
            b.tuple(&[ok, zero, zero, zero])
        })
    }

    stateless_bif!(entry, run, "erlang", "dist_get_stat", 1);

    pub(super) fn retained() -> *const () {
        entry as *const ()
    }
}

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
