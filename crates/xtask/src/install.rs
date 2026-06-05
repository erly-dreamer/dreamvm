//! `cargo xtask install` -- produce a DREAM install tree that mimics OTP's
//! `$ROOTDIR` layout so that `mix release` boot scripts resolve
//! `$ROOTDIR/bin/erl`, `$ROOTDIR/bin/erlc`, `$ROOTDIR/bin/epmd`, and
//! `$ROOTDIR/erts-<vsn>/bin/erl`.
//!
//! # Install layout
//!
//! ```text
//! ~/.local/share/dream/<vsn>/
//!   bin/
//!     erl              -- the dreamvm-cli release binary (hard copy)
//!     erlc             -- symlink to system erlc (OTP toolchain)
//!     epmd             -- copy of scripts/epmd_shim.sh
//!     escript          -- symlink to system escript
//!     run_erl          -- symlink to system run_erl
//!     to_erl           -- symlink to system to_erl
//!   erts-<vsn>/
//!     bin/
//!       erl            -- symlink to ../../bin/erl
//!       erlc           -- symlink to ../../bin/erlc
//!       epmd           -- symlink to ../../bin/epmd
//!   releases/
//!     <vsn>/
//!       OTP_VERSION    -- "dream-<vsn>" (for release tooling that reads this)
//!   lib/               -- placeholder for future .ez / app libraries
//! ```
//!
//! The versioned prefix (`~/.local/share/dream/<vsn>/`) aligns with the
//! `mise` per-user versioned install convention so a forthcoming
//! `mise install dream@<vsn>` plugin can point at this tree directly.
//! See `docs/crates/dreamvm-cli.md` "FHS layout decision" for rationale.
//!
//! # Usage
//!
//! ```
//! cargo xtask install [--prefix <DIR>] [--vsn <VERSION>]
//! ```
//!
//! Defaults:
//! - `--prefix` defaults to `~/.local/share/dream`.
//! - `--vsn` defaults to the workspace `package.version` in `Cargo.toml`.
//!
//! The command requires a prior `cargo build --release -p dreamvm-cli`.
//! It reads the release binary from the workspace `target/release/dreamvm-cli`.
//! If the binary is absent, the command fails loudly.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Entry point called from `main.rs`.
pub fn cmd_install(args: &[String]) -> Result<(), String> {
    // Parse --prefix and --vsn from args.
    let (prefix, vsn) = parse_args(args)?;
    run_install(&prefix, &vsn)
}

fn parse_args(args: &[String]) -> Result<(PathBuf, String), String> {
    let mut prefix: Option<PathBuf> = None;
    let mut vsn: Option<String> = None;
    let mut iter = args.iter().peekable();
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--prefix" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--prefix requires a value".to_string())?;
                prefix = Some(PathBuf::from(val));
            }
            "--vsn" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--vsn requires a value".to_string())?;
                vsn = Some(val.clone());
            }
            other => {
                return Err(format!("unknown install flag: {other}"));
            }
        }
    }

    // Default prefix: ~/.local/share/dream
    let prefix = match prefix {
        Some(p) => p,
        None => {
            let home = home_dir()?;
            home.join(".local").join("share").join("dream")
        }
    };

    // Default version: workspace package.version from Cargo.toml
    let vsn = match vsn {
        Some(v) => v,
        None => workspace_version()?,
    };

    Ok((prefix, vsn))
}

fn home_dir() -> Result<PathBuf, String> {
    std::env::var("HOME")
        .map(PathBuf::from)
        .map_err(|_| "HOME environment variable not set".to_string())
}

/// Read the `version` field from the workspace root `Cargo.toml`.
fn workspace_version() -> Result<String, String> {
    // Cargo sets CARGO_MANIFEST_DIR for the xtask crate.  Walk up to the
    // workspace root (two levels up from crates/xtask).
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let workspace_toml = if manifest_dir.is_empty() {
        // Fallback: try the current directory chain.
        find_workspace_toml()?
    } else {
        // CARGO_MANIFEST_DIR is .../crates/xtask; workspace root is two up.
        PathBuf::from(&manifest_dir)
            .parent()
            .and_then(|p| p.parent())
            .map(|p| p.join("Cargo.toml"))
            .ok_or_else(|| {
                "cannot navigate to workspace root from CARGO_MANIFEST_DIR".to_string()
            })?
    };

    let text = fs::read_to_string(&workspace_toml)
        .map_err(|e| format!("cannot read {}: {e}", workspace_toml.display()))?;

    // Simple line-by-line search: find `version = "..."` in the [workspace.package] section.
    // We avoid pulling in a TOML parser to keep xtask deps minimal.
    // The workspace Cargo.toml has a `[workspace.package]` table with `version = "..."`.
    let mut in_workspace_package = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == "[workspace.package]" {
            in_workspace_package = true;
            continue;
        }
        if trimmed.starts_with('[') && trimmed != "[workspace.package]" {
            in_workspace_package = false;
        }
        if in_workspace_package && let Some(rest) = trimmed.strip_prefix("version") {
            let rest = rest.trim();
            if let Some(rest) = rest.strip_prefix('=') {
                let v = rest.trim().trim_matches('"');
                if !v.is_empty() {
                    return Ok(v.to_string());
                }
            }
        }
    }

    Err(format!(
        "could not find version in [workspace.package] in {}",
        workspace_toml.display()
    ))
}

fn find_workspace_toml() -> Result<PathBuf, String> {
    let mut dir = std::env::current_dir().map_err(|e| format!("cannot get current dir: {e}"))?;
    loop {
        let candidate = dir.join("Cargo.toml");
        if candidate.exists() {
            let text = fs::read_to_string(&candidate)
                .map_err(|e| format!("cannot read {}: {e}", candidate.display()))?;
            if text.contains("[workspace]") {
                return Ok(candidate);
            }
        }
        if !dir.pop() {
            return Err("cannot find workspace Cargo.toml".to_string());
        }
    }
}

fn run_install(prefix: &Path, vsn: &str) -> Result<(), String> {
    // Locate the release binary.
    let bin_src = locate_release_binary()?;

    // Install root: <prefix>/<vsn>/
    let root = prefix.join(vsn);
    eprintln!("install: root = {}", root.display());

    // Create directory tree.
    let bin_dir = root.join("bin");
    let erts_bin_dir = root.join(format!("erts-{vsn}")).join("bin");
    let releases_vsn_dir = root.join("releases").join(vsn);
    let lib_dir = root.join("lib");

    for dir in [&bin_dir, &erts_bin_dir, &releases_vsn_dir, &lib_dir] {
        fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }

    // 1. Copy the dreamvm-cli release binary to bin/erl.
    let erl_dst = bin_dir.join("erl");
    fs::copy(&bin_src, &erl_dst).map_err(|e| {
        format!(
            "cannot copy {} -> {}: {e}",
            bin_src.display(),
            erl_dst.display()
        )
    })?;
    set_executable(&erl_dst)?;
    eprintln!("install: {} -> {}", bin_src.display(), erl_dst.display());

    // 2. Copy the epmd shim script to bin/epmd.
    let epmd_shim_src = locate_epmd_shim()?;
    let epmd_dst = bin_dir.join("epmd");
    fs::copy(&epmd_shim_src, &epmd_dst).map_err(|e| format!("cannot copy epmd shim: {e}"))?;
    set_executable(&epmd_dst)?;
    eprintln!(
        "install: epmd shim {} -> {}",
        epmd_shim_src.display(),
        epmd_dst.display()
    );

    // 3. Symlink bin/erlc -> system erlc.
    let erlc_target = find_system_tool("erlc")?;
    let erlc_dst = bin_dir.join("erlc");
    create_symlink(&erlc_target, &erlc_dst)?;
    eprintln!("install: symlink erlc -> {}", erlc_target.display());

    // 4. Symlink optional OTP toolchain binaries (best-effort; not a hard error).
    for tool in ["escript", "run_erl", "to_erl", "erl_call", "dialyzer"] {
        if let Ok(target) = find_system_tool(tool) {
            let dst = bin_dir.join(tool);
            if let Err(e) = create_symlink(&target, &dst) {
                eprintln!("install: warning: could not symlink {tool}: {e}");
            } else {
                eprintln!("install: symlink {tool} -> {}", target.display());
            }
        } else {
            eprintln!("install: skipping {tool} (not found on PATH)");
        }
    }

    // 5. erts-<vsn>/bin/: symlinks back into ../../../bin/.
    //    OTP boot scripts look at $ROOTDIR/erts-<vsn>/bin/erl.
    for name in ["erl", "erlc", "epmd"] {
        let target = PathBuf::from("../../bin").join(name);
        let dst = erts_bin_dir.join(name);
        create_symlink(&target, &dst)?;
        eprintln!("install: symlink erts-{vsn}/bin/{name} -> ../../bin/{name}");
    }

    // 6. releases/<vsn>/OTP_VERSION -- needed by `mix release` and `start_erl`.
    let otp_version_file = releases_vsn_dir.join("OTP_VERSION");
    fs::write(&otp_version_file, format!("dream-{vsn}\n"))
        .map_err(|e| format!("cannot write OTP_VERSION: {e}"))?;
    eprintln!("install: {}", otp_version_file.display());

    // Summary.
    eprintln!();
    eprintln!("install: DREAM {vsn} installed at {}", root.display());
    eprintln!(
        "install: to use: export PATH=\"{}:$PATH\"",
        bin_dir.display()
    );
    Ok(())
}

/// Locate the workspace release binary.
///
/// Strategy: use `cargo metadata` to find the workspace root, then
/// `<workspace_root>/target/release/dreamvm-cli`.
fn locate_release_binary() -> Result<PathBuf, String> {
    let output = Command::new("cargo")
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .output()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;

    if !output.status.success() {
        return Err("cargo metadata returned non-zero exit code".to_string());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    // Extract workspace_root from the JSON using a simple search.
    // We do not pull in serde_json to avoid adding a new xtask dependency.
    let workspace_root = extract_json_string(&stdout, "workspace_root")?;
    let candidate = PathBuf::from(&workspace_root)
        .join("target")
        .join("release")
        .join("dreamvm-cli");

    if !candidate.exists() {
        return Err(format!(
            "release binary not found at {}. \
             Run `cargo build --release -p dreamvm-cli` first.",
            candidate.display()
        ));
    }

    Ok(candidate)
}

/// Locate the epmd_shim.sh script in the workspace `scripts/` directory.
fn locate_epmd_shim() -> Result<PathBuf, String> {
    let output = Command::new("cargo")
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .output()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let workspace_root = extract_json_string(&stdout, "workspace_root")?;
    let candidate = PathBuf::from(&workspace_root)
        .join("scripts")
        .join("epmd_shim.sh");

    if !candidate.exists() {
        return Err(format!(
            "epmd shim not found at {}. \
             Expected scripts/epmd_shim.sh in the workspace root.",
            candidate.display()
        ));
    }

    Ok(candidate)
}

/// Extract the value of a top-level string field from a JSON object.
///
/// This is a minimal text scan to avoid adding a JSON parser dependency
/// to xtask. Matches `"<key>": "<value>"` with optional whitespace.
fn extract_json_string(json: &str, key: &str) -> Result<String, String> {
    let needle = format!("\"{key}\"");
    let pos = json
        .find(&needle)
        .ok_or_else(|| format!("key {key:?} not found in cargo metadata output"))?;
    let after = &json[pos + needle.len()..];
    let colon_pos = after
        .find(':')
        .ok_or_else(|| format!("malformed metadata: no ':' after {key:?}"))?;
    let value_start = &after[colon_pos + 1..];
    let trimmed = value_start.trim_start();
    if !trimmed.starts_with('"') {
        return Err(format!("value for {key:?} is not a JSON string"));
    }
    // Walk the string handling backslash escapes.
    let mut result = String::new();
    let mut chars = trimmed[1..].chars();
    loop {
        match chars.next() {
            None => return Err(format!("unterminated JSON string for {key:?}")),
            Some('"') => break,
            Some('\\') => {
                match chars.next() {
                    Some('n') => result.push('\n'),
                    Some('t') => result.push('\t'),
                    Some('r') => result.push('\r'),
                    Some('"') => result.push('"'),
                    Some('\\') => result.push('\\'),
                    Some('/') => result.push('/'),
                    // \uXXXX: skip for path values (ASCII paths only here).
                    Some('u') => {
                        for _ in 0..4 {
                            chars.next();
                        }
                    }
                    Some(c) => result.push(c),
                    None => return Err("truncated escape".to_string()),
                }
            }
            Some(c) => result.push(c),
        }
    }
    Ok(result)
}

/// Find a tool by name on PATH using `which`.
fn find_system_tool(name: &str) -> Result<PathBuf, String> {
    let output = Command::new("which")
        .arg(name)
        .output()
        .map_err(|e| format!("which {name} failed: {e}"))?;

    if !output.status.success() {
        return Err(format!("{name} not found on PATH"));
    }

    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if path.is_empty() {
        return Err(format!("{name} not found on PATH"));
    }
    Ok(PathBuf::from(path))
}

/// Create a symlink at `dst` pointing to `target`.
///
/// Removes an existing file/symlink at `dst` first so re-installs are
/// idempotent.
fn create_symlink(target: &Path, dst: &Path) -> Result<(), String> {
    // Remove existing symlink / file so re-runs are idempotent.
    if dst.exists() || dst.symlink_metadata().is_ok() {
        fs::remove_file(dst)
            .map_err(|e| format!("cannot remove existing {}: {e}", dst.display()))?;
    }
    std::os::unix::fs::symlink(target, dst).map_err(|e| {
        format!(
            "cannot create symlink {} -> {}: {e}",
            dst.display(),
            target.display()
        )
    })
}

/// Set the executable bit on a file (Unix only).
fn set_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(path)
        .map_err(|e| format!("cannot stat {}: {e}", path.display()))?
        .permissions();
    let mode = perms.mode();
    perms.set_mode(mode | 0o111);
    fs::set_permissions(path, perms).map_err(|e| format!("cannot chmod {}: {e}", path.display()))
}
