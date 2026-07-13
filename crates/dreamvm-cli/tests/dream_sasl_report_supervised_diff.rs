//! Keystone K-B / KA-2 differential test: SASL reports + the legacy
//! `error_logger` report shapes route through the SUPERVISED logger.
//!
//! ## What this pins
//!
//! KA-1 made the supervised logger tree live on the AC-driven daemon boot
//! (`logger` / `logger_sup` / `logger_std_h` are real `kernel_sup`-rooted
//! pids). KA-2 is the activation proof: when the `sasl` application is started
//! through the daemon's `run_start_apps` path (`dreamvm daemon --start sasl`,
//! which `application:ensure_all_started(sasl)`s and brings kernel up first),
//! the SASL report family and the legacy `error_logger` reports flow through
//! that live, supervised mechanism and render OTP-faithfully.
//!
//! In OTP these reports are NOT a BIF surface: `proc_lib`'s crash report and
//! `supervisor`'s child-terminated report (and `error_logger:error_report/1`)
//! call `logger:log/3`, which the `logger` server (the supervised event
//! mechanism, `logger_sup` + `logger_handler_watcher`) routes to the default
//! `logger_std_h` handler. The handler renders the `legacy_header` shapes
//! `=CRASH REPORT==`, `=SUPERVISOR REPORT==`, `=ERROR REPORT==`. DREAM runs
//! OTP's own `proc_lib` / `supervisor` / `logger` / `logger_std_h` `.beam`
//! code, so the rendering is byte-faithful by construction; this test guards
//! the *wiring* -- that `--start sasl` on the daemon boot path activates it.
//!
//! ## The genuinely SASL-gated facet
//!
//! The report *rendering* above routes through the supervised DEFAULT handler
//! even on a plain kernel (proc_lib/supervisor reports carry
//! `domain => [otp,sasl]`, which the default handler logs). The behaviour that
//! is genuinely SASL-specific is `sasl:start/2` installing its OWN supervised
//! handler: under `-kernel logger_sasl_compatible true`,
//! `sasl:add_sasl_logger/2` (`lib/sasl/src/sasl.erl:141`) calls
//! `logger:add_handler(sasl, logger_std_h, #{... filters => [remote_gl,
//! sasl_domain] ...})`, attaching a handler to the live supervised `logger`
//! mechanism. The second assertion below proves DREAM's `--start sasl` daemon
//! path runs that attach faithfully (`sasl` is a handler id; module is
//! `logger_std_h`; the order-stable single-name filter set matches OTP). Pids,
//! formatter config maps, and the `config => #{type => _}` map are excluded --
//! the map-order landmine -- so only the order-stable filter NAMES are diffed.
//!
//! ## Why a daemon boot (not the harness / escript)
//!
//! KA-2's contract is specifically the daemon `run_start_apps` path: the
//! `sasl` app `ensure_all_started`s and its reports attach to the supervised
//! `logger` event manager brought up by the AC-driven kernel boot. The
//! `dreamvm-test-harness` does not boot that tree; an inline-`ensure_all_started`
//! escript does not exercise the daemon's app-start path. So both reference and
//! candidate boot the full VM: OTP via `erl -boot start_sasl`, DREAM via
//! `dreamvm daemon --start sasl`.
//!
//! ## Single-key reports (LANDMINE)
//!
//! Map-iteration order in report formatting is a known non-chaseable
//! divergence, so every report probe here is SINGLE-KEY: the legacy
//! `error_report` carries one tuple, and the crash/supervisor reports are
//! matched on load-bearing, order-stable lines (the report header + the crash
//! reason atom), never on a multi-key map render.
//!
//! ## Differential, not golden
//!
//! Pids, timestamps, `heap_size` / `stack_size` / `reductions` are
//! non-deterministic per VM, so we assert the structural, order-stable report
//! markers both VMs emit, not a byte diff of the whole stream.
//!
//! ## Skipped when the pinned toolchain is absent
//!
//! `mise install` provisions OTP 29.0.1 (kernel/sasl `.beam` on the code path
//! and `erlc` to compile the supervisor probe). When either is missing the
//! test prints a skip notice and returns cleanly.

use std::path::{Path, PathBuf};
use std::process::Command;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn erlc_path(otp_root: &Path) -> Option<PathBuf> {
    let erlc = otp_root.join("bin/erlc");
    erlc.is_file().then_some(erlc)
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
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

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.is_file(), "missing test binary: {}", bin.display());
    bin
}

fn tempdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!("dream-ka2-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// Compile the supervisor probe module both VMs load from `dir`.
fn compile_probe(erlc: &Path, dir: &Path) {
    let src = dir.join("ka2_sup_probe.erl");
    std::fs::write(&src, PROBE_MODULE_SRC).expect("write probe .erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&src)
        .status()
        .expect("spawn erlc for the KA-2 supervisor probe");
    assert!(status.success(), "erlc failed for ka2_sup_probe");
}

/// The supervisor probe. `go/0`:
///  1. emits a SINGLE-KEY legacy `error_logger:error_report/1`,
///  2. starts a one-for-one supervisor whose only child crashes with
///     `error(ka2_boom)` straight after `init_ack` -- producing the SASL
///     `=CRASH REPORT==` (proc_lib) + `=SUPERVISOR REPORT==` (supervisor)
///     through the supervised `logger`.
///
/// The supervisor `intensity => 0` means the first child crash also brings the
/// supervisor down, but the reports are emitted before that; the probe sleeps
/// to let them render, then prints `KA2_DONE` and halts.
const PROBE_MODULE_SRC: &str = r#"-module(ka2_sup_probe).
-behaviour(supervisor).
-export([go/0, init/1, child_start/0]).

go() ->
    error_logger:error_report([{ka2_legacy, single}]),
    timer:sleep(150),
    {ok, _Sup} = supervisor:start_link(?MODULE, sup),
    timer:sleep(500),
    io:format("KA2_DONE~n"),
    ok.

init(sup) ->
    Child = #{id => crasher,
              start => {?MODULE, child_start, []},
              restart => temporary, shutdown => 1000, type => worker},
    {ok, {#{strategy => one_for_one, intensity => 0, period => 1}, [Child]}}.

child_start() ->
    proc_lib:start_link(erlang, apply,
        [fun() -> proc_lib:init_ack({ok, self()}), error(ka2_boom) end, []]).
"#;

/// The OTP-faithful report markers a correct SASL+logger wiring must emit, in
/// terms of order-stable, single-key, non-pid lines.
struct ReportMarkers {
    /// `=ERROR REPORT==` rendered by the default handler from the legacy
    /// `error_logger:error_report/1`, carrying the single key/value tuple.
    legacy_error_report: bool,
    legacy_single_key: bool,
    /// `=CRASH REPORT==` rendered by the SASL/proc_lib path, naming the reason.
    crash_report: bool,
    crash_reason: bool,
    /// `=SUPERVISOR REPORT==` naming the child-terminated context + reason.
    supervisor_report: bool,
    supervisor_context: bool,
}

/// Scan combined VM output for the order-stable report markers. We match
/// load-bearing header + reason lines, never a multi-key map render (the
/// map-order landmine).
fn scan_markers(out: &str) -> ReportMarkers {
    ReportMarkers {
        legacy_error_report: out.contains("=ERROR REPORT===="),
        // The default handler renders a single-key list report as `    ka2_legacy: single`.
        legacy_single_key: out.contains("ka2_legacy: single"),
        crash_report: out.contains("=CRASH REPORT===="),
        crash_reason: out.contains("ka2_boom"),
        supervisor_report: out.contains("=SUPERVISOR REPORT===="),
        supervisor_context: out.contains("errorContext: child_terminated"),
    }
}

fn combine(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// KA-2: SASL + legacy error_logger reports route through the supervised
/// logger on the daemon boot path, OTP-faithfully.
#[test]
fn dream_sasl_reports_route_through_supervised_logger_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_sasl_reports_route_through_supervised_logger_like_otp requires \
             mise-pinned OTP 29.0.1 (run `mise install`)"
        );
        return;
    };
    let Some(erlc) = erlc_path(&otp_root) else {
        eprintln!("skip: KA-2 SASL report diff requires erlc from the pinned OTP install");
        return;
    };
    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !ebins.is_empty(),
        "OTP install at {} has no lib/*/ebin directories",
        otp_root.display()
    );

    let probe_dir = tempdir("probe");
    compile_probe(&erlc, &probe_dir);

    let probe_eval = "ka2_sup_probe:go(), halt().";

    // --- OTP reference: erl -boot start_sasl (starts sasl through the real
    //     boot script, which brings kernel + the supervised logger up first).
    let mut otp_cmd = Command::new(otp_root.join("bin/erl"));
    otp_cmd.arg("-boot").arg("start_sasl");
    for ebin in &ebins {
        otp_cmd.arg("-pa").arg(ebin);
    }
    let otp_out = otp_cmd
        .arg("-pa")
        .arg(&probe_dir)
        .arg("-noshell")
        .arg("-eval")
        .arg(probe_eval)
        .output()
        .expect("spawn OTP erl -boot start_sasl");
    let otp_text = combine(&otp_out);
    let otp = scan_markers(&otp_text);

    // Oracle sanity: the reference must emit every report marker, else a broken
    // OTP install would let a vacuous diff pass.
    assert!(
        otp.legacy_error_report && otp.legacy_single_key,
        "OTP oracle drifted: no single-key =ERROR REPORT== for error_logger:error_report/1\n{otp_text}"
    );
    assert!(
        otp.crash_report && otp.crash_reason,
        "OTP oracle drifted: no =CRASH REPORT== naming ka2_boom\n{otp_text}"
    );
    assert!(
        otp.supervisor_report && otp.supervisor_context,
        "OTP oracle drifted: no =SUPERVISOR REPORT== with errorContext: child_terminated\n{otp_text}"
    );

    // --- DREAM: dreamvm daemon --start sasl (run_start_apps ->
    //     ensure_all_started(sasl) brings kernel + the supervised logger up,
    //     then sasl). The trailing erl-flags carry the code path + the probe.
    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .arg("daemon")
        .arg("--start")
        .arg("sasl")
        .arg("--vm-args")
        .arg("/dev/null")
        .arg("--");
    for ebin in &ebins {
        dream_cmd.arg("-pa").arg(ebin);
    }
    let dream_out = dream_cmd
        .arg("-pa")
        .arg(&probe_dir)
        .arg("-noshell")
        .arg("-eval")
        .arg(probe_eval)
        // Keep the boot trace quiet so the report lines stand alone; errors
        // still surface on stderr.
        .env("DREAM_LOG", "error")
        .output()
        .expect("spawn dreamvm daemon --start sasl");
    let dream_text = combine(&dream_out);
    let dream = scan_markers(&dream_text);

    let _ = std::fs::remove_dir_all(&probe_dir);

    // --- Diff the load-bearing report markers --------------------------------
    assert!(
        dream.legacy_error_report && dream.legacy_single_key,
        "DREAM did not route error_logger:error_report/1 through the supervised \
         logger as a single-key =ERROR REPORT== (expected the default handler to \
         render `ka2_legacy: single`).\nDREAM output:\n{dream_text}\n---\nOTP output:\n{otp_text}"
    );
    assert!(
        dream.crash_report && dream.crash_reason,
        "DREAM did not emit the SASL =CRASH REPORT== naming ka2_boom through the \
         supervised logger (proc_lib crash report on the --start sasl daemon \
         path).\nDREAM output:\n{dream_text}\n---\nOTP output:\n{otp_text}"
    );
    assert!(
        dream.supervisor_report && dream.supervisor_context,
        "DREAM did not emit the SASL =SUPERVISOR REPORT== with errorContext: \
         child_terminated through the supervised logger.\nDREAM output:\n{dream_text}\n\
         ---\nOTP output:\n{otp_text}"
    );
}

/// Pull a `KEY=...` line value from combined VM output.
fn line_value<'a>(out: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("{key}=");
    out.lines()
        .find_map(|l| l.trim().strip_prefix(&needle))
        .map(str::trim)
}

/// KA-2 (genuinely SASL-gated facet): under `-kernel logger_sasl_compatible
/// true`, starting `sasl` on the daemon path attaches SASL's own handler to
/// the live supervised `logger` mechanism, faithfully to OTP.
///
/// This is the assertion that distinguishes "the supervised logger renders
/// otp/sasl-domain reports" (true on a plain kernel too) from "the `sasl` app
/// installed its handler on the supervised logger" -- the activation KA-2 owns.
#[test]
fn dream_sasl_start_attaches_its_handler_to_supervised_logger_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_sasl_start_attaches_its_handler_to_supervised_logger_like_otp \
             requires mise-pinned OTP 29.0.1 (run `mise install`)"
        );
        return;
    };
    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !ebins.is_empty(),
        "OTP install at {} has no lib/*/ebin directories",
        otp_root.display()
    );

    // The probe reads the supervised `sasl` handler's load-bearing, order-stable
    // observables -- handler-id membership, module, and the SORTED filter NAMES
    // (never the filter funs or the type/formatter maps -- the map-order
    // landmine). Each on its own `KEY=...` line for a robust line scan.
    let probe_eval = "\
        io:format(\"SASL_HID=~p~n\",[lists:member(sasl,logger:get_handler_ids())]), \
        {ok,C}=logger:get_handler_config(sasl), \
        io:format(\"SASL_HMOD=~p~n\",[maps:get(module,C)]), \
        io:format(\"SASL_FILTNAMES=~p~n\",[lists:sort([Id||{Id,_}<-maps:get(filters,C)])]), \
        halt().";

    // --- OTP reference: erl -boot start_sasl -kernel logger_sasl_compatible true
    let mut otp_cmd = Command::new(otp_root.join("bin/erl"));
    otp_cmd
        .arg("-boot")
        .arg("start_sasl")
        .arg("-kernel")
        .arg("logger_sasl_compatible")
        .arg("true");
    for ebin in &ebins {
        otp_cmd.arg("-pa").arg(ebin);
    }
    let otp_out = otp_cmd
        .arg("-noshell")
        .arg("-eval")
        .arg(probe_eval)
        .output()
        .expect("spawn OTP erl -boot start_sasl (logger_sasl_compatible)");
    let otp_text = combine(&otp_out);

    let otp_hid = line_value(&otp_text, "SASL_HID")
        .unwrap_or_else(|| panic!("OTP: missing SASL_HID line:\n{otp_text}"));
    let otp_hmod = line_value(&otp_text, "SASL_HMOD")
        .unwrap_or_else(|| panic!("OTP: missing SASL_HMOD line:\n{otp_text}"));
    let otp_filts = line_value(&otp_text, "SASL_FILTNAMES")
        .unwrap_or_else(|| panic!("OTP: missing SASL_FILTNAMES line:\n{otp_text}"));

    // Oracle sanity: OTP must add the sasl handler in compat mode.
    assert_eq!(
        otp_hid, "true",
        "OTP oracle drifted: sasl handler not in get_handler_ids under \
         logger_sasl_compatible=true\n{otp_text}"
    );
    assert_eq!(
        otp_hmod, "logger_std_h",
        "OTP oracle drifted: sasl handler module must be logger_std_h\n{otp_text}"
    );

    // --- DREAM: dreamvm daemon --start sasl -kernel logger_sasl_compatible true
    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .arg("daemon")
        .arg("--start")
        .arg("sasl")
        .arg("--vm-args")
        .arg("/dev/null")
        .arg("--");
    for ebin in &ebins {
        dream_cmd.arg("-pa").arg(ebin);
    }
    let dream_out = dream_cmd
        .arg("-kernel")
        .arg("logger_sasl_compatible")
        .arg("true")
        .arg("-noshell")
        .arg("-eval")
        .arg(probe_eval)
        .env("DREAM_LOG", "error")
        .output()
        .expect("spawn dreamvm daemon --start sasl (logger_sasl_compatible)");
    let dream_text = combine(&dream_out);

    let dream_hid = line_value(&dream_text, "SASL_HID").unwrap_or_else(|| {
        panic!("DREAM: missing SASL_HID line (sasl handler not queryable):\n{dream_text}")
    });
    let dream_hmod = line_value(&dream_text, "SASL_HMOD")
        .unwrap_or_else(|| panic!("DREAM: missing SASL_HMOD line:\n{dream_text}"));
    let dream_filts = line_value(&dream_text, "SASL_FILTNAMES")
        .unwrap_or_else(|| panic!("DREAM: missing SASL_FILTNAMES line:\n{dream_text}"));

    assert_eq!(
        dream_hid, otp_hid,
        "DREAM `--start sasl` did not attach the `sasl` handler to the supervised \
         logger under logger_sasl_compatible=true (get_handler_ids membership diverges).\n\
         DREAM output:\n{dream_text}\n---\nOTP output:\n{otp_text}"
    );
    assert_eq!(
        dream_hmod, otp_hmod,
        "DREAM sasl handler module diverges from OTP.\nDREAM output:\n{dream_text}\n\
         ---\nOTP output:\n{otp_text}"
    );
    assert_eq!(
        dream_filts, otp_filts,
        "DREAM sasl handler filter NAMES diverge from OTP (expected the order-stable \
         [remote_gl,sasl_domain] set sasl:add_sasl_logger/2 installs).\n\
         DREAM output:\n{dream_text}\n---\nOTP output:\n{otp_text}"
    );
}

/// A second supervisor probe that produces a CLEAN `=PROGRESS REPORT==` (no
/// crash): a permanent child that starts and stays alive. `supervisor:report_progress/2`
/// renders the full `started: [...]` field set the SASL handler must match
/// byte-for-byte (pid, id, mfargs, restart_type, significant, shutdown,
/// child_type). The child sleeps then halts the node so the test does not hang.
const PROGRESS_PROBE_SRC: &str = r#"-module(ka2_progress_probe).
-behaviour(supervisor).
-export([go/0, init/1, child_start/0]).

go() ->
    {ok, _Sup} = supervisor:start_link({local, ka2_progress_probe}, ?MODULE, sup),
    timer:sleep(300),
    io:format("KA2_PROGRESS_DONE~n"),
    halt().

init(sup) ->
    Child = #{id => steady,
              start => {?MODULE, child_start, []},
              restart => permanent, shutdown => 1000, type => worker},
    {ok, {#{strategy => one_for_one, intensity => 1, period => 5}, [Child]}}.

child_start() ->
    {ok, spawn_link(fun() -> timer:sleep(infinity) end)}.
"#;

/// Compile a named probe module into `dir`.
fn compile_module(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let path = dir.join(format!("{name}.erl"));
    std::fs::write(&path, src).expect("write probe .erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&path)
        .status()
        .unwrap_or_else(|e| panic!("spawn erlc for {name}: {e}"));
    assert!(status.success(), "erlc failed for {name}");
}

/// Mask `<num.num.num>` pids to `<PID>` so the structural progress-report
/// field set diffs without tripping on per-VM pid serials. ASCII-only scan, no
/// regex dependency.
fn mask_pids(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let mut j = i + 1;
            let mut dots = 0usize;
            let mut ok = true;
            while j < bytes.len() && bytes[j] != b'>' {
                match bytes[j] {
                    b'.' => dots += 1,
                    c if c.is_ascii_digit() => {}
                    _ => {
                        ok = false;
                        break;
                    }
                }
                j += 1;
            }
            if ok && dots == 2 && j < bytes.len() && bytes[j] == b'>' && j > i + 1 {
                out.push_str("<PID>");
                i = j + 1;
                continue;
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

/// Extract the multi-line `=PROGRESS REPORT==` block for supervisor `sup`'s
/// `started:` child report: the `supervisor: {local,SUP}` line through the line
/// that closes the `started: [...]` list (ends with `]`). Pids are masked.
/// Returns the order-stable field set the SASL handler rendered.
fn extract_started_block(text: &str, sup: &str) -> Option<String> {
    let masked = mask_pids(text);
    let lines: Vec<&str> = masked.lines().collect();
    let anchor = format!("supervisor: {{local,{sup}}}");
    for (i, line) in lines.iter().enumerate() {
        if line.trim() != anchor {
            continue;
        }
        // A progress report's anchor line is immediately followed by `started:`;
        // a supervisor (child_terminated) report is followed by `errorContext:`.
        if !lines
            .get(i + 1)
            .is_some_and(|n| n.trim_start().starts_with("started:"))
        {
            continue;
        }
        let mut block = vec![line.trim_end().to_string()];
        for next in &lines[i + 1..] {
            let t = next.trim_end();
            block.push(t.to_string());
            if t.ends_with(']') {
                return Some(block.join("\n"));
            }
        }
    }
    None
}

/// KA-2 (formatting fidelity): the `=PROGRESS REPORT==` `started:` child report
/// the SASL/supervised-logger handler renders on a supervisor child start must
/// match OTP's field set byte-for-byte (order included), not just emit the
/// header marker. This pins the "exact sasl-handler formatting across report
/// types" facet for the progress-report shape -- the richest field set
/// (pid/id/mfargs/restart_type/significant/shutdown/child_type).
///
/// Progress reports are `info`-level; the default handler logs `notice`+ unless
/// the primary level is lowered, so both VMs boot with `-kernel logger_level
/// info` to surface them (the load-bearing knob a SASL user sets to see
/// progress).
#[test]
fn dream_supervisor_progress_report_field_set_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_supervisor_progress_report_field_set_matches_otp requires \
             mise-pinned OTP 29.0.1 (run `mise install`)"
        );
        return;
    };
    let Some(erlc) = erlc_path(&otp_root) else {
        eprintln!("skip: KA-2 progress-report diff requires erlc from the pinned OTP install");
        return;
    };
    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !ebins.is_empty(),
        "OTP install at {} has no lib/*/ebin directories",
        otp_root.display()
    );

    let probe_dir = tempdir("progress");
    compile_module(&erlc, &probe_dir, "ka2_progress_probe", PROGRESS_PROBE_SRC);
    let probe_eval = "ka2_progress_probe:go().";

    // --- OTP reference: erl -boot start_sasl -kernel logger_level info -------
    let mut otp_cmd = Command::new(otp_root.join("bin/erl"));
    otp_cmd
        .arg("-boot")
        .arg("start_sasl")
        .arg("-kernel")
        .arg("logger_level")
        .arg("info");
    for ebin in &ebins {
        otp_cmd.arg("-pa").arg(ebin);
    }
    let otp_out = otp_cmd
        .arg("-pa")
        .arg(&probe_dir)
        .arg("-noshell")
        .arg("-eval")
        .arg(probe_eval)
        .output()
        .expect("spawn OTP erl -boot start_sasl (logger_level info)");
    let otp_text = combine(&otp_out);
    let otp_block = extract_started_block(&otp_text, "ka2_progress_probe").unwrap_or_else(|| {
        panic!("OTP oracle drifted: no =PROGRESS REPORT== started block for ka2_progress_probe\n{otp_text}")
    });

    // Oracle sanity: the reference block must carry the full field set, else a
    // truncated OTP render would let a vacuous diff pass.
    for field in [
        "started:",
        "{id,steady}",
        "{mfargs,{ka2_progress_probe,child_start,[]}}",
        "{restart_type,permanent}",
        "{significant,false}",
        "{shutdown,1000}",
        "{child_type,worker}]",
    ] {
        assert!(
            otp_block.contains(field),
            "OTP oracle drifted: progress block missing `{field}`\n{otp_block}"
        );
    }

    // --- DREAM: dreamvm daemon --start sasl -kernel logger_level info ----------
    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .arg("daemon")
        .arg("--start")
        .arg("sasl")
        .arg("--vm-args")
        .arg("/dev/null")
        .arg("--");
    for ebin in &ebins {
        dream_cmd.arg("-pa").arg(ebin);
    }
    let dream_out = dream_cmd
        .arg("-pa")
        .arg(&probe_dir)
        .arg("-kernel")
        .arg("logger_level")
        .arg("info")
        .arg("-noshell")
        .arg("-eval")
        .arg(probe_eval)
        // Quiet DREAM's own tracing-subscriber diagnostic mirror so the
        // OTP-faithful report stream stands alone.
        .env("DREAM_LOG", "error")
        .output()
        .expect("spawn dreamvm daemon --start sasl (logger_level info)");
    let dream_text = combine(&dream_out);
    let dream_block = extract_started_block(&dream_text, "ka2_progress_probe").unwrap_or_else(|| {
        panic!(
            "DREAM did not emit a =PROGRESS REPORT== started block for ka2_progress_probe \
             through the supervised logger.\nDREAM output:\n{dream_text}\n---\nOTP output:\n{otp_text}"
        )
    });

    let _ = std::fs::remove_dir_all(&probe_dir);

    assert_eq!(
        dream_block, otp_block,
        "DREAM's =PROGRESS REPORT== `started:` field set diverges from OTP \
         (byte-faithful field set + order).\nDREAM block:\n{dream_block}\n---\nOTP block:\n{otp_block}"
    );
}
