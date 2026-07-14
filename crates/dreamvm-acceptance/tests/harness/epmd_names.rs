//! Query the private EPMD's registered-node set via the `epmd -names` CLI.
//!
//! `epmd -names` connects to the daemon on the standard port and prints one
//! line per registered node: `name <short-name> at port <P>`. This is the
//! cluster-formation oracle: after the three daemons boot, all three short
//! names must appear, each with its dist port. After a `kill -9`, the dead
//! node's registration drops (the daemon's abrupt death closes its EPMD
//! connection; EPMD reaps the registration), so it disappears from `-names`.
//!
//! Talking to EPMD via its own CLI (rather than a hand-rolled `NAMES_REQ`)
//! keeps the harness honest: it is the same tool an operator runs, against the
//! same daemon the DREAM nodes registered with.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use super::{otp_executable, require_otp};

/// Parse the short node names EPMD currently lists. Each `-names` line looks
/// like: `name n1 at port 38201`. We return the set of `name` tokens.
///
/// `port` is the harness's private EPMD port. The daemons register with a
/// private EPMD on an ephemeral port, so `-names` must target that port rather
/// than the well-known 4369.
fn registered_short_names(epmd: &Path, port: u16) -> BTreeSet<String> {
    let out = std::process::Command::new(epmd)
        .arg("-port")
        .arg(port.to_string())
        .arg("-names")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let mut names = BTreeSet::new();
    if let Ok(o) = out {
        let text = String::from_utf8_lossy(&o.stdout);
        for line in text.lines() {
            let toks: Vec<&str> = line.split_whitespace().collect();
            // `name <NAME> at port <P>`
            if let (Some(&"name"), Some(name)) = (toks.first(), toks.get(1)) {
                names.insert(name.to_string());
            }
        }
    }
    names
}

/// The short name of a `name@host` node (the part before `@`).
pub fn short_name(node: &str) -> &str {
    node.split('@').next().unwrap_or(node)
}

/// Poll until every short name in `expected` is registered, or the deadline
/// elapses. Returns the final observed set (the caller asserts on it for a
/// useful diff on failure).
pub fn wait_all_registered(expected: &[&str], port: u16, timeout: Duration) -> BTreeSet<String> {
    let otp = require_otp("EPMD registration query")
        .expect("a running acceptance cluster already selected OTP");
    let epmd = otp_executable(&otp, "epmd");
    let want: BTreeSet<String> = expected.iter().map(|n| short_name(n).to_string()).collect();
    let deadline = Instant::now() + timeout;
    loop {
        let have = registered_short_names(&epmd, port);
        if want.is_subset(&have) {
            return have;
        }
        if Instant::now() >= deadline {
            return have;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// Poll until `gone` is no longer registered, or the deadline elapses. Returns
/// the final observed set.
pub fn wait_unregistered(gone: &str, port: u16, timeout: Duration) -> BTreeSet<String> {
    let otp = require_otp("EPMD registration query")
        .expect("a running acceptance cluster already selected OTP");
    let epmd = otp_executable(&otp, "epmd");
    let target = short_name(gone).to_string();
    let deadline = Instant::now() + timeout;
    loop {
        let have = registered_short_names(&epmd, port);
        if !have.contains(&target) {
            return have;
        }
        if Instant::now() >= deadline {
            return have;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}
