//! Differential test: a **live megaco MG<->MGC session** over loopback UDP on
//! DREAM (`dreamvm escript`) produces byte-identical transaction replies and
//! callback sequences to OTP-29's own `escript`.
//!
//! ## Why this is a deeper megaco surface than the codec
//!
//! The committed `megaco_codec_diff` proves the three production message
//! encoders (`megaco_pretty_text_encoder` / `megaco_compact_text_encoder` /
//! `megaco_ber_encoder`) are byte-faithful. This test exercises the layer
//! above: the **session runtime**. It boots two real megaco users in **one VM**
//! -- an MGC and an MG -- over the `megaco_udp` loopback transport, and drives a
//! real H.248 transaction exchange:
//!
//! - the MG `megaco:connect/4`s to the MGC (the control connection),
//! - the MG sends a ServiceChange ("cold boot", `restart`/`901`) transaction
//!   with `megaco:call/3`; the MGC auto-connects on first receipt, its
//!   `handle_trans_request/N` callback builds the ServiceChangeReply, and the
//!   reply round-trips back to the MG,
//! - the MG then sends a Notify transaction (an `ObservedEvent`); the MGC
//!   replies with a NotifyReply,
//! - `conn_info`/`user_info` are probed, then the MG `megaco:disconnect/2`s and
//!   the MGC's `handle_disconnect/N` fires.
//!
//! This drives the whole megaco session stack on DREAM: the `gen_udp` loopback
//! transport, the pretty-text message codec on the live socket, the
//! `megaco_messenger` transaction state machine (request/reply correlation,
//! transaction-id management), and -- critically -- the **user callback
//! contract** (`handle_connect` / `handle_trans_request` / `handle_disconnect`,
//! their argument shapes and return values), all as OTP bytecode on the DREAM
//! VM.
//!
//! ## The cwd-autoload dependency (what this test pins down)
//!
//! The megaco user callback module lives next to the escript in the launch
//! directory, not on any `-pa` ebin. OTP's default code path ends with the cwd
//! entry `"."` (`code_server.erl:111` seeds `... ++ ["."]`), so the callback
//! `.beam` auto-loads on first reference -- including the dynamic
//! `apply(UserMod, handle_connect, Args)` dispatch `megaco_messenger` uses. The
//! test runs each VM with its cwd set to the directory holding the compiled
//! callback `.beam`; a regression that drops `"."` from DREAM's default code
//! path makes the very first `handle_connect` raise `undef` and the connection
//! is refused, which this test catches as a hard divergence.
//!
//! ## OTP source (pinned 29.0.5)
//!
//! - `lib/megaco/src/app/megaco.erl` -- `start_user`/`connect`/`call`/
//!   `disconnect`/`user_info`/`conn_info`.
//! - `lib/megaco/src/engine/megaco_messenger.erl` -- `do_connect`/the callback
//!   `apply` dispatch + the transaction state machine.
//! - `lib/megaco/src/udp/megaco_udp.erl` -- the loopback UDP transport.
//!
//! Skips clean when the pinned OTP toolchain (or the megaco app) is absent.

#[allow(unused_imports)]
use crate::support;

use support::TempDir;

use std::path::{Path, PathBuf};
use std::process::Command;

/// `lib/megaco-*` (versioned) directory in the pinned tree.
fn megaco_app_dir(otp_root: &Path) -> Option<PathBuf> {
    let lib = otp_root.join("lib");
    std::fs::read_dir(&lib)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("megaco-"))
        })
}

fn tempdir(tag: &str) -> TempDir {
    support::tempdir(&format!("megaco-{tag}"))
}

/// The megaco user callback module. `user_args = [CollectorPid, Role]` are
/// appended to each callback's base arg list by `megaco_messenger`, so e.g.
/// `handle_connect/2` becomes `handle_connect/4` here.
const CALLBACK_ERL: &str = r#"-module(megaco_session_cb).
-include_lib("megaco/include/megaco.hrl").
-include_lib("megaco/include/megaco_message_v1.hrl").

-export([handle_connect/4, handle_disconnect/5,
         handle_syntax_error/5, handle_message_error/5,
         handle_trans_request/5, handle_trans_long_request/5,
         handle_trans_reply/7, handle_trans_ack/7]).

handle_connect(CH, _PV, Coll, Role) ->
    Coll ! {cb, Role, {handle_connect, CH#megaco_conn_handle.remote_mid}},
    ok.

handle_disconnect(CH, _PV, Reason, Coll, Role) ->
    Coll ! {cb, Role, {handle_disconnect, CH#megaco_conn_handle.remote_mid,
                       simplify_reason(Reason)}},
    ok.

handle_syntax_error(_RH, _PV, ED, Coll, Role) ->
    Coll ! {cb, Role, {handle_syntax_error, ED}},
    reply.

handle_message_error(_CH, _PV, ED, Coll, Role) ->
    Coll ! {cb, Role, {handle_message_error, ED}},
    ok.

handle_trans_request(_CH, _PV, ARs, Coll, Role) ->
    Coll ! {cb, Role, {handle_trans_request, length(ARs)}},
    Replies = [reply_for(AR) || AR <- ARs],
    {discard_ack, Replies}.

handle_trans_long_request(_CH, _PV, _Data, Coll, Role) ->
    Coll ! {cb, Role, handle_trans_long_request},
    {discard_ack, []}.

handle_trans_reply(CH, _PV, UserReply, _ReplyData, _Extra, Coll, Role) ->
    Coll ! {cb, Role, {handle_trans_reply, CH#megaco_conn_handle.remote_mid,
                       tag_reply(UserReply)}},
    ok.

handle_trans_ack(_CH, _PV, AckStatus, _AckData, _Extra, Coll, Role) ->
    Coll ! {cb, Role, {handle_trans_ack, AckStatus}},
    ok.

reply_for(#'ActionRequest'{contextId = Cid, commandRequests = CRs}) ->
    CmdReplies = lists:flatten([cmd_reply(CR) || CR <- CRs]),
    #'ActionReply'{contextId = Cid, commandReply = CmdReplies}.

cmd_reply(#'CommandRequest'{command = {serviceChangeReq, SCR}}) ->
    [TID|_] = SCR#'ServiceChangeRequest'.terminationID,
    Res = {serviceChangeResParms,
           #'ServiceChangeResParm'{serviceChangeMgcId = {deviceName, "mgc"}}},
    {serviceChangeReply,
     #'ServiceChangeReply'{terminationID = [TID],
                           serviceChangeResult = Res}};
cmd_reply(#'CommandRequest'{command = {notifyReq, NR}}) ->
    {notifyReply,
     #'NotifyReply'{terminationID = NR#'NotifyRequest'.terminationID}}.

tag_reply({ok, _}) -> ok_reply;
tag_reply({error, R}) -> {error_reply, R};
tag_reply(Other) -> Other.

simplify_reason({user_disconnect, R}) -> {user_disconnect, R};
simplify_reason(R) -> R.
"#;

/// The session driver escript. Args: `MgcPort` `MgPort`. Boots an MGC + an MG
/// in one VM over loopback `megaco_udp`, runs ServiceChange + Notify
/// transactions, drains the ordered callback log, and prints one normalized
/// line per probe. Both VMs must print identical lines.
const SESSION_ESCRIPT: &str = r#"#!/usr/bin/env escript
%%! -noshell
-include_lib("megaco/include/megaco.hrl").
-include_lib("megaco/include/megaco_message_v1.hrl").

-define(LOOP, {127,0,0,1}).

main([MgcPortS, MgPortS]) ->
    MgcPort = list_to_integer(MgcPortS),
    MgPort  = list_to_integer(MgPortS),
    process_flag(trap_exit, true),
    {ok, _} = application:ensure_all_started(megaco),

    Coll = self(),
    MgcMid = {deviceName, "mgc"},
    MgMid  = {deviceName, "mg"},
    Enc = megaco_pretty_text_encoder,

    ok = megaco:start_user(MgcMid, [{send_mod, megaco_udp},
                                    {encoding_mod, Enc}, {encoding_config, []},
                                    {user_mod, megaco_session_cb},
                                    {user_args, [Coll, mgc]}]),
    MgcRH = megaco:user_info(MgcMid, receive_handle),
    {ok, MgcTransport} = megaco_udp:start_transport(),
    {ok, MgcSock, _MgcCtl} = megaco_udp:open(MgcTransport,
        [{port, MgcPort}, {receive_handle, MgcRH}, {module, megaco}]),
    out("mgc_receive_handle_record", is_record(MgcRH, megaco_receive_handle)),

    ok = megaco:start_user(MgMid, [{send_mod, megaco_udp},
                                   {encoding_mod, Enc}, {encoding_config, []},
                                   {user_mod, megaco_session_cb},
                                   {user_args, [Coll, mg]}]),
    MgRH = megaco:user_info(MgMid, receive_handle),
    {ok, MgTransport} = megaco_udp:start_transport(),
    {ok, MgSock, MgControlPid} = megaco_udp:open(MgTransport,
        [{port, MgPort}, {receive_handle, MgRH}, {module, megaco}]),
    SendHandle = megaco_udp:create_send_handle(MgSock, ?LOOP, MgcPort),

    {ok, MgConnH} = megaco:connect(MgRH, MgcMid, SendHandle, MgControlPid),
    out("mg_connect_ok", ok),
    out("mg_conn_local_mid",  MgConnH#megaco_conn_handle.local_mid),
    out("mg_conn_remote_mid", MgConnH#megaco_conn_handle.remote_mid),

    Root = #megaco_term_id{id = ["root"]},

    SCP = #'ServiceChangeParm'{serviceChangeMethod  = restart,
                               serviceChangeReason  = [[$9,$0,$1]],
                               serviceChangeAddress = asn1_NOVALUE},
    SCR = #'ServiceChangeRequest'{terminationID = [Root],
                                  serviceChangeParms = SCP},
    SCAR = #'ActionRequest'{contextId = ?megaco_null_context_id,
        commandRequests = [#'CommandRequest'{command = {serviceChangeReq, SCR}}]},
    out("servicechange_reply", megaco:call(MgConnH, [SCAR], [])),

    timer:sleep(200),

    TimeStamp = #'TimeNotation'{date = "20260620", time = "12000000"},
    Event = #'ObservedEvent'{eventName = "al/of", timeNotation = TimeStamp},
    OED = #'ObservedEventsDescriptor'{requestId = 2476, observedEventLst = [Event]},
    NReq = #'NotifyRequest'{terminationID = [Root],
                            observedEventsDescriptor = OED},
    NAR = #'ActionRequest'{contextId = ?megaco_null_context_id,
        commandRequests = [#'CommandRequest'{command = {notifyReq, NReq}}]},
    out("notify_reply", megaco:call(MgConnH, [NAR], [])),

    timer:sleep(200),

    out("mgc_conn_count", length(megaco:user_info(MgcMid, connections))),
    out("mg_conn_count",  length(megaco:user_info(MgMid, connections))),
    out("mg_conn_version", megaco:conn_info(MgConnH, protocol_version)),

    out("mg_disconnect", megaco:disconnect(MgConnH, shutdown)),
    timer:sleep(100),

    drain_callbacks(),

    catch megaco:stop_user(MgcMid),
    catch megaco:stop_user(MgMid),
    %% The transport supervisor owns the UDP servers and their sockets (the
    %% sockets are opened for it, not for this process), so stopping it is what
    %% retires them; megaco_udp:close/1 takes a socket and cannot be given the
    %% supervisor.
    out("mgc_transport_retired", stop_transport(MgcTransport)),
    out("mg_transport_retired", stop_transport(MgTransport)),
    out("mgc_socket_retired", socket_retired(MgcSock, 50)),
    out("mg_socket_retired", socket_retired(MgSock, 50)),
    application:stop(megaco),
    halt(0).

out(Tag, Val) ->
    io:format("~s: ~p~n", [Tag, Val]).

%% Waits up to Tries * 100 ms for the socket's port to be gone.
socket_retired(Sock, Tries) ->
    case erlang:port_info(Sock) of
        undefined -> true;
        _ when Tries =< 0 -> false;
        _ -> timer:sleep(100), socket_retired(Sock, Tries - 1)
    end.

%% Stops a transport supervisor and reports whether it went down.
stop_transport(Transport) ->
    Mon = erlang:monitor(process, Transport),
    megaco_udp:stop_transport(Transport),
    receive
        {'DOWN', Mon, process, Transport, _} -> true
    after 5000 -> false
    end.

drain_callbacks() ->
    receive
        {cb, Who, What} ->
            io:format("cb ~p: ~p~n", [Who, What]),
            drain_callbacks()
    after 300 ->
            ok
    end.
"#;

struct Run {
    stdout: String,
    code: i32,
}

fn run(cmd: &mut Command, cwd: &Path) -> Run {
    let out = cmd.current_dir(cwd).output().expect("spawn process");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        code: out.status.code().unwrap_or(-1),
    }
}

/// Drop the SASL/application report scaffolding so the operation results line
/// up. The megaco transaction replies and the callback log are fully
/// deterministic (no wall-clock values), so nothing else is masked.
fn normalize(stdout: &str) -> String {
    let mut out = String::new();
    for line in stdout.lines() {
        let l = line.trim_end();
        if l.is_empty() {
            continue;
        }
        let t = l.trim_start();
        if l.contains("INFO REPORT")
            || l.contains("PROGRESS REPORT")
            || t.starts_with("application:")
            || t.starts_with("exited:")
            || t.starts_with("started_at:")
            || t.starts_with("type:")
        {
            continue;
        }
        out.push_str(l);
        out.push('\n');
    }
    out
}

/// A live megaco MG<->MGC session over loopback UDP produces byte-identical
/// transaction replies and callback sequences on DREAM and OTP-29.
#[test]
fn dream_megaco_mg_mgc_session_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_megaco_mg_mgc_session_matches_otp requires mise OTP 29.0.5");
        return;
    };
    let Some(megaco_dir) = megaco_app_dir(&otp_root) else {
        eprintln!("skip: megaco app not found in the pinned OTP tree");
        return;
    };
    if !megaco_dir.join("ebin/megaco_udp.beam").is_file() {
        eprintln!("skip: megaco_udp not present in the pinned megaco app");
        return;
    }

    // Compile the callback module once into a shared dir, then run each VM with
    // its cwd set to a per-VM dir that holds a copy of the compiled .beam + the
    // escript. The cwd-autoload (`"."` code-path entry) is what resolves the
    // callback module; running from the dir is the whole point of the probe.
    let otp_dir = tempdir("otp");
    let dream_dir = tempdir("dream");

    for d in [&otp_dir, &dream_dir] {
        let erl = d.join("megaco_session_cb.erl");
        std::fs::write(&erl, CALLBACK_ERL).expect("write callback .erl");
        std::fs::write(d.join("megaco_session.escript"), SESSION_ESCRIPT).expect("write escript");
        let st = Command::new(support::tool_bin(&otp_root, "erlc"))
            .arg(&erl)
            .current_dir(d)
            .status()
            .expect("spawn erlc");
        assert!(st.success(), "erlc failed to compile the callback module");
        assert!(
            d.join("megaco_session_cb.beam").is_file(),
            "callback .beam not produced in {d:?}"
        );
    }

    // Distinct UDP ports per VM so the two sessions never collide on loopback,
    // offset by the pid to avoid clashing with a concurrent test run.
    let base_port = 15000 + (std::process::id() % 1000);
    let otp_mgc = base_port.to_string();
    let otp_mg = (base_port + 1).to_string();
    let dr_mgc = (base_port + 2).to_string();
    let dr_mg = (base_port + 3).to_string();

    let mut otp_cmd = Command::new(support::tool_bin(&otp_root, "escript"));
    otp_cmd
        .arg("megaco_session.escript")
        .args([&otp_mgc, &otp_mg]);
    let otp = run(&mut otp_cmd, &otp_dir);

    let mut dream_cmd = Command::new(support::dream_bin());
    dream_cmd
        .arg("escript")
        .arg("megaco_session.escript")
        .args([&dr_mgc, &dr_mg])
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let dream = run(&mut dream_cmd, &dream_dir);

    let otp_norm = normalize(&otp.stdout);
    let dream_norm = normalize(&dream.stdout);

    // Sanity: OTP must actually have run the session (the ServiceChange reply
    // round-trip is the spine).
    assert!(
        otp_norm.contains("servicechange_reply:") && otp_norm.contains("serviceChangeReply"),
        "sanity: OTP did not return the expected ServiceChange reply; \
         stdout was:\n{}",
        otp.stdout
    );
    // Sanity: the MGC auto-connect + both transaction-request callbacks fired.
    assert!(
        otp_norm.contains("cb mgc: {handle_connect,{deviceName,\"mg\"}}")
            && otp_norm.matches("{handle_trans_request,1}").count() == 2,
        "sanity: OTP callback sequence unexpected; stdout was:\n{}",
        otp.stdout
    );

    // Sanity: the teardown retired both sockets and both transports on OTP.
    for tag in [
        "mgc_socket_retired: true",
        "mg_socket_retired: true",
        "mgc_transport_retired: true",
        "mg_transport_retired: true",
    ] {
        assert!(
            otp_norm.contains(tag),
            "sanity: OTP teardown did not report `{tag}`; stdout was:\n{}",
            otp.stdout
        );
    }

    assert_eq!(
        dream_norm, otp_norm,
        "live megaco MG<->MGC session diverged from C BEAM.\n\
         === DREAM ===\n{}\n=== OTP ===\n{}\n\
         (raw DREAM stdout for debugging:\n{}\n)",
        dream_norm, otp_norm, dream.stdout
    );
    assert_eq!(
        dream.code, otp.code,
        "megaco session escript exit code diverged: dream={} otp={}",
        dream.code, otp.code
    );
}
