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

use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};

use crate::core_build::{PackApplicationError, pack_application};
use crate::toolchain::{
    ToolInvocation, ToolchainError, emit_toolchain_rerun_hints, resolve_erlc, resolve_gleam,
    resolve_mix,
};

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

fn emit_rerun_path(path: &Path) {
    println!("cargo:rerun-if-changed={}", path.display());
}

fn emit_rerun_tree(dir: &Path, extensions: Option<&[&str]>) {
    if !dir.exists() {
        return;
    }
    emit_rerun_path(dir);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    children.sort();
    for child in children {
        if child.is_dir() {
            emit_rerun_tree(&child, extensions);
        } else if child.is_file() {
            let matches_ext = match extensions {
                None => true,
                Some(exts) => child
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| exts.contains(&e)),
            };
            if matches_ext {
                emit_rerun_path(&child);
            }
        }
    }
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
    if let Some(parent) = output_zip.parent() {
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
    app_file: Option<PathBuf>,
    rebar_config: Option<PathBuf>,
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
            app_file: None,
            rebar_config: None,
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

    /// Provide an explicit `.app` or `.app.src` resource file instead of
    /// generating a minimal default `<name>.app`.
    #[must_use]
    pub fn app_file(mut self, path: impl AsRef<Path>) -> Self {
        self.app_file = Some(path.as_ref().to_path_buf());
        self
    }

    /// Track an optional `rebar.config` file for `cargo:rerun-if-changed`.
    #[must_use]
    pub fn rebar_config(mut self, path: impl AsRef<Path>) -> Self {
        self.rebar_config = Some(path.as_ref().to_path_buf());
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

    /// Compile all declared `.erl` sources, stage the OTP application under
    /// `staging_root/<name>`, and write the validated ZIP archive to `output_zip`.
    ///
    /// # Errors
    ///
    /// Returns [`AppBuildError`] if no sources are configured, `erlc` cannot be
    /// resolved or fails, or archive validation fails.
    pub fn pack_to_dir(
        &self,
        staging_root: &Path,
        output_zip: &Path,
    ) -> Result<PathBuf, AppBuildError> {
        if self.emit_cargo_directives {
            emit_toolchain_rerun_hints();
            for src in &self.sources {
                emit_rerun_path(src);
            }
            for inc in &self.include_dirs {
                emit_rerun_tree(inc, Some(&["hrl"]));
            }
            if let Some(ref app) = self.app_file {
                emit_rerun_path(app);
            }
            if let Some(ref rebar) = self.rebar_config {
                emit_rerun_path(rebar);
            }
        }

        if self.sources.is_empty() {
            return Err(AppBuildError::NoSources {
                name: self.name.clone(),
            });
        }

        let erlc = resolve_erlc()?;
        let app_root = staging_root.join(&self.name);
        let ebin = app_root.join("ebin");
        if app_root.exists() {
            std::fs::remove_dir_all(&app_root).map_err(|source| AppBuildError::Io {
                path: app_root.clone(),
                source,
            })?;
        }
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

        let target_app = ebin.join(format!("{}.app", self.name));
        if let Some(ref src_app) = self.app_file {
            std::fs::copy(src_app, &target_app).map_err(|source| AppBuildError::Io {
                path: src_app.clone(),
                source,
            })?;
        } else {
            let mut modules: Vec<String> = self
                .sources
                .iter()
                .filter_map(|p| p.file_stem().and_then(|s| s.to_str()).map(str::to_owned))
                .collect();
            modules.sort();
            modules.dedup();
            let mut app_text = String::new();
            let _ = writeln!(app_text, "{{application, {}, [", self.name);
            let _ = writeln!(app_text, "  {{description, {:?}}},", self.name);
            let _ = writeln!(app_text, "  {{vsn, {:?}}},", self.version);
            let _ = writeln!(app_text, "  {{modules, [{}]}},", modules.join(", "));
            let _ = writeln!(app_text, "  {{registered, []}},");
            let _ = writeln!(app_text, "  {{applications, [kernel, stdlib]}}");
            let _ = writeln!(app_text, "]}}.");
            std::fs::write(&target_app, app_text).map_err(|source| AppBuildError::Io {
                path: target_app.clone(),
                source,
            })?;
        }

        let archive = pack_application(&self.name, &self.version, &app_root)?;
        write_archive(output_zip, &archive)
    }

    /// Compile and pack the application into `$OUT_DIR/<filename>`.
    ///
    /// # Errors
    ///
    /// Returns [`AppBuildError`] if `OUT_DIR` is unset, compilation fails, or
    /// archive validation fails.
    pub fn pack_to_out_dir(&self, filename: impl AsRef<Path>) -> Result<PathBuf, AppBuildError> {
        let out = out_dir()?;
        let staging = out.join(".dreamvm-build").join("erlang");
        self.pack_to_dir(&staging, &out.join(filename))
    }
}

// ---------------------------------------------------------------------------
// GleamApp
// ---------------------------------------------------------------------------

/// Fluent `build.rs` builder that builds a Gleam Erlang target project and
/// packs its compiled OTP application archive into `OUT_DIR`.
#[derive(Debug, Clone)]
pub struct GleamApp {
    name: String,
    version: String,
    project_dir: PathBuf,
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
            emit_cargo_directives: true,
        }
    }

    /// Set the directory containing `gleam.toml` (defaults to `.`).
    #[must_use]
    pub fn project_dir(mut self, dir: impl AsRef<Path>) -> Self {
        self.project_dir = dir.as_ref().to_path_buf();
        self
    }

    /// Control whether `cargo:rerun-if-changed` / `cargo:rerun-if-env-changed`
    /// directives are printed to stdout (enabled by default).
    #[must_use]
    pub const fn emit_cargo_directives(mut self, emit: bool) -> Self {
        self.emit_cargo_directives = emit;
        self
    }

    /// Build the Gleam project and write the validated ZIP archive to `output_zip`.
    ///
    /// # Errors
    ///
    /// Returns [`AppBuildError`] if `gleam` cannot be resolved or fails, the
    /// compiled application directory is missing, or archive validation fails.
    pub fn pack_to_path(&self, output_zip: &Path) -> Result<PathBuf, AppBuildError> {
        if self.emit_cargo_directives {
            emit_toolchain_rerun_hints();
            emit_rerun_path(&self.project_dir.join("gleam.toml"));
            let manifest = self.project_dir.join("manifest.toml");
            if manifest.exists() {
                emit_rerun_path(&manifest);
            }
            emit_rerun_tree(&self.project_dir.join("src"), None);
        }

        let gleam = resolve_gleam()?;
        run_tool(&gleam, "gleam", |cmd| {
            cmd.args(["build", "--target", "erlang"])
                .current_dir(&self.project_dir);
        })?;

        let app_dir = self
            .project_dir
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
        let archive = pack_application(&self.name, &self.version, &app_dir)?;
        write_archive(output_zip, &archive)
    }

    /// Build the Gleam project and pack the application into `$OUT_DIR/<filename>`.
    ///
    /// # Errors
    ///
    /// Returns [`AppBuildError`] if `OUT_DIR` is unset, `gleam build` fails, or
    /// archive validation fails.
    pub fn pack_to_out_dir(&self, filename: impl AsRef<Path>) -> Result<PathBuf, AppBuildError> {
        let out = out_dir()?;
        self.pack_to_path(&out.join(filename))
    }
}

// ---------------------------------------------------------------------------
// MixApp
// ---------------------------------------------------------------------------

/// Fluent `build.rs` builder that compiles an Elixir Mix application into a
/// staging `MIX_BUILD_PATH` and packs its OTP application archive into `OUT_DIR`.
#[derive(Debug, Clone)]
pub struct MixApp {
    name: String,
    version: String,
    project_dir: PathBuf,
    mix_env: String,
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

    /// Control whether `cargo:rerun-if-changed` / `cargo:rerun-if-env-changed`
    /// directives are printed to stdout (enabled by default).
    #[must_use]
    pub const fn emit_cargo_directives(mut self, emit: bool) -> Self {
        self.emit_cargo_directives = emit;
        self
    }

    /// Compile the Mix project under `staging_root` and write the validated ZIP
    /// archive to `output_zip`.
    ///
    /// # Errors
    ///
    /// Returns [`AppBuildError`] if `mix` cannot be resolved or fails, the
    /// compiled application directory is missing, or archive validation fails.
    pub fn pack_to_dir(
        &self,
        staging_root: &Path,
        output_zip: &Path,
    ) -> Result<PathBuf, AppBuildError> {
        if self.emit_cargo_directives {
            emit_toolchain_rerun_hints();
            emit_rerun_path(&self.project_dir.join("mix.exs"));
            let lock = self.project_dir.join("mix.lock");
            if lock.exists() {
                emit_rerun_path(&lock);
            }
            emit_rerun_tree(&self.project_dir.join("config"), None);
            emit_rerun_tree(&self.project_dir.join("lib"), None);
        }

        let mix = resolve_mix()?;
        let build_path = staging_root.join(&self.name).join(&self.mix_env);
        std::fs::create_dir_all(&build_path).map_err(|source| AppBuildError::Io {
            path: build_path.clone(),
            source,
        })?;

        run_tool(&mix, "mix", |cmd| {
            cmd.arg("compile")
                .current_dir(&self.project_dir)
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
        let archive = pack_application(&self.name, &self.version, &app_dir)?;
        write_archive(output_zip, &archive)
    }

    /// Compile the Mix project and pack the application into `$OUT_DIR/<filename>`.
    ///
    /// # Errors
    ///
    /// Returns [`AppBuildError`] if `OUT_DIR` is unset, `mix compile` fails, or
    /// archive validation fails.
    pub fn pack_to_out_dir(&self, filename: impl AsRef<Path>) -> Result<PathBuf, AppBuildError> {
        let out = out_dir()?;
        let staging = out.join(".dreamvm-build").join("mix");
        self.pack_to_dir(&staging, &out.join(filename))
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
    fn erlang_app_without_sources_fails_loudly() {
        let tmp = tempfile::tempdir().unwrap();
        let err = ErlangApp::new("empty_app", "0.1.0")
            .emit_cargo_directives(false)
            .pack_to_dir(&tmp.path().join("staging"), &tmp.path().join("empty.zip"))
            .unwrap_err();
        assert!(matches!(err, AppBuildError::NoSources { .. }));
    }
}
