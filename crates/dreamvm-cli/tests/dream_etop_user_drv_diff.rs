//! Differential test for the headless `user_drv` raw-mode probe responder.
//!
//! ## The gap this closes
//!
//! OTP 26+ made `user_drv` a `gen_statem`, and `shell:start_interactive/1`
//! (`lib/stdlib/src/shell.erl`) is a thin wrapper over
//! `user_drv:start_shell/1`, which is `gen_statem:call(user_drv, {start_shell,
//! Args})`. On a real OTP node the `user_drv` gen_statem is ALWAYS running (even
//! under `-noshell`, started by `user_sup`), so the call resolves and answers:
//!
//!   - `{noshell, raw}`    on a non-tty -> `{error, enotsup}`
//!   - `{noshell, cooked}` on a non-tty -> `ok`
//!
//! DREAM is headless and installs `dreamvm_user_io` as `user` instead of the
//! full `user_drv`/`group`/`prim_tty` tty stack. Before this fix
//! `whereis(user_drv)` was `undefined`, so `gen_statem:call(user_drv, ...)`
//! exited `{noproc, ...}` -- crashing every caller of
//! `shell:start_interactive/1`. The headline casualty is `etop:start/1`
//! (`lib/observer/src/etop.erl:237`), which probes
//! `shell:start_interactive({noshell, raw})` and expects `{error, _}` (not a
//! crash) so it can fall back to its non-raw text report.
//!
//! DREAM now installs a minimal `user_drv`-shaped responder
//! (`dreamvm_user_io:start_user_drv/0`, wired through `ensure_kernel_io/0` in
//! the daemon's `register_kernel_io_processes`) that speaks the `gen_statem:call`
//! wire protocol for `{start_shell, Args}` and replies with OTP's exact value
//! for the headless case. It does NOT bring up a tty / line editor / job control
//! -- that full `user_drv` gen_statem + interactive `prim_tty` stack is a
//! separate, deep effort (documented as v0.6 follow-up). Here we close the
//! tractable part: the raw-mode probe answer, so etop and friends stop crashing.
//!
//! ## Why differential, not golden
//!
//! The reply shapes ARE OTP's; we assert DREAM produces the same `RES:` result
//! lines as OTP-29's own `escript` on the same probe, so the test tracks OTP if
//! its behaviour ever shifts rather than pinning a hand-copied golden.
//!
//! OTP citation: OTP 29.0.1.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_escript(otp_root: &Path) -> PathBuf {
    otp_root.join("bin").join("escript")
}

/// The DREAM binary under test, invoked as the `escript` subcommand.
fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

fn tempdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!("dream-etop-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// Run a command to completion with a hard wall-clock cap. Returns the combined
/// stdout the child wrote before it exited or was killed. A long-running probe
/// (etop's periodic data handler never returns) is killed at the deadline; the
/// already-buffered output is still returned.
fn run_capped(mut cmd: Command, cap: Duration) -> String {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn child");
    let mut stdout = child.stdout.take().expect("piped stdout");

    let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let drain = {
        let buf = buf.clone();
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            loop {
                match stdout.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf.lock().unwrap().extend_from_slice(&chunk[..n]),
                }
            }
        })
    };

    let deadline = Instant::now() + cap;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => break,
        }
    }
    let _ = drain.join();
    let out = buf.lock().unwrap().clone();
    String::from_utf8_lossy(&out).into_owned()
}

/// Extract the `RES:`-prefixed result lines, in order.
fn res_lines(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter(|l| l.starts_with("RES:"))
        .map(str::to_owned)
        .collect()
}

/// `shell:start_interactive({noshell, raw|cooked})` must answer with OTP's exact
/// shape on a non-tty, NOT crash `noproc`. This is the precise call `etop:start`
/// makes that used to bring DREAM down.
#[test]
fn start_interactive_noshell_raw_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: start_interactive_noshell_raw_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = tempdir("startint");
    let script = dir.join("startint.escript");
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20   io:format(\"RES:raw=~p~n\", [shell:start_interactive({noshell, raw})]),\n\
         \x20   io:format(\"RES:cooked=~p~n\", [shell:start_interactive({noshell, cooked})]),\n\
         \x20   io:format(\"RES:again=~p~n\", [shell:start_interactive({noshell, raw})]),\n\
         \x20   halt(0).\n",
    )
    .expect("write startint escript");

    let mut otp_cmd = Command::new(otp_escript(&otp_root));
    otp_cmd.arg(&script);
    let otp = res_lines(&run_capped(otp_cmd, Duration::from_secs(20)));

    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .arg("escript")
        .arg(&script)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let dream = res_lines(&run_capped(dream_cmd, Duration::from_secs(60)));

    // OTP is the oracle: a non-tty `-noshell` escript that DOES have user_drv
    // running answers raw -> enotsup, cooked -> ok, and a repeat noshell probe
    // keeps re-evaluating (never `already_started`, because the noshell branch
    // leaves `shell_started = false`).
    assert_eq!(
        otp,
        vec![
            "RES:raw={error,enotsup}".to_string(),
            "RES:cooked=ok".to_string(),
            "RES:again={error,enotsup}".to_string(),
        ],
        "OTP 29.0.1 oracle drifted -- regenerate the expected start_interactive shapes"
    );
    assert_eq!(
        dream, otp,
        "DREAM start_interactive shapes diverged from OTP:\n  dream={dream:?}\n  otp={otp:?}\n\
         (empty/crashed dream lines => the user_drv raw-mode responder is missing \
         and gen_statem:call(user_drv, ...) exited noproc)"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `shell:start_interactive/0` (the zero-arity form that `rebar3 shell` calls
/// via `apply(shell, start_interactive, [])`) must return `ok` on the first
/// call and `{error, already_started}` on the second, matching OTP 29's real
/// `user_drv` non-tty behaviour.
///
/// Root cause: DREAM's headless `user_drv` responder
/// (`dreamvm_user_io:handle_start_shell/2`) had no `undefined` clause for the
/// `initial_shell` key. When `rebar3 shell` calls `shell:start_interactive/0`,
/// which calls `user_drv:start_shell(#{})` (no `initial_shell` key), the map
/// lookup returns `undefined`, which the responder's `_Other` catch-all
/// answered with `{error, enotsup}`. OTP's real `user_drv` falls back to
/// old-shell mode on a non-tty and answers `ok`.
#[test]
fn start_interactive_zero_arity_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: start_interactive_zero_arity_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = tempdir("startint0");
    let script = dir.join("startint0.escript");
    // Call user_drv:start_shell/1 directly (same call that shell:start_interactive/0
    // makes internally via gen_statem:call). Using the BIF directly avoids
    // the stdin-EOF race: shell:start_interactive/0 spawns a live shell
    // process that races to call init:stop on stdin EOF before halt(0) runs.
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20   Res1 = user_drv:start_shell(#{}),\n\
         \x20   io:format(\"RES:first=~p~n\", [Res1]),\n\
         \x20   Res2 = user_drv:start_shell(#{}),\n\
         \x20   io:format(\"RES:second=~p~n\", [Res2]),\n\
         \x20   halt(0).\n",
    )
    .expect("write startint0 escript");

    let mut otp_cmd = Command::new(otp_escript(&otp_root));
    otp_cmd.arg(&script);
    let otp = res_lines(&run_capped(otp_cmd, Duration::from_secs(20)));

    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .arg("escript")
        .arg(&script)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let dream = res_lines(&run_capped(dream_cmd, Duration::from_secs(60)));

    // OTP oracle: first call -> ok (old-shell fallback on non-tty,
    // shell_started flips to true), second call -> already_started.
    // Verified against OTP 29.0.1: user_drv.erl server/3 clause at
    // shell_started=false catches enotsup for not-IsTTY, sets shell_started=old,
    // then the undefined initial_shell path calls init_local_shell -> reply ok.
    // The second call hits the shell_started != false guard (line 465) -> already_started.
    assert_eq!(
        otp,
        vec![
            "RES:first=ok".to_string(),
            "RES:second={error,already_started}".to_string(),
        ],
        "OTP 29.0.1 oracle drifted -- regenerate expected user_drv:start_shell/1 shapes"
    );
    assert_eq!(
        dream, otp,
        "DREAM user_drv:start_shell(#{{}}) diverged from OTP:\n  dream={dream:?}\n  otp={otp:?}\n\
         (first={{error,enotsup}} => dreamvm_user_io handle_start_shell _Other clause \
         fires for undefined initial_shell instead of returning ok)"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `init ! Msg` must succeed (return `Msg`) rather than raising `badarg` when
/// `whereis(init)` is `undefined`. The canonical trigger is `rebar3 shell`
/// line 151: `init ! {'EXIT', self(), normal}` (fire-and-forget boot signal).
///
/// Root cause: DREAM has no `init` process registered (it intercepts `init:*`
/// function calls at dispatch level but never spawns an `init` gen_server).
/// OTP's `erlang:send/2` raises `badarg` for a bare-atom target with no
/// registered process. `ensure_kernel_io/0` now also spawns a minimal
/// message-sink registered as `init` so the send succeeds.
#[test]
fn init_send_does_not_raise_badarg() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: init_send_does_not_raise_badarg requires mise OTP 29.0.1");
        return;
    };
    let dir = tempdir("initsend");
    let script = dir.join("initsend.escript");
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20   try init ! {exit_signal, test} of\n\
         \x20       _ -> io:format(\"RES:send=ok~n\")\n\
         \x20   catch\n\
         \x20       error:badarg -> io:format(\"RES:send=badarg~n\")\n\
         \x20   end,\n\
         \x20   halt(0).\n",
    )
    .expect("write initsend escript");

    let mut otp_cmd = Command::new(otp_escript(&otp_root));
    otp_cmd.arg(&script);
    let otp = res_lines(&run_capped(otp_cmd, Duration::from_secs(10)));

    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .arg("escript")
        .arg(&script)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let dream = res_lines(&run_capped(dream_cmd, Duration::from_secs(30)));

    // OTP oracle: init process is always registered, so init ! Msg returns Msg (ok here).
    assert_eq!(
        otp,
        vec!["RES:send=ok".to_string()],
        "OTP 29.0.1 oracle: init process must be registered; send must succeed"
    );
    assert_eq!(
        dream, otp,
        "DREAM init ! Msg raised badarg -- no `init` process registered:\n  dream={dream:?}\n  otp={otp:?}\n\
         (badarg => dreamvm_user_io:ensure_kernel_io/0 did not start the init sink)"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `etop:start/1` with text output must reach its periodic text report instead
/// of crashing `noproc` at the `shell:start_interactive({noshell, raw})` probe.
///
/// etop's data handler runs forever (a monitoring tool), so we cap the run and
/// assert the FIRST report header (`nonode@nohost` + `Load:`) appears in stdout.
/// On DREAM that header only renders if the start_interactive probe answered
/// without crashing; before the user_drv responder, etop died before any output.
/// Differential: OTP-29's own escript must also render the header.
#[test]
fn etop_text_report_reaches_output_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: etop_text_report_reaches_output_like_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = tempdir("etop");
    let script = dir.join("etop.escript");
    // interval=1s, lines=3, no accumulate. etop:start returns after wiring the
    // data handler; the report streams from a separate process. The escript
    // never reaches halt (etop loops), so the capped runner kills it once we
    // have enough output.
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20   etop:start([{output, text}, {interval, 1}, {lines, 3}, {accumulate, false}]),\n\
         \x20   timer:sleep(60000),\n\
         \x20   halt(0).\n",
    )
    .expect("write etop escript");

    let header_present =
        |stdout: &str| stdout.contains("nonode@nohost") && stdout.contains("Load:");

    let mut otp_cmd = Command::new(otp_escript(&otp_root));
    otp_cmd.arg(&script);
    let otp_out = run_capped(otp_cmd, Duration::from_secs(8));
    assert!(
        header_present(&otp_out),
        "sanity: OTP-29 etop must render a text report header; got:\n{otp_out}"
    );

    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .arg("escript")
        .arg(&script)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let dream_out = run_capped(dream_cmd, Duration::from_secs(30));
    assert!(
        header_present(&dream_out),
        "DREAM etop produced no text report header -- etop:start crashed at the \
         shell:start_interactive({{noshell, raw}}) probe (missing user_drv responder?).\n\
         dream stdout:\n{dream_out}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
