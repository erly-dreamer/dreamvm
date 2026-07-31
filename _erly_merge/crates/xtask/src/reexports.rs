//! `check-reexports` -- the re-export gap gate.
//!
//! # The rule
//!
//! A crate whose *public surface* mentions a type owned by another
//! workspace crate must make that type nameable from its own root. A
//! consumer that pattern-matches
//! `SupervisorClientError::UnexpectedReply { term }` has to be able to
//! write `TermDescription` without adding `erly-etf` to its own
//! `Cargo.toml` -- a dependency it has no other reason to take, on a
//! crate whose version it now has to keep in step. `AGENTS.md` carries
//! this as a pitfall in three separate entries; it kept recurring
//! because nothing checked it.
//!
//! Public surface, precisely, means the type appears in one of:
//!
//! - a public struct field or enum-variant field,
//! - a public function or inherent-method signature (input or output),
//! - a public type alias, associated type, `const` or `static`.
//!
//! Trait-impl method signatures are deliberately *not* counted: their
//! types come from the trait's own definition, and the consumer reaches
//! them through the trait (`?`, `.into()`) without naming them.
//! Generic bounds and `where` clauses are likewise not counted -- a
//! bound constrains, it does not have to be spelled by the caller.
//!
//! # Why rustdoc JSON
//!
//! A regex prototype of this check ran at roughly a 5% false-positive
//! rate, and the classes it could not see are exactly the ones a
//! text scanner never can:
//!
//! - an enum *variant* named after a type (`MsaccState::Port`,
//!   `PidInfo::Mfa`) reads as a reference to `Port` / `Mfa`;
//!   a *private* field inside a `pub struct` reads as public surface;
//! - conversely, an inherent method on a re-exported type is public
//!   surface even though the method's own module is private -- the
//!   regex pass wrongly cleared `erly-anchor` on exactly that basis.
//!
//! rustdoc's `--output-format json` has already done name resolution
//! and visibility stripping: its `index` contains the public API and
//! nothing else, `paths` maps every referenced item to its defining
//! crate, and `external_crates` names that crate. Variants, fields and
//! types are distinct node kinds, so the ambiguity the regex could not
//! resolve does not arise. A gate that cries wolf gets disabled; this
//! one resolves rather than guesses.
//!
//! The cost is a nightly toolchain (rustdoc JSON is unstable) and one
//! `cargo doc` over the workspace. Precedent for the first is
//! `check-msrv`, which likewise needs a toolchain the day-to-day build
//! does not use; the second is seconds once warm.
//!
//! # The baseline
//!
//! The workspace has a large pre-existing population of these gaps.
//! `crates/xtask/reexport-baseline.txt` is the ledger: every accepted
//! gap, one per line, with a reason. The gate fails on any gap absent
//! from the ledger, and equally on any ledger line that no longer
//! corresponds to a real gap -- so the file can only shrink, and a gap
//! that is fixed cannot silently come back.
//!
//! Reasons are free text and exist to be read in review. `todo:` marks
//! debt inherited when the gate was introduced. Anything else is a
//! deliberate exemption and has to argue for itself.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use cargo_metadata::MetadataCommand;
use serde_json::Value;

/// Where the ledger of accepted gaps lives, relative to the workspace root.
const BASELINE_PATH: &str = "crates/xtask/reexport-baseline.txt";

/// Target directory for the rustdoc-JSON build, relative to the
/// workspace root. Kept apart from `target/` so the nightly artifacts
/// never invalidate the pinned-toolchain build cache.
const DOC_TARGET_DIR: &str = "target/rustdoc-json";

/// One missing re-export: consumer crate, and the foreign type it
/// mentions but does not make nameable.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Gap {
    /// Package name of the crate with the gap (`erly-supervisor-tokio`).
    crate_name: String,
    /// Ledger key: `<defining_crate>::<TypeName>`, exactly what the
    /// missing `pub use` would spell.
    key: String,
    /// Full definition path, for the human-facing message.
    full_path: String,
    /// Where the type is mentioned, e.g. `SupervisorClientError::UnexpectedReply field`.
    site: String,
    /// `file:line` of that mention.
    loc: String,
}

pub fn check(write_baseline: bool) -> Result<(), String> {
    let metadata = MetadataCommand::new()
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;
    let root = PathBuf::from(metadata.workspace_root.as_str());

    // Underscored crate name -> package name, for every workspace member
    // with a library target. `paths` in the rustdoc JSON names crates in
    // their underscored form; the ledger and error messages use the
    // package name.
    let mut lib_crates: HashMap<String, String> = HashMap::new();
    for id in &metadata.workspace_members {
        let pkg = &metadata[id];
        if pkg.targets.iter().any(|t| t.is_lib()) {
            lib_crates.insert(pkg.name.replace('-', "_"), pkg.name.to_string());
        }
    }

    let toolchain = rustdoc_toolchain()?;
    let doc_dir = build_rustdoc_json(&root, &toolchain)?;

    let mut gaps: Vec<Gap> = Vec::new();
    for underscored in lib_crates.keys() {
        let json_path = doc_dir.join(format!("{underscored}.json"));
        if !json_path.exists() {
            // A crate whose lib target did not produce JSON (feature-gated
            // out, or not documented) is skipped rather than silently
            // treated as clean -- say so, so the gap is visible.
            eprintln!("check-reexports: no rustdoc JSON for {underscored}, skipping");
            continue;
        }
        let text = std::fs::read_to_string(&json_path)
            .map_err(|e| format!("cannot read {}: {e}", json_path.display()))?;
        let doc: Value = serde_json::from_str(&text)
            .map_err(|e| format!("cannot parse {}: {e}", json_path.display()))?;
        let crate_name = &lib_crates[underscored];
        gaps.extend(analyse_crate(crate_name, &doc, &lib_crates).map_err(|e| {
            format!("check-reexports: analysing {crate_name}: {e} (rustdoc JSON format drift?)")
        })?);
    }
    gaps.sort();
    gaps.dedup_by(|a, b| a.crate_name == b.crate_name && a.key == b.key);

    let baseline_path = root.join(BASELINE_PATH);
    let baseline = load_baseline(&baseline_path)?;
    if write_baseline {
        return write_baseline_file(&gaps, &baseline, &baseline_path);
    }
    report(&gaps, &baseline, &baseline_path)
}

/// Rewrite the ledger from the measured gaps.
///
/// Reasons already on file are preserved verbatim; anything newly
/// measured is written as `todo:unreviewed`, so a regeneration that
/// quietly launders a fresh gap stands out in the diff rather than
/// blending into the existing debt.
fn write_baseline_file(
    gaps: &[Gap],
    existing: &BTreeMap<(String, String), String>,
    path: &Path,
) -> Result<(), String> {
    let mut out = String::from(
        "# Accepted re-export gaps -- see `cargo xtask check-reexports`.\n\
         #\n\
         # Every line is a public-surface mention of a workspace type that the\n\
         # mentioning crate does not make nameable from its own root. Format:\n\
         #\n\
         #   <crate>  <defining_crate>::<Type>  <reason>\n\
         #\n\
         # The gate fails on any gap missing from this file AND on any line here\n\
         # that no longer describes a real gap, so the ledger only shrinks. Fix a\n\
         # gap by adding the `pub use` at the crate root (syncing the scope doc's\n\
         # API block in the same commit) and deleting the line.\n\
         #\n\
         # `todo:` marks debt inherited when the gate was introduced. Any other\n\
         # reason is a deliberate exemption and has to argue for itself.\n\n",
    );
    let mut new_entries = 0usize;
    for g in gaps {
        let key = (g.crate_name.clone(), g.key.clone());
        let reason = match existing.get(&key) {
            Some(r) => r.clone(),
            None => {
                new_entries += 1;
                "todo:unreviewed".to_string()
            }
        };
        out.push_str(&format!("{}\t{}\t{}\n", g.crate_name, g.key, reason));
    }
    std::fs::write(path, out).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    eprintln!(
        "check-reexports: wrote {} entries to {} ({new_entries} newly measured)",
        gaps.len(),
        path.display()
    );
    Ok(())
}

/// Compare the measured gaps against the ledger and render the verdict.
fn report(
    gaps: &[Gap],
    baseline: &BTreeMap<(String, String), String>,
    baseline_path: &Path,
) -> Result<(), String> {
    let measured: BTreeSet<(String, String)> = gaps
        .iter()
        .map(|g| (g.crate_name.clone(), g.key.clone()))
        .collect();

    let unlisted: Vec<&Gap> = gaps
        .iter()
        .filter(|g| !baseline.contains_key(&(g.crate_name.clone(), g.key.clone())))
        .collect();
    let stale: Vec<&(String, String)> =
        baseline.keys().filter(|k| !measured.contains(*k)).collect();

    let mut problems = String::new();
    if !unlisted.is_empty() {
        problems.push_str(
            "check-reexports: public surface mentions a workspace type the crate does not \
             re-export.\n  Add `pub use <crate>::<Type>;` at the crate root (and sync the \
             scope doc's API block), or -- if the mention is genuinely not something a \
             consumer has to name -- add a line to\n  ",
        );
        problems.push_str(&baseline_path.display().to_string());
        problems.push_str(" with a reason that is not `todo`.\n\n");
        let mut by_crate: BTreeMap<&str, Vec<&Gap>> = BTreeMap::new();
        for g in &unlisted {
            by_crate.entry(&g.crate_name).or_default().push(g);
        }
        for (crate_name, entries) in by_crate {
            problems.push_str(&format!("  {crate_name}\n"));
            for g in entries {
                problems.push_str(&format!(
                    "    {:<44} {} at {}\n      (defined as {})\n",
                    g.key, g.site, g.loc, g.full_path
                ));
            }
        }
    }
    if !stale.is_empty() {
        if !problems.is_empty() {
            problems.push('\n');
        }
        problems.push_str(&format!(
            "check-reexports: {} baseline {} no longer {} a real gap. \
             The ledger only shrinks -- delete {} from {}:\n",
            stale.len(),
            if stale.len() == 1 { "entry" } else { "entries" },
            if stale.len() == 1 {
                "describes"
            } else {
                "describe"
            },
            if stale.len() == 1 {
                "this line"
            } else {
                "these lines"
            },
            baseline_path.display()
        ));
        for (crate_name, key) in stale {
            problems.push_str(&format!("  {crate_name}\t{key}\n"));
        }
    }

    if problems.is_empty() {
        eprintln!(
            "check-reexports: ok ({} gaps, all carried in the baseline)",
            gaps.len()
        );
        Ok(())
    } else {
        Err(problems)
    }
}

/// Pick the toolchain that can emit rustdoc JSON.
///
/// `ERLY_RUSTDOC_TOOLCHAIN` overrides; otherwise plain `nightly`.
/// rustdoc JSON is a nightly-only output format, so the pinned stable
/// toolchain in `rust-toolchain.toml` cannot produce it.
fn rustdoc_toolchain() -> Result<String, String> {
    let toolchain =
        std::env::var("ERLY_RUSTDOC_TOOLCHAIN").unwrap_or_else(|_| "nightly".to_string());
    let probe = Command::new("rustup")
        .args(["run", &toolchain, "rustdoc", "--version"])
        .output()
        .map_err(|e| format!("failed to spawn rustup (required for check-reexports): {e}"))?;
    if !probe.status.success() {
        return Err(format!(
            "the `{toolchain}` toolchain is not installed; rustdoc JSON is nightly-only.\n  \
             Install with: rustup toolchain install {toolchain} --profile minimal\n  \
             Or point the gate at a nightly you already have: \
             ERLY_RUSTDOC_TOOLCHAIN=nightly-YYYY-MM-DD cargo xtask check-reexports\n  \
             (rustup stderr: {})",
            String::from_utf8_lossy(&probe.stderr).trim()
        ));
    }
    Ok(toolchain)
}

/// Document every workspace library to JSON and return the output directory.
fn build_rustdoc_json(root: &Path, toolchain: &str) -> Result<PathBuf, String> {
    let target_dir = root.join(DOC_TARGET_DIR);
    let status = Command::new("cargo")
        .current_dir(root)
        .args(["doc", "--workspace", "--no-deps", "--lib", "--quiet"])
        // `RUSTUP_TOOLCHAIN` rather than the `+toolchain` argument: mise's
        // env export sets `RUSTUP_TOOLCHAIN` for this workspace, and an
        // inherited value would otherwise win over `rust-toolchain.toml`
        // and put a stable rustdoc back in the loop.
        .env("RUSTUP_TOOLCHAIN", toolchain)
        .env("RUSTDOCFLAGS", "-Zunstable-options --output-format json")
        .env("CARGO_TARGET_DIR", &target_dir)
        .status()
        .map_err(|e| format!("failed to spawn cargo doc under {toolchain}: {e}"))?;
    if !status.success() {
        return Err(format!(
            "rustdoc JSON build failed (exit {}); re-run with\n  \
             RUSTUP_TOOLCHAIN={toolchain} RUSTDOCFLAGS='-Zunstable-options --output-format json' \
             CARGO_TARGET_DIR={} cargo doc --workspace --no-deps --lib\n  \
             to see the diagnostics",
            status.code().unwrap_or(-1),
            target_dir.display()
        ));
    }
    Ok(target_dir.join("doc"))
}

// -- rustdoc JSON walk ----------------------------------------------------
//
// Only a handful of keys are touched, and every one is read defensively,
// so a rustdoc format bump does not have to be a code change here. The
// item ids are integers in the current format and were strings in older
// ones; `id_key` normalises both.

fn id_key(v: &Value) -> Option<String> {
    match v {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

/// Collect every item id that appears in *type* position under `node`.
///
/// rustdoc encodes a named type as `{"resolved_path": {"id": N, ...}}`;
/// generics (`{"generic": "T"}`), primitives and `impl Trait` carry no
/// id and so drop out for free.
fn type_refs(node: &Value, out: &mut BTreeSet<String>) {
    match node {
        Value::Object(map) => {
            for (k, v) in map {
                if k == "resolved_path"
                    && let Some(id) = v.get("id").and_then(id_key)
                {
                    out.insert(id);
                }
                type_refs(v, out);
            }
        }
        Value::Array(items) => {
            for v in items {
                type_refs(v, out);
            }
        }
        _ => {}
    }
}

fn analyse_crate(
    crate_name: &str,
    doc: &Value,
    lib_crates: &HashMap<String, String>,
) -> Result<Vec<Gap>, String> {
    let index = doc
        .get("index")
        .and_then(Value::as_object)
        .ok_or("rustdoc JSON has no `index` object")?;
    let paths = doc
        .get("paths")
        .and_then(Value::as_object)
        .ok_or("rustdoc JSON has no `paths` object")?;
    let external = doc
        .get("external_crates")
        .and_then(Value::as_object)
        .ok_or("rustdoc JSON has no `external_crates` object")?;

    // Methods that belong to a trait impl. Their signatures are dictated
    // by the trait, and a consumer reaches them without naming the types,
    // so they are not counted as "surface the consumer must spell".
    let mut trait_impl_methods: HashSet<String> = HashSet::new();
    // Foreign items this crate makes nameable: the target of any public
    // `use`, plus anything rustdoc inlined into the index outright.
    let mut nameable: HashSet<String> = HashSet::new();
    // Parent of each field / variant id, for readable diagnostics.
    let mut owner: HashMap<String, String> = HashMap::new();

    for (id, item) in index {
        let inner = item.get("inner").unwrap_or(&Value::Null);
        if item.get("crate_id").and_then(Value::as_u64) != Some(0) {
            nameable.insert(id.clone());
        }
        if let Some(u) = inner.get("use") {
            // A glob re-export would need its target module expanded; the
            // workspace has none today, so refusing to guess is honest.
            if u.get("is_glob").and_then(Value::as_bool) == Some(true) {
                return Err(format!(
                    "glob re-export `{}` is not modelled by this check",
                    u.get("source").and_then(Value::as_str).unwrap_or("?")
                ));
            }
            if let Some(target) = u.get("id").and_then(id_key) {
                nameable.insert(target);
            }
        }
        if let Some(imp) = inner.get("impl") {
            let is_trait_impl = !imp.get("trait").unwrap_or(&Value::Null).is_null();
            if is_trait_impl {
                for m in imp
                    .get("items")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(k) = id_key(m) {
                        trait_impl_methods.insert(k);
                    }
                }
            }
        }
        let name = item.get("name").and_then(Value::as_str).unwrap_or("_");
        if let Some(e) = inner.get("enum") {
            for v in e
                .get("variants")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(k) = id_key(v) {
                    owner.insert(k, name.to_string());
                }
            }
        }
        if let Some(s) = inner.get("struct") {
            for f in struct_field_ids(s.get("kind").unwrap_or(&Value::Null)) {
                owner.insert(f, name.to_string());
            }
        }
        if let Some(v) = inner.get("variant") {
            for f in struct_field_ids(v.get("kind").unwrap_or(&Value::Null)) {
                owner.insert(f, name.to_string());
            }
        }
    }
    // Variant fields read better as `Enum::Variant`; fold the enum name in
    // once every variant's own owner is known.
    let variant_owner: Vec<(String, String)> = index
        .iter()
        .filter(|(_, it)| it.get("inner").and_then(|i| i.get("variant")).is_some())
        .filter_map(|(id, it)| {
            let vname = it.get("name").and_then(Value::as_str)?;
            let ename = owner.get(id)?;
            Some((id.clone(), format!("{ename}::{vname}")))
        })
        .collect();
    for (id, qualified) in variant_owner {
        let fields = index
            .get(&id)
            .and_then(|it| it.get("inner"))
            .and_then(|i| i.get("variant"))
            .map(|v| struct_field_ids(v.get("kind").unwrap_or(&Value::Null)))
            .unwrap_or_default();
        for f in fields {
            owner.insert(f, qualified.clone());
        }
        owner.insert(id, qualified);
    }

    // Resolve an item id to `(ledger key, definition path)` when it is
    // owned by another workspace crate, and `None` otherwise.
    let foreign = |id: &str| -> Option<(String, String)> {
        let p = paths.get(id)?;
        let crate_id = p.get("crate_id")?.as_u64()?;
        if crate_id == 0 {
            return None;
        }
        let defining = external.get(&crate_id.to_string())?.get("name")?.as_str()?;
        if !lib_crates.contains_key(defining) {
            return None;
        }
        let segments: Vec<&str> = p
            .get("path")?
            .as_array()?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let last = segments.last()?;
        Some((format!("{defining}::{last}"), segments.join("::")))
    };

    let mut gaps: BTreeMap<String, Gap> = BTreeMap::new();
    let mut record = |ids: BTreeSet<String>, site: String, loc: String| {
        for id in ids {
            if nameable.contains(&id) {
                continue;
            }
            let Some((key, full_path)) = foreign(&id) else {
                continue;
            };
            gaps.entry(key.clone()).or_insert_with(|| Gap {
                crate_name: crate_name.to_string(),
                key,
                full_path,
                site: site.clone(),
                loc: loc.clone(),
            });
        }
    };

    for (id, item) in index {
        if item.get("crate_id").and_then(Value::as_u64) != Some(0) {
            continue;
        }
        let inner = item.get("inner").unwrap_or(&Value::Null);
        let name = item.get("name").and_then(Value::as_str).unwrap_or("_");
        let loc = span_of(item);
        let mut refs = BTreeSet::new();

        let site = if let Some(f) = inner.get("function") {
            if trait_impl_methods.contains(id) {
                continue;
            }
            let sig = f.get("sig").unwrap_or(&Value::Null);
            for input in sig
                .get("inputs")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                // Each input is `[name, Type]`; the name never carries a
                // resolved path, so scanning the pair is harmless.
                type_refs(input, &mut refs);
            }
            if let Some(out) = sig.get("output") {
                type_refs(out, &mut refs);
            }
            format!("fn {name}")
        } else if let Some(f) = inner.get("struct_field") {
            type_refs(f, &mut refs);
            match owner.get(id) {
                Some(parent) => format!("{parent} field `{name}`"),
                None => format!("field `{name}`"),
            }
        } else if let Some(a) = inner.get("type_alias") {
            type_refs(a.get("type").unwrap_or(&Value::Null), &mut refs);
            format!("type {name}")
        } else if let Some(c) = inner.get("constant") {
            type_refs(c.get("type").unwrap_or(&Value::Null), &mut refs);
            format!("const {name}")
        } else if let Some(s) = inner.get("static") {
            type_refs(s.get("type").unwrap_or(&Value::Null), &mut refs);
            format!("static {name}")
        } else if let Some(a) = inner.get("assoc_type") {
            if let Some(t) = a.get("type") {
                type_refs(t, &mut refs);
            }
            format!("associated type {name}")
        } else {
            continue;
        };

        record(refs, site, loc);
    }

    Ok(gaps.into_values().collect())
}

/// Field ids of a struct-or-variant `kind` node, in either the tuple or
/// the named-field shape. A `None` entry in a tuple marks a stripped
/// (private) field and carries no id.
fn struct_field_ids(kind: &Value) -> Vec<String> {
    if let Some(t) = kind.get("tuple").and_then(Value::as_array) {
        return t.iter().filter_map(id_key).collect();
    }
    if let Some(p) = kind.get("plain").or_else(|| kind.get("struct")) {
        return p
            .get("fields")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(id_key)
            .collect();
    }
    Vec::new()
}

fn span_of(item: &Value) -> String {
    let Some(span) = item.get("span") else {
        return "?".into();
    };
    let file = span.get("filename").and_then(Value::as_str).unwrap_or("?");
    let line = span
        .get("begin")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_u64)
        .unwrap_or(0);
    format!("{file}:{line}")
}

// -- baseline -------------------------------------------------------------

/// Parse the ledger into `(crate, type key) -> reason`.
///
/// Format is one entry per line, tab- or whitespace-separated:
///
/// ```text
/// erly-anchor    erly_symbols::NodeName    todo: pre-dates the gate
/// ```
///
/// `#` starts a comment; blank lines are ignored.
fn load_baseline(path: &Path) -> Result<BTreeMap<(String, String), String>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let mut out = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(crate_name), Some(key)) = (parts.next(), parts.next()) else {
            return Err(format!(
                "{}:{}: expected `<crate> <crate::Type> <reason>`, got `{line}`",
                path.display(),
                n + 1
            ));
        };
        let reason = parts.collect::<Vec<_>>().join(" ");
        if reason.is_empty() {
            return Err(format!(
                "{}:{}: baseline entry `{crate_name} {key}` has no reason; \
                 an exemption has to be written down, not inferred",
                path.display(),
                n + 1
            ));
        }
        out.insert((crate_name.to_string(), key.to_string()), reason);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A crate that mentions a foreign type in an enum-variant field and
    /// does not re-export it is a gap; the same crate with the `pub use`
    /// is clean. The two cases differ only by the `use` item, which is
    /// exactly the distinction the gate exists to draw.
    fn fixture(with_reexport: bool) -> Value {
        let mut index = json!({
            "0": {
                "id": 0, "crate_id": 0, "name": "erly_demo",
                "span": {"filename": "src/lib.rs", "begin": [1, 0]},
                "inner": {"module": {"is_crate": true, "items": [1], "is_stripped": false}}
            },
            "1": {
                "id": 1, "crate_id": 0, "name": "DemoError",
                "span": {"filename": "src/error.rs", "begin": [7, 0]},
                "inner": {"enum": {"variants": [2], "has_stripped_variants": false}}
            },
            "2": {
                "id": 2, "crate_id": 0, "name": "UnexpectedReply",
                "span": {"filename": "src/error.rs", "begin": [9, 4]},
                "inner": {"variant": {"kind": {"struct": {"fields": [3], "has_stripped_fields": false}}}}
            },
            "3": {
                "id": 3, "crate_id": 0, "name": "term",
                "span": {"filename": "src/error.rs", "begin": [10, 8]},
                "inner": {"struct_field": {"resolved_path": {"id": 9, "path": "TermDescription", "args": null}}}
            }
        });
        if with_reexport {
            index.as_object_mut().unwrap().insert(
                "4".into(),
                json!({
                    "id": 4, "crate_id": 0, "name": null,
                    "span": null,
                    "inner": {"use": {"source": "erly_etf::TermDescription",
                                      "name": "TermDescription", "id": 9, "is_glob": false}}
                }),
            );
        }
        json!({
            "root": 0,
            "index": index,
            "paths": {
                "1": {"crate_id": 0, "path": ["erly_demo", "DemoError"], "kind": "enum"},
                "9": {"crate_id": 3, "path": ["erly_etf", "term_shape", "TermDescription"],
                      "kind": "struct"}
            },
            "external_crates": {"3": {"name": "erly_etf"}}
        })
    }

    fn libs() -> HashMap<String, String> {
        HashMap::from([
            ("erly_demo".to_string(), "erly-demo".to_string()),
            ("erly_etf".to_string(), "erly-etf".to_string()),
            ("erly_symbols".to_string(), "erly-symbols".to_string()),
        ])
    }

    #[test]
    fn flags_a_variant_field_naming_an_unexported_foreign_type() {
        let gaps = analyse_crate("erly-demo", &fixture(false), &libs()).unwrap();
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].key, "erly_etf::TermDescription");
        assert_eq!(gaps[0].full_path, "erly_etf::term_shape::TermDescription");
        assert_eq!(gaps[0].site, "DemoError::UnexpectedReply field `term`");
        assert_eq!(gaps[0].loc, "src/error.rs:10");
    }

    #[test]
    fn a_root_pub_use_clears_the_gap() {
        let gaps = analyse_crate("erly-demo", &fixture(true), &libs()).unwrap();
        assert!(gaps.is_empty(), "expected no gaps, got {gaps:?}");
    }

    /// The false-positive class the regex prototype could not see: an
    /// enum variant that happens to share a foreign type's name is a
    /// variant, not a type reference.
    #[test]
    fn a_variant_named_after_a_type_is_not_a_type_reference() {
        let doc = json!({
            "root": 0,
            "index": {
                "0": {"id": 0, "crate_id": 0, "name": "erly_demo", "span": null,
                      "inner": {"module": {"is_crate": true, "items": [1], "is_stripped": false}}},
                "1": {"id": 1, "crate_id": 0, "name": "MsaccState", "span": null,
                      "inner": {"enum": {"variants": [2], "has_stripped_variants": false}}},
                "2": {"id": 2, "crate_id": 0, "name": "Port", "span": null,
                      "inner": {"variant": {"kind": "unit"}}}
            },
            "paths": {"1": {"crate_id": 0, "path": ["erly_demo", "MsaccState"], "kind": "enum"}},
            "external_crates": {}
        });
        assert!(
            analyse_crate("erly-demo", &doc, &libs())
                .unwrap()
                .is_empty()
        );
    }

    /// Third-party crates are out of scope: a consumer taking a
    /// dependency on `tokio` is ordinary, and re-exporting all of tokio
    /// through every `-tokio` client would be public surface for its own
    /// sake.
    #[test]
    fn non_workspace_crates_are_not_flagged() {
        let doc = json!({
            "root": 0,
            "index": {
                "0": {"id": 0, "crate_id": 0, "name": "erly_demo", "span": null,
                      "inner": {"module": {"is_crate": true, "items": [1], "is_stripped": false}}},
                "1": {"id": 1, "crate_id": 0, "name": "Holder", "span": null,
                      "inner": {"struct": {"kind": {"plain": {"fields": [2],
                                "has_stripped_fields": false}}, "impls": []}}},
                "2": {"id": 2, "crate_id": 0, "name": "sock", "span": null,
                      "inner": {"struct_field": {"resolved_path": {"id": 9, "path": "TcpStream"}}}}
            },
            "paths": {"9": {"crate_id": 4, "path": ["tokio", "net", "TcpStream"], "kind": "struct"}},
            "external_crates": {"4": {"name": "tokio"}}
        });
        assert!(
            analyse_crate("erly-demo", &doc, &libs())
                .unwrap()
                .is_empty()
        );
    }

    /// Trait-impl methods are reached through the trait, not spelled by
    /// the caller, so their signatures do not create a naming obligation.
    /// `impl From<DistTokioError> for E` is the recurring shape.
    #[test]
    fn trait_impl_method_signatures_are_not_counted() {
        let doc = json!({
            "root": 0,
            "index": {
                "0": {"id": 0, "crate_id": 0, "name": "erly_demo", "span": null,
                      "inner": {"module": {"is_crate": true, "items": [1], "is_stripped": false}}},
                "1": {"id": 1, "crate_id": 0, "name": null, "span": null,
                      "inner": {"impl": {"trait": {"path": "From", "id": 8},
                                         "for": {"resolved_path": {"id": 1}},
                                         "items": [2]}}},
                "2": {"id": 2, "crate_id": 0, "name": "from", "span": null,
                      "inner": {"function": {"sig": {
                          "inputs": [["value", {"resolved_path": {"id": 9}}]],
                          "output": null}}}}
            },
            "paths": {"9": {"crate_id": 3, "path": ["erly_etf", "DecodeError"], "kind": "enum"}},
            "external_crates": {"3": {"name": "erly_etf"}}
        });
        assert!(
            analyse_crate("erly-demo", &doc, &libs())
                .unwrap()
                .is_empty()
        );
    }

    /// The same signature on an inherent impl *is* counted -- the caller
    /// has to name the argument type to call it. This is the case the
    /// regex pass got backwards for `erly-anchor::Anchor::install`,
    /// clearing it because the method's module is private while the
    /// method itself is reachable through a re-exported type.
    #[test]
    fn inherent_method_signatures_are_counted() {
        let doc = json!({
            "root": 0,
            "index": {
                "0": {"id": 0, "crate_id": 0, "name": "erly_demo", "span": null,
                      "inner": {"module": {"is_crate": true, "items": [1], "is_stripped": false}}},
                "1": {"id": 1, "crate_id": 0, "name": null, "span": null,
                      "inner": {"impl": {"trait": null,
                                         "for": {"resolved_path": {"id": 1}},
                                         "items": [2]}}},
                "2": {"id": 2, "crate_id": 0, "name": "install", "span":
                      {"filename": "src/anchor.rs", "begin": [121, 4]},
                      "inner": {"function": {"sig": {
                          "inputs": [["local_node", {"resolved_path": {"id": 9}}]],
                          "output": null}}}}
            },
            "paths": {"9": {"crate_id": 3, "path": ["erly_symbols", "node_name", "NodeName"],
                            "kind": "struct"}},
            "external_crates": {"3": {"name": "erly_symbols"}}
        });
        let gaps = analyse_crate("erly-demo", &doc, &libs()).unwrap();
        assert_eq!(gaps.len(), 1);
        assert_eq!(gaps[0].key, "erly_symbols::NodeName");
        assert_eq!(gaps[0].site, "fn install");
    }

    #[test]
    fn baseline_entry_without_a_reason_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("baseline.txt");
        std::fs::write(&path, "# comment\nerly-demo\terly_etf::Term\n").unwrap();
        let err = load_baseline(&path).unwrap_err();
        assert!(err.contains("has no reason"), "{err}");
    }

    #[test]
    fn baseline_round_trips_crate_key_and_reason() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("baseline.txt");
        std::fs::write(
            &path,
            "\n# ledger\nerly-demo\terly_etf::Term\ttodo: pre-dates the gate\n",
        )
        .unwrap();
        let baseline = load_baseline(&path).unwrap();
        assert_eq!(
            baseline[&("erly-demo".to_string(), "erly_etf::Term".to_string())],
            "todo: pre-dates the gate"
        );
    }

    fn gap(crate_name: &str, key: &str) -> Gap {
        Gap {
            crate_name: crate_name.into(),
            key: key.into(),
            full_path: key.into(),
            site: "fn demo".into(),
            loc: "src/lib.rs:1".into(),
        }
    }

    #[test]
    fn an_unlisted_gap_fails_the_gate() {
        let err = report(
            &[gap("erly-demo", "erly_etf::Term")],
            &BTreeMap::new(),
            Path::new("baseline.txt"),
        )
        .unwrap_err();
        assert!(err.contains("erly_etf::Term"), "{err}");
    }

    /// The ratchet: once a gap is fixed its ledger line has to go, or the
    /// gate fails. Without this the baseline would silently re-authorise
    /// a regression.
    #[test]
    fn a_stale_baseline_entry_fails_the_gate() {
        let baseline = BTreeMap::from([(
            ("erly-demo".to_string(), "erly_etf::Term".to_string()),
            "todo".to_string(),
        )]);
        let err = report(&[], &baseline, Path::new("baseline.txt")).unwrap_err();
        assert!(err.contains("no longer describes a real gap"), "{err}");
        assert!(err.contains("erly_etf::Term"), "{err}");
    }

    #[test]
    fn a_listed_gap_passes() {
        let baseline = BTreeMap::from([(
            ("erly-demo".to_string(), "erly_etf::Term".to_string()),
            "todo".to_string(),
        )]);
        report(
            &[gap("erly-demo", "erly_etf::Term")],
            &baseline,
            Path::new("baseline.txt"),
        )
        .unwrap();
    }
}
