//! `dreamvm cluster` probes.

#[allow(unused_imports)]
use crate::support;

use predicates::prelude::*;
use support::cli::dreamvm_cli;

// ---------------------------------------------------------------------------
// `cluster` subcommand (v0.5 Z1)
// ---------------------------------------------------------------------------

#[test]
fn cluster_ping_unreachable_peer_reports_pang() {
    // No peer is listening, so the dial fails: `cluster ping` prints `pang`
    // (the net_adm:ping value) and uses the unreachable exit class, never a
    // panic. Self-contained: it does not require EPMD to be running because the
    // EPMD lookup itself failing is a connect failure -> pang.
    dreamvm_cli()
        .args([
            "cluster",
            "ping",
            "definitely_not_running@127.0.0.1",
            "--cookie",
            "x",
        ])
        .assert()
        .code(1)
        .stdout(predicate::str::contains("pang"));
}

#[test]
fn cluster_probes_validate_epmd_address() {
    for subcommand in ["ping", "nodes", "status"] {
        dreamvm_cli()
            .args([
                "cluster",
                subcommand,
                "peer@127.0.0.1",
                "--cookie",
                "x",
                "--epmd-address",
                "not-a-socket-address",
            ])
            .assert()
            .code(2)
            .stderr(predicate::str::contains("--epmd-address must be"));
    }
}
