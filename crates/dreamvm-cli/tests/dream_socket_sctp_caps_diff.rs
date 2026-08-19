//! Differential coverage of modern-`socket` SCTP against OTP 29.0.5.
//!
//! Two different facts get measured here and must not be conflated.
//!
//! * OTP's `socket:supports(sctp)` is a *build* capability: 29.0.5 answers
//!   `true` when it was compiled with `HAVE_SCTP` and `false` otherwise, so
//!   pinning the OTP version does not pin the answer. The driver therefore
//!   snapshots what the pinned installation on this machine reports instead of
//!   hardcoding a value.
//! * DREAM has no build step to record, so it asks the kernel once whether an
//!   SCTP socket can be created. That answer is the one it must live up to:
//!   whatever it advertises has to have a working `socket:open/3` behind it.
//!
//! When the pinned OTP does report SCTP, the two runtimes are held to exact
//! parity across capability queries, descriptor metadata, the counters, the
//! errors an unprivileged or nonsensical open produces, and two real
//! associations -- one-to-one (`stream`) and one-to-many (`seqpacket`). When it
//! does not, only DREAM's self-consistency and the host's protocol table are
//! enforced, because a DREAM that runs SCTP on a kernel whose OTP build omitted
//! it is more capable than the oracle rather than divergent from it.
//!
//! Those two facts are asked with three queries, and only two of them are the
//! same question. `supports(sctp)` and `is_supported(sctp)` both read the
//! build flag. `is_supported(protocols, sctp)` reads the platform's protocol
//! table, which knows the name whether or not the build could use it.
//!
//! BEAM-compat (ADR 0008): OTP 29.0.5 runs live as the oracle on the same
//! kernel, so both runtimes see the same host.

mod support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

/// Prints modern-`socket` SCTP behaviour as `<tag>|<term>` lines.
///
/// Every line is written even when SCTP is missing, so the two runtimes stay
/// positionally comparable and a missing capability shows up as a matching
/// error term rather than an absent line.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
-mode(compile).

emit(Tag, Value) -> io:format("~s|~0p~n", [Tag, Value]).

%% Reduce an open result to something stable across runs: a live descriptor is
%% a fresh reference every time, so only its success is interesting here.
opened({ok, S}) -> socket:close(S), ok;
opened(Other)   -> Other.

loopback(Port) -> #{family => inet, addr => {127,0,0,1}, port => Port}.

%% Small maps print in an implementation-chosen key order, which is not part of
%% the contract under test. Compare a sorted pair list instead.
sorted(Map) -> lists:sort(maps:to_list(Map)).

main(_) ->
    emit("supports_sctp", proplists:get_value(sctp, socket:supports())),
    emit("is_supported_sctp", socket:is_supported(sctp)),
    emit("protocols_sctp", socket:is_supported(protocols, sctp)),
    %% Naming a type must reach the host, which owns the domain/type/protocol
    %% matrix: raw needs privilege, and neither raw nor seqpacket has a usable
    %% default protocol on an inet socket.
    emit("open_raw_icmp", opened(socket:open(inet, raw, icmp))),
    emit("open_raw_default", opened(socket:open(inet, raw, default))),
    emit("open_seqpacket_default", opened(socket:open(inet, seqpacket, default))),
    emit("open_stream_udp", opened(socket:open(inet, stream, udp))),
    emit("open_bogus_type", opened(socket:open(inet, rdm, default))),
    emit("open_seqpacket_sctp", opened(socket:open(inet, seqpacket, sctp))),
    emit("open_stream_sctp", opened(socket:open(inet, stream, sctp))),
    metadata(),
    counters(),
    one_to_one(),
    one_to_many(),
    halt(0).

%% Descriptor metadata for a one-to-many SCTP socket, plus the operations that
%% do not apply to a message-oriented descriptor.
metadata() ->
    case socket:open(inet, seqpacket, sctp) of
        {ok, S} ->
            emit("seq_type", socket:getopt(S, socket, type)),
            emit("seq_protocol", socket:getopt(S, socket, protocol)),
            emit("seq_info", sorted(maps:with([domain, type, protocol], socket:info(S)))),
            emit("seq_peername_unconnected", socket:peername(S)),
            emit("seq_listen", socket:listen(S, 5)),
            emit("seq_rstates_after_listen", maps:get(rstates, socket:info(S))),
            emit("seq_accept", socket:accept(S, 200)),
            socket:close(S);
        Error ->
            emit("seq_type", Error), emit("seq_protocol", Error),
            emit("seq_info", Error), emit("seq_peername_unconnected", Error),
            emit("seq_listen", Error), emit("seq_rstates_after_listen", Error),
            emit("seq_accept", Error)
    end,
    %% The same two calls on a datagram socket are the control case: the host
    %% rejects both, and the rejection must read the same on either runtime.
    {ok, U} = socket:open(inet, dgram, udp),
    emit("dgram_listen", socket:listen(U, 5)),
    emit("dgram_accept", socket:accept(U, 200)),
    socket:close(U).

%% `socket:info/0` must count SCTP descriptors under the type and protocol
%% tallies OTP names, not leave them at zero.
counters() ->
    Read = fun() ->
        C = maps:get(counters, socket:info()),
        [maps:get(K, C) || K <- [num_sockets, num_tstreams, num_tseqpkgs, num_psctp]]
    end,
    Before = Read(),
    Opened = [S || {ok, S} <- [socket:open(inet, seqpacket, sctp),
                               socket:open(inet, seqpacket, sctp),
                               socket:open(inet, stream, sctp)]],
    During = Read(),
    [socket:close(S) || S <- Opened],
    emit("counters", {Before, During, Read()}).

%% A real one-to-one association: bind, listen, connect, accept, and a full
%% round trip in both directions.
one_to_one() ->
    case socket:open(inet, stream, sctp) of
        {ok, L} ->
            ok = socket:bind(L, loopback(0)),
            ok = socket:listen(L, 5),
            {ok, #{port := Port}} = socket:sockname(L),
            {ok, C} = socket:open(inet, stream, sctp),
            Connect = socket:connect(C, loopback(Port)),
            {ok, A} = socket:accept(L, 5000),
            Sent = socket:send(C, <<"ping">>),
            Got = socket:recv(A, 4, 5000),
            ok = socket:send(A, <<"pong">>),
            Back = socket:recv(C, 4, 5000),
            emit("one_to_one", {Connect, Sent, Got, Back,
                                socket:getopt(A, socket, protocol)}),
            [socket:close(S) || S <- [A, C, L]];
        Error ->
            emit("one_to_one", Error)
    end.

%% A real one-to-many association: peers stay addressed per message, so the
%% exchange runs on `sendto`/`recvfrom` with no accepted descriptor.
one_to_many() ->
    case socket:open(inet, seqpacket, sctp) of
        {ok, Server} ->
            ok = socket:bind(Server, loopback(0)),
            ok = socket:listen(Server, 5),
            {ok, #{port := Port}} = socket:sockname(Server),
            {ok, Client} = socket:open(inet, seqpacket, sctp),
            ok = socket:bind(Client, loopback(0)),
            Sent = socket:sendto(Client, <<"hello">>, loopback(Port)),
            {ok, {#{port := From}, Payload}} = socket:recvfrom(Server, 0, 5000),
            {ok, #{port := ClientPort}} = socket:sockname(Client),
            Reply = socket:sendto(Server, <<"world">>, loopback(From)),
            Echo = socket:recvfrom(Client, 0, 5000),
            {ok, {#{addr := EchoAddr, port := EchoPort}, EchoData}} = Echo,
            emit("one_to_many", {Sent, Payload, From =:= ClientPort, Reply,
                                 EchoAddr, EchoPort =:= Port, EchoData}),
            [socket:close(S) || S <- [Client, Server]];
        Error ->
            emit("one_to_many", Error)
    end.
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> TempFile {
    executable_tempfile("socket-sctp", ".escript", DRIVER)
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand) and
/// return the `tag|term` result lines, in driver order.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("spawn socket-sctp driver");
    let lines: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            l.split_once('|').is_some_and(|(tag, _)| {
                !tag.is_empty()
                    && tag
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
        })
        .map(|l| l.to_string())
        .collect();
    assert!(
        !lines.is_empty(),
        "{} produced no result lines\nstdout:\n{}\nstderr:\n{}",
        bin.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    lines
}

/// Look up one driver line by tag.
fn line<'a>(lines: &'a [String], tag: &str) -> &'a str {
    let prefix = format!("{tag}|");
    lines
        .iter()
        .find(|l| l.starts_with(&prefix))
        .unwrap_or_else(|| panic!("driver did not print a `{tag}` line:\n{}", lines.join("\n")))
        .as_str()
}

/// Whether a runtime's own answers say it supports SCTP.
///
/// `supports(sctp)` and `is_supported(sctp)` are ONE question asked twice:
/// both reach `esock_supports_0`, which sets the `sctp` key from
/// `#if defined(HAVE_SCTP)` (`erts/emulator/nifs/common/prim_socket_nif.c`,
/// tag `OTP-29.0.5`), so they must agree and a runtime that answers them
/// differently is broken regardless of which one is right.
///
/// `is_supported(protocols, sctp)` is a DIFFERENT question, and this function
/// deliberately does not fold it in. It reports the platform's protocol table
/// rather than the build, so `false` for the build and `true` for the table is
/// a coherent answer, not an inconsistency. The pinned OTP on a host without
/// `lksctp-tools` gives exactly that pair, and treating it as a contradiction
/// is what used to fail this test.
fn sctp_capability(lines: &[String], who: &str) -> bool {
    let supports = line(lines, "supports_sctp");
    let is_supported = line(lines, "is_supported_sctp");
    match (supports, is_supported) {
        ("supports_sctp|true", "is_supported_sctp|true") => true,
        ("supports_sctp|false", "is_supported_sctp|false") => false,
        _ => panic!(
            "{who} answers the same build capability two different ways:\n  {supports}\n  \
             {is_supported}"
        ),
    }
}

/// Capability discovery must describe what the runtime can really do, and on a
/// pinned OTP that reports SCTP, DREAM must behave identically end to end.
#[test]
fn dream_socket_sctp_matches_otp_on_this_host() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    let dream = run_driver(&dream_bin(), &["escript"], &script, &otp_root);

    let otp_has_sctp = sctp_capability(&otp, "OTP 29.0.5");
    let dream_has_sctp = sctp_capability(&dream, "DREAM");

    // Truthfulness, checked inside DREAM's own run: the capability answer and
    // the open path have to agree. This holds on a kernel without SCTP too --
    // there the advertised answer is `false` and the open must fail.
    let open = line(&dream, "open_seqpacket_sctp");
    assert_eq!(
        open == "open_seqpacket_sctp|ok",
        dream_has_sctp,
        "DREAM advertises sctp={dream_has_sctp} but `socket:open(inet, seqpacket, sctp)` \
         answered `{open}`"
    );

    if !otp_has_sctp {
        // The pinned OTP was built without SCTP. Nothing about its answers
        // constrains DREAM's, which follow the kernel; record the situation
        // rather than failing a suite that is still measuring correctly.
        //
        // The protocol table is a property of the host rather than of either
        // build, so it is still compared here. Without it this branch would
        // assert nothing about the two engines together.
        assert_eq!(
            line(&dream, "protocols_sctp"),
            line(&otp, "protocols_sctp"),
            "both engines read the same host's protocol table, so they must \
             name `sctp` the same way even when the pinned build has no SCTP"
        );
        eprintln!(
            "NOTE: the pinned OTP 29.0.5 was built without SCTP, so this run compared \
             capability coherence and the protocol table only (DREAM reports \
             sctp={dream_has_sctp}). This is a missing BUILD dependency, not a missing \
             kernel: `netinet/sctp.h` and `libsctp` are absent, so esock's configure \
             left `HAVE_SCTP` undefined. Restore the oracle with `pacman -S \
             lksctp-tools` followed by `mise uninstall erlang@29.0.5 && mise install \
             erlang@29.0.5`."
        );
        return;
    }

    assert_eq!(
        dream,
        otp,
        "DREAM modern-socket SCTP behavior diverged from OTP 29.0.5 on this host:\n  \
         dream:\n    {}\n  otp:\n    {}",
        dream.join("\n    "),
        otp.join("\n    ")
    );

    // Guard the oracle itself: a run where every association line is an error
    // would compare equal while proving nothing.
    assert!(
        line(&otp, "one_to_one").starts_with("one_to_one|{ok,ok,{ok,<<\"ping\">>},"),
        "sanity: OTP one-to-one SCTP association did not complete: {}",
        line(&otp, "one_to_one")
    );
    assert!(
        line(&otp, "one_to_many").starts_with("one_to_many|{ok,<<\"hello\">>,true,ok,"),
        "sanity: OTP one-to-many SCTP association did not complete: {}",
        line(&otp, "one_to_many")
    );
}
