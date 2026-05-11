//! App-resource fixtures (rizer-app-resource source corpus)
//!
//! Copies OTP-shipped `.app.src` files from the project-local OTP source
//! cache (`target/fixture-cache/otp/lib/`) into
//! `crates/rizer-app-resource/tests/fixtures/`. No OTP toolchain invocation
//! required -- the command copies text files directly.
//!
//! The cache is populated on first use via `ensure_otp_cache()`, which clones
//! `https://github.com/erlang/otp.git`. To update the cache to the latest
//! remote HEAD, run `cargo xtask sync-fixture-cache`.
//!
//! The hand-crafted `minimal_invalid.app.src` fixture is NOT overwritten by
//! this command; it lives only in the repo and must be maintained manually.

use std::fs;

use super::cache::{ensure_otp_cache, workspace_root};
use super::shared::otp_release;

struct AppResourceFixture {
    /// Name written to the destination filename.
    dest_name: &'static str,
    /// Path relative to the OTP source root.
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
    let workspace_root = workspace_root()?;
    let fixtures_dest = workspace_root.join("crates/rizer-app-resource/tests/fixtures");

    let otp_root = ensure_otp_cache()?;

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
