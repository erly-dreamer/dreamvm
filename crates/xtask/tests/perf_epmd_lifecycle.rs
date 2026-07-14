//! Static lifecycle contract for performance-rig EPMD processes.

use std::fs;
use std::path::Path;

const PERF_RIGS: &[&str] = &[
    "scripts/perf-dist-throughput.sh",
    "scripts/perf-app-latency.sh",
];

#[test]
fn performance_rigs_keep_private_epmd_in_their_process_group() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");

    for relative in PERF_RIGS {
        let path = root.join(relative);
        let source = fs::read_to_string(&path).unwrap_or_else(|error| {
            panic!("could not read {}: {error}", path.display());
        });
        let daemonized_epmd = source.lines().any(|line| {
            let command = line.split('#').next().unwrap_or_default();
            command.contains("epmd") && command.contains("-daemon")
        });

        assert!(
            !daemonized_epmd,
            "{relative} must run its private EPMD in the foreground so cancellation can reap it"
        );
        assert!(
            source.contains("EPMD_PID=$!"),
            "{relative} must retain the foreground EPMD child PID"
        );
        let cleanup = source
            .split_once("cleanup() {")
            .and_then(|(_, rest)| rest.split_once("trap cleanup EXIT"))
            .map(|(body, _)| body)
            .unwrap_or_else(|| panic!("{relative} must have an EXIT cleanup trap"));
        assert!(
            cleanup.contains("$EPMD_PID") || source.contains("PIDS+=( \"$EPMD_PID\" )"),
            "{relative} cleanup must track the EPMD child"
        );
        assert!(
            cleanup.contains("wait \"$pid\"") || cleanup.contains("wait \"$p\""),
            "{relative} cleanup must wait for tracked children"
        );
    }
}
