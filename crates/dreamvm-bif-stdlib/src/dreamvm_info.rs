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

use dreamvm_bif_macro::bif;
use dreamvm_core_bif::{BifErr, BifRet, BifVal, CoreBifEnv};
use dreamvm_core_word::RawWord;
use dreamvm_resources::{
    ApplicationBuildInfo, NativeCrate, build_info, resource_info_all, resource_info_one,
};

/// A binary term, or `undefined` when the provenance field is unavailable.
fn optional_binary(
    env: &mut CoreBifEnv<'_, '_, '_>,
    value: Option<&str>,
) -> Result<RawWord, BifErr> {
    match value {
        Some(value) => env.alloc_bytes(value.as_bytes()),
        None => env.intern_atom("undefined"),
    }
}

fn application_entries(
    env: &mut CoreBifEnv<'_, '_, '_>,
    applications: &[ApplicationBuildInfo],
) -> Result<RawWord, BifErr> {
    let mut entries = Vec::with_capacity(applications.len());
    for application in applications {
        let pairs = [
            ("name", &application.name),
            ("sha256", &application.sha256),
            ("version", &application.version),
        ];
        let mut fields = Vec::with_capacity(pairs.len());
        for (key, value) in pairs {
            fields.push((env.intern_atom(key)?, env.alloc_bytes(value.as_bytes())?));
        }
        entries.push(env.alloc_map_from_pairs(&fields)?);
    }
    env.alloc_proper_list(&entries)
}

fn native_entries(
    env: &mut CoreBifEnv<'_, '_, '_>,
    natives: &[NativeCrate],
) -> Result<RawWord, BifErr> {
    let mut entries = Vec::with_capacity(natives.len());
    for native in natives {
        let fields = [
            (
                env.intern_atom("name")?,
                env.alloc_bytes(native.name.as_bytes())?,
            ),
            (
                env.intern_atom("rustler_shim")?,
                env.intern_atom(if native.rustler_shim { "true" } else { "false" })?,
            ),
            (
                env.intern_atom("source")?,
                env.alloc_bytes(native.source.as_bytes())?,
            ),
        ];
        entries.push(env.alloc_map_from_pairs(&fields)?);
    }
    env.alloc_proper_list(&entries)
}

/// `dreamvm:build_info/0`: the provenance a `dreamvm build` executable stamped.
///
/// stability: experimental
#[bif(module = "dreamvm", name = "build_info", arity = 0)]
fn dreamvm_build_info<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let info = build_info();
    let res = (|| -> Result<RawWord, BifErr> {
        let (applications, natives) = match info {
            Some(info) => (
                application_entries(env, &info.applications)?,
                native_entries(env, &info.natives)?,
            ),
            None => (RawWord::nil(), RawWord::nil()),
        };
        let fields = [
            (
                "application_bundle_sha256",
                optional_binary(
                    env,
                    info.and_then(|info| info.application_bundle_sha256.as_deref()),
                )?,
            ),
            ("applications", applications),
            (
                "elixir_archive_sha256",
                optional_binary(
                    env,
                    info.and_then(|info| info.elixir_archive_sha256.as_deref()),
                )?,
            ),
            (
                "generated",
                env.intern_atom(if info.is_some() { "true" } else { "false" })?,
            ),
            (
                "lockfile_sha256",
                optional_binary(env, info.map(|info| info.lockfile_sha256.as_str()))?,
            ),
            (
                "manifest_sha256",
                optional_binary(env, info.map(|info| info.manifest_sha256.as_str()))?,
            ),
            ("natives", natives),
            (
                "otp_archive_sha256",
                optional_binary(
                    env,
                    info.and_then(|info| info.otp_archive_sha256.as_deref()),
                )?,
            ),
            (
                "runtime_profile",
                optional_binary(env, info.map(|info| info.runtime_profile.as_str()))?,
            ),
            (
                "rust_target",
                optional_binary(env, info.map(|info| info.rust_target.as_str()))?,
            ),
        ];
        let mut pairs = Vec::with_capacity(fields.len());
        for (key, value) in fields {
            pairs.push((env.intern_atom(key)?, value));
        }
        env.alloc_map_from_pairs(&pairs)
    })();
    match res {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

/// `dreamvm:resource_info/0`: live counts per registered resource label.
///
/// stability: candidate
#[bif(module = "dreamvm", name = "resource_info", arity = 0)]
fn dreamvm_resource_info_all<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let counts = resource_info_all();
    let res = (|| -> Result<RawWord, BifErr> {
        let mut pairs = Vec::with_capacity(counts.len());
        for (name, count) in counts {
            pairs.push((env.intern_atom(name)?, env.alloc_u64(count as u64)));
        }
        env.alloc_map_from_pairs(&pairs)
    })();
    match res {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

/// `dreamvm:resource_info/1`: one label's live count, or `undefined`.
///
/// stability: candidate
#[bif(module = "dreamvm", name = "resource_info", arity = 1)]
fn dreamvm_resource_info_one<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(name) = args.first().and_then(|name| env.atom_str(name.raw())) else {
        return BifRet::err(BifErr::BadArg);
    };
    match resource_info_one(&name) {
        Some(count) => {
            let w = env.alloc_u64(count as u64);
            env.ret_raw(w)
        }
        None => env.ret_atom_str("undefined"),
    }
}

/// Link anchor retaining the `dreamvm:*` registrations in the assembled VM.
pub(crate) fn link_anchor() -> usize {
    let entries = [
        dreamvm_build_info_shim as *const (),
        dreamvm_resource_info_all_shim as *const (),
        dreamvm_resource_info_one_shim as *const (),
    ];
    core::hint::black_box(entries).len()
}
