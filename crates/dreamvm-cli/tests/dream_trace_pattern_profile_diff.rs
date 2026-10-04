//! Trace-pattern profile validation and dual-publication differential.
//!
//! OTP validates flags, compiles real source, rejects source paired only with
//! a profile class, and only then validates the subject. The same publication
//! helper also has to update independently selected `local`, `meta`, and
//! profile surfaces. This probe pins that ordering, proves that retained meta
//! state cannot pollute ordinary call tracing, and exercises `false`, `pause`,
//! and `restart` through every exposed funnel. It also pins narrow profile
//! operations underneath a broader wildcard for every profile class.
//!
//! The `shared_breakpoint_*` rows pin OTP's one-`GenericBp`-per-function rule
//! (`beam_bp.c::set_function_break`): `pause` and `restart` install nothing on
//! a function without a breakpoint, but on a function that already carries
//! another local, meta, or profile class they materialize the absent class
//! ACTIVE, for every ordered class pair, after `local`, after `meta`, within
//! one call (`local` is visited before the profile classes), and per function
//! under a wildcard. Those rows read the ordinary and profile surfaces; the
//! isolated meta row also asserts actual event delivery. Both engines execute
//! the same committed probe module, preserving its callable MFA identities.

mod support;

use dreamvm_test_toolchain::OtpInstallation;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn canonical_otp() -> Option<OtpInstallation> {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(error) if error.is_absent() => {
            eprintln!("SKIP: trace-profile differential requires pinned OTP: {error}");
            return None;
        }
        Err(error) => panic!("pinned OTP discovery failed: {error}"),
    };
    otp.require_pinned_version()
        .expect("trace-profile oracle must use the workspace OTP pin");
    otp.require_canonical_beam()
        .expect("trace-profile oracle must be C BEAM");
    Some(otp)
}

fn run_probe(otp_root: &Path, code_path: &Path, dream: bool) -> String {
    let mut command = if dream {
        let mut command = Command::new(support::dream_bin());
        command.arg("erl");
        command
    } else {
        Command::new(otp_root.join("bin/erl"))
    };
    command
        .args(["-noshell", "-pa"])
        .arg(code_path)
        .args(["-s", "dream_trace_pattern_profile_probe", "main"])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    run_bounded(command, Duration::from_secs(if dream { 60 } else { 30 }))
}

fn run_bounded(mut command: Command, wall: Duration) -> String {
    let start = Instant::now();
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run committed trace-profile probe");
    let mut stdout = child.stdout.take().expect("probe stdout");
    let stdout = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).expect("read probe stdout");
        bytes
    });
    let mut stderr = child.stderr.take().expect("probe stderr");
    let stderr = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).expect("read probe stderr");
        bytes
    });
    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll trace-profile probe") {
            Some(_) => break,
            None if start.elapsed() >= wall => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    let status = child.wait().expect("reap trace-profile probe");
    let stdout = stdout.join().expect("join probe stdout reader");
    let stderr = stderr.join().expect("join probe stderr reader");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr),
    );
    assert!(!timed_out, "trace-profile probe exceeded {wall:?}:\n{text}");
    assert!(
        status.success(),
        "trace-profile probe exited {}:\n{text}",
        status
    );
    text
}

fn result_lines(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter(|line| {
            line.split_once('|').is_some_and(|(tag, _)| {
                matches!(
                    tag,
                    "precedence"
                        | "profile_short_forms"
                        | "dual_surfaces"
                        | "meta_ordinary_isolation"
                        | "erlang_2"
                        | "erlang_3"
                        | "erts_internal_3"
                        | "erts_internal_4"
                        | "ordinary_scope_erlang_2"
                        | "ordinary_scope_erlang_3"
                        | "ordinary_scope_erts_internal_3"
                        | "ordinary_scope_erts_internal_4"
                        | "subject_suffix_shapes"
                        | "subject_suffix_precedence"
                        | "profile_wildcard_exclusions"
                        | "shared_breakpoint_fresh"
                        | "shared_breakpoint_after_class"
                        | "shared_breakpoint_after_local"
                        | "shared_breakpoint_after_meta"
                        | "shared_breakpoint_same_call"
                        | "shared_breakpoint_wildcard"
                        | "shared_breakpoint_active"
                )
            })
        })
        .collect()
}

fn tagged_line<'a>(output: &'a str, tag: &str) -> &'a str {
    output
        .lines()
        .find(|line| line.starts_with(tag) && line.as_bytes().get(tag.len()) == Some(&b'|'))
        .unwrap_or_else(|| panic!("missing {tag} result in output:\n{output}"))
}

#[test]
fn trace_profile_validation_and_publication_match_otp() {
    let Some(installation) = canonical_otp() else {
        return;
    };
    let directory = support::tempdir("trace-profile-diff");
    std::fs::write(
        directory.join("dream_trace_pattern_profile_probe.beam"),
        dreamvm_test_fixtures::fixture_bytes("dream_trace_pattern_profile_probe"),
    )
    .expect("stage committed trace-profile probe");

    let otp_output = run_probe(installation.root(), &directory, false);
    let otp = result_lines(&otp_output);
    let dream_output = run_probe(installation.root(), &directory, true);
    let dream = result_lines(&dream_output);

    assert_eq!(
        dream, otp,
        "trace-profile behavior differs from pinned OTP:\nOTP:\n{otp_output}\nDREAM:\n{dream_output}"
    );
    assert_eq!(
        tagged_line(&otp_output, "meta_execution_observed"),
        "meta_execution_observed|true",
        "pinned OTP must deliver the isolated meta call event:\n{otp_output}"
    );
    assert_eq!(
        tagged_line(&dream_output, "meta_execution_observed"),
        tagged_line(&otp_output, "meta_execution_observed"),
        "isolated meta delivery differs from pinned OTP:\n{dream_output}"
    );
}
