// SPDX-FileCopyrightText: 2021 The Elixir Team
// SPDX-FileCopyrightText: 2012 Plataformatec
// SPDX-License-Identifier: Apache-2.0
//
// The Elixir launcher help below is adapted from Elixir 1.20.0-rc.6. The OTP
// option descriptions mirror OTP 29.0.1. DREAM-specific notes and invocation
// names are modifications. See licenses/elixir/LICENSE and
// licenses/otp/LICENSE.txt. Keeping this small launcher layer in Rust lets a
// minimal DREAM binary explain itself without finding a language tool on PATH
// or booting the VM.

use std::process::ExitCode;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CompatTool {
    Erl,
    Erlc,
    Escript,
    CtRun,
    Dialyzer,
    Typer,
    Elixir,
    Elixirc,
    Iex,
    Mix,
}

/// Print compatibility launcher help before Clap or the VM consumes it.
///
/// Compatibility basenames retain the pinned launcher's stream and exit
/// contract. Namespaced DREAM commands use a conventional successful help exit
/// and can state DREAM-specific support limits.
pub(crate) fn dispatch() -> Option<ExitCode> {
    let args: Vec<String> = std::env::args().collect();
    let basename = super::argv0_basename(args.first()?);

    // The library is also used by assembled application binaries, whose name
    // is chosen by the application. Treat any non-launcher basename as the
    // namespaced CLI rather than baking `dreamvm` into the dispatch rule.
    if CompatTool::from_name(basename).is_none() {
        let tool = CompatTool::from_name(args.get(1)?.as_str())?;
        let tool_args = &args[2..];
        let invocation = format!("{basename} {}", args[1]);
        if matches!(tool_args, [arg] if arg == "-h" || arg == "--help") {
            println!("{}", namespaced_help(tool, &invocation));
            return Some(ExitCode::SUCCESS);
        }
        if tool == CompatTool::Erl
            && matches!(tool_args, [arg] if matches!(arg.as_str(), "-version" | "--version" | "-V"))
        {
            println!("{}", dream_version());
            return Some(ExitCode::SUCCESS);
        }
        if tool_args.is_empty() && matches!(tool, CompatTool::Elixir | CompatTool::Elixirc) {
            eprintln!("{}", namespaced_help(tool, &invocation));
            return Some(ExitCode::from(1));
        }
        return None;
    }

    if basename == "erl" && matches!(&args[1..], [arg] if arg == "-version") {
        // OTP's erl launcher writes this one successful query to stderr.
        // Preserve that contract without pretending DREAM is ERTS.
        eprint!("{}\r\n", dream_version());
        return Some(ExitCode::SUCCESS);
    }

    let tool = match basename {
        "elixir" => CompatTool::Elixir,
        "elixirc" => CompatTool::Elixirc,
        "iex" => CompatTool::Iex,
        _ => return None,
    };
    let tool_args = &args[1..];
    if wants_help(tool, tool_args) {
        eprintln!("{}", compatibility_help(tool, basename));
        return Some(ExitCode::from(1));
    }
    None
}

fn wants_help(tool: CompatTool, args: &[String]) -> bool {
    match tool {
        // `bin/elixir` prints help when called without arguments too.
        CompatTool::Elixir => {
            args.is_empty() || matches!(args, [arg] if arg == "-h" || arg == "--help")
        }
        // `bin/iex` tests its first argument before delegating to `elixir`.
        CompatTool::Iex => matches!(args.first().map(String::as_str), Some("-h" | "--help")),
        CompatTool::Elixirc => {
            args.is_empty() || matches!(args, [arg] if arg == "-h" || arg == "--help")
        }
        _ => false,
    }
}

fn compatibility_help(tool: CompatTool, invocation: &str) -> String {
    match tool {
        CompatTool::Elixir => format!("Usage: {invocation}{ELIXIR_HELP}"),
        CompatTool::Elixirc => format!("Usage: {invocation}{ELIXIRC_HELP}"),
        CompatTool::Iex => {
            let other_options = if invocation == "iex" {
                "It accepts all other options listed by \"elixir --help\".".to_owned()
            } else {
                let cli = invocation.strip_suffix(" iex").unwrap_or("dreamvm");
                format!("It accepts all other options listed by \"{cli} elixir --help\".")
            };
            format!("Usage: {invocation}{IEX_HELP_PREFIX}\n{other_options}")
        }
        _ => unreachable!("basename help is intercepted only for Elixir launchers"),
    }
}

fn namespaced_help(tool: CompatTool, invocation: &str) -> String {
    match tool {
        CompatTool::Elixir | CompatTool::Elixirc => format!(
            "{}\n\nDREAM note: the release-only --pipe-to option is not yet supported.",
            compatibility_help(tool, invocation)
        ),
        CompatTool::Iex => format!(
            "{}\n\nDREAM note: --pipe-to is not yet supported. `dream erl -remsh` is covered, but IEx's separate --remsh startup path is not yet verified.",
            compatibility_help(tool, invocation)
        ),
        CompatTool::Erl => format!("Usage: {invocation}{ERL_HELP}"),
        CompatTool::Erlc => format!("Usage: {invocation}{ERLC_HELP}"),
        CompatTool::Escript => format!("Usage: {invocation}{ESCRIPT_HELP}"),
        CompatTool::CtRun => format!("Usage: {invocation}{CT_RUN_HELP}"),
        CompatTool::Dialyzer => format!("Usage: {invocation}{DIALYZER_HELP}"),
        CompatTool::Typer => format!("Usage: {invocation}{TYPER_HELP}"),
        CompatTool::Mix => format!(
            "Usage: {invocation}{}",
            MIX_HELP.replace("dreamvm mix", invocation)
        ),
    }
}

fn dream_version() -> String {
    format!(
        "DREAM emulator version {} (OTP-{} compatible)",
        env!("CARGO_PKG_VERSION"),
        dreamvm_interp::pinned_otp_version()
    )
}

impl CompatTool {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "erl" => Self::Erl,
            "erlc" => Self::Erlc,
            "escript" => Self::Escript,
            "ct_run" => Self::CtRun,
            "dialyzer" => Self::Dialyzer,
            "typer" => Self::Typer,
            "elixir" => Self::Elixir,
            "elixirc" => Self::Elixirc,
            "iex" => Self::Iex,
            "mix" => Self::Mix,
            _ => return None,
        })
    }
}

const ERL_HELP: &str = r#" [DREAM OPTIONS] [-- ERL FLAGS...]

Starts an interactive Erlang shell on DREAM. DREAM options configure the
runtime, application boot, distribution, and logging. Arguments after `--`
use the usual Erlang spelling, including:

  -version, -V, --version    Print the DREAM and compatible OTP versions

  -name NAME, -sname NAME      Start a distributed node
  -setcookie COOKIE            Set its distribution cookie
  -pa DIR, -pz DIR             Add a directory to the code path
  -boot FILE                   Use an OTP boot script
  -boot_var VAR VALUE          Bind a variable used by the boot script
  -config FILE                 Load an OTP sys.config file
  -args_file FILE              Read more emulator arguments from a file
  -eval EXPR                   Evaluate Erlang source during boot
  -run MOD FUN [ARGS...]       Call an exported Erlang function during boot
  -noshell, -noinput           Disable the interactive shell or standard input

The compatibility basename `erl` keeps OTP's launcher rules; OTP itself does
not define a standalone `erl --help` command."#;

const ERLC_HELP: &str = r#" [OPTIONS] FILE...

Compiles Erlang source files with the compiler bundled in the DREAM runtime.

  -b TYPE                 Select the output type (normally beam)
  -DNAME[=VALUE]          Define a preprocessor name
  -I DIR                  Add an include directory
  -o PATH                 Select the output directory or file
  -pa DIR, -pz DIR        Add a compiler code path
  -M, -MF, -MT, -MQ       Generate make dependencies
  -MG, -MP, -MD, -MMD     Control generated dependency rules
  -Werror, -W0, -WLEVEL   Configure warnings
  -E, -P, -S              Emit expanded, preprocessed, or assembly listings
  -enable-feature NAME    Enable an Erlang compiler feature
  -disable-feature NAME   Disable an Erlang compiler feature
  -list-features          List available compiler features
  +TERM                   Pass an Erlang term to the compiler

The `erlc` compatibility basename follows OTP exactly: its help spelling is
`erlc -help`, it writes to stderr, and it exits with status 1."#;

const ESCRIPT_HELP: &str = r#" SCRIPT [ARG...]

Runs an escript with the OTP libraries bundled in the DREAM runtime. Escript
does not have a standalone help or version switch. Its frontend consumes
leading option-like arguments while looking for the script filename, so the
compatibility commands `escript --help` and `escript --version` both report
`escript: Missing filename`, just as OTP does."#;

const CT_RUN_HELP: &str = r#" (-dir DIR... | -suite SUITE...) [OPTIONS]

Runs Common Test suites. Common forms include:

  -dir DIR...                  Discover suites in directories
  -suite SUITE...              Select suite modules or paths
  -group GROUP..., -case CASE...  Select groups or test cases
  -spec FILE...                Run test specifications
  -config FILE...              Load Common Test configuration
  -include DIR...              Add compiler include directories
  -logdir DIR                  Select the log directory
  -cover FILE                  Use a cover specification
  -event_handler MOD...        Install event handlers
  -ct_hooks MOD...             Install Common Test hooks
  -no_auto_compile             Use already-compiled suites
  -repeat N, -duration TIME    Repeat or time-bound a run
  -refresh_logs [DIR]          Rebuild HTML indexes
  -shell                       Start Common Test interactively

The `ct_run` compatibility basename follows OTP's `ct_run -help` spelling.
`ct_run --help` is not an alias."#;

// Public inventory: OTP 29 dialyzer_cl_parse:cli/0. The launcher consumes
// --shell before handing the remaining arguments to that parser.
const DIALYZER_HELP: &str = r#" [OPTIONS] [FILE...]

Analyzes BEAM files with the OTP 29 Dialyzer bundled in DREAM. Arguments are
passed to Dialyzer's own command-line parser.

Input selection:
  FILE...                       Analyze files or directories
  -c, --com FILE...             Analyze the listed files (compatibility form)
  -r DIR...                     Search directories recursively
  --input_list_file FILE        Read one input path per line
  --apps APP_OR_PATH...         Include OTP applications or paths
  --warning_apps APP_OR_PATH... Report warnings only for these applications

Analysis and PLTs:
  --src                         Analyze Erlang source instead of BEAM files
  -D NAME[=TERM]                Define a source preprocessor name (repeatable)
  -I DIR                        Add a source include directory (repeatable)
  -pa DIR                       Prepend an Erlang code path (repeatable)
  --build_plt                   Build a classic PLT from scratch
  --add_to_plt                  Add inputs to a classic PLT
  --remove_from_plt             Remove inputs from a classic PLT
  --check_plt                   Check and update a classic PLT (the default)
  -n, --no_check_plt            Skip the default PLT consistency check
  --incremental                 Analyze with an incremental PLT
  --plt_info                    Print PLT information and exit
  --get_warnings                Emit warnings while changing a PLT
  --plt FILE                    Select one initial PLT
  --plts FILE...                Merge disjoint initial PLTs
  --output_plt FILE             Select the PLT written by the operation

Reports and diagnostics:
  -o, --output FILE             Write results to a file instead of stdout
  --raw                         Emit warnings as Erlang terms
  --fullpath                    Show full paths in warnings
  --no_indentation              Disable contract and success-typing indentation
  --error_location column|line  Select column or line warning locations
  -q, --quiet                   Reduce progress output
  --verbose                     Increase progress output
  --statistics                  Report analysis phase timings
  --metrics_file FILE           Write incremental-analysis metrics
  --dump_callgraph FILE         Write the call graph (raw, dot, or ps)
  --dump_full_dependencies_graph FILE
                                Write the full dependency graph (dot or ps)

Warning classes (`-W` options):
  -Wno_return -Wno_unused -Wno_improper_lists -Wno_fun_app -Wno_match
  -Wno_opaque -Wno_fail_call -Wno_contracts -Wno_behaviours
  -Wno_missing_calls -Wno_undefined_callbacks -Wunknown -Wno_unknown
  -Wunmatched_returns -Werror_handling -Wunderspecs -Wno_underspecs
  -Wextra_return -Wno_extra_return -Wmissing_return -Wno_missing_return
  -Woverlapping_contract -Wopaque_union -Woverspecs -Wspecdiffs

Launcher and configuration:
  --shell                       Do not apply the launcher's default -noinput
  -h, --help                    Print help and exit
  -v, --version                 Print the Dialyzer version and exit
  DIALYZER_CONFIG               Override the Dialyzer configuration file

Exit status is 0 for a clean analysis, 1 when analysis encounters a problem,
and 2 when analysis completes with warnings."#;

const TYPER_HELP: &str = r#" [OPTIONS] [FILE...]

Infers type specifications for Erlang source files.

  -r DIR...                 Search directories recursively
  --show                    Print all inferred specifications (default)
  --show-exported           Print exported functions only
  --annotate                Write annotated copies under typer_ann
  --annotate-inc-files      Include header files when annotating
  --annotate-in-place       Modify source files in place
  --edoc                    Print EDoc @spec comments
  --plt FILE                Select a Dialyzer PLT
  -T FILE..., -DNAME, -I DIR  Trust specs or configure preprocessing
  -pa DIR, -pz DIR          Add analysis code paths
  --help, -h                Print help
  --version, -v             Print the TypEr version"#;

const MIX_HELP: &str = r#" [TASK] [TASK OPTIONS...]

Runs Mix from the Elixir libraries bundled in the DREAM runtime.

  dreamvm mix                 Run the project's default task
  dreamvm mix new PATH        Create a Mix project
  dreamvm mix help            List available tasks
  dreamvm mix help TASK       Show help for one task

Task names and options are forwarded unchanged to Mix. `--help` and
`--version` may be used instead of a task."#;

const ELIXIR_HELP: &str = r#" [options] [.exs file] [data]

## General options

  -e "COMMAND"                 Evaluates the given command (*)
  -h, --help                   Prints this message (standalone)
  -r "FILE"                    Requires the given files/patterns (*)
  -S SCRIPT                    Finds and executes the given script in $PATH
  -pr "FILE"                   Requires the given files/patterns in parallel (*)
  -pa "PATH"                   Prepends the given path to Erlang code path (*)
  -pz "PATH"                   Appends the given path to Erlang code path (*)
  -v, --version                Prints Erlang/OTP and Elixir versions (standalone)

  --color, --no-color          Enables or disables ANSI coloring
  --erl "SWITCHES"             Switches to be passed down to Erlang (*)
  --eval "COMMAND"             Evaluates the given command, same as -e (*)
  --logger-otp-reports BOOL    Enables or disables OTP reporting
  --logger-sasl-reports BOOL   Enables or disables SASL reporting
  --no-halt                    Does not halt the Erlang VM after execution
  --short-version              Prints Elixir version (standalone)

Options given after the .exs file or -- are passed down to the executed code.
Options can be passed to the Erlang runtime using $ELIXIR_ERL_OPTIONS or --erl.

## Distribution options

The following options are related to node distribution.

  --cookie COOKIE              Sets a cookie for this distributed node
  --hidden                     Makes a hidden node
  --name NAME                  Makes and assigns a name to the distributed node
  --rpc-eval NODE "COMMAND"    Evaluates the given command on the given remote node (*)
  --sname NAME                 Makes and assigns a short name to the distributed node

--name and --sname may be set to undefined so one is automatically generated.

## Release options

The following options are generally used under releases.

  --boot "FILE"                Uses the given FILE.boot to start the system
  --boot-var VAR "VALUE"       Makes $VAR available as VALUE to FILE.boot (*)
  --erl-config "FILE"          Loads configuration in FILE.config written in Erlang (*)
  --pipe-to "PIPEDIR" "LOGDIR" Starts the Erlang VM as a named PIPEDIR and LOGDIR
  --vm-args "FILE"             Passes the contents in file as arguments to the VM

--pipe-to starts Elixir detached from console (Unix-like only).
It will attempt to create PIPEDIR and LOGDIR if they don't exist.
See run_erl to learn more. To reattach, run: to_erl PIPEDIR.

** Options marked with (*) can be given more than once.
** Standalone options can't be combined with other options."#;

const ELIXIRC_HELP: &str = r#" [elixir switches] [compiler switches] [.ex files]

  -h, --help                Prints this message and exits
  -o                        The directory to output compiled files
  -v, --version             Prints Elixir version and exits (standalone)

  --ignore-module-conflict  Does not emit warnings if a module was previously defined
  --no-debug-info           Does not attach debug info to compiled modules
  --no-docs                 Does not attach documentation to compiled modules
  --profile time            Profile the time to compile modules
  --verbose                 Prints compilation status
  --warnings-as-errors      Treats warnings as errors and return non-zero exit status

Options given after -- are passed down to the executed code.
Options can be passed to the Erlang runtime using $ELIXIR_ERL_OPTIONS.
Options can be passed to the Erlang compiler using $ERL_COMPILER_OPTIONS."#;

const IEX_HELP_PREFIX: &str = r#" [options] [.exs file] [data]

The following options are exclusive to IEx:

  --dbg pry           Sets the backend for Kernel.dbg/2 to IEx.pry/0
  --dot-iex "FILE"    Evaluates FILE, line by line, to set up IEx' environment.
                      Defaults to evaluating .iex.exs or ~/.iex.exs, if any exists.
                      If FILE is empty, then no file will be loaded.
  --remsh NAME        Connects to a node using a remote shell.
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copied_help_keeps_the_pinned_launcher_options() {
        for option in [
            "--rpc-eval",
            "--boot-var",
            "--logger-otp-reports",
            "--pipe-to",
        ] {
            assert!(ELIXIR_HELP.contains(option), "missing {option}");
        }
        assert!(ELIXIRC_HELP.contains("--warnings-as-errors"));
        assert!(IEX_HELP_PREFIX.contains("--dot-iex"));
    }

    #[test]
    fn every_namespaced_launcher_has_standalone_help() {
        let tools = [
            (CompatTool::Erl, ERL_HELP),
            (CompatTool::Erlc, ERLC_HELP),
            (CompatTool::Escript, ESCRIPT_HELP),
            (CompatTool::CtRun, CT_RUN_HELP),
            (CompatTool::Dialyzer, DIALYZER_HELP),
            (CompatTool::Typer, TYPER_HELP),
            (CompatTool::Mix, MIX_HELP),
        ];
        for (tool, help) in tools {
            assert!(help.lines().count() >= 5, "{tool:?} help is too thin");
        }
        assert!(CompatTool::from_name("gleam").is_none());
    }

    #[test]
    fn namespaced_elixir_help_can_state_dream_specific_limits() {
        assert!(ELIXIR_HELP.contains("--pipe-to"));
        assert!(IEX_HELP_PREFIX.contains("--remsh"));
    }
}
