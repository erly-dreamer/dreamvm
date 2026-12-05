//! Differential coverage for large and huge declared TCP packets.
//!
//! OTP's inet driver grows its receive buffer to a packet's declared length
//! (`tcp_remain` -> `tcp_expand_buffer`, which reallocates without touching
//! the memory) and reads the rest of the packet into it as it arrives. A
//! large `{packet,4}` packet and a large raw `gen_tcp:recv/2` length that
//! arrive in pieces are received intact. A header that declares close to
//! 2 GiB leaves the receive waiting for the data, and closing the peer ends
//! it with `closed`; a length whose total overflows the driver's `int` fails
//! at once with `emsgsize` (`packet_get_length`'s wrap-around protection).
//!
//! The DREAM leg also reports the VM's peak resident memory as a
//! process-wide threshold: committing a declared length in full would push
//! that peak far past the fixture's fixed ceiling (the VM and the probe's
//! binaries stay well under 1 GB). The threshold attributes no individual
//! allocation to any phase.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_test::toolchain::output_bounded;
use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    %% Phase-local waits (10 s recv + 5 s sender wait per transfer phase,
    %% ~7 s across the two header phases, and 1 s per connect/accept) sum
    %% to under 45 s, inside the harness's 60 s whole-script bound, so
    %% every phase's diagnostic can fire before the enclosing kill.
    framed(),
    raw_length(),
    huge_header(),
    overflow_header(),
    io:format("hwm_kb=~s~n", [hwm()]),
    halt(0).

pair(ServerOpts) ->
    %% Bind the listener to loopback explicitly so the fixture's reachability
    %% never depends on the host's default-interface selection.
    {ok, L} = gen_tcp:listen(0, [{reuseaddr,true},{ip,{127,0,0,1}}|ServerOpts]),
    {ok, Port} = inet:port(L),
    {ok, C} = gen_tcp:connect({127,0,0,1}, Port, [binary,{active,false},{packet,raw}], 1000),
    {ok, S} = gen_tcp:accept(L, 1000),
    gen_tcp:close(L),
    {S, C}.

%% Sends `Bin` from a helper process in 64 KiB pieces, pausing between them.
%% Returns the sender's pid so the caller's completion wait names its child.
start_sending(C, Bin) ->
    Parent = self(),
    Sender = spawn(fun() ->
        receive go -> ok end,
        pieces(C, Bin),
        Parent ! {sent, self()}
    end),
    ok = gen_tcp:controlling_process(C, Sender),
    Sender ! go,
    Sender.

%% Waits for the sender to finish. A timeout fails with the phase name
%% instead of returning as though the transfer had completed.
wait_sent(Sender, Phase) ->
    receive {sent, Sender} -> ok after 5000 -> erlang:error({sender_timeout, Phase}) end.

pieces(_C, <<>>) -> ok;
pieces(C, <<Piece:65536/binary, Rest/binary>>) ->
    ok = gen_tcp:send(C, Piece),
    timer:sleep(1),
    pieces(C, Rest);
pieces(C, Last) ->
    ok = gen_tcp:send(C, Last).

framed() ->
    {S, C} = pair([binary,{active,false},{packet,4}]),
    Body = binary:copy(<<"0123456789abcdef">>, 1 bsl 20),
    Sender = start_sending(C, <<(byte_size(Body)):32, Body/binary>>),
    Result = case gen_tcp:recv(S, 0, 10000) of
                 {ok, B} -> {byte_size(B), B =:= Body};
                 Other -> Other
             end,
    wait_sent(Sender, framed),
    io:format("framed=~w~n", [Result]),
    gen_tcp:close(S), gen_tcp:close(C).

raw_length() ->
    {S, C} = pair([binary,{active,false},{packet,raw}]),
    Body = binary:copy(<<"fedcba9876543210">>, 1 bsl 19),
    Sender = start_sending(C, Body),
    Result = case gen_tcp:recv(S, byte_size(Body), 10000) of
                 {ok, B} -> {byte_size(B), B =:= Body};
                 Other -> Other
             end,
    wait_sent(Sender, raw),
    io:format("raw=~w~n", [Result]),
    gen_tcp:close(S), gen_tcp:close(C).

huge_header() ->
    {S, C} = pair([binary,{active,false},{packet,4}]),
    ok = gen_tcp:send(C, <<16#7FFFFFF0:32, "abc">>),
    R1 = gen_tcp:recv(S, 0, 300),
    ok = gen_tcp:send(C, binary:copy(<<7>>, 1 bsl 20)),
    R2 = gen_tcp:recv(S, 0, 300),
    gen_tcp:close(C),
    R3 = gen_tcp:recv(S, 0, 3000),
    io:format("huge=~w/~w/~w~n", [R1, R2, R3]),
    gen_tcp:close(S).

overflow_header() ->
    {S, C} = pair([binary,{active,false},{packet,4}]),
    ok = gen_tcp:send(C, <<16#7FFFFFFC:32, "a">>),
    R = gen_tcp:recv(S, 0, 3000),
    io:format("overflow=~w~n", [R]),
    gen_tcp:close(S), gen_tcp:close(C).

%% Peak resident memory of this VM, from /proc/self/status. The kernel
%% always writes exactly one `VmHWM:` line, so the pattern match reports
%% anything else by failing the probe outright.
hwm() ->
    {ok, Status} = file:read_file("/proc/self/status"),
    [Line] = [L || L <- binary:split(Status, <<"\n">>, [global]),
                   binary:match(L, <<"VmHWM:">>) =/= nomatch],
    [<<"VmHWM:">>, Kb | _] = binary:split(Line, [<<" ">>, <<"\t">>], [global, trim_all]),
    binary_to_list(Kb).
"#;

fn run(cmd: &mut Command) -> String {
    let out = output_bounded(cmd, Duration::from_secs(60));
    assert!(out.status.success(), "probe failed: {out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn run_both(otp_root: &Path, script: &Path) -> (String, String) {
    let otp = run(Command::new(tool_bin(otp_root, "escript")).arg(script));
    let dream = run(Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off"));
    (otp, dream)
}

fn write_probe() -> TempFile {
    executable_tempfile("inet-large-packet", ".escript", PROBE)
}

/// The probe's output without its peak-memory line, and that line's value.
/// The measurement must be unique and well-formed: multiple or non-numeric
/// `hwm_kb=` markers fail loudly instead of silently keeping the first.
fn split_hwm(output: &str) -> (Vec<&str>, Option<u64>) {
    let (hwm, lines): (Vec<&str>, Vec<&str>) =
        output.lines().partition(|line| line.starts_with("hwm_kb="));
    assert_eq!(
        hwm.len(),
        1,
        "the probe must report exactly one peak-memory marker: {hwm:?}"
    );
    let kb = hwm
        .first()
        .and_then(|line| line.strip_prefix("hwm_kb="))
        .and_then(|kb| kb.parse().ok());
    (lines, kb)
}

#[test]
fn large_and_huge_declared_tcp_packets_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_probe();
    let (otp, dream) = run_both(&otp_root, &script);
    let (otp_lines, _) = split_hwm(&otp);
    let (dream_lines, dream_hwm_kb) = split_hwm(&dream);

    assert_eq!(
        otp_lines,
        [
            "framed={16777216,true}",
            "raw={8388608,true}",
            "huge={error,timeout}/{error,timeout}/{error,closed}",
            "overflow={error,emsgsize}",
        ],
        "pinned OTP large-packet baseline changed"
    );
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM large-packet behavior diverged from OTP"
    );

    // The 2 GiB header must not commit its declared length: committing it
    // took the peak past 2.6 GB. The VM and the probe's binaries account for
    // well under 1 GB.
    let dream_hwm_kb = dream_hwm_kb.expect("DREAM reports its peak resident memory");
    assert!(
        dream_hwm_kb < 1536 * 1024,
        "DREAM's peak resident memory reached {dream_hwm_kb} kB"
    );
}
