//! `dreamvm init`: Non-destructively initialize `dreamvm.toml` in an existing Mix, Phoenix, Gleam,
//! rebar3, or Cargo project directory, materialize `.cargo/config.toml` SDK `[patch]` entries so
//! `rust-analyzer` and `cargo check` work immediately, and ignore `/dreamvm.local.toml`,
//! `/.dreamvm/`, and `/build/` in `.gitignore`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Args;
use dreamvm_host_runtime::config::unified::{
    UnifiedConfigError, detect_project_layout, init_dreamvm_toml_in_dir,
};

use crate::{EXIT_SUCCESS, EXIT_USAGE};

/// Command-line arguments for `dreamvm init`.
#[derive(Debug, Args)]
pub struct InitArgs {
    /// Existing project directory to initialize (defaults to current working directory).
    #[arg(value_name = "PATH")]
    pub path: Option<PathBuf>,

    /// Accept auto-detected project defaults without interactive prompts.
    #[arg(short = 'y', long = "yes")]
    pub yes: bool,

    /// Overwrite an existing `dreamvm.toml`.
    #[arg(long)]
    pub force: bool,
}

/// Entrypoint for `dreamvm init`.
pub fn run(args: InitArgs) -> ExitCode {
    let _ = args.yes;
    let root = args.path.unwrap_or_else(|| PathBuf::from("."));
    if !root.is_dir() {
        eprintln!("dreamvm init: directory not found: {}", root.display());
        return ExitCode::from(EXIT_USAGE);
    }

    let layout = detect_project_layout(&root);
    let dream_toml_path = match init_dreamvm_toml_in_dir(&root, args.force) {
        Ok(path) => path,
        Err(UnifiedConfigError::AlreadyExists(path)) => {
            eprintln!(
                "dreamvm init: {} already exists (pass --force to overwrite)",
                path.display()
            );
            return ExitCode::FAILURE;
        }
        Err(error) => {
            eprintln!("dreamvm init: {error}");
            return ExitCode::FAILURE;
        }
    };

    if (layout.has_native_cargo || layout.has_root_cargo)
        && crate::build_cmd::has_embedded_source()
        && let Err(error) = materialize_sdk_patches_for_existing_cargo(&root, &layout)
    {
        eprintln!("dreamvm init: {error}");
        return ExitCode::FAILURE;
    }

    for entry in ["/dreamvm.local.toml", "/.dreamvm/", "/build/"] {
        if let Err(error) = ensure_gitignore_line(&root, entry) {
            eprintln!("dreamvm init: {error}");
            return ExitCode::FAILURE;
        }
    }

    println!(
        "Initialized unified `dreamvm.toml` for `{}` (runtime = `{}`) at {}",
        layout.name,
        layout.runtime.as_str(),
        dream_toml_path.display()
    );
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
    layout: &dreamvm_host_runtime::config::unified::DetectedProjectLayout,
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

/// Writes or merges `[patch.crates-io]` entries in `<cargo_dir>/.cargo/config.toml` pointing to
/// `<source_root>/crates/...` and seeds `Cargo.lock` when absent.
pub(crate) fn ensure_cargo_sdk_patch_config(
    cargo_dir: &Path,
    source_root: &Path,
    bundled_lock: &Path,
) -> Result<(), String> {
    let manifest_path = cargo_dir.join("Cargo.toml");
    let manifest_text = std::fs::read_to_string(&manifest_path).unwrap_or_default();
    if manifest_text.contains(".dreamvm/source/dreamvm/crates/") {
        return Ok(());
    }

    let dot_cargo = cargo_dir.join(".cargo");
    std::fs::create_dir_all(&dot_cargo)
        .map_err(|e| format!("cannot create {}: {e}", dot_cargo.display()))?;
    let config_path = dot_cargo.join("config.toml");

    let mut doc: toml::Table = if config_path.is_file() {
        let raw = std::fs::read_to_string(&config_path)
            .map_err(|e| format!("cannot read {}: {e}", config_path.display()))?;
        toml::from_str(&raw).map_err(|e| format!("cannot parse {}: {e}", config_path.display()))?
    } else {
        toml::Table::new()
    };

    let patch_entry = doc
        .entry("patch")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    let patch_table = patch_entry
        .as_table_mut()
        .ok_or_else(|| format!("`patch` in {} must be a TOML table", config_path.display()))?;
    let crates_io_entry = patch_table
        .entry("crates-io")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    let crates_io = crates_io_entry.as_table_mut().ok_or_else(|| {
        format!(
            "`patch.crates-io` in {} must be a TOML table",
            config_path.display()
        )
    })?;

    let wanted = select_sdk_patches_for_workspace(cargo_dir);
    for (crate_name, subdir) in wanted {
        let mut spec = toml::Table::new();
        spec.insert(
            "path".to_owned(),
            toml::Value::String(
                source_root
                    .join("crates")
                    .join(subdir)
                    .display()
                    .to_string(),
            ),
        );
        crates_io.insert(crate_name.to_owned(), toml::Value::Table(spec));
    }

    let rendered = toml::to_string_pretty(&doc)
        .map_err(|e| format!("cannot serialize {}: {e}", config_path.display()))?;
    let header = "# Managed by `dreamvm` so `cargo check` and `rust-analyzer` resolve unpublished DREAM SDK crates.\n";
    std::fs::write(&config_path, format!("{header}{rendered}"))
        .map_err(|e| format!("cannot write {}: {e}", config_path.display()))?;

    let lock_path = cargo_dir.join("Cargo.lock");
    if !lock_path.exists() && bundled_lock.is_file() {
        let _ = std::fs::copy(bundled_lock, &lock_path);
    }
    Ok(())
}

fn select_sdk_patches_for_workspace(cargo_dir: &Path) -> Vec<(&'static str, &'static str)> {
    const ALL_SDK_CRATES: [(&str, &str); 4] = [
        ("dreamvm", "dreamvm"),
        ("dreamvm-liveview", "dreamvm-liveview"),
        ("dreamvm-test", "dreamvm-test"),
        ("rustler", "dreamvm-rustler-shim"),
    ];
    let mut combined = String::new();
    collect_cargo_toml_texts(cargo_dir, 0, &mut combined);

    let matched: Vec<(&'static str, &'static str)> = ALL_SDK_CRATES
        .into_iter()
        .filter(|(pkg, _)| contains_crate_token(&combined, pkg))
        .collect();
    if matched.is_empty() {
        vec![("dreamvm", "dreamvm")]
    } else {
        matched
    }
}

fn contains_crate_token(haystack: &str, pkg: &str) -> bool {
    let bytes = haystack.as_bytes();
    let needle = pkg.as_bytes();
    if needle.is_empty() || bytes.len() < needle.len() {
        return false;
    }
    for (idx, window) in bytes.windows(needle.len()).enumerate() {
        if window == needle {
            let prev_ok = idx == 0 || !is_pkg_char(bytes[idx - 1]);
            let next_idx = idx + needle.len();
            let next_ok = next_idx == bytes.len() || !is_pkg_char(bytes[next_idx]);
            if prev_ok && next_ok {
                return true;
            }
        }
    }
    false
}

const fn is_pkg_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

fn collect_cargo_toml_texts(dir: &Path, depth: usize, out: &mut String) {
    if depth > 3 {
        return;
    }
    let manifest = dir.join("Cargo.toml");
    if let Ok(text) = std::fs::read_to_string(&manifest) {
        for line in text.lines() {
            let uncommented = line.split('#').next().unwrap_or("");
            out.push_str(uncommented);
            out.push('\n');
        }
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') || name_str == "target" || name_str == "_build" {
            continue;
        }
        if path.is_dir() {
            collect_cargo_toml_texts(&path, depth + 1, out);
        }
    }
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

    #[test]
    fn sdk_patch_paths_join_components_under_the_bundled_source() {
        let dir = tempfile::tempdir().unwrap();
        let native = dir.path().join("native");
        std::fs::create_dir_all(&native).unwrap();
        std::fs::write(
            native.join("Cargo.toml"),
            "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\n[dependencies]\ndreamvm = \"=0.1.0-dev\"\n",
        )
        .unwrap();
        let root = bundled_source_root(1);
        assert_eq!(root, Path::new("../.dreamvm/source/dreamvm"));
        ensure_cargo_sdk_patch_config(&native, &root, &dir.path().join("missing.lock")).unwrap();
        let config: toml::Table =
            toml::from_str(&std::fs::read_to_string(native.join(".cargo/config.toml")).unwrap())
                .unwrap();
        assert_eq!(
            config["patch"]["crates-io"]["dreamvm"]["path"].as_str(),
            Some(
                root.join("crates")
                    .join("dreamvm")
                    .display()
                    .to_string()
                    .as_str()
            )
        );
    }
}
