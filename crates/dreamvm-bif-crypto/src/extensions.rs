//! The `dream_extensions` capability read path for crypto (ADR 0037).
//!
//! Some BEAM-visible crypto surface exceeds the pinned OTP -- the generic
//! `aes_ofb` cipher alias, which OTP 29.0.1 has no provider for. Such surface is
//! a DREAM *extension*: off by default so a default VM is OTP-faithful, on only
//! when the VM was constructed with the `dream_extensions` capability.
//!
//! The capability is a per-VM construction-time flag the scheduler installs into
//! [`dreamvm_resources::vm_settings::VmSettings`] each slot (ADR 0037's effect
//! gate). Crypto BIFs read it on their cold argument-resolution paths. A direct
//! synchronous-BIF test with no scheduler reads the process-wide settings
//! fallback, whose default is likewise off.

/// Whether the current VM enabled the `dream_extensions` capability (ADR 0037).
///
/// `false` on every default/production VM, so a BEAM-visible extension gated on
/// this stays absent and the VM matches the pinned OTP.
#[must_use]
pub(crate) fn dream_extensions_enabled() -> bool {
    dreamvm_resources::vm_settings::with_current_or_fallback(|settings| {
        settings.dream_extensions_enabled()
    })
}
