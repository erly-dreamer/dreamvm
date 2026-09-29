//! `erlang:dist_ctrl_*` BIFs: the API a custom distribution-transport
//! controller process speaks to the ERTS dist subsystem.
//!
//! DREAM does not implement custom dist transports: it runs distribution
//! via `dreamvm-distribution` + erly-erldist directly. The OTP-default
//! `inet_tcp_dist` / `inet_tls_dist` controllers call these BIFs in their
//! gen_server bodies; DREAM never enters that code path.
//!
//! These stubs preserve OTP's failure on a node with no distribution handle:
//! most controller calls raise `notsup`, while `put_data/2` and
//! `dist_get_stat/1` raise `badarg`. A caller reaching them in DREAM has no
//! custom transport to operate on.

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_error<'call>(
    call: &mut NativeCall<'call>,
    reason: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(reason)
        .expect("a dist controller stub leaves the exception terminal available")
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
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_error(call, ExceptionSpec::ErrorName("notsup"))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dist_ctrl_put_data", arity = 2, cost = 1)]
pub fn bif_dist_ctrl_put_data_2_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_error(call, ExceptionSpec::Badarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dist_ctrl_get_data", arity = 1, cost = 1)]
pub fn bif_dist_ctrl_get_data_1_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_error(call, ExceptionSpec::ErrorName("notsup"))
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
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_error(call, ExceptionSpec::ErrorName("notsup"))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dist_ctrl_get_opt", arity = 2, cost = 1)]
pub fn bif_dist_ctrl_get_opt_2_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_error(call, ExceptionSpec::ErrorName("notsup"))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dist_ctrl_set_opt", arity = 3, cost = 1)]
pub fn bif_dist_ctrl_set_opt_3_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_error(call, ExceptionSpec::ErrorName("notsup"))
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
/// the sibling `dist_ctrl_*` BIFs above preserve their OTP `notsup` reason.
/// There is no `DHandle` reachable from DREAM bytecode that names a tracked
/// channel, so this call raises `badarg` for an unrecognised handle.
///
/// OTP source: `erts/emulator/beam/dist.c:4488` (`dist_get_stat_1`);
/// `lib/kernel/src/dist_util.erl` `getstat/1`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "erlang", name = "dist_get_stat", arity = 1, cost = 1)]
pub fn bif_dist_get_stat_1_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_error(call, ExceptionSpec::Badarg)
}
