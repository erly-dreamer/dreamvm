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
use sha2::{Digest, Sha256};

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

fn absolutize_preserving_symlinks(path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path
    }
}

impl ToolInvocation {
    fn into_absolute(mut self) -> Self {
        self.program = absolutize_preserving_symlinks(self.program);
        self.path_prepend = self
            .path_prepend
            .into_iter()
            .map(absolutize_preserving_symlinks)
            .collect();
        self
    }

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
        "XDG_CACHE_HOME",
        "HOME",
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

fn pinned_tool_version_for(tool_name: &str) -> Option<&'static str> {
    match tool_name {
        "gleam" => Some(dreamvm_core_code::MISE_PIN_GLEAM),
        "rebar3" => Some(dreamvm_core_code::MISE_PIN_REBAR),
        _ => None,
    }
}

#[cfg(unix)]
fn is_executable_regular_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.file_type().is_file() && (meta.permissions().mode() & 0o111) != 0)
}

#[cfg(not(unix))]
fn is_executable_regular_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file())
}

fn sha256_file_hex(path: &Path) -> std::io::Result<String> {
    use std::fmt::Write as _;
    let mut hasher = Sha256::new();
    let mut reader = std::io::BufReader::new(std::fs::File::open(path)?);
    std::io::copy(&mut reader, &mut hasher)?;
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        let _ = write!(hex, "{b:02x}");
    }
    Ok(hex)
}

fn resolve_cli_reference_object(
    cache_dir: &Path,
    tool_name: &str,
    reference: &Path,
) -> Option<PathBuf> {
    let ref_meta = std::fs::symlink_metadata(reference).ok()?;
    if !ref_meta.file_type().is_file() {
        return None;
    }
    let digest = std::fs::read_to_string(reference).ok()?;
    let digest = digest.trim();
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut exe = OsString::from(tool_name);
    exe.push(std::env::consts::EXE_SUFFIX);
    let object = cache_dir.join("objects/sha256").join(digest).join(exe);
    if !is_executable_regular_file(&object) {
        return None;
    }
    let actual = sha256_file_hex(&object).ok()?;
    (actual.eq_ignore_ascii_case(digest)).then_some(object)
}

fn find_cached_tool(cache_dir: &Path, tool_name: &str) -> Option<PathBuf> {
    if !cache_dir.is_dir() {
        return None;
    }
    // Match the CLI cache producer's verified pinned-version layout strictly:
    // `<cache>/tools/<tool>/<pinned_version>/<os>-<arch>.sha256` ->
    // `<cache>/objects/sha256/<digest>/<tool><exe_suffix>`.
    let pinned_ver = pinned_tool_version_for(tool_name)?;
    let platform_ref = format!("{}-{}.sha256", std::env::consts::OS, std::env::consts::ARCH);
    let pinned_ref = cache_dir
        .join("tools")
        .join(tool_name)
        .join(pinned_ver)
        .join(platform_ref);
    resolve_cli_reference_object(cache_dir, tool_name, &pinned_ref)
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
        }
        .into_absolute());
    }
    if let Some(root) = discover_otp_root_with(None, None, path_var)?
        && let Some(erlc) = bin_executable(&root, "erlc")
    {
        return Ok(ToolInvocation {
            program: erlc,
            prefix_args: Vec::new(),
            path_prepend: vec![root.join("bin")],
        }
        .into_absolute());
    }
    if let Some(dreamvm) = find_dreamvm_on_path(path_var) {
        return Ok(ToolInvocation {
            program: dreamvm,
            prefix_args: vec!["erlc".to_owned()],
            path_prepend: Vec::new(),
        }
        .into_absolute());
    }
    if let Some(erlc) = find_executables_on_path("erlc", path_var)
        .into_iter()
        .next()
    {
        return Ok(ToolInvocation {
            program: erlc,
            prefix_args: Vec::new(),
            path_prepend: Vec::new(),
        }
        .into_absolute());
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
    let otp_bin = discover_otp_root_with(otp_env, None, path_var)?.map(|r| r.join("bin"));
    let explicit_elixir = discover_elixir_root_with(elixir_env, None, None)?;
    // Host Elixir launchers start `erl`, so they run only beside a host Erlang.
    if let Some(otp_bin) = &otp_bin {
        let host_elixir = match explicit_elixir.filter(|root| bin_executable(root, tool).is_some())
        {
            Some(root) => Some(root),
            None => discover_elixir_root_with(None, None, path_var)?,
        };
        if let Some(root) = host_elixir
            && let Some(exe) = bin_executable(&root, tool)
        {
            return Ok(ToolInvocation {
                program: exe,
                prefix_args: Vec::new(),
                path_prepend: vec![root.join("bin"), otp_bin.clone()],
            }
            .into_absolute());
        }
    }
    if let Some(dreamvm) = find_dreamvm_on_path(path_var) {
        return Ok(ToolInvocation {
            program: dreamvm,
            prefix_args: vec![tool.to_owned()],
            path_prepend: otp_bin.into_iter().collect(),
        }
        .into_absolute());
    }
    let Some(otp_bin) = otp_bin else {
        return Err(ToolchainError::ToolNotFound {
            tool: "erl",
            guidance: "Elixir tools need Erlang: set DREAMVM_OTP_ROOT, install Erlang (`mise install`), or put `dreamvm` on PATH",
        });
    };
    if let Some(exe) = find_executables_on_path(tool, path_var).into_iter().next() {
        return Ok(ToolInvocation {
            program: exe,
            prefix_args: Vec::new(),
            path_prepend: vec![otp_bin],
        }
        .into_absolute());
    }
    Err(ToolchainError::ToolNotFound {
        tool,
        guidance: "set DREAMVM_ELIXIR_ROOT, install Elixir (`mise install`), or put `dreamvm` on PATH",
    })
}

/// Resolve the Elixir compiler (`elixirc`).
///
/// A host Elixir install is used only when a host Erlang is also found, since
/// its launchers start `erl`; otherwise `dreamvm elixirc` on `PATH` is used.
///
/// # Errors
///
/// Returns [`ToolchainError`] if `DREAMVM_OTP_ROOT` or `DREAMVM_ELIXIR_ROOT` is
/// invalid or `elixirc` cannot be located.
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
/// A host Elixir install is used only when a host Erlang is also found, since
/// its launchers start `erl`; otherwise `dreamvm mix` on `PATH` is used.
///
/// # Errors
///
/// Returns [`ToolchainError`] if `DREAMVM_OTP_ROOT` or `DREAMVM_ELIXIR_ROOT` is
/// invalid or `mix` cannot be located.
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
    let otp_bin = discover_otp_root_with(otp_env, None, path_var)?.map(|r| r.join("bin"));
    if let Some(cache_dir) = tool_cache_dir_with(cache_env, xdg_cache, home)
        && let Some(cached) = find_cached_tool(&cache_dir, tool)
    {
        return Ok(ToolInvocation {
            program: cached,
            prefix_args: Vec::new(),
            path_prepend: otp_bin.into_iter().collect(),
        }
        .into_absolute());
    }
    if let Some(exe) = find_executables_on_path(tool, path_var).into_iter().next() {
        return Ok(ToolInvocation {
            program: exe,
            prefix_args: Vec::new(),
            path_prepend: otp_bin.into_iter().collect(),
        }
        .into_absolute());
    }
    Err(ToolchainError::ToolNotFound { tool, guidance })
}

/// Resolve the Gleam compiler (`gleam`), checking the `dreamvm` tool cache first
/// and then host `PATH`.
///
/// # Errors
///
/// Returns [`ToolchainError`] if `DREAMVM_OTP_ROOT` is invalid or `gleam` cannot
/// be located.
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
/// Returns [`ToolchainError`] if `DREAMVM_OTP_ROOT` is invalid or `rebar3` cannot
/// be located.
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
    fn resolve_gleam_ignores_unpinned_or_loose_cache_entries_and_uses_pinned_entry_first() {
        use std::os::unix::fs::PermissionsExt as _;

        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("tool-cache");

        // Populate both an unverified loose layout and a verified SHA-256 object
        // for a different Gleam version (`1.15.2`); neither may hijack the build!
        let loose_gleam = cache.join("gleam/1.15.2/gleam");
        write_exec(&loose_gleam);

        let unpinned_payload = b"#!/bin/sh\necho gleam-1.15.2\n";
        let unpinned_digest = {
            use std::fmt::Write as _;
            let raw = Sha256::digest(unpinned_payload);
            let mut hex = String::with_capacity(64);
            for b in raw {
                let _ = write!(hex, "{b:02x}");
            }
            hex
        };
        let mut exe_name = OsString::from("gleam");
        exe_name.push(std::env::consts::EXE_SUFFIX);
        let unpinned_obj = cache
            .join("objects/sha256")
            .join(&unpinned_digest)
            .join(&exe_name);
        std::fs::create_dir_all(unpinned_obj.parent().unwrap()).unwrap();
        std::fs::write(&unpinned_obj, unpinned_payload).unwrap();
        std::fs::set_permissions(&unpinned_obj, std::fs::Permissions::from_mode(0o755)).unwrap();

        let platform = format!("{}-{}.sha256", std::env::consts::OS, std::env::consts::ARCH);
        let unpinned_ref = cache.join("tools/gleam/1.15.2").join(&platform);
        std::fs::create_dir_all(unpinned_ref.parent().unwrap()).unwrap();
        std::fs::write(&unpinned_ref, format!("{unpinned_digest}\n")).unwrap();

        let path_dir = tmp.path().join("path-bin");
        let path_gleam = path_dir.join("gleam");
        write_exec(&path_gleam);
        let path_var = std::env::join_paths([&path_dir]).unwrap();

        // With no pinned cache entry present, `PATH` wins over older cached versions.
        let fallback_inv = resolve_cached_or_path_tool_with(
            "gleam",
            "install gleam",
            None,
            Some(cache.as_os_str()),
            None,
            None,
            Some(&path_var),
        )
        .unwrap();
        assert_eq!(fallback_inv.program, path_gleam);

        // Once the exact pinned version reference is present and verified, it beats `PATH`.
        let pinned_payload = b"#!/bin/sh\necho gleam-pinned\n";
        let pinned_digest = {
            use std::fmt::Write as _;
            let raw = Sha256::digest(pinned_payload);
            let mut hex = String::with_capacity(64);
            for b in raw {
                let _ = write!(hex, "{b:02x}");
            }
            hex
        };
        let pinned_obj = cache
            .join("objects/sha256")
            .join(&pinned_digest)
            .join(&exe_name);
        std::fs::create_dir_all(pinned_obj.parent().unwrap()).unwrap();
        std::fs::write(&pinned_obj, pinned_payload).unwrap();
        std::fs::set_permissions(&pinned_obj, std::fs::Permissions::from_mode(0o755)).unwrap();
        let pinned_ref = cache
            .join("tools/gleam")
            .join(dreamvm_core_code::MISE_PIN_GLEAM)
            .join(&platform);
        std::fs::create_dir_all(pinned_ref.parent().unwrap()).unwrap();
        std::fs::write(&pinned_ref, format!("{pinned_digest}\n")).unwrap();

        let pinned_inv = resolve_cached_or_path_tool_with(
            "gleam",
            "install gleam",
            None,
            Some(cache.as_os_str()),
            None,
            None,
            Some(&path_var),
        )
        .unwrap();
        assert_eq!(pinned_inv.program, pinned_obj);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_gleam_and_rebar3_read_cli_reference_and_sha256_object_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("cli-cache");
        let payload = b"#!/bin/sh\necho gleam-cached\n";
        let digest = {
            use std::fmt::Write as _;
            let raw = Sha256::digest(payload);
            let mut hex = String::with_capacity(64);
            for b in raw {
                let _ = write!(hex, "{b:02x}");
            }
            hex
        };

        let mut exe_name = OsString::from("gleam");
        exe_name.push(std::env::consts::EXE_SUFFIX);
        let obj = cache.join("objects/sha256").join(&digest).join(&exe_name);
        std::fs::create_dir_all(obj.parent().unwrap()).unwrap();
        std::fs::write(&obj, payload).unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&obj, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let platform = format!("{}-{}.sha256", std::env::consts::OS, std::env::consts::ARCH);
        let reference = cache
            .join("tools/gleam")
            .join(dreamvm_core_code::MISE_PIN_GLEAM)
            .join(&platform);
        std::fs::create_dir_all(reference.parent().unwrap()).unwrap();
        std::fs::write(&reference, format!("{digest}\n")).unwrap();

        let inv = resolve_cached_or_path_tool_with(
            "gleam",
            "install gleam",
            None,
            Some(cache.as_os_str()),
            None,
            None,
            None,
        )
        .expect("CLI reference-and-object layout must resolve");
        assert_eq!(inv.program, obj);

        // Tampering with the cached executable must fail closed instead of returning it.
        std::fs::write(&obj, b"#!/bin/sh\necho tampered\n").unwrap();
        let err = resolve_cached_or_path_tool_with(
            "gleam",
            "install gleam",
            None,
            Some(cache.as_os_str()),
            None,
            None,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, ToolchainError::ToolNotFound { .. }));
    }

    #[cfg(unix)]
    #[test]
    fn elixir_tools_without_erlang_fall_back_to_dreamvm() {
        let tmp = tempfile::tempdir().unwrap();
        let elixir = tmp.path().join("elixir");
        std::fs::create_dir_all(elixir.join("lib/elixir/ebin")).unwrap();
        write_exec(&elixir.join("bin/mix"));
        write_exec(&elixir.join("bin/elixirc"));
        let dvm_dir = tmp.path().join("dvm-bin");
        let dvm = dvm_dir.join("dreamvm");
        write_exec(&dvm);
        let path_var = std::env::join_paths([&dvm_dir]).unwrap();

        // Host Elixir with no Erlang cannot run, so `dreamvm <tool>` is chosen.
        for tool in ["mix", "elixirc"] {
            let inv =
                resolve_elixir_tool_with(tool, None, Some(elixir.as_os_str()), Some(&path_var))
                    .unwrap();
            assert_eq!(inv.program, dvm, "{tool}");
            assert_eq!(inv.prefix_args, vec![tool.to_owned()]);
        }

        // Without `dreamvm`, the error names the missing Erlang.
        let err =
            resolve_elixir_tool_with("mix", None, Some(elixir.as_os_str()), None).unwrap_err();
        assert!(
            matches!(err, ToolchainError::ToolNotFound { tool: "erl", .. }),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn explicit_invalid_otp_root_fails_fast_in_elixir_and_gleam_resolvers() {
        let tmp = tempfile::tempdir().unwrap();
        let bad_otp = tmp.path().join("not_an_otp_root");
        std::fs::create_dir_all(&bad_otp).unwrap();

        let elixir = tmp.path().join("elixir");
        std::fs::create_dir_all(elixir.join("lib/elixir/ebin")).unwrap();
        write_exec(&elixir.join("bin/mix"));

        let cache = tmp.path().join("tool-cache");
        write_exec(&cache.join("gleam/1.19.2/gleam"));

        let mix_err = resolve_elixir_tool_with(
            "mix",
            Some(bad_otp.as_os_str()),
            Some(elixir.as_os_str()),
            None,
        )
        .unwrap_err();
        assert!(matches!(mix_err, ToolchainError::InvalidRoot(_)));

        let gleam_err = resolve_cached_or_path_tool_with(
            "gleam",
            "install gleam",
            Some(bad_otp.as_os_str()),
            Some(cache.as_os_str()),
            None,
            None,
            None,
        )
        .unwrap_err();
        assert!(matches!(gleam_err, ToolchainError::InvalidRoot(_)));
    }

    #[cfg(unix)]
    #[test]
    fn resolvers_absolutize_relative_roots_while_preserving_symlink_leaf_names() {
        let cwd = std::env::current_dir().unwrap();
        let tmp = tempfile::Builder::new()
            .prefix(".dreamvm-rel-tc-")
            .tempdir_in(&cwd)
            .unwrap();
        let rel_dir = PathBuf::from(tmp.path().file_name().unwrap());

        let otp_real = tmp.path().join("otp_real");
        std::fs::create_dir_all(otp_real.join("lib/kernel-10.2/ebin")).unwrap();
        std::fs::create_dir_all(otp_real.join("lib/stdlib-6.2/ebin")).unwrap();
        write_exec(&otp_real.join("bin/erlc"));
        std::os::unix::fs::symlink(&otp_real, tmp.path().join("otp-link")).unwrap();

        let elixir_real = tmp.path().join("elixir_real");
        std::fs::create_dir_all(elixir_real.join("lib/elixir/ebin")).unwrap();
        write_exec(&elixir_real.join("bin/mix_real"));
        std::os::unix::fs::symlink(
            elixir_real.join("bin/mix_real"),
            elixir_real.join("bin/mix"),
        )
        .unwrap();
        std::os::unix::fs::symlink(&elixir_real, tmp.path().join("elixir-link")).unwrap();

        let rel_otp = rel_dir.join("otp-link");
        let rel_elixir = rel_dir.join("elixir-link");

        let erlc_inv = resolve_erlc_with(Some(rel_otp.as_os_str()), None).unwrap();
        assert!(erlc_inv.program.is_absolute(), "{:?}", erlc_inv.program);
        assert!(erlc_inv.path_prepend.iter().all(|p| p.is_absolute()));

        let mix_inv = resolve_elixir_tool_with(
            "mix",
            Some(rel_otp.as_os_str()),
            Some(rel_elixir.as_os_str()),
            None,
        )
        .unwrap();
        assert!(mix_inv.program.is_absolute(), "{:?}", mix_inv.program);
        assert_eq!(
            mix_inv.program.file_name().and_then(|s| s.to_str()),
            Some("mix"),
            "must preserve symlink leaf name instead of canonicalizing to mix_real"
        );
        assert!(mix_inv.path_prepend.iter().all(|p| p.is_absolute()));
    }
}
