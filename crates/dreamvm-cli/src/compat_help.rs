// SPDX-License-Identifier: Apache-2.0
//
// The option descriptions mirror the launchers shipped with Elixir
// 1.20.0-rc.6. See licenses/elixir/LICENSE. Keeping this small launcher layer
// in Rust lets a minimal DREAM binary explain itself without finding an
// `elixir` executable on PATH or booting the VM.

use std::process::ExitCode;

#[derive(Clone, Copy)]
enum ElixirTool {
    Elixir,
    Elixirc,
    Iex,
}

/// Print standalone Elixir-family launcher help before Clap or the VM consumes
/// it. Compatibility basenames retain Elixir's stderr/exit-1 contract;
/// namespaced DREAM commands use the conventional successful help exit.
pub(crate) fn dispatch() -> Option<ExitCode> {
    let args: Vec<String> = std::env::args().collect();
    let basename = super::argv0_basename(args.first()?);

    if basename == "dreamvm" {
        let tool = match args.get(1).map(String::as_str) {
            Some("elixir") => ElixirTool::Elixir,
            Some("elixirc") => ElixirTool::Elixirc,
            Some("iex") => ElixirTool::Iex,
            _ => return None,
        };
        let tool_args = &args[2..];
        if wants_help(tool, tool_args) {
            print_help(tool, &format!("dreamvm {}", args[1]));
            return Some(ExitCode::SUCCESS);
        }
        return None;
    }

    let tool = match basename {
        "elixir" => ElixirTool::Elixir,
        "elixirc" => ElixirTool::Elixirc,
        "iex" => ElixirTool::Iex,
        _ => return None,
    };
    let tool_args = &args[1..];
    if wants_help(tool, tool_args) {
        print_help(tool, basename);
        return Some(ExitCode::from(1));
    }
    None
}

fn wants_help(tool: ElixirTool, args: &[String]) -> bool {
    match tool {
        // `bin/elixir` prints help when called without arguments too.
        ElixirTool::Elixir => {
            args.is_empty() || matches!(args, [arg] if arg == "-h" || arg == "--help")
        }
        // `bin/iex` tests its first argument before delegating to `elixir`.
        ElixirTool::Iex => matches!(args.first().map(String::as_str), Some("-h" | "--help")),
        ElixirTool::Elixirc => {
            matches!(args, [arg] if arg == "-h" || arg == "--help")
        }
    }
}

fn print_help(tool: ElixirTool, invocation: &str) {
    match tool {
        ElixirTool::Elixir => eprintln!("Usage: {invocation}{ELIXIR_HELP}"),
        ElixirTool::Elixirc => eprintln!("Usage: {invocation}{ELIXIRC_HELP}"),
        ElixirTool::Iex => {
            eprintln!("Usage: {invocation}{IEX_HELP_PREFIX}");
            if invocation == "iex" {
                eprintln!("It accepts all other options listed by \"elixir --help\".");
            } else {
                eprintln!("It accepts all other options listed by \"dreamvm elixir --help\".");
            }
        }
    }
}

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
}
