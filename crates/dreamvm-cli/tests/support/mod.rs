//! Shared fixtures and oracle helpers for `dreamvm-cli` integration tests.
//!
//! Tests opt in with `mod support;`. Toolchain helpers read the workspace pins
//! from `mise.toml`, honor explicit DREAM root overrides, and reject roots that
//! do not match the pinned versions. A differential test must never drift to a
//! different reference implementation just because another tool happens to be
//! first on `PATH`.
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

use std::path::{Path, PathBuf};
use std::process::Command;

const MISE_CONFIG: &str = include_str!("../../../../mise.toml");

fn pinned_version(tool: &str) -> String {
    let config: toml::Value = MISE_CONFIG
        .parse()
        .expect("workspace mise.toml must be valid TOML");
    config
        .get("tools")
        .and_then(|tools| tools.get(tool))
        .and_then(toml::Value::as_str)
        .unwrap_or_else(|| panic!("workspace mise.toml must pin {tool} as a string"))
        .to_owned()
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn mise_root(tool: &str, version: &str) -> Option<PathBuf> {
    let specification = format!("{tool}@{version}");
    let output = match Command::new("mise")
        .args(["where", "-C"])
        .arg(workspace_root())
        .arg(&specification)
        .output()
    {
        Ok(output) => output,
        Err(error) => {
            eprintln!("cannot resolve pinned toolchain {specification}: {error}");
            return None;
        }
    };
    if !output.status.success() {
        eprintln!(
            "cannot resolve pinned toolchain {specification}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        return None;
    }

    let root = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    if root.as_os_str().is_empty() {
        eprintln!("cannot resolve pinned toolchain {specification}: mise returned an empty root");
        return None;
    }
    Some(root)
}

fn otp_root_matches(root: &Path, version: &str) -> bool {
    let Some(major) = version.split('.').next() else {
        return false;
    };
    let version_file = root.join("releases").join(major).join("OTP_VERSION");
    std::fs::read_to_string(version_file).is_ok_and(|installed| installed.trim() == version)
        && root.join("bin/erl").is_file()
        && root.join("bin/escript").is_file()
        && root.join("lib").is_dir()
}

fn elixir_release_version(version: &str) -> &str {
    version
        .rsplit_once("-otp-")
        .map_or(version, |(release, _)| release)
}

fn elixir_root_matches(root: &Path, version: &str) -> bool {
    std::fs::read_to_string(root.join("VERSION"))
        .is_ok_and(|installed| installed.trim() == elixir_release_version(version))
        && root.join("bin/elixir").is_file()
        && root.join("bin/mix").is_file()
        && root.join("lib/elixir/ebin").is_dir()
}

fn discover_pinned_root(
    tool: &str,
    override_name: &str,
    matches: impl FnOnce(&Path, &str) -> bool,
) -> Option<PathBuf> {
    let version = pinned_version(tool);
    let (root, source) = if let Some(root) = std::env::var_os(override_name) {
        (PathBuf::from(root), override_name)
    } else {
        (mise_root(tool, &version)?, "mise")
    };
    if matches(&root, &version) {
        Some(root)
    } else {
        eprintln!(
            "cannot use the {source} root for {}: {} does not match pinned version {version}",
            tool,
            root.display()
        );
        None
    }
}

/// The OTP root pinned by `mise.toml`, or `None` when it is unavailable.
///
/// `DREAM_OTP_ROOT` takes precedence when set, but must contain the exact
/// pinned release. Otherwise this asks `mise where` for that explicit version;
/// it does not depend on mise's on-disk installation layout.
pub fn mise_otp_root() -> Option<PathBuf> {
    discover_pinned_root("erlang", "DREAM_OTP_ROOT", otp_root_matches)
}

/// The Elixir root pinned by `mise.toml`, or `None` when it is unavailable.
///
/// `DREAM_ELIXIR_ROOT` takes precedence when set and receives the same version
/// validation as a root returned by `mise where`.
pub fn mise_elixir_root() -> Option<PathBuf> {
    discover_pinned_root("elixir", "DREAM_ELIXIR_ROOT", elixir_root_matches)
}

/// Resolve a binary named `name` inside an OTP (or Elixir) install root's
/// `bin/` directory -- e.g. `otp_bin(&root, "escript")`.
pub fn otp_bin(root: &Path, name: &str) -> PathBuf {
    root.join("bin").join(name)
}

/// The `dreamvm` CLI binary under test. Only resolvable from a
/// `dreamvm-cli` integration test (Cargo sets `CARGO_BIN_EXE_dreamvm` for
/// the package that builds that binary target).
pub fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// A fresh, process- and time-unique temp directory under the system temp
/// root, named `dream-<label>-<pid>-<nanos>`. Created before return.
pub fn tempdir(label: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!("dream-{label}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}

/// Run `escript <script> <args...>` under the given OTP root, returning
/// combined stdout+stderr (escript's warnings and a script's own output both
/// matter to a differential assertion, so callers get both streams joined).
pub fn run_otp_escript(otp_root: &Path, script: &Path, args: &[&str]) -> String {
    let out = Command::new(otp_bin(otp_root, "escript"))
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

#[cfg(test)]
mod tests {
    use super::{assert_result_lines_match, normalize_escript_module_names};

    fn lines(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    /// Equal, matching batteries pass.
    #[test]
    fn matching_lines_pass() {
        let a = lines(&["ok|1", "ok|2", "ok|3"]);
        assert_result_lines_match(&a, &a.clone(), "", "ctx");
    }

    /// A DREAM side truncated mid-battery is reported as truncation (the panic
    /// message names the row counts + stderr), not a bare list diff.
    #[test]
    #[should_panic(expected = "DREAM run truncated -- produced 2 of 5")]
    fn shorter_dream_reports_truncation_with_counts() {
        let dream = lines(&["ok|1", "ok|2"]);
        let otp = lines(&["ok|1", "ok|2", "ok|3", "ok|4", "ok|5"]);
        assert_result_lines_match(&dream, &otp, "** exception: timeout", "ctx");
    }

    /// Same row count but a differing row is a genuine divergence, not
    /// truncation -- it must still fail (via the assert_eq path).
    #[test]
    #[should_panic(expected = "diverged from OTP")]
    fn equal_length_divergence_still_fails() {
        let dream = lines(&["ok|1", "ok|9"]);
        let otp = lines(&["ok|1", "ok|2"]);
        assert_result_lines_match(&dream, &otp, "", "ctx");
    }

    /// Two escript compiles of the SAME source produce DIFFERENT synthetic
    /// module names (the pid/random-suffix bits change between runs); the
    /// normalizer must collapse both to the same placeholder so a
    /// content-only diff is possible.
    #[test]
    fn normalizes_differing_runs_to_the_same_placeholder() {
        let run1 = "{stackdepth_escript__escript__1783__114380__530258__37,level,1,[]}";
        let run2 = "{stackdepth_escript__escript__1783__114448__932199__37,level,1,[]}";
        assert_eq!(
            normalize_escript_module_names(run1),
            normalize_escript_module_names(run2)
        );
        assert_eq!(
            normalize_escript_module_names(run1),
            "{SCRIPT_MODULE,level,1,[]}"
        );
    }

    /// Text with no synthetic escript module name passes through unchanged.
    #[test]
    fn identity_when_no_escript_module_present() {
        let s = "R={custom_eh_called,really_undefined_module_xyz,foo,[1,2]}";
        assert_eq!(normalize_escript_module_names(s), s);
    }
}
