//! Two-node differential: remote pids, ports and references in compiled code,
//! against pinned OTP 29.0.5.
//!
//! # What it proves
//!
//! A pid, port or reference that arrives from another node is a different term
//! than a local one, so each type test has a second, remote case. The
//! `remote_identity_probe` fixture fetches one of each from a constant OTP peer
//! and classifies them with compiled guards and BIFs, repeating long enough for
//! a tiered VM to run the code both interpreted and natively compiled. It also
//! checks `node/1`, self-equality and the textual forms of `pid_to_list/1`,
//! `port_to_list/1` and `ref_to_list/1` (`erl_printf_term.c`), whose channel
//! number is VM-local and therefore compared only as non-zero.
//!
//! The node under test starts distribution with `net_kernel:start/1` from a
//! non-distributed launch, so the run also covers the on-demand bring-up that
//! OTP's `inet_tcp_dist` would otherwise perform through `prim_inet`.
//!
//! # Topology
//!
//! One OTP peer on a private EPMD is the constant remote node. The node under
//! test is OTP `erl` for the reference and `dreamvm erl` for DREAM.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};

#[allow(unused_imports)]
use crate::support;

struct PeerGuard(Child);

impl PeerGuard {
    fn start(otp_root: &Path, epmd_port: u16, node: &str, cookie: &str) -> Self {
        let peer = Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-sname",
                node,
                "-setcookie",
                cookie,
                "-eval",
                "receive stop -> halt() end.",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the OTP peer");
        Self(peer)
    }
}

impl Drop for PeerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Runs one node under test to completion and returns its `ID=` line.
fn identity_line(mut command: Command, who: &str) -> String {
    let output = command
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("run the {who} node: {e}"));
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("ID="))
        .map(str::to_owned)
        .unwrap_or_else(|| {
            panic!(
                "{who} produced no ID= line ({}):\nstdout: {stdout}\nstderr: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            )
        })
}

#[test]
fn remote_identities_classify_and_print_like_otp() {
    let otp = support::otp_root().expect("requires the mise-pinned OTP 29.0.5");
    let fixtures = tempfile::tempdir().expect("fixture directory");
    std::fs::write(
        fixtures.path().join("remote_identity_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("remote_identity_probe"),
    )
    .expect("write the probe fixture");

    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(&otp, epmd_port).expect("private EPMD");
    let cookie = "remote_identity_cookie";
    let _peer = PeerGuard::start(&otp, epmd_port, "identity_peer", cookie);

    // Wait for the peer to register, using the peer's own host name.
    let deadline = Instant::now() + Duration::from_secs(15);
    let peer_node = loop {
        let names = Command::new(otp.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-eval",
                "{ok,H}=inet:gethostname(), {ok,Ns}=net_adm:names(), \
                 [io:format(\"PEER=identity_peer@~s~n\",[H]) || {\"identity_peer\",_} <- Ns], \
                 halt().",
            ])
            .stdin(Stdio::null())
            .output()
            .expect("query EPMD");
        let text = String::from_utf8_lossy(&names.stdout).into_owned();
        if let Some(node) = text.lines().find_map(|l| l.strip_prefix("PEER=")) {
            break node.to_owned();
        }
        assert!(Instant::now() < deadline, "the OTP peer never registered");
        std::thread::sleep(Duration::from_millis(100));
    };

    let eval = |name: &str| {
        format!(
            "{{ok,_}}=net_kernel:start([{name},shortnames]), \
             pong=net_adm:ping('{peer_node}'), \
             io:format(\"ID=~w~n\",[remote_identity_probe:run('{peer_node}')]), \
             halt()."
        )
    };
    let mut lines = Vec::new();
    for (who, name, binary, prefix) in [
        ("OTP", "identity_otp", otp.join("bin/erl"), None),
        ("DREAM", "identity_dream", support::dream_bin(), Some("erl")),
    ] {
        let mut command = Command::new(binary);
        command.args(prefix);
        command
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAMVM_OTP_ROOT", &otp)
            .env("RUST_LOG", "off")
            .args(["-noshell", "-setcookie", cookie, "-pa"])
            .arg(fixtures.path())
            .args(["-eval", &eval(name)]);
        lines.push(identity_line(command, who));
    }

    let expected = "[{classified,[{pid,true,false,false},{port,false,true,false},\
                    {reference,false,false,true}]},{nodes,[true,true,true]},\
                    {equal,[true,true,true]},{text,[{pid,true,[48],[48]},{port,true},\
                    {reference,true,3}]}]";
    assert_eq!(
        lines[0], expected,
        "OTP sanity: the probe measures what it claims"
    );
    assert_eq!(
        lines[1], lines[0],
        "DREAM must classify and print remote identities as OTP does"
    );
}
