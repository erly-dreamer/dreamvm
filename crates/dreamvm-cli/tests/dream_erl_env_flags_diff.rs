//! Exact erlexec environment-source differential against pinned OTP 29.
//!
//! The launcher owns the merge before a VM exists. These tests compare the
//! resulting init arguments and plain arguments, including recursive
//! `-args_file` expansion and `-extra` collection, rather than testing a
//! reimplementation of the expected order.

#![cfg(unix)]

mod support;

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn dream_bin() -> PathBuf {
    let binary = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(
        binary.is_file(),
        "missing DREAM binary: {}",
        binary.display()
    );
    binary
}

fn dream_erl(directory: &Path) -> PathBuf {
    let erl = directory.join("erl");
    symlink(dream_bin(), &erl).expect("create DREAM erl compatibility link");
    erl
}

fn pinned_erl() -> Option<(PathBuf, PathBuf)> {
    let root = support::otp_root()?;
    let erl = support::tool_bin(&root, "erl");
    Some((erl, root))
}

struct Sources {
    aflags: String,
    flags: String,
    zflags: String,
}

fn run_order_probe(
    launcher: &Path,
    prefix: &[&str],
    otp_root: &Path,
    command_file: &Path,
    sources: &Sources,
) -> Output {
    let expression = "io:format(\"~0tp~n\", [{init:get_argument('S'),init:get_argument(order),init:get_plain_arguments()}]),halt().";
    Command::new(launcher)
        .args(prefix)
        .args(["-noshell", "-order", "command", "-args_file"])
        .arg(command_file)
        .args(["-eval", expression, "-extra", "command extra"])
        .env("ERL_AFLAGS", &sources.aflags)
        .env("ERL_FLAGS", &sources.flags)
        .env("ERL_ZFLAGS", &sources.zflags)
        .env_remove("ERL_OTP17_FLAGS")
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off")
        .output()
        .expect("run erlexec environment-order probe")
}

#[test]
fn environment_order_and_args_file_extra_match_pinned_otp() {
    let Some((otp_erl, otp_root)) = pinned_erl() else {
        return;
    };
    let directory = support::tempdir("erl-env-order");
    let aflags_file = directory.join("aflags.args");
    let command_file = directory.join("command.args");
    let flags_file = directory.join("flags.args");
    let nested_file = directory.join("nested.args");

    std::fs::write(
        &aflags_file,
        "-order aflags_file # ignored args-file comment\n-extra 'aflags file extra'\n",
    )
    .expect("write ERL_AFLAGS args file");
    std::fs::write(
        &command_file,
        "-order command_file\n-extra 'command file extra'\n",
    )
    .expect("write command-line args file");
    std::fs::write(
        &nested_file,
        "-order flags_nested\n-extra 'flags nested extra'\n",
    )
    .expect("write nested args file");
    std::fs::write(
        &flags_file,
        format!(
            "-order flags_file\n-args_file {}\n-extra 'flags file extra'\n",
            nested_file.display()
        ),
    )
    .expect("write ERL_FLAGS args file");

    let sources = Sources {
        aflags: format!(
            "-S environment_flag -order aflags -args_file {} -extra 'aflags extra'",
            aflags_file.display()
        ),
        flags: format!(
            "-order flags -args_file {} -extra 'flags extra'",
            flags_file.display()
        ),
        zflags: "-order zflags -extra 'zflags extra'".to_owned(),
    };

    let expected = run_order_probe(&otp_erl, &[], &otp_root, &command_file, &sources);
    let actual = run_order_probe(
        &dream_erl(&directory),
        &[],
        &otp_root,
        &command_file,
        &sources,
    );
    let namespaced = run_order_probe(&dream_bin(), &["erl"], &otp_root, &command_file, &sources);

    assert!(
        expected.status.success(),
        "pinned OTP oracle failed: {:?}\n{}",
        expected.status,
        String::from_utf8_lossy(&expected.stderr)
    );
    assert_eq!(
        actual.status.code(),
        expected.status.code(),
        "linked erl status"
    );
    assert_eq!(actual.stdout, expected.stdout, "linked erl stdout");
    assert_eq!(actual.stderr, expected.stderr, "linked erl stderr");
    assert_eq!(
        namespaced.status.code(),
        expected.status.code(),
        "namespaced erl status"
    );
    assert_eq!(namespaced.stdout, expected.stdout, "namespaced erl stdout");
    assert_eq!(namespaced.stderr, expected.stderr, "namespaced erl stderr");
    assert_eq!(
        String::from_utf8_lossy(&actual.stdout).trim(),
        "{{ok,[[\"environment_flag\"]]},{ok,[[\"aflags\"],[\"aflags_file\"],[\"command\"],[\"command_file\"],[\"flags\"],[\"flags_file\"],[\"flags_nested\"],[\"zflags\"]]},[\"aflags file extra\",\"aflags extra\",\"command file extra\",\"command extra\",\"flags nested extra\",\"flags file extra\",\"flags extra\",\"zflags extra\"]}"
    );
}

#[test]
fn unsupported_environment_flag_is_not_silently_ignored() {
    let directory = support::tempdir("erl-env-unsupported");
    let run = |launcher: &Path, prefix: &[&str]| {
        Command::new(launcher)
            .args(prefix)
            .args(["-noshell"])
            .env("ERL_AFLAGS", "-no_epmd -proto_dist custom_dist")
            .env_remove("ERL_FLAGS")
            .env_remove("ERL_ZFLAGS")
            .env_remove("ERL_OTP17_FLAGS")
            .output()
            .expect("run unsupported environment flag probe")
    };

    for output in [
        run(&dream_erl(&directory), &[]),
        run(&dream_bin(), &["erl"]),
    ] {
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("flag '-no_epmd' not yet supported"),
            "unsupported ERL_AFLAGS option must fail clearly: {stderr}"
        );
    }
}
