//! `dreamvm init`: Non-destructively initialize `dreamvm.toml` in an existing Mix, Phoenix, Gleam,
//! rebar3, or Cargo project directory, and ignore `/dreamvm.local.toml`, `/.dreamvm/`, and
//! `/build/` in `.gitignore`.
//!
//! When the directory holds a Cargo project and this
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
    DetectedProjectLayout, UnifiedConfigError, UnifiedDreamToml, detect_project_layout,
    init_dreamvm_toml_for_layout,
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

    /// Select a Cargo manifest relative to the project directory.
    #[arg(long, value_name = "FILE")]
    pub rust_manifest: Option<PathBuf>,

    /// Materialize `.dreamvm/source` and `.cargo/config.toml` for all discovered
    /// leaf Rust crates without overwriting an existing `dreamvm.toml`.
    #[arg(long = "sync-sdk")]
    pub sync_sdk: bool,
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

    let mut layout = detect_project_layout(&root);
    let dream_toml_path = root.join("dreamvm.toml");
    if args.sync_sdk {
        let mut manifests = layout.cargo_manifests;
        let result = (|| {
            if let Some(manifest) = args
                .rust_manifest
                .or(configured_cargo_manifest(&dream_toml_path)?)
            {
                manifests.retain(|candidate| root.join(candidate) != root.join(&manifest));
                manifests.insert(0, manifest);
            }
            if manifests.is_empty() || !crate::build_cmd::has_embedded_source() {
                return Err("no Cargo project found or no bundled DREAM source".to_owned());
            }
            materialize_sdk_patches_for_existing_cargo(&root, &manifests)
        })();
        if let Err(error) = result {
            eprintln!("dreamvm init --sync-sdk: {error}");
            return ExitCode::FAILURE;
        }
        println!("SDK patches synchronized for all discovered Rust crates.");
        return ExitCode::from(EXIT_SUCCESS);
    }

    if dream_toml_path.exists() && !args.force {
        return refuse_overwrite(&dream_toml_path);
    }
    let chosen = match choose_rust_manifest(&root, &layout, args.rust_manifest) {
        Ok(chosen) => chosen,
        Err(error) => {
            eprintln!("dreamvm init: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut sdk_manifests = layout.cargo_manifests.clone();
    if let Some(chosen) = chosen {
        if !sdk_manifests.contains(&chosen) {
            sdk_manifests.push(chosen.clone());
        }
        layout.cargo_manifests = vec![chosen];
    }
    let has_cargo = !sdk_manifests.is_empty();
    let sdk_prepared = has_cargo && crate::build_cmd::has_embedded_source();
    if sdk_prepared
        && let Err(error) = materialize_sdk_patches_for_existing_cargo(&root, &sdk_manifests)
    {
        eprintln!("dreamvm init: {error}");
        return ExitCode::FAILURE;
    }

    let dream_toml_path = match init_dreamvm_toml_for_layout(&root, &layout, args.force) {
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
    println!("  dreamvm dev      start the dev server with hot reload");
    println!("  dreamvm run      run the project");
    println!("  dreamvm test     run the project's tests");
    println!("  dreamvm build    write a self-contained executable to build/");
    ExitCode::from(EXIT_SUCCESS)
}

fn choose_rust_manifest(
    root: &Path,
    layout: &DetectedProjectLayout,
    explicit: Option<PathBuf>,
) -> Result<Option<PathBuf>, String> {
    if let Some(manifest) = explicit {
        if !root.join(&manifest).is_file() {
            return Err(format!(
                "Cargo manifest {} does not exist",
                root.join(&manifest).display()
            ));
        }
        return Ok(Some(manifest));
    }
    if layout.beam_kind.is_some() {
        // BEAM projects can discover and load several Rust libraries.
        return Ok(None);
    }
    for path in ["Cargo.toml", "native/Cargo.toml"] {
        let manifest = root.join(path);
        if !manifest.is_file() {
            continue;
        }
        let raw = std::fs::read_to_string(&manifest)
            .map_err(|error| format!("cannot read {}: {error}", manifest.display()))?;
        let document: toml::Table = toml::from_str(&raw)
            .map_err(|error| format!("cannot parse {}: {error}", manifest.display()))?;
        if document.contains_key("package") || !document.contains_key("workspace") {
            return Ok(Some(PathBuf::from(path)));
        }
        let dir = manifest.parent().unwrap_or(root);
        let manifest = std::path::absolute(&manifest)
            .map_err(|error| format!("cannot resolve Cargo manifest: {error}"))?;
        let workspace = cargo_metadata::MetadataCommand::new()
            .manifest_path(&manifest)
            .current_dir(dir)
            .no_deps()
            .exec()
            .map_err(|error| {
                format!(
                    "cannot read the Cargo workspace at {}: {error}",
                    manifest.display()
                )
            })?;
        let mut binaries: Vec<_> = workspace
            .workspace_packages()
            .into_iter()
            .filter(|package| package.targets.iter().any(cargo_metadata::Target::is_bin))
            .map(|package| {
                package
                    .manifest_path
                    .strip_prefix(&workspace.workspace_root)
                    .map_or_else(
                        |_| package.manifest_path.as_std_path().to_path_buf(),
                        |relative| {
                            Path::new(path)
                                .parent()
                                .unwrap_or(Path::new(""))
                                .join(relative.as_std_path())
                        },
                    )
            })
            .collect();
        binaries.sort();
        return match binaries.as_slice() {
            [] => Ok(Some(PathBuf::from(path))),
            [only] => Ok(Some(only.clone())),
            _ => Err(ambiguous_rust_manifests(&binaries)),
        };
    }
    match layout.cargo_manifests.as_slice() {
        [] => Ok(None),
        [only] => Ok(Some(only.clone())),
        many => Err(ambiguous_rust_manifests(many)),
    }
}

fn ambiguous_rust_manifests(manifests: &[PathBuf]) -> String {
    let names = manifests
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>();
    format!(
        "multiple Rust projects can run here ({}). Select one with `dreamvm init --rust-manifest PATH`",
        names.join(", ")
    )
}

fn configured_cargo_manifest(path: &Path) -> Result<Option<PathBuf>, String> {
    match std::fs::read_to_string(path) {
        Ok(raw) => UnifiedDreamToml::parse(&raw)
            .map(|config| config.rust.manifest)
            .map_err(|error| format!("{}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("cannot read {}: {error}", path.display())),
    }
}

/// Materialize `<project_root>/.dreamvm/source` and write `.cargo/config.toml` `[patch.crates-io]`
/// entries for the Cargo directories so `rust-analyzer`, `cargo check`,
/// `cargo clippy`, and `cargo test` work out of the box without running `dreamvm build` first.
///
/// Cargo is asked about every manifest first, so one it cannot read fails the command before
/// anything is written.
pub(crate) fn materialize_sdk_patches_for_existing_cargo(
    project_root: &Path,
    manifests: &[PathBuf],
) -> Result<(), String> {
    let mut plans = Vec::new();
    let project_root = project_root
        .canonicalize()
        .map_err(|error| format!("cannot open {}: {error}", project_root.display()))?;
    let mut seen = BTreeSet::new();
    for manifest in manifests {
        let manifest = project_root.join(manifest);
        if !manifest.is_file() {
            return Err(format!(
                "Cargo manifest {} does not exist",
                manifest.display()
            ));
        }
        let cargo_dir = manifest
            .parent()
            .expect("an absolute manifest path has a parent")
            .canonicalize()
            .map_err(|error| format!("cannot open {}: {error}", manifest.display()))?;
        if seen.insert(cargo_dir.clone()) {
            let source_root = cargo_dir.strip_prefix(&project_root).map_or_else(
                |_| project_root.join(bundled_source_root(0)),
                |relative| bundled_source_root(relative.components().count()),
            );
            plans.push((
                cargo_workspace_root(&cargo_dir)?,
                sdk_patches_needed(&cargo_dir)?,
                cargo_dir,
                source_root,
            ));
        }
    }

    crate::build_cmd::materialize_runtime_source(&project_root)?;
    ensure_gitignore_line(&project_root, "/.dreamvm/")?;
    for (lock_dir, wanted, cargo_dir, source_root) in plans {
        ensure_cargo_sdk_patch_config(
            &cargo_dir,
            &lock_dir,
            &source_root,
            &project_root.join(".dreamvm/source/dreamvm/Cargo.lock"),
            &wanted,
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
pub(crate) const SDK_CRATES: [(&str, &str); 3] = [
    ("dreamvm", "dreamvm"),
    ("dreamvm-test", "dreamvm-test"),
    ("rustler", "dreamvm-rustler-shim"),
];

/// Adds `[patch.crates-io]` entries for `wanted` to `<cargo_dir>/.cargo/config.toml`, pointing at
/// `<source_root>/crates/...`, and seeds `Cargo.lock` in `workspace_root` from `bundled_lock` when
/// the Cargo workspace that contains `cargo_dir` has none. A member directory seeds the workspace
/// root's lock, where Cargo reads and writes it, never a lock of its own. The caller names the
/// root (see `cargo_workspace_root`, or the directory itself when its manifest declares a
/// standalone `[workspace]`), so nothing here depends on Cargo running.
///
/// An entry the config already has is the project's and is left as written. The config is edited
/// in place, so its comments and layout survive, and replaced in one rename. A lock another writer
/// publishes first is kept.
pub(crate) fn ensure_cargo_sdk_patch_config(
    cargo_dir: &Path,
    workspace_root: &Path,
    source_root: &Path,
    bundled_lock: &Path,
    wanted: &[(&str, &str)],
) -> Result<(), String> {
    if !wanted.is_empty() {
        write_patch_entries(cargo_dir, source_root, wanted)?;
    }

    let lock_path = workspace_root.join("Cargo.lock");
    if !lock_path.exists() {
        let mut seed = tempfile::NamedTempFile::new_in(workspace_root)
            .map_err(|e| format!("cannot stage {}: {e}", lock_path.display()))?;
        let bundled = std::fs::read(bundled_lock)
            .map_err(|e| format!("cannot read {}: {e}", bundled_lock.display()))?;
        seed.write_all(&bundled)
            .map_err(|e| format!("cannot stage {}: {e}", lock_path.display()))?;
        match seed.persist_noclobber(&lock_path) {
            Ok(_) => {}
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {}
            // The filesystem cannot link the staged file into place. Creating the lock
            // exclusively still never replaces one a concurrent writer published, and a
            // failed write is removed so no partial lock stays behind.
            Err(_) => {
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&lock_path)
                {
                    Ok(mut file) => {
                        if let Err(e) = file.write_all(&bundled).and_then(|()| file.sync_all()) {
                            drop(file);
                            let _ = std::fs::remove_file(&lock_path);
                            return Err(format!("cannot write {}: {e}", lock_path.display()));
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(format!("cannot write {}: {e}", lock_path.display())),
                }
            }
        }
    }
    Ok(())
}

/// The root of the Cargo workspace that contains `cargo_dir`, where Cargo keeps the shared
/// `Cargo.lock`. Cargo reports it, so `[workspace]` members, `package.workspace` keys and
/// ancestor lookup resolve as they do for `cargo build`.
fn cargo_workspace_root(cargo_dir: &Path) -> Result<PathBuf, String> {
    let cargo_dir = std::path::absolute(cargo_dir)
        .map_err(|e| format!("cannot resolve {}: {e}", cargo_dir.display()))?;
    let manifest = cargo_dir.join("Cargo.toml");
    cargo_metadata::MetadataCommand::new()
        .manifest_path(&manifest)
        .current_dir(&cargo_dir)
        .no_deps()
        .exec()
        .map(|metadata| metadata.workspace_root.into_std_path_buf())
        .map_err(|e| {
            format!(
                "cannot locate the Cargo workspace root of {}: {e}",
                manifest.display()
            )
        })
}

fn write_patch_entries(
    cargo_dir: &Path,
    source_root: &Path,
    wanted: &[(&str, &str)],
) -> Result<(), String> {
    use toml_edit::{DocumentMut, InlineTable, Item, Table, Value};

    let dot_cargo = cargo_dir.join(".cargo");
    let legacy = dot_cargo.join("config");
    if legacy.is_file() {
        eprintln!(
            "dreamvm init: warning: {} takes precedence over config.toml, so the SDK patches \
             below will not apply until its settings move to config.toml",
            legacy.display()
        );
    }
    std::fs::create_dir_all(&dot_cargo)
        .map_err(|e| format!("cannot create {}: {e}", dot_cargo.display()))?;
    let config_path = dot_cargo.join("config.toml");

    let existing = match std::fs::read_to_string(&config_path) {
        Ok(raw) => Some(raw),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("cannot read {}: {e}", config_path.display())),
    };
    let mut doc: DocumentMut = existing
        .as_deref()
        .unwrap_or_default()
        .parse()
        .map_err(|e| format!("cannot parse {}: {e}", config_path.display()))?;

    let not_table =
        |what: &str| format!("`{what}` in {} must be a TOML table", config_path.display());
    // A table can be written as a `[header]` or inline; a child is added in the form its parent
    // already uses, so the result stays valid TOML.
    let mut changed = false;
    for (crate_name, subdir) in wanted {
        let path = source_root
            .join("crates")
            .join(subdir)
            .display()
            .to_string();
        let patch = doc
            .as_item_mut()
            .as_table_like_mut()
            .expect("a document is a table")
            .entry("patch")
            .or_insert_with(|| {
                let mut table = Table::new();
                table.set_implicit(true);
                Item::Table(table)
            });
        let patch_inline = matches!(patch, Item::Value(_));
        let patch_like = patch
            .as_table_like_mut()
            .ok_or_else(|| not_table("patch"))?;
        let crates_io = patch_like.entry("crates-io").or_insert_with(|| {
            if patch_inline {
                Item::Value(Value::InlineTable(InlineTable::new()))
            } else {
                let mut table = Table::new();
                table.set_implicit(true);
                Item::Table(table)
            }
        });
        let inline = matches!(crates_io, Item::Value(_));
        let entries = crates_io
            .as_table_like_mut()
            .ok_or_else(|| not_table("patch.crates-io"))?;
        if entries.contains_key(crate_name) {
            continue;
        }
        let entry = if inline {
            let mut spec = InlineTable::new();
            spec.insert("path", Value::from(path));
            Item::Value(Value::InlineTable(spec))
        } else {
            let mut spec = Table::new();
            spec.insert("path", toml_edit::value(path));
            spec.decor_mut().set_prefix("\n");
            Item::Table(spec)
        };
        entries.insert(crate_name, entry);
        changed = true;
    }
    if !changed {
        return Ok(());
    }

    let mut text = doc.to_string();
    if existing.is_none() {
        text.insert_str(
            0,
            "# Managed by `dreamvm` so `cargo check` and `rust-analyzer` resolve unpublished DREAM SDK crates.\n",
        );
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

/// The SDK crates whose registry dependency needs a patch: those any member of the Cargo
/// workspace at `cargo_dir` depends on from the registry, or `dreamvm` alone when no member
/// depends on an SDK crate yet. A crate taken by `path` or `git` needs none. Cargo itself reports
/// the members and their dependencies, so globs, implicit path members and every dependency
/// spelling are read as Cargo reads them. Cargo runs in `cargo_dir`, so the workspace's own
/// `.cargo/config.toml` (a private registry, for example) applies.
fn sdk_patches_needed(cargo_dir: &Path) -> Result<Vec<(&'static str, &'static str)>, String> {
    let cargo_dir = std::path::absolute(cargo_dir)
        .map_err(|e| format!("cannot resolve {}: {e}", cargo_dir.display()))?;
    let manifest = cargo_dir.join("Cargo.toml");
    let metadata = cargo_metadata::MetadataCommand::new()
        .manifest_path(&manifest)
        .current_dir(&cargo_dir)
        .no_deps()
        .exec()
        .map_err(|e| {
            format!(
                "cannot read the Cargo workspace at {}: {e}",
                manifest.display()
            )
        })?;
    let mut any_sdk = false;
    let mut by_registry = BTreeSet::new();
    for dependency in metadata.packages.iter().flat_map(|p| &p.dependencies) {
        let Some((name, _)) = SDK_CRATES.iter().find(|(name, _)| *name == dependency.name) else {
            continue;
        };
        any_sdk = true;
        let registry = dependency
            .source
            .as_ref()
            .is_some_and(|s| s.repr.starts_with("registry+") || s.repr.starts_with("sparse+"));
        if registry {
            by_registry.insert(*name);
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

/// Makes sure `.gitignore` ignores the project-root directory `entry` (written `/name/`).
///
/// The directory counts as ignored when the last `.gitignore` line that matches it is not a `!`
/// negation, because the last matching rule decides. Lines match as `gitignore(5)` describes
/// for a one-component path at the root: wildcards, character classes and escapes work, and
/// leading spaces are part of the pattern. Otherwise `entry` is appended, which also overrides
/// an earlier negation.
pub(crate) fn ensure_gitignore_line(project_root: &Path, entry: &str) -> Result<(), String> {
    let gitignore_path = project_root.join(".gitignore");
    let existing = if gitignore_path.exists() {
        std::fs::read_to_string(&gitignore_path)
            .map_err(|e| format!("cannot read {}: {e}", gitignore_path.display()))?
    } else {
        String::new()
    };
    let name = entry.trim_matches('/');
    if !gitignore_ignores_root_dir(&existing, name) {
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

/// Whether the `.gitignore` text `rules` ignores the directory `name` at the project root.
fn gitignore_ignores_root_dir(rules: &str, name: &str) -> bool {
    let name: Vec<char> = name.chars().collect();
    rules
        .lines()
        .filter_map(|line| {
            let line = strip_unescaped_trailing_spaces(line);
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (negated, pattern) = line
                .strip_prefix('!')
                .map_or((false, line), |pattern| (true, pattern));
            root_dir_matches(pattern, &name).then_some(negated)
        })
        .next_back()
        .is_some_and(|negated| !negated)
}

/// `line` without the trailing spaces `gitignore(5)` ignores; a space after a backslash stays.
fn strip_unescaped_trailing_spaces(line: &str) -> &str {
    let mut end = line.len();
    while line[..end].ends_with(' ') {
        let backslashes = line[..end - 1]
            .bytes()
            .rev()
            .take_while(|&byte| byte == b'\\')
            .count();
        if backslashes % 2 == 1 {
            break;
        }
        end -= 1;
    }
    &line[..end]
}

/// Whether the rule `pattern` (without `!`) matches the root directory `name`: a trailing slash
/// only restricts a rule to directories, a leading `/` or `**/` leaves a single component, and
/// any other slash names a path with more components than a root directory has.
fn root_dir_matches(pattern: &str, name: &[char]) -> bool {
    let pattern = pattern.trim_end_matches('/');
    let pattern = pattern
        .strip_prefix("**/")
        .or_else(|| pattern.strip_prefix('/'))
        .unwrap_or(pattern);
    let pattern: Vec<char> = pattern.chars().collect();
    let mut escaped = false;
    for &ch in &pattern {
        if ch == '/' && !escaped {
            return false;
        }
        escaped = ch == '\\' && !escaped;
    }
    glob_matches(&pattern, name)
}

/// `gitignore(5)` wildcards within one path component: `*` any run, `?` any character,
/// `[...]` a class (`!` or `^` negates, `a-z` ranges), and `\` takes the next character
/// literally.
fn glob_matches(pattern: &[char], text: &[char]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some(('*', rest)) => (0..=text.len()).any(|skip| glob_matches(rest, &text[skip..])),
        Some(('?', rest)) => text
            .split_first()
            .is_some_and(|(_, tail)| glob_matches(rest, tail)),
        Some(('\\', rest)) => match (rest.split_first(), text.split_first()) {
            (Some((literal, rest)), Some((ch, tail))) => literal == ch && glob_matches(rest, tail),
            _ => false,
        },
        Some(('[', rest)) => {
            let Some((&ch, tail)) = text.split_first() else {
                return false;
            };
            match char_class(rest, ch) {
                Some((matched, after)) => matched && glob_matches(after, tail),
                // No closing bracket: the `[` is an ordinary character.
                None => ch == '[' && glob_matches(rest, tail),
            }
        }
        Some((literal, rest)) => text
            .split_first()
            .is_some_and(|(ch, tail)| ch == literal && glob_matches(rest, tail)),
    }
}

/// Whether `ch` is in the class whose body starts `class` (just after `[`), and the pattern
/// after its closing `]`; `None` when the class never closes.
fn char_class(class: &[char], ch: char) -> Option<(bool, &[char])> {
    let (negated, mut rest) = match class.first() {
        Some('!' | '^') => (true, &class[1..]),
        _ => (false, class),
    };
    let mut matched = false;
    let mut first = true;
    loop {
        let (&open, tail) = rest.split_first()?;
        if open == ']' && !first {
            return Some((matched != negated, tail));
        }
        first = false;
        let (low, tail) = if open == '\\' {
            tail.split_first().map(|(&c, t)| (c, t))?
        } else {
            (open, tail)
        };
        rest = tail;
        let high = match rest {
            ['-', high, ..] if *high != ']' => {
                let high = *high;
                rest = &rest[2..];
                high
            }
            _ => low,
        };
        matched |= (low..=high).contains(&ch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DREAMVM: [(&str, &str); 1] = [SDK_CRATES[0]];

    fn project(manifest: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let native = dir.path().join("native");
        std::fs::create_dir_all(native.join("src")).unwrap();
        std::fs::write(native.join("src/lib.rs"), "").unwrap();
        std::fs::write(native.join("Cargo.toml"), manifest).unwrap();
        let lock = dir.path().join("bundled.lock");
        std::fs::write(&lock, "# lock\n").unwrap();
        (dir, native, lock)
    }

    fn package(deps: &str) -> String {
        format!("[workspace]\n[package]\nname = \"leaf\"\nversion = \"0.1.0\"\n{deps}")
    }

    fn config(native: &Path) -> String {
        std::fs::read_to_string(native.join(".cargo/config.toml")).unwrap()
    }

    fn patches(native: &Path) -> toml::Table {
        let table: toml::Table = toml::from_str(&config(native)).unwrap();
        table["patch"]["crates-io"].as_table().unwrap().clone()
    }

    fn wanted_for(manifest: &str) -> Vec<&'static str> {
        let (_dir, native, _lock) = project(manifest);
        sdk_patches_needed(&native)
            .unwrap()
            .into_iter()
            .map(|(name, _)| name)
            .collect()
    }

    #[test]
    fn init_cmd_selects_a_workspace_binary_and_names_ambiguous_members() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(
            root.join("Cargo.toml"),
            r#"[workspace]
resolver = "3"
members = ["native/*", "crates/*"]
"#,
        )
        .unwrap();
        for (dir, name, file) in [
            ("native/adapter", "adapter", "lib.rs"),
            ("crates/server", "server", "main.rs"),
        ] {
            let member = root.join(dir);
            std::fs::create_dir_all(member.join("src")).unwrap();
            std::fs::write(
                member.join("Cargo.toml"),
                format!(
                    r#"[package]
name = "{name}"
version = "0.1.0"
edition = "2024"
"#
                ),
            )
            .unwrap();
            std::fs::write(member.join("src").join(file), "").unwrap();
        }
        let layout = detect_project_layout(root);
        assert_eq!(
            choose_rust_manifest(root, &layout, None).unwrap(),
            Some(PathBuf::from("crates/server/Cargo.toml")),
        );
        std::fs::write(root.join("native/adapter/src/main.rs"), "").unwrap();
        let error = choose_rust_manifest(root, &layout, None).unwrap_err();
        assert!(error.contains("native/adapter/Cargo.toml"), "{error}");
        assert!(error.contains("crates/server/Cargo.toml"), "{error}");
        assert!(error.contains("--rust-manifest"), "{error}");
    }

    #[test]
    fn sdk_patch_paths_join_components_under_the_bundled_source() {
        let (_dir, native, lock) = project(&package("[dependencies]\ndreamvm = \"=0.1.0-dev\"\n"));
        let root = bundled_source_root(1);
        assert_eq!(root, Path::new("../.dreamvm/source/dreamvm"));
        ensure_cargo_sdk_patch_config(&native, &native, &root, &lock, &DREAMVM).unwrap();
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
        let (_dir, native, lock) = project(&package(""));
        std::fs::create_dir_all(native.join(".cargo")).unwrap();
        let mine = "# my config\n[patch.crates-io]\ndreamvm = { path = \"/mine\" }\n";
        std::fs::write(native.join(".cargo/config.toml"), mine).unwrap();
        ensure_cargo_sdk_patch_config(&native, &native, &bundled_source_root(1), &lock, &DREAMVM)
            .unwrap();
        assert_eq!(config(&native), mine);
    }

    #[test]
    fn a_sibling_patch_is_added_beside_existing_config_text() {
        let (_dir, native, lock) = project(&package(""));
        std::fs::create_dir_all(native.join(".cargo")).unwrap();
        let mine = "# keep me\n[patch.crates-io]\ndreamvm = { path = \"/mine\" }\n";
        std::fs::write(native.join(".cargo/config.toml"), mine).unwrap();
        ensure_cargo_sdk_patch_config(
            &native,
            &native,
            &bundled_source_root(1),
            &lock,
            &SDK_CRATES,
        )
        .unwrap();
        assert!(config(&native).starts_with(mine), "{}", config(&native));
        let table = patches(&native);
        assert_eq!(table["dreamvm"]["path"].as_str(), Some("/mine"));
        assert!(table.contains_key("rustler"));
    }

    #[test]
    fn an_inline_patch_table_stays_valid_toml() {
        for existing in [
            "patch = { crates-io = {} }\n",
            "patch = {}\n",
            "[patch]\ncrates-io = { other = { path = \"/o\" } }\n",
            "[patch.crates-io]\n",
        ] {
            let (_dir, native, lock) = project(&package(""));
            std::fs::create_dir_all(native.join(".cargo")).unwrap();
            std::fs::write(native.join(".cargo/config.toml"), existing).unwrap();
            ensure_cargo_sdk_patch_config(
                &native,
                &native,
                &bundled_source_root(1),
                &lock,
                &DREAMVM,
            )
            .unwrap_or_else(|e| panic!("{existing:?}: {e}"));
            assert!(
                patches(&native)["dreamvm"]["path"].as_str().is_some(),
                "{existing:?} -> {}",
                config(&native)
            );
        }
    }

    #[test]
    fn a_patch_that_is_not_a_table_is_an_error_and_leaves_the_config_alone() {
        let (_dir, native, lock) = project(&package(""));
        std::fs::create_dir_all(native.join(".cargo")).unwrap();
        std::fs::write(native.join(".cargo/config.toml"), "patch = 1\n").unwrap();
        let error = ensure_cargo_sdk_patch_config(
            &native,
            &native,
            &bundled_source_root(1),
            &lock,
            &DREAMVM,
        )
        .unwrap_err();
        assert!(error.contains("`patch`"), "{error}");
        assert_eq!(config(&native), "patch = 1\n");
    }

    #[test]
    fn a_lock_another_writer_published_is_kept() {
        let (_dir, native, lock) = project(&package(""));
        std::fs::write(native.join("Cargo.lock"), "# theirs\n").unwrap();
        ensure_cargo_sdk_patch_config(&native, &native, &bundled_source_root(1), &lock, &[])
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(native.join("Cargo.lock")).unwrap(),
            "# theirs\n"
        );
    }

    #[test]
    fn a_missing_bundled_lock_is_an_error() {
        let (dir, native, _lock) = project(&package(""));
        let error = ensure_cargo_sdk_patch_config(
            &native,
            &native,
            &bundled_source_root(1),
            &dir.path().join("absent.lock"),
            &[],
        )
        .unwrap_err();
        assert!(error.contains("absent.lock"), "{error}");
        assert!(!native.join("Cargo.lock").exists());
    }

    #[test]
    fn an_sdk_dependency_by_path_needs_no_patch() {
        let (dir, native, _lock) = project(&package(
            "[dependencies]\ndreamvm = { path = \"../.dreamvm/source/dreamvm/crates/dreamvm\" }\n",
        ));
        let sdk = dir.path().join(".dreamvm/source/dreamvm/crates/dreamvm");
        std::fs::create_dir_all(sdk.join("src")).unwrap();
        std::fs::write(sdk.join("src/lib.rs"), "").unwrap();
        std::fs::write(
            sdk.join("Cargo.toml"),
            "[package]\nname = \"dreamvm\"\nversion = \"0.1.0-dev\"\n",
        )
        .unwrap();
        let wanted = sdk_patches_needed(&native).unwrap();
        assert!(wanted.is_empty(), "{wanted:?}");
    }

    #[test]
    fn a_descriptive_mention_is_not_a_dependency() {
        let wanted = wanted_for(&package(
            "description = \"dreamvm-test helpers\"\n[dependencies]\nrustler = \"0.37\"\n",
        ));
        assert_eq!(wanted, ["rustler"]);
    }

    #[test]
    fn the_2021_dev_dependencies_spelling_and_renames_are_read() {
        let wanted = wanted_for(&package(
            "[dev_dependencies]\ndreamvm-test = \"=0.1.0-dev\"\n\
             [dependencies]\nsdk = { package = \"dreamvm\", version = \"=0.1.0-dev\" }\n",
        ));
        assert_eq!(wanted, ["dreamvm", "dreamvm-test"]);
    }

    /// Cargo reads the workspace's own `.cargo/config.toml`, wherever `dreamvm`
    /// runs, so a dependency from a registry only it defines resolves.
    #[test]
    fn a_registry_defined_in_the_workspace_config_is_read() {
        let (_dir, native, _lock) = project(&package(
            "[dependencies]\ndreamvm = \"=0.1.0-dev\"\n\
             helper = { version = \"1\", registry = \"private\" }\n",
        ));
        std::fs::create_dir_all(native.join(".cargo")).unwrap();
        std::fs::write(
            native.join(".cargo/config.toml"),
            "[registries.private]\nindex = \"sparse+https://registry.invalid/index/\"\n",
        )
        .unwrap();
        assert_ne!(std::env::current_dir().unwrap(), native);
        let wanted = sdk_patches_needed(&native).unwrap();
        assert_eq!(wanted, [SDK_CRATES[0]]);
    }

    #[test]
    fn no_sdk_dependency_yet_patches_dreamvm_alone() {
        assert_eq!(wanted_for(&package("")), ["dreamvm"]);
    }

    #[test]
    fn globbed_and_implicit_path_members_are_workspace_members() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let member = |path: &str, deps: &str| {
            let dir = root.join(path);
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::write(dir.join("src/lib.rs"), "").unwrap();
            let name = path.replace('/', "_");
            std::fs::write(
                dir.join("Cargo.toml"),
                format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n{deps}"),
            )
            .unwrap();
        };
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"members/sdk-*\", \"crates/a/b/c/d\"]\n\
             [package]\nname = \"top\"\nversion = \"0.1.0\"\n\
             [dependencies]\nimplicit = { path = \"implicit\" }\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "").unwrap();
        member("members/sdk-one", "[dependencies]\nrustler = \"0.37\"\n");
        member(
            "crates/a/b/c/d",
            "[dev-dependencies]\ndreamvm-test = \"=0.1.0-dev\"\n",
        );
        member(
            "implicit",
            "[dependencies]\ndreamvm-liveview = \"=0.1.0-dev\"\n",
        );
        member("unrelated", "[dependencies]\ndreamvm = \"=0.1.0-dev\"\n");
        let names: Vec<_> = sdk_patches_needed(root)
            .unwrap()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, ["dreamvm-test", "rustler"]);
    }

    #[test]
    fn a_legacy_cargo_config_does_not_stop_the_new_one_being_written() {
        let (_dir, native, lock) = project(&package(""));
        std::fs::create_dir_all(native.join(".cargo")).unwrap();
        std::fs::write(native.join(".cargo/config"), "").unwrap();
        ensure_cargo_sdk_patch_config(&native, &native, &bundled_source_root(1), &lock, &DREAMVM)
            .unwrap();
        assert!(patches(&native).contains_key("dreamvm"));
    }

    #[test]
    fn a_member_manifest_seeds_the_workspace_root_lock_only() {
        let dir = tempfile::tempdir().unwrap();
        let native = dir.path().join("native");
        std::fs::create_dir_all(native.join("src")).unwrap();
        std::fs::write(native.join("src/lib.rs"), "").unwrap();
        std::fs::write(
            native.join("Cargo.toml"),
            "[package]\nname = \"member\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[workspace]\nmembers = [\"native\"]\n",
        )
        .unwrap();
        let lock = dir.path().join("bundled.lock");
        std::fs::write(&lock, "# lock\n").unwrap();

        let root = cargo_workspace_root(&native).unwrap();
        ensure_cargo_sdk_patch_config(&native, &root, &bundled_source_root(1), &lock, &DREAMVM)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("Cargo.lock")).unwrap(),
            "# lock\n"
        );
        assert!(
            !native.join("Cargo.lock").exists(),
            "Cargo never reads a member's own lock"
        );
    }

    #[test]
    fn gitignore_lines_are_judged_by_the_rule_that_wins() {
        let ignored = |existing: &str| {
            let dir = tempfile::tempdir().unwrap();
            if !existing.is_empty() {
                std::fs::write(dir.path().join(".gitignore"), existing).unwrap();
            }
            ensure_gitignore_line(dir.path(), "/.dreamvm/").unwrap();
            std::fs::read_to_string(dir.path().join(".gitignore")).unwrap()
        };
        // An existing ignore of the root directory is left alone, in any spelling.
        for existing in ["/.dreamvm/\n", "/.dreamvm\n", ".dreamvm/\n", ".dreamvm\n"] {
            assert_eq!(ignored(existing), existing);
        }
        // A later negation of the directory leaves it tracked, so the rule is added again.
        assert_eq!(
            ignored("/.dreamvm/\n!/.dreamvm/\n"),
            "/.dreamvm/\n!/.dreamvm/\n/.dreamvm/\n"
        );
        // A negation followed by a fresh ignore is already effective.
        assert_eq!(
            ignored("!.dreamvm/\n.dreamvm/\n"),
            "!.dreamvm/\n.dreamvm/\n"
        );
        // Comments and nested paths are not the root directory.
        assert_eq!(ignored("# /.dreamvm/\n"), "# /.dreamvm/\n/.dreamvm/\n");
        assert_eq!(ignored("docs/.dreamvm/\n"), "docs/.dreamvm/\n/.dreamvm/\n");
        assert_eq!(ignored(""), "/.dreamvm/\n");
    }

    #[test]
    fn gitignore_wildcards_escapes_and_spaces_follow_git() {
        let ignores = |rules: &str| gitignore_ignores_root_dir(rules, ".dreamvm");
        // A wildcard negation later in the file un-ignores the directory.
        assert!(!ignores("/.dreamvm/\n!/.dream*/\n"));
        assert!(ignores("/.dreamvm/\n!/.dream*/\n/.dreamvm/\n"));
        // Wildcards and classes ignore it too, and `**/` leaves a single component.
        for rule in [
            ".dream*",
            "/.dream?m",
            ".d[a-z]eamvm/",
            ".dr[!x]amvm",
            "**/.dreamvm",
            ".*",
        ] {
            assert!(ignores(rule), "{rule}");
        }
        for rule in [
            ".dream",
            ".dreamvm/*",
            "dreamvm",
            "[xyz]dreamvm",
            "a/**/.dreamvm",
            "\\.dreamvm2",
        ] {
            assert!(!ignores(rule), "{rule}");
        }
        // Leading spaces belong to the pattern, so these name another file; trailing spaces do
        // not, unless escaped.
        assert!(!ignores(" /.dreamvm/\n"));
        assert!(!ignores("  .dreamvm\n"));
        assert!(ignores("/.dreamvm/   \r\n"));
        assert!(!ignores("/.dreamvm\\ \n"));
        // An escaped `#` or `!` is a pattern, not a comment or negation.
        assert!(!ignores("\\#.dreamvm\n"));
        assert!(ignores(".dreamvm\n\\!.dreamvm\n"));
    }

    #[test]
    #[cfg(feature = "embedded-source")]
    fn sync_sdk_patches_explicit_and_conventional_manifests_without_rewriting_dream_toml() {
        let root = tempfile::tempdir().unwrap();
        let manifest = "[rust]\nmanifest = \"custom/callback/Cargo.toml\"\n# keep this comment\n";
        std::fs::write(root.path().join("dreamvm.toml"), manifest).unwrap();
        for (dir, name) in [
            ("custom/callback", "callback"),
            ("native/my_nif", "my-nif"),
            ("crates/service", "service"),
        ] {
            let cargo_dir = root.path().join(dir);
            std::fs::create_dir_all(cargo_dir.join("src")).unwrap();
            std::fs::write(cargo_dir.join("src/lib.rs"), "").unwrap();
            std::fs::write(
                cargo_dir.join("Cargo.toml"),
                format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"),
            )
            .unwrap();
        }

        for _ in 0..2 {
            assert_eq!(
                run(InitArgs {
                    path: Some(root.path().to_path_buf()),
                    force: true,
                    rust_manifest: None,
                    sync_sdk: true,
                }),
                ExitCode::SUCCESS
            );
            assert_eq!(
                std::fs::read_to_string(root.path().join("dreamvm.toml")).unwrap(),
                manifest
            );
            for dir in ["custom/callback", "native/my_nif", "crates/service"] {
                assert_eq!(
                    patches(&root.path().join(dir))["dreamvm"]["path"].as_str(),
                    Some("../../.dreamvm/source/dreamvm/crates/dreamvm")
                );
            }
        }
    }

    #[test]
    fn an_unreadable_workspace_fails_init_before_anything_is_written() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("native/src")).unwrap();
        std::fs::write(dir.path().join("native/src/lib.rs"), "").unwrap();
        std::fs::write(dir.path().join("native/Cargo.toml"), "[package\n").unwrap();
        let manifests = [PathBuf::from("native/Cargo.toml")];
        let error = materialize_sdk_patches_for_existing_cargo(dir.path(), &manifests).unwrap_err();
        assert!(error.contains("native"), "{error}");
        let mut entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        entries.sort();
        assert_eq!(entries, ["native"], "no source tree, ignore file or config");
        assert!(!dir.path().join("native/.cargo").exists());
    }

    #[test]
    fn a_named_workspace_root_needs_no_cargo_and_leaves_only_the_lock_behind() {
        // Cargo could not read this manifest, so any attempt to ask it fails.
        let (_dir, native, lock) = project("[workspace]\n[package\n");
        assert!(cargo_workspace_root(&native).is_err());

        ensure_cargo_sdk_patch_config(&native, &native, &bundled_source_root(1), &lock, &DREAMVM)
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(native.join("Cargo.lock")).unwrap(),
            "# lock\n"
        );
        let mut names: Vec<_> = std::fs::read_dir(&native)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, [".cargo", "Cargo.lock", "Cargo.toml", "src"]);
    }
}
