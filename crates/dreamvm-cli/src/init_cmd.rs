//! `dreamvm init`: Non-destructively initialize `dreamvm.toml` in an existing Mix, Phoenix, Gleam,
//! rebar3, or Cargo project directory, and ignore `/dreamvm.local.toml`, `/.dreamvm/`, and
//! `/build/` in `.gitignore`.
//!
//! When the directory holds a Cargo project (`native/Cargo.toml` or a root `Cargo.toml`) and this
//! `dreamvm` carries its bundled source (the default `embedded-source` feature), init also extracts
//! that source to `.dreamvm/source` and adds `.cargo/config.toml` `[patch.crates-io]` entries so
//! `rust-analyzer` and `cargo check` work immediately. Without the bundled source it says so and
//! leaves Cargo alone.
//!
//! The SDK setup runs before `dreamvm.toml` is written and every step is idempotent, so a failed
//! run leaves nothing that blocks running `dreamvm init` again.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Args;
use dreamvm_host_runtime::config::unified::{
    DetectedProjectLayout, UnifiedConfigError, detect_project_layout, init_dreamvm_toml_in_dir,
};

use crate::{EXIT_SUCCESS, EXIT_USAGE};

/// Command-line arguments for `dreamvm init`.
#[derive(Debug, Args)]
pub struct InitArgs {
    /// Existing project directory to initialize (defaults to current working directory).
    #[arg(value_name = "PATH")]
    pub path: Option<PathBuf>,

    /// Overwrite an existing `dreamvm.toml`.
    #[arg(long)]
    pub force: bool,
}

fn refuse_overwrite(path: &Path) -> ExitCode {
    eprintln!(
        "dreamvm init: {} already exists (pass --force to overwrite)",
        path.display()
    );
    ExitCode::FAILURE
}

/// Entrypoint for `dreamvm init`.
pub fn run(args: InitArgs) -> ExitCode {
    let root = args.path.unwrap_or_else(|| PathBuf::from("."));
    if !root.is_dir() {
        eprintln!("dreamvm init: directory not found: {}", root.display());
        return ExitCode::from(EXIT_USAGE);
    }

    let dream_toml_path = root.join("dreamvm.toml");
    if dream_toml_path.exists() && !args.force {
        return refuse_overwrite(&dream_toml_path);
    }

    let layout = detect_project_layout(&root);
    let has_cargo = layout.has_native_cargo || layout.has_root_cargo;
    let sdk_prepared = has_cargo && crate::build_cmd::has_embedded_source();
    if sdk_prepared && let Err(error) = materialize_sdk_patches_for_existing_cargo(&root, &layout) {
        eprintln!("dreamvm init: {error}");
        return ExitCode::FAILURE;
    }

    let dream_toml_path = match init_dreamvm_toml_in_dir(&root, args.force) {
        Ok(path) => path,
        Err(UnifiedConfigError::AlreadyExists(path)) => return refuse_overwrite(&path),
        Err(error) => {
            eprintln!("dreamvm init: {error}");
            return ExitCode::FAILURE;
        }
    };

    println!(
        "Initialized unified `dreamvm.toml` for `{}` (runtime = `{}`) at {}",
        layout.name,
        layout.runtime.as_str(),
        dream_toml_path.display()
    );
    if has_cargo && !sdk_prepared {
        println!(
            "Note: this `dreamvm` has no bundled DREAM source, so Cargo's SDK patches were not written."
        );
    }
    println!();
    println!("Next:");
    println!("  dreamvm check    validate dreamvm.toml and the project sources");
    println!("  dreamvm run      run the project");
    println!("  dreamvm test     run the project's tests");
    println!("  dreamvm build    write a self-contained executable to build/");
    ExitCode::from(EXIT_SUCCESS)
}

/// Materialize `<project_root>/.dreamvm/source` and write `.cargo/config.toml` `[patch.crates-io]`
/// entries for `<cargo_dir>` (`native/` or project root) so `rust-analyzer`, `cargo check`,
/// `cargo clippy`, and `cargo test` work out of the box without running `dreamvm build` first.
pub(crate) fn materialize_sdk_patches_for_existing_cargo(
    project_root: &Path,
    layout: &DetectedProjectLayout,
) -> Result<(), String> {
    crate::build_cmd::materialize_runtime_source(project_root)?;
    ensure_gitignore_line(project_root, "/.dreamvm/")?;

    if layout.has_native_cargo {
        ensure_cargo_sdk_patch_config(
            &project_root.join("native"),
            &bundled_source_root(1),
            &project_root.join(".dreamvm/source/dreamvm/Cargo.lock"),
        )?;
    }
    if layout.has_root_cargo {
        ensure_cargo_sdk_patch_config(
            project_root,
            &bundled_source_root(0),
            &project_root.join(".dreamvm/source/dreamvm/Cargo.lock"),
        )?;
    }
    Ok(())
}

/// The project's extracted DREAM source tree, `.dreamvm/source/dreamvm`, seen
/// from a directory `depth` levels below the project root.
pub(crate) fn bundled_source_root(depth: usize) -> PathBuf {
    let mut root = PathBuf::new();
    for _ in 0..depth {
        root.push("..");
    }
    root.join(".dreamvm").join("source").join("dreamvm")
}

/// SDK crates a project can depend on, with the bundled directory under `crates/` that
/// `[patch.crates-io]` points each at.
const SDK_CRATES: [(&str, &str); 4] = [
    ("dreamvm", "dreamvm"),
    ("dreamvm-liveview", "dreamvm-liveview"),
    ("dreamvm-test", "dreamvm-test"),
    ("rustler", "dreamvm-rustler-shim"),
];

/// Adds `[patch.crates-io]` entries to `<cargo_dir>/.cargo/config.toml` pointing at
/// `<source_root>/crates/...` for each SDK crate the project's manifests take from the registry,
/// and seeds `Cargo.lock` from `bundled_lock` when absent.
///
/// An entry the config already has is the project's and is left as written, and the config's
/// comments and layout are preserved: new entries are appended and the file is replaced in one
/// rename.
pub(crate) fn ensure_cargo_sdk_patch_config(
    cargo_dir: &Path,
    source_root: &Path,
    bundled_lock: &Path,
) -> Result<(), String> {
    let wanted = sdk_patches_needed(cargo_dir)?;
    if !wanted.is_empty() {
        write_patch_entries(cargo_dir, source_root, &wanted)?;
    }

    let lock_path = cargo_dir.join("Cargo.lock");
    if !lock_path.exists() {
        let mut seed = tempfile::NamedTempFile::new_in(cargo_dir)
            .map_err(|e| format!("cannot stage {}: {e}", lock_path.display()))?;
        let bundled = std::fs::read(bundled_lock)
            .map_err(|e| format!("cannot read {}: {e}", bundled_lock.display()))?;
        seed.write_all(&bundled)
            .map_err(|e| format!("cannot stage {}: {e}", lock_path.display()))?;
        seed.persist(&lock_path)
            .map_err(|e| format!("cannot write {}: {}", lock_path.display(), e.error))?;
    }
    Ok(())
}

fn write_patch_entries(
    cargo_dir: &Path,
    source_root: &Path,
    wanted: &[(&str, &str)],
) -> Result<(), String> {
    let dot_cargo = cargo_dir.join(".cargo");
    std::fs::create_dir_all(&dot_cargo)
        .map_err(|e| format!("cannot create {}: {e}", dot_cargo.display()))?;
    let config_path = dot_cargo.join("config.toml");

    let existing = match std::fs::read_to_string(&config_path) {
        Ok(raw) => Some(raw),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("cannot read {}: {e}", config_path.display())),
    };
    let doc: toml::Table = match &existing {
        Some(raw) => toml::from_str(raw)
            .map_err(|e| format!("cannot parse {}: {e}", config_path.display()))?,
        None => toml::Table::new(),
    };
    let patched = match doc.get("patch") {
        None => None,
        Some(toml::Value::Table(patch)) => match patch.get("crates-io") {
            None => None,
            Some(toml::Value::Table(crates_io)) => Some(crates_io),
            Some(_) => {
                return Err(format!(
                    "`patch.crates-io` in {} must be a TOML table",
                    config_path.display()
                ));
            }
        },
        Some(_) => {
            return Err(format!(
                "`patch` in {} must be a TOML table",
                config_path.display()
            ));
        }
    };

    let mut text = existing.unwrap_or_else(|| {
        "# Managed by `dreamvm` so `cargo check` and `rust-analyzer` resolve unpublished DREAM SDK crates.\n"
            .to_owned()
    });
    let mut added = false;
    for (crate_name, subdir) in wanted {
        if patched.is_some_and(|table| table.contains_key(*crate_name)) {
            continue;
        }
        let path = source_root
            .join("crates")
            .join(subdir)
            .display()
            .to_string();
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&format!(
            "\n[patch.crates-io.{crate_name}]\npath = {}\n",
            toml::Value::String(path)
        ));
        added = true;
    }
    if !added {
        return Ok(());
    }

    let mut staged = tempfile::NamedTempFile::new_in(&dot_cargo)
        .map_err(|e| format!("cannot stage {}: {e}", config_path.display()))?;
    staged
        .write_all(text.as_bytes())
        .map_err(|e| format!("cannot stage {}: {e}", config_path.display()))?;
    staged
        .persist(&config_path)
        .map_err(|e| format!("cannot write {}: {}", config_path.display(), e.error))?;
    Ok(())
}

/// The SDK crates whose registry dependency needs a patch: those the project's manifests depend on
/// by version, or `dreamvm` alone when they depend on no SDK crate yet. A crate taken by `path`
/// needs none.
fn sdk_patches_needed(cargo_dir: &Path) -> Result<Vec<(&'static str, &'static str)>, String> {
    let mut by_registry = BTreeSet::new();
    let mut any_sdk = false;
    let manifests = workspace_manifests(cargo_dir)?;
    let workspace_deps = manifests
        .first()
        .and_then(|root| root.get("workspace"))
        .and_then(|w| w.get("dependencies"))
        .and_then(toml::Value::as_table);
    for manifest in &manifests {
        for (name, from_registry) in sdk_dependencies_of(manifest, workspace_deps) {
            any_sdk = true;
            if from_registry {
                by_registry.insert(name);
            }
        }
    }
    if !any_sdk {
        return Ok(vec![SDK_CRATES[0]]);
    }
    Ok(SDK_CRATES
        .into_iter()
        .filter(|(name, _)| by_registry.contains(name))
        .collect())
}

/// The parsed `Cargo.toml` in `cargo_dir` and in each of its workspace members, per its
/// `[workspace] members` and `exclude`. A missing root manifest has no dependencies.
fn workspace_manifests(cargo_dir: &Path) -> Result<Vec<toml::Table>, String> {
    let read = |path: &Path| -> Result<Option<toml::Table>, String> {
        match std::fs::read_to_string(path) {
            Ok(raw) => toml::from_str(&raw)
                .map(Some)
                .map_err(|e| format!("cannot parse {}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("cannot read {}: {e}", path.display())),
        }
    };
    let root_path = cargo_dir.join("Cargo.toml");
    let Some(root) = read(&root_path)? else {
        return Ok(Vec::new());
    };
    let strings = |key: &str| -> Vec<String> {
        root.get("workspace")
            .and_then(|w| w.get(key))
            .and_then(toml::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(toml::Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let excluded: Vec<PathBuf> = strings("exclude")
        .iter()
        .map(|dir| cargo_dir.join(dir).join("Cargo.toml"))
        .collect();
    let mut members = Vec::new();
    for pattern in strings("members") {
        for manifest in crate::build_cmd::expand_workspace_member(cargo_dir, &pattern)
            .map_err(|e| e.to_string())?
        {
            if manifest != root_path && !excluded.contains(&manifest) {
                members.extend(read(&manifest)?);
            }
        }
    }
    members.insert(0, root);
    Ok(members)
}

/// Each SDK crate `manifest` depends on, and whether that dependency resolves from the registry
/// (no `path` or `git`). Reads `dependencies`, `dev-dependencies` and `build-dependencies`, plain
/// and under `[target.*]`, through `package =` renames and `{ workspace = true }` entries resolved
/// against the root's `[workspace.dependencies]`.
fn sdk_dependencies_of(
    manifest: &toml::Table,
    workspace_deps: Option<&toml::Table>,
) -> Vec<(&'static str, bool)> {
    const KINDS: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];
    let targets = manifest
        .get("target")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flat_map(|targets| targets.values().filter_map(toml::Value::as_table));
    let tables: Vec<&toml::Table> = std::iter::once(manifest)
        .chain(targets)
        .flat_map(|scope| KINDS.iter().filter_map(|kind| scope.get(*kind)))
        .filter_map(toml::Value::as_table)
        .collect();

    let mut found = Vec::new();
    for (key, spec) in tables.into_iter().flatten() {
        let mut spec = spec.as_table();
        let mut package = key.as_str();
        if spec
            .and_then(|t| t.get("workspace"))
            .and_then(toml::Value::as_bool)
            == Some(true)
        {
            let inherited = workspace_deps.and_then(|deps| deps.get(key));
            // The workspace entry names the crate and where it comes from.
            package = inherited
                .and_then(|v| v.as_table())
                .and_then(|t| t.get("package"))
                .and_then(toml::Value::as_str)
                .unwrap_or(package);
            spec = inherited.and_then(toml::Value::as_table);
        } else if let Some(renamed) = spec
            .and_then(|t| t.get("package"))
            .and_then(toml::Value::as_str)
        {
            package = renamed;
        }
        if let Some((name, _)) = SDK_CRATES.iter().find(|(name, _)| *name == package) {
            let local = spec.is_some_and(|t| t.contains_key("path") || t.contains_key("git"));
            found.push((*name, !local));
        }
    }
    found
}

pub(crate) fn ensure_gitignore_line(project_root: &Path, entry: &str) -> Result<(), String> {
    let gitignore_path = project_root.join(".gitignore");
    let existing = if gitignore_path.exists() {
        std::fs::read_to_string(&gitignore_path)
            .map_err(|e| format!("cannot read {}: {e}", gitignore_path.display()))?
    } else {
        String::new()
    };
    let trimmed_entry = entry.trim_matches('/');
    let present = existing.lines().any(|line| {
        let t = line.trim().trim_matches('/');
        t == trimmed_entry
    });
    if !present {
        let mut updated = existing;
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str(entry);
        updated.push('\n');
        std::fs::write(&gitignore_path, updated)
            .map_err(|e| format!("cannot write {}: {e}", gitignore_path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const REGISTRY_DEPS: &str = "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\n\
         [dependencies]\ndreamvm = \"=0.1.0-dev\"\n";

    fn project(manifest: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let native = dir.path().join("native");
        std::fs::create_dir_all(&native).unwrap();
        std::fs::write(native.join("Cargo.toml"), manifest).unwrap();
        let lock = dir.path().join("bundled.lock");
        std::fs::write(&lock, "# lock\n").unwrap();
        (dir, native, lock)
    }

    fn patches(native: &Path) -> toml::Table {
        let config: toml::Table =
            toml::from_str(&std::fs::read_to_string(native.join(".cargo/config.toml")).unwrap())
                .unwrap();
        config["patch"]["crates-io"].as_table().unwrap().clone()
    }

    #[test]
    fn sdk_patch_paths_join_components_under_the_bundled_source() {
        let (_dir, native, lock) = project(REGISTRY_DEPS);
        let root = bundled_source_root(1);
        assert_eq!(root, Path::new("../.dreamvm/source/dreamvm"));
        ensure_cargo_sdk_patch_config(&native, &root, &lock).unwrap();
        assert_eq!(
            patches(&native)["dreamvm"]["path"].as_str(),
            Some(
                root.join("crates")
                    .join("dreamvm")
                    .display()
                    .to_string()
                    .as_str()
            )
        );
        assert_eq!(
            std::fs::read_to_string(native.join("Cargo.lock")).unwrap(),
            "# lock\n"
        );
    }

    #[test]
    fn an_existing_patch_entry_and_the_config_comments_survive() {
        let (_dir, native, lock) = project(REGISTRY_DEPS);
        std::fs::create_dir_all(native.join(".cargo")).unwrap();
        let mine = "# my config\n[patch.crates-io]\ndreamvm = { path = \"/mine\", package = \"dreamvm\" }\n";
        std::fs::write(native.join(".cargo/config.toml"), mine).unwrap();
        ensure_cargo_sdk_patch_config(&native, &bundled_source_root(1), &lock).unwrap();
        assert_eq!(
            std::fs::read_to_string(native.join(".cargo/config.toml")).unwrap(),
            mine
        );
    }

    #[test]
    fn a_sibling_patch_is_added_beside_existing_config_text() {
        let (_dir, native, lock) = project(
            "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\n\
             [dependencies]\ndreamvm = \"=0.1.0-dev\"\nrustler = \"0.37\"\n",
        );
        std::fs::create_dir_all(native.join(".cargo")).unwrap();
        let mine = "# keep me\n[patch.crates-io]\ndreamvm = { path = \"/mine\" }\n";
        std::fs::write(native.join(".cargo/config.toml"), mine).unwrap();
        ensure_cargo_sdk_patch_config(&native, &bundled_source_root(1), &lock).unwrap();
        let text = std::fs::read_to_string(native.join(".cargo/config.toml")).unwrap();
        assert!(text.starts_with(mine), "{text}");
        let table = patches(&native);
        assert_eq!(table["dreamvm"]["path"].as_str(), Some("/mine"));
        assert!(table.contains_key("rustler"), "{text}");
    }

    #[test]
    fn an_sdk_dependency_by_path_needs_no_patch_but_still_gets_a_lock() {
        let (_dir, native, lock) = project(
            "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\n\
             [dependencies]\ndreamvm = { path = \"../.dreamvm/source/dreamvm/crates/dreamvm\" }\n",
        );
        ensure_cargo_sdk_patch_config(&native, &bundled_source_root(1), &lock).unwrap();
        assert!(!native.join(".cargo/config.toml").exists());
        assert!(native.join("Cargo.lock").is_file());
    }

    #[test]
    fn a_descriptive_mention_is_not_a_dependency() {
        let (_dir, native, lock) = project(
            "[package]\nname = \"rustler-notes\"\nversion = \"0.1.0\"\n\
             description = \"dreamvm-test helpers\"\n\
             [dependencies]\nrustler = \"0.37\"\n",
        );
        ensure_cargo_sdk_patch_config(&native, &bundled_source_root(1), &lock).unwrap();
        let table = patches(&native);
        assert_eq!(table.keys().collect::<Vec<_>>(), ["rustler"]);
    }

    #[test]
    fn workspace_members_beyond_three_levels_choose_the_patches() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let deep = root.join("crates/a/b/c/d");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/a/b/c/d\"]\n",
        )
        .unwrap();
        std::fs::write(
            deep.join("Cargo.toml"),
            "[package]\nname = \"deep\"\nversion = \"0.1.0\"\n\
             [dev-dependencies]\ndreamvm-test = \"=0.1.0-dev\"\n",
        )
        .unwrap();
        let unrelated = root.join("other");
        std::fs::create_dir_all(&unrelated).unwrap();
        std::fs::write(
            unrelated.join("Cargo.toml"),
            "[package]\nname = \"other\"\nversion = \"0.1.0\"\n[dependencies]\nrustler = \"1\"\n",
        )
        .unwrap();
        let lock = root.join("bundled.lock");
        std::fs::write(&lock, "").unwrap();
        ensure_cargo_sdk_patch_config(root, &bundled_source_root(0), &lock).unwrap();
        assert_eq!(patches(root).keys().collect::<Vec<_>>(), ["dreamvm-test"]);
    }

    #[test]
    fn a_missing_bundled_lock_is_an_error() {
        let (dir, native, _lock) = project(REGISTRY_DEPS);
        let error = ensure_cargo_sdk_patch_config(
            &native,
            &bundled_source_root(1),
            &dir.path().join("absent.lock"),
        )
        .unwrap_err();
        assert!(error.contains("absent.lock"), "{error}");
        assert!(!native.join("Cargo.lock").exists());
    }
}
