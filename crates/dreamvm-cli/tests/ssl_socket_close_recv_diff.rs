//! Differential: what a *closed* connected TLS socket owes a receive already
//! parked on it, DREAM vs the pinned OTP 29.
//!
//! `ssl:close/1` must end every `ssl:recv/2,3` parked on the socket. OTP wakes
//! each of them with `{error, closed}`; DREAM left them parked forever, because
//! `tls_socket_recv` held the read-half guard across its read and selected only
//! on the post-handshake control channel.
//!
//! It is the connected-socket sibling of the listener-accept
//! (`ssl_listener_close_accept_diff`) and datagram-receive
//! (`dream_inet_close_recv_diff`) defects, and for an acceptor pool it is the
//! more damaging half: a graceful stop closes the accepted connections, not only
//! the listener.
//!
//! **What makes it a different defect, and why the probe reports two verdicts
//! per shape.** `tls_socket_close` is itself async and takes the very read-half
//! lock the parked receive is holding, so it does not merely fail to wake the
//! receive -- it queues *behind* it. Waking the receive is a precondition for the
//! close completing at all. Every close/shutdown shape below therefore prints its
//! own verdict alongside the receive's: `close_parked_forever` is a distinct
//! observable from `parked_forever`, and before the fix both appeared together.
//!
//! **One shape per VM run, deliberately.** An earlier draft ran all the shapes in
//! one escript and reported `{error, closed}` for three shapes that, run alone,
//! park forever: the wedged close traps left by earlier shapes changed how later
//! ones behaved. Batching turned real hangs into false passes, so each shape gets
//! a fresh VM and the harness invokes the probe once per shape per engine.
//!
//! A wall bound is mandatory: the regression is a hang, so an unbounded test
//! would trade a fast failure for a stuck CI job.

mod support;

use support::{TempFile, executable_tempfile, otp_root, tempfile};

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256, SanType};

/// Generous next to the ~2s each shape needs on either engine once it answers,
/// and far under nextest's slow-timeout, so a parked receive reports as a test
/// failure naming its shape rather than as an aborted run.
const WALL: Duration = Duration::from_secs(90);

/// One probe invocation: the shape name passed to the escript, and the
/// `tag -> verdict` lines it must print, each with the answer OTP owes.
///
/// Stating the oracle's expected answer here rather than deriving it keeps a
/// future OTP that stopped answering `closed` from leaving the comparison
/// passing while silently testing something else.
struct Shape {
    /// The escript's shape argument, and the name reported on failure.
    name: &'static str,
    /// `(tag, expected OTP verdict)`, in the order the probe prints them.
    verdicts: &'static [(&'static str, &'static str)],
}

const SHAPES: &[Shape] = &[
    // A receive ALREADY parked, closed by a THIRD process. recv/2 is infinity,
    // so a hang is a real hang rather than a masked timeout.
    Shape {
        name: "third_close",
        verdicts: &[
            ("close_wakes_recv", "{error,closed}"),
            ("close_completes", "ok"),
        ],
    },
    // The same race, closed by the socket's OWNER rather than a third process.
    Shape {
        name: "owner_close",
        verdicts: &[
            ("owner_close_wakes_recv", "{error,closed}"),
            ("owner_close_completes", "ok"),
        ],
    },
    // `ssl:shutdown(S, read)` rather than a close: the read direction is exactly
    // what the parked receive is waiting on, and it takes the same guard.
    Shape {
        name: "owner_shutdown_read",
        verdicts: &[
            ("shutdown_read_wakes_recv", "{error,closed}"),
            ("shutdown_read_completes", "ok"),
        ],
    },
    // The same race under a FINITE timeout longer than the close. This one does
    // not hang, which is why it matters: it turns the defect into a wrong VALUE
    // (`{error, timeout}` for `{error, closed}`) that a caller distinguishing the
    // two acts on, rather than a stall someone notices.
    Shape {
        name: "third_close_timeout",
        verdicts: &[("close_wakes_recv_timeout", "{error,closed}")],
    },
    // The control for the shape above: the same finite-timeout receive with NO
    // close at all must still answer `{error, timeout}`. Without this, a fix that
    // reported `closed` for every expiry would pass the shape above.
    Shape {
        name: "timeout_no_close",
        verdicts: &[("recv_timeout_without_close", "{error,timeout}")],
    },
    // The socket's OWNER exits, so the owner-EOL sweep closes it under a receive
    // parked from a third process.
    Shape {
        name: "owner_exit",
        verdicts: &[("owner_exit_wakes_recv", "{error,closed}")],
    },
    // TWO receives parked on ONE socket. Both arm the close signal before
    // contending for the read half, so both are registered waiters at once: this
    // is the shape a single-waiter wakeup gets wrong.
    Shape {
        name: "two_recvs",
        verdicts: &[
            ("close_wakes_two_recvs", "{{error,closed},{error,closed}}"),
            ("two_recvs_close_completes", "ok"),
        ],
    },
    // Receive on an ALREADY-closed socket: the easy half. DREAM removed the
    // socket from its registry on close, leaving a later receive
    // indistinguishable from "never was a socket", so it raised `badarg` where
    // OTP returns `{error, closed}` as a value.
    Shape {
        name: "recv_after_close",
        verdicts: &[("recv_after_close", "{error,closed}")],
    },
];

/// The probe: one shape per invocation, selected by the third argument.
///
/// `safe/1` normalises every outcome -- value, error tuple, or raised exception
/// -- into a comparable term, so "DREAM raised where OTP returned" shows up as a
/// verdict difference rather than as a crashed run.
///
/// The client socket is created and owned by a SEPARATE process throughout, so
/// the main process never issues a call that could block: every verdict stays
/// bounded even when an engine wedges. A close issued from the main process
/// would hang the whole probe instead of reporting which shape failed.
const PROBE_SRC: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Cert, Key, Shape]) ->
    _ = application:ensure_all_started(ssl),
    LOpts = [binary, {active, false}, {reuseaddr, true},
             {certfile, Cert}, {keyfile, Key}],
    run(list_to_atom(Shape), LOpts),
    halt(0).

safe(F) ->
    try F() of Other -> Other catch C:E -> {raised, C, E} end.

copts() ->
    [binary, {active, false}, {verify, verify_none},
     {server_name_indication, "sslrecvclose.example"}].

%% A connected TLS pair whose SERVER side neither reads nor closes: it accepts,
%% completes the handshake, and then sits. So a `recv` on the client socket
%% genuinely parks -- nothing will ever arrive, and no peer FIN ends it.
pair(LOpts) ->
    {ok, L} = ssl:listen(0, LOpts),
    {ok, {_, Port}} = ssl:sockname(L),
    Self = self(),
    _Srv = spawn(fun() ->
        {ok, T} = ssl:transport_accept(L, 10000),
        {ok, S} = ssl:handshake(T, 10000),
        Self ! {srv, ready},
        receive die -> ok end,
        _ = ssl:close(S)
    end),
    Owner = spawn(fun() ->
        {ok, C0} = ssl:connect("127.0.0.1", Port, copts(), 10000),
        Self ! {owner, C0},
        owner_loop(C0)
    end),
    C = receive {owner, C1} -> C1 after 10000 -> erlang:error(client_never_ready) end,
    receive {srv, ready} -> ok after 10000 -> erlang:error(server_never_ready) end,
    {C, Owner}.

%% The owner services close/shutdown requests, so the OWNER's own verdict is
%% observable and bounded rather than wedging the probe.
owner_loop(C) ->
    receive
        {From, Op} -> From ! {done, safe(fun() -> apply_op(Op, C) end)}, owner_loop(C);
        die -> ok
    end.

apply_op(close, C) -> ssl:close(C);
apply_op({shutdown, How}, C) -> ssl:shutdown(C, How).

%% Park a receive from a fresh third process; it replies to the main process.
park_recv(C, Tag, Timeout) ->
    Self = self(),
    spawn(fun() ->
        Self ! {Tag, safe(fun() ->
            case Timeout of
                infinity -> ssl:recv(C, 0);
                Ms -> ssl:recv(C, 0, Ms)
            end
        end)}
    end).

await(Tag, Bound, Wedged) ->
    receive {Tag, R} -> R after Bound -> Wedged end.

report(Name, R) -> io:format("~s -> ~p~n", [Name, R]).

run(third_close, LOpts) ->
    {C, _Owner} = pair(LOpts),
    park_recv(C, r, infinity),
    timer:sleep(500),
    Self = self(),
    spawn(fun() -> Self ! {c, safe(fun() -> ssl:close(C) end)} end),
    report("close_wakes_recv", await(r, 10000, parked_forever)),
    report("close_completes", await(c, 1000, close_parked_forever));

run(owner_close, LOpts) ->
    {C, Owner} = pair(LOpts),
    park_recv(C, r, infinity),
    timer:sleep(500),
    Owner ! {self(), close},
    report("owner_close_wakes_recv", await(r, 10000, parked_forever)),
    report("owner_close_completes", await(done, 1000, close_parked_forever));

run(owner_shutdown_read, LOpts) ->
    {C, Owner} = pair(LOpts),
    park_recv(C, r, infinity),
    timer:sleep(500),
    Owner ! {self(), {shutdown, read}},
    report("shutdown_read_wakes_recv", await(r, 10000, parked_forever)),
    report("shutdown_read_completes", await(done, 1000, shutdown_parked_forever));

run(third_close_timeout, LOpts) ->
    {C, _Owner} = pair(LOpts),
    park_recv(C, r, 1500),
    timer:sleep(500),
    spawn(fun() -> safe(fun() -> ssl:close(C) end) end),
    report("close_wakes_recv_timeout", await(r, 10000, parked_forever));

run(timeout_no_close, LOpts) ->
    {C, _Owner} = pair(LOpts),
    park_recv(C, r, 1500),
    report("recv_timeout_without_close", await(r, 10000, parked_forever));

run(owner_exit, LOpts) ->
    {C, Owner} = pair(LOpts),
    park_recv(C, r, infinity),
    timer:sleep(500),
    exit(Owner, kill),
    report("owner_exit_wakes_recv", await(r, 10000, parked_forever));

run(two_recvs, LOpts) ->
    {C, _Owner} = pair(LOpts),
    park_recv(C, ra, infinity),
    timer:sleep(100),
    park_recv(C, rb, infinity),
    timer:sleep(500),
    Self = self(),
    spawn(fun() -> Self ! {c, safe(fun() -> ssl:close(C) end)} end),
    A = await(ra, 10000, parked_forever),
    B = await(rb, 10000, parked_forever),
    report("close_wakes_two_recvs", {A, B}),
    report("two_recvs_close_completes", await(c, 1000, close_parked_forever));

run(recv_after_close, LOpts) ->
    {C, Owner} = pair(LOpts),
    Owner ! {self(), close},
    _ = await(done, 5000, close_parked_forever),
    report("recv_after_close", safe(fun() -> ssl:recv(C, 0, 2000) end)).
"#;

/// A self-signed leaf both engines' `ssl:listen/2` can load, valid for the
/// loopback address the probe connects to and the SNI name it sends.
fn mint_self_signed() -> (TempFile, TempFile) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("leaf key");
    let mut params =
        CertificateParams::new(vec!["sslrecvclose.example".to_owned()]).expect("params");
    params
        .distinguished_name
        .push(DnType::CommonName, "dreamvm socket-close recv probe");
    params
        .subject_alt_names
        .push(SanType::IpAddress("127.0.0.1".parse().expect("valid ip")));
    let cert = params.self_signed(&key).expect("self-sign");
    (
        tempfile("ssl-socket-close-cert", ".cert.pem", cert.pem()),
        tempfile("ssl-socket-close-key", ".key.pem", key.serialize_pem()),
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

/// Keep only this shape's verdict lines, matched by leading tag so no compiler
/// or logging line can be mistaken for one.
fn verdicts(text: &str, shape: &Shape) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| {
            shape
                .verdicts
                .iter()
                .any(|(tag, _)| line.starts_with(&format!("{tag} ->")))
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
    shape: &str,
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
        .arg(shape)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

#[test]
fn closing_a_tls_socket_ends_its_receives_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let (cert, key) = mint_self_signed();
    // Bound to a local: a `TempFile` deletes its path when it drops.
    let script = executable_tempfile("ssl-socket-close-probe", ".escript", PROBE_SRC);

    for shape in SHAPES {
        let oracle = run_bounded(escript_command(
            &script, false, &otp_root, &cert, &key, shape.name,
        ));
        assert!(
            !oracle.timed_out,
            "the OTP oracle must not hang on `{}` (took {:?}):\n{}",
            shape.name, oracle.elapsed, oracle.text
        );

        let oracle_verdicts = verdicts(&oracle.text, shape);
        let expected = shape
            .verdicts
            .iter()
            .map(|(tag, answer)| format!("{tag} -> {answer}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            oracle_verdicts, expected,
            "OTP oracle drifted on `{}`\nOTP said:\n{}",
            shape.name, oracle.text
        );

        let dream = run_bounded(escript_command(
            &script, true, &otp_root, &cert, &key, shape.name,
        ));
        assert!(
            !dream.timed_out,
            "DREAM hung on `{}` (ran {:?} before the {WALL:?} bound). Output so far:\n{}",
            shape.name, dream.elapsed, dream.text
        );
        assert_eq!(
            verdicts(&dream.text, shape),
            oracle_verdicts,
            "a closed TLS socket must answer a parked receive exactly as OTP's does (`{}`)\n\
             === DREAM ===\n{}\n=== ORACLE ===\n{}",
            shape.name,
            dream.text,
            oracle.text
        );
    }
}
