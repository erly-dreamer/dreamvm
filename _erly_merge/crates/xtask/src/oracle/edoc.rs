//! EDoc fixtures (rizer-edoc source corpus)
//!
//! Copies two OTP stdlib source files and writes one hand-rolled fixture into
//! `crates/rizer-edoc/tests/fixtures/`. No OTP toolchain invocation required
//! -- the command copies or writes text files directly.
//!
//! - `~/github/erlang/otp/lib/stdlib/src/lists.erl`      -> `lists.erl`
//! - `~/github/erlang/otp/lib/stdlib/src/gen_server.erl` -> `gen_server.erl`
//! - Hand-rolled `simple_edoc.erl` is committed under
//!   `crates/rizer-edoc/tests/fixtures/` and is NOT overwritten by this
//!   command; it lives only in the repo and must be maintained manually.

use std::fs;

use super::shared::{otp_release, xtask_dir};

struct EdocFixture {
    dest_name: &'static str,
    otp_rel_path: &'static str,
}

const EDOC_FIXTURES: &[EdocFixture] = &[
    EdocFixture {
        dest_name: "lists.erl",
        otp_rel_path: "lib/stdlib/src/lists.erl",
    },
    EdocFixture {
        dest_name: "gen_server.erl",
        otp_rel_path: "lib/stdlib/src/gen_server.erl",
    },
];

/// Copy OTP-shipped `.erl` fixtures into the rizer-edoc test fixtures
/// directory.
///
/// The hand-crafted `simple_edoc.erl` fixture is not touched.
pub fn gen_edoc_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join("crates/rizer-edoc/tests/fixtures");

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
    for fixture in EDOC_FIXTURES {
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
        "wrote {count} edoc fixtures to {} (OTP {release})",
        fixtures_dest.display()
    );
    eprintln!("note: simple_edoc.erl is hand-crafted and not regenerated here");
    Ok(())
}
