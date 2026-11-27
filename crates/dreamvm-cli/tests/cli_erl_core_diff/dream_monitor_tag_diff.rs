//! Differential test for `erlang:monitor/3`'s `{tag, UserTag}` option against
//! the pinned OTP: the `DOWN` message carries `UserTag` in place of `'DOWN'`
//! (`erl_monitor.c`), for a process that exits, one that is already gone, and a
//! registered name; `demonitor(Ref, [flush])` removes a tagged message, since
//! `erts_internal:flush_monitor_messages/3` matches `{_, Ref, _, _, _}`.
//!
//! OTP's own `pg` depends on it: `data_publisher` monitors subscribers and peers
//! with `{tag, {'DOWN', subscribe}}` and `{tag, {'DOWN', peer}}`.
//!
//! Skips when the mise-pinned OTP is not installed.

#[allow(unused_imports)]
use crate::support;

use support::{TempFile, executable_tempfile};

use std::path::Path;
use std::process::Command;

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Self = self(),
    Down = fun(Ref) ->
        receive {Tag, Ref, Type, Obj, Info} -> {Tag, Type, Obj =:= Self orelse Obj, Info}
        after 2000 -> timeout
        end
    end,

    %% 1. A process that exits.
    P = spawn(fun() -> receive stop -> ok end end),
    R1 = erlang:monitor(process, P, [{tag, {'DOWN', subscribe}}]),
    P ! stop,
    {T1, process, _, I1} = Down(R1),
    io:format("exit_down=~p~n", [{T1, I1}]),

    %% 2. A process that is already gone.
    Gone = spawn(fun() -> ok end),
    Mon = monitor(process, Gone),
    receive {'DOWN', Mon, process, Gone, _} -> ok end,
    R2 = erlang:monitor(process, Gone, [{tag, peer_gone}]),
    {T2, process, _, I2} = Down(R2),
    io:format("noproc_down=~p~n", [{T2, I2}]),

    %% 3. An unregistered name.
    R3 = erlang:monitor(process, nobody_registered_here, [{tag, named}]),
    {T3, process, Obj3, I3} = Down(R3),
    io:format("named_down=~p~n", [{T3, element(1, Obj3), I3}]),

    %% 4. demonitor(Ref, [flush]) removes a tagged message.
    Q = spawn(fun() -> receive stop -> ok end end),
    R4 = erlang:monitor(process, Q, [{tag, flushed_tag}]),
    Q ! stop,
    QMon = monitor(process, Q),
    receive {'DOWN', QMon, process, Q, _} -> ok end,
    Flushed = erlang:demonitor(R4, [flush, info]),
    Left = receive {_, R4, _, _, _} -> still_here after 0 -> gone end,
    io:format("flush=~p~n", [{Flushed, Left}]),

    %% 5. A plain monitor still sends 'DOWN'.
    S = spawn(fun() -> receive stop -> ok end end),
    R5 = monitor(process, S),
    S ! stop,
    {T5, process, _, I5} = Down(R5),
    io:format("plain_down=~p~n", [{T5, I5}]),
    halt(0).
"#;

fn write_probe(name: &str, body: &str) -> TempFile {
    executable_tempfile(name, ".escript", body)
}

fn result_line<'a>(stdout: &'a str, label: &str) -> Option<&'a str> {
    stdout.lines().find(|l| l.starts_with(&format!("{label}=")))
}

fn run_both(otp_root: &Path, script: &Path) -> (String, String) {
    let otp_out = Command::new(support::tool_bin(otp_root, "escript"))
        .arg(script)
        .output()
        .expect("spawn OTP escript");
    let dream_out = Command::new(support::dream_bin())
        .arg("escript")
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm escript");
    (
        String::from_utf8_lossy(&otp_out.stdout).into_owned(),
        String::from_utf8_lossy(&dream_out.stdout).into_owned(),
    )
}

#[test]
fn monitor_user_tags_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: monitor_user_tags_match_otp requires the mise-pinned OTP");
        return;
    };
    let script = write_probe("monitor-tag", PROBE);
    let (otp_stdout, dream_stdout) = run_both(&otp_root, &script);
    let expected = [
        ("exit_down", "exit_down={{'DOWN',subscribe},normal}"),
        ("noproc_down", "noproc_down={peer_gone,noproc}"),
        (
            "named_down",
            "named_down={named,nobody_registered_here,noproc}",
        ),
        ("flush", "flush={false,gone}"),
        ("plain_down", "plain_down={'DOWN',normal}"),
    ];
    for (label, want) in expected {
        assert_eq!(
            result_line(&otp_stdout, label),
            Some(want),
            "sanity: the pinned OTP's monitor tag baseline changed for {label}:\n{otp_stdout}"
        );
        let dream_line = result_line(&dream_stdout, label)
            .unwrap_or_else(|| panic!("DREAM did not emit {label}:\n{dream_stdout}"));
        assert_eq!(
            dream_line, want,
            "monitor/3 tag diverged from OTP for {label}"
        );
    }
}
