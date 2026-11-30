//! Differential: OTP version discovery must match OTP-29 on the three facts a
//! release / build tool reads at runtime, driven end-to-end through the
//! `dreamvm` binary's *embedded* OTP against the mise-pinned `erl`.
//!
//! ## What a release/build tool actually reads
//!
//! The documented public interface for discovering the running OTP version is
//! three pieces (OTP `system_principles` user's guide, "Versions"):
//!
//! - `erlang:system_info(otp_release)` -- the *major* release ("29"). Stable
//!   across a whole release series.
//! - `erlang:system_info(version)` -- the ERTS version ("17.0.5"). Tools that
//!   locate `erts-<vsn>/...` or compute NIF include dirs read this.
//! - the file `$ROOT/releases/<otp_release>/OTP_VERSION` -- the *full* OTP
//!   version ("29.0.5"), the only runtime source for the patch level. Read via
//!   `file:read_file(filename:join([code:root_dir(), "releases",
//!   erlang:system_info(otp_release), "OTP_VERSION"]))`. rebar3, mix, and any
//!   version-gating build step consult it.
//!
//! ## The gap this closes
//!
//! `system_info(otp_release)` and `system_info(version)` were already correct,
//! but DREAM's *embedded* OTP archive did not carry `releases/<rel>/OTP_VERSION`
//! (`build.rs::pack_tree` packed only `releases/*/*.boot|*.script`), so the
//! documented full-version read returned `{error, enoent}` where OTP returns
//! `{ok, <<"29.0.5\n">>}`. The embedded archive already serves non-`.beam`
//! resources through the `file` BIF (a packed `.app`/`.boot` reads fine); the
//! only fix is to pack the `OTP_VERSION` text file too.
//!
//! DREAM runs its EMBEDDED OTP here (no `DREAMVM_OTP_ROOT`): that is the shipped
//! single-binary path this gap lives on. The oracle is the on-disk pinned OTP.
//! Both are the same pinned OTP, so all three facts must be byte-identical.
//!
//! Skips when the mise-pinned OTP is not installed (CI without `mise install`).

#[allow(unused_imports)]
use crate::support;

use support::otp_root;

use std::process::Command;
use std::time::Duration;

/// The probe emitted on both runtimes. Reads documented version
/// facts and ABI metadata, printing one `RELVER:` line for each. The `OTP_VERSION` read is rendered
/// as `ok:<trimmed>` or `error:<reason>` so a missing file is a value mismatch
/// (loud), not a crash.
const PROBE: &str = "\
Rel = erlang:system_info(otp_release), \
Erts = erlang:system_info(version), \
F = filename:join([code:root_dir(), \"releases\", Rel, \"OTP_VERSION\"]), \
OtpVer = case file:read_file(F) of \
  {ok, B} -> [\"ok:\", string:trim(B)]; \
  {error, R} -> [\"error:\", atom_to_list(R)] \
end, \
io:format(\"RELVER:otp_release=~s~n\", [Rel]), \
io:format(\"RELVER:erts_version=~s~n\", [Erts]), \
BadAbi = fun(Q) -> try erlang:system_info(Q), false catch error:badarg -> true end end, \
io:format(\"RELVER:abi=~0p~n\", [{erlang:system_info(machine), erlang:system_info(driver_version), erlang:system_info(nif_version), erlang:system_info(wordsize), erlang:system_info({wordsize,internal}), erlang:system_info({wordsize,external}), lists:all(BadAbi,[{wordsize},{wordsize,internal,extra},{wordsize,bogus},{wordsize,42},wordsize_external,wordsize_internal])}]), \
io:format(\"RELVER:otp_version=~s~n\", [OtpVer]).";

/// Wall bound for the pinned OTP leg. Flat: DREAM's build profile does not
/// touch it. Measured 0.16 s in a debug build on an idle host.
const ORACLE_WALL: Duration = Duration::from_secs(10);

/// Base wall bound for the DREAM leg, scaled by [`support::scaled`]. Measured
/// 2.6 s in a debug build on an idle host; the scaled bound keeps the previous
/// 90 s debug-build budget. The legs sum to 100 s, under nextest's 180 s cap.
const DREAM_WALL_BASE: Duration = Duration::from_secs(9);

/// A probe leg counts only when it finished by itself and exited cleanly.
fn assert_clean_exit(label: &str, run: &support::Run) {
    assert!(
        !run.timed_out && run.status.success(),
        "{label} probe did not finish cleanly (timed_out={}, status={}):\n{}",
        run.timed_out,
        run.status,
        run.combined()
    );
}

/// Extract the sorted `RELVER:` lines from a combined output stream.
fn relver_lines(output: &str) -> Vec<String> {
    let mut lines: Vec<String> = output
        .lines()
        .filter(|l| l.starts_with("RELVER:"))
        .map(|l| l.trim().to_string())
        .collect();
    lines.sort();
    lines
}

#[test]
fn otp_version_discovery_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };

    // Oracle: the on-disk pinned OTP `erl`.
    let mut otp_cmd = Command::new(otp_root.join("bin").join("erl"));
    otp_cmd
        .arg("-noshell")
        .arg("-eval")
        .arg(PROBE)
        .arg("-s")
        .arg("init")
        .arg("stop")
        .env("LANG", "C.UTF-8");
    let otp_run = support::run_bounded(otp_cmd, ORACLE_WALL);
    let otp_out = otp_run.combined();
    assert_clean_exit("OTP", &otp_run);
    let otp = relver_lines(&otp_out);

    // DREAM: the shipped single binary's EMBEDDED OTP (no DREAMVM_OTP_ROOT). This
    // is the path the gap lives on; DREAMVM_OTP_ROOT would read the on-disk file
    // and mask it.
    let mut dream_cmd = Command::new(support::dream_bin());
    dream_cmd
        .arg("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg(PROBE)
        .arg("-s")
        .arg("init")
        .arg("stop")
        .env_remove("DREAMVM_OTP_ROOT")
        .env("LANG", "C.UTF-8")
        .env("RUST_LOG", "off");
    let dream_run = support::run_bounded(dream_cmd, support::scaled(DREAM_WALL_BASE));
    let dream_out = dream_run.combined();
    assert_clean_exit("DREAM", &dream_run);
    let dream = relver_lines(&dream_out);

    // The oracle must actually have produced every fact; an empty oracle
    // means the reference erl/env is broken, not that DREAM is right.
    for (label, rows) in [("OTP", &otp), ("DREAM", &dream)] {
        for role in [
            "RELVER:otp_release=",
            "RELVER:erts_version=",
            "RELVER:abi=",
            "RELVER:otp_version=",
        ] {
            assert_eq!(
                rows.iter().filter(|l| l.starts_with(role)).count(),
                1,
                "{label} must emit {role} exactly once:\n{rows:#?}"
            );
        }
        assert_eq!(
            rows.len(),
            4,
            "{label} emitted unexpected RELVER rows:\n{rows:#?}"
        );
        // The last ABI element is the verdict that every malformed query is rejected.
        assert!(
            rows.iter()
                .any(|l| l.starts_with("RELVER:abi=") && l.ends_with(",true}")),
            "{label} ABI validation verdict is not true:\n{rows:#?}"
        );
    }
    // The full-version fact must be the patch-level version, not an error: this
    // is the row that was RED before the OTP_VERSION file was packed.
    assert!(
        otp.iter().any(|l| l == "RELVER:otp_version=ok:29.1.2"),
        "OTP oracle full-version fact unexpected (pinned OTP is 29.1.2):\n{otp:#?}"
    );

    assert_eq!(
        dream, otp,
        "DREAM embedded-OTP version and ABI discovery must match OTP-29 on \
         the reported version facts and word/driver/NIF metadata.\n\
         DREAM: {dream:#?}\nOTP:   {otp:#?}\n\n\
         --- DREAM output ---\n{dream_out}\n--- OTP output ---\n{otp_out}"
    );
}

/// Guard the helper against silently mis-parsing: `RELVER:` is the only prefix
/// we key on, and lines are sorted for an order-independent compare.
#[test]
fn relver_lines_extracts_and_sorts() {
    let sample = "noise\nRELVER:b=2\nmore noise\nRELVER:a=1\n";
    assert_eq!(
        relver_lines(sample),
        vec!["RELVER:a=1".to_string(), "RELVER:b=2".to_string()]
    );
}
