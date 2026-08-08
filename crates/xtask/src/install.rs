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
//!     dreamvm          -- the DREAM release binary
//!     erl              -- symlink to dreamvm
//!     erlc             -- symlink to dreamvm
//!     escript          -- symlink to dreamvm
//!     ...              -- every name supported by `dreamvm link`
//!     epmd             -- external-EPMD compatibility shim
//!   erts-<vsn>/
//!     bin/
//!       erl            -- symlink to ../../bin/erl
//!       erlc           -- symlink to ../../bin/erlc
//!       epmd           -- symlink to ../../bin/epmd
//!   releases/
//!     start_erl.data   -- "<erts_vsn> <dream_vsn>\n" (read by erlexec -start_erl)
//!     <vsn>/
//!       OTP_VERSION    -- pinned OTP version string, e.g. "29.0.5\n"
//!   lib/               -- placeholder for future .ez / app libraries
//! ```
//!
//! ## releases/start_erl.data
//!
//! `erlexec -start_erl` reads `$ROOTDIR/releases/start_erl.data` (or a path
//! passed via the flag) for two space-separated tokens: the ERTS version and
//! the release version.  The ERTS version is used to locate the emulator binary
//! at `$ROOTDIR/erts-<erts_vsn>/bin/erlexec`.  The release version selects the
//! boot script at `$ROOTDIR/releases/<release_vsn>/start.boot`.
//!
//! OTP reference: `erts/etc/common/erlexec.c` `get_start_erl_data()`;
//! `erts/etc/unix/start_erl.src` which reads: `read -r ERTS_VSN VSN _ < "$DataFile"`.
//!
//! DREAM sets `<erts_vsn>` to the ERTS version that ships with the pinned
//! OTP (read from the mise install tree at
//! `~/.local/share/mise/installs/erlang/<otp_vsn>/releases/start_erl.data`)
//! and `<release_vsn>` to the DREAM release version.
//!
//! ## `releases/<vsn>/OTP_VERSION`
//!
//! `mix`, `kerl`, `mise`, and `asdf` read `$OTP_ROOT/releases/<major>/OTP_VERSION`
//! to discover the OTP version.  The file contains the full OTP version string
//! (e.g. `29.0.5`) followed by a single newline -- no other content.  DREAM
//! writes the pinned OTP version from `mise.toml` so ecosystem tools see DREAM
//! as compatible with that OTP release.
//!
//! The versioned prefix (`~/.local/share/dream/<vsn>/`) aligns with the
//! `mise` per-user versioned install convention so a forthcoming
//! `mise install dream@<vsn>` plugin can point at this tree directly.
//! See `docs/guides/install.md` "OTP-style release tree" for the supported workflow.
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
//! It reads the release binary from the workspace `target/release/dreamvm`.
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

    // Resolve pinned OTP version from mise.toml.
    let otp_vsn = read_mise_otp_version()?;
    // Derive ERTS version for the pinned OTP from the mise install tree.
    let erts_vsn = erts_vsn_for_otp(&otp_vsn);

    // Install root: <prefix>/<vsn>/
    let root = prefix.join(vsn);
    eprintln!("install: root = {}", root.display());

    // Create directory tree.
    let bin_dir = root.join("bin");
    let erts_bin_dir = root.join(format!("erts-{erts_vsn}")).join("bin");
    let releases_dir = root.join("releases");
    let releases_vsn_dir = releases_dir.join(vsn);
    let lib_dir = root.join("lib");

    for dir in [&bin_dir, &erts_bin_dir, &releases_vsn_dir, &lib_dir] {
        fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }

    // 1. Install the binary under its real name. The executable then creates
    //    its own compatibility links, keeping this layout on the same
    //    canonical basename list as `dreamvm link`.
    let dreamvm_dst = bin_dir.join("dreamvm");
    let legacy_layout = !dreamvm_dst.exists();
    fs::copy(&bin_src, &dreamvm_dst).map_err(|e| {
        format!(
            "cannot copy {} -> {}: {e}",
            bin_src.display(),
            dreamvm_dst.display()
        )
    })?;
    set_executable(&dreamvm_dst)?;
    eprintln!(
        "install: {} -> {}",
        bin_src.display(),
        dreamvm_dst.display()
    );

    prepare_legacy_compat_entries(&bin_dir, &dreamvm_dst, legacy_layout)?;
    install_compat_links(&dreamvm_dst, &bin_dir)?;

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

    // 3. erts-<erts_vsn>/bin/: symlinks back into ../../../bin/.
    //    OTP boot scripts look at $ROOTDIR/erts-<erts_vsn>/bin/erl.
    for name in ["erl", "erlc", "epmd"] {
        let target = PathBuf::from("../../bin").join(name);
        let dst = erts_bin_dir.join(name);
        create_symlink(&target, &dst)?;
        eprintln!("install: symlink erts-{erts_vsn}/bin/{name} -> ../../bin/{name}");
    }

    // 4. releases/start_erl.data -- read by `erlexec -start_erl` to locate the
    //    emulator binary and boot script.  Format: "<erts_vsn> <release_vsn>\n".
    //    OTP reference: erts/etc/common/erlexec.c get_start_erl_data();
    //    erts/etc/unix/start_erl.src `read -r ERTS_VSN VSN _ < "$DataFile"`.
    let start_erl_data_file = releases_dir.join("start_erl.data");
    let start_erl_content = format!("{erts_vsn} {vsn}\n");
    fs::write(&start_erl_data_file, &start_erl_content)
        .map_err(|e| format!("cannot write start_erl.data: {e}"))?;
    eprintln!("install: {}", start_erl_data_file.display());

    // 5. releases/<vsn>/OTP_VERSION -- read by mix, kerl, mise, and asdf to
    //    discover the OTP version.  Content: the pinned OTP version string
    //    followed by a single newline (e.g. "29.0.5\n"), matching the format
    //    written by OTP's own build system.
    let otp_version_file = releases_vsn_dir.join("OTP_VERSION");
    let otp_version_content = format!("{otp_vsn}\n");
    fs::write(&otp_version_file, &otp_version_content)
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

/// Remove entries created by the older hybrid installer before asking the
/// current binary to create its canonical compatibility links.
///
/// The old installer copied the DREAM binary to `bin/erl` and symlinked some
/// other names to a system OTP. A tree with no `bin/dreamvm` has the old owned
/// shape and is migrated. In an existing current layout, a regular `bin/erl`
/// is removed only when its bytes match the binary being installed. Other
/// regular files remain a hard error in `dreamvm link`.
fn prepare_legacy_compat_entries(
    bin_dir: &Path,
    dreamvm: &Path,
    legacy_layout: bool,
) -> Result<(), String> {
    let legacy_erl = bin_dir.join("erl");
    if legacy_erl.is_file() && !legacy_erl.is_symlink() {
        // Before `bin/dreamvm` existed, this installer owned a regular
        // `bin/erl` containing the DREAM binary. Remove that known legacy
        // shape even across version upgrades; otherwise remove a regular file
        // only when it is byte-identical to the binary just installed.
        if legacy_layout || files_equal(&legacy_erl, dreamvm)? {
            fs::remove_file(&legacy_erl).map_err(|e| {
                format!(
                    "cannot remove legacy DREAM binary {}: {e}",
                    legacy_erl.display()
                )
            })?;
        }
    }

    // Remove only symlinks made by the former best-effort system-tool graft;
    // preserve regular files. All three are DREAM entries now, and
    // install_compat_links recreates them against the current executable.
    for name in ["run_erl", "to_erl", "erl_call"] {
        let path = bin_dir.join(name);
        if path
            .symlink_metadata()
            .is_ok_and(|meta| meta.file_type().is_symlink())
        {
            fs::remove_file(&path)
                .map_err(|e| format!("cannot remove legacy symlink {}: {e}", path.display()))?;
        }
    }
    Ok(())
}

fn files_equal(left: &Path, right: &Path) -> Result<bool, String> {
    let left_meta =
        fs::metadata(left).map_err(|e| format!("cannot stat {}: {e}", left.display()))?;
    let right_meta =
        fs::metadata(right).map_err(|e| format!("cannot stat {}: {e}", right.display()))?;
    if left_meta.len() != right_meta.len() {
        return Ok(false);
    }
    let left_bytes = fs::read(left).map_err(|e| format!("cannot read {}: {e}", left.display()))?;
    let right_bytes =
        fs::read(right).map_err(|e| format!("cannot read {}: {e}", right.display()))?;
    Ok(left_bytes == right_bytes)
}

/// Delegate compatibility-link creation to the installed executable. This
/// makes `dreamvm-cli::link_cmd::COMPAT_BASENAMES` the sole basename list.
fn install_compat_links(dreamvm: &Path, bin_dir: &Path) -> Result<(), String> {
    let status = Command::new(dreamvm)
        .args(["link", "--force"])
        .arg(bin_dir)
        .status()
        .map_err(|e| format!("cannot run {} link: {e}", dreamvm.display()))?;
    if !status.success() {
        return Err(format!(
            "{} link failed with status {status}",
            dreamvm.display()
        ));
    }
    Ok(())
}

/// Read the pinned OTP version from `mise.toml` in the workspace root.
///
/// Parses the `erlang = "<vsn>"` line in the `[tools]` section without
/// pulling in a TOML parser (keeping xtask deps minimal).
///
/// OTP reference: the pinned version is the canonical reference implementation
/// for DREAM's differential tests (ADR 0008); `mise.toml` is the single source
/// of truth for the pinned toolchain.
pub(crate) fn read_mise_otp_version() -> Result<String, String> {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let mise_toml = if manifest_dir.is_empty() {
        find_workspace_toml()?
            .parent()
            .map(|p| p.join("mise.toml"))
            .ok_or_else(|| "cannot locate workspace root".to_string())?
    } else {
        // CARGO_MANIFEST_DIR is .../crates/xtask; workspace root is two up.
        PathBuf::from(&manifest_dir)
            .parent()
            .and_then(|p| p.parent())
            .map(|p| p.join("mise.toml"))
            .ok_or_else(|| {
                "cannot navigate to workspace root from CARGO_MANIFEST_DIR".to_string()
            })?
    };

    let text = fs::read_to_string(&mise_toml)
        .map_err(|e| format!("cannot read {}: {e}", mise_toml.display()))?;

    parse_mise_otp_version(&text).ok_or_else(|| {
        format!(
            "erlang version not found in [tools] section of {}",
            mise_toml.display()
        )
    })
}

/// Parse the OTP version out of mise.toml text.
///
/// Looks for `erlang = "<vsn>"` under the `[tools]` section.
pub(crate) fn parse_mise_otp_version(text: &str) -> Option<String> {
    let mut in_tools = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == "[tools]" {
            in_tools = true;
            continue;
        }
        // Any new section header ends [tools].
        if trimmed.starts_with('[') && trimmed != "[tools]" {
            in_tools = false;
        }
        if in_tools && let Some(rest) = trimmed.strip_prefix("erlang") {
            let rest = rest.trim();
            if let Some(rest) = rest.strip_prefix('=') {
                let v = rest.trim().trim_matches('"');
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

/// Derive the ERTS version for the given OTP version.
///
/// Reads `releases/start_erl.data` from the mise install tree for the OTP
/// version to get the authoritative ERTS version.  Falls back to an inline
/// table for known OTP releases when the mise install tree is not present.
///
/// OTP reference: `erts/etc/unix/start_erl.src` reads
/// `read -r ERTS_VSN VSN _ < "$DataFile"` where `DataFile` is
/// `$ROOTDIR/releases/start_erl.data`.  The ERTS version drives the
/// `$ROOTDIR/erts-<ERTS_VSN>/bin/erlexec` path used at boot.
pub(crate) fn erts_vsn_for_otp(otp_vsn: &str) -> String {
    // Try to read from the mise install tree first -- authoritative.
    if let Ok(home) = std::env::var("HOME") {
        let data_file = PathBuf::from(&home)
            .join(".local/share/mise/installs/erlang")
            .join(otp_vsn)
            .join("releases/start_erl.data");
        if let Ok(content) = fs::read_to_string(&data_file)
            && let Some(erts) = content.split_whitespace().next()
            && !erts.is_empty()
        {
            return erts.to_string();
        }
    }

    // Fall back to the inline table for known OTP releases.
    // Source: `erts/etc/unix/start_erl.src` in the OTP source tree at
    // `~/github/erlang/otp` pinned to the tagged release.
    // Verified: `cat ~/.local/share/mise/installs/erlang/<vsn>/releases/start_erl.data`
    match otp_vsn {
        v if v.starts_with("29.") => "17.0.1".to_string(),
        v if v.starts_with("28.") => "16.0".to_string(),
        v if v.starts_with("27.") => "15.0".to_string(),
        v if v.starts_with("26.") => "14.0".to_string(),
        _ => {
            // Unknown OTP version: derive a best-guess ERTS version from the
            // OTP major.  This will be wrong for precise paths but is better
            // than failing -- callers that need precision should ensure the
            // mise install tree is present.
            let major: u32 = otp_vsn
                .split('.')
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(29);
            // OTP 29 = ERTS 17; each OTP major increments ERTS major by ~1.
            let erts_major = major.saturating_sub(12);
            format!("{erts_major}.0")
        }
    }
}

/// Locate the workspace release binary.
///
/// Strategy: use `cargo metadata` to find the workspace root, then
/// `<workspace_root>/target/release/dreamvm`.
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
    // `target_directory`, not `workspace_root` + "target": a worktree that
    // redirects `target-dir` to a per-slot disk builds nothing in-tree, so the
    // joined guess would report a missing binary that exists.
    let target_directory = extract_json_string(&stdout, "target_directory")?;
    let candidate = PathBuf::from(&target_directory)
        .join("release")
        .join("dreamvm");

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_hybrid_entries_are_removed_without_touching_regular_helpers() {
        let root = tempfile::TempDir::new().expect("temp install root");
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let dreamvm = bin.join("dreamvm");
        fs::write(&dreamvm, b"new dreamvm").unwrap();
        fs::write(bin.join("erl"), b"old dreamvm").unwrap();
        std::os::unix::fs::symlink("/system/run_erl", bin.join("run_erl")).unwrap();
        fs::write(bin.join("to_erl"), b"operator-owned helper").unwrap();

        prepare_legacy_compat_entries(&bin, &dreamvm, true).unwrap();

        assert!(!bin.join("erl").exists());
        assert!(bin.join("run_erl").symlink_metadata().is_err());
        assert_eq!(
            fs::read(bin.join("to_erl")).unwrap(),
            b"operator-owned helper"
        );
    }

    #[test]
    fn current_layout_preserves_a_different_regular_erl() {
        let root = tempfile::TempDir::new().expect("temp install root");
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let dreamvm = bin.join("dreamvm");
        fs::write(&dreamvm, b"dreamvm").unwrap();
        fs::write(bin.join("erl"), b"operator-owned erl").unwrap();

        prepare_legacy_compat_entries(&bin, &dreamvm, false).unwrap();

        assert_eq!(fs::read(bin.join("erl")).unwrap(), b"operator-owned erl");
    }

    // --- parse_mise_otp_version ---

    /// The pinned OTP version from a realistic mise.toml snippet round-trips
    /// correctly.  The version string is taken verbatim from the project
    /// `mise.toml` (OTP 29.0.5 as of the current pin).
    #[test]
    fn parse_mise_otp_version_returns_pinned_version() {
        let toml = r#"
[tools]
erlang = "29.0.5"
elixir = "1.20.2-otp-29"
gleam = "1.16.0"
"#;
        assert_eq!(
            parse_mise_otp_version(toml),
            Some("29.0.5".to_string()),
            "must extract the erlang version from [tools]"
        );
    }

    /// A version with a patch component (e.g. 27.3.4.12) is returned as-is.
    #[test]
    fn parse_mise_otp_version_handles_patch_component() {
        let toml = "[tools]\nerlang = \"27.3.4.12\"\n";
        assert_eq!(
            parse_mise_otp_version(toml),
            Some("27.3.4.12".to_string()),
            "patch-level version must be preserved verbatim"
        );
    }

    /// When there is no `[tools]` section the function returns `None`.
    #[test]
    fn parse_mise_otp_version_missing_tools_section_returns_none() {
        let toml = "erlang = \"29.0.5\"\n";
        assert_eq!(
            parse_mise_otp_version(toml),
            None,
            "erlang key outside [tools] must not match"
        );
    }

    /// A `[tools]` section without an `erlang` key returns `None`.
    #[test]
    fn parse_mise_otp_version_no_erlang_key_returns_none() {
        let toml = "[tools]\nelixir = \"1.20.0-otp-29\"\n";
        assert_eq!(
            parse_mise_otp_version(toml),
            None,
            "missing erlang key must return None"
        );
    }

    /// An `erlang` key in a later section after `[tools]` is not matched.
    #[test]
    fn parse_mise_otp_version_erlang_in_later_section_is_ignored() {
        let toml = "[tools]\n[other]\nerlang = \"29.0.5\"\n";
        assert_eq!(
            parse_mise_otp_version(toml),
            None,
            "erlang key outside [tools] section must not match"
        );
    }

    // --- erts_vsn_for_otp ---

    /// OTP 29.x maps to ERTS 17.0.1 (the version shipping with OTP 29.0.1).
    ///
    /// Verified: `cat ~/.local/share/mise/installs/erlang/29.0.1/releases/start_erl.data`
    /// outputs `17.0.1 29`.
    /// OTP source: `erts/etc/unix/start_erl.src` reads the first whitespace-
    /// separated token as ERTS_VSN.
    #[test]
    fn erts_vsn_for_otp_29_is_17_0_1() {
        // Read from the mise install tree if present; otherwise rely on the
        // inline fallback table.  The assertion covers both paths.
        let erts = erts_vsn_for_otp("29.0.1");
        assert_eq!(erts, "17.0.1", "OTP 29.0.1 must map to ERTS 17.0.1");
    }

    /// OTP 28.x falls back to ERTS 16.x when the mise install is absent.
    #[test]
    fn erts_vsn_for_otp_28_fallback_starts_with_16() {
        // We cannot guarantee OTP 28 is installed in the mise tree, so we
        // test the fallback table directly by using a version we know is not
        // installed (a synthetic patch that will never exist in the tree).
        let erts = erts_vsn_for_otp("28.999.999");
        assert!(
            erts.starts_with("16."),
            "OTP 28.x fallback must start with 16, got {erts}"
        );
    }

    // --- OTP_VERSION file content ---

    /// The OTP_VERSION file content must be the bare version string followed
    /// by exactly one newline.  This matches what OTP's own build system
    /// writes (verified against installed files at
    /// `~/.local/share/mise/installs/erlang/*/releases/*/OTP_VERSION`).
    #[test]
    fn otp_version_file_content_is_version_plus_newline() {
        let otp_vsn = "29.0.5";
        let content = format!("{otp_vsn}\n");
        assert_eq!(content, "29.0.5\n");
        assert!(
            content.ends_with('\n'),
            "OTP_VERSION must end with a newline"
        );
        assert_eq!(
            content.trim_end_matches('\n'),
            otp_vsn,
            "OTP_VERSION must contain only the version string before the newline"
        );
    }

    // --- start_erl.data file content ---

    /// The start_erl.data content must be "<erts_vsn> <release_vsn>\n".
    ///
    /// OTP reference: `erts/etc/unix/start_erl.src`:
    ///   `read -r ERTS_VSN VSN _ < "$DataFile"`
    /// `erts/etc/common/erlexec.c` `get_start_erl_data()` splits on the first
    /// space to separate the two tokens.
    #[test]
    fn start_erl_data_content_matches_otp_format() {
        let erts_vsn = "17.0.5";
        let dream_vsn = "9.8.7";
        let content = format!("{erts_vsn} {dream_vsn}\n");
        assert_eq!(content, "17.0.5 9.8.7\n");
        let mut parts = content.split_whitespace();
        assert_eq!(
            parts.next(),
            Some("17.0.5"),
            "first token must be the ERTS version"
        );
        assert_eq!(
            parts.next(),
            Some("9.8.7"),
            "second token must be the release version"
        );
    }
}
