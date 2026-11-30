//! Rust tests for the job lease, run by `dreamvm test` (or `cargo test` in
//! this directory).
//!
//! - `SimCluster` plays the three-node story on simulated nodes and checks
//!   the outcome for several seeds.
//! - `#[dreamvm_test::test(sim)]` runs the walkthrough timeline on one
//!   simulated node under several scheduling seeds and requires identical
//!   results.
//! - `assert_matches_otp` runs the same timeline on DREAM and on the pinned
//!   OTP and requires the same result.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use dreamvm_test::toolchain::OtpInstallation;
use dreamvm_test::{Atom, OwnedTerm, SimCluster, SimVm, Vm};

/// Compiles `../src/*.erl` once per test binary with the pinned OTP `erlc`,
/// so the tests always load the same code as `dreamvm run`.
fn lease_beams() -> &'static [Vec<u8>] {
    static BEAMS: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    BEAMS.get_or_init(|| {
        let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../src");
        let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("lease_sim_ebin");
        std::fs::create_dir_all(&out).expect("create output directory");
        let modules = [
            "job_lease_buggy",
            "job_lease_fenced",
            "lease_cluster",
            "lease_sim_suite",
        ];
        let erlc = OtpInstallation::discover()
            .expect("pinned OTP")
            .executable("erlc")
            .expect("erlc");
        let mut erlc = Command::new(erlc);
        erlc.arg("-o")
            .arg(&out)
            .args(modules.map(|m| src.join(format!("{m}.erl"))))
            .stdin(Stdio::null());
        assert!(run_bounded(erlc, Duration::from_secs(60)), "erlc failed");
        modules
            .map(|m| std::fs::read(out.join(format!("{m}.beam"))).expect("read .beam"))
            .to_vec()
    })
}

/// Runs `command` and reports whether it succeeded, killing it if it is
/// still running after `limit`.
fn run_bounded(mut command: Command, limit: Duration) -> bool {
    let mut child = command.spawn().expect("start command");
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().expect("wait for command") {
            return status.success();
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{command:?} did not finish within {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Runs `lease_sim_suite:<scenario>()` on node_a with workers on node_b and node_c.
fn run_scenario(scenario: &str, seed: u64) -> OwnedTerm {
    let mut cluster = SimCluster::new(&["node_a", "node_b", "node_c"], 2, seed);
    for beam in lease_beams() {
        cluster.load_beam(beam).expect("load module on every node");
    }
    for peer in ["node_b", "node_c"] {
        let started: Atom = cluster
            .call_on(peer, "lease_sim_suite", "start_peer", &[] as &[Atom], 1_000)
            .expect("start worker");
        assert_eq!(started.as_str(), "ok");
    }
    cluster
        .call_on(
            "node_a",
            "lease_sim_suite",
            scenario,
            &[] as &[Atom],
            50_000,
        )
        .expect("scenario finishes")
}

#[test]
fn unfenced_lease_lets_two_workers_commit_after_a_one_way_split() {
    type SplitBrain = (Atom, (Atom, Vec<(Atom, i64)>));
    for seed in [1, 2, 3] {
        let outcome: SplitBrain = run_scenario("run_buggy_cluster", seed).decode().unwrap();
        let (error, (split_brain, commits)) = outcome;
        assert_eq!(
            (error.as_str(), split_brain.as_str()),
            ("error", "split_brain")
        );
        let writers: Vec<_> = commits.iter().map(|(n, e)| (n.as_str(), *e)).collect();
        assert_eq!(
            writers,
            [("node_c@sim", 2), ("node_b@sim", 1)],
            "seed {seed}"
        );
    }
}

#[test]
fn fenced_lease_gives_every_expected_reply_in_the_same_split() {
    // `run_fenced_story/0` checks each reply, including the disk-full
    // refusal and the stale-epoch refusal, and returns `ok` only if all match.
    for seed in [1, 2, 3] {
        let outcome: Atom = run_scenario("run_fenced_story", seed).decode().unwrap();
        assert_eq!(outcome.as_str(), "ok", "seed {seed}");
    }
}

/// The same timeline on one simulated node for four scheduling seeds: the
/// attribute fails the test if any two runs return different values.
#[dreamvm_test::test(sim, value, schedulers = 2, seeds = 4)]
fn walkthrough_timeline_is_schedule_invariant(sim: &mut SimVm) -> OwnedTerm {
    for beam in lease_beams() {
        sim.load_beam(beam).expect("load module");
    }
    let args = [
        Atom::from_static("job_lease_fenced"),
        Atom::from_static("split"),
    ];
    sim.call("lease_sim_suite", "timeline", &args, 10_000)
        .expect("timeline runs")
}

#[test]
fn fenced_timeline_matches_otp() {
    let mut vm = Vm::new();
    for beam in lease_beams() {
        vm.load_beam(beam).expect("load module");
    }
    let args = ["job_lease_fenced", "split"].map(|a| OwnedTerm::from_atom(Atom::from_static(a)));
    let result = vm
        .assert_matches_otp("lease_sim_suite", "timeline", &args)
        .expect("both runtimes return");

    type Timeline = ((Atom, i64), (Atom, (Atom, i64, i64)), Vec<(Atom, i64)>);
    let ((granted, c_epoch), (error, (stale, b_epoch, current)), commits): Timeline =
        result.decode().unwrap();
    assert_eq!((granted.as_str(), c_epoch), ("granted", 2));
    assert_eq!((error.as_str(), stale.as_str()), ("error", "stale_epoch"));
    assert_eq!((b_epoch, current), (1, 2));
    let writers: Vec<_> = commits.iter().map(|(w, e)| (w.as_str(), *e)).collect();
    assert_eq!(writers, [("worker_c", 2)]);
}
