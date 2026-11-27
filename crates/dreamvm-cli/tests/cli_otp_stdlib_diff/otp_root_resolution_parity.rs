//! Integration tests for OTP root resolution precedence and embedded archive materialization.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;
use support::tempdir;

#[test]
fn explicit_root_flag_beats_dream_otp_root_env() {
    let Some(otp_root) = support::otp_root() else {
        return;
    };
    let dummy_env_root = tempdir("dummy-root-env");
    let explicit_cli_root = tempdir("explicit-otp-cli");
    for entry in std::fs::read_dir(&otp_root).unwrap().flatten() {
        let name = entry.file_name();
        std::os::unix::fs::symlink(entry.path(), explicit_cli_root.join(name)).unwrap();
    }

    let explicit_str = explicit_cli_root.to_str().unwrap();

    let mut cmd = Command::new(support::dream_bin());
    cmd.env("DREAMVM_OTP_ROOT", &dummy_env_root)
        .env("DREAM_ROOT", &dummy_env_root)
        .args([
            "erl",
            "-noshell",
            "-root",
            explicit_str,
            "-eval",
            "InitRoot = case init:get_argument(root) of {ok, [[R]]} -> R; Other -> Other end, \
             CodeRoot = code:root_dir(), \
             io:format(\"INIT:~ts~nCODE:~ts~n\", [InitRoot, CodeRoot]), \
             erlang:halt().",
        ]);

    let run = support::run_bounded(cmd, Duration::from_secs(15));
    assert!(
        run.status.success() && !run.timed_out,
        "command failed: status={:?} timed_out={}\nstdout={}\nstderr={}",
        run.status,
        run.timed_out,
        run.stdout,
        run.stderr,
    );

    let init_line = run
        .stdout
        .lines()
        .find(|l| l.starts_with("INIT:"))
        .expect("INIT line present in stdout");
    assert_eq!(init_line, format!("INIT:{explicit_str}"));

    let code_line = run
        .stdout
        .lines()
        .find(|l| l.starts_with("CODE:"))
        .expect("CODE line present in stdout");
    assert_eq!(code_line, format!("CODE:{explicit_str}"));
}

#[test]
fn embedded_otp_archive_materializes_real_installation_tree() {
    let mut cmd = Command::new(support::dream_bin());
    cmd.env_remove("DREAM_ROOT")
        .env_remove("DREAMVM_OTP_ROOT")
        .args([
            "erl",
            "-noshell",
            "-eval",
            r#"
            Root = code:root_dir(),
            case file:list_dir(Root) of
                {ok, Entries} ->
                    case lists:member("lib", Entries) of
                        true ->
                            case file:read_file_info(Root) of
                                {ok, _} ->
                                    io:format("MATERIALIZED_OK~n"),
                                    erlang:halt(0);
                                InfoErr ->
                                    io:format("INFO_ERR:~p~n", [InfoErr]),
                                    erlang:halt(1)
                            end;
                        false ->
                            io:format("NO_LIB:~p~n", [Entries]),
                            erlang:halt(1)
                    end;
                Err ->
                    io:format("LIST_ERR:~p~n", [Err]),
                    erlang:halt(1)
            end.
            "#,
        ]);

    let run = support::run_bounded(cmd, Duration::from_secs(15));
    assert!(
        run.status.success() && !run.timed_out,
        "command failed: status={:?} timed_out={}\nstdout={}\nstderr={}",
        run.status,
        run.timed_out,
        run.stdout,
        run.stderr,
    );
    assert!(
        run.stdout.contains("MATERIALIZED_OK"),
        "expected MATERIALIZED_OK in stdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr,
    );
}
