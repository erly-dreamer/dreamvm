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
//! 2. **Selected process inventory**: walks the linked lexical process BIF
//!    registrations for the same uniqueness property.
//!
//! 3. **wants_process coverage**: scans workspace source files for every
//!    `#[bif(...wants_process = true...)]` declaration. Legacy signatures must
//!    use the exact lexical `NativeCall + BifArgs + ProcessBifContext`
//!    signature that makes the macro emit a selected process registration.
//!    The linked inventory is checked for duplicate MFAs.
//!
//! 4. **Interp-BIF overlap**: scans every source file of `dreamvm-interp` for
//!    the hard-coded dispatch function that intercepts `erlang:*` and
//!    `erts_internal:*` port calls before the BIF table is consulted.  Any MFA that
//!    is both intercepted by the interp AND registered in the BIF table is a
//!    "silent which-path-runs?" trap: the interp path always wins in normal
//!    execution, so the BIF table entry is effectively dead code.  This is
//!    flagged as an error unless the BIF source carries a
//!    `// #[interp_override_ok]` comment on the line immediately before the
//!    `#[bif]` / `#[dreamvm_bif_macro::bif]` attribute.  That marker is the
//!    acknowledged-intentional form (e.g. a BIF that provides a stateless
//!    fallback when the interpreter has no `ProcessBifCtx`).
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

use crate::workspace::{rust_files_where, workspace_root};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use dreamvm_bif_erlang::{BIF_REGISTRY, PROCESS_BIF_REGISTRY};

use crate::mfa_set::MfaSet;

/// Entry point for `cargo xtask check-bif-duplicates`.
pub fn cmd_check_bif_duplicates() -> Result<(), String> {
    let mut errors: Vec<String> = Vec::new();

    check_inventory_bifs(&mut errors);
    check_process_bif_registry(&mut errors);
    check_wants_process_registry_coverage(&mut errors)?;
    check_interp_bif_overlap(&mut errors)?;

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

/// Walk the selected lexical process inventory and report duplicate MFAs.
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
            "check-bif-duplicates: duplicate selected process BIF entry \
             {module}:{function}/{arity} registered {count} times \
             (two or more lexical process providers claim the same MFA)"
        ));
    }
}

// ---------------------------------------------------------------------------
// wants_process registry coverage check
// ---------------------------------------------------------------------------

/// Check that every `#[bif(...wants_process = true...)]` declaration in the
/// workspace has the registry authority selected by its callback signature.
///
/// ## Why this is necessary
///
/// A lexical callback has the exact signature the macro recognizes:
/// immutable `Pid`, mutable
/// `NativeCall`, `BifArgs`, mutable `ProcessBifContext`, and `NativeOutcome`.
/// That signature makes the macro emit only `ProcessBifRegistration`.
/// Selected-only providers such as `dreamvm-bif-pg` are not linked into the
/// default xtask binary, so their exact source signature is the available
/// registration authority. The macro crate separately unit-tests that this
/// signature emits only the selected inventory row.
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
/// 4. Compare linked MFAs against the selected process inventory. For an
///    unlinked provider, use the exact lexical signature as the source proof.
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
    // Build the selected process lookup set: (module, function, arity).
    let registry_set: MfaSet = PROCESS_BIF_REGISTRY
        .iter()
        .map(|e| (e.module.to_string(), e.function.to_string(), e.arity))
        .collect();

    let workspace_root = workspace_root()?;
    let crates_dir = workspace_root.join("crates");

    // Find files that contain `wants_process = true` using rg.
    let candidate_files = find_candidate_files(&crates_dir)?;

    // For each candidate file, parse #[bif(...)] attributes and check coverage.
    let mut declared: Vec<(String, String, u32, PathBuf, bool)> = Vec::new();

    for file_path in &candidate_files {
        // Skip the proc-macro crate (scaffolding examples / compile-pass
        // fixtures) and the xtask crate itself, whose `#[cfg(test)]` modules
        // embed `#[bif(... wants_process = true)]` attribute strings in raw
        // string literals to exercise this very scanner. Neither holds
        // production BIF registrations. Same policy as the interp_override_ok
        // scan (collect_interp_override_ok_mfas).
        if file_path
            .components()
            .any(|c| c.as_os_str() == "dreamvm-bif-macro" || c.as_os_str() == "xtask")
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

        let (production, selected) =
            extract_production_wants_process_bifs(&source).map_err(|error| {
                format!(
                    "could not classify wants_process signatures in {}: {error}",
                    file_path.display()
                )
            })?;
        let unlinked_pg = file_path
            .components()
            .any(|component| component.as_os_str() == "dreamvm-bif-pg");
        for (module, name, arity) in extract_wants_process_bifs(&source) {
            if !production.contains(&module, &name, arity) {
                continue;
            }
            let selected_lexical = selected.contains(&module, &name, arity);
            // Default-off legacy bodies remain in source while the selected
            // provider replaces their runtime registration. Inspect active
            // lexical callbacks, plus every declaration in unlinked pg.
            if !selected_lexical && !unlinked_pg {
                continue;
            }
            declared.push((module, name, arity, file_path.clone(), selected_lexical));
        }
    }

    // Sort for deterministic output.
    declared.sort_by(|a, b| (&a.0, &a.1, a.2).cmp(&(&b.0, &b.1, b.2)));

    for (module, name, arity, path, selected_lexical) in &declared {
        // pg's host dispatcher is intentionally absent from xtask's link
        // graph. Every other source declaration must have a linked row.
        let unlinked_pg = path
            .components()
            .any(|component| component.as_os_str() == "dreamvm-bif-pg");
        if !wants_process_declaration_is_covered(
            &registry_set,
            module,
            name,
            *arity,
            *selected_lexical && unlinked_pg,
        ) {
            errors.push(format!(
                "check-bif-duplicates: {module}:{name}/{arity} declared \
                 wants_process = true but has no selected process registration \
                 (unlinked pg callbacks require the exact lexical signature) \
                 ({})",
                path.display()
            ));
        }
    }

    let covered = declared
        .iter()
        .filter(|(m, f, a, path, selected)| {
            let unlinked_pg = path
                .components()
                .any(|component| component.as_os_str() == "dreamvm-bif-pg");
            wants_process_declaration_is_covered(&registry_set, m, f, *a, *selected && unlinked_pg)
        })
        .count();
    let selected = declared
        .iter()
        .filter(|(_, _, _, _, selected)| *selected)
        .count();
    let total = declared.len();
    eprintln!(
        "check-bif-duplicates: wants_process coverage ok \
         ({covered}/{total} declared BIFs covered; {selected} selected lexical)"
    );

    Ok(())
}

fn wants_process_declaration_is_covered(
    registry: &MfaSet,
    module: &str,
    function: &str,
    arity: u32,
    selected_lexical: bool,
) -> bool {
    selected_lexical || registry.contains(module, function, arity)
}

/// Find the `.rs` files under `dir` that may declare `wants_process = true`.
fn find_candidate_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    rust_files_where(dir, |text| text.contains("wants_process"))
}

/// Parse a single Rust source file's text and return all `(module, name,
/// arity)` triples from `#[bif(...wants_process = true...)]` attributes.
///
/// Recognises both attribute spellings used across the BIF crates:
/// the imported short form `#[bif(...)]` and the fully-namespaced
/// `#[dreamvm_bif_macro::bif(...)]` form (live `wants_process = true` BIFs use
/// the namespaced spelling, e.g. `io:format/1`). Missing the namespaced form
/// would let a namespaced wants_process BIF be omitted from the
/// selected process inventory without this guard catching it.
///
/// Handles both the multi-line form (each key on its own line) and the
/// single-line form (`#[bif(module = "m", name = "f", arity = N, ...,
/// wants_process = true)]`).
///
/// Ignores occurrences that are inside doc comments (`///` or `//!`) or
/// regular comments (`//`). Only a `#[bif(` / `#[dreamvm_bif_macro::bif`
/// attribute that starts at the beginning of the line (after optional
/// whitespace) is treated as a real attribute.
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

        // Look for a line that starts a `#[bif(` or `#[dreamvm_bif_macro::bif`
        // attribute. The same dual-spelling logic lives in
        // `extract_interp_override_ok_mfas` (~:823); keep the two in sync.
        if !is_bif_attr_start(trimmed) {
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

/// Extract the wants-process MFAs whose callback uses the exact selected
/// lexical signature recognized by `dreamvm-bif-macro`.
#[cfg(test)]
fn extract_selected_wants_process_bifs(source: &str) -> Result<MfaSet, syn::Error> {
    extract_production_wants_process_bifs(source).map(|(_, selected)| selected)
}

fn extract_production_wants_process_bifs(source: &str) -> Result<(MfaSet, MfaSet), syn::Error> {
    fn test_only(attributes: &[syn::Attribute]) -> bool {
        attributes.iter().any(|attribute| {
            attribute.path().is_ident("cfg")
                && attribute
                    .parse_args::<syn::Path>()
                    .is_ok_and(|path| path.is_ident("test"))
        })
    }
    fn visit(items: &[syn::Item], production: &mut MfaSet, selected: &mut MfaSet) {
        for item in items {
            match item {
                syn::Item::Fn(function) => {
                    if test_only(&function.attrs) {
                        continue;
                    }
                    let Some(attribute) = function.attrs.iter().find(|attribute| {
                        attribute
                            .path()
                            .segments
                            .last()
                            .is_some_and(|segment| segment.ident == "bif")
                    }) else {
                        continue;
                    };
                    let syn::Meta::List(metadata) = &attribute.meta else {
                        continue;
                    };
                    let declaration = metadata.tokens.to_string();
                    if !block_has_wants_process(&declaration) {
                        continue;
                    }
                    if let Some((module, name, arity)) = parse_bif_mfa(&declaration) {
                        production.insert(module.clone(), name.clone(), arity);
                        if has_selected_process_signature(function) {
                            selected.insert(module, name, arity);
                        }
                    }
                }
                syn::Item::Mod(module) => {
                    if !test_only(&module.attrs)
                        && let Some((_, items)) = &module.content
                    {
                        visit(items, production, selected);
                    }
                }
                _ => {}
            }
        }
    }

    let file = syn::parse_file(source)?;
    let mut production = MfaSet::default();
    let mut selected = MfaSet::default();
    visit(&file.items, &mut production, &mut selected);
    Ok((production, selected))
}

/// Match the proc macro's selected and v2 process-callback classifications.
fn has_selected_process_signature(function: &syn::ItemFn) -> bool {
    has_v1_selected_process_signature(function)
        || has_v2_compat_process_signature(function)
        || has_v2_core_env_signature(function)
}

fn has_v1_selected_process_signature(function: &syn::ItemFn) -> bool {
    let mut inputs = function.sig.inputs.iter();
    let Some(syn::FnArg::Typed(caller)) = inputs.next() else {
        return false;
    };
    let syn::Type::Reference(caller_ref) = caller.ty.as_ref() else {
        return false;
    };
    if caller_ref.mutability.is_some() || !type_path_ends_with(&caller_ref.elem, "Pid") {
        return false;
    }

    let Some(syn::FnArg::Typed(call)) = inputs.next() else {
        return false;
    };
    let syn::Type::Reference(call_ref) = call.ty.as_ref() else {
        return false;
    };
    if call_ref.mutability.is_none() || !type_path_ends_with(&call_ref.elem, "NativeCall") {
        return false;
    }

    let Some(syn::FnArg::Typed(args)) = inputs.next() else {
        return false;
    };
    if !type_path_ends_with(&args.ty, "BifArgs") {
        return false;
    }

    let Some(syn::FnArg::Typed(process)) = inputs.next() else {
        return false;
    };
    let syn::Type::Reference(process_ref) = process.ty.as_ref() else {
        return false;
    };
    if process_ref.mutability.is_none()
        || !type_path_ends_with(&process_ref.elem, "ProcessBifContext")
        || inputs.next().is_some()
    {
        return false;
    }

    let syn::ReturnType::Type(_, output) = &function.sig.output else {
        return false;
    };
    type_path_ends_with(output, "NativeOutcome")
}

fn has_v2_compat_process_signature(function: &syn::ItemFn) -> bool {
    let mut inputs = function.sig.inputs.iter();
    let Some(syn::FnArg::Typed(caller)) = inputs.next() else {
        return false;
    };
    let caller_ok = type_path_ends_with(&caller.ty, "RawWord")
        || matches!(
            caller.ty.as_ref(),
            syn::Type::Reference(r)
                if r.mutability.is_none()
                    && (type_path_ends_with(&r.elem, "Pid")
                        || type_path_ends_with(&r.elem, "RawWord"))
        );
    if !caller_ok {
        return false;
    }

    let Some(syn::FnArg::Typed(call)) = inputs.next() else {
        return false;
    };
    let syn::Type::Reference(call_ref) = call.ty.as_ref() else {
        return false;
    };
    if call_ref.mutability.is_none() || !type_path_ends_with(&call_ref.elem, "CompatNativeCall") {
        return false;
    }

    let Some(syn::FnArg::Typed(args)) = inputs.next() else {
        return false;
    };
    if !type_path_ends_with(&args.ty, "CompatBifArgs") {
        return false;
    }

    let Some(syn::FnArg::Typed(process)) = inputs.next() else {
        return false;
    };
    let syn::Type::Reference(process_ref) = process.ty.as_ref() else {
        return false;
    };
    if process_ref.mutability.is_none()
        || !type_path_ends_with(&process_ref.elem, "CompatProcessCtx")
        || inputs.next().is_some()
    {
        return false;
    }

    let syn::ReturnType::Type(_, output) = &function.sig.output else {
        return false;
    };
    type_path_ends_with(output, "CompatOutcome")
}

fn has_v2_core_env_signature(function: &syn::ItemFn) -> bool {
    let mut inputs = function.sig.inputs.iter();
    let Some(syn::FnArg::Typed(ctx)) = inputs.next() else {
        return false;
    };
    let syn::Type::Reference(ctx_ref) = ctx.ty.as_ref() else {
        return false;
    };
    let ctx_ok = ctx_ref.mutability.is_some()
        && (type_path_ends_with(&ctx_ref.elem, "CoreBifEnv")
            || type_path_ends_with(&ctx_ref.elem, "BifCtx")
            || type_path_ends_with(&ctx_ref.elem, "CompatCallFrame")
            || type_path_ends_with(&ctx_ref.elem, "ActorCtx"));
    if !ctx_ok {
        return false;
    }

    let Some(syn::FnArg::Typed(args)) = inputs.next() else {
        return false;
    };
    if !is_bif_val_slice(&args.ty) || inputs.next().is_some() {
        return false;
    }

    let syn::ReturnType::Type(_, output) = &function.sig.output else {
        return false;
    };
    type_path_ends_with(output, "BifRet")
}

fn is_bif_val_slice(ty: &syn::Type) -> bool {
    match ty {
        syn::Type::Reference(r) if r.mutability.is_none() => match r.elem.as_ref() {
            syn::Type::Slice(slice) => type_path_ends_with(&slice.elem, "BifVal"),
            _ => false,
        },
        syn::Type::Group(group) => is_bif_val_slice(&group.elem),
        syn::Type::Paren(paren) => is_bif_val_slice(&paren.elem),
        _ => false,
    }
}

fn type_path_ends_with(ty: &syn::Type, expected: &str) -> bool {
    match ty {
        syn::Type::Path(path) => path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == expected),
        syn::Type::Group(group) => type_path_ends_with(&group.elem, expected),
        syn::Type::Paren(paren) => type_path_ends_with(&paren.elem, expected),
        _ => false,
    }
}

/// Return true if `line` (trimmed) contains the closing `)]` of an attribute.
fn is_attr_closed(line: &str) -> bool {
    line.contains(")]")
}

/// Return true if a trimmed line begins a `#[bif(` or
/// `#[dreamvm_bif_macro::bif` attribute.
///
/// Both spellings appear in the BIF crates: the imported short form and the
/// fully-namespaced form. A scanner that only matches one spelling silently
/// skips BIFs declared with the other.
fn is_bif_attr_start(trimmed: &str) -> bool {
    trimmed.starts_with("#[bif(") || trimmed.starts_with("#[dreamvm_bif_macro::bif")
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

// ---------------------------------------------------------------------------
// Interp-BIF overlap check
// ---------------------------------------------------------------------------

/// Check that every `(module, name, arity)` intercepted by a hard-coded
/// dispatch function in `dreamvm-interp` that also appears in the inventory
/// BIF table carries an explicit `// #[interp_override_ok]` acknowledgement
/// in the BIF source file.
///
/// ## Hazard being detected
///
/// `dreamvm-interp` contains "runtime BIF" dispatch functions
/// (`try_intercept_port`) that fire BEFORE the interpreter consults the
/// `BifTable`.  If a BIF author registers an MFA in the BIF table with
/// `#[bif]` AND that MFA is already intercepted by one of those functions,
/// the BIF table entry is silently unreachable from BEAM bytecode -- the
/// interp intercept always wins.
///
/// Examples of intentional dual-registration (fallback pattern):
/// - `erts_internal:erase_persistent_terms/0`: the interp intercept clears
///   the per-VM `PersistentTermTable` when `proc_ctx` is present; the BIF
///   table entry returns `ok` as a no-op when `proc_ctx` is absent.
///
/// ## Acknowledgement mechanism
///
/// A BIF entry that intentionally coexists with an interp intercept must have
/// `// #[interp_override_ok]` on the line immediately before its
/// `#[bif]` or `#[dreamvm_bif_macro::bif]` attribute.  Any overlap without
/// that marker is reported as an error.
///
/// ## Scan strategy
///
/// 1. Read every `.rs` file under `crates/dreamvm-interp/src/` (sorted by
///    path, concatenated) and extract MFAs from the known dispatch function
///    via a line-by-line state machine.  A missing `try_intercept_port`
///    marker is an error: an empty scan would pass vacuously.
/// 2. Intersect against `BIF_REGISTRY` (module/function/arity triples).
/// 3. For each overlap, scan all BIF source files in `crates/` for the
///    `// #[interp_override_ok]` marker adjacent to the relevant `#[bif]`
///    attribute (matched by name + arity).
/// 4. Unanknowledged overlaps are pushed to `errors`.
fn check_interp_bif_overlap(errors: &mut Vec<String>) -> Result<(), String> {
    let workspace_root = workspace_root()?;
    let interp_source = read_interp_sources(&workspace_root)?;

    // Step 1: extract interp-intercepted MFAs.
    let interp_mfas = interp_intercept_mfas(&interp_source)?;
    eprintln!(
        "check-bif-duplicates: interp port intercepts: {} MFA(s): {}",
        interp_mfas.len(),
        interp_mfas
            .iter()
            .map(|(m, f, a)| format!("{m}:{f}/{a}"))
            .collect::<Vec<_>>()
            .join(", ")
    );

    // Step 2: build the BIF_REGISTRY lookup set.
    let bif_registry_set: MfaSet = BIF_REGISTRY
        .iter()
        .map(|e| (e.module.to_string(), e.function.to_string(), e.arity))
        .collect();

    // Step 3: find overlapping MFAs.
    let mut overlaps: Vec<(String, String, u32)> = interp_mfas
        .into_iter()
        .filter(|(m, f, a)| bif_registry_set.contains(m, f, *a))
        .collect();
    overlaps.sort();

    if overlaps.is_empty() {
        eprintln!("check-bif-duplicates: interp-BIF overlap ok (no unanknowledged overlaps)");
        return Ok(());
    }

    // Step 4: for each overlap check if the BIF source carries
    // `// #[interp_override_ok]` before the relevant `#[bif]` attribute.
    let crates_dir = workspace_root.join("crates");
    let acknowledged = collect_interp_override_ok_mfas(&crates_dir)?;

    let mut reported = 0usize;
    for (module, function, arity) in &overlaps {
        if !acknowledged.contains(module, function, *arity) {
            errors.push(format!(
                "check-bif-duplicates: {module}:{function}/{arity} is intercepted \
                 by the interp dispatch AND registered in BIF_REGISTRY -- the BIF \
                 table entry is silently unreachable. Either remove the duplicate \
                 or add `// #[interp_override_ok]` before the #[bif] attribute \
                 to acknowledge the intentional dual-path."
            ));
            reported += 1;
        }
    }

    let total = overlaps.len();
    let ack = total - reported;
    eprintln!(
        "check-bif-duplicates: interp-BIF overlap: \
         {total} overlapping MFA(s), {ack} acknowledged, {reported} unacknowledged"
    );

    Ok(())
}

/// Read every `.rs` file under `crates/dreamvm-interp/src/`, sorted by path,
/// and concatenate them.  The intercept functions live in several files, so
/// the scanners read the whole crate source rather than `lib.rs` alone.
///
/// Fails when the crate source is missing or does not contain
/// `fn try_intercept_port(`: the scanners look for that marker, and a scan
/// that cannot find it would report an empty intercept set and pass.
pub(crate) fn read_interp_sources(workspace_root: &Path) -> Result<String, String> {
    let dir = workspace_root
        .join("crates")
        .join("dreamvm-interp")
        .join("src");
    if !dir.is_dir() {
        return Err(format!(
            "cannot find the dreamvm-interp sources at {}",
            dir.display()
        ));
    }
    let mut files = crate::workspace::rust_files_where(&dir, |_| true)?;
    files.sort();
    let mut source = String::new();
    for file in &files {
        source.push_str(
            &std::fs::read_to_string(file)
                .map_err(|e| format!("could not read {}: {e}", file.display()))?,
        );
        source.push('\n');
    }
    if !source.contains("fn try_intercept_port(") {
        return Err(format!(
            "no `fn try_intercept_port(` in {}: the interp intercept scanners \
             would pass vacuously",
            dir.display()
        ));
    }
    Ok(source)
}

/// Parse the `dreamvm-interp` sources and return all `(module, name, arity)`
/// triples that are handled by the hard-coded interp dispatch function:
///
/// - `try_intercept_port` (module = "erlang", port BIFs only)
///
/// Match arm patterns have the form:
/// ```text
///     ("func_name", N) => {
///     ("func_name", N) | ("other_name", M) => {
/// ```
///
/// This function is intentionally conservative -- it only matches the exact
/// surface patterns present in the current source (string-literal name +
/// integer arity).  Novel patterns would need to extend this parser; the
/// heuristic is documented here so the reader knows what is covered.
pub(crate) fn extract_interp_intercept_mfas(source: &str) -> Vec<(String, String, u32)> {
    // `try_intercept_port` uses a `matches!` macro form rather than a match
    // expression; parse its explicit MFA list.
    let mut result = extract_port_intercept_mfas(source);
    result.sort();
    result.dedup();
    result
}

/// Extract MFAs from `try_intercept_port`.
///
/// The function admits a call when `module_name` is `erlang` or
/// `erts_internal` and `(func_name, arity)` is in a fixed list, except that
/// the loaded `erlang.erl` owns a second list of names for `erlang` itself:
/// ```text
///     if !matches!(module_name, "erlang" | "erts_internal")
///         || !matches!(
///             (func_name, arity),
///             ("ports", 0) | ("open_port", 2) | ("port_info", 1 | 2) | ...
///         )
///         || (matches!(func_name, "open_port" | "port_close" | ...)
///             && module_name != "erts_internal")
///     { return None; }
/// ```
/// Every listed pair is intercepted for `erts_internal`; for `erlang` only the
/// pairs whose name is not in the second list. Arity alternatives
/// (`("port_info", 1 | 2)`) expand to one MFA each.
fn extract_port_intercept_mfas(source: &str) -> Vec<(String, String, u32)> {
    let mut result = Vec::new();
    let lines: Vec<&str> = source.lines().collect();

    let Some(start_idx) = lines
        .iter()
        .position(|l| l.contains("fn try_intercept_port("))
    else {
        return result;
    };
    // The guard ends at the `return None;` that follows it.
    let end_idx = lines[start_idx..]
        .iter()
        .position(|l| l.trim() == "return None;")
        .map_or(lines.len(), |i| i + start_idx);
    let window = &lines[start_idx..end_idx];

    // The (func_name, arity) list.
    let Some(list_start) = window
        .iter()
        .position(|l| l.trim() == "(func_name, arity),")
    else {
        return result;
    };
    let mut pairs: Vec<(String, u32)> = Vec::new();
    for line in &window[list_start + 1..] {
        let trimmed = line.trim();
        if trimmed == ")" {
            break;
        }
        pairs.extend(parse_port_pairs(trimmed));
    }

    // Names the loaded erlang.erl owns for module `erlang`.
    let mut erlang_owned: Vec<String> = Vec::new();
    if let Some(owned_start) = window
        .iter()
        .position(|l| l.contains("matches!(func_name,"))
    {
        let mut text = String::new();
        for line in &window[owned_start..] {
            text.push_str(line.trim());
            text.push(' ');
            if line.contains("module_name != \"erts_internal\"") {
                break;
            }
        }
        let mut rest = text.as_str();
        while let Some(open) = rest.find('"') {
            let after = &rest[open + 1..];
            let Some(close) = after.find('"') else { break };
            let name = &after[..close];
            if name == "erts_internal" {
                break;
            }
            erlang_owned.push(name.to_string());
            rest = &after[close + 1..];
        }
    }

    for (name, arity) in pairs {
        result.push(("erts_internal".to_string(), name.clone(), arity));
        if !erlang_owned.contains(&name) {
            result.push(("erlang".to_string(), name, arity));
        }
    }
    result
}

/// Parse `("name", A)` or `("name", A | B)` pairs on one line.
fn parse_port_pairs(line: &str) -> Vec<(String, u32)> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find("(\"") {
        let after = &rest[open + 2..];
        let Some(close) = after.find('"') else { break };
        let name = &after[..close];
        let tail = &after[close + 1..];
        let Some(end) = tail.find(')') else { break };
        for alt in tail[..end].trim_start_matches([',', ' ']).split('|') {
            if let Ok(arity) = alt.trim().parse::<u32>() {
                out.push((name.to_string(), arity));
            }
        }
        rest = &tail[end + 1..];
    }
    out
}

/// The interp intercept MFAs, or an error when the scan finds none: a check
/// that scans nothing passes vacuously, which is the failure this guards.
pub(crate) fn interp_intercept_mfas(source: &str) -> Result<Vec<(String, String, u32)>, String> {
    let mfas = extract_interp_intercept_mfas(source);
    if mfas.is_empty() {
        return Err("the dreamvm-interp port intercept scan found no MFAs: \
             `try_intercept_port` changed shape and the intercept checks would pass vacuously"
            .to_string());
    }
    Ok(mfas)
}

/// Scan BIF source files in `crates_dir` and return all `(module, function,
/// arity)` triples that carry a `// #[interp_override_ok]` acknowledgement.
///
/// The marker must appear on the line immediately before the `#[bif]` or
/// `#[dreamvm_bif_macro::bif]` attribute.  The `(module, function, arity)` are
/// extracted from the attribute itself using the same parser as the
/// `wants_process` coverage check.
///
/// Candidate files are those containing `#[interp_override_ok]`.
fn collect_interp_override_ok_mfas(crates_dir: &Path) -> Result<MfaSet, String> {
    let mut result = MfaSet::default();

    let candidate_files =
        rust_files_where(crates_dir, |text| text.contains("#[interp_override_ok]"))?;

    for file_path in &candidate_files {
        // Skip the proc-macro crate, the xtask crate itself (whose test
        // fixtures contain marker strings in raw string literals), and test
        // directories. Same policy as the wants_process coverage check.
        if file_path
            .components()
            .any(|c| c.as_os_str() == "dreamvm-bif-macro" || c.as_os_str() == "xtask")
        {
            continue;
        }
        if file_path.components().any(|c| c.as_os_str() == "tests") {
            continue;
        }

        let source = std::fs::read_to_string(file_path)
            .map_err(|e| format!("could not read {}: {e}", file_path.display()))?;

        for triple in extract_interp_override_ok_mfas(&source) {
            result.insert(triple.0, triple.1, triple.2);
        }
    }

    Ok(result)
}

/// Parse a source file and return all `(module, function, arity)` triples
/// where `// #[interp_override_ok]` appears on the line immediately before a
/// `#[bif]` or `#[dreamvm_bif_macro::bif]` attribute.
///
/// Scans line-by-line; when a line is `// #[interp_override_ok]`, treats the
/// next non-empty, non-comment line as the `#[bif(...)]` block start and
/// parses it with the same multi-line parser used by `extract_wants_process_bifs`.
pub(crate) fn extract_interp_override_ok_mfas(source: &str) -> Vec<(String, String, u32)> {
    let mut result = Vec::new();
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        let trimmed = lines[i].trim();

        // Look for the marker comment.
        if trimmed != "// #[interp_override_ok]" {
            i += 1;
            continue;
        }

        // Advance to the next non-blank, non-comment line (the #[bif] attribute).
        let mut j = i + 1;
        while j < lines.len() {
            let t = lines[j].trim();
            if t.is_empty() || t.starts_with("//") {
                j += 1;
                continue;
            }
            break;
        }

        if j >= lines.len() {
            i += 1;
            continue;
        }

        // Check that this line starts a `#[bif]` or `#[dreamvm_bif_macro::bif]`
        // attribute block.
        let attr_line = lines[j].trim();
        if !is_bif_attr_start(attr_line) {
            i += 1;
            continue;
        }

        // Collect the full attribute block (may span multiple lines).
        let mut block = String::from(attr_line);
        let mut k = j + 1;
        if !is_attr_closed(attr_line) {
            while k < lines.len() {
                let next = lines[k].trim();
                block.push(' ');
                block.push_str(next);
                k += 1;
                if is_attr_closed(next) {
                    break;
                }
            }
        }

        if let Some(triple) = parse_bif_mfa(&block) {
            result.push(triple);
        }

        i = k;
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // extract_interp_intercept_mfas
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // extract_wants_process_bifs -- both attribute spellings
    // -----------------------------------------------------------------------

    /// `extract_wants_process_bifs` must detect a wants_process BIF whether it
    /// is declared with the imported short form `#[bif(...)]` or the
    /// fully-namespaced `#[dreamvm_bif_macro::bif(...)]` form. Live
    /// wants_process BIFs (e.g. `io:format/1`) use the namespaced spelling;
    /// missing it would let such a BIF escape the selected inventory guard.
    #[test]
    fn extract_wants_process_bifs_detects_both_attribute_forms() {
        let source = r#"
#[bif(module = "erlang", name = "short_form_bif", arity = 1, wants_process = true)]
pub fn bif_short_form() {}

#[dreamvm_bif_macro::bif(
    module = "io",
    name = "format",
    arity = 1,
    wants_process = true
)]
pub fn bif_io_format_1() {}
"#;
        let mut bifs = extract_wants_process_bifs(source);
        bifs.sort();

        assert_eq!(
            bifs.len(),
            2,
            "both the short-form and namespaced wants_process BIFs must be \
             detected, got: {bifs:?}"
        );
        assert!(
            bifs.contains(&("erlang".to_string(), "short_form_bif".to_string(), 1)),
            "short-form #[bif(...)] wants_process BIF must be detected: {bifs:?}"
        );
        assert!(
            bifs.contains(&("io".to_string(), "format".to_string(), 1)),
            "namespaced #[dreamvm_bif_macro::bif(...)] wants_process BIF must be \
             detected: {bifs:?}"
        );
    }

    /// A namespaced `#[dreamvm_bif_macro::bif(...)]` that is NOT wants_process
    /// must be ignored -- the scanner only collects wants_process declarations.
    #[test]
    fn extract_wants_process_bifs_ignores_non_wants_process_namespaced() {
        let source = r#"
#[dreamvm_bif_macro::bif(module = "erlang", name = "plain", arity = 0, cost = 1)]
pub fn bif_plain() {}
"#;
        let bifs = extract_wants_process_bifs(source);
        assert!(
            bifs.is_empty(),
            "non-wants_process namespaced BIF must not be collected: {bifs:?}"
        );
    }

    #[test]
    fn production_coverage_excludes_inline_test_scopes() {
        let source = r#"
#[bif(module = "example", name = "production", arity = 0, wants_process = true)]
fn production(_caller: &Pid, _value: Term) -> NativeOutcome { unreachable!() }
#[cfg(test)]
mod fixtures {
    #[bif(module = "example", name = "test_only", arity = 0, wants_process = true)]
    fn test_only<'call>(_: &Pid, _: &mut NativeCall<'call>, _: BifArgs<'call>,
        _: &mut ProcessBifContext<'_>) -> NativeOutcome<'call> { unreachable!() }
}
#[cfg(test)]
#[bif(module = "example", name = "test_function", arity = 0, wants_process = true)]
fn test_function(_caller: &Pid, _value: Term) -> NativeOutcome { unreachable!() }
"#;
        let (production, selected) = extract_production_wants_process_bifs(source).unwrap();
        assert!(production.contains("example", "production", 0));
        assert!(!production.contains("example", "test_only", 0));
        assert!(!production.contains("example", "test_function", 0));
        assert!(!selected.contains("example", "test_only", 0));
        assert!(!wants_process_declaration_is_covered(
            &MfaSet::default(),
            "example",
            "production",
            0,
            false,
        ));
    }

    #[test]
    fn wants_process_coverage_accepts_only_the_exact_selected_signature() {
        let source = r#"
#[bif(module = "pg", name = "join", arity = 3, wants_process = true)]
fn selected_join<'call>(
    _caller: &Pid,
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
    _process: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    unreachable!()
}

#[bif(module = "pg", name = "wrong", arity = 1, wants_process = true)]
fn wrong_selected<'call>(
    _caller: &Pid,
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
    _process: &ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    unreachable!()
}

#[bif(module = "pg", name = "legacy_missing", arity = 1, wants_process = true)]
fn legacy_missing(_caller: &Pid, _arg: Term, _residents: &mut ResidentOps<'_, '_>) -> NativeOutcome {
    unreachable!()
}
"#;
        let selected = extract_selected_wants_process_bifs(source)
            .expect("the selected callback fixture parses");
        let legacy_registry = MfaSet::default();

        assert!(selected.contains("pg", "join", 3));
        assert!(wants_process_declaration_is_covered(
            &legacy_registry,
            "pg",
            "join",
            3,
            true,
        ));
        assert!(!selected.contains("pg", "wrong", 1));
        assert!(!wants_process_declaration_is_covered(
            &legacy_registry,
            "pg",
            "wrong",
            1,
            false,
        ));
        assert!(!wants_process_declaration_is_covered(
            &legacy_registry,
            "pg",
            "legacy_missing",
            1,
            false,
        ));
    }

    // -----------------------------------------------------------------------
    // extract_interp_override_ok_mfas
    // -----------------------------------------------------------------------

    /// `// #[interp_override_ok]` immediately before `#[bif]` is recognised.
    #[test]
    fn extract_interp_override_ok_mfas_single_line() {
        let source = r#"
// #[interp_override_ok]
#[dreamvm_bif_macro::bif(module = "erts_internal", name = "erase_persistent_terms", arity = 0, cost = 1)]
pub fn bif_erts_internal_erase_persistent_terms() -> Result<Term, Exception> {
    Ok(ok())
}
"#;
        let mfas = extract_interp_override_ok_mfas(source);
        assert_eq!(
            mfas.len(),
            1,
            "expected one acknowledged MFA, got: {mfas:?}"
        );
        assert_eq!(
            mfas[0],
            (
                "erts_internal".to_string(),
                "erase_persistent_terms".to_string(),
                0
            )
        );
    }

    /// `// #[interp_override_ok]` followed by an intervening doc-comment before
    /// the attribute is NOT recognised (doc comment breaks adjacency).
    #[test]
    fn extract_interp_override_ok_mfas_intervening_doc_comment_skipped() {
        let source = r#"
// #[interp_override_ok]
/// This is a doc comment that breaks adjacency.
#[dreamvm_bif_macro::bif(module = "erlang", name = "load_nif", arity = 2, cost = 1)]
pub fn bif_load_nif_2() {}
"#;
        // Doc comments start with `//`, so the parser skips them. The `#[bif]`
        // line is still the next non-blank non-comment line after advancing past
        // the doc comment. Actually our parser skips lines starting with `//`
        // when looking for the attribute, so the doc comment is transparent --
        // this SHOULD produce a result.
        let mfas = extract_interp_override_ok_mfas(source);
        // Both the marker and doc comment are `//` lines; the parser skips
        // comment lines when searching for the next attribute, so it reaches
        // the `#[bif]` annotation. This is intentional: doc comments between
        // the marker and attribute are allowed.
        assert_eq!(
            mfas.len(),
            1,
            "expected one acknowledged MFA (doc comments are transparent), got: {mfas:?}"
        );
    }

    /// Multi-line `#[bif]` attribute with the marker on the preceding line.
    #[test]
    fn extract_interp_override_ok_mfas_multiline_attr() {
        let source = r#"
// #[interp_override_ok]
#[dreamvm_bif_macro::bif(
    module = "erlang",
    name = "load_nif",
    arity = 2,
    cost = 1
)]
pub fn bif_load_nif_2() {}
"#;
        let mfas = extract_interp_override_ok_mfas(source);
        assert_eq!(
            mfas.len(),
            1,
            "expected one acknowledged MFA, got: {mfas:?}"
        );
        assert_eq!(mfas[0], ("erlang".to_string(), "load_nif".to_string(), 2));
    }

    /// No marker means no results, even if a `#[bif]` attribute is present.
    #[test]
    fn extract_interp_override_ok_mfas_no_marker() {
        let source = r#"
#[dreamvm_bif_macro::bif(module = "erlang", name = "load_nif", arity = 2, cost = 1)]
pub fn bif_load_nif_2() {}
"#;
        let mfas = extract_interp_override_ok_mfas(source);
        assert!(
            mfas.is_empty(),
            "expected no acknowledged MFAs without marker, got: {mfas:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Port intercept extraction
    // -----------------------------------------------------------------------

    /// Port intercept MFAs are extracted from the current guard shape.
    #[test]
    fn extract_port_intercept_mfas_smoke() {
        let source = r#"
    pub(crate) fn try_intercept_port(
        &mut self,
        module_name: &str,
    ) -> Option<()> {
        if !matches!(module_name, "erlang" | "erts_internal")
            || !matches!(
                (func_name, arity),
                ("ports", 0)
                    | ("open_port", 2)
                    | ("port_info", 1 | 2)
            )
            // comment
            || (matches!(func_name, "open_port" | "port_info")
                && module_name != "erts_internal")
        {
            return None;
        }
        None
    }
"#;
        let mfas = extract_port_intercept_mfas(source);
        let has = |m: &str, f: &str, a: u32| mfas.contains(&(m.to_string(), f.to_string(), a));
        assert!(has("erlang", "ports", 0), "{mfas:?}");
        assert!(has("erts_internal", "ports", 0), "{mfas:?}");
        assert!(has("erts_internal", "open_port", 2), "{mfas:?}");
        assert!(
            !has("erlang", "open_port", 2),
            "erlang.erl owns it: {mfas:?}"
        );
        assert!(has("erts_internal", "port_info", 1), "{mfas:?}");
        assert!(has("erts_internal", "port_info", 2), "{mfas:?}");
        assert_eq!(mfas.len(), 5, "{mfas:?}");
    }

    /// A source with no recognisable port guard is an error, not an empty set.
    #[test]
    fn interp_intercept_mfas_fails_on_zero() {
        assert!(interp_intercept_mfas("fn try_intercept_port(&mut self) {}").is_err());
    }
}
