//! End-to-end smoke test for `dream erl`: the interactive Erlang shell.
//!
//! Drives the real `dreamvm-cli` binary with stdin/stdout pipes, sends
//! `1+1.\n`, and asserts `2` appears on stdout. This is the Phase 4 DoD
//! from `docs/design/interactive-erl-shell.md`: the user types `dream erl`
//! and gets a working REPL.
//!
//! ## Why a pipe, not a pty
//!
//! The eventual end-user invocation needs a pty (`prim_tty:isatty` returns
//! true only on a real tty). But the workspace forbids `unsafe_code` per
//! ADR 0009, and `std::process::Command::pre_exec` -- the standard way to
//! attach a child to a pty slave fd -- is `unsafe`. Rather than carve out
//! a per-crate feature gate just for this test, the smoke test uses pipes:
//!
//! - With pipes, `prim_tty:isatty(stdin)` returns `false` and
//!   `user_drv:init/1` (`lib/kernel/src/user_drv.erl:184-191`) takes the
//!   `not IsTTY andalso StartShell -> error(enotsup)` branch, which is
//!   caught by the same `try/catch` at line 205 that handles the no-
//!   terminfo case.  So the catch-arm code path -- the one that lifts the
//!   shell into dumb-mode -- runs in both pipe and pty boots.
//!
//! - The catch arm calls `prim_tty:init(#{input => cooked, output => raw})`
//!   and `start_user()`, then continues into `init_local_shell/2`. If that
//!   path works under pipes, the pty path differs only in the IsTTY branch
//!   above; promoting to a pty test is then a tactical follow-up.
//!
//! ## Why `#[ignore]`
//!
//! The original block -- `proc_lib:init_fail/3` raising `undef` from
//! `user_drv`'s catch arm -- was a dispatch gap on intra-module local
//! calls to `-nifs([...])`-declared functions: `prim_tty:init/1` calls
//! local `tty_create(...)` (line 220 of `lib/kernel/src/prim_tty.erl`),
//! the `call`/`call_only` opcode jumped past the `nif_start` no-op into
//! the stub `erlang:nif_error(undef)` body, and that propagated as a
//! `proc_lib:init_fail/3 undef` because the stub's `nif_error` did not
//! carry the right MFA up the stacktrace. Cross-module `call_ext`
//! already intercepted at the BIF level; only the local-call path was
//! missing.
//!
//! Fixed by emitting `Instruction::NifStartBifIntercept` at IR-lowering
//! time when the `-nifs` function's `(M,F,A)` resolves to a registered
//! BIF (`crates/dreamvm-ir/src/lower.rs` + the matching dispatch arm in
//! `crates/dreamvm-interp/src/lib.rs`).
//!
//! Surgical fix landed in the same commit: `erlang:load_nif/2` now
//! returns `{error, {reload, prim_tty}}` for the `prim_tty` path so
//! `prim_tty:load/0`'s case-clause does not crash the user_drv boot at
//! `crates/dreamvm-interp/src/dispatch/runtime_code_loading.rs::load_nif`.
//!
//! ## The last three layers (now green)
//!
//! After `os:set_signal/2` and the terminfo surface landed, three more
//! substrate gaps stood between boot and a working REPL:
//!
//! 1. **`erlang:is_record/2,3` missing.** OTP 29's `erl_eval` calls
//!    them in guard position; IR lowering failed with unknown-BIF, the
//!    shell died `undef` on `erl_eval:new_bindings/0`, and `user_drv`
//!    restart-looped (`*** ERROR: Shell process terminated!`).
//! 2. **`prim_tty:tty_select/2` was a stub.** No
//!    `{select, TTY, Ref, ready_input}` notification ever reached the
//!    reader, so `reader_loop` never woke to read stdin. Fixed with a
//!    one-shot readability watcher (the `enif_select` equivalent) plus
//!    a C-faithful synchronous `read_nif` that re-arms it.
//! 3. **Group-leader inheritance was spawn_link-only.** Plain `spawn`
//!    dropped the parent, so every process self-reported as its own GL
//!    and the shell's io_requests were sent to the shell itself. Fixed
//!    in `ProcessTable::try_spawn_from`.

#![cfg(unix)]

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The `mise`-pinned OTP install root. Returns `None` when not installed --
/// the calling test prints a skip notice and returns cleanly so CI without
/// `mise install` does not fail.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = std::path::Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

/// Enumerate every `lib/*/ebin` directory under the OTP install.
fn collect_otp_ebin_dirs(otp_root: &std::path::Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(otp_root.join("lib")) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
}

type SharedBuf = std::sync::Arc<std::sync::Mutex<Vec<u8>>>;
type DrainHandles = [std::thread::JoinHandle<()>; 2];

/// Spawn `dreamvm-cli` with the supplied args and return its `Child`, a
/// shared output buffer, and join handles for the two drain threads.
///
/// The drain threads pump stdout and stderr into `buf` continuously so the
/// test can poll without blocking the child on a full pipe.  The caller
/// should `join` the handles after `child.wait()` to ensure the final bytes
/// are flushed into `buf` before cloning it for error messages.
fn spawn_dreamvm_cli(
    binary: &std::path::Path,
    args: &[std::ffi::OsString],
) -> std::io::Result<(std::process::Child, SharedBuf, DrainHandles)> {
    let mut child = Command::new(binary)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child
        .stdout
        .take()
        .expect("Stdio::piped() must give us a stdout pipe");
    let stderr = child
        .stderr
        .take()
        .expect("Stdio::piped() must give us a stderr pipe");
    let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    // One drain thread per pipe; both feed into the same buffer so the test
    // sees the boot trace from stderr alongside the shell output from stdout.
    let handles = [
        Box::new(stdout) as Box<dyn std::io::Read + Send>,
        Box::new(stderr) as Box<dyn std::io::Read + Send>,
    ]
    .map(|mut stream| {
        let buf = buf.clone();
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        buf.lock().unwrap().extend_from_slice(&chunk[..n]);
                    }
                }
            }
        })
    });
    Ok((child, buf, handles))
}

/// Smoke test: drive `dream erl` (via `daemon --shell --start kernel`),
/// write `1+1.\n` to stdin, and assert `2` appears on the combined
/// stdout/stderr stream.
#[test]
#[ignore = "daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_erl_evaluates_one_plus_one() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_erl_evaluates_one_plus_one requires mise-pinned OTP 29.0.1 \
             (run `mise install` to provision it)"
        );
        return;
    };
    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !ebins.is_empty(),
        "OTP install at {} has no lib/*/ebin directories",
        otp_root.display()
    );

    let bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(
        bin.is_file(),
        "CARGO_BIN_EXE_dreamvm-cli does not exist: {}",
        bin.display()
    );

    let mut args: Vec<std::ffi::OsString> = vec![
        "daemon".into(),
        "--shell".into(),
        "--start".into(),
        "kernel".into(),
        "--vm-args".into(),
        "/dev/null".into(),
        "--".into(),
    ];
    for ebin in &ebins {
        args.push("-pa".into());
        args.push(ebin.as_os_str().to_owned());
    }

    let (mut child, buf, drain_handles) =
        spawn_dreamvm_cli(&bin, &args).expect("failed to spawn dreamvm-cli");

    // Give the boot 5 seconds before sending input; it has to ensure_all_started
    // the kernel app, register user_drv, and have the shell process running.
    std::thread::sleep(Duration::from_secs(5));
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"1+1.\n");
        let _ = stdin.flush();
    }

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut saw_two = false;
    while Instant::now() < deadline {
        {
            let guard = buf.lock().unwrap();
            if guard.windows(2).any(|w| w == b"2\r" || w == b"2\n") {
                saw_two = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    let _ = child.kill();
    let _ = child.wait();
    // Join drain threads so `final_buf` includes the last bytes flushed
    // after the child's write-end of the pipe was closed.
    for h in drain_handles {
        let _ = h.join();
    }

    let final_buf = buf.lock().unwrap().clone();
    let dump = String::from_utf8_lossy(&final_buf);
    assert!(
        saw_two,
        "expected `2` in `dream erl` output after sending `1+1.\\n`; got:\n{dump}"
    );
    // The boot must be clean of supervisor noise. Real OTP boots silently;
    // DREAM used to log "Supervisor received unexpected message: {'DOWN',
    // ...}" on every shell boot -- kernel_sup's proc_lib-synced on_load
    // child fired its monitor before the demonitor, and demonitor's
    // fired-monitor arm skipped the [flush].
    assert!(
        !dump.contains("Supervisor received unexpected message"),
        "shell boot must not leak a stale DOWN to a supervisor; got:\n{dump}"
    );
}

/// Companion probe (always runs): boot `dream erl` and assert a
/// DREAM-identifying line reaches the output. Shell mode demotes the CLI's
/// daemon banners to tracing, so the line this catches is one of:
///
/// - the kept shell banner: the slogan `erlang:system_info(system_version)`
///   ("DREAM x.y.z -- BEAM-compatible VM (OTP-x.y.z compatible)") printed by
///   OTP's `user_drv:init_shell/2` -- the same machinery real `erl` uses for
///   its `Erlang/OTP ...` banner; or
/// - in an environment with no OTP install to discover, the loud
///   "dreamvm daemon: interactive shell: no OTP installation found" failure
///   note (error paths stay on stderr in both modes).
///
/// Either way a `dream erl` boot identifies itself; a regression where the
/// boot dies silently before both points is caught here.
#[test]
#[ignore = "daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_erl_prints_dream_banner_on_boot() {
    let bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.is_file(), "binary missing: {}", bin.display());

    let args: Vec<std::ffi::OsString> = vec!["erl".into()];
    let (mut child, buf, drain_handles) =
        spawn_dreamvm_cli(&bin, &args).expect("failed to spawn dreamvm-cli erl");

    // The banner now arrives at user_drv time (after OTP discovery + kernel
    // boot), not at daemon-print time; give it the same margin as the
    // zero-config eval smoke's boot wait plus slack.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut saw_banner = false;
    while Instant::now() < deadline {
        {
            let guard = buf.lock().unwrap();
            let text = std::str::from_utf8(&guard).unwrap_or("");
            if text.contains("DREAM") || text.contains("dreamvm") {
                saw_banner = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    let _ = child.kill();
    let _ = child.wait();
    // Join drain threads so `final_buf` includes the last bytes flushed
    // after the child's write-end of the pipe was closed.
    for h in drain_handles {
        let _ = h.join();
    }

    let final_buf = buf.lock().unwrap().clone();
    let dump = String::from_utf8_lossy(&final_buf);
    assert!(saw_banner, "expected DREAM banner on boot; got:\n{dump}");
}

/// Shell-mode boots keep the tty as clean as OTP's `erl`: the kept banner is
/// the system_version slogan ("DREAM x.y.z -- BEAM-compatible VM (OTP-x.y.z
/// compatible)", printed by `user_drv:init_shell/2`), and none of the daemon's
/// operator-facing chatter -- code-path counts, lazy-load notes, app-start
/// progress, the non-distributed note, halt/shutdown notices -- reaches the
/// terminal. Those lines are demoted to `tracing` in shell mode (recoverable
/// via `DREAM_LOG=info`); non-shell daemon mode keeps them verbatim.
///
/// The boot is driven through `q().` so the captured output covers the whole
/// lifecycle: boot chatter AND the halt/shutdown chatter both stay off the tty.
#[test]
#[ignore = "daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_erl_shell_boot_is_free_of_daemon_chatter() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_erl_shell_boot_is_free_of_daemon_chatter requires mise-pinned \
             OTP 29.0.1 (run `mise install` to provision it)"
        );
        return;
    };
    let ebins = collect_otp_ebin_dirs(&otp_root);
    let bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));

    let mut args: Vec<std::ffi::OsString> = vec![
        "daemon".into(),
        "--shell".into(),
        "--start".into(),
        "kernel".into(),
        "--vm-args".into(),
        "/dev/null".into(),
        "--".into(),
    ];
    for ebin in &ebins {
        args.push("-pa".into());
        args.push(ebin.as_os_str().to_owned());
    }

    let (mut child, buf, drain_handles) =
        spawn_dreamvm_cli(&bin, &args).expect("failed to spawn dreamvm-cli");

    // Wait for the kept banner (the slogan) instead of a fixed boot sleep, so
    // the chatter assertions below run against a boot that actually reached
    // the shell. Same 20s ceiling as the banner probe.
    let banner_deadline = Instant::now() + Duration::from_secs(20);
    let mut saw_banner = false;
    while Instant::now() < banner_deadline {
        {
            let guard = buf.lock().unwrap();
            let text = String::from_utf8_lossy(&guard);
            // "compatible)" is the slogan's distinctive tail; the daemon-mode
            // banner ends in "TLS set)" so a demotion regression cannot
            // satisfy this wait by accident.
            if text.contains("BEAM-compatible VM (OTP-") && text.contains("compatible)") {
                saw_banner = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    // Quit cleanly so the dump also captures the shutdown path.
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"q().\n");
        let _ = stdin.flush();
        std::mem::forget(stdin);
    }
    let exit_deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait().expect("try_wait").is_none() && Instant::now() < exit_deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = child.kill();
    let _ = child.wait();
    for h in drain_handles {
        let _ = h.join();
    }

    let final_buf = buf.lock().unwrap().clone();
    let dump = String::from_utf8_lossy(&final_buf);
    assert!(
        saw_banner,
        "expected the kept shell banner (system_version slogan) on boot; got:\n{dump}"
    );
    assert!(
        !dump.contains("dreamvm daemon:"),
        "shell-mode boot must not print daemon chatter \
         (demote the offending line via daemon_note!/daemon_enote!); got:\n{dump}"
    );
    assert!(
        !dump.contains("note: no node name configured"),
        "shell-mode boot must not print the non-distributed note; got:\n{dump}"
    );
    assert!(
        !dump.contains("(OTP-compat dist"),
        "shell-mode boot must not print the daemon-mode startup banner; got:\n{dump}"
    );
}

/// NodeTerminated notices must not appear on the interactive tty in shell mode.
///
/// The drive thread previously used `eprintln!` for the
/// `"dreamvm daemon: node terminated: ..."` message, which leaked to the
/// terminal even in `dream erl` shell mode.  The fix routes it through
/// `daemon_enote!` -- the same macro used for `HaltRequested` -- so the
/// tracing subscriber's `warn`-level default in shell mode suppresses it
/// (recoverable via `DREAM_LOG=info`).  OTP's `erl` prints nothing of the
/// sort to the interactive tty.
///
/// ## Why no direct red-before-green trigger
///
/// `NodeTerminated` fires when a permanent/transient application's process
/// master dies -- an abnormal event that requires crashing a supervised OTP
/// application in a deterministic way from a smoke test.  Reproducing that
/// reliably from a pipe-based test harness would need `code:stop/1` or a
/// deliberate supervisor breach, neither of which can be expressed via a
/// simple `stdin` expression without loading extra BEAM modules.  It is not
/// feasible to trigger NodeTerminated on the normal `q().` exit path.
///
/// Instead, the assertion here covers the normal boot+halt cycle: a correct
/// shell session must NEVER emit `"node terminated"` on that path.  Combined
/// with `dream_erl_shell_boot_is_free_of_daemon_chatter`'s broader
/// `!dump.contains("dreamvm daemon:")` check (which already catches any
/// NodeTerminated leak on the same path), this pins the contract end-to-end.
/// A regression that un-routes the macro back to `eprintln!` would cause
/// `dream_erl_shell_boot_is_free_of_daemon_chatter` to fail whenever a node
/// termination occurs in daemon mode, even if this specific test cannot
/// manufacture that condition on the normal path.
#[test]
#[ignore = "daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_erl_node_terminated_is_not_printed_in_shell_mode() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_erl_node_terminated_is_not_printed_in_shell_mode requires \
             mise-pinned OTP 29.0.1 (run `mise install` to provision it)"
        );
        return;
    };
    let ebins = collect_otp_ebin_dirs(&otp_root);
    let bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));

    let mut args: Vec<std::ffi::OsString> = vec![
        "daemon".into(),
        "--shell".into(),
        "--start".into(),
        "kernel".into(),
        "--vm-args".into(),
        "/dev/null".into(),
        "--".into(),
    ];
    for ebin in &ebins {
        args.push("-pa".into());
        args.push(ebin.as_os_str().to_owned());
    }

    let (mut child, buf, drain_handles) =
        spawn_dreamvm_cli(&bin, &args).expect("failed to spawn dreamvm-cli");

    // Wait for the kept banner (system_version slogan) so we know we reached
    // a live shell before sending q().
    let banner_deadline = Instant::now() + Duration::from_secs(20);
    let mut saw_banner = false;
    while Instant::now() < banner_deadline {
        {
            let guard = buf.lock().unwrap();
            let text = String::from_utf8_lossy(&guard);
            if text.contains("BEAM-compatible VM (OTP-") && text.contains("compatible)") {
                saw_banner = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    // Quit cleanly so the captured output spans the full lifecycle.
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"q().\n");
        let _ = stdin.flush();
        std::mem::forget(stdin);
    }
    let exit_deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait().expect("try_wait").is_none() && Instant::now() < exit_deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    let _ = child.kill();
    let _ = child.wait();
    for h in drain_handles {
        let _ = h.join();
    }

    let final_buf = buf.lock().unwrap().clone();
    let dump = String::from_utf8_lossy(&final_buf);

    // The banner guard is informational; the chatter assertion is the hard
    // requirement.
    assert!(
        saw_banner,
        "precondition: expected the shell banner before q(); got:\n{dump}"
    );
    assert!(
        !dump.contains("node terminated"),
        "shell-mode output must not contain 'node terminated' (daemon_enote! must \
         suppress it at the warn-level default); got:\n{dump}"
    );
}

/// Zero-config smoke: `dream erl` with NO arguments discovers an OTP
/// installation (via the `erl` on PATH), auto-starts kernel, and gives
/// a working REPL. This is the Phase 3 DoD from the design doc taken
/// literally: the user types `dream erl` and gets a shell.
///
/// Skips when no working `erl` is on PATH (the discovery substrate has
/// nothing to find; CI without `mise install`).
#[test]
#[ignore = "daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_erl_zero_config_evaluates_one_plus_one() {
    // Discovery probe mirror: skip cleanly when `erl` is absent.
    let erl_present = std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|d| d.join("erl").is_file()));
    if !erl_present {
        eprintln!("skip: dream_erl_zero_config requires an `erl` on PATH for OTP discovery");
        return;
    }

    let bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    let args: Vec<std::ffi::OsString> = vec!["erl".into()];
    let (mut child, buf, drain_handles) =
        spawn_dreamvm_cli(&bin, &args).expect("failed to spawn dreamvm-cli erl");

    // Discovery adds an `erl` subprocess round-trip on top of the boot;
    // give it a little longer than the explicit-paths smoke.
    std::thread::sleep(Duration::from_secs(8));
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"1+1.\n");
        let _ = stdin.flush();
    }

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut saw_two = false;
    while Instant::now() < deadline {
        {
            let guard = buf.lock().unwrap();
            if guard.windows(2).any(|w| w == b"2\r" || w == b"2\n") {
                saw_two = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    let _ = child.kill();
    let _ = child.wait();
    for h in drain_handles {
        let _ = h.join();
    }

    let final_buf = buf.lock().unwrap().clone();
    let dump = String::from_utf8_lossy(&final_buf);
    assert!(
        saw_two,
        "expected `2` from a zero-config `dream erl` after `1+1.\\n`; got:\n{dump}"
    );
}

/// `q().` exits the process. The shell's quit goes `c:q/0` ->
/// `init:stop/0` -> `RunResult::HaltRequested` on the scheduler drive
/// thread. The non-distributed daemon path used to wait on
/// SIGTERM/SIGINT only, so a halt left the process alive until an
/// external signal arrived -- the REPL printed "halt requested" and
/// hung. This test pins the contract: after `q().`, the process exits
/// 0 on its own.
#[test]
#[ignore = "daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_erl_exits_zero_on_q() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_erl_exits_zero_on_q requires mise-pinned OTP 29.0.1 \
             (run `mise install` to provision it)"
        );
        return;
    };
    let ebins = collect_otp_ebin_dirs(&otp_root);
    let bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));

    let mut args: Vec<std::ffi::OsString> = vec![
        "daemon".into(),
        "--shell".into(),
        "--start".into(),
        "kernel".into(),
        "--vm-args".into(),
        "/dev/null".into(),
        "--".into(),
    ];
    for ebin in &ebins {
        args.push("-pa".into());
        args.push(ebin.as_os_str().to_owned());
    }

    let (mut child, buf, drain_handles) =
        spawn_dreamvm_cli(&bin, &args).expect("failed to spawn dreamvm-cli");

    // Same boot margin as the eval smoke.
    std::thread::sleep(Duration::from_secs(5));
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"q().\n");
        let _ = stdin.flush();
        // Keep stdin open: a closed pipe is not what ends the process,
        // the halt is. Dropping it here would mask the bug.
        std::mem::forget(stdin);
    }

    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break Some(s);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(200));
    };

    let Some(status) = status else {
        let _ = child.kill();
        let _ = child.wait();
        for h in drain_handles {
            let _ = h.join();
        }
        let dump = String::from_utf8_lossy(&buf.lock().unwrap().clone()).into_owned();
        panic!("`q().` did not exit the process within 15s of the halt; output:\n{dump}");
    };

    for h in drain_handles {
        let _ = h.join();
    }
    let dump = String::from_utf8_lossy(&buf.lock().unwrap().clone()).into_owned();
    assert!(
        status.success(),
        "`q().` must exit 0, got {status:?}; output:\n{dump}"
    );
    // OTP ordering: `q().` evaluates to `ok` and the shell prints it via
    // its synchronous io round-trip BEFORE the VM halts (init:stop/0 is
    // asynchronous; the halt sits behind init's shutdown walk). The
    // scheduler's halt-drain gives the shell its slots, so the `ok` must
    // be in the captured output -- it was silently dropped when the halt
    // surfaced at the requesting slot's boundary.
    let saw_ok = dump.contains("ok\r\n") || dump.contains("ok\n");
    assert!(
        saw_ok,
        "`q().` must print its `ok` result before the VM halts; output:\n{dump}"
    );
}

/// Shim smoke: a bare `erl` symlink invocation (argv[0] = "erl", no flags)
/// defaults to the interactive shell, exactly like OTP's `erl`. This is
/// the shell-unless-suppressed default in `run_as_erl` taken end-to-end:
/// symlink the binary as `erl`, run it with no arguments, send `1+1.\n`,
/// expect `2`.
///
/// Skips when no working `erl` is on PATH (OTP discovery has nothing to
/// find; CI without `mise install`).
#[test]
#[ignore = "daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn erl_symlink_bare_invocation_opens_shell() {
    use std::os::unix::fs::symlink;

    let erl_present = std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|d| d.join("erl").is_file()));
    if !erl_present {
        eprintln!("skip: erl_symlink_bare_invocation requires an `erl` on PATH for OTP discovery");
        return;
    }

    let bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    let tmp = tempfile::TempDir::new().expect("create tempdir");
    let erl_path = tmp.path().join("erl");
    symlink(&bin, &erl_path).expect("create erl symlink");

    let (mut child, buf, drain_handles) =
        spawn_dreamvm_cli(&erl_path, &[]).expect("failed to spawn erl symlink");

    // Same margin as the zero-config smoke: discovery adds an `erl`
    // subprocess round-trip on top of the boot.
    std::thread::sleep(Duration::from_secs(8));
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"1+1.\n");
        let _ = stdin.flush();
    }

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut saw_two = false;
    while Instant::now() < deadline {
        {
            let guard = buf.lock().unwrap();
            if guard.windows(2).any(|w| w == b"2\r" || w == b"2\n") {
                saw_two = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    let _ = child.kill();
    let _ = child.wait();
    for h in drain_handles {
        let _ = h.join();
    }

    let final_buf = buf.lock().unwrap().clone();
    let dump = String::from_utf8_lossy(&final_buf);
    assert!(
        saw_two,
        "expected `2` from a bare `erl` symlink invocation after `1+1.\\n`; got:\n{dump}"
    );
}

// ---------------------------------------------------------------------------
// CB-0: named-boot resolver + CB-1 erlc launcher (differential against OTP)
// ---------------------------------------------------------------------------

/// CB-0 + CB-1 differential proof: `dream erlc <file>` makes the named-boot
/// resolver resolve `-boot no_dot_erlang` to `$ROOT/bin/no_dot_erlang.boot`
/// (OTP's `init.erl::get_boot/2` search), the OTP boot script runs to
/// completion on DREAM, and the consumed-OTP compiler (`erl_compile.beam`,
/// ADR 0012 -- not a reimplementation) writes a real `.beam` to disk.
///
/// ## What this asserts
///
/// 1. CB-0 -- the resolver found the named boot file and the `BootExecutor`
///    walked all 21 instructions (prim_load + kernelProcess + apply), including
///    starting `code_server` / `kernel_sup`, without wedging. This is proven by
///    the CB-1 outcome below (a `.beam` cannot be produced unless the named
///    boot resolved and ran to completion), NOT by grepping for the
///    `.boot script complete` daemon note -- `erlc` is a QUIET_LAUNCHER, so
///    that note is suppressed by default the same way OTP's `erlc` emits none.
///    Two faithful fixes made this reachable:
///      - the boot driver treats a kernelProcess returning `ignore` as a
///        benign skip (OTP `init.erl::new_kernelpid/3` matches `{_Name,ignore}`;
///        `heart:start/0` returns `ignore` when `-heart` is unset);
///      - the `erl_prim_loader` loader config is seeded
///        (`persistent_term:put(erl_prim_loader, {efile, undefined})`) the way
///        the C emulator does before `init`, so `code_server:init/3`'s
///        `erl_prim_loader:get_loader_config/0` answers instead of `badarg`.
/// 2. CB-1 -- `dream erlc` exits 0 and a `.beam` lands next to the source.
///    The compile worker (`erl_compile:compile_cmdline1/1`) does
///    `group_leader(whereis(standard_error), self())`; once the kernel IO
///    tree registers `standard_error` (logged as "kernel IO tree
///    registered") that no longer `badarg`s and the compile completes.
///
/// ## Why assert the produced `.beam`, not a trace substring
///
/// An earlier revision grepped the captured stderr for the literal
/// `erl_compile` to "prove" dispatch. That string is only present when the
/// boot emits it at a particular log level, so the test passed under
/// `cargo test --workspace` (which sets the env that surfaces it) and failed
/// in isolation -- a flaky, timing-/log-level-sensitive assertion on
/// incidental output. The deterministic contract is the *outcome*: a `.beam`
/// on disk, exit 0 -- the same shape the sibling `dream_erlc_compile.rs`
/// asserts. The compiled module is loaded under OTP `erl` to prove it is real.
#[test]
#[ignore = "daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_erlc_resolves_named_boot_and_runs_boot_script() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_erlc_resolves_named_boot_and_runs_boot_script requires \
             mise-pinned OTP 29.0.1 (run `mise install` to provision it)"
        );
        return;
    };
    // The named boot file must exist in the install layout the resolver
    // searches; if it does not, the OTP install is malformed for this test.
    assert!(
        otp_root.join("bin/no_dot_erlang.boot").is_file(),
        "OTP install at {} is missing bin/no_dot_erlang.boot",
        otp_root.display()
    );

    let bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.is_file(), "missing test binary: {}", bin.display());

    // A real .erl source fixture in a scratch dir inside the worktree.
    let scratch = tempfile::TempDir::new().unwrap();
    let src = scratch.path().join("cb_probe.erl");
    std::fs::write(
        &src,
        b"-module(cb_probe).\n-export([answer/0]).\nanswer() -> 42.\n",
    )
    .unwrap();

    let child = Command::new(&bin)
        .arg("erlc")
        .arg(&src)
        .env("DREAM_OTP_ROOT", &otp_root)
        .current_dir(scratch.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn dream erlc");

    let out = child.wait_with_output().expect("erlc did not exit");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // CB-0 + CB-1 proof: the named boot resolved, the boot script ran to the
    // end, and the compile actually ran -- proven by the OUTCOME (exit 0 and a
    // `.beam` next to the source), NOT by grepping the daemon log stream. The
    // old `.boot script complete` grep is incidental, log-level-dependent
    // output: `erlc` is a QUIET_LAUNCHER (stdout/stderr belong to the program,
    // OTP's own `erlc` prints no such line), so the note is suppressed by
    // default -- and the compile producing a loadable `.beam` already requires
    // the named boot to have resolved and run to completion.
    assert!(
        out.status.success(),
        "dream erlc exited non-zero ({:?}); got:\n{combined}",
        out.status
    );
    let beam = scratch.path().join("cb_probe.beam");
    assert!(
        beam.is_file(),
        "dream erlc did not write {}; the kernel IO tree (standard_error) \
         must be registered so erl_compile's group_leader(whereis(standard_error)) \
         does not badarg. Boot output:\n{combined}",
        beam.display()
    );

    // The produced `.beam` is a real, loadable module: run it under OTP `erl`
    // and confirm cb_probe:answer() returns 42.
    let probe = Command::new(otp_root.join("bin/erl"))
        .arg("-noshell")
        .arg("-pa")
        .arg(scratch.path())
        .arg("-eval")
        .arg("io:format(\"~p~n\", [cb_probe:answer()]), halt().")
        .output()
        .expect("spawn OTP erl to load the dream-compiled beam");
    assert!(
        probe.status.success(),
        "OTP erl failed to load the dream-compiled cb_probe.beam: stderr={}",
        String::from_utf8_lossy(&probe.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&probe.stdout).trim(),
        "42",
        "dream-compiled cb_probe:answer() did not return 42 under OTP"
    );
}
