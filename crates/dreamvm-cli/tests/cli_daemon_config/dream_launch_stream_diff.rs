//! The launch as one stream of raw arguments, against pinned OTP.
//!
//! `vm.args`, the flag variables and the command line are read once, as bytes,
//! and every consumer sees the same flags. Arguments that are not UTF-8 run
//! under `LC_ALL=C`, where OTP takes each byte as one Latin-1 character.

#[allow(unused_imports)]
use crate::support;

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

const FLAG_VARIABLES: [&str; 4] = ["ERL_OTP29_FLAGS", "ERL_AFLAGS", "ERL_FLAGS", "ERL_ZFLAGS"];

fn run(command: &mut Command) -> Output {
    support::output_bounded(
        command.env("DREAMVM_LOG", "off").env("RUST_LOG", "off"),
        Duration::from_secs(20),
    )
}

/// Pinned OTP's `erl` and `dreamvm erl`, with no inherited flags.
fn launchers(otp_root: &Path) -> [Command; 2] {
    let mut dream = Command::new(support::dream_bin());
    dream.arg("erl").env("DREAMVM_OTP_ROOT", otp_root);
    let mut launchers = [Command::new(support::tool_bin(otp_root, "erl")), dream];
    for launcher in &mut launchers {
        for variable in FLAG_VARIABLES {
            launcher.env_remove(variable);
        }
        launcher.env("ERL_CRASH_DUMP_SECONDS", "0");
    }
    launchers
}

fn text(output: &Output) -> String {
    format!(
        "{}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// The probe's `OUT=` line.
fn result_line(label: &str, stdout: &str, detail: &str) -> String {
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("OUT=").map(str::to_owned))
        .unwrap_or_else(|| panic!("{label}: no result: {detail}"))
}

/// Asserts that both outputs succeeded with the same `OUT=` line, and returns it.
fn same_line(label: &str, outputs: &[Output; 2]) -> String {
    let [otp, dream] = outputs.each_ref().map(|output| {
        result_line(
            label,
            &String::from_utf8_lossy(&output.stdout),
            &text(output),
        )
    });
    assert_eq!(dream, otp, "{label}");
    dream
}

fn compile_probe(otp_root: &Path, directory: &Path) {
    let source = directory.join("launch_probe.erl");
    std::fs::write(
        &source,
        "-module(launch_probe).\n-export([main/1, '--'/1, '\\\\--'/1]).\n\
         main(Args) -> report(main, Args).\n\
         '--'(Args) -> report(plain, Args).\n\
         '\\\\--'(Args) -> report(escaped, Args).\n\
         report(Function, Args) ->\n\
             {current_stacktrace, Stack} = process_info(self(), current_stacktrace),\n\
             Cached = lists:any(fun(Frame) -> element(2, Frame) =:= run_cached_erl end, Stack),\n\
             io:format(\"CACHED=~w~nOUT=~w~n\", [Cached, {Function, Args}]), halt().\n",
    )
    .expect("write probe source");
    let compiled = run(Command::new(support::tool_bin(otp_root, "erlc"))
        .arg("-o")
        .arg(directory)
        .arg(source));
    assert!(compiled.status.success(), "{}", text(&compiled));
}

#[test]
fn arguments_that_are_not_utf8_reach_the_guest_byte_for_byte() {
    let otp_root = support::otp_root().expect("pinned OTP");
    let directory = support::tempdir("raw-launch");
    let raw = directory.join(OsStr::from_bytes(b"caf\xe9"));
    std::fs::create_dir(&raw).expect("create a directory whose name is not UTF-8");
    compile_probe(&otp_root, &directory);
    std::fs::copy(
        directory.join("launch_probe.beam"),
        raw.join("launch_probe.beam"),
    )
    .expect("copy probe");
    let config = raw.join("raw.config");
    std::fs::write(&config, "[{kernel, [{seen, yes}]}].\n").expect("write configuration");
    let expression = "io:format(\"OUT=~w~n\", [{lists:last(element(2,init:get_argument(config))), \
                      application:get_env(kernel,seen), code:which(launch_probe), \
                      os:getenv(\"RAW_FLAG\"), init:get_plain_arguments()}]), halt().";

    let outputs = launchers(&otp_root).map(|mut launcher| {
        run(launcher
            .args(["-noshell", "-config"])
            .arg(&config)
            .arg("-pa")
            .arg(&raw)
            .args(["-env", "RAW_FLAG"])
            .arg(OsStr::from_bytes(b"v\xfe"))
            .args(["-eval", expression, "-extra"])
            .arg(OsStr::from_bytes(b"x\xff"))
            .env("LC_ALL", "C"))
    });
    let line = same_line("erl", &outputs);
    assert!(
        line.contains("{ok,yes}") && line.contains("[118,254]") && line.ends_with("[[120,255]]}"),
        "{line}"
    );

    // So does the OTP root, from `-root` and from `DREAMVM_OTP_ROOT`.
    let root = raw.join("otp");
    std::os::unix::fs::symlink(&otp_root, &root).expect("link the OTP root");
    let root_expression = "{ok,[[Root]]}=init:get_argument(root), Root=code:root_dir(), \
                      true=lists:prefix(Root, code:lib_dir(stdlib)), \
                      io:format(\"OUT=~w~n\", [Root]), halt().";
    let expected = format!("{:?}", root.as_os_str().as_bytes()).replace(", ", ",");
    for option in ["-root", "DREAMVM_OTP_ROOT"] {
        let [_, mut dream] = launchers(&otp_root);
        if option == "-root" {
            dream.env_remove("DREAMVM_OTP_ROOT").arg(option).arg(&root);
        } else {
            dream.env(option, &root);
        }
        let output = run(dream
            .args(["-noshell", "-eval", root_expression])
            .env("LC_ALL", "C"));
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(result_line(option, &stdout, &text(&output)), expected);
    }

    // The daemon's own options carry the same bytes.
    let vm_args = raw.join("vm.args");
    std::fs::write(&vm_args, "-noshell\n").expect("write vm.args");
    let mut assignment = OsString::from("RAW_FLAG=");
    assignment.push(OsStr::from_bytes(b"v\xfe"));
    let daemon = run(Command::new(support::dream_bin())
        .arg("daemon")
        .arg("--vm-args")
        .arg(&vm_args)
        .arg("--sys-config")
        .arg(&config)
        .arg("--beam-env-set")
        .arg(assignment)
        .arg("--")
        .arg("-pa")
        .arg(&raw)
        .args(["-eval", expression, "-extra"])
        .arg(OsStr::from_bytes(b"x\xff"))
        .current_dir(&directory)
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("LC_ALL", "C"));
    let stdout = String::from_utf8_lossy(&daemon.stdout);
    assert!(
        stdout.lines().any(|out| out == format!("OUT={line}")),
        "{}",
        text(&daemon)
    );
}

#[test]
fn vm_args_option_and_args_file_are_the_same_flag_source() {
    let otp_root = support::otp_root().expect("pinned OTP");
    let directory = support::tempdir("vm-args-source");
    let expression = "io:format(\"OUT=~w~n\", [{os:getenv(\"FROM_FILE\"), init:get_argument('S'), \
                      init:get_argument(order), init:get_plain_arguments(), \
                      application:get_env(kernel,seen)}]), halt().";
    let file = directory.join("vm.args");

    let fixtures: [(&str, &[u8]); 2] = [
        ("C.UTF-8", "-env FROM_FILE café\n".as_bytes()),
        ("C", b"-env FROM_FILE caf\xe9\n"),
    ];
    for (locale, environment) in fixtures {
        let mut contents = environment.to_vec();
        contents.extend_from_slice(
            b"-noshell\n-order file\n-configfd 0\n-S file_flag\n-extra file_extra\n",
        );
        std::fs::write(&file, &contents).expect("write vm.args");
        let launch = |[otp, dream]: [Command; 2], engine: &str, option: &str| {
            let mut launcher = if engine == "otp" { otp } else { dream };
            launcher
                .arg(option)
                .arg(&file)
                .args(["-order", "command", "-eval", expression])
                .env("DREAMVM_LOG", "off")
                .env("LC_ALL", locale);
            let mut child =
                support::spawn_bounded_with_input(&mut launcher, b"[{kernel, [{seen, yes}]}].\n");
            child.close_stdin();
            let run = child.wait(Duration::from_secs(20));
            let label = format!("{engine} {option} {locale}");
            result_line(&label, &run.stdout, &run.combined())
        };
        let expected = launch(launchers(&otp_root), "otp", "-args_file");
        assert!(expected.ends_with("{ok,yes}}"), "{expected}");
        for option in ["-args_file", "--vm-args"] {
            let actual = launch(launchers(&otp_root), "dream", option);
            assert_eq!(actual, expected, "{option} {locale}");
        }
    }

    // A flag at the end of the file cannot take its operand from the command line.
    std::fs::write(&file, "-env NAME\n").expect("write malformed vm.args");
    for option in ["-args_file", "--vm-args"] {
        let [_, mut dream] = launchers(&otp_root);
        let refused = run(dream.arg(option).arg(&file).arg("value"));
        assert!(!refused.status.success(), "{option}: {}", text(&refused));
        assert!(
            String::from_utf8_lossy(&refused.stderr).contains("-env requires NAME and VALUE"),
            "{option}: {}",
            text(&refused)
        );
    }
}

/// The snapshots under a private `XDG_CACHE_HOME`, with their write times.
fn boot_snapshots(cache: &Path) -> Vec<(OsString, std::time::SystemTime)> {
    let Ok(users) = std::fs::read_dir(cache.join("dreamvm/boot-cache")) else {
        return Vec::new();
    };
    users
        .flat_map(|user| std::fs::read_dir(user.expect("cache entry").path()).expect("user cache"))
        .map(|snapshot| {
            let snapshot = snapshot.expect("snapshot entry");
            let written = snapshot.metadata().and_then(|meta| meta.modified());
            (snapshot.file_name(), written.expect("snapshot write time"))
        })
        .collect()
}

#[test]
fn terminal_s_passes_both_separator_spellings_as_otp_does() {
    let otp_root = support::otp_root().expect("pinned OTP");
    let directory = support::tempdir("terminal-s-separators");
    compile_probe(&otp_root, &directory);
    let tail = ["-S", "launch_probe", "main", "a", "--", "\\--", "b"];
    let tails = [
        (&tail[..], "{main,[[97],[45,45],[45,45],[98]]}"),
        // In the function's place, both spellings name `'\\--'`.
        (
            &["-S", "launch_probe", "--", "--", "a"],
            "{escaped,[[45,45],[97]]}",
        ),
        (&["-S", "launch_probe", "\\--"], "{escaped,[]}"),
    ];
    // The probe loads from the working directory: a `-pa` would bypass the boot cache.
    for (tail, expected) in tails {
        let outputs = launchers(&otp_root)
            .map(|mut launcher| run(launcher.arg("-noshell").args(tail).current_dir(&directory)));
        assert_eq!(same_line("-S", &outputs), expected, "{tail:?}");
    }

    // After an earlier source's `-extra`, OTP takes `-S` and its tail as plain arguments.
    let expression = "io:format(\"OUT=~p~n\", [init:get_plain_arguments()]), halt().";
    let outputs = launchers(&otp_root).map(|mut launcher| {
        run(launcher
            .env("ERL_AFLAGS", "-extra x")
            .args(["-noshell", "-eval", expression])
            .args(tail))
    });
    let plain = same_line("-extra before -S", &outputs);

    // The embedded OTP boots from the snapshot that the cold boot stores.
    let cache = directory.join("cache");
    let mut stored = Vec::new();
    for boot in ["cold", "cached", "uncached"] {
        let dream = |extra: &str| {
            let [_, mut dream] = launchers(&otp_root);
            dream
                .env_remove("DREAMVM_OTP_ROOT")
                .env_remove("DREAMVM_BOOT_CACHE_DIR")
                .env("XDG_CACHE_HOME", &cache)
                // A `.erlang` in the home directory would bypass the cache.
                .env("HOME", &*directory)
                .env("ERL_AFLAGS", extra)
                .current_dir(&directory);
            if boot == "uncached" {
                dream.env("DREAMVM_NO_BOOT_CACHE", "1");
            } else {
                dream.env_remove("DREAMVM_NO_BOOT_CACHE");
            }
            dream
        };
        let after_extra = run(dream("-extra x")
            .args(["-noshell", "-eval", expression])
            .args(tail));
        let stdout = String::from_utf8_lossy(&after_extra.stdout);
        assert_eq!(stdout.trim(), format!("OUT={plain}"), "{boot}");

        for (tail, expected) in tails {
            let started = run(dream("").arg("-noshell").args(tail));
            assert_eq!(
                String::from_utf8_lossy(&started.stdout).trim(),
                format!("CACHED={}\nOUT={expected}", boot != "uncached"),
                "{boot} {tail:?}: {}",
                text(&started)
            );
        }
        let snapshots = boot_snapshots(&cache);
        assert_eq!(snapshots.len(), 1, "{boot}");
        if boot == "cold" {
            stored = snapshots;
        } else {
            assert_eq!(snapshots, stored, "{boot}: the snapshot was replaced");
        }
    }
}

#[test]
fn line_breakpoint_flag_accepts_only_otps_spelling() {
    let otp_root = support::otp_root().expect("pinned OTP");
    let cases: [(&[&str], bool); 5] = [
        (&["+Dibpl", "true"], true),
        (&["+Dibpl", "false"], true),
        (&["+Dibplfalse"], false),
        (&["+Dibpl", "bogus"], false),
        (&["+Dibpl"], false),
    ];
    for (flags, accepted) in cases {
        let [otp, dream] = launchers(&otp_root).map(|mut launcher| {
            run(launcher
                .args(["-noshell", "-eval", "halt()."])
                .args(flags)
                .stdin(std::process::Stdio::null()))
        });
        assert_eq!(otp.status.success(), accepted, "{flags:?}: {}", text(&otp));
        assert_eq!(
            dream.status.code(),
            otp.status.code(),
            "{flags:?}: {}",
            text(&dream)
        );
    }
}

/// With the process confined to one CPU, `+S` and `+SDcpu` still count the
/// configured CPUs separately from the available ones.
#[cfg(target_os = "linux")]
#[test]
fn scheduler_counts_match_otp_under_a_constrained_affinity() {
    let otp_root = support::otp_root().expect("pinned OTP");
    let status = std::fs::read_to_string("/proc/self/status").expect("read process status");
    let cpu: String = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .expect("allowed CPUs")
        .trim()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    let expression = "io:format(\"OUT=~w~n\", [[erlang:system_info(Item) || Item <- [schedulers, \
                      schedulers_online, dirty_cpu_schedulers, dirty_cpu_schedulers_online]]]), \
                      halt().";
    let cases: [&[&str]; 6] = [
        &[],
        &["+S", "-1"],
        &["+S", "4:2"],
        &["+SDcpu", "-1"],
        &["+SDcpu", "1:1"],
        &["+SP", "50:100"],
    ];
    for flags in cases {
        let [otp, dream] = launchers(&otp_root).map(|launcher| {
            let mut confined = Command::new("taskset");
            confined
                .args(["-c", &cpu])
                .arg(launcher.get_program())
                .args(launcher.get_args())
                .args(flags)
                .args(["-noshell", "-eval", expression])
                .env("DREAMVM_SCHEDULERS_NO_TEST_PIN", "1");
            for (name, value) in launcher.get_envs() {
                match value {
                    Some(value) => confined.env(name, value),
                    None => confined.env_remove(name),
                };
            }
            run(&mut confined)
        });
        if otp.status.success() {
            same_line(&format!("{flags:?}"), &[otp, dream]);
        } else {
            assert_eq!(
                dream.status.code(),
                otp.status.code(),
                "{flags:?}: {}",
                text(&dream)
            );
        }
    }
}
