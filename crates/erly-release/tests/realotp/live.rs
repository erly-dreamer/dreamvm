//! Live smoke tests: shell out to each tool against the fixture projects.
//!
//! Each test calls `tool_available(name)` at entry and returns early (without
//! failing) when the binary is not on PATH -- the same self-skip pattern the
//! OtpFixture family uses for `erl`. Tests therefore run automatically in
//! `cargo test --workspace` when `mise install` has been run; no `--ignored`
//! flag is needed.
//!
//! Requirements when tools are available:
//!
//! - `mise install` has been run (fetches pinned mix/rebar3/gleam).
//! - Each fixture's dependency cache has been primed once by running the
//!   tool's own fetch step inside the fixture project under
//!   `tests/fixtures/project_probe/projects/`: `mix deps.get` in
//!   `mix_demo`, `rebar3 get-deps` in `rebar3_demo`, and
//!   `gleam deps download` in `gleam_demo`. No repository recipe wraps
//!   these; they need network access.
//!
//! The tests self-skip when the tool is missing, the corresponding fixture
//! cache has not been primed yet, or the tool is present but cannot run to a
//! usable result (e.g. Hex not installed so `mix deps.tree` cannot resolve a
//! hex dependency, or fixture deps not fetched). They do not perform networked
//! resolution themselves. Once the tool and fixture cache checks pass, two
//! outcomes are real regressions and panic: `ProbeError::Parse` (the tool ran
//! and emitted output our parser could not handle) and
//! `ProbeError::NotARebar3Project` (rebar3 found no project in a committed
//! rebar3 fixture). Spawn failures and non-zero exits are environment gaps
//! and skip.

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use erly_release::project_probe::{
    ProbeError, SourceTag, VersionSpec, gleam_deps_list, gleam_deps_tree, mix_deps_tree,
    rebar3_tree,
};

fn fixture_path(name: &str) -> PathBuf {
    let manifest = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest)
        .join("tests")
        .join("fixtures")
        .join("project_probe")
        .join("projects")
        .join(name)
}

/// How long the `--version` availability probe may run before the tool
/// counts as unavailable: a hung child must not hang the suite. Unix
/// only, like the bounded subprocess owner it runs through.
#[cfg(unix)]
const TOOL_PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// Returns true if `name` is available on PATH.  Used to self-skip live tests
/// when the required build tool has not been installed (e.g. `mise install` not
/// yet run in a fresh checkout). It checks presence only: the `--version`
/// output is discarded, so the tool version is whatever `mise` (or `PATH`)
/// selects, not a pin this suite verifies.
///
/// The child runs through the bounded subprocess owner, so a hung tool
/// (and any process it starts) is killed with its process group at the
/// deadline instead of hanging the suite. A tool that cannot be spawned
/// at all is the skip answer, not a failure.
#[cfg(unix)]
fn tool_available(name: &str) -> bool {
    let mut cmd = Command::new(name);
    cmd.arg("--version");
    probe_available(&mut cmd, TOOL_PROBE_TIMEOUT)
}

/// Run one availability probe: `Ok(false)` when the child cannot be
/// spawned, otherwise whether it exited successfully within `deadline`.
#[cfg(unix)]
fn probe_available(cmd: &mut Command, deadline: Duration) -> bool {
    let Ok(child) = dreamvm_test_toolchain::try_spawn_bounded(cmd) else {
        return false;
    };
    let run = child.wait(deadline);
    if run.timed_out {
        eprintln!(
            "availability probe did not exit within {deadline:?}; \
             treating as unavailable"
        );
    }
    run.status.success()
}

/// The bounded availability probe treats an unspawnable tool as the skip
/// answer rather than panicking: this is what a missing optional tool
/// looks like.
#[cfg(unix)]
#[test]
fn absent_tool_counts_as_unavailable() {
    let mut cmd = Command::new("dreamvm-probe-no-such-tool");
    assert!(!probe_available(&mut cmd, Duration::from_secs(30)));
}

/// The bounded availability probe kills a hung child (and the processes
/// it starts) at its deadline: a shell shim that starts a sleeping child
/// and waits must come back as unavailable promptly through the probe
/// itself, not after the shim finishes.
#[cfg(unix)]
#[test]
fn tool_probe_bounds_a_hung_tool() {
    let mut shim = Command::new("sh");
    shim.args(["-c", "sleep 30 & wait $!"]);
    let started = Instant::now();
    let available = probe_available(&mut shim, Duration::from_millis(200));
    let elapsed = started.elapsed();
    assert!(
        !available,
        "the hung shim must count as unavailable at its bound"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "the bound must take effect promptly, took {elapsed:?}"
    );
}

fn fixture_cache_ready(root: &std::path::Path, relative: &str, hint: &str) -> bool {
    let marker = root.join(relative);
    if marker.exists() {
        true
    } else {
        eprintln!(
            "fixture cache not primed at {} -- skipping ({hint})",
            marker.display()
        );
        false
    }
}

/// Decide whether a tree-command failure is a real regression or an
/// environment gap.
///
/// Callers have already checked that the tool is present and the fixture
/// cache is primed. Two variants then indict our own code or fixture and
/// panic: `Parse` (the tool produced output our parser could not handle)
/// and `NotARebar3Project` (rebar3 exited 0 with no project line for a
/// committed rebar3 fixture). `Spawn` and `NonZeroExit` (e.g. Hex not
/// installed so the hex SCM is unresolvable) mean the tool could not run
/// to a usable result in this environment, so the live smoke test skips.
///
/// Returns `()` so call sites can `return skip_unless_regression(...)`.
fn skip_unless_regression(test: &str, err: ProbeError) {
    if matches!(
        err,
        ProbeError::Parse { .. } | ProbeError::NotARebar3Project { .. }
    ) {
        panic!("{test}: regression on live tool output: {err}");
    }
    eprintln!(
        "{test}: build tool could not produce a usable result ({err}) -- skipping \
         (ensure the fixture cache is primed per the module header and the \
         toolchain, including Hex, is installed)"
    );
}

// ---------------------------------------------------------------------------
// Mix live smoke
// ---------------------------------------------------------------------------

#[test]
fn live_mix() {
    if !tool_available("mix") {
        eprintln!("mix not on PATH -- skipping live_mix (run `mise install` to enable)");
        return;
    }
    let root = fixture_path("mix_demo");
    if !fixture_cache_ready(
        &root,
        "deps/plug",
        "prime the fixture cache (module header has the fetch steps)",
    ) {
        return;
    }
    let tree = match mix_deps_tree(&root) {
        Ok(t) => t,
        Err(e) => return skip_unless_regression("live_mix", e),
    };

    assert_eq!(tree.roots[0].name, "mix_demo");
    // At minimum: jason and plug as direct deps.
    let names: Vec<&str> = tree.roots[0]
        .children
        .iter()
        .map(|n| n.name.as_str())
        .collect();
    assert!(names.contains(&"jason"), "jason not found in {names:?}");
    assert!(names.contains(&"plug"), "plug not found in {names:?}");

    let plug = tree.roots[0]
        .children
        .iter()
        .find(|n| n.name == "plug")
        .unwrap();
    assert!(matches!(plug.source, SourceTag::Hex));
    assert!(
        !plug.children.is_empty(),
        "plug should have transitive deps"
    );
}

// ---------------------------------------------------------------------------
// rebar3 live smoke
// ---------------------------------------------------------------------------

#[test]
fn live_rebar3() {
    if !tool_available("rebar3") {
        eprintln!("rebar3 not on PATH -- skipping live_rebar3 (run `mise install` to enable)");
        return;
    }
    let root = fixture_path("rebar3_demo");
    if !fixture_cache_ready(
        &root,
        "_build/default/lib/cowboy",
        "prime the fixture cache (module header has the fetch steps)",
    ) {
        return;
    }
    let tree = match rebar3_tree(&root) {
        Ok(t) => t,
        Err(e) => return skip_unless_regression("live_rebar3", e),
    };

    assert_eq!(tree.roots[0].name, "probe_demo");
    assert!(matches!(tree.roots[0].source, SourceTag::ProjectApp));

    let cowboy = tree.roots[0]
        .children
        .iter()
        .find(|n| n.name == "cowboy")
        .expect("cowboy not found");
    assert!(matches!(cowboy.source, SourceTag::Hex));
    assert_eq!(cowboy.version, VersionSpec::Pinned("2.12.0".into()));
    assert!(
        !cowboy.children.is_empty(),
        "cowboy should have transitive deps"
    );
}

// ---------------------------------------------------------------------------
// Gleam live smoke
// ---------------------------------------------------------------------------

#[test]
fn live_gleam_tree() {
    if !tool_available("gleam") {
        eprintln!("gleam not on PATH -- skipping live_gleam_tree (run `mise install` to enable)");
        return;
    }
    let root = fixture_path("gleam_demo");
    if !fixture_cache_ready(
        &root,
        "build/packages/wisp",
        "prime the fixture cache (module header has the fetch steps)",
    ) {
        return;
    }
    let tree = match gleam_deps_tree(&root) {
        Ok(t) => t,
        Err(e) => return skip_unless_regression("live_gleam_tree", e),
    };

    assert_eq!(tree.roots[0].name, "probe_demo");
    let names: Vec<&str> = tree.roots[0]
        .children
        .iter()
        .map(|n| n.name.as_str())
        .collect();
    assert!(names.contains(&"gleam_stdlib"), "gleam_stdlib not found");
    assert!(names.contains(&"wisp"), "wisp not found");
}

#[test]
fn live_gleam_list() {
    if !tool_available("gleam") {
        eprintln!("gleam not on PATH -- skipping live_gleam_list (run `mise install` to enable)");
        return;
    }
    let root = fixture_path("gleam_demo");
    if !fixture_cache_ready(
        &root,
        "build/packages/wisp",
        "prime the fixture cache (module header has the fetch steps)",
    ) {
        return;
    }
    let deps = match gleam_deps_list(&root) {
        Ok(d) => d,
        Err(e) => return skip_unless_regression("live_gleam_list", e),
    };

    let names: Vec<&str> = deps.iter().map(|d| d.name.as_str()).collect();
    assert!(names.contains(&"gleam_stdlib"), "gleam_stdlib not found");
    assert!(names.contains(&"wisp"), "wisp not found");
    assert!(names.contains(&"gleeunit"), "gleeunit not found");
}
