//! Pinned-OTP producer for the `dreamvm-messaging` wire transcript.
//!
//! The escript captures actual messages from `gen`, process monitors,
//! `gen_server`, `pg`, and `net_kernel`, plus an `undef` exception stack.
//! Opaque identities vary on every run, so verification compares a stable
//! protocol projection rather than requiring byte-identical pids, refs, and
//! connection ids.

use std::process::Command;

use super::{mise_available, mise_in_workspace, verify_resolved_otp_version, workspace_root};

const FIXTURE_DIR: &str = "crates/dreamvm-messaging/tests/fixtures";
const SOURCE: &str = "messaging_oracle.escript";
const OUTPUT: &str = "messaging_oracle.etf";
const PROVENANCE: &str = ".provenance.toml";

/// Regenerate the committed ETF transcript with the pinned OTP toolchain.
pub fn gen_messaging_oracle() -> Result<(), String> {
    let root = checked_root()?;
    let fixture_dir = root.join(FIXTURE_DIR);
    let source = fixture_dir.join(SOURCE);
    let output = fixture_dir.join(OUTPUT);
    run_escript(&root, &source, &[output.as_os_str()])?;
    eprintln!(
        "gen-messaging-oracle: wrote {} from pinned OTP",
        output.display()
    );
    Ok(())
}

/// Compare the committed transcript's stable protocol projection to a fresh
/// live capture without changing the worktree.
pub(crate) fn verify_messaging_oracle() -> Result<(), String> {
    let root = checked_root()?;
    let fixture_dir = root.join(FIXTURE_DIR);
    let source = fixture_dir.join(SOURCE);
    let output = fixture_dir.join(OUTPUT);
    run_escript(
        &root,
        &source,
        [std::ffi::OsStr::new("--verify"), output.as_os_str()].as_slice(),
    )?;
    eprintln!(
        "gen-messaging-oracle (verify): {} matches the live OTP protocol projection",
        output.display()
    );
    Ok(())
}

fn checked_root() -> Result<std::path::PathBuf, String> {
    let root = workspace_root()?;
    if !mise_available(&root) {
        return Err("mise not found on PATH; install it and run `mise install`".to_string());
    }
    let pinned = verify_resolved_otp_version(&root)?;
    let provenance_path = root.join(FIXTURE_DIR).join(PROVENANCE);
    let provenance = std::fs::read_to_string(&provenance_path)
        .map_err(|e| format!("reading {}: {e}", provenance_path.display()))?;
    let provenance: toml::Value = toml::from_str(&provenance)
        .map_err(|e| format!("parsing {}: {e}", provenance_path.display()))?;
    let recorded = provenance
        .get("otp_version")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| format!("{} is missing otp_version", provenance_path.display()))?;
    if recorded != pinned {
        return Err(format!(
            "messaging oracle provenance records OTP {recorded}, but mise.toml pins {pinned}; \
             regenerate the transcript and update {}",
            provenance_path.display()
        ));
    }
    Ok(root)
}

fn run_escript(
    workspace_root: &std::path::Path,
    source: &std::path::Path,
    args: &[&std::ffi::OsStr],
) -> Result<(), String> {
    // The transcript boots a real distributed node (`net_kernel:start/1`),
    // which needs epmd. Start it best-effort: `epmd -daemon` is a no-op when
    // epmd is already running, and if epmd is absent the escript's own
    // `econnrefused` is the clearer error. Without this, CI on a fresh node
    // (no epmd) fails the messaging transcript with a confusing inet_tcp
    // register/listen error.
    let _ = Command::new("epmd").arg("-daemon").output();
    let mut command = mise_in_workspace(workspace_root);
    command
        .args(["exec", "--", "escript"])
        .arg(source)
        .args(args);
    let output = command
        .output()
        .map_err(|e| format!("spawning {}: {e}", source.display()))?;
    if !output.status.success() {
        return Err(format!(
            "{} failed (exit {}):\n{}{}",
            source.display(),
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}
