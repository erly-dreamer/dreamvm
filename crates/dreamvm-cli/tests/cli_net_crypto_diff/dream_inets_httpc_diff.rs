//! VERIFY differential: `inets` / `httpc` HTTP client vs pinned OTP.
//!
//! `httpc` is a very common fallback HTTP client. It is pure Erlang layered over
//! `gen_tcp` (and `ssl` for https): the `inets` application starts, `httpc`
//! drives requests, and the whole stack auto-loads from OTP's real `.beam` on
//! DREAM's native `gen_tcp` substrate. No C NIF or driver is involved on the
//! plain-http path, so it is *expected* to work -- but it was completely
//! unverified before this differential.
//!
//! ## Method
//!
//! One self-contained escript drives the whole exchange, so there is no external
//! network dependency (a headless dev host has no reachable endpoint we may
//! assume). The escript:
//!
//! 1. Starts `inets` (`application:ensure_all_started(inets)`).
//! 2. Opens a raw `gen_tcp` listener on `127.0.0.1:0` and spawns a tiny acceptor
//!    that speaks just enough HTTP/1.1 to answer three fixed routes with a known
//!    status, `content-type`, `content-length`, and body (`Connection: close`).
//! 3. Drives `httpc:request/4` at that listener for a 200 GET, a 404 GET, and a
//!    POST that echoes its request body.
//! 4. Prints one deterministic `tag|reduced-result` line per request (status,
//!    content-type, content-length, body -- never a socket-added or ordering-
//!    sensitive field).
//!
//! The same escript runs under OTP's `escript` (live oracle) and DREAM's
//! `dreamvm escript`; the reduced result lines must be byte-identical. The
//! client requests carry explicit timeouts so a DREAM-side stall surfaces as a
//! deterministic `{error,timeout}` divergence rather than hanging the suite.
//!
//! If this PASSES, `inets`/`httpc` over plain http was already at parity. If it
//! FAILS, the gap routes into DREAM's `gen_tcp` / inet substrate or the inets
//! auto-load path -- never into `httpc.beam`.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, executable_tempfile};

/// The self-contained inets/httpc driver. Server and client both live here so
/// the exchange is deterministic and network-free.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, _} = application:ensure_all_started(inets),
    {ok, LSock} = gen_tcp:listen(0, [binary, {active, false},
                                     {reuseaddr, true}, {ip, {127, 0, 0, 1}}]),
    {ok, Port} = inet:port(LSock),
    spawn(fun() -> accept_loop(LSock) end),
    Base = "http://127.0.0.1:" ++ integer_to_list(Port),
    Opts = [{timeout, 5000}, {connect_timeout, 5000}],
    emit("get_hello",
         httpc:request(get, {Base ++ "/hello", []}, Opts, [])),
    emit("get_missing",
         httpc:request(get, {Base ++ "/missing", []}, Opts, [])),
    emit("post_echo",
         httpc:request(post, {Base ++ "/echo", [], "text/plain", "ping-pong"},
                       Opts, [])),
    gen_tcp:close(LSock),
    halt(0).

emit(Tag, {ok, {{_Vsn, Status, _Reason}, Headers, Body}}) ->
    CT = header(Headers, "content-type"),
    CL = header(Headers, "content-length"),
    io:format("~s|ok ~w ~s ~s ~s~n", [Tag, Status, CT, CL, Body]);
emit(Tag, {error, Reason}) ->
    io:format("~s|error ~0p~n", [Tag, Reason]).

header(Headers, Name) ->
    case lists:keyfind(Name, 1, Headers) of
        {Name, Value} -> Value;
        false -> "-"
    end.

accept_loop(LSock) ->
    case gen_tcp:accept(LSock) of
        {ok, Sock} ->
            handle(Sock),
            accept_loop(LSock);
        {error, _} ->
            ok
    end.

handle(Sock) ->
    {Head, Rest} = recv_headers(Sock, <<>>),
    {Method, Path} = request_line(Head),
    Body = recv_body(Sock, Head, Rest),
    {Status, CT, RespBody} = route(Method, Path, Body),
    gen_tcp:send(Sock, response(Status, CT, RespBody)),
    gen_tcp:close(Sock).

recv_headers(Sock, Acc) ->
    case binary:match(Acc, <<"\r\n\r\n">>) of
        {Pos, 4} ->
            <<Head:Pos/binary, _:4/binary, Rest/binary>> = Acc,
            {Head, Rest};
        nomatch ->
            {ok, More} = gen_tcp:recv(Sock, 0),
            recv_headers(Sock, <<Acc/binary, More/binary>>)
    end.

recv_body(Sock, Head, Rest) ->
    case content_length(Head) of
        0 -> Rest;
        Len when byte_size(Rest) >= Len ->
            binary:part(Rest, 0, Len);
        Len ->
            {ok, More} = gen_tcp:recv(Sock, Len - byte_size(Rest)),
            <<Rest/binary, More/binary>>
    end.

content_length(Head) ->
    Lower = string:lowercase(binary_to_list(Head)),
    case re:run(Lower, "content-length: *([0-9]+)",
                [{capture, [1], list}]) of
        {match, [Digits]} -> list_to_integer(Digits);
        nomatch -> 0
    end.

request_line(Head) ->
    [Line | _] = binary:split(Head, <<"\r\n">>),
    [Method, Path | _] = binary:split(Line, <<" ">>, [global]),
    {Method, Path}.

route(<<"GET">>, <<"/hello">>, _) -> {200, "text/plain", <<"hello, dream">>};
route(<<"POST">>, <<"/echo">>, Body) -> {200, "text/plain", Body};
route(_, _, _) -> {404, "text/plain", <<"nope">>}.

response(Status, CT, Body) ->
    [<<"HTTP/1.1 ">>, integer_to_list(Status), <<" ">>, reason(Status),
     <<"\r\nContent-Type: ">>, CT,
     <<"\r\nContent-Length: ">>, integer_to_list(byte_size(Body)),
     <<"\r\nConnection: close\r\n\r\n">>, Body].

reason(200) -> <<"OK">>;
reason(404) -> <<"Not Found">>;
reason(_) -> <<"Unknown">>.
"#;

fn write_driver() -> TempFile {
    executable_tempfile("inets-httpc", ".escript", DRIVER)
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand) and
/// return the `tag|result` lines in driver order. A result line is exactly
/// `<tag>|<...>` where `<tag>` is a lowercase / digit / underscore token, which
/// filters boot or compiler chatter.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("spawn inets/httpc driver");
    String::from_utf8_lossy(&out.stdout)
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
        .collect()
}

/// The `inets`/`httpc` plain-http client produces byte-identical reduced results
/// on DREAM (`dreamvm escript` -- real `inets`/`httpc` `.beam` over DREAM's
/// native `gen_tcp`) and the pinned OTP (`escript`). OTP runs live as a sanity gate.
#[test]
#[ignore = "OTP-oracle subprocess; opens a local TCP listener; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_inets_httpc_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_inets_httpc_matches_otp requires mise-pinned OTP");
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(
        &support::tool_bin(&otp_root, "escript"),
        &[],
        &script,
        &otp_root,
    );
    assert_eq!(
        otp_lines.len(),
        3,
        "sanity: pinned OTP inets/httpc driver emitted {} lines, expected 3 -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );
    assert!(
        otp_lines.iter().all(|l| l.contains("|ok ")),
        "sanity: pinned OTP inets/httpc driver had a non-ok result:\n{}",
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&support::dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM inets/httpc result diverged from the pinned OTP (a divergence routes \
         into DREAM's gen_tcp / inet substrate or the inets auto-load path, never httpc.beam)"
    );
}
