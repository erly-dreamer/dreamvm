//! Strict launcher differential against the pinned OTP and Elixir tools, plus the single-binary tool entry points.

mod support;

use support::cli::{DIALYZER_OTP29_OPTIONS, help_mentions_option};
#[cfg(unix)]
use support::cli::{
    command_output_with_timeout, compat_path_symlink_dir, dream_path_command, path_with_prepended,
};

#[cfg(unix)]
fn after_vm_banner(bytes: &[u8]) -> &[u8] {
    bytes
        .windows(2)
        .position(|window| window == b"\n\n")
        .map(|index| &bytes[index + 2..])
        .expect("version output contains a VM banner followed by a blank line")
}

/// Run a child command with a live stdin pipe held open until the child exits.
///
/// `Command::output()` attaches `stdin` to `/dev/null`. For C BEAM's
/// `ct_run -help` (`erl ... -s ct_run script_start -s erlang halt`), an
/// immediate EOF on `stdin` causes `user_drv`/`group` to terminate the VM as
/// soon as `shell:server(true)` wakes on `{progress, started}`, which can cut
/// off `ct_run:script_usage()` mid-way through its four `io:format` calls.
#[cfg(unix)]
fn output_with_open_stdin(
    cmd: &mut std::process::Command,
) -> std::io::Result<std::process::Output> {
    let mut child = cmd
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let _stdin = child.stdin.take();
    child.wait_with_output()
}

/// Strip the non-deterministic Eshell startup/EOF lines from `ct_run -help`.
///
/// In OTP's `init.erl`, `eval_script` signals `{progress, started}` before
/// `start_em` runs `-s ct_run script_start -s erlang halt`. On C BEAM and on DREAM,
/// `shell:server(true)` races `ct_run:script_start()` on non-TTY stdin and
/// frequently interleaves its Eshell banner, `(ct@<host>)1> ` prompt, and EOF
/// termination notice around Common Test's `io:format("\n\nUsage:...")` output.
#[cfg(unix)]
fn strip_ct_run_eshell_race(bytes: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len());
    for mut line in text.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("(ct@")
            && let Some((_, after_prompt)) = rest.split_once(")1> ")
        {
            line = after_prompt;
        }
        if line.is_empty()
            || line.starts_with("Eshell V")
            || line.starts_with("*** Terminating erlang (ct@")
        {
            continue;
        }
        out.push_str(line);
    }
    out.into_bytes()
}

/// The stable part of launcher help: command shape plus option names and their
/// documented value slots. Descriptive prose is deliberately excluded so a
/// wording change upstream does not force DREAM to copy it.
#[cfg(unix)]
#[derive(Debug, Eq, PartialEq)]
struct LauncherHelpModel {
    usage_tail: String,
    options: std::collections::BTreeMap<String, Vec<String>>,
}

#[cfg(unix)]
fn launcher_help_model(help: &str, command: &str) -> LauncherHelpModel {
    let usage_prefix = format!("Usage: {command}");
    let usage_tail = help
        .lines()
        .find_map(|line| line.strip_prefix(&usage_prefix))
        .unwrap_or_else(|| panic!("help has no `{usage_prefix}` line:\n{help}"))
        .to_owned();

    let mut options = std::collections::BTreeMap::new();
    for line in help.lines() {
        let trimmed = line.trim_start();
        if !trimmed.starts_with('-') && !trimmed.starts_with('+') {
            continue;
        }
        let owned_signature;
        let signature = if let Some(signature_end) = first_double_space(trimmed) {
            &trimmed[..signature_end]
        } else {
            // Some OTP help wraps the description onto the next line. Keep the
            // option and an angle-bracketed value slot, but do not mistake a
            // same-line verb such as `-list-features list ...` for an argument.
            let mut words = trimmed.split_ascii_whitespace();
            let name = words.next().expect("non-empty option row");
            owned_signature = match words.next() {
                Some(value) if value.starts_with('<') && value.ends_with('>') => {
                    format!("{name} {value}")
                }
                _ if name == "-list-features" => name.to_owned(),
                _ => continue,
            };
            &owned_signature
        };
        for spelling in signature.split(',') {
            let mut words = spelling.split_ascii_whitespace();
            let Some(name) = words.next() else {
                continue;
            };
            let values = words
                .map(|word| word.trim_matches('"').to_owned())
                .collect::<Vec<_>>();
            if let Some(previous) = options.insert(name.to_owned(), values.clone()) {
                assert_eq!(
                    previous, values,
                    "help documents {name} with conflicting value slots"
                );
            }
        }
    }

    LauncherHelpModel {
        usage_tail,
        options,
    }
}

#[cfg(unix)]
fn first_double_space(text: &str) -> Option<usize> {
    text.as_bytes()
        .windows(2)
        .position(|window| window == b"  ")
}

#[cfg(unix)]
fn merge_help_options(
    models: &[&LauncherHelpModel],
) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut merged = std::collections::BTreeMap::new();
    for model in models {
        for (name, values) in &model.options {
            if let Some(previous) = merged.insert(name.clone(), values.clone()) {
                assert_eq!(
                    previous, *values,
                    "upstream launchers disagree about {name}'s value slots"
                );
            }
        }
    }
    merged
}

/// Extract option spellings from usage rows and option-definition rows. This
/// handles tools such as Common Test and TypEr whose help is a command grammar
/// rather than aligned option columns.
#[cfg(unix)]
fn launcher_flag_names(help: &str) -> std::collections::BTreeSet<String> {
    let mut names = std::collections::BTreeSet::new();
    for line in help.lines() {
        let trimmed = line.trim_start();
        if !trimmed.starts_with('-')
            && !trimmed.starts_with("[-")
            && !trimmed.starts_with("ct_run ")
        {
            continue;
        }
        for word in trimmed.split_ascii_whitespace() {
            let word = word.trim_matches(|character: char| {
                matches!(
                    character,
                    '[' | ']' | '(' | ')' | ',' | '|' | '*' | ':' | ';'
                )
            });
            if !word.starts_with('-') || word == "-" || word == "--" {
                continue;
            }
            let canonical = if word.starts_with("-D") && !word.starts_with("--") {
                "-D"
            } else {
                word
            };
            names.insert(canonical.to_owned());
        }
    }
    names
}

/// Strict launcher differential for the pinned toolchain. This is deliberately
/// opt-in: unlike the fast embedded-runtime tests, it requires the exact mise
/// installs named in `mise.toml`. Missing tools are failures, not skips.
#[cfg(unix)]
#[test]
#[ignore = "requires the pinned OTP and Elixir tools; run as a strict compatibility check"]
fn compatibility_launchers_match_the_pinned_tools() {
    let otp_root = support::otp_root().expect("mise-selected OTP install is required");
    let elixir_root = support::elixir_root().expect("mise-selected Elixir install is required");
    let gleam = dreamvm_test::toolchain::gleam_executable()
        .expect("mise-selected Gleam install is required");
    let symlinks = compat_path_symlink_dir();
    let path = path_with_prepended(symlinks.path());

    #[derive(Clone, Copy)]
    enum Toolchain {
        Otp,
        Elixir,
    }

    struct ExactCase {
        tool: &'static str,
        args: &'static [&'static str],
        toolchain: Toolchain,
    }

    // These queries have no VM branding. Status and both streams are exact;
    // the matrix intentionally includes empty, help, and version forms.
    let exact_cases = [
        ExactCase {
            tool: "erl",
            args: &[
                "-start_epmd",
                "false",
                "-noshell",
                "-eval",
                "io:format(\"start_epmd_ok~n\"), halt().",
            ],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "erl",
            args: &[
                "-no_epmd",
                "-proto_dist",
                "custom_dist",
                "-noshell",
                "-eval",
                "io:format(\"~0tp~n\", [{init:get_argument(no_epmd),init:get_argument(proto_dist)}]),halt().",
            ],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "erl",
            args: &["-S"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "erlc",
            args: &["-help"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "escript",
            args: &["--help"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "dialyzer",
            args: &["--help"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "dialyzer",
            args: &["--output"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "dialyzer",
            args: &["--definitely-not-an-option"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "typer",
            args: &["--help"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "mix",
            args: &["--help"],
            toolchain: Toolchain::Elixir,
        },
        ExactCase {
            tool: "mix",
            args: &["-h"],
            toolchain: Toolchain::Elixir,
        },
        ExactCase {
            tool: "mix",
            args: &["--definitely-not-an-option"],
            toolchain: Toolchain::Elixir,
        },
        ExactCase {
            tool: "erlc",
            args: &["--version"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "escript",
            args: &["--version"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "dialyzer",
            args: &["--version"],
            toolchain: Toolchain::Otp,
        },
        ExactCase {
            tool: "typer",
            args: &["--version"],
            toolchain: Toolchain::Otp,
        },
    ];
    for case in exact_cases {
        let root = match case.toolchain {
            Toolchain::Otp => &otp_root,
            Toolchain::Elixir => &elixir_root,
        };
        let tool = case.tool;
        let args = case.args;
        let upstream = root.join("bin").join(tool);
        assert!(
            upstream.is_file(),
            "missing pinned launcher: {}",
            upstream.display()
        );
        let expected = std::process::Command::new(&upstream)
            .args(args)
            .output()
            .unwrap_or_else(|e| panic!("run {} {args:?}: {e}", upstream.display()));
        let actual = dream_path_command(tool, &path)
            .args(args)
            .output()
            .unwrap_or_else(|e| panic!("run DREAM {tool} {args:?}: {e}"));

        assert_eq!(
            actual.status.code(),
            expected.status.code(),
            "{tool} {args:?} status"
        );
        assert_eq!(actual.stdout, expected.stdout, "{tool} {args:?} stdout");
        assert_eq!(actual.stderr, expected.stderr, "{tool} {args:?} stderr");
    }

    // `-epmd COMMAND` is an erlexec option, not an init argument. For a named
    // node it runs the complete command string through the platform shell and
    // then uses the resulting external daemon. Use separate private ports so
    // the two launchers exercise identical startup and registration paths.
    let epmd = otp_root.join("bin/epmd");
    assert!(epmd.is_file(), "missing pinned epmd: {}", epmd.display());
    let reserve_port = || {
        let listener =
            std::net::TcpListener::bind(("127.0.0.1", 0)).expect("reserve private EPMD port");
        listener.local_addr().expect("private address").port()
    };
    let stop_epmd = |port: u16| {
        let _ = std::process::Command::new(&epmd)
            .arg("-kill")
            .env("ERL_EPMD_PORT", port.to_string())
            .output();
    };
    let epmd_command = format!("'{}' -daemon", epmd.display());
    let eval = "io:format(\"epmd_arg=~p~n\", [init:get_argument(epmd)]), halt().";
    let oracle_home = support::tempdir("custom-epmd-oracle-home");

    let expected_port = reserve_port();
    let expected = std::process::Command::new(otp_root.join("bin/erl"))
        .args([
            "-epmd",
            &epmd_command,
            "-sname",
            "custom_epmd_oracle",
            "-noshell",
            "-eval",
            eval,
        ])
        .env("ERL_EPMD_PORT", expected_port.to_string())
        .env("HOME", &oracle_home)
        .output()
        .expect("run pinned erl with a custom EPMD command");
    stop_epmd(expected_port);

    let actual_port = reserve_port();
    let actual = dream_path_command("erl", &path)
        .args([
            "-epmd",
            &epmd_command,
            "-sname",
            "custom_epmd_dream",
            "-noshell",
            "-eval",
            eval,
        ])
        .env("ERL_EPMD_PORT", actual_port.to_string())
        .env("HOME", &oracle_home)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .output()
        .expect("run DREAM erl with a custom EPMD command");
    stop_epmd(actual_port);

    assert_eq!(
        actual.status.code(),
        expected.status.code(),
        "erl -epmd status"
    );
    assert_eq!(actual.stdout, expected.stdout, "erl -epmd stdout");
    assert_eq!(actual.stderr, expected.stderr, "erl -epmd stderr");

    // `-make` is an erlexec mode rather than an init flag: it rewrites the
    // invocation, ignores everything after itself, compiles in the current
    // directory, and halts. Running both VMs in the same directory also makes
    // the compiler metadata directly comparable.
    let make_project = support::tempdir("launcher-make-diff");
    let make_home = support::tempdir("launcher-make-home");
    std::fs::write(
        make_project.join("alpha.erl"),
        "-module(alpha).\n-export([value/0]).\nvalue() -> ok.\n",
    )
    .expect("write Erlang source");
    let make_args = [
        "-make",
        "-eval",
        "io:format(\"MAKE_DID_NOT_IGNORE_THE_REST~n\")",
    ];
    let expected = std::process::Command::new(otp_root.join("bin/erl"))
        .current_dir(&make_project)
        .args(make_args)
        .env("HOME", &make_home)
        .output()
        .expect("run pinned erl -make");
    let expected_beam = std::fs::read(make_project.join("alpha.beam"))
        .expect("pinned erl -make must create alpha.beam");
    std::fs::remove_file(make_project.join("alpha.beam")).expect("remove pinned output");

    let actual = dream_path_command("erl", &path)
        .current_dir(&make_project)
        .args(make_args)
        .env("HOME", &make_home)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .output()
        .expect("run DREAM erl -make");
    let actual_beam = std::fs::read(make_project.join("alpha.beam"))
        .expect("DREAM erl -make must create alpha.beam");

    assert_eq!(
        actual.status.code(),
        expected.status.code(),
        "erl -make status"
    );
    assert_eq!(actual.stdout, expected.stdout, "erl -make stdout");
    assert_eq!(actual.stderr, expected.stderr, "erl -make stderr");
    assert_eq!(actual_beam, expected_beam, "erl -make compiled BEAM");

    std::fs::write(
        make_project.join("beta.erl"),
        "-module(beta).\n-export([value/0]).\nvalue() -> ok.\n",
    )
    .expect("write second Erlang source");
    let expected = std::process::Command::new(otp_root.join("bin/erl"))
        .current_dir(&make_project)
        .args(["-compile", "beta.erl"])
        .env("HOME", &make_home)
        .output()
        .expect("run pinned erl -compile");
    let expected_beam = std::fs::read(make_project.join("beta.beam"))
        .expect("pinned erl -compile must create beta.beam");
    std::fs::remove_file(make_project.join("beta.beam")).expect("remove pinned output");

    let actual = dream_path_command("erl", &path)
        .current_dir(&make_project)
        .args(["-compile", "beta.erl"])
        .env("HOME", &make_home)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .output()
        .expect("run DREAM erl -compile");
    let actual_beam = std::fs::read(make_project.join("beta.beam"))
        .expect("DREAM erl -compile must create beta.beam");

    assert_eq!(
        actual.status.code(),
        expected.status.code(),
        "erl -compile status"
    );
    assert_eq!(actual.stdout, expected.stdout, "erl -compile stdout");
    assert_eq!(actual.stderr, expected.stderr, "erl -compile stderr");
    assert_eq!(actual_beam, expected_beam, "erl -compile compiled BEAM");

    std::fs::write(
        make_project.join("terminal_s_probe.erl"),
        "-module(terminal_s_probe).\n\
         -export([main/1]).\n\
         main(Args) -> io:format(\"args=~p~n\", [Args]), halt().\n",
    )
    .expect("write terminal -S probe");
    let compile = std::process::Command::new(otp_root.join("bin/erlc"))
        .current_dir(&make_project)
        .arg("terminal_s_probe.erl")
        .output()
        .expect("compile terminal -S probe with pinned erlc");
    assert!(compile.status.success(), "pinned erlc: {compile:?}");
    let terminal_args = [
        "-pa",
        ".",
        "-S",
        "terminal_s_probe",
        "main",
        "one",
        "--",
        "-two",
    ];
    let expected = std::process::Command::new(otp_root.join("bin/erl"))
        .current_dir(&make_project)
        .args(terminal_args)
        .env("HOME", &make_home)
        .output()
        .expect("run pinned erl -S");
    let actual = dream_path_command("erl", &path)
        .current_dir(&make_project)
        .args(terminal_args)
        .env("HOME", &make_home)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .output()
        .expect("run DREAM erl -S");
    assert_eq!(
        actual.status.code(),
        expected.status.code(),
        "erl -S status"
    );
    assert_eq!(actual.stdout, expected.stdout, "erl -S stdout");
    assert_eq!(actual.stderr, expected.stderr, "erl -S stderr");

    // `-S mix` is a script lookup in upstream Elixir. DREAM's compatibility
    // names all point to one executable, so it must evaluate the installed
    // script's `Mix.CLI.main()` body directly. Compare the stable task output
    // while allowing each VM to keep its own runtime banner.
    struct MixScriptCase {
        tool: &'static str,
        args: &'static [&'static str],
        stable_line_prefix: &'static str,
    }
    let mix_script_cases = [
        MixScriptCase {
            tool: "elixir",
            args: &["-S", "mix", "--version"],
            stable_line_prefix: "Mix ",
        },
        MixScriptCase {
            tool: "iex",
            args: &[
                "-S",
                "mix",
                "run",
                "--no-mix-exs",
                "-e",
                r#"IO.puts("IEX_MIX_OK"); System.halt(0)"#,
            ],
            stable_line_prefix: "IEX_MIX_OK",
        },
    ];
    let upstream_path = std::env::join_paths(
        [elixir_root.join("bin"), otp_root.join("bin")]
            .into_iter()
            .chain(
                std::env::var_os("PATH")
                    .into_iter()
                    .flat_map(|value| std::env::split_paths(&value).collect::<Vec<_>>()),
            ),
    )
    .expect("construct pinned Elixir PATH");
    for case in mix_script_cases {
        let expected = std::process::Command::new(elixir_root.join("bin").join(case.tool))
            .args(case.args)
            .env("PATH", &upstream_path)
            .output()
            .unwrap_or_else(|error| panic!("run pinned {} {:?}: {error}", case.tool, case.args));
        let actual = dream_path_command(case.tool, &path)
            .args(case.args)
            .output()
            .unwrap_or_else(|error| panic!("run DREAM {} {:?}: {error}", case.tool, case.args));

        let stable_lines = |bytes: &[u8]| {
            String::from_utf8_lossy(bytes)
                .lines()
                .filter(|line| line.starts_with(case.stable_line_prefix))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            actual.status.code(),
            expected.status.code(),
            "{} {:?} status",
            case.tool,
            case.args
        );
        assert_eq!(
            stable_lines(&actual.stdout),
            stable_lines(&expected.stdout),
            "{} {:?} stable stdout",
            case.tool,
            case.args
        );
        assert_eq!(
            actual.stderr, expected.stderr,
            "{} {:?} stderr",
            case.tool, case.args
        );
    }

    // Elixir's shell launchers own their help in wrapper scripts. DREAM keeps
    // the same command shape, option names, value slots, stream, and status,
    // but uses shorter descriptions and states its unsupported modes. This
    // structural comparison avoids vendoring an upstream prose snapshot.
    let upstream_elixir_help = std::process::Command::new(elixir_root.join("bin/elixir"))
        .arg("--help")
        .output()
        .expect("run pinned elixir --help");
    let upstream_elixir_text = String::from_utf8_lossy(&upstream_elixir_help.stderr);
    let upstream_elixir_model = launcher_help_model(&upstream_elixir_text, "elixir");

    struct StructuredHelpCase {
        tool: &'static str,
        args: &'static [&'static str],
        inherits_elixir_options: bool,
    }
    let structured_help_cases = [
        StructuredHelpCase {
            tool: "elixir",
            args: &[],
            inherits_elixir_options: false,
        },
        StructuredHelpCase {
            tool: "elixir",
            args: &["-h"],
            inherits_elixir_options: false,
        },
        StructuredHelpCase {
            tool: "elixir",
            args: &["--help"],
            inherits_elixir_options: false,
        },
        StructuredHelpCase {
            tool: "elixirc",
            args: &[],
            inherits_elixir_options: true,
        },
        StructuredHelpCase {
            tool: "elixirc",
            args: &["-h"],
            inherits_elixir_options: true,
        },
        StructuredHelpCase {
            tool: "elixirc",
            args: &["--help"],
            inherits_elixir_options: true,
        },
        StructuredHelpCase {
            tool: "iex",
            args: &["-h"],
            inherits_elixir_options: true,
        },
        StructuredHelpCase {
            tool: "iex",
            args: &["--help"],
            inherits_elixir_options: true,
        },
    ];
    for case in structured_help_cases {
        let tool = case.tool;
        let args = case.args;
        let upstream = elixir_root.join("bin").join(tool);
        let expected = std::process::Command::new(&upstream)
            .args(args)
            .output()
            .unwrap_or_else(|e| panic!("run {} {args:?}: {e}", upstream.display()));
        let actual = dream_path_command(tool, &path)
            .args(args)
            .output()
            .unwrap_or_else(|e| panic!("run DREAM {tool} {args:?}: {e}"));

        assert_eq!(
            actual.status.code(),
            expected.status.code(),
            "{tool} {args:?} help status"
        );
        assert_eq!(
            actual.stdout.is_empty(),
            expected.stdout.is_empty(),
            "{tool} {args:?} help stdout placement"
        );
        assert_eq!(
            actual.stderr.is_empty(),
            expected.stderr.is_empty(),
            "{tool} {args:?} help stderr placement"
        );

        let expected_body = if expected.stdout.is_empty() {
            &expected.stderr
        } else {
            &expected.stdout
        };
        let actual_body = if actual.stdout.is_empty() {
            &actual.stderr
        } else {
            &actual.stdout
        };
        let expected_text = String::from_utf8_lossy(expected_body);
        let actual_text = String::from_utf8_lossy(actual_body);
        let expected_model = launcher_help_model(&expected_text, tool);
        let actual_model = launcher_help_model(&actual_text, tool);
        let expected_options = if case.inherits_elixir_options {
            merge_help_options(&[&expected_model, &upstream_elixir_model])
        } else {
            expected_model.options.clone()
        };

        assert_eq!(
            actual_model.usage_tail, expected_model.usage_tail,
            "{tool} {args:?} usage arguments"
        );
        assert_eq!(
            actual_model.options, expected_options,
            "{tool} {args:?} option names or value slots"
        );
        if tool == "iex" {
            for default in [".iex.exs", "~/.iex.exs"] {
                assert!(
                    expected_text.contains(default) && actual_text.contains(default),
                    "{tool} {args:?} must document the {default} startup default"
                );
            }
        }
    }

    // Namespaced commands are DREAM documentation, not byte-for-byte launcher
    // replicas. Their option inventories must still cover the pinned tools.
    let upstream_erlc = std::process::Command::new(otp_root.join("bin/erlc"))
        .arg("-help")
        .output()
        .expect("run pinned erlc -help");
    let dream_erlc = std::process::Command::new(assert_cmd::cargo::cargo_bin("dreamvm"))
        .args(["erlc", "--help"])
        .output()
        .expect("run namespaced erlc help");
    let upstream_erlc_text = String::from_utf8_lossy(&upstream_erlc.stderr);
    let dream_erlc_text = String::from_utf8_lossy(&dream_erlc.stdout);
    assert_eq!(
        launcher_help_model(&dream_erlc_text, "dreamvm erlc").options,
        launcher_help_model(&upstream_erlc_text, "erlc").options,
        "namespaced erlc option names or value slots"
    );

    for (tool, upstream_arg) in [("ct_run", "-help"), ("typer", "--help")] {
        let ct_epmd = (tool == "ct_run").then(|| {
            dreamvm_test::toolchain::SpawnedEpmd::start(&otp_root, reserve_port())
                .expect("start private epmd for pinned ct_run -help")
        });
        let mut expected_cmd = std::process::Command::new(otp_root.join("bin").join(tool));
        expected_cmd.arg(upstream_arg);
        if let Some(ref epmd_guard) = ct_epmd {
            expected_cmd.env("ERL_EPMD_PORT", epmd_guard.port().to_string());
        }
        let expected = output_with_open_stdin(&mut expected_cmd)
            .unwrap_or_else(|e| panic!("run pinned {tool} {upstream_arg}: {e}"));
        let actual = std::process::Command::new(assert_cmd::cargo::cargo_bin("dreamvm"))
            .args([tool, "--help"])
            .output()
            .unwrap_or_else(|e| panic!("run namespaced {tool} help: {e}"));
        let expected_body = if expected.stdout.is_empty() {
            &expected.stderr
        } else {
            &expected.stdout
        };
        let actual_body = if actual.stdout.is_empty() {
            &actual.stderr
        } else {
            &actual.stdout
        };
        assert_eq!(
            launcher_flag_names(&String::from_utf8_lossy(actual_body)),
            launcher_flag_names(&String::from_utf8_lossy(expected_body)),
            "namespaced {tool} flag inventory (expected stdout={}, stderr={})",
            String::from_utf8_lossy(&expected.stdout),
            String::from_utf8_lossy(&expected.stderr),
        );
    }

    // Gleam is a build-time producer, not a runtime launcher. Lock the one
    // command DREAM relies on to the selected Gleam release without claiming
    // the rest of Gleam's CLI as DREAM commands.
    let gleam_export = std::process::Command::new(&gleam)
        .args(["export", "--help"])
        .output()
        .expect("run pinned gleam export --help");
    assert!(gleam_export.status.success());
    let gleam_export_help = String::from_utf8_lossy(&gleam_export.stdout);
    assert!(
        gleam_export_help.contains("erlang-shipment"),
        "pinned Gleam no longer exposes erlang-shipment"
    );
    let dream_build = std::process::Command::new(assert_cmd::cargo::cargo_bin("dreamvm"))
        .args(["build", "--help"])
        .output()
        .expect("run dreamvm build --help");
    assert!(dream_build.status.success());
    let dream_build_help = String::from_utf8_lossy(&dream_build.stdout);
    let dream_build_words = dream_build_help
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(dream_build_help.contains("gleam export erlang-shipment"));
    assert!(
        dream_build_words
            .contains("Omitted rebar3 and Gleam tools use the versions pinned by DREAM")
    );
    assert!(
        dream_build_words
            .contains("imports a matching host executable or downloads a checked official release")
    );
    assert!(dream_build_words.contains("persistent content-addressed cache"));
    assert!(dream_build_words.contains("Later builds reuse the verified object"));
    assert!(dream_build_words.contains("An explicit `tool` remains a build-host override"));
    assert!(
        dream_build_words.contains("resulting executable contains the produced OTP applications")
    );
    assert!(dream_build_words.contains("not the producer tools"));

    // The namespaced guide is deliberately shorter than OTP's prose, but its
    // option inventory must remain a subset of the pinned parser's public
    // surface. Launcher-only --shell is checked separately by the fast test.
    let upstream_dialyzer_help = std::process::Command::new(otp_root.join("bin/dialyzer"))
        .arg("--help")
        .output()
        .expect("run pinned Dialyzer help");
    let namespaced_dialyzer_help =
        std::process::Command::new(assert_cmd::cargo::cargo_bin("dreamvm"))
            .args(["dialyzer", "--help"])
            .output()
            .expect("run namespaced Dialyzer help");
    let upstream_help = String::from_utf8_lossy(&upstream_dialyzer_help.stdout);
    let namespaced_help = String::from_utf8_lossy(&namespaced_dialyzer_help.stdout);
    for option in DIALYZER_OTP29_OPTIONS {
        assert!(
            help_mentions_option(&upstream_help, option),
            "pinned Dialyzer no longer documents {option}"
        );
        assert!(
            help_mentions_option(&namespaced_help, option),
            "DREAM Dialyzer guide omits {option}"
        );
    }

    // `erl -version` is a successful stderr query in OTP. DREAM retains that
    // process contract but names itself instead of counterfeiting an ERTS
    // version string.
    let upstream = otp_root.join("bin/erl");
    let expected = std::process::Command::new(&upstream)
        .arg("-version")
        .output()
        .expect("run pinned erl -version");
    let actual = dream_path_command("erl", &path)
        .arg("-version")
        .output()
        .expect("run DREAM erl -version");
    assert_eq!(actual.status.code(), expected.status.code());
    assert!(actual.stdout.is_empty());
    assert_eq!(actual.stdout, expected.stdout);
    assert!(!expected.stderr.is_empty());
    let actual_version = String::from_utf8_lossy(&actual.stderr);
    assert!(actual_version.starts_with("DREAM emulator version "));
    assert!(actual_version.contains("(OTP-"));
    assert!(actual_version.contains(" compatible)"));

    // Elixir and Mix report their own version after the host VM banner. DREAM
    // identifies itself there instead of claiming to be ERTS; the tool-owned
    // version output that follows must remain exact.
    for (tool, upstream) in [
        ("elixir", elixir_root.join("bin/elixir")),
        ("elixirc", elixir_root.join("bin/elixirc")),
        ("iex", elixir_root.join("bin/iex")),
        ("mix", elixir_root.join("bin/mix")),
    ] {
        let expected = std::process::Command::new(&upstream)
            .arg("--version")
            .output()
            .unwrap_or_else(|e| panic!("run {} --version: {e}", upstream.display()));
        let actual = dream_path_command(tool, &path)
            .arg("--version")
            .output()
            .unwrap_or_else(|e| panic!("run DREAM {tool} --version: {e}"));
        assert_eq!(
            actual.status.code(),
            expected.status.code(),
            "{tool} version status"
        );
        assert_eq!(
            after_vm_banner(&actual.stdout),
            after_vm_banner(&expected.stdout)
        );
        assert_eq!(actual.stderr, expected.stderr, "{tool} version stderr");
    }

    // Mix accepts both short and long top-level version shortcuts. The short
    // form is easy to omit because the usage prose only names `--version`.
    let upstream = elixir_root.join("bin/mix");
    let expected = std::process::Command::new(&upstream)
        .arg("-v")
        .output()
        .expect("run pinned mix -v");
    let actual = dream_path_command("mix", &path)
        .arg("-v")
        .output()
        .expect("run DREAM mix -v");
    assert_eq!(actual.status.code(), expected.status.code());
    assert_eq!(
        after_vm_banner(&actual.stdout),
        after_vm_banner(&expected.stdout)
    );
    assert_eq!(actual.stderr, expected.stderr);

    // Both runtimes prepend their own VM banner to ct_run. Both also start the
    // shell at init's `{progress, started}`, before `-s ct_run script_start`
    // runs, so each gets the same live stdin and the same normalization of
    // that Eshell race; the help text and stderr after it are exact.
    let upstream = otp_root.join("bin/ct_run");
    let ct_workdir = tempfile::TempDir::new().expect("create ct_run help workdir");
    assert!(
        upstream.is_file(),
        "missing pinned launcher: {}",
        upstream.display()
    );
    let expected_ct_epmd = dreamvm_test::toolchain::SpawnedEpmd::start(&otp_root, reserve_port())
        .expect("start private epmd for pinned ct_run -help");
    let expected = output_with_open_stdin(
        std::process::Command::new(&upstream)
            .arg("-help")
            .current_dir(ct_workdir.path())
            .env("ERL_EPMD_PORT", expected_ct_epmd.port().to_string()),
    )
    .expect("run pinned ct_run -help");
    drop(expected_ct_epmd);
    let actual_ct_epmd = dreamvm_test::toolchain::SpawnedEpmd::start(&otp_root, reserve_port())
        .expect("start private epmd for DREAM ct_run -help");
    let mut actual_command = dream_path_command("ct_run", &path);
    actual_command
        .arg("-help")
        .current_dir(ct_workdir.path())
        .env("ERL_EPMD_PORT", actual_ct_epmd.port().to_string());
    let actual = output_with_open_stdin(&mut actual_command).expect("run DREAM ct_run -help");
    drop(actual_ct_epmd);
    assert_eq!(
        actual.status.code(),
        expected.status.code(),
        "ct_run status"
    );
    assert_eq!(
        strip_ct_run_eshell_race(after_vm_banner(&actual.stdout)),
        strip_ct_run_eshell_race(after_vm_banner(&expected.stdout)),
        "ct_run stdout after VM banner"
    );
    assert_eq!(actual.stderr, expected.stderr, "ct_run stderr");

    // `erl -help` is not a help alias. OTP starts its ordinary shell, consumes
    // non-TTY stdin, and exits cleanly when that input is already at EOF.
    // Bound both real subprocesses so DREAM's historical idle shell becomes a
    // deterministic failure rather than hanging the compatibility suite.
    let upstream = otp_root.join("bin/erl");
    let mut expected_command = std::process::Command::new(&upstream);
    expected_command
        .arg("-help")
        .stdin(std::process::Stdio::null());
    let expected = command_output_with_timeout(
        expected_command,
        std::time::Duration::from_secs(10),
        "pinned erl -help on non-TTY EOF",
    );
    let mut actual_command = dream_path_command("erl", &path);
    actual_command
        .arg("-help")
        .stdin(std::process::Stdio::null());
    let actual = command_output_with_timeout(
        actual_command,
        std::time::Duration::from_secs(10),
        "DREAM erl -help on non-TTY EOF",
    );
    assert_eq!(actual.status.code(), expected.status.code(), "erl status");
    assert_eq!(actual.stderr, expected.stderr, "erl stderr");
}

/// A distributable application is one executable, not a directory full of
/// handwritten wrappers. BEAM code must still be able to find and launch the
/// language-tool entry points supplied by that executable. This smoke test
/// covers command discovery; `dream_build_child_tools` exercises a generated
/// application's Mix alias and real child project work.
#[cfg(unix)]
#[test]
#[ignore = "boots nested Elixir/Mix runtimes; run as a strict compatibility check"]
fn compatibility_single_binary_exposes_child_tool_entry_points() {
    let isolated_home = tempfile::TempDir::new().expect("create isolated child-tool home");
    let expression = r#"
path = System.find_executable("mix") || raise "mix is not discoverable"
{output, 0} = System.cmd("mix", ["--version"], stderr_to_stdout: true)
unless String.contains?(output, "Mix"), do: raise "unexpected mix output: #{inspect(output)}"
IO.puts("DREAM_SELF_MIX=" <> path)
IO.puts("DREAM_SELF_MIX_CHILD_OK")
"#;

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut command = std::process::Command::new(bin);
    command
        .args(["elixir", "-e", expression])
        // Prove this does not accidentally find a developer's installed Mix.
        .env("PATH", "/usr/bin:/bin")
        // Inherited mode must supply a private HOME when the process has none;
        // Mix requires one even when MIX_HOME and HEX_HOME are explicit.
        .env_remove("HOME")
        .env("MIX_HOME", isolated_home.path().join("mix"))
        .env("HEX_HOME", isolated_home.path().join("hex"))
        .env_remove("DREAMVM_OTP_ROOT")
        .env_remove("DREAMVM_ELIXIR_ROOT");
    let output = command_output_with_timeout(
        command,
        std::time::Duration::from_secs(60),
        "single DREAM binary spawning its own mix entry point",
    );

    assert!(
        output.status.success(),
        "nested Mix command failed\nstdout:\n{}\nstderr:\n{}",
        output.stdout,
        output.stderr
    );
    assert!(
        output.stdout.contains("DREAM_SELF_MIX="),
        "{}",
        output.stdout
    );
    assert!(
        output.stdout.contains("DREAM_SELF_MIX_CHILD_OK"),
        "{}",
        output.stdout
    );
}

/// A hermetic VM drops the host environment without making DREAM's bundled
/// language tools disappear. An explicitly supplied PATH remains available
/// after DREAM's private tool directory.
#[cfg(unix)]
#[test]
fn beam_env_empty_keeps_self_tools_ahead_of_an_explicit_path() {
    let explicit_path = tempfile::TempDir::new().expect("create explicit BEAM path");
    let expression = format!(
        r#"
HostOnly = os:getenv("HOST_ONLY"),
ExplicitValue = os:getenv("EXPLICIT"),
PathValue = os:getenv("PATH"),
Entries = case PathValue of
    false -> [];
    _ -> string:split(PathValue, ":", all)
end,
{{Tools, Explicit}} = case Entries of
    [ToolEntry, ExplicitEntry] -> {{ToolEntry, ExplicitEntry}};
    _ -> {{"", ""}}
end,
Home = os:getenv("HOME"),
Mix = os:find_executable("mix"),
Ok = HostOnly =:= false
     andalso ExplicitValue =:= "kept"
     andalso Explicit =:= "{explicit}"
     andalso is_list(Home)
     andalso filename:dirname(Tools) =:= filename:dirname(Home)
     andalso is_list(Mix)
     andalso lists:prefix(Tools ++ "/", Mix),
io:format("HERMETIC_ENV host=~p explicit=~p path=~p home=~p mix=~p~n",
          [HostOnly, ExplicitValue, PathValue, Home, Mix]),
case Ok of
    true -> io:format("HERMETIC_SELF_TOOLS=~ts~n", [Mix]), halt(0);
    false -> halt(19)
end
"#,
        explicit = explicit_path.path().display()
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut command = std::process::Command::new(bin);
    command
        .args([
            "erl",
            "--beam-env",
            "empty",
            "--beam-env-set",
            "EXPLICIT=kept",
            "--beam-env-set",
        ])
        .arg(format!("PATH={}", explicit_path.path().display()))
        .args(["--", "-noshell", "-eval", &expression])
        .env_clear()
        .env("HOST_ONLY", "must-not-leak")
        .env("PATH", "/host/path/must-not-leak");
    let output = command_output_with_timeout(
        command,
        std::time::Duration::from_secs(30),
        "hermetic VM discovering its own Mix entry point",
    );

    assert!(
        output.status.success(),
        "hermetic child-tool probe failed\nstdout:\n{}\nstderr:\n{}",
        output.stdout,
        output.stderr
    );
    assert!(output.stdout.contains("HERMETIC_SELF_TOOLS="));
    assert!(!output.stdout.contains("/host/path/must-not-leak"));
}
