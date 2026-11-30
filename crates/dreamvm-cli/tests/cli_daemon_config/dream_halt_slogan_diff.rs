//! Differential: `erlang:halt/1,2`, DREAM vs the pinned OTP.
//!
//! ERTS `halt_2` (`erts/emulator/beam/bif.c`) validates the options first, then
//! takes a non-negative integer status masked to `INT_MAX` (the OS keeps the
//! low byte), `abort`, or a crash-dump slogan. A slogan is printed on stderr,
//! followed by `Crash dump is being written to: <ERL_CRASH_DUMP>...done`
//! (`erl_crash_dump.c`, lines ending CR LF), and the runtime exits with status 1.
//! A flush given `{flush_timeout, 0}` exits 255.
//! `ERL_CRASH_DUMP_SECONDS=0` suppresses the dump but not the slogan, and
//! `ERL_CRASH_DUMP_BYTES` cuts it at a size limit. Pinned OTP's
//! `crashdump_viewer` reads each runtime's dump.
//!
//! Each DREAM run is bounded by a scaled 3 s and each OTP run by a flat 10 s,
//! so every test stays under the nextest cap.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::{Command, Output};

use support::{TempDir, dream_bin, otp_root, tempdir};

fn run(dream: bool, otp: &Path, cwd: &Path, expr: &str, envs: &[(&str, &str)]) -> Output {
    let mut command = if dream {
        let mut c = Command::new(dream_bin());
        c.arg("erl");
        c
    } else {
        Command::new(otp.join("bin/erl"))
    };
    command
        .args(["-noshell", "-boot", "no_dot_erlang", "-eval", expr])
        .current_dir(cwd)
        .env("DREAMVM_OTP_ROOT", otp)
        .env("RUST_LOG", "off")
        .env_remove("ERL_CRASH_DUMP")
        .env_remove("ERL_CRASH_DUMP_SECONDS")
        .env_remove("ERL_CRASH_DUMP_BYTES");
    for (k, v) in envs {
        command.env(k, v);
    }
    let bound = if dream {
        support::scaled(std::time::Duration::from_secs(3))
    } else {
        std::time::Duration::from_secs(10)
    };
    support::output_bounded(command.stdin(std::process::Stdio::null()), bound)
}

/// Both runtimes, each in a fresh directory so a dump written by one cannot be
/// mistaken for the other's.
fn both(otp: &Path, expr: &str, envs: &[(&str, &str)]) -> [(Output, TempDir); 2] {
    [false, true].map(|dream| {
        let dir = tempdir(if dream { "halt-dream" } else { "halt-otp" });
        (run(dream, otp, &dir, expr, envs), dir)
    })
}

#[test]
fn halt_slogan_prints_writes_crash_dump_and_exits_1_like_otp() {
    let Some(otp) = otp_root() else { return };
    let [(stock, stock_dir), (dream, dream_dir)] = both(
        &otp,
        "io:format(\"before~n\"), halt(\"dream halt slogan\").",
        &[("ERL_CRASH_DUMP", "halt.dump")],
    );
    for (label, out, dir) in [("OTP", &stock, &stock_dir), ("DREAM", &dream, &dream_dir)] {
        assert_eq!(out.status.code(), Some(1), "{label}: {out:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            "dream halt slogan\r\n\r\nCrash dump is being written to: halt.dump...done\r\n",
            "{label} stderr"
        );
        let dump = std::fs::read_to_string(dir.join("halt.dump"))
            .unwrap_or_else(|e| panic!("{label} crash dump: {e}"));
        assert!(dump.starts_with("=erl_crash_dump:0.5\n"), "{label}: {dump}");
        assert_ctime(label, dump.lines().nth(1).unwrap_or_default());
        assert!(
            dump.lines().any(|l| l == "Slogan: dream halt slogan"),
            "{label}: {dump}"
        );
        assert_eq!(
            crashdump_viewer_report(&otp, &dir.join("halt.dump")),
            "\"dream halt slogan\"\n[]\n",
            "{label}: crashdump_viewer reads the whole dump without warnings"
        );
        assert!(!dir.join("erl_crash.dump").exists(), "{label} default dump");
    }
    assert_eq!(dream.stdout, stock.stdout);
}

/// The dump's creation line is C `ctime()` text, as `erl_crash_dump.c` writes
/// it: `Www Mmm dd hh:mm:ss yyyy`, the day of month padded with a space.
fn assert_ctime(label: &str, line: &str) {
    const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let shape: String = line
        .chars()
        .map(|c| if c.is_ascii_digit() { '9' } else { c })
        .collect();
    let expected = if shape.get(8..9) == Some(" ") {
        "  9 99:99:99 9999"
    } else {
        " 99 99:99:99 9999"
    };
    assert!(
        line.len() == 24
            && DAYS.contains(&&line[0..3])
            && &line[3..4] == " "
            && MONTHS.contains(&&line[4..7])
            && shape[7..] == *expected,
        "{label} creation line is not ctime text: {line:?}"
    );
}

/// What pinned OTP's `crashdump_viewer` reports for `dump`: its slogan and the
/// warnings it raised while reading. The path goes in as a plain argument, so
/// no character in it needs Erlang quoting.
fn crashdump_viewer_report(otp: &Path, dump: &Path) -> String {
    let script = "[File] = init:get_plain_arguments(), \
         {ok, _} = crashdump_viewer:start_link(), \
         ok = crashdump_viewer:read_file(File), \
         {ok, Info, Warnings} = crashdump_viewer:general_info(), \
         io:format(\"~0p~n~0p~n\", [element(3, Info), Warnings]), halt().";
    let out = support::output_bounded(
        Command::new(otp.join("bin/erl"))
            .args(["-noshell", "-eval", script, "-extra"])
            .arg(dump)
            .env("ERL_CRASH_DUMP_SECONDS", "0")
            .stdin(std::process::Stdio::null()),
        std::time::Duration::from_secs(10),
    );
    assert!(out.status.success(), "crashdump_viewer: {out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// `ERL_CRASH_DUMP_BYTES` cuts the dump at that many bytes and ends it with
/// OTP's size-limit `=abort:` line, and the progress line then has no `done`.
/// `crashdump_viewer` reads both dumps and reports the size-limit truncation.
#[test]
fn halt_dump_is_cut_at_the_byte_limit_like_otp() {
    const ABORT: &[u8] = b"\n=abort:CRASH DUMP SIZE LIMIT REACHED\n";
    let Some(otp) = otp_root() else { return };
    let [(stock, stock_dir), (dream, dream_dir)] = both(
        &otp,
        "halt(\"cut short\").",
        &[
            ("ERL_CRASH_DUMP", "cut.dump"),
            ("ERL_CRASH_DUMP_BYTES", "100"),
        ],
    );
    for (label, out, dir) in [("OTP", &stock, &stock_dir), ("DREAM", &dream, &dream_dir)] {
        assert_eq!(out.status.code(), Some(1), "{label}: {out:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            "cut short\r\n\r\nCrash dump is being written to: cut.dump...",
            "{label} stderr"
        );
        let path = dir.join("cut.dump");
        let dump = std::fs::read(&path).unwrap_or_else(|e| panic!("{label} crash dump: {e}"));
        assert_eq!(dump.len(), 100 + ABORT.len(), "{label}");
        assert!(dump.starts_with(b"=erl_crash_dump:0.5\n"), "{label}");
        assert!(dump.ends_with(ABORT), "{label}");
        let report = crashdump_viewer_report(&otp, &path);
        assert!(report.starts_with("\"cut short\"\n"), "{label}: {report}");
        assert!(
            report.contains("truncated (CRASH DUMP SIZE LIMIT REACHED)"),
            "{label}: {report}"
        );
    }
}

/// OTP reads `ERL_CRASH_DUMP_BYTES` with `strtoll`: leading C whitespace and a
/// sign are accepted and `-0` means no dump, while a value with any other
/// leading character sets no limit.
#[test]
fn halt_reads_dump_bytes_like_otp() {
    let Some(otp) = otp_root() else { return };
    for (bytes, dumped, cut) in [
        ("-0", false, false),
        ("\t+100", true, true),
        ("\u{a0}100", true, false),
    ] {
        let [(stock, stock_dir), (dream, dream_dir)] = both(
            &otp,
            "halt(\"sized\").",
            &[
                ("ERL_CRASH_DUMP", "sized.dump"),
                ("ERL_CRASH_DUMP_BYTES", bytes),
            ],
        );
        for (label, out, dir) in [("OTP", &stock, &stock_dir), ("DREAM", &dream, &dream_dir)] {
            assert_eq!(out.status.code(), Some(1), "{label} {bytes:?}: {out:?}");
            let dump = std::fs::read(dir.join("sized.dump")).ok();
            assert_eq!(dump.is_some(), dumped, "{label} {bytes:?}");
            if let Some(dump) = dump {
                assert_eq!(
                    dump.ends_with(b"=abort:CRASH DUMP SIZE LIMIT REACHED\n"),
                    cut,
                    "{label} {bytes:?}"
                );
            }
        }
        assert_eq!(
            String::from_utf8_lossy(&dream.stderr),
            String::from_utf8_lossy(&stock.stderr),
            "{bytes:?}"
        );
    }
}

/// A dump that cannot be written: OTP still prints `done`, while DREAM reports
/// the write error instead of claiming a complete dump.
#[cfg(target_os = "linux")]
#[test]
fn halt_reports_a_dump_write_failure() {
    let Some(otp) = otp_root() else { return };
    let [(stock, _), (dream, _)] = both(
        &otp,
        "halt(\"no room\").",
        &[("ERL_CRASH_DUMP", "/dev/full")],
    );
    for (label, out) in [("OTP", &stock), ("DREAM", &dream)] {
        assert_eq!(out.status.code(), Some(1), "{label}: {out:?}");
    }
    assert_eq!(
        String::from_utf8_lossy(&stock.stderr),
        "no room\r\n\r\nCrash dump is being written to: /dev/full...done\r\n"
    );
    assert_eq!(
        String::from_utf8_lossy(&dream.stderr),
        "no room\r\n\r\nCrash dump is being written to: /dev/full...\
         failed: No space left on device (os error 28)\r\n"
    );
}

#[test]
fn halt_slogan_without_dump_seconds_skips_the_dump_like_otp() {
    let Some(otp) = otp_root() else { return };
    for expr in ["halt(\"no dump\").", "halt([], [])."] {
        let [(stock, stock_dir), (dream, dream_dir)] =
            both(&otp, expr, &[("ERL_CRASH_DUMP_SECONDS", "0")]);
        assert_eq!(stock.status.code(), Some(1), "{expr}: {stock:?}");
        assert_eq!(
            dream.status.code(),
            stock.status.code(),
            "{expr}: {dream:?}"
        );
        assert_eq!(
            String::from_utf8_lossy(&dream.stderr),
            String::from_utf8_lossy(&stock.stderr),
            "{expr}"
        );
        assert!(!stock_dir.join("erl_crash.dump").exists());
        assert!(!dream_dir.join("erl_crash.dump").exists(), "{expr}");
    }
}

fn assert_halt_statuses(cases: &[(&str, i32)]) {
    let Some(otp) = otp_root() else { return };
    for &(expr, code) in cases {
        let [(stock, _), (dream, _)] = both(&otp, expr, &[]);
        assert_eq!(stock.status.code(), Some(code), "OTP {expr}: {stock:?}");
        assert_eq!(dream.status.code(), Some(code), "DREAM {expr}: {dream:?}");
    }
}

#[test]
fn halt_status_is_masked_like_otp() {
    assert_halt_statuses(&[
        ("halt().", 0),
        ("halt(256).", 0),
        ("halt(257).", 1),
        ("halt((1 bsl 70) + 3).", 3),
    ]);
}

#[test]
fn halt_flush_options_set_the_status_like_otp() {
    assert_halt_statuses(&[
        ("halt(7, [{flush, false}]).", 7),
        ("halt(9, [{flush_timeout, 50}, {flush, true}]).", 9),
        ("halt(9, [{flush_timeout, 0}]).", 255),
        ("halt(9, [{flush_timeout, 0}, {flush, false}]).", 9),
    ]);
}

/// `error_info` is compared as a sorted list: map iteration order follows each
/// runtime's atom-table indices, which OTP does not specify.
#[test]
fn halt_rejects_bad_arguments_and_options_like_otp() {
    let Some(otp) = otp_root() else { return };
    let probe = "Try = fun(F) -> try F() catch C:R:S -> [{M, Fn, A, [{error_info, I}]} | _] = S, {C, R, {M, Fn, A, lists:sort(maps:to_list(I))}} end end, \
        io:format(\"~0p~n\", [[Try(fun() -> halt(-1) end), \
                        Try(fun() -> halt(foo) end), \
                        Try(fun() -> halt([a]) end), \
                        Try(fun() -> halt(<<\"bin\">>) end), \
                        Try(fun() -> halt(0, [{bogus, 1}]) end), \
                        Try(fun() -> halt(0, [{flush_timeout, infinity}]) end), \
                        Try(fun() -> halt(0, [{flush, 'maybe'}]) end), \
                        Try(fun() -> halt(0, improper) end), \
                        Try(fun() -> halt(\"s\", [x]) end)]]), \
        halt(5).";
    let [(stock, _), (dream, _)] = both(&otp, probe, &[]);
    assert_eq!(stock.status.code(), Some(5), "OTP: {stock:?}");
    let stock_text = String::from_utf8_lossy(&stock.stdout);
    assert!(
        stock_text.contains("{cause,badopt}"),
        "OTP oracle: {stock_text}"
    );
    assert_eq!(dream.status.code(), Some(5), "DREAM: {dream:?}");
    assert_eq!(String::from_utf8_lossy(&dream.stdout), stock_text);
}
