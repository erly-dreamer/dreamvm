//! Shared fixtures and oracle helpers for `dreamvm-cli` integration tests.
//!
//! Tests opt in with `mod support;`. Toolchain helpers honor explicit DREAM
//! root overrides, then discover the active reference tools from `PATH`.
//! Release preflight verifies that those tools match the workspace pins.
//!
//! ## Bindings-aware oracle comparison
//!
//! escript compiles its script into a module whose name embeds
//! non-deterministic bits (pid, random suffix) that differ between the OTP
//! and DREAM run of the SAME script -- e.g.
//! `probe_escript__escript__1783__114380__530258__37` one run,
//! `..._932199__37` the next. A raw full-text oracle diff would spuriously
//! fail on this alone. [`normalize_escript_module_names`] replaces every such
//! generated module name with a fixed placeholder so two escript runs of the
//! same source compare equal on everything that actually matters -- the
//! stdout/stderr CONTENT, not the compiler's incidental naming.

#![allow(dead_code)] // Not every consuming test file uses every helper.

pub mod cli;

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_test_toolchain::{ElixirInstallation, OtpInstallation};

/// Discover the OTP installation used by an optional differential test.
///
/// An explicitly selected root is required to be complete. With no override,
/// an unavailable reference tool prints one actionable skip reason.
pub fn otp_root() -> Option<PathBuf> {
    let installation = if let Some(root) = std::env::var_os("DREAM_OTP_ROOT") {
        OtpInstallation::from_root(root)
            .unwrap_or_else(|error| panic!("invalid DREAM_OTP_ROOT: {error}"))
    } else {
        match OtpInstallation::discover() {
            Ok(installation) => installation,
            Err(error) => {
                eprintln!("SKIP: {error}");
                return None;
            }
        }
    };
    installation
        .ebin_dirs()
        .unwrap_or_else(|error| panic!("invalid selected OTP installation: {error}"));
    installation
        .executable("erl")
        .unwrap_or_else(|error| panic!("invalid selected OTP installation: {error}"));
    installation
        .executable("escript")
        .unwrap_or_else(|error| panic!("invalid selected OTP installation: {error}"));
    Some(installation.root().to_path_buf())
}

/// Discover the Elixir installation used by an optional differential test.
pub fn elixir_root() -> Option<PathBuf> {
    let installation = if let Some(root) = std::env::var_os("DREAM_ELIXIR_ROOT") {
        ElixirInstallation::from_root(root)
            .unwrap_or_else(|error| panic!("invalid DREAM_ELIXIR_ROOT: {error}"))
    } else {
        match ElixirInstallation::discover() {
            Ok(installation) => installation,
            Err(error) => {
                eprintln!("SKIP: {error}");
                return None;
            }
        }
    };
    installation
        .ebin_dirs()
        .unwrap_or_else(|error| panic!("invalid selected Elixir installation: {error}"));
    for executable in ["elixir", "mix"] {
        tool_bin(installation.root(), executable);
    }
    Some(installation.root().to_path_buf())
}

/// Resolve a required executable inside a selected toolchain root.
pub fn tool_bin(root: &Path, name: &str) -> PathBuf {
    let path = root.join("bin").join(name);
    assert!(
        path.is_file(),
        "selected toolchain root {} has no bin/{name}",
        root.display()
    );
    path
}

/// Put a selected toolchain's `bin` directory first on `PATH`.
///
/// Some OTP launchers find sibling programs such as `erlexec` through
/// `PATH`. Keeping the selected installation first prevents an ambient OTP
/// installation from being mixed into a differential run.
pub fn toolchain_path(root: &Path) -> std::ffi::OsString {
    toolchains_path(&[root])
}

/// Put several selected toolchains' `bin` directories first on `PATH`.
///
/// Roots retain their input order. This matters for Elixir launchers, which
/// find `erl` through `PATH`: callers can select the OTP installation first,
/// then the matching Elixir installation, without relying on an ambient mise
/// activation.
pub fn toolchains_path(roots: &[&Path]) -> std::ffi::OsString {
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let mut parts = roots
        .iter()
        .map(|root| root.join("bin"))
        .collect::<Vec<_>>();
    parts.extend(std::env::split_paths(&existing));
    std::env::join_paths(parts).expect("join toolchain PATH")
}

/// Discover the Python 3 interpreter used by optional PTY tests.
///
/// An explicit `PYTHON3` path is a selection, not a hint, so a bad override
/// fails loudly. Without an override, an unavailable interpreter produces one
/// actionable skip reason.
pub fn python3() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PYTHON3") {
        let path = PathBuf::from(path);
        assert!(
            path.is_file(),
            "PYTHON3 selects a missing executable: {}",
            path.display()
        );
        return Some(path);
    }

    let path = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|directory| directory.join("python3"))
            .find(|candidate| candidate.is_file())
    });
    if path.is_none() {
        eprintln!("SKIP: python3 is unavailable; install Python 3 or set PYTHON3");
    }
    path
}

/// The `dreamvm` CLI binary under test. Only resolvable from a
/// `dreamvm-cli` integration test (Cargo sets `CARGO_BIN_EXE_dreamvm` for
/// the package that builds that binary target).
pub fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// A temporary test directory removed when its owner leaves scope.
#[derive(Debug)]
pub struct TempDir(tempfile::TempDir);

impl std::ops::Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        self.0.path()
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        self.0.path()
    }
}

impl AsRef<std::ffi::OsStr> for TempDir {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.0.path().as_os_str()
    }
}

/// Create a labelled temporary directory for a CLI integration test.
pub fn tempdir(label: &str) -> TempDir {
    let directory = tempfile::Builder::new()
        .prefix(&format!("dream-{label}-"))
        .tempdir()
        .expect("create tempdir");
    TempDir(directory)
}

/// A temporary test file removed when its owner leaves scope.
#[derive(Debug)]
pub struct TempFile(tempfile::TempPath);

impl std::ops::Deref for TempFile {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref()
    }
}

impl AsRef<Path> for TempFile {
    fn as_ref(&self) -> &Path {
        self.0.as_ref()
    }
}

impl AsRef<std::ffi::OsStr> for TempFile {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.0.as_os_str()
    }
}

/// Create a labelled temporary file with the requested filename suffix.
pub fn tempfile(label: &str, suffix: &str, contents: impl AsRef<[u8]>) -> TempFile {
    use std::io::Write;

    let mut file = tempfile::Builder::new()
        .prefix(&format!("dream-{label}-"))
        .suffix(suffix)
        .tempfile()
        .expect("create tempfile");
    file.write_all(contents.as_ref()).expect("write tempfile");
    file.flush().expect("flush tempfile");
    TempFile(file.into_temp_path())
}

/// Create a labelled temporary file which can be launched directly on Unix.
pub fn executable_tempfile(label: &str, suffix: &str, contents: impl AsRef<[u8]>) -> TempFile {
    let file = tempfile(label, suffix, contents);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut permissions = std::fs::metadata(&file)
            .expect("stat temporary executable")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&file, permissions).expect("chmod temporary executable");
    }
    file
}

/// Run `escript <script> <args...>` under the given OTP root, returning
/// combined stdout+stderr (escript's warnings and a script's own output both
/// matter to a differential assertion, so callers get both streams joined).
pub fn run_otp_escript(otp_root: &Path, script: &Path, args: &[&str]) -> String {
    let out = Command::new(tool_bin(otp_root, "escript"))
        .arg(script)
        .args(args)
        .output()
        .expect("spawn OTP escript");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Run `dreamvm escript <script> <args...>` against the given OTP root
/// (DREAM consumes the OTP stdlib `.beam`s from `DREAM_OTP_ROOT`), returning
/// combined stdout+stderr.
pub fn run_dream_escript(otp_root: &Path, script: &Path, args: &[&str]) -> String {
    let out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .args(args)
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

/// Replace every escript-generated module name (the compiler's synthetic
/// `<scriptstem>_escript__escript__<pid>__<a>__<b>__<c>` identifier, which
/// embeds non-deterministic pid/random bits) with a fixed placeholder, so a
/// bindings-aware oracle comparison of two escript runs -- OTP vs DREAM, or
/// the same engine run twice -- does not spuriously fail on the compiler's
/// incidental naming.
///
/// The generated name always has the shape `<stem>__escript__N__N__N__N`
/// (four `_`-joined numeric groups after the literal `__escript__` marker);
/// this walks the string once, replacing each occurrence.
pub fn normalize_escript_module_names(s: &str) -> String {
    const MARKER: &str = "__escript__";
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(marker_pos) = rest.find(MARKER) {
        // Find the start of the synthetic identifier: walk back from the
        // marker over identifier characters (alnum + '_') to the stem start.
        let before_marker = &rest[..marker_pos];
        let stem_start = before_marker
            .rfind(|c: char| !(c.is_alphanumeric() || c == '_'))
            .map(|i| i + 1)
            .unwrap_or(0);
        // Walk forward from just after the marker over four `N__`-shaped
        // numeric groups (the pid + three counters).
        let after_marker = &rest[marker_pos + MARKER.len()..];
        let mut end = 0;
        for _ in 0..4 {
            let group_end = after_marker[end..]
                .find(|c: char| !c.is_ascii_digit())
                .map(|i| end + i)
                .unwrap_or(after_marker.len());
            if group_end == end {
                break; // Not a digit group after all; stop consuming.
            }
            end = group_end;
            if after_marker[end..].starts_with("__") {
                end += 2;
            } else {
                break;
            }
        }
        out.push_str(&rest[..stem_start]);
        out.push_str("SCRIPT_MODULE");
        rest = &after_marker[end..];
    }
    out.push_str(rest);
    out
}

/// Keep only the `tag|value` result lines an escript battery emits, in order.
///
/// The escript runtime prints `%`-prefixed warnings and a script's own
/// diagnostics to the group leader; a *result* line is exactly `<tag>|<value>`
/// where `<tag>` is a non-empty token of ascii lowercase / digit / underscore.
/// This is the same projection the `xmerl` / crypto-package differentials use
/// so an OTP-vs-DREAM comparison sees only the load-bearing output, never the
/// runtime's incidental chatter.
pub fn result_lines(output: &str) -> Vec<String> {
    output
        .lines()
        .filter(|l| {
            l.split_once('|').is_some_and(|(tag, _)| {
                !tag.is_empty()
                    && tag
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
        })
        .map(str::to_string)
        .collect()
}

/// Assert two batteries of `tag|value` result lines match, but report a SHORTER
/// DREAM side as a *truncation* (naming the cut point + printing the captured
/// stderr) rather than an unreadable bare list diff.
///
/// A line-list differential can fail two very different ways: a genuine semantic
/// divergence (same row count, different content) or a truncated DREAM
/// transcript -- an internal timeout aborting mid-battery, the driver crashing
/// on a strict match, or the process being killed under load. The second is the
/// env-fragile self-truncation signature (see `.config/nextest.toml`); rendered
/// as a plain `assert_eq!` it
/// looks like an N-way list diff with no hint of the cause. This distinguishes
/// them: when DREAM produced fewer rows, it names how many matched before the
/// cut and prints DREAM's stderr, so a saturated-box failure is diagnosable at a
/// glance instead of mistaken for a real divergence.
pub fn assert_result_lines_match(
    dream: &[String],
    otp: &[String],
    dream_stderr: &str,
    context: &str,
) {
    if dream.len() < otp.len() {
        let matched = dream.iter().zip(otp).take_while(|(d, o)| d == o).count();
        let tail: Vec<&str> = {
            let start = dream.len().saturating_sub(3);
            dream[start..].iter().map(String::as_str).collect()
        };
        panic!(
            "{context}: DREAM run truncated -- produced {} of {} result rows \
             ({matched} matched before the cut). This is the env-fragile \
             self-truncation signature, not necessarily a semantic divergence.\n\
             --- last DREAM rows ---\n{}\n\
             --- expected next OTP row ---\n{}\n\
             --- DREAM stderr ---\n{}",
            dream.len(),
            otp.len(),
            tail.join("\n"),
            otp.get(dream.len()).map(String::as_str).unwrap_or("<none>"),
            dream_stderr.trim(),
        );
    }
    assert_eq!(
        dream, otp,
        "{context}: DREAM result diverged from OTP (equal-or-greater row count, \
         so a genuine per-row divergence, not truncation)"
    );
}

/// Multiply a deadline written for a release build on an idle host by
/// [`timeout_scale`].
pub fn scaled(base: std::time::Duration) -> std::time::Duration {
    base.mul_f64(timeout_scale())
}

/// How much slower this build and this machine are than the release build on an
/// idle host that a scaled deadline is written for.
///
/// A test that drives the `dreamvm` binary runs whatever profile the test
/// binary itself was built with, and for anything that executes BEAM code the
/// gap between the profiles is not subtle. Measured on
/// `dream_mix_test_exunit_suite_matches_otp`'s cold `mix test`: 3.1s release
/// against 32-35s debug, so roughly ten to one. A deadline written as one
/// constant therefore describes only one of the two builds, and the debug build
/// is the one that actually runs in every ordinary sweep.
///
/// Ten is the low end of that spread rather than its middle. A leg that is
/// nothing but BEAM execution pays more: the same 58-line `compile:forms/2`
/// measured 509ms in a release build and 7.48s in a debug one, roughly fifteen
/// to one. So a leg whose cost is dominated by compiling or interpreting, rather
/// than by process startup and I/O, wants its base sized from a debug
/// measurement rather than from a release one divided by ten.
///
/// Load is the second multiplier and the one this cannot know: the same cold
/// `mix test` measured 33s alone and 85s inside a saturated whole-workspace
/// run. So the build is handled here, where it is knowable, and
/// `DREAM_TEST_TIMEOUT_SCALE` (a positive multiplier) covers the host. Raise it
/// on a loaded CI runner rather than editing the constants, so the numbers keep
/// describing the work instead of the worst environment anyone has run them in.
///
/// This deliberately does NOT scale every bounded subprocess call. A test that
/// makes several of them has to fit all of them inside nextest's whole-test cap,
/// so how much of that budget one call may take is a per-test judgment; only the
/// legs that run BEAM code on DREAM's interpreter call [`scaled`], and the legs
/// that shell out to the pinned OTP toolchain take flat constants because
/// DREAM's build profile does not touch them.
pub fn timeout_scale() -> f64 {
    std::env::var("DREAM_TEST_TIMEOUT_SCALE")
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|scale| scale.is_finite() && *scale > 0.0)
        .unwrap_or(if cfg!(debug_assertions) { 10.0 } else { 1.0 })
}
