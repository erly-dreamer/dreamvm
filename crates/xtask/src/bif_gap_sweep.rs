//! `cargo xtask bif-gap-sweep` -- enumerate BIF MFAs DREAM doesn't yet
//! implement vs the OTP modules on disk.
//!
//! ## What it does
//!
//! 1. Walks `$OTP_ROOT/lib/*/ebin/*.beam` (mise-pinned OTP install).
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
//! The empirical Phase-3 loop (one missing primitive per iter) is the
//! design; this tool doesn't *replace* it but *informs* it. Surfacing the
//! whole gap up front lets us batch related additions (the bitwise BIF
//! family, the type-test family, the `os:*` time family) instead of
//! adding one per iter. Tests have a CI gate obligation; this is a
//! developer-facing report tool. Plain print to stdout.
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

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use dreamvm_bif_erlang::BIF_REGISTRY;
use erly_beam_format::ParsedBeam;

/// `(callee_function, arity) -> set of caller module names`.
type ModuleMfaCallers = Vec<((String, u32), BTreeSet<String>)>;

/// Entry point for the `bif-gap-sweep` xtask subcommand.
pub fn cmd_bif_gap_sweep() -> Result<(), String> {
    let otp_root = mise_otp_root()?;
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
    let mut exports: HashSet<(String, String, u32)> = HashSet::new();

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
                    exports.insert((
                        caller_module.clone(),
                        exp.name.as_str().to_owned(),
                        exp.arity,
                    ));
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
                let m = imp.module.as_str().to_owned();
                let f = imp.name.as_str().to_owned();
                let a = imp.arity;
                if known.contains(&(m.clone(), f.clone(), a)) {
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
                if m != "erlang" && exports.contains(&(m.clone(), f.clone(), a)) {
                    continue;
                }
                gaps.entry((m, f, a))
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
        "- `erlang:*` is reported in full -- the sweep does NOT account for `erlang:*`\n  \
         intercepts in `dispatch_runtime_bif` / `dispatch_erts_internal_bif` (e.g.\n  \
         `module_loaded/1`, `system_info/1`, `finish_loading/1`). Expect false positives\n  \
         in the `erlang` section; sort by caller count to find the real cliffs."
    );
    println!(
        "- `apply`-style sites (`erlang:apply/{{2,3}}`, fun invocation) are handled by\n  \
         the dispatch loop as opcodes, not BIFs. They will appear as gaps here."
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
fn known_bifs() -> HashSet<(String, String, u32)> {
    let mut set: HashSet<(String, String, u32)> = HashSet::new();

    for e in BIF_REGISTRY.iter() {
        set.insert((e.module.into(), e.function.into(), e.arity));
    }
    for e in dreamvm_bif_lists::BIF_REGISTRY {
        set.insert((e.module.into(), e.function.into(), e.arity));
    }
    for e in dreamvm_bif_maps::BIF_REGISTRY {
        set.insert((e.module.into(), e.function.into(), e.arity));
    }
    for e in dreamvm_bif_crypto::BIF_REGISTRY {
        set.insert((e.module.into(), e.function.into(), e.arity));
    }
    for e in dreamvm_persistent_term::BIF_REGISTRY {
        set.insert((e.module.into(), e.function.into(), e.arity));
    }
    for e in dreamvm_bif_asn1::BIF_REGISTRY {
        set.insert((e.module.into(), e.function.into(), e.arity));
    }
    for e in dreamvm_bif_inet::BIF_REGISTRY {
        set.insert((e.module.into(), e.function.into(), e.arity));
    }
    for e in dreamvm_bif_ssl::BIF_REGISTRY {
        set.insert((e.module.into(), e.function.into(), e.arity));
    }
    for e in dreamvm_bif_file::BIF_REGISTRY {
        set.insert((e.module.into(), e.function.into(), e.arity));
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
        set.insert((m.into(), f.into(), a));
    }
    // Process BIFs (handle_call-style; live in dreamvm-bif-erlang's
    // ProcessBifRegistry rather than the static table). Hard-code the
    // module/function set here because the registry's body type uses
    // the per-process generic; the tool only needs the MFA identity.
    for e in dreamvm_bif_erlang::PROCESS_BIF_REGISTRY {
        set.insert((e.module.into(), e.function.into(), e.arity));
    }

    set
}

fn mise_otp_root() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or("HOME unset")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    if root.is_dir() {
        Ok(root)
    } else {
        Err(format!(
            "mise OTP 29.0.1 not installed at {} -- run `mise install` from the workspace",
            root.display()
        ))
    }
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
            known.contains(&("erlang".to_string(), "self".to_string(), 0)),
            "erlang:self/0 (BIF_REGISTRY) must be known"
        );
        // lists:reverse/1 from dreamvm-bif-lists.
        assert!(
            known.contains(&("lists".to_string(), "reverse".to_string(), 1)),
            "lists:reverse/1 must be known"
        );
        // maps:get/2 from dreamvm-bif-maps.
        assert!(
            known.contains(&("maps".to_string(), "get".to_string(), 2)),
            "maps:get/2 must be known"
        );
        // pg:get_members/2 -- hard-coded host-dispatch mirror.
        assert!(
            known.contains(&("pg".to_string(), "get_members".to_string(), 2)),
            "pg:get_members/2 must be known"
        );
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
                known.contains(&(m.to_string(), f.to_string(), a)),
                "{m}:{f}/{a} must be in the pg host-dispatch mirror"
            );
        }
    }
}
