#![forbid(unsafe_code)]

//! `dreamvm:code_info/0,1`: non-blocking `< 200 µs` live code-generation, native `dylib_gen`,
//! lingering `old`-code PID, and `layout_hash` diagnostics (`ADR 0066`).
//!
//! `dreamvm:code_info/0,1` never invokes `sys:get_state/2` or blocks running actors; it reads
//! published [`CodeServer`], [`PidSlotDirectory`], [`CoreBifRegistry`], and [`dreamvm_resources`]
//! snapshots directly.

use dreamvm_bif_macro::bif;
use dreamvm_core_actor::LingeringCodeProcess;
use dreamvm_core_bif::BifVal;
use dreamvm_core_bif::compat_v1_shim::{
    CompatBifArgs, CompatBuildErr, CompatBuilt, CompatExceptionSpec, CompatNativeBuild,
    CompatNativeCall, CompatOutcome,
};
use dreamvm_core_bif::registry::CoreBifRegistry;
use dreamvm_core_word::RawWord;
use dreamvm_nif::imports::registered_imports;
use dreamvm_resources::{
    LoadedDevCrateInfo, dev_dynamic_beam_imports_snapshot, dev_loaded_crates_snapshot,
    dev_resource_layouts_snapshot,
};

use crate::core_host::lookup_atom_existing;
use crate::native_children::NativeChildHost;

fn pid_built<'call>(pid: RawWord) -> CompatBuilt<'call> {
    CompatBuilt::from_bif_val(BifVal::from_raw_unchecked_call(pid))
}

fn collect_dangling_imports(call: &CompatNativeCall<'_>) -> Vec<(String, String, u32)> {
    let Some(code) = call
        .with_atoms(NativeChildHost::for_vm)
        .and_then(|host| host.node.core().current_code_server())
    else {
        return Vec::new();
    };
    call.with_atoms(|atoms| {
        let mut out = Vec::new();
        for import in registered_imports() {
            let Some(loaded) =
                lookup_atom_existing(atoms, import.module).and_then(|m| code.get_active(m))
            else {
                continue;
            };
            let exported = lookup_atom_existing(atoms, import.function)
                .zip(u8::try_from(import.arity).ok())
                .is_some_and(|(function, arity)| loaded.find_export(function, arity).is_some());
            if !exported {
                out.push((
                    import.module.to_owned(),
                    import.function.to_owned(),
                    import.arity,
                ));
            }
        }
        for (mod_name, fun_name, arity) in dev_dynamic_beam_imports_snapshot() {
            let Some(loaded) =
                lookup_atom_existing(atoms, &mod_name).and_then(|m| code.get_active(m))
            else {
                continue;
            };
            let exported = lookup_atom_existing(atoms, &fun_name)
                .zip(u8::try_from(arity).ok())
                .is_some_and(|(function, a)| loaded.find_export(function, a).is_some());
            let triple = (mod_name, fun_name, arity);
            if !exported && !out.contains(&triple) {
                out.push(triple);
            }
        }
        out
    })
}

fn merged_native_crates() -> Vec<LoadedDevCrateInfo> {
    let mut crates = dev_loaded_crates_snapshot();
    for summary in CoreBifRegistry::dev_crate_generations() {
        if !crates.iter().any(|c| c.crate_name == summary.crate_name) {
            crates.push(LoadedDevCrateInfo {
                crate_name: summary.crate_name.to_owned(),
                current_gen: summary.dylib_gen,
                retained_generations: summary.dylib_gen,
                total_pinned_bytes: 0,
                modules: Vec::new(),
            });
        }
    }
    crates.sort_by(|a, b| a.crate_name.cmp(&b.crate_name));
    crates
}

fn build_crate_entry<'call>(
    b: &mut CompatNativeBuild<'_, 'call>,
    info: &LoadedDevCrateInfo,
) -> Result<CompatBuilt<'call>, CompatBuildErr> {
    let mut mod_terms = Vec::with_capacity(info.modules.len());
    for m in &info.modules {
        mod_terms.push(b.bytes(m.as_bytes())?);
    }
    let modules = b.proper_list(&mod_terms)?;
    let pairs = [
        (
            b.atom_str("generation")?,
            b.u64(u64::from(info.current_gen))?,
        ),
        (b.atom_str("modules")?, modules),
        (b.atom_str("name")?, b.bytes(info.crate_name.as_bytes())?),
        (b.atom_str("pinned_bytes")?, b.u64(info.total_pinned_bytes)?),
        (
            b.atom_str("retained_generations")?,
            b.u64(u64::from(info.retained_generations))?,
        ),
    ];
    b.map_from_pairs(&pairs)
}

fn unpack_cur_mfa(packed: u64) -> Option<(u32, u32, u8)> {
    if (packed & (1u64 << 63)) == 0 {
        return None;
    }
    let arity = ((packed >> 48) & 0xFF) as u8;
    let m_atom = ((packed >> 24) & 0xFF_FFFF) as u32;
    let f_atom = (packed & 0xFF_FFFF) as u32;
    Some((m_atom, f_atom, arity))
}

/// `dreamvm:code_info/0`: non-blocking summary of old BEAM modules, dev-reloaded native crates,
/// resource layouts, stale handles, and dangling imports.
///
/// stability: experimental
#[bif(module = "dreamvm", name = "code_info", arity = 0, cost = 4)]
fn dreamvm_code_info_all<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let host = call.with_atoms(NativeChildHost::for_vm);
    let code = host
        .as_ref()
        .and_then(|h| h.node.core().current_code_server());

    let dev_reload = code.as_ref().is_some_and(|cs| cs.is_dev_reload_enabled());
    let dev_epoch = code.as_ref().map_or(0, |cs| cs.dev_epoch());

    let old_module_names: Vec<String> = match code.as_ref() {
        Some(cs) => call.with_atoms(|atoms| {
            cs.modules_with_old_code()
                .into_iter()
                .filter_map(|(mod_atom, _)| atoms.resolve(mod_atom))
                .collect()
        }),
        None => Vec::new(),
    };

    let active_layouts = dev_resource_layouts_snapshot();
    let stale_resources: u64 = match code.as_ref() {
        Some(cs) if !active_layouts.is_empty() => {
            let live = cs.resources.live_dev_resources();
            live.into_iter()
                .filter(|slot| {
                    active_layouts
                        .iter()
                        .find(|m| m.type_name == slot.layout.type_name)
                        .is_some_and(|m| m.layout_hash != slot.layout.layout_hash)
                })
                .count() as u64
        }
        _ => 0,
    };

    let crates = merged_native_crates();
    let dangling = collect_dangling_imports(call);

    call.return_built(|b| {
        let mut old_mods = Vec::with_capacity(old_module_names.len());
        for name in &old_module_names {
            old_mods.push(b.atom_str(name)?);
        }
        let old_modules = b.proper_list(&old_mods)?;

        let mut crate_entries = Vec::with_capacity(crates.len());
        for c in &crates {
            crate_entries.push(build_crate_entry(b, c)?);
        }
        let native_crates = b.proper_list(&crate_entries)?;

        let mut layout_entries = Vec::with_capacity(active_layouts.len());
        for meta in &active_layouts {
            let pairs = [
                (b.atom_str("generation")?, b.u64(u64::from(meta.dylib_gen))?),
                (b.atom_str("layout_hash")?, b.u64(meta.layout_hash)?),
                (b.atom_str("name")?, b.atom_str(meta.type_name)?),
            ];
            layout_entries.push(b.map_from_pairs(&pairs)?);
        }
        let resource_layouts = b.proper_list(&layout_entries)?;

        let mut dangling_entries = Vec::with_capacity(dangling.len());
        for (m, f, a) in &dangling {
            let pairs = [
                (b.atom_str("arity")?, b.u64(u64::from(*a))?),
                (b.atom_str("function")?, b.bytes(f.as_bytes())?),
                (b.atom_str("module")?, b.bytes(m.as_bytes())?),
            ];
            dangling_entries.push(b.map_from_pairs(&pairs)?);
        }
        let dangling_imports = b.proper_list(&dangling_entries)?;

        let pairs = [
            (b.atom_str("dangling_imports")?, dangling_imports),
            (b.atom_str("dev_epoch")?, b.u64(dev_epoch)?),
            (
                b.atom_str("dev_reload")?,
                b.atom_str(if dev_reload { "true" } else { "false" })?,
            ),
            (b.atom_str("native_crates")?, native_crates),
            (b.atom_str("old_modules")?, old_modules),
            (b.atom_str("resource_layouts")?, resource_layouts),
            (b.atom_str("stale_resources")?, b.u64(stale_resources)?),
        ];
        b.map_from_pairs(&pairs)
    })
}

struct ResolvedLingeringSite {
    pid: RawWord,
    mfa: Option<(String, String, u8)>,
    file: Option<Vec<u8>>,
    line: u32,
    direct_active: bool,
}

/// `dreamvm:code_info/1`: non-blocking inspection of one BEAM module atom or native crate name.
///
/// Raises `badarg` when the argument is neither an atom nor a binary; returns `undefined` when
/// no loaded module or dev crate matches.
///
/// stability: experimental
#[bif(module = "dreamvm", name = "code_info", arity = 1, cost = 4)]
fn dreamvm_code_info_one<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(arg) = args.get(0) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let target_str = if let Some(a) = arg.as_atom_str() {
        a
    } else if let Some(bytes) = arg.as_aligned_bytes() {
        match core::str::from_utf8(&bytes) {
            Ok(s) => s.to_owned(),
            Err(_) => return call.return_atom_str("undefined"),
        }
    } else {
        return call.raise(CompatExceptionSpec::Badarg);
    };

    let host = call.with_atoms(NativeChildHost::for_vm);
    if let Some(host_ref) = host.as_ref()
        && let Some(cs) = host_ref.node.core().current_code_server()
    {
        let mod_lookup = call.with_atoms(|atoms| {
            let mod_atom = lookup_atom_existing(atoms, &target_str)?;
            let (curr_id, old_id) = cs.module_versions_info(mod_atom)?;
            let lingering: Vec<LingeringCodeProcess> = match old_id {
                Some(oid) => host_ref
                    .node
                    .core()
                    .inner
                    .dir
                    .lingering_processes_for_mod_id(oid),
                None => Vec::new(),
            };
            let old_mod = old_id.and_then(|oid| cs.get_arc_by_id(oid).cloned());
            let mut sites = Vec::with_capacity(lingering.len());
            for proc_entry in lingering {
                let mfa = unpack_cur_mfa(proc_entry.cur_mfa_packed)
                    .and_then(|(m, f, a)| Some((atoms.resolve(m)?, atoms.resolve(f)?, a)));
                let (file, line) = match old_mod.as_ref() {
                    Some(m) if proc_entry.pc > 0 => match m.source_location(proc_entry.pc) {
                        Some((fb, ln)) => ((!fb.is_empty()).then(|| fb.to_vec()), ln),
                        None => (None, 0),
                    },
                    _ => (None, 0),
                };
                sites.push(ResolvedLingeringSite {
                    pid: proc_entry.pid,
                    mfa,
                    file,
                    line,
                    direct_active: proc_entry.direct_active,
                });
            }
            Some((curr_id.is_some(), old_id.is_some(), sites))
        });

        if let Some((has_current, has_old_code, sites)) = mod_lookup {
            return call.return_built(|b| {
                let mut pids = Vec::with_capacity(sites.len());
                let mut site_maps = Vec::with_capacity(sites.len());
                for site in &sites {
                    pids.push(pid_built(site.pid));
                    let mfa_term = match &site.mfa {
                        Some((m, f, a)) => {
                            let ma = b.atom_str(m)?;
                            let fa = b.atom_str(f)?;
                            let ar = b.u64(u64::from(*a))?;
                            b.tuple(&[ma, fa, ar])?
                        }
                        None => b.atom_str("undefined")?,
                    };
                    let file_term = match &site.file {
                        Some(bytes) => b.bytes(bytes)?,
                        None => b.atom_str("undefined")?,
                    };
                    let site_pairs = [
                        (
                            b.atom_str("direct_active")?,
                            b.atom_str(if site.direct_active { "true" } else { "false" })?,
                        ),
                        (b.atom_str("file")?, file_term),
                        (b.atom_str("line")?, b.u64(u64::from(site.line))?),
                        (b.atom_str("mfa")?, mfa_term),
                        (b.atom_str("pid")?, pid_built(site.pid)),
                    ];
                    site_maps.push(b.map_from_pairs(&site_pairs)?);
                }
                let lingering_pids = b.proper_list(&pids)?;
                let lingering_sites = b.proper_list(&site_maps)?;
                let pairs = [
                    (
                        b.atom_str("has_current")?,
                        b.atom_str(if has_current { "true" } else { "false" })?,
                    ),
                    (
                        b.atom_str("has_old_code")?,
                        b.atom_str(if has_old_code { "true" } else { "false" })?,
                    ),
                    (b.atom_str("kind")?, b.atom_str("beam_module")?),
                    (b.atom_str("lingering_pids")?, lingering_pids),
                    (b.atom_str("lingering_sites")?, lingering_sites),
                    (b.atom_str("module")?, b.atom_str(&target_str)?),
                ];
                b.map_from_pairs(&pairs)
            });
        }
    }

    if let Some(crate_info) = merged_native_crates()
        .into_iter()
        .find(|c| c.crate_name == target_str)
    {
        return call.return_built(|b| {
            let mut mod_terms = Vec::with_capacity(crate_info.modules.len());
            for m in &crate_info.modules {
                mod_terms.push(b.bytes(m.as_bytes())?);
            }
            let modules = b.proper_list(&mod_terms)?;
            let pairs = [
                (
                    b.atom_str("generation")?,
                    b.u64(u64::from(crate_info.current_gen))?,
                ),
                (b.atom_str("kind")?, b.atom_str("native_crate")?),
                (b.atom_str("modules")?, modules),
                (
                    b.atom_str("name")?,
                    b.bytes(crate_info.crate_name.as_bytes())?,
                ),
                (
                    b.atom_str("pinned_bytes")?,
                    b.u64(crate_info.total_pinned_bytes)?,
                ),
                (
                    b.atom_str("retained_generations")?,
                    b.u64(u64::from(crate_info.retained_generations))?,
                ),
            ];
            b.map_from_pairs(&pairs)
        });
    }

    call.return_atom_str("undefined")
}

/// Keeps the `dreamvm:code_info/0,1` registrations linked into every VM that uses this crate.
pub(crate) fn link_anchor() -> usize {
    core::hint::black_box([
        dreamvm_code_info_all_shim as *const (),
        dreamvm_code_info_one_shim as *const (),
    ])
    .len()
}
