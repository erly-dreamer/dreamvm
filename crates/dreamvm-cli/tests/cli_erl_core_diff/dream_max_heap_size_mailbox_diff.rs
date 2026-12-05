//! Public `max_heap_size` mailbox-accounting differential.
//!
//! Growing an unconsumed `on_heap` mailbox well past `max_heap_size` kills the
//! receiver (`killed`), whereas small unconsumed queues, consumed `on_heap`
//! streams, and `off_heap` queues stay alive, and local sends preserve value
//! equality without sharing nonliteral child identities across processes.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_test::toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(30);
const MODULE: &str = "max_heap_size_mailbox_behavioral";

const PROBE_SRC: &str = r#"
-module(max_heap_size_mailbox_behavioral).
-export([run/0, park/0, consumer/1]).

run() ->
    {probe(8192, on_heap, 10, 100),
     probe(8192, on_heap, 60, 100),
     probe_consumed(8192, 150, 50),
     probe(8192, off_heap, 25, 100)}.

park() ->
    receive
        stop -> ok
    end.

consumer(Parent) ->
    receive
        done -> Parent ! {consumed_done, self()};
        {msg, From, _Msg} ->
            From ! {consumed_ack, self()},
            consumer(Parent)
    end.

probe(Limit, Mode, Count, ListLen) ->
    Options = [
        {max_heap_size,
         #{size => Limit, kill => true, error_logger => false}},
        {message_queue_data, Mode}
    ],
    %% One atomic monitored startup: the monitor exists before the child can
    %% run, so a `killed` verdict always carries its real exit reason.
    {Pid, Monitor} = spawn_opt(?MODULE, park, [], [monitor | Options]),
    fill_stepwise(Pid, Count, ListLen),
    _ = try erlang:garbage_collect(Pid)
        catch
            _:_ -> false
        end,
    verdict(Monitor, Pid).

probe_consumed(Limit, Count, ListLen) ->
    Options = [
        {max_heap_size,
         #{size => Limit, kill => true, error_logger => false}},
        {message_queue_data, on_heap}
    ],
    Parent = self(),
    {Pid, Monitor} = spawn_opt(?MODULE, consumer, [Parent], [monitor | Options]),
    Message = lists:duplicate(ListLen, 0),
    lists:foreach(fun(_) ->
        Pid ! {msg, Parent, Message},
        receive
            {consumed_ack, Pid} -> ok;
            {'DOWN', Monitor, process, Pid, Reason} -> error({unexpected_down, Reason})
        after 5000 -> error(consumed_ack_timeout) end
    end, lists:seq(1, Count)),
    Pid ! done,
    receive {consumed_done, Pid} -> ok after 5000 -> error(consumed_timeout) end,
    _ = erlang:garbage_collect(Pid),
    case erlang:is_process_alive(Pid) of
        false ->
            receive {'DOWN', Monitor, process, Pid, normal} -> alive
            after 5000 -> down_timeout end;
        true ->
            verdict(Monitor, Pid)
    end.

fill_stepwise(Pid, Count, ListLen) ->
    Message = lists:duplicate(ListLen, 0),
    fill_stepwise_msg(Pid, Count, Message).

fill_stepwise_msg(_Pid, 0, _Message) ->
    ok;
fill_stepwise_msg(Pid, Count, Message) ->
    Pid ! Message,
    _ = erlang:is_process_alive(Pid),
    fill_stepwise_msg(Pid, Count - 1, Message).

verdict(Monitor, Pid) ->
    case erlang:is_process_alive(Pid) of
        true ->
            true = erlang:exit(Pid, kill),
            receive
                {'DOWN', Monitor, process, Pid, killed} -> alive
            after 5000 ->
                cleanup_timeout
            end;
        false ->
            receive
                {'DOWN', Monitor, process, Pid, Reason} -> Reason
            after 5000 ->
                down_timeout
            end
    end.
"#;

fn compact_term(output: &str) -> String {
    output
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect()
}

fn otp_command(otp: &OtpInstallation, dir: &Path, module: &str, entry: &str) -> Command {
    let mut command = Command::new(otp.executable("erl").expect("pinned erl"));
    let schedulers = if entry == "shared_nonliteral_cross_home" {
        "2:2"
    } else {
        "1:1"
    };
    command
        .args([
            "+S",
            schedulers,
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-pz",
        ])
        .arg(dir)
        .arg("-eval")
        .arg(format!(
            "io:format(\"~0p~n\", [{module}:{entry}()]), halt(0)."
        ));
    command
}

fn dream_command(otp: &OtpInstallation, dir: &Path, module: &str, entry: &str) -> Command {
    let mut command = Command::new(support::dream_bin());
    let fixture = dir.join(format!("{module}.beam"));
    if entry == "shared_nonliteral_cross_home" {
        command
            .args([
                "erl",
                "+S",
                "2:2",
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-pz",
            ])
            .arg(dir)
            .arg("-eval")
            .arg(format!(
                "io:format(\"~0p~n\", [{module}:{entry}()]), halt(0)."
            ));
    } else {
        command
            .arg("run")
            .arg(&fixture)
            .arg(format!("{module}:{entry}/0"));
    }
    command
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_SCHEDULERS", "1")
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn assert_run(run: &support::Run, engine: &str, expected: &str) {
    assert!(
        !run.timed_out,
        "{engine} max-heap mailbox probe exceeded {WALL:?}\n\
         stdout:\n{}\nstderr:\n{}",
        run.stdout, run.stderr
    );
    assert!(
        run.status.success(),
        "{engine} max-heap mailbox probe failed: {:?}\n\
         stdout:\n{}\nstderr:\n{}",
        run.status,
        run.stdout,
        run.stderr
    );
    assert_eq!(
        compact_term(&run.stdout),
        expected,
        "{engine} max-heap mailbox accounting drifted\nstderr:\n{}",
        run.stderr
    );
}

#[test]
fn dream_on_heap_mailbox_kill_enforces_max_heap_size() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let dir = support::tempdir("mailbox-behavioral");
    support::erlc(
        &otp.root().join("bin").join("erlc"),
        &dir,
        &[(MODULE, PROBE_SRC)],
    );
    let expected = "{alive,killed,alive,alive}";

    let oracle = support::run_bounded(otp_command(&otp, &dir, MODULE, "run"), WALL);
    assert_run(&oracle, "C BEAM", expected);

    let dream = support::run_bounded(dream_command(&otp, &dir, MODULE, "run"), WALL);
    assert_run(&dream, "DREAM", expected);
}

#[test]
fn incoming_nonliteral_shared_child_is_copied_on_every_edge() {
    compare_shared_child("shared_nonliteral");
}

#[test]
fn incoming_nonliteral_cross_home_child_is_copied_on_every_edge() {
    compare_shared_child("shared_nonliteral_cross_home");
}

fn compare_shared_child(entry: &str) {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let directory = support::tempdir("shared-mailbox-child");
    std::fs::write(
        directory.join("max_heap_size_mailbox_accounting.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("max_heap_size_mailbox_accounting"),
    )
    .expect("stage only the committed mailbox probe");

    let parse_and_check = |run: &support::Run, engine: &str| {
        assert!(
            !run.timed_out && run.status.success(),
            "{engine} failed: {:?}\nstdout:\n{}\nstderr:\n{}",
            run.status,
            run.stdout,
            run.stderr
        );
        let text = compact_term(&run.stdout);
        // Shape: {{true,FlatSrc},{false,FlatDst,true,[1,2,...,10],[1,2,...,10]}}
        let rest = text
            .strip_prefix("{{true,")
            .unwrap_or_else(|| panic!("{engine}: unexpected source shape: {text}"));
        let (src_flat_s, rest) = rest
            .split_once("},{false,")
            .unwrap_or_else(|| panic!("{engine}: unexpected recipient prefix: {text}"));
        let (dst_flat_s, tail) = rest
            .split_once(',')
            .unwrap_or_else(|| panic!("{engine}: unexpected recipient flat_size: {text}"));
        let src_flat: u64 = src_flat_s.parse().expect("source flat_size");
        let dst_flat: u64 = dst_flat_s.parse().expect("recipient flat_size");
        assert!(src_flat > 0 && dst_flat > 0, "{engine}: flat_size > 0");
        assert_eq!(
            tail, "true,[1,2,3,4,5,6,7,8,9,10],[1,2,3,4,5,6,7,8,9,10]}}",
            "{engine}: value equality or list elements drifted: {text}"
        );
    };

    let oracle = support::run_bounded(
        otp_command(&otp, &directory, "max_heap_size_mailbox_accounting", entry),
        WALL,
    );
    parse_and_check(&oracle, "C BEAM");
    let dream = support::run_bounded(
        dream_command(&otp, &directory, "max_heap_size_mailbox_accounting", entry),
        WALL,
    );
    parse_and_check(&dream, "DREAM");
}
