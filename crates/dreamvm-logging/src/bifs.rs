//! Lexical native entry points for OTP's logging bridge.
//!
//! `error_logger:get_format_depth/0` and `limit_term/1` are ordinary OTP
//! bytecode. Keeping them in `error_logger.beam` preserves its live application
//! environment lookup, invalid-value `case_clause`, and `io_lib:limit_term/2`
//! behavior. Only OTP's `warning_map/0` NIF stub is intercepted here.

use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};
use erly_symbols::Atom;

use crate::{backend, event};

/// The current VM's `error_logger` warning-map mode, set by `+W` at boot.
pub use dreamvm_resources::vm_settings::WarningMapMode;

/// Set the `+W` mode on the VM active on this thread.
pub fn set_warning_map(mode: WarningMapMode) {
    dreamvm_resources::vm_settings::with_current_or_fallback(|settings| {
        settings.set_warning_map(mode);
    });
}

/// Forward one allowed OTP logger event into DREAM's host backend.
///
/// The first-party `dreamvm_log_handler` passes `term_to_binary(LogEvent)` so
/// this native entry never borrows resident map storage or reconstructs an
/// owning term. An undecodable or malformed private payload is ignored, as
/// malformed event maps were in the previous bridge.
///
/// stability: internal
#[dreamvm_bif_macro::bif(
    module = "dreamvm_internal",
    name = "emit_log_event",
    arity = 1,
    cost = 2
)]
pub fn bif_dreamvm_internal_emit_log_event_1<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let payload = args
        .with_term_ref(0, |value| value.as_binary_bytes())
        .ok()
        .and_then(Result::ok)
        .flatten();
    if let Some(payload) = payload {
        if let Ok(term) = erly_etf::decode_with_prefix(&payload) {
            if let Some(event) = event::from_etf_event(&term) {
                backend::emit(event);
            }
        }
    }
    call.return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("exception terminal")
        })
}

/// OTP's `error_logger:warning_map/0` NIF stub.
#[dreamvm_bif_macro::bif(module = "error_logger", name = "warning_map", arity = 0, cost = 1)]
pub fn bif_error_logger_warning_map_0<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let name = match dreamvm_resources::vm_settings::with_current_or_fallback(|settings| {
        settings.warning_map()
    }) {
        WarningMapMode::Info => "info",
        WarningMapMode::Error => "error",
        WarningMapMode::Warning => "warning",
    };
    call.return_atom(args, Atom::known(name))
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("exception terminal")
        })
}
