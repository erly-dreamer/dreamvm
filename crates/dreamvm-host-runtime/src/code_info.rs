#![forbid(unsafe_code)]

//! `dreamvm:code_info/0,1`: live code-generation, native `dylib_gen`, lingering `old`-code PID,
//! and `layout_hash` diagnostics (`ADR 0066`).
//!
//! `dreamvm:code_info/0,1` never invokes `sys:get_state/2` or sends actor RPCs; it reads
//! published [`CodeServer`], [`PidSlotDirectory`], [`CoreBifRegistry`], and [`dreamvm_resources`]
//! snapshots directly, under short read locks on those tables. Its cost is not flat: the
//! one-module detail with `old` code runs a lingering-process scan that takes each scheduler
//! shard's slot-table read lock and walks that shard's every slot. No wall-clock budget is
//! asserted here.

use std::sync::Arc;

use dreamvm_bif_macro::bif;
use dreamvm_core_actor::LingeringCodeProcess;
use dreamvm_core_bif::registry::{CoreBifRegistry, DevCrateBifSummary};
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal, CoreBifEnv};
use dreamvm_core_code::CodeServer;
use dreamvm_core_word::RawWord;
use dreamvm_nif::imports::registered_beam_module_imports;
use dreamvm_resources::{
    LoadedDevCrateInfo, dev_dynamic_beam_imports_snapshot, dev_loaded_crates_snapshot,
    dev_resource_layouts_snapshot,
};

use crate::core_host::lookup_atom_existing;
use crate::native_children::NativeChildHost;

fn collect_dangling_imports(
    env: &CoreBifEnv<'_, '_, '_>,
    code: Option<&Arc<CodeServer>>,
) -> Vec<(String, String, u32)> {
    let Some(code) = code else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for import in registered_beam_module_imports() {
        let Some(loaded) =
            lookup_atom_existing(env.meta.atoms, import.module).and_then(|m| code.get_active(m))
        else {
            continue;
        };
        let exported = lookup_atom_existing(env.meta.atoms, import.function)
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
            lookup_atom_existing(env.meta.atoms, &mod_name).and_then(|m| code.get_active(m))
        else {
            continue;
        };
        let exported = lookup_atom_existing(env.meta.atoms, &fun_name)
            .zip(u8::try_from(arity).ok())
            .is_some_and(|(function, a)| loaded.find_export(function, a).is_some());
        let triple = (mod_name, fun_name, arity);
        if !exported && !out.contains(&triple) {
            out.push(triple);
        }
    }
    out
}

fn merged_native_crates() -> Vec<LoadedDevCrateInfo> {
    merge_native_crates(
        dev_loaded_crates_snapshot(),
        &CoreBifRegistry::dev_crate_generations(),
    )
}

/// The loader's per-crate history, plus a row for each crate the BIF table
/// knows that the history does not yet cover.
///
/// The BIF table's generation is a caller-supplied tag, not a count of mapped
/// libraries, so such a row reports it as the current generation only. Its
/// retained-generation count and pinned bytes are the history's to supply and
/// read as zero until the history row exists.
fn merge_native_crates(
    mut crates: Vec<LoadedDevCrateInfo>,
    bif_crates: &[DevCrateBifSummary],
) -> Vec<LoadedDevCrateInfo> {
    for summary in bif_crates {
        if !crates.iter().any(|c| c.crate_name == summary.crate_name) {
            crates.push(LoadedDevCrateInfo {
                crate_name: summary.crate_name.to_owned(),
                current_gen: summary.dylib_gen,
                retained_generations: 0,
                total_pinned_bytes: 0,
                modules: Vec::new(),
            });
        }
    }
    crates.sort_by(|a, b| a.crate_name.cmp(&b.crate_name));
    crates
}

fn build_crate_entry(
    env: &mut CoreBifEnv<'_, '_, '_>,
    info: &LoadedDevCrateInfo,
) -> Result<RawWord, BifErr> {
    let pairs = crate_entry_pairs(env, info)?;
    env.alloc_map_from_pairs(&pairs)
}

/// The shared `LoadedDevCrateInfo` encoding used by both the `code_info/0` summary
/// entries and the `code_info/1` native-crate detail map.
fn crate_entry_pairs(
    env: &mut CoreBifEnv<'_, '_, '_>,
    info: &LoadedDevCrateInfo,
) -> Result<[(RawWord, RawWord); 5], BifErr> {
    let mut mod_terms = Vec::with_capacity(info.modules.len());
    for m in &info.modules {
        mod_terms.push(env.alloc_bytes(m.as_bytes())?);
    }
    let modules = env.alloc_proper_list(&mod_terms)?;
    Ok([
        (
            env.intern_atom("generation")?,
            env.alloc_u64(u64::from(info.current_gen)),
        ),
        (env.intern_atom("modules")?, modules),
        (
            env.intern_atom("name")?,
            env.alloc_bytes(info.crate_name.as_bytes())?,
        ),
        (
            env.intern_atom("pinned_bytes")?,
            env.alloc_u64(info.total_pinned_bytes),
        ),
        (
            env.intern_atom("retained_generations")?,
            env.alloc_u64(u64::from(info.retained_generations)),
        ),
    ])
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

fn build_code_info_all(env: &mut CoreBifEnv<'_, '_, '_>) -> Result<RawWord, BifErr> {
    let host = NativeChildHost::for_vm(env.meta.atoms);
    let code = host
        .as_ref()
        .and_then(|h| h.node.core().current_code_server());

    let dev_reload = code.as_ref().is_some_and(|cs| cs.is_dev_reload_enabled());
    let dev_epoch = code.as_ref().map_or(0, |cs| cs.dev_epoch());

    // Publish the name-sorted order the public report documents;
    // `modules_with_old_code` sorts by numeric atom ID instead.
    let mut old_module_names: Vec<String> = match code.as_ref() {
        Some(cs) => cs
            .modules_with_old_code()
            .into_iter()
            .filter_map(|(mod_atom, _)| env.meta.atoms.resolve(mod_atom))
            .collect(),
        None => Vec::new(),
    };
    old_module_names.sort();

    let active_layouts = dev_resource_layouts_snapshot();
    let stale_resources: u64 = match code.as_ref() {
        Some(cs) if !active_layouts.is_empty() => {
            let live = cs.resources.live_dev_resources();
            live.into_iter()
                .filter(|slot| {
                    // `active_layouts` is sorted by `type_name`; jump straight to
                    // the first entry a linear scan would have matched.
                    let first =
                        active_layouts.partition_point(|m| m.type_name < slot.layout.type_name);
                    active_layouts.get(first).is_some_and(|m| {
                        m.type_name == slot.layout.type_name
                            && m.layout_hash != slot.layout.layout_hash
                    })
                })
                .count() as u64
        }
        _ => 0,
    };

    let crates = merged_native_crates();
    let dangling = collect_dangling_imports(env, code.as_ref());

    let mut old_mods = Vec::with_capacity(old_module_names.len());
    for name in &old_module_names {
        old_mods.push(env.intern_atom(name)?);
    }
    let old_modules = env.alloc_proper_list(&old_mods)?;

    let mut crate_entries = Vec::with_capacity(crates.len());
    for c in &crates {
        crate_entries.push(build_crate_entry(env, c)?);
    }
    let native_crates = env.alloc_proper_list(&crate_entries)?;

    let mut layout_entries = Vec::with_capacity(active_layouts.len());
    for meta in &active_layouts {
        let pairs = [
            (
                env.intern_atom("generation")?,
                env.alloc_u64(u64::from(meta.dylib_gen)),
            ),
            (
                env.intern_atom("layout_hash")?,
                env.alloc_u64(meta.layout_hash),
            ),
            (env.intern_atom("name")?, env.intern_atom(meta.type_name)?),
        ];
        layout_entries.push(env.alloc_map_from_pairs(&pairs)?);
    }
    let resource_layouts = env.alloc_proper_list(&layout_entries)?;

    let mut dangling_entries = Vec::with_capacity(dangling.len());
    for (m, f, a) in &dangling {
        let pairs = [
            (env.intern_atom("arity")?, env.alloc_u64(u64::from(*a))),
            (env.intern_atom("function")?, env.alloc_bytes(f.as_bytes())?),
            (env.intern_atom("module")?, env.alloc_bytes(m.as_bytes())?),
        ];
        dangling_entries.push(env.alloc_map_from_pairs(&pairs)?);
    }
    let dangling_imports = env.alloc_proper_list(&dangling_entries)?;

    let pairs = [
        (env.intern_atom("dangling_imports")?, dangling_imports),
        (env.intern_atom("dev_epoch")?, env.alloc_u64(dev_epoch)),
        (
            env.intern_atom("dev_reload")?,
            env.intern_atom(if dev_reload { "true" } else { "false" })?,
        ),
        (env.intern_atom("native_crates")?, native_crates),
        (env.intern_atom("old_modules")?, old_modules),
        (env.intern_atom("resource_layouts")?, resource_layouts),
        (
            env.intern_atom("stale_resources")?,
            env.alloc_u64(stale_resources),
        ),
    ];
    env.alloc_map_from_pairs(&pairs)
}

/// `dreamvm:code_info/0`: non-blocking summary of old BEAM modules, dev-reloaded native crates,
/// resource layouts, stale handles, and dangling imports.
///
/// stability: experimental
#[bif(raw, module = "dreamvm", name = "code_info", arity = 0)]
fn dreamvm_code_info_all<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    match build_code_info_all(env) {
        Ok(m) => env.ret_raw(m),
        Err(e) => BifRet::err(e),
    }
}

struct ResolvedLingeringSite {
    pid: RawWord,
    mfa: Option<(String, String, u8)>,
    file: Option<Vec<u8>>,
    line: u32,
    direct_active: bool,
}

fn build_code_info_module(
    env: &mut CoreBifEnv<'_, '_, '_>,
    target_str: &str,
    has_current: bool,
    has_old_code: bool,
    sites: &[ResolvedLingeringSite],
) -> Result<RawWord, BifErr> {
    let mut pids = Vec::with_capacity(sites.len());
    let mut site_maps = Vec::with_capacity(sites.len());
    for site in sites {
        pids.push(site.pid);
        let mfa_term = match &site.mfa {
            Some((m, f, a)) => {
                let ma = env.intern_atom(m)?;
                let fa = env.intern_atom(f)?;
                let ar = env.alloc_u64(u64::from(*a));
                env.alloc_tuple(&[ma, fa, ar])?
            }
            None => env.intern_atom("undefined")?,
        };
        let file_term = match &site.file {
            Some(bytes) => env.alloc_bytes(bytes)?,
            None => env.intern_atom("undefined")?,
        };
        let site_pairs = [
            (
                env.intern_atom("direct_active")?,
                env.intern_atom(if site.direct_active { "true" } else { "false" })?,
            ),
            (env.intern_atom("file")?, file_term),
            (
                env.intern_atom("line")?,
                env.alloc_u64(u64::from(site.line)),
            ),
            (env.intern_atom("mfa")?, mfa_term),
            (env.intern_atom("pid")?, site.pid),
        ];
        site_maps.push(env.alloc_map_from_pairs(&site_pairs)?);
    }
    let lingering_pids = env.alloc_proper_list(&pids)?;
    let lingering_sites = env.alloc_proper_list(&site_maps)?;
    let pairs = [
        (
            env.intern_atom("has_current")?,
            env.intern_atom(if has_current { "true" } else { "false" })?,
        ),
        (
            env.intern_atom("has_old_code")?,
            env.intern_atom(if has_old_code { "true" } else { "false" })?,
        ),
        (env.intern_atom("kind")?, env.intern_atom("beam_module")?),
        (env.intern_atom("lingering_pids")?, lingering_pids),
        (env.intern_atom("lingering_sites")?, lingering_sites),
        (env.intern_atom("module")?, env.intern_atom(target_str)?),
    ];
    env.alloc_map_from_pairs(&pairs)
}

fn build_code_info_crate(
    env: &mut CoreBifEnv<'_, '_, '_>,
    crate_info: &LoadedDevCrateInfo,
) -> Result<RawWord, BifErr> {
    // `alloc_map_from_pairs` sorts, so appending `kind` last keeps the shared
    // encoder's five pairs untouched.
    let [generation, modules, name, pinned, retained] = crate_entry_pairs(env, crate_info)?;
    let pairs = [
        generation,
        modules,
        name,
        pinned,
        retained,
        (env.intern_atom("kind")?, env.intern_atom("native_crate")?),
    ];
    env.alloc_map_from_pairs(&pairs)
}

/// `dreamvm:code_info/1`: non-blocking inspection of one BEAM module atom or native crate name.
///
/// Raises `badarg` when the argument is neither an atom nor a binary; returns `undefined` when
/// no loaded module or dev crate matches.
///
/// stability: experimental
#[bif(raw, module = "dreamvm", name = "code_info", arity = 1)]
fn dreamvm_code_info_one<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(arg) = args.first().map(|v| v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let target_str = if let Some(a) = env.atom_str(arg) {
        a
    } else if let Some(bytes) = env.as_aligned_bytes(arg) {
        match core::str::from_utf8(&bytes) {
            Ok(s) => s.to_owned(),
            Err(_) => return env.ret_atom_str("undefined"),
        }
    } else {
        return BifRet::err(BifErr::BadArg);
    };

    let host = NativeChildHost::for_vm(env.meta.atoms);
    if let Some(host_ref) = host.as_ref()
        && let Some(cs) = host_ref.node.core().current_code_server()
    {
        let mod_lookup = lookup_atom_existing(env.meta.atoms, &target_str).and_then(|mod_atom| {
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
                let mfa = unpack_cur_mfa(proc_entry.cur_mfa_packed).and_then(|(m, f, a)| {
                    Some((env.meta.atoms.resolve(m)?, env.meta.atoms.resolve(f)?, a))
                });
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
            return match build_code_info_module(env, &target_str, has_current, has_old_code, &sites)
            {
                Ok(m) => env.ret_raw(m),
                Err(e) => BifRet::err(e),
            };
        }
    }

    if let Some(crate_info) = merged_native_crates()
        .into_iter()
        .find(|c| c.crate_name == target_str)
    {
        return match build_code_info_crate(env, &crate_info) {
            Ok(m) => env.ret_raw(m),
            Err(e) => BifRet::err(e),
        };
    }

    env.ret_atom_str("undefined")
}

/// Keeps the `dreamvm:code_info/0,1` registrations linked into every VM that uses this crate.
pub(crate) fn link_anchor() -> usize {
    core::hint::black_box([
        dreamvm_code_info_all_shim as *const (),
        dreamvm_code_info_one_shim as *const (),
    ])
    .len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn history(name: &str, current_gen: u32, retained: u32) -> LoadedDevCrateInfo {
        LoadedDevCrateInfo {
            crate_name: name.to_owned(),
            current_gen,
            retained_generations: retained,
            total_pinned_bytes: 4096,
            modules: vec!["m".to_owned()],
        }
    }

    #[test]
    fn a_bif_only_crate_does_not_report_its_generation_tag_as_a_library_count() {
        // The BIF table accepts any generation tag: 7 here says nothing about
        // how many libraries were mapped.
        let merged = merge_native_crates(
            Vec::new(),
            &[DevCrateBifSummary {
                crate_name: "leaf",
                dylib_gen: 7,
                bif_count: 2,
            }],
        );
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].current_gen, 7);
        assert_eq!(merged[0].retained_generations, 0);
        assert_eq!(merged[0].total_pinned_bytes, 0);
    }

    #[test]
    fn a_history_row_is_kept_over_the_bif_table_summary() {
        let merged = merge_native_crates(
            vec![history("b", 3, 2), history("a", 1, 1)],
            &[DevCrateBifSummary {
                crate_name: "b",
                dylib_gen: 9,
                bif_count: 1,
            }],
        );
        let names: Vec<_> = merged.iter().map(|c| c.crate_name.as_str()).collect();
        assert_eq!(names, ["a", "b"]);
        assert_eq!(merged[1].current_gen, 3);
        assert_eq!(merged[1].retained_generations, 2);
    }
}
