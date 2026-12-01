//! Running one suite: the Common Test and ExUnit engines, work-directory preparation, and the escript driver.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::otp_matrix::OtpMatrix;

use super::harvest::{CtRunLog, SuiteLog, parse_suite_log};
use super::{Abort, AbortReason, SuiteId, Verdict, corpus_run_dir};

/// A runner's answer: the verdicts it recovered, and the abort that stopped it.
///
/// `Some(abort)` alongside a non-empty map is the interesting case, and the
/// reason this is a pair rather than an either: a suite killed at case 400 of
/// 500 is carrying 400 real measurements, and throwing them away to report the
/// abort loses more than it says.
pub(crate) type RunOutcome = (SuiteLog, Option<Abort>);

/// One engine's whole answer for one suite.
pub(super) struct EngineRun {
    pub(super) log: SuiteLog,
    /// Wall time, which is what the recorded hang budget is derived from.
    pub(super) took: Duration,
    /// `None` when the run reached the end of the suite.
    pub(super) aborted: Option<Abort>,
}

/// Route a suite to the runner its project uses.
///
/// An OTP suite is a Common Test `_SUITE` module; an Elixir suite is an ExUnit
/// `.exs` script. They share the baseline format and the per-case discipline,
/// not the harness.
pub(crate) fn dispatch(
    root: &Path,
    suite: &SuiteId,
    engine: Engine,
    budget: Duration,
) -> Result<EngineRun, String> {
    let started = Instant::now();
    let (log, aborted) = match suite.corpus.as_str() {
        "elixir" => run_elixir_suite(root, suite, engine, budget),
        "otp" => run_suite(root, suite, engine, budget),
        // A baselined ecosystem package, verified through the same harness
        // that recorded it rather than a second one that could drift from it.
        package => run_package_suite(root, suite, package, engine),
    }?;
    Ok(EngineRun {
        log,
        took: started.elapsed(),
        aborted,
    })
}

/// Drive one baselined ecosystem-package test file.
///
/// The corpus tier's per-suite wall budget is deliberately not applied: `mix
/// test` on a package project spends most of its time compiling that project's
/// own dependencies, which those budgets were never calibrated for.
fn run_package_suite(
    root: &Path,
    suite: &SuiteId,
    package_name: &str,
    engine: Engine,
) -> Result<RunOutcome, String> {
    let packages = crate::ecosystem::load(root)?;
    let package = packages
        .iter()
        .find(|package| package.name == package_name)
        .ok_or_else(|| {
            format!("corpus {package_name:?} is not a package in ecosystem-matrix.toml")
        })?;
    if package.tier != "baselined" {
        return Err(format!(
            "package {package_name} is `{}` tier, so it has no per-case baseline to run \
             against; use `cargo xtask ecosystem run {package_name}`",
            package.tier
        ));
    }
    let project = crate::ecosystem::package_project(root, package)?;
    let elixir =
        dreamvm_test::toolchain::ElixirInstallation::discover().map_err(|e| e.to_string())?;
    // Resolve the package's own deps before compiling it. `corpus-regen-all`
    // does this in `warm_package_builds` before the fan-out, and ONE suite went
    // without: `cargo xtask corpus regen <package-suite>` reached
    // `compile_package` against an unfetched project and recorded `the
    // dependency is not available` as a per-suite abort. The suite never ran,
    // and the baseline said so in the engine's voice.
    //
    // Recorded rather than raised, and classified as the harness rather than
    // the engine. Raising it would make an absent network a hard error where
    // today it is a recorded abort, and an abort is the more useful of the two
    // when the tier's own message says this "fetches from Hex and needs network
    // access" -- there is nothing to fix in the tree. But `AbortReason::Exit`
    // would blame whichever engine happened to arrive first for a step that
    // runs on C BEAM for BOTH of them (see `fetch_package_deps`), so it is
    // `Harness`: the run could not be driven to a verdict at all.
    //
    // `corpus-regen-all` keeps its hard error in `warm_package_builds` because
    // that runs BEFORE any suite is recorded: failing there costs one message,
    // where failing here N times would commit N partial baselines.
    if let Err(error) = crate::ecosystem::fetch_package_deps(package, &project, &elixir) {
        return Ok((
            SuiteLog::verdicts_only(BTreeMap::new()),
            Some(Abort::new(engine, AbortReason::Harness, error)),
        ));
    }
    // Outside the timing, deliberately. This engine compiles its own tree, and
    // on a cold root that is the whole project; timed, it would be recorded as
    // this one suite's cost. Warm, it costs about a second.
    //
    // A compile that fails under one engine and not the other is an abort with
    // nothing recovered rather than a hard error, for the same reason a killed
    // run is: it is data about the suite, and a hard error would leave the
    // corpus with no entry to hold it. Everything ABOVE this point is manifest
    // and toolchain resolution, which is the harness being misconfigured rather
    // than the suite saying anything, so those stay errors.
    if let Err(error) =
        crate::ecosystem::compile_package(root, package, &project, &elixir, engine_label(engine))
    {
        return Ok((
            SuiteLog::verdicts_only(BTreeMap::new()),
            Some(Abort::new(engine, AbortReason::Exit, error)),
        ));
    }
    match crate::ecosystem::run_package_file(
        root,
        package,
        &project,
        &elixir,
        engine_label(engine),
        engine_label(engine),
        &suite.path,
    ) {
        Ok((verdicts, _)) => Ok((SuiteLog::verdicts_only(verdicts), None)),
        Err(error) => Ok((
            SuiteLog::verdicts_only(BTreeMap::new()),
            Some(Abort::new(engine, AbortReason::Harness, error)),
        )),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Engine {
    CBeam,
    Dream,
}

/// Lay out a work directory, compile the suite, and drive `ct:run_test/1`.
///
/// The suite is compiled once per engine into its own directory so the two
/// runs cannot share `.beam` output or a CT log tree.
fn run_suite(
    root: &Path,
    suite: &SuiteId,
    engine: Engine,
    budget: Duration,
) -> Result<RunOutcome, String> {
    // The CT module name, which is the suite file's stem.
    let module = suite.stem();
    let matrix = OtpMatrix::load(root)?;
    let corpus_entry = matrix
        .corpora
        .iter()
        .find(|corpus| corpus.name == "otp")
        .ok_or("otp-matrix.toml has no [canonical.corpus.otp]")?;
    let corpus = crate::upstream_corpus::materialize(root, corpus_entry)?;

    let otp = dreamvm_test::toolchain::OtpInstallation::discover().map_err(|e| e.to_string())?;
    // The reference side must be the real C BEAM; DREAM ships an `erl` under
    // the same name and would otherwise be compared against itself.
    otp.require_canonical_beam().map_err(|e| e.to_string())?;

    // Keyed by the WHOLE identity, so two same-named suites from different
    // directories cannot share a work tree.
    let work = crate::target_dir(root).join("corpus-run").join(format!(
        "{}-{}",
        suite.slug(),
        engine_label(engine)
    ));
    // Anything still running against this work tree belongs to a previous run
    // of THIS suite and engine: the directory is about to be deleted under it.
    // Scoped to the one directory rather than to `corpus-run` as a whole so a
    // suite running under `regen-all` cannot reap its siblings.
    crate::reaper::reap_orphans_under(&work);
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(work.join("logs"))
        .map_err(|e| format!("creating {}: {e}", work.display()))?;

    // Copy the suite plus its sibling helpers and data directory: OTP suites
    // reference `_data` through `data_dir`, and several call helper modules
    // that live beside them.
    let suite_file = corpus.join(&suite.path);
    let suite_dir = suite_file
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", suite.path))?
        .to_path_buf();
    if !suite_file.is_file() {
        return Err(format!(
            "{} is not in the materialized OTP corpus",
            suite.path
        ));
    }
    let source = read_source(&suite_file)?;
    // A suite driven by `ct_property_test` needs two things the plain recipe
    // does not supply: the tool itself on the code path, and the sibling
    // `property_test` directory whose modules `ct_property_test:init_per_suite/1`
    // compiles. Without either it returns `{skip, ...}` for the whole suite --
    // symmetrically, on both engines, so nothing in the comparison notices.
    let needs_property_tool = suite_needs_property_tool(&source);
    // The manifest's other corpus paths, for the helpers upstream shares across
    // applications.
    let helper_dirs: Vec<PathBuf> = corpus_entry
        .paths
        .iter()
        .map(|path| corpus.join(path))
        .filter(|dir| *dir != suite_dir && dir.is_dir())
        .collect();
    let shared_helpers =
        copy_suite_inputs(&suite_dir, &helper_dirs, module, &work, needs_property_tool)?;
    // `ts_install_cth` is OTP's own test-framework hook, declared by most
    // suites in `suite/0`. Without it CT refuses to start the suite at all.
    let ts_hook = corpus.join("lib/common_test/test_server/ts_install_cth.erl");
    if ts_hook.is_file() {
        copy_into(&ts_hook, &work)?;
    }

    let erlc = otp.executable("erlc").map_err(|e| e.to_string())?;
    let app_src = app_src_dir(otp.root(), &suite.path);
    for source in sorted_erl_sources(&work)? {
        // A helper whose `-module` declaration disagrees with its file name is
        // not broken, it is the fixture. `code_SUITE` ships `code_a_test.erl`
        // declaring `-module(code_b_test)` precisely so it can test what the
        // loader does with that mismatch, and compiles it itself at run time
        // with the options the case wants. Pre-compiling it here fails, and
        // failing the suite for it cost `code_SUITE` its entire baseline: the
        // one suite in the corpus that had no entry of any kind.
        //
        // Skipping is safe because the mismatch is exactly what makes it
        // uncompilable to this path, so no suite can be depending on us having
        // compiled it.
        if let Some(declared) = declared_module(&source)
            && Some(declared.as_str()) != source.file_stem().and_then(|stem| stem.to_str())
        {
            continue;
        }
        let mut cmd = Command::new(&erlc);
        cmd.arg("-o").arg(&work);
        if let Some(ref dir) = app_src {
            cmd.arg("-I").arg(dir);
        }
        let status = cmd
            .arg(&source)
            .current_dir(&work)
            .status()
            .map_err(|e| format!("erlc {}: {e}", source.display()))?;
        if !status.success() {
            return Err(format!("erlc failed on {}", source.display()));
        }
    }

    // Built with the reference `erlc` for BOTH engines, exactly as the suite
    // itself is: the tool is part of the fixture, so compiling it twice would
    // make the two runs disagree about the code under test rather than about
    // the engine running it.
    let property_tool = if needs_property_tool {
        property_tool_ebin(root, &erlc)?
    } else {
        // Tells the driver there is no tool path to add.
        PathBuf::from("-")
    };

    std::fs::write(work.join("run.escript"), DRIVER).map_err(|e| format!("writing driver: {e}"))?;

    let mut command = match engine {
        Engine::CBeam => {
            let mut c = Command::new(otp.executable("escript").map_err(|e| e.to_string())?);
            c.arg(work.join("run.escript"));
            c
        }
        Engine::Dream => {
            let mut c = Command::new(dream_binary(root)?);
            c.arg("escript").arg(work.join("run.escript"));
            c
        }
    };
    // A private epmd on a free port, torn down with the run, for the suites
    // that need one. Sharing the host's epmd would let two corpus runs -- or a
    // corpus run and an unrelated node -- collide on a registered name. The
    // recipe is the one `dream_ct_peer_diff` already proves works.
    let needs_distribution = suite_needs_distribution(&source)
        || shared_helpers.iter().any(|helper| {
            // A shared helper can be the only thing that reaches for a peer:
            // `io_proto_SUITE` never names one, and every case it has runs
            // through `rtnode:run/1`, which opens with `?CT_PEER`. Without this
            // those cases fail `{not_alive, ...}` on the ORACLE.
            suite_needs_distribution(helper)
        });
    let epmd = if needs_distribution {
        // Retries its port: several suites harvesting at once can be handed the
        // same "free" port between choosing it and binding it.
        Some(
            dreamvm_test::toolchain::SpawnedEpmd::start_on_free_port(&otp, 8)
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let distribution_home = (cfg!(unix) && needs_distribution)
        .then(|| prepare_distribution_home(&work))
        .transpose()?;
    // Distinct per engine so the two runs of the same suite never share a node
    // name, and per suite so concurrent suites do not either.
    let node_name = if needs_distribution {
        format!(
            "corpus_{}_{}",
            sanitise_node_part(&suite.slug()),
            engine_label(engine)
        )
    } else {
        // Tells the driver to stay non-distributed.
        "-".to_owned()
    };
    command
        .arg(&work)
        .arg(module)
        .arg(work.join("logs"))
        .arg(&node_name)
        .arg(CORPUS_COOKIE)
        .arg(&property_tool)
        .envs(
            epmd.as_ref()
                .map(|(_, port)| ("ERL_EPMD_PORT", port.to_string())),
        )
        .envs(needs_distribution.then(|| ("ERL_FLAGS", format!("-setcookie {CORPUS_COOKIE}"))))
        .envs(distribution_home.as_ref().map(|home| ("HOME", home)))
        .env_remove("DREAMVM_COOKIE")
        .env_remove("ERL_COOKIE")
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        // Equalise the launcher identity across engines. `erlexec` reads
        // PROGNAME from the environment and falls back to "erl", so OTP's
        // escript presents as `erl` while DREAM's presents as `dreamvm` --
        // a difference in how the harness starts them, not in the VM.
        // `argparse:format_help/2` compares `progname` against the command
        // path head, so leaving it unequal makes a suite fail for the
        // launcher's name. Set it explicitly on both sides so any remaining
        // asymmetry is DREAM's.
        .env("PROGNAME", "erl")
        // Give the suite its own tmux server, and cut its inherited link to the
        // developer's.
        //
        // `shell_test_lib:start_tmux/1` (`lib/kernel/test`) opens with a bare
        // `tmux kill-session`, no `-t`, through `os:cmd`. With no target tmux
        // kills the CURRENT session, and `TMUX` inherited from whoever launched
        // the harness is what makes "current" mean the terminal a developer is
        // sitting in. It then creates a replacement detached session, so the
        // visible result is one session dying and a differently-named one
        // appearing. `interactive_shell_SUITE` and `io_ansi_SUITE` both reach
        // it through `init_per_suite`.
        //
        // Unsetting `TMUX` alone is not enough: tmux would still resolve a bare
        // `kill-session` against the default socket, which is the developer's
        // server. `TMUX_TMPDIR` moves the socket itself, so the suite gets a
        // private server whose only session is the one it created.
        .env("TMUX_TMPDIR", private_tmux_tmpdir()?)
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .current_dir(&work);
    let aborted = match crate::run_command_bounded(&mut command, budget) {
        Err(error) => Some(Abort::from_bounded(engine, &error)),
        Ok(output) if !output.status.success() => Some(Abort::new(
            engine,
            AbortReason::Exit,
            format!(
                "exited {:?}:\n{}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
            ),
        )),
        // GATE A -- the driver's own verdict on whether `ct:run_test/1`
        // returned a finished run. A zero exit says only that the escript
        // reached its bounded `erlang:halt/2`, which it does unconditionally.
        Ok(output) => driver_verdict(&output.stdout).map(|reported| {
            Abort::new(
                engine,
                AbortReason::Truncated,
                format!(
                    "exited 0, but Common Test did not report a finished run: {reported}\n{}",
                    String::from_utf8_lossy(&output.stderr)
                ),
            )
        }),
    };

    // Read the log whatever happened. Common Test appends `=case` / `=result`
    // pairs as the suite runs, so the log of a killed run is exactly the prefix
    // that did complete -- which is the whole reason an abort can still be
    // recorded honestly instead of thrown away.
    let parsed = match parse_suite_log(&work.join("logs")) {
        Ok(parsed) => parsed,
        // A run that finished and produced no log at all is the harness being
        // broken, not the suite saying something, so it stays an error.
        Err(error) if aborted.is_none() => return Err(error),
        Err(_) => return Ok((SuiteLog::verdicts_only(BTreeMap::new()), aborted)),
    };
    let CtRunLog {
        log,
        unfinished_tail,
    } = parsed;
    // GATE B -- the log's own trailer, and the stronger of the two, because
    // `ct:run_test/1` can return a perfectly ordinary `{Ok,Failed,{US,AS}}`
    // tuple for a run whose controller died under it. Only consulted when
    // nothing else already found an abort, so a timeout stays a timeout rather
    // than being relabelled by the log it left behind.
    let aborted = aborted.or_else(|| {
        unfinished_tail.map(|tail| {
            Abort::new(
                engine,
                AbortReason::Truncated,
                format!(
                    "Common Test's suite.log does not end on its `=elapsed_time` trailer, so \
                     the run stopped before the suite did; {} case(s) recovered. The log's \
                     last lines:\n{tail}",
                    log.verdicts.len()
                ),
            )
        })
    });
    Ok((log, aborted))
}

/// The `ct_result|` line the driver prints, when it says the run did NOT
/// finish; `None` when the driver reported a finished run.
///
/// The driver classifies its own return value in Erlang, so this reads back a
/// decision rather than re-deciding it: see [`DRIVER`].
///
/// A missing line is itself a report. The driver prints it unconditionally
/// between `ct:run_test/1` returning and its halt, so an exit-zero run with no
/// such line stopped the emulator before Common Test was done -- which several
/// upstream suites can do to themselves through `init:stop/0`.
pub(crate) fn driver_verdict(stdout: &[u8]) -> Option<String> {
    let stdout = String::from_utf8_lossy(stdout);
    let Some(line) = stdout
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(DRIVER_SENTINEL))
    else {
        return Some(format!("the driver never printed `{DRIVER_SENTINEL}`"));
    };
    line.strip_prefix("incomplete|")
        .map(|term| format!("`ct:run_test/1` returned {term}, which is not a finished run's tally"))
}

/// The prefix the driver prints its classification behind.
const DRIVER_SENTINEL: &str = "ct_result|";

/// Cookie shared by the corpus origin and any peer it starts.
///
/// Seed the original run's cookie for slave children, which supply no argv
/// cookie after the driver clears ERL_FLAGS for peer children.
///
/// # Errors
/// Returns a filesystem error before launching the driver when its private
/// home or owner-only cookie cannot be prepared.
pub(super) fn prepare_distribution_home(work: &Path) -> Result<PathBuf, String> {
    use std::io::Write;

    let home = work.join("home");
    std::fs::create_dir_all(&home)
        .map_err(|error| format!("creating {}: {error}", home.display()))?;
    let path = home.join(".erlang.cookie");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut cookie = options
        .open(&path)
        .map_err(|error| format!("opening {}: {error}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        cookie
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|error| format!("protecting {}: {error}", path.display()))?;
    }
    cookie
        .write_all(CORPUS_COOKIE.as_bytes())
        .map_err(|error| format!("writing {}: {error}", path.display()))?;
    Ok(home)
}

/// Explicit rather than the user's `~/.erlang.cookie`: `peer` inherits only the
/// `args` it is handed, and a run must not depend on -- or disturb -- whatever
/// the developer's home cookie happens to be.
pub(super) const CORPUS_COOKIE: &str = "dream_corpus_cookie";

/// A node-name-safe rendering of a suite name.
fn sanitise_node_part(suite: &str) -> String {
    suite
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

/// Split an absolute suite path into the app directory to run from and the
/// path relative to it.
///
/// The app is the directory holding the `test/` the file lives under, because
/// that is where its `test_helper.exs` and fixtures are.
fn split_at_test_root(corpus: &Path, file: &Path) -> Option<(PathBuf, String)> {
    let relative = file.strip_prefix(corpus).ok()?;
    let parts: Vec<_> = relative.components().collect();
    let test_at = parts
        .iter()
        .position(|part| part.as_os_str() == "test" || part.as_os_str() == "scripts")?;
    let app: PathBuf = corpus.join(parts[..test_at].iter().collect::<PathBuf>());
    let rest: PathBuf = parts[test_at..].iter().collect();
    Some((app, rest.to_string_lossy().into_owned()))
}

/// Whether a suite needs a distributed origin.
///
/// Starting distribution unconditionally is not free: a suite that never asks
/// for a peer still ends up with `net_kernel`, `rpc` and `socket_registry`
/// alive, and DREAM then fails to halt -- `driver wedged after the run queue
/// drained` -- taking the whole run down after every case has already passed.
/// `op_SUITE`, `small_SUITE`, `list_bif_SUITE` and `num_bif_SUITE` all
/// complete cleanly without it and all wedge with it, verified by running the
/// same work directory both ways.
///
/// So distribution is opt-in per suite, driven by what the suite actually
/// reaches for. That is also the smaller setup for the suites that need none.
///
/// The wedge itself is a DREAM defect and is recorded as one; this only stops
/// the harness provoking it where the suite never asked for distribution.
///
/// Applied to the suite and to the helpers it reaches for across applications,
/// and deliberately not to every sibling helper beside it. `kernel_test_lib`
/// carries `test_server:start_node` and is dragged in by nearly every
/// `lib/kernel/test` suite, so scanning siblings too would start a node for 33
/// suites whose cases never ask for one, on the back of code they never call.
fn suite_needs_distribution(source: &str) -> bool {
    const MARKERS: [&str; 6] = [
        "?CT_PEER",
        "peer:start",
        "slave:start",
        "test_server:start_node",
        "?START_NODE",
        "ct_slave:",
    ];
    MARKERS.iter().any(|marker| source.contains(marker))
}

#[cfg(test)]
#[test]
fn direct_slave_launches_require_distribution() {
    let source = include_str!("../../../dreamvm-test-support/sources/corpus_cookie_SUITE.erl");
    assert!(suite_needs_distribution(source));
}

/// Whether this suite drives its cases through a property-based testing tool.
///
/// `ct_property_test:init_tool/1` searches the code path for `eqc`, `proper`
/// or `triq` and returns `{skip, "No property testing tool found"}` when it
/// finds none. That skip lands on every case in the suite -- or every case in
/// the property group, for the suites that only use it for one group -- and it
/// lands identically on both engines, so the comparison sees no divergence and
/// the baseline records silence as though it were coverage.
///
/// Detected from the source rather than the suite name because the property
/// groups inside `array_SUITE`, `json_SUITE` and `shell_docs_SUITE` are not
/// named `*_property_test_SUITE`.
fn suite_needs_property_tool(source: &str) -> bool {
    source.contains("ct_property_test")
}

/// Materialize and build the property testing tool, returning its `ebin`.
///
/// Cached beside the corpora and keyed by commit, so the build happens once per
/// checkout per pin. The rename is what makes concurrent suite runs safe:
/// several `corpus run-all` workers can reach this at the same time, and each
/// compiles into a private directory that is published atomically. A worker
/// that loses the race throws its copy away rather than writing into a
/// directory another worker is already reading.
fn property_tool_ebin(root: &Path, erlc: &Path) -> Result<PathBuf, String> {
    let matrix = OtpMatrix::load(root)?;
    let tool = matrix.corpus_tool("proper")?;
    let checkout = crate::upstream_corpus::materialize_repo(
        root,
        &tool.name,
        &tool.repo,
        &tool.commit,
        &tool.paths,
    )?;
    let ebin = checkout.join("ebin");
    if ebin.join("proper.beam").is_file() {
        return Ok(ebin);
    }

    let staging = checkout.join(format!("ebin.building.{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)
        .map_err(|e| format!("creating {}: {e}", staging.display()))?;
    let include = checkout.join("include");
    let compile = |sources: &[PathBuf]| -> Result<(), String> {
        let status = Command::new(erlc)
            .arg("-pa")
            .arg(&staging)
            .arg("-I")
            .arg(&include)
            .arg("-o")
            .arg(&staging)
            .arg("+debug_info")
            .args(sources)
            .current_dir(&checkout)
            .status()
            .map_err(|e| format!("erlc on the property tool: {e}"))?;
        status
            .success()
            .then_some(())
            .ok_or_else(|| "erlc failed building the property tool".to_owned())
    };
    // `vararg` is a parse transform PropEr's own `proper_gen` applies, so it
    // has to exist as a `.beam` before the rest of the sources compile. This
    // is upstream's `erl_first_files` restated for a plain `erlc` build; the
    // alternative, `rebar3`, would pull `project_plugins` from Hex at build
    // time and make the corpus tier depend on network access it does not
    // otherwise need.
    let sources = sorted_erl_sources(&checkout.join("src"))?;
    let first = checkout.join("src/vararg.erl");
    compile(std::slice::from_ref(&first))?;
    compile(&sources)?;

    match std::fs::rename(&staging, &ebin) {
        Ok(()) => Ok(ebin),
        Err(_) if ebin.join("proper.beam").is_file() => {
            let _ = std::fs::remove_dir_all(&staging);
            Ok(ebin)
        }
        Err(e) => Err(format!(
            "publishing {} as {}: {e}",
            staging.display(),
            ebin.display()
        )),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

pub(crate) fn engine_label(engine: Engine) -> &'static str {
    match engine {
        Engine::CBeam => "cbeam",
        Engine::Dream => "dream",
    }
}

pub(crate) fn dream_binary(root: &Path) -> Result<PathBuf, String> {
    let target = crate::target_dir(root);
    for profile in ["release", "debug"] {
        let candidate = target.join(profile).join("dreamvm");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "no dreamvm binary under {}/{{release,debug}}; build it first",
        target.display()
    ))
}

/// A private tmux socket directory for one suite run, kept SHORT on purpose.
///
/// A tmux socket is a UNIX domain socket, so its whole path has to fit in
/// `sockaddr_un.sun_path`: 108 bytes on Linux, and tmux appends
/// `/tmux-<uid>/default` to whatever `TMUX_TMPDIR` names. A corpus work
/// directory is nowhere near short enough once the corpus, suite and engine are
/// all in the path, and an over-long socket fails with "File name too long"
/// rather than anything a suite reports usefully: `start_tmux/1` would then
/// badmatch its `"" = tmux("-u new-session ...")` and skip the suite. That
/// trades one silent failure for another, which is the outcome the `Unknown`
/// column exists to prevent.
///
/// Keyed by process id so two suites running in parallel cannot kill each
/// other's sessions with the same untargeted `kill-session` that made this
/// function necessary.
fn private_tmux_tmpdir() -> Result<PathBuf, String> {
    let dir = dirs_next_home()
        .join(".cache")
        .join("dvm-tmux")
        .join(std::process::id().to_string());
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    Ok(dir)
}

/// The home directory, without taking a dependency for one lookup.
fn dirs_next_home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// Copy the suite, its `_data` directory, its headers, and the transitive
/// closure of the sibling modules it references.
///
/// Headers are copied unconditionally. They are consumed only by `-include`,
/// so an unused one costs nothing, where a *missing* one fails `erlc` before
/// Common Test ever starts — `kernel_test_lib.erl` includes
/// `kernel_test_lib.hrl`, which is why no `lib/kernel/test` suite could run.
///
/// Modules are resolved by a transitive identifier scan rather than by a naming
/// convention. The previous `_lib`-suffix rule was fitted to `lists_SUITE`'s
/// `error_info_lib` and misses the helpers most suites actually use
/// (`erts_test_utils`, `trace_sessions`, `socket_test_evaluator`, `binref`,
/// `random_iolist`). A plain identifier scan rather than a `mod:fun` call
/// pattern, because several helpers are reached through a macro — `?SEV:foo()`
/// where a header carries `-define(SEV, socket_test_evaluator)` — so the module
/// name appears as a bare token and never before a colon.
///
/// `helper_dirs` are the manifest's other corpus paths, because upstream shares
/// some helpers across applications: `lib/stdlib/test/io_proto_SUITE` calls
/// `rtnode` and `io_ansi_SUITE` calls `shell_test_lib`, both of which live in
/// `lib/kernel/test`. A suite that never receives such a helper fails in
/// `init_per_suite` on BOTH engines, which records no divergence and reads on
/// the status page as silence rather than as a gap.
///
/// Resolution there is deliberately narrower than the sibling scan: only a
/// qualified `module:function` reference in code counts, per
/// [`qualified_modules`]. A plain identifier scan is safe inside one directory
/// and is not safe across five: `ts`, `dummy`, `cleanup` and `ch` are all
/// ordinary atoms in suite prose and all name a helper module somewhere in the
/// corpus, and `ts.erl` would in turn drag in the whole `ts_*` family — which
/// changes what `ts_install_cth` does at runtime for every suite in the corpus.
/// Measured against the pinned commit, the qualified rule resolves four helpers
/// across eight suites and nothing else.
///
/// Returns the source of every shared helper copied from another application,
/// because what such a helper does decides part of the suite's own setup: see
/// [`suite_needs_distribution`].
/// The module a source file declares, if it declares one plainly.
///
/// Used to spot a helper whose declaration disagrees with its file name, which
/// upstream ships deliberately as a fixture rather than by mistake. Only a
/// plain `-module(name).` counts: a parameterised or macro-built declaration is
/// not something to guess at, and returning `None` there keeps the caller on
/// its normal path.
fn declared_module(source: &Path) -> Option<String> {
    let text = std::fs::read_to_string(source).ok()?;
    text.lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix("-module("))
        .and_then(|rest| rest.split(')').next())
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_'))
}

fn copy_suite_inputs(
    suite_dir: &Path,
    helper_dirs: &[PathBuf],
    suite: &str,
    work: &Path,
    property_tests: bool,
) -> Result<Vec<String>, String> {
    let suite_source = suite_dir.join(format!("{suite}.erl"));
    copy_into(&suite_source, work)?;
    let data = suite_dir.join(format!("{suite}_data"));
    if data.is_dir() {
        copy_tree(&data, &work.join(format!("{suite}_data")))?;
    }
    // `ct_property_test:init_per_suite/1` derives the property directory from
    // `data_dir`'s PARENT, so it must sit beside the suite in the work tree
    // under that exact name. It is copied whole rather than per suite: the
    // tool compiles every `.erl` it finds there with `make:all/1`, which is
    // upstream's own arrangement, and a partial copy would be a different
    // input from the one OTP tests against.
    let property_test = suite_dir.join("property_test");
    if property_tests && property_test.is_dir() {
        copy_tree(&property_test, &work.join("property_test"))?;
    }

    let mut siblings: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut texts: Vec<String> = vec![read_source(&suite_source)?];
    for entry in std::fs::read_dir(suite_dir)
        .map_err(|e| format!("reading {}: {e}", suite_dir.display()))?
        .filter_map(Result::ok)
    {
        let path = entry.path();
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        match path.extension().and_then(|ext| ext.to_str()) {
            Some("hrl") => {
                copy_into(&path, work)?;
                texts.push(read_source(&path)?);
            }
            // Other suites are excluded: a suite naming another in a comment
            // would otherwise drag in an unrelated compile.
            Some("erl") if stem != suite && !stem.ends_with("_SUITE") => {
                siblings.insert(stem.to_owned(), path);
            }
            _ => {}
        }
    }

    // Helpers upstream shares across applications. Keyed by module name, first
    // manifest path wins, and a name the suite's own directory already supplies
    // never reaches here -- `random_iolist` and `ignore_cores` each exist in two
    // corpus paths, and the copy beside the suite is the one it was written
    // against.
    let mut shared: BTreeMap<String, PathBuf> = BTreeMap::new();
    for dir in helper_dirs {
        for entry in std::fs::read_dir(dir)
            .map_err(|e| format!("reading {}: {e}", dir.display()))?
            .filter_map(Result::ok)
        {
            let path = entry.path();
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if path.extension().and_then(|ext| ext.to_str()) != Some("erl")
                || stem == suite
                || stem.ends_with("_SUITE")
                || siblings.contains_key(stem)
            {
                continue;
            }
            shared.entry(stem.to_owned()).or_insert(path);
        }
    }

    let mut shared_sources: Vec<String> = Vec::new();
    let mut copied: BTreeSet<String> = BTreeSet::new();
    while let Some(text) = texts.pop() {
        for ident in text.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
            let Some(path) = siblings.get(ident) else {
                continue;
            };
            if copied.insert(ident.to_owned()) {
                copy_into(path, work)?;
                texts.push(read_source(path)?);
            }
        }
        for module in qualified_modules(&text) {
            let Some(path) = shared.get(&module) else {
                continue;
            };
            if !copied.insert(module) {
                continue;
            }
            copy_into(path, work)?;
            let helper = read_source(path)?;
            shared_sources.push(helper.clone());
            // A shared helper's own headers come with it. Only the ones it
            // includes: the directory it lives in belongs to another
            // application's suites, and copying every header there would put
            // names in the work tree that this suite never asked for.
            // `shell_test_lib` includes `shell_test_lib.hrl`, and without it
            // `erlc` fails before Common Test starts.
            let dir = path.parent().unwrap_or(suite_dir);
            for header in included_headers(&helper) {
                let header = dir.join(header);
                if header.is_file() {
                    copy_into(&header, work)?;
                    texts.push(read_source(&header)?);
                }
            }
            texts.push(helper);
        }
    }
    Ok(shared_sources)
}

/// When a suite lives under `lib/<app>/test`, find the matching `<otp_root>/lib/<app>-*/src`
/// directory so generated build headers (like `beam_opcodes.hrl` for compiler suites)
/// can be resolved by `erlc`.
fn app_src_dir(otp_root: &Path, suite_path: &str) -> Option<PathBuf> {
    if !suite_path.starts_with("lib/") {
        return None;
    }
    let app = suite_path.strip_prefix("lib/")?.split('/').next()?;
    let lib = otp_root.join("lib");
    let prefix = format!("{app}-");
    let entries = std::fs::read_dir(&lib).ok()?;
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let matches = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == app || n.starts_with(&prefix));
        if matches {
            let src = path.join("src");
            if src.is_dir() {
                return Some(src);
            }
        }
    }
    None
}

/// The module names `text` references as a qualified call, `module:function`.
///
/// Comments and literals are removed first, because the bare-token scan this
/// backstops is only defensible within one directory. `ct:log("~ts: ~s", ...)`
/// in `rtnode` puts `ts` immediately before a colon inside a format string, and
/// resolving that would pull `lib/common_test/test_server/ts.erl` and its whole
/// `ts_*` closure into a suite that references none of it.
///
/// `::` and `:=` are excluded: a type annotation and a map update are not
/// calls, and both put a lowercase name immediately before a colon.
pub(crate) fn qualified_modules(text: &str) -> BTreeSet<String> {
    let code = strip_comments_and_literals(text);
    let bytes = code.as_bytes();
    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'@';
    let mut modules = BTreeSet::new();
    let mut at = 0;
    while at < bytes.len() {
        if !ident(bytes[at]) {
            at += 1;
            continue;
        }
        let start = at;
        while at < bytes.len() && ident(bytes[at]) {
            at += 1;
        }
        // An unquoted atom, which is what a module name in a call is.
        if !bytes[start].is_ascii_lowercase() || bytes.get(at) != Some(&b':') {
            continue;
        }
        if matches!(bytes.get(at + 1), Some(b':' | b'=')) {
            continue;
        }
        modules.insert(code[start..at].to_owned());
    }
    modules
}

/// Erlang source with `%` comments, strings, quoted atoms and character
/// literals replaced by whitespace, so a scan sees code and not prose.
fn strip_comments_and_literals(text: &str) -> String {
    let mut code = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '%' => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        code.push('\n');
                        break;
                    }
                }
            }
            '"' | '\'' => {
                while let Some(inner) = chars.next() {
                    if inner == '\\' {
                        chars.next();
                    } else if inner == c {
                        break;
                    }
                }
                code.push(' ');
            }
            // A character literal: `$a`, `$\n`, and `$"` -- which would
            // otherwise open a string that swallows the rest of the file.
            '$' => {
                if let Some('\\') = chars.clone().next() {
                    chars.next();
                }
                chars.next();
                code.push(' ');
            }
            _ => code.push(c),
        }
    }
    code
}

/// The file names an Erlang source includes with `-include("...")`.
///
/// `-include_lib` is deliberately not resolved: it names an application on the
/// code path, which the pinned OTP already supplies.
pub(crate) fn included_headers(source: &str) -> Vec<String> {
    source
        .lines()
        .filter_map(|line| {
            let rest = line.trim_start().strip_prefix("-include(\"")?;
            let name = rest.split('"').next()?;
            // Upstream writes a bare name, but a path would escape the work
            // tree, so only the file name is honoured.
            Path::new(name)
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned)
        })
        .collect()
}

/// Read a corpus source file. Upstream suites are not all UTF-8 clean, and a
/// helper that fails to decode must not take the whole run down.
fn read_source(path: &Path) -> Result<String, String> {
    std::fs::read(path)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .map_err(|e| format!("reading {}: {e}", path.display()))
}

fn copy_into(file: &Path, dir: &Path) -> Result<(), String> {
    let name = file.file_name().ok_or("unnamed source file")?;
    std::fs::copy(file, dir.join(name)).map_err(|e| format!("copying {}: {e}", file.display()))?;
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| format!("creating {}: {e}", to.display()))?;
    for entry in std::fs::read_dir(from)
        .map_err(|e| format!("reading {}: {e}", from.display()))?
        .filter_map(Result::ok)
    {
        let path = entry.path();
        let target = to.join(entry.file_name());
        if path.is_dir() {
            copy_tree(&path, &target)?;
        } else {
            std::fs::copy(&path, &target)
                .map_err(|e| format!("copying {}: {e}", path.display()))?;
        }
    }
    Ok(())
}

fn sorted_erl_sources(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut sources: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("reading {}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "erl"))
        .collect();
    // Helper modules first: a suite's `-include` and call sites resolve
    // against what is already compiled in the output directory.
    sources.sort_by_key(|path| {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_owned();
        (!stem.ends_with("_lib") && !stem.starts_with("ts_"), stem)
    });
    Ok(sources)
}

/// Compile-free driver: the suite `.beam` files are already built beside it.
/// The escript that drives one suite under Common Test.
///
/// It starts distribution before running the suite. Most OTP suites reach for
/// a peer node -- `?CT_PEER()` expands to `test_server:start_peer/3`, which
/// always supplies a `name`, and `peer:start_link/1` raises `error(not_alive)`
/// unless the origin is distributed. Without this the entire `lib/kernel/test`
/// tier, plus `socket_SUITE`, `gen_tcp_misc_SUITE`, `erl_distribution_SUITE`,
/// `global_SUITE` and `seq_trace_SUITE`, cannot run at all.
///
/// A bare `escript` cannot take `-sname` on its command line, so the node is
/// started from inside `main/1`. The cookie is set explicitly rather than
/// inherited: `peer` passes on only the `args` it is given, and
/// `test_server:start_peer` injects `-setcookie erlang:get_cookie()`, so the
/// origin's cookie has to be a real value both sides agree on.
///
/// It arrives in `ERL_FLAGS`, and `main/1` clears that variable before running
/// anything, so the value reaches this node once and no child node twice. See
/// the comment there: two `-setcookie` flags are worth less than one.
///
/// Distribution failing is NOT fatal: a suite that never starts a peer still
/// runs, and reporting the whole suite as an error would lose that coverage.
pub(crate) const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Dir, Suite, LogDir, NodeName, Cookie, PropertyTool]) ->
    code:add_patha(Dir),
    add_property_tool(PropertyTool),
    ok = filelib:ensure_dir(filename:join(LogDir, "x")),
    %% The emulator has already consumed ERL_FLAGS by the time main/1 runs, so
    %% clearing it costs this node nothing and keeps CHILD nodes from
    %% inheriting a second `-setcookie`. `peer` puts one in the child's argv;
    %% the inherited environment supplied another, and OTP's
    %% auth:init_setcookie/3 treats any two arity-1 occurrences as none at all
    %% and falls back to $HOME/.erlang.cookie. Every ?CT_PEER() peer therefore
    %% authenticated with the developer's home cookie against an origin using
    %% the corpus cookie, and the connection was rejected -- which made
    %% suites like ref_SUITE:external_size fail on the ORACLE side, for a
    %% harness reason, and turned the comparison upside down.
    os:unsetenv("ERL_FLAGS"),
    start_distribution(NodeName, Cookie),
    R = ct:run_test([{suite, filename:join(Dir, Suite)},
                     {logdir, LogDir}, {auto_compile, false}]),
    io:format("ct_result|~s|~0p~n", [completeness(R), R]),
    %% A BOUNDED halt, and the mirror image of the completeness check above.
    %% That one stops an UNFINISHED run being recorded as complete; this one
    %% stops a FINISHED run being thrown away.
    %%
    %% `halt/1` flushes with `flush_timeout` defaulting to `infinity`
    %% (`erts/preloaded/src/erlang.erl`), so a suite that leaves one port unable
    %% to close hangs here AFTER it has already said everything it has to say.
    %% `gen_tcp_misc_SUITE` did exactly that on the ORACLE side: it printed
    %% `ct_result|{85,0,{4,0}}` and then sat in the flush until the harness
    %% killed it at the run ceiling. The kill is a timeout abort, so a completed
    %% 89-case run was recorded as a partial -- for both engines, because a
    %% suite needs both columns.
    %%
    %% 30 s is a flush bound, not a run bound: everything the suite produces is
    %% already on stdout and in `suite.log` by the time this line is reached.
    erlang:halt(0, [{flush_timeout, 30000}]).

%% Did ct:run_test/1 return a run that FINISHED?
%%
%% Decided here, in Erlang, rather than by re-reading the `~p` rendering on the
%% Rust side: the documented success shape is `{Ok, Failed, {UserSkipped,
%% AutoSkipped}}` and everything else -- `{error, Reason}`, a bare `killed`
%% when Common Test's own controller is taken out from under the run, a
%% TestRunnerPid -- is a run that did not. Pattern matching answers that
%% exactly; a substring test on formatted output guesses at it.
%%
%% The raw term is printed either way, because "what did it say instead" is the
%% first thing a person reading a partial record wants to know. `~0p` rather
%% than `~p`: a crash term carries a stacktrace, and pretty-printing wraps it
%% across lines where only the first one still starts with the sentinel.
completeness({Ok, Failed, {UserSkipped, AutoSkipped}})
  when is_integer(Ok), is_integer(Failed),
       is_integer(UserSkipped), is_integer(AutoSkipped) ->
    "complete";
completeness(_Other) ->
    "incomplete".

add_property_tool("-") ->
    %% This suite does not call ct_property_test, so no tool is needed.
    ok;
add_property_tool(Ebin) ->
    %% `ct_property_test:init_tool/1` looks the tool up by calling
    %% `proper:module_info()`, and the property modules resolve
    %% `-include_lib("proper/include/proper.hrl")` through `code:lib_dir/1`.
    %% Both are satisfied by one path entry, because the cached checkout is
    %% named `proper-<commit>` -- which is the `<app>-<vsn>` shape `code`
    %% already understands.
    true = code:add_patha(Ebin),
    ok.

start_distribution("-", _Cookie) ->
    %% This suite never reaches for a peer, so it runs non-distributed.
    ok;
start_distribution(NodeName, _Cookie) ->
    %% The parent consumes its single -setcookie before main/1. The run's
    %% private home gives slave descendants the same cookie after ERL_FLAGS
    %% is cleared, while peer supplies its own explicit cookie argument.
    case net_kernel:start([list_to_atom(NodeName), shortnames]) of
        {ok, _} ->
            io:format("corpus_node|~p~n", [node()]);
        {error, Reason} ->
            %% Report and continue: suites that need a peer will fail on their
            %% own terms, which is a per-case verdict rather than a lost suite.
            io:format("corpus_node_failed|~p~n", [Reason])
    end.
"#;

// ---------------------------------------------------------------------------
// Elixir (ExUnit)
// ---------------------------------------------------------------------------

/// Run one upstream Elixir test file and collect per-test verdicts.
///
/// ExUnit's default output is a row of dots, which is a suite-level tally and
/// exactly what this tier refuses to record. [`EXUNIT_RECORDER`] swaps in a
/// formatter that reports every test's module, name and state as data, which
/// is what makes a per-case baseline possible. The helper calls
/// `ExUnit.start/0` itself, so the configure has to land between requiring the
/// helper and requiring the test file.
///
/// Both engines run the suite serially (`max_cases: 1`) with `seed: 0`, so tests
/// execute in definition order and keep ExUnit's default timeouts; a recorded
/// difference is never an ordering or seed artifact.
fn run_elixir_suite(
    root: &Path,
    suite: &SuiteId,
    engine: Engine,
    budget: Duration,
) -> Result<RunOutcome, String> {
    let matrix = OtpMatrix::load(root)?;
    let corpus_entry = matrix
        .corpora
        .iter()
        .find(|corpus| corpus.name == "elixir")
        .ok_or("otp-matrix.toml has no [canonical.corpus.elixir]")?;
    let corpus = crate::upstream_corpus::materialize(root, corpus_entry)?;

    // The suite's path is part of its identity, so there is nothing to search
    // for. Searching by basename is what let two different `supervisor_test.exs`
    // files -- one under `lib/elixir/test`, one under `lib/ex_unit/test` --
    // resolve to whichever sorted first and share a single baseline.
    let absolute = corpus.join(&suite.path);
    if !absolute.is_file() {
        return Err(format!(
            "{} is not in the materialized Elixir corpus",
            suite.path
        ));
    }
    // Each test root has its own `test_helper.exs`, and ExUnit resolves fixture
    // and scratch paths relative to the project the helper belongs to, so the
    // working directory is the app that owns the file rather than `lib/elixir`.
    let (cwd, relative) = split_at_test_root(&corpus, &absolute).ok_or_else(|| {
        format!(
            "{} is not under a recognisable Elixir test root",
            absolute.display()
        )
    })?;

    // Every Elixir app roots its helper at `test/test_helper.exs`, except
    // `lib/elixir`, which keeps it beside the suites in `test/elixir/`.
    let helper_relative = ["test/test_helper.exs", "test/elixir/test_helper.exs"]
        .into_iter()
        .find(|candidate| cwd.join(candidate).is_file())
        .ok_or_else(|| format!("no test_helper.exs under {}", cwd.display()))?
        .to_owned();

    let events = events_path(root, &suite.slug(), engine);
    let mut command = match engine {
        Engine::CBeam => {
            let elixir = dreamvm_test::toolchain::ElixirInstallation::discover()
                .map_err(|e| e.to_string())?;
            Command::new(elixir.executable("elixir").map_err(|e| e.to_string())?)
        }
        Engine::Dream => {
            let mut c = Command::new(dream_binary(root)?);
            c.arg("elixir");
            c
        }
    };
    command
        // The helper belonging to THIS app, not `lib/elixir`'s: ex_unit and
        // mix each ship their own, and loading the wrong one leaves the suite
        // without the fixtures and configuration it expects.
        .args(["-r", &helper_relative])
        .args(["-e", EXUNIT_RECORDER])
        .args(["-e", EXUNIT_CONFIGURE])
        .args(["-r", &relative])
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        // Same tmux isolation the Erlang runner takes, for the same reason: an
        // upstream suite that shells out to tmux must not be able to reach the
        // developer's server. Applied here too rather than only where a suite
        // is known to need it, because the protection is worthless if it has to
        // be remembered per corpus.
        .env("TMUX_TMPDIR", private_tmux_tmpdir()?)
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .current_dir(&cwd);
    run_recorded_exunit(&mut command, &events, engine, budget)
}

/// The events file one recorded run writes, under the corpus work directory so
/// an interrupted run's leftovers are swept with the rest of it.
pub(crate) fn events_path(root: &Path, label: &str, engine: Engine) -> PathBuf {
    let safe_label = label.replace(['/', '\\'], "_");
    corpus_run_dir(root).join(format!(
        "{safe_label}-{}-{}.events",
        engine_label(engine),
        std::process::id()
    ))
}

/// Run an ExUnit command that has loaded [`EXUNIT_RECORDER`] and collect the
/// verdicts it recorded.
///
/// A killed child's events are kept, not discarded: the recorder writes a line
/// as each test finishes, so a run that was stopped leaves the prefix that did
/// run, the same recovery the Common Test runner gets from a partially-written
/// `suite.log`.
///
/// A NON-ZERO exit is deliberately not an abort. ExUnit exits non-zero whenever
/// any test fails, which is the ordinary case this tier exists to record. What
/// is an abort is a run the recorder never saw finish: the VM died, or ExUnit
/// stopped early at its failure limit.
pub(crate) fn run_recorded_exunit(
    command: &mut Command,
    events: &Path,
    engine: Engine,
    budget: Duration,
) -> Result<RunOutcome, String> {
    std::fs::create_dir_all(events.parent().unwrap_or(Path::new(".")))
        .and_then(|()| std::fs::write(events, ""))
        .map_err(|e| format!("creating {}: {e}", events.display()))?;
    command.env("DREAM_CORPUS_EVENTS", events);
    let (text, aborted) = match crate::run_command_bounded(command, budget) {
        Ok(output) => (
            format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ),
            None,
        ),
        Err(error) => (
            error.captured_output(),
            Some(Abort::from_bounded(engine, &error)),
        ),
    };
    let recorded = std::fs::read_to_string(events)
        .map_err(|e| format!("reading {}: {e}", events.display()))?;
    let _ = std::fs::remove_file(events);
    let CaseEvents { verdicts, finished } = parse_case_events(&recorded)?;
    let aborted = match aborted {
        None if !finished => Some(Abort::new(
            engine,
            AbortReason::Truncated,
            format!(
                "ExUnit did not run the suite to its end; {} case(s) recovered. The \
                 output's last lines:\n{}",
                verdicts.len(),
                tail_lines(&text, 20)
            ),
        )),
        aborted => aborted,
    };
    Ok((SuiteLog::verdicts_only(verdicts), aborted))
}

/// Run a package's `mix test` command with the recorder loaded and return its
/// verdicts.
///
/// `command` is the engine's `elixir` launcher; this adds the recorder, the
/// serial fixed-order configuration and the formatters, so a package suite is
/// recorded exactly as an Elixir one is. A run that did not finish is an error,
/// since a package baseline has no partial form.
pub(crate) fn run_recorded_package_tests(
    root: &Path,
    mut command: Command,
    label: &str,
    engine: Engine,
    mix_args: &[&str],
) -> Result<BTreeMap<String, Verdict>, String> {
    let recorder = corpus_run_dir(root).join(format!("exunit-recorder-{}.exs", std::process::id()));
    std::fs::create_dir_all(corpus_run_dir(root))
        .and_then(|()| std::fs::write(&recorder, EXUNIT_RECORDER))
        .map_err(|e| format!("writing {}: {e}", recorder.display()))?;
    command
        .arg("-r")
        .arg(&recorder)
        .args(["-S", "mix", "test"])
        .args(["--formatter", "ExUnit.CLIFormatter"])
        .args(["--formatter", "DreamCorpusRecorder"])
        .args(["--max-cases", "1", "--seed", "0"])
        .args(mix_args);
    let events = events_path(root, label, engine);
    let run_result =
        run_recorded_exunit(&mut command, &events, engine, Duration::from_secs(45 * 60));
    let _ = std::fs::remove_file(&recorder);
    let (log, aborted) = run_result?;
    if let Some(abort) = aborted {
        return Err(format!(
            "{label} under {} did not finish ({}):\n{}",
            engine_label(engine),
            abort.reason.as_str(),
            abort.detail
        ));
    }
    if log.verdicts.is_empty() {
        return Err(format!(
            "{label} under {} ran no tests",
            engine_label(engine)
        ));
    }
    Ok(log.verdicts)
}

/// The last `count` lines of `text`.
fn tail_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(count)..].join("\n")
}

/// Evaluated in the suite's VM after its helper: registers an ExUnit formatter
/// that records one machine-readable line per finished test and one when the
/// suite finishes.
///
/// ExUnit's own trace output is display text: it folds newlines in names,
/// joins start and finish markers on one line, and drops the module, so two
/// modules' same-titled tests collapse and punctuation in a title is parsed as
/// structure. The test struct carries the module, the exact name and the state
/// as data. Module and name are hex-encoded so no title can break the framing.
/// The lines go to a file named by `DREAM_CORPUS_EVENTS`, not to the console:
/// suites capture and redirect the console themselves, and a formatter that
/// wrote there hung several suites under DREAM. A killed run leaves the prefix
/// on disk. `max_cases: 1` runs the suite serially and `seed: 0` keeps definition
/// order, the same on both engines; `trace: true` would do the first but also
/// makes every test timeout infinite, which hangs suites that test timeouts.
pub(crate) const EXUNIT_RECORDER: &str = r#"
defmodule DreamCorpusRecorder do
  use GenServer
  def init(_) do
    # ExUnit's own suites run nested suites; only the outermost run, whose
    # formatter starts first, is the one being recorded.
    try do
      Process.register(self(), :dream_corpus_recorder)
      {:ok, {File.open!(System.fetch_env!("DREAM_CORPUS_EVENTS"), [:append, :binary, :raw]), %{}}}
    rescue
      ArgumentError -> {:ok, nil}
    end
  end
  def handle_cast(_event, nil), do: {:noreply, nil}
  # Key parameters by module so `max_cases > 1` runs remain concurrency-safe:
  # ExUnit reports skipped and excluded tests before it assigns parameters to them.
  def handle_cast({:module_started, %{name: mod, parameters: parameters}}, {file, params_by_mod}) do
    encoded = if(parameters == %{}, do: "-", else: Base.encode16(inspect(parameters)))
    {:noreply, {file, Map.put(params_by_mod, mod, encoded)}}
  end
  def handle_cast({:module_finished, %{name: mod}}, {file, params_by_mod}) do
    {:noreply, {file, Map.delete(params_by_mod, mod)}}
  end
  def handle_cast({:test_finished, %ExUnit.Test{} = test}, {file, params_by_mod} = state) do
    kind =
      case test.state do
        nil -> "ok"
        {:failed, _} -> "failed"
        {:invalid, _} -> "invalid"
        {:skipped, _} -> "skipped"
        {:excluded, _} -> "excluded"
      end
    parameters = Map.get(params_by_mod, test.module, "-")
    :ok = :file.write(file, ["DREAM-CASE ", kind, " ", Base.encode16(inspect(test.module)), " ",
                             Base.encode16(Atom.to_string(test.name)), " ", parameters, "\n"])
    {:noreply, state}
  end
  def handle_cast(:max_failures_reached, {file, _} = state) do
    :ok = :file.write(file, "DREAM-STOPPED\n")
    {:noreply, state}
  end
  def handle_cast({:suite_finished, _}, {file, _} = state) do
    :ok = :file.write(file, "DREAM-SUITE-FINISHED\n")
    {:noreply, state}
  end
  def handle_cast(_event, state), do: {:noreply, state}
end
"#;

/// Makes ExUnit run serially and in definition order, and report to the
/// recorder as well as the console. Run after [`EXUNIT_RECORDER`] is loaded.
pub(crate) const EXUNIT_CONFIGURE: &str = "ExUnit.configure(max_cases: 1, seed: 0, formatters: [ExUnit.CLIFormatter, DreamCorpusRecorder])";

/// What the recorder reported for one run.
pub(super) struct CaseEvents {
    pub(super) verdicts: BTreeMap<String, Verdict>,
    /// Whether ExUnit ran the suite to its end: it reported the suite finished
    /// and did not stop early at its failure limit.
    pub(super) finished: bool,
}

/// Read the recorder's lines. A case is keyed `Module: test name`, or
/// `Module[parameters]: test name` when the module is parameterized, so
/// same-titled tests in different modules or parameter instances stay distinct;
/// a key seen twice or a line that does not decode is an error, never a silent
/// merge.
pub(super) fn parse_case_events(text: &str) -> Result<CaseEvents, String> {
    let mut verdicts = BTreeMap::new();
    let mut finished = false;
    let mut stopped = false;
    for line in text.lines() {
        match line.trim_end() {
            "DREAM-SUITE-FINISHED" => finished = true,
            "DREAM-STOPPED" => stopped = true,
            _ => {}
        }
        let Some(fields) = line.strip_prefix("DREAM-CASE ") else {
            continue;
        };
        let mut fields = fields.split(' ');
        let (Some(kind), Some(module), Some(name), Some(parameters), None) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            return Err(format!("malformed ExUnit recorder line: {line:?}"));
        };
        let verdict = match kind {
            "ok" => Verdict::Ok,
            // An invalidated case never ran: its module's setup failed.
            "failed" | "invalid" => Verdict::Failed,
            "skipped" | "excluded" => Verdict::Skipped,
            other => return Err(format!("unknown ExUnit case state {other:?}")),
        };
        let parameters = match parameters {
            "-" => String::new(),
            hex => format!("[{}]", decode_hex(hex)?),
        };
        let key = format!("{}{parameters}: {}", decode_hex(module)?, decode_hex(name)?);
        if verdicts.insert(key.clone(), verdict).is_some() {
            return Err(format!("ExUnit reported {key:?} twice"));
        }
    }
    Ok(CaseEvents {
        verdicts,
        finished: finished && !stopped,
    })
}

fn decode_hex(text: &str) -> Result<String, String> {
    if !text.len().is_multiple_of(2) {
        return Err(format!("odd-length hex field {text:?}"));
    }
    let bytes = (0..text.len())
        .step_by(2)
        .map(|at| {
            text.get(at..at + 2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .ok_or_else(|| format!("bad hex field {text:?}"))
        })
        .collect::<Result<Vec<u8>, String>>()?;
    String::from_utf8(bytes).map_err(|e| format!("hex field is not UTF-8: {e}"))
}
