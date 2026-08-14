//! `cargo xtask bif-gap-sweep` -- enumerate BIF MFAs DREAM doesn't yet
//! implement vs the OTP modules on disk.
//!
//! ## What it does
//!
//! 1. Walks the selected OTP installation's `lib/*/ebin/*.beam` files.
//! 2. For each `.beam`, extracts the `ImpT` chunk via `erly-beam-format`
//!    and accumulates the set of `{module, function, arity}` imports.
//! 3. Filters against DREAM's known BIFs: the static `BIF_REGISTRY` +
//!    every per-crate extension (`lists`, `maps`, `crypto`,
//!    `persistent_term`, `asn1rt_nif`, `gen_tcp`/`inet`, `ssl`,
//!    `crypto`, `pg`, `file`/`prim_file`/`erl_prim_loader`).
//! 4. Reports the gaps grouped by called module, with a count of distinct
//!    callers per MFA -- the "biggest blockers if we don't implement them"
//!    are the modules with the most distinct gaps + the highest caller
//!    counts.
//!
//! ## Why an xtask, not a test
//!
//! This is an exploratory report rather than a release gate. Seeing the full
//! gap set helps maintainers group related additions instead of discovering
//! them one call at a time.
//!
//! ## Output shape
//!
//! ```text
//! ## Gaps grouped by called module
//!
//! ### Module `peer` (1 MFAs missing, called from 3 modules)
//!
//!   - peer:supervision_child_spec/0  (3 callers: kernel, ...)
//!
//! ## Summary
//!
//! 4129 imports scanned across 348 .beam files.
//! 87 distinct MFAs missing across 41 modules.
//! ```
//!
//! Sort: modules with the highest caller-count first (biggest blockers),
//! then by name. Within a module, MFAs are sorted alphabetically.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use dreamvm_bif_erlang::BIF_REGISTRY;
use dreamvm_error::BifVisibility;
use erly_beam_format::ParsedBeam;

use crate::mfa_set::MfaSet;

/// `erlang:*` MFAs DREAM serves correctly that the registry-only filter
/// cannot see, so the sweep over-reports them as gaps.
///
/// The gap test excludes `erlang:*` from the on-disk export filter because
/// OTP's `erlang.beam` carries `nif_error(undefined)` stub bodies for its
/// native BIFs -- autoloading the `.beam` "succeeds" but the stub crashes at
/// run time, so an unimplemented `erlang:*` BIF *is* a real gap. That blanket
/// exclusion is too coarse: most `erlang.beam` exports are NOT pure stubs.
/// They are served one of three ways the `#[bif]` registries don't capture:
///
///   1. dispatch-loop opcodes (`apply`, the `spawn` family) -- handled by
///      `dreamvm-interp`'s `try_intercept_apply{2,3}` and the spawn opcode
///      handlers, not as BIFs.
///   2. interp-dispatch intercepts -- `dispatch_runtime_bif` and the
///      `dispatch/` sub-dispatchers (`runtime_code_loading`, `runtime_memory`,
///      `runtime_statistics`, `runtime_system_info`, `runtime_match_spec`) plus
///      the `try_intercept_*` family (`port`, `hibernate`,
///      `check_process_code`, ...).
///   3. real `erlang.beam` wrapper bodies that delegate to a registered
///      `erts_internal:*` / native BIF (`port_control/3`, `process_display/2`,
///      `suspend_process/2`, `display_string/1`, `purge_module/1`, ...).
///
/// There is no single runtime table to read for (1) and (2): the intercepts
/// are scattered `match (func, arity)` arms across `dreamvm-interp`. This list
/// mirrors them by hand -- exactly as the `pg` host-dispatch MFAs are mirrored
/// in `known_bifs` -- and MUST be kept in sync when an intercept is added or
/// removed. Every entry was confirmed live against DREAM: each returns a value
/// or `badarg` (the real implementation ran), never the `error:undefined`
/// stub crash that marks a genuine gap.
///
/// Direction of the sync obligation: adding an intercept without listing it
/// here is a harmless false gap caught at the next sweep; removing an
/// intercept without delisting it HIDES a real gap, so audit deletions.
const INTERP_DISPATCH_BIFS: &[(&str, &str, u32)] = &[
    // apply / spawn -- dispatch-loop opcodes.
    ("erlang", "apply", 2),
    ("erlang", "apply", 3),
    ("erlang", "spawn", 2),
    ("erlang", "spawn", 4),
    ("erlang", "spawn_link", 2),
    ("erlang", "spawn_link", 4),
    ("erlang", "spawn_opt", 5),
    ("erlang", "spawn_request", 5),
    // code loading / module metadata.
    ("erlang", "check_old_code", 1),
    ("erlang", "check_process_code", 2),
    ("erlang", "finish_after_on_load", 2),
    ("erlang", "finish_loading", 1),
    ("erlang", "get_module_info", 1),
    ("erlang", "get_module_info", 2),
    ("erlang", "load_module", 2),
    ("erlang", "loaded", 0),
    ("erlang", "module_loaded", 1),
    ("erlang", "purge_module", 1),
    ("erlang", "call_on_load_function", 1),
    ("erlang", "delete_module", 1),
    // ports.
    ("erlang", "open_port", 2),
    ("erlang", "port_close", 1),
    ("erlang", "port_command", 2),
    ("erlang", "port_get_data", 1),
    ("erlang", "port_set_data", 2),
    ("erlang", "port_command", 3),
    ("erlang", "port_connect", 2),
    ("erlang", "port_control", 3),
    ("erlang", "port_info", 1),
    ("erlang", "port_info", 2),
    ("erlang", "ports", 0),
    // system / introspection.
    ("erlang", "display_string", 1),
    // Preloaded `erlang.beam` wrapper over `garbage_collect/2`. Keep this
    // explicit because the sweep deliberately ignores `erlang` exports: most
    // of that module's exported functions are unresolved BIF/NIF stubs.
    ("erlang", "garbage_collect", 1),
    ("erlang", "garbage_collect", 2),
    ("erlang", "match_spec_test", 3),
    ("erlang", "memory", 0),
    ("erlang", "memory", 1),
    ("erlang", "process_display", 2),
    ("erlang", "setnode", 3),
    ("erlang", "statistics", 1),
    ("erlang", "suspend_process", 2),
    ("erlang", "system_info", 1),
    // process control -- hibernate.
    ("erlang", "hibernate", 0),
    ("erlang", "hibernate", 3),
];

/// Imports in the pinned OTP release that OTP itself cannot resolve.
///
/// OTP's generated `gl:copyImageSubData/15` calls
/// `wxe_util:queue_cmd/16`, but `wxe_util.erl` exports and declares NIFs only
/// for arities 1 through 15. The `nif_funcs` table in `wxe_nif.c` has the same
/// limit, and calling the 16-argument function in the pinned runtime raises
/// `undef`. This is an inconsistency in the reference release, not a missing
/// DREAM implementation, so keep it separate from the list of DREAM BIFs.
const REFERENCE_OTP_UNRESOLVED_IMPORTS: &[(&str, &str, u32)] = &[("wxe_util", "queue_cmd", 16)];

/// `(callee_function, arity) -> set of caller module names`.
type ModuleMfaCallers = Vec<((String, u32), BTreeSet<String>)>;

fn is_reference_otp_unresolved_import(module: &str, function: &str, arity: u32) -> bool {
    REFERENCE_OTP_UNRESOLVED_IMPORTS.contains(&(module, function, arity))
}

/// Entry point for the `bif-gap-sweep` xtask subcommand.
pub fn cmd_bif_gap_sweep() -> Result<(), String> {
    let otp_root = otp_root()?;
    let ebins = collect_otp_ebin_dirs(&otp_root);
    if ebins.is_empty() {
        return Err(format!(
            "no `<otp_root>/lib/*/ebin` directories under {}",
            otp_root.display()
        ));
    }

    let known = known_bifs();
    let mut beam_count = 0usize;
    let mut import_count = 0usize;
    // (callee_module, callee_function, arity) -> set of caller modules.
    let mut gaps: BTreeMap<(String, String, u32), BTreeSet<String>> = BTreeMap::new();
    // Set of `(module, function, arity)` exported by SOME `.beam` on the
    // code path. A "gap" is missing from DREAM's BIF table AND not
    // exported on disk -- i.e. genuinely BIF-only, not a function DREAM
    // can autoload at run time. Without this filter the tool drowns in
    // `lists:reverse/1`-style false positives where the function lives in
    // a regular `.beam` we already autoload.
    let mut exports = MfaSet::default();

    // Two-pass walk: collect exports first so the gap test (pass 2) can
    // filter against them. The ebin set is the same in both passes.
    for ebin in &ebins {
        let Ok(entries) = std::fs::read_dir(ebin) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("beam") {
                continue;
            }
            let caller_module = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("?")
                .to_string();
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let Ok(parsed) = ParsedBeam::parse(&bytes) else {
                continue;
            };
            if let Ok(exps) = parsed.exports() {
                for exp in exps {
                    exports.insert(&caller_module, exp.name.as_str(), exp.arity);
                }
            }
        }
    }

    for ebin in &ebins {
        let entries = match std::fs::read_dir(ebin) {
            Ok(it) => it,
            Err(_) => continue,
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("beam") {
                continue;
            }
            beam_count += 1;
            let caller_module = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("?")
                .to_string();
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(_) => continue,
            };
            let parsed = match ParsedBeam::parse(&bytes) {
                Ok(p) => p,
                Err(_) => continue,
            };
            let imports = match parsed.imports() {
                Ok(i) => i,
                Err(_) => continue,
            };
            for imp in imports {
                import_count += 1;
                let m = imp.module.as_str();
                let f = imp.name.as_str();
                let a = imp.arity;
                if known.contains(m, f, a) {
                    continue;
                }
                if is_reference_otp_unresolved_import(m, f, a) {
                    continue;
                }
                // Skip self-references: `mod:fn/n` listed inside `mod.beam`
                // is in ImpT when called via an `apply`-style site; not a
                // DREAM gap because the loaded module already has it.
                if m == caller_module {
                    continue;
                }
                // Skip MFAs whose callee module exports them on disk:
                // DREAM autoloads the `.beam`, so the function is
                // reachable at run time even though it isn't a BIF.
                // The exception is `erlang:*`: the OTP `erlang.beam`
                // exports stubs whose bodies are `nif_error(undef)`,
                // so an autoload "succeeds" but the dispatch then
                // crashes -- those ARE real gaps DREAM must intercept.
                if m != "erlang" && exports.contains(m, f, a) {
                    continue;
                }
                gaps.entry((m.to_owned(), f.to_owned(), a))
                    .or_default()
                    .insert(caller_module.clone());
            }
        }
    }

    // Re-pivot: group by called module.
    let mut by_module: BTreeMap<String, ModuleMfaCallers> = BTreeMap::new();
    for ((m, f, a), callers) in gaps {
        by_module.entry(m).or_default().push(((f, a), callers));
    }

    // Sort modules: descending by (distinct callers across all MFAs),
    // then by name. The "blocker score" is the count of unique caller
    // modules that hit any of the module's missing MFAs -- a proxy for
    // "how broken is the ecosystem if this module's MFAs are missing."
    let mut modules: Vec<(String, ModuleMfaCallers)> = by_module.into_iter().collect();
    modules.sort_by(|(a_name, a_mfas), (b_name, b_mfas)| {
        let a_score: usize = unique_callers(a_mfas).len();
        let b_score: usize = unique_callers(b_mfas).len();
        b_score.cmp(&a_score).then_with(|| a_name.cmp(b_name))
    });

    println!("# DREAM BIF gap sweep");
    println!();
    println!(
        "Scanning OTP at `{}` -- {beam_count} `.beam` files, {import_count} imports.",
        otp_root.display()
    );
    println!();
    println!("## Caveats");
    println!();
    println!(
        "- A gap is an MFA called by some OTP module that is (a) not in any of DREAM's\n  \
         per-crate BIF registries, and (b) not exported on disk by a `.beam` DREAM could\n  \
         autoload (the export filter -- `erlang` excluded since OTP's `erlang.beam` is\n  \
         `nif_error(undef)` stubs)."
    );
    println!(
        "- `erlang:*` MFAs served by interp dispatch (`dispatch_runtime_bif` + the\n  \
         `dispatch/` sub-dispatchers + the `try_intercept_*` family), by dispatch-loop\n  \
         opcodes (`apply`, the `spawn` family), or by `erlang.beam` wrappers that delegate\n  \
         to a registered `erts_internal`/native BIF are accounted for via the\n  \
         `INTERP_DISPATCH_BIFS` allow-list and do NOT appear here. That list is\n  \
         hand-maintained and must be kept in sync as intercepts change."
    );
    println!(
        "- A surviving `erlang:*` gap is therefore a genuine residual: DREAM has no native\n  \
         BIF and falls through to the `erlang.beam` `nif_error(undefined)` stub, crashing\n  \
         where OTP returns a value. Confirm a survivor with a live `-noshell -eval` call\n  \
         before treating it as real (it should raise `error:undefined`, not `badarg`)."
    );
    println!(
        "- Imports that the pinned OTP release cannot resolve itself are excluded through\n  \
         `REFERENCE_OTP_UNRESOLVED_IMPORTS`; each entry requires source and live-runtime\n  \
         confirmation."
    );
    println!();
    println!("## Gaps grouped by called module");
    println!();
    for (module, mfas) in &modules {
        let unique_caller_count = unique_callers(mfas).len();
        println!(
            "### Module `{}` ({} MFAs missing, called from {} modules)",
            module,
            mfas.len(),
            unique_caller_count
        );
        println!();
        let mut sorted_mfas = mfas.clone();
        sorted_mfas.sort_by(|a, b| a.0.0.cmp(&b.0.0).then(a.0.1.cmp(&b.0.1)));
        for ((f, a), callers) in sorted_mfas {
            let caller_count = callers.len();
            let preview: Vec<&str> = callers.iter().take(3).map(|s| s.as_str()).collect();
            let suffix = if caller_count > 3 {
                format!(", +{} more", caller_count - 3)
            } else {
                String::new()
            };
            println!(
                "  - {module}:{f}/{a}  ({caller_count} callers: {}{suffix})",
                preview.join(", ")
            );
        }
        println!();
    }
    println!("## Summary");
    println!();
    let total_mfas: usize = modules.iter().map(|(_, mfas)| mfas.len()).sum();
    println!(
        "{import_count} imports scanned across {beam_count} `.beam` files.\n\
         {total_mfas} distinct MFAs missing across {} modules.",
        modules.len()
    );

    Ok(())
}

fn unique_callers(mfas: &ModuleMfaCallers) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (_, callers) in mfas {
        out.extend(callers.iter().cloned());
    }
    out
}

/// Build the set of `(module, function, arity)` BIFs DREAM currently
/// implements.
///
/// `BIF_REGISTRY` covers the bulk of `erlang:*` plus the per-crate
/// extensions DREAM merges into the canonical table via
/// `dreamvm::build_bif_table`. Iterating each registry directly here
/// avoids constructing a runtime `BifTable` (which would pull in
/// scheduling / atom-table state we don't need for a static report).
fn known_bifs() -> MfaSet {
    let mut set = MfaSet::default();

    for e in BIF_REGISTRY.iter() {
        if e.visibility == BifVisibility::Public {
            set.insert(e.module, e.function, e.arity);
        }
    }
    for e in dreamvm_bif_lists::BIF_REGISTRY {
        set.insert(e.module, e.function, e.arity);
    }
    for e in dreamvm_bif_maps::BIF_REGISTRY {
        set.insert(e.module, e.function, e.arity);
    }
    for e in dreamvm_bif_crypto::BIF_REGISTRY {
        set.insert(e.module, e.function, e.arity);
    }
    for e in dreamvm_persistent_term::BIF_REGISTRY {
        set.insert(e.module, e.function, e.arity);
    }
    for e in dreamvm_bif_asn1::BIF_REGISTRY {
        set.insert(e.module, e.function, e.arity);
    }
    for e in dreamvm_bif_inet::BIF_REGISTRY {
        set.insert(e.module, e.function, e.arity);
    }
    for e in dreamvm_bif_ssl::BIF_REGISTRY {
        set.insert(e.module, e.function, e.arity);
    }
    for e in dreamvm_bif_file::BIF_REGISTRY {
        set.insert(e.module, e.function, e.arity);
    }
    for e in dreamvm_bif_jiffy::BIF_REGISTRY {
        set.insert(e.module, e.function, e.arity);
    }
    // `dreamvm-bif-pg` uses a different dispatch shape (host-process
    // style) that doesn't expose a flat `BIF_REGISTRY` slice; pg's
    // `pg:*` functions are routed through `PgHostBifDispatch`. Mirror
    // the MFAs the dispatcher recognises (see
    // `bif-pg/src/host_dispatch.rs::lookup`) so the sweep doesn't
    // falsely flag implemented pg surface as missing.
    for (m, f, a) in [
        ("pg", "join", 3),
        ("pg", "leave", 3),
        ("pg", "monitor_scope", 1),
        ("pg", "monitor", 2),
        ("pg", "demonitor", 2),
        ("pg", "get_members", 2),
        ("pg", "get_local_members", 2),
        ("pg", "which_groups", 1),
    ] {
        set.insert(m, f, a);
    }
    // Process BIFs (handle_call-style; collected from the shared
    // `ProcessBifRegistration` inventory rather than the stateless table). The
    // tool only needs the MFA identity.
    for e in dreamvm_bif_erlang::PROCESS_BIF_REGISTRY.iter() {
        set.insert(e.module, e.function, e.arity);
    }
    // Env-aware BIFs have their own registry because they need VM-owned
    // services without the whole process handle. They are just as reachable
    // from BEAM as the stateless and process-aware registrations above.
    for e in dreamvm_bif_erlang::ENV_BIF_REGISTRY.iter() {
        set.insert(e.module, e.function, e.arity);
    }
    // `erlang:*` MFAs served by interp dispatch / opcodes / erts_internal-backed
    // wrappers rather than a flat BIF registry. See `INTERP_DISPATCH_BIFS`.
    for (m, f, a) in INTERP_DISPATCH_BIFS {
        set.insert(*m, *f, *a);
    }

    set
}

fn otp_root() -> Result<PathBuf, String> {
    dreamvm_test_toolchain::OtpInstallation::discover()
        .map(|installation| installation.root().to_path_buf())
        .map_err(|error| error.to_string())
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let Ok(read) = std::fs::read_dir(&lib_dir) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn reference_otp_unresolved_import_excludes_only_known_wx_mismatch() {
        assert_eq!(REFERENCE_OTP_UNRESOLVED_IMPORTS.len(), 1);
        assert!(is_reference_otp_unresolved_import(
            "wxe_util",
            "queue_cmd",
            16
        ));
        assert!(!is_reference_otp_unresolved_import(
            "wxe_util",
            "queue_cmd",
            15
        ));
        assert!(!is_reference_otp_unresolved_import(
            "wxe_util",
            "another_function",
            16
        ));
    }

    /// `unique_callers` unions the caller sets across every MFA of a module and
    /// deduplicates. The blocker-score sort depends on this count being the
    /// number of DISTINCT callers, not the sum of per-MFA caller counts.
    #[test]
    fn unique_callers_unions_and_dedups_across_mfas() {
        let mfas: ModuleMfaCallers = vec![
            (
                ("foo".to_string(), 1),
                ["kernel", "stdlib"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect::<BTreeSet<String>>(),
            ),
            (
                ("bar".to_string(), 2),
                // `stdlib` overlaps with the first MFA -- must collapse to one.
                ["stdlib", "ssl"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect::<BTreeSet<String>>(),
            ),
        ];

        let callers = unique_callers(&mfas);
        assert_eq!(
            callers.len(),
            3,
            "kernel + stdlib + ssl = 3 distinct callers, got: {callers:?}"
        );
        assert!(callers.contains("kernel"));
        assert!(callers.contains("stdlib"));
        assert!(callers.contains("ssl"));
    }

    /// An empty module (no MFAs) has zero unique callers.
    #[test]
    fn unique_callers_empty_module_is_zero() {
        let mfas: ModuleMfaCallers = Vec::new();
        assert!(unique_callers(&mfas).is_empty());
    }

    /// `known_bifs` aggregates the real per-crate BIF registries. The sweep
    /// relies on this set to filter implemented BIFs out of the gap report; if
    /// it silently lost a registry, implemented BIFs would be flagged as gaps.
    /// Assert a representative MFA from several distinct registries is present.
    #[test]
    fn known_bifs_includes_core_registries() {
        let known = known_bifs();

        // erlang:* from BIF_REGISTRY -- self_0 is a stable, always-present BIF.
        assert!(
            known.contains("erlang", "self", 0),
            "erlang:self/0 (BIF_REGISTRY) must be known"
        );
        // lists:reverse/1 from dreamvm-bif-lists.
        assert!(
            known.contains("lists", "reverse", 1),
            "lists:reverse/1 must be known"
        );
        // maps:get/2 from dreamvm-bif-maps.
        assert!(known.contains("maps", "get", 2), "maps:get/2 must be known");
        // jiffy:decode/2 from dreamvm-bif-jiffy. The sweep used to omit this
        // registry even though xtask already links it for duplicate checks.
        assert!(
            known.contains("jiffy", "decode", 2),
            "jiffy:decode/2 must be known"
        );
        // pg:get_members/2 -- hard-coded host-dispatch mirror.
        assert!(
            known.contains("pg", "get_members", 2),
            "pg:get_members/2 must be known"
        );
        // erlang:make_ref/0 is stable ENV_BIF_REGISTRY coverage. Omitting that
        // inventory made the sweep report implemented env-aware BIFs as gaps.
        assert!(
            known.contains("erlang", "make_ref", 0),
            "erlang:make_ref/0 (ENV_BIF_REGISTRY) must be known"
        );
    }

    #[cfg(unix)]
    #[test]
    fn known_bifs_excludes_private_nif_helpers() {
        let known = known_bifs();
        assert!(
            !known.contains("prim_file", "get_device_cwd_nif", 1),
            "a loader-only native helper is not implemented public BEAM surface"
        );
    }

    /// `known_bifs` must absorb the `INTERP_DISPATCH_BIFS` allow-list so the
    /// interp-dispatch / opcode / erts_internal-backed `erlang:*` surface drops
    /// out of the gap report. A representative entry from each family guards
    /// against the merge loop silently regressing.
    #[test]
    fn known_bifs_includes_interp_dispatch_allow_list() {
        let known = known_bifs();
        for (m, f, a) in [
            ("erlang", "apply", 3),       // opcode
            ("erlang", "spawn", 4),       // opcode
            ("erlang", "system_info", 1), // interp dispatch
            ("erlang", "module_loaded", 1),
            ("erlang", "ports", 0),           // try_intercept_port
            ("erlang", "port_control", 3),    // erts_internal-backed wrapper
            ("erlang", "garbage_collect", 1), // preloaded bytecode wrapper
            ("erlang", "hibernate", 0),       // try_intercept_hibernate
        ] {
            assert!(
                known.contains(m, f, a),
                "{m}:{f}/{a} must be absorbed from INTERP_DISPATCH_BIFS"
            );
        }
    }

    /// After the 2026-06-29 BIF burn-down, the four interp-dispatch-served
    /// residuals are implemented and ALLOW-LISTED here; `setnode/2` and
    /// `dist_get_stat/1` are served by the flat `BIF_REGISTRY` (honest-`badarg`
    /// stubs) and are auto-detected, so they stay OUT of this hand-mirrored
    /// interp-dispatch list. Guards both that the burn-down's allow-list entries
    /// did not regress and that the list keeps to its purpose (interp dispatch
    /// only, not registry BIFs).
    #[test]
    fn interp_dispatch_allow_list_reflects_bif_burndown() {
        let listed: HashSet<(&str, &str, u32)> = INTERP_DISPATCH_BIFS.iter().copied().collect();
        // Implemented via interp dispatch -> must be allow-listed.
        for mfa in [
            ("erlang", "call_on_load_function", 1),
            ("erlang", "delete_module", 1),
            ("erlang", "port_get_data", 1),
            ("erlang", "port_set_data", 2),
        ] {
            assert!(
                listed.contains(&mfa),
                "{}:{}/{} is interp-dispatch-served and must be allow-listed",
                mfa.0,
                mfa.1,
                mfa.2
            );
        }
        // Served by the flat `BIF_REGISTRY` -> auto-detected, NOT hand-listed here.
        for mfa in [("erlang", "setnode", 2), ("erlang", "dist_get_stat", 1)] {
            assert!(
                !listed.contains(&mfa),
                "{}:{}/{} is BIF_REGISTRY-served; do not hand-list it in INTERP_DISPATCH_BIFS",
                mfa.0,
                mfa.1,
                mfa.2
            );
        }
    }

    /// The pg host-dispatch MFAs are mirrored by hand (pg has no flat
    /// `BIF_REGISTRY`); assert the full mirrored set is present so a dropped
    /// entry surfaces as a failing test rather than a false gap report.
    #[test]
    fn known_bifs_includes_full_pg_mirror() {
        let known = known_bifs();
        for (m, f, a) in [
            ("pg", "join", 3),
            ("pg", "leave", 3),
            ("pg", "monitor_scope", 1),
            ("pg", "monitor", 2),
            ("pg", "demonitor", 2),
            ("pg", "get_members", 2),
            ("pg", "get_local_members", 2),
            ("pg", "which_groups", 1),
        ] {
            assert!(
                known.contains(m, f, a),
                "{m}:{f}/{a} must be in the pg host-dispatch mirror"
            );
        }
    }
}
