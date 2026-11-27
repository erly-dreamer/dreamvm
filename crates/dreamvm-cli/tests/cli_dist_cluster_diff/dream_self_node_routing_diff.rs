//! Live-node differential for self-directed distribution work.
//!
//! The committed real BEAM fixture runs in a named node under both pinned C
//! BEAM and DREAM. Separate bounded subprocesses keep the connect and stale-pid
//! monitor cases independent, then prove the node, net kernel, file server,
//! kernel supervisor, and application controller remain usable.
//!
//! OTP references:
//! - `lib/kernel/src/net_kernel.erl` replies `true` to a connect request whose
//!   target equals `node()` without entering connection setup.
//! - `erts/emulator/beam/bif.c::monitor` resolves an external pid whose
//!   distribution entry is `erts_this_dist_entry` with an immediate `noproc`
//!   DOWN.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_test::toolchain::{OtpInstallation, SpawnedEpmd};

const WALL: Duration = Duration::from_secs(30);
const CONNECT_EXPECTED: &str = "[{connect_self,true},\
{connected_set_unchanged,true},{self_absent_from_peers,true},\
{node_alive,true},{net_kernel_alive,true},{file_server_alive,true},\
{file_server_roundtrip,true},{kernel_sup_alive,true},\
{application_controller_alive,true}]";
const MONITOR_EXPECTED: &str = "[{monitor_noproc,true},\
{monitor_tag_noproc,true},{monitor_state_empty,true},\
{connected_set_unchanged,true},{self_absent_from_peers,true},\
{node_alive,true},{net_kernel_alive,true},{file_server_alive,true},\
{file_server_roundtrip,true},{kernel_sup_alive,true},\
{application_controller_alive,true}]";

fn compact_term(output: &str) -> String {
    output
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect()
}

fn otp_command(
    otp: &OtpInstallation,
    epmd_port: u16,
    fixture_dir: &Path,
    node: &str,
    function: &str,
) -> Command {
    let expression = format!("io:format(\"~0p~n\", [self_node_routing:{function}()]), halt(0).");
    let mut command = Command::new(otp.executable("erl").expect("pinned erl"));
    command
        .args(["+S", "1:1", "-sname", node, "-setcookie", "selfroute"])
        .args(["-noshell", "-noinput", "-boot", "no_dot_erlang", "-pz"])
        .arg(fixture_dir)
        .args(["-eval", &expression])
        .env("ERL_EPMD_PORT", epmd_port.to_string());
    command
}

fn dream_command(
    otp: &OtpInstallation,
    epmd_port: u16,
    fixture_dir: &Path,
    node: &str,
    function: &str,
) -> Command {
    let expression = format!("io:format(\"~0p~n\", [self_node_routing:{function}()]), halt(0).");
    let mut command = Command::new(support::dream_bin());
    command
        .arg("erl")
        .args(["+S", "1:1", "-sname", node, "-setcookie", "selfroute"])
        .args(["-noshell", "-noinput", "-boot", "no_dot_erlang", "-pz"])
        .arg(fixture_dir)
        .args(["-eval", &expression])
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn assert_run(run: &support::Run, engine: &str, function: &str, expected: &str) {
    assert!(
        !run.timed_out,
        "{engine} self_node_routing:{function}/0 exceeded {WALL:?}\n\
         stdout:\n{}\nstderr:\n{}",
        run.stdout, run.stderr,
    );
    assert!(
        run.status.success(),
        "{engine} self_node_routing:{function}/0 failed: {:?}\n\
         stdout:\n{}\nstderr:\n{}",
        run.status,
        run.stdout,
        run.stderr
    );
    assert_eq!(
        compact_term(&run.stdout),
        expected,
        "{engine} self_node_routing:{function}/0 contract drifted"
    );
}

fn assert_case(function: &str, expected: &str, otp_name: &str, dream_name: &str) {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let (epmd, epmd_port) = SpawnedEpmd::start_on_free_port(&otp, 5)
        .expect("start private EPMD for self-node differential");
    let fixture = dreamvm_test_support::fixtures::fixture_path("self_node_routing");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");

    let oracle = support::run_bounded(
        otp_command(&otp, epmd_port, fixture_dir, otp_name, function),
        WALL,
    );
    assert_run(&oracle, "C BEAM", function, expected);

    let dream = support::run_bounded(
        dream_command(&otp, epmd_port, fixture_dir, dream_name, function),
        WALL,
    );
    assert_run(&dream, "DREAM", function, expected);
    assert_eq!(
        compact_term(&dream.stdout),
        compact_term(&oracle.stdout),
        "DREAM self_node_routing:{function}/0 diverged from canonical C BEAM"
    );

    drop(epmd);
}

#[test]
fn connect_to_self_matches_canonical_otp() {
    assert_case(
        "connect_case",
        CONNECT_EXPECTED,
        "selfrouteoc",
        "selfroutedc",
    );
}

#[test]
fn stale_same_node_monitor_matches_canonical_otp() {
    assert_case(
        "monitor_case",
        MONITOR_EXPECTED,
        "selfrouteom",
        "selfroutedm",
    );
}
