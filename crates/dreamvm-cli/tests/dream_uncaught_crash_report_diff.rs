//! Differential test for the emulator-level uncaught-error crash report.
//!
//! When a plain `spawn`ed process dies with an *uncaught error-class*
//! exception, the C BEAM emulator emits an `=ERROR REPORT====` to the dying
//! process's group leader:
//!
//! ```text
//! =ERROR REPORT==== <ts> ===
//! Error in process <Pid> with exit value:
//! {Reason, Stack}
//! ```
//!
//! This is `beam_common.c::terminate_proc`: when the primary exception flag
//! `EXF_LOG` is set (i.e. the `error` class -- which includes a `throw` that
//! escaped all catch frames, promoted to `error:{nocatch, V}`), the emulator
//! calls `erts_send_error_term_to_logger(group_leader, ...)` with the format
//! `"Error in process ~p with exit value:~n~p~n"` and args `[Pid, Reason]`.
//!
//! The `exit`-class family (`exit(Reason)`, including `exit(normal)`) does NOT
//! carry `EXF_LOG`, so it emits no report.
//!
//! DREAM's Erlang `logger` / `error_logger` path already renders an identical
//! `=ERROR REPORT====` (proven by `dream_logger_*` tests); the gap this test
//! guards is the emulator-side *trigger*: the scheduler must route an uncaught
//! error-class exit through the logger, matching OTP. A regression (no trigger)
//! makes DREAM's stdout drop the report entirely, reding the structural diff.
//!
//! Differential, not golden: we assert DREAM emits the same structural report
//! lines OTP does (timestamp + pid are non-deterministic, so we match the
//! load-bearing `Error in process ... with exit value` line, the reason shape,
//! and the absence of a report for the `exit`-class cases).

use std::path::{Path, PathBuf};
use std::process::Command;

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

fn run_otp_escript(otp_root: &Path, script: &Path) -> String {
    let out = Command::new(otp_bin(otp_root, "escript"))
        .arg(script)
        .output()
        .expect("spawn OTP escript");
    // The crash report rides the group leader's standard_io == stdout in the
    // escript noshell handler; combine both streams to be robust.
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn run_dream_escript(otp_root: &Path, script: &Path) -> String {
    let out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dream escript");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn tempdir() -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-crashreport-test-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// Whether the output carries an emulator crash report ("Error in process ...
/// with exit value") whose body names the given reason marker. We scan the
/// joined output (the report term spills across lines) rather than a single
/// line, and require BOTH the emulator header and the reason marker so an
/// unrelated boot-time crash report cannot be mistaken for this one.
///
/// Robust against the unrelated `socket_registry` boot-time crash report (a
/// separate, pre-existing boot bug, filed in the backlog) that DREAM emits on
/// every escript: that report names `socket_registry` / `register`, never the
/// `sweep_*` markers, so reason-tagged matching ignores it.
fn has_crash_report_for(out: &str, reason_marker: &str) -> bool {
    out.contains("Error in process")
        && out.contains("with exit value")
        && out.contains(reason_marker)
}

/// A plain `spawn` that dies with `error/1` must emit the emulator crash report
/// ("Error in process <Pid> with exit value: {Reason, Stack}"), matching OTP.
/// An uncaught `throw` must emit one too (promoted to `error:{nocatch, V}`).
/// The `exit`-class spawn must emit none.
#[test]
fn dream_plain_spawn_error_emits_crash_report_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_plain_spawn_error_emits_crash_report_like_otp requires mise OTP 29.0.1"
        );
        return;
    };
    let dir = tempdir();
    let script = dir.join("crash.escript");
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20   spawn(fun() -> error(sweep_boom) end),\n\
         \x20   timer:sleep(300),\n\
         \x20   spawn(fun() -> throw(sweep_thrown) end),\n\
         \x20   timer:sleep(300),\n\
         \x20   spawn(fun() -> exit(sweep_quietexit) end),\n\
         \x20   timer:sleep(300),\n\
         \x20   io:format(\"done~n\"),\n\
         \x20   halt(0).\n",
    )
    .expect("write crash escript");

    let otp = run_otp_escript(&otp_root, &script);
    let dream = run_dream_escript(&otp_root, &script);

    // Oracle sanity: OTP reports the error-class and throw-class spawns, and
    // stays quiet for the exit-class spawn.
    assert!(
        has_crash_report_for(&otp, "sweep_boom"),
        "OTP oracle drifted: no crash report for error/1 spawn\nOTP output:\n{otp}"
    );
    assert!(
        has_crash_report_for(&otp, "sweep_thrown"),
        "OTP oracle drifted: no crash report for uncaught throw\nOTP output:\n{otp}"
    );
    assert!(
        otp.contains("{nocatch,sweep_thrown}"),
        "OTP oracle: an uncaught throw reports as error:{{nocatch, V}}\nOTP output:\n{otp}"
    );
    assert!(
        !otp.contains("sweep_quietexit"),
        "OTP oracle: exit-class spawn must not report (its reason must not appear)\n\
         OTP output:\n{otp}"
    );

    // DREAM must match each contract.
    assert!(
        has_crash_report_for(&dream, "sweep_boom"),
        "DREAM did not emit the emulator crash report for an uncaught error-class \
         spawn (expected 'Error in process ... with exit value' naming sweep_boom).\n\
         DREAM output:\n{dream}\n---\nOTP output:\n{otp}"
    );
    assert!(
        has_crash_report_for(&dream, "sweep_thrown") && dream.contains("{nocatch,sweep_thrown}"),
        "DREAM did not promote an uncaught throw to error:{{nocatch, V}} and emit the \
         crash report (expected 'Error in process ... {{nocatch,sweep_thrown}}').\n\
         DREAM output:\n{dream}\n---\nOTP output:\n{otp}"
    );
    assert!(
        !dream.contains("sweep_quietexit"),
        "DREAM emitted a crash report for an exit-class spawn (it must stay quiet -- \
         only the error/throw classes carry the EXF_LOG flag).\nDREAM output:\n{dream}"
    );
}

/// An uncaught `throw` that escapes all catch frames propagates to linked /
/// monitoring processes as `error:{nocatch, V}` -- the exit reason a
/// `trap_exit` parent sees in `{'EXIT', Pid, Reason}` and a monitor sees in
/// `{'DOWN', Ref, process, Pid, Reason}` is `{{nocatch, V}, Stack}`, NOT the
/// bare thrown value.
///
/// This is the BEAM boundary promotion (`beam_common.c:512-515`): a throw with
/// no enclosing catch becomes `error:{nocatch, V}` with `EXF_LOG`. DREAM used
/// to propagate the bare `V` (e.g. `boom` instead of `{nocatch, boom}`), a real
/// crash-propagation divergence on the process-fan-out surface. Differential
/// against OTP's own escript: we pin only the load-bearing `nocatch` shape, the
/// reason tuple being the contract a supervisor / pmap collector matches on.
#[test]
fn dream_uncaught_throw_propagates_as_nocatch_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_uncaught_throw_propagates_as_nocatch_like_otp requires mise OTP 29.0.1"
        );
        return;
    };
    let dir = tempdir();
    let script = dir.join("throw_reason.escript");
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20   process_flag(trap_exit, true),\n\
         \x20   spawn_link(fun() -> throw(linkboom) end),\n\
         \x20   receive {'EXIT', _, R} -> io:format(\"RES:exit=~p~n\", [R])\n\
         \x20   after 1000 -> io:format(\"RES:exit=timeout~n\") end,\n\
         \x20   {_, Ref} = spawn_monitor(fun() -> throw(monboom) end),\n\
         \x20   receive {'DOWN', Ref, process, _, R2} -> io:format(\"RES:down=~p~n\", [R2])\n\
         \x20   after 1000 -> io:format(\"RES:down=timeout~n\") end,\n\
         \x20   halt(0).\n",
    )
    .expect("write throw_reason escript");

    let result_lines = |out: &str| -> Vec<String> {
        out.lines()
            .filter(|l| l.starts_with("RES:"))
            // Normalise away the stacktrace tail (file/line vary per VM); pin
            // only the reason head up to the first comma after the nocatch tuple.
            .map(|l| {
                // Keep the `RES:key={{nocatch,V}` prefix -- enough to assert the
                // promotion shape without the non-deterministic stack frames.
                match l.find("{{nocatch,") {
                    Some(i) => {
                        let after = &l[i + "{{nocatch,".len()..];
                        let v = after.split([',', '}']).next().unwrap_or("");
                        let key = l.split('=').next().unwrap_or("");
                        format!("{key}=nocatch:{v}")
                    }
                    None => l.to_string(),
                }
            })
            .collect()
    };

    let otp = run_otp_escript(&otp_root, &script);
    let dream = run_dream_escript(&otp_root, &script);
    let otp_lines = result_lines(&otp);
    let dream_lines = result_lines(&dream);

    assert_eq!(
        otp_lines,
        vec![
            "RES:exit=nocatch:linkboom".to_string(),
            "RES:down=nocatch:monboom".to_string(),
        ],
        "OTP 29.0.1 oracle drifted: uncaught throw must propagate as \
         error:{{nocatch, V}}\nOTP output:\n{otp}"
    );
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM did not promote an uncaught throw to error:{{nocatch, V}} on the \
         exit-signal / monitor-DOWN propagation path.\nDREAM output:\n{dream}\n---\n\
         OTP output:\n{otp}"
    );
}
