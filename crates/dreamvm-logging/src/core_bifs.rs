//! Micro-Core `CoreBifRegistration` entries for OTP logger forwarding and `error_logger:warning_map/0`.

use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::{BifErr, BifRet, BifVal};
use dreamvm_core_heap::binary::read_binary;
use dreamvm_core_word::{ATOM_OK, RawWord};

use crate::{WarningMapMode, backend, event};

/// `dreamvm_internal:emit_log_event/1`: forwards an ETF-encoded log event.
///
/// stability: internal
fn cbif_emit_log_event<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [payload_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let read = env.turn_read();
    if let Some(bv) = read_binary(&read, read.brand(payload_val.raw()))
        && let Ok(term) = erly_etf::decode_with_prefix(bv.as_slice())
        && let Some(ev) = event::from_etf_event(&term)
    {
        backend::emit(ev);
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_OK)))
}

fn cbif_warning_map<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArity);
    }
    let name = match dreamvm_resources::vm_settings::with_current_or_fallback(|s| s.warning_map()) {
        WarningMapMode::Info => "info",
        WarningMapMode::Error => "error",
        WarningMapMode::Warning => "warning",
    };
    let atom = env.atoms.intern(name);
    BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(atom)))
}

inventory::submit! {
    CoreBifRegistration {
        module: "dreamvm_internal",
        function: "emit_log_event",
        arity: 1,
        base_cost: 2,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_emit_log_event,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_emit_log_event"),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "error_logger",
        function: "warning_map",
        arity: 0,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_warning_map,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_warning_map"),
    }
}

/// Link anchor retaining logging `CoreBifRegistration`s in the assembled VM.
#[doc(hidden)]
#[must_use]
pub fn core_bif_link_anchor() -> usize {
    let fns = [
        cbif_emit_log_event as *const (),
        cbif_warning_map as *const (),
    ];
    core::hint::black_box(fns).len()
}
