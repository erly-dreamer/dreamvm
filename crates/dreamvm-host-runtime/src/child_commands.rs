#![forbid(unsafe_code)]

//! Child-command entry points for embedded applications.
//!
//! BEAM code often starts another language tool by name. Mix aliases may call
//! `System.cmd("mix", ...)`, and build tools may start `elixir`, `erl`, or an
//! application-specific command. [`ChildCommandPolicy`] lets an embedding Rust
//! application make selected basenames resolve to its own executable through
//! the VM-owned environment.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_resources::env_store::EnvStore;
use dreamvm_resources::process_exit::{ProcessExitCleanup, register};

/// Command basenames understood by DREAM's compatibility launcher.
///
/// An application whose `main` first calls `dreamvm::toolchain::dispatch()`
/// runs each of these tools when the operating system starts it under that
/// name. [`ChildCommandPolicy::current_executable`] selects the complete set.
pub const DREAM_COMPAT_COMMANDS: &[&str] = &[
    "erl", "erlc", "escript", "ct_run", "dialyzer", "typer", "run_erl", "to_erl", "heart",
    "erl_call", "elixir", "elixirc", "iex", "mix",
];

/// Commands which a VM should resolve to the embedding application executable.
///
/// The policy is opt-in. It changes only the VM-owned environment the installer
/// receives: it prepends the resolved command directory to that environment's
/// `PATH` and, when the environment has no `HOME` entry, publishes a private
/// VM-local `HOME` for the child. It does not modify the Rust process
/// environment. The application must handle each selected basename when the
/// operating system starts it. Standard DREAM language tools are handled by
/// `dreamvm::toolchain::dispatch()`, which the application calls first in
/// `main`; custom entries such as a packaged `rebar3` command remain
/// application-defined.
///
/// ```
/// use dreamvm_host_runtime::ChildCommandPolicy;
///
/// let policy = ChildCommandPolicy::current_executable()
///     .with_current_executable("rebar3")?;
/// assert!(policy.command_names().any(|name| name == "mix"));
/// assert!(policy.command_names().any(|name| name == "rebar3"));
/// # Ok::<(), dreamvm_host_runtime::ChildCommandPolicyError>(())
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChildCommandPolicy {
    command_names: Vec<String>,
}

impl ChildCommandPolicy {
    /// Start with no child-command entry points.
    #[must_use]
    pub fn new() -> Self {
        Self {
            command_names: Vec::new(),
        }
    }

    /// Expose DREAM's standard Erlang and Elixir command names through the
    /// current application executable.
    ///
    /// Call `dreamvm::toolchain::dispatch()` before parsing the
    /// application's ordinary arguments so these basenames reach their bundled
    /// runtime.
    #[must_use]
    pub fn current_executable() -> Self {
        Self {
            command_names: DREAM_COMPAT_COMMANDS
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
        }
    }

    /// Add an application-defined basename which starts the current executable.
    ///
    /// This is useful for a packaged tool whose entry point is owned by the
    /// application, such as `rebar3` or `myapp-console`. Adding an existing name
    /// is harmless.
    ///
    /// # Errors
    ///
    /// Returns [`ChildCommandPolicyError`] when `name` is empty, is `.` or
    /// `..`, contains a path separator, or contains a NUL byte.
    pub fn with_current_executable(
        mut self,
        name: impl Into<String>,
    ) -> Result<Self, ChildCommandPolicyError> {
        let name = name.into();
        validate_command_name(&name)?;
        if !self.command_names.contains(&name) {
            self.command_names.push(name);
        }
        Ok(self)
    }

    /// Iterate over the configured basenames.
    pub fn command_names(&self) -> impl Iterator<Item = &str> {
        self.command_names.iter().map(String::as_str)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.command_names.is_empty()
    }
}

impl Default for ChildCommandPolicy {
    fn default() -> Self {
        Self::new()
    }
}

/// Why a child-command basename was rejected.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{name:?} is not a valid child-command name: {reason}")]
pub struct ChildCommandPolicyError {
    name: String,
    reason: &'static str,
}

fn validate_command_name(name: &str) -> Result<(), ChildCommandPolicyError> {
    let reason = if name.is_empty() {
        Some("the name is empty")
    } else if matches!(name, "." | "..") {
        Some("the name is reserved by the filesystem")
    } else if name.contains(['/', '\\']) {
        Some("use a command basename, not a path")
    } else if name.contains('\0') {
        Some("command names cannot contain a NUL byte")
    } else {
        None
    };

    match reason {
        Some(reason) => Err(ChildCommandPolicyError {
            name: name.to_owned(),
            reason,
        }),
        None => Ok(()),
    }
}

/// Why DREAM could not expose a child-command policy.
#[derive(Debug, thiserror::Error)]
pub enum ChildCommandInstallError {
    /// The operating system did not report the running executable.
    #[error("DREAM could not locate the embedding application executable: {source}")]
    CurrentExecutable {
        /// The underlying operating-system error.
        #[source]
        source: std::io::Error,
    },
    /// The running executable path could not be resolved.
    #[error("DREAM could not resolve the embedding executable {path}: {source}")]
    ResolveExecutable {
        /// The unresolved executable path.
        path: PathBuf,
        /// The underlying operating-system error.
        #[source]
        source: std::io::Error,
    },
    /// A private command directory could not be created.
    #[error("DREAM could not create a private child-command directory: {source}")]
    PrivateDirectory {
        /// The underlying operating-system error.
        #[source]
        source: std::io::Error,
    },
    /// One command entry point could not be created.
    #[error("DREAM could not expose child command {name:?} at {path}: {source}")]
    CommandEntry {
        /// The command basename.
        name: String,
        /// The entry-point path.
        path: PathBuf,
        /// The underlying operating-system error.
        #[source]
        source: std::io::Error,
    },
    /// A local executable could not be staged beside the non-Unix command
    /// entries.
    #[error("DREAM could not stage its child-command executable at {path}: {source}")]
    LocalExecutable {
        /// The private executable path.
        path: PathBuf,
        /// The underlying operating-system error.
        #[source]
        source: std::io::Error,
    },
    /// A private home directory could not be created for the VM.
    #[error("DREAM could not create the private child-command home {path}: {source}")]
    PrivateHome {
        /// The requested home path.
        path: PathBuf,
        /// The underlying operating-system error.
        #[source]
        source: std::io::Error,
    },
    /// The command directory could not be added to the VM-owned `PATH`.
    #[error("DREAM could not add its child-command directory to the VM PATH: {source}")]
    Path {
        /// The path-list encoding error.
        #[source]
        source: std::env::JoinPathsError,
    },
}

/// Keeps a private child-command directory alive for one VM.
#[doc(hidden)]
pub struct ChildCommandGuard {
    root: Arc<ChildCommandRoot>,
}

impl ChildCommandGuard {
    /// The private runtime root. Exposed for integration tests and diagnostics.
    #[doc(hidden)]
    pub fn path(&self) -> &Path {
        &self.root.path
    }
}

struct ChildCommandRoot {
    path: PathBuf,
    /// Set only once the directory is confirmed gone, so a failed removal is
    /// retried by the next cleanup (drop or process exit).
    cleaned: std::sync::Mutex<bool>,
}

impl ChildCommandRoot {
    fn create() -> Result<Arc<Self>, ChildCommandInstallError> {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let base = std::env::temp_dir();
        let pid = std::process::id();
        let mut created_path = None;
        for _ in 0..256 {
            let seq = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos());
            let candidate = base.join(format!("dreamvm-runtime-{pid}-{nanos:09}-{seq}"));
            let res = {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt as _;
                    std::fs::DirBuilder::new().mode(0o700).create(&candidate)
                }
                #[cfg(not(unix))]
                {
                    std::fs::create_dir(&candidate)
                }
            };
            match res {
                Ok(()) => {
                    created_path = Some(candidate);
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(source) => return Err(ChildCommandInstallError::PrivateDirectory { source }),
            }
        }
        let path = created_path.ok_or_else(|| ChildCommandInstallError::PrivateDirectory {
            source: std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "exhausted private runtime directory candidates",
            ),
        })?;
        let root = Arc::new(Self {
            path,
            cleaned: std::sync::Mutex::new(false),
        });
        register(&root);
        Ok(root)
    }

    fn cleanup(&self) {
        let mut cleaned = self
            .cleaned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !*cleaned {
            *cleaned = match std::fs::remove_dir_all(&self.path) {
                Ok(()) => true,
                Err(error) => error.kind() == std::io::ErrorKind::NotFound,
            };
        }
    }
}

impl Drop for ChildCommandRoot {
    fn drop(&mut self) {
        self.cleanup();
    }
}

impl ProcessExitCleanup for ChildCommandRoot {
    fn cleanup_before_process_exit(&self) {
        self.cleanup();
    }
}

/// Install a policy into one VM-owned environment.
///
/// `reuse_adjacent` is an executable-layout optimization used by the stock CLI.
/// Embedders use a private directory so independent VMs do not share policy
/// state.
#[doc(hidden)]
pub fn install_child_commands(
    environment: &EnvStore,
    policy: &ChildCommandPolicy,
    reuse_adjacent: bool,
) -> Result<Option<ChildCommandGuard>, ChildCommandInstallError> {
    if policy.is_empty() {
        return Ok(None);
    }

    let executable = std::env::current_exe()
        .map_err(|source| ChildCommandInstallError::CurrentExecutable { source })?;
    let executable = executable.canonicalize().map_err(|source| {
        ChildCommandInstallError::ResolveExecutable {
            path: executable,
            source,
        }
    })?;

    install_for_executable(environment, policy, executable, reuse_adjacent)
}

fn install_for_executable(
    environment: &EnvStore,
    policy: &ChildCommandPolicy,
    executable: PathBuf,
    reuse_adjacent: bool,
) -> Result<Option<ChildCommandGuard>, ChildCommandInstallError> {
    // An adjacent directory that cannot be joined into PATH (its name holds the
    // PATH separator) is skipped in favor of the private directory.
    if reuse_adjacent
        && let Some(parent) = executable.parent()
        && command_directory_targets(parent, &executable, policy)
        && prepend_path(environment, parent).is_ok()
    {
        if environment.get("HOME").is_none() {
            let root = ChildCommandRoot::create()?;
            install_private_home(environment, &root.path)?;
            return Ok(Some(ChildCommandGuard { root }));
        }
        return Ok(None);
    }

    let root = ChildCommandRoot::create()?;
    let directory = root.path.join("bin");
    std::fs::create_dir(&directory)
        .map_err(|source| ChildCommandInstallError::PrivateDirectory { source })?;
    #[cfg(unix)]
    let command_executable = executable.as_path();
    #[cfg(not(unix))]
    let local_executable = stage_local_executable(&executable, &directory).map_err(|source| {
        ChildCommandInstallError::LocalExecutable {
            path: local_executable_path(&directory),
            source,
        }
    })?;
    #[cfg(not(unix))]
    let command_executable = local_executable.as_path();

    for name in policy.command_names() {
        let path = command_entry_path(&directory, name);
        create_command_entry(command_executable, &path).map_err(|source| {
            ChildCommandInstallError::CommandEntry {
                name: name.to_owned(),
                path,
                source,
            }
        })?;
    }
    if environment.get("HOME").is_none() {
        install_private_home(environment, &root.path)?;
    }
    prepend_path(environment, &directory)?;
    Ok(Some(ChildCommandGuard { root }))
}

fn install_private_home(
    environment: &EnvStore,
    root: &Path,
) -> Result<(), ChildCommandInstallError> {
    let home = root.join("home");
    std::fs::create_dir(&home).map_err(|source| ChildCommandInstallError::PrivateHome {
        path: home.clone(),
        source,
    })?;
    environment.put("HOME", home);
    Ok(())
}

fn prepend_path(environment: &EnvStore, directory: &Path) -> Result<(), ChildCommandInstallError> {
    let mut paths = vec![directory.to_path_buf()];
    if let Some(current) = environment.get("PATH")
        && !current.is_empty()
    {
        paths.extend(std::env::split_paths(&current));
    }
    let path =
        std::env::join_paths(paths).map_err(|source| ChildCommandInstallError::Path { source })?;
    environment.put("PATH", path);
    Ok(())
}

/// Whether every adjacent command entry resolves to the exact executable.
///
/// Each adjacent entry's canonical path must equal the canonical executable
/// path: a symlink to the executable matches, and so does an entry that is
/// the executable's own file (its basename living in that directory, with no
/// link at all). An equivalent copied or hard-linked twin has its own
/// canonical path and does not match, so such a layout falls through to
/// private staging.
fn command_directory_targets(
    directory: &Path,
    executable: &Path,
    policy: &ChildCommandPolicy,
) -> bool {
    policy.command_names().all(|name| {
        command_entry_path(directory, name)
            .canonicalize()
            .is_ok_and(|target| target == executable)
    })
}

fn command_entry_path(directory: &Path, name: &str) -> PathBuf {
    if std::env::consts::EXE_SUFFIX.is_empty() {
        directory.join(name)
    } else {
        directory.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
    }
}

#[cfg(unix)]
fn create_command_entry(executable: &Path, path: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(executable, path)
}

#[cfg(not(unix))]
fn create_command_entry(executable: &Path, path: &Path) -> std::io::Result<()> {
    hard_link_or_copy(executable, path)
}

#[cfg(not(unix))]
fn local_executable_path(directory: &Path) -> PathBuf {
    directory.join(format!(".dreamvm-child{}", std::env::consts::EXE_SUFFIX))
}

#[cfg(not(unix))]
fn stage_local_executable(executable: &Path, directory: &Path) -> std::io::Result<PathBuf> {
    let local = local_executable_path(directory);
    hard_link_or_copy(executable, &local)?;
    Ok(local)
}

#[cfg(not(unix))]
fn hard_link_or_copy(source: &Path, destination: &Path) -> std::io::Result<()> {
    match std::fs::hard_link(source, destination) {
        Ok(()) => Ok(()),
        Err(_) => std::fs::copy(source, destination).map(|_| ()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_names_are_validated_and_deduplicated() {
        let policy = ChildCommandPolicy::new()
            .with_current_executable("rebar3")
            .unwrap()
            .with_current_executable("rebar3")
            .unwrap();
        assert_eq!(policy.command_names().collect::<Vec<_>>(), ["rebar3"]);

        for invalid in ["", ".", "..", "bin/mix", "bin\\mix", "mix\0old"] {
            assert!(
                ChildCommandPolicy::new()
                    .with_current_executable(invalid)
                    .is_err(),
                "accepted {invalid:?}"
            );
        }
    }

    #[test]
    fn private_install_prepends_commands_and_supplies_home() {
        let explicit_path = tempfile::TempDir::new().unwrap();
        let environment = EnvStore::from_pairs([("PATH", explicit_path.path())]);
        let policy = ChildCommandPolicy::new()
            .with_current_executable("mix")
            .unwrap()
            .with_current_executable("rebar3")
            .unwrap();

        let guard = install_child_commands(&environment, &policy, false)
            .unwrap()
            .expect("a private command directory");
        let paths = std::env::split_paths(&environment.get("PATH").unwrap()).collect::<Vec<_>>();
        let tool_path = guard.path().join("bin");
        assert_eq!(paths, [tool_path.as_path(), explicit_path.path()]);
        assert_eq!(
            environment.get("HOME").as_deref(),
            Some(guard.path().join("home").as_os_str())
        );
        for name in ["mix", "rebar3"] {
            let entry = command_entry_path(&tool_path, name);
            assert!(entry.is_file(), "missing child-command entry {entry:?}");
            #[cfg(unix)]
            assert_eq!(
                entry.canonicalize().unwrap(),
                std::env::current_exe().unwrap().canonicalize().unwrap()
            );
            #[cfg(not(unix))]
            assert_eq!(
                std::fs::read(&entry).unwrap(),
                std::fs::read(std::env::current_exe().unwrap()).unwrap(),
                "child-command entry {entry:?} must carry the executable's contents"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn adjacent_directory_that_cannot_join_path_falls_back_to_a_private_one() {
        let root = tempfile::TempDir::new().unwrap().keep();
        let adjacent = root.canonicalize().unwrap().join("with:separator");
        std::fs::create_dir(&adjacent).unwrap();
        let executable = adjacent.join("tool");
        std::fs::write(&executable, b"").unwrap();
        std::os::unix::fs::symlink(&executable, adjacent.join("mix")).unwrap();
        let policy = ChildCommandPolicy::new()
            .with_current_executable("mix")
            .unwrap();
        let environment = EnvStore::from_pairs([("HOME", "/nonexistent-home")]);

        let guard = install_for_executable(&environment, &policy, executable, true)
            .unwrap()
            .expect("a private command directory");
        let first = std::env::split_paths(&environment.get("PATH").unwrap())
            .next()
            .unwrap();
        assert_eq!(first, guard.path().join("bin"));
        drop(guard);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn command_entries_use_the_platform_executable_suffix() {
        let directory = Path::new("commands");
        assert_eq!(
            command_entry_path(directory, "mix"),
            directory.join(format!("mix{}", std::env::consts::EXE_SUFFIX))
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_finds_and_executes_a_private_command_by_its_bare_name() {
        // The installed entry points back to this libtest executable. `--list`
        // proves Windows can discover and execute the suffixed bare command;
        // CLI argv-zero dispatch is covered in dreamvm-cli.
        let environment = EnvStore::from_pairs(std::iter::empty::<(&str, &str)>());
        let policy = ChildCommandPolicy::new()
            .with_current_executable("mix")
            .unwrap();
        let _guard = install_child_commands(&environment, &policy, false)
            .unwrap()
            .unwrap();

        let output = std::process::Command::new("mix")
            .arg("--list")
            .env("PATH", environment.get("PATH").unwrap())
            .output()
            .expect("Windows must resolve mix.exe from the private PATH");
        assert!(output.status.success());
    }

    #[test]
    fn separate_installs_get_separate_paths() {
        let policy = ChildCommandPolicy::current_executable();
        let first_environment = EnvStore::from_pairs(std::iter::empty::<(&str, &str)>());
        let second_environment = EnvStore::from_pairs(std::iter::empty::<(&str, &str)>());
        let first = install_child_commands(&first_environment, &policy, false)
            .unwrap()
            .unwrap();
        let second = install_child_commands(&second_environment, &policy, false)
            .unwrap()
            .unwrap();

        assert_ne!(first.path(), second.path());
        assert_ne!(
            first_environment.get("PATH"),
            second_environment.get("PATH")
        );
        assert_ne!(
            first_environment.get("HOME"),
            second_environment.get("HOME")
        );
    }

    #[test]
    fn hard_exit_cleanup_releases_a_live_private_root() {
        let environment = EnvStore::from_pairs(std::iter::empty::<(&str, &str)>());
        let policy = ChildCommandPolicy::new()
            .with_current_executable("mix")
            .unwrap();
        let guard = install_child_commands(&environment, &policy, false)
            .unwrap()
            .unwrap();
        let path = guard.path().to_path_buf();
        assert!(path.is_dir());

        guard.root.cleanup();

        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn failed_cleanup_is_retried_by_the_next_cleanup() {
        use std::os::unix::fs::PermissionsExt as _;

        let environment = EnvStore::from_pairs(std::iter::empty::<(&str, &str)>());
        let policy = ChildCommandPolicy::new()
            .with_current_executable("mix")
            .unwrap();
        let guard = install_child_commands(&environment, &policy, false)
            .unwrap()
            .unwrap();
        let path = guard.path().to_path_buf();
        // A read-only directory holding a file cannot be emptied (for a
        // non-root user), so the first removal fails part way.
        let locked = path.join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("entry"), b"x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();

        guard.root.cleanup();
        if !path.exists() {
            // Running with privileges that ignore directory modes: the first
            // removal succeeded, so there is no `locked` left to restore.
            return;
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        guard.root.cleanup();

        assert!(
            !path.exists(),
            "a failed removal must not mark the root cleaned"
        );
    }
}
