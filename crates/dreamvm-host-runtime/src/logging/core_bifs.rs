#![forbid(unsafe_code)]
//! `CoreBifRegistration` entries for OTP logger forwarding and `error_logger:warning_map/0`.

use dreamvm_bif_macro::bif;
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal};
use dreamvm_core_heap::binary::read_binary;
use dreamvm_core_word::{ATOM_OK, RawWord};

use crate::logging::{WarningMapMode, backend, event};

/// `dreamvm_internal:emit_log_event/1`: forwards an ETF-encoded log event.
///
/// stability: internal
#[bif(raw, module = "dreamvm_internal", name = "emit_log_event", arity = 1)]
fn emit_log_event<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [payload_val] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let read = env.turn_read();
    let mut work_bytes = 0;
    if let Some(bv) = read_binary(&read, read.brand(payload_val.raw(BIF_RAW))) {
        work_bytes = decoded_work_bytes(bv.as_slice());
        if let Ok(term) = erly_etf::decode_with_prefix(bv.as_slice())
            && let Some(ev) = event::from_etf_event(&term)
        {
            backend::emit(ev);
        }
    }
    // Decoding and rendering run inline; bill them to the caller's slice in
    // proportion to the event so a log storm cannot starve the scheduler.
    env.ctx.charge_bytes(work_bytes);
    BifRet::ok(BifVal::from_raw_unchecked_call(
        BIF_RAW,
        RawWord::atom(ATOM_OK),
    ))
}

/// The bytes decoding `payload` handles. A compressed term (`131, 80`) inflates
/// to the size its header declares, which the decoder checks against the
/// stream, so the header bounds the work; deflate cannot expand input by more
/// than 1032 times, which bounds what a header that overstates it can cost.
fn decoded_work_bytes(payload: &[u8]) -> usize {
    const MAX_DEFLATE_RATIO: usize = 1032;
    match payload {
        [131, 80, a, b, c, d, ..] => {
            let declared = u32::from_be_bytes([*a, *b, *c, *d]) as usize;
            declared.clamp(
                payload.len(),
                payload.len().saturating_mul(MAX_DEFLATE_RATIO),
            )
        }
        _ => payload.len(),
    }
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
    let atom = env.meta.atoms.intern(name);
    BifRet::ok(BifVal::from_raw_unchecked_call(
        BIF_RAW,
        RawWord::atom(atom),
    ))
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
        reentrant: None,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::cbif_warning_map"),
    }
}

/// Link anchor retaining logging `CoreBifRegistration`s in the assembled VM.
#[doc(hidden)]
#[must_use]
pub fn core_bif_link_anchor() -> usize {
    let fns = [
        emit_log_event_shim as *const (),
        cbif_warning_map as *const (),
    ];
    core::hint::black_box(fns).len()
}

#[cfg(test)]
mod tests {
    use super::decoded_work_bytes;

    #[test]
    fn work_follows_the_inflated_size_of_a_compressed_event() {
        // An uncompressed event costs its own length.
        assert_eq!(decoded_work_bytes(&[131, 100, 0, 2, b'o', b'k']), 6);
        // A compressed one costs what it inflates to, not the bytes it travels in.
        let mut small = vec![131, 80, 0, 0, 0x10, 0x00];
        small.resize(40, 0);
        assert_eq!(decoded_work_bytes(&small), 4096);
        // A header that overstates the size is bounded by what deflate can produce.
        let mut forged = vec![131, 80, 0xff, 0xff, 0xff, 0xff];
        forged.resize(40, 0);
        assert_eq!(decoded_work_bytes(&forged), 40 * 1032);
        // Too short to carry a size.
        assert_eq!(decoded_work_bytes(&[131, 80, 0]), 3);
    }
}
