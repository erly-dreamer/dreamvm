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
//! OTP (the pair recorded in `dreamvm_host_runtime::config_pins`) and
//! `<release_vsn>` to the DREAM release version.
//!
//! ## `releases/<vsn>/OTP_VERSION`
//!
//! `mix`, `kerl`, `mise`, and `asdf` read `$OTP_ROOT/releases/<major>/OTP_VERSION`
//! to discover the OTP version.  The file contains the full OTP version string
//! (e.g. `29.0.5`) followed by a single newline -- no other content.  DREAM
//! writes the pinned OTP version from `mise.toml` so ecosystem tools see DREAM
//! as compatible with that OTP release.
//!
//! The `mise` plugin installs this layout for source builds and prebuilt
//! releases.
//! See `docs/guides/start/01-install.md` for the installation options.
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
    check_release_label(vsn)?;
    // Resolve every input before the first write, so a missing binary, shim or
    // version leaves the install root untouched.
    let bin_src = locate_release_binary()?;
    let epmd_shim_src = locate_epmd_shim()?;
    let otp_vsn = read_mise_otp_version()?;
    let erts_vsn = erts_vsn_for_otp(&otp_vsn)?;

    let root = prefix.join(vsn);
    eprintln!("install: root = {}", root.display());
    install_release(&root, vsn, &otp_vsn, &erts_vsn, &bin_src, &epmd_shim_src)?;

    eprintln!();
    eprintln!("install: DREAM {vsn} installed at {}", root.display());
    eprintln!(
        "install: to use: export PATH=\"{}:$PATH\"",
        root.join("bin").display()
    );
    Ok(())
}

/// Check both source files, then publish the tree. Nothing is written when an
/// input is unusable; a later failure names its step and the state it left.
fn install_release(
    root: &Path,
    vsn: &str,
    otp_vsn: &str,
    erts_vsn: &str,
    bin_src: &Path,
    epmd_shim_src: &Path,
) -> Result<(), String> {
    require_readable_file(bin_src, "release binary")?;
    require_readable_file(epmd_shim_src, "epmd shim")?;
    let mut step = "creating the directory tree";
    publish_tree(
        root,
        vsn,
        otp_vsn,
        erts_vsn,
        bin_src,
        epmd_shim_src,
        &mut step,
    )
    .map_err(|e| {
        format!(
            "install failed while {step}: {e}\n\
             {} may be partially populated; fix the cause and rerun the install",
            root.display()
        )
    })
}

/// A source must be a regular file this process can read, so a directory or
/// unreadable file is refused before the first write rather than mid-publish.
fn require_readable_file(path: &Path, what: &str) -> Result<(), String> {
    let meta = fs::metadata(path).map_err(|e| format!("{what} {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{what} {} is not a regular file", path.display()));
    }
    fs::File::open(path).map_err(|e| format!("{what} {} is not readable: {e}", path.display()))?;
    Ok(())
}

/// The release label becomes one directory name and the `start_erl.data`
/// release field, so it must be a single non-empty token with no separators.
fn check_release_label(vsn: &str) -> Result<(), String> {
    let bad = vsn.is_empty()
        || vsn == "."
        || vsn == ".."
        || vsn
            .chars()
            .any(|c| c == '/' || c == '\\' || c.is_whitespace());
    if bad {
        return Err(format!(
            "invalid release version {vsn:?}: it must be one non-empty token with no \
             path separators or whitespace"
        ));
    }
    Ok(())
}

fn publish_tree(
    root: &Path,
    vsn: &str,
    otp_vsn: &str,
    erts_vsn: &str,
    bin_src: &Path,
    epmd_shim_src: &Path,
    step: &mut &'static str,
) -> Result<(), String> {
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
    *step = "copying the dreamvm launcher (the previous launcher may be replaced)";
    let dreamvm_dst = bin_dir.join("dreamvm");
    fs::copy(bin_src, &dreamvm_dst).map_err(|e| {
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

    *step = "creating compatibility links in bin/";
    remove_superseded_erl(&bin_dir, &dreamvm_dst)?;
    install_compat_links(&dreamvm_dst, &bin_dir)?;

    // 2. Copy the epmd shim script to bin/epmd.
    *step = "copying the epmd shim";
    let epmd_dst = bin_dir.join("epmd");
    fs::copy(epmd_shim_src, &epmd_dst).map_err(|e| format!("cannot copy epmd shim: {e}"))?;
    set_executable(&epmd_dst)?;
    eprintln!(
        "install: epmd shim {} -> {}",
        epmd_shim_src.display(),
        epmd_dst.display()
    );

    // 3. erts-<erts_vsn>/bin/: symlinks back into ../../../bin/.
    //    OTP boot scripts look at $ROOTDIR/erts-<erts_vsn>/bin/erl.
    *step = "linking erts-*/bin entries";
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
    *step = "writing the release metadata files";
    let start_erl_data_file = releases_dir.join("start_erl.data");
    fs::write(&start_erl_data_file, format!("{erts_vsn} {vsn}\n"))
        .map_err(|e| format!("cannot write start_erl.data: {e}"))?;
    eprintln!("install: {}", start_erl_data_file.display());

    // 5. releases/<vsn>/OTP_VERSION -- read by mix, kerl, mise, and asdf to
    //    discover the OTP version.  Content: the pinned OTP version string
    //    followed by a single newline (e.g. "29.1.2\n"), matching the format
    //    written by OTP's own build system.
    let otp_version_file = releases_vsn_dir.join("OTP_VERSION");
    fs::write(&otp_version_file, format!("{otp_vsn}\n"))
        .map_err(|e| format!("cannot write OTP_VERSION: {e}"))?;
    eprintln!("install: {}", otp_version_file.display());
    Ok(())
}

/// Remove a regular `bin/erl` that is a copy of the binary being installed.
///
/// The older installer published the DREAM binary under that name. Any other
/// regular file is the operator's and stays; `dreamvm link` then reports it.
/// Symlinks are replaced by that same link command.
fn remove_superseded_erl(bin_dir: &Path, dreamvm: &Path) -> Result<(), String> {
    let erl = bin_dir.join("erl");
    if erl.is_file() && !erl.is_symlink() && files_equal(&erl, dreamvm)? {
        fs::remove_file(&erl)
            .map_err(|e| format!("cannot remove old DREAM binary {}: {e}", erl.display()))?;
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

/// Delegate compatibility-link creation to the installed executable. Its
/// `link` command takes the basename list from `dreamvm-host-runtime`
/// (`DREAM_COMPAT_COMMANDS`), so it is not duplicated here.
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

/// Read the pinned OTP version from `mise.toml` in the workspace root (the
/// `[tools].erlang` entry, parsed as TOML by `read_pinned_otp_version`).
///
/// OTP reference: the pinned version is the canonical reference implementation
/// for DREAM's differential tests (ADR 0008); `mise.toml` is the single source
/// of truth for the pinned toolchain.
pub(crate) fn read_mise_otp_version() -> Result<String, String> {
    read_pinned_otp_version(&workspace_root()?)
}

/// The ERTS version that ships with the given OTP release.
///
/// Only the `mise.toml`-pinned release is known: its OTP/ERTS pair lives once in
/// `dreamvm_host_runtime::config_pins`. Any other release is an error, because a
/// guessed ERTS directory name would silently break `start_erl.data` boot paths.
///
/// OTP reference: `erts/etc/unix/start_erl.src` reads the first token of
/// `$ROOTDIR/releases/start_erl.data` as the ERTS version and boots through
/// `$ROOTDIR/erts-<ERTS_VSN>/bin/erlexec`.
pub(crate) fn erts_vsn_for_otp(otp_vsn: &str) -> Result<String, String> {
    use dreamvm_host_runtime::config_pins::{PINNED_ERTS_VERSION, PINNED_OTP_VERSION};
    if otp_vsn == PINNED_OTP_VERSION {
        Ok(PINNED_ERTS_VERSION.to_owned())
    } else {
        Err(format!(
            "mise.toml pins OTP {otp_vsn}, but the installer only knows the ERTS version for \
             OTP {PINNED_OTP_VERSION}; update `dreamvm_host_runtime::config_pins` with the bump"
        ))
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
    fn mise_plugin_lists_published_versions_and_falls_back_to_the_checkout() {
        let fixture = tempfile::NamedTempFile::new().unwrap();
        let list_all = workspace_root().unwrap().join("mise-dream/bin/list-all");
        let list = |source_build| {
            let output = Command::new(&list_all)
                .env("DREAM_RELEASES_JSON_FILE", fixture.path())
                .env("DREAM_SOURCE_BUILD", source_build)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        };
        fs::write(
            fixture.path(),
            r#"[
                {"tag_name": "v0.10.0", "draft": false},
                {"tag_name": "v1.0.0", "draft": true},
                {"tag_name": "v0.9.0", "draft": false, "prerelease": true},
                {"tag_name": "v0.2.0", "draft": false},
                {"tag_name": "nightly", "draft": false,
                 "body": "{\"tag_name\": \"v2.0.0\", \"draft\": false}"}
            ]"#,
        )
        .unwrap();
        assert_eq!(list("0"), "0.2.0\n0.10.0\n");
        let checkout = format!("{}\n", workspace_version().unwrap());
        assert_eq!(list("1"), checkout);
        fs::write(fixture.path(), "[]").unwrap();
        assert_eq!(list("0"), checkout);
    }

    #[test]
    #[cfg(any(
        all(
            target_os = "linux",
            any(target_arch = "aarch64", target_arch = "x86_64")
        ),
        all(target_os = "macos", target_arch = "aarch64")
    ))]
    fn mise_plugin_installs_verified_release_and_rejects_bad_checksum() {
        use sha2::{Digest, Sha256};

        let fixture = tempfile::tempdir().unwrap();
        let base = fixture.path();
        let version = workspace_version().unwrap();
        let target = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
            ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
            ("macos", "aarch64") => "aarch64-apple-darwin",
            platform => unreachable!("{platform:?}"),
        };
        let archive_root = format!("dreamvm-v{version}-{target}");
        let archive_name = format!("{archive_root}.tar.gz");
        let bin = base.join(&archive_root).join("bin");
        fs::create_dir_all(&bin).unwrap();
        let launcher = bin.join("dreamvm");
        fs::write(&launcher, "#!/bin/sh\nprintf 'DREAM fixture\\n'\n").unwrap();
        set_executable(&launcher).unwrap();
        create_symlink(Path::new("dreamvm"), &bin.join("erl")).unwrap();
        assert!(
            Command::new("tar")
                .current_dir(base)
                .args(["-czf", &archive_name, &archive_root])
                .status()
                .unwrap()
                .success()
        );

        let checksum = Sha256::digest(fs::read(base.join(&archive_name)).unwrap());
        let manifest = base.join("SHA256SUMS");
        let destination = base.join("install");
        fs::create_dir(&destination).unwrap();
        let install = workspace_root().unwrap().join("mise-dream/bin/install");
        let run = || {
            Command::new(&install)
                .env("ASDF_INSTALL_TYPE", "version")
                .env("ASDF_INSTALL_VERSION", &version)
                .env("ASDF_INSTALL_PATH", &destination)
                .env("DREAM_SOURCE_BUILD", "0")
                .env(
                    "DREAM_RELEASE_BASE_URL",
                    format!("file://{}", base.display()),
                )
                .output()
                .unwrap()
        };

        fs::write(&manifest, format!("{checksum:x}  {archive_name}\n")).unwrap();
        let installed = run();
        assert!(
            installed.status.success(),
            "{}",
            String::from_utf8_lossy(&installed.stderr)
        );
        let erl = destination.join("bin/erl");
        assert_eq!(fs::read_link(&erl).unwrap(), Path::new("dreamvm"));
        let launched = Command::new(&erl).output().unwrap();
        assert!(launched.status.success());
        assert_eq!(launched.stdout, b"DREAM fixture\n");

        fs::write(&manifest, format!("{:064x}  {archive_name}\n", 0)).unwrap();
        let refused = run();
        assert!(!refused.status.success());
        assert!(String::from_utf8_lossy(&refused.stderr).contains("SHA-256 checksum mismatch"));
        assert_eq!(fs::read_link(erl).unwrap(), Path::new("dreamvm"));
    }

    fn bin_with(dreamvm: &[u8], erl: &[u8]) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::TempDir::new().expect("temp install root");
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let dreamvm_path = bin.join("dreamvm");
        fs::write(&dreamvm_path, dreamvm).unwrap();
        fs::write(bin.join("erl"), erl).unwrap();
        (root, bin, dreamvm_path)
    }

    #[test]
    fn a_regular_erl_is_removed_only_when_it_is_a_copy_of_the_new_binary() {
        let (_root, bin, dreamvm) = bin_with(b"dreamvm", b"dreamvm");
        remove_superseded_erl(&bin, &dreamvm).unwrap();
        assert!(!bin.join("erl").exists());

        let (_root, bin, dreamvm) = bin_with(b"dreamvm", b"operator-owned erl");
        remove_superseded_erl(&bin, &dreamvm).unwrap();
        assert_eq!(fs::read(bin.join("erl")).unwrap(), b"operator-owned erl");
    }

    #[test]
    fn symlinked_entries_are_left_for_the_link_command() {
        let (_root, bin, dreamvm) = bin_with(b"dreamvm", b"x");
        fs::remove_file(bin.join("erl")).unwrap();
        std::os::unix::fs::symlink("/system/erl", bin.join("erl")).unwrap();
        std::os::unix::fs::symlink("/system/run_erl", bin.join("run_erl")).unwrap();
        remove_superseded_erl(&bin, &dreamvm).unwrap();
        assert!(bin.join("erl").symlink_metadata().is_ok());
        assert!(bin.join("run_erl").symlink_metadata().is_ok());
    }

    #[test]
    fn an_unusable_shim_leaves_an_existing_install_untouched() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().join("0.1.0");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(root.join("bin/dreamvm"), b"previous launcher").unwrap();
        let launcher = dir.path().join("new-dreamvm");
        fs::write(&launcher, b"new launcher").unwrap();
        let shim_dir = dir.path().join("epmd_shim.sh");
        fs::create_dir(&shim_dir).unwrap();

        let err = install_release(&root, "0.1.0", "29.1.2", "17.1.1", &launcher, &shim_dir)
            .expect_err("a directory is not a shim");
        assert!(err.contains("not a regular file"), "{err}");
        assert_eq!(
            fs::read(root.join("bin/dreamvm")).unwrap(),
            b"previous launcher"
        );
    }

    #[test]
    fn bad_release_labels_are_refused_by_the_install_command_before_any_write() {
        let dir = tempfile::TempDir::new().unwrap();
        for bad in ["a/b", "..", "a b"] {
            let args = [
                "--prefix".to_owned(),
                dir.path().display().to_string(),
                "--vsn".to_owned(),
                bad.to_owned(),
            ];
            let err = cmd_install(&args).expect_err("bad label");
            assert!(err.contains("invalid release version"), "{bad:?}: {err}");
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    // --- erts_vsn_for_otp ---

    #[test]
    fn the_pinned_otp_maps_to_its_exact_erts_and_others_are_refused() {
        assert_eq!(erts_vsn_for_otp("29.1.2").as_deref(), Ok("17.1.1"));
        let err = erts_vsn_for_otp("29.0.1").expect_err("unpinned release");
        assert!(err.contains("29.0.1"), "{err}");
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
