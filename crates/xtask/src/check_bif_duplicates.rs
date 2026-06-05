//! `cargo xtask check-bif-duplicates` -- fast-fail BIF registration checks.
//!
//! ## Why this exists
//!
//! A `crc32` clash (two agents independently landed `#[bif(module="erlang",
//! name="crc32", arity=1)]` in `stdlib.rs` and `checksum.rs`) only surfaced at
//! `BifTable::new()` panic time -- too late in the build cycle. This subcommand
//! surfaces the same violation at `just gate` time so it fails fast before
//! commits land.
//!
//! ## What it checks
//!
//! 1. **Inventory-collected BIFs**: walks
//!    `inventory::iter::<dreamvm_error::BifRegistration>()` which collects every
//!    `#[bif]`-annotated function in all linked crates. Detects duplicate
//!    `(module, name, arity)` triples.
//!
//! 2. **PROCESS_BIF_REGISTRY**: walks the static `ProcessBifEntry` slice for
//!    the same uniqueness property.
//!
//! 3. **wants_process coverage**: scans workspace source files for every
//!    `#[bif(...wants_process = true...)]` declaration. The `#[bif]` macro
//!    suppresses `inventory::submit!` for wants_process BIFs, so they are
//!    completely unreachable from BEAM bytecode unless they are also hand-wired
//!    into `PROCESS_BIF_REGISTRY`. Any declaration missing from the registry
//!    is a silent dead BIF and is reported as an error.
//!
//! ## Linked-crate coverage
//!
//! The xtask binary links the BIF crates that are direct dependencies of this
//! crate (see `Cargo.toml`). Any BIF crate absent from xtask's dependency tree
//! is not covered; the comment in `Cargo.toml` names the gap. Duplicates within
//! the covered surface are caught; duplicates that cross the coverage boundary
//! still surface at `BifTable::new()` in test runs.
//!
//! ## Output
//!
//! On success: a one-line summary of how many BIFs were checked.
//! On failure: each duplicate triple is reported with all registration sites
//! (where available from the `BifRegistration` struct).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_bif_erlang::{BIF_REGISTRY, PROCESS_BIF_REGISTRY};

/// Entry point for `cargo xtask check-bif-duplicates`.
pub fn cmd_check_bif_duplicates() -> Result<(), String> {
    let mut errors: Vec<String> = Vec::new();

    check_inventory_bifs(&mut errors);
    check_process_bif_registry(&mut errors);
    check_wants_process_registry_coverage(&mut errors)?;

    if errors.is_empty() {
        let inv_count = BIF_REGISTRY.len();
        let proc_count = PROCESS_BIF_REGISTRY.len();
        eprintln!(
            "check-bif-duplicates: ok ({inv_count} inventory BIFs + \
             {proc_count} process BIFs; no duplicates)"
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

/// Walk the inventory-collected BIFs and report any `(module, name, arity)` that
/// appears more than once.
///
/// Uses `BIF_REGISTRY` (the `LazyLock<Vec<BifEntry>>` in `dreamvm-bif-erlang`)
/// which is populated from `inventory::iter::<BifRegistration>()` on first
/// access. Because the xtask binary links all BIF crates listed in its
/// `Cargo.toml`, this covers the full linked BIF surface.
fn check_inventory_bifs(errors: &mut Vec<String>) {
    // Map (module, function, arity) -> count of registrations seen.
    let mut seen: HashMap<(&'static str, &'static str, u32), usize> = HashMap::new();

    for entry in BIF_REGISTRY.iter() {
        *seen
            .entry((entry.module, entry.function, entry.arity))
            .or_insert(0) += 1;
    }

    let mut duplicates: Vec<_> = seen.into_iter().filter(|(_, count)| *count > 1).collect();

    // Sort for deterministic output.
    duplicates.sort_by_key(|((m, f, a), _)| (*m, *f, *a));

    for ((module, function, arity), count) in duplicates {
        errors.push(format!(
            "check-bif-duplicates: duplicate inventory BIF \
             {module}:{function}/{arity} registered {count} times \
             (two or more #[bif] annotations claim the same MFA)"
        ));
    }
}

/// Walk `PROCESS_BIF_REGISTRY` and report any `(module, name, arity)` that
/// appears more than once.
fn check_process_bif_registry(errors: &mut Vec<String>) {
    let mut seen: HashMap<(&'static str, &'static str, u32), usize> = HashMap::new();

    for entry in PROCESS_BIF_REGISTRY.iter() {
        *seen
            .entry((entry.module, entry.function, entry.arity))
            .or_insert(0) += 1;
    }

    let mut duplicates: Vec<_> = seen.into_iter().filter(|(_, count)| *count > 1).collect();

    duplicates.sort_by_key(|((m, f, a), _)| (*m, *f, *a));

    for ((module, function, arity), count) in duplicates {
        errors.push(format!(
            "check-bif-duplicates: duplicate PROCESS_BIF_REGISTRY entry \
             {module}:{function}/{arity} registered {count} times \
             (two or more ProcessBifEntry structs claim the same MFA)"
        ));
    }
}

// ---------------------------------------------------------------------------
// wants_process registry coverage check
// ---------------------------------------------------------------------------

/// Check that every `#[bif(...wants_process = true...)]` declaration in the
/// workspace is also present in `PROCESS_BIF_REGISTRY`.
///
/// ## Why this is necessary
///
/// The `#[bif]` macro's `wants_process = true` path generates a
/// `ProcessBifFn`-typed shim but intentionally suppresses the
/// `inventory::submit!` call (the shim signature is incompatible with the
/// regular `BifFn` inventory type). That means a wants_process BIF that is
/// NOT added to `PROCESS_BIF_REGISTRY` is compiled silently but is completely
/// unreachable from BEAM bytecode -- the BIF does nothing. This check ensures
/// any such omission is caught at `just gate` time.
///
/// ## Scan strategy
///
/// 1. Use `rg` (ripgrep) to locate every `.rs` file in the workspace `crates/`
///    directory that contains `wants_process = true`. This filters to only
///    files that could have relevant `#[bif]` attributes, avoiding a full tree
///    walk.
/// 2. For each candidate file, skip test directories and the proc-macro crate
///    (`dreamvm-bif-macro`), which contains examples and scaffolding but no
///    production BIF registrations.
/// 3. Parse each file's source text: locate every `#[bif(` attribute block,
///    check whether it contains `wants_process = true`, and if so extract the
///    `module`, `name`, and `arity` values.
/// 4. Compare the extracted MFAs against `PROCESS_BIF_REGISTRY`. Report any
///    that are absent.
///
/// ## Parsing approach
///
/// Attribute arguments may span multiple lines (the common style) or be on a
/// single line. The parser finds each `#[bif(` occurrence, collects lines until
/// the attribute closes (a `)]` line or all args on the same line), then
/// extracts key=value pairs with simple string operations -- no regex needed.
///
/// `rg` is required to be on PATH. If it is absent, the check returns an
/// informational `Err` (not a silent pass) so the missing tool is surfaced.
fn check_wants_process_registry_coverage(errors: &mut Vec<String>) -> Result<(), String> {
    // Build the PROCESS_BIF_REGISTRY lookup set: (module, function, arity).
    let registry_set: std::collections::HashSet<(String, String, u32)> = PROCESS_BIF_REGISTRY
        .iter()
        .map(|e| (e.module.to_string(), e.function.to_string(), e.arity))
        .collect();

    let workspace_root = workspace_root_for_check()?;
    let crates_dir = workspace_root.join("crates");

    // Find files that contain `wants_process = true` using rg.
    let candidate_files = find_candidate_files(&crates_dir)?;

    // For each candidate file, parse #[bif(...)] attributes and check coverage.
    let mut declared: Vec<(String, String, u32, PathBuf)> = Vec::new();

    for file_path in &candidate_files {
        // Skip the proc-macro crate: it contains scaffolding examples and
        // compile-pass test fixtures, not production BIF registrations.
        if file_path
            .components()
            .any(|c| c.as_os_str() == "dreamvm-bif-macro")
        {
            continue;
        }
        // Skip test directories: tests/ subdirs may contain #[bif] usage that
        // is not wired to any production registry.
        if file_path.components().any(|c| c.as_os_str() == "tests") {
            continue;
        }

        let source = std::fs::read_to_string(file_path)
            .map_err(|e| format!("could not read {}: {e}", file_path.display()))?;

        for (module, name, arity) in extract_wants_process_bifs(&source) {
            declared.push((module, name, arity, file_path.clone()));
        }
    }

    // Sort for deterministic output.
    declared.sort_by(|a, b| (&a.0, &a.1, a.2).cmp(&(&b.0, &b.1, b.2)));

    for (module, name, arity, path) in &declared {
        if !registry_set.contains(&(module.clone(), name.clone(), *arity)) {
            errors.push(format!(
                "check-bif-duplicates: {module}:{name}/{arity} declared \
                 wants_process = true but is missing from PROCESS_BIF_REGISTRY \
                 ({})",
                path.display()
            ));
        }
    }

    let covered = declared
        .iter()
        .filter(|(m, f, a, _)| registry_set.contains(&(m.clone(), f.clone(), *a)))
        .count();
    let total = declared.len();
    eprintln!(
        "check-bif-duplicates: wants_process coverage ok \
         ({covered}/{total} declared BIFs present in PROCESS_BIF_REGISTRY)"
    );

    Ok(())
}

/// Locate the workspace root by walking up from the xtask manifest directory.
fn workspace_root_for_check() -> Result<PathBuf, String> {
    let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    xtask_dir
        .ancestors()
        .find(|p| p.join("Cargo.toml").is_file() && p.join("crates").is_dir())
        .ok_or_else(|| "could not locate workspace root from xtask CARGO_MANIFEST_DIR".to_string())
        .map(|p| p.to_path_buf())
}

/// Run `rg -l 'wants_process = true'` in `dir` to find candidate `.rs` files.
///
/// Returns a sorted, deduplicated list of absolute paths. Returns `Err` if
/// `rg` is not on PATH.
fn find_candidate_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let output = Command::new("rg")
        .args([
            "--files-with-matches",
            r"wants_process\s*=\s*true",
            dir.to_str().unwrap_or("."),
            "--glob",
            "*.rs",
        ])
        .output()
        .map_err(|e| {
            format!(
                "could not spawn rg -- is ripgrep installed? (error: {e}). \
                 check-bif-duplicates wants_process coverage requires rg on PATH."
            )
        })?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut paths: Vec<PathBuf> = stdout
        .lines()
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .collect();
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// Parse a single Rust source file's text and return all `(module, name,
/// arity)` triples from `#[bif(...wants_process = true...)]` attributes.
///
/// Handles both the multi-line form (each key on its own line) and the
/// single-line form (`#[bif(module = "m", name = "f", arity = N, ...,
/// wants_process = true)]`).
///
/// Ignores occurrences that are inside doc comments (`///` or `//!`) or
/// regular comments (`//`). Only `#[bif(` that starts at the beginning of the
/// line (after optional whitespace) is treated as a real attribute.
fn extract_wants_process_bifs(source: &str) -> Vec<(String, String, u32)> {
    let mut result = Vec::new();
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        let trimmed = lines[i].trim();

        // Skip comment lines -- doc comments and regular comments both start
        // with `//` when trimmed.
        if trimmed.starts_with("//") {
            i += 1;
            continue;
        }

        // Look for a line that starts with `#[bif(`.
        if !trimmed.starts_with("#[bif(") {
            i += 1;
            continue;
        }

        // Collect the full attribute block. For a single-line attribute the
        // first line already contains `)]`; for a multi-line attribute we keep
        // accumulating until we see a line that ends (after trimming) with
        // `)]` or until `)]` appears anywhere on a line.
        let mut block = String::from(trimmed);
        let mut j = i + 1;

        // If the attribute doesn't close on the first line, keep reading.
        if !is_attr_closed(trimmed) {
            while j < lines.len() {
                let next = lines[j].trim();
                block.push(' ');
                block.push_str(next);
                j += 1;
                if is_attr_closed(next) {
                    break;
                }
            }
        }

        i = j;

        // Only process this block if it contains `wants_process = true`.
        if !block.contains("wants_process") || !block.contains("true") {
            continue;
        }
        // Verify more precisely: look for `wants_process = true` (with possible
        // whitespace around the `=`).
        if !block_has_wants_process(&block) {
            continue;
        }

        // Extract module, name, arity from the flattened block string.
        if let Some(triple) = parse_bif_mfa(&block) {
            result.push(triple);
        }
    }

    result
}

/// Return true if `line` (trimmed) contains the closing `)]` of an attribute.
fn is_attr_closed(line: &str) -> bool {
    line.contains(")]")
}

/// Return true if `block` contains `wants_process = true` (tolerating spaces
/// around `=`).
fn block_has_wants_process(block: &str) -> bool {
    // Quick check: must contain both tokens.
    if !block.contains("wants_process") {
        return false;
    }
    // Walk through the block looking for `wants_process` followed by `=` and
    // then `true`, skipping whitespace between them.
    let b = block.as_bytes();
    let needle = b"wants_process";
    let mut pos = 0;
    while pos + needle.len() <= b.len() {
        if &b[pos..pos + needle.len()] == needle {
            let after = &b[pos + needle.len()..];
            // Skip whitespace and the `=`.
            let rest = after
                .iter()
                .copied()
                .skip_while(|c| c.is_ascii_whitespace());
            let mut chars = rest;
            if chars.next() == Some(b'=') {
                let value_start: String = chars
                    .skip_while(|c| c.is_ascii_whitespace())
                    .take(4)
                    .map(|c| c as char)
                    .collect();
                if value_start == "true" {
                    return true;
                }
            }
        }
        pos += 1;
    }
    false
}

/// Extract `(module, name, arity)` from a flattened `#[bif(...)]` block string.
///
/// Returns `None` if any of the three required fields cannot be found.
fn parse_bif_mfa(block: &str) -> Option<(String, String, u32)> {
    let module = extract_string_field(block, "module")?;
    let name = extract_string_field(block, "name")?;
    let arity = extract_u32_field(block, "arity")?;
    Some((module, name, arity))
}

/// Extract the value of a `key = "value"` field from a bif attribute block.
fn extract_string_field(block: &str, key: &str) -> Option<String> {
    // Find `key = "` in the block.
    let search = format!("{key} = \"");
    let start = block.find(&search)? + search.len();
    let rest = &block[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Extract the value of a `key = N` (integer) field from a bif attribute block.
fn extract_u32_field(block: &str, key: &str) -> Option<u32> {
    // Find `key = ` in the block.
    let search = format!("{key} = ");
    let start = block.find(&search)? + search.len();
    let rest = &block[start..];
    // Collect leading ASCII digits.
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}
