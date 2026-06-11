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

/// Companion probe (always runs): boot `dream erl` for a few seconds and
/// assert the DREAM banner reaches stdout. Catches a regression where the
/// boot never gets as far as the daemon banner write, before the user_drv
/// path even matters.
#[test]
fn dream_erl_prints_dream_banner_on_boot() {
    let bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.is_file(), "binary missing: {}", bin.display());

    let args: Vec<std::ffi::OsString> = vec!["erl".into()];
    let (mut child, buf, drain_handles) =
        spawn_dreamvm_cli(&bin, &args).expect("failed to spawn dreamvm-cli erl");

    let deadline = Instant::now() + Duration::from_secs(5);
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

/// Zero-config smoke: `dream erl` with NO arguments discovers an OTP
/// installation (via the `erl` on PATH), auto-starts kernel, and gives
/// a working REPL. This is the Phase 3 DoD from the design doc taken
/// literally: the user types `dream erl` and gets a shell.
///
/// Skips when no working `erl` is on PATH (the discovery substrate has
/// nothing to find; CI without `mise install`).
#[test]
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
