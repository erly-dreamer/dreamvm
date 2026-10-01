//! Destination-owned projection of executable build provenance.

use dreamvm_bif_traits::{
    BifArgs, ExceptionSpec, NativeBuild, NativeBuilt, NativeCall, NativeCallInstallRejection,
    NativeOutcome,
};
use dreamvm_resources::{ApplicationBuildInfo, NativeCrate, build_info};
use dreamvm_term::RegionSetTermBuildRejection;
use erly_symbols::Atom;

fn binary<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    value: &str,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(value.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    bytes.extend_from_slice(value.as_bytes());
    builder.binary(bytes)
}

fn optional_binary<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    value: Option<&str>,
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    match value {
        Some(value) => binary(builder, value),
        None => builder.atom(Atom::known("undefined")),
    }
}

fn applications<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    values: &[ApplicationBuildInfo],
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let mut list = builder.nil()?;
    for application in values.iter().rev() {
        let name = binary(builder, &application.name)?;
        let sha256 = binary(builder, &application.sha256)?;
        let version = binary(builder, &application.version)?;
        let entry = builder.ordered_atom_map(&[
            (Atom::known("name"), name),
            (Atom::known("sha256"), sha256),
            (Atom::known("version"), version),
        ])?;
        list = builder.cons(entry, list)?;
    }
    Ok(list)
}

fn natives<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    values: &[NativeCrate],
) -> Result<NativeBuilt<'build>, RegionSetTermBuildRejection> {
    let mut list = builder.nil()?;
    for native in values.iter().rev() {
        let name = binary(builder, &native.name)?;
        let rustler_shim = builder.atom(Atom::known(if native.rustler_shim {
            "true"
        } else {
            "false"
        }))?;
        let source = binary(builder, &native.source)?;
        let entry = builder.ordered_atom_map(&[
            (Atom::known("name"), name),
            (Atom::known("rustler_shim"), rustler_shim),
            (Atom::known("source"), source),
        ])?;
        list = builder.cons(entry, list)?;
    }
    Ok(list)
}

fn result<'build>(
    builder: &mut NativeBuild<'_, 'build>,
) -> Result<(), RegionSetTermBuildRejection> {
    let info = build_info();
    let application_bundle_sha256 = optional_binary(
        builder,
        info.and_then(|value| value.application_bundle_sha256.as_deref()),
    )?;
    let applications = match info {
        Some(info) => applications(builder, &info.applications)?,
        None => builder.nil()?,
    };
    let elixir_archive_sha256 = optional_binary(
        builder,
        info.and_then(|value| value.elixir_archive_sha256.as_deref()),
    )?;
    let generated = builder.atom(Atom::known(if info.is_some() { "true" } else { "false" }))?;
    let lockfile_sha256 =
        optional_binary(builder, info.map(|value| value.lockfile_sha256.as_str()))?;
    let manifest_sha256 =
        optional_binary(builder, info.map(|value| value.manifest_sha256.as_str()))?;
    let natives = match info {
        Some(info) => natives(builder, &info.natives)?,
        None => builder.nil()?,
    };
    let otp_archive_sha256 = optional_binary(
        builder,
        info.and_then(|value| value.otp_archive_sha256.as_deref()),
    )?;
    let runtime_profile =
        optional_binary(builder, info.map(|value| value.runtime_profile.as_str()))?;
    let rust_target = optional_binary(builder, info.map(|value| value.rust_target.as_str()))?;
    let map = builder.ordered_atom_map(&[
        (
            Atom::known("application_bundle_sha256"),
            application_bundle_sha256,
        ),
        (Atom::known("applications"), applications),
        (Atom::known("elixir_archive_sha256"), elixir_archive_sha256),
        (Atom::known("generated"), generated),
        (Atom::known("lockfile_sha256"), lockfile_sha256),
        (Atom::known("manifest_sha256"), manifest_sha256),
        (Atom::known("natives"), natives),
        (Atom::known("otp_archive_sha256"), otp_archive_sha256),
        (Atom::known("runtime_profile"), runtime_profile),
        (Atom::known("rust_target"), rust_target),
    ])?;
    builder.select(map)
}

fn install_failure<'call>(
    call: &mut NativeCall<'call>,
    rejection: NativeCallInstallRejection,
) -> NativeOutcome<'call> {
    let exception = match rejection {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    call.raise(exception)
        .expect("a rejected build_info call leaves the exception terminal available")
}

/// Return executable provenance directly into the call's destination heap.
///
/// stability: experimental
#[dreamvm_bif_macro::bif(module = "dreamvm", name = "build_info", arity = 0, cost = 1)]
pub fn bif_dreamvm_build_info_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    match call.return_built(args, &[], result) {
        Ok(outcome) => outcome,
        Err(rejection) => install_failure(call, rejection),
    }
}
