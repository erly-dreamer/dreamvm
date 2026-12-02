#![forbid(unsafe_code)]

//! High-level `build.rs` builders for compiling and packing Erlang, Gleam, and
//! Mix applications into `OUT_DIR` archives.
//!
//! ```no_run
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     dreamvm_build::ErlangApp::new("tenant_rules", "0.1.0")
//!         .sources(["rules/discount_rule.erl", "rules/runaway_rule.erl"])
//!         .pack_to_out_dir("tenant_rules.zip")?;
//!     Ok(())
//! }
//! ```

use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use dreamvm_core_code::validate_application_identity;
use erly_release::app_resource::{
    Vsn, from_source_bytes as parse_app_resource, render as render_app_resource,
};
use erly_symbols::Atom;

use crate::archive::{ArchiveCompression, PackApplicationError, pack_application_with_options};
use crate::toolchain::{
    ToolInvocation, ToolchainError, emit_toolchain_rerun_hints, resolve_erlc, resolve_gleam,
    resolve_mix, resolve_rebar3,
};

static STAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Errors produced by [`ErlangApp`], [`GleamApp`], and [`MixApp`] build helpers.
#[derive(Debug, thiserror::Error)]
pub enum AppBuildError {
    /// Required BEAM compiler or build tool could not be resolved.
    #[error(transparent)]
    Toolchain(#[from] ToolchainError),
    /// Archive packaging or BEAM validation failed.
    #[error(transparent)]
    Pack(#[from] PackApplicationError),
    /// `OUT_DIR` environment variable was not set by Cargo.
    #[error("OUT_DIR environment variable is not set")]
    MissingOutDir,
    /// Relative output filename passed to `pack_to_out_dir` attempted to escape `OUT_DIR`.
    #[error("invalid OUT_DIR archive path `{}`: {reason}", path.display())]
    InvalidOutputPath {
        /// Rejected path argument.
        path: PathBuf,
        /// Validation failure explanation.
        reason: &'static str,
    },
    /// [`ErlangApp`] had no `.erl` source files configured.
    #[error("ErlangApp `{name}` requires at least one `.erl` source file")]
    NoSources {
        /// Application name.
        name: String,
    },
    /// Compiled OTP application directory was not found after running the build tool.
    #[error("expected compiled application directory for `{name}` at `{}`", path.display())]
    MissingApplicationDir {
        /// Application name.
        name: String,
        /// Expected application directory path.
        path: PathBuf,
    },
    /// External compiler or build tool exited with a non-zero status.
    #[error("{tool} failed ({status})\nstdout:\n{stdout}\nstderr:\n{stderr}")]
    CommandFailed {
        /// Invoked tool label.
        tool: String,
        /// Process exit status description.
        status: String,
        /// Captured standard output.
        stdout: String,
        /// Captured standard error.
        stderr: String,
    },
    /// Filesystem I/O failure.
    #[error("build I/O error at `{}`: {source}", path.display())]
    Io {
        /// Affected path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },
}

struct ScopedStageDir {
    path: PathBuf,
}

impl ScopedStageDir {
    fn create(parent: &Path, app_name: &str) -> Result<Self, AppBuildError> {
        std::fs::create_dir_all(parent).map_err(|source| AppBuildError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
        let seq = STAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let safe_name: String = app_name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let safe_name = if safe_name.is_empty() {
            "app"
        } else {
            &safe_name
        };
        let dir = parent.join(format!("stage-{safe_name}-{}-{seq}", std::process::id()));
        std::fs::create_dir(&dir).map_err(|source| AppBuildError::Io {
            path: dir.clone(),
            source,
        })?;
        Ok(Self { path: dir })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScopedStageDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn validate_identity(name: &str, version: &str) -> Result<(), AppBuildError> {
    validate_application_identity(name, version)
        .map_err(|e| AppBuildError::Pack(PackApplicationError::Validate(e)))
}

fn absolutize_path(path: &Path) -> Result<PathBuf, AppBuildError> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let cwd = std::env::current_dir().map_err(|source| AppBuildError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(cwd.join(path))
}

fn resolve_contained_out_path(out_dir: &Path, filename: &Path) -> Result<PathBuf, AppBuildError> {
    if filename.as_os_str().is_empty() {
        return Err(AppBuildError::InvalidOutputPath {
            path: filename.to_path_buf(),
            reason: "filename must not be empty",
        });
    }
    if filename.is_absolute() {
        return Err(AppBuildError::InvalidOutputPath {
            path: filename.to_path_buf(),
            reason: "filename must be relative to OUT_DIR",
        });
    }
    let mut has_normal = false;
    for comp in filename.components() {
        match comp {
            Component::Normal(_) => has_normal = true,
            Component::ParentDir
            | Component::CurDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(AppBuildError::InvalidOutputPath {
                    path: filename.to_path_buf(),
                    reason: "filename must not contain `.`, `..`, or root components",
                });
            }
        }
    }
    if !has_normal {
        return Err(AppBuildError::InvalidOutputPath {
            path: filename.to_path_buf(),
            reason: "filename must name an archive file inside OUT_DIR",
        });
    }
    Ok(out_dir.join(filename))
}

fn emit_rerun_path(path: &Path) {
    println!("cargo:rerun-if-changed={}", path.display());
}

const IGNORED_BUILD_SUBDIRS: &[&str] = &["_build", "deps", "target", ".git"];

fn normalize_for_watch_compare(path: &Path) -> PathBuf {
    std::fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

fn is_excluded_watch_dir(
    dir: &Path,
    cargo_manifest_dir: Option<&Path>,
    excluded_roots: &[&Path],
) -> bool {
    if dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| IGNORED_BUILD_SUBDIRS.contains(&name))
    {
        return true;
    }
    let norm_dir = normalize_for_watch_compare(dir);
    if let Some(manifest_dir) = cargo_manifest_dir
        && norm_dir == normalize_for_watch_compare(manifest_dir)
    {
        return true;
    }
    for root in excluded_roots {
        let norm_root = normalize_for_watch_compare(root);
        if norm_root.starts_with(&norm_dir) || norm_dir.starts_with(&norm_root) {
            return true;
        }
    }
    false
}

fn can_watch_app_project_root(abs_project_dir: &Path, excluded_roots: &[&Path]) -> bool {
    if is_excluded_watch_dir(abs_project_dir, None, excluded_roots) {
        return false;
    }
    for noisy in ["target", "_build", "deps"] {
        if abs_project_dir.join(noisy).exists() {
            return false;
        }
    }
    true
}

fn collect_rerun_tree_filtered(
    dir: &Path,
    extensions: Option<&[&str]>,
    cargo_manifest_dir: Option<&Path>,
    excluded_roots: &[&Path],
    out: &mut Vec<PathBuf>,
) {
    if !dir.exists() {
        return;
    }
    if dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| IGNORED_BUILD_SUBDIRS.contains(&name))
    {
        return;
    }
    let norm_dir = normalize_for_watch_compare(dir);
    if excluded_roots.iter().any(|root| {
        let norm_root = normalize_for_watch_compare(root);
        norm_dir.starts_with(&norm_root)
    }) {
        return;
    }
    if !is_excluded_watch_dir(dir, cargo_manifest_dir, excluded_roots) {
        out.push(dir.to_path_buf());
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    children.sort();
    for child in children {
        if child.is_dir() {
            collect_rerun_tree_filtered(
                &child,
                extensions,
                cargo_manifest_dir,
                excluded_roots,
                out,
            );
        } else if child.is_file() {
            let matches_ext = match extensions {
                None => true,
                Some(exts) => child
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| exts.contains(&e)),
            };
            if matches_ext {
                out.push(child);
            }
        }
    }
}

fn resolve_gleam_rel_path(abs_project_dir: &Path, raw: &str) -> String {
    let joined = abs_project_dir.join(raw);
    let resolved = std::fs::canonicalize(&joined).unwrap_or(joined);
    resolved.to_string_lossy().into_owned()
}

fn rewrite_gleam_toml_local_paths(
    raw_toml: &str,
    gleam_toml_src: &Path,
    abs_project_dir: &Path,
) -> Result<String, AppBuildError> {
    let mut table: toml::Table = toml::from_str(raw_toml).map_err(|err| {
        AppBuildError::Pack(PackApplicationError::InvalidInput(format!(
            "invalid gleam.toml at {}: {err}",
            gleam_toml_src.display()
        )))
    })?;
    let mut rewrote = false;
    for section in ["dependencies", "dev-dependencies", "dev_dependencies"] {
        let Some(toml::Value::Table(deps)) = table.get_mut(section) else {
            continue;
        };
        for (_dep_name, spec) in deps.iter_mut() {
            let Some(toml::Value::Table(spec_tbl)) = Some(spec) else {
                continue;
            };
            if let Some(toml::Value::String(path_val)) = spec_tbl.get_mut("path")
                && !path_val.is_empty()
                && !Path::new(path_val.as_str()).is_absolute()
            {
                *path_val = resolve_gleam_rel_path(abs_project_dir, path_val);
                rewrote = true;
            }
        }
    }
    if !rewrote {
        return Ok(raw_toml.to_owned());
    }
    toml::to_string(&table).map_err(|err| {
        AppBuildError::Pack(PackApplicationError::InvalidInput(format!(
            "failed to serialize staged gleam.toml for {}: {err}",
            gleam_toml_src.display()
        )))
    })
}

fn rewrite_gleam_manifest_local_paths(
    raw_manifest: &str,
    manifest_src: &Path,
    abs_project_dir: &Path,
) -> Result<String, AppBuildError> {
    let mut table: toml::Table = toml::from_str(raw_manifest).map_err(|err| {
        AppBuildError::Pack(PackApplicationError::InvalidInput(format!(
            "invalid manifest.toml at {}: {err}",
            manifest_src.display()
        )))
    })?;
    let mut rewrote = false;
    if let Some(toml::Value::Array(packages)) = table.get_mut("packages") {
        for pkg in packages.iter_mut() {
            let Some(pkg_tbl) = pkg.as_table_mut() else {
                continue;
            };
            let is_local = pkg_tbl
                .get("source")
                .and_then(toml::Value::as_str)
                .is_none_or(|s| s == "local");
            if is_local
                && let Some(toml::Value::String(path_val)) = pkg_tbl.get_mut("path")
                && !path_val.is_empty()
                && !Path::new(path_val.as_str()).is_absolute()
            {
                *path_val = resolve_gleam_rel_path(abs_project_dir, path_val);
                rewrote = true;
            }
        }
    }
    if let Some(toml::Value::Table(requirements)) = table.get_mut("requirements") {
        for (_pkg_name, req) in requirements.iter_mut() {
            let Some(req_tbl) = req.as_table_mut() else {
                continue;
            };
            if let Some(toml::Value::String(path_val)) = req_tbl.get_mut("path")
                && !path_val.is_empty()
                && !Path::new(path_val.as_str()).is_absolute()
            {
                *path_val = resolve_gleam_rel_path(abs_project_dir, path_val);
                rewrote = true;
            }
        }
    }
    if !rewrote {
        return Ok(raw_manifest.to_owned());
    }
    toml::to_string(&table).map_err(|err| {
        AppBuildError::Pack(PackApplicationError::InvalidInput(format!(
            "failed to serialize staged manifest.toml for {}: {err}",
            manifest_src.display()
        )))
    })
}

fn collect_gleam_local_dep_dirs(
    project_dir: &Path,
    visited: &mut std::collections::BTreeSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    let Ok(raw_toml) = std::fs::read_to_string(project_dir.join("gleam.toml")) else {
        return;
    };
    let Ok(table) = toml::from_str::<toml::Table>(&raw_toml) else {
        return;
    };
    for section in ["dependencies", "dev-dependencies", "dev_dependencies"] {
        let Some(deps) = table.get(section).and_then(toml::Value::as_table) else {
            continue;
        };
        for (_dep_name, spec) in deps {
            let Some(path_str) = spec
                .as_table()
                .and_then(|t| t.get("path"))
                .and_then(toml::Value::as_str)
            else {
                continue;
            };
            if path_str.is_empty() {
                continue;
            }
            let cand = if Path::new(path_str).is_absolute() {
                PathBuf::from(path_str)
            } else {
                project_dir.join(path_str)
            };
            let norm = normalize_for_watch_compare(&cand);
            if visited.insert(norm.clone()) {
                out.push(norm.clone());
                collect_gleam_local_dep_dirs(&norm, visited, out);
            }
        }
    }
}

fn sync_gleam_workspace(abs_project_dir: &Path, work_dir: &Path) -> Result<(), AppBuildError> {
    std::fs::create_dir_all(work_dir).map_err(|source| AppBuildError::Io {
        path: work_dir.to_path_buf(),
        source,
    })?;
    let gleam_toml_src = abs_project_dir.join("gleam.toml");
    let raw_toml =
        std::fs::read_to_string(&gleam_toml_src).map_err(|source| AppBuildError::Io {
            path: gleam_toml_src.clone(),
            source,
        })?;
    let rewritten = rewrite_gleam_toml_local_paths(&raw_toml, &gleam_toml_src, abs_project_dir)?;
    let gleam_toml_dst = work_dir.join("gleam.toml");
    std::fs::write(&gleam_toml_dst, rewritten).map_err(|source| AppBuildError::Io {
        path: gleam_toml_dst,
        source,
    })?;

    let manifest_src = abs_project_dir.join("manifest.toml");
    let manifest_dst = work_dir.join("manifest.toml");
    if manifest_src.is_file() {
        let raw_manifest =
            std::fs::read_to_string(&manifest_src).map_err(|source| AppBuildError::Io {
                path: manifest_src.clone(),
                source,
            })?;
        let rewritten_manifest =
            rewrite_gleam_manifest_local_paths(&raw_manifest, &manifest_src, abs_project_dir)?;
        std::fs::write(&manifest_dst, rewritten_manifest).map_err(|source| AppBuildError::Io {
            path: manifest_dst,
            source,
        })?;
    } else if manifest_dst.exists() {
        let _ = std::fs::remove_file(&manifest_dst);
    }

    for subdir in ["src", "test", "priv"] {
        let src = abs_project_dir.join(subdir);
        let dst = work_dir.join(subdir);
        if dst.exists() {
            std::fs::remove_dir_all(&dst).map_err(|source| AppBuildError::Io {
                path: dst.clone(),
                source,
            })?;
        }
        if src.is_dir() {
            copy_regular_tree(&src, &dst)?;
        }
    }

    let prebuilt_pkgs = abs_project_dir.join("build").join("packages");
    let work_pkgs = work_dir.join("build").join("packages");
    if prebuilt_pkgs.is_dir() {
        std::fs::create_dir_all(&work_pkgs).map_err(|source| AppBuildError::Io {
            path: work_pkgs.clone(),
            source,
        })?;
        let entries = std::fs::read_dir(&prebuilt_pkgs).map_err(|source| AppBuildError::Io {
            path: prebuilt_pkgs.clone(),
            source,
        })?;
        let mut sorted = Vec::new();
        for entry in entries {
            sorted.push(entry.map_err(|source| AppBuildError::Io {
                path: prebuilt_pkgs.clone(),
                source,
            })?);
        }
        sorted.sort_by_key(std::fs::DirEntry::file_name);
        for entry in sorted {
            let src_entry = entry.path();
            let dst_entry = work_pkgs.join(entry.file_name());
            if dst_entry.exists() {
                continue;
            }
            let ft = entry.file_type().map_err(|source| AppBuildError::Io {
                path: src_entry.clone(),
                source,
            })?;
            if ft.is_dir() {
                copy_regular_tree(&src_entry, &dst_entry)?;
            } else if ft.is_file() {
                std::fs::copy(&src_entry, &dst_entry).map_err(|source| AppBuildError::Io {
                    path: src_entry,
                    source,
                })?;
            }
        }
    }
    Ok(())
}

fn out_dir() -> Result<PathBuf, AppBuildError> {
    std::env::var_os("OUT_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .ok_or(AppBuildError::MissingOutDir)
}

fn run_tool(
    inv: &ToolInvocation,
    tool_label: &str,
    configure: impl FnOnce(&mut std::process::Command),
) -> Result<(), AppBuildError> {
    let mut cmd = inv.command();
    configure(&mut cmd);
    let output = cmd.output().map_err(|source| AppBuildError::Io {
        path: inv.program.clone(),
        source,
    })?;
    if !output.status.success() {
        return Err(AppBuildError::CommandFailed {
            tool: tool_label.to_owned(),
            status: output.status.to_string(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    Ok(())
}

fn write_archive(output_zip: &Path, bytes: &[u8]) -> Result<PathBuf, AppBuildError> {
    if let Some(parent) = output_zip.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|source| AppBuildError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    std::fs::write(output_zip, bytes).map_err(|source| AppBuildError::Io {
        path: output_zip.to_path_buf(),
        source,
    })?;
    Ok(output_zip.to_path_buf())
}

fn copy_regular_tree(src: &Path, dst: &Path) -> Result<(), AppBuildError> {
    std::fs::create_dir_all(dst).map_err(|source| AppBuildError::Io {
        path: dst.to_path_buf(),
        source,
    })?;
    let entries = std::fs::read_dir(src).map_err(|source| AppBuildError::Io {
        path: src.to_path_buf(),
        source,
    })?;
    let mut sorted = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| AppBuildError::Io {
            path: src.to_path_buf(),
            source,
        })?;
        sorted.push(entry);
    }
    sorted.sort_by_key(std::fs::DirEntry::file_name);
    for entry in sorted {
        let entry_path = entry.path();
        let file_type = entry.file_type().map_err(|source| AppBuildError::Io {
            path: entry_path.clone(),
            source,
        })?;
        if file_type.is_symlink() {
            return Err(AppBuildError::Pack(
                PackApplicationError::UnsupportedFileType(entry_path),
            ));
        }
        let target = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_regular_tree(&entry_path, &target)?;
        } else if file_type.is_file() {
            std::fs::copy(&entry_path, &target).map_err(|source| AppBuildError::Io {
                path: entry_path,
                source,
            })?;
        } else {
            return Err(AppBuildError::Pack(
                PackApplicationError::UnsupportedFileType(entry_path),
            ));
        }
    }
    Ok(())
}

/// Normalize a compiled OTP application directory into `staged_app_dir`,
/// dereferencing a top-level symlinked `priv` directory (as created by Mix) and
/// optionally folding Mix protocol-consolidated `.beam` files into `ebin/`.
fn stage_normalized_application(
    compiled_app_dir: &Path,
    staged_app_dir: &Path,
    include_consolidated: bool,
) -> Result<(), AppBuildError> {
    let ebin_dst = staged_app_dir.join("ebin");
    copy_regular_tree(&compiled_app_dir.join("ebin"), &ebin_dst)?;

    if include_consolidated {
        let consolidated = compiled_app_dir.join("consolidated");
        if consolidated.is_dir() {
            let entries = std::fs::read_dir(&consolidated).map_err(|source| AppBuildError::Io {
                path: consolidated.clone(),
                source,
            })?;
            let mut sorted = Vec::new();
            for entry in entries {
                sorted.push(entry.map_err(|source| AppBuildError::Io {
                    path: consolidated.clone(),
                    source,
                })?);
            }
            sorted.sort_by_key(std::fs::DirEntry::file_name);
            for entry in sorted {
                let path = entry.path();
                let ft = entry.file_type().map_err(|source| AppBuildError::Io {
                    path: path.clone(),
                    source,
                })?;
                if ft.is_file() && path.extension().and_then(|e| e.to_str()) == Some("beam") {
                    let dst = ebin_dst.join(entry.file_name());
                    std::fs::copy(&path, &dst)
                        .map_err(|source| AppBuildError::Io { path, source })?;
                }
            }
        }
    }

    let priv_dir = compiled_app_dir.join("priv");
    match std::fs::symlink_metadata(&priv_dir) {
        Ok(meta) => {
            let resolved_priv = if meta.file_type().is_symlink() {
                std::fs::canonicalize(&priv_dir).map_err(|source| AppBuildError::Io {
                    path: priv_dir.clone(),
                    source,
                })?
            } else {
                priv_dir.clone()
            };
            if !resolved_priv.is_dir() {
                return Err(AppBuildError::Pack(
                    PackApplicationError::UnsupportedFileType(priv_dir),
                ));
            }
            copy_regular_tree(&resolved_priv, &staged_app_dir.join("priv"))?;
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(AppBuildError::Io {
                path: priv_dir,
                source,
            });
        }
    }
    Ok(())
}

fn compiled_beam_stems(ebin: &Path) -> Result<Vec<String>, AppBuildError> {
    let entries = std::fs::read_dir(ebin).map_err(|source| AppBuildError::Io {
        path: ebin.to_path_buf(),
        source,
    })?;
    let mut modules = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| AppBuildError::Io {
            path: ebin.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("beam")
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            modules.push(stem.to_owned());
        }
    }
    modules.sort();
    modules.dedup();
    Ok(modules)
}

fn render_or_copy_app_file(
    src_app: &Path,
    target_app: &Path,
    version: &str,
    compiled_modules: &[String],
) -> Result<(), AppBuildError> {
    let raw = std::fs::read(src_app).map_err(|source| AppBuildError::Io {
        path: src_app.to_path_buf(),
        source,
    })?;
    let mut app = parse_app_resource(&raw).map_err(|err| {
        AppBuildError::Pack(PackApplicationError::InvalidInput(format!(
            "invalid application resource {}: {err}",
            src_app.display()
        )))
    })?;

    let is_app_src = src_app
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".app.src"));
    let needs_vsn = match &app.vsn {
        Some(Vsn::Literal(lit)) => {
            is_app_src && matches!(lit.as_str(), "%VSN%" | "git" | "semver" | "hg" | "svn")
        }
        _ => true,
    };
    let mut rewrote = is_app_src;
    if needs_vsn {
        app.vsn = Some(Vsn::Literal(version.to_owned()));
        rewrote = true;
    }
    if app.modules.is_empty() && !compiled_modules.is_empty() {
        let mut atoms = Vec::with_capacity(compiled_modules.len());
        for m in compiled_modules {
            let atom = Atom::from_utf8(m.as_bytes()).map_err(|err| {
                AppBuildError::Pack(PackApplicationError::InvalidInput(format!(
                    "invalid BEAM module name {m:?}: {err}"
                )))
            })?;
            atoms.push(atom);
        }
        app.modules = atoms;
        rewrote = true;
    }

    if rewrote {
        let rendered = render_app_resource(&app);
        std::fs::write(target_app, rendered).map_err(|source| AppBuildError::Io {
            path: target_app.to_path_buf(),
            source,
        })
    } else {
        std::fs::write(target_app, raw).map_err(|source| AppBuildError::Io {
            path: target_app.to_path_buf(),
            source,
        })
    }
}

// ---------------------------------------------------------------------------
// ErlangApp
// ---------------------------------------------------------------------------

/// Fluent `build.rs` builder that compiles Erlang `.erl` sources with `erlc`
/// and packs a validated OTP application archive into `OUT_DIR`.
#[derive(Debug, Clone)]
pub struct ErlangApp {
    name: String,
    version: String,
    sources: Vec<PathBuf>,
    include_dirs: Vec<PathBuf>,
    priv_dir: Option<PathBuf>,
    extra_watch_paths: Vec<PathBuf>,
    app_file: Option<PathBuf>,
    compression: ArchiveCompression,
    warnings_as_errors: bool,
    emit_cargo_directives: bool,
}

impl ErlangApp {
    /// Start configuring an Erlang application with OTP `name` and literal `version`.
    #[must_use]
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
            sources: Vec::new(),
            include_dirs: Vec::new(),
            priv_dir: None,
            extra_watch_paths: Vec::new(),
            app_file: None,
            compression: ArchiveCompression::default(),
            warnings_as_errors: true,
            emit_cargo_directives: true,
        }
    }

    /// Add one `.erl` source file.
    #[must_use]
    pub fn source(mut self, path: impl AsRef<Path>) -> Self {
        self.sources.push(path.as_ref().to_path_buf());
        self
    }

    /// Add multiple `.erl` source files.
    #[must_use]
    pub fn sources<I, P>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        self.sources
            .extend(paths.into_iter().map(|p| p.as_ref().to_path_buf()));
        self
    }

    /// Add a header include directory (`-I <dir>`) whose `.hrl` files are tracked.
    #[must_use]
    pub fn include_dir(mut self, dir: impl AsRef<Path>) -> Self {
        self.include_dirs.push(dir.as_ref().to_path_buf());
        self
    }

    /// Add multiple header include directories (`-I <dir>`).
    #[must_use]
    pub fn include_dirs<I, P>(mut self, dirs: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        self.include_dirs
            .extend(dirs.into_iter().map(|d| d.as_ref().to_path_buf()));
        self
    }

    /// Include a `priv/` asset directory in the packed OTP application archive.
    #[must_use]
    pub fn priv_dir(mut self, dir: impl AsRef<Path>) -> Self {
        self.priv_dir = Some(dir.as_ref().to_path_buf());
        self
    }

    /// Track an additional file or directory for `cargo:rerun-if-changed`.
    #[must_use]
    pub fn extra_watch_path(mut self, path: impl AsRef<Path>) -> Self {
        self.extra_watch_paths.push(path.as_ref().to_path_buf());
        self
    }

    /// Provide an explicit `.app` or `.app.src` resource file instead of
    /// generating a minimal default `<name>.app`.
    #[must_use]
    pub fn app_file(mut self, path: impl AsRef<Path>) -> Self {
        self.app_file = Some(path.as_ref().to_path_buf());
        self
    }

    /// Select ZIP compression for the generated application archive
    /// (defaults to [`ArchiveCompression::Deflated`]).
    #[must_use]
    pub const fn compression(mut self, compression: ArchiveCompression) -> Self {
        self.compression = compression;
        self
    }

    /// Control whether `-Werror` is passed to `erlc` (enabled by default).
    #[must_use]
    pub const fn warnings_as_errors(mut self, enabled: bool) -> Self {
        self.warnings_as_errors = enabled;
        self
    }

    /// Control whether `cargo:rerun-if-changed` / `cargo:rerun-if-env-changed`
    /// directives are printed to stdout (enabled by default).
    #[must_use]
    pub const fn emit_cargo_directives(mut self, emit: bool) -> Self {
        self.emit_cargo_directives = emit;
        self
    }

    fn rerun_paths(
        &self,
        cargo_manifest_dir: Option<&Path>,
        excluded_roots: &[&Path],
    ) -> Vec<PathBuf> {
        let mut seen = std::collections::BTreeSet::new();
        let mut out = Vec::new();
        let mut push_unique = |p: PathBuf| {
            if seen.insert(p.clone()) {
                out.push(p);
            }
        };

        let mut seen_parents = std::collections::BTreeSet::new();
        for src in &self.sources {
            push_unique(src.clone());
            let parent = src
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            if seen_parents.insert(parent.to_path_buf()) && parent.is_dir() {
                if !is_excluded_watch_dir(parent, cargo_manifest_dir, excluded_roots) {
                    push_unique(parent.to_path_buf());
                }
                if let Ok(entries) = std::fs::read_dir(parent) {
                    let mut siblings: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
                    siblings.sort();
                    for sibling in siblings {
                        if sibling.is_file()
                            && sibling.extension().and_then(|e| e.to_str()) == Some("hrl")
                        {
                            push_unique(sibling);
                        }
                    }
                }
            }
        }

        let mut inc_paths = Vec::new();
        for inc in &self.include_dirs {
            if inc.exists() {
                collect_rerun_tree_filtered(
                    inc,
                    Some(&["hrl"]),
                    cargo_manifest_dir,
                    excluded_roots,
                    &mut inc_paths,
                );
            } else {
                inc_paths.push(inc.clone());
            }
        }
        for p in inc_paths {
            push_unique(p);
        }

        if let Some(ref priv_dir) = self.priv_dir {
            if priv_dir.exists() {
                let mut priv_paths = Vec::new();
                collect_rerun_tree_filtered(
                    priv_dir,
                    None,
                    cargo_manifest_dir,
                    excluded_roots,
                    &mut priv_paths,
                );
                for p in priv_paths {
                    push_unique(p);
                }
            } else {
                push_unique(priv_dir.clone());
            }
        }

        if let Some(ref app) = self.app_file {
            push_unique(app.clone());
        }
        for extra in &self.extra_watch_paths {
            push_unique(extra.clone());
        }
        out
    }

    /// Compile all declared `.erl` sources, stage the OTP application in an
    /// invocation-scoped directory under `staging_root`, and write the validated
    /// ZIP archive to `output_zip`.
    ///
    /// # Errors
    ///
    /// Returns [`AppBuildError`] if the application identity is invalid, no
    /// sources are configured, `erlc` cannot be resolved or fails, or archive
    /// validation fails.
    pub fn pack_to_dir(
        &self,
        staging_root: impl AsRef<Path>,
        output_zip: impl AsRef<Path>,
    ) -> Result<PathBuf, AppBuildError> {
        let staging_root = staging_root.as_ref();
        let output_zip = output_zip.as_ref();
        validate_identity(&self.name, &self.version)?;
        let abs_staging = absolutize_path(staging_root)?;
        let abs_output = absolutize_path(output_zip)?;

        if self.emit_cargo_directives {
            let cargo_manifest = std::env::var_os("CARGO_MANIFEST_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            let env_out = std::env::var_os("OUT_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            let mut excluded: Vec<&Path> = vec![abs_staging.as_path(), abs_output.as_path()];
            if let Some(ref o) = env_out {
                excluded.push(o.as_path());
            }
            emit_toolchain_rerun_hints();
            for path in self.rerun_paths(cargo_manifest.as_deref(), &excluded) {
                emit_rerun_path(&path);
            }
        }

        if self.sources.is_empty() {
            return Err(AppBuildError::NoSources {
                name: self.name.clone(),
            });
        }

        let erlc = resolve_erlc()?;
        let stage = ScopedStageDir::create(&abs_staging, &self.name)?;
        let app_root = stage.path().join(&self.name);
        let ebin = app_root.join("ebin");
        std::fs::create_dir_all(&ebin).map_err(|source| AppBuildError::Io {
            path: ebin.clone(),
            source,
        })?;

        run_tool(&erlc, "erlc", |cmd| {
            cmd.arg("+deterministic");
            if self.warnings_as_errors {
                cmd.arg("-Werror");
            }
            for inc in &self.include_dirs {
                cmd.arg("-I").arg(inc);
            }
            cmd.arg("-o").arg(&ebin);
            cmd.args(&self.sources);
        })?;

        if let Some(ref priv_src) = self.priv_dir {
            copy_regular_tree(priv_src, &app_root.join("priv"))?;
        }

        let modules = compiled_beam_stems(&ebin)?;
        let target_app = ebin.join(format!("{}.app", self.name));
        if let Some(ref src_app) = self.app_file {
            render_or_copy_app_file(src_app, &target_app, &self.version, &modules)?;
        } else {
            let name_atom = Atom::from_utf8(self.name.as_bytes()).map_err(|err| {
                AppBuildError::Pack(PackApplicationError::InvalidInput(format!(
                    "invalid OTP application name {:?}: {err}",
                    self.name
                )))
            })?;
            let mut mod_atoms = Vec::with_capacity(modules.len());
            for m in &modules {
                let atom = Atom::from_utf8(m.as_bytes()).map_err(|err| {
                    AppBuildError::Pack(PackApplicationError::InvalidInput(format!(
                        "invalid BEAM module name {m:?}: {err}"
                    )))
                })?;
                mod_atoms.push(atom);
            }
            let app = erly_release::app_resource::App {
                name: name_atom,
                description: Some(self.name.clone()),
                id: None,
                vsn: Some(Vsn::Literal(self.version.clone())),
                modules: mod_atoms,
                registered: Vec::new(),
                applications: vec![Atom::known("kernel"), Atom::known("stdlib")],
                optional_applications: Vec::new(),
                env: Vec::new(),
                mod_callback: None,
                start_phases: None,
                included_applications: Vec::new(),
                max_p: None,
                max_t: None,
                runtime_dependencies: Vec::new(),
                other: Vec::new(),
            };
            let rendered = render_app_resource(&app);
            std::fs::write(&target_app, rendered).map_err(|source| AppBuildError::Io {
                path: target_app.clone(),
                source,
            })?;
        }

        let archive =
            pack_application_with_options(&self.name, &self.version, &app_root, self.compression)?;
        let _ = write_archive(&abs_output, &archive)?;
        Ok(output_zip.to_path_buf())
    }

    /// Compile all declared `.erl` sources in a temporary staging directory that
    /// is removed on completion, and write the validated ZIP archive to `output_zip`.
    ///
    /// # Errors
    ///
    /// Returns [`AppBuildError`] if compilation, staging, or archive validation fails.
    pub fn pack_to_path(&self, output_zip: impl AsRef<Path>) -> Result<PathBuf, AppBuildError> {
        validate_identity(&self.name, &self.version)?;
        let temp_stage = ScopedStageDir::create(&std::env::temp_dir(), &self.name)?;
        self.pack_to_dir(temp_stage.path(), output_zip)
    }

    /// Compile and pack the application into `$OUT_DIR/<filename>`.
    ///
    /// # Errors
    ///
    /// Returns [`AppBuildError`] if the application identity or relative output
    /// filename is invalid, `OUT_DIR` is unset, compilation fails, or archive
    /// validation fails.
    pub fn pack_to_out_dir(&self, filename: impl AsRef<Path>) -> Result<PathBuf, AppBuildError> {
        validate_identity(&self.name, &self.version)?;
        let out = out_dir()?;
        let target = resolve_contained_out_path(&out, filename.as_ref())?;
        let staging = out.join(".dreamvm-build-stage").join("erlang");
        self.pack_to_dir(&staging, &target)
    }
}

// ---------------------------------------------------------------------------
// RebarApp
// ---------------------------------------------------------------------------

/// Fluent `build.rs` builder that compiles a Rebar3 Erlang project using
/// `rebar3` (resolved via [`crate::toolchain::resolve_rebar3`]) into an
/// isolated staging directory and packs its OTP application archive.
#[derive(Debug, Clone)]
pub struct RebarApp {
    project_dir: PathBuf,
    name: Option<String>,
    version: Option<String>,
    profile: String,
    compression: ArchiveCompression,
    emit_cargo_directives: bool,
}

impl RebarApp {
    /// Start configuring a Rebar3 project rooted at `project_dir` (the directory
    /// containing `rebar.config`).
    #[must_use]
    pub fn new(project_dir: impl AsRef<Path>) -> Self {
        Self {
            project_dir: project_dir.as_ref().to_path_buf(),
            name: None,
            version: None,
            profile: "default".to_owned(),
            compression: ArchiveCompression::default(),
            emit_cargo_directives: true,
        }
    }

    /// Override the OTP application name to select from `_build/<profile>/lib/`
    /// (required for umbrella projects with multiple applications).
    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Override the application version recorded in the packed archive
    /// (defaults to the literal `vsn` declared in the compiled `.app` resource).
    #[must_use]
    pub fn version(mut self, version: impl Into<String>) -> Self {
        self.version = Some(version.into());
        self
    }

    /// Set the rebar3 profile used for compilation (defaults to `"default"`).
    #[must_use]
    pub fn profile(mut self, profile: impl Into<String>) -> Self {
        self.profile = profile.into();
        self
    }

    /// Select ZIP compression for the generated application archive
    /// (defaults to [`ArchiveCompression::Deflated`]).
    #[must_use]
    pub const fn compression(mut self, compression: ArchiveCompression) -> Self {
        self.compression = compression;
        self
    }

    /// Control whether `cargo:rerun-if-changed` / `cargo:rerun-if-env-changed`
    /// directives are printed to stdout (enabled by default).
    #[must_use]
    pub const fn emit_cargo_directives(mut self, emit: bool) -> Self {
        self.emit_cargo_directives = emit;
        self
    }

    fn rerun_paths(
        abs_project_dir: &Path,
        cargo_manifest_dir: Option<&Path>,
        excluded_roots: &[&Path],
    ) -> Vec<PathBuf> {
        let mut seen = std::collections::BTreeSet::new();
        let mut out = Vec::new();
        let mut push_unique = |p: PathBuf| {
            if seen.insert(p.clone()) {
                out.push(p);
            }
        };

        let watch_root = can_watch_app_project_root(abs_project_dir, excluded_roots);
        if watch_root {
            push_unique(abs_project_dir.to_path_buf());
        }
        push_unique(abs_project_dir.join("rebar.config"));
        let lock = abs_project_dir.join("rebar.lock");
        if lock.exists() {
            push_unique(lock);
        }
        for subdir in ["src", "include", "priv", "config", "apps"] {
            let sub = abs_project_dir.join(subdir);
            if sub.exists() {
                let mut tree_paths = Vec::new();
                collect_rerun_tree_filtered(
                    &sub,
                    None,
                    cargo_manifest_dir.or(Some(abs_project_dir)),
                    excluded_roots,
                    &mut tree_paths,
                );
                for p in tree_paths {
                    push_unique(p);
                }
            } else if !watch_root && subdir == "priv" {
                push_unique(sub);
            }
        }
        out
    }

    fn validate_config(&self) -> Result<(), AppBuildError> {
        if let Some(name) = self.name.as_deref() {
            validate_identity(name, "0.0.0")?;
        }
        if let Some(version) = self.version.as_deref() {
            validate_identity("rebar_app", version)?;
        }
        if self.profile.is_empty()
            || !self
                .profile
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(AppBuildError::InvalidOutputPath {
                path: PathBuf::from(&self.profile),
                reason: "rebar3 profile must be non-empty ASCII alphanumeric, `_`, or `-`",
            });
        }
        Ok(())
    }

    /// Compile the Rebar3 project under `staging_root` and write the validated
    /// ZIP archive to `output_zip`.
    ///
    /// # Errors
    ///
    /// Returns [`AppBuildError`] if `rebar3` cannot be resolved or fails, no
    /// unambiguous compiled application directory is produced, or archive
    /// validation fails.
    pub fn pack_to_dir(
        &self,
        staging_root: impl AsRef<Path>,
        output_zip: impl AsRef<Path>,
    ) -> Result<PathBuf, AppBuildError> {
        let staging_root = staging_root.as_ref();
        let output_zip = output_zip.as_ref();
        self.validate_config()?;
        let abs_project_dir = absolutize_path(&self.project_dir)?;
        let abs_staging = absolutize_path(staging_root)?;
        let abs_output = absolutize_path(output_zip)?;

        if self.emit_cargo_directives {
            let cargo_manifest = std::env::var_os("CARGO_MANIFEST_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            let env_out = std::env::var_os("OUT_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            let mut excluded: Vec<&Path> = vec![abs_staging.as_path(), abs_output.as_path()];
            if let Some(ref o) = env_out {
                excluded.push(o.as_path());
            }
            emit_toolchain_rerun_hints();
            for path in Self::rerun_paths(&abs_project_dir, cargo_manifest.as_deref(), &excluded) {
                emit_rerun_path(&path);
            }
        }

        let rebar3 = resolve_rebar3()?;
        let stage_label = self.name.as_deref().unwrap_or("rebar3");
        let build_stage = ScopedStageDir::create(&abs_staging, stage_label)?;
        let rebar_base = build_stage.path().join("_build");
        std::fs::create_dir_all(&rebar_base).map_err(|source| AppBuildError::Io {
            path: rebar_base.clone(),
            source,
        })?;

        run_tool(&rebar3, "rebar3", |cmd| {
            if self.profile == "default" {
                cmd.arg("compile");
            } else {
                cmd.args(["as", &self.profile, "compile"]);
            }
            cmd.current_dir(&abs_project_dir)
                .env("REBAR_BASE_DIR", &rebar_base);
        })?;

        let lib_dir = rebar_base.join(&self.profile).join("lib");
        let (app_name, app_dir) = resolve_rebar_compiled_app(&lib_dir, self.name.as_deref())?;
        let app_version = match self.version.as_deref() {
            Some(v) => v.to_owned(),
            None => read_compiled_app_version(&app_dir, &app_name)?,
        };
        validate_identity(&app_name, &app_version)?;

        let stage = ScopedStageDir::create(&abs_staging, &app_name)?;
        let staged_app = stage.path().join(&app_name);
        stage_normalized_application(&app_dir, &staged_app, false)?;
        let archive =
            pack_application_with_options(&app_name, &app_version, &staged_app, self.compression)?;
        let _ = write_archive(&abs_output, &archive)?;
        Ok(output_zip.to_path_buf())
    }

    /// Compile the Rebar3 project in a temporary staging directory that is
    /// removed on completion, and write the validated ZIP archive to `output_zip`.
    ///
    /// # Errors
    ///
    /// Returns [`AppBuildError`] if compilation or archive validation fails.
    pub fn pack_to_path(&self, output_zip: impl AsRef<Path>) -> Result<PathBuf, AppBuildError> {
        self.validate_config()?;
        let stage_label = self.name.as_deref().unwrap_or("rebar3");
        let temp_stage = ScopedStageDir::create(&std::env::temp_dir(), stage_label)?;
        self.pack_to_dir(temp_stage.path(), output_zip)
    }

    /// Compile the Rebar3 project and pack the application into `$OUT_DIR/<filename>`.
    ///
    /// # Errors
    ///
    /// Returns [`AppBuildError`] if the output filename is invalid, `OUT_DIR` is
    /// unset, `rebar3 compile` fails, or archive validation fails.
    pub fn pack_to_out_dir(&self, filename: impl AsRef<Path>) -> Result<PathBuf, AppBuildError> {
        self.validate_config()?;
        let out = out_dir()?;
        let target = resolve_contained_out_path(&out, filename.as_ref())?;
        let staging = out.join(".dreamvm-build-stage").join("rebar");
        self.pack_to_dir(&staging, &target)
    }
}

fn resolve_rebar_compiled_app(
    lib_dir: &Path,
    explicit_name: Option<&str>,
) -> Result<(String, PathBuf), AppBuildError> {
    if let Some(name) = explicit_name {
        let app_dir = lib_dir.join(name);
        if app_dir.join("ebin").is_dir() {
            return Ok((name.to_owned(), app_dir));
        }
        return Err(AppBuildError::MissingApplicationDir {
            name: name.to_owned(),
            path: app_dir,
        });
    }
    let entries = std::fs::read_dir(lib_dir).map_err(|source| AppBuildError::Io {
        path: lib_dir.to_path_buf(),
        source,
    })?;
    let mut apps = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| AppBuildError::Io {
            path: lib_dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.join("ebin").is_dir()
            && let Some(name) = entry.file_name().to_str()
        {
            apps.push((name.to_owned(), path));
        }
    }
    apps.sort_by(|a, b| a.0.cmp(&b.0));
    match apps.len() {
        1 => Ok(apps.remove(0)),
        0 => Err(AppBuildError::MissingApplicationDir {
            name: "<rebar3>".to_owned(),
            path: lib_dir.to_path_buf(),
        }),
        _ => {
            let names: Vec<&str> = apps.iter().map(|(n, _)| n.as_str()).collect();
            Err(AppBuildError::Pack(PackApplicationError::InvalidInput(
                format!(
                    "rebar3 project compiled multiple applications ({}); select one with RebarApp::name(...)",
                    names.join(", ")
                ),
            )))
        }
    }
}

fn read_compiled_app_version(app_dir: &Path, app_name: &str) -> Result<String, AppBuildError> {
    let app_file = app_dir.join("ebin").join(format!("{app_name}.app"));
    let raw = std::fs::read(&app_file).map_err(|source| AppBuildError::Io {
        path: app_file.clone(),
        source,
    })?;
    let parsed = parse_app_resource(&raw).map_err(|err| {
        AppBuildError::Pack(PackApplicationError::InvalidInput(format!(
            "invalid application resource {}: {err}",
            app_file.display()
        )))
    })?;
    match parsed.vsn {
        Some(Vsn::Literal(vsn)) if !vsn.is_empty() => Ok(vsn),
        _ => Err(AppBuildError::Pack(PackApplicationError::InvalidInput(
            format!(
                "compiled application resource {} does not declare a literal vsn; specify RebarApp::version(...)",
                app_file.display()
            ),
        ))),
    }
}

// ---------------------------------------------------------------------------
// GleamApp
// ---------------------------------------------------------------------------

/// Fluent `build.rs` builder that builds a Gleam Erlang target project and
/// packs its compiled OTP application archive into `OUT_DIR`.
///
/// Cargo reruns the build script when the project's sources, `gleam.toml`, or
/// `manifest.toml` change. When the Gleam project directory also holds Cargo's
/// `target/` (or a `_build/` or `deps/` directory), Cargo cannot watch the
/// directory itself for new files, so creating `manifest.toml` for the first
/// time needs one forced rebuild: touch `build.rs` and build again.
#[derive(Debug, Clone)]
pub struct GleamApp {
    name: String,
    version: String,
    project_dir: PathBuf,
    compression: ArchiveCompression,
    emit_cargo_directives: bool,
}

impl GleamApp {
    /// Start configuring a Gleam application with OTP `name` and literal `version`.
    #[must_use]
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
            project_dir: PathBuf::from("."),
            compression: ArchiveCompression::default(),
            emit_cargo_directives: true,
        }
    }

    /// Set the directory containing `gleam.toml` (defaults to `.`).
    #[must_use]
    pub fn project_dir(mut self, dir: impl AsRef<Path>) -> Self {
        self.project_dir = dir.as_ref().to_path_buf();
        self
    }

    /// Select ZIP compression for the generated application archive
    /// (defaults to [`ArchiveCompression::Deflated`]).
    #[must_use]
    pub const fn compression(mut self, compression: ArchiveCompression) -> Self {
        self.compression = compression;
        self
    }

    /// Control whether `cargo:rerun-if-changed` / `cargo:rerun-if-env-changed`
    /// directives are printed to stdout (enabled by default).
    #[must_use]
    pub const fn emit_cargo_directives(mut self, emit: bool) -> Self {
        self.emit_cargo_directives = emit;
        self
    }

    fn rerun_paths(
        abs_project_dir: &Path,
        cargo_manifest_dir: Option<&Path>,
        excluded_roots: &[&Path],
    ) -> Vec<PathBuf> {
        let mut seen = std::collections::BTreeSet::new();
        let mut out = Vec::new();
        let mut push_unique = |p: PathBuf| {
            if seen.insert(p.clone()) {
                out.push(p);
            }
        };

        let watch_root = can_watch_app_project_root(abs_project_dir, excluded_roots);
        if watch_root {
            push_unique(abs_project_dir.to_path_buf());
        }
        push_unique(abs_project_dir.join("gleam.toml"));
        let manifest = abs_project_dir.join("manifest.toml");
        if manifest.exists() {
            push_unique(manifest);
        }
        let mut tree_paths = Vec::new();
        for subdir in ["src", "test", "priv"] {
            let sub = abs_project_dir.join(subdir);
            if sub.exists() {
                collect_rerun_tree_filtered(
                    &sub,
                    None,
                    cargo_manifest_dir,
                    excluded_roots,
                    &mut tree_paths,
                );
            } else if !watch_root && subdir == "priv" {
                tree_paths.push(sub);
            }
        }
        for p in tree_paths {
            push_unique(p);
        }

        let mut visited_deps = std::collections::BTreeSet::new();
        visited_deps.insert(normalize_for_watch_compare(abs_project_dir));
        let mut local_deps = Vec::new();
        collect_gleam_local_dep_dirs(abs_project_dir, &mut visited_deps, &mut local_deps);
        for dep_dir in local_deps {
            let watch_dep_root = can_watch_app_project_root(&dep_dir, excluded_roots);
            if watch_dep_root {
                push_unique(dep_dir.clone());
            }
            push_unique(dep_dir.join("gleam.toml"));
            let dep_manifest = dep_dir.join("manifest.toml");
            if dep_manifest.exists() {
                push_unique(dep_manifest);
            }
            let mut dep_trees = Vec::new();
            for subdir in ["src", "priv"] {
                let sub = dep_dir.join(subdir);
                if sub.exists() {
                    collect_rerun_tree_filtered(
                        &sub,
                        None,
                        cargo_manifest_dir,
                        excluded_roots,
                        &mut dep_trees,
                    );
                } else if !watch_dep_root && subdir == "priv" {
                    dep_trees.push(sub);
                }
            }
            for p in dep_trees {
                push_unique(p);
            }
        }
        out
    }

    /// Build the Gleam project under `staging_root` and write the validated ZIP
    /// archive to `output_zip`.
    ///
    /// # Errors
    ///
    /// Returns [`AppBuildError`] if the application identity is invalid, `gleam`
    /// cannot be resolved or fails, the compiled application directory is
    /// missing, or archive validation fails.
    pub fn pack_to_dir(
        &self,
        staging_root: impl AsRef<Path>,
        output_zip: impl AsRef<Path>,
    ) -> Result<PathBuf, AppBuildError> {
        let staging_root = staging_root.as_ref();
        let output_zip = output_zip.as_ref();
        validate_identity(&self.name, &self.version)?;
        let abs_project_dir = absolutize_path(&self.project_dir)?;
        let abs_staging = absolutize_path(staging_root)?;
        let abs_output = absolutize_path(output_zip)?;

        if self.emit_cargo_directives {
            let cargo_manifest = std::env::var_os("CARGO_MANIFEST_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            let env_out = std::env::var_os("OUT_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            let mut excluded: Vec<&Path> = vec![abs_staging.as_path(), abs_output.as_path()];
            if let Some(ref o) = env_out {
                excluded.push(o.as_path());
            }
            emit_toolchain_rerun_hints();
            for path in Self::rerun_paths(&abs_project_dir, cargo_manifest.as_deref(), &excluded) {
                emit_rerun_path(&path);
            }
        }

        let work_parent = abs_staging.join("gleam-work");
        let work_dir = resolve_contained_out_path(&work_parent, Path::new(&self.name))?;
        sync_gleam_workspace(&abs_project_dir, &work_dir)?;

        let gleam = resolve_gleam()?;
        run_tool(&gleam, "gleam", |cmd| {
            cmd.args(["build", "--target", "erlang"])
                .current_dir(&work_dir);
        })?;

        let app_dir = work_dir
            .join("build")
            .join("dev")
            .join("erlang")
            .join(&self.name);
        if !app_dir.join("ebin").is_dir() {
            return Err(AppBuildError::MissingApplicationDir {
                name: self.name.clone(),
                path: app_dir,
            });
        }
        let stage = ScopedStageDir::create(&abs_staging, &self.name)?;
        let staged_app = stage.path().join(&self.name);
        stage_normalized_application(&app_dir, &staged_app, false)?;
        let archive = pack_application_with_options(
            &self.name,
            &self.version,
            &staged_app,
            self.compression,
        )?;
        let _ = write_archive(&abs_output, &archive)?;
        Ok(output_zip.to_path_buf())
    }

    /// Build the Gleam project in a temporary staging directory that is removed
    /// on completion, and write the validated ZIP archive to `output_zip`.
    ///
    /// # Errors
    ///
    /// Returns [`AppBuildError`] if the application identity is invalid, `gleam`
    /// cannot be resolved or fails, the compiled application directory is
    /// missing, or archive validation fails.
    pub fn pack_to_path(&self, output_zip: impl AsRef<Path>) -> Result<PathBuf, AppBuildError> {
        validate_identity(&self.name, &self.version)?;
        let temp_stage = ScopedStageDir::create(&std::env::temp_dir(), &self.name)?;
        self.pack_to_dir(temp_stage.path(), output_zip)
    }

    /// Build the Gleam project and pack the application into `$OUT_DIR/<filename>`.
    ///
    /// # Errors
    ///
    /// Returns [`AppBuildError`] if the application identity or relative output
    /// filename is invalid, `OUT_DIR` is unset, `gleam build` fails, or archive
    /// validation fails.
    pub fn pack_to_out_dir(&self, filename: impl AsRef<Path>) -> Result<PathBuf, AppBuildError> {
        validate_identity(&self.name, &self.version)?;
        let out = out_dir()?;
        let target = resolve_contained_out_path(&out, filename.as_ref())?;
        let staging = out.join(".dreamvm-build-stage").join("gleam");
        self.pack_to_dir(&staging, &target)
    }
}

// ---------------------------------------------------------------------------
// MixApp
// ---------------------------------------------------------------------------

/// Fluent `build.rs` builder that compiles an Elixir Mix application into a
/// staging `MIX_BUILD_PATH` and packs its OTP application archive into `OUT_DIR`.
///
/// Cargo reruns the build script when the project's sources, `mix.exs`,
/// `mix.lock`, or `config/` files change. When the Mix project directory also
/// holds Cargo's `target/` (or Mix's `_build/` or `deps/`), Cargo cannot watch
/// the directory itself for new files, so creating `mix.lock` or the `config/`
/// directory for the first time needs one forced rebuild: touch `build.rs` and
/// build again.
#[derive(Debug, Clone)]
pub struct MixApp {
    name: String,
    version: String,
    project_dir: PathBuf,
    mix_env: String,
    compression: ArchiveCompression,
    emit_cargo_directives: bool,
}

impl MixApp {
    /// Start configuring a Mix application with OTP `name` and literal `version`.
    #[must_use]
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
            project_dir: PathBuf::from("."),
            mix_env: "prod".to_owned(),
            compression: ArchiveCompression::default(),
            emit_cargo_directives: true,
        }
    }

    /// Set the directory containing `mix.exs` (defaults to `.`).
    #[must_use]
    pub fn project_dir(mut self, dir: impl AsRef<Path>) -> Self {
        self.project_dir = dir.as_ref().to_path_buf();
        self
    }

    /// Set `MIX_ENV` used during compilation (defaults to `"prod"`).
    #[must_use]
    pub fn mix_env(mut self, env: impl Into<String>) -> Self {
        self.mix_env = env.into();
        self
    }

    /// Select ZIP compression for the generated application archive
    /// (defaults to [`ArchiveCompression::Deflated`]).
    #[must_use]
    pub const fn compression(mut self, compression: ArchiveCompression) -> Self {
        self.compression = compression;
        self
    }

    /// Control whether `cargo:rerun-if-changed` / `cargo:rerun-if-env-changed`
    /// directives are printed to stdout (enabled by default).
    #[must_use]
    pub const fn emit_cargo_directives(mut self, emit: bool) -> Self {
        self.emit_cargo_directives = emit;
        self
    }

    fn rerun_paths(
        abs_project_dir: &Path,
        cargo_manifest_dir: Option<&Path>,
        excluded_roots: &[&Path],
    ) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let watch_root = can_watch_app_project_root(abs_project_dir, excluded_roots);
        if watch_root {
            out.push(abs_project_dir.to_path_buf());
        }
        out.push(abs_project_dir.join("mix.exs"));
        let lock = abs_project_dir.join("mix.lock");
        if lock.exists() {
            out.push(lock);
        }
        for subdir in ["lib", "config", "priv", "src"] {
            let sub = abs_project_dir.join(subdir);
            if sub.exists() {
                collect_rerun_tree_filtered(
                    &sub,
                    None,
                    cargo_manifest_dir.or(Some(abs_project_dir)),
                    excluded_roots,
                    &mut out,
                );
            } else if !watch_root && subdir == "priv" {
                out.push(sub);
            }
        }
        out
    }

    /// Compile the Mix project under `staging_root` and write the validated ZIP
    /// archive to `output_zip`.
    ///
    /// # Errors
    ///
    /// Returns [`AppBuildError`] if the application identity is invalid, `mix`
    /// cannot be resolved or fails, the compiled application directory is
    /// missing, or archive validation fails.
    pub fn pack_to_dir(
        &self,
        staging_root: impl AsRef<Path>,
        output_zip: impl AsRef<Path>,
    ) -> Result<PathBuf, AppBuildError> {
        let staging_root = staging_root.as_ref();
        let output_zip = output_zip.as_ref();
        validate_identity(&self.name, &self.version)?;
        let abs_project_dir = absolutize_path(&self.project_dir)?;
        let abs_staging = absolutize_path(staging_root)?;
        let abs_output = absolutize_path(output_zip)?;

        if self.emit_cargo_directives {
            let cargo_manifest = std::env::var_os("CARGO_MANIFEST_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            let env_out = std::env::var_os("OUT_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            let mut excluded: Vec<&Path> = vec![abs_staging.as_path(), abs_output.as_path()];
            if let Some(ref o) = env_out {
                excluded.push(o.as_path());
            }
            emit_toolchain_rerun_hints();
            for path in Self::rerun_paths(&abs_project_dir, cargo_manifest.as_deref(), &excluded) {
                emit_rerun_path(&path);
            }
        }

        let mix = resolve_mix()?;
        let build_path = abs_staging
            .join("mix-build")
            .join(&self.name)
            .join(&self.mix_env);
        std::fs::create_dir_all(&build_path).map_err(|source| AppBuildError::Io {
            path: build_path.clone(),
            source,
        })?;

        run_tool(&mix, "mix", |cmd| {
            cmd.arg("compile")
                .current_dir(&abs_project_dir)
                .env("MIX_ENV", &self.mix_env)
                .env("MIX_BUILD_PATH", &build_path);
        })?;

        let app_dir = build_path.join("lib").join(&self.name);
        if !app_dir.join("ebin").is_dir() {
            return Err(AppBuildError::MissingApplicationDir {
                name: self.name.clone(),
                path: app_dir,
            });
        }
        let stage = ScopedStageDir::create(&abs_staging, &self.name)?;
        let staged_app = stage.path().join(&self.name);
        stage_normalized_application(&app_dir, &staged_app, true)?;
        let archive = pack_application_with_options(
            &self.name,
            &self.version,
            &staged_app,
            self.compression,
        )?;
        let _ = write_archive(&abs_output, &archive)?;
        Ok(output_zip.to_path_buf())
    }

    /// Compile the Mix project in a temporary staging directory that is removed
    /// on completion, and write the validated ZIP archive to `output_zip`.
    ///
    /// # Errors
    ///
    /// Returns [`AppBuildError`] if the application identity is invalid, `mix`
    /// cannot be resolved or fails, the compiled application directory is
    /// missing, or archive validation fails.
    pub fn pack_to_path(&self, output_zip: impl AsRef<Path>) -> Result<PathBuf, AppBuildError> {
        validate_identity(&self.name, &self.version)?;
        let temp_stage = ScopedStageDir::create(&std::env::temp_dir(), &self.name)?;
        self.pack_to_dir(temp_stage.path(), output_zip)
    }

    /// Compile the Mix project and pack the application into `$OUT_DIR/<filename>`.
    ///
    /// # Errors
    ///
    /// Returns [`AppBuildError`] if the application identity or relative output
    /// filename is invalid, `OUT_DIR` is unset, `mix compile` fails, or archive
    /// validation fails.
    pub fn pack_to_out_dir(&self, filename: impl AsRef<Path>) -> Result<PathBuf, AppBuildError> {
        validate_identity(&self.name, &self.version)?;
        let out = out_dir()?;
        let target = resolve_contained_out_path(&out, filename.as_ref())?;
        let staging = out.join(".dreamvm-build-stage").join("mix");
        self.pack_to_dir(&staging, &target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn erlang_app_compiles_real_erl_and_packs_valid_archive() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("rules");
        std::fs::create_dir_all(&src_dir).unwrap();
        let rule_erl = src_dir.join("discount_rule.erl");
        std::fs::write(
            &rule_erl,
            "-module(discount_rule).\n-export([apply_pct/2]).\napply_pct(Price, Pct) -> Price - (Price * Pct) div 100.\n",
        )
        .unwrap();

        let staging = tmp.path().join("staging");
        let zip_path = tmp.path().join("tenant_rules.zip");
        let written = ErlangApp::new("tenant_rules", "0.1.0")
            .sources([&rule_erl])
            .emit_cargo_directives(false)
            .pack_to_dir(&staging, &zip_path)
            .expect("ErlangApp must compile and pack real .erl source");
        assert_eq!(written, zip_path);

        let bytes = std::fs::read(&zip_path).unwrap();
        let app =
            dreamvm_core_code::EmbeddedApplication::from_zip_bytes("tenant_rules", "0.1.0", bytes)
                .expect("packed archive must validate as EmbeddedApplication");
        assert_eq!(app.name(), "tenant_rules");
        assert_eq!(app.version(), "0.1.0");
    }

    #[test]
    fn erlang_app_watches_sibling_hrl_headers_without_explicit_include_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let rules_dir = tmp.path().join("rules");
        std::fs::create_dir_all(&rules_dir).unwrap();
        let header = rules_dir.join("rules.hrl");
        let erl_a = rules_dir.join("rule_a.erl");
        let erl_b = rules_dir.join("rule_b.erl");
        let unrelated = rules_dir.join("notes.txt");

        std::fs::write(&header, "-define(BONUS, 7).\n").unwrap();
        std::fs::write(
            &erl_a,
            "-module(rule_a).\n-include(\"rules.hrl\").\n-export([val/0]).\nval() -> ?BONUS.\n",
        )
        .unwrap();
        std::fs::write(
            &erl_b,
            "-module(rule_b).\n-include(\"rules.hrl\").\n-export([val/0]).\nval() -> ?BONUS + 1.\n",
        )
        .unwrap();
        std::fs::write(&unrelated, "ignored").unwrap();

        let builder = ErlangApp::new("colocated_hrl", "0.1.0")
            .sources([&erl_a, &erl_b])
            .emit_cargo_directives(false);

        let watched = builder.rerun_paths(None, &[]);
        assert!(watched.contains(&erl_a));
        assert!(watched.contains(&erl_b));
        assert!(
            watched.contains(&rules_dir),
            "must watch source parent directory: {watched:?}"
        );
        assert!(
            watched.contains(&header),
            "must watch co-located .hrl header: {watched:?}"
        );
        assert!(!watched.contains(&unrelated));
        assert_eq!(
            watched.iter().filter(|p| *p == &rules_dir).count(),
            1,
            "shared parent directory must be deduplicated"
        );

        let zip_path = tmp.path().join("colocated_hrl.zip");
        builder
            .pack_to_dir(tmp.path().join("stage"), &zip_path)
            .expect("erlc must resolve co-located rules.hrl and pack cleanly");
    }

    #[test]
    fn erlang_app_renders_app_src_vsn_and_modules() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let rule_erl = src_dir.join("rule_alpha.erl");
        std::fs::write(
            &rule_erl,
            "-module(rule_alpha).\n-export([id/0]).\nid() -> alpha.\n",
        )
        .unwrap();
        let app_src = src_dir.join("rule_pkg.app.src");
        std::fs::write(
            &app_src,
            "{application, rule_pkg, [\n  {description, \"Rules\"},\n  {vsn, git},\n  {modules, []},\n  {registered, []},\n  {applications, [kernel, stdlib]}\n]}.\n",
        )
        .unwrap();

        let zip_path = tmp.path().join("rule_pkg.zip");
        ErlangApp::new("rule_pkg", "1.4.2")
            .source(&rule_erl)
            .app_file(&app_src)
            .emit_cargo_directives(false)
            .pack_to_dir(tmp.path().join("stage"), &zip_path)
            .expect(".app.src with {vsn, git} and {modules, []} must render and pack");

        let bytes = std::fs::read(&zip_path).unwrap();
        let app =
            dreamvm_core_code::EmbeddedApplication::from_zip_bytes("rule_pkg", "1.4.2", bytes)
                .expect("rendered .app must validate");
        let root = PathBuf::from(app.root());
        let bundle = dreamvm_core_code::ApplicationBundle::new([app]).unwrap();
        let mut code_path = dreamvm_core_code::CodePath::new();
        bundle.install(&mut code_path);
        let app_bytes = code_path
            .embedded_read_file(&root.join("ebin/rule_pkg.app"))
            .expect("ebin/rule_pkg.app present");
        let parsed = parse_app_resource(&app_bytes).expect("valid .app");
        assert_eq!(parsed.vsn, Some(Vsn::Literal("1.4.2".to_owned())));
        assert_eq!(
            parsed.modules,
            vec![Atom::from_utf8(b"rule_alpha").unwrap()]
        );
    }

    #[test]
    fn invalid_app_identity_and_escaping_output_paths_fail_before_touching_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let victim = tmp.path().join("victim");
        std::fs::create_dir_all(&victim).unwrap();
        let sentinel = victim.join("keep.txt");
        std::fs::write(&sentinel, "do not delete").unwrap();

        let staging = tmp.path().join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        let dummy_erl = tmp.path().join("m.erl");
        std::fs::write(&dummy_erl, "-module(m).\n").unwrap();

        let err = ErlangApp::new("../victim", "0.1.0")
            .source(&dummy_erl)
            .emit_cargo_directives(false)
            .pack_to_dir(&staging, tmp.path().join("out.zip"))
            .unwrap_err();
        assert!(matches!(err, AppBuildError::Pack(_)));
        assert!(
            sentinel.is_file(),
            "rejecting `../victim` must never delete sibling directory"
        );

        let out = tmp.path().join("out");
        assert!(resolve_contained_out_path(&out, Path::new("../escape.zip")).is_err());
        assert!(resolve_contained_out_path(&out, Path::new("/etc/escape.zip")).is_err());
        assert!(resolve_contained_out_path(&out, Path::new("")).is_err());
        assert_eq!(
            resolve_contained_out_path(&out, Path::new("nested/ok.zip")).unwrap(),
            out.join("nested/ok.zip")
        );
    }

    #[test]
    fn erlang_app_without_sources_fails_loudly() {
        let tmp = tempfile::tempdir().unwrap();
        let err = ErlangApp::new("empty_app", "0.1.0")
            .emit_cargo_directives(false)
            .pack_to_dir(tmp.path().join("staging"), tmp.path().join("empty.zip"))
            .unwrap_err();
        assert!(matches!(err, AppBuildError::NoSources { .. }));
    }

    #[test]
    fn mix_app_packs_real_mix_project_with_symlinked_priv_assets() {
        let elixir = dreamvm_test::toolchain::ElixirInstallation::discover()
            .expect("discover pinned Elixir toolchain");
        let otp = dreamvm_test::toolchain::OtpInstallation::discover()
            .expect("discover pinned OTP toolchain");
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("sample_mix");
        std::fs::create_dir_all(proj.join("lib")).unwrap();
        std::fs::create_dir_all(proj.join("priv/nested")).unwrap();
        std::fs::write(
            proj.join("mix.exs"),
            r#"defmodule SampleMix.MixProject do
  use Mix.Project
  def project do
    [
      app: :sample_mix,
      version: "0.2.0",
      elixir: "~> 1.15",
      deps: []
    ]
  end
  def application, do: [extra_applications: [:logger]]
end
"#,
        )
        .unwrap();
        std::fs::write(
            proj.join("lib/sample_mix.ex"),
            "defmodule SampleMix do\n  def greet, do: :ok\nend\n",
        )
        .unwrap();
        std::fs::write(proj.join("priv/data.txt"), "hello-priv-asset\n").unwrap();
        std::fs::write(proj.join("priv/nested/info.json"), "{\"ok\":true}\n").unwrap();

        let staging = tmp.path().join("mix-staging");
        let zip_path = tmp.path().join("sample_mix.zip");
        let _ = (&elixir, &otp);
        let written = MixApp::new("sample_mix", "0.2.0")
            .project_dir(&proj)
            .emit_cargo_directives(false)
            .pack_to_dir(&staging, &zip_path)
            .expect("MixApp must dereference Mix's priv symlink and pack archive");
        assert_eq!(written, zip_path);

        let bytes = std::fs::read(&zip_path).unwrap();
        let app =
            dreamvm_core_code::EmbeddedApplication::from_zip_bytes("sample_mix", "0.2.0", bytes)
                .expect("Mix archive with priv assets must validate");
        let root = PathBuf::from(app.root());
        let bundle = dreamvm_core_code::ApplicationBundle::new([app]).unwrap();
        let mut code_path = dreamvm_core_code::CodePath::new();
        bundle.install(&mut code_path);
        assert_eq!(
            code_path
                .embedded_read_file(&root.join("priv/data.txt"))
                .as_deref(),
            Some(&b"hello-priv-asset\n"[..])
        );
        assert_eq!(
            code_path
                .embedded_read_file(&root.join("priv/nested/info.json"))
                .as_deref(),
            Some(&b"{\"ok\":true}\n"[..])
        );
        assert!(
            code_path
                .embedded_read_file(&root.join("ebin/Elixir.SampleMix.beam"))
                .is_some()
        );
    }

    #[test]
    fn erlang_app_quotes_dashed_atoms_in_default_app_resource() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let dashed_erl = src_dir.join("with-dash.erl");
        std::fs::write(
            &dashed_erl,
            "-module('with-dash').\n-export([ping/0]).\nping() -> pong.\n",
        )
        .unwrap();

        let zip_path = tmp.path().join("pkg-with-dash.zip");
        ErlangApp::new("pkg-with-dash", "0.3.0")
            .source(&dashed_erl)
            .emit_cargo_directives(false)
            .pack_to_dir(tmp.path().join("stage"), &zip_path)
            .expect("default .app renderer must quote dashed app and module atoms");

        let bytes = std::fs::read(&zip_path).unwrap();
        let app =
            dreamvm_core_code::EmbeddedApplication::from_zip_bytes("pkg-with-dash", "0.3.0", bytes)
                .expect("packed archive with dashed module must validate");
        let root = PathBuf::from(app.root());
        let bundle = dreamvm_core_code::ApplicationBundle::new([app]).unwrap();
        let mut code_path = dreamvm_core_code::CodePath::new();
        bundle.install(&mut code_path);
        let app_bytes = code_path
            .embedded_read_file(&root.join("ebin/pkg-with-dash.app"))
            .expect("ebin/pkg-with-dash.app present");
        let parsed = parse_app_resource(&app_bytes).expect("rendered .app parses");
        assert_eq!(parsed.name, Atom::from_utf8(b"pkg-with-dash").unwrap());
        assert_eq!(parsed.modules, vec![Atom::from_utf8(b"with-dash").unwrap()]);
    }

    #[test]
    fn gleam_app_rerun_paths_watch_subproject_root_and_exclude_build_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let cargo_root = tmp.path().join("cargo_pkg");
        std::fs::create_dir_all(&cargo_root).unwrap();
        let proj = cargo_root.join("gleam_proj");
        std::fs::create_dir_all(proj.join("src")).unwrap();
        std::fs::create_dir_all(proj.join("test")).unwrap();
        std::fs::create_dir_all(proj.join("priv")).unwrap();
        std::fs::create_dir_all(proj.join("build/dev/erlang/gleam_proj/ebin")).unwrap();
        std::fs::write(proj.join("gleam.toml"), "name = \"gleam_proj\"\n").unwrap();
        std::fs::write(proj.join("manifest.toml"), "packages = []\n").unwrap();
        std::fs::write(proj.join("src/gleam_proj.gleam"), "pub fn main() { Nil }\n").unwrap();
        std::fs::write(proj.join("test/gleam_proj_test.gleam"), "").unwrap();
        std::fs::write(proj.join("priv/asset.txt"), "hi").unwrap();
        std::fs::write(
            proj.join("build/dev/erlang/gleam_proj/ebin/gleam_proj.app"),
            "",
        )
        .unwrap();

        let watched = GleamApp::rerun_paths(&proj, Some(&cargo_root), &[]);
        assert!(
            watched.contains(&proj),
            "subproject directory must be watched so creating priv/ or manifest.toml triggers Cargo: {watched:?}"
        );
        assert!(watched.contains(&proj.join("gleam.toml")));
        assert!(watched.contains(&proj.join("manifest.toml")));
        assert!(watched.contains(&proj.join("src/gleam_proj.gleam")));
        assert!(watched.contains(&proj.join("test/gleam_proj_test.gleam")));
        assert!(watched.contains(&proj.join("priv/asset.txt")));
        let build_dir = proj.join("build");
        assert!(
            watched.iter().all(|p| !p.starts_with(&build_dir)),
            "must not watch build/ artifacts: {watched:?}"
        );

        let colocated_target = proj.join("target/debug/build/pkg/out");
        std::fs::create_dir_all(&colocated_target).unwrap();
        let colocated_watched =
            GleamApp::rerun_paths(&proj, Some(&proj), &[colocated_target.as_path()]);
        assert!(
            !colocated_watched.contains(&proj),
            "must not watch project root when Cargo target/ lives inside it: {colocated_watched:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn mix_app_supports_relative_dreamvm_elixir_and_otp_roots_with_subdir_project() {
        const CHILD_SENTINEL: &str = "DREAMVM_BUILD_RELATIVE_MIX_ROOTS_CHILD";
        if std::env::var_os(CHILD_SENTINEL).is_some() {
            let written = MixApp::new("rel_mix", "0.1.0")
                .project_dir("nested/rel_mix")
                .emit_cargo_directives(false)
                .pack_to_dir(Path::new("mix-stage"), Path::new("rel_mix.zip"))
                .expect("MixApp with relative DREAMVM_ELIXIR_ROOT/DREAMVM_OTP_ROOT must succeed");
            assert!(written.exists());
            return;
        }

        let elixir = dreamvm_test::toolchain::ElixirInstallation::discover().unwrap();
        let otp = dreamvm_test::toolchain::OtpInstallation::discover().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(otp.root(), tmp.path().join("otp-link")).unwrap();
        std::os::unix::fs::symlink(elixir.root(), tmp.path().join("elixir-link")).unwrap();

        let proj = tmp.path().join("nested/rel_mix");
        std::fs::create_dir_all(proj.join("lib")).unwrap();
        std::fs::write(
            proj.join("mix.exs"),
            "defmodule RelMix.MixProject do\n  use Mix.Project\n  def project, do: [app: :rel_mix, version: \"0.1.0\", elixir: \"~> 1.15\", deps: []]\nend\n",
        )
        .unwrap();
        std::fs::write(proj.join("lib/rel_mix.ex"), "defmodule RelMix, do: nil\n").unwrap();

        let exe = std::env::current_exe().unwrap();
        let out = std::process::Command::new(exe)
            .current_dir(tmp.path())
            .args([
                "--exact",
                "tests::mix_app_supports_relative_dreamvm_elixir_and_otp_roots_with_subdir_project",
                "--nocapture",
            ])
            .env(CHILD_SENTINEL, "1")
            .env("DREAMVM_OTP_ROOT", "otp-link")
            .env("DREAMVM_ELIXIR_ROOT", "elixir-link")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "relative toolchain roots child failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn erlang_and_mix_apps_exclude_cargo_manifest_dir_target_build_and_out_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("cargo_pkg");
        let target_dir = pkg.join("target");
        let out_dir = target_dir.join("debug/build/cargo_pkg-abc/out");
        let mix_build = pkg.join("_build/prod");
        let mix_deps = pkg.join("deps/plug");
        std::fs::create_dir_all(&out_dir).unwrap();
        std::fs::create_dir_all(&mix_build).unwrap();
        std::fs::create_dir_all(&mix_deps).unwrap();
        std::fs::create_dir_all(pkg.join("lib")).unwrap();
        std::fs::create_dir_all(pkg.join("config")).unwrap();
        std::fs::create_dir_all(pkg.join("priv")).unwrap();
        std::fs::create_dir_all(pkg.join("src")).unwrap();

        let root_erl = pkg.join("root_mod.erl");
        let root_hrl = pkg.join("root_hdr.hrl");
        let out_hrl = out_dir.join("generated.hrl");
        std::fs::write(&root_erl, "-module(root_mod).\n").unwrap();
        std::fs::write(&root_hrl, "-define(K, 1).\n").unwrap();
        std::fs::write(&out_hrl, "-define(G, 2).\n").unwrap();
        std::fs::write(pkg.join("mix.exs"), "defmodule M, do: nil\n").unwrap();
        std::fs::write(pkg.join("mix.lock"), "%{}\n").unwrap();
        std::fs::write(pkg.join("lib/app.ex"), "defmodule A, do: nil\n").unwrap();
        std::fs::write(pkg.join("config/config.exs"), "import Config\n").unwrap();
        std::fs::write(pkg.join("priv/asset.txt"), "ok\n").unwrap();
        std::fs::write(pkg.join("src/helper.erl"), "-module(helper).\n").unwrap();

        let excluded = [out_dir.as_path()];
        let erl_watched = ErlangApp::new("root_mod", "0.1.0")
            .source(&root_erl)
            .include_dir(&pkg)
            .rerun_paths(Some(&pkg), &excluded);

        assert!(erl_watched.contains(&root_erl));
        assert!(erl_watched.contains(&root_hrl));
        assert!(
            !erl_watched.contains(&pkg),
            "ErlangApp must not watch CARGO_MANIFEST_DIR: {erl_watched:?}"
        );
        assert!(
            erl_watched.iter().all(|p| !p.starts_with(&target_dir)
                && !p.starts_with(&mix_build)
                && !p.starts_with(&mix_deps)
                && !p.starts_with(&out_dir)),
            "ErlangApp must not watch target/, _build/, deps/, or OUT_DIR: {erl_watched:?}"
        );

        let mix_watched = MixApp::rerun_paths(&pkg, Some(&pkg), &excluded);
        assert!(mix_watched.contains(&pkg.join("mix.exs")));
        assert!(mix_watched.contains(&pkg.join("mix.lock")));
        assert!(mix_watched.contains(&pkg.join("lib/app.ex")));
        assert!(mix_watched.contains(&pkg.join("config/config.exs")));
        assert!(mix_watched.contains(&pkg.join("priv/asset.txt")));
        assert!(mix_watched.contains(&pkg.join("src/helper.erl")));
        assert!(
            !mix_watched.contains(&pkg),
            "MixApp must not watch CARGO_MANIFEST_DIR / project_dir: {mix_watched:?}"
        );
        assert!(
            mix_watched.iter().all(|p| !p.starts_with(&target_dir)
                && !p.starts_with(&mix_build)
                && !p.starts_with(&mix_deps)
                && !p.starts_with(&out_dir)),
            "MixApp must not watch target/, _build/, deps/, or OUT_DIR: {mix_watched:?}"
        );
    }

    #[test]
    fn gleam_app_cargo_build_rebuilds_when_optional_priv_dir_is_created_and_stays_fresh() {
        const HELPER_MODE: &str = "DREAMVM_GLEAM_CARGO_BUILD_SCRIPT_MODE";
        if std::env::var_os(HELPER_MODE).is_some() {
            let zip_path = GleamApp::new("gleam_sub", "0.1.0")
                .project_dir("gleam_sub")
                .pack_to_out_dir("gleam_sub.zip")
                .expect("GleamApp::pack_to_out_dir inside build.rs must succeed");
            if let Ok(record_file) = std::env::var("DREAMVM_GLEAM_ZIP_RECORD") {
                std::fs::write(record_file, zip_path.to_string_lossy().as_bytes()).unwrap();
            }
            return;
        }

        if resolve_gleam().is_err() {
            return;
        }

        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("cargo_gleam_host");
        let gleam_dir = pkg.join("gleam_sub");
        std::fs::create_dir_all(pkg.join("src")).unwrap();
        std::fs::create_dir_all(gleam_dir.join("src")).unwrap();

        std::fs::write(
            pkg.join("Cargo.toml"),
            "[package]\nname = \"cargo_gleam_host\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        std::fs::write(pkg.join("src/lib.rs"), "pub fn ready() -> bool { true }\n").unwrap();
        std::fs::write(
            pkg.join("build.rs"),
            r#"fn main() {
    let helper = std::env::var("DREAMVM_BUILD_TEST_HELPER").unwrap();
    let out = std::process::Command::new(helper)
        .args([
            "--exact",
            "apps::tests::gleam_app_cargo_build_rebuilds_when_optional_priv_dir_is_created_and_stays_fresh",
            "--nocapture",
        ])
        .env("DREAMVM_GLEAM_CARGO_BUILD_SCRIPT_MODE", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "helper failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if line.starts_with("cargo:") {
            println!("{line}");
        }
    }
}
"#,
        )
        .unwrap();

        std::fs::write(
            gleam_dir.join("gleam.toml"),
            "name = \"gleam_sub\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(
            gleam_dir.join("src/gleam_sub.gleam"),
            "pub fn answer() -> Int { 42 }\n",
        )
        .unwrap();

        let helper_exe = std::env::current_exe().unwrap();
        let target_dir = tmp.path().join("cargo-target");
        let zip_record = tmp.path().join("zip_path.txt");
        let run_cargo_build = || -> std::process::Output {
            std::process::Command::new("cargo")
                .current_dir(&pkg)
                .args(["build", "-v"])
                .env("CARGO_TARGET_DIR", &target_dir)
                .env("DREAMVM_BUILD_TEST_HELPER", &helper_exe)
                .env("DREAMVM_GLEAM_ZIP_RECORD", &zip_record)
                .output()
                .expect("invoke cargo build")
        };

        // 1. Initial build without `gleam_sub/priv/`.
        let b1 = run_cargo_build();
        assert!(
            b1.status.success(),
            "build 1 failed:\n{}",
            String::from_utf8_lossy(&b1.stderr)
        );
        let zip_path = PathBuf::from(std::fs::read_to_string(&zip_record).unwrap());
        let app1 = dreamvm_core_code::EmbeddedApplication::from_zip_bytes(
            "gleam_sub",
            "0.1.0",
            std::fs::read(&zip_path).unwrap(),
        )
        .unwrap();
        assert_eq!(app1.name(), "gleam_sub");

        // 2. Second build with `priv/` still absent must stay `Fresh`.
        let b2 = run_cargo_build();
        assert!(b2.status.success());
        let b2_stderr = String::from_utf8_lossy(&b2.stderr);
        assert!(
            b2_stderr.contains("Fresh cargo_gleam_host"),
            "expected Fresh before priv creation, got:\n{b2_stderr}"
        );

        // 3. Create `gleam_sub/priv/asset.txt` for the first time and rebuild.
        // Sleep briefly past coarse filesystem mtime granularity if needed.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::create_dir_all(gleam_dir.join("priv")).unwrap();
        std::fs::write(gleam_dir.join("priv/asset.txt"), "hello from priv").unwrap();

        let b3 = run_cargo_build();
        assert!(
            b3.status.success(),
            "build 3 failed:\n{}",
            String::from_utf8_lossy(&b3.stderr)
        );
        let zip_bytes = std::fs::read(&zip_path).unwrap();
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes)).unwrap();
        let mut asset_contents = String::new();
        std::io::Read::read_to_string(
            &mut archive
                .by_name("priv/asset.txt")
                .expect("rebuilt archive must contain newly created priv/asset.txt"),
            &mut asset_contents,
        )
        .unwrap();
        assert_eq!(asset_contents, "hello from priv");

        // 4. Fourth no-op build after `priv/asset.txt` was packed must stay `Fresh`.
        let b4 = run_cargo_build();
        assert!(b4.status.success());
        let b4_stderr = String::from_utf8_lossy(&b4.stderr);
        assert!(
            b4_stderr.contains("Fresh cargo_gleam_host"),
            "expected Fresh after priv rebuild, got:\n{b4_stderr}"
        );
    }

    #[test]
    fn gleam_toml_rewrite_preserves_filepath_hex_constraint_and_rewrites_single_quoted_local_paths()
    {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let shared_lib = root.join("shared_lib");
        let dev_helper = root.join("dev_helper");
        let app_dir = root.join("main_app");
        std::fs::create_dir_all(&shared_lib).unwrap();
        std::fs::create_dir_all(&dev_helper).unwrap();
        std::fs::create_dir_all(&app_dir).unwrap();

        let raw_gleam_toml = r#"# path = "../comment_must_not_change"
name = "main_app"
version = "0.1.0"

[dependencies]
filepath = ">= 1.0.0 and < 2.0.0"
jsonpath = "~> 0.2"
shared_lib = { path = '../shared_lib' }

[dev-dependencies]
dev_helper = { path = "../dev_helper" }
"#;
        let rewritten =
            rewrite_gleam_toml_local_paths(raw_gleam_toml, &app_dir.join("gleam.toml"), &app_dir)
                .expect("valid gleam.toml must rewrite cleanly");
        let parsed: toml::Table = toml::from_str(&rewritten).unwrap();
        let deps = parsed["dependencies"].as_table().unwrap();
        assert_eq!(
            deps["filepath"].as_str(),
            Some(">= 1.0.0 and < 2.0.0"),
            "Hex dependency whose name contains 'path' must stay untouched: {rewritten}"
        );
        assert_eq!(deps["jsonpath"].as_str(), Some("~> 0.2"));
        let expected_shared = std::fs::canonicalize(&shared_lib).unwrap();
        assert_eq!(
            deps["shared_lib"]["path"].as_str(),
            Some(expected_shared.to_str().unwrap())
        );
        let dev_deps = parsed["dev-dependencies"].as_table().unwrap();
        let expected_dev = std::fs::canonicalize(&dev_helper).unwrap();
        assert_eq!(
            dev_deps["dev_helper"]["path"].as_str(),
            Some(expected_dev.to_str().unwrap())
        );

        let raw_manifest = r#"# Generated by Gleam
[[packages]]
name = "filepath"
version = "1.1.2"
build_tools = ["gleam"]
requirements = []
otp_app = "filepath"
source = "hex"
outer_checksum = "ABCDEF"

[[packages]]
name = "shared_lib"
version = "0.1.0"
build_tools = ["gleam"]
requirements = []
source = "local"
path = "../shared_lib"

[requirements]
filepath = { version = ">= 1.0.0 and < 2.0.0" }
shared_lib = { path = '../shared_lib' }
"#;
        let rewritten_manifest = rewrite_gleam_manifest_local_paths(
            raw_manifest,
            &app_dir.join("manifest.toml"),
            &app_dir,
        )
        .expect("valid manifest.toml must rewrite cleanly");
        let parsed_manifest: toml::Table = toml::from_str(&rewritten_manifest).unwrap();
        let pkgs = parsed_manifest["packages"].as_array().unwrap();
        assert!(pkgs[0].get("path").is_none());
        assert_eq!(
            pkgs[1]["path"].as_str(),
            Some(expected_shared.to_str().unwrap())
        );
        assert_eq!(
            parsed_manifest["requirements"]["shared_lib"]["path"].as_str(),
            Some(expected_shared.to_str().unwrap())
        );

        // Incremental `build/packages/<entry>` sync copies newly added child packages
        // even when `work_dir/build/packages` already exists from a previous build.
        let pkg_a = app_dir.join("build/packages/pkg_a/ebin");
        std::fs::create_dir_all(&pkg_a).unwrap();
        std::fs::write(pkg_a.join("pkg_a.app"), "{application, pkg_a, []}.\n").unwrap();
        std::fs::write(
            app_dir.join("gleam.toml"),
            "name = \"main_app\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        let work_dir = root.join("work_main_app");
        sync_gleam_workspace(&app_dir, &work_dir).unwrap();
        assert!(
            work_dir
                .join("build/packages/pkg_a/ebin/pkg_a.app")
                .is_file()
        );

        let pkg_b = app_dir.join("build/packages/pkg_b/ebin");
        std::fs::create_dir_all(&pkg_b).unwrap();
        std::fs::write(pkg_b.join("pkg_b.app"), "{application, pkg_b, []}.\n").unwrap();
        sync_gleam_workspace(&app_dir, &work_dir).unwrap();
        assert!(
            work_dir
                .join("build/packages/pkg_b/ebin/pkg_b.app")
                .is_file(),
            "incremental sync must copy newly added build/packages children"
        );
    }

    #[test]
    fn gleam_app_packs_project_with_single_quoted_local_path_dep_and_manifest_lockfile() {
        const CHILD_MODE: &str = "DREAMVM_GLEAM_LOCAL_DEP_OUT_DIR_CHILD";
        if std::env::var_os(CHILD_MODE).is_some() {
            let main_dir = PathBuf::from(std::env::var_os("DREAMVM_GLEAM_MAIN_DIR").unwrap());
            let packed = GleamApp::new("main_app", "0.1.0")
                .project_dir(&main_dir)
                .emit_cargo_directives(false)
                .pack_to_out_dir("main_app.ez")
                .expect(
                    "GleamApp::pack_to_out_dir with local path dep + manifest.toml must succeed",
                );
            assert!(packed.is_file());
            return;
        }

        let Ok(gleam) = resolve_gleam() else {
            return;
        };

        let tmp = tempfile::tempdir().unwrap();
        let local_dep = tmp.path().join("local_dep");
        let main_app = tmp.path().join("main_app");
        std::fs::create_dir_all(local_dep.join("src")).unwrap();
        std::fs::create_dir_all(main_app.join("src")).unwrap();

        std::fs::write(
            local_dep.join("gleam.toml"),
            "name = \"local_dep\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(
            local_dep.join("src/local_dep.gleam"),
            "pub fn tag() -> String { \"from_local_dep\" }\n",
        )
        .unwrap();

        std::fs::write(
            main_app.join("gleam.toml"),
            "name = \"main_app\"\nversion = \"0.1.0\"\n\n[dependencies]\nlocal_dep = { path = '../local_dep' }\n",
        )
        .unwrap();
        std::fs::write(
            main_app.join("src/main_app.gleam"),
            "import local_dep\npub fn banner() -> String { local_dep.tag() }\n",
        )
        .unwrap();

        // Generate a real Gleam `manifest.toml` lockfile with relative `../local_dep`
        // entries, then delete `build/` so `GleamApp::pack_to_out_dir` builds cold
        // against the committed `manifest.toml`!
        run_tool(&gleam, "gleam", |cmd| {
            cmd.args(["build", "--target", "erlang"])
                .current_dir(&main_app);
        })
        .expect("initial gleam build to materialize manifest.toml");
        assert!(main_app.join("manifest.toml").is_file());
        std::fs::remove_dir_all(main_app.join("build")).unwrap();

        let canon_local_dep = std::fs::canonicalize(&local_dep).unwrap();
        let watched = GleamApp::rerun_paths(&main_app, None, &[]);
        assert!(watched.contains(&canon_local_dep));
        assert!(watched.contains(&canon_local_dep.join("gleam.toml")));
        assert!(watched.contains(&canon_local_dep.join("src/local_dep.gleam")));

        let dep_target = canon_local_dep.join("target");
        std::fs::create_dir_all(&dep_target).unwrap();
        let watched_with_target = GleamApp::rerun_paths(&main_app, None, &[]);
        assert!(
            watched_with_target.contains(&canon_local_dep.join("priv")),
            "GleamApp::rerun_paths must watch local_dep/priv when local_dep root is excluded: {watched_with_target:?}"
        );
        std::fs::remove_dir_all(&dep_target).unwrap();

        let out_dir = tmp.path().join("cargo-out");
        std::fs::create_dir_all(&out_dir).unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "apps::tests::gleam_app_packs_project_with_single_quoted_local_path_dep_and_manifest_lockfile",
                "--nocapture",
            ])
            .env(CHILD_MODE, "1")
            .env("DREAMVM_GLEAM_MAIN_DIR", &main_app)
            .env("OUT_DIR", &out_dir)
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "pack_to_out_dir child failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );

        let ez_bytes = std::fs::read(out_dir.join("main_app.ez")).unwrap();
        let app =
            dreamvm_core_code::EmbeddedApplication::from_zip_bytes("main_app", "0.1.0", ez_bytes)
                .unwrap();
        assert_eq!(app.name(), "main_app");
    }

    #[test]
    fn gleam_app_colocated_in_tree_target_rebuilds_on_first_priv_creation_and_stays_fresh() {
        const HELPER_MODE: &str = "DREAMVM_GLEAM_IN_TREE_TARGET_SCRIPT_MODE";
        if std::env::var_os(HELPER_MODE).is_some() {
            let ez_path = GleamApp::new("colocated_gleam", "0.1.0")
                .pack_to_out_dir("colocated_gleam.ez")
                .expect("colocated GleamApp::pack_to_out_dir must succeed");
            if let Ok(record_file) = std::env::var("DREAMVM_GLEAM_EZ_RECORD") {
                std::fs::write(record_file, ez_path.to_string_lossy().as_bytes()).unwrap();
            }
            return;
        }

        if resolve_gleam().is_err() {
            return;
        }

        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("colocated_gleam");
        std::fs::create_dir_all(pkg.join("src")).unwrap();
        // Cargo's `target/` directory lives directly inside the Gleam project root!
        let in_tree_target = pkg.join("target");

        std::fs::write(
            pkg.join("Cargo.toml"),
            "[package]\nname = \"colocated_gleam\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        std::fs::write(pkg.join("src/lib.rs"), "pub fn ok() -> bool { true }\n").unwrap();
        std::fs::write(
            pkg.join("gleam.toml"),
            "name = \"colocated_gleam\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(
            pkg.join("src/colocated_gleam.gleam"),
            "pub fn value() -> Int { 7 }\n",
        )
        .unwrap();
        std::fs::write(
            pkg.join("build.rs"),
            r#"fn main() {
    let helper = std::env::var("DREAMVM_BUILD_TEST_HELPER").unwrap();
    let out = std::process::Command::new(helper)
        .args([
            "--exact",
            "apps::tests::gleam_app_colocated_in_tree_target_rebuilds_on_first_priv_creation_and_stays_fresh",
            "--nocapture",
        ])
        .env("DREAMVM_GLEAM_IN_TREE_TARGET_SCRIPT_MODE", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "helper failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if line.starts_with("cargo:") {
            println!("{line}");
        }
    }
}
"#,
        )
        .unwrap();

        let helper_exe = std::env::current_exe().unwrap();
        let ez_record = tmp.path().join("ez_path.txt");
        let run_cargo_build = || -> std::process::Output {
            std::process::Command::new("cargo")
                .current_dir(&pkg)
                .args(["build", "-v"])
                .env("CARGO_TARGET_DIR", &in_tree_target)
                .env("DREAMVM_BUILD_TEST_HELPER", &helper_exe)
                .env("DREAMVM_GLEAM_EZ_RECORD", &ez_record)
                .output()
                .expect("invoke cargo build")
        };

        // Build #1: `priv/` does not exist yet; `target/` is created inside `pkg`.
        let b1 = run_cargo_build();
        assert!(
            b1.status.success(),
            "build 1 failed:\n{}",
            String::from_utf8_lossy(&b1.stderr)
        );
        let ez_path = PathBuf::from(std::fs::read_to_string(&ez_record).unwrap());
        assert!(ez_path.starts_with(&in_tree_target));

        // Create `priv/asset.txt` for the first time; Build #2 must rebuild and pack it!
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::create_dir_all(pkg.join("priv")).unwrap();
        std::fs::write(pkg.join("priv/asset.txt"), "in-tree priv payload").unwrap();

        let b2 = run_cargo_build();
        assert!(
            b2.status.success(),
            "build 2 failed:\n{}",
            String::from_utf8_lossy(&b2.stderr)
        );
        let b2_stderr = String::from_utf8_lossy(&b2.stderr);
        assert!(
            !b2_stderr.contains("Fresh colocated_gleam"),
            "expected rebuild when creating first priv/asset.txt, got:\n{b2_stderr}"
        );
        let ez_bytes = std::fs::read(&ez_path).unwrap();
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(ez_bytes)).unwrap();
        let mut asset_body = String::new();
        std::io::Read::read_to_string(
            &mut archive
                .by_name("priv/asset.txt")
                .expect("rebuilt .ez archive must contain newly created priv/asset.txt"),
            &mut asset_body,
        )
        .unwrap();
        assert_eq!(asset_body, "in-tree priv payload");

        // Build #3: no changes -> Cargo must report `Fresh`!
        let b3 = run_cargo_build();
        assert!(b3.status.success());
        let b3_stderr = String::from_utf8_lossy(&b3.stderr);
        assert!(
            b3_stderr.contains("Fresh colocated_gleam"),
            "expected Fresh on build 3 with in-tree target/, got:\n{b3_stderr}"
        );
    }

    #[test]
    fn rebar_app_builder_config_and_validation_reject_traversal_inputs() {
        let tmp = tempfile::tempdir().unwrap();
        let out_zip = tmp.path().join("rebar_out.zip");

        let configured = RebarApp::new(tmp.path())
            .name("my_rebar_app")
            .version("1.2.3")
            .profile("prod")
            .compression(ArchiveCompression::Stored)
            .emit_cargo_directives(false);
        assert_eq!(configured.name.as_deref(), Some("my_rebar_app"));
        assert_eq!(configured.version.as_deref(), Some("1.2.3"));
        assert_eq!(configured.profile, "prod");
        assert_eq!(configured.compression, ArchiveCompression::Stored);
        assert!(!configured.emit_cargo_directives);
        assert!(configured.validate_config().is_ok());

        // Reject `../bad` name independently (even when `version` is `None`).
        let bad_name = RebarApp::new(tmp.path())
            .name("../bad")
            .emit_cargo_directives(false);
        assert!(matches!(
            bad_name.pack_to_path(&out_zip),
            Err(AppBuildError::Pack(PackApplicationError::Validate(_)))
        ));
        assert!(matches!(
            bad_name.pack_to_dir(tmp.path().join("stage"), &out_zip),
            Err(AppBuildError::Pack(PackApplicationError::Validate(_)))
        ));

        // Reject `../bad` version independently (even when `name` is `None`).
        let bad_version = RebarApp::new(tmp.path())
            .version("../bad")
            .emit_cargo_directives(false);
        assert!(matches!(
            bad_version.pack_to_path(&out_zip),
            Err(AppBuildError::Pack(PackApplicationError::Validate(_)))
        ));

        // Reject `../bad` profile before staging or spawning rebar3.
        let bad_profile = RebarApp::new(tmp.path())
            .name("good_app")
            .profile("../bad")
            .emit_cargo_directives(false);
        assert!(matches!(
            bad_profile.pack_to_path(&out_zip),
            Err(AppBuildError::InvalidOutputPath { .. })
        ));
        assert!(matches!(
            bad_profile.pack_to_dir(tmp.path().join("stage"), &out_zip),
            Err(AppBuildError::InvalidOutputPath { .. })
        ));

        // ErlangApp / GleamApp / MixApp also reject invalid names before creating temp stage dirs.
        assert!(matches!(
            ErlangApp::new("../bad", "1.0.0").pack_to_path(&out_zip),
            Err(AppBuildError::Pack(PackApplicationError::Validate(_)))
        ));
        assert!(matches!(
            GleamApp::new("../bad", "1.0.0").pack_to_path(&out_zip),
            Err(AppBuildError::Pack(PackApplicationError::Validate(_)))
        ));
        assert!(matches!(
            MixApp::new("../bad", "1.0.0").pack_to_path(&out_zip),
            Err(AppBuildError::Pack(PackApplicationError::Validate(_)))
        ));
    }
}
