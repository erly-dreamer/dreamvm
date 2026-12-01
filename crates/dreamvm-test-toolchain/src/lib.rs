//! Locate the OTP and Elixir installations used by DREAM's toolchain-backed
//! tests.
//!
//! This is test infrastructure, excluded from the production dependency
//! graph. Add `dreamvm-test-toolchain` to `[dev-dependencies]` when a test needs
//! to resolve an OTP executable, list installed application `ebin` directories,
//! find one named application, or run a bounded child process. `dreamvm-test`
//! re-exports this crate as `dreamvm_test::toolchain`.
//!
//! It depends on no VM crate. A VM crate's own unit tests use it directly: a
//! dev-dependency that depends back on the VM crate, as `dreamvm-test` does,
//! would link a second copy of that crate into its unit-test binary.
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
//! checks `DREAMVM_OTP_ROOT`, then asks the `erl` on `PATH` for
//! `code:root_dir()`; [`ElixirInstallation::discover`] checks
//! `DREAMVM_ELIXIR_ROOT`, then resolves the `elixir` executable on `PATH`.
//!
//! # Identity is checked, not assumed
//!
//! Discovery rejects an installation that is not [`PINNED_OTP_VERSION`]. A
//! differential against a different OTP release does not measure what it
//! claims to, and passing quietly is worse than not running — so a
//! present-but-wrong toolchain is a hard error while a genuinely absent one is
//! skippable, which [`OtpToolchainError::is_absent`] distinguishes.
//!
//! A test that uses an installation as a *differential oracle* should also call
//! [`OtpInstallation::require_canonical_beam`]. DREAM ships `erl`, `erlc`,
//! `escript`, and `ct_run` compatibility entries under those exact names and
//! puts its own link directory first on `PATH` for Mix, so an oracle resolved
//! by name can silently be DREAM. Comparing DREAM against itself passes and
//! proves nothing; `emu_flavor` separates them (`jit` versus `emu`).
//!
//! # Main entry points
//!
//! - [`OtpInstallation`] resolves an OTP root, its `bin` executables, and its
//!   application `ebin` directories.
//! - [`ElixirInstallation`] resolves an Elixir root and its application
//!   `ebin` directories.
//! - `discover()` on either type reads the environment and `PATH` and caches
//!   successful results per `(DREAMVM_*_ROOT, PATH)` snapshot; `from_root()`
//!   selects an explicit root without environment access.
//! - [`run_bounded`], [`output_bounded`], [`spawn_bounded`], and
//!   [`try_spawn_bounded`] run child
//!   (see [`spawn_bounded_with_input`] for one that needs an open stdin)
//!   processes in dedicated process groups with event-driven pipe-EOF wakeup.
//! - [`OtpOraclePool`] maintains a bounded, self-healing pool of persistent
//!   canonical C-BEAM workers over loopback `{packet, 4}` TCP for millisecond
//!   differential evaluation and deterministic `compile:forms/2` compilation.
//!
//! # Related crates
//!
//! `dreamvm-test` is the public test facade; its `Vm::with_otp` and
//! `otp_root` helpers build on [`OtpInstallation::discover`]. This crate
//! exists separately so the VM crates' own tests can reach discovery without
//! a dependency cycle through the facade.
//!
//! # Runtime stance
//!
//! Synchronous. OTP discovery shells out to `erl` when the environment
//! variable is unset; Elixir discovery and the explicit-root inspectors use
//! filesystem reads. The crate creates no async runtime. There are no Cargo
//! feature flags.

mod bounded;
mod oracle_pool;
mod sha256;
pub use bounded::{
    BoundedChild, Run, output_bounded, run_bounded, spawn_bounded, spawn_bounded_with_input,
    try_spawn_bounded,
};
pub use oracle_pool::{OtpCompiledModule, OtpOracleError, OtpOracleOutcome, OtpOraclePool};
#[doc(hidden)]
pub use sha256::sha256_chunks;

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime};

type EnvCacheKey = (Option<OsString>, Option<OsString>);

fn otp_discover_cache() -> &'static Mutex<HashMap<EnvCacheKey, OtpInstallation>> {
    static CACHE: OnceLock<Mutex<HashMap<EnvCacheKey, OtpInstallation>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn canonical_beam_cache() -> &'static Mutex<HashSet<PathBuf>> {
    static CACHE: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashSet::new()))
}

fn elixir_discover_cache() -> &'static Mutex<HashMap<EnvCacheKey, ElixirInstallation>> {
    static CACHE: OnceLock<Mutex<HashMap<EnvCacheKey, ElixirInstallation>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

type EbinCacheKey = (PathBuf, Option<SystemTime>);

fn ebin_dirs_cache() -> &'static Mutex<HashMap<EbinCacheKey, Vec<PathBuf>>> {
    static CACHE: OnceLock<Mutex<HashMap<EbinCacheKey, Vec<PathBuf>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The OTP release this workspace pins, read from `mise.toml` at compile time.
///
/// Discovery rejects any other release: a differential run against a different
/// OTP does not measure what it claims to, and silently passing is worse than
/// not running. `cargo xtask check-version-stamps` keeps this agreeing with
/// every other structural version reference.
pub const PINNED_OTP_VERSION: &str = env!("DREAMVM_PINNED_OTP_VERSION");

/// A discovered or explicitly selected OTP installation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OtpInstallation {
    root: PathBuf,
    /// The engine flavor `discover` already read from `erl` on `PATH`, keyed by
    /// that `erl`'s canonical path, so the identity check does not boot a
    /// second emulator for the same binary.
    identity: Option<ObservedEngine>,
}

/// One observation of an `erl` binary's engine flavor.
#[derive(Clone, Debug, Eq, PartialEq)]
struct ObservedEngine {
    erl: PathBuf,
    flavor: String,
}

/// A discovered or explicitly selected Elixir installation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ElixirInstallation {
    root: PathBuf,
}

impl ElixirInstallation {
    /// Find an Elixir installation from `DREAMVM_ELIXIR_ROOT` or `elixir` on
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
        discover_elixir_with_env(
            std::env::var_os("DREAMVM_ELIXIR_ROOT"),
            std::env::var_os("PATH"),
        )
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

    /// Find an executable under the installation's `bin` directory.
    ///
    /// `name` is a bare tool name such as `elixir` or `mix`. Spawning the
    /// returned absolute path is what keeps a test from picking up DREAM's own
    /// same-named compatibility entry off `PATH`.
    ///
    /// # Errors
    ///
    /// Returns [`ElixirToolchainError::MissingExecutable`] when the path is not
    /// a regular file.
    pub fn executable(&self, name: &str) -> Result<PathBuf, ElixirToolchainError> {
        let path = self.root.join("bin").join(name);
        if !path.is_file() {
            return Err(ElixirToolchainError::MissingExecutable {
                name: name.to_owned(),
                root: self.root.clone(),
            });
        }
        Ok(path)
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
    /// Find an OTP installation from `DREAMVM_OTP_ROOT` or the `erl` on `PATH`.
    ///
    /// An invalid `DREAMVM_OTP_ROOT` does not hide a usable `erl`; both failures
    /// are retained in the final diagnostic when discovery fails.
    ///
    /// # Errors
    ///
    /// Returns [`OtpToolchainError::Discovery`] when neither source identifies
    /// an on-disk OTP root.
    /// The resolved installation is checked against [`PINNED_OTP_VERSION`]
    /// before it is returned. A present-but-wrong release is a hard error, not
    /// a reason to skip: see [`OtpToolchainError::is_absent`].
    pub fn discover() -> Result<Self, OtpToolchainError> {
        discover_otp_with_env(
            std::env::var_os("DREAMVM_OTP_ROOT"),
            std::env::var_os("PATH"),
        )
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
        Ok(Self {
            root,
            identity: None,
        })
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

    /// The OTP release this installation records on disk.
    ///
    /// Read from `releases/<rel>/OTP_VERSION`, which OTP writes at install
    /// time. This is a file read rather than an `erl` invocation: version
    /// checking sits on the path of every toolchain-backed test, and a
    /// subprocess per test would cost more than the check is worth.
    ///
    /// # Errors
    ///
    /// Returns [`OtpToolchainError::UnreadableVersion`] when no release
    /// directory carries a readable `OTP_VERSION`.
    pub fn version(&self) -> Result<String, OtpToolchainError> {
        let releases = self.root.join("releases");
        let entries = std::fs::read_dir(&releases)
            .map_err(|_| OtpToolchainError::UnreadableVersion(self.root.clone()))?;
        entries
            .filter_map(Result::ok)
            .filter_map(|entry| std::fs::read_to_string(entry.path().join("OTP_VERSION")).ok())
            .map(|text| text.trim().to_owned())
            .find(|version| !version.is_empty())
            .ok_or_else(|| OtpToolchainError::UnreadableVersion(self.root.clone()))
    }

    /// Fail unless this installation is the pinned release.
    ///
    /// # Errors
    ///
    /// Returns [`OtpToolchainError::VersionMismatch`] when the recorded release
    /// differs from [`PINNED_OTP_VERSION`], or
    /// [`OtpToolchainError::UnreadableVersion`] when there is no version to
    /// compare.
    pub fn require_pinned_version(&self) -> Result<(), OtpToolchainError> {
        let found = self.version()?;
        if found == PINNED_OTP_VERSION {
            return Ok(());
        }
        Err(OtpToolchainError::VersionMismatch {
            root: self.root.clone(),
            found,
        })
    }

    /// Fail unless this installation is the C BEAM rather than DREAM.
    ///
    /// DREAM ships `erl`, `erlc`, `escript`, and `ct_run` compatibility entries
    /// under its own name, and deliberately places its link directory first on
    /// `PATH` for Mix's parallel compiler. An oracle that resolved one of those
    /// would compare DREAM against itself and pass while proving nothing, so
    /// the discriminator is checked rather than assumed: C BEAM answers `jit`,
    /// DREAM answers `emu`.
    ///
    /// # Errors
    ///
    /// Returns [`OtpToolchainError::NotCanonicalBeam`] when the engine reports
    /// any other flavor, or [`OtpToolchainError::MissingExecutable`] when the
    /// installation has no `erl`.
    pub fn require_canonical_beam(&self) -> Result<(), OtpToolchainError> {
        let erl = self.executable("erl")?;
        let canonical_erl = erl.canonicalize().ok();
        let observed = self
            .identity
            .as_ref()
            .filter(|engine| {
                canonical_erl
                    .as_ref()
                    .is_some_and(|canon| *canon == engine.erl)
            })
            .map(|engine| engine.flavor.clone());
        let flavor = match observed {
            Some(flavor) => flavor,
            None => {
                if let Some(canon) = canonical_erl.as_ref()
                    && canonical_beam_cache()
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .contains(canon)
                {
                    return Ok(());
                }
                let stdout = run_erl_probe(scrubbed_erl(&erl).args([
                    "-noshell",
                    "-boot",
                    "no_dot_erlang",
                    "-eval",
                    "io:format(\"~s\", [erlang:system_info(emu_flavor)]), halt(0).",
                ]))
                .map_err(|_| OtpToolchainError::NotCanonicalBeam {
                    root: self.root.clone(),
                    flavor: "<erl did not run>".to_owned(),
                })?;
                stdout.trim().to_owned()
            }
        };
        if flavor == "jit" {
            if let Some(canon) = canonical_erl {
                canonical_beam_cache()
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(canon);
            }
            return Ok(());
        }
        Err(OtpToolchainError::NotCanonicalBeam {
            root: self.root.clone(),
            flavor,
        })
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
    /// `epmd` could not be started.
    #[error("could not start a private epmd on port {port}: {source}")]
    EpmdSpawn {
        /// The port the daemon was asked to listen on.
        port: u16,
        /// The underlying spawn error.
        source: std::io::Error,
    },
    /// Neither configured discovery source identified a usable root.
    #[error(
        "no usable OTP installation found ({environment_detail}; querying `erl` on PATH failed: \
         {erl_error}); set DREAMVM_OTP_ROOT=<path> or put the `mise.toml`-pinned `erl` on PATH",
        environment_detail = environment_root.as_ref().map_or_else(
            || "DREAMVM_OTP_ROOT is unset".to_owned(),
            |root| format!("DREAMVM_OTP_ROOT={} is not a directory", root.display()),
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

    /// A `mise.toml`-pinned tool outside the OTP tree could not be resolved.
    #[error("cannot resolve the mise.toml-pinned `{name}`; run `mise install`")]
    MissingPinnedTool {
        /// Bare executable name.
        name: String,
    },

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

    /// The installation does not record a version this crate can read.
    #[error(
        "OTP root {} records no readable release version (expected releases/<rel>/OTP_VERSION)",
        .0.display()
    )]
    UnreadableVersion(PathBuf),

    /// The installation is a different OTP release than the project pins.
    #[error(
        "OTP root {} is release {found}, but this workspace pins {PINNED_OTP_VERSION}; a \
         differential against a different release proves nothing. Run `mise install`, or set \
         DREAMVM_OTP_ROOT to the pinned installation",
        root.display()
    )]
    VersionMismatch {
        /// Selected OTP root.
        root: PathBuf,
        /// The release the installation actually records.
        found: String,
    },

    /// The selected installation is not the C BEAM.
    #[error(
        "OTP root {} reports emu_flavor `{flavor}`, not `jit`: this is not the C BEAM, so using \
         it as a differential oracle would compare DREAM against itself",
        root.display()
    )]
    NotCanonicalBeam {
        /// Selected OTP root.
        root: PathBuf,
        /// The flavor the engine reported.
        flavor: String,
    },
}

impl OtpToolchainError {
    /// Whether this failure means no OTP toolchain is installed at all.
    ///
    /// The distinction is the whole point of enforcing the pin. A machine
    /// without OTP may legitimately skip an optional differential; a machine
    /// with the *wrong* OTP, or with DREAM's own `erl` resolved as the oracle,
    /// must fail loudly instead, because skipping and passing are equally
    /// misleading there.
    #[must_use]
    pub fn is_absent(&self) -> bool {
        matches!(self, Self::Discovery { .. })
    }
}

/// Failure while selecting or inspecting an Elixir installation.
#[derive(Debug, thiserror::Error)]
pub enum ElixirToolchainError {
    /// Neither configured discovery source identified a usable root.
    #[error(
        "no usable Elixir installation found ({environment_detail}; querying `elixir` on PATH \
         failed: {elixir_error}); set DREAMVM_ELIXIR_ROOT=<path> or put the `mise.toml`-pinned \
         `elixir` on PATH",
        environment_detail = environment_root.as_ref().map_or_else(
            || "DREAMVM_ELIXIR_ROOT is unset".to_owned(),
            |root| format!("DREAMVM_ELIXIR_ROOT={} is not a directory", root.display()),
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

    /// A required reference executable is absent.
    #[error(
        "Elixir executable `{name}` is missing under {}; install the `mise.toml`-pinned Elixir \
         toolchain",
        root.display()
    )]
    MissingExecutable {
        /// Bare executable name.
        name: String,
        /// Selected Elixir root.
        root: PathBuf,
    },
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

/// What one boot of `erl` on `PATH` reported.
#[derive(Debug)]
struct ErlQuery {
    root: PathBuf,
    erl: PathBuf,
    flavor: String,
}

/// An `erl` command that ignores the caller's emulator flags, so a stray
/// `ERL_FLAGS` cannot change what discovery observes.
/// How long an `erl` startup probe may run before its process group is killed.
const ERL_PROBE_WALL: Duration = Duration::from_secs(60);

/// Runs an `erl` startup probe in its own process group, bounded by
/// [`ERL_PROBE_WALL`], and returns its stdout once it exits successfully.
fn run_erl_probe(cmd: &mut Command) -> Result<String, String> {
    let run = bounded::try_spawn_bounded(cmd)
        .map_err(|error| error.to_string())?
        .wait(ERL_PROBE_WALL);
    if run.timed_out {
        return Err(format!("`erl` did not finish within {ERL_PROBE_WALL:?}"));
    }
    if !run.status.success() {
        return Err(format!("exit status {}: {}", run.status, run.stderr.trim()));
    }
    Ok(run.stdout)
}

pub(crate) fn scrubbed_erl(erl: &Path) -> Command {
    let mut command = Command::new(erl);
    command
        .env_remove("ERL_FLAGS")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_ZFLAGS");
    command
}

fn discover_otp_with_env(
    dream_otp_root: Option<OsString>,
    path_env: Option<OsString>,
) -> Result<OtpInstallation, OtpToolchainError> {
    let key = (dream_otp_root.clone(), path_env.clone());
    if let Some(cached) = otp_discover_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .cloned()
    {
        return Ok(cached);
    }

    let environment_root = dream_otp_root.map(PathBuf::from);
    if let Some(root) = environment_root.as_deref()
        && root.is_dir()
    {
        let installation = OtpInstallation {
            root: root.to_path_buf(),
            identity: None,
        };
        installation.require_pinned_version()?;
        otp_discover_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, installation.clone());
        return Ok(installation);
    }

    let erl_result = query_erl_from_path(path_env.as_deref());
    if let Ok(query) = erl_result {
        if query.flavor == "jit" {
            canonical_beam_cache()
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(query.erl.clone());
        }
        let installation = OtpInstallation {
            root: query.root,
            identity: Some(ObservedEngine {
                erl: query.erl,
                flavor: query.flavor,
            }),
        };
        installation.require_pinned_version()?;
        otp_discover_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, installation.clone());
        return Ok(installation);
    }

    Err(OtpToolchainError::Discovery {
        environment_root,
        erl_error: erl_result.expect_err("the success case returned above"),
    })
}

fn discover_elixir_with_env(
    dream_elixir_root: Option<OsString>,
    path_env: Option<OsString>,
) -> Result<ElixirInstallation, ElixirToolchainError> {
    let key = (dream_elixir_root.clone(), path_env.clone());
    if let Some(cached) = elixir_discover_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .cloned()
    {
        return Ok(cached);
    }

    let environment_root = dream_elixir_root.map(PathBuf::from);
    if let Some(root) = environment_root.as_deref()
        && is_elixir_root(root)
    {
        let installation = ElixirInstallation {
            root: root.to_path_buf(),
        };
        elixir_discover_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, installation.clone());
        return Ok(installation);
    }

    let elixir_result = match path_env.as_deref() {
        Some(path) => query_elixir_root_from_path(path),
        None => Err("PATH is unset".to_owned()),
    };
    if let Ok(root) = elixir_result {
        let installation = ElixirInstallation { root };
        elixir_discover_cache()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, installation.clone());
        return Ok(installation);
    }

    Err(ElixirToolchainError::Discovery {
        environment_root,
        elixir_error: elixir_result.expect_err("the success case returned above"),
    })
}

/// Resolve `erl` on `path` to an absolute, canonical path.
fn resolve_erl_on_path(path: Option<&OsStr>) -> Result<PathBuf, String> {
    let path = path.ok_or_else(|| "PATH is unset".to_owned())?;
    std::env::split_paths(path)
        .map(|directory| directory.join(format!("erl{}", std::env::consts::EXE_SUFFIX)))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| "no `erl` executable on PATH".to_owned())?
        .canonicalize()
        .map_err(|error| error.to_string())
}

/// Boot `erl` once for both its root directory and its engine flavor.
fn query_erl_from_path(path: Option<&OsStr>) -> Result<ErlQuery, String> {
    let erl = resolve_erl_on_path(path)?;
    let stdout = run_erl_probe(scrubbed_erl(&erl).args([
        "-noshell",
        "-boot",
        "no_dot_erlang",
        "-eval",
        r#"io:format("~s~n~s", [code:root_dir(), erlang:system_info(emu_flavor)]), halt(0)."#,
    ]))?;
    let (root, flavor) = stdout
        .split_once('\n')
        .ok_or_else(|| format!("unexpected `erl` answer: {}", stdout.trim()))?;
    let root = PathBuf::from(root.trim());
    if !root.is_dir() {
        return Err(format!(
            "reported root {} is not a directory",
            root.display()
        ));
    }
    Ok(ErlQuery {
        root,
        erl,
        flavor: flavor.trim().to_owned(),
    })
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
    let lib_mtime = std::fs::metadata(&lib).and_then(|m| m.modified()).ok();
    let cache_key = (root.to_path_buf(), lib_mtime);
    if let Some(cached) = ebin_dirs_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&cache_key)
        .cloned()
    {
        return Ok(cached);
    }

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
    ebin_dirs_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(cache_key, ebins.clone());
    Ok(ebins)
}

// ---------------------------------------------------------------------------
// Private epmd
// ---------------------------------------------------------------------------

/// The `mise.toml`-pinned `gleam` executable.
///
/// Resolved through `mise which` rather than found on `PATH`. A bare-name spawn
/// is what `cargo xtask check-toolchain-resolution` exists to reject: DREAM does
/// not ship a `gleam` entry, but the pinned toolchain is the point -- a host
/// `gleam` of a different version would compile to different Erlang and the
/// comparison would not be against what `mise.toml` names.
///
/// # Errors
///
/// Returns [`OtpToolchainError::MissingPinnedTool`] when `mise` cannot resolve
/// it or the path it names is absent.
pub fn gleam_executable() -> Result<std::path::PathBuf, OtpToolchainError> {
    let output = std::process::Command::new("mise")
        .args(["which", "gleam"])
        .output()
        .map_err(|_| OtpToolchainError::MissingPinnedTool {
            name: "gleam".to_owned(),
        })?;
    let path = std::path::PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    if !output.status.success() || !path.is_file() {
        return Err(OtpToolchainError::MissingPinnedTool {
            name: "gleam".to_owned(),
        });
    }
    Ok(path)
}

/// An ephemeral TCP port the OS has just confirmed is free.
///
/// Bind-then-drop, so the port is unbound by the time the caller uses it. There
/// is an inherent race with anything else racing for the same port; the window
/// is small, and the alternative -- a fixed port -- collides far more often,
/// because two test binaries running concurrently would share it.
///
/// # Panics
///
/// Panics when a loopback listener cannot be bound. Test setup that cannot
/// reserve a port has nothing useful to continue with.
#[must_use]
pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind an ephemeral loopback port")
        .local_addr()
        .expect("read the ephemeral port")
        .port()
}

/// A private OTP `epmd` daemon, spawned as a child process and killed when the
/// guard drops.
///
/// Distinct from `dreamvm_test_support::epmd`'s in-process guard, which is an *in-process*
/// Rust EPMD built on erly's host. This one runs the real `epmd` binary out of
/// an OTP installation, which is what a C BEAM node under differential test
/// talks to.
///
/// Distribution tests need a name registry that no other test -- and no
/// developer's ambient node -- can collide with. Sharing the host's `epmd`
/// makes a test fail because an unrelated node already claimed its name, and
/// leaving a daemon behind makes the *next* run fail against stale
/// registrations.
///
/// Start it on a [`free_port`] and give every child process the matching
/// `ERL_EPMD_PORT`; a node that does not see that variable will find the
/// ambient daemon instead, which is the failure this type exists to prevent.
///
/// ```no_run
/// # fn main() -> Result<(), dreamvm_test_toolchain::OtpToolchainError> {
/// use dreamvm_test_toolchain::{free_port, OtpInstallation, SpawnedEpmd};
///
/// let otp = OtpInstallation::discover()?;
/// let port = free_port();
/// let _epmd = SpawnedEpmd::from_installation(&otp, port)?;
/// // ... spawn nodes with ERL_EPMD_PORT = port ...
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct SpawnedEpmd {
    child: std::process::Child,
    port: u16,
}

impl SpawnedEpmd {
    /// Start `epmd` from an OTP installation root on `port`.
    ///
    /// Returns once the daemon accepts connections, so a caller never races it.
    ///
    /// # Errors
    ///
    /// Returns [`OtpToolchainError::EpmdSpawn`] when the daemon cannot start.
    pub fn start(otp_root: &std::path::Path, port: u16) -> Result<Self, OtpToolchainError> {
        Self::spawn(otp_root.join("bin").join("epmd"), port, false)
    }

    /// Start `epmd` from a resolved [`OtpInstallation`].
    ///
    /// # Errors
    ///
    /// Returns [`OtpToolchainError::MissingExecutable`] when the installation
    /// has no `epmd`, or [`OtpToolchainError::EpmdSpawn`] when it cannot start.
    pub fn from_installation(otp: &OtpInstallation, port: u16) -> Result<Self, OtpToolchainError> {
        Self::spawn(otp.executable("epmd")?, port, false)
    }

    /// Start a private `epmd` on a port this call picks, retrying if the port
    /// is taken between choosing it and binding it.
    ///
    /// [`free_port`] binds `:0`, reads the port, and drops the listener so the
    /// daemon can have it — and in that window a concurrent caller can be
    /// handed the same number. Sequentially that never happens; with several
    /// suites harvesting at once it is a matter of time, and it surfaces as a
    /// distribution failure that looks nothing like a port collision.
    ///
    /// # Errors
    ///
    /// Returns the last [`OtpToolchainError::EpmdSpawn`] when every attempt is
    /// beaten to its port.
    ///
    /// # Panics
    ///
    /// Panics when a loopback listener cannot be bound, via [`free_port`].
    pub fn start_on_free_port(
        otp: &OtpInstallation,
        attempts: usize,
    ) -> Result<(Self, u16), OtpToolchainError> {
        let mut last = None;
        for _ in 0..attempts.max(1) {
            let port = free_port();
            match Self::from_installation(otp, port) {
                Ok(guard) => return Ok((guard, port)),
                Err(error) => last = Some(error),
            }
        }
        Err(last.expect("at least one attempt"))
    }

    /// Like [`Self::from_installation`], but also pass
    /// `-relaxed_command_check`, which lets a test unregister names and stop
    /// the daemon over the protocol.
    ///
    /// # Errors
    ///
    /// As [`Self::from_installation`].
    pub fn from_installation_relaxed(
        otp: &OtpInstallation,
        port: u16,
    ) -> Result<Self, OtpToolchainError> {
        Self::spawn(otp.executable("epmd")?, port, true)
    }

    fn spawn(
        epmd: std::path::PathBuf,
        port: u16,
        relaxed: bool,
    ) -> Result<Self, OtpToolchainError> {
        let mut command = std::process::Command::new(epmd);
        if relaxed {
            command.arg("-relaxed_command_check");
        }
        // Foreground, never `-daemon`: `-daemon` double-forks into a new
        // session, so this `Child` would own only the launcher and the real
        // daemon would survive a cancelled test run and answer for stale names
        // on the next one.
        let mut child = command
            .env("ERL_EPMD_PORT", port.to_string())
            .args(["-port", &port.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|source| OtpToolchainError::EpmdSpawn { port, source })?;

        // Poll until it accepts connections rather than sleeping a guessed
        // interval. A node that races the daemon fails its handshake with a
        // message about the cookie or the connection and never about `epmd`,
        // which makes the real cause expensive to find.
        let addr = std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, port));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            if std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(50))
                .is_ok()
            {
                // The listener may be someone else's: a daemon that lost the port
                // to another listener exits at once. Only a daemon still running
                // after that grace owns the connection just made.
                std::thread::sleep(std::time::Duration::from_millis(100));
                return match child.try_wait() {
                    Ok(None) => Ok(Self { child, port }),
                    _ => Err(OtpToolchainError::EpmdSpawn {
                        port,
                        source: std::io::Error::other(
                            "epmd exited; another listener holds the port",
                        ),
                    }),
                };
            }
            if let Ok(Some(status)) = child.try_wait() {
                return Err(OtpToolchainError::EpmdSpawn {
                    port,
                    source: std::io::Error::other(format!("epmd exited with {status}")),
                });
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(OtpToolchainError::EpmdSpawn {
                    port,
                    source: std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "epmd did not accept connections within 3s",
                    ),
                });
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// Whether the guard still owns a RUNNING daemon.
    ///
    /// The distinction that matters is `-daemon`: that form double-forks, so
    /// the owned child is a launcher that exits immediately while the real
    /// daemon survives teardown. A guard whose child has already exited is
    /// therefore evidence of exactly the leak this type exists to prevent.
    pub fn owns_running_process(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// The port this daemon is listening on, for `ERL_EPMD_PORT`.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for SpawnedEpmd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a temporary OTP root recording `version` the way a real install
    /// does, so version checks exercise the same read path.
    fn root_recording_version(version: &str) -> tempfile::TempDir {
        let temp = tempfile::tempdir().expect("temporary OTP root");
        let releases = temp.path().join("releases/29");
        std::fs::create_dir_all(&releases).expect("releases directory");
        std::fs::write(releases.join("OTP_VERSION"), format!("{version}\n"))
            .expect("OTP_VERSION marker");
        temp
    }

    /// An OTP-shaped root whose `bin/erl` prints `flavor` when asked, so the
    /// identity check exercises a real executable rather than a stub type.
    fn root_with_erl_printing(flavor: &str) -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt;

        let temp = root_recording_version(PINNED_OTP_VERSION);
        let bin = temp.path().join("bin");
        std::fs::create_dir_all(&bin).expect("bin directory");
        let erl = bin.join("erl");
        std::fs::write(&erl, format!("#!/bin/sh\nprintf {flavor}\n")).expect("erl script");
        std::fs::set_permissions(&erl, std::fs::Permissions::from_mode(0o755))
            .expect("erl is executable");
        temp
    }

    #[test]
    fn a_cached_flavor_for_the_same_erl_is_judged_without_booting_it() {
        // The script would answer `jit`; only the cached `emu` can explain a
        // rejection, so the cache was used.
        let temp = root_with_erl_printing("jit");
        let mut install = OtpInstallation::from_root(temp.path()).expect("valid root");
        install.identity = Some(ObservedEngine {
            erl: temp
                .path()
                .join("bin/erl")
                .canonicalize()
                .expect("erl path"),
            flavor: "emu".to_owned(),
        });
        let error = install
            .require_canonical_beam()
            .expect_err("a cached emu flavor must be rejected");
        assert!(matches!(
            error,
            OtpToolchainError::NotCanonicalBeam { ref flavor, .. } if flavor == "emu"
        ));
    }

    #[test]
    fn a_cached_flavor_for_a_different_erl_is_ignored() {
        let temp = root_with_erl_printing("jit");
        let mut install = OtpInstallation::from_root(temp.path()).expect("valid root");
        install.identity = Some(ObservedEngine {
            erl: PathBuf::from("/some/other/erl"),
            flavor: "emu".to_owned(),
        });
        install
            .require_canonical_beam()
            .expect("the check judges root/bin/erl, not the other erl's cache");
    }

    #[test]
    fn the_pinned_version_is_baked_from_mise_toml() {
        // The build script transports the pin; if that ever silently yields an
        // empty string, every version check below would vacuously pass.
        assert!(
            PINNED_OTP_VERSION.starts_with(|c: char| c.is_ascii_digit()),
            "PINNED_OTP_VERSION must look like a release, got {PINNED_OTP_VERSION:?}"
        );
    }

    #[test]
    fn an_installation_reports_the_release_it_records() {
        let temp = root_recording_version(PINNED_OTP_VERSION);
        let install = OtpInstallation::from_root(temp.path()).expect("valid root");
        assert_eq!(install.version().unwrap(), PINNED_OTP_VERSION);
        install
            .require_pinned_version()
            .expect("the pinned release is accepted");
    }

    #[test]
    fn a_different_release_is_rejected_rather_than_skipped() {
        let temp = root_recording_version("1.2.3");
        let install = OtpInstallation::from_root(temp.path()).expect("valid root");
        let error = install
            .require_pinned_version()
            .expect_err("a non-pinned release must not be accepted");
        assert!(
            matches!(error, OtpToolchainError::VersionMismatch { ref found, .. } if found == "1.2.3"),
            "expected a version mismatch, got {error}"
        );
        // The distinction that matters: this is not "no toolchain installed",
        // so a caller's skip path must not swallow it.
        assert!(
            !error.is_absent(),
            "a wrong-version toolchain must not be reported as absent"
        );
    }

    #[test]
    fn a_root_without_a_version_marker_is_unreadable_not_matching() {
        let temp = tempfile::tempdir().expect("temporary OTP root");
        let install = OtpInstallation::from_root(temp.path()).expect("valid root");
        assert!(matches!(
            install.require_pinned_version(),
            Err(OtpToolchainError::UnreadableVersion(_))
        ));
    }

    #[test]
    fn only_a_genuinely_absent_toolchain_counts_as_absent() {
        let absent = OtpToolchainError::Discovery {
            environment_root: None,
            erl_error: "no erl on PATH".to_owned(),
        };
        assert!(absent.is_absent());

        let impostor = OtpToolchainError::NotCanonicalBeam {
            root: PathBuf::from("/somewhere"),
            flavor: "emu".to_owned(),
        };
        assert!(
            !impostor.is_absent(),
            "DREAM resolved as the oracle must fail loudly, never skip"
        );
    }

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

    #[test]
    fn otp_discovery_cache_hits_and_keys_by_env_snapshot() {
        let first = root_recording_version(PINNED_OTP_VERSION);
        let second = root_recording_version(PINNED_OTP_VERSION);

        let discovered_first =
            discover_otp_with_env(Some(first.path().as_os_str().to_owned()), None)
                .expect("first OTP root discovers");
        assert_eq!(discovered_first.root(), first.path());

        // Removing the marker file proves the second lookup with the same env
        // snapshot hits the process-local cache without re-reading disk.
        std::fs::remove_file(first.path().join("releases/29/OTP_VERSION"))
            .expect("remove marker after first discovery");
        let cached_first = discover_otp_with_env(Some(first.path().as_os_str().to_owned()), None)
            .expect("cached OTP root hits without re-reading OTP_VERSION");
        assert_eq!(cached_first, discovered_first);

        // Changing DREAMVM_OTP_ROOT bypasses the previous cache key cleanly.
        let discovered_second =
            discover_otp_with_env(Some(second.path().as_os_str().to_owned()), None)
                .expect("second OTP root discovers under its own key");
        assert_eq!(discovered_second.root(), second.path());
        assert_ne!(discovered_second.root(), discovered_first.root());

        // Changing PATH also uses a distinct key (and observes the removed
        // marker on `first` as an unreadable version rather than stale cache).
        let err = discover_otp_with_env(
            Some(first.path().as_os_str().to_owned()),
            Some(OsString::from("/nonexistent-path-key")),
        )
        .expect_err("distinct PATH key must bypass previous cache entry");
        assert!(matches!(err, OtpToolchainError::UnreadableVersion(_)));
    }

    #[test]
    fn elixir_discovery_cache_hits_and_keys_by_env_snapshot() {
        let first = tempfile::tempdir().expect("first Elixir root");
        let second = tempfile::tempdir().expect("second Elixir root");
        std::fs::create_dir_all(first.path().join("lib/elixir/ebin")).expect("first ebin");
        std::fs::create_dir_all(second.path().join("lib/elixir/ebin")).expect("second ebin");

        let discovered_first =
            discover_elixir_with_env(Some(first.path().as_os_str().to_owned()), None)
                .expect("first Elixir root discovers");
        assert_eq!(discovered_first.root(), first.path());

        // Removing lib/elixir/ebin proves the repeat call is served from cache.
        std::fs::remove_dir(first.path().join("lib/elixir/ebin")).expect("remove ebin");
        let cached_first =
            discover_elixir_with_env(Some(first.path().as_os_str().to_owned()), None)
                .expect("cached Elixir root hits");
        assert_eq!(cached_first, discovered_first);

        // Changing DREAMVM_ELIXIR_ROOT resolves the new root cleanly.
        let discovered_second =
            discover_elixir_with_env(Some(second.path().as_os_str().to_owned()), None)
                .expect("second Elixir root discovers");
        assert_eq!(discovered_second.root(), second.path());
    }

    #[test]
    fn canonical_beam_check_caches_verified_binary_path() {
        let temp = root_with_erl_printing("jit");
        let install = OtpInstallation::from_root(temp.path()).expect("valid root");
        install
            .require_canonical_beam()
            .expect("first check runs script and caches canonical erl");

        // Replace script with one that reports `emu`; the cached canonical path
        // must still pass without spawning the script again.
        let erl = temp.path().join("bin/erl");
        std::fs::write(&erl, "#!/bin/sh\nprintf emu\n").expect("overwrite erl script");
        install
            .require_canonical_beam()
            .expect("cached canonical erl avoids second subprocess");
    }
}
