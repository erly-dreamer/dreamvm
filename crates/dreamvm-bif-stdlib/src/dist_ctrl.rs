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

use dreamvm_core_bif::dist_entries::{self, DhandleEntry};
use dreamvm_core_bif::registry::CoreBifEnv;
use dreamvm_core_bif::yielding::{ExcClass, raise_cold_raw};
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal};
use dreamvm_core_word::RawWord;

/// Resolves a dist handle `{ConnId, Ref}` against this VM's dist entries.
fn resolve_dhandle(env: &CoreBifEnv<'_, '_, '_>, handle: RawWord) -> Option<DhandleEntry> {
    let elems = env.tuple_elements(handle)?;
    let &[conn_w, ref_w] = elems else {
        return None;
    };
    let conn_id = u32::try_from(env.as_i64(conn_w)?).ok()?;
    let ref_id = env.local_ref_id(ref_w)?;
    dist_entries::resolve_dhandle(env.meta.atoms, conn_id, ref_id)
}

fn raise_notsup<'call>(env: &CoreBifEnv<'_, 'call, '_>) -> BifRet<'call> {
    raise_cold_raw(
        ExcClass::Error,
        RawWord::atom(env.meta.atoms.intern("notsup")),
    )
}

/// Declares one `erlang:$name/$arity` BIF that raises `notsup` for every call.
macro_rules! unresolved_dist_handle {
    ($entry:ident, $name:literal, $arity:literal) => {
        mod $entry {
            use super::*;

            fn raise<'call>(
                env: &mut CoreBifEnv<'_, 'call, '_>,
                _args: &[BifVal<'call>],
            ) -> BifRet<'call> {
                raise_notsup(env)
            }

            stateless_bif!(entry, raise, "erlang", $name, $arity);

            pub(super) fn retained() -> *const () {
                entry as *const ()
            }
        }
    };
}

unresolved_dist_handle!(get_data, "dist_ctrl_get_data", 1);
unresolved_dist_handle!(get_data_notification, "dist_ctrl_get_data_notification", 1);
unresolved_dist_handle!(get_opt, "dist_ctrl_get_opt", 2);
unresolved_dist_handle!(set_opt, "dist_ctrl_set_opt", 3);

mod input_handler {
    use super::*;

    fn run<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, args: &[BifVal<'call>]) -> BifRet<'call> {
        let resolves = args
            .first()
            .is_some_and(|handle| resolve_dhandle(env, handle.raw(BIF_RAW)).is_some());
        if resolves {
            BifRet::err(BifErr::BadArg)
        } else {
            raise_notsup(env)
        }
    }

    stateless_bif!(entry, run, "erlang", "dist_ctrl_input_handler", 2);

    pub(super) fn retained() -> *const () {
        entry as *const ()
    }
}

mod put_data {
    use super::*;
    use crate::core_bifs::flatten_iodata_ref;

    fn run<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, args: &[BifVal<'call>]) -> BifRet<'call> {
        let (Some(handle), Some(data)) = (
            args.first().map(|v| v.raw(BIF_RAW)),
            args.get(1).map(|v| v.raw(BIF_RAW)),
        ) else {
            return BifRet::err(BifErr::BadArg);
        };
        // A list is flattened first; only an iolist reaches the handle check.
        if env.as_cons(data).is_some() && flatten_iodata_ref(env, data).is_none() {
            return BifRet::err(BifErr::BadArg);
        }
        if resolve_dhandle(env, handle).is_some() {
            raise_notsup(env)
        } else {
            BifRet::err(BifErr::BadArg)
        }
    }

    stateless_bif!(entry, run, "erlang", "dist_ctrl_put_data", 2);

    pub(super) fn retained() -> *const () {
        entry as *const ()
    }
}

mod get_stat {
    use super::*;

    fn run<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, args: &[BifVal<'call>]) -> BifRet<'call> {
        let current = args
            .first()
            .and_then(|handle| resolve_dhandle(env, handle.raw(BIF_RAW)))
            .is_some_and(|entry| entry.current);
        if !current {
            return BifRet::err(BifErr::BadArg);
        }
        // Nothing has been received, sent or queued on a pending connection.
        let ok = RawWord::atom(dreamvm_core_word::ATOM_OK);
        let zero = RawWord::small(0);
        match env.alloc_tuple(&[ok, zero, zero, zero]) {
            Ok(w) => env.ret_raw(w),
            Err(e) => BifRet::err(e),
        }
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
