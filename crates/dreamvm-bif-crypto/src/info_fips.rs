//! The selected `crypto:info_fips/0` NIF stub.

use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};
use erly_symbols::Atom;

/// Report the absence of an OpenSSL FIPS provider.
///
/// OTP `fips.c:info_fips` returns `not_supported` when built without
/// `FIPS_SUPPORT`. DREAM has no FIPS provider in either crypto backend.
#[dreamvm_bif_macro::bif(module = "crypto", name = "info_fips", arity = 0, cost = 1)]
pub fn bif_info_fips_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.return_atom(args, Atom::known("not_supported"))
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("a rejected FIPS result leaves the exception terminal available")
        })
}
