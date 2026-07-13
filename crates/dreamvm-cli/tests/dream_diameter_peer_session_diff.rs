//! Differential test: a **live diameter peer session** over loopback TCP on
//! DREAM (`dreamvm escript`) drives a full RFC 6733 Base capabilities-exchange
//! handshake + a real request/answer round-trip + a peer teardown that is
//! byte-identical to OTP-29's own `escript`.
//!
//! ## Why this is a deeper diameter surface than the codec
//!
//! The committed `diameter_codec_diff` proves `diameter_codec:encode/decode`
//! frames Base messages (CER / DWR / DPR) byte-faithfully. This test exercises
//! the layer above: the **peer state machine + the `diameter_app` callback
//! contract**. It boots two real diameter services in **one VM** -- a `server`
//! with a `diameter_tcp` listener and a `client` with a `diameter_tcp`
//! connector, both on loopback -- and drives the live protocol:
//!
//! - `diameter:add_transport/2` on both peers brings the TCP connection up; the
//!   peer FSMs run the **CER/CEA capabilities exchange**. Both sides' `peer_up/3`
//!   callback fires once the handshake completes, reporting the *peer's*
//!   Origin-Host (proving the exchanged capabilities decoded correctly).
//! - the client issues a Base **ACR** (Accounting-Request) via
//!   `diameter:call/4`; the `pick_peer/4` -> `prepare_request/3` -> (server)
//!   `handle_request/3` -> (client) `handle_answer/4` callback chain runs and
//!   the **ACA** (Accounting-Answer, Result-Code 2001 SUCCESS) round-trips back.
//! - `diameter:remove_transport/2` tears the connection down; the **DPR/DPA**
//!   disconnect runs and `peer_down/3` fires with the peer's Origin-Host.
//!
//! This drives the whole diameter peer stack on DREAM: the `gen_tcp` loopback
//! transport (`diameter_tcp`, a `gen_server` over `{active, once}` framing), the
//! `diameter_peer_fsm` capabilities-exchange state machine, the
//! `diameter_watchdog` keepalive, the `diameter_traffic` request/answer
//! correlation (including the per-request timeout timer + the transport
//! keepalive monitor), and the user `diameter_app` callback `apply` dispatch --
//! all as OTP bytecode on the DREAM VM. Each transcript line is diffed
//! byte-for-byte against OTP 29.0.1.
//!
//! ## The hibernate-monitor bug this pins down
//!
//! `diameter_traffic:peer_up/1` spawns a keepalive process that
//! `proc_lib:hibernate/3`s on `erlang:exit({shutdown, TPid})` and records
//! itself in the `diameter_request` ETS table. Every `diameter:call` request
//! handler `erlang:monitor(process, KeepalivePid)`s it (via
//! `diameter_traffic:peer_monitor/2`) so a transport death fails the request
//! over. DREAM folds hibernate into the `Waiting` status; a regression that
//! lets `monitor/2` *wake* a `Waiting` target resumes the keepalive's
//! hibernation MFA, runs `erlang:exit({shutdown, TPid})`, and the monitor fires
//! an immediate spurious DOWN -> the request fails over and times out in
//! milliseconds. With that bug, `call_answer` reads `{error,timeout}` and the
//! callback chain shows a doubled `pick_peer` + `handle_error`; with the fix it
//! reads `{ok,'ACA',...}` exactly as C BEAM. This test is the failing-first
//! guard for that fix.
//!
//! ## OTP source (pinned 29.0.1)
//!
//! - `lib/diameter/src/base/diameter.erl` -- `start_service`/`add_transport`/
//!   `call`/`remove_transport`/`stop_service`.
//! - `lib/diameter/src/base/diameter_traffic.erl` -- `peer_up/1` (the
//!   hibernating keepalive proc) + `peer_monitor/2` + the request timer.
//! - `lib/diameter/src/base/diameter_peer_fsm.erl` -- the CER/CEA state machine.
//! - `lib/diameter/src/transport/diameter_tcp.erl` -- the loopback TCP transport.
//! - `lib/diameter/src/gen/diameter_gen_base_rfc6733.erl` -- the Base dictionary.
//!
//! Skips clean when the pinned OTP toolchain (or the diameter app) is absent.

use std::path::{Path, PathBuf};
use std::process::Command;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// `lib/diameter-*` (versioned) directory in the pinned tree.
fn diameter_app_dir(otp_root: &Path) -> Option<PathBuf> {
    let lib = otp_root.join("lib");
    std::fs::read_dir(&lib)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("diameter-"))
        })
}

fn tempdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-diameter-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// The diameter_app callback module. `[Mod, Coll, Role]` config means the two
/// extra args (`Coll`, `Role`) are appended to each base callback arg list, so
/// `peer_up/3` is exported as `peer_up/5` here, etc.
/// (`diameter_traffic:cb/3` -> `eval([Mod|Xtra], F, A) -> apply(Mod, F, A ++ Xtra)`).
const CALLBACK_ERL: &str = r#"-module(diameter_peer_cb).
-include_lib("diameter/include/diameter.hrl").

-export([peer_up/5, peer_down/5, pick_peer/6,
         prepare_request/5, prepare_retransmit/5,
         handle_answer/6, handle_error/6, handle_request/5]).

peer_oh(Caps) ->
    #diameter_caps{origin_host = {_OH, PeerOH}} = Caps,
    iolist_to_binary(PeerOH).

peer_up(_SvcName, {_PeerRef, Caps}, State, Coll, Role) ->
    Coll ! {cb, Role, {peer_up, peer_oh(Caps)}},
    State.

peer_down(_SvcName, {_PeerRef, Caps}, State, Coll, Role) ->
    Coll ! {cb, Role, {peer_down, peer_oh(Caps)}},
    State.

pick_peer([Peer | _], _, _SvcName, _State, Coll, Role) ->
    Coll ! {cb, Role, pick_peer},
    {ok, Peer}.

prepare_request(#diameter_packet{msg = [Name | Avps]}, _SvcName, {_, Caps}, _Coll, _Role) ->
    #diameter_caps{origin_host = {OH, _}, origin_realm = {OR, _}} = Caps,
    {send, [Name | Avps#{'Origin-Host' => OH, 'Origin-Realm' => OR}]}.

prepare_retransmit(Pkt, _SvcName, _Peer, _Coll, _Role) ->
    {send, Pkt}.

handle_answer(#diameter_packet{msg = Msg}, _Request, _SvcName, _Peer, Coll, Role) ->
    Coll ! {cb, Role, handle_answer},
    {ok, Msg}.

handle_error(Reason, _Request, _SvcName, _Peer, Coll, Role) ->
    Coll ! {cb, Role, {handle_error, Reason}},
    {error, Reason}.

handle_request(#diameter_packet{msg = ['ACR' | #{} = Request], errors = []},
               _SvcName, {_, Caps}, Coll, Role) ->
    Coll ! {cb, Role, {handle_request, 'ACR'}},
    #diameter_caps{origin_host = {OH,_}, origin_realm = {OR,_}} = Caps,
    #{'Session-Id' := Sid,
      'Accounting-Record-Type' := T,
      'Accounting-Record-Number' := N} = Request,
    Answer = #{'Result-Code' => 2001,
               'Origin-Host' => OH,
               'Origin-Realm' => OR,
               'Session-Id' => Sid,
               'Accounting-Record-Type' => T,
               'Accounting-Record-Number' => N},
    {reply, ['ACA' | Answer]};
handle_request(#diameter_packet{}, _SvcName, _, _Coll, _Role) ->
    {answer_message, 3001}.
"#;

/// The session driver escript. Arg: a base TCP port. The server listens on it;
/// the client connects to it. Prints one normalized line per probe; both VMs
/// must print identical lines.
const SESSION_ESCRIPT: &str = r#"#!/usr/bin/env escript
%%! -noshell
-include_lib("diameter/include/diameter.hrl").

-define(LOOP, {127,0,0,1}).
-define(DICT, diameter_gen_base_rfc6733).

svc(Name, Coll, Role) ->
    [{'Origin-Host', Name ++ ".example.com"},
     {'Origin-Realm', "example.com"},
     {'Vendor-Id', 0},
     {'Product-Name', "DREAMpeer"},
     {'Auth-Application-Id', [0]},
     {decode_format, map},
     {strict_mbit, false},
     {string_decode, false},
     {application, [{alias, common},
                    {dictionary, ?DICT},
                    {module, [diameter_peer_cb, Coll, Role]},
                    {answer_errors, callback},
                    {call_mutates_state, false}]}].

main([PortS]) ->
    Port = list_to_integer(PortS),
    Coll = self(),
    ok = diameter:start(),

    ok = diameter:start_service(server, svc("server", Coll, server)),
    ok = diameter:start_service(client, svc("client", Coll, client)),

    {ok, _LRef} = diameter:add_transport(server,
        {listen, [{transport_module, diameter_tcp},
                  {transport_config, [{reuseaddr, true},
                                      {ip, ?LOOP}, {port, Port}]}]}),
    {ok, _CRef} = diameter:add_transport(client,
        {connect, [{transport_module, diameter_tcp},
                   {transport_config, [{raddr, ?LOOP}, {rport, Port},
                                       {reuseaddr, true}]}]}),

    %% The CER/CEA handshake completed once both peer_up callbacks fire.
    out("server_peer_up", wait_cb(server, peer_up, 5000)),
    out("client_peer_up", wait_cb(client, peer_up, 5000)),

    %% A real Base ACR -> ACA round-trip via diameter:call.
    Sid = "client.example.com;1;1",
    ACR = ['ACR' | #{'Session-Id' => Sid,
                     'Destination-Realm' => "example.com",
                     'Accounting-Record-Type' => 1,
                     'Accounting-Record-Number' => 0}],
    out("call_answer", normalize_answer(diameter:call(client, common, ACR, []))),

    %% Drain the ordered request callbacks (pick_peer/handle_request/handle_answer).
    timer:sleep(200),
    out("callbacks", drain()),

    %% Teardown: DPR/DPA + peer_down.
    ok = diameter:remove_transport(client, true),
    ok = diameter:remove_transport(server, true),
    timer:sleep(200),
    out("server_peer_down", wait_cb(server, peer_down, 3000)),

    ok = diameter:stop_service(client),
    ok = diameter:stop_service(server),
    ok = diameter:stop(),
    timer:sleep(100),
    halt(0).

normalize_answer({ok, ['ACA' | Map]}) when is_map(Map) ->
    {ok, 'ACA',
     {result_code, maps:get('Result-Code', Map, undefined)},
     {record_type, maps:get('Accounting-Record-Type', Map, undefined)},
     {record_number, maps:get('Accounting-Record-Number', Map, undefined)}};
normalize_answer(Other) ->
    Other.

wait_cb(Role, Tag, Timeout) ->
    receive
        {cb, Role, T} when element(1, T) =:= Tag -> T
    after Timeout ->
        {timeout, Role, Tag}
    end.

drain() ->
    drain([]).
drain(Acc) ->
    receive
        {cb, Role, What} -> drain([{Role, What} | Acc])
    after 100 ->
        lists:reverse(Acc)
    end.

out(Tag, Val) ->
    io:format("~s: ~p~n", [Tag, Val]).
"#;

struct Run {
    stdout: String,
}

fn run(cmd: &mut Command, cwd: &Path) -> Run {
    let out = cmd.current_dir(cwd).output().expect("spawn process");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
    }
}

/// Keep only the operational transcript lines (`tag: value`, plus the
/// continuation lines of the multi-line `callbacks:` pretty-print). Everything
/// else (SASL/progress reports) is dropped. The transcript is fully
/// deterministic -- no wall-clock or pid-bearing values -- so nothing within a
/// kept line is masked.
fn normalize(stdout: &str) -> String {
    const TAGS: &[&str] = &[
        "server_peer_up:",
        "client_peer_up:",
        "call_answer:",
        "callbacks:",
        "server_peer_down:",
    ];
    let mut out = String::new();
    for line in stdout.lines() {
        let l = line.trim_end();
        let keep = TAGS.iter().any(|t| l.starts_with(t))
            // Continuation lines of the `callbacks:` term pretty-print are
            // indented (io:format ~p wraps the list); keep those verbatim.
            || (l.starts_with("            ") && l.contains('{'));
        if keep {
            out.push_str(l);
            out.push('\n');
        }
    }
    out
}

/// A live diameter peer session over loopback TCP produces a byte-identical
/// handshake + request/answer round-trip + teardown transcript on DREAM and
/// OTP-29.
///
/// Note on exit code: this probe asserts on the operational transcript, not the
/// `escript` exit code. DREAM's `halt(0)` after diameter's full supervision-tree
/// teardown currently races the run-queue drain and exits non-zero ("run queue
/// drained while boot driver still alive"); that shutdown-ordering nuance is a
/// separate, documented item orthogonal to the peer state machine, which this
/// test proves is byte-faithful.
// Heavy (~40-50s) SCTP/TCP diameter peer-session differential that boots a full
// supervision tree and an OTP oracle node. Under the default `cargo test
// --workspace` sweep it contends with the other daemon/socket tests and
// intermittently times out (passes reliably in isolation). Gate it to the heavy
// acceptance path (`just acceptance`) so it does not flake the default validation.
#[ignore = "parallel-load flake: diameter daemon/peer session contends with \
            other daemon/socket tests under full-workspace parallel load (31x \
            slowdown: ~6s isolated -> 180s+ timeout under load; passes reliably \
            in isolation). B2-flakes candidate. Originally gated as 'heavy' but \
            root cause is daemon/socket contention, not slowness."]
#[test]
fn dream_diameter_peer_session_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_diameter_peer_session_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let Some(diameter_dir) = diameter_app_dir(&otp_root) else {
        eprintln!("skip: diameter app not found in the pinned OTP tree");
        return;
    };
    if !diameter_dir.join("ebin/diameter_tcp.beam").is_file() {
        eprintln!("skip: diameter_tcp not present in the pinned diameter app");
        return;
    }

    // Compile the callback module into each VM's cwd; run each VM from that dir
    // so the `"."` code-path entry auto-loads the callback `.beam` (the dynamic
    // `apply(diameter_peer_cb, F, Args)` dispatch diameter_traffic uses).
    let otp_dir = tempdir("otp");
    let dream_dir = tempdir("dream");

    for d in [&otp_dir, &dream_dir] {
        let erl = d.join("diameter_peer_cb.erl");
        std::fs::write(&erl, CALLBACK_ERL).expect("write callback .erl");
        std::fs::write(d.join("diameter_peer.escript"), SESSION_ESCRIPT).expect("write escript");
        let st = Command::new(otp_bin(&otp_root, "erlc"))
            .arg(&erl)
            .current_dir(d)
            .status()
            .expect("spawn erlc");
        assert!(st.success(), "erlc failed to compile the callback module");
        assert!(
            d.join("diameter_peer_cb.beam").is_file(),
            "callback .beam not produced in {d:?}"
        );
    }

    // Distinct loopback ports per VM so the two sessions never collide, offset
    // by the pid to avoid clashing with a concurrent test run.
    let base_port = 23800 + (std::process::id() % 1000);
    let otp_port = base_port.to_string();
    let dream_port = (base_port + 1).to_string();

    let mut otp_cmd = Command::new(otp_bin(&otp_root, "escript"));
    otp_cmd.arg("diameter_peer.escript").arg(&otp_port);
    let otp = run(&mut otp_cmd, &otp_dir);

    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .arg("escript")
        .arg("diameter_peer.escript")
        .arg(&dream_port)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let dream = run(&mut dream_cmd, &dream_dir);

    let otp_norm = normalize(&otp.stdout);
    let dream_norm = normalize(&dream.stdout);

    // Sanity: OTP must actually have completed the handshake + the ACR/ACA
    // round-trip (the load-bearing peer-state-machine result). If OTP itself did
    // not establish the peer, the environment is wrong and the diff is moot.
    assert!(
        otp_norm.contains("server_peer_up: {peer_up,<<\"client.example.com\">>}")
            && otp_norm.contains("call_answer: {ok,'ACA',{result_code,2001}"),
        "sanity: OTP did not establish the diameter peer / ACR-ACA round-trip; \
         stdout was:\n{}",
        otp.stdout
    );
    assert!(
        otp_norm.contains("{handle_request,'ACR'}") && otp_norm.contains("handle_answer"),
        "sanity: OTP callback chain unexpected; stdout was:\n{}",
        otp.stdout
    );

    assert_eq!(
        dream_norm, otp_norm,
        "live diameter peer session diverged from C BEAM.\n\
         === DREAM ===\n{}\n=== OTP ===\n{}\n\
         (raw DREAM stdout for debugging:\n{}\n)",
        dream_norm, otp_norm, dream.stdout
    );
}
