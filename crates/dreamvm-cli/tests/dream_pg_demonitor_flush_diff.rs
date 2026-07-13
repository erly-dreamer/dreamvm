//! Differential test for `pg:demonitor/2`'s self-mailbox flush, driving the real
//! bytecode dispatch path in `dreamvm escript` and byte-comparing against OTP
//! 29.0.1.
//!
//! OTP `pg:demonitor(Scope, Ref)` unsubscribes the caller, then runs `flush/1`
//! (`lib/kernel/src/pg.erl:672`):
//!
//! ```erlang
//! flush(Ref) ->
//!     receive
//!         {Ref, Verb, _Group, _Pids} when Verb =:= join; Verb =:= leave ->
//!             flush(Ref)
//!     after 0 ->
//!         ok
//!     end.
//! ```
//!
//! So any `{Ref, join|leave, _, _}` membership notification already queued in the
//! caller's mailbox is removed by `demonitor`, while unrelated messages stay put.
//!
//! ## Why this lives at the `dreamvm escript` (bytecode) level
//!
//! DREAM runs OTP's real `pg.beam` as bytecode in the live VM: `pg:demonitor/2`
//! is *not* a native host BIF on the live dispatch path (the
//! `dreamvm-bif-pg::host_dispatch::PgHostBifDispatch` surface is not wired into
//! the scheduler), so the flush is performed natively by the bytecode `flush/1`
//! `receive ... after 0` loop via `loop_rec`. This test pins that behaviour so
//! that the future "pg per-scope host isolation -- cross-node multi-scope
//! routing" work -- which *would* wire `pg:demonitor/2` as a native host BIF and
//! could drop the flush leg -- cannot regress it silently. Should that wiring
//! land, this differential goes red unless the host-BIF path restores the flush
//! (the self-mailbox sweep primitive + `flush_mailbox_matching`, as the inet
//! `controlling_process/2` leg already does).
//!
//! The flush is driven deterministically: the caller queues a synthetic
//! `{Ref, join, ...}` and `{Ref, leave, ...}` (the predicate matches by `Ref`
//! identity + the `join`/`leave` verb, not by a live membership change) plus an
//! unrelated message that must stay put. No cross-node timing is involved, so the
//! comparison is exact on any box.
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

/// Probe exercising the `pg:demonitor/2` self-mailbox flush.
///
/// Start a local pg scope, monitor it (yielding a real `Ref`), queue two
/// membership notifications under that `Ref` (`join` + `leave`) plus an unrelated
/// message, then `demonitor` and assert:
///   - `ref_is_reference` -- `monitor_scope` returned a real reference;
///   - `join_after_demonitor` / `leave_after_demonitor` -- the queued
///     `{Ref, join|leave, _, _}` were flushed (`flushed`, not `still_here`);
///   - `unrelated` -- the unrelated message stayed put (`{kept, keep_me}`);
///   - `demonitor_ret` -- `demonitor/2` returned `ok` (OTP 29 idempotent shape).
const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, _} = pg:start_link(test_scope),
    {Ref, _Members} = pg:monitor_scope(test_scope),
    io:format("ref_is_reference=~p~n", [is_reference(Ref)]),

    %% Queue membership notifications under this Ref (as the scope server would),
    %% plus an unrelated message that must survive the flush.
    self() ! {Ref, join, group_a, [self()]},
    self() ! {Ref, leave, group_b, [self()]},
    self() ! {unrelated, keep_me},

    DemonRet = pg:demonitor(test_scope, Ref),
    io:format("demonitor_ret=~p~n", [DemonRet]),

    AfterJoin = receive {Ref, join, _, _} -> still_here after 0 -> flushed end,
    io:format("join_after_demonitor=~p~n", [AfterJoin]),
    AfterLeave = receive {Ref, leave, _, _} -> still_here after 0 -> flushed end,
    io:format("leave_after_demonitor=~p~n", [AfterLeave]),
    Kept = receive {unrelated, K} -> {kept, K} after 0 -> not_kept end,
    io:format("unrelated=~p~n", [Kept]),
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

/// Run `script` under both OTP `escript` and `dreamvm escript`, returning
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
        .expect("spawn dreamvm escript");
    (
        String::from_utf8_lossy(&otp_out.stdout).into_owned(),
        String::from_utf8_lossy(&dream_out.stdout).into_owned(),
    )
}

/// `pg:demonitor/2` must match OTP 29.0.1 byte-for-byte: a real `Ref` from
/// `monitor_scope`, an `ok` return, both queued `{Ref, join|leave, _, _}`
/// membership notifications flushed from the caller's mailbox, and the unrelated
/// message left in place.
///
/// If a future "cross-node multi-scope routing" change wires `pg:demonitor/2`
/// as a native host BIF without restoring the flush leg, DREAM would print
/// `join_after_demonitor=still_here` where OTP prints `flushed` -- this test
/// catches that regression.
#[test]
fn pg_demonitor_flush_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: pg_demonitor_flush_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let script = write_probe("pg-demonitor-flush", PROBE);
    let (otp_stdout, dream_stdout) = run_both(&otp_root, &script);
    let _ = std::fs::remove_file(&script);

    let labels = [
        "ref_is_reference",
        "demonitor_ret",
        "join_after_demonitor",
        "leave_after_demonitor",
        "unrelated",
    ];

    // Sanity: pin the OTP 29.0.1 baseline so a future OTP change is loud.
    let expected = [
        ("ref_is_reference", "ref_is_reference=true"),
        ("demonitor_ret", "demonitor_ret=ok"),
        ("join_after_demonitor", "join_after_demonitor=flushed"),
        ("leave_after_demonitor", "leave_after_demonitor=flushed"),
        ("unrelated", "unrelated={kept,keep_me}"),
    ];
    for (label, want) in expected {
        assert_eq!(
            result_line(&otp_stdout, label),
            Some(want),
            "sanity: OTP 29.0.1 pg:demonitor/2 flush baseline changed for {label}:\n{otp_stdout}"
        );
    }

    for label in labels {
        let otp_line = result_line(&otp_stdout, label)
            .unwrap_or_else(|| panic!("OTP did not emit {label}:\n{otp_stdout}"));
        let dream_line = result_line(&dream_stdout, label)
            .unwrap_or_else(|| panic!("DREAM did not emit {label}:\n{dream_stdout}"));
        assert_eq!(
            dream_line, otp_line,
            "pg:demonitor/2 diverged from OTP 29.0.1 for {label}:\n  \
             dream={dream_line}\n  otp={otp_line}\n\
             (demonitor flushes queued {{Ref, join|leave, _, _}} notifications from \
              the caller's mailbox via pg:flush/1 while unrelated messages stay put)"
        );
    }
}
