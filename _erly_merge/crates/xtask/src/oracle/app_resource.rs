//! App-resource fixtures (rizer-app-resource source corpus)
//!
//! Copies OTP-shipped `.app.src` files from `~/github/erlang/otp/lib/` into
//! `crates/rizer-app-resource/tests/fixtures/`. No OTP toolchain invocation
//! required -- the command copies text files directly.
//!
//! The hand-crafted `minimal_invalid.app.src` fixture is NOT overwritten by
//! this command; it lives only in the repo and must be maintained manually.

use std::fs;

use super::shared::{otp_release, xtask_dir};

struct AppResourceFixture {
    /// Name written to the destination filename.
    dest_name: &'static str,
    /// Path relative to `~/github/erlang/otp/`.
    otp_rel_path: &'static str,
}

const APP_RESOURCE_FIXTURES: &[AppResourceFixture] = &[
    AppResourceFixture {
        dest_name: "kernel.app.src",
        otp_rel_path: "lib/kernel/src/kernel.app.src",
    },
    AppResourceFixture {
        dest_name: "stdlib.app.src",
        otp_rel_path: "lib/stdlib/src/stdlib.app.src",
    },
    AppResourceFixture {
        dest_name: "sasl.app.src",
        otp_rel_path: "lib/sasl/src/sasl.app.src",
    },
    AppResourceFixture {
        dest_name: "runtime_tools.app.src",
        otp_rel_path: "lib/runtime_tools/src/runtime_tools.app.src",
    },
];

/// Copy OTP-shipped `.app.src` fixtures into the rizer-app-resource test
/// fixtures directory.
///
/// The hand-crafted `minimal_invalid.app.src` fixture is not touched.
pub fn gen_app_resource_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join("crates/rizer-app-resource/tests/fixtures");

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
    for fixture in APP_RESOURCE_FIXTURES {
        let src = otp_root.join(fixture.otp_rel_path);
        let dest = fixtures_dest.join(fixture.dest_name);

        let content =
            fs::read_to_string(&src).map_err(|e| format!("reading {}: {e}", src.display()))?;

        fs::write(&dest, &content).map_err(|e| format!("writing {}: {e}", dest.display()))?;

        eprintln!("copied {} -> {}", src.display(), dest.display());
        count += 1;
    }

    let release = otp_release()?;

    eprintln!(
        "wrote {count} app-resource fixtures to {} (OTP {release})",
        fixtures_dest.display()
    );
    eprintln!("note: minimal_invalid.app.src is hand-crafted and not regenerated here");
    Ok(())
}
