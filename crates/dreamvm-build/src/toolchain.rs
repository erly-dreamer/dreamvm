#![forbid(unsafe_code)]

//! Build-time toolchain discovery for `erlc`, `elixirc`, `mix`, `gleam`, and `rebar3`.
//!
//! Reuses [`dreamvm_host_runtime::toolchain_discovery`] downward (keeping the
//! workspace layer DAG strict) and always spawns resolved absolute `PathBuf`
//! executables rather than bare engine literals.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_host_runtime::toolchain_discovery::{
    DiscoveryError, discover_elixir_root_with, discover_otp_root_with, find_executables_on_path,
};

/// Environment variable overriding the pinned build-tool cache directory.
pub const BUILD_TOOL_CACHE_ENV: &str = "DREAMVM_BUILD_TOOL_CACHE";

/// Resolved executable invocation for a BEAM build tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolInvocation {
    /// Absolute path to the executable to spawn.
    pub program: PathBuf,
    /// Leading arguments prepended before tool-specific flags (e.g. `["erlc"]`
    /// when invoking through `dreamvm`).
    pub prefix_args: Vec<String>,
    /// Directories to prepend to `PATH` when running this tool (e.g. OTP `bin/`
    /// so `gleam` or `mix` invokes the matching `erlc`).
    pub path_prepend: Vec<PathBuf>,
}

impl ToolInvocation {
    /// Build a [`Command`] configured with [`Self::program`], [`Self::prefix_args`],
    /// and [`Self::path_prepend`] on `PATH`.
    #[must_use]
    pub fn command(&self) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.prefix_args);
        if !self.path_prepend.is_empty() {
            let mut entries = self.path_prepend.clone();
            if let Some(existing) = std::env::var_os("PATH") {
                entries.extend(std::env::split_paths(&existing));
            }
            if let Ok(joined) = std::env::join_paths(entries) {
                cmd.env("PATH", joined);
            }
        }
        cmd
    }
}

/// Errors returned while locating build-time BEAM compilers or project tools.
#[derive(Debug, thiserror::Error)]
pub enum ToolchainError {
    /// An explicitly configured OTP or Elixir root was invalid.
    #[error(transparent)]
    InvalidRoot(#[from] DiscoveryError),
    /// Required build tool could not be found in explicit roots, tool cache,
    /// `dreamvm` on `PATH`, or host `PATH`.
    #[error("could not locate `{tool}`: {guidance}")]
    ToolNotFound {
        /// Tool name (e.g. `"erlc"`, `"mix"`, `"gleam"`).
        tool: &'static str,
        /// Actionable setup guidance.
        guidance: &'static str,
    },
}

/// Emit `cargo:rerun-if-env-changed` directives for every toolchain environment
/// variable consulted by this module.
pub fn emit_toolchain_rerun_hints() {
    for var in [
        "DREAMVM_OTP_ROOT",
        "DREAMVM_ELIXIR_ROOT",
        BUILD_TOOL_CACHE_ENV,
        "PATH",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }
}

fn bin_executable(root: &Path, name: &str) -> Option<PathBuf> {
    let bin_dir = root.join("bin");
    #[cfg(windows)]
    let candidates = [
        bin_dir.join(format!("{name}.exe")),
        bin_dir.join(format!("{name}.bat")),
        bin_dir.join(format!("{name}.cmd")),
        bin_dir.join(name),
    ];
    #[cfg(not(windows))]
    let candidates = [bin_dir.join(name)];
    candidates.into_iter().find(|p| p.is_file())
}

fn find_dreamvm_on_path(path_var: Option<&OsStr>) -> Option<PathBuf> {
    find_executables_on_path("dreamvm", path_var)
        .into_iter()
        .next()
}

fn tool_cache_dir_with(
    cache_env: Option<&OsStr>,
    xdg_cache: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(dir) = cache_env.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if let Some(xdg) = xdg_cache.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("dreamvm").join("tools"));
    }
    home.filter(|v| !v.is_empty()).map(|h| {
        PathBuf::from(h)
            .join(".cache")
            .join("dreamvm")
            .join("tools")
    })
}

fn find_cached_tool(cache_dir: &Path, tool_name: &str) -> Option<PathBuf> {
    if !cache_dir.is_dir() {
        return None;
    }
    let exe_names: &[&str] = if cfg!(windows) {
        &[".exe", ".bat", ".cmd", ""]
    } else {
        &[""]
    };
    // Direct `<cache>/<tool>` or `<cache>/<tool>-*/<tool>` or `<cache>/<tool>/<version>/<tool>`.
    for suffix in exe_names {
        let direct = cache_dir.join(format!("{tool_name}{suffix}"));
        if direct.is_file() {
            return Some(direct);
        }
    }
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(cache_dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs.reverse();
    for dir in dirs {
        let dir_name = dir.file_name().and_then(OsStr::to_str).unwrap_or_default();
        if dir_name != tool_name && !dir_name.starts_with(&format!("{tool_name}-")) {
            continue;
        }
        for suffix in exe_names {
            let direct = dir.join(format!("{tool_name}{suffix}"));
            if direct.is_file() {
                return Some(direct);
            }
            let in_bin = dir.join("bin").join(format!("{tool_name}{suffix}"));
            if in_bin.is_file() {
                return Some(in_bin);
            }
        }
        // Check `<cache>/<tool>/<version>/<tool>`.
        if let Ok(sub) = std::fs::read_dir(&dir) {
            let mut versions: Vec<PathBuf> = sub
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            versions.sort();
            versions.reverse();
            for ver in versions {
                for suffix in exe_names {
                    let candidate = ver.join(format!("{tool_name}{suffix}"));
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }
    }
    None
}

/// Resolve the Erlang compiler (`erlc`).
///
/// Precedence:
/// 1. Explicit `DREAMVM_OTP_ROOT` (`<root>/bin/erlc`).
/// 2. Sanctioned host OTP discovery (`toolchain_discovery::discover_otp_root`).
/// 3. `dreamvm` binary on `PATH` (`dreamvm erlc`) when host Erlang is absent.
/// 4. Direct `erlc` executable on `PATH`.
///
/// # Errors
///
/// Returns [`ToolchainError`] if `DREAMVM_OTP_ROOT` is invalid or no `erlc` can
/// be located.
pub fn resolve_erlc() -> Result<ToolInvocation, ToolchainError> {
    let otp_env = std::env::var_os("DREAMVM_OTP_ROOT");
    let path_var = std::env::var_os("PATH");
    resolve_erlc_with(otp_env.as_deref(), path_var.as_deref())
}

fn resolve_erlc_with(
    otp_env: Option<&OsStr>,
    path_var: Option<&OsStr>,
) -> Result<ToolInvocation, ToolchainError> {
    if let Some(root) = discover_otp_root_with(otp_env, None, None)?
        && let Some(erlc) = bin_executable(&root, "erlc")
    {
        return Ok(ToolInvocation {
            program: erlc,
            prefix_args: Vec::new(),
            path_prepend: vec![root.join("bin")],
        });
    }
    if let Some(root) = discover_otp_root_with(None, None, path_var)?
        && let Some(erlc) = bin_executable(&root, "erlc")
    {
        return Ok(ToolInvocation {
            program: erlc,
            prefix_args: Vec::new(),
            path_prepend: vec![root.join("bin")],
        });
    }
    if let Some(dreamvm) = find_dreamvm_on_path(path_var) {
        return Ok(ToolInvocation {
            program: dreamvm,
            prefix_args: vec!["erlc".to_owned()],
            path_prepend: Vec::new(),
        });
    }
    if let Some(erlc) = find_executables_on_path("erlc", path_var)
        .into_iter()
        .next()
    {
        return Ok(ToolInvocation {
            program: erlc,
            prefix_args: Vec::new(),
            path_prepend: Vec::new(),
        });
    }
    Err(ToolchainError::ToolNotFound {
        tool: "erlc",
        guidance: "set DREAMVM_OTP_ROOT, install Erlang (`mise install`), or put `dreamvm` on PATH",
    })
}

fn resolve_elixir_tool_with(
    tool: &'static str,
    otp_env: Option<&OsStr>,
    elixir_env: Option<&OsStr>,
    path_var: Option<&OsStr>,
) -> Result<ToolInvocation, ToolchainError> {
    let otp_bin = discover_otp_root_with(otp_env, None, path_var)
        .ok()
        .flatten()
        .map(|r| r.join("bin"));

    if let Some(root) = discover_elixir_root_with(elixir_env, None, None)?
        && let Some(exe) = bin_executable(&root, tool)
    {
        let mut prepend = vec![root.join("bin")];
        if let Some(bin) = otp_bin {
            prepend.push(bin);
        }
        return Ok(ToolInvocation {
            program: exe,
            prefix_args: Vec::new(),
            path_prepend: prepend,
        });
    }
    if let Some(root) = discover_elixir_root_with(None, None, path_var)?
        && let Some(exe) = bin_executable(&root, tool)
    {
        let mut prepend = vec![root.join("bin")];
        if let Some(bin) = otp_bin {
            prepend.push(bin);
        }
        return Ok(ToolInvocation {
            program: exe,
            prefix_args: Vec::new(),
            path_prepend: prepend,
        });
    }
    if let Some(dreamvm) = find_dreamvm_on_path(path_var) {
        return Ok(ToolInvocation {
            program: dreamvm,
            prefix_args: vec![tool.to_owned()],
            path_prepend: otp_bin.into_iter().collect(),
        });
    }
    if let Some(exe) = find_executables_on_path(tool, path_var).into_iter().next() {
        return Ok(ToolInvocation {
            program: exe,
            prefix_args: Vec::new(),
            path_prepend: otp_bin.into_iter().collect(),
        });
    }
    Err(ToolchainError::ToolNotFound {
        tool,
        guidance: "set DREAMVM_ELIXIR_ROOT, install Elixir (`mise install`), or put `dreamvm` on PATH",
    })
}

/// Resolve the Elixir compiler (`elixirc`).
///
/// # Errors
///
/// Returns [`ToolchainError`] if `DREAMVM_ELIXIR_ROOT` is invalid or `elixirc`
/// cannot be located.
pub fn resolve_elixirc() -> Result<ToolInvocation, ToolchainError> {
    let otp_env: Option<OsString> = std::env::var_os("DREAMVM_OTP_ROOT");
    let elixir_env: Option<OsString> = std::env::var_os("DREAMVM_ELIXIR_ROOT");
    let path_var: Option<OsString> = std::env::var_os("PATH");
    resolve_elixir_tool_with(
        "elixirc",
        otp_env.as_deref(),
        elixir_env.as_deref(),
        path_var.as_deref(),
    )
}

/// Resolve the Mix build tool (`mix`).
///
/// # Errors
///
/// Returns [`ToolchainError`] if `DREAMVM_ELIXIR_ROOT` is invalid or `mix`
/// cannot be located.
pub fn resolve_mix() -> Result<ToolInvocation, ToolchainError> {
    let otp_env: Option<OsString> = std::env::var_os("DREAMVM_OTP_ROOT");
    let elixir_env: Option<OsString> = std::env::var_os("DREAMVM_ELIXIR_ROOT");
    let path_var: Option<OsString> = std::env::var_os("PATH");
    resolve_elixir_tool_with(
        "mix",
        otp_env.as_deref(),
        elixir_env.as_deref(),
        path_var.as_deref(),
    )
}

fn resolve_cached_or_path_tool(
    tool: &'static str,
    guidance: &'static str,
) -> Result<ToolInvocation, ToolchainError> {
    let otp_env = std::env::var_os("DREAMVM_OTP_ROOT");
    let cache_env = std::env::var_os(BUILD_TOOL_CACHE_ENV);
    let xdg_cache = std::env::var_os("XDG_CACHE_HOME");
    let home = std::env::var_os("HOME");
    let path_var = std::env::var_os("PATH");
    resolve_cached_or_path_tool_with(
        tool,
        guidance,
        otp_env.as_deref(),
        cache_env.as_deref(),
        xdg_cache.as_deref(),
        home.as_deref(),
        path_var.as_deref(),
    )
}

fn resolve_cached_or_path_tool_with(
    tool: &'static str,
    guidance: &'static str,
    otp_env: Option<&OsStr>,
    cache_env: Option<&OsStr>,
    xdg_cache: Option<&OsStr>,
    home: Option<&OsStr>,
    path_var: Option<&OsStr>,
) -> Result<ToolInvocation, ToolchainError> {
    let otp_bin = discover_otp_root_with(otp_env, None, path_var)
        .ok()
        .flatten()
        .map(|r| r.join("bin"));
    if let Some(cache_dir) = tool_cache_dir_with(cache_env, xdg_cache, home)
        && let Some(cached) = find_cached_tool(&cache_dir, tool)
    {
        return Ok(ToolInvocation {
            program: cached,
            prefix_args: Vec::new(),
            path_prepend: otp_bin.into_iter().collect(),
        });
    }
    if let Some(exe) = find_executables_on_path(tool, path_var).into_iter().next() {
        return Ok(ToolInvocation {
            program: exe,
            prefix_args: Vec::new(),
            path_prepend: otp_bin.into_iter().collect(),
        });
    }
    Err(ToolchainError::ToolNotFound { tool, guidance })
}

/// Resolve the Gleam compiler (`gleam`), checking the `dreamvm` tool cache first
/// and then host `PATH`.
///
/// # Errors
///
/// Returns [`ToolchainError::ToolNotFound`] if `gleam` cannot be located.
pub fn resolve_gleam() -> Result<ToolInvocation, ToolchainError> {
    resolve_cached_or_path_tool(
        "gleam",
        "install Gleam (`mise install`) or populate DREAMVM_BUILD_TOOL_CACHE",
    )
}

/// Resolve `rebar3`, checking the `dreamvm` tool cache first and then host `PATH`.
///
/// # Errors
///
/// Returns [`ToolchainError::ToolNotFound`] if `rebar3` cannot be located.
pub fn resolve_rebar3() -> Result<ToolInvocation, ToolchainError> {
    resolve_cached_or_path_tool(
        "rebar3",
        "install rebar3 (`mise install`) or populate DREAMVM_BUILD_TOOL_CACHE",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn write_exec(path: &Path) {
        use std::os::unix::fs::PermissionsExt as _;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn resolve_erlc_prefers_explicit_otp_root_and_falls_back_to_dreamvm() {
        let tmp = tempfile::tempdir().unwrap();
        let otp = tmp.path().join("otp");
        std::fs::create_dir_all(otp.join("lib/kernel-10.2/ebin")).unwrap();
        std::fs::create_dir_all(otp.join("lib/stdlib-6.2/ebin")).unwrap();
        let erlc = otp.join("bin/erlc");
        write_exec(&erlc);

        let inv = resolve_erlc_with(Some(otp.as_os_str()), None).unwrap();
        assert_eq!(inv.program, erlc);
        assert!(inv.prefix_args.is_empty());

        // When no host OTP exists, falls back to `dreamvm erlc` on PATH.
        let dvm_dir = tmp.path().join("dvm-bin");
        let dvm = dvm_dir.join("dreamvm");
        write_exec(&dvm);
        let path_var = std::env::join_paths([&dvm_dir]).unwrap();
        let fallback = resolve_erlc_with(None, Some(&path_var)).unwrap();
        assert_eq!(fallback.program, dvm);
        assert_eq!(fallback.prefix_args, vec!["erlc".to_owned()]);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_gleam_checks_tool_cache_before_path() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("tool-cache");
        let cached_gleam = cache.join("gleam/1.15.2/gleam");
        write_exec(&cached_gleam);

        let path_dir = tmp.path().join("path-bin");
        let path_gleam = path_dir.join("gleam");
        write_exec(&path_gleam);
        let path_var = std::env::join_paths([&path_dir]).unwrap();

        let inv = resolve_cached_or_path_tool_with(
            "gleam",
            "install gleam",
            None,
            Some(cache.as_os_str()),
            None,
            None,
            Some(&path_var),
        )
        .unwrap();
        assert_eq!(inv.program, cached_gleam);
    }
}
