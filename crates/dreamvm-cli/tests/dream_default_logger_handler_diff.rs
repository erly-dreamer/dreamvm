//! Differential test (ADR 0008): DREAM boots OTP's native `default`
//! `logger_std_h` handler, byte-faithfully to OTP 29.0.1.
//!
//! ## Background -- the restored default handler
//!
//! DREAM previously suppressed the OTP default handler: the logger preamble
//! (`dreamvm_logging::make_logger_preamble`) seeded the OTP-documented disable
//! marker `{{env, kernel, logger}, [{handler, default, undefined}]}` into
//! `ac_tab`, so when `application:ensure_all_started(kernel)` ran
//! `kernel:start/2 -> logger:add_handlers(kernel)` (kernel.erl:42), the default
//! handler was skipped. `logger:get_handler_ids/0` then reported
//! `[dream_ring_buffer]` where OTP reports `[default]`.
//!
//! That suppression was removed. With no disable marker, `kernel:start/2`'s
//! `logger:internal_init_logger/0 -> init_default_config/2` (logger.erl:1825)
//! synthesises the `{handler, default, logger_std_h, _}` env and
//! `logger:add_handlers(kernel)` boots the native handler. `logger_sup` (the
//! supervision `logger_std_h` needs) is a `kernel_sup` child (kernel.erl:163),
//! which DREAM's AC-driven kernel boot already brings up. DREAM's own
//! `dream_ring_buffer` handler stays as an *additive* co-handler.
//!
//! ## What this proves
//!
//! Boot a fresh node on DREAM (`dreamvm daemon --start kernel`) and on the
//! mise-pinned OTP 29.0.1 `erl`, with NO user `sys.config`, then capture and
//! diff the load-bearing logger observables:
//!
//! 1. `logger:get_handler_ids/0` -- `default` is a member on BOTH. DREAM
//!    additionally carries `dream_ring_buffer` (a documented additive
//!    extension), so the assertion is membership of `default`, not equality of
//!    the full set.
//! 2. `logger:get_handler_config(default)` load-bearing keys --
//!    `module => logger_std_h`, `level`, `formatter => {logger_formatter, _}`,
//!    `config.type`, and the filter id set. Pids and runtime-variable fields
//!    are excluded.
//! 3. A `update_handler_config(default, level, debug)` round-trip yields the
//!    same observable (`level => debug`) on both VMs.
//!
//! The default handler is byte-faithful by construction: it IS OTP's
//! `logger_std_h` / `logger.beam` code running on DREAM.
//!
//! ## Why a full daemon boot, not the harness
//!
//! The default handler needs the live `logger_sup` tree, which only the full
//! `application_controller` + `kernel_sup` boot brings up. The
//! `dreamvm-test-harness` (used by `dreamvm-logging`'s unit tests) loads
//! fixtures but does not boot that tree, so the lifecycle assertion lives here,
//! at the CLI tier, where `dreamvm daemon --start kernel` runs the real boot.
//!
//! ## Skipped when the pinned toolchain is absent
//!
//! `mise install` provisions OTP 29.0.1; when it is absent the test prints a
//! skip notice and returns cleanly so CI without `mise install` does not fail.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root, or `None` when not installed.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

/// Enumerate every `lib/*/ebin` directory under the OTP install.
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

/// The `-eval` expression both VMs run. Each observable is printed on its own
/// `KEY=...` line so the test can extract them with a line scan that is robust
/// to interleaved boot/log output (the default handler itself renders to
/// stdout, so the capture is intentionally line-keyed, not whole-stream).
///
/// The probe asserts membership of `default` (DREAM additionally has
/// `dream_ring_buffer`), reads the load-bearing config keys, and does the
/// `level` round-trip.
const PROBE_EVAL: &str = "\
io:format(\"HID_DEFAULT=~p~n\",[lists:member(default,logger:get_handler_ids())]), \
{ok,C}=logger:get_handler_config(default), \
io:format(\"HMOD=~p~n\",[maps:get(module,C)]), \
io:format(\"HLVL=~p~n\",[maps:get(level,C)]), \
io:format(\"HFMT=~p~n\",[element(1,maps:get(formatter,C))]), \
io:format(\"HTYPE=~p~n\",[maps:get(type,maps:get(config,C))]), \
io:format(\"HFILT=~p~n\",[lists:sort([Id||{Id,_}<-maps:get(filters,C)])]), \
ok=logger:update_handler_config(default,level,debug), \
{ok,C2}=logger:get_handler_config(default), \
io:format(\"HLVL2=~p~n\",[maps:get(level,C2)]), \
halt().";

/// Extract the value of a `KEY=...` line from combined VM output.
fn line_value<'a>(out: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("{key}=");
    out.lines()
        .find_map(|l| l.trim().strip_prefix(&needle))
        .map(str::trim)
}

/// Pull all six probe observables, panicking with the full dump when any is
/// missing (a missing line means the eval crashed before printing it).
fn extract_observables(out: &str, who: &str) -> [String; 6] {
    let keys = ["HID_DEFAULT", "HMOD", "HLVL", "HFMT", "HTYPE", "HFILT"];
    keys.map(|k| {
        line_value(out, k)
            .unwrap_or_else(|| panic!("{who}: probe did not print `{k}=...`; full output:\n{out}"))
            .to_string()
    })
}

/// Differential proof that DREAM's restored `default` handler matches OTP.
#[test]
fn dream_default_logger_handler_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_default_logger_handler_matches_otp requires mise-pinned \
             OTP 29.0.1 (run `mise install` to provision it)"
        );
        return;
    };
    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !ebins.is_empty(),
        "OTP install at {} has no lib/*/ebin directories",
        otp_root.display()
    );

    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.is_file(), "missing test binary: {}", bin.display());

    // --- OTP reference boot ------------------------------------------------
    let mut otp_cmd = Command::new(otp_root.join("bin/erl"));
    otp_cmd.arg("-noshell");
    for ebin in &ebins {
        otp_cmd.arg("-pa").arg(ebin);
    }
    let otp_out = otp_cmd
        .arg("-eval")
        .arg(PROBE_EVAL)
        .output()
        .expect("spawn OTP erl for the logger reference boot");
    let otp_text = format!(
        "{}{}",
        String::from_utf8_lossy(&otp_out.stdout),
        String::from_utf8_lossy(&otp_out.stderr)
    );
    let otp = extract_observables(&otp_text, "OTP");

    // --- DREAM boot --------------------------------------------------------
    // The daemon path (`run_start_apps` -> `make_logger_preamble` ->
    // `ensure_all_started(kernel)`) is the one that boots the logger preamble;
    // the trailing erl-flags carry the code path and the `-eval` probe.
    let mut dream_cmd = Command::new(&bin);
    dream_cmd
        .arg("daemon")
        .arg("--start")
        .arg("kernel")
        .arg("--vm-args")
        .arg("/dev/null")
        .arg("--");
    for ebin in &ebins {
        dream_cmd.arg("-pa").arg(ebin);
    }
    let dream_out = dream_cmd
        .arg("-noshell")
        .arg("-eval")
        .arg(PROBE_EVAL)
        // Keep the boot trace off the probe lines; errors still surface.
        .env("DREAM_LOG", "error")
        .output()
        .expect("spawn dreamvm daemon for the logger boot");
    let dream_text = format!(
        "{}{}",
        String::from_utf8_lossy(&dream_out.stdout),
        String::from_utf8_lossy(&dream_out.stderr)
    );
    let dream = extract_observables(&dream_text, "DREAM");

    // --- Diff the load-bearing observables ---------------------------------
    // OTP boots the default handler: sanity-check the reference itself so a
    // broken OTP install does not silently pass a vacuous diff.
    assert_eq!(
        otp[0], "true",
        "OTP reference must have `default` in get_handler_ids; output:\n{otp_text}"
    );
    assert_eq!(
        otp[1], "logger_std_h",
        "OTP reference default handler module must be logger_std_h; output:\n{otp_text}"
    );

    let labels = [
        "get_handler_ids has default",
        "module",
        "level",
        "formatter",
        "config.type",
        "filters",
    ];
    for ((label, d), o) in labels.iter().zip(dream.iter()).zip(otp.iter()) {
        assert_eq!(
            d, o,
            "default handler `{label}` diverges from OTP: DREAM={d:?} OTP={o:?}\n\
             DREAM output:\n{dream_text}\nOTP output:\n{otp_text}"
        );
    }

    // The `default` handler must be present on DREAM (additive
    // `dream_ring_buffer` is allowed alongside it but is not asserted here --
    // the membership check above is the BEAM-observable contract).
    assert_eq!(
        dream[0], "true",
        "DREAM must boot OTP's native `default` handler (get_handler_ids must \
         contain `default`); DREAM output:\n{dream_text}"
    );

    // The level round-trip is observable on both VMs and must agree.
    let otp_lvl2 = line_value(&otp_text, "HLVL2")
        .unwrap_or_else(|| panic!("OTP: missing HLVL2; output:\n{otp_text}"));
    let dream_lvl2 = line_value(&dream_text, "HLVL2")
        .unwrap_or_else(|| panic!("DREAM: missing HLVL2; output:\n{dream_text}"));
    assert_eq!(
        otp_lvl2, "debug",
        "OTP: update_handler_config(default, level, debug) must set level=debug"
    );
    assert_eq!(
        dream_lvl2, otp_lvl2,
        "default handler level round-trip diverges: DREAM={dream_lvl2:?} OTP={otp_lvl2:?}\n\
         DREAM output:\n{dream_text}\nOTP output:\n{otp_text}"
    );
}
