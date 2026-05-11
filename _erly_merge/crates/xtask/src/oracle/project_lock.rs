//! Project-lock fixtures (rizer-project-lock source corpus)
//!
//! Copies five lock files from external repos in `~/github/` into
//! `crates/rizer-project-lock/tests/fixtures/`. No toolchain invocation
//! required -- the command copies text files directly.
//!
//! Sources:
//! - `~/github/zhongwencool/observer_cli/rebar.lock` -> `observer_cli_rebar.lock`
//! - `~/github/erlang/rebar3/rebar.lock`             -> `rebar3_empty_rebar.lock`
//! - `~/github/erlang/rebar3/apps/rebar/test/rebar_unlock_SUITE_data/rebar.lock`
//!   -> `rebar3_git_deps_rebar.lock`
//! - `~/github/bitwalker/uniq/mix.lock`              -> `uniq_mix.lock`
//! - `~/github/elixir-ecto/postgrex/mix.lock`        -> `postgrex_mix.lock`

use std::fs;

use super::shared::xtask_dir;

struct ProjectLockFixture {
    dest_name: &'static str,
    /// Path relative to `~/github/`.
    github_rel_path: &'static str,
}

const PROJECT_LOCK_FIXTURES: &[ProjectLockFixture] = &[
    ProjectLockFixture {
        dest_name: "observer_cli_rebar.lock",
        github_rel_path: "zhongwencool/observer_cli/rebar.lock",
    },
    ProjectLockFixture {
        dest_name: "rebar3_empty_rebar.lock",
        github_rel_path: "erlang/rebar3/rebar.lock",
    },
    ProjectLockFixture {
        dest_name: "rebar3_git_deps_rebar.lock",
        github_rel_path: "erlang/rebar3/apps/rebar/test/rebar_unlock_SUITE_data/rebar.lock",
    },
    ProjectLockFixture {
        dest_name: "uniq_mix.lock",
        github_rel_path: "bitwalker/uniq/mix.lock",
    },
    ProjectLockFixture {
        dest_name: "postgrex_mix.lock",
        github_rel_path: "elixir-ecto/postgrex/mix.lock",
    },
];

/// Copy external lock-file fixtures into the rizer-project-lock test fixtures
/// directory.
pub fn gen_project_lock_fixtures() -> Result<(), String> {
    let xtask_dir = xtask_dir();
    let workspace_root = xtask_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| {
            "could not determine workspace root from xtask CARGO_MANIFEST_DIR".to_string()
        })?
        .to_path_buf();

    let fixtures_dest = workspace_root.join("crates/rizer-project-lock/tests/fixtures");

    let home =
        std::env::var("HOME").map_err(|_| "HOME environment variable not set".to_string())?;
    let github_root = std::path::PathBuf::from(home).join("github");

    fs::create_dir_all(&fixtures_dest)
        .map_err(|e| format!("creating {}: {e}", fixtures_dest.display()))?;

    let mut count = 0usize;
    for fixture in PROJECT_LOCK_FIXTURES {
        let src = github_root.join(fixture.github_rel_path);
        let dest = fixtures_dest.join(fixture.dest_name);

        if !src.exists() {
            return Err(format!(
                "source fixture not found at {}; clone the repository first",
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
        "wrote {count} project-lock fixtures to {}",
        fixtures_dest.display()
    );
    Ok(())
}
