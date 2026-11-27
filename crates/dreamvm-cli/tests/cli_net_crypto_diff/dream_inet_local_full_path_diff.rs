//! Differential: a Unix-domain peer whose path fills all 108 bytes of
//! `sun_path`, DREAM vs the pinned OTP.
//!
//! `prim_inet` refuses to bind such a path, because it leaves no room for the
//! terminating NUL, but a C program may bind one, and the kernel then reports
//! the address with no NUL inside `sun_path`. `inet_drv.c`'s
//! `inet_get_address` ends a local path at its first NUL within the reported
//! length, so OTP names that peer with all 108 bytes. DREAM's driver once read
//! these addresses through rustix, whose `SocketAddrUnix` reader assumes the
//! NUL and panics without one.
//!
//! The test process plays the C program: it binds a stream and a datagram
//! socket to full-length paths, connects the first to the escript's listener,
//! and sends two datagrams from the second. The escript reports the accepted
//! socket's peer name, a passive `gen_udp:recv/3` and an active-once delivery.

#[allow(unused_imports)]
use crate::support;

use std::ffi::OsStr;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use rustix::net::{AddressFamily, SendFlags, SocketAddrUnix, SocketFlags, SocketType};
use support::{
    TempDir, dream_bin, executable_tempfile, otp_root, spawn_bounded, tempdir, tool_bin,
};

/// How long one engine may take to boot and open its sockets.
const READY: Duration = Duration::from_secs(40);
/// How long one engine may take to finish once the peers have acted.
const WALL: Duration = Duration::from_secs(40);

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Dir, StreamPeer, DgramPeer]) ->
    Peers = [{list_to_binary(StreamPeer), stream_peer},
             {list_to_binary(DgramPeer), dgram_peer}],
    {ok, L} = gen_tcp:listen(0, [{ifaddr, {local, Dir ++ "/l"}}, binary,
                                 {active, false}]),
    {ok, U} = gen_udp:open(0, [{ifaddr, {local, Dir ++ "/u"}}, binary,
                               {active, false}]),
    ok = file:write_file(Dir ++ "/ready", <<>>),
    {ok, A} = gen_tcp:accept(L, 20000),
    p("peername", Peers, fun() -> inet:peername(A) end),
    p("udp_recv", Peers, fun() -> gen_udp:recv(U, 0, 20000) end),
    p("udp_active", Peers,
      fun() ->
          ok = inet:setopts(U, [{active, once}]),
          receive {udp, U, Ip, Port, Data} -> {Ip, Port, Data}
          after 20000 -> timeout
          end
      end),
    halt(0).

p(Tag, Peers, F) ->
    Result = try F() catch Class:Reason -> {caught, Class, Reason} end,
    io:format("~s|~0p~n", [Tag, name_peers(Result, Peers)]).

%% A peer path prints as its name and length, so the comparison is exact
%% without printing the scratch directory.
name_peers(B, Peers) when is_binary(B) ->
    case lists:keyfind(B, 1, Peers) of
        {B, Name} -> {Name, byte_size(B)};
        false -> B
    end;
name_peers(T, Peers) when is_tuple(T) ->
    list_to_tuple(name_peers(tuple_to_list(T), Peers));
name_peers(L, Peers) when is_list(L) -> [name_peers(X, Peers) || X <- L];
name_peers(X, _) -> X.
"#;

/// A path in `dir` exactly as long as `sun_path`, so no NUL fits after it.
fn full_path(dir: &Path, fill: u8) -> Vec<u8> {
    let mut path = dir.join("").as_os_str().as_bytes().to_vec();
    assert!(
        path.len() < 100,
        "a scratch directory short enough: {dir:?}"
    );
    path.resize(108, fill);
    path
}

/// A Unix-domain socket bound to `path`. rustix binds a path that fills
/// `sun_path` as `bind(2)` with a full `sockaddr_un` does.
fn bound(kind: SocketType, path: &[u8]) -> OwnedFd {
    let fd = rustix::net::socket_with(AddressFamily::UNIX, kind, SocketFlags::CLOEXEC, None)
        .expect("local socket");
    rustix::net::bind(&fd, &SocketAddrUnix::new(path).expect("full path")).expect("bind");
    fd
}

fn local(dir: &TempDir, name: &str) -> SocketAddrUnix {
    SocketAddrUnix::new(dir.join(name)).expect("socket path")
}

/// Runs the probe under `cmd`, acting as both peers once it is ready, and
/// returns its verdict lines.
fn run(mut cmd: Command, script: &Path) -> Vec<String> {
    let dir = tempdir("inet-full-path");
    let stream_path = full_path(&dir, b's');
    let dgram_path = full_path(&dir, b'd');
    cmd.arg(script)
        .arg(&*dir)
        .arg(OsStr::from_bytes(&stream_path))
        .arg(OsStr::from_bytes(&dgram_path))
        .env("RUST_LOG", "off");
    let child = spawn_bounded(&mut cmd);

    let deadline = Instant::now() + READY;
    while !dir.join("ready").exists() {
        if Instant::now() >= deadline {
            let run = child.wait(Duration::ZERO);
            panic!("the probe never opened its sockets:\n{}", run.combined());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let stream = bound(SocketType::STREAM, &stream_path);
    rustix::net::connect(&stream, &local(&dir, "l")).expect("connect to the listener");
    let dgram = bound(SocketType::DGRAM, &dgram_path);
    for data in [b"one", b"two"] {
        rustix::net::sendto(&dgram, data, SendFlags::empty(), &local(&dir, "u")).expect("sendto");
    }

    let run = child.wait(WALL);
    assert!(
        !run.timed_out,
        "the probe did not finish:\n{}",
        run.combined()
    );
    let lines: Vec<String> = run
        .stdout
        .lines()
        .filter(|line| line.contains('|'))
        .map(str::to_owned)
        .collect();
    assert_eq!(lines.len(), 3, "every verdict:\n{}", run.combined());
    lines
}

#[test]
fn dream_names_a_local_peer_that_fills_sun_path_as_otp_does() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = executable_tempfile("inet-full-path", ".escript", PROBE);

    let otp = run(Command::new(tool_bin(&otp_root, "escript")), &script);
    assert_eq!(
        otp,
        [
            "peername|{ok,{local,{stream_peer,108}}}",
            "udp_recv|{ok,{{local,{dgram_peer,108}},0,<<\"one\">>}}",
            "udp_active|{{local,{dgram_peer,108}},0,<<\"two\">>}",
        ],
        "the pinned OTP oracle changed"
    );

    let mut dream = Command::new(dream_bin());
    dream.arg("escript").env("DREAMVM_OTP_ROOT", &otp_root);
    assert_eq!(
        run(dream, &script),
        otp,
        "DREAM named a full-length local peer differently from OTP"
    );
}
