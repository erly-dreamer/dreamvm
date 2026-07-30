//! Locate the OTP and Elixir installations used by DREAM's toolchain-backed
//! tests.
//!
//! This is test infrastructure, excluded from the production dependency
//! graph. Add `dreamvm-test-toolchain` to `[dev-dependencies]` when a test
//! needs to resolve an OTP executable, list installed application `ebin`
//! directories, or find one named application.
//!
//! # Quick start
//!
//! ```no_run
//! # fn main() -> Result<(), dreamvm_test_toolchain::OtpToolchainError> {
//! use dreamvm_test_toolchain::OtpInstallation;
//!
//! let otp = OtpInstallation::discover()?;
//! let _erlc = otp.executable("erlc")?;
//! let _stdlib = otp.app_ebin("stdlib")?;
//! # Ok(())
//! # }
//! ```
//!
//! # Background
//!
//! DREAM's reference OTP version is pinned in the workspace `mise.toml`, and
//! committed fixture and oracle provenance record that version. This crate
//! locates an installation of that toolchain without assuming a package
//! manager or a contributor's home directory: [`OtpInstallation::discover`]
//! checks `DREAM_OTP_ROOT`, then asks the `erl` on `PATH` for
//! `code:root_dir()`; [`ElixirInstallation::discover`] checks
//! `DREAM_ELIXIR_ROOT`, then resolves the `elixir` executable on `PATH`. It does
//! not select or verify the version. An explicit `DREAM_OTP_ROOT` is still
//! useful for targeted compatibility work against a non-default installation.
//!
//! # Main entry points
//!
//! - [`OtpInstallation`] resolves an OTP root, its `bin` executables, and its
//!   application `ebin` directories.
//! - [`ElixirInstallation`] resolves an Elixir root and its application
//!   `ebin` directories.
//! - `discover()` on either type reads the environment and `PATH`;
//!   `from_root()` selects an explicit root without environment access.
//!
//! # Related crates
//!
//! `dreamvm-test` is the public test facade; its `Vm::with_otp` and
//! `otp_root` helpers build on [`OtpInstallation::discover`]. This crate
//! exists separately so low-level crates such as `dreamvm` can reach
//! discovery without a dependency cycle through the facade.
//!
//! # Runtime stance
//!
//! Synchronous. OTP discovery shells out to `erl` when the environment
//! variable is unset; Elixir discovery and the explicit-root inspectors use
//! filesystem reads. The crate creates no async runtime. There are no Cargo
//! feature flags.

use std::path::{Path, PathBuf};
use std::process::Command;

/// A discovered or explicitly selected OTP installation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OtpInstallation {
    root: PathBuf,
}

/// A discovered or explicitly selected Elixir installation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ElixirInstallation {
    root: PathBuf,
}

impl ElixirInstallation {
    /// Find an Elixir installation from `DREAM_ELIXIR_ROOT` or `elixir` on
    /// `PATH`.
    ///
    /// The PATH probe resolves the real `elixir` executable and derives the
    /// installation root from its `<root>/bin/elixir` location. An invalid
    /// environment root does not hide a usable executable.
    ///
    /// # Errors
    ///
    /// Returns [`ElixirToolchainError::Discovery`] when neither source
    /// identifies an on-disk Elixir root.
    pub fn discover() -> Result<Self, ElixirToolchainError> {
        let environment_root = std::env::var_os("DREAM_ELIXIR_ROOT").map(PathBuf::from);
        if let Some(root) = environment_root.as_deref()
            && is_elixir_root(root)
        {
            return Ok(Self {
                root: root.to_path_buf(),
            });
        }

        let elixir_result = query_elixir_root();
        if let Ok(root) = elixir_result {
            return Ok(Self { root });
        }

        Err(ElixirToolchainError::Discovery {
            environment_root,
            elixir_error: elixir_result.expect_err("the success case returned above"),
        })
    }

    /// Select a known Elixir root without reading environment variables or
    /// `PATH`.
    ///
    /// # Errors
    ///
    /// Returns [`ElixirToolchainError::InvalidRoot`] when `root` is not a
    /// directory.
    pub fn from_root(root: impl Into<PathBuf>) -> Result<Self, ElixirToolchainError> {
        let root = root.into();
        if !root.is_dir() {
            return Err(ElixirToolchainError::InvalidRoot(root));
        }
        Ok(Self { root })
    }

    /// Return the selected Elixir root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Return all installed Elixir application `ebin` directories in stable
    /// order.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the installation's `lib` directory cannot be
    /// read, or [`ElixirToolchainError::EmptyCodePath`] when it contains no
    /// application code directories.
    pub fn ebin_dirs(&self) -> Result<Vec<PathBuf>, ElixirToolchainError> {
        collect_ebin_dirs(&self.root).map_err(ElixirToolchainError::from)
    }
}

impl OtpInstallation {
    /// Find an OTP installation from `DREAM_OTP_ROOT` or the `erl` on `PATH`.
    ///
    /// An invalid `DREAM_OTP_ROOT` does not hide a usable `erl`; both failures
    /// are retained in the final diagnostic when discovery fails.
    ///
    /// # Errors
    ///
    /// Returns [`OtpToolchainError::Discovery`] when neither source identifies
    /// an on-disk OTP root.
    pub fn discover() -> Result<Self, OtpToolchainError> {
        let environment_root = std::env::var_os("DREAM_OTP_ROOT").map(PathBuf::from);
        if let Some(root) = environment_root.as_deref()
            && root.is_dir()
        {
            return Ok(Self {
                root: root.to_path_buf(),
            });
        }

        let erl_result = query_erl_root();
        if let Ok(root) = erl_result {
            return Ok(Self { root });
        }

        Err(OtpToolchainError::Discovery {
            environment_root,
            erl_error: erl_result.expect_err("the success case returned above"),
        })
    }

    /// Select a known OTP root without reading environment variables or PATH.
    ///
    /// # Errors
    ///
    /// Returns [`OtpToolchainError::InvalidRoot`] when `root` is not a
    /// directory.
    pub fn from_root(root: impl Into<PathBuf>) -> Result<Self, OtpToolchainError> {
        let root = root.into();
        if !root.is_dir() {
            return Err(OtpToolchainError::InvalidRoot(root));
        }
        Ok(Self { root })
    }

    /// Return the selected OTP root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Find an executable under the installation's `bin` directory.
    ///
    /// `name` is a bare tool name such as `erlc` or `escript`.
    ///
    /// # Errors
    ///
    /// Returns [`OtpToolchainError::MissingExecutable`] when the path is not a
    /// regular file.
    pub fn executable(&self, name: &str) -> Result<PathBuf, OtpToolchainError> {
        let path = self.root.join("bin").join(name);
        if !path.is_file() {
            return Err(OtpToolchainError::MissingExecutable {
                name: name.to_owned(),
                root: self.root.clone(),
            });
        }
        Ok(path)
    }

    /// Return all installed OTP application `ebin` directories in stable order.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the installation's `lib` directory cannot be
    /// read, or [`OtpToolchainError::EmptyCodePath`] when it contains no
    /// application code directories.
    pub fn ebin_dirs(&self) -> Result<Vec<PathBuf>, OtpToolchainError> {
        collect_ebin_dirs(&self.root).map_err(OtpToolchainError::from)
    }

    /// Find one installed OTP application's `ebin` directory.
    ///
    /// `app` is the application name without a version suffix, such as
    /// `stdlib` or `compiler`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the installation's `lib` directory cannot be
    /// read, or [`OtpToolchainError::MissingApplication`] when no matching
    /// application is installed.
    pub fn app_ebin(&self, app: &str) -> Result<PathBuf, OtpToolchainError> {
        let lib = self.root.join("lib");
        let entries = std::fs::read_dir(&lib)
            .map_err(|source| OtpToolchainError::ReadDir { path: lib, source })?;
        let versioned_prefix = format!("{app}-");
        entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name == app || name.starts_with(&versioned_prefix))
                    && path.join("ebin").is_dir()
            })
            .map(|path| path.join("ebin"))
            .ok_or_else(|| OtpToolchainError::MissingApplication {
                app: app.to_owned(),
                root: self.root.clone(),
            })
    }
}

/// Failure while selecting or inspecting an OTP installation.
#[derive(Debug, thiserror::Error)]
pub enum OtpToolchainError {
    /// Neither configured discovery source identified a usable root.
    #[error(
        "no usable OTP installation found ({environment_detail}; querying `erl` on PATH failed: \
         {erl_error}); set DREAM_OTP_ROOT=<path> or put the `mise.toml`-pinned `erl` on PATH",
        environment_detail = environment_root.as_ref().map_or_else(
            || "DREAM_OTP_ROOT is unset".to_owned(),
            |root| format!("DREAM_OTP_ROOT={} is not a directory", root.display()),
        )
    )]
    Discovery {
        /// The configured root, when the environment variable was set.
        environment_root: Option<PathBuf>,
        /// Why the fallback `erl` query failed.
        erl_error: String,
    },

    /// An explicit root is not a directory.
    #[error("OTP root {} is not a directory", .0.display())]
    InvalidRoot(PathBuf),

    /// A required reference executable is absent.
    #[error(
        "OTP executable `{name}` is missing under {}; install the `mise.toml`-pinned OTP toolchain",
        root.display()
    )]
    MissingExecutable {
        /// Bare executable name.
        name: String,
        /// Selected OTP root.
        root: PathBuf,
    },

    /// The installation's library directory could not be inspected.
    #[error("cannot read OTP application directory {}: {source}", path.display())]
    ReadDir {
        /// Directory that could not be read.
        path: PathBuf,
        /// Filesystem failure.
        #[source]
        source: std::io::Error,
    },

    /// No OTP applications exposed an `ebin` directory.
    #[error("OTP root {} has no lib/*/ebin directories", .0.display())]
    EmptyCodePath(PathBuf),

    /// A named OTP application is absent.
    #[error("OTP application `{app}` is not installed under {}", root.display())]
    MissingApplication {
        /// Application name without a version suffix.
        app: String,
        /// Selected OTP root.
        root: PathBuf,
    },
}

/// Failure while selecting or inspecting an Elixir installation.
#[derive(Debug, thiserror::Error)]
pub enum ElixirToolchainError {
    /// Neither configured discovery source identified a usable root.
    #[error(
        "no usable Elixir installation found ({environment_detail}; querying `elixir` on PATH \
         failed: {elixir_error}); set DREAM_ELIXIR_ROOT=<path> or put the `mise.toml`-pinned \
         `elixir` on PATH",
        environment_detail = environment_root.as_ref().map_or_else(
            || "DREAM_ELIXIR_ROOT is unset".to_owned(),
            |root| format!("DREAM_ELIXIR_ROOT={} is not a directory", root.display()),
        )
    )]
    Discovery {
        /// The configured root, when the environment variable was set.
        environment_root: Option<PathBuf>,
        /// Why the fallback Elixir query failed.
        elixir_error: String,
    },

    /// An explicit root is not a directory.
    #[error("Elixir root {} is not a directory", .0.display())]
    InvalidRoot(PathBuf),

    /// The installation's library directory could not be inspected.
    #[error("cannot read Elixir application directory {}: {source}", path.display())]
    ReadDir {
        /// Directory that could not be read.
        path: PathBuf,
        /// Filesystem failure.
        #[source]
        source: std::io::Error,
    },

    /// No Elixir applications exposed an `ebin` directory.
    #[error("Elixir root {} has no lib/*/ebin directories", .0.display())]
    EmptyCodePath(PathBuf),
}

enum CodePathError {
    ReadDir {
        path: PathBuf,
        source: std::io::Error,
    },
    Empty(PathBuf),
}

impl From<CodePathError> for ElixirToolchainError {
    fn from(error: CodePathError) -> Self {
        match error {
            CodePathError::ReadDir { path, source } => Self::ReadDir { path, source },
            CodePathError::Empty(root) => Self::EmptyCodePath(root),
        }
    }
}

impl From<CodePathError> for OtpToolchainError {
    fn from(error: CodePathError) -> Self {
        match error {
            CodePathError::ReadDir { path, source } => Self::ReadDir { path, source },
            CodePathError::Empty(root) => Self::EmptyCodePath(root),
        }
    }
}

fn query_erl_root() -> Result<PathBuf, String> {
    let output = Command::new("erl")
        .args([
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
            r#"io:format("~s", [code:root_dir()]), halt(0)."#,
        ])
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("exit status {}: {}", output.status, stderr.trim()));
    }
    let stdout = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
    let root = PathBuf::from(stdout.trim());
    if !root.is_dir() {
        return Err(format!(
            "reported root {} is not a directory",
            root.display()
        ));
    }
    Ok(root)
}

fn query_elixir_root() -> Result<PathBuf, String> {
    let path = std::env::var_os("PATH").ok_or_else(|| "PATH is unset".to_owned())?;
    query_elixir_root_from_path(&path)
}

fn query_elixir_root_from_path(path: &std::ffi::OsStr) -> Result<PathBuf, String> {
    for directory in std::env::split_paths(path) {
        let executable = directory.join(format!("elixir{}", std::env::consts::EXE_SUFFIX));
        if !executable.is_file() {
            continue;
        }
        let Ok(executable) = executable.canonicalize() else {
            continue;
        };
        let Some(root) = executable.parent().and_then(Path::parent) else {
            continue;
        };
        if is_elixir_root(root) {
            return Ok(root.to_path_buf());
        }
    }
    Err("no `elixir` executable on PATH belongs to an Elixir installation".to_owned())
}

fn is_elixir_root(root: &Path) -> bool {
    root.join("lib/elixir/ebin").is_dir()
}

fn collect_ebin_dirs(root: &Path) -> Result<Vec<PathBuf>, CodePathError> {
    let lib = root.join("lib");
    let entries =
        std::fs::read_dir(&lib).map_err(|source| CodePathError::ReadDir { path: lib, source })?;
    let mut ebins: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("ebin"))
        .filter(|path| path.is_dir())
        .collect();
    ebins.sort();
    if ebins.is_empty() {
        return Err(CodePathError::Empty(root.to_path_buf()));
    }
    Ok(ebins)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_tools_and_application_code_from_an_explicit_root() {
        let temp = tempfile::tempdir().expect("temporary OTP root");
        std::fs::create_dir_all(temp.path().join("bin")).expect("bin directory");
        std::fs::write(temp.path().join("bin/erlc"), []).expect("erlc placeholder");
        std::fs::create_dir_all(temp.path().join("lib/stdlib-7.1/ebin"))
            .expect("stdlib code directory");
        std::fs::create_dir_all(temp.path().join("lib/compiler-10.0.1/ebin"))
            .expect("compiler code directory");

        let install = OtpInstallation::from_root(temp.path()).expect("valid root");
        assert_eq!(
            install.executable("erlc").unwrap(),
            temp.path().join("bin/erlc")
        );
        assert_eq!(
            install.app_ebin("stdlib").unwrap(),
            temp.path().join("lib/stdlib-7.1/ebin")
        );
        assert_eq!(
            install.ebin_dirs().unwrap(),
            vec![
                temp.path().join("lib/compiler-10.0.1/ebin"),
                temp.path().join("lib/stdlib-7.1/ebin"),
            ]
        );
    }

    #[test]
    fn missing_tool_names_the_selected_root() {
        let temp = tempfile::tempdir().expect("temporary OTP root");
        let install = OtpInstallation::from_root(temp.path()).expect("valid root");
        let error = install.executable("erlc").unwrap_err().to_string();
        assert!(error.contains("`erlc`"), "{error}");
        assert!(
            error.contains(&temp.path().display().to_string()),
            "{error}"
        );
        assert!(error.contains("mise.toml"), "{error}");
    }

    #[test]
    fn resolves_elixir_code_paths_from_an_explicit_root() {
        let temp = tempfile::tempdir().expect("temporary Elixir root");
        std::fs::create_dir_all(temp.path().join("lib/elixir/ebin"))
            .expect("Elixir code directory");
        std::fs::create_dir_all(temp.path().join("lib/eex/ebin")).expect("EEx code directory");

        let install = ElixirInstallation::from_root(temp.path()).expect("valid root");
        assert_eq!(
            install.ebin_dirs().unwrap(),
            vec![
                temp.path().join("lib/eex/ebin"),
                temp.path().join("lib/elixir/ebin"),
            ]
        );
    }

    #[test]
    fn incomplete_elixir_root_is_reported() {
        let temp = tempfile::tempdir().expect("temporary Elixir root");
        std::fs::create_dir(temp.path().join("lib")).expect("empty Elixir lib directory");
        let install = ElixirInstallation::from_root(temp.path()).expect("valid root");
        let error = install.ebin_dirs().unwrap_err().to_string();
        assert!(error.contains("Elixir root"), "{error}");
        assert!(
            error.contains(&temp.path().display().to_string()),
            "{error}"
        );
    }

    #[test]
    fn resolves_elixir_root_from_path_without_starting_the_runtime() {
        let temp = tempfile::tempdir().expect("temporary Elixir root");
        let bin = temp.path().join("bin");
        std::fs::create_dir(&bin).expect("bin directory");
        std::fs::create_dir_all(temp.path().join("lib/elixir/ebin"))
            .expect("Elixir code directory");
        std::fs::write(
            bin.join(format!("elixir{}", std::env::consts::EXE_SUFFIX)),
            [],
        )
        .expect("elixir placeholder");
        let path = std::env::join_paths([bin]).expect("search path");

        assert_eq!(
            query_elixir_root_from_path(&path).unwrap(),
            temp.path().canonicalize().unwrap()
        );
    }
}
