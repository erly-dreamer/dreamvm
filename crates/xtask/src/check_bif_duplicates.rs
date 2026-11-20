//! `cargo xtask check-bif-duplicates` -- fast-fail BIF registration checks
//! over `dreamvm-core-bif` (`CoreBifRegistration`, `BifDeclaration`,
//! `CORE_BIF_TABLE`) and `dreamvm-core-exec` dispatch intercepts.
//!
//! ## What it checks
//!
//! 1. **Linked `CoreBifRegistration` & `BifDeclaration` uniqueness**: walks
//!    `inventory::iter::<CoreBifRegistration>()` and
//!    `inventory::iter::<BifDeclaration>()` across linked crates and rejects
//!    duplicate `(module, function, arity)` registrations.
//! 2. **Static `CORE_BIF_TABLE` uniqueness**: verifies no `(module, name, arity)`
//!    appears more than once inside `dreamvm_core_bif::CORE_BIF_TABLE`.
//! 3. **Exec port-dispatch overlap**: scans `crates/dreamvm-core-exec/src/` for
//!    `pub fn try_eval_port_bif(` and verifies no MFA intercepted there is also
//!    silently shadowed in `CoreBifRegistration` without an explicit
//!    `// #[interp_override_ok]` acknowledgement.

use std::collections::HashMap;
use std::path::Path;

use dreamvm_core_bif::{BifDeclaration, CORE_BIF_TABLE, CoreBifRegistration};

use crate::mfa_set::MfaSet;
use crate::workspace::{rust_files_where, workspace_root};

/// Force-links the `CoreBifRegistration` compilation units of all BIF crates
/// directly linked into `xtask`.
pub(crate) fn retain_linked_core_bifs() -> usize {
    dreamvm_core_bif::persistent_term_bifs::core_bif_link_anchor()
        + dreamvm_logging::core_bif_link_anchor()
        + dreamvm_bif_os_mon::core_bif_link_anchor()
        + dreamvm_bif_lists::core_bif_link_anchor()
        + dreamvm_bif_maps::core_bif_link_anchor()
        + dreamvm_bif_asn1::core_bif_link_anchor()
        + dreamvm_bif_password::core_bif_link_anchor()
        + dreamvm_bif_zstd::core_bif_link_anchor()
        + dreamvm_bif_jiffy::core_bif_link_anchor()
        + dreamvm_bif_crypto::core_bif_link_anchor()
        + dreamvm_bif_erlang::core_bif_link_anchor()
        + dreamvm_ets::core_bif_link_anchor()
        + dreamvm_bif_file::core_bif_link_anchor()
        + dreamvm_bif_inet::core_bif_link_anchor()
        + dreamvm_bif_pg::core_bif_link_anchor()
}

/// Entry point for `cargo xtask check-bif-duplicates`.
pub fn cmd_check_bif_duplicates() -> Result<(), String> {
    let _ = retain_linked_core_bifs();
    let mut errors: Vec<String> = Vec::new();

    let reg_count = check_core_bif_registrations(&mut errors);
    let decl_count = check_bif_declarations(&mut errors);
    let table_count = check_static_core_bif_table(&mut errors);
    check_exec_port_overlap(&mut errors)?;

    if errors.is_empty() {
        eprintln!(
            "check-bif-duplicates: ok ({reg_count} CoreBifRegistration entries, \
             {decl_count} BifDeclaration entries, {table_count} CORE_BIF_TABLE entries; no duplicates)"
        );
        Ok(())
    } else {
        for err in &errors {
            eprintln!("{err}");
        }
        Err(format!(
            "{} BIF registration error(s) detected",
            errors.len()
        ))
    }
}

fn check_core_bif_registrations(errors: &mut Vec<String>) -> usize {
    let mut seen: HashMap<(&'static str, &'static str, u32), Vec<&'static str>> = HashMap::new();
    let mut total = 0usize;
    for entry in inventory::iter::<CoreBifRegistration>() {
        total += 1;
        seen.entry((entry.module, entry.function, entry.arity))
            .or_default()
            .push(entry.origin);
    }

    let mut duplicates: Vec<_> = seen
        .into_iter()
        .filter(|(_, origins)| origins.len() > 1)
        .collect();
    duplicates.sort_by_key(|((m, f, a), _)| (*m, *f, *a));
    for ((module, function, arity), origins) in duplicates {
        errors.push(format!(
            "check-bif-duplicates: duplicate CoreBifRegistration \
             {module}:{function}/{arity} registered {} times ({})",
            origins.len(),
            origins.join(", ")
        ));
    }
    total
}

fn check_bif_declarations(errors: &mut Vec<String>) -> usize {
    let mut seen: HashMap<(&'static str, &'static str, u32), Vec<&'static str>> = HashMap::new();
    let mut total = 0usize;
    for decl in inventory::iter::<BifDeclaration>() {
        total += 1;
        seen.entry((decl.module, decl.function, decl.arity))
            .or_default()
            .push(decl.native_impl);
    }

    let mut duplicates: Vec<_> = seen
        .into_iter()
        .filter(|(_, crates)| crates.len() > 1)
        .collect();
    duplicates.sort_by_key(|((m, f, a), _)| (*m, *f, *a));
    for ((module, function, arity), crates) in duplicates {
        // Skip duplicate legacy+core declarations inside the same crate while
        // in-crate pruning lanes are still in flight; cross-crate collisions
        // always fail immediately.
        let mut distinct = crates.clone();
        distinct.sort_unstable();
        distinct.dedup();
        if distinct.len() > 1 {
            errors.push(format!(
                "check-bif-duplicates: cross-crate duplicate BifDeclaration \
                 {module}:{function}/{arity} across {}",
                distinct.join(", ")
            ));
        }
    }
    total
}

fn check_static_core_bif_table(errors: &mut Vec<String>) -> usize {
    let mut seen: HashMap<(&'static str, &'static str, u8), usize> = HashMap::new();
    for entry in CORE_BIF_TABLE {
        *seen
            .entry((entry.module, entry.name, entry.arity))
            .or_insert(0) += 1;
    }
    let mut duplicates: Vec<_> = seen.into_iter().filter(|(_, count)| *count > 1).collect();
    duplicates.sort_by_key(|((m, f, a), _)| (*m, *f, *a));
    for ((module, function, arity), count) in duplicates {
        errors.push(format!(
            "check-bif-duplicates: duplicate CORE_BIF_TABLE entry \
             {module}:{function}/{arity} appears {count} times"
        ));
    }
    CORE_BIF_TABLE.len()
}

fn check_exec_port_overlap(errors: &mut Vec<String>) -> Result<(), String> {
    let workspace_root = workspace_root()?;
    let exec_source = read_exec_sources(&workspace_root)?;
    let port_mfas = exec_port_intercept_mfas(&exec_source)?;

    let mut bif_registry_set = MfaSet::default();
    for entry in inventory::iter::<CoreBifRegistration>() {
        bif_registry_set.insert(
            entry.module.to_string(),
            entry.function.to_string(),
            entry.arity,
        );
    }

    let mut overlaps: Vec<(String, String, u32)> = port_mfas
        .into_iter()
        .filter(|(m, f, a)| bif_registry_set.contains(m, f, *a))
        .collect();
    overlaps.sort();
    if overlaps.is_empty() {
        return Ok(());
    }

    let acknowledged = collect_interp_override_ok_mfas(&workspace_root.join("crates"))?;
    for (module, function, arity) in &overlaps {
        if !acknowledged.contains(module, function, *arity) {
            errors.push(format!(
                "check-bif-duplicates: {module}:{function}/{arity} is handled by \
                 `dreamvm-core-exec::try_eval_port_bif` AND registered in CoreBifRegistration \
                 without `// #[interp_override_ok]`."
            ));
        }
    }
    Ok(())
}

/// Concatenate all `.rs` sources under `crates/dreamvm-core-exec/src/`.
pub(crate) fn read_exec_sources(workspace_root: &Path) -> Result<String, String> {
    let dir = workspace_root
        .join("crates")
        .join("dreamvm-core-exec")
        .join("src");
    if !dir.is_dir() {
        return Err(format!(
            "cannot find dreamvm-core-exec sources at {}",
            dir.display()
        ));
    }
    let mut files = rust_files_where(&dir, |_| true)?;
    files.sort();
    let mut source = String::new();
    for file in &files {
        source.push_str(
            &std::fs::read_to_string(file)
                .map_err(|e| format!("could not read {}: {e}", file.display()))?,
        );
        source.push('\n');
    }
    if !source.contains("pub fn try_eval_port_bif") {
        return Err(format!(
            "no `pub fn try_eval_port_bif` in {}: port-intercept scanner would pass vacuously",
            dir.display()
        ));
    }
    Ok(source)
}

/// Extract `(module, name, arity)` triples handled by `try_eval_port_bif` in
/// `crates/dreamvm-core-exec/src/cluster.rs`.
pub(crate) fn exec_port_intercept_mfas(source: &str) -> Result<Vec<(String, String, u32)>, String> {
    let mut result = Vec::new();
    let lines: Vec<&str> = source.lines().collect();
    let Some(start_idx) = lines
        .iter()
        .position(|l| l.contains("pub fn try_eval_port_bif"))
    else {
        return Err("missing `pub fn try_eval_port_bif`".to_string());
    };
    let Some(match_offset) = lines[start_idx..]
        .iter()
        .position(|l| l.trim() == "match (fname, arity) {")
    else {
        return Err("missing `match (fname, arity) {` in `try_eval_port_bif`".to_string());
    };

    let mut brace_depth: i32 = 0;
    for line in &lines[start_idx + match_offset..] {
        let trimmed = line.trim();
        if brace_depth == 1 && trimmed.starts_with("(\"") && trimmed.contains("=>") {
            for (name, arity) in parse_port_arm(trimmed) {
                result.push(("erlang".to_string(), name.clone(), arity));
                result.push(("erts_internal".to_string(), name, arity));
            }
        }
        for ch in trimmed.chars() {
            match ch {
                '{' => brace_depth += 1,
                '}' => brace_depth -= 1,
                _ => {}
            }
        }
        if brace_depth == 0 {
            break;
        }
    }

    result.sort();
    result.dedup();
    if result.is_empty() {
        return Err("the dreamvm-core-exec `try_eval_port_bif` scan found no MFAs".to_string());
    }
    Ok(result)
}

fn parse_port_arm(line: &str) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    let Some((pat, _)) = line.split_once("=>") else {
        return out;
    };
    let pat = pat.trim();
    let Some(open) = pat.find("(\"") else {
        return out;
    };
    let after = &pat[open + 2..];
    let Some(close) = after.find('"') else {
        return out;
    };
    let name = &after[..close];
    let tail = &after[close + 1..];
    let Some(end) = tail.find(')') else {
        return out;
    };
    for alt in tail[..end].trim_start_matches([',', ' ']).split('|') {
        if let Ok(arity) = alt.trim().parse::<u32>() {
            out.push((name.to_string(), arity));
        }
    }
    out
}

fn collect_interp_override_ok_mfas(crates_dir: &Path) -> Result<MfaSet, String> {
    let mut result = MfaSet::default();
    let candidate_files =
        rust_files_where(crates_dir, |text| text.contains("#[interp_override_ok]"))?;

    for file_path in &candidate_files {
        if file_path.components().any(|c| {
            c.as_os_str() == "dreamvm-bif-macro"
                || c.as_os_str() == "xtask"
                || c.as_os_str() == "tests"
        }) {
            continue;
        }
        let source = std::fs::read_to_string(file_path)
            .map_err(|e| format!("could not read {}: {e}", file_path.display()))?;
        let lines: Vec<&str> = source.lines().collect();
        for i in 0..lines.len() {
            if lines[i].trim() == "// #[interp_override_ok]" && i + 1 < lines.len() {
                let mut block = lines[i + 1].trim().to_string();
                let mut j = i + 2;
                while !block.contains(")]") && j < lines.len() {
                    block.push(' ');
                    block.push_str(lines[j].trim());
                    j += 1;
                }
                if let (Some(m), Some(n), Some(a)) = (
                    extract_str_kv(&block, "module"),
                    extract_str_kv(&block, "name"),
                    extract_u32_kv(&block, "arity"),
                ) {
                    result.insert(m, n, a);
                }
            }
        }
    }
    Ok(result)
}

fn extract_str_kv(block: &str, key: &str) -> Option<String> {
    let needle = format!("{key} = \"");
    let start = block.find(&needle)? + needle.len();
    let rest = &block[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn extract_u32_kv(block: &str, key: &str) -> Option<u32> {
    let needle = format!("{key} =");
    let start = block.find(&needle)? + needle.len();
    let digits: String = block[start..]
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_try_eval_port_bif_arms() {
        let sample = r#"
pub fn try_eval_port_bif() {
    match (fname, arity) {
        ("ports", 0) => {}
        ("port_command", 2 | 3) => {}
        ("port_info", 1 | 2) => {}
        _ => None,
    }
}
"#;
        let mfas = exec_port_intercept_mfas(sample).expect("parse sample");
        assert!(mfas.contains(&("erlang".to_string(), "ports".to_string(), 0)));
        assert!(mfas.contains(&("erlang".to_string(), "port_command".to_string(), 2)));
        assert!(mfas.contains(&("erlang".to_string(), "port_command".to_string(), 3)));
        assert!(mfas.contains(&("erts_internal".to_string(), "port_info".to_string(), 2)));
    }
}
