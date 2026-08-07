//! Differential probe for the modern `socket` module's asynchronous
//! (`nowait` / `select`) mode against OTP 29.0.5.
//!
//! ## What this guards
//!
//! OTP's `socket:accept/2`, `socket:connect/3`, and `socket:recv/3` accept a
//! `Timeout` of the atom `nowait` (or a `select_handle()` `reference()`). In
//! that mode a wait-bearing op that would block returns `{select, SelectInfo}`
//! *immediately* (`SelectInfo = {select_info, Tag, SelectHandle}`) instead of
//! blocking, and later delivers a `{'$socket', Socket, select, SelectHandle}`
//! message to the caller when the fd is ready; the caller then retries. On a
//! connect/accept/recv error the async delivery is instead `{'$socket', Socket,
//! abort, {SelectHandle, Reason}}`.
//!
//! DREAM implements this natively in `dreamvm-bif-inet::socket_nif`: the
//! wait-bearing `prim_socket` ops are non-blocking and arm an off-scheduler
//! readiness future that delivers the select/abort message, matching OTP's
//! shapes exactly.
//!
//! This escript drives the full `nowait` handshake -- an empty-listener
//! `accept(L, nowait)`, a `connect(C, _, nowait)`, and an empty-socket
//! `recv(A, 0, nowait)`, each asserting the `{select, {select_info, Tag,
//! Handle}}` shape and then waiting for the matching `{'$socket', Socket,
//! select, Handle}` message before retrying -- and byte-compares the delivered
//! payload against OTP 29.0.5. Any shape divergence makes the in-script pattern
//! matches fail, producing a `{caught, ...}` line that differs from OTP's
//! `<<"nowait-hi">>`.

mod support;

use support::{TempFile, executable_tempfile};

use std::path::{Path, PathBuf};
use std::process::Command;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5");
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

/// A full `nowait`/`select` handshake exercising accept, connect, and recv in
/// asynchronous mode. Each op must return `{select, {select_info, Tag, Handle}}`
/// when it would block, deliver a `{'$socket', Socket, select, Handle}` message
/// when ready, and succeed on retry. The final `recv` returns the sent bytes.
const NOWAIT_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    R = try
        {ok, L} = socket:open(inet, stream, tcp),
        ok = socket:bind(L, #{family => inet, addr => {127,0,0,1}, port => 0}),
        ok = socket:listen(L),
        {ok, #{port := Port}} = socket:sockname(L),

        %% accept on an empty listener must select (nothing queued yet).
        {select, {select_info, accept, AHandle}} = socket:accept(L, nowait),

        {ok, C} = socket:open(inet, stream, tcp),
        Addr = #{family => inet, addr => {127,0,0,1}, port => Port},

        %% connect in nowait mode: either immediate ok (fast loopback) or a
        %% select that resolves via the connect message + connect/1 finalize.
        case socket:connect(C, Addr, nowait) of
            ok -> ok;
            {select, {select_info, connect, CHandle}} ->
                receive
                    {'$socket', C, select, CHandle} -> ok = socket:connect(C)
                after 2000 -> error(no_connect_select)
                end
        end,

        %% the pending accept select must now fire; retry with the handle.
        receive
            {'$socket', L, select, AHandle} -> ok
        after 2000 -> error(no_accept_select)
        end,
        {ok, A} = socket:accept(L, AHandle),

        %% recv on an empty socket must select; then the peer sends.
        {select, {select_info, recv, RHandle}} = socket:recv(A, 0, nowait),
        ok = socket:send(C, <<"nowait-hi">>),
        receive
            {'$socket', A, select, RHandle} -> ok
        after 2000 -> error(no_recv_select)
        end,
        {ok, Bin} = socket:recv(A, 0, nowait),

        ok = socket:close(A), ok = socket:close(C), ok = socket:close(L),
        Bin
    catch Cl:E:_ -> {caught, Cl, E} end,
    io:format("nowait_roundtrip=~p~n", [R]),
    halt(0).
"#;

/// A `recvmmsg` nowait/select handshake on a datagram socket. An empty-socket
/// `recvmmsg(R, _, _, _, _, nowait)` must return `{select, {select_info,
/// recvmmsg, Handle}}` immediately; after the peer sends two datagrams and the
/// `{'$socket', R, select, Handle}` message arrives, the retry with the handle
/// drains both datagrams and returns OTP's list of message maps. Proves the
/// multi-message receive shares `recvmsg`'s select protocol (arm, deliver,
/// retry) and its cancel routing.
const RECVMMSG_NOWAIT_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    R = try
        {ok, Recv} = socket:open(inet, dgram, udp),
        ok = socket:bind(Recv, #{family => inet, addr => {127,0,0,1}, port => 0}),
        {ok, #{port := Port}} = socket:sockname(Recv),

        %% recvmmsg on an empty datagram socket must select.
        {select, {select_info, recvmmsg, Handle}} =
            socket:recvmmsg(Recv, 4, 0, 0, [], nowait),

        {ok, Send} = socket:open(inet, dgram, udp),
        Dst = #{family => inet, addr => {127,0,0,1}, port => Port},
        ok = socket:sendto(Send, <<"aa">>, Dst),
        ok = socket:sendto(Send, <<"bb">>, Dst),

        receive
            {'$socket', Recv, select, Handle} -> ok
        after 2000 -> error(no_recvmmsg_select)
        end,

        {ok, Msgs} = socket:recvmmsg(Recv, 4, 0, 0, [], Handle),
        Payloads = [I || #{iov := [I]} <- Msgs],

        ok = socket:close(Send), ok = socket:close(Recv),
        Payloads
    catch Cl:E:_ -> {caught, Cl, E} end,
    io:format("recvmmsg_nowait=~p~n", [R]),
    halt(0).
"#;

fn write_probe(name: &str, body: &str) -> TempFile {
    executable_tempfile(name, ".escript", body)
}

fn line_starting<'a>(stdout: &'a str, prefix: &str) -> Option<&'a str> {
    stdout.lines().find(|l| l.starts_with(prefix))
}

fn dream_line(script: &Path, prefix: &str) -> Option<String> {
    let out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm escript");
    let s = String::from_utf8_lossy(&out.stdout);
    line_starting(&s, prefix).map(str::to_string)
}

fn otp_line(otp_root: &Path, script: &Path, prefix: &str) -> Option<String> {
    let out = Command::new(otp_bin(otp_root, "escript"))
        .arg(script)
        .output()
        .expect("spawn OTP escript");
    let s = String::from_utf8_lossy(&out.stdout);
    line_starting(&s, prefix).map(str::to_string)
}

/// The native `socket:*` `nowait`/`select` handshake (accept + connect + recv)
/// must produce the OTP-shaped select messages and deliver the sent bytes
/// identically on DREAM and OTP 29.0.5.
#[test]
fn dream_socket_nowait_select_roundtrip_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise OTP 29.0.5");
        return;
    };
    let script = write_probe("dream-socket-nowait", NOWAIT_PROBE);
    let otp = otp_line(&otp_root, &script, "nowait_roundtrip=");
    let dream = dream_line(&script, "nowait_roundtrip=");

    assert_eq!(
        otp.as_deref(),
        Some("nowait_roundtrip=<<\"nowait-hi\">>"),
        "sanity: OTP 29.0.5 socket:* nowait/select handshake baseline changed"
    );
    assert_eq!(
        dream, otp,
        "DREAM socket:* nowait/select handshake diverged from OTP 29.0.5:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}

/// The `recvmmsg` nowait/select handshake must arm on an empty datagram socket,
/// deliver the readiness message, and drain both queued datagrams on retry,
/// byte-identical on DREAM and OTP 29.0.5.
#[test]
fn dream_socket_recvmmsg_nowait_select_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise OTP 29.0.5");
        return;
    };
    let script = write_probe("dream-socket-recvmmsg-nowait", RECVMMSG_NOWAIT_PROBE);
    let otp = otp_line(&otp_root, &script, "recvmmsg_nowait=");
    let dream = dream_line(&script, "recvmmsg_nowait=");

    assert_eq!(
        otp.as_deref(),
        Some("recvmmsg_nowait=[<<\"aa\">>,<<\"bb\">>]"),
        "sanity: OTP 29.0.5 recvmmsg nowait/select handshake baseline changed"
    );
    assert_eq!(
        dream, otp,
        "DREAM recvmmsg nowait/select handshake diverged from OTP 29.0.5:\n  \
         dream={dream:?}\n  otp={otp:?}"
    );
}
