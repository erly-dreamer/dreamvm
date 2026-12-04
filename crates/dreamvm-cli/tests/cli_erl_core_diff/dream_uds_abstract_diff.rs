//! Differential coverage of classic Unix-domain sockets addressed with a Linux
//! *abstract* name (`{local, <<0, "name">>}`) vs the pinned OTP, plus the errno
//! names the Unix-domain address paths report.
//!
//! An abstract address lives in a kernel namespace rather than the filesystem:
//! its `sun_path` starts with a NUL and the remaining bytes are an opaque name
//! with no directory entry, no permissions, and no unlink on close. OTP binds
//! one, connects to one, and echoes it back from `inet:sockname/1` with the
//! leading NUL retained.
//!
//! DREAM built its classic `sockaddr_un` through `std`'s path API, which
//! refuses the interior NUL, so `gen_tcp:listen`/`connect` and `gen_udp:open`
//! answered `{error, closed}` for every abstract address. The same fallback
//! mis-reported every other Unix-domain failure: an over-long address, a
//! missing directory, and a missing socket file all came back as `closed`,
//! describing a socket that was never opened.
//!
//! The probe therefore covers both halves in one driver:
//!
//! - a stream listener and client over an abstract address, including the
//!   `{local, <<>>}` the unbound connecting end reports, a duplicate bind, and
//!   a datagram round trip whose sender address is abstract;
//! - the reasons: an over-long pathname and an over-long abstract name (both
//!   `einval`, the length rule in `inet_drv.c:inet_set_address`), a connect
//!   into a missing directory (`enoent`), a `gen_udp:send` to an unbound
//!   abstract name (`econnrefused`).
//!
//! The abstract names are fixed rather than PID-derived so the selected
//! verdict rows are identical across the two sequential runs; an abstract name
//! is released the moment its socket closes, so the runs cannot collide.
//!
//! BEAM-compat (ADR 0008): the pinned OTP runs live as the oracle on the same
//! kernel. The comparison covers the selected `tag|term` rows, decoded from
//! each engine's stdout, so a differing row is a real divergence and a
//! baseline drift fails loudly.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, result_lines, tool_bin};

/// The abstract-address driver.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    A = {local, <<0, "dream-abstract-stream">>},
    {ok, L} = gen_tcp:listen(0, [{ifaddr, A}, binary, {active, false}]),
    p("listen_sockname", fun() -> inet:sockname(L) end),
    {ok, C} = gen_tcp:connect(A, 0, [binary, {active, false}], 1000),
    {ok, S} = gen_tcp:accept(L, 1000),
    %% The connecting end never binds, so both ends see the unnamed address.
    p("client_sockname", fun() -> inet:sockname(C) end),
    p("accepted_peername", fun() -> inet:peername(S) end),
    p("send", fun() -> gen_tcp:send(C, <<"abstract-stream">>) end),
    p("recv", fun() -> gen_tcp:recv(S, 0, 1000) end),
    p("listen_dup", fun() -> admit(fun gen_tcp:close/1, gen_tcp:listen(0, [{ifaddr, A}])) end),
    gen_tcp:close(C), gen_tcp:close(S), gen_tcp:close(L),

    UA = {local, <<0, "dream-abstract-dgram-a">>},
    UB = {local, <<0, "dream-abstract-dgram-b">>},
    {ok, SA} = gen_udp:open(0, [{ifaddr, UA}, binary, {active, false}]),
    {ok, SB} = gen_udp:open(0, [{ifaddr, UB}, binary, {active, false}]),
    p("udp_sockname", fun() -> inet:sockname(SA) end),
    p("udp_send", fun() -> gen_udp:send(SA, UB, <<"abstract-dgram">>) end),
    p("udp_recv", fun() -> gen_udp:recv(SB, 0, 1000) end),
    p("udp_send_unbound",
      fun() -> gen_udp:send(SA, {local, <<0, "dream-abstract-nobody">>}, <<"x">>) end),
    gen_udp:close(SA), gen_udp:close(SB),

    %% Reasons. `sun_path` is 108 bytes: a pathname needs a NUL terminator and
    %% is capped at 107, while an abstract address is already NUL-led and may
    %% use all 108.
    Name107 = list_to_binary(lists:duplicate(107, $n)),
    Name108 = list_to_binary(lists:duplicate(108, $n)),
    p("abstract_107", fun() ->
        admit(fun gen_tcp:close/1,
              gen_tcp:listen(0, [{ifaddr, {local, <<0, Name107/binary>>}}])) end),
    p("abstract_108", fun() ->
        admit(fun gen_tcp:close/1,
              gen_tcp:listen(0, [{ifaddr, {local, <<0, Name108/binary>>}}])) end),
    p("path_toolong", fun() ->
        Long = list_to_binary(lists:duplicate(200, $p)),
        admit(fun gen_tcp:close/1, gen_tcp:listen(0, [{ifaddr, {local, Long}}])) end),
    p("udp_open_toolong", fun() ->
        Long = list_to_binary(lists:duplicate(200, $p)),
        admit(fun gen_udp:close/1, gen_udp:open(0, [{ifaddr, {local, Long}}])) end),
    p("connect_missing_dir",
      fun() ->
          admit(fun gen_tcp:close/1,
                gen_tcp:connect({local, <<"/no/such/dir/dream.sock">>}, 0, [], 500))
      end),
    p("connect_missing_abstract",
      fun() ->
          admit(fun gen_tcp:close/1,
                gen_tcp:connect({local, <<0, "dream-abstract-nobody">>}, 0, [], 500))
      end),
    halt(0).

%% The error-oriented cases expect a failure. If an engine ever admits the
%% socket, close it with the module-appropriate closer and report a plain
%% `ok`: an admitted handle is neither printable (a port renders with a
%% node-unique id) nor leakable into the probes that follow.
admit(Close, {ok, S}) -> _ = Close(S), ok;
admit(_Close, Other) -> Other.

p(Tag, F) ->
    R = try F() catch Cl:E -> {caught, Cl, E} end,
    io:format("~s|~0p~n", [Tag, R]).
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> TempFile {
    executable_tempfile("uds-abstract", ".escript", DRIVER)
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand) and
/// return the `tag|term` result lines, in driver order. The child must exit
/// successfully: a transcript from a crashed run is a failure, not a
/// comparison input.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("spawn uds abstract driver");
    assert!(
        out.status.success(),
        "uds abstract driver exited {:?}:\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    result_lines(&String::from_utf8_lossy(&out.stdout))
}

/// The number of `p/2` probes the driver prints.
const PROBE_LINES: usize = 16;

/// The exact rows the pinned OTP emits, in driver order. Pinned literally so an
/// OTP-side shift fails the sanity gate loudly instead of silently moving the
/// baseline the DREAM comparison targets.
const OTP_ROWS: [&str; PROBE_LINES] = [
    "listen_sockname|{ok,{local,<<0,100,114,101,97,109,45,97,98,115,116,114,97,99,116,45,115,116,114,101,97,109>>}}",
    "client_sockname|{ok,{local,<<>>}}",
    "accepted_peername|{ok,{local,<<>>}}",
    "send|ok",
    "recv|{ok,<<\"abstract-stream\">>}",
    "listen_dup|{error,eaddrinuse}",
    "udp_sockname|{ok,{local,<<0,100,114,101,97,109,45,97,98,115,116,114,97,99,116,45,100,103,114,97,109,45,97>>}}",
    "udp_send|ok",
    "udp_recv|{ok,{{local,<<0,100,114,101,97,109,45,97,98,115,116,114,97,99,116,45,100,103,114,97,109,45,97>>},0,<<\"abstract-dgram\">>}}",
    "udp_send_unbound|{error,econnrefused}",
    "abstract_107|ok",
    "abstract_108|{error,einval}",
    "path_toolong|{error,einval}",
    "udp_open_toolong|{error,einval}",
    "connect_missing_dir|{error,enoent}",
    "connect_missing_abstract|{error,econnrefused}",
];

/// The selected verdict rows for Unix-domain sockets over Linux abstract
/// addresses, and the reasons the Unix-domain address paths report, compare
/// equal on DREAM (`dreamvm escript`) and the pinned OTP (`escript`). A
/// divergence means DREAM either cannot express the abstract address (the
/// original defect: `{error, closed}` on every line), reports a different
/// send, receive or duplicate-bind outcome, or names a failure differently
/// from `erl_errno_id`.
#[test]
fn dream_uds_abstract_addresses_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines,
        OTP_ROWS,
        "sanity: pinned OTP uds-abstract driver emitted {} of {} expected rows; \
         the driver likely failed before completing or the pinned OTP shifted -- \
         output:\n{}",
        otp_lines.len(),
        PROBE_LINES,
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM classic Unix-domain abstract addressing diverged from the pinned OTP \
         (an abstract address DREAM cannot bind or connect, an address \
         echoed back in a different shape, or a failure named differently \
         from erl_errno_id)"
    );
}
