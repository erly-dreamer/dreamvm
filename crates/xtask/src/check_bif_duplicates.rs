//! `cargo xtask check-bif-duplicates` -- fast-fail duplicate BIF registration check.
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

use dreamvm_bif_erlang::{BIF_REGISTRY, PROCESS_BIF_REGISTRY};

/// Entry point for `cargo xtask check-bif-duplicates`.
pub fn cmd_check_bif_duplicates() -> Result<(), String> {
    let mut errors: Vec<String> = Vec::new();

    check_inventory_bifs(&mut errors);
    check_process_bif_registry(&mut errors);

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
            "{} duplicate BIF registration(s) detected",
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
