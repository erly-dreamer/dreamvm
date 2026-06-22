//! Differential tests for `gen_udp` / `gen_tcp` `controlling_process/2`, driving
//! the real bytecode dispatch path in `dream escript` and byte-comparing against
//! OTP 29.0.1.
//!
//! OTP `inet:controlling_process(Socket, NewOwner)` has three observable legs:
//!
//!   (a) only the CURRENT owner may call it; a non-owner gets
//!       `{error, not_owner}` (`inet.erl` `tcp_controlling_process/2` /
//!       `udp_controlling_process/2`);
//!   (b) on success, ownership transfers AND any socket messages already queued
//!       in the OLD owner's mailbox are FORWARDED to the new owner, in order,
//!       before new messages flow (`tcp_sync_input/3` / `udp_sync_input/2`);
//!   (c) the transfer returns `ok`.
//!
//! The native inet BIF (`dreamvm-bif-inet`) does the owner-gate + registry
//! re-target; the mailbox flush lives in the interpreter intercept
//! (`try_intercept_inet_controlling_process`), which sits above the
//! process/mailbox layer. This test exercises the FULL path end-to-end: the
//! intercept gate, the native not-owner check, and the cross-process flush.
//!
//! The flush leg is driven deterministically: the owner queues a synthetic
//! active-mode socket message (`{udp, S, IP, Port, Data}` / `{tcp, S, Data}`)
//! into its OWN mailbox -- the predicate matches by socket-term identity, not by
//! a live datagram -- plus an unrelated message that must stay put. After the
//! transfer the new owner must receive the queued socket message; the old owner
//! must keep the unrelated one. No network timing is involved, so the comparison
//! is exact on any box.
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
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// Probe exercising both `controlling_process/2` paths.
///
/// For UDP and TCP in turn:
///   - a non-owner attempts the transfer -> `{error, not_owner}` (`*_not_owner`);
///   - the owner queues a synthetic socket message plus an unrelated one, then
///     transfers control to a child; the child must receive the forwarded socket
///     message (`*_forwarded`), the parent must keep the unrelated one
///     (`*_kept`), and the transfer itself returns `ok` (`*_cp`).
const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    %% --- UDP not_owner leg ---
    {ok, U} = gen_udp:open(0, [binary, {active, true}]),
    Self = self(),
    _ = spawn(fun() ->
        Self ! {udp_notowner, gen_udp:controlling_process(U, self())}
    end),
    UNotOwner = receive {udp_notowner, R0} -> R0 after 2000 -> timeout end,
    io:format("udp_not_owner=~p~n", [UNotOwner]),

    %% --- UDP flush leg ---
    self() ! {udp, U, {127,0,0,1}, 4242, <<"queued">>},
    self() ! {unrelated, keep_me},
    Parent = self(),
    Child = spawn(fun() ->
        Parent ! child_ready,
        receive go -> ok end,
        Got = receive {udp, U, _IP, _P, D} -> {forwarded, D} after 2000 -> no_forward end,
        Parent ! {child_got, Got}
    end),
    receive child_ready -> ok end,
    CP = gen_udp:controlling_process(U, Child),
    io:format("udp_cp=~p~n", [CP]),
    Child ! go,
    ChildGot = receive {child_got, G} -> G after 2000 -> timeout end,
    io:format("udp_forwarded=~p~n", [ChildGot]),
    Kept = receive {unrelated, K} -> {kept, K} after 0 -> not_kept end,
    io:format("udp_kept=~p~n", [Kept]),
    gen_udp:close(U),

    %% --- TCP not_owner leg ---
    {ok, L} = gen_tcp:listen(0, [binary, {active, true}]),
    Self2 = self(),
    _ = spawn(fun() ->
        Self2 ! {tcp_notowner, gen_tcp:controlling_process(L, self())}
    end),
    TNotOwner = receive {tcp_notowner, R1} -> R1 after 2000 -> timeout end,
    io:format("tcp_not_owner=~p~n", [TNotOwner]),

    %% --- TCP flush leg ---
    self() ! {tcp, L, <<"tq">>},
    self() ! {unrelated_tcp, keep_me_tcp},
    P2 = self(),
    C2 = spawn(fun() ->
        P2 ! c2_ready,
        receive go -> ok end,
        TG = receive {tcp, L, D2} -> {forwarded, D2} after 2000 -> no_forward end,
        P2 ! {c2_got, TG}
    end),
    receive c2_ready -> ok end,
    TCP = gen_tcp:controlling_process(L, C2),
    io:format("tcp_cp=~p~n", [TCP]),
    C2 ! go,
    TcpGot = receive {c2_got, TG2} -> TG2 after 2000 -> timeout end,
    io:format("tcp_forwarded=~p~n", [TcpGot]),
    TKept = receive {unrelated_tcp, TK} -> {kept, TK} after 0 -> not_kept end,
    io:format("tcp_kept=~p~n", [TKept]),
    gen_tcp:close(L),
    halt(0).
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

/// Extract the `Label=Result` line for `label`, or `None` if absent.
fn result_line<'a>(stdout: &'a str, label: &str) -> Option<&'a str> {
    stdout.lines().find(|l| l.starts_with(&format!("{label}=")))
}

/// Run `script` under both OTP `escript` and `dream escript`, returning
/// `(otp_stdout, dream_stdout)`.
fn run_both(otp_root: &Path, script: &Path) -> (String, String) {
    let otp_out = Command::new(otp_bin(otp_root, "escript"))
        .arg(script)
        .output()
        .expect("spawn OTP escript");
    let dream_out = Command::new(dream_bin())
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

/// `controlling_process/2` for both `gen_udp` and `gen_tcp` must match OTP
/// 29.0.1 byte-for-byte across all three legs: the non-owner rejection, the
/// `ok` transfer, the mailbox flush to the new owner, and the unrelated message
/// staying with the old owner.
///
/// Before the UDP flush wiring landed, DREAM printed `udp_forwarded=timeout`
/// (the queued `{udp, S, ...}` was stranded in the old owner's mailbox) where
/// OTP forwards it to the new owner.
#[test]
fn controlling_process_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: controlling_process_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let script = write_probe("inet-cp-flush", PROBE);
    let (otp_stdout, dream_stdout) = run_both(&otp_root, &script);
    let _ = std::fs::remove_file(&script);

    let labels = [
        "udp_not_owner",
        "udp_cp",
        "udp_forwarded",
        "udp_kept",
        "tcp_not_owner",
        "tcp_cp",
        "tcp_forwarded",
        "tcp_kept",
    ];

    // Sanity: pin the OTP 29.0.1 baseline so a future OTP change is loud.
    let expected = [
        ("udp_not_owner", "udp_not_owner={error,not_owner}"),
        ("udp_cp", "udp_cp=ok"),
        ("udp_forwarded", "udp_forwarded={forwarded,<<\"queued\">>}"),
        ("udp_kept", "udp_kept={kept,keep_me}"),
        ("tcp_not_owner", "tcp_not_owner={error,not_owner}"),
        ("tcp_cp", "tcp_cp=ok"),
        ("tcp_forwarded", "tcp_forwarded={forwarded,<<\"tq\">>}"),
        ("tcp_kept", "tcp_kept={kept,keep_me_tcp}"),
    ];
    for (label, want) in expected {
        assert_eq!(
            result_line(&otp_stdout, label),
            Some(want),
            "sanity: OTP 29.0.1 controlling_process baseline changed for {label}:\n{otp_stdout}"
        );
    }

    for label in labels {
        let otp_line = result_line(&otp_stdout, label)
            .unwrap_or_else(|| panic!("OTP did not emit {label}:\n{otp_stdout}"));
        let dream_line = result_line(&dream_stdout, label)
            .unwrap_or_else(|| panic!("DREAM did not emit {label}:\n{dream_stdout}"));
        assert_eq!(
            dream_line, otp_line,
            "controlling_process/2 diverged from OTP 29.0.1 for {label}:\n  \
             dream={dream_line}\n  otp={otp_line}\n\
             (only the current owner may transfer -> {{error,not_owner}}; on \
              success the old owner's queued socket messages forward to the new \
              owner in order while unrelated messages stay put)"
        );
    }
}
