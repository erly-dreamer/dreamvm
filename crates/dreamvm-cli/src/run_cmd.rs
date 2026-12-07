//! `dreamvm run`: run the current project, or call one BEAM function.
//!
//! With no positional arguments the command finds `dreamvm.toml`, prepares
//! the project (compiling BEAM subprojects and loading `[rust]` leaf crates),
//! and starts it, forwarding arguments after `--`. Positional arguments call a
//! single function through the runner's `run` command.

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

use dreamvm_host_runtime::config::unified::{
    BeamProjectKind, MixBuild, SubcommandKind, discover_project_root,
};
use dreamvm_runner::{ProjectEntry, RunArgs, RunInvocation, RuntimeBundleProvider};

use crate::EXIT_USAGE;
use crate::project::{BeamProject, CargoBinary, NativePrep, Project, ProjectShape};

/// Execute `dreamvm run`.
pub(crate) fn run(args: RunArgs, provider: &mut RuntimeBundleProvider) -> ExitCode {
    match args.invocation() {
        RunInvocation::Project => match run_project(&args) {
            Ok(code) => code,
            Err(message) => {
                eprintln!("dreamvm run: {message}");
                ExitCode::from(EXIT_USAGE)
            }
        },
        RunInvocation::Unrecognized { lone_argument } => {
            let in_project = std::env::current_dir()
                .ok()
                .and_then(|cwd| discover_project_root(&cwd).ok().flatten())
                .is_some();
            dreamvm_runner::run_cmd::report_unrecognized("dreamvm", lone_argument, in_project);
            ExitCode::from(EXIT_USAGE)
        }
        RunInvocation::Call { .. } => dreamvm_runner::dispatch_runner_command(
            dreamvm_runner::RunnerCommand::Run(args),
            provider,
        ),
    }
}

fn exit_code(code: i32) -> ExitCode {
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

fn run_project(args: &RunArgs) -> Result<ExitCode, String> {
    args.validate_overrides()?;
    let profile = args.effective_profile();
    let Some(project) = Project::discover(
        args.manifest.as_deref(),
        args.config.as_deref(),
        profile.as_deref(),
        false,
        SubcommandKind::Run,
    )?
    else {
        eprintln!(
            "error: no `dreamvm.toml` found in this directory or any parent directory\n\
             hint: run `dreamvm init` to configure this project, or call a single module:\n\
             \x20     dreamvm run <module.beam> <module:function/arity> [terms...]"
        );
        return Ok(ExitCode::from(EXIT_USAGE));
    };
    let mix_env = MixBuild::for_profile(project.profile()).env;
    let mix_env = mix_env.as_str();
    // The launched program reads the same settings the flags select.
    let mut overrides = vec![("MIX_ENV".to_owned(), OsString::from(mix_env))];
    if let Some(level) = &args.log_level {
        overrides.push(("DREAMVM_LOG_LEVEL".to_owned(), OsString::from(level)));
    }
    if let Some(policy) = &args.slice_reductions {
        overrides.push((
            "DREAMVM_SLICE_REDUCTIONS".to_owned(),
            OsString::from(policy),
        ));
    }
    match project.shape() {
        ProjectShape::RustBinary(binary) => {
            let mut envs = project.child_env(mix_env, None);
            envs.extend(overrides);
            project.compile_beam(mix_env, &envs, None)?;
            run_cargo_binary(
                &project,
                &binary,
                args.release || mix_env == "prod",
                &envs,
                &args.app_args,
            )
        }
        ProjectShape::Beam => {
            let native = project.prepare_native()?;
            let mut envs = project.child_env(mix_env, Some(&native));
            envs.extend(overrides);
            project.compile_beam(mix_env, &envs, Some(&native))?;
            run_beam_project(&project, &native, &envs, &args.app_args)
        }
        ProjectShape::RustLibrary(manifest) => {
            eprintln!(
                "error: {} is a Rust library with no binary target, so there is nothing to run\n\
                 hint: run its tests with `dreamvm test`, or add a binary (`src/main.rs`) and \
                 select it with `[rust] bin` in dreamvm.toml",
                manifest.display()
            );
            Ok(ExitCode::from(EXIT_USAGE))
        }
        ProjectShape::Empty => {
            eprintln!(
                "error: {} configures no Rust binary and no BEAM code to run\n\
                 hint: set `[project] beam`, `[project] entry`, or `[rust] manifest`",
                project.manifest_path.display()
            );
            Ok(ExitCode::from(EXIT_USAGE))
        }
    }
}

fn run_cargo_binary(
    project: &Project,
    binary: &CargoBinary,
    release: bool,
    envs: &[(String, OsString)],
    app_args: &[String],
) -> Result<ExitCode, String> {
    let mut cargo = Command::new("cargo");
    cargo
        .arg("run")
        .arg("--manifest-path")
        .arg(&binary.manifest);
    if let Some(package) = &binary.package {
        cargo.args(["--package", package]);
    }
    cargo.args(["--bin", &binary.bin]);
    if release {
        cargo.arg("--release");
    }
    cargo.arg("--").args(app_args);
    cargo.current_dir(&project.dir);
    crate::project::apply_child_env(&mut cargo, envs);
    crate::project::run_child(cargo, "`cargo run`").map(exit_code)
}

fn run_beam_project(
    project: &Project,
    native: &NativePrep,
    envs: &[(String, OsString)],
    app_args: &[String],
) -> Result<ExitCode, String> {
    let eff = project.config();
    let entry = eff
        .project_entry
        .as_deref()
        .map(dreamvm_runner::parse_project_entry)
        .transpose()?;
    let primary = project.beam_projects().into_iter().next();
    let mix_dir = primary
        .as_ref()
        .filter(|p| p.kind == BeamProjectKind::Mix)
        .map(|p| p.dir.clone());
    let mix_envs = [envs, native.mix_env().as_slice()].concat();
    let build = MixBuild::for_profile(project.profile());
    let mix = |dir: &Path| crate::project::mix_command(dir, None, &build, &mix_envs);

    let mut command = match (entry, &mix_dir) {
        (Some(ProjectEntry::Mix(task)), _) => {
            let dir = mix_dir.clone().unwrap_or_else(|| project.dir.clone());
            let mut command = mix(&dir)?;
            command.args(&task);
            forward_to_mix_task(&mut command, &task, app_args);
            command
        }
        (
            Some(ProjectEntry::Call {
                module,
                function,
                arity,
            }),
            Some(dir),
        ) => {
            let mut code = String::new();
            for app in &eff.start_apps {
                code.push_str(&format!(
                    "{{:ok, _}} = Application.ensure_all_started({}); ",
                    elixir_atom(app)
                ));
            }
            // Elixir entries take binaries (`System.argv/0`); Erlang entries
            // take charlists (`init:get_plain_arguments/0`).
            let call_args = match arity {
                0 => "[]",
                _ if module.starts_with("Elixir.") => "[System.argv()]",
                _ => "[Enum.map(System.argv(), &String.to_charlist/1)]",
            };
            code.push_str(&format!(
                "apply({}, {}, {call_args})",
                elixir_atom(&module),
                elixir_atom(&function)
            ));
            let mut command = mix(dir)?;
            let task = ["run".to_owned(), "-e".to_owned(), code];
            command.args(&task);
            forward_to_mix_task(&mut command, &task, app_args);
            command
        }
        (
            Some(ProjectEntry::Call {
                module,
                function,
                arity,
            }),
            None,
        ) => erl_command(
            project,
            native,
            envs,
            Some((&module, &function, arity)),
            app_args,
        )?,
        (None, Some(dir)) => {
            let mut command = mix(dir)?;
            let task: Vec<String> = default_mix_task(dir)
                .into_iter()
                .map(str::to_owned)
                .collect();
            command.args(&task);
            forward_to_mix_task(&mut command, &task, app_args);
            command
        }
        (None, None)
            if primary
                .as_ref()
                .is_some_and(|p| p.kind == BeamProjectKind::Gleam) =>
        {
            return run_gleam(primary.as_ref().expect("checked above"), envs, app_args);
        }
        (None, None) if !eff.start_apps.is_empty() => {
            erl_command(project, native, envs, None, app_args)?
        }
        (None, None) => {
            eprintln!(
                "error: {} has no entry point to run\n\
                 hint: set `[project] entry = \"module:function/0\"` or `[project] start_apps`",
                project.manifest_path.display()
            );
            return Ok(ExitCode::from(EXIT_USAGE));
        }
    };
    command.stdin(std::process::Stdio::inherit());
    crate::project::run_child(command, "the project").map(exit_code)
}

/// Append forwarded arguments to a Mix task. While `mix run` is still parsing
/// its own options, a `--` first ends them so the arguments reach
/// `System.argv/0` verbatim; after a script path or an explicit `--` they
/// already do. Other tasks parse their arguments themselves.
fn forward_to_mix_task(command: &mut Command, task: &[String], app_args: &[String]) {
    if !app_args.is_empty() && mix_run_parses_options_after(task) {
        command.arg("--");
    }
    command.args(app_args);
}

/// Whether `mix <task>` would still read the next argument as one of
/// `mix run`'s own options (pinned Mix `run.ex`: `OptionParser.parse_head!/2`
/// stops at the first positional argument or `--`).
fn mix_run_parses_options_after(task: &[String]) -> bool {
    const TAKES_VALUE: &[&str] = &[
        "-e",
        "--eval",
        "-r",
        "--require",
        "-c",
        "--config",
        "--parallel-require",
    ];
    let Some(("run", options)) = task.split_first().map(|(name, rest)| (name.as_str(), rest))
    else {
        return false;
    };
    let mut options = options.iter();
    while let Some(arg) = options.next() {
        if arg == "--" || !arg.starts_with('-') {
            return false;
        }
        if TAKES_VALUE.contains(&arg.as_str()) {
            options.next();
        }
    }
    true
}

fn erl_command(
    project: &Project,
    native: &NativePrep,
    envs: &[(String, OsString)],
    call: Option<(&str, &str, u32)>,
    app_args: &[String],
) -> Result<Command, String> {
    let mix_env = MixBuild::for_profile(project.profile()).env;
    let mut code_dirs = project.ebin_dirs(&mix_env);
    code_dirs.extend(native.companion_ebin.iter().cloned());
    let flags = dreamvm_runner::entry_erl_flags(
        call,
        &project.config().start_apps,
        &code_dirs,
        &[],
        app_args,
    );
    let mut command = crate::project::self_command(&project.dir, envs)?;
    command.arg("erl").args(flags);
    Ok(command)
}

fn run_gleam(
    project: &BeamProject,
    envs: &[(String, OsString)],
    app_args: &[String],
) -> Result<ExitCode, String> {
    let program = match &project.tool {
        Some(tool) => tool.clone(),
        None => crate::project::find_on_path("gleam").ok_or_else(|| {
            "`gleam` was not found on PATH; install it (for example with `mise install`)".to_owned()
        })?,
    };
    let mut gleam_args = vec!["run"];
    gleam_args.extend(app_args.iter().map(String::as_str));
    crate::project::run_with_beam_shims(
        &program,
        &gleam_args,
        &project.dir,
        envs,
        Stdio::inherit(),
        "`gleam run`",
    )
    .map(exit_code)
}

/// `phx.server` for Phoenix, `run --no-halt` for an application with a
/// `mod:` callback, and `run` otherwise.
fn default_mix_task(dir: &Path) -> Vec<&'static str> {
    let mix_exs = std::fs::read_to_string(dir.join("mix.exs")).unwrap_or_default();
    if crate::dev_cmd::mix_project_is_phoenix(dir) {
        vec!["phx.server"]
    } else if mix_exs.contains("mod:") {
        vec!["run", "--no-halt"]
    } else {
        vec!["run"]
    }
}

/// An Elixir atom literal, quoted only when Elixir requires it (Elixir warns
/// about quotes around letters, digits, and underscores with an optional
/// trailing `!` or `?`).
fn elixir_atom(name: &str) -> String {
    let body = name.strip_suffix(['!', '?']).unwrap_or(name);
    let plain = body
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && body.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if plain {
        return format!(":{name}");
    }
    let escaped: String = name
        .chars()
        .flat_map(|c| match c {
            '"' | '\\' => vec!['\\', c],
            _ => vec![c],
        })
        .collect();
    format!(":\"{escaped}\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elixir_atoms_are_quoted_only_when_required() {
        assert_eq!(elixir_atom("run"), ":run");
        assert_eq!(elixir_atom("verify!"), ":verify!");
        assert_eq!(elixir_atom("ready?"), ":ready?");
        assert_eq!(elixir_atom("_private"), ":_private");
        assert_eq!(elixir_atom("Elixir.App"), ":\"Elixir.App\"");
        assert_eq!(elixir_atom("a-b"), ":\"a-b\"");
        assert_eq!(elixir_atom("a?b"), ":\"a?b\"");
        assert_eq!(elixir_atom("1st"), ":\"1st\"");
        assert_eq!(elixir_atom("a\"b"), ":\"a\\\"b\"");
    }

    #[test]
    fn the_separator_is_added_only_while_mix_run_parses_options() {
        let task = |args: &[&str]| args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
        assert!(mix_run_parses_options_after(&task(&["run", "--no-halt"])));
        assert!(mix_run_parses_options_after(&task(&[
            "run",
            "-e",
            "IO.puts(1)"
        ])));
        assert!(!mix_run_parses_options_after(&task(&["run", "script.exs"])));
        assert!(!mix_run_parses_options_after(&task(&[
            "run",
            "--no-halt",
            "--"
        ])));
        assert!(!mix_run_parses_options_after(&task(&["phx.server"])));
    }

    #[test]
    fn mix_task_follows_the_project_kind() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("mix.exs"), "deps: [{:phoenix, \"~> 1.7\"}]").unwrap();
        assert_eq!(default_mix_task(tmp.path()), ["phx.server"]);
        std::fs::write(tmp.path().join("mix.exs"), "[mod: {App, []}]").unwrap();
        assert_eq!(default_mix_task(tmp.path()), ["run", "--no-halt"]);
        std::fs::write(tmp.path().join("mix.exs"), "[]").unwrap();
        assert_eq!(default_mix_task(tmp.path()), ["run"]);
    }
}
