//! Receiving refc binaries raises the receiver's `bin_vheap_size > 0`, and
//! dropping + GCing them reclaims `bin_vheap_size` back down, without pinning
//! exact word counts.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_test::toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(30);
const MODULE: &str = "send_binary_vheap_behavioral";

const PROBE_SRC: &str = r#"
-module(send_binary_vheap_behavioral).
-export([run/0, receiver/1]).

run() ->
    A = binary:copy(<<"x">>, 300),
    B = binary:copy(<<"y">>, 900),
    C = binary:copy(<<"z">>, 200),
    {probe({A, B, C}), probe({A, B, A})}.

probe(Message) ->
    Pid = spawn(?MODULE, receiver, [self()]),
    {Base, Peak, AfterDrop} = receive
        {done, Pid, R} -> R
    after 5000 -> exit(timeout)
    end,
    Pid ! {msg, Message},
    _ = Base,
    receive
        {report, Pid, {B0, P0, A0}} ->
            {B0 =:= 0, P0 > 0, A0 < P0 andalso A0 =:= 0}
    after 5000 -> exit(timeout)
    end.

receiver(Parent) ->
    Base = vheap(),
    Parent ! {done, self(), {Base, 0, 0}},
    Peak = receive_and_hold(),
    erlang:garbage_collect(),
    erlang:garbage_collect(self(), [{type, minor}]),
    AfterDrop = vheap(),
    Parent ! {report, self(), {Base, Peak, AfterDrop}}.

receive_and_hold() ->
    receive
        {msg, Msg} ->
            Peak = vheap(),
            true = is_tuple(Msg),
            Peak
    end.

vheap() ->
    {garbage_collection_info, Info} = process_info(self(), garbage_collection_info),
    proplists:get_value(bin_vheap_size, Info) +
        proplists:get_value(bin_old_vheap_size, Info).
"#;

fn compact_term(output: &str) -> String {
    output
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect()
}

fn otp_command(otp: &OtpInstallation, dir: &Path) -> Command {
    let mut command = Command::new(otp.executable("erl").expect("pinned erl"));
    command
        .args(["+S", "1:1", "-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(dir)
        .arg("-eval")
        .arg(format!("io:format(\"~w~n\", [{MODULE}:run()]), halt(0)."));
    command
}

fn dream_command(otp: &OtpInstallation, dir: &Path) -> Command {
    let mut command = Command::new(support::dream_bin());
    command
        .args(["erl", "+S", "1:1", "-noshell", "-pz"])
        .arg(dir)
        .args([
            "-eval",
            &format!("io:format(\"~w~n\", [{MODULE}:run()]), halt(0)."),
        ])
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_SCHEDULERS", "1")
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

#[test]
fn dream_binary_message_vheap_rises_and_reclaims_like_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let dir = support::tempdir("send-binary-vheap");
    support::erlc(
        &otp.root().join("bin").join("erlc"),
        &dir,
        &[(MODULE, PROBE_SRC)],
    );
    let expected = "{{true,true,true},{true,true,true}}";

    let oracle = support::run_bounded(otp_command(&otp, &dir), WALL);
    assert!(
        !oracle.timed_out && oracle.status.success(),
        "C BEAM probe failed\nstdout:\n{}\nstderr:\n{}",
        oracle.stdout,
        oracle.stderr
    );
    assert_eq!(compact_term(&oracle.stdout), expected);

    let dream = support::run_bounded(dream_command(&otp, &dir), WALL);
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM probe failed\nstdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    assert_eq!(
        compact_term(&dream.stdout),
        expected,
        "refc binary vheap charge and reclamation diverged from OTP"
    );
}
