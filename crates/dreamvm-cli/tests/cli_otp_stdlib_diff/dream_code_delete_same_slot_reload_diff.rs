//! Differential coverage for back-to-back delete-and-reload in one process.
//!
//! One escript process stages generation 1 of `delete_reload_target`, loads it,
//! overwrites the code-path file with generation 2, deletes the current code,
//! and calls the module again. This checks that load/delete reconciliation
//! preserves that operation order: the next call loads generation 2. The probe
//! does not observe scheduling between the steps. The pinned OTP release runs
//! the same probe as the reference.
//!
//! A self-replacing module also compares synchronous and asynchronous code
//! checks while its original return frame still belongs to the old generation.

use std::process::Command;
use std::time::Duration;

#[allow(unused_imports)]
use crate::support;

use support::{dream_bin, otp_root, tool_bin};

/// Load generation 1 from the code directory, overwrite it with generation 2,
/// delete the loaded code, and call again in the same escript process.
const PROBE: &str = r#"#!/usr/bin/env escript
main(_) ->
    Dir = "code",
    true = code:add_patha(Dir),
    {ok, B1} = file:read_file("v1.beam"),
    {ok, B2} = file:read_file("v2.beam"),
    ok = file:write_file(Dir ++ "/delete_reload_target.beam", B1),
    {module, delete_reload_target} = code:ensure_loaded(delete_reload_target),
    Before = delete_reload_target:version(),
    ok = file:write_file(Dir ++ "/delete_reload_target.beam", B2),
    true = code:delete(delete_reload_target),
    After = delete_reload_target:version(),
    io:format("RESULT: before=~p after=~p~n", [Before, After]),
    ok.
"#;

/// The probe's single `RESULT:` line; panics if it printed more than one.
fn result_line(stdout: &str) -> Option<&str> {
    let mut results = stdout
        .lines()
        .filter(|l| l.trim_start().starts_with("RESULT:"));
    let first = results.next();
    assert!(
        results.next().is_none(),
        "more than one RESULT line:\n{stdout}"
    );
    first
}

#[test]
fn code_delete_same_slot_reload_dispatches_new_version_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };

    let scratch = tempfile::tempdir().expect("create same-slot reload scratch directory");
    std::fs::create_dir_all(scratch.path().join("code")).expect("create code directory");
    std::fs::write(
        scratch.path().join("v1.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("delete_reload_target"),
    )
    .expect("stage generation 1");
    std::fs::write(
        scratch.path().join("v2.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("delete_reload_target_v2"),
    )
    .expect("stage generation 2");
    std::fs::write(scratch.path().join("probe.escript"), PROBE).expect("write probe");

    // Reference: pinned OTP. The post-delete call reloads v2 from the path.
    let mut sys = Command::new(tool_bin(&otp_root, "escript"));
    sys.arg("probe.escript").current_dir(scratch.path());
    let reference = support::run_bounded(sys, Duration::from_secs(20));
    assert!(
        !reference.timed_out,
        "OTP escript timed out; stderr:\n{}",
        reference.stderr
    );
    assert_eq!(
        reference.code(),
        0,
        "OTP escript stderr:\n{}",
        reference.stderr
    );
    let ref_line = result_line(&reference.stdout).unwrap_or_else(|| {
        panic!("no RESULT line in OTP stdout:\n{}", reference.stdout);
    });
    assert_eq!(
        ref_line, "RESULT: before=1 after=2",
        "unexpected OTP delete+same-slot-reload sequence"
    );

    // DREAM.
    let mut dream = Command::new(dream_bin());
    dream
        .arg("escript")
        .arg("probe.escript")
        .current_dir(scratch.path())
        .env("DREAMVM_EMBED_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let actual = support::run_bounded(dream, Duration::from_secs(40));
    assert!(
        !actual.timed_out,
        "DREAM escript timed out; stdout:\n{}\nstderr:\n{}",
        actual.stdout, actual.stderr
    );
    assert_eq!(
        actual.code(),
        0,
        "dreamvm escript stderr:\n{}",
        actual.stderr
    );
    let dream_line = result_line(&actual.stdout).unwrap_or_else(|| {
        panic!("no RESULT line in DREAM stdout:\n{}", actual.stdout);
    });

    assert_eq!(
        dream_line, ref_line,
        "DREAM same-slot code:delete + auto-reload diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );
}

#[test]
fn self_code_check_observes_the_original_old_return_frame_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let scratch = support::tempdir("self code-check old frame");
    for (file, fixture) in [
        ("v1.beam", "cpc_self_probe"),
        ("v2.beam", "cpc_self_probe_v2"),
    ] {
        std::fs::write(
            scratch.join(file),
            dreamvm_test_support::fixtures::fixture_bytes(fixture),
        )
        .expect("stage committed self-replacing code");
    }
    let eval = r#"{ok, V1} = file:read_file("v1.beam"),
{ok, V2} = file:read_file("v2.beam"),
{module, cpc_self_probe} = code:load_binary(cpc_self_probe, "v1", V1),
io:format("CPC_SELF=~p~n", [cpc_self_probe:run(V2)]), halt()."#;

    let run = |dream: bool| {
        let mut command = Command::new(if dream {
            dream_bin()
        } else {
            tool_bin(&otp_root, "erl")
        });
        if dream {
            command.arg("erl");
        }
        command
            .args(["-noshell", "-eval", eval])
            .current_dir(&scratch)
            .env("DREAMVM_OTP_ROOT", &otp_root)
            .env("DREAMVM_LOG", "off")
            .env("RUST_LOG", "off");
        let output = support::run_bounded(command, Duration::from_secs(25));
        assert!(
            !output.timed_out && output.code() == 0,
            "{} self code-check failed (exit {}, timeout {}):\n{}\n{}",
            if dream { "DREAM" } else { "OTP" },
            output.code(),
            output.timed_out,
            output.stdout,
            output.stderr,
        );
        output
            .stdout
            .lines()
            .find(|line| line.starts_with("CPC_SELF="))
            .expect("self check prints both scan results")
            .to_owned()
    };
    let expected = run(false);
    assert_eq!(expected, "CPC_SELF={true,true,marker}");
    assert_eq!(run(true), expected);
}
