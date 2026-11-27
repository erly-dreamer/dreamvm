#![forbid(unsafe_code)]

//! Sanctioned, dependency-light discovery for on-disk OTP and Elixir runtime roots.
//!
//! Shared downward by `dreamvm-host-runtime` (`VmConfig::with_otp`,
//! `VmConfig::with_elixir`, `VmConfig::from_project`) and `dreamvm-build`
//! (`dreamvm_build::toolchain`).
//!
//! Discovery never spawns bare `erl` / `elixir` / `mix` literals from `PATH`.
//! Every `PATH` candidate is resolved to an absolute path (preserving symlink
//! `argv[0]` basenames so `dreamvm link` shims recognize themselves), validated
//! for required OTP/Elixir `lib/*/ebin` directories, and (for wrapper `erl`
//! executables) probed with `DREAMVM_OTP_DISCOVERY=1` so `dreamvm` self-shims
//! reject discovery cleanly and scanning continues across `PATH`.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Internal probe sentinel passed to candidate `erl` executables so `dreamvm`
/// shims on `PATH` reject OTP discovery instead of answering for themselves.
pub const OTP_DISCOVERY_SENTINEL_ENV: &str = "DREAMVM_OTP_DISCOVERY";

/// Bounded wait for a single `erl` `code:root_dir()` probe subprocess.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Error returned when an explicitly configured OTP or Elixir root is invalid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid {runtime} runtime root `{}` ({source_name}): {reason}", path.display())]
pub struct DiscoveryError {
    /// `"otp"` or `"elixir"`.
    pub runtime: &'static str,
    /// Where the root came from (e.g. `"DREAMVM_OTP_ROOT"` or `"[toolchain] otp_root"`).
    pub source_name: &'static str,
    /// The rejected directory path.
    pub path: PathBuf,
    /// Human-readable validation failure.
    pub reason: &'static str,
}

/// Returns `true` when `lib_dir` contains `<app>/ebin` or `<app>-<vsn>/ebin`.
fn has_app_ebin(lib_dir: &Path, app: &str) -> bool {
    if lib_dir.join(app).join("ebin").is_dir() {
        return true;
    }
    let Ok(entries) = std::fs::read_dir(lib_dir) else {
        return false;
    };
    let prefix = format!("{app}-");
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if (name_str == app || name_str.starts_with(&prefix)) && entry.path().join("ebin").is_dir()
        {
            return true;
        }
    }
    false
}

/// Returns `true` when `root` looks like a usable Erlang/OTP installation root
/// containing both `lib/kernel*/ebin` and `lib/stdlib*/ebin`.
#[must_use]
pub fn is_valid_otp_root(root: &Path) -> bool {
    let lib = root.join("lib");
    lib.is_dir() && has_app_ebin(&lib, "kernel") && has_app_ebin(&lib, "stdlib")
}

/// Returns `true` when `root` looks like a usable Elixir installation root
/// containing `lib/elixir/ebin` (or `lib/elixir-*/ebin`).
#[must_use]
pub fn is_valid_elixir_root(root: &Path) -> bool {
    let lib = root.join("lib");
    lib.is_dir() && has_app_ebin(&lib, "elixir")
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

/// Enumerate candidate absolute paths for `name` across `path_var` in `PATH` order,
/// deduplicating canonicalized targets.
#[must_use]
pub fn find_executables_on_path(name: &str, path_var: Option<&OsStr>) -> Vec<PathBuf> {
    let Some(path_var) = path_var else {
        return Vec::new();
    };
    #[cfg(windows)]
    let candidates_for = |dir: &Path| -> Vec<PathBuf> {
        let mut out = vec![dir.join(name)];
        for ext in [".exe", ".bat", ".cmd"] {
            out.push(dir.join(format!("{name}{ext}")));
        }
        out
    };
    #[cfg(not(windows))]
    let candidates_for = |dir: &Path| -> Vec<PathBuf> { vec![dir.join(name)] };

    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for dir in std::env::split_paths(path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for candidate in candidates_for(&dir) {
            if !is_executable_file(&candidate) {
                continue;
            }
            let abs = if candidate.is_absolute() {
                candidate
            } else if let Ok(cwd) = std::env::current_dir() {
                cwd.join(candidate)
            } else {
                candidate
            };
            let dedup_key = std::fs::canonicalize(&abs).unwrap_or_else(|_| abs.clone());
            if seen.insert(dedup_key) {
                found.push(abs);
            }
        }
    }
    found
}

/// Try to infer an OTP root directly from an `erl` executable path without
/// spawning a subprocess (handles `<root>/bin/erl`, `<root>/erts-<vsn>/bin/erl`,
/// and `<prefix>/bin/erl` alongside `<prefix>/lib/erlang`).
fn otp_root_from_exe_layout(exe: &Path) -> Option<PathBuf> {
    let canonical = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    for base in [exe, canonical.as_path()] {
        for ancestor in base.ancestors().skip(1).take(3) {
            if is_valid_otp_root(ancestor) {
                return Some(ancestor.to_path_buf());
            }
            let lib_erlang = ancestor.join("lib").join("erlang");
            if is_valid_otp_root(&lib_erlang) {
                return Some(lib_erlang);
            }
        }
    }
    None
}

/// Probe a resolved absolute `erl` executable for `code:root_dir()` with
/// `DREAMVM_OTP_DISCOVERY=1` set so `dreamvm` self-shims reject cleanly.
fn probe_otp_root(abs_erl: &Path) -> Option<PathBuf> {
    probe_otp_root_with_timeout(abs_erl, PROBE_TIMEOUT)
}

fn probe_otp_root_with_timeout(abs_erl: &Path, timeout: Duration) -> Option<PathBuf> {
    let mut cmd = Command::new(abs_erl);
    cmd.env(OTP_DISCOVERY_SENTINEL_ENV, "1")
        .args([
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
            r#"io:format("~s", [code:root_dir()]), halt(0)."#,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.process_group(0);
    }

    let mut child = cmd.spawn().ok()?;
    #[cfg(unix)]
    let pgid = rustix::process::Pid::from_child(&child);
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let (out_tx, out_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        let _ = out_tx.send(buf);
    });
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    #[cfg(unix)]
                    let _ =
                        rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                #[cfg(unix)]
                let _ = rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };

    let remaining = deadline.saturating_duration_since(Instant::now());
    let stdout_bytes = out_rx.recv_timeout(remaining).ok();
    #[cfg(unix)]
    let _ = rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);

    if !status.is_some_and(|s| s.success()) {
        return None;
    }
    let trimmed = String::from_utf8(stdout_bytes?).ok()?;
    let trimmed = trimmed.trim();
    if trimmed.is_empty() {
        return None;
    }
    let root = PathBuf::from(trimmed);
    is_valid_otp_root(&root).then_some(root)
}

/// Resolve an OTP installation root using explicit env -> `[toolchain] otp_root` -> `PATH`.
///
/// Empty environment values are ignored. A non-empty explicit env or config path
/// that does not contain `lib/kernel*/ebin` and `lib/stdlib*/ebin` returns
/// [`DiscoveryError`].
///
/// # Errors
///
/// Returns [`DiscoveryError`] when `explicit_env` or `config_root` is set to a
/// directory that is not a valid OTP installation root.
pub fn discover_otp_root_with(
    explicit_env: Option<&OsStr>,
    config_root: Option<&Path>,
    path_var: Option<&OsStr>,
) -> Result<Option<PathBuf>, DiscoveryError> {
    if let Some(env_root) = explicit_env.filter(|v| !v.is_empty()) {
        let path = PathBuf::from(env_root);
        if is_valid_otp_root(&path) {
            return Ok(Some(path));
        }
        return Err(DiscoveryError {
            runtime: "otp",
            source_name: "DREAMVM_OTP_ROOT",
            path,
            reason: "directory does not contain lib/kernel*/ebin and lib/stdlib*/ebin",
        });
    }
    if let Some(cfg_root) = config_root {
        if is_valid_otp_root(cfg_root) {
            return Ok(Some(cfg_root.to_path_buf()));
        }
        return Err(DiscoveryError {
            runtime: "otp",
            source_name: "[toolchain] otp_root",
            path: cfg_root.to_path_buf(),
            reason: "directory does not contain lib/kernel*/ebin and lib/stdlib*/ebin",
        });
    }
    for candidate in find_executables_on_path("erl", path_var) {
        if let Some(root) = otp_root_from_exe_layout(&candidate) {
            return Ok(Some(root));
        }
        // Preserve `candidate`'s own path (do not canonicalize) so an `erl -> dreamvm`
        // symlink keeps `argv[0] = ".../erl"` when probed with `DREAMVM_OTP_DISCOVERY=1`.
        if let Some(root) = probe_otp_root(&candidate) {
            return Ok(Some(root));
        }
    }
    Ok(None)
}

/// Resolve an OTP installation root from `DREAMVM_OTP_ROOT`, optional `config_root`,
/// and `PATH`.
///
/// # Errors
///
/// Returns [`DiscoveryError`] when `DREAMVM_OTP_ROOT` or `config_root` points to
/// an invalid OTP root.
pub fn discover_otp_root(config_root: Option<&Path>) -> Result<Option<PathBuf>, DiscoveryError> {
    let env_root: Option<OsString> = std::env::var_os("DREAMVM_OTP_ROOT");
    let path_var: Option<OsString> = std::env::var_os("PATH");
    discover_otp_root_with(env_root.as_deref(), config_root, path_var.as_deref())
}

/// Try to infer an Elixir root directly from an `elixir` or `mix` executable
/// path (`<canonical_exe>/../../lib/elixir/ebin`) without spawning a subprocess.
fn elixir_root_from_exe_layout(exe: &Path) -> Option<PathBuf> {
    let canonical = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    for base in [canonical.as_path(), exe] {
        if let Some(root) = base.parent().and_then(Path::parent)
            && is_valid_elixir_root(root)
        {
            return Some(root.to_path_buf());
        }
    }
    None
}

/// Resolve an Elixir installation root using explicit env -> `[toolchain] elixir_root` -> `PATH`.
///
/// Inspects `<canonical_exe>/../../lib/elixir/ebin` directly without spawning a
/// subprocess.
///
/// # Errors
///
/// Returns [`DiscoveryError`] when `explicit_env` or `config_root` points to a
/// directory that does not contain `lib/elixir/ebin`.
pub fn discover_elixir_root_with(
    explicit_env: Option<&OsStr>,
    config_root: Option<&Path>,
    path_var: Option<&OsStr>,
) -> Result<Option<PathBuf>, DiscoveryError> {
    if let Some(env_root) = explicit_env.filter(|v| !v.is_empty()) {
        let path = PathBuf::from(env_root);
        if is_valid_elixir_root(&path) {
            return Ok(Some(path));
        }
        return Err(DiscoveryError {
            runtime: "elixir",
            source_name: "DREAMVM_ELIXIR_ROOT",
            path,
            reason: "directory does not contain lib/elixir/ebin",
        });
    }
    if let Some(cfg_root) = config_root {
        if is_valid_elixir_root(cfg_root) {
            return Ok(Some(cfg_root.to_path_buf()));
        }
        return Err(DiscoveryError {
            runtime: "elixir",
            source_name: "[toolchain] elixir_root",
            path: cfg_root.to_path_buf(),
            reason: "directory does not contain lib/elixir/ebin",
        });
    }
    for tool in ["elixir", "mix"] {
        for candidate in find_executables_on_path(tool, path_var) {
            if let Some(root) = elixir_root_from_exe_layout(&candidate) {
                return Ok(Some(root));
            }
        }
    }
    Ok(None)
}

/// Resolve an Elixir installation root from `DREAMVM_ELIXIR_ROOT`, optional
/// `config_root`, and `PATH`.
///
/// # Errors
///
/// Returns [`DiscoveryError`] when `DREAMVM_ELIXIR_ROOT` or `config_root` points
/// to an invalid Elixir root.
pub fn discover_elixir_root(config_root: Option<&Path>) -> Result<Option<PathBuf>, DiscoveryError> {
    let env_root: Option<OsString> = std::env::var_os("DREAMVM_ELIXIR_ROOT");
    let path_var: Option<OsString> = std::env::var_os("PATH");
    discover_elixir_root_with(env_root.as_deref(), config_root, path_var.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_fake_otp(root: &Path) {
        std::fs::create_dir_all(root.join("lib/kernel-10.2/ebin")).unwrap();
        std::fs::create_dir_all(root.join("lib/stdlib-6.2/ebin")).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
    }

    fn make_fake_elixir(root: &Path) {
        std::fs::create_dir_all(root.join("lib/elixir/ebin")).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
    }

    #[cfg(unix)]
    fn write_exec_script(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn root_validators_check_required_app_ebins() {
        let tmp = tempfile::tempdir().unwrap();
        let otp = tmp.path().join("otp");
        assert!(!is_valid_otp_root(&otp));
        std::fs::create_dir_all(otp.join("lib/stdlib-6.2/ebin")).unwrap();
        assert!(!is_valid_otp_root(&otp));
        std::fs::create_dir_all(otp.join("lib/kernel-10.2/ebin")).unwrap();
        assert!(is_valid_otp_root(&otp));

        let elixir = tmp.path().join("elixir");
        assert!(!is_valid_elixir_root(&elixir));
        make_fake_elixir(&elixir);
        assert!(is_valid_elixir_root(&elixir));
    }

    #[test]
    fn explicit_invalid_env_or_config_roots_fail_loudly() {
        let tmp = tempfile::tempdir().unwrap();
        let bogus = tmp.path().join("not-otp");
        std::fs::create_dir_all(&bogus).unwrap();

        let err = discover_otp_root_with(Some(bogus.as_os_str()), None, None).unwrap_err();
        assert_eq!(err.source_name, "DREAMVM_OTP_ROOT");

        let err = discover_otp_root_with(None, Some(&bogus), None).unwrap_err();
        assert_eq!(err.source_name, "[toolchain] otp_root");

        let err = discover_elixir_root_with(Some(bogus.as_os_str()), None, None).unwrap_err();
        assert_eq!(err.source_name, "DREAMVM_ELIXIR_ROOT");
    }

    #[cfg(unix)]
    #[test]
    fn path_discovery_skips_self_shim_via_discovery_sentinel_and_finds_real_otp() {
        let tmp = tempfile::tempdir().unwrap();
        let shim_dir = tmp.path().join("shim-bin");
        std::fs::create_dir_all(&shim_dir).unwrap();
        // Simulated dreamvm `erl` shim: rejects DREAMVM_OTP_DISCOVERY=1.
        write_exec_script(
            &shim_dir.join("erl"),
            "#!/bin/sh\nif [ -n \"$DREAMVM_OTP_DISCOVERY\" ]; then exit 1; fi\necho /wrong\n",
        );

        let wrapper_dir = tmp.path().join("wrapper-bin");
        std::fs::create_dir_all(&wrapper_dir).unwrap();
        let real_otp = tmp.path().join("real-otp");
        make_fake_otp(&real_otp);
        write_exec_script(
            &wrapper_dir.join("erl"),
            &format!("#!/bin/sh\nprintf '%s' '{}'\n", real_otp.display()),
        );

        let joined = std::env::join_paths([&shim_dir, &wrapper_dir]).unwrap();
        let found = discover_otp_root_with(None, None, Some(&joined))
            .unwrap()
            .expect("should skip self-shim and resolve wrapper OTP root");
        assert_eq!(found, real_otp);
    }

    #[cfg(unix)]
    #[test]
    fn elixir_path_discovery_resolves_root_without_spawning() {
        let tmp = tempfile::tempdir().unwrap();
        let elixir = tmp.path().join("elixir-install");
        make_fake_elixir(&elixir);
        // Executable file that would fail if ever executed.
        write_exec_script(&elixir.join("bin/elixir"), "#!/bin/sh\nexit 99\n");

        let joined = std::env::join_paths([elixir.join("bin")]).unwrap();
        let found = discover_elixir_root_with(None, None, Some(&joined))
            .unwrap()
            .expect("should discover elixir root directly from layout");
        assert_eq!(found, std::fs::canonicalize(&elixir).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn otp_probe_bounds_pipe_holding_descendant_and_reaps_process_group() {
        let tmp = tempfile::tempdir().unwrap();
        let wrapper_erl = tmp.path().join("erl");
        let marker = tmp.path().join("leaked_descendant");
        // Wrapper exits immediately without writing a valid root while a backgrounded
        // child keeps stdout/stderr open for 30s; the 200ms probe deadline must fire
        // and kill the entire process group so the marker is never written.
        write_exec_script(
            &wrapper_erl,
            &format!(
                "#!/bin/sh\n(sleep 2; printf leaked > '{}') &\nexit 0\n",
                marker.display()
            ),
        );

        let started = Instant::now();
        let res = probe_otp_root_with_timeout(&wrapper_erl, Duration::from_millis(200));
        let elapsed = started.elapsed();
        assert_eq!(res, None);
        assert!(
            elapsed < Duration::from_secs(2),
            "pipe-holding descendant delayed probe beyond timeout: {elapsed:?}"
        );
        std::thread::sleep(Duration::from_millis(250));
        assert!(
            !marker.exists(),
            "process group kill must terminate backgrounded descendant"
        );
    }

    #[cfg(unix)]
    #[test]
    fn otp_discovery_preserves_symlink_argv0_when_probing_erl_shim() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_store = tmp.path().join("bin_store");
        let shim_dir = tmp.path().join("shims");
        let wrapper_dir = tmp.path().join("wrapper");
        let trap_otp = tmp.path().join("trap_otp");
        let real_otp = tmp.path().join("real_otp");
        std::fs::create_dir_all(&bin_store).unwrap();
        std::fs::create_dir_all(&shim_dir).unwrap();
        std::fs::create_dir_all(&wrapper_dir).unwrap();
        make_fake_otp(&trap_otp);
        make_fake_otp(&real_otp);

        // Simulates `dreamvm`: when invoked via an `erl` symlink with `DREAMVM_OTP_DISCOVERY=1`,
        // `basename "$0"` is `"erl"` and it rejects discovery (`exit 1`). If the caller
        // canonicalized the symlink before spawning, `basename "$0"` would be `"dreamvm"` and
        // this binary would return `trap_otp`.
        let fake_dreamvm = bin_store.join("dreamvm");
        write_exec_script(
            &fake_dreamvm,
            &format!(
                "#!/bin/sh\nif [ \"$(basename \"$0\")\" = \"erl\" ] && [ \"${{DREAMVM_OTP_DISCOVERY:-}}\" = \"1\" ]; then\n  exit 1\nfi\nprintf '%s' '{}'\n",
                trap_otp.display()
            ),
        );
        std::os::unix::fs::symlink(&fake_dreamvm, shim_dir.join("erl")).unwrap();

        write_exec_script(
            &wrapper_dir.join("erl"),
            &format!("#!/bin/sh\nprintf '%s' '{}'\n", real_otp.display()),
        );

        let joined = std::env::join_paths([&shim_dir, &wrapper_dir]).unwrap();
        let found = discover_otp_root_with(None, None, Some(&joined))
            .unwrap()
            .expect("must skip symlinked erl -> dreamvm and discover real_otp");
        assert_eq!(found, real_otp);
    }
}
