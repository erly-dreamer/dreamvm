//! Pointer-free fingerprinting of the BIF inventory used by object lowering.

use dreamvm_bif_erlang::BifTable;
use dreamvm_native_code::Fingerprint;

/// Fingerprint the exact dense BIF inventory consumed by native lowering.
///
/// The index, MFA, implementation identity, origin, capability, lookup
/// round-trip, trap contract, and wrapper requirement all affect generated
/// code admission.
///
/// # Errors
///
/// Returns the first missing dense table row.
pub fn static_bif_abi_fingerprint(
    table: &BifTable,
) -> Result<Fingerprint, StaticBifInventoryError> {
    table
        .abi_fingerprint()
        .map(|fingerprint| Fingerprint::new(*fingerprint.as_bytes()))
}

/// Why the current executable's BIF inventory cannot be fingerprinted.
pub type StaticBifInventoryError = dreamvm_bif_erlang::BifAbiFingerprintError;
