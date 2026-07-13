//! Differential test for the two seq_trace **send / monitor-DOWN** token
//! residuals (#78 + #83), run end-to-end through the `dreamvm` binary against
//! OTP-29's own `escript`.
//!
//! ## The gaps this guards
//!
//! A message's seq_trace token is one of THREE OTP states (`ERL_MESSAGE_TOKEN`,
//! `erl_message.h`): `am_undefined` (PRESERVE the receiver's active token),
//! `NIL` (RESET it to `[]`), or a live 5-tuple (INSTALL it). `remove_message`
//! (`emu/msg_instrs.tab`) branches on that state.
//!
//! **#78 -- a plain tokenless send RESETS the receiver.** OTP's
//! `erts_send_message` (`erl_message.c:706,869`) initialises the message token
//! to `NIL` and overwrites it with the sender's live token only when the sender
//! HAS one, so a tokenless `!` / `erlang:send` attaches `NIL`: a token-holding
//! receiver RESETS to `[]` on receive. DREAM used to deliver `am_undefined`
//! (PRESERVE) on the plain-send path -- it kept the receiver's token. The fix
//! maps the USER-send chokepoint's tokenless case to `MsgToken::Nil`.
//! (`send_reset_label=none`.)
//!
//! **#83 -- a monitor DOWN PRESERVES the receiver.** OTP fires a local monitor
//! DOWN via `erts_proc_sig_send_monitor_down` (`erl_proc_sig_queue.c:2887`)
//! with a hard-coded `NIL` *signal* token, and the receive-side converters
//! (`convert_to_down_message` / `convert_prepared_down_message`,
//! `erl_proc_sig_queue.c:5046,4825`) install `am_undefined` on the resulting
//! `{'DOWN', ...}` message -- PRESERVE. The dying process's own token is NOT
//! captured for a monitor DOWN (contrast the *link* exit below, which DOES
//! capture it). DREAM already delivers `MsgToken::Undefined` for `Signal::Down`,
//! so it already matches; this probe is the regression guard that pins it.
//! (`down_preserve_label=88`, NOT `none` and NOT the dying `99`.)
//!
//! ## The link/monitor asymmetry cross-check
//!
//! A trapping *linked* receiver INSTALLS the dying process's token on the
//! `{'EXIT', ...}` message (OTP `send_gen_exit_signal` captures the sender's
//! token for `EXIT` / `EXIT_LINKED`; `erl_process.c:14081` passes
//! `SEQ_TRACE_TOKEN(c_p)`). `link_install_label=99` pins that DREAM keeps this
//! asymmetry: link installs, monitor preserves.
//!
//! Each probe collapses to a stable, value-free `key=label` line (the small
//! integer labels ARE the signal; no pids / refs / serials leak), so the
//! comparison is on BEHAVIOUR. Skips when the mise-pinned OTP is not installed.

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

/// The probe body (an escript `main/1`). Every worker reports its active token's
/// `label` component (or `none`) so preserve / reset / install are distinct.
const PROBE_BODY: &str = r#"
    Self = self(),

    %% ===== #78: a plain tokenless send RESETS the receiver's active token =====
    %% R1 holds label=55. A fresh, token-free process P sends R1 a plain message.
    %% OTP attaches a NIL token to a tokenless send, so R1 resets to [] -> none.
    R1 = spawn(fun() ->
        seq_trace:set_token(label, 55),
        Self ! {r1_ready, seq_trace:get_token(label)},
        receive ping -> ok end,
        Self ! {r1_after, seq_trace:get_token(label)}
    end),
    receive {r1_ready, _} -> ok end,
    seq_trace:set_token([]),          %% clear OUR token: the handshake to P is tokenless
    P = spawn(fun() -> receive {go, Dst} -> Dst ! ping end end),
    P ! {go, R1},
    receive {r1_after, T78} -> io:format("send_reset_label=~p~n", [lab(T78)])
    after 3000 -> io:format("send_reset_label=timeout~n", []) end,

    %% ===== install sanity: a send UNDER a token still INSTALLS it =====
    %% S holds label=44 with the 'send' flag; the receiver installs 44.
    seq_trace:set_token([]),
    R2 = spawn(fun() ->
        Self ! {r2_ready, self()},
        receive go -> ok end,
        Self ! {r2_after, seq_trace:get_token(label)}
    end),
    receive {r2_ready, R2p} -> ok end,
    seq_trace:set_token(label, 44),
    seq_trace:set_token(send, true),
    R2p ! go,
    receive {r2_after, T44} -> io:format("send_install_label=~p~n", [lab(T44)])
    after 3000 -> io:format("send_install_label=timeout~n", []) end,

    %% ===== #83: a monitor DOWN PRESERVES the receiver's active token =====
    %% A monitors B, sends 'die' while token-free; B sets its OWN token (99) then
    %% exits; A then sets its own token (88) and receives the DOWN.
    %% preserve->88, reset->none, install-dying-token->99. OTP: 88.
    seq_trace:set_token([]),
    spawn(fun() ->
        B = spawn(fun() -> receive die -> seq_trace:set_token(label, 99), exit(boom) end end),
        Ref = monitor(process, B),
        B ! die,                          %% A token-free here
        seq_trace:set_token(label, 88),   %% A's active token = 88
        receive {'DOWN', Ref, process, _, _} -> ok end,
        Self ! {a_after, seq_trace:get_token(label)}
    end),
    receive {a_after, T83} -> io:format("down_preserve_label=~p~n", [lab(T83)])
    after 3000 -> io:format("down_preserve_label=timeout~n", []) end,

    %% ===== asymmetry: a trapping LINKED receiver INSTALLS the dying token =====
    %% Same shape as #83 but link+trap_exit instead of monitor: OTP captures the
    %% dying linked process's token (99) onto the {'EXIT', ...} message. -> 99.
    seq_trace:set_token([]),
    spawn(fun() ->
        process_flag(trap_exit, true),
        C = spawn(fun() -> receive die -> seq_trace:set_token(label, 99), exit(boom) end end),
        link(C),
        C ! die,
        seq_trace:set_token(label, 88),
        receive {'EXIT', C, _} -> ok end,
        Self ! {l_after, seq_trace:get_token(label)}
    end),
    receive {l_after, T99} -> io:format("link_install_label=~p~n", [lab(T99)])
    after 3000 -> io:format("link_install_label=timeout~n", []) end,

    halt(0).

lab({label, N}) -> N;
lab([])         -> none;
lab(_)          -> other.
"#;

/// Write the probe escript and `chmod +x` it.
fn write_probe_escript() -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-seq-trace-send-reset-{}-{nanos}.escript",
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

/// The send / monitor-DOWN token battery: DREAM's stdout must equal OTP-29's.
#[test]
fn dream_seq_trace_send_reset_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_seq_trace_send_reset requires mise OTP 29.0.1");
        return;
    };
    let script = write_probe_escript();

    let otp = run_otp(&otp_root, &script);
    // Sanity: guard against a silently-empty / mis-shaped oracle. These pin the
    // exact OTP behaviour each residual targets, so a future OTP change (or a
    // broken probe) fails loud here rather than passing a vacuous diff.
    assert!(
        otp.contains("send_reset_label=none\n"),
        "OTP sanity: a plain tokenless send must RESET the receiver's token to \
         []; got:\n{otp}"
    );
    assert!(
        otp.contains("send_install_label=44\n"),
        "OTP sanity: a send under an active token must INSTALL it (label 44); \
         got:\n{otp}"
    );
    assert!(
        otp.contains("down_preserve_label=88\n"),
        "OTP sanity: a monitor DOWN must PRESERVE the receiver's own token (88), \
         not reset it and not install the dying process's token; got:\n{otp}"
    );
    assert!(
        otp.contains("link_install_label=99\n"),
        "OTP sanity: a trapping LINKED receiver must INSTALL the dying process's \
         token (99) -- the link/monitor asymmetry; got:\n{otp}"
    );

    let dream = run_dream(&otp_root, &script);
    let _ = std::fs::remove_file(&script);

    assert_eq!(
        dream, otp,
        "DREAM seq_trace send / monitor-DOWN token handling diverged from \
         OTP-29.\n--- DREAM ---\n{dream}\n--- OTP ---\n{otp}"
    );
}
