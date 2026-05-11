//! EDoc fixtures (rizer-edoc source corpus)
//!
//! Copies third-party Erlang source files into
//! `crates/rizer-edoc/tests/fixtures/`. No OTP toolchain invocation required
//! -- the command copies text files directly from local clones under ~/github/.
//!
//! - `~/github/ferd/recon/src/recon.erl` -> `recon_recon.erl`
//!   Fred Hebert's recon library. Uses legacy `%% @tag` EDoc throughout:
//!   @doc, @deprecated, @equiv, @private, @todo across 35 comment blocks.
//!
//! - Hand-rolled `simple_edoc.erl` is committed under
//!   `crates/rizer-edoc/tests/fixtures/` and is NOT overwritten by this
//!   command; it lives only in the repo and must be maintained manually.
//!
//! Note: the former OTP stdlib fixtures (lists.erl, gen_server.erl) were
//! dropped because OTP 27+ migrated those files to `-doc` attributes, leaving
//! zero legacy EDoc tags and making them empty-result non-tests.

use std::fs;

use super::shared::xtask_dir;

struct EdocFixture {
    dest_name: &'static str,
    /// Path relative to ~/github/.
    github_rel_path: &'static str,
}

const EDOC_FIXTURES: &[EdocFixture] = &[EdocFixture {
    dest_name: "recon_recon.erl",
    github_rel_path: "ferd/recon/src/recon.erl",
}];

/// Copy third-party `.erl` fixtures into the rizer-edoc test fixtures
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
    let github_root = std::path::PathBuf::from(home).join("github");

    if !github_root.exists() {
        return Err(format!(
            "~/github/ not found at {}; ensure repo clones are present",
            github_root.display()
        ));
    }

    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let mut count = 0usize;
    for fixture in EDOC_FIXTURES {
        let src = github_root.join(fixture.github_rel_path);
        let dest = fixtures_dest.join(fixture.dest_name);

        if !src.exists() {
            return Err(format!(
                "fixture source not found: {}; clone ferd/recon into ~/github/",
                src.display()
            ));
        }

        let content =
            fs::read_to_string(&src).map_err(|e| format!("reading {}: {e}", src.display()))?;

        fs::write(&dest, &content).map_err(|e| format!("writing {}: {e}", dest.display()))?;

        eprintln!("copied {} -> {}", src.display(), dest.display());
        count += 1;
    }

    eprintln!(
        "wrote {count} edoc fixture(s) to {}",
        fixtures_dest.display()
    );
    eprintln!("note: simple_edoc.erl is hand-crafted and not regenerated here");
    Ok(())
}
