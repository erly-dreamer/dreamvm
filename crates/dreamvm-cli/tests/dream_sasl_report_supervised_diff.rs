//! Differential coverage for SASL and legacy `error_logger` reports.
//!
//! `dreamvm daemon --start sasl` starts the kernel logger before SASL. OTP's
//! `proc_lib`, `supervisor`, and `error_logger` code then sends reports through
//! that supervised logger to `logger_std_h`. These tests compare DREAM with the
//! pinned OTP runtime at three boundaries:
//!
//! - legacy error, process crash, and supervisor report markers;
//! - the SASL handler installed by `logger_sasl_compatible`; and
//! - the complete `started` field set in a supervisor progress report.
//!
//! The first comparison uses stable headers and reason lines rather than the
//! complete output because pids, timestamps, heap sizes, stack sizes, and
//! reduction counts differ between runs. The probes also avoid multi-key map
//! rendering, whose iteration order is not stable enough for this assertion.
//!
//! Handler installation is separate from report rendering. A plain kernel's
//! default handler can render reports in the `[otp, sasl]` domain. With
//! `-kernel logger_sasl_compatible true`, `sasl:start/2` additionally calls
//! `sasl:add_sasl_logger/2` and registers a `logger_std_h` handler named
//! `sasl`. The handler comparison checks its id, module, and sorted filter
//! names while excluding functions and configuration maps.
//!
//! The full daemon boot matters: the test harness and an inline
//! `ensure_all_started` call do not exercise the CLI's application-start path.
//! The reference uses `erl -boot start_sasl`; DREAM uses
//! `dreamvm daemon --start sasl`. Run `mise install` to provide the pinned OTP
//! runtime and `erlc` used by the probes.

mod support;

use support::TempDir;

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

fn tempdir(tag: &str) -> TempDir {
    support::tempdir(&format!("ka2-{tag}"))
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
        .expect("spawn erlc for the supervisor report probe");
    assert!(status.success(), "erlc failed for ka2_sup_probe");
}

/// The supervisor probe. `go/0`:
///  1. emits a single-key legacy `error_logger:error_report/1`,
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

/// Stable report markers emitted by the SASL and logger path.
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

/// Scan combined VM output for order-stable header and reason lines.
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

/// SASL and legacy reports use the same supervised logger path as OTP.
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
        eprintln!("skip: SASL report differential requires erlc from the pinned OTP install");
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

    // OTP starts SASL through the boot script, after the kernel logger.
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

    // DREAM follows the CLI application-start path. The trailing Erlang flags
    // add the OTP code path and the compiled probe.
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

    // Compare stable report markers rather than nondeterministic full output.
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

/// Compatibility mode installs the same supervised SASL handler as OTP.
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

    // Compare stable handler properties. Functions and configuration maps are
    // deliberately excluded, and filter names are sorted before printing.
    let probe_eval = "\
        io:format(\"SASL_HID=~p~n\",[lists:member(sasl,logger:get_handler_ids())]), \
        {ok,C}=logger:get_handler_config(sasl), \
        io:format(\"SASL_HMOD=~p~n\",[maps:get(module,C)]), \
        io:format(\"SASL_FILTNAMES=~p~n\",[lists:sort([Id||{Id,_}<-maps:get(filters,C)])]), \
        halt().";

    // OTP reference.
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

    // DREAM candidate.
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

/// A supervisor probe that produces a progress report without crashing.
///
/// `supervisor:report_progress/2` renders the complete `started: [...]` field
/// set. The child sleeps and then halts the node so the test cannot wait
/// indefinitely.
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

/// A supervisor progress report matches OTP's complete ordered field set.
///
/// Progress reports are `info`-level; the default handler logs `notice`+ unless
/// the primary level is lowered, so both VMs boot with `-kernel logger_level
/// info` to surface them.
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
        eprintln!("skip: progress-report differential requires erlc from the pinned OTP install");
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

    // OTP reference.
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

    // DREAM candidate.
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
        // Keep DREAM's diagnostic mirror out of the report stream.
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

    assert_eq!(
        dream_block, otp_block,
        "DREAM's =PROGRESS REPORT== `started:` field set diverges from OTP \
         (field set or order).\nDREAM block:\n{dream_block}\n---\nOTP block:\n{otp_block}"
    );
}
