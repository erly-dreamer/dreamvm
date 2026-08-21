//! Enforce ADR 0048's temporary runtime-shim source and ledger contract.
//!
//! Runtime-authority adapters are deliberately exceptional. Each permitted
//! adapter has one byte-exact source marker and one path-matched row in the
//! central ledger. This checker keeps that inventory mechanically complete;
//! reviewers still decide whether an adapter is one-way and state-free and
//! whether its deletion condition is exact.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const LEDGER_PATH: &str = "docs/plans/runtime-shim-ledger.toml";
const MARKER_TOKEN: &str = concat!("TEMP_RUNTIME_", "SHIM");
const MARKER_PREFIX: &str = concat!("// TEMP_RUNTIME_", "SHIM(");
const REQUIRED_ROW_FIELDS: [&str; 5] = ["delete_when", "id", "owner", "path", "plan"];
const EXCLUDED_SOURCE_COMPONENTS: [&str; 4] = ["generated", "history", "out", "target"];

#[derive(Clone, Debug, Eq, PartialEq)]
struct SourceMarker {
    id: String,
    path: String,
    line: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct LedgerShim {
    ordinal: usize,
    id: String,
    path: String,
    owner: String,
    plan: String,
    delete_when: String,
}

#[derive(Debug, Default, Eq, PartialEq)]
struct GitInventory {
    scanned_sources: Vec<String>,
    tracked_sources: BTreeSet<String>,
    tracked_plans: BTreeSet<String>,
}

#[derive(Debug, Default, Eq, PartialEq)]
struct Validation {
    marker_count: usize,
    row_count: usize,
    errors: Vec<String>,
}

/// Check the live workspace's temporary runtime-shim inventory.
pub(crate) fn cmd_check_runtime_shims() -> Result<(), String> {
    let root = workspace_root()?;
    let inventory = git_inventory(&root)?;
    let ledger = fs::read_to_string(root.join(LEDGER_PATH))
        .map_err(|error| format!("read {LEDGER_PATH}: {error}"))?;
    let validation = validate_workspace(&root, &inventory, &ledger);

    if validation.errors.is_empty() {
        eprintln!(
            "check-runtime-shims: ok ({} source marker(s), {} ledger row(s))",
            validation.marker_count, validation.row_count
        );
        return Ok(());
    }

    Err(format!(
        "runtime shim contract violations:\n{}\n\n\
         Every temporary runtime adapter needs one byte-exact source marker and one \
         path-matched {LEDGER_PATH} row. See ADR 0048.",
        validation
            .errors
            .iter()
            .map(|error| format!("  - {error}"))
            .collect::<Vec<_>>()
            .join("\n")
    ))
}

fn workspace_root() -> Result<PathBuf, String> {
    let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    xtask_dir
        .ancestors()
        .find(|path| path.join("Cargo.toml").is_file() && path.join("crates").is_dir())
        .map(Path::to_path_buf)
        .ok_or_else(|| "could not locate workspace root from xtask CARGO_MANIFEST_DIR".to_owned())
}

/// Return the deterministic marker and ledger-path boundaries.
///
/// The scan includes indexed files and nonignored untracked files so a new
/// adapter cannot escape a pre-commit gate merely because `git add` happens
/// afterward. Ledger source and plan paths must still be indexed. The source
/// predicate admits only crate implementation sources, not tests, examples,
/// documentation, historical material, or generated output. Tracked sources
/// deleted by the current change are excluded from the scan; a ledger row for
/// one still fails the marker bijection below.
fn git_inventory(root: &Path) -> Result<GitInventory, String> {
    let deleted_sources = git_paths(root, &["--deleted", "--", "crates"])?
        .into_iter()
        .collect::<BTreeSet<_>>();
    let scanned_sources = git_paths(
        root,
        &["--cached", "--others", "--exclude-standard", "--", "crates"],
    )?
    .into_iter()
    .filter(|path| is_runtime_source_path(path) && !deleted_sources.contains(path))
    .collect::<Vec<_>>();
    let tracked_sources = git_paths(root, &["--cached", "--", "crates"])?
        .into_iter()
        .filter(|path| is_runtime_source_path(path))
        .collect::<BTreeSet<_>>();
    let tracked_plans = git_paths(root, &["--cached", "--", "docs/plans"])?
        .into_iter()
        .filter(|path| is_plan_path(path))
        .collect::<BTreeSet<_>>();

    Ok(GitInventory {
        scanned_sources,
        tracked_sources,
        tracked_plans,
    })
}

fn git_paths(root: &Path, args: &[&str]) -> Result<Vec<String>, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .arg("ls-files")
        .arg("-z")
        .args(args)
        .output()
        .map_err(|error| format!("spawn git ls-files for runtime shim inventory: {error}"))?;

    if !output.status.success() {
        return Err(format!(
            "git ls-files failed for runtime shim inventory: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    let mut paths = Vec::new();
    for raw in output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|raw| !raw.is_empty())
    {
        let path = std::str::from_utf8(raw).map_err(|_| {
            "git ls-files returned a non-UTF-8 inventory path; runtime shim paths must be UTF-8"
                .to_owned()
        })?;
        paths.push(path.to_owned());
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

fn validate_workspace(root: &Path, inventory: &GitInventory, ledger: &str) -> Validation {
    let (rows, mut errors) = parse_ledger(ledger);
    let mut markers = Vec::new();

    for path in &inventory.scanned_sources {
        let absolute = root.join(path);
        match fs::symlink_metadata(&absolute) {
            Ok(metadata) if metadata.file_type().is_file() => {}
            Ok(_) => {
                errors.push(format!(
                    "runtime source candidate {path:?} is not a regular file"
                ));
                continue;
            }
            Err(error) => {
                errors.push(format!(
                    "inspect runtime source candidate {path:?}: {error}"
                ));
                continue;
            }
        }

        match fs::read(&absolute) {
            Ok(source) => scan_source(path, &source, &mut markers, &mut errors),
            Err(error) => errors.push(format!("read runtime source candidate {path:?}: {error}")),
        }
    }

    validate_bijection(root, inventory, &rows, &markers, &mut errors);
    errors.sort();

    Validation {
        marker_count: markers.len(),
        row_count: rows.len(),
        errors,
    }
}

fn parse_ledger(source: &str) -> (Vec<LedgerShim>, Vec<String>) {
    let value = match toml::from_str::<toml::Value>(source) {
        Ok(value) => value,
        Err(error) => {
            return (
                Vec::new(),
                vec![format!("parse {LEDGER_PATH} as TOML: {error}")],
            );
        }
    };

    let Some(root) = value.as_table() else {
        return (
            Vec::new(),
            vec![format!("{LEDGER_PATH} root must be a TOML table")],
        );
    };

    let mut errors = Vec::new();
    for field in root.keys() {
        if field != "schema_version" && field != "shim" {
            errors.push(format!(
                "{LEDGER_PATH} has unknown top-level field {field:?}; expected only schema_version and shim"
            ));
        }
    }

    match root.get("schema_version") {
        Some(value) if value.as_integer() == Some(1) => {}
        Some(value) => errors.push(format!(
            "{LEDGER_PATH} schema_version must be integer 1, found {}",
            toml_kind(value)
        )),
        None => errors.push(format!(
            "{LEDGER_PATH} is missing required top-level field \"schema_version\""
        )),
    }

    let shim_values = match root.get("shim") {
        Some(value) => match value.as_array() {
            Some(values) => values.as_slice(),
            None => {
                errors.push(format!(
                    "{LEDGER_PATH} field \"shim\" must be an array of tables, found {}",
                    toml_kind(value)
                ));
                &[]
            }
        },
        None => &[],
    };

    let mut rows = Vec::new();
    for (index, value) in shim_values.iter().enumerate() {
        let ordinal = index + 1;
        let Some(table) = value.as_table() else {
            errors.push(format!(
                "{LEDGER_PATH} shim row {ordinal} must be a table, found {}",
                toml_kind(value)
            ));
            continue;
        };

        let fields = table.keys().map(String::as_str).collect::<BTreeSet<_>>();
        for unknown in fields
            .iter()
            .filter(|field| !REQUIRED_ROW_FIELDS.contains(field))
        {
            errors.push(format!(
                "{LEDGER_PATH} shim row {ordinal} has unknown field {unknown:?}"
            ));
        }
        for required in REQUIRED_ROW_FIELDS {
            if !fields.contains(required) {
                errors.push(format!(
                    "{LEDGER_PATH} shim row {ordinal} is missing required field {required:?}"
                ));
            }
        }

        let id = row_string(table, ordinal, "id", &mut errors);
        let path = row_string(table, ordinal, "path", &mut errors);
        let owner = row_string(table, ordinal, "owner", &mut errors);
        let plan = row_string(table, ordinal, "plan", &mut errors);
        let delete_when = row_string(table, ordinal, "delete_when", &mut errors);

        let (Some(id), Some(path), Some(owner), Some(plan), Some(delete_when)) =
            (id, path, owner, plan, delete_when)
        else {
            continue;
        };

        if !is_runtime_shim_id(&id) {
            errors.push(format!(
                "{LEDGER_PATH} shim row {ordinal} has invalid id {id:?}; expected lower-case ASCII kebab segments with at least one '/'"
            ));
        }
        if !is_runtime_source_path(&path) {
            errors.push(format!(
                "{LEDGER_PATH} shim row {ordinal} path {path:?} is outside the tracked production-source boundary crates/<crate>/src/**/*.rs"
            ));
        }
        if !is_kebab_segment(&owner) {
            errors.push(format!(
                "{LEDGER_PATH} shim row {ordinal} owner {owner:?} must be one lower-case ASCII kebab-case role"
            ));
        }
        if plan.trim().is_empty() {
            errors.push(format!(
                "{LEDGER_PATH} shim row {ordinal} field \"plan\" must not be empty"
            ));
        } else if !is_plan_path(&plan) {
            errors.push(format!(
                "{LEDGER_PATH} shim row {ordinal} plan {plan:?} must be a canonical docs/plans/**/*.md path"
            ));
        }
        if delete_when.trim().is_empty() {
            errors.push(format!(
                "{LEDGER_PATH} shim row {ordinal} field \"delete_when\" must not be empty"
            ));
        }

        rows.push(LedgerShim {
            ordinal,
            id,
            path,
            owner,
            plan,
            delete_when,
        });
    }

    (rows, errors)
}

fn row_string(
    table: &toml::map::Map<String, toml::Value>,
    ordinal: usize,
    field: &str,
    errors: &mut Vec<String>,
) -> Option<String> {
    let value = table.get(field)?;
    match value.as_str() {
        Some(value) => Some(value.to_owned()),
        None => {
            errors.push(format!(
                "{LEDGER_PATH} shim row {ordinal} field {field:?} must be a string, found {}",
                toml_kind(value)
            ));
            None
        }
    }
}

fn toml_kind(value: &toml::Value) -> &'static str {
    match value {
        toml::Value::String(_) => "string",
        toml::Value::Integer(_) => "integer",
        toml::Value::Float(_) => "float",
        toml::Value::Boolean(_) => "boolean",
        toml::Value::Datetime(_) => "datetime",
        toml::Value::Array(_) => "array",
        toml::Value::Table(_) => "table",
    }
}

fn scan_source(
    path: &str,
    source: &[u8],
    markers: &mut Vec<SourceMarker>,
    errors: &mut Vec<String>,
) {
    for (index, line) in source.split(|byte| *byte == b'\n').enumerate() {
        if !contains_bytes(line, MARKER_TOKEN.as_bytes()) {
            continue;
        }

        let line_number = index + 1;
        if !line.starts_with(MARKER_PREFIX.as_bytes()) || !line.ends_with(b")") {
            errors.push(format!(
                "{path}:{line_number} has a malformed runtime shim marker; expected the byte-exact full line {MARKER_PREFIX}<domain>/<kebab-id>)"
            ));
            continue;
        }

        let id = &line[MARKER_PREFIX.len()..line.len() - 1];
        let Ok(id) = std::str::from_utf8(id) else {
            errors.push(format!(
                "{path}:{line_number} runtime shim marker ID is not UTF-8 ASCII"
            ));
            continue;
        };
        if !is_runtime_shim_id(id) {
            errors.push(format!(
                "{path}:{line_number} has invalid runtime shim marker ID {id:?}; expected lower-case ASCII kebab segments with at least one '/'"
            ));
            continue;
        }

        markers.push(SourceMarker {
            id: id.to_owned(),
            path: path.to_owned(),
            line: line_number,
        });
    }
}

fn validate_bijection(
    root: &Path,
    inventory: &GitInventory,
    rows: &[LedgerShim],
    markers: &[SourceMarker],
    errors: &mut Vec<String>,
) {
    let mut rows_by_id = BTreeMap::<&str, Vec<&LedgerShim>>::new();
    let mut markers_by_id = BTreeMap::<&str, Vec<&SourceMarker>>::new();

    for row in rows {
        rows_by_id.entry(&row.id).or_default().push(row);
        if !inventory.tracked_sources.contains(&row.path) {
            errors.push(format!(
                "{LEDGER_PATH} shim row {} path {:?} is not a tracked production Rust source",
                row.ordinal, row.path
            ));
        }
        if !inventory.tracked_plans.contains(&row.plan) {
            errors.push(format!(
                "{LEDGER_PATH} shim row {} plan {:?} is not a tracked canonical plan",
                row.ordinal, row.plan
            ));
        } else {
            match fs::symlink_metadata(root.join(&row.plan)) {
                Ok(metadata) if metadata.file_type().is_file() => {}
                Ok(_) => errors.push(format!(
                    "{LEDGER_PATH} shim row {} plan {:?} is not a regular file",
                    row.ordinal, row.plan
                )),
                Err(error) => errors.push(format!(
                    "inspect {LEDGER_PATH} shim row {} plan {:?}: {error}",
                    row.ordinal, row.plan
                )),
            }
        }
    }
    for marker in markers {
        markers_by_id.entry(&marker.id).or_default().push(marker);
    }

    for (id, duplicate_rows) in &rows_by_id {
        if duplicate_rows.len() > 1 {
            let ordinals = duplicate_rows
                .iter()
                .map(|row| row.ordinal.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            errors.push(format!(
                "duplicate ledger ID {id:?} in {LEDGER_PATH} shim rows {ordinals}"
            ));
        }
    }
    for (id, duplicate_markers) in &markers_by_id {
        if duplicate_markers.len() > 1 {
            let locations = duplicate_markers
                .iter()
                .map(|marker| format!("{}:{}", marker.path, marker.line))
                .collect::<Vec<_>>()
                .join(", ");
            errors.push(format!("duplicate source marker ID {id:?} at {locations}"));
        }
    }

    let ids = rows_by_id
        .keys()
        .chain(markers_by_id.keys())
        .copied()
        .collect::<BTreeSet<_>>();
    for id in ids {
        match (rows_by_id.get(id), markers_by_id.get(id)) {
            (None, Some(found)) => {
                for marker in found {
                    errors.push(format!(
                        "orphan source marker {id:?} at {}:{} has no {LEDGER_PATH} row",
                        marker.path, marker.line
                    ));
                }
            }
            (Some(found), None) => {
                for row in found {
                    errors.push(format!(
                        "orphan {LEDGER_PATH} shim row {} for {id:?} is missing its source marker at {:?}",
                        row.ordinal, row.path
                    ));
                }
            }
            (Some(found_rows), Some(found_markers))
                if found_rows.len() == 1 && found_markers.len() == 1 =>
            {
                let row = found_rows[0];
                let marker = found_markers[0];
                if row.path != marker.path {
                    errors.push(format!(
                        "path mismatch for runtime shim {id:?}: {LEDGER_PATH} row {} declares {:?}, source marker is at {}:{}",
                        row.ordinal, row.path, marker.path, marker.line
                    ));
                }
            }
            _ => {}
        }
    }
}

fn is_runtime_shim_id(id: &str) -> bool {
    let segments = id.split('/').collect::<Vec<_>>();
    segments.len() >= 2 && segments.iter().all(|segment| is_kebab_segment(segment))
}

fn is_kebab_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !segment.starts_with('-')
        && !segment.ends_with('-')
        && !segment.contains("--")
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn is_runtime_source_path(path: &str) -> bool {
    if path.starts_with('/') || path.contains('\\') {
        return false;
    }
    let components = path.split('/').collect::<Vec<_>>();
    components.len() >= 4
        && components[0] == "crates"
        && !components[1].is_empty()
        && components[2] == "src"
        && components
            .iter()
            .all(|component| !component.is_empty() && *component != "." && *component != "..")
        && !components[3..components.len() - 1]
            .iter()
            .any(|component| EXCLUDED_SOURCE_COMPONENTS.contains(component))
        && components.last().is_some_and(|file| file.ends_with(".rs"))
}

fn is_plan_path(path: &str) -> bool {
    if path.starts_with('/') || path.contains('\\') {
        return false;
    }
    let components = path.split('/').collect::<Vec<_>>();
    components.len() >= 3
        && components[0] == "docs"
        && components[1] == "plans"
        && components
            .iter()
            .all(|component| !component.is_empty() && *component != "." && *component != "..")
        && components.last().is_some_and(|file| file.ends_with(".md"))
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_LEDGER: &str = include_str!("../tests/fixtures/runtime_shims/valid-ledger.toml");
    const VALID_SOURCE: &[u8] = include_bytes!("../tests/fixtures/runtime_shims/valid-source.rs");
    const SOURCE_PATH: &str = "crates/dreamvm-fixture/src/compat.rs";
    const PLAN_PATH: &str = "docs/plans/runtime-architecture-ceiling-removal.md";

    fn marker(id: &str) -> String {
        format!("{MARKER_PREFIX}{id})")
    }

    fn write_fixture(root: &Path, path: &str, source: &[u8]) {
        let absolute = root.join(path);
        fs::create_dir_all(absolute.parent().expect("fixture file has a parent"))
            .expect("create fixture parent");
        fs::write(absolute, source).expect("write fixture source");
    }

    fn validate_fixture(ledger: &str, sources: &[(&str, &[u8])]) -> Validation {
        let root = tempfile::tempdir().expect("create fixture root");
        write_fixture(root.path(), PLAN_PATH, b"# Runtime plan\n");
        let paths = sources
            .iter()
            .map(|(path, source)| {
                write_fixture(root.path(), path, source);
                (*path).to_owned()
            })
            .collect::<Vec<_>>();
        let inventory = GitInventory {
            scanned_sources: paths.clone(),
            tracked_sources: paths.into_iter().collect(),
            tracked_plans: BTreeSet::from([PLAN_PATH.to_owned()]),
        };
        validate_workspace(root.path(), &inventory, ledger)
    }

    fn assert_error_contains(validation: &Validation, expected: &str) {
        assert!(
            validation
                .errors
                .iter()
                .any(|error| error.contains(expected)),
            "expected error containing {expected:?}, got {:#?}",
            validation.errors
        );
    }

    #[test]
    fn committed_fixture_proves_exact_marker_ledger_integration() {
        let validation = validate_fixture(VALID_LEDGER, &[(SOURCE_PATH, VALID_SOURCE)]);
        assert_eq!(validation.marker_count, 1);
        assert_eq!(validation.row_count, 1);
        assert_eq!(validation.errors, Vec::<String>::new());
    }

    #[test]
    fn schema_only_ledger_is_valid_after_the_last_shim_is_deleted() {
        let validation = validate_fixture("schema_version = 1\n", &[]);
        assert_eq!(validation.marker_count, 0);
        assert_eq!(validation.row_count, 0);
        assert_eq!(validation.errors, Vec::<String>::new());
    }

    #[test]
    fn marker_grammar_requires_ascii_kebab_segments_and_domain() {
        for valid in [
            "term/compatibility-root-scan",
            "scheduler/wake-v2",
            "code/text/generation-2",
        ] {
            assert!(is_runtime_shim_id(valid), "expected valid ID {valid:?}");
        }
        for invalid in [
            "compatibility-root-scan",
            "/missing-domain",
            "term/",
            "Term/root-scan",
            "term/root_scan",
            "term/-root",
            "term/root-",
            "term/root--scan",
        ] {
            assert!(
                !is_runtime_shim_id(invalid),
                "expected invalid ID {invalid:?}"
            );
        }
    }

    #[test]
    fn production_source_boundary_excludes_tests_generated_and_non_crate_roots() {
        assert!(is_runtime_source_path("crates/dreamvm-sched/src/lib.rs"));
        assert!(is_runtime_source_path(
            "crates/dreamvm-sched/src/run_loop/mod.rs"
        ));
        for excluded in [
            "crates/dreamvm-sched/tests/shim.rs",
            "crates/dreamvm-sched/src/generated/shim.rs",
            "crates/dreamvm-sched/src/out/shim.rs",
            "docs/history/shim.rs",
            "examples/demo/src/shim.rs",
            "target/debug/build/generated.rs",
            "crates/dreamvm-sched/src/../tests/shim.rs",
        ] {
            assert!(
                !is_runtime_source_path(excluded),
                "expected path outside boundary {excluded:?}"
            );
        }
    }

    #[test]
    fn git_inventory_scans_nonignored_untracked_sources_but_does_not_track_them() {
        let root = tempfile::tempdir().expect("create git fixture root");
        let status = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(root.path())
            .status()
            .expect("initialize git fixture");
        assert!(status.success());

        write_fixture(root.path(), ".gitignore", b"/crates/ignored/\n");
        write_fixture(
            root.path(),
            "crates/tracked/src/lib.rs",
            b"pub fn tracked() {}\n",
        );
        write_fixture(
            root.path(),
            "crates/untracked/src/lib.rs",
            b"pub fn untracked() {}\n",
        );
        write_fixture(
            root.path(),
            "crates/deleted/src/lib.rs",
            b"pub fn deleted() {}\n",
        );
        write_fixture(
            root.path(),
            "crates/ignored/src/lib.rs",
            b"pub fn ignored() {}\n",
        );
        write_fixture(root.path(), PLAN_PATH, b"# Runtime\n");
        let status = Command::new("git")
            .args([
                "add",
                ".gitignore",
                "crates/tracked/src/lib.rs",
                "crates/deleted/src/lib.rs",
                PLAN_PATH,
            ])
            .current_dir(root.path())
            .status()
            .expect("stage git fixture");
        assert!(status.success());
        fs::remove_file(root.path().join("crates/deleted/src/lib.rs"))
            .expect("delete tracked runtime source fixture");

        let inventory = git_inventory(root.path()).expect("collect git inventory");
        assert_eq!(
            inventory.scanned_sources,
            vec![
                "crates/tracked/src/lib.rs".to_owned(),
                "crates/untracked/src/lib.rs".to_owned(),
            ]
        );
        assert_eq!(
            inventory.tracked_sources,
            BTreeSet::from([
                "crates/deleted/src/lib.rs".to_owned(),
                "crates/tracked/src/lib.rs".to_owned(),
            ])
        );
        assert_eq!(
            inventory.tracked_plans,
            BTreeSet::from([PLAN_PATH.to_owned()])
        );
    }

    #[test]
    fn malformed_marker_bytes_are_rejected_instead_of_normalized() {
        for malformed in [
            format!(" {}\n", marker("term/root-scan")),
            format!("{} \n", marker("term/root-scan")),
            format!("{}\r\n", marker("term/root-scan")),
            format!("{} // explanation\n", marker("term/root-scan")),
        ] {
            let validation = validate_fixture(VALID_LEDGER, &[(SOURCE_PATH, malformed.as_bytes())]);
            assert_error_contains(&validation, "malformed runtime shim marker");
        }
    }

    #[test]
    fn strict_ledger_schema_rejects_unknown_missing_and_wrong_typed_fields() {
        let unknown_root = VALID_LEDGER.replace("[[shim]]", "extra = true\n\n[[shim]]");
        assert_error_contains(
            &validate_fixture(&unknown_root, &[(SOURCE_PATH, VALID_SOURCE)]),
            "unknown top-level field",
        );

        let missing_schema = VALID_LEDGER.replace("schema_version = 1\n\n", "");
        assert_error_contains(
            &validate_fixture(&missing_schema, &[(SOURCE_PATH, VALID_SOURCE)]),
            "missing required top-level field \"schema_version\"",
        );

        let wrong_schema = VALID_LEDGER.replace("schema_version = 1", "schema_version = 2");
        assert_error_contains(
            &validate_fixture(&wrong_schema, &[(SOURCE_PATH, VALID_SOURCE)]),
            "schema_version must be integer 1",
        );

        let unknown_row = VALID_LEDGER.replace(
            "delete_when = \"the fixture caller is deleted\"",
            "delete_when = \"the fixture caller is deleted\"\nagent = \"slot-2\"",
        );
        assert_error_contains(
            &validate_fixture(&unknown_row, &[(SOURCE_PATH, VALID_SOURCE)]),
            "unknown field \"agent\"",
        );

        let missing = VALID_LEDGER.replace("owner = \"term-kernel\"\n", "");
        assert_error_contains(
            &validate_fixture(&missing, &[(SOURCE_PATH, VALID_SOURCE)]),
            "missing required field \"owner\"",
        );

        let wrong_type =
            VALID_LEDGER.replace("owner = \"term-kernel\"", "owner = [\"term-kernel\"]");
        assert_error_contains(
            &validate_fixture(&wrong_type, &[(SOURCE_PATH, VALID_SOURCE)]),
            "field \"owner\" must be a string, found array",
        );

        let escaping_plan = VALID_LEDGER.replace(PLAN_PATH, "../runtime-plan.md");
        assert_error_contains(
            &validate_fixture(&escaping_plan, &[(SOURCE_PATH, VALID_SOURCE)]),
            "must be a canonical docs/plans/**/*.md path",
        );

        let untracked_plan = VALID_LEDGER.replace(PLAN_PATH, concat!("docs/", "plans/missing.md"));
        assert_error_contains(
            &validate_fixture(&untracked_plan, &[(SOURCE_PATH, VALID_SOURCE)]),
            "is not a tracked canonical plan",
        );
    }

    #[test]
    fn duplicate_ids_are_reported_on_both_sides() {
        let duplicate_source = format!(
            "{}\n{}\n",
            marker("term/fixture-shim"),
            marker("term/fixture-shim")
        );
        let duplicate_ledger = format!(
            "{VALID_LEDGER}\n{}",
            VALID_LEDGER
                .strip_prefix("schema_version = 1\n")
                .expect("fixture schema prefix")
        );
        let validation = validate_fixture(
            &duplicate_ledger,
            &[(SOURCE_PATH, duplicate_source.as_bytes())],
        );
        assert_error_contains(&validation, "duplicate source marker ID");
        assert_error_contains(&validation, "duplicate ledger ID");
    }

    #[test]
    fn orphan_missing_and_path_mismatch_diagnostics_are_distinct() {
        let orphan_source = marker("term/source-only");
        let validation = validate_fixture(VALID_LEDGER, &[(SOURCE_PATH, orphan_source.as_bytes())]);
        assert_error_contains(&validation, "orphan source marker");
        assert_error_contains(&validation, "is missing its source marker");

        let other_path = "crates/dreamvm-fixture/src/other.rs";
        let validation = validate_fixture(
            VALID_LEDGER,
            &[
                (other_path, VALID_SOURCE),
                (SOURCE_PATH, b"pub fn no_shim() {}\n"),
            ],
        );
        assert_error_contains(&validation, "path mismatch for runtime shim");
    }

    #[test]
    fn ledger_path_must_name_a_tracked_production_source() {
        let validation = validate_fixture(VALID_LEDGER, &[]);
        assert_error_contains(&validation, "is not a tracked production Rust source");
        assert_error_contains(&validation, "is missing its source marker");
    }
}
