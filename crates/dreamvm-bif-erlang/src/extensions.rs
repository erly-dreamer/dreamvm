//! The `dream_extensions` capability read path for the `erlang` BIF surface.
//!
//! ADR 0037: a BEAM-visible surface is an *extension* -- and must be gated --
//! whenever a pure-BEAM program can observe DREAM behaving differently from the
//! pinned OTP. "An accepted argument OTP rejects" is one of the named forms, so
//! `erlang:binary_to_term/2`'s `{max_term_depth, N}` / `{max_term_size, M}`
//! options belong behind this flag: OTP's option list is exactly
//! `safe | used`, and anything else is `badarg`.
//!
//! Default-off is the point. Without the gate, code written against DREAM
//! passes an option that crashes on production OTP -- the adoption footgun ADR
//! 0037 exists to prevent, in the direction where DREAM does *more* rather than
//! less.
//!
//! The capability is a per-VM construction-time flag the scheduler installs
//! into [`dreamvm_resources::vm_settings::VmSettings`] each slot. A direct
//! synchronous-BIF test with no scheduler reads the process-wide settings
//! fallback, whose default is likewise off.

/// Whether the current VM enabled the `dream_extensions` capability.
///
/// `false` on every default and production VM, so a BEAM-visible extension
/// gated on this stays absent and the VM matches the pinned OTP.
#[must_use]
pub(crate) fn dream_extensions_enabled() -> bool {
    dreamvm_resources::vm_settings::with_current_or_fallback(|settings| {
        settings.dream_extensions_enabled()
    })
}
