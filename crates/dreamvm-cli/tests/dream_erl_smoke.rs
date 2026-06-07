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
//! ## Why still `#[ignore]`
//!
//! After the dispatch fix, `user_drv:init/1` reaches `prim_tty:init/1`
//! which calls `re:compile(?ANSI_REGEXP, [unicode])` on the OTP-side
//! ANSI escape regex. DREAM's `re:compile` is backed by Rust's
//! `regex` crate (RE2-syntax) and OTP's regex is PCRE2 syntax with
//! `[[\\]()#;?]*` -- a literal-`[`-inside-class form that RE2 rejects
//! as "unclosed character class". The badmatch propagates out of
//! `prim_tty:init/1` (NOT as `error:enotsup`, so user_drv's catch arm
//! does not handle it) and the boot crashes the same way.
//!
//! This is a separate gap (`re:compile` PCRE-vs-RE2 syntax coverage)
//! and out of scope for the proc_lib-dispatch fix.
//!
//! ## Drop the `#[ignore]` when
//!
//! `re:compile/2` accepts the OTP ANSI escape regex (`?ANSI_REGEXP` in
//! `lib/kernel/src/prim_tty.erl` line 146) and `prim_tty:init/1` runs
//! to completion under DREAM. Re-run this test; it should print `2`
//! within 15 seconds.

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

/// Spawn `dreamvm-cli` with the supplied args and return its `Child` plus a
/// joined-output reader thread handle. The reader thread continuously drains
/// the child's stdout into a shared `Vec<u8>` so the test can poll on the
/// buffer without deadlocking the child on a full pipe.
fn spawn_dreamvm_cli(
    binary: &std::path::Path,
    args: &[std::ffi::OsString],
) -> std::io::Result<(
    std::process::Child,
    std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
)> {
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
    for mut stream in [
        Box::new(stdout) as Box<dyn std::io::Read + Send>,
        Box::new(stderr) as Box<dyn std::io::Read + Send>,
    ] {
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
        });
    }
    Ok((child, buf))
}

/// Smoke test: drive `dream erl` (via `daemon --shell --start kernel`),
/// write `1+1.\n` to stdin, and assert `2` appears on the combined
/// stdout/stderr stream.
#[test]
#[ignore = "prim_tty:init/1: re:compile/2 rejects OTP ANSI regex (PCRE vs RE2 syntax); see file docs"]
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

    let (mut child, buf) = spawn_dreamvm_cli(&bin, &args).expect("failed to spawn dreamvm-cli");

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

    let final_buf = buf.lock().unwrap().clone();
    let dump = String::from_utf8_lossy(&final_buf);
    assert!(
        saw_two,
        "expected `2` in `dream erl` output after sending `1+1.\\n`; got:\n{dump}"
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
    let (mut child, buf) = spawn_dreamvm_cli(&bin, &args).expect("failed to spawn dreamvm-cli erl");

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

    let final_buf = buf.lock().unwrap().clone();
    let dump = String::from_utf8_lossy(&final_buf);
    assert!(saw_banner, "expected DREAM banner on boot; got:\n{dump}");
}
