//! Selected FIPS status and mode-setting NIFs.

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeOutcome,
};
use dreamvm_term::RegionSetTermProjectionRejection;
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

/// OTP `fips.c:enable_fips_mode` returns false when asked to enable FIPS on
/// a build without FIPS support, true when asked to disable it, and badarg
/// for a value other than the two Boolean atoms.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "enable_fips_mode_nif",
    arity = 1,
    cost = 1,
    visibility = "private_nif"
)]
pub fn bif_enable_fips_mode_nif_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let requested = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(atom))) if atom.as_str() == "true" => false,
        Ok(Ok(Some(atom))) if atom.as_str() == "false" => true,
        Ok(Ok(_)) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a rejected FIPS mode leaves the exception terminal available");
        }
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return call
                .raise(ExceptionSpec::SystemLimit)
                .expect("a rejected FIPS mode leaves the exception terminal available");
        }
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected FIPS mode leaves the exception terminal available");
        }
    };
    call.return_bool(args, requested).unwrap_or_else(|_| {
        call.raise(ExceptionSpec::SystemLimit)
            .expect("a rejected FIPS result leaves the exception terminal available")
    })
}
