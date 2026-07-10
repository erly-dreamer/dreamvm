//! Differential: active-mode `{packet, http | http_bin}` delivery vs OTP 29.0.1
//! (task #60).
//!
//! A socket in `{packet, http}` / `{packet, http_bin}` + `{active, true}` mode
//! delivers each parsed HTTP line to the owner mailbox as `{http, Socket, Parsed}`
//! (`inet_drv.c` `http_request_inetdrv` / `http_response_inetdrv` /
//! `http_header_inetdrv` / `http_eoh_inetdrv`). DREAM builds those `Parsed` tuples
//! at delivery from the parsed structure the reader task ships
//! (`SocketMessage::FramedHttp`), deferred off the reader task so the `http`-mode
//! charlist string fields cons in the owner's `Region` rather than the off-slot
//! immortal `Box`-RAII form the Cheney GC never reclaims (the leak this change
//! closes). This test locks that the DEFERRED build produces terms byte-identical
//! to OTP's: it runs one escript under both OTP `escript` and `dream escript`,
//! collecting the delivered `Parsed` terms (the socket handle stripped, since it
//! differs per run) and `~w`-formatting them, then byte-compares. Both VMs format
//! through the same OTP `io_lib`, so an identical printed line means identical
//! delivered terms.
//!
//! Skips when the mise-pinned OTP is not installed (CI without `mise install`).

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed.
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

/// One escript that drives four active-mode HTTP exchanges and prints the
/// collected `Parsed` terms (socket handle stripped) for each. Exercises: a
/// request line with an abs_path + query, a known header (`Host`, FieldNum 14),
/// an unknown header (FieldNum 0), end-of-headers; a status line
/// (`http_response`); and an `absoluteURI` request-target (host + port + path).
/// `http` renders string fields as charlists, `http_bin` as binaries.
const PROBE_HTTP_ACTIVE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}, {reuseaddr, true}]),
    {ok, Port} = inet:port(L),
    Req = <<"GET /path?q=1 HTTP/1.1\r\nHost: example.com\r\nX-Custom-Thing: hi there\r\n\r\n">>,
    io:format("http_req=~w~n", [collect(L, Port, http, Req, 4)]),
    io:format("http_bin_req=~w~n", [collect(L, Port, http_bin, Req, 4)]),
    Resp = <<"HTTP/1.1 404 Not Found\r\n\r\n">>,
    io:format("http_resp=~w~n", [collect(L, Port, http, Resp, 2)]),
    AbsUri = <<"GET http://host.com:8080/p HTTP/1.1\r\n\r\n">>,
    io:format("http_absuri=~w~n", [collect(L, Port, http, AbsUri, 2)]),
    gen_tcp:close(L),
    halt(0).

collect(L, Port, Mode, Request, N) ->
    Parent = self(),
    spawn(fun() ->
        {ok, S} = gen_tcp:connect({127,0,0,1}, Port,
                                  [binary, {active, false}, {packet, raw}]),
        ok = gen_tcp:send(S, Request),
        timer:sleep(300),
        gen_tcp:close(S),
        Parent ! sender_done
    end),
    {ok, A} = gen_tcp:accept(L, 3000),
    ok = inet:setopts(A, [{packet, Mode}, {active, true}]),
    Msgs = recv_n(A, N, []),
    receive sender_done -> ok after 3000 -> ok end,
    gen_tcp:close(A),
    Msgs.

recv_n(_A, 0, Acc) -> lists:reverse(Acc);
recv_n(A, N, Acc) ->
    receive
        {http, A, Msg} -> recv_n(A, N - 1, [Msg | Acc]);
        {tcp_closed, A} -> lists:reverse(Acc)
    after 3000 -> lists:reverse(Acc)
    end.
"#;

fn write_probe(name: &str, body: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-{name}-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(&p, body).expect("write probe escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat probe").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod probe");
    }
    p
}

/// Extract every `Label=Result` line, in order, as `(label, result)` pairs.
fn result_lines(stdout: &str) -> Vec<(&str, &str)> {
    stdout.lines().filter_map(|l| l.split_once('=')).collect()
}

/// Run `script` under both OTP `escript` and `dream escript`. `timeout` guards a
/// stalled active stream so a hang fails loudly instead of blocking the suite.
fn run_both(otp_root: &Path, script: &Path) -> (String, String) {
    let otp_out = Command::new("timeout")
        .arg("60")
        .arg(otp_bin(otp_root, "escript"))
        .arg(script)
        .output()
        .expect("spawn OTP escript");
    let dream_out = Command::new("timeout")
        .arg("60")
        .arg(dream_bin())
        .arg("escript")
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dream escript");
    (
        String::from_utf8_lossy(&otp_out.stdout).into_owned(),
        String::from_utf8_lossy(&dream_out.stdout).into_owned(),
    )
}

/// Active `{packet, http}` / `{packet, http_bin}` delivery: every parsed line
/// DREAM delivers must be byte-identical to OTP's -- the deferred term build
/// (task #60) preserves the exact `{http_request,...}` / `{http_response,...}` /
/// `{http_header,...}` / `http_eoh` tuples, with `http` charlist string fields
/// and `http_bin` binary string fields.
#[test]
#[ignore = "requires the mise-pinned OTP 29.0.1 and spawns escript subprocesses; run via `cargo test -- --ignored` or `just acceptance`"]
fn active_http_delivery_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: active_http_delivery_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let script = write_probe("http-active-diff", PROBE_HTTP_ACTIVE);
    let (otp_stdout, dream_stdout) = run_both(&otp_root, &script);
    let _ = std::fs::remove_file(&script);

    let otp = result_lines(&otp_stdout);
    let dream = result_lines(&dream_stdout);

    assert!(
        !otp.is_empty(),
        "OTP produced no labelled output:\n{otp_stdout}"
    );
    assert_eq!(
        otp.len(),
        4,
        "expected 4 labelled lines from OTP, got:\n{otp_stdout}"
    );
    assert_eq!(
        otp, dream,
        "active {{packet, http*}} delivery diverged from OTP.\nOTP:\n{otp_stdout}\nDREAM:\n{dream_stdout}"
    );
}
