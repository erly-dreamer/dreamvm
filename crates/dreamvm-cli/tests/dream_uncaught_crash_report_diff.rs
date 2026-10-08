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

mod support;

use support::TempDir;

use std::path::{Path, PathBuf};
use std::process::Command;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5");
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
        .expect("spawn dreamvm escript");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn tempdir() -> TempDir {
    support::tempdir("crashreport-test")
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
            "skip: dream_plain_spawn_error_emits_crash_report_like_otp requires mise OTP 29.0.5"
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
            "skip: dream_uncaught_throw_propagates_as_nocatch_like_otp requires mise OTP 29.0.5"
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
        "OTP 29.0.5 oracle drifted: uncaught throw must propagate as \
         error:{{nocatch, V}}\nOTP output:\n{otp}"
    );
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM did not promote an uncaught throw to error:{{nocatch, V}} on the \
         exit-signal / monitor-DOWN propagation path.\nDREAM output:\n{dream}\n---\n\
         OTP output:\n{otp}"
    );
}

/// The emulator builds its own log event and enqueues it into the system
/// logger's mailbox; it does not call any Erlang logging API. This test reads
/// that event at the boundary by claiming the system-logger role
/// (`erlang:system_flag(system_logger, self())`, exactly what `logger_proxy`
/// does in its `init/1`) and comparing the raw 5-tuple against OTP's.
///
/// The rendered `=ERROR REPORT====` above cannot catch this class of defect:
/// DREAM used to reach an identical rendering by spawning a helper that called
/// `error_logger:error_msg/2`, which produced a correctly formatted report
/// whose metadata named the HELPER process, carried
/// `report_cb => fun error_logger:_/_`, and omitted `emulator => true`. Every
/// consumer that routes on the metadata rather than the text -- `logger_proxy`
/// first among them -- saw an `error_logger` report where an emulator event
/// belonged.
///
/// Pinned: the tag and level, that `pid` is the DYING process and `gl` its
/// group leader, the `error_logger` sub-map, the exact metadata key set (so a
/// stray key such as `report_cb` fails), and the un-aliased argument count.
///
/// OTP source: `utils.c::do_send_logger_message`;
/// `erl_trace.c::erts_queue_error_logger_message`.
#[test]
fn dream_emulator_log_event_shape_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_emulator_log_event_shape_matches_otp requires mise OTP 29.0.5");
        return;
    };
    let dir = tempdir();
    let script = dir.join("emulator_event.escript");
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20   Prev = erlang:system_flag(system_logger, self()),\n\
         \x20   io:format(\"RES:prev_is_pid=~p~n\", [is_pid(Prev)]),\n\
         \x20   Pid = spawn(fun() -> error(sweep_meta_boom) end),\n\
         \x20   receive\n\
         \x20       {log, Level, Format, [_, {sweep_meta_boom, _}] = Args, Meta} ->\n\
         \x20           io:format(\"RES:level=~p~n\", [Level]),\n\
         \x20           io:format(\"RES:pid_is_dead_proc=~p~n\",\n\
         \x20                     [maps:get(pid, Meta, missing) =:= Pid]),\n\
         \x20           io:format(\"RES:gl_is_group_leader=~p~n\",\n\
         \x20                     [maps:get(gl, Meta, missing) =:= group_leader()]),\n\
         \x20           io:format(\"RES:error_logger=~p~n\",\n\
         \x20                     [lists:sort(maps:to_list(maps:get(error_logger, Meta, missing)))]),\n\
         \x20           io:format(\"RES:time_is_integer=~p~n\",\n\
         \x20                     [is_integer(maps:get(time, Meta, missing))]),\n\
         \x20           io:format(\"RES:meta_keys=~p~n\", [lists:sort(maps:keys(Meta))]),\n\
         \x20           io:format(\"RES:format_is_list=~p~n\", [is_list(Format)]),\n\
         \x20           io:format(\"RES:args_len=~p~n\", [length(Args)])\n\
         \x20   after 3000 -> io:format(\"RES:timeout~n\")\n\
         \x20   end,\n\
         \x20   _ = erlang:system_flag(system_logger, Prev),\n\
         \x20   halt(0).\n",
    )
    .expect("write emulator_event escript");

    // Plain ~p uses undefined map order (io_lib_format.erl defaults
    // maps_order to undefined; io_lib_pretty uses maps:iterator/2). Sort only
    // the nested map projection, preserving its exact keys and values.
    let result_lines = |out: &str| -> Vec<String> {
        out.lines()
            .filter(|l| l.starts_with("RES:"))
            .map(str::to_string)
            .collect()
    };

    let otp = run_otp_escript(&otp_root, &script);
    let dream = run_dream_escript(&otp_root, &script);
    let otp_lines = result_lines(&otp);
    let dream_lines = result_lines(&dream);

    // Oracle sanity: pin what OTP itself reports, so a toolchain bump that
    // changes the emulator event shape fails here rather than silently
    // re-teaching DREAM the wrong shape.
    assert_eq!(
        otp_lines,
        vec![
            "RES:prev_is_pid=true".to_string(),
            "RES:level=error".to_string(),
            "RES:pid_is_dead_proc=true".to_string(),
            "RES:gl_is_group_leader=true".to_string(),
            "RES:error_logger=[{emulator,true},{tag,error}]".to_string(),
            "RES:time_is_integer=true".to_string(),
            "RES:meta_keys=[error_logger,gl,pid,time]".to_string(),
            "RES:format_is_list=true".to_string(),
            "RES:args_len=2".to_string(),
        ],
        "OTP 29.0.5 oracle drifted on the emulator log event\nOTP output:\n{otp}"
    );
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM's emulator-generated log event does not match OTP's. The event must be \
         built by the emulator and enqueued into the system logger's mailbox, naming the \
         dying process in `pid` and its group leader in `gl` -- not routed through \
         `error_logger:error_msg/2` on a helper process.\nDREAM output:\n{dream}\n---\n\
         OTP output:\n{otp}"
    );
}

/// OTP has no `error_logger` system flag; the similarly named max-heap option
/// and emulator report metadata do not create one.
#[test]
fn dream_removed_error_logger_flag_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: error_logger flag differential requires mise OTP 29.0.5");
        return;
    };
    let dir = tempdir();
    let script = dir.join("error_logger_flag.escript");
    std::fs::write(
        &script,
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20   try erlang:system_flag(error_logger, false) of\n\
         \x20       Value -> io:format(\"RES:value=~p~n\", [Value])\n\
         \x20   catch error:badarg:Stack ->\n\
         \x20       {_, _, _, Extra} = hd(Stack),\n\
         \x20       Info = proplists:get_value(error_info, Extra),\n\
         \x20       io:format(\"RES:cause=~p~n\", [maps:get(cause, Info)])\n\
         \x20   end.\n",
    )
    .expect("write error_logger flag probe");

    let result = |output: &str| {
        output
            .lines()
            .find(|line| line.starts_with("RES:"))
            .map(str::to_string)
    };
    let otp = run_otp_escript(&otp_root, &script);
    let dream = run_dream_escript(&otp_root, &script);
    assert_eq!(result(&otp).as_deref(), Some("RES:cause=badopt"));
    assert_eq!(result(&dream), result(&otp), "DREAM output: {dream}");
}
