//! `run`: start the packaged application, or call one exported BEAM function.
//!
//! One argument grammar serves both the workstation CLI and assembled
//! executables:
//!
//! - no positional arguments starts the project (the workstation CLI) or the
//!   packaged application (an assembled executable); arguments after `--` are
//!   forwarded to it verbatim;
//! - `<module:function/arity> [terms...]` calls a function in a module found
//!   on the code path;
//! - `<file.beam> <module:function/arity> [terms...]` loads one `.beam` file
//!   and calls a function in it.
//!
//! An assembled executable runs the `[project] entry` and `start_apps` that
//! `dreamvm build` embedded with [`register_project_entry`], falling back to
//! a `dreamvm.toml` in the current directory.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::OnceLock;

use crate::{EXIT_USAGE, RunCodeSources, RuntimeBundleProvider, daemon_cmd};

/// Arguments for `run`.
#[derive(clap::Args, Debug, Clone, Default)]
#[command(after_help = "\
Examples:
  run                              Run the project (or packaged application)
  run -- --port 4000               Forward arguments to the project
  run factorial:fact/1 20          Call a function in a module on the code path
  run factorial.beam factorial:fact/1 20
                                   Load one .beam file and call a function in it")]
pub struct RunArgs {
    /// Path to a project `dreamvm.toml` manifest (Rung 7 base file).
    #[arg(
        long = "manifest",
        visible_alias = "manifest-path",
        value_name = "FILE"
    )]
    pub manifest: Option<PathBuf>,
    /// Path to an operator runtime configuration overlay (Rung 3; overrides `DREAMVM_CONFIG`).
    #[arg(long = "config", value_name = "FILE")]
    pub config: Option<PathBuf>,
    /// Active profile in `dreamvm.toml` (`[profiles.<NAME>]`; overrides `DREAMVM_PROFILE`).
    #[arg(long = "profile", value_name = "NAME")]
    pub profile: Option<String>,
    /// Build and run in release mode (selects the `prod` profile unless `--profile` is set).
    #[arg(long = "release")]
    pub release: bool,
    /// Override the primary log level (`emergency`..`debug`, or `none`/`all`).
    #[arg(long = "log-level", value_name = "LEVEL")]
    pub log_level: Option<String>,
    /// Scheduler preemption slice reduction budget (`>= 1` or `"cooperative"`).
    #[arg(long = "slice-reductions", value_name = "N|cooperative")]
    pub slice_reductions: Option<String>,
    /// Prepend a directory to the code search path (highest precedence).
    #[arg(long = "pa", value_name = "DIR")]
    pub pa: Vec<PathBuf>,
    /// Append a directory to the code search path (lowest precedence).
    #[arg(long = "pz", value_name = "DIR")]
    pub pz: Vec<PathBuf>,
    /// `<module:function/arity> [terms...]`, or `<file.beam> <module:function/arity> [terms...]`.
    #[arg(value_name = "TARGET_OR_MFA", allow_negative_numbers = true)]
    pub positionals: Vec<String>,
    /// Arguments after `--`: forwarded to the project, or appended to the call's terms.
    #[arg(last = true, allow_hyphen_values = true, value_name = "APP_ARGS")]
    pub app_args: Vec<String>,
}

/// How a `run` command line is interpreted.
#[derive(Debug, PartialEq, Eq)]
pub enum RunInvocation<'a> {
    /// No positional arguments: run the project or packaged application.
    Project,
    /// Call one exported function.
    Call {
        /// The `.beam` file (or module name) to load, or `None` to find the
        /// MFA's module on the code path.
        target: Option<&'a str>,
        /// `module:function/arity`.
        mfa: &'a str,
        /// Erlang term arguments, in call order.
        terms: Vec<&'a str>,
    },
    /// The positional arguments match neither call form.
    Unrecognized {
        /// The single non-`.beam` positional argument, when that is all there is.
        lone_argument: Option<&'a str>,
    },
}

impl RunArgs {
    /// Classify the positional arguments, checking the `module:function/arity`
    /// shorthand before the `<file.beam> <module:function/arity>` form.
    #[must_use]
    pub fn invocation(&self) -> RunInvocation<'_> {
        let positionals = &self.positionals;
        let terms_from = |skip: usize| {
            positionals[skip..]
                .iter()
                .chain(&self.app_args)
                .map(String::as_str)
                .collect()
        };
        match positionals.as_slice() {
            [] => RunInvocation::Project,
            [first, ..] if crate::parse_mfa(first).is_ok() => RunInvocation::Call {
                target: None,
                mfa: first,
                terms: terms_from(1),
            },
            [first, second, ..] if crate::parse_mfa(second).is_ok() => RunInvocation::Call {
                target: Some(first),
                mfa: second,
                terms: terms_from(2),
            },
            [only] if !only.ends_with(".beam") => RunInvocation::Unrecognized {
                lone_argument: Some(only),
            },
            _ => RunInvocation::Unrecognized {
                lone_argument: None,
            },
        }
    }

    /// The explicit profile, or `prod` when `--release` is set.
    #[must_use]
    pub fn effective_profile(&self) -> Option<String> {
        self.profile
            .clone()
            .or_else(|| self.release.then(|| "prod".to_owned()))
    }
}

/// Print the error for a `run` argument list that matches neither call form.
///
/// `in_project` selects the hint for a project directory, where a lone
/// argument most likely belongs after `--`.
pub fn report_unrecognized(program: &str, lone_argument: Option<&str>, in_project: bool) {
    match lone_argument {
        Some(arg) if in_project => eprintln!(
            "error: unexpected argument `{arg}` before `--`; to pass arguments to your \
             project, run: {program} run -- {arg}"
        ),
        _ => eprintln!(
            "error: invalid MFA invocation (expected: {program} run \
             <module:function/arity> [terms...] or {program} run <module.beam> \
             <module:function/arity> [terms...])"
        ),
    }
}

/// `[project] entry` and `start_apps` embedded in an assembled executable.
#[derive(Clone, Copy, Debug)]
pub struct EmbeddedProjectEntry {
    /// `[project] entry` (`module:function/arity`), if configured.
    pub entry: Option<&'static str>,
    /// `[project] start_apps`, started in order before `entry` runs.
    pub start_apps: &'static [&'static str],
}

static EMBEDDED_PROJECT_ENTRY: OnceLock<EmbeddedProjectEntry> = OnceLock::new();

/// Record the project entry `dreamvm build` embedded into this executable.
///
/// `run` with no positional arguments starts these applications and calls
/// the entry function.
pub fn register_project_entry(entry: EmbeddedProjectEntry) {
    let _ = EMBEDDED_PROJECT_ENTRY.set(entry);
}

/// A parsed `[project] entry`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectEntry {
    /// `module:function/arity`, with arity 0 or 1.
    Call {
        /// Module name.
        module: String,
        /// Function name.
        function: String,
        /// 0 (call with no arguments) or 1 (call with the forwarded arguments
        /// as a list of strings).
        arity: u32,
    },
    /// `mix <task> [args...]`.
    Mix(Vec<String>),
}

/// Parse a `[project] entry` value.
///
/// # Errors
///
/// Returns a message naming the accepted forms when `entry` is neither
/// `mix <task>` nor a `module:function/arity` with arity 0 or 1.
pub fn parse_project_entry(entry: &str) -> Result<ProjectEntry, String> {
    let trimmed = entry.trim();
    if let Some(rest) = trimmed.strip_prefix("mix ") {
        return Ok(ProjectEntry::Mix(
            rest.split_whitespace().map(str::to_owned).collect(),
        ));
    }
    let (module, function, arity) =
        crate::parse_mfa(trimmed).map_err(|error| format!("[project] entry {entry:?}: {error}"))?;
    if arity > 1 {
        return Err(format!(
            "[project] entry {entry:?}: the entry function takes no arguments or one list of \
             string arguments (arity 0 or 1), not {arity}"
        ));
    }
    Ok(ProjectEntry::Call {
        module,
        function,
        arity,
    })
}

fn quote_atom(name: &str) -> String {
    let mut quoted = String::with_capacity(name.len() + 2);
    quoted.push('\'');
    for c in name.chars() {
        if matches!(c, '\'' | '\\') {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted.push('\'');
    quoted
}

impl RunArgs {
    /// Check `--log-level` and `--slice-reductions` before anything starts.
    ///
    /// # Errors
    ///
    /// Returns a message naming the flag and the accepted values.
    pub fn validate_overrides(&self) -> Result<(), String> {
        if let Some(level) = &self.log_level
            && dreamvm_host_runtime::logging::Threshold::from_atom_name(level).is_none()
        {
            return Err(format!(
                "--log-level {level:?}: expected emergency, alert, critical, error, warning, \
                 notice, info, debug, all, or none"
            ));
        }
        if let Some(policy) = &self.slice_reductions {
            dreamvm_host_runtime::config::SlicePolicyConfig::parse(policy)
                .map_err(|error| format!("--slice-reductions: {error}"))?;
        }
        Ok(())
    }
}

/// The arity-1 entry argument in the entry language's own convention:
/// binaries for an Elixir module (as `System.argv/0`), charlists for an
/// Erlang module (as `init:get_plain_arguments/0`).
fn plain_arguments_expr(module: &str) -> &'static str {
    if module.starts_with("Elixir.") {
        "[unicode:characters_to_binary(A) || A <- init:get_plain_arguments()]"
    } else {
        "init:get_plain_arguments()"
    }
}

/// `erl` flags that start `start_apps` in order and then call `entry`.
///
/// A call halts the node with status 0 when the function returns and 1 when
/// it raises. Without an entry the node keeps running after the applications
/// start. `app_args` become the plain arguments (`init:get_plain_arguments/0`)
/// and the argument of an arity-1 entry: binaries for an Elixir module,
/// charlists for an Erlang module.
#[must_use]
pub fn entry_erl_flags(
    entry: Option<(&str, &str, u32)>,
    start_apps: &[String],
    pa_dirs: &[PathBuf],
    pz_dirs: &[PathBuf],
    app_args: &[String],
) -> Vec<String> {
    let mut flags = vec!["-noshell".to_owned()];
    for dir in pa_dirs {
        flags.push("-pa".to_owned());
        flags.push(dir.display().to_string());
    }
    for dir in pz_dirs {
        flags.push("-pz".to_owned());
        flags.push(dir.display().to_string());
    }
    let mut body = String::new();
    for app in start_apps {
        body.push_str(&format!(
            "{{ok, _}} = application:ensure_all_started({}), ",
            quote_atom(app)
        ));
    }
    let on_error = "catch Class:Reason:Stack -> \
         io:format(standard_error, \"error: ~p:~p~n  ~p~n\", [Class, Reason, Stack]), \
         erlang:halt(1) end.";
    let eval = match entry {
        Some((module, function, arity)) => {
            let args = if arity == 1 {
                plain_arguments_expr(module)
            } else {
                ""
            };
            format!(
                "try {body}{}:{}({args}) of _ -> erlang:halt(0) {on_error}",
                quote_atom(module),
                quote_atom(function)
            )
        }
        None => format!("try {body}ok of ok -> ok {on_error}"),
    };
    flags.push("-eval".to_owned());
    flags.push(eval);
    if !app_args.is_empty() {
        flags.push("-extra".to_owned());
        flags.extend(app_args.iter().cloned());
    }
    flags
}

fn program_name() -> String {
    std::env::args_os()
        .next()
        .and_then(|argv0| crate::argv0_basename(&argv0).map(str::to_owned))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "dreamvm".to_owned())
}

pub(crate) fn dispatch(args: RunArgs, provider: &mut RuntimeBundleProvider) -> ExitCode {
    match args.invocation() {
        RunInvocation::Call { target, mfa, terms } => {
            let terms: Vec<String> = terms.into_iter().map(str::to_owned).collect();
            let bundle = match provider.resolve() {
                Ok(bundle) => bundle,
                Err(code) => return code,
            };
            crate::cmd_run(
                target.map(PathBuf::from),
                mfa,
                &terms,
                RunCodeSources {
                    pa: args.pa.clone(),
                    pz: args.pz.clone(),
                    bundle,
                },
                args.manifest.clone(),
                args.config.clone(),
                args.effective_profile(),
                args.log_level.clone(),
                args.slice_reductions.clone(),
            )
        }
        RunInvocation::Project => run_packaged(&args, provider),
        RunInvocation::Unrecognized { lone_argument } => {
            let in_project =
                EMBEDDED_PROJECT_ENTRY.get().is_some() || Path::new("dreamvm.toml").is_file();
            report_unrecognized(&program_name(), lone_argument, in_project);
            ExitCode::from(EXIT_USAGE)
        }
    }
}

fn run_packaged(args: &RunArgs, provider: &mut RuntimeBundleProvider) -> ExitCode {
    if let Err(error) = args.validate_overrides() {
        eprintln!("error: {error}");
        return ExitCode::from(EXIT_USAGE);
    }
    // An explicit manifest or runtime config selects its own entry over the embedded one.
    let embedded = EMBEDDED_PROJECT_ENTRY
        .get()
        .filter(|_| args.manifest.is_none() && args.config.is_none());
    let (entry, start_apps) = match embedded {
        Some(embedded) => (
            embedded.entry.map(str::to_owned),
            embedded
                .start_apps
                .iter()
                .map(|app| (*app).to_owned())
                .collect(),
        ),
        None => {
            let profile = args.effective_profile();
            match daemon_cmd::config::load_unified_for_runtime(
                args.manifest.as_deref(),
                args.config.as_deref(),
                profile.as_deref(),
                dreamvm_host_runtime::config::unified::SubcommandKind::Run,
            ) {
                Ok((_, resolved)) => (
                    resolved.effective.project_entry,
                    resolved.effective.start_apps,
                ),
                Err(error) => {
                    eprintln!("error: {error}");
                    return ExitCode::from(EXIT_USAGE);
                }
            }
        }
    };

    let call = match entry.as_deref().map(parse_project_entry).transpose() {
        Ok(None) => None,
        Ok(Some(ProjectEntry::Call {
            module,
            function,
            arity,
        })) => Some((module, function, arity)),
        Ok(Some(ProjectEntry::Mix(_))) => {
            eprintln!(
                "error: [project] entry {:?} runs a Mix task, which needs the project \
                 sources; set entry to a module:function/arity to run it from this executable",
                entry.unwrap_or_default()
            );
            return ExitCode::from(EXIT_USAGE);
        }
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    if call.is_none() && start_apps.is_empty() {
        let program = program_name();
        eprintln!(
            "error: this executable has no packaged entry point or start_apps\n\
             hint: call one function: {program} run <module:function/arity> [terms...]\n\
             \x20     or load a file:    {program} run <module.beam> <module:function/arity> [terms...]"
        );
        return ExitCode::from(EXIT_USAGE);
    }
    let flags = entry_erl_flags(
        call.as_ref()
            .map(|(module, function, arity)| (module.as_str(), function.as_str(), *arity)),
        &start_apps,
        &args.pa,
        &args.pz,
        &args.app_args,
    );
    let daemon_args = daemon_cmd::DaemonArgs {
        manifest: args.manifest.clone(),
        config: args.config.clone(),
        profile: args.effective_profile(),
        log_level: args.log_level.clone(),
        slice_reductions: args.slice_reductions.clone(),
        erl_flags: flags.into_iter().map(Into::into).collect(),
        ..daemon_cmd::DaemonArgs::default()
    };
    let (daemon_args, launch_state) =
        match daemon_cmd::prepare_erl_tool_daemon_args("erl", daemon_args) {
            Ok(pair) => pair,
            Err(code) => return code,
        };
    let bundle = match provider.resolve() {
        Ok(bundle) => bundle,
        Err(code) => return code,
    };
    daemon_cmd::run_with_bundle_and_launch_state(daemon_args, launch_state, bundle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(positionals: &[&str], app_args: &[&str]) -> RunArgs {
        RunArgs {
            positionals: positionals.iter().map(|s| (*s).to_owned()).collect(),
            app_args: app_args.iter().map(|s| (*s).to_owned()).collect(),
            ..RunArgs::default()
        }
    }

    #[test]
    fn empty_positionals_select_project_mode_even_with_forwarded_arguments() {
        assert_eq!(args(&[], &[]).invocation(), RunInvocation::Project);
        assert_eq!(
            args(&[], &["--port", "4000"]).invocation(),
            RunInvocation::Project
        );
    }

    #[test]
    fn shorthand_is_checked_before_the_file_form() {
        assert_eq!(
            args(&["m:f/1", "-5"], &[]).invocation(),
            RunInvocation::Call {
                target: None,
                mfa: "m:f/1",
                terms: vec!["-5"],
            }
        );
        assert_eq!(
            args(&["m:f/2"], &["-1", "-2"]).invocation(),
            RunInvocation::Call {
                target: None,
                mfa: "m:f/2",
                terms: vec!["-1", "-2"],
            }
        );
        assert_eq!(
            args(&["m.beam", "m:f/2", "-1"], &["-2"]).invocation(),
            RunInvocation::Call {
                target: Some("m.beam"),
                mfa: "m:f/2",
                terms: vec!["-1", "-2"],
            }
        );
    }

    #[test]
    fn invalid_combinations_are_unrecognized() {
        assert_eq!(
            args(&["owned"], &[]).invocation(),
            RunInvocation::Unrecognized {
                lone_argument: Some("owned")
            }
        );
        assert_eq!(
            args(&["m.beam"], &[]).invocation(),
            RunInvocation::Unrecognized {
                lone_argument: None
            }
        );
        assert_eq!(
            args(&["m.beam", "invalid"], &[]).invocation(),
            RunInvocation::Unrecognized {
                lone_argument: None
            }
        );
    }

    #[test]
    fn release_selects_prod_unless_a_profile_is_given() {
        let mut run = args(&[], &[]);
        assert_eq!(run.effective_profile(), None);
        run.release = true;
        assert_eq!(run.effective_profile().as_deref(), Some("prod"));
        run.profile = Some("staging".to_owned());
        assert_eq!(run.effective_profile().as_deref(), Some("staging"));
    }

    #[test]
    fn project_entries_accept_mix_tasks_and_small_arity_calls() {
        assert_eq!(
            parse_project_entry("mix phx.server"),
            Ok(ProjectEntry::Mix(vec!["phx.server".to_owned()]))
        );
        assert_eq!(
            parse_project_entry("Elixir.PortedNif:verify!/0"),
            Ok(ProjectEntry::Call {
                module: "Elixir.PortedNif".to_owned(),
                function: "verify!".to_owned(),
                arity: 0,
            })
        );
        assert!(parse_project_entry("m:f/2").is_err());
        assert!(parse_project_entry("not an entry").is_err());
    }

    #[test]
    fn entry_flags_start_apps_then_call_and_forward_plain_arguments() {
        let flags = entry_erl_flags(
            Some(("Elixir.App", "run!", 1)),
            &["app".to_owned()],
            &[PathBuf::from("ebin")],
            &[PathBuf::from("fallback_ebin")],
            &["--port".to_owned(), "4000".to_owned()],
        );
        assert_eq!(
            &flags[..5],
            ["-noshell", "-pa", "ebin", "-pz", "fallback_ebin"]
        );
        let eval = &flags[6];
        assert!(eval.starts_with("try {ok, _} = application:ensure_all_started('app'), "));
        assert!(eval.contains(
            "'Elixir.App':'run!'([unicode:characters_to_binary(A) || A <- init:get_plain_arguments()]) of _ ->"
        ));
        assert_eq!(&flags[7..], ["-extra", "--port", "4000"]);

        let erlang = entry_erl_flags(Some(("app", "main", 1)), &[], &[], &[], &[]);
        assert!(erlang[2].contains("'app':'main'(init:get_plain_arguments())"));

        let keep_running = entry_erl_flags(None, &["app".to_owned()], &[], &[], &[]);
        assert!(keep_running[2].contains("ok of ok -> ok"));
        assert!(!keep_running[2].contains("erlang:halt(0)"));
    }

    #[test]
    fn run_overrides_are_validated() {
        let mut run = args(&[], &[]);
        assert!(run.validate_overrides().is_ok());
        run.slice_reductions = Some("bogus".to_owned());
        assert!(
            run.validate_overrides()
                .unwrap_err()
                .contains("--slice-reductions")
        );
        run.slice_reductions = Some("cooperative".to_owned());
        run.log_level = Some("loud".to_owned());
        assert!(
            run.validate_overrides()
                .unwrap_err()
                .contains("--log-level")
        );
        run.log_level = Some("debug".to_owned());
        assert!(run.validate_overrides().is_ok());
    }

    #[test]
    fn atoms_are_quoted_with_escapes() {
        assert_eq!(quote_atom("it's"), "'it\\'s'");
        assert_eq!(quote_atom("a\\b"), "'a\\\\b'");
    }
}
