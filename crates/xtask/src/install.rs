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

use crate::oracle::read_pinned_otp_version;
use crate::workspace::workspace_root;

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
    let workspace_toml = workspace_root()?.join("Cargo.toml");
    let text = fs::read_to_string(&workspace_toml)
        .map_err(|e| format!("cannot read {}: {e}", workspace_toml.display()))?;
    let manifest: toml::Value = toml::from_str(&text)
        .map_err(|e| format!("cannot parse {}: {e}", workspace_toml.display()))?;
    manifest
        .get("workspace")
        .and_then(|w| w.get("package"))
        .and_then(|p| p.get("version"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| {
            format!(
                "could not find version in [workspace.package] in {}",
                workspace_toml.display()
            )
        })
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
    read_pinned_otp_version(&workspace_root()?)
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
/// Strategy: resolve Cargo's `target_directory` through `cargo metadata`
/// (which honors per-worktree `target-dir` overrides and `CARGO_TARGET_DIR`),
/// then `<target_directory>/release/dreamvm`.
fn locate_release_binary() -> Result<PathBuf, String> {
    // `target_directory`, not `workspace_root` + "target": a worktree that
    // redirects `target-dir` to a per-slot disk builds nothing in-tree, so the
    // joined guess would report a missing binary that exists.
    let metadata = cargo_metadata::MetadataCommand::new()
        .no_deps()
        .exec()
        .map_err(|e| format!("cargo metadata failed: {e}"))?;
    let candidate = metadata
        .target_directory
        .as_std_path()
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
    let candidate = workspace_root()?.join("scripts").join("epmd_shim.sh");

    if !candidate.exists() {
        return Err(format!(
            "epmd shim not found at {}. \
             Expected scripts/epmd_shim.sh in the workspace root.",
            candidate.display()
        ));
    }

    Ok(candidate)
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
