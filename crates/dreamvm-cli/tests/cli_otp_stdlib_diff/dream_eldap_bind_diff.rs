//! Live `eldap` bind/search/close differential against pinned OTP 29.0.5.
//!
//! `eldap` is a common LDAP client (directory auth). It is pure Erlang: the
//! LDAP PDUs are ASN.1 BER, and the transport is `gen_tcp` in `{packet, asn1}`
//! passive mode. It auto-loads from OTP's real `.beam` on DREAM's native
//! substrate -- no C NIF or driver -- so it is *expected* to work, but it was
//! never in the differential suite.
//!
//! ## Method
//!
//! OTP ships no LDAP *server*, so one self-contained escript stands up a minimal
//! one on `127.0.0.1:0`. It reads the real client's BER-framed requests, echoes
//! each request's exact `messageID`, returns bind success, then returns one
//! valid `searchResEntry` followed by `searchResDone`, and finally observes the
//! client's unbind request. It also captures the exact bind and search request
//! bytes in ETS. The driver runs the real OTP `eldap` bytecode through
//! `open -> simple_bind -> search -> close` and emits five `tag|value` lines:
//!
//! * `bind|ok` -- the bind round-trip result,
//! * `bind_req_hex|<hex>` and `search_req_hex|<hex>` -- the exact request PDUs,
//! * `search|...` -- the decoded `eldap_search_result` containing the entry,
//! * `close|{ok,closed,true}` -- the client stopped and the server saw unbind.
//!
//! Both engines run the same protocol under a process-level wall-clock guard.
//! The escript emits `PROGRESS ...` markers before and after each round-trip;
//! they are excluded from semantic comparison but retained in timeout/failure
//! diagnostics. DREAM is pinned to one scheduler, whose boot executor emits a
//! live-process snapshot before its 30-second idle budget expires. The external
//! 45-second cap therefore cannot silently strand the test: the historical
//! drain-wedge signature includes both the last protocol milestone and the
//! scheduler snapshot.
//!
//! ## Closed verification
//!
//! The earlier broad claim that a second synchronous network operation wedges
//! the boot-eval path had no automated reproducer. This exact live LDAP session
//! is the missing verification: a pass establishes that bind, a multi-response
//! search, passive TCP wakeups, BER encode/decode, and asynchronous close all
//! complete through the escript front door. It does not make a broader claim
//! about arbitrary multi-operation socket workloads.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use support::{TempFile, executable_tempfile, result_lines};

const WALL_CLOCK_CAP: Duration = Duration::from_secs(45);

/// Self-contained LDAP server and real OTP `eldap` client driver.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! +S 1 -noshell
main(_) ->
    {ok, _} = application:ensure_all_started(eldap),
    ets:new(caps, [named_table, public, set]),
    {ok, LSock} = gen_tcp:listen(0, [binary, {active, false},
                                     {reuseaddr, true}, {ip, {127,0,0,1}}]),
    {ok, Port} = inet:port(LSock),
    spawn(fun() -> {ok, S} = gen_tcp:accept(LSock), serve(S) end),
    progress("listening"),
    {ok, H} = eldap:open(["127.0.0.1"], [{port, Port}, {timeout, 5000}]),
    progress("opened"),
    R_bind = eldap:simple_bind(H, "cn=admin,dc=dream", "secret"),
    progress("bound"),
    io:format("bind|~p~n", [R_bind]),
    io:format("bind_req_hex|~s~n", [hex(ets:lookup_element(caps, bind, 2, <<>>))]),

    R_search = eldap:search(H, [{base, "dc=dream"},
                                {scope, eldap:wholeSubtree()},
                                {filter, eldap:present("objectClass")},
                                {attributes, ["cn"]}]),
    progress("searched"),
    io:format("search|~0p~n", [R_search]),
    io:format("search_req_hex|~s~n",
              [hex(ets:lookup_element(caps, search, 2, <<>>))]),

    Monitor = monitor(process, H),
    ok = eldap:close(H),
    progress("close_requested"),
    Down = receive
        {'DOWN', Monitor, process, H, Reason} -> Reason
    after 5000 -> timeout
    end,
    UnbindSeen = wait_cap(unbind, 500),
    progress("closed"),
    io:format("close|~0p~n", [{ok, Down, UnbindSeen}]),
    halt(0).

%% ---- minimal LDAP server ----
serve(Sock) ->
    {Full, Content} = read_pdu(Sock),
    <<2, IL, Id:IL/binary, Rest/binary>> = Content,
    MsgId = <<2, IL, Id/binary>>,
    case binary:first(Rest) of
        16#60 ->                                    % bindRequest
            ets:insert(caps, {bind, Full}),
            progress("server_bind_received"),
            gen_tcp:send(Sock, ldap_result(MsgId, 16#61)),
            progress("server_bind_sent"),
            serve(Sock);
        16#63 ->                                    % searchRequest
            ets:insert(caps, {search, Full}),
            progress("server_search_received"),
            ok = gen_tcp:send(Sock, search_entry(MsgId)),
            ok = gen_tcp:send(Sock, ldap_result(MsgId, 16#65)),
            progress("server_search_sent"),
            serve(Sock);
        16#42 ->                                    % unbindRequest
            ets:insert(caps, {unbind, true}),
            progress("server_unbind_received"),
            gen_tcp:close(Sock)
    end.

read_pdu(Sock) ->
    {ok, <<Tag>>} = gen_tcp:recv(Sock, 1, 5000),
    {ok, <<L0>>} = gen_tcp:recv(Sock, 1, 5000),
    {LenBytes, ContentLen} =
        case L0 < 128 of
            true -> {<<L0>>, L0};
            false ->
                N = L0 - 128,
                {ok, Ext} = gen_tcp:recv(Sock, N, 5000),
                {<<L0, Ext/binary>>, binary:decode_unsigned(Ext)}
        end,
    {ok, Content} = gen_tcp:recv(Sock, ContentLen, 5000),
    {<<Tag, LenBytes/binary, Content/binary>>, Content}.

%% resultCode success(0), matchedDN "", diagnosticMessage ""
ldap_result(MsgId, OpTag) ->
    message(MsgId, tlv(OpTag, <<16#0a, 1, 0, 4, 0, 4, 0>>)).

%% One SearchResultEntry with cn=Alice. SearchResultEntry and the nested
%% PartialAttributeList use their real LDAP application/SEQUENCE/SET tags, so
%% eldap's generated ELDAPv3 decoder has to accept an actual search response.
search_entry(MsgId) ->
    Dn = tlv(4, <<"cn=alice,dc=dream">>),
    AttrType = tlv(4, <<"cn">>),
    AttrValues = tlv(16#31, tlv(4, <<"Alice">>)),
    Attribute = tlv(16#30, <<AttrType/binary, AttrValues/binary>>),
    Attributes = tlv(16#30, Attribute),
    message(MsgId, tlv(16#64, <<Dn/binary, Attributes/binary>>)).

message(MsgId, ProtocolOp) ->
    tlv(16#30, <<MsgId/binary, ProtocolOp/binary>>).

tlv(Tag, Content) ->
    Length = ber_length(byte_size(Content)),
    <<Tag, Length/binary, Content/binary>>.

ber_length(N) when N < 128 -> <<N>>;
ber_length(N) ->
    Bytes = binary:encode_unsigned(N),
    <<(16#80 bor byte_size(Bytes)), Bytes/binary>>.

wait_cap(Key, 0) ->
    ets:member(caps, Key);
wait_cap(Key, Attempts) ->
    case ets:member(caps, Key) of
        true -> true;
        false -> timer:sleep(10), wait_cap(Key, Attempts - 1)
    end.

progress(Label) -> io:format("PROGRESS ~s~n", [Label]).

hex(Bin) -> lists:flatten([io_lib:format("~2.16.0b", [B]) || <<B>> <= Bin]).
"#;

fn write_driver() -> TempFile {
    executable_tempfile("eldap-bind", ".escript", DRIVER)
}

#[derive(Debug)]
struct Run {
    output: String,
    status: i32,
    timed_out: bool,
}

/// Run the driver with a hard wall-clock cap. The combined transcript retains
/// the protocol progress markers and DREAM's boot-executor process snapshot so
/// a failure identifies the exact completed round-trip and parked process.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Run {
    let mut child = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_SCHEDULERS", "1")
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .env("LANG", "C.UTF-8")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn eldap driver");
    let start = Instant::now();
    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll eldap driver") {
            Some(_) => break,
            None if start.elapsed() >= WALL_CLOCK_CAP => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    }
    let out = child.wait_with_output().expect("collect eldap driver");
    Run {
        output: format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
        status: out.status.code().unwrap_or(-1),
        timed_out,
    }
}

fn assert_completed(engine: &str, run: &Run) {
    assert!(
        !run.timed_out,
        "{engine} eldap session exceeded the {WALL_CLOCK_CAP:?} external cap; \
         transcript retains the last PROGRESS marker and any DREAM scheduler snapshot:\n{}",
        run.output
    );
    assert_eq!(
        run.status, 0,
        "{engine} eldap session exited with status {}; transcript retains the \
         last PROGRESS marker and any DREAM scheduler snapshot:\n{}",
        run.status, run.output
    );
}

/// The real `eldap` client's bind, multi-response search, and close session
/// matches pinned OTP through DREAM's escript, TCP, and ASN.1 paths.
#[test]
#[ignore = "OTP-oracle subprocess; opens a local TCP listener; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_eldap_session_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_eldap_session_matches_otp requires mise OTP 29.0.5");
        return;
    };
    let script = write_driver();

    let otp_run = run_driver(
        &support::tool_bin(&otp_root, "escript"),
        &[],
        &script,
        &otp_root,
    );
    assert_completed("OTP 29.0.5", &otp_run);
    let otp_lines = result_lines(&otp_run.output);
    // Sanity: pin the decoded entry and close lifecycle so a malformed server
    // cannot make both engines agree vacuously.
    assert_eq!(
        otp_lines.len(),
        5,
        "sanity: OTP 29.0.5 eldap driver emitted {} lines, expected 5 -- output:\n{}",
        otp_lines.len(),
        otp_run.output
    );
    assert_eq!(
        otp_lines[0], "bind|ok",
        "sanity: OTP 29.0.5 eldap bind did not succeed:\n{}",
        otp_run.output
    );
    assert!(
        otp_lines[1].starts_with("bind_req_hex|30"),
        "sanity: OTP 29.0.5 bindRequest was not a BER SEQUENCE:\n{}",
        otp_run.output
    );
    assert_eq!(
        otp_lines[2],
        "search|{ok,{eldap_search_result,[{eldap_entry,\"cn=alice,dc=dream\",[{\"cn\",[\"Alice\"]}]}],[],asn1_NOVALUE}}",
        "sanity: OTP 29.0.5 did not decode the expected LDAP entry:\n{}",
        otp_run.output
    );
    assert!(
        otp_lines[3].starts_with("search_req_hex|30"),
        "sanity: OTP 29.0.5 searchRequest was not a BER SEQUENCE:\n{}",
        otp_run.output
    );
    assert_eq!(
        otp_lines[4], "close|{ok,closed,true}",
        "sanity: OTP 29.0.5 close did not stop the client and emit unbind:\n{}",
        otp_run.output
    );

    let dream_run = run_driver(&support::dream_bin(), &["escript"], &script, &otp_root);
    assert_completed("DREAM", &dream_run);
    let dream_lines = result_lines(&dream_run.output);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM eldap bind/search/close session diverged from OTP 29.0.5; \
         full DREAM transcript (including progress and scheduler diagnostics):\n{}",
        dream_run.output
    );
}
