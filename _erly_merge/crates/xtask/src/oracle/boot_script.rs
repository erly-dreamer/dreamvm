//! Boot-script fixtures (rizer-boot-script real-fixture corpus)
//!
//! Copies OTP-shipped `.boot` files from
//! `~/github/erlang/otp/bootstrap/bin/` into
//! `crates/rizer-boot-script/tests/fixtures/`. No OTP toolchain
//! invocation required -- the command copies binary files directly.

use std::fs;

use super::shared::{otp_release, xtask_dir};

struct BootScriptFixture {
    /// Destination filename under `tests/fixtures/`.
    dest_name: &'static str,
    /// Path relative to `~/github/erlang/otp/`.
    otp_rel_path: &'static str,
}

// Two fixtures, not three: at OTP 29 `start.boot` and `start_clean.boot`
// are byte-identical (Makefile-installed copies of the same
// `start_clean.rel.src` source per `erts/start_scripts/Makefile`), so a
// `start_clean.boot` fixture would duplicate `start.boot` byte-for-byte.
const BOOT_SCRIPT_FIXTURES: &[BootScriptFixture] = &[
    BootScriptFixture {
        dest_name: "start.boot",
        otp_rel_path: "bootstrap/bin/start.boot",
    },
    BootScriptFixture {
        dest_name: "no_dot_erlang.boot",
        otp_rel_path: "bootstrap/bin/no_dot_erlang.boot",
    },
];

/// Copy OTP-shipped `.boot` fixtures into the rizer-boot-script test
/// fixtures directory.
///
/// Source: `~/github/erlang/otp/bootstrap/bin/`.
/// Destination: `crates/rizer-boot-script/tests/fixtures/`.
pub fn gen_boot_script_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join("crates/rizer-boot-script/tests/fixtures");

    let home =
        std::env::var("HOME").map_err(|_| "HOME environment variable not set".to_string())?;
    let otp_root = std::path::PathBuf::from(home).join("github/erlang/otp");

    if !otp_root.exists() {
        return Err(format!(
            "OTP source tree not found at {}; clone it first",
            otp_root.display()
        ));
    }

    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let mut count = 0usize;
    for fixture in BOOT_SCRIPT_FIXTURES {
        let src = otp_root.join(fixture.otp_rel_path);
        let dest = fixtures_dest.join(fixture.dest_name);

        let content = fs::read(&src).map_err(|e| format!("reading {}: {e}", src.display()))?;

        fs::write(&dest, &content).map_err(|e| format!("writing {}: {e}", dest.display()))?;

        eprintln!("copied {} -> {}", src.display(), dest.display());
        count += 1;
    }

    let release = otp_release()?;

    eprintln!(
        "wrote {count} boot-script fixtures to {} (OTP {release})",
        fixtures_dest.display()
    );
    Ok(())
}
