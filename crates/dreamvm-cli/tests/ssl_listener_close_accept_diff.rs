//! Differential: what a *closed* TLS listen socket owes an accept, DREAM vs the
//! pinned OTP 29.
//!
//! `ssl:close/1` on a listen socket must end every `ssl:transport_accept/1,2`
//! parked on it. OTP wakes each blocked acceptor with `{error, closed}`; DREAM
//! left them parked forever, because `accept_to_paused` clones the listener
//! `Arc` out of the `TlsListenerCell` before awaiting. Emptying the cell does
//! not end the accept: the clone keeps the listening descriptor open, so the
//! accept sits on an fd no BEAM process can reach again.
//!
//! This is the acceptor path Ranch and Cowboy use, which is Phoenix's HTTPS
//! stack. Closing the listen socket is how a graceful stop drains an acceptor
//! pool, so "the pool cannot be shut down" is not a corner case. It is the same
//! defect `dreamvm-bif-inet` carried on `gen_tcp:accept/1,2`, where it made
//! every contended `Mix.Sync.Lock` acquisition hang.
//!
//! Three shapes, because the interesting one is easy to miss:
//!
//! 1. **accept-then-close** -- the accept is ALREADY parked when the close
//!    lands. The one that hung. Uses `transport_accept/1` (infinity), so a hang
//!    is a real hang rather than a masked timeout.
//! 2. **close-then-accept** -- the easy half. DREAM removed the listener from
//!    its registry on close, leaving a later accept indistinguishable from
//!    "never was a socket", so it raised `badarg` where OTP returns
//!    `{error, closed}` as a value.
//! 3. **owner-exit-closes-accepted** -- the other direction: an accepted
//!    socket's owner exits and the peer's `ssl:recv` must end. Included because
//!    it shares the close plumbing; it already matched.
//!
//! A wall bound is mandatory: the regression is a hang, so an unbounded test
//! would trade a fast failure for a stuck CI job.

mod support;

use support::{TempFile, executable_tempfile, otp_root, tempfile};

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256, SanType};

/// Generous next to the few seconds the probe needs on either engine, and far
/// under nextest's slow-timeout, so a parked accept reports as a test failure
/// naming the shape rather than as an aborted run.
const WALL: Duration = Duration::from_secs(120);

/// The verdict tags the probe prints, in order. Output is compared on these
/// lines alone so incidental banner or logging differences between the two
/// engines cannot fail the comparison.
const TAGS: [&str; 3] = [
    "close_listen_wakes_accept",
    "accept_after_close",
    "owner_exit_closes_accepted",
];

/// The probe. Each shape prints exactly one `tag -> verdict` line.
///
/// `safe/1` normalises every outcome -- value, error tuple, or raised exception
/// -- into a comparable term, so "DREAM raised where OTP returned" shows up as a
/// verdict difference rather than as a crashed run.
const PROBE_SRC: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Cert, Key]) ->
    _ = application:ensure_all_started(ssl),
    LOpts = [binary, {active, false}, {reuseaddr, true},
             {certfile, Cert}, {keyfile, Key}],
    close_listen_wakes_accept(LOpts),
    accept_after_close(LOpts),
    owner_exit_closes_accepted(LOpts),
    halt(0).

safe(F) ->
    try F() of
        {ok, _} -> ok_socket;
        Other -> Other
    catch
        C:E -> {raised, C, E}
    end.

%% 1. A transport_accept ALREADY parked on the listen socket, which a third
%%    process then closes under it. Arity 1 is infinity, so a hang is a hang.
close_listen_wakes_accept(LOpts) ->
    {ok, L} = ssl:listen(0, LOpts),
    Self = self(),
    _Acceptor = spawn(fun() -> Self ! {r1, safe(fun() -> ssl:transport_accept(L) end)} end),
    timer:sleep(500),
    _Closer = spawn(fun() -> safe(fun() -> ssl:close(L) end) end),
    R = receive {r1, X} -> X after 5000 -> parked_forever end,
    io:format("close_listen_wakes_accept -> ~p~n", [R]).

%% 2. Accept on an ALREADY-closed listener.
accept_after_close(LOpts) ->
    {ok, L} = ssl:listen(0, LOpts),
    _ = ssl:close(L),
    R = safe(fun() -> ssl:transport_accept(L, 2000) end),
    io:format("accept_after_close -> ~p~n", [R]).

%% 3. The accepted-socket direction: the accepted socket's owner exits, so the
%%    peer's recv must end rather than hang.
owner_exit_closes_accepted(LOpts) ->
    {ok, L} = ssl:listen(0, LOpts),
    {ok, {_, Port}} = ssl:sockname(L),
    Self = self(),
    Owner = spawn(fun() ->
        case ssl:transport_accept(L, 10000) of
            {ok, T} ->
                case ssl:handshake(T, 10000) of
                    {ok, _S} -> Self ! {owner, ready};
                    E -> Self ! {owner, {hs_error, E}}
                end;
            E2 -> Self ! {owner, {ta_error, E2}}
        end,
        receive die -> ok end
    end),
    COpts = [binary, {active, false}, {verify, verify_none},
             {server_name_indication, "acceptclose.example"}],
    CR = ssl:connect("127.0.0.1", Port, COpts, 10000),
    OwnerState = receive {owner, S0} -> S0 after 10000 -> owner_never_ready end,
    case {CR, OwnerState} of
        {{ok, C}, ready} ->
            Owner ! die,
            R = safe(fun() -> ssl:recv(C, 0, 5000) end),
            io:format("owner_exit_closes_accepted -> ~p~n", [R]);
        Bad ->
            io:format("owner_exit_closes_accepted -> ~p~n", [{setup_failed, Bad}])
    end,
    _ = ssl:close(L),
    ok.
"#;

/// A self-signed leaf both engines' `ssl:listen/2` can load, valid for the
/// loopback address the probe connects to and the SNI name it sends.
fn mint_self_signed() -> (TempFile, TempFile) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("leaf key");
    let mut params =
        CertificateParams::new(vec!["acceptclose.example".to_owned()]).expect("params");
    params
        .distinguished_name
        .push(DnType::CommonName, "dreamvm listener-close accept probe");
    params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().expect("valid ip")));
    let cert = params.self_signed(&key).expect("self-sign");
    (
        tempfile("ssl-listener-close-cert", ".cert.pem", cert.pem()),
        tempfile("ssl-listener-close-key", ".key.pem", key.serialize_pem()),
    )
}

struct Run {
    text: String,
    timed_out: bool,
    elapsed: Duration,
}

fn run_bounded(mut command: Command) -> Run {
    let started = Instant::now();
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn probe");
    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll probe") {
            Some(_) => break,
            None if started.elapsed() >= WALL => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    let out = child.wait_with_output().expect("collect probe");
    Run {
        text: format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
        timed_out,
        elapsed: started.elapsed(),
    }
}

/// Keep only the probe's own verdict lines, matched by leading tag so no
/// compiler or logging line can be mistaken for one.
fn verdicts(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| {
            TAGS.iter()
                .any(|tag| line.starts_with(&format!("{tag} ->")))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn escript_command(
    script: &Path,
    dream: bool,
    otp_root: &Path,
    cert: &Path,
    key: &Path,
) -> Command {
    let mut command = if dream {
        let mut c = Command::new(support::dream_bin());
        c.arg("escript");
        c
    } else {
        Command::new(otp_root.join("bin").join("escript"))
    };
    command
        .arg(script)
        .arg(cert)
        .arg(key)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

#[test]
fn closing_a_tls_listener_ends_its_accepts_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let (cert, key) = mint_self_signed();
    // Bound to a local: a `TempFile` deletes its path when it drops.
    let script = executable_tempfile("ssl-listener-close-probe", ".escript", PROBE_SRC);

    let oracle = run_bounded(escript_command(&script, false, &otp_root, &cert, &key));
    assert!(
        !oracle.timed_out,
        "the OTP oracle must not hang (took {:?}):\n{}",
        oracle.elapsed, oracle.text
    );

    // State the oracle's claim explicitly. Without this, a future OTP that
    // stopped answering `closed` would leave the comparison below passing while
    // silently testing something else.
    let oracle_verdicts = verdicts(&oracle.text);
    for tag in TAGS {
        let expected = format!("{tag} -> {{error,closed}}");
        assert!(
            oracle_verdicts.contains(&expected),
            "OTP oracle drifted: expected {expected:?}\nOTP said:\n{oracle_verdicts}"
        );
    }

    let dream = run_bounded(escript_command(&script, true, &otp_root, &cert, &key));
    assert!(
        !dream.timed_out,
        "DREAM hung closing a TLS listen socket (ran {:?} before the {WALL:?} bound). \
         Output so far:\n{}",
        dream.elapsed, dream.text
    );
    assert_eq!(
        verdicts(&dream.text),
        oracle_verdicts,
        "a closed TLS listen socket must answer exactly as OTP's does\n\
         === DREAM ===\n{}\n=== ORACLE ===\n{}",
        dream.text,
        oracle.text
    );
}
