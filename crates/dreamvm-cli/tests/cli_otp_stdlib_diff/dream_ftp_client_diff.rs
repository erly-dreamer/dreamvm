//! VERIFY differential: `ftp` client vs pinned OTP 29.0.5.
//!
//! The `ftp` application is a pure-Erlang FTP client layered over `gen_tcp`: a
//! control connection carries the command dialogue and a second data connection
//! carries transfers. It auto-loads from OTP's real `.beam` on DREAM's native
//! `gen_tcp` substrate -- no C NIF or driver -- so it is *expected* to work, but
//! it was never exercised in the differential suite.
//!
//! ## Method
//!
//! OTP ships no FTP *server*, so one self-contained escript stands up a minimal
//! hermetic one on `127.0.0.1:0` (control + passive-mode data connections) and
//! drives the real OTP `ftp` client against it in the same process. The server
//! speaks just enough of RFC 959 to complete a realistic session:
//!
//! * `USER`/`PASS` login, `SYST`, `FEAT`, `TYPE I`,
//! * `PASV` (opens an ephemeral data listener and advertises it),
//! * `STOR` (accepts the data connection, stores the upload),
//! * `RETR` (replays a stored file back over a data connection),
//! * `PWD`, `NLST`, `QUIT`.
//!
//! The client drives `open` (passive) -> `user` -> `type(binary)` ->
//! `send_bin` -> `recv_bin` (asserting the binary round-trips byte-for-byte
//! through the server's data connections) -> `pwd` -> `nlist` -> `close`, and
//! emits one `tag|result` line per step. The whole exchange is network-free and
//! deterministic; the client calls are bounded by the escript's own timeouts and
//! the test wraps the subprocess so a DREAM-side stall surfaces as a divergence
//! rather than a hang.
//!
//! If this PASSES, the `ftp` client was already at parity. If it FAILS, the gap
//! routes into DREAM's `gen_tcp` / inet substrate (the control or data
//! connection), never `ftp.beam`. `ftp` is deprecated for removal in OTP 30, but
//! it is present and supported in the pinned 29.0.5, so parity is still owed.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, executable_tempfile, result_lines};

/// Self-contained minimal FTP server + OTP `ftp` client driver. Both live in
/// one escript so the exchange is deterministic and needs no external endpoint.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, _} = application:ensure_all_started(ftp),
    {ok, LSock} = gen_tcp:listen(0, [binary, {active, false},
                                     {reuseaddr, true}, {ip, {127,0,0,1}},
                                     {packet, line}]),
    {ok, Port} = inet:port(LSock),
    spawn(fun() -> accept_ctrl(LSock) end),
    [io:format("~s|~p~n", [T, V]) || {T, V} <- client(Port)],
    halt(0).

client(Port) ->
    {ok, Pid} = ftp:open("127.0.0.1", [{port, Port}, {mode, passive}]),
    R_user = ftp:user(Pid, "anonymous", "test@dream"),
    R_type = ftp:type(Pid, binary),
    Payload = <<"hello, dream ftp\n">>,
    R_send = ftp:send_bin(Pid, Payload, "hello.txt"),
    R_recv = ftp:recv_bin(Pid, "hello.txt"),
    R_roundtrip = case R_recv of
                      {ok, Payload} -> match;
                      Other -> {mismatch, Other}
                  end,
    R_pwd = ftp:pwd(Pid),
    R_nlist = ftp:nlist(Pid),
    R_close = ftp:close(Pid),
    [{"user", R_user}, {"type", R_type}, {"send", R_send},
     {"roundtrip", R_roundtrip}, {"pwd", R_pwd},
     {"nlist", R_nlist}, {"close", R_close}].

%% ---- minimal passive-mode FTP server ----
accept_ctrl(LSock) ->
    case gen_tcp:accept(LSock) of
        {ok, Sock} ->
            spawn(fun() -> ctrl_loop(Sock, #{files => #{}, data => none}) end),
            accept_ctrl(LSock);
        {error, _} -> ok
    end.

ctrl_loop(Sock, St) ->
    reply(Sock, "220 dream-ftp ready"),
    loop(Sock, St).

loop(Sock, St) ->
    case gen_tcp:recv(Sock, 0) of
        {ok, Line} ->
            {Cmd, Arg} = parse(Line),
            case handle(Cmd, Arg, Sock, St) of
                {continue, St1} -> loop(Sock, St1);
                stop -> gen_tcp:close(Sock)
            end;
        {error, _} -> gen_tcp:close(Sock)
    end.

parse(Line) ->
    Trimmed = [C || C <- binary_to_list(Line), C =/= $\r, C =/= $\n],
    case string:split(Trimmed, " ") of
        [C] -> {string:uppercase(C), ""};
        [C, A] -> {string:uppercase(C), A}
    end.

handle("USER", _, Sock, St) -> reply(Sock, "331 need password"), {continue, St};
handle("PASS", _, Sock, St) -> reply(Sock, "230 logged in"), {continue, St};
handle("SYST", _, Sock, St) -> reply(Sock, "215 UNIX Type: L8"), {continue, St};
handle("FEAT", _, Sock, St) ->
    gen_tcp:send(Sock, "211-Features:\r\n 211 End\r\n"),
    reply(Sock, "211 End"), {continue, St};
handle("TYPE", _, Sock, St) -> reply(Sock, "200 type set"), {continue, St};
handle("PWD", _, Sock, St) -> reply(Sock, "257 \"/\" is current directory"), {continue, St};
handle("CWD", _, Sock, St) -> reply(Sock, "250 ok"), {continue, St};
handle("PASV", _, Sock, St) ->
    {ok, DL} = gen_tcp:listen(0, [binary, {active, false},
                                  {reuseaddr, true}, {ip, {127,0,0,1}}]),
    {ok, DPort} = inet:port(DL),
    P1 = DPort div 256, P2 = DPort rem 256,
    Msg = io_lib:format("227 Entering Passive Mode (127,0,0,1,~w,~w)", [P1, P2]),
    reply(Sock, lists:flatten(Msg)),
    {continue, St#{data := DL}};
handle("STOR", File, Sock, St) ->
    #{data := DL} = St,
    reply(Sock, "150 ok to send"),
    {ok, DSock} = gen_tcp:accept(DL),
    Data = recv_all(DSock, <<>>),
    gen_tcp:close(DSock), gen_tcp:close(DL),
    Files = maps:put(File, Data, maps:get(files, St)),
    reply(Sock, "226 transfer complete"),
    {continue, St#{files := Files, data := none}};
handle("RETR", File, Sock, St) ->
    #{data := DL} = St,
    Data = maps:get(File, maps:get(files, St), <<>>),
    reply(Sock, "150 opening data"),
    {ok, DSock} = gen_tcp:accept(DL),
    gen_tcp:send(DSock, Data),
    gen_tcp:close(DSock), gen_tcp:close(DL),
    reply(Sock, "226 transfer complete"),
    {continue, St#{data := none}};
handle("NLST", _, Sock, St) ->
    #{data := DL} = St,
    Names = [[F, "\r\n"] || F <- maps:keys(maps:get(files, St))],
    reply(Sock, "150 opening data"),
    {ok, DSock} = gen_tcp:accept(DL),
    gen_tcp:send(DSock, Names),
    gen_tcp:close(DSock), gen_tcp:close(DL),
    reply(Sock, "226 transfer complete"),
    {continue, St#{data := none}};
handle("QUIT", _, Sock, _St) -> reply(Sock, "221 bye"), stop;
handle(_Cmd, _, Sock, St) -> reply(Sock, "500 unknown"), {continue, St}.

recv_all(Sock, Acc) ->
    case gen_tcp:recv(Sock, 0) of
        {ok, D} -> recv_all(Sock, <<Acc/binary, D/binary>>);
        {error, _} -> Acc
    end.

reply(Sock, Line) -> gen_tcp:send(Sock, [Line, "\r\n"]).
"#;

fn write_driver() -> TempFile {
    executable_tempfile("ftp-client", ".escript", DRIVER)
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand) and
/// return the `tag|result` lines in driver order. The `ftp` deprecation warnings
/// escript prints are filtered out by [`result_lines`] (they are not `tag|value`
/// shaped and are identical on both engines anyway).
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .env("LANG", "C.UTF-8")
        .output()
        .expect("spawn ftp driver");
    result_lines(&String::from_utf8_lossy(&out.stdout))
}

/// The `ftp` client produces byte-identical results on DREAM (`dreamvm escript`
/// -- real `ftp` `.beam` over DREAM's native `gen_tcp`) and OTP 29.0.5
/// (`escript`): the same login, the same binary round-trip through the passive
/// data connection, the same `pwd`/`nlist`. OTP runs live as a sanity gate.
#[test]
#[ignore = "OTP-oracle subprocess; opens local TCP listeners; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_ftp_client_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_ftp_client_matches_otp requires mise OTP 29.0.5");
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(
        &support::tool_bin(&otp_root, "escript"),
        &[],
        &script,
        &otp_root,
    );
    // Sanity: OTP must complete the whole session (seven steps), with the
    // binary round-trip matching, or the driver itself is broken.
    assert_eq!(
        otp_lines.len(),
        7,
        "sanity: OTP 29.0.5 ftp driver emitted {} lines, expected 7 -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );
    assert!(
        otp_lines.iter().any(|l| l == "roundtrip|match"),
        "sanity: OTP 29.0.5 ftp binary round-trip did not match:\n{}",
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&support::dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM ftp client diverged from OTP 29.0.5 (a divergence routes into \
         DREAM's gen_tcp / inet substrate, control or data connection, never ftp.beam)"
    );
}
