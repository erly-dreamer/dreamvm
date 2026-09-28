//! `erlang:dist_ctrl_*` BIFs: the API a custom distribution-transport
//! controller process speaks to the ERTS dist subsystem.
//!
//! DREAM does not implement custom dist transports: it runs distribution
//! via `dreamvm-distribution` + erly-erldist directly. The OTP-default
//! `inet_tcp_dist` / `inet_tls_dist` controllers call these BIFs in their
//! gen_server bodies; DREAM never enters that code path.
//!
//! These stubs exist so auto-loaded OTP modules that reach them get a loud
//! typed error (`badarg`) instead of a silent `undef`. Any caller reaching
//! them in DREAM is itself a bug; a user who really wants these to work
//! needs an alternate VM.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::sync::OnceLock;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use erly_symbols::Atom;

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom_badarg() -> &'static Atom {
    static ATOM: OnceLock<Atom> = OnceLock::new();
    ATOM.get_or_init(|| Atom::from_utf8(b"badarg").expect("badarg is valid ASCII"))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn badarg() -> Exception {
    Exception::error(Term::atom(atom_badarg().clone()))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_badarg<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.raise(ExceptionSpec::Badarg)
        .expect("a dist controller stub leaves the exception terminal available")
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "dist_ctrl_input_handler",
    arity = 2,
    cost = 1
)]
pub fn bif_dist_ctrl_input_handler_2(_dhandle: Term, _handler: Term) -> Result<Term, Exception> {
    Err(badarg())
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "dist_ctrl_input_handler",
    arity = 2,
    cost = 1
)]
pub fn bif_dist_ctrl_input_handler_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_badarg(call, args)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dist_ctrl_put_data", arity = 2, cost = 1)]
pub fn bif_dist_ctrl_put_data_2(_dhandle: Term, _data: Term) -> Result<Term, Exception> {
    Err(badarg())
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dist_ctrl_put_data", arity = 2, cost = 1)]
pub fn bif_dist_ctrl_put_data_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_badarg(call, args)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dist_ctrl_get_data", arity = 1, cost = 1)]
pub fn bif_dist_ctrl_get_data_1(_dhandle: Term) -> Result<Term, Exception> {
    Err(badarg())
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dist_ctrl_get_data", arity = 1, cost = 1)]
pub fn bif_dist_ctrl_get_data_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_badarg(call, args)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "dist_ctrl_get_data_notification",
    arity = 1,
    cost = 1
)]
pub fn bif_dist_ctrl_get_data_notification_1(_dhandle: Term) -> Result<Term, Exception> {
    Err(badarg())
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "dist_ctrl_get_data_notification",
    arity = 1,
    cost = 1
)]
pub fn bif_dist_ctrl_get_data_notification_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_badarg(call, args)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dist_ctrl_get_opt", arity = 2, cost = 1)]
pub fn bif_dist_ctrl_get_opt_2(_dhandle: Term, _opt: Term) -> Result<Term, Exception> {
    Err(badarg())
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dist_ctrl_get_opt", arity = 2, cost = 1)]
pub fn bif_dist_ctrl_get_opt_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_badarg(call, args)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dist_ctrl_set_opt", arity = 3, cost = 1)]
pub fn bif_dist_ctrl_set_opt_3(_dhandle: Term, _opt: Term, _val: Term) -> Result<Term, Exception> {
    Err(badarg())
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dist_ctrl_set_opt", arity = 3, cost = 1)]
pub fn bif_dist_ctrl_set_opt_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_badarg(call, args)
}

/// `erlang:dist_get_stat(DHandle) -> {ok, Received, Sent, Pending}`.
///
/// OTP returns the live in/out byte counters and the pending output-queue
/// size for a distribution channel, looked up from `DHandle` via
/// `erts_dhandle_to_dist_entry`; an unrecognised or stale handle raises
/// `badarg` (`erts/emulator/beam/dist.c:4488` `dist_get_stat_1`). Its sole
/// caller is `dist_util:getstat/1`, the generic distribution supervision loop
/// that decides whether a connection needs a keep-alive tick.
///
/// DREAM never runs `dist_util`: distribution is carried by
/// `dreamvm-distribution` + erly-erldist directly, so the OTP-default
/// `inet_tcp_dist` / `inet_tls_dist` controller gen_servers (and the
/// `dist_util` loop that drives them) are never entered -- the same reason
/// the sibling `dist_ctrl_*` BIFs above are honest `badarg` stubs. There is
/// no `DHandle` reachable from DREAM bytecode that names a tracked channel,
/// so every call raises `badarg`, matching OTP's behaviour for an
/// unrecognised handle. A caller reaching this in DREAM is itself a bug.
///
/// OTP source: `erts/emulator/beam/dist.c:4488` (`dist_get_stat_1`);
/// `lib/kernel/src/dist_util.erl` `getstat/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dist_get_stat", arity = 1, cost = 1)]
pub fn bif_dist_get_stat_1(_dhandle: Term) -> Result<Term, Exception> {
    Err(badarg())
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dist_get_stat", arity = 1, cost = 1)]
pub fn bif_dist_get_stat_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_badarg(call, args)
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;

    fn make_term() -> Term {
        Term::int(0)
    }

    #[test]
    fn input_handler_returns_badarg() {
        assert!(bif_dist_ctrl_input_handler_2_inner(make_term(), make_term()).is_err());
    }

    #[test]
    fn put_data_returns_badarg() {
        assert!(bif_dist_ctrl_put_data_2_inner(make_term(), make_term()).is_err());
    }

    #[test]
    fn get_data_returns_badarg() {
        assert!(bif_dist_ctrl_get_data_1_inner(make_term()).is_err());
    }

    #[test]
    fn get_data_notification_returns_badarg() {
        assert!(bif_dist_ctrl_get_data_notification_1_inner(make_term()).is_err());
    }

    #[test]
    fn get_opt_returns_badarg() {
        assert!(bif_dist_ctrl_get_opt_2_inner(make_term(), make_term()).is_err());
    }

    #[test]
    fn set_opt_returns_badarg() {
        assert!(bif_dist_ctrl_set_opt_3_inner(make_term(), make_term(), make_term()).is_err());
    }

    #[test]
    fn dist_get_stat_returns_badarg() {
        // DREAM never enters dist_util; no DHandle is reachable, so the BIF
        // raises badarg for any argument -- matching OTP's behaviour for an
        // unrecognised dist handle.
        assert!(bif_dist_get_stat_1_inner(make_term()).is_err());
    }
}
