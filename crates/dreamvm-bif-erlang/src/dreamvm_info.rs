//! `dreamvm:build_info/0` and `dreamvm:resource_info/0,1`: the first-party
//! observability functions that read process-wide registries.
//!
//! The `dreamvm` namespace is not an OTP module; pure-BEAM code never calls it,
//! so no differential oracle applies. Both functions describe the linked
//! executable rather than one VM, which is why they live beside the other
//! stateless BIFs and answer identically on every VM in the process:
//!
//! - `build_info/0` projects the provenance that a `dreamvm build` executable
//!   stamps through `dreamvm_cli::register_build_info`. A plain binary reports
//!   `generated => false`, `undefined` provenance fields, and empty lists.
//! - `resource_info/0,1` project the live counts of the resource types
//!   registered through `#[resource]`.
//!
//! `dreamvm:native_info/0,1` and `dreamvm:blocking_pool_info/0` need VM state
//! and are owned by the runtime crates.

use dreamvm_core_bif::compat_v1_shim::{
    CompatBifArgs, CompatBuildErr, CompatBuilt, CompatExceptionSpec, CompatNativeBuild,
    CompatNativeCall, CompatOutcome,
};
use dreamvm_resources::{
    ApplicationBuildInfo, NativeCrate, build_info, resource_info_all, resource_info_one,
};

/// A binary term, or `undefined` when the provenance field is unavailable.
fn optional_binary<'call>(
    b: &mut CompatNativeBuild<'_, 'call>,
    value: Option<&str>,
) -> Result<CompatBuilt<'call>, CompatBuildErr> {
    match value {
        Some(value) => b.bytes(value.as_bytes()),
        None => b.atom_str("undefined"),
    }
}

fn application_entries<'call>(
    b: &mut CompatNativeBuild<'_, 'call>,
    applications: &[ApplicationBuildInfo],
) -> Result<CompatBuilt<'call>, CompatBuildErr> {
    let mut entries = Vec::with_capacity(applications.len());
    for application in applications {
        let pairs = [
            ("name", &application.name),
            ("sha256", &application.sha256),
            ("version", &application.version),
        ];
        let mut fields = Vec::with_capacity(pairs.len());
        for (key, value) in pairs {
            fields.push((b.atom_str(key)?, b.bytes(value.as_bytes())?));
        }
        entries.push(b.map_from_pairs(&fields)?);
    }
    b.proper_list(&entries)
}

fn native_entries<'call>(
    b: &mut CompatNativeBuild<'_, 'call>,
    natives: &[NativeCrate],
) -> Result<CompatBuilt<'call>, CompatBuildErr> {
    let mut entries = Vec::with_capacity(natives.len());
    for native in natives {
        let fields = [
            (b.atom_str("name")?, b.bytes(native.name.as_bytes())?),
            (
                b.atom_str("rustler_shim")?,
                b.atom_str(if native.rustler_shim { "true" } else { "false" })?,
            ),
            (b.atom_str("source")?, b.bytes(native.source.as_bytes())?),
        ];
        entries.push(b.map_from_pairs(&fields)?);
    }
    b.proper_list(&entries)
}

/// `dreamvm:build_info/0`: the provenance a `dreamvm build` executable stamped.
///
/// stability: experimental
fn impl_dreamvm_build_info_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let info = build_info();
    call.return_built(|b| {
        let (applications, natives) = match info {
            Some(info) => (
                application_entries(b, &info.applications)?,
                native_entries(b, &info.natives)?,
            ),
            None => (b.proper_list(&[])?, b.proper_list(&[])?),
        };
        let fields = [
            (
                "application_bundle_sha256",
                optional_binary(
                    b,
                    info.and_then(|info| info.application_bundle_sha256.as_deref()),
                )?,
            ),
            ("applications", applications),
            (
                "elixir_archive_sha256",
                optional_binary(
                    b,
                    info.and_then(|info| info.elixir_archive_sha256.as_deref()),
                )?,
            ),
            (
                "generated",
                b.atom_str(if info.is_some() { "true" } else { "false" })?,
            ),
            (
                "lockfile_sha256",
                optional_binary(b, info.map(|info| info.lockfile_sha256.as_str()))?,
            ),
            (
                "manifest_sha256",
                optional_binary(b, info.map(|info| info.manifest_sha256.as_str()))?,
            ),
            ("natives", natives),
            (
                "otp_archive_sha256",
                optional_binary(b, info.and_then(|info| info.otp_archive_sha256.as_deref()))?,
            ),
            (
                "runtime_profile",
                optional_binary(b, info.map(|info| info.runtime_profile.as_str()))?,
            ),
            (
                "rust_target",
                optional_binary(b, info.map(|info| info.rust_target.as_str()))?,
            ),
        ];
        let mut pairs = Vec::with_capacity(fields.len());
        for (key, value) in fields {
            pairs.push((b.atom_str(key)?, value));
        }
        b.map_from_pairs(&pairs)
    })
}

/// `dreamvm:resource_info/0`: live counts per registered resource label.
///
/// stability: candidate
fn impl_dreamvm_resource_info_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let counts = resource_info_all();
    call.return_built(|b| {
        let mut pairs = Vec::with_capacity(counts.len());
        for (name, count) in counts {
            pairs.push((b.atom_str(name)?, b.u64(count as u64)?));
        }
        b.map_from_pairs(&pairs)
    })
}

/// `dreamvm:resource_info/1`: one label's live count, or `undefined`.
///
/// stability: candidate
fn impl_dreamvm_resource_info_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(name) = args.get(0).and_then(|name| name.as_atom_str()) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    match resource_info_one(&name) {
        Some(count) => call.return_u64(count as u64),
        None => call.return_atom_str("undefined"),
    }
}

stateless_bif!(
    cbif_build_info_0,
    impl_dreamvm_build_info_0,
    "dreamvm",
    "build_info",
    0
);
stateless_bif!(
    cbif_resource_info_0,
    impl_dreamvm_resource_info_0,
    "dreamvm",
    "resource_info",
    0
);
stateless_bif!(
    cbif_resource_info_1,
    impl_dreamvm_resource_info_1,
    "dreamvm",
    "resource_info",
    1
);

/// Link anchor retaining the `dreamvm:*` registrations in the assembled VM.
pub(crate) fn link_anchor() -> usize {
    let entries = [
        cbif_build_info_0 as *const (),
        cbif_resource_info_0 as *const (),
        cbif_resource_info_1 as *const (),
    ];
    core::hint::black_box(entries).len()
}
