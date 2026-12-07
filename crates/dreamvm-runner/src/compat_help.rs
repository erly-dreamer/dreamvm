// SPDX-FileCopyrightText: 2021 The Elixir Team
// SPDX-FileCopyrightText: 2012 Plataformatec
// SPDX-License-Identifier: Apache-2.0
//
// The option inventories below follow Elixir 1.20.2 and the pinned OTP. The
// descriptions are DREAM's and call out its support boundaries. See
// licenses/elixir/LICENSE and licenses/otp/LICENSE.txt. Keeping this small
// launcher layer in Rust lets a minimal DREAM binary explain itself without
// finding a language tool on PATH or booting the VM.

use std::process::ExitCode;

use dreamvm_host_runtime::config::launcher_operand_count;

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
pub(crate) fn dispatch_for(basename: &str, args: &[String]) -> Option<ExitCode> {
    // The library is also used by assembled application binaries, whose name
    // is chosen by the application. Treat any non-launcher basename as the
    // namespaced CLI rather than baking `dreamvm` into the dispatch rule.
    if CompatTool::from_name(basename).is_none() {
        let tool = CompatTool::from_name(args.first()?.as_str())?;
        let tool_args = &args[1..];
        let invocation = format!("{basename} {}", args[0]);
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

    if basename == "erl" && is_version_query(args) {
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
    if wants_help(tool, args) {
        eprintln!("{}", compatibility_help(tool, basename));
        return Some(ExitCode::from(1));
    }
    None
}

/// Whether `erl`'s arguments hold the launcher's version query.
///
/// erlexec.c scans its arguments in order, turns `-version` into the
/// emulator's version query (erlexec.c:855-860), and stops scanning at
/// `-extra`. The emulator prints the version and exits whatever else was
/// asked for, so `-eval ok` beside the query is never evaluated. An operand
/// the launcher consumes with its flag (`-sname -version`, or the file named
/// by `-args_file`) is skipped, and text after `-extra` belongs to the
/// program. `-S` hands every remaining token to the script, so it ends the
/// scan too.
fn is_version_query(args: &[String]) -> bool {
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        match arg.as_str() {
            "-version" => return true,
            "-extra" | "-S" => return false,
            "-args_file" => index += 2,
            _ => index += 1 + launcher_operand_count(args, index),
        }
    }
    false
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
        CompatTool::Elixir => format!(
            "Usage: {invocation} [options] [.exs file] [data]\n\n{ELIXIR_SHARED_HELP}\n\n{ELIXIR_LIMITATIONS}"
        ),
        CompatTool::Elixirc => format!(
            "Usage: {invocation} [elixir switches] [compiler switches] [.ex files]\n\n{ELIXIRC_HELP}\n\nElixir switches:\n{ELIXIR_SHARED_HELP}\n\n{ELIXIR_LIMITATIONS}"
        ),
        CompatTool::Iex => format!(
            "Usage: {invocation} [options] [.exs file] [data]\n\n{IEX_HELP}\n\nElixir switches:\n{ELIXIR_SHARED_HELP}\n\n{IEX_LIMITATIONS}"
        ),
        _ => unreachable!("basename help is intercepted only for Elixir launchers"),
    }
}

fn namespaced_help(tool: CompatTool, invocation: &str) -> String {
    match tool {
        CompatTool::Elixir | CompatTool::Elixirc | CompatTool::Iex => {
            compatibility_help(tool, invocation)
        }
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
        dreamvm_host_runtime::config::pinned_otp_version()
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
  -remsh NAME                  Connect this shell to a remote node; the target
                               assigns a hidden local name when none is given
  -pa DIR, -pz DIR             Add a directory to the code path
  -boot FILE                   Use an OTP boot script
  -boot_var VAR VALUE          Bind a variable used by the boot script
  -config FILE                 Load an OTP sys.config file
  -configfd FD [FD ...]        Read configuration from inherited descriptors,
                               then close them at EOF
  -env NAME VALUE              Set an environment variable before boot
  -args_file FILE              Read more emulator arguments from a file
  -eval EXPR                   Evaluate Erlang source during boot
  -run MOD FUN [ARGS...]       Call an exported Erlang function during boot
  -noshell, -noinput           Disable the interactive shell or standard input

Common runtime controls:
  +S COUNT                     Set the BEAM scheduler count
  +A THREADS                   Set DREAM's host async worker count
  +P LIMIT                     Set the process-table limit
  +Q LIMIT                     Set the port-table limit
  +t LIMIT                     Set the atom-table limit
  +e LIMIT                     Set the ETS-table limit
  +zdbbl KILOBYTES             Set the distribution buffer busy limit
  +zdntgc SECONDS|infinity      Set unused node-entry retirement delay
  +C MODE                      Select no, single, or multi time warp
  +pc latin1|unicode           Select the printable-character range
  +fnl | +fnu[wie] | +fna[wie]
                               Select filename encoding and error handling
  +W w|i|e                     Map legacy warning reports
  -emu_type TYPE
  -emu_flavor smp              Select this executable's compiled type
                               (opt or debug) and SMP flavor
  -epmd COMMAND                Run COMMAND to start an external EPMD for a
                               named node (Unix)
  -start_epmd true|false       Start EPMD when absent, or require an external
                               daemon
  -no_epmd -proto_dist PROTOCOL
                               Keep an unnamed VM entirely independent of EPMD;
                               named use requires an alternative carrier
  -master NODE                 Relay child file and user services through NODE;
                               requires -name or -sname
  -man [MANOPT...] PAGE       Open an installed OTP manual page with the host
                              man viewer (Unix)
  -make                       Compile changed Erlang modules from Emakefile,
                              then halt
  -compile FILE...            Compile the named Erlang source files, then halt
  -S MOD [FUN [ARGS...]]      Call one terminal MFA with all remaining
                              arguments as strings

The launcher applies ERL_OTP29_FLAGS, ERL_AFLAGS, the command line, ERL_FLAGS,
and ERL_ZFLAGS in that order. -args_file and -extra keep OTP's source-order behavior.

These controls use the OTP spellings but configure DREAM's runtime. The daemon
command's help covers persistent configuration, releases, logging, and service
lifecycle.

Recognized OTP launcher modes that DREAM does not provide yet fail with status
2 instead of being ignored.
Emulator selections other than the pair shown above fail
with the available DREAM variant in the diagnostic.

The compatibility basename `erl` keeps OTP's launcher rules; OTP itself does
not define a standalone `erl --help` command."#;

const ERLC_HELP: &str = r#" [OPTIONS] FILE...

Compiles Erlang source files with the compiler bundled in the DREAM runtime.

  -b type                    Select the output type (normally beam)
  -d                         Debug erlc itself
  -Dname                     Define a preprocessor name
  -Dname=value               Define a preprocessor value
  -help                      Print compiler help
  -I path                    Add an include directory
  -M                         Generate make dependencies
  -MF file                   Write dependencies to file
  -MT target                 Set the dependency target
  -MQ target                 Set and quote the dependency target
  -MG                        Treat missing headers as generated
  -MP                        Add phony dependency targets
  -MD                        Generate dependencies as a side effect
  -MMD                       Generate user-header dependencies as a side effect
  -o name                    Select the output directory or file
  -pa path                   Prepend a compiler code path
  -pz path                   Append a compiler code path
  -v                         Print verbose compiler output
  -Werror                    Turn warnings into errors
  -W0                        Disable warnings
  -Wnumber                   Set the warning level
  -Wall                      Enable all warnings
  -W                         Enable the default warnings
  -E                         Emit expanded source
  -P                         Emit preprocessed source
  -S                         Emit assembly
  -enable-feature <feature>   Enable a compiler feature
  -disable-feature <feature>  Disable a compiler feature
  -list-features              List compiler features
  -describe-feature <feature> Describe a compiler feature
  +term                       Pass an Erlang term to the compiler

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

Additional selection and execution options:
  -step [config|keep_inactive]  Pause between test cases
  -userconfig MOD FILE...       Load configuration through MOD
  -decrypt_key KEY              Decrypt configuration with KEY
  -decrypt_file FILE            Read the decryption key from FILE
  -logopts OPT...               Configure Common Test logging
  -verbosity LEVEL              Set general or category verbosity
  -silent_connections TYPE...   Suppress connection logging
  -stylesheet FILE              Use a custom HTML stylesheet
  -cover_stop BOOL              Stop cover after the run
  -ct_hooks_order test|config   Select hook ordering
  -abort_if_missing_suites      Fail when selected suites are missing
  -multiply_timetraps N         Multiply test-case timetraps
  -scale_timetraps              Scale timetraps automatically
  -create_priv_dir MODE         Select private-directory creation
  -basic_html                   Generate basic HTML
  -no_esc_chars                 Disable HTML character escaping
  -until TIME                   Repeat until TIME
  -force_stop [skip_rest]       Stop when a duration expires
  -exit_status ignore_config    Ignore configuration failures in the exit status
  -allow_user_terms             Allow user terms in test specifications
  -join_specs                   Combine test specifications
  -help                         Print Common Test help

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
  --show-exported, --show_exported
                            Print exported functions only
  --annotate                Write annotated copies under typer_ann
  --annotate-inc-files      Include header files when annotating
  --annotate-in-place       Modify source files in place
  --edoc                    Print EDoc @spec comments
  --plt FILE                Select a Dialyzer PLT
  -T FILE..., -DNAME, -I DIR  Trust specs or configure preprocessing
  -pa DIR, -pz DIR          Add analysis code paths
  --help, -h                Print help
  --version, -v             Print the TypEr version"#;

const MIX_HELP: &str = r#" [TASK]

Mix is a build tool for Elixir. DREAM runs it from the Elixir libraries in the
selected runtime.

  dreamvm mix                 Run the project's default task
  dreamvm mix new PATH        Create a Mix project
  dreamvm mix help            List available tasks
  dreamvm mix help TASK       Show help for one task

Top-level shortcuts:
  -h, --help                  Show this help
  -v, --version               Show the DREAM runtime and Mix versions

Task discovery:
  dreamvm mix help --search PATTERN
                              Find tasks and aliases by name
  dreamvm mix help --names    List task names and aliases
  dreamvm mix help --aliases  List project aliases
  dreamvm mix help MODULE     Show module or function documentation
  dreamvm mix help app:APP    List the public modules in an application

Other arguments are a Mix task followed by that task's options. Run
`dreamvm mix help TASK` for its complete option list."#;

const ELIXIR_SHARED_HELP: &str = r#"General options:
  -e "COMMAND"                 Evaluate an expression (repeatable)
  -h, --help                   Print this help (standalone)
  -r "FILE"                    Require files or patterns (repeatable)
  -S SCRIPT                    Find SCRIPT on PATH and run it
  -pr "FILE"                   Require files or patterns in parallel (repeatable)
  -pa "PATH"                   Prepend a BEAM code path (repeatable)
  -pz "PATH"                   Append a BEAM code path (repeatable)
  -v, --version                Print VM and Elixir versions (standalone)
  --color, --no-color          Enable or disable ANSI color
  --erl "SWITCHES"             Pass switches to the Erlang-compatible runtime
  --eval "COMMAND"             Evaluate an expression (repeatable)
  --logger-otp-reports BOOL    Enable or disable OTP reports
  --logger-sasl-reports BOOL   Enable or disable SASL reports
  --no-halt                    Keep the VM running after evaluation
  --short-version              Print only the Elixir version

Distribution options:
  --cookie COOKIE              Set the distribution cookie
  --hidden                     Start a hidden node
  --name NAME                  Start a long-named node
  --rpc-eval NODE "COMMAND"    Evaluate an expression on NODE (repeatable)
  --sname NAME                 Start a short-named node

Release options:
  --boot "FILE"                Use FILE.boot
  --boot-var VAR "VALUE"       Bind VAR while reading the boot script (repeatable)
  --erl-config "FILE"          Load FILE.config
  --pipe-to "PIPEDIR" "LOGDIR" Request detached pipe logging
  --vm-args "FILE"             Read runtime arguments from FILE

Arguments after the script or `--` are passed to the executed code.
ELIXIR_ERL_OPTIONS supplies additional runtime switches."#;

const ELIXIR_LIMITATIONS: &str = r#"Detached mode:
  On Unix, --pipe-to starts the VM in a new session and returns after its FIFO
  pair and first rotating log are ready. RUN_ERL_LOG_GENERATIONS sets how many
  logs are kept and RUN_ERL_LOG_MAXSIZE their size: a log rotates when the next
  write would pass it, and that write lands whole in the new file.
  RUN_ERL_LOG_ALIVE_MINUTES, RUN_ERL_LOG_ACTIVITY_MINUTES,
  RUN_ERL_LOG_ALIVE_FORMAT and RUN_ERL_LOG_ALIVE_IN_UTC control the log's
  alive/activity timestamping, and RUN_ERL_DISABLE_FLOWCNTRL
  clears terminal XON/XOFF flow control, matching OTP's detached launcher.
  The FIFOs use the standard OTP pipe-client protocol and are removed when the
  VM exits. Other platforms reject the option clearly."#;

const ELIXIRC_HELP: &str = r#"Compiler options:
  -h, --help                Print this help
  -o                        Write compiled files to this directory
  -v, --version             Print the Elixir version (standalone)
  --ignore-module-conflict  Allow a module to be defined more than once
  --no-debug-info           Omit debug information
  --no-docs                 Omit documentation chunks
  --profile time            Report compilation time
  --verbose                 Print each compiled file
  --warnings-as-errors      Return a non-zero status when warnings occur

Arguments after `--` are passed to the compiled code.
ERL_COMPILER_OPTIONS supplies additional Erlang compiler options."#;

const IEX_HELP: &str = r#"IEx options:
  --dbg pry           Use IEx.pry/0 as the Kernel.dbg/2 backend
  --dot-iex "FILE"    Load FILE instead of the normal startup files
                      Defaults to .iex.exs or ~/.iex.exs when FILE is omitted
  --remsh NAME        Connect to NAME with a remote shell"#;

const IEX_LIMITATIONS: &str = r#"Detached IEx uses the same --pipe-to lifecycle
and FIFO protocol described above."#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_keeps_the_pinned_launcher_options() {
        for option in [
            "--rpc-eval",
            "--boot-var",
            "--logger-otp-reports",
            "--pipe-to",
        ] {
            assert!(ELIXIR_SHARED_HELP.contains(option), "missing {option}");
        }
        assert!(ELIXIRC_HELP.contains("--warnings-as-errors"));
        assert!(IEX_HELP.contains("--dot-iex"));
        for shortcut in ["-h", "--help", "-v", "--version"] {
            assert!(MIX_HELP.contains(shortcut), "missing Mix {shortcut}");
        }
        for help_option in ["--search", "--names", "--aliases"] {
            assert!(
                MIX_HELP.contains(help_option),
                "missing Mix help {help_option}"
            );
        }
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
    fn namespaced_elixir_help_explains_dream_detached_mode() {
        assert!(ELIXIR_SHARED_HELP.contains("--pipe-to"));
        assert!(ELIXIR_LIMITATIONS.contains("first rotating log"));
        assert!(ELIXIR_LIMITATIONS.contains("RUN_ERL_LOG_GENERATIONS"));
        assert!(ELIXIR_LIMITATIONS.contains("standard OTP pipe-client"));
        assert!(IEX_HELP.contains("--remsh"));
        assert!(IEX_LIMITATIONS.contains("same --pipe-to lifecycle"));
    }

    #[test]
    fn erl_version_query_is_found_beside_other_launcher_arguments() {
        let args = |args: &[&str]| args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
        for query in [
            &["-version"][..],
            &["-noshell", "-version"],
            &["-version", "-noshell"],
            &["-noinput", "-noshell", "-version"],
            &["-hidden", "-version"],
            &["-version", "-hidden", "-noinput"],
            // The query exits before anything else runs.
            &["-version", "-eval", "ok"],
            &["-eval", "ok", "-version"],
            &["-sname", "n", "-version"],
        ] {
            assert_eq!(
                dispatch_for("erl", &args(query)),
                Some(ExitCode::SUCCESS),
                "{query:?} is the launcher's version query"
            );
        }
        // Without the query there is nothing to answer; a launcher operand
        // such as a node name consumes the text `-version`, and `-extra`
        // hands the rest to the program.
        for other in [
            &["-noshell"][..],
            &["-eval", "ok"],
            &["-sname", "-version"],
            &["-extra", "-version"],
            &["-noshell", "-extra", "-eval", "-version"],
            // `-S` passes everything after it to the script.
            &["-S", "script", "-version"],
            &["-noshell", "-S", "script.escript", "-version"],
            // `-args_file` consumes its file name, even one spelled `-version`.
            &["-args_file", "-version"],
        ] {
            assert_eq!(dispatch_for("erl", &args(other)), None, "{other:?}");
        }
    }
}
