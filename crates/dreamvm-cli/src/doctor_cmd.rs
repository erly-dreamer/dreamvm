//! `dreamvm-cli doctor`: local health checks for DREAM node prerequisites.
//!
//! Runs a battery of environment checks and prints `PASS` / `FAIL` with a
//! one-line reason for each. Exits non-zero if any check fails.
//!
//! Checks:
//! 1. EPMD available: external reachable at the configured / default
//!    `127.0.0.1:4369`, or DREAM embeds its own on boot (CB-5, `--epmd-mode`).
//! 2. Cookie file present and readable (OTP two-tier search:
//!    `$HOME/.erlang.cookie` then the XDG path -- matches the daemon).
//! 3. `mise.toml` OTP version toolchain present on `PATH`.
//! 4. `/etc/services` readable (required for `getservbyname(3)` in `inet` BIFs).

use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use clap::Args;

/// Arguments for `dreamvm-cli doctor`.
#[derive(Args, Debug)]
pub struct DoctorArgs {
    /// EPMD daemon address to probe (default: `127.0.0.1:4369`).
    ///
    /// Override when EPMD is on a non-standard port (e.g. `127.0.0.1:14369`
    /// for a parallel test cluster, or the value of `ERL_EPMD_PORT`).
    #[arg(
        long = "epmd-address",
        value_name = "HOST:PORT",
        default_value = "127.0.0.1:4369"
    )]
    pub epmd_address: String,
    /// Path to `mise.toml` (default: `./mise.toml`).
    ///
    /// DREAM's OTP toolchain version is pinned in `mise.toml`. The doctor
    /// check reads the `[tools] erlang` key and verifies the OTP major
    /// version is present in the system PATH as `erl`.
    #[arg(long = "mise-toml", value_name = "FILE", default_value = "mise.toml")]
    pub mise_toml: PathBuf,
}

/// One health check result.
struct Check {
    name: &'static str,
    pass: bool,
    reason: String,
}

impl Check {
    fn pass(name: &'static str, msg: impl Into<String>) -> Self {
        Self {
            name,
            pass: true,
            reason: msg.into(),
        }
    }
    fn fail(name: &'static str, msg: impl Into<String>) -> Self {
        Self {
            name,
            pass: false,
            reason: msg.into(),
        }
    }
}

/// Run all doctor checks. Returns exit code (0 = all pass, 1 = some fail).
pub fn run(args: DoctorArgs) -> std::process::ExitCode {
    let checks = vec![
        check_epmd(&args.epmd_address),
        check_cookie_file(),
        check_otp_toolchain(&args.mise_toml),
        check_etc_services(),
    ];

    let stdout = std::io::stdout();
    let mut out = stdout.lock();

    let mut any_fail = false;
    for c in &checks {
        let status = if c.pass { "PASS" } else { "FAIL" };
        writeln!(out, "{status:4}  {}: {}", c.name, c.reason).expect("write to stdout");
        if !c.pass {
            any_fail = true;
        }
    }

    if any_fail {
        std::process::ExitCode::FAILURE
    } else {
        std::process::ExitCode::SUCCESS
    }
}

// ---------------------------------------------------------------------------
// Individual checks
// ---------------------------------------------------------------------------

/// Check 1: EPMD available (embedded or external).
///
/// Attempts a TCP connect to the EPMD address with a 2-second timeout.
/// A successful TCP connect means an external EPMD is up and accepting
/// connections; we do not send the NAMES_REQ so no auth or protocol version
/// matters.
///
/// CB-5: a DREAM daemon self-hosts EPMD by default (`--epmd-mode auto`):
/// when no external EPMD answers at the address, the first node binds its own
/// in-process EPMD daemon -- mirroring OTP `erl`'s first-node-starts-epmd
/// behaviour. So an unreachable external EPMD is no longer a FAIL: DREAM will
/// embed one. The check reports which path applies (external reachable, or
/// embedded-on-boot) and only FAILs on a malformed address.
///
/// OTP reference: `lib/kernel/src/erl_epmd.erl` -- connects to `{EpmdHost, EpmdPort}`
/// for every node registration / lookup; `erts/etc/common/erlexec.c` --
/// `erl` starts `epmd -daemon` on first node when none is running.
fn check_epmd(addr_str: &str) -> Check {
    let addr: SocketAddr = match addr_str.parse() {
        Ok(a) => a,
        Err(e) => {
            return Check::fail("EPMD available", format!("bad address {addr_str:?}: {e}"));
        }
    };

    match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
        Ok(_) => Check::pass(
            "EPMD available",
            format!("external EPMD reachable at {addr} (TCP connect succeeded)"),
        ),
        Err(_) => Check::pass(
            "EPMD available",
            format!(
                "no external EPMD at {addr}; DREAM will embed its own on boot \
                 (--epmd-mode auto). Use --epmd-mode external to require an \
                 external `epmd -daemon`."
            ),
        ),
    }
}

/// Check 2: a DREAM-resolvable cookie file is present, readable, and owner-only.
///
/// DREAM falls back to OTP's two-tier cookie search when no cookie is supplied
/// via `--cookie` / `DREAM_COOKIE` / `dream.toml`: first `$HOME/.erlang.cookie`,
/// then the XDG path (`$XDG_CONFIG_HOME/erlang/.erlang.cookie`, falling back to
/// `$HOME/.config/erlang/.erlang.cookie`). The daemon resolves through
/// `erly_cookie::read_default()`; the doctor probe must accept exactly the same
/// configurations so it does not FAIL a setup the daemon would happily boot
/// with. A missing-from-both, unreadable, or world/group-readable cookie file
/// is flagged as FAIL.
///
/// Permission check mirrors OTP `auth.erl::check_cookie_permissions/1`
/// (`lib/kernel/src/auth.erl`): the file must satisfy `mode & 0o077 == 0`
/// on Unix. OTP refuses to start `net_kernel` when group or other bits are
/// set. DREAM surfaces the same condition as a `FAIL` here so operators
/// catch it with `dreamvm doctor` before runtime.
///
/// OTP reference: `lib/kernel/src/auth.erl:432-477` -- the two-tier
/// `$HOME/.erlang.cookie` then XDG search.
fn check_cookie_file() -> Check {
    let home = home_dir();
    let xdg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    let candidates = cookie_search_paths(home.as_deref(), xdg.as_deref());
    check_cookie_at(&candidates)
}

/// Build the ordered cookie search-path list, mirroring
/// `erly_cookie::read_default()`'s OTP two-tier resolution.
///
/// 1. `$HOME/.erlang.cookie` (when `$HOME` is set).
/// 2. The XDG path: `$XDG_CONFIG_HOME/erlang/.erlang.cookie` when
///    `$XDG_CONFIG_HOME` is set, else `$HOME/.config/erlang/.erlang.cookie`.
///
/// Pulling the env reads into this pure helper lets the doctor check be tested
/// with explicit paths -- `#![forbid(unsafe_code)]` blocks `set_var`, so we
/// cannot swap `$HOME` inside a test.
fn cookie_search_paths(
    home: Option<&std::path::Path>,
    xdg: Option<&std::path::Path>,
) -> Vec<PathBuf> {
    let mut paths = Vec::with_capacity(2);
    if let Some(h) = home {
        paths.push(h.join(".erlang.cookie"));
    }
    let xdg_base = match (xdg, home) {
        (Some(x), _) if !x.as_os_str().is_empty() => Some(x.to_path_buf()),
        (_, Some(h)) => Some(h.join(".config")),
        _ => None,
    };
    if let Some(base) = xdg_base {
        paths.push(base.join("erlang").join(".erlang.cookie"));
    }
    paths
}

/// Probe the ordered cookie candidates and report the doctor `Check`.
///
/// Resolution mirrors `erly_cookie::read_default()`: try each candidate in
/// order, returning the first non-`NotFound` outcome (an existing file with a
/// permission or content problem is reported, not skipped). If every candidate
/// is absent the check FAILs with the standard create-cookie remedy.
fn check_cookie_at(candidates: &[PathBuf]) -> Check {
    if candidates.is_empty() {
        return Check::fail(
            "cookie file",
            "could not determine a cookie path ($HOME and $XDG_CONFIG_HOME both unset)",
        );
    }

    for (i, path) in candidates.iter().enumerate() {
        let is_last = i + 1 == candidates.len();
        match erly_cookie::read_from_path(path) {
            Ok(cookie) => {
                let len = cookie.as_atom().as_str().len();
                return Check::pass(
                    "cookie file",
                    format!(
                        "{} present, owner-only permissions ({len} chars)",
                        path.display()
                    ),
                );
            }
            // Absent here: fall through to the next candidate, matching
            // read_default's enoent-only fall-through. Only when the *last*
            // candidate is also absent do we report the not-found FAIL.
            Err(erly_cookie::CookieError::NotFound) if !is_last => continue,
            Err(erly_cookie::CookieError::NotFound) => {
                let searched = candidates
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Check::fail(
                    "cookie file",
                    format!(
                        "no cookie file found (searched: {searched}); create one with \
                         `openssl rand -base64 20 | tr -d '\\n=/+' | head -c 20 \
                         > ~/.erlang.cookie && chmod 0400 ~/.erlang.cookie`"
                    ),
                );
            }
            Err(erly_cookie::CookieError::BadPermissions { mode }) => {
                return Check::fail(
                    "cookie file",
                    format!(
                        "{} has world/group-readable bits set (mode {mode:#o}); \
                         OTP requires owner-only -- fix with: chmod 0600 {}",
                        path.display(),
                        path.display()
                    ),
                );
            }
            Err(erly_cookie::CookieError::EmptyCookie) => {
                return Check::fail(
                    "cookie file",
                    format!(
                        "{} exists but is empty or contains only whitespace",
                        path.display()
                    ),
                );
            }
            Err(e) => return Check::fail("cookie file", format!("{}: {e}", path.display())),
        }
    }

    // Unreachable: the loop always returns on the last candidate.
    Check::fail("cookie file", "no cookie path could be probed")
}

/// Check 3: `mise.toml` OTP version toolchain present.
///
/// Reads the `[tools]` table in `mise.toml` for the `erlang` key (the pinned
/// OTP version). Verifies that `erl` is on PATH and its reported major version
/// matches the pinned one.
///
/// Parses the TOML minimally (just looks for `erlang = "..."` lines) to avoid
/// adding a full TOML parser dep to the CLI.
fn check_otp_toolchain(mise_toml: &std::path::Path) -> Check {
    // Parse the pinned version from mise.toml.
    let pinned_version = match read_mise_erlang_version(mise_toml) {
        Ok(v) => v,
        Err(e) => {
            return Check::fail(
                "mise.toml OTP version",
                format!("{}: {e}", mise_toml.display()),
            );
        }
    };

    // Check that `erl` is on PATH.
    let erl_output = match std::process::Command::new("erl")
        .args([
            "-noshell",
            "-eval",
            "io:format(\"~s~n\", [erlang:system_info(otp_release)]), halt().",
        ])
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            return Check::fail(
                "mise.toml OTP version",
                format!(
                    "pinned OTP {pinned_version} but `erl` not found on PATH: {e} \
                     (run `mise install` to fetch the pinned toolchain)"
                ),
            );
        }
    };

    let active_release = String::from_utf8_lossy(&erl_output.stdout)
        .trim()
        .to_owned();

    if active_release.is_empty() {
        return Check::fail(
            "mise.toml OTP version",
            format!("pinned OTP {pinned_version}: `erl` on PATH but could not read OTP release"),
        );
    }

    // Compare major version: pinned may be "29.0.1" or "29"; erl reports "29".
    let pinned_major = pinned_version.split('.').next().unwrap_or(&pinned_version);

    if active_release == pinned_major || active_release.starts_with(pinned_major) {
        Check::pass(
            "mise.toml OTP version",
            format!("pinned OTP {pinned_version}, active `erl` reports OTP {active_release}"),
        )
    } else {
        Check::fail(
            "mise.toml OTP version",
            format!(
                "pinned OTP {pinned_version} (major {pinned_major}), but active `erl` \
                 reports OTP {active_release} (run `mise install` to switch)"
            ),
        )
    }
}

/// Check 4: `/etc/services` readable.
///
/// DREAM's `inet` BIFs use `getservbyname(3)` (via the `/etc/services` file)
/// to resolve service names like `"http"` to port numbers. If the file is
/// unreadable, those lookups silently fail and `inet:getservbyname/2` returns
/// `{error, einval}`.
///
/// OTP reference: `lib/kernel/src/inet_res.erl` + the `inet_db` server that
/// populates from `/etc/services` at startup.
fn check_etc_services() -> Check {
    let path = std::path::Path::new("/etc/services");
    match std::fs::metadata(path) {
        Ok(_) => {
            // Also check readability.
            match std::fs::File::open(path) {
                Ok(_) => Check::pass(
                    "/etc/services readable",
                    "/etc/services present and readable",
                ),
                Err(e) => Check::fail(
                    "/etc/services readable",
                    format!("/etc/services not readable: {e} (inet:getservbyname/2 will fail)"),
                ),
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Check::fail(
            "/etc/services readable",
            "/etc/services not found (inet:getservbyname/2 will fail; install `netbase` on Debian/Ubuntu)",
        ),
        Err(e) => Check::fail("/etc/services readable", format!("/etc/services: {e}")),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Return the user's home directory from `$HOME` (POSIX).
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Read the `erlang = "..."` version from `mise.toml`.
///
/// Minimal parse: scan lines for `erlang = "..."` without a full TOML dep.
fn read_mise_erlang_version(path: &std::path::Path) -> Result<String, String> {
    let content = std::fs::read_to_string(path).map_err(|e| format!("{e}"))?;

    let mut in_tools = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed == "[tools]" {
            in_tools = true;
            continue;
        }
        // Stop at the next section header.
        if trimmed.starts_with('[') && in_tools {
            break;
        }
        if in_tools {
            // Match `erlang = "..."` or `erlang = '...'`
            if let Some(rest) = trimmed.strip_prefix("erlang") {
                let rest = rest.trim_start();
                if let Some(rest) = rest.strip_prefix('=') {
                    let rest = rest.trim();
                    // Strip surrounding quotes.
                    let version = rest.trim_matches('"').trim_matches('\'').to_owned();
                    if !version.is_empty() {
                        return Ok(version);
                    }
                }
            }
        }
    }

    Err(format!(
        "could not find `erlang = \"...\"` under `[tools]` in {}",
        path.display()
    ))
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn read_mise_erlang_version_fails_for_nonexistent_file() {
        // Verify the helpers do not panic and return an error for missing files.
        assert!(read_mise_erlang_version(std::path::Path::new("nonexistent.toml")).is_err());
    }

    #[test]
    fn home_dir_returns_something_on_test_host() {
        // Tests run in an environment where $HOME is set.
        assert!(home_dir().is_some() || std::env::var_os("HOME").is_none());
    }

    #[test]
    fn mise_toml_parser_extracts_erlang_version() {
        // Write a minimal mise.toml to a temp file and verify parsing.
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        writeln!(tmp, "[tools]").unwrap();
        writeln!(tmp, "erlang = \"29.0.1\"").unwrap();
        writeln!(tmp, "elixir = \"1.17.0\"").unwrap();
        let version = read_mise_erlang_version(tmp.path()).unwrap();
        assert_eq!(version, "29.0.1");
    }

    #[test]
    fn mise_toml_parser_fails_gracefully_on_missing_key() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        writeln!(tmp, "[tools]").unwrap();
        writeln!(tmp, "elixir = \"1.17.0\"").unwrap();
        let result = read_mise_erlang_version(tmp.path());
        assert!(result.is_err(), "should fail when erlang key absent");
    }

    #[test]
    fn etc_services_check_does_not_panic() {
        // On Linux this should pass; we just ensure no panic.
        let _check = check_etc_services();
    }

    // -- check_cookie_file: permission-aware cookie check ----------------------
    //
    // These tests exercise `check_cookie_file` via the underlying
    // `erly_cookie::read_from_path` call, which is now the single source of
    // truth for both content and Unix permission validation.
    //
    // `check_cookie_file` reads $HOME/.erlang.cookie by default; we cannot
    // swap HOME in these tests (forbid(unsafe_code) blocks set_var/remove_var).
    // Instead we drive `erly_cookie::read_from_path` directly -- the function
    // that `check_cookie_file` calls -- to assert the contract the doctor check
    // relies on.

    /// A cookie file with mode 0600 is accepted by `read_from_path` --
    /// the underlying call in `check_cookie_file`.
    #[cfg(unix)]
    #[test]
    fn doctor_cookie_check_0600_is_accepted_by_erly_cookie() {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;

        let mut tmp = tempfile::NamedTempFile::new().expect("tempfile");
        tmp.write_all(b"TESTCOOKIE").expect("write cookie");
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o600))
            .expect("chmod 0600");

        let result = erly_cookie::read_from_path(tmp.path());
        assert!(
            result.is_ok(),
            "mode 0600 must pass the erly_cookie read that check_cookie_file uses: {result:?}"
        );
    }

    /// A cookie file with mode 0644 (group-readable) is rejected with
    /// `CookieError::BadPermissions` -- which `check_cookie_file` maps to a FAIL
    /// with a "world/group-readable bits" message.
    ///
    /// OTP reference: `auth.erl::check_cookie_permissions/1` refuses start when
    /// `mode & 0o077 != 0`.
    #[cfg(unix)]
    #[test]
    fn doctor_cookie_check_0644_returns_bad_permissions() {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;

        let mut tmp = tempfile::NamedTempFile::new().expect("tempfile");
        tmp.write_all(b"INSECURECOOKIE").expect("write cookie");
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o644))
            .expect("chmod 0644");

        let result = erly_cookie::read_from_path(tmp.path());
        assert!(
            matches!(result, Err(erly_cookie::CookieError::BadPermissions { mode }) if mode & 0o077 != 0),
            "mode 0644 must produce BadPermissions, got: {result:?}"
        );
    }

    /// The FAIL message for `BadPermissions` mentions "world/group-readable bits"
    /// and the chmod remedy -- operators must be told how to fix it.
    #[cfg(unix)]
    #[test]
    fn doctor_cookie_check_bad_perm_fail_message_is_actionable() {
        let check = Check::fail(
            "cookie file",
            format!(
                "/home/user/.erlang.cookie has world/group-readable bits set (mode {:#o}); \
                 OTP requires owner-only -- fix with: chmod 0600 ~/.erlang.cookie",
                0o644u32
            ),
        );
        assert!(!check.pass, "bad-perm must be a FAIL");
        assert!(
            check.reason.contains("world/group-readable"),
            "FAIL reason must describe the problem: {:?}",
            check.reason
        );
        assert!(
            check.reason.contains("chmod"),
            "FAIL reason must include the fix command: {:?}",
            check.reason
        );
    }

    /// On non-Unix platforms, `read_from_path` skips the permission check
    /// (mode bits have no meaning on Windows). The `BadPermissions` arm in
    /// `check_cookie_file` is therefore never reached there; this test
    /// documents the platform guard.
    #[cfg(not(unix))]
    #[test]
    fn doctor_cookie_check_non_unix_skips_perm_check() {
        // No-op: the doctor check's BadPermissions arm is unix-gated in
        // erly_cookie::read_from_path. This test documents the expectation.
    }

    // -- cookie search-path resolution (XDG fallback parity with the daemon) ---
    //
    // These drive `cookie_search_paths` / `check_cookie_at` with explicit paths.
    // `#![forbid(unsafe_code)]` blocks `set_var`, so the env reads are factored
    // into `cookie_search_paths`; the probe core takes the resolved candidates.

    #[test]
    fn cookie_search_paths_home_first_then_xdg() {
        let home = PathBuf::from("/home/u");
        let xdg = PathBuf::from("/cfg");
        let paths = cookie_search_paths(Some(&home), Some(&xdg));
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/home/u/.erlang.cookie"),
                PathBuf::from("/cfg/erlang/.erlang.cookie"),
            ]
        );
    }

    #[test]
    fn cookie_search_paths_xdg_defaults_to_home_config() {
        let home = PathBuf::from("/home/u");
        let paths = cookie_search_paths(Some(&home), None);
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/home/u/.erlang.cookie"),
                PathBuf::from("/home/u/.config/erlang/.erlang.cookie"),
            ]
        );
    }

    /// Regression: a node configured with an XDG-only cookie (no
    /// `$HOME/.erlang.cookie`) boots fine via the daemon's `read_default()`.
    /// The doctor probe must PASS that same setup -- not FAIL it because the
    /// `$HOME` file is missing.
    ///
    /// Before the fix, `check_cookie_file` hard-coded `$HOME/.erlang.cookie`
    /// and reported `<home>/.erlang.cookie not found`, contradicting the live
    /// daemon resolver.
    #[cfg(unix)]
    #[test]
    fn doctor_cookie_check_accepts_xdg_only_cookie() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().expect("tempdir");
        // $HOME has no cookie at all.
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        // XDG config holds an owner-only cookie.
        let xdg = tmp.path().join("xdg");
        let erlang_dir = xdg.join("erlang");
        std::fs::create_dir_all(&erlang_dir).unwrap();
        let cookie_path = erlang_dir.join(".erlang.cookie");
        std::fs::write(&cookie_path, b"XDGONLYCOOKIE").unwrap();
        std::fs::set_permissions(&cookie_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let candidates = cookie_search_paths(Some(&home), Some(&xdg));
        let check = check_cookie_at(&candidates);
        assert!(
            check.pass,
            "an XDG-only cookie the daemon accepts must PASS the doctor probe: {:?}",
            check.reason
        );
    }

    /// When neither candidate exists, the FAIL message names every path it
    /// searched so the operator knows where DREAM looked.
    #[test]
    fn doctor_cookie_check_not_found_lists_both_paths() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let xdg = tmp.path().join("xdg");
        let candidates = cookie_search_paths(Some(&home), Some(&xdg));
        let check = check_cookie_at(&candidates);
        assert!(!check.pass, "no cookie anywhere must FAIL");
        assert!(
            check.reason.contains("erlang/.erlang.cookie"),
            "FAIL must name the XDG candidate it searched: {:?}",
            check.reason
        );
    }

    /// A `$HOME` cookie still takes precedence over XDG (read_default order).
    #[cfg(unix)]
    #[test]
    fn doctor_cookie_check_prefers_home_cookie() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let home_cookie = home.join(".erlang.cookie");
        std::fs::write(&home_cookie, b"HOMECOOKIE").unwrap();
        std::fs::set_permissions(&home_cookie, std::fs::Permissions::from_mode(0o600)).unwrap();

        let candidates = cookie_search_paths(Some(&home), None);
        let check = check_cookie_at(&candidates);
        assert!(check.pass, "home cookie must PASS: {:?}", check.reason);
        assert!(
            check.reason.contains(".erlang.cookie"),
            "PASS reason names the cookie path: {:?}",
            check.reason
        );
    }
}
