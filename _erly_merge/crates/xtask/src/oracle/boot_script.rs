//! Boot-script fixtures (rizer-boot-script real-fixture corpus)
//!
//! Copies OTP-shipped `.boot` files from the project-local OTP source cache
//! (`target/fixture-cache/otp/bootstrap/bin/`) into
//! `crates/rizer-boot-script/tests/fixtures/`. No OTP toolchain invocation
//! required -- the command copies binary files directly.
//!
//! The cache is populated on first use via `ensure_otp_cache()`, which clones
//! `https://github.com/erlang/otp.git`. To update the cache to the latest
//! remote HEAD, run `cargo xtask sync-fixture-cache`.

use std::fs;

use super::cache::{ensure_otp_cache, workspace_root};
use super::shared::otp_release;

struct BootScriptFixture {
    /// Destination filename under `tests/fixtures/`.
    dest_name: &'static str,
    /// Path relative to the OTP source root.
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
/// Source: `target/fixture-cache/otp/bootstrap/bin/`.
/// Destination: `crates/rizer-boot-script/tests/fixtures/`.
pub fn gen_boot_script_fixtures() -> Result<(), String> {
    let workspace_root = workspace_root()?;
    let fixtures_dest = workspace_root.join("crates/rizer-boot-script/tests/fixtures");

    let otp_root = ensure_otp_cache()?;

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
