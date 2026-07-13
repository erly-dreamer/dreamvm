//! Differential test for the seq_trace **token reset** on exit-signal receive,
//! run end-to-end through the `dreamvm` binary against OTP-29's own `escript`.
//!
//! ## The gap this guards
//!
//! A message's seq_trace token is one of THREE OTP states (`ERL_MESSAGE_TOKEN`,
//! `erl_message.h`): `am_undefined` (PRESERVE the receiver's active token),
//! `NIL` (RESET it to `[]`), or a live 5-tuple (INSTALL it). `remove_message`
//! (`emu/msg_instrs.tab`) branches on that state. DREAM used to collapse
//! `am_undefined` and `NIL` into a single `None`, so its receive path only ever
//! preserved or installed and NEVER performed OTP's reset branch.
//!
//! The observable bug: a process holding an active seq_trace token that owns a
//! port does NOT reset its token to `[]` when it receives the port-EXIT signal
//! (whose OTP token is hard-coded `NIL` -- `c_p == NULL` in
//! `send_gen_exit_signal`, `io.c:3806`). OTP resets; DREAM kept the token. Same
//! for a tokenless `exit/2` reaching a trapping, token-holding process.
//!
//! ## The phantom-hop guard
//!
//! OTP emits NO seq_trace event for the port-exit hop itself (`seq_trace ==
//! false` because `c_p == NULL`). `port_event_count=0` pins that: DREAM must not
//! fabricate a port-exit event.
//!
//! Each probe collapses to a stable, value-free `key=value` line (no pids /
//! refs / serials), so the comparison is on BEHAVIOUR. Skips when the
//! mise-pinned OTP is not installed (CI without `mise install`).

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

/// The DREAM binary under test, invoked as the `escript` subcommand.
fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// The probe body (an escript `main/1`). A system tracer collects every
/// seq_trace event so the port-exit hop's event count is observable.
const PROBE_BODY: &str = r#"
    Coll = self(),
    Tracer = spawn(fun() -> tracer_loop([]) end),
    seq_trace:set_system_tracer(Tracer),

    %% ===== Port owner under an active token: port_close must RESET to [] =====
    Owner = spawn(fun() -> port_owner(Coll) end),
    receive
        {port_done, ExitInfo, TokAfter} ->
            timer:sleep(100),
            Tracer ! {dump, self()},
            Evs = receive {events, E} -> E after 1000 -> [] end,
            PortEvs = [E || E <- Evs, references_port(E)],
            io:format("port_exit_msg=~s~n", [exit_tag(ExitInfo)]),
            io:format("port_token_after=~p~n", [TokAfter]),
            io:format("port_event_count=~p~n", [length(PortEvs)])
    after 3000 -> io:format("port_token_after=timeout~n", [])
    end,

    %% ===== Trapping token holder receives a tokenless exit/2: RESET to [] =====
    E2 = spawn(fun() -> exit2_target(Coll) end),
    receive {e2_ready, E2p} -> ok end,
    Killer = spawn(fun() -> receive {kill, T} -> exit(T, boom) end end),
    Killer ! {kill, E2p},
    receive
        {e2_done, E2Exit, E2Tok} ->
            io:format("exit2_msg=~s~n", [exit_tag(E2Exit)]),
            io:format("exit2_token_after=~p~n", [E2Tok])
    after 3000 -> io:format("exit2_token_after=timeout~n", [])
    end,
    halt(0).

port_owner(Coll) ->
    process_flag(trap_exit, true),
    seq_trace:set_token(label, 42),
    seq_trace:set_token(send, true),
    seq_trace:set_token('receive', true),
    seq_trace:set_token(print, true),
    Port = open_port({spawn, "cat"}, [binary]),
    port_close(Port),
    ExitInfo =
        receive {'EXIT', Port, Reason} -> {got_exit, Reason}
        after 500 -> no_exit
        end,
    Coll ! {port_done, ExitInfo, seq_trace:get_token()}.

exit2_target(Coll) ->
    process_flag(trap_exit, true),
    seq_trace:set_token(label, 77),
    Coll ! {e2_ready, self()},
    Exit = receive {'EXIT', _, R} -> {got_exit, R} after 500 -> no_exit end,
    Coll ! {e2_done, Exit, seq_trace:get_token()}.

exit_tag({got_exit, normal}) -> "got_exit_normal";
exit_tag({got_exit, boom})   -> "got_exit_boom";
exit_tag(no_exit)            -> "no_exit";
exit_tag(_)                  -> "other".

references_port({_L, Info})      -> tuple_has_port(Info);
references_port({_L, Info, _Ts}) -> tuple_has_port(Info);
references_port(_)               -> false.

tuple_has_port({_Type, _Serial, Sender, Receiver, Msg}) ->
    is_port(Sender) orelse is_port(Receiver) orelse deep_has_port(Msg);
tuple_has_port(_) -> false.

deep_has_port(P) when is_port(P) -> true;
deep_has_port(T) when is_tuple(T) -> lists:any(fun deep_has_port/1, tuple_to_list(T));
deep_has_port(L) when is_list(L) -> lists:any(fun deep_has_port/1, L);
deep_has_port(_) -> false.

tracer_loop(Acc) ->
    receive
        {dump, From} -> From ! {events, Acc}, tracer_loop(Acc);
        {seq_trace, L, I} -> tracer_loop([{L, I} | Acc]);
        {seq_trace, L, I, Ts} -> tracer_loop([{L, I, Ts} | Acc]);
        _ -> tracer_loop(Acc)
    end.
"#;

/// Write the probe escript and `chmod +x` it.
fn write_probe_escript() -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-seq-trace-exit-reset-{}-{nanos}.escript",
        std::process::id()
    ));
    let src = format!("#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->{PROBE_BODY}\n");
    std::fs::write(&p, src).expect("write probe escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat escript").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod escript");
    }
    p
}

/// Keep only the deterministic `key=value` probe lines, in order.
fn probe_lines(stdout: &str) -> String {
    let mut out = String::new();
    for line in stdout.lines() {
        if let Some((key, _)) = line.split_once('=')
            && !key.is_empty()
            && key
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn run_otp(otp_root: &Path, script: &Path) -> String {
    let out = Command::new(otp_bin(otp_root, "escript"))
        .arg(script)
        .output()
        .expect("spawn OTP escript");
    probe_lines(&String::from_utf8_lossy(&out.stdout))
}

fn run_dream(otp_root: &Path, script: &Path) -> String {
    let out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm escript");
    probe_lines(&String::from_utf8_lossy(&out.stdout))
}

/// The exit-signal token-reset battery: DREAM's stdout must equal OTP-29's.
#[test]
fn dream_seq_trace_exit_reset_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_seq_trace_exit_reset requires mise OTP 29.0.1");
        return;
    };
    let script = write_probe_escript();

    let otp = run_otp(&otp_root, &script);
    // Sanity: guard against a silently-empty oracle. OTP must reset the port
    // owner's token to [] on the port-EXIT receive, emit NO port-exit event,
    // and reset the tokenless-exit/2 target likewise.
    assert!(
        otp.contains("port_token_after=[]\n"),
        "OTP sanity: a token-holding port owner must reset its token to [] on \
         the port-EXIT receive; got:\n{otp}"
    );
    assert!(
        otp.contains("port_event_count=0\n"),
        "OTP sanity: the port-exit hop emits NO seq_trace event; got:\n{otp}"
    );
    assert!(
        otp.contains("exit2_token_after=[]\n"),
        "OTP sanity: a tokenless exit/2 must reset the trapping target's token \
         to []; got:\n{otp}"
    );
    assert!(
        otp.contains("port_exit_msg=got_exit_normal\n"),
        "OTP sanity: port_close delivers {{'EXIT', Port, normal}} to a trapping \
         owner; got:\n{otp}"
    );

    let dream = run_dream(&otp_root, &script);
    let _ = std::fs::remove_file(&script);

    assert_eq!(
        dream, otp,
        "DREAM seq_trace exit-signal token reset diverged from OTP-29.\n\
         --- DREAM ---\n{dream}\n--- OTP ---\n{otp}"
    );
}
