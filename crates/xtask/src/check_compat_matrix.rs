//! `cargo xtask check-compat-matrix` -- cross-check the compat matrix doc
//! against the BIF inventory.
//!
//! ## What this checks
//!
//! The compat matrix (`docs/reference/beam-compat-matrix.md`) documents per-module
//! coverage status for operators deploying DREAM.  When BIFs land or get
//! removed, the matrix can drift without anyone noticing -- a module gets
//! native BIFs but still shows "auto-loaded", or a module ships BIFs with no
//! matrix entry at all.
//!
//! Three checks are run:
//!
//! 1. **Missing matrix rows** -- a module has at least one registered BIF in
//!    the workspace source (or an interp dispatch intercept) but the compat
//!    matrix has no row for it.
//!
//! 2. **Stale matrix rows** -- a matrix row with a `partial` or `faithful`
//!    status implies native BIFs are present, but the BIF inventory has none
//!    and the interp does not intercept it.
//!
//! 3. **Status mismatch** -- a matrix row says `auto-loaded` or
//!    `unimplemented` (i.e., "no native implementation at all") but the BIF
//!    inventory or interp dispatch has one or more entries for that module.
//!    Note: `stubbed` + native BIFs is acceptable (the BIFs are the stubs).
//!
//! ## BIF inventory sources
//!
//! Three sources contribute to the per-module implementation set:
//!
//! 1. **BIF registry source scan** -- workspace `.rs` files are scanned for
//!    `module = "…"` patterns in `#[bif(…)]` annotations and static
//!    `BifEntry` struct-literal blocks and crate-default `bif_module!`
//!    declarations.
//!
//! 2. **Interp dispatch intercepts** -- the `dreamvm-interp/src/` sources are
//!    scanned (using the same parser as `check-bif-duplicates`) for hard-coded
//!    intercept functions (`try_intercept_*`).  Modules handled
//!    exclusively via interp dispatch (e.g. `application`, `code`, `pg`) have
//!    no BIF-registry entries but are still "natively implemented."
//!
//! 3. Built-in hosted child factories in `dreamvm-host-runtime` supply native
//!    processes behind ordinary OTP wrappers. Their original factory name
//!    guards identify the implemented modules; custom application factory
//!    names are not public OTP module implementations.
//!
//! ## Internal-module exclusions
//!
//! Several modules in the BIF inventory are DREAM-internal infrastructure and
//! are not operator-facing BEAM modules.  They are excluded from the "missing
//! matrix entry" check:
//!
//! - `dreamvm_internal` -- DREAM logging plumbing, not a real OTP module.
//! - `erts_internal`  -- OTP-internal BIF surface; routes `atomics:*` and
//!   other VM-primitive calls through thin wrappers.
//! - `erts_debug`     -- OTP debug/introspection; not a supported public API.
//!
//! ## Output
//!
//! On success: a one-line summary.
//! On failure: one line per finding in the form
//! `docs/reference/beam-compat-matrix.md:LINE: <TYPE> -- <detail>`.

use crate::workspace::{rust_files_where, workspace_root};
use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::check_bif_duplicates::{interp_intercept_mfas, read_interp_sources};

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Entry point for `cargo xtask check-compat-matrix`.
pub fn cmd_check_compat_matrix() -> Result<(), String> {
    let workspace_root = workspace_root()?;
    let matrix_path = workspace_root
        .join("docs")
        .join("reference")
        .join("beam-compat-matrix.md");

    if !matrix_path.exists() {
        return Err(format!(
            "compat matrix not found at {}",
            matrix_path.display()
        ));
    }

    let matrix_source = std::fs::read_to_string(&matrix_path)
        .map_err(|e| format!("could not read {}: {e}", matrix_path.display()))?;

    // Parse the matrix: module -> (line number, status category).
    let matrix_modules = parse_matrix_modules(&matrix_source);

    // Build the BIF inventory: set of module names that have at least one
    // registered BIF in the workspace source.
    let bif_modules = collect_bif_modules(&workspace_root)?;

    // Build the interp-dispatch module set: modules handled by hard-coded
    // intercepts in dreamvm-interp (not in BIF registry).
    let interp_modules = collect_interp_modules(&workspace_root)?;

    // Native hosted children also implement behavior behind OTP wrappers.
    let hosted_modules = collect_hosted_modules(&workspace_root)?;
    let mut impl_modules: HashSet<String> = bif_modules.clone();
    impl_modules.extend(interp_modules);
    impl_modules.extend(hosted_modules);

    // Run all three checks.
    let mut findings: Vec<String> = Vec::new();
    let rel_matrix = matrix_path
        .strip_prefix(&workspace_root)
        .unwrap_or(&matrix_path)
        .display()
        .to_string();

    check_missing_matrix_rows(&impl_modules, &matrix_modules, &rel_matrix, &mut findings);
    check_stale_matrix_rows(&matrix_modules, &impl_modules, &rel_matrix, &mut findings);
    check_status_mismatch(&matrix_modules, &impl_modules, &rel_matrix, &mut findings);

    if findings.is_empty() {
        eprintln!(
            "check-compat-matrix: ok ({} matrix modules, {} impl modules (bif+interp+hosted); no drift)",
            matrix_modules.len(),
            impl_modules.len(),
        );
        Ok(())
    } else {
        for f in &findings {
            eprintln!("{f}");
        }
        Err(format!(
            "{} compat-matrix finding(s) -- update docs/reference/beam-compat-matrix.md",
            findings.len()
        ))
    }
}

// ---------------------------------------------------------------------------
// Status classification
// ---------------------------------------------------------------------------

/// Broad coverage category parsed from the status column of a matrix row.
///
/// The status column uses informal English (e.g. "partial/faithful",
/// "faithful (via auto-load + AC intercept)"), so we classify by prefix
/// substring match after lower-casing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MatrixStatus {
    /// `partial` or `faithful` -- implies at least some native implementation
    /// present (BIFs, interp dispatch, or hosted children).
    HasImpl,
    /// `stubbed` -- intercepted by the VM dispatch loop as no-ops or
    /// synthetics.  BIFs and interp intercepts can both be stubs; this is a
    /// valid status alongside a BIF inventory entry.
    Stubbed,
    /// `auto-loaded` -- no native implementation; loads real OTP `.beam`.
    AutoLoaded,
    /// `unimplemented` -- no native implementation, not auto-loaded.
    Unimplemented,
}

impl MatrixStatus {
    /// Return true if the status *claims* some native implementation (BIFs,
    /// interp dispatch, or hosted children).
    pub(crate) fn claims_native_impl(self) -> bool {
        matches!(self, MatrixStatus::HasImpl | MatrixStatus::Stubbed)
    }

    /// Return true if the status *claims* no native implementation at all.
    ///
    /// `stubbed` is NOT included: stubs can be implemented as native BIFs
    /// or interp intercepts, so `stubbed` + BIFs is correct, not a mismatch.
    pub(crate) fn claims_no_native_impl(self) -> bool {
        matches!(self, MatrixStatus::AutoLoaded | MatrixStatus::Unimplemented)
    }
}

/// Parse the raw status cell text into a [`MatrixStatus`].
pub(crate) fn classify_status(raw: &str) -> MatrixStatus {
    let lower = raw.to_lowercase();
    if lower.contains("unimplemented") {
        MatrixStatus::Unimplemented
    } else if lower.contains("auto-loaded") || lower.contains("auto loaded") {
        MatrixStatus::AutoLoaded
    } else if lower.contains("stubbed") {
        MatrixStatus::Stubbed
    } else {
        // "partial", "faithful", or any combination thereof.
        MatrixStatus::HasImpl
    }
}

// ---------------------------------------------------------------------------
// Matrix parser
// ---------------------------------------------------------------------------

/// A parsed row from the compat matrix stdlib-modules table.
#[derive(Debug, Clone)]
pub(crate) struct MatrixRow {
    /// 1-based line number in the markdown file.
    pub line: usize,
    /// Erlang module name (without backticks).
    pub module: String,
    /// Classified status.
    pub status: MatrixStatus,
    /// Raw status cell text, for diagnostics.
    pub raw_status: String,
}

/// Parse all stdlib-module table rows from the compat matrix markdown source.
///
/// Extracts rows of the form `` | `module` | status | … | ``.
/// The Phoenix-stack table (rows like `| ETS for PubSub routing tables | … |`)
/// uses requirement descriptions, not module names; those rows are skipped
/// because the module name pattern requires the first cell to be a backtick-
/// quoted identifier matching `[a-z_][a-z0-9_]*`.
///
/// Returns a map from module name to the first matching row (duplicates in the
/// doc are intentional only in the Phoenix-stack table, which is filtered).
pub(crate) fn parse_matrix_modules(source: &str) -> HashMap<String, MatrixRow> {
    let mut result = HashMap::new();

    for (idx, line) in source.lines().enumerate() {
        let lineno = idx + 1;
        let trimmed = line.trim();

        // Table rows start with `|`.
        if !trimmed.starts_with('|') {
            continue;
        }

        // Split on `|` and take the first two non-empty cells.
        let cells: Vec<&str> = trimmed.split('|').map(str::trim).collect();
        // cells[0] is empty (before the leading `|`), cells[1] is module cell,
        // cells[2] is status cell.
        if cells.len() < 4 {
            continue;
        }
        let module_cell = cells[1].trim();
        let status_cell = cells[2].trim();

        // Module cell must be `name` (backtick-quoted lowercase identifier).
        if !module_cell.starts_with('`') || !module_cell.ends_with('`') {
            continue;
        }
        let module_name = &module_cell[1..module_cell.len() - 1];
        // Validate: must be a valid Erlang module atom (lowercase, underscores, digits).
        if !is_erlang_module_name(module_name) {
            continue;
        }

        // Skip header/separator rows (status cell is `---` etc.).
        if status_cell.starts_with("---") || status_cell == "Status" {
            continue;
        }

        let status = classify_status(status_cell);
        result.entry(module_name.to_string()).or_insert(MatrixRow {
            line: lineno,
            module: module_name.to_string(),
            status,
            raw_status: status_cell.to_string(),
        });
    }

    result
}

/// Return true if `s` looks like a valid Erlang module name atom:
/// starts with a lowercase ASCII letter or underscore, remainder is
/// lowercase ASCII letters, digits, or underscores.
fn is_erlang_module_name(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let mut chars = s.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_lowercase() && first != '_' {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

// ---------------------------------------------------------------------------
// BIF inventory builder
// ---------------------------------------------------------------------------

/// Modules excluded from the "missing matrix entry" check.
///
/// These are DREAM-internal or OTP-internal infrastructure modules that are
/// not part of the operator-facing BEAM compatibility surface:
///
/// - `dreamvm_internal`: DREAM-private logging / event plumbing.
/// - `dreamvm_boot_driver`: private boot and child initialization plumbing.
/// - `erts_internal`: OTP-internal BIF surface; routes `atomics:*` and other
///   VM-primitive calls through thin wrappers; `erts_internal` itself is not
///   a documented public OTP API.
/// - `erts_debug`: OTP debug/introspection utilities; not a supported public
///   API for application code.
const INTERNAL_MODULES: &[&str] = &[
    "dreamvm_internal",
    "dreamvm_boot_driver",
    "erts_internal",
    "erts_debug",
];

/// Scan workspace source files and return the set of module names that have
/// at least one registered BIF.
///
/// Three forms are recognized:
///
/// 1. `#[bif(… module = "name" …)]` annotation (inventory-based BIFs).
/// 2. Struct-literal `module: "name",` inside static `BIF_REGISTRY` slices.
/// 3. Crate-default `bif_module!("name")` declarations, including qualified paths.
///
/// Test directories (`/tests/`), inline test modules (`#[cfg(test)] mod
/// tests`), the proc-macro crate (`dreamvm-bif-macro`), the xtask crate, and
/// benchmark directories (`/benches/`) are skipped.
pub(crate) fn collect_bif_modules(workspace_root: &Path) -> Result<HashSet<String>, String> {
    let crates_dir = workspace_root.join("crates");

    // Include crate-default declarations whose BIFs live in sibling files.
    let candidate_files = rust_files_where(&crates_dir, |text| text.contains("module"))?;
    let mut modules = HashSet::new();

    for file_path in candidate_files {
        // Skip excluded paths.
        if should_skip_path(&file_path) {
            continue;
        }

        let source = std::fs::read_to_string(&file_path)
            .map_err(|e| format!("could not read {}: {e}", file_path.display()))?;

        for module in extract_bif_modules_from_source(&source) {
            modules.insert(module);
        }
    }

    Ok(modules)
}

/// Scan the `dreamvm-interp/src/` sources and return the set of module names
/// whose functions are intercepted by the hard-coded dispatch functions.
///
/// This covers modules like `code`, `net_kernel`, and `init` that have no
/// BIF-registry entries but are handled natively by the interp intercepts
/// (the `try_intercept_*` functions).
///
/// Two strategies are combined:
///
/// 1. `interp_intercept_mfas` (from `check_bif_duplicates`) -- parses
///    the port intercept's MFA list.  Yields module names `erlang` and
///    `erts_internal`.
///
/// 2. Module-name guard scan -- scans for `module_name != "X"` or
///    `module_name == "X"` guard patterns that appear at the top of
///    `try_intercept_*` functions.  These guards are the reliable indicator
///    that module `"X"` is intercepted.
fn collect_interp_modules(workspace_root: &Path) -> Result<HashSet<String>, String> {
    if !workspace_root.join("crates/dreamvm-interp/src").is_dir() {
        // Not an error -- the interp crate may be absent in minimal test setups.
        return Ok(HashSet::new());
    }

    let source = read_interp_sources(workspace_root)?;

    // Strategy 1: MFA match-arm parser (covers erlang + erts_internal).
    let mfas = interp_intercept_mfas(&source)?;
    let mut modules: HashSet<String> = mfas.into_iter().map(|(m, _, _)| m).collect();

    // Strategy 2: module-name guard scan.
    modules.extend(extract_interp_module_guards(&source));

    Ok(modules)
}

/// Inventory only the built-in factory owners installed by CompiledFactories.
/// The module name comes from each factory's actual admission guard, not the
/// compatibility row or its private native factory type name.
fn collect_hosted_modules(workspace_root: &Path) -> Result<HashSet<String>, String> {
    let host = workspace_root.join("crates/dreamvm-host-runtime/src");
    let wiring_path = host.join("compiled_native_child.rs");
    if !wiring_path.exists() {
        return Ok(HashSet::new());
    }
    let wiring = std::fs::read_to_string(&wiring_path)
        .map_err(|error| format!("read {}: {error}", wiring_path.display()))?;
    let mut modules = HashSet::new();
    for (owner, factory) in [("net_kernel_host", "NetKernelChildFactory")] {
        let field_type = format!(": crate::{owner}::{factory},");
        if !wiring.lines().any(|line| {
            let line = line.trim();
            !line.starts_with("//") && line.ends_with(&field_type)
        }) {
            continue;
        }
        let path = host.join(format!("{owner}.rs"));
        let source = std::fs::read_to_string(&path)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        modules.extend(extract_hosted_module_guards(&source));
    }
    Ok(modules)
}

fn extract_hosted_module_guards(source: &str) -> Vec<String> {
    source
        .lines()
        .filter_map(|line| {
            let guarded = line.trim().strip_prefix("if name.as_str() != \"")?;
            let (name, _) = guarded.split_once('"')?;
            is_erlang_module_name(name).then(|| name.to_owned())
        })
        .collect()
}

/// Scan the interp source for `module_name != "X"` and `module_name == "X"`
/// guard patterns that appear inside `try_intercept_*` function bodies.
///
/// These guards are how each `try_intercept_*` function identifies its target
/// module (the function returns `None` immediately when the guard fails).
/// Extracting them gives a reliable list of modules that are intercepted.
///
/// Only module names matching the Erlang atom pattern are returned.
pub(crate) fn extract_interp_module_guards(source: &str) -> Vec<String> {
    let mut result = Vec::new();

    for line in source.lines() {
        let trimmed = line.trim();
        // Skip comments.
        if trimmed.starts_with("//") {
            continue;
        }
        // Look for `module_name != "X"` or `module_name == "X"`.
        for op in &[r#"module_name != ""#, r#"module_name == ""#] {
            if let Some(rest) = trimmed.find(op).map(|pos| &trimmed[pos + op.len()..])
                && let Some(end) = rest.find('"')
            {
                let name = &rest[..end];
                if is_erlang_module_name(name) {
                    result.push(name.to_string());
                }
            }
        }
    }

    result.sort();
    result.dedup();
    result
}

/// Return true if the file path should be skipped (test dirs and test-module
/// files, macro crate, xtask, benches, test helper crates).
fn should_skip_path(path: &Path) -> bool {
    // A `#[cfg(test)] mod tests;` split out of its parent is a file named
    // `tests.rs` or `*_tests.rs`; its BIFs are test fixtures, like the inline
    // test scopes the line scanner skips.
    let stem = path.file_stem().map(|s| s.to_string_lossy());
    if stem
        .as_deref()
        .is_some_and(|s| s == "tests" || s.ends_with("_tests"))
    {
        return true;
    }
    path.components().any(|c| {
        let s = c.as_os_str().to_string_lossy();
        s == "tests"
            || s == "benches"
            || s == "dreamvm-bif-macro"
            || s == "xtask"
            || s == "dreamvm-test-harness"
            || s == "dreamvm-test-fixtures"
            || s == "dreamvm-test-toolchain"
            || s == "dreamvm-acceptance"
    })
}

/// Extract all BIF module names from a single source file's text.
///
/// Recognizes explicit registrations and crate-default declarations:
///
/// 1. `#[bif(` annotation block containing `module = "name"`.
/// 2. `module: "name",` struct field literal in `BIF_REGISTRY` slices.
/// 3. `bif_module!("name")`, optionally qualified with a Rust module path.
///
/// Lines inside `#[cfg(test)]` blocks (inline `mod tests { … }` sections in
/// production source files) are skipped; only top-level BIF registrations
/// count.
///
/// Comment lines and `#[cfg(test)]` test module blocks are skipped.
/// Only module names matching the Erlang atom pattern
/// (`[a-z_][a-z0-9_]*`) are returned; string literals that look like
/// function/variable names or test scaffolding are discarded.
pub(crate) fn extract_bif_modules_from_source(source: &str) -> Vec<String> {
    let mut result = Vec::new();
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0;

    // Track nesting depth inside `#[cfg(test)]` + `mod tests {` blocks so we
    // skip test scaffolding in production source files.
    let mut test_block_depth: u32 = 0;
    let mut entering_test_block = false;
    // Hand-written registries use a family of names (`BIF_REGISTRY`,
    // `HO_BIF_REGISTRY`, `ETS_BIF_REGISTRY`, ...). A `module: "..."` field
    // outside one of those statics may be an import, an error value, or any
    // other ordinary Rust struct and must not enter the compatibility matrix.
    let mut registry_depth: i32 = 0;
    let mut in_registry = false;

    while i < lines.len() {
        let trimmed = lines[i].trim();

        // Detect `#[cfg(test)]` annotation.
        if trimmed == "#[cfg(test)]" {
            entering_test_block = true;
            i += 1;
            continue;
        }

        // Detect the `mod tests {` that follows `#[cfg(test)]`.
        if entering_test_block {
            if trimmed.starts_with("mod ") && trimmed.ends_with('{') {
                test_block_depth += 1;
            }
            entering_test_block = false;
            i += 1;
            continue;
        }

        // Track brace depth while inside a test block.
        if test_block_depth > 0 {
            for ch in trimmed.chars() {
                match ch {
                    '{' => test_block_depth += 1,
                    '}' => {
                        test_block_depth = test_block_depth.saturating_sub(1);
                    }
                    _ => {}
                }
            }
            i += 1;
            continue;
        }

        // Skip comment lines.
        if trimmed.starts_with("//") {
            i += 1;
            continue;
        }

        // A crate-default declaration also covers BIFs in sibling files.
        // Reuse the existing comment/test filtering before reading its string.
        if let Some((path, _)) = trimmed.split_once('!')
            && path.trim().split("::").last() == Some("bif_module")
        {
            let mut block = trimmed.to_string();
            while !block.contains(';') && i + 1 < lines.len() {
                i += 1;
                block.push(' ');
                block.push_str(lines[i].trim());
            }
            if let Some(module) = extract_module_from_default_declaration(&block)
                && is_erlang_module_name(&module)
            {
                result.push(module);
            }
            i += 1;
            continue;
        }

        // Pattern 1: #[bif(…)] annotation block.
        if trimmed.starts_with("#[bif(") || trimmed.starts_with("#[dreamvm_bif_macro::bif(") {
            // Collect the full attribute block (may span multiple lines).
            let mut block = trimmed.to_string();
            let mut j = i + 1;
            if !is_attr_block_closed(trimmed) {
                while j < lines.len() {
                    let next = lines[j].trim();
                    block.push(' ');
                    block.push_str(next);
                    j += 1;
                    if is_attr_block_closed(next) {
                        break;
                    }
                }
            }
            i = j;

            if let Some(m) = extract_module_from_bif_attr(&block)
                && is_erlang_module_name(&m)
            {
                result.push(m);
            }
            continue;
        }

        if is_bif_registry_declaration(trimmed) {
            in_registry = true;
            registry_depth = delimiter_delta(trimmed);
        } else if in_registry {
            registry_depth += delimiter_delta(trimmed);
        }

        // Pattern 2: struct field `module: "name",` inside a hand-written
        // BIF registry. Restricting this to the registry declaration avoids
        // treating unrelated error/import/config structs as BIF entries.
        if in_registry
            && let Some(m) = extract_module_from_struct_field(trimmed)
            && is_erlang_module_name(&m)
        {
            result.push(m);
        }

        if in_registry && registry_depth == 0 && trimmed.ends_with(';') {
            in_registry = false;
        }

        i += 1;
    }

    result.sort();
    result.dedup();
    result
}

/// Read the string argument of a bare or qualified crate-default declaration.
fn extract_module_from_default_declaration(block: &str) -> Option<String> {
    let (path, arguments) = block.split_once('!')?;
    if !path.trim().split("::").all(|part| {
        !part.is_empty()
            && part
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    }) {
        return None;
    }
    let argument = arguments.trim().strip_prefix('(')?.trim_start();
    let literal = argument.strip_prefix('"')?;
    let (module, suffix) = literal.split_once('"')?;
    let suffix = suffix
        .trim()
        .strip_prefix(',')
        .unwrap_or(suffix.trim())
        .trim();
    (suffix == ");").then(|| module.to_owned())
}

/// Whether this line begins a hand-written BIF registry static.
fn is_bif_registry_declaration(line: &str) -> bool {
    let Some(static_pos) = line.find("static ") else {
        return false;
    };
    let declaration = &line[static_pos + "static ".len()..];
    let Some(colon_pos) = declaration.find(':') else {
        return false;
    };
    declaration[..colon_pos].contains("BIF_REGISTRY")
}

/// Net delimiter depth for a registry declaration line.
///
/// Registry initializers contain no delimiter characters in their string
/// fields, so a small lexical count is enough to find the terminating
/// semicolon without parsing Rust syntax.
fn delimiter_delta(line: &str) -> i32 {
    line.chars().fold(0, |depth, ch| match ch {
        '(' | '[' | '{' => depth + 1,
        ')' | ']' | '}' => depth - 1,
        _ => depth,
    })
}

/// Return true if the attribute block string contains the closing `)]`.
fn is_attr_block_closed(s: &str) -> bool {
    s.contains(")]")
}

/// Extract `module = "name"` from a flattened `#[bif(…)]` attribute block.
fn extract_module_from_bif_attr(block: &str) -> Option<String> {
    // Find `module = "` in the block.
    let needle = "module = \"";
    let start = block.find(needle)? + needle.len();
    let rest = &block[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Extract `module: "name"` from a struct-literal field line.
///
/// Matches lines of the form (with optional whitespace):
/// `module: "name",`
/// as found in static `BIF_REGISTRY: &[BifEntry] = &[…]` slices.
fn extract_module_from_struct_field(line: &str) -> Option<String> {
    // Must contain `module:` followed by a string literal.
    let needle = "module:";
    let start = line.find(needle)? + needle.len();
    let rest = line[start..].trim_start();
    if !rest.starts_with('"') {
        return None;
    }
    let inner = &rest[1..];
    let end = inner.find('"')?;
    Some(inner[..end].to_string())
}

// ---------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------

/// Check 1: modules in the implementation set (BIF + interp) that have no
/// entry in the matrix.
///
/// Internal-only modules are excluded (see [`INTERNAL_MODULES`]).
fn check_missing_matrix_rows(
    impl_modules: &HashSet<String>,
    matrix_modules: &HashMap<String, MatrixRow>,
    matrix_rel_path: &str,
    findings: &mut Vec<String>,
) {
    let internal: HashSet<&str> = INTERNAL_MODULES.iter().copied().collect();

    let mut missing: Vec<String> = impl_modules
        .iter()
        .filter(|m| !matrix_modules.contains_key(m.as_str()))
        .filter(|m| !internal.contains(m.as_str()))
        .cloned()
        .collect();
    missing.sort();

    for module in missing {
        findings.push(format!(
            "{matrix_rel_path}: MISSING -- {module} has registered BIFs, \
             interp-dispatch intercepts, or a hosted child in the workspace but has no entry in \
             the compat matrix"
        ));
    }
}

/// Check 2: matrix rows that claim native implementation (`partial`/`faithful`)
/// but the implementation set has nothing for that module.
///
/// This catches stale rows that were not updated when a crate's BIFs were
/// removed or reorganised under a different module name.
fn check_stale_matrix_rows(
    matrix_modules: &HashMap<String, MatrixRow>,
    impl_modules: &HashSet<String>,
    matrix_rel_path: &str,
    findings: &mut Vec<String>,
) {
    let mut stale: Vec<&MatrixRow> = matrix_modules
        .values()
        .filter(|row| row.status.claims_native_impl() && !impl_modules.contains(&row.module))
        .collect();
    stale.sort_by_key(|r| r.line);

    for row in stale {
        findings.push(format!(
            "{matrix_rel_path}:{}: STALE -- {} has status `{}` (implies native \
             implementation) but the BIF, interp-dispatch, and hosted-child inventories \
             have no entry for this module",
            row.line, row.module, row.raw_status
        ));
    }
}

/// Check 3: matrix rows that say "no native implementation at all" (`auto-loaded`
/// or `unimplemented`) but the implementation set has entries for that module.
///
/// `stubbed` is intentionally excluded from this check: a module's BIFs can
/// themselves be stubs (synthetic no-ops or synthetic returns), so
/// `stubbed` + BIFs is correct, not a mismatch.
fn check_status_mismatch(
    matrix_modules: &HashMap<String, MatrixRow>,
    impl_modules: &HashSet<String>,
    matrix_rel_path: &str,
    findings: &mut Vec<String>,
) {
    let mut mismatches: Vec<&MatrixRow> = matrix_modules
        .values()
        .filter(|row| row.status.claims_no_native_impl() && impl_modules.contains(&row.module))
        .collect();
    mismatches.sort_by_key(|r| r.line);

    for row in mismatches {
        findings.push(format!(
            "{matrix_rel_path}:{}: STATUS-MISMATCH -- {} has status `{}` (implies \
             no native implementation) but the BIF, interp-dispatch, or hosted-child inventory has \
             an entry for this module; update the status to `partial`, `faithful`, \
             or `stubbed`",
            row.line, row.module, row.raw_status
        ));
    }
}

// ---------------------------------------------------------------------------
// Workspace root helper
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // classify_status
    // -----------------------------------------------------------------------

    #[test]
    fn native_host_guards_identify_modules_without_bif_entries() {
        let source = r#"
            // if name.as_str() != "comment_only" { return Err(arguments); }
            if name.as_str() != "auth" { return Err(arguments); }
            if type_name.as_str() == "dreamvm_auth" { return self.auth.prepare(arguments); }
        "#;
        assert_eq!(extract_hosted_module_guards(source), ["auth"]);
        let modules = HashSet::from(["auth".to_owned()]);
        let rows = parse_matrix_modules("| `auth` | partial | Supervised native child |\n");
        let mut findings = Vec::new();
        check_stale_matrix_rows(&rows, &modules, "matrix.md", &mut findings);
        assert!(findings.is_empty(), "{findings:?}");
    }

    #[test]
    fn installed_builtin_host_factories_are_in_the_inventory() {
        let root = crate::workspace::workspace_root().expect("workspace root");
        assert_eq!(
            collect_hosted_modules(&root).expect("hosted inventory"),
            HashSet::from(["net_kernel".to_owned()])
        );
    }

    #[test]
    fn classify_faithful_is_has_impl() {
        assert_eq!(classify_status("faithful"), MatrixStatus::HasImpl);
    }

    #[test]
    fn classify_partial_is_has_impl() {
        assert_eq!(classify_status("partial"), MatrixStatus::HasImpl);
    }

    #[test]
    fn classify_partial_faithful_combo() {
        assert_eq!(classify_status("partial/faithful"), MatrixStatus::HasImpl);
    }

    #[test]
    fn classify_auto_loaded() {
        assert_eq!(classify_status("auto-loaded"), MatrixStatus::AutoLoaded);
    }

    #[test]
    fn classify_stubbed() {
        assert_eq!(classify_status("stubbed"), MatrixStatus::Stubbed);
    }

    #[test]
    fn classify_unimplemented() {
        assert_eq!(
            classify_status("unimplemented"),
            MatrixStatus::Unimplemented
        );
    }

    #[test]
    fn classify_faithful_with_parens() {
        // e.g. "faithful (via auto-load + AC intercept)"
        assert_eq!(
            classify_status("faithful (via auto-load + AC intercept)"),
            MatrixStatus::HasImpl
        );
    }

    #[test]
    fn classify_partial_faithful_for_phoenix_path() {
        assert_eq!(
            classify_status("partial (faithful for Phoenix path)"),
            MatrixStatus::HasImpl
        );
    }

    #[test]
    fn stubbed_does_not_claim_no_native_impl() {
        // Stubs can be implemented as BIFs; stubbed + BIFs is acceptable.
        assert!(!MatrixStatus::Stubbed.claims_no_native_impl());
    }

    // -----------------------------------------------------------------------
    // parse_matrix_modules
    // -----------------------------------------------------------------------

    #[test]
    fn parse_simple_table() {
        let src = "\
## Test
| Module | Status | Notes |
| ------ | ------ | ----- |
| `erlang` | partial | some notes |
| `lists` | faithful | list BIFs |
| `string` | auto-loaded | no native BIFs |
";
        let modules = parse_matrix_modules(src);
        assert_eq!(modules.len(), 3);

        let erlang = modules.get("erlang").expect("erlang row");
        assert_eq!(erlang.status, MatrixStatus::HasImpl);
        assert_eq!(erlang.raw_status, "partial");

        let lists = modules.get("lists").expect("lists row");
        assert_eq!(lists.status, MatrixStatus::HasImpl);

        let string = modules.get("string").expect("string row");
        assert_eq!(string.status, MatrixStatus::AutoLoaded);
    }

    #[test]
    fn parse_skips_non_module_cells() {
        // Phoenix-stack table rows use description strings, not module names.
        let src = "\
| ETS for PubSub routing tables | faithful | evidence |
| `gen_tcp` for Bandit listener | faithful | evidence |
| `ssl` TLS listener (Bandit) | faithful | evidence |
| `gen_tcp` | faithful | actual module row |
";
        let modules = parse_matrix_modules(src);
        // Only the last row has a valid module-name cell.
        assert!(modules.contains_key("gen_tcp"), "gen_tcp should be found");
        // Description-style rows should not be parsed as modules.
        assert_eq!(modules.len(), 1, "only one valid module row");
    }

    #[test]
    fn parse_line_numbers_are_one_based() {
        let src = "| `erlang` | partial | notes |\n";
        let modules = parse_matrix_modules(src);
        let row = modules.get("erlang").expect("erlang row");
        assert_eq!(row.line, 1);
    }

    #[test]
    fn parse_deduplicates_first_occurrence() {
        let src = "\
| `lists` | faithful | first |
| `lists` | auto-loaded | second (should be ignored) |
";
        let modules = parse_matrix_modules(src);
        assert_eq!(modules.len(), 1);
        let row = modules.get("lists").expect("lists row");
        assert_eq!(row.status, MatrixStatus::HasImpl);
        assert_eq!(row.raw_status, "faithful");
    }

    // -----------------------------------------------------------------------
    // extract_bif_modules_from_source
    // -----------------------------------------------------------------------

    #[test]
    fn extract_bif_annotation_single_line() {
        let src = r#"
#[dreamvm_bif_macro::bif(module = "math", name = "sin", arity = 1, cost = 1)]
fn bif_sin(arg: Term) -> Result<Term, Exception> { todo!() }
"#;
        let modules = extract_bif_modules_from_source(src);
        assert_eq!(modules, vec!["math"]);
    }

    #[test]
    fn extract_crate_default_module_with_qualified_macro() {
        let source = r#"
// bif_module!("comment_only");
dreamvm_native::bif::bif_module!("dreamvm_liveview");
#[bif(arity = 1)]
fn render() {}
#[cfg(test)]
mod tests {
    bif_module!("test_only");
}
"#;
        assert_eq!(
            extract_bif_modules_from_source(source),
            ["dreamvm_liveview"]
        );
        assert_eq!(
            extract_bif_modules_from_source("bif_module!(\n  \"bare_view\",\n);"),
            ["bare_view"]
        );
        assert!(
            extract_bif_modules_from_source(
                "let description = \"bif_module!(\\\"not_a_declaration\\\");\";"
            )
            .is_empty()
        );
        assert!(should_skip_path(Path::new("crates/view/tests/callback.rs")));
        assert!(should_skip_path(Path::new(
            "crates/dreamvm-bif-macro/src/lib.rs"
        )));
    }

    #[test]
    fn extract_bif_annotation_multi_line() {
        let src = r#"
#[bif(
    module = "counters",
    name = "new",
    arity = 2,
    cost = 1,
)]
fn bif_counters_new(a: Term, b: Term) -> Result<Term, Exception> { todo!() }
"#;
        let modules = extract_bif_modules_from_source(src);
        assert_eq!(modules, vec!["counters"]);
    }

    #[test]
    fn extract_struct_field_module() {
        let src = r#"
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "asn1rt_nif",
        function: "encode_per_complete",
        arity: 1,
        cost: 10,
        func: encode_per_complete_shim,
    },
];
"#;
        let modules = extract_bif_modules_from_source(src);
        assert_eq!(modules, vec!["asn1rt_nif"]);
    }

    #[test]
    fn extract_skips_comment_lines() {
        let src = r#"
// module: "this_is_a_comment",
// #[bif(module = "comment_module", name = "foo", arity = 0, cost = 1)]
#[bif(module = "real_module", name = "bar", arity = 0, cost = 1)]
fn bif_bar() -> Result<Term, Exception> { todo!() }
"#;
        let modules = extract_bif_modules_from_source(src);
        assert_eq!(modules, vec!["real_module"]);
    }

    #[test]
    fn extract_deduplicates_module_names() {
        let src = r#"
#[bif(module = "lists", name = "reverse", arity = 1, cost = 1)]
fn bif_rev(_a: Term) -> Result<Term, Exception> { todo!() }

#[bif(module = "lists", name = "flatten", arity = 1, cost = 1)]
fn bif_flat(_a: Term) -> Result<Term, Exception> { todo!() }
"#;
        let modules = extract_bif_modules_from_source(src);
        assert_eq!(modules, vec!["lists"]);
    }

    #[test]
    fn extract_ignores_non_module_string_fields() {
        // Struct fields named `function:` and `arity:` must not be confused
        // with `module:`.
        let src = r#"
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "ssl",
        function: "listen",
        arity: 2,
    },
];
"#;
        let modules = extract_bif_modules_from_source(src);
        assert_eq!(modules, vec!["ssl"]);
    }

    #[test]
    fn extract_ignores_module_fields_outside_bif_registries() {
        let src = r#"
let boot_error = BootExecError::ApplyWedged {
    module: "application".to_owned(),
    function: "ensure_all_started".to_owned(),
    arity: 1,
    budget: 1,
};
"#;
        assert!(extract_bif_modules_from_source(src).is_empty());
    }

    #[test]
    fn extract_skips_cfg_test_inline_mod() {
        // Inline `#[cfg(test)] mod tests { ... }` blocks in production files
        // often contain test fixtures with scaffold module names like "mymod",
        // "my_mod", "ti3_mod".  These must not appear in the BIF inventory.
        let src = r#"
// Production BIF.
#[bif(module = "real_module", name = "foo", arity = 0, cost = 1)]
fn bif_foo() -> Result<Term, Exception> { todo!() }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn some_test() {
        let x = BifEntry {
            module: "mymod",
            function: "bar",
            arity: 0,
        };
        assert_eq!(x.module, "mymod");
    }
}
"#;
        let modules = extract_bif_modules_from_source(src);
        assert_eq!(modules, vec!["real_module"]);
    }

    // -----------------------------------------------------------------------
    // check_missing_matrix_rows
    // -----------------------------------------------------------------------

    #[test]
    fn missing_row_reported() {
        let mut impl_modules = HashSet::new();
        impl_modules.insert("zlib".to_string());

        let matrix_modules: HashMap<String, MatrixRow> = HashMap::new();

        let mut findings = Vec::new();
        check_missing_matrix_rows(
            &impl_modules,
            &matrix_modules,
            "docs/reference/beam-compat-matrix.md",
            &mut findings,
        );

        assert_eq!(findings.len(), 1);
        assert!(findings[0].contains("MISSING"));
        assert!(findings[0].contains("zlib"));
    }

    #[test]
    fn internal_modules_not_flagged_as_missing() {
        let mut impl_modules = HashSet::new();
        for m in INTERNAL_MODULES {
            impl_modules.insert(m.to_string());
        }

        let matrix_modules: HashMap<String, MatrixRow> = HashMap::new();

        let mut findings = Vec::new();
        check_missing_matrix_rows(
            &impl_modules,
            &matrix_modules,
            "docs/reference/beam-compat-matrix.md",
            &mut findings,
        );

        assert!(
            findings.is_empty(),
            "internal modules must not generate MISSING findings"
        );
    }

    // -----------------------------------------------------------------------
    // check_stale_matrix_rows
    // -----------------------------------------------------------------------

    #[test]
    fn stale_row_reported_when_no_impl() {
        let mut matrix_modules = HashMap::new();
        matrix_modules.insert(
            "phantom".to_string(),
            MatrixRow {
                line: 10,
                module: "phantom".to_string(),
                status: MatrixStatus::HasImpl,
                raw_status: "faithful".to_string(),
            },
        );

        let impl_modules: HashSet<String> = HashSet::new();

        let mut findings = Vec::new();
        check_stale_matrix_rows(
            &matrix_modules,
            &impl_modules,
            "docs/reference/beam-compat-matrix.md",
            &mut findings,
        );

        assert_eq!(findings.len(), 1);
        assert!(findings[0].contains("STALE"));
        assert!(findings[0].contains("phantom"));
        assert!(findings[0].contains(":10:"));
    }

    #[test]
    fn auto_loaded_row_not_stale_when_no_impl() {
        let mut matrix_modules = HashMap::new();
        matrix_modules.insert(
            "string".to_string(),
            MatrixRow {
                line: 5,
                module: "string".to_string(),
                status: MatrixStatus::AutoLoaded,
                raw_status: "auto-loaded".to_string(),
            },
        );

        let impl_modules: HashSet<String> = HashSet::new();

        let mut findings = Vec::new();
        check_stale_matrix_rows(
            &matrix_modules,
            &impl_modules,
            "docs/reference/beam-compat-matrix.md",
            &mut findings,
        );

        assert!(
            findings.is_empty(),
            "auto-loaded rows with no impl are fine"
        );
    }

    // -----------------------------------------------------------------------
    // check_status_mismatch
    // -----------------------------------------------------------------------

    #[test]
    fn status_mismatch_auto_loaded_with_bifs() {
        let mut matrix_modules = HashMap::new();
        matrix_modules.insert(
            "rand".to_string(),
            MatrixRow {
                line: 116,
                module: "rand".to_string(),
                status: MatrixStatus::AutoLoaded,
                raw_status: "auto-loaded".to_string(),
            },
        );

        let mut impl_modules = HashSet::new();
        impl_modules.insert("rand".to_string());

        let mut findings = Vec::new();
        check_status_mismatch(
            &matrix_modules,
            &impl_modules,
            "docs/reference/beam-compat-matrix.md",
            &mut findings,
        );

        assert_eq!(findings.len(), 1);
        assert!(findings[0].contains("STATUS-MISMATCH"));
        assert!(findings[0].contains("rand"));
        assert!(findings[0].contains(":116:"));
    }

    #[test]
    fn status_mismatch_unimplemented_with_bifs() {
        let mut matrix_modules = HashMap::new();
        matrix_modules.insert(
            "public_key".to_string(),
            MatrixRow {
                line: 99,
                module: "public_key".to_string(),
                status: MatrixStatus::Unimplemented,
                raw_status: "unimplemented".to_string(),
            },
        );

        let mut impl_modules = HashSet::new();
        impl_modules.insert("public_key".to_string());

        let mut findings = Vec::new();
        check_status_mismatch(
            &matrix_modules,
            &impl_modules,
            "docs/reference/beam-compat-matrix.md",
            &mut findings,
        );

        assert_eq!(findings.len(), 1);
        assert!(findings[0].contains("STATUS-MISMATCH"));
        assert!(findings[0].contains("public_key"));
    }

    #[test]
    fn no_mismatch_for_stubbed_with_bifs() {
        // `stubbed` + BIFs is acceptable: the BIFs implement the stubs.
        let mut matrix_modules = HashMap::new();
        matrix_modules.insert(
            "prim_tty".to_string(),
            MatrixRow {
                line: 78,
                module: "prim_tty".to_string(),
                status: MatrixStatus::Stubbed,
                raw_status: "stubbed".to_string(),
            },
        );

        let mut impl_modules = HashSet::new();
        impl_modules.insert("prim_tty".to_string());

        let mut findings = Vec::new();
        check_status_mismatch(
            &matrix_modules,
            &impl_modules,
            "docs/reference/beam-compat-matrix.md",
            &mut findings,
        );

        assert!(
            findings.is_empty(),
            "stubbed + BIFs must not generate a STATUS-MISMATCH finding"
        );
    }

    #[test]
    fn no_mismatch_for_partial_with_bifs() {
        let mut matrix_modules = HashMap::new();
        matrix_modules.insert(
            "crypto".to_string(),
            MatrixRow {
                line: 97,
                module: "crypto".to_string(),
                status: MatrixStatus::HasImpl,
                raw_status: "partial".to_string(),
            },
        );

        let mut impl_modules = HashSet::new();
        impl_modules.insert("crypto".to_string());

        let mut findings = Vec::new();
        check_status_mismatch(
            &matrix_modules,
            &impl_modules,
            "docs/reference/beam-compat-matrix.md",
            &mut findings,
        );

        assert!(findings.is_empty(), "partial+bifs is correct, no mismatch");
    }

    // -----------------------------------------------------------------------
    // Integration: run all three checks on a mock scenario
    // -----------------------------------------------------------------------

    #[test]
    fn integration_all_three_checks() {
        // Scenario:
        //   impl_modules  = {zlib, rand, crypto, dreamvm_internal, prim_tty}
        //   matrix_modules = {
        //     rand -> auto-loaded,    // STATUS-MISMATCH (has impl)
        //     crypto -> partial,      // ok
        //     phantom -> faithful,    // STALE (no impl)
        //     prim_tty -> stubbed,    // ok (stubbed+BIFs is fine)
        //   }
        //
        // Expected findings:
        //   MISSING: zlib (has impl, not in matrix, not internal)
        //   STALE:   phantom (matrix says faithful, no impl)
        //   STATUS-MISMATCH: rand (matrix says auto-loaded, has impl)
        //
        // dreamvm_internal is internal -- must not appear as MISSING.
        // prim_tty with stubbed status -- must not generate STATUS-MISMATCH.

        let mut impl_modules = HashSet::new();
        impl_modules.insert("zlib".to_string());
        impl_modules.insert("rand".to_string());
        impl_modules.insert("crypto".to_string());
        impl_modules.insert("dreamvm_internal".to_string());
        impl_modules.insert("prim_tty".to_string());

        let mut matrix_modules = HashMap::new();
        matrix_modules.insert(
            "rand".to_string(),
            MatrixRow {
                line: 116,
                module: "rand".to_string(),
                status: MatrixStatus::AutoLoaded,
                raw_status: "auto-loaded".to_string(),
            },
        );
        matrix_modules.insert(
            "crypto".to_string(),
            MatrixRow {
                line: 97,
                module: "crypto".to_string(),
                status: MatrixStatus::HasImpl,
                raw_status: "partial".to_string(),
            },
        );
        matrix_modules.insert(
            "phantom".to_string(),
            MatrixRow {
                line: 42,
                module: "phantom".to_string(),
                status: MatrixStatus::HasImpl,
                raw_status: "faithful".to_string(),
            },
        );
        matrix_modules.insert(
            "prim_tty".to_string(),
            MatrixRow {
                line: 78,
                module: "prim_tty".to_string(),
                status: MatrixStatus::Stubbed,
                raw_status: "stubbed".to_string(),
            },
        );

        let path = "docs/reference/beam-compat-matrix.md";
        let mut findings = Vec::new();

        check_missing_matrix_rows(&impl_modules, &matrix_modules, path, &mut findings);
        check_stale_matrix_rows(&matrix_modules, &impl_modules, path, &mut findings);
        check_status_mismatch(&matrix_modules, &impl_modules, path, &mut findings);

        assert_eq!(
            findings.len(),
            3,
            "expected exactly 3 findings: {findings:?}"
        );

        let missing = findings.iter().filter(|f| f.contains("MISSING")).count();
        let stale = findings.iter().filter(|f| f.contains("STALE")).count();
        let mismatch = findings
            .iter()
            .filter(|f| f.contains("STATUS-MISMATCH"))
            .count();

        assert_eq!(missing, 1, "one MISSING finding");
        assert_eq!(stale, 1, "one STALE finding");
        assert_eq!(mismatch, 1, "one STATUS-MISMATCH finding");
    }
}
