//! End-to-end differential for unicode `~tc` validation at the io device.
//!
//! OTP's `io_lib_format:char/5` preserves any integer in returned chardata.
//! The unicode group-leader device validates that chardata later and rejects a
//! negative integer, surrogate, or value above U+10FFFF with `{error,format}`.
//! `io:format/2` exposes that device failure as `badarg`. The failed write is
//! atomic: no prefix from the invalid request reaches stdout.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn run_otp_with_name(otp_root: &Path, expr: &str, short_name: Option<&str>) -> Output {
    let mut command = Command::new(support::tool_bin(otp_root, "erl"));
    command.arg("-noshell");
    if let Some(name) = short_name {
        command.args(["-sname", name]);
    }
    command
        .args(["-eval", expr])
        .env("LC_ALL", "C.UTF-8")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("spawn pinned OTP erl")
}

fn run_otp(otp_root: &Path, expr: &str) -> Output {
    run_otp_with_name(otp_root, expr, None)
}

fn run_dream(otp_root: &Path, expr: &str) -> Output {
    Command::new(support::dream_bin())
        .args(["erl", "-noshell", "-eval", expr])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .env("LC_ALL", "C.UTF-8")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("spawn dreamvm erl")
}

const CAUGHT_PROBE: &str = r#"
Top = fun
    ([{M,F,A,Loc}|_]) ->
        Info = proplists:get_value(error_info,Loc,undefined),
        OrderedInfo = case Info of
            Map when is_map(Map) -> lists:sort(maps:to_list(Map));
            Other -> Other
        end,
        {M,F,A,OrderedInfo}
end,
Run = fun(Label, F) ->
    Result = try F() of
        ok -> ok
    catch
        Class:Reason:Stack -> {error,Class,Reason,Top(Stack)}
    end,
    io:format("~s=~0p~n", [Label,Result])
end,
io:format("raw_negative=~0p~n", [io:request({format,"~tc",[-1]})]),
io:format("raw_surrogate=~0p~n", [io:request({format,"~tc",[16#D800]})]),
io:format("raw_above_max=~0p~n", [io:request({format,"~tc",[16#110000]})]),
Run("negative", fun() -> io:format("~tc",[-1]) end),
Run("surrogate", fun() -> io:format("~tc",[16#D800]) end),
Run("above_max", fun() -> io:format("~tc",[16#110000]) end),
Run("valid_boundaries", fun() ->
    io:format("V~tc~tc~tc~tcV",[0,16#D7FF,16#E000,16#10FFFF])
end),
io:format("raw_mixed_invalid=~0p~n",
          [io:request({format,"SHOULD_NOT_APPEAR:~tc~tc",[$A,16#D800]})]),
halt(0).
"#;

#[test]
fn dream_unicode_tc_device_semantics_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        return;
    };

    let otp = run_otp(&otp_root, CAUGHT_PROBE);
    assert!(otp.status.success(), "OTP sanity probe failed: {otp:?}");
    let otp_stdout = String::from_utf8_lossy(&otp.stdout);
    for label in ["negative", "surrogate", "above_max"] {
        assert!(
            otp_stdout.contains(&format!("{label}={{error,error,badarg,{{io,format,")),
            "OTP sanity probe did not expose device badarg for {label}:\n{otp_stdout}"
        );
        assert!(
            otp_stdout.contains("{cause,{device,format}}")
                && otp_stdout.contains("{module,erl_stdlib_errors}"),
            "OTP sanity probe did not expose the EEP-54 device cause:\n{otp_stdout}"
        );
    }
    for label in [
        "raw_negative",
        "raw_surrogate",
        "raw_above_max",
        "raw_mixed_invalid",
    ] {
        assert!(
            otp_stdout.contains(&format!("{label}={{error,format}}")),
            "OTP sanity probe did not expose the formatter device error for {label}:\n{otp_stdout}"
        );
    }
    assert!(
        !otp.stdout
            .windows(b"SHOULD_NOT_APPEAR".len())
            .any(|window| window == b"SHOULD_NOT_APPEAR"),
        "OTP invalid mixed write must be atomic: {otp_stdout}"
    );

    let dream = run_dream(&otp_root, CAUGHT_PROBE);
    assert_eq!(
        dream.status.code(),
        otp.status.code(),
        "DREAM caught-probe exit status diverged: dream={dream:?} otp={otp:?}"
    );
    assert_eq!(
        dream.stdout,
        otp.stdout,
        "DREAM unicode ~tc output/error contract diverged:\n dream={:?}\n otp={:?}",
        String::from_utf8_lossy(&dream.stdout),
        otp_stdout,
    );
}

#[derive(Debug)]
struct BoundedRun {
    output: Output,
    timed_out: bool,
}

fn run_dream_bounded(otp_root: &Path, expr: &str, short_name: Option<&str>) -> BoundedRun {
    let mut command = Command::new(support::dream_bin());
    command.args(["erl", "-noshell"]);
    if let Some(name) = short_name {
        command.args(["-sname", name]);
    }
    let mut child = command
        .args(["-eval", expr])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .env("LC_ALL", "C.UTF-8")
        .env("LANG", "C.UTF-8")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bounded dreamvm erl");
    let start = Instant::now();
    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll dreamvm erl") {
            Some(_) => break,
            None if start.elapsed() >= Duration::from_secs(10) => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    BoundedRun {
        output: child.wait_with_output().expect("collect dreamvm erl"),
        timed_out,
    }
}

#[test]
fn dream_unhandled_eval_errors_exit_instead_of_entering_the_serve_loop() {
    let Some(otp_root) = support::otp_root() else {
        return;
    };

    for expr in [
        "io:format(\"~tc\",[-1]), halt(0).",
        "erlang:error(oops).",
        "erlang:hd([]).",
    ] {
        let otp = run_otp(&otp_root, expr);
        assert_eq!(otp.status.code(), Some(1), "OTP sanity probe: {otp:?}");
        assert!(otp.stdout.is_empty(), "OTP error emitted stdout: {otp:?}");

        let dream = run_dream_bounded(&otp_root, expr, None);
        assert!(
            !dream.timed_out,
            "DREAM unhandled eval exceeded its exit deadline: {expr}; {dream:?}"
        );
        assert_eq!(
            dream.output.status.code(),
            otp.status.code(),
            "DREAM unhandled eval exit status diverged for {expr}: {:?}",
            dream.output
        );
        assert_eq!(
            dream.output.stdout, otp.stdout,
            "DREAM unhandled eval emitted stdout for {expr}: {:?}",
            dream.output
        );
        assert!(
            String::from_utf8_lossy(&dream.output.stderr).contains("Error! Failed to eval:"),
            "DREAM did not report the failed eval for {expr}: {:?}",
            dream.output
        );
    }
}

#[test]
fn dream_named_unhandled_eval_errors_exit_with_exact_otp_diagnostic() {
    let Some(otp_root) = support::otp_root() else {
        return;
    };

    for (index, expr) in ["erlang:error(oops).", "io:format(\"~tc\",[-1]), halt(0)."]
        .into_iter()
        .enumerate()
    {
        let name = format!("dream_tc_{}_{}", std::process::id(), index);
        let otp = run_otp_with_name(&otp_root, expr, Some(&name));
        assert_eq!(
            otp.status.code(),
            Some(1),
            "OTP named sanity probe: {otp:?}"
        );

        let dream = run_dream_bounded(&otp_root, expr, Some(&name));
        assert!(
            !dream.timed_out,
            "DREAM named unhandled eval exceeded its exit deadline: {expr}; {dream:?}"
        );
        assert_eq!(dream.output.status.code(), Some(1), "{expr}: {dream:?}");
        assert!(dream.output.stdout.is_empty(), "{expr}: {dream:?}");

        let diagnostic = format!("Error! Failed to eval: {expr}\r\n\r\n");
        assert!(
            otp.stderr.starts_with(diagnostic.as_bytes()),
            "OTP diagnostic contract changed: {:?}",
            String::from_utf8_lossy(&otp.stderr)
        );
        assert!(
            dream.output.stderr.starts_with(diagnostic.as_bytes()),
            "DREAM changed the original eval bytes: {:?}",
            String::from_utf8_lossy(&dream.output.stderr)
        );
    }
}
