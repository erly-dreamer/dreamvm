//! Source guard for the selected application-environment surface closure.

use std::fs;
use std::path::{Path, PathBuf};

const SELECTED: &str = "term-heap-kernel-migration";
const DEFAULT_CFG: &str = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-nif must remain under <workspace>/crates")
        .to_path_buf()
}

fn rust_item<'a>(source: &'a str, marker: &str) -> &'a str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
                if depth == 0 {
                    return &source[start..=body + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

fn assert_default_cfg_before_every(source: &str, marker: &str, expected: usize) {
    let positions = source.match_indices(marker).collect::<Vec<_>>();
    assert_eq!(
        positions.len(),
        expected,
        "unexpected production census for {marker}"
    );
    for (position, _) in positions {
        let prefix = &source[..position];
        let cfg = prefix
            .rfind(DEFAULT_CFG)
            .unwrap_or_else(|| panic!("missing default cfg before {marker}"));
        assert!(
            prefix[cfg + DEFAULT_CFG.len()..].trim().is_empty(),
            "{marker} is not immediately scoped to the default term kernel"
        );
    }
}

fn rust_sources(root: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(root)
        .unwrap_or_else(|error| panic!("failed to list {}: {error}", root.display()))
    {
        let path = entry.expect("source directory entry").path();
        if path.is_dir() {
            rust_sources(&path, files);
        } else if path.extension().and_then(|extension| extension.to_str()) == Some("rs") {
            files.push(path);
        }
    }
}

fn production_files_containing(crates: &Path, marker: &str) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(crates)
        .unwrap_or_else(|error| panic!("failed to list {}: {error}", crates.display()))
    {
        let src = entry.expect("crate directory entry").path().join("src");
        if src.is_dir() {
            rust_sources(&src, &mut files);
        }
    }
    files.retain(|path| read(path).contains(marker));
    files.sort();
    files
}

#[test]
fn selected_facades_do_not_export_application_environment_accessors() {
    let root = workspace_root();
    let nif = read(root.join("crates/dreamvm-nif/src/lib.rs"));
    assert!(nif.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n#[path = \"app_env.rs\"]\npub mod app_env;"
    ));

    let selected = read(root.join("crates/dreamvm-nif/src/selected.rs"));
    assert!(selected.contains("pub use dreamvm_nif_derive::{beam_module, resource};"));
    assert!(!selected.contains("app_env"));

    let native = read(root.join("crates/dreamvm-native/src/lib.rs"));
    let combined_cfg = format!("#[cfg(all(feature = \"beam\", not(feature = \"{SELECTED}\")))]");
    assert!(native.contains(&format!("{combined_cfg}\n    pub fn read_app_env")));
    assert!(native.contains(&format!("{combined_cfg}\npub mod config")));
    assert_eq!(native.matches("pub fn read_app_env").count(), 1);
    assert_eq!(native.matches("pub mod config").count(), 1);
}

#[test]
fn selected_report_and_cli_contain_import_results_only() {
    let root = workspace_root();
    let validation = read(root.join("crates/dreamvm-host-runtime/src/native_validation.rs"));
    assert_default_cfg_before_every(&validation, "pub app_env: AppEnvBootReport", 1);
    assert_default_cfg_before_every(&validation, "fn validation_caller(", 1);
    assert_default_cfg_before_every(&validation, "fn app_env_status(", 1);
    assert_default_cfg_before_every(&validation, "fn atom_term(", 1);
    let default_validation = rust_item(
        &validation,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\npub fn validate_native_registrations(",
    );
    let caller = default_validation
        .find("let caller = validation_caller(scheduler);")
        .expect("default caller snapshot");
    let atoms = default_validation
        .find("let atoms = scheduler.arc_atom_table();")
        .expect("default atom snapshot");
    let ets = default_validation
        .find("let ets = scheduler.ets_registry().read().unwrap();")
        .expect("default ETS snapshot");
    let app_env = default_validation
        .find("let app_env = validate_registered_app_env(")
        .expect("default app-env validation");
    let result = default_validation
        .find("NativeBootReport { imports, app_env }")
        .expect("default validation report");
    assert!(caller < atoms && atoms < ets && ets < app_env && app_env < result);
    let selected_validation = rust_item(
        &validation,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\npub fn validate_native_registrations(",
    );
    assert!(selected_validation.contains("NativeBootReport { imports }"));
    assert!(!selected_validation.contains("app_env"));
    assert!(!selected_validation.contains("ets_registry"));

    let cli = read(root.join("crates/dreamvm-cli/src/daemon_cmd.rs"));
    let function = cli
        .split_once("fn validate_native_boot_registrations(")
        .expect("native validation function")
        .1
        .split_once("\nfn ")
        .expect("end of native validation function")
        .0;
    let app_env = function
        .find("report.app_env")
        .expect("default app-env warnings");
    let cfg = function.find(DEFAULT_CFG).expect("default warning cfg");
    let import_failure = function
        .find("if report.imports.should_fail_boot()")
        .expect("import validation terminal");
    assert!(cfg < app_env && app_env < import_failure);
    assert_eq!(function.matches("report.app_env").count(), 2);
    assert_default_cfg_before_every(function, "for reg in &report.app_env", 2);

    let cli_test = read(root.join("crates/dreamvm-cli/tests/native_app_env_facade.rs"));
    assert!(cli_test.contains(&format!("#![cfg(not(feature = \"{SELECTED}\"))]")));
}

#[test]
fn selected_bif_author_surface_is_closed_but_os_mon_read_is_accounted() {
    let root = workspace_root();
    let traits = read(root.join("crates/dreamvm-bif-traits/src/lib.rs"));
    assert_default_cfg_before_every(&traits, "fn application_env(\n", 2);
    let env = read(root.join("crates/dreamvm-bif-traits/src/env.rs"));
    assert_default_cfg_before_every(&env, "pub fn application_env(\n", 1);
    let env_bif = read(root.join("crates/dreamvm-bif-traits/src/env_bif.rs"));
    assert_default_cfg_before_every(&env_bif, "fn application_env(\n", 2);

    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    assert_default_cfg_before_every(&interp, "fn application_env(\n", 1);
    assert!(interp.contains("fn application_env_value("));
    assert!(
        interp
            .contains("application_env_value(ctx.atom_table, registry, &caller, \"os_mon\", key)")
    );
    assert!(interp.contains(
        "The selected call surface does not expose this owning-term helper as an\n/// application-environment authority."
    ));
}

#[test]
fn recursive_production_census_keeps_each_authority_in_its_owned_file() {
    let root = workspace_root();
    let crates = root.join("crates");
    let relative = |paths: Vec<PathBuf>| {
        paths
            .into_iter()
            .map(|path| {
                path.strip_prefix(&root)
                    .expect("workspace source")
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect::<Vec<_>>()
    };

    assert_eq!(
        relative(production_files_containing(&crates, "pub fn read_app_env")),
        ["crates/dreamvm-native/src/lib.rs"]
    );
    assert_eq!(
        relative(production_files_containing(
            &crates,
            "pub app_env: AppEnvBootReport"
        )),
        ["crates/dreamvm-host-runtime/src/native_validation.rs"]
    );
    assert_eq!(
        relative(production_files_containing(&crates, "report.app_env")),
        ["crates/dreamvm-cli/src/daemon_cmd.rs"]
    );
    assert_eq!(
        relative(production_files_containing(
            &crates,
            "\nfn application_env_value("
        )),
        ["crates/dreamvm-interp/src/lib.rs"]
    );
}
