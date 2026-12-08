//! `dreamvm test`: run a project's BEAM and Rust test suites, or its
//! deterministic multi-node simulations with `--sim`.
//!
//! Inside a `dreamvm.toml` project the command compiles BEAM subprojects in
//! the `test` environment, loads `[rust]` leaf crates into every VM the BEAM
//! test runner starts, runs `mix test`, `gleam test`, or `rebar3 eunit`
//! (plus `rebar3 ct` when suites exist), and then `cargo test` with the
//! resolved project context exported. Outside a project it runs the test
//! runner the current directory's build file names.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use clap::Args;
use dreamvm_host_runtime::config::unified::{
    BeamProjectKind, MixBuild, SubcommandKind, TestSimScenarioSpec,
};

use crate::EXIT_USAGE;
use crate::project::{BeamProject, NativePrep, Project};
use crate::test_sim_cmd::SimOptions;

/// Arguments for `dreamvm test`.
#[derive(Args, Debug, Clone)]
pub(crate) struct TestArgs {
    /// Path to the `dreamvm.toml` manifest (Rung 7 base file).
    #[arg(
        long = "manifest",
        visible_alias = "manifest-path",
        value_name = "FILE"
    )]
    manifest: Option<PathBuf>,
    /// Path to an operator runtime configuration overlay (Rung 3; overrides `DREAMVM_CONFIG`).
    #[arg(long = "config", value_name = "FILE")]
    config: Option<PathBuf>,
    /// Active profile (`test` by default; overrides `DREAMVM_PROFILE`).
    #[arg(long = "profile", value_name = "NAME")]
    profile: Option<String>,
    /// Ignore `dreamvm.local.toml`.
    #[arg(long = "locked")]
    locked: bool,
    /// Run only the Rust test suite (`cargo test`).
    #[arg(long, conflicts_with = "beam")]
    rust: bool,
    /// Run only the BEAM test suite (`mix test`, `gleam test`, or `rebar3 eunit`/`ct`).
    #[arg(long, conflicts_with = "rust")]
    beam: bool,
    /// Run the single-OS-thread deterministic multi-node simulation engine.
    #[arg(long, help_heading = "Simulation Options")]
    sim: bool,
    /// Number of deterministic seeds to explore (default 1).
    #[arg(long, requires = "sim", help_heading = "Simulation Options")]
    seeds: Option<usize>,
    /// Starting 64-bit seed, decimal or `0x...` hex (default `0x51A02026`).
    #[arg(long, requires = "sim", value_parser = crate::test_sim_cmd::parse_seed_str, help_heading = "Simulation Options")]
    seed: Option<u64>,
    /// Number of simulated nodes, `1..=16` (default 3).
    #[arg(long, requires = "sim", help_heading = "Simulation Options")]
    nodes: Option<usize>,
    /// Scheduler shards per simulated node (default 2).
    #[arg(long, requires = "sim", help_heading = "Simulation Options")]
    schedulers: Option<usize>,
    /// Comma-separated chaos fault families (`net`, `vfs`, or `net,vfs`).
    #[arg(long, requires = "sim", help_heading = "Simulation Options")]
    chaos: Option<String>,
    /// Write a failing seed's `.sim.cbor` reproducer to this path.
    #[arg(long, requires = "sim", help_heading = "Simulation Options")]
    out_reproducer: Option<PathBuf>,
    /// Replay a `.sim.cbor` counterexample and verify bit-identical reproduction.
    #[arg(
        long,
        visible_alias = "scenario",
        requires = "sim",
        help_heading = "Simulation Options"
    )]
    replay: Option<PathBuf>,
    /// Additional `.beam` files or directories loaded onto every simulated node.
    #[arg(long = "pa", requires = "sim", help_heading = "Simulation Options")]
    pa: Vec<PathBuf>,
    /// BEAM module run on node 0 (overrides `[[test.sim]]`).
    #[arg(long, requires = "sim", help_heading = "Simulation Options")]
    module: Option<String>,
    /// Entry function of `--module`, arity 0; a run fails when it raises or returns a tuple headed by `error` (default `sim_entry`).
    #[arg(long, requires = "sim", help_heading = "Simulation Options")]
    function: Option<String>,
    /// Maximum turns per simulated seed (default 5000).
    #[arg(long, requires = "sim", help_heading = "Simulation Options")]
    max_turns: Option<usize>,
    /// Emit a JSON simulation summary on stdout.
    #[arg(long, requires = "sim", help_heading = "Simulation Options")]
    json: bool,
    /// Test name filters passed to the test runner.
    #[arg(value_name = "FILTER")]
    filters: Vec<String>,
    /// Arguments after `--`, forwarded to the test runner verbatim.
    #[arg(last = true, allow_hyphen_values = true, value_name = "RUNNER_ARGS")]
    runner_args: Vec<String>,
}

/// Executes `dreamvm test`.
pub(crate) fn run(args: TestArgs) -> ExitCode {
    let result = if args.sim {
        run_sim(&args)
    } else {
        run_suites(&args)
    };
    match result {
        Ok(code) => code,
        Err(TestError::Usage(message)) => {
            eprintln!("dreamvm test: {message}");
            ExitCode::from(EXIT_USAGE)
        }
        Err(TestError::Failed(message)) => {
            eprintln!("dreamvm test: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Why `dreamvm test` stopped before its suites passed.
enum TestError {
    /// The invocation or project configuration is invalid (exit 2).
    Usage(String),
    /// Preparing the project or running a suite failed (exit 1).
    Failed(String),
}

impl From<String> for TestError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

/// Every failing suite exits 1, whatever status its runner used.
fn exit_code(code: i32) -> ExitCode {
    if code == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn discover(args: &TestArgs) -> Result<Option<Project>, TestError> {
    Project::discover(
        args.manifest.as_deref(),
        args.config.as_deref(),
        args.profile.as_deref(),
        args.locked,
        SubcommandKind::Test,
    )
    .map_err(TestError::Usage)
}

// ---------------------------------------------------------------------------
// `--sim`
// ---------------------------------------------------------------------------

fn sim_rust_warning(project: &Project) -> Option<&'static str> {
    (project.rust_manifest().is_some() || !project.config().rust_packages.is_empty()).then_some(
        "warning: dreamvm test --sim does not load [rust] crates. Simulation runs BEAM code.",
    )
}

fn run_sim(args: &TestArgs) -> Result<ExitCode, TestError> {
    let project = discover(args)?;
    let mut pa = Vec::new();
    let mut scenarios = Vec::new();
    if let Some(project) = &project {
        if let Some(warning) = sim_rust_warning(project) {
            eprintln!("{warning}");
        }
        project.compile_beam("test", &project.child_env("test", None), None)?;
        if let Some(missing) = project.missing_code_paths().first() {
            return Err(format!(
                "configured project.code_paths entry {} is not a directory",
                missing.display()
            )
            .into());
        }
        pa.extend(project.ebin_dirs("test"));
        scenarios.clone_from(&project.config().test_sim);
    }
    pa.extend(args.pa.iter().cloned());

    if args.module.is_some() || args.replay.is_some() || scenarios.is_empty() {
        let options = sim_options(args, None, pa, args.out_reproducer.clone());
        return Ok(crate::test_sim_cmd::run_sim(&options));
    }
    let many = scenarios.len() > 1;
    let mut failed = false;
    for (ordinal, scenario) in (1..).zip(&scenarios) {
        let function = scenario.function.as_deref().unwrap_or("sim_entry");
        let reproducer = if many {
            Some(scenario_reproducer_path(
                args.out_reproducer.as_deref(),
                ordinal,
                &scenario.module,
                function,
            ))
        } else {
            args.out_reproducer.clone()
        };
        let options = sim_options(args, Some(scenario), pa.clone(), reproducer);
        eprintln!("dreamvm test --sim: {}:{function}", scenario.module);
        failed |= crate::test_sim_cmd::run_sim(&options) != ExitCode::SUCCESS;
    }
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

/// CLI flags first, then the scenario's values, then the built-in defaults.
fn sim_options(
    args: &TestArgs,
    scenario: Option<&TestSimScenarioSpec>,
    pa: Vec<PathBuf>,
    out_reproducer: Option<PathBuf>,
) -> SimOptions {
    let defaults = SimOptions::default();
    let saturating = |value: u64| usize::try_from(value).unwrap_or(usize::MAX);
    SimOptions {
        seeds: args
            .seeds
            .or_else(|| scenario.and_then(|s| s.seeds).map(saturating))
            .unwrap_or(defaults.seeds),
        seed: args.seed.unwrap_or(defaults.seed),
        nodes: args
            .nodes
            .or_else(|| scenario.and_then(|s| s.nodes))
            .unwrap_or(defaults.nodes),
        schedulers: args
            .schedulers
            .or_else(|| scenario.and_then(|s| s.schedulers))
            .unwrap_or(defaults.schedulers),
        chaos: args
            .chaos
            .clone()
            .or_else(|| scenario.and_then(|s| s.chaos.clone()))
            .unwrap_or(defaults.chaos),
        shrink: defaults.shrink,
        out_reproducer,
        replay: args.replay.clone(),
        pa,
        module: args
            .module
            .clone()
            .or_else(|| scenario.map(|s| s.module.clone())),
        function: args
            .function
            .clone()
            .or_else(|| scenario.and_then(|s| s.function.clone()))
            .unwrap_or(defaults.function),
        max_turns: args
            .max_turns
            .or_else(|| scenario.and_then(|s| s.max_turns).map(saturating))
            .unwrap_or(defaults.max_turns),
        json: args.json,
    }
}

/// `<module>_<function>_<n>.sim.cbor` for the `n`th `[[test.sim]]` scenario,
/// or `<stem>_<module>_<function>_<n>.sim.cbor` beside `--out-reproducer`.
/// The ordinal keeps two scenarios with the same entry apart.
fn scenario_reproducer_path(
    base: Option<&Path>,
    ordinal: usize,
    module: &str,
    function: &str,
) -> PathBuf {
    let Some(base) = base else {
        return PathBuf::from(format!("{module}_{function}_{ordinal}.sim.cbor"));
    };
    let name = base
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("sim");
    let stem = name
        .strip_suffix(".sim.cbor")
        .or_else(|| name.rsplit_once('.').map(|(stem, _)| stem))
        .unwrap_or(name);
    base.with_file_name(format!("{stem}_{module}_{function}_{ordinal}.sim.cbor"))
}

// ---------------------------------------------------------------------------
// BEAM and Rust suites
// ---------------------------------------------------------------------------

fn run_suites(args: &TestArgs) -> Result<ExitCode, TestError> {
    let Some(project) = discover(args)? else {
        return run_without_project(args);
    };
    let beam_projects = project.beam_projects();
    let rust_manifest = project.rust_manifest();
    let run_beam = !args.rust && !beam_projects.is_empty();
    let run_rust = !args.beam && rust_manifest.is_some();
    if !run_beam && !run_rust {
        return Err(TestError::Usage(format!(
            "{} configures no {} test suite; set `[project] beam` or `[rust] manifest`",
            project.manifest_path.display(),
            if args.rust {
                "Rust"
            } else if args.beam {
                "BEAM"
            } else {
                "BEAM or Rust"
            }
        )));
    }
    if run_beam && run_rust && !args.runner_args.is_empty() {
        return Err(TestError::Usage(
            "arguments after `--` go to one test runner; pass `--rust` or `--beam` to choose it"
                .to_owned(),
        ));
    }

    let native = if run_beam {
        project.prepare_native("test", &mix_test_task(&args.filters, &args.runner_args))?
    } else {
        NativePrep::default()
    };
    let envs = project.child_env("test", Some(&native));
    project.compile_beam("test", &envs, Some(&native))?;

    if run_beam {
        for beam in &beam_projects {
            let code = run_beam_suite(beam, &envs, &native, &args.filters, &args.runner_args)?;
            if code != 0 {
                return Ok(exit_code(code));
            }
        }
    }
    if run_rust && let Some(manifest) = rust_manifest {
        let code = run_cargo_test(&manifest, &envs, &args.filters, &args.runner_args)?;
        return Ok(exit_code(code));
    }
    Ok(ExitCode::SUCCESS)
}

/// The Mix task of an ExUnit suite, with its arguments.
fn mix_test_task(filters: &[String], runner_args: &[String]) -> Vec<String> {
    [&["test".to_owned()], filters, runner_args].concat()
}

fn run_beam_suite(
    project: &BeamProject,
    envs: &[(String, OsString)],
    native: &NativePrep,
    filters: &[String],
    runner_args: &[String],
) -> Result<i32, String> {
    match project.kind {
        BeamProjectKind::Mix => {
            if !project.dir.join("test").is_dir() {
                eprintln!(
                    "dreamvm test: {} has no test/ directory; skipping ExUnit",
                    project.dir.display()
                );
                return Ok(0);
            }
            let build = MixBuild::new("test").with_process_build_path();
            let tool = project.tool.as_deref();
            let mut command =
                crate::project::mix_command(&project.dir, tool, &build, envs, Some(native))?;
            command.args(mix_test_task(filters, runner_args));
            crate::project::run_child(command, "`mix test`")
        }
        BeamProjectKind::Gleam => {
            let mut gleam_args = vec!["test"];
            if !filters.is_empty() || !runner_args.is_empty() {
                gleam_args.push("--");
                gleam_args.extend(filters.iter().chain(runner_args).map(String::as_str));
            }
            run_tool(project, "gleam", &gleam_args, envs)
        }
        BeamProjectKind::Rebar3 => {
            let modules = (!filters.is_empty()).then(|| format!("--module={}", filters.join(",")));
            let mut eunit = vec!["eunit"];
            eunit.extend(modules.as_deref());
            eunit.extend(runner_args.iter().map(String::as_str));
            let code = run_tool(project, "rebar3", &eunit, envs)?;
            if code != 0 || !has_common_test_suites(&project.dir) {
                return Ok(code);
            }
            let mut ct = vec!["ct"];
            ct.extend(runner_args.iter().map(String::as_str));
            run_tool(project, "rebar3", &ct, envs)
        }
    }
}

fn has_common_test_suites(dir: &Path) -> bool {
    std::fs::read_dir(dir.join("test")).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with("_SUITE.erl"))
        })
    })
}

fn run_tool(
    project: &BeamProject,
    tool: &str,
    args: &[&str],
    envs: &[(String, OsString)],
) -> Result<i32, String> {
    let program = match &project.tool {
        Some(tool) => tool.clone(),
        None => crate::project::find_on_path(tool).ok_or_else(|| {
            format!("`{tool}` was not found on PATH; install it (for example with `mise install`)")
        })?,
    };
    let label = format!("`{tool} {}`", args.join(" "));
    crate::project::run_with_beam_shims(
        &program,
        args,
        &project.dir,
        envs,
        Stdio::inherit(),
        &label,
    )
}

/// `cargo test` takes one positional filter; more filters go after `--`.
fn cargo_test_args(filters: &[String], runner_args: &[String]) -> Vec<String> {
    let mut args = Vec::new();
    let (before, after): (&[String], &[String]) = match filters {
        [one] => (std::slice::from_ref(one), &[]),
        _ => (&[], filters),
    };
    args.extend(before.iter().cloned());
    if !after.is_empty() || !runner_args.is_empty() {
        args.push("--".to_owned());
        args.extend(after.iter().cloned());
        args.extend(runner_args.iter().cloned());
    }
    args
}

/// Runs `cargo test` from the manifest's directory, so Cargo reads the
/// `.cargo/config.toml` files that a plain `cargo test` there would.
fn run_cargo_test(
    manifest: &Path,
    envs: &[(String, OsString)],
    filters: &[String],
    runner_args: &[String],
) -> Result<i32, String> {
    let manifest = std::path::absolute(manifest)
        .map_err(|error| format!("cannot resolve {}: {error}", manifest.display()))?;
    let dir = manifest.parent().unwrap_or(Path::new("/"));
    let mut cargo = Command::new("cargo");
    cargo
        .args(["test", "--manifest-path"])
        .arg(&manifest)
        .args(cargo_test_args(filters, runner_args))
        .current_dir(dir);
    crate::project::apply_child_env(&mut cargo, envs);
    crate::project::run_child(cargo, "`cargo test`")
}

/// Outside a project: the build file in the current directory picks the runner.
fn run_without_project(args: &TestArgs) -> Result<ExitCode, TestError> {
    let cwd = std::env::current_dir()
        .map_err(|error| format!("cannot read the current directory: {error}"))?;
    let detected = [
        ("mix.exs", BeamProjectKind::Mix),
        ("gleam.toml", BeamProjectKind::Gleam),
        ("rebar.config", BeamProjectKind::Rebar3),
    ]
    .into_iter()
    .find(|(file, _)| cwd.join(file).is_file());
    if let Some((_, kind)) = detected {
        let project = BeamProject {
            kind,
            dir: cwd,
            tool: None,
        };
        let task = mix_test_task(&args.filters, &args.runner_args);
        let native = project.prepare_native("test", &task)?;
        let envs: Vec<_> = native
            .preload_list()?
            .map(|list| (crate::project::PRELOAD_CDYLIBS_ENV.to_owned(), list))
            .into_iter()
            .collect();
        return Ok(exit_code(run_beam_suite(
            &project,
            &envs,
            &native,
            &args.filters,
            &args.runner_args,
        )?));
    }
    if cwd.join("Cargo.toml").is_file() {
        let manifest = cwd.join("Cargo.toml");
        return Ok(exit_code(run_cargo_test(
            &manifest,
            &[],
            &args.filters,
            &args.runner_args,
        )?));
    }
    Err(TestError::Usage(
        "no `dreamvm.toml`, `mix.exs`, `gleam.toml`, `rebar.config`, or `Cargo.toml` found here; \
         run `dreamvm init` to configure a project, or `dreamvm test --sim` for a simulation"
            .to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sim_warns_about_rust_crates_even_in_mixed_projects() {
        let dir = tempfile::tempdir().expect("project directory");
        let native_dir = dir.path().join("native");
        std::fs::create_dir_all(&native_dir).expect("create native dir");
        std::fs::write(
            native_dir.join("Cargo.toml"),
            "[package]\nname = \"sim_probe_native\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .expect("write native manifest");
        let manifest = dir.path().join("dreamvm.toml");
        for (project, rust, has_beam, should_warn) in [
            ("", "", false, false),
            (
                "",
                "[rust]\nmanifest = \"native/Cargo.toml\"\n",
                false,
                true,
            ),
            ("code_paths = [\"ebin\"]\n", "", true, false),
            (
                "code_paths = [\"ebin\"]\n",
                "[rust]\nmanifest = \"native/Cargo.toml\"\n",
                true,
                true,
            ),
        ] {
            std::fs::write(
                &manifest,
                format!("[project]\nname = \"sim_probe\"\n{project}{rust}"),
            )
            .expect("write project manifest");
            let project = Project::discover_with(dir.path(), SubcommandKind::Test, false, |_| None)
                .expect("valid manifest")
                .expect("project found");
            assert_eq!(project.has_beam_code(), has_beam);
            assert_eq!(
                sim_rust_warning(&project)
                    .is_some_and(|warning| warning.contains("does not load [rust] crates")),
                should_warn
            );
        }
    }

    #[test]
    fn cargo_filters_follow_the_libtest_contract() {
        let s = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(cargo_test_args(&s(&["one"]), &[]), s(&["one"]));
        assert_eq!(
            cargo_test_args(&s(&["a", "b"]), &s(&["--nocapture"])),
            s(&["--", "a", "b", "--nocapture"])
        );
        assert_eq!(
            cargo_test_args(&s(&["one"]), &s(&["--exact"])),
            s(&["one", "--", "--exact"])
        );
        assert!(cargo_test_args(&[], &[]).is_empty());
    }

    #[test]
    fn scenario_reproducers_never_collide() {
        assert_eq!(
            scenario_reproducer_path(None, 1, "m", "f"),
            PathBuf::from("m_f_1.sim.cbor")
        );
        assert_ne!(
            scenario_reproducer_path(None, 1, "m", "f"),
            scenario_reproducer_path(None, 2, "m", "f"),
        );
        assert_eq!(
            scenario_reproducer_path(Some(Path::new("out/fail.sim.cbor")), 2, "m", "f"),
            PathBuf::from("out/fail_m_f_2.sim.cbor")
        );
    }

    #[test]
    fn cli_flags_override_scenario_values() {
        use clap::Parser as _;
        #[derive(clap::Parser)]
        struct Wrapper {
            #[command(flatten)]
            args: TestArgs,
        }
        let wrapper = Wrapper::parse_from(["test", "--sim", "--seeds", "7"]);
        let scenario = TestSimScenarioSpec {
            module: "m".to_owned(),
            function: Some("go".to_owned()),
            seeds: Some(50),
            nodes: Some(5),
            schedulers: None,
            max_turns: Some(10),
            chaos: Some("net".to_owned()),
        };
        let options = sim_options(&wrapper.args, Some(&scenario), Vec::new(), None);
        assert_eq!(options.seeds, 7);
        assert_eq!(options.nodes, 5);
        assert_eq!(options.schedulers, 2);
        assert_eq!(options.max_turns, 10);
        assert_eq!(options.chaos, "net");
        assert_eq!(options.module.as_deref(), Some("m"));
        assert_eq!(options.function, "go");
    }
}
