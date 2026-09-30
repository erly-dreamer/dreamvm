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
//! DREAM runs its EMBEDDED OTP here (no `DREAM_OTP_ROOT`): that is the shipped
//! single-binary path this gap lives on. The oracle is the on-disk pinned OTP.
//! Both are the same pinned 29.0.5, so all three facts must be byte-identical.
//!
//! Skips when the mise-pinned OTP is not installed (CI without `mise install`).

mod support;

use support::otp_root;

use std::process::Command;
use std::time::{Duration, Instant};

/// The DREAM binary under test (built with its default embedded OTP).
fn dream_bin() -> std::path::PathBuf {
    let bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.is_file(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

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

/// Run `cmd` with a wall-clock bound and return combined stdout+stderr. The
/// `-s init stop` in the argv makes a healthy run exit promptly; the bound only
/// protects against a wedged regression.
fn run_bounded(mut cmd: Command, label: &str) -> String {
    use std::io::Read;
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().unwrap_or_else(|e| panic!("spawn {label}: {e}"));
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if child.try_wait().expect("try_wait").is_some() {
            break;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut buf = Vec::new();
    if let Some(mut o) = child.stdout.take() {
        let _ = o.read_to_end(&mut buf);
    }
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_end(&mut buf);
    }
    String::from_utf8_lossy(&buf).into_owned()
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
    let otp_out = run_bounded(otp_cmd, "otp erl");
    let otp = relver_lines(&otp_out);

    // DREAM: the shipped single binary's EMBEDDED OTP (no DREAM_OTP_ROOT). This
    // is the path the gap lives on; DREAM_OTP_ROOT would read the on-disk file
    // and mask it.
    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .arg("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg(PROBE)
        .arg("-s")
        .arg("init")
        .arg("stop")
        .env_remove("DREAM_OTP_ROOT")
        .env("LANG", "C.UTF-8")
        .env("RUST_LOG", "off");
    let dream_out = run_bounded(dream_cmd, "dreamvm erl");
    let dream = relver_lines(&dream_out);

    // The oracle must actually have produced every fact; an empty oracle
    // means the reference erl/env is broken, not that DREAM is right.
    assert_eq!(
        otp.len(),
        4,
        "OTP oracle did not emit all RELVER: facts -- reference erl/env broken:\n{otp_out}"
    );
    // The full-version fact must be the patch-level version, not an error: this
    // is the row that was RED before the OTP_VERSION file was packed.
    assert!(
        otp.iter().any(|l| l == "RELVER:otp_version=ok:29.0.5"),
        "OTP oracle full-version fact unexpected (pinned OTP is 29.0.5):\n{otp:#?}"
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
