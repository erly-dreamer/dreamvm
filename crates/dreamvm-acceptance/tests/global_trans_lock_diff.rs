//! Cross-node `global:set_lock` / `global:trans` serialisation, differentially
//! against a real C BEAM node in the same live cluster.
//!
//! # What this proves (when green)
//!
//! `global:trans/2,3,4` is the lock-based transaction primitive OTP's
//! `dist_ac` rides for distributed-application takeover
//! (`lib/kernel/src/dist_ac.erl:130-145`, `:203-206`). A transaction is only
//! worth anything if the lock underneath it genuinely SERIALISES: a lock that
//! is granted to two contenders at once is far worse than one that refuses,
//! because every caller's invariant then breaks silently.
//!
//! These gates drive the real protocol -- `gen_server:multi_call(Nodes,
//! global_name_server, {set_lock, Id})` and `{del_lock, Id}`
//! (`global.erl:1765-1782`, `:658-665`) -- over real distribution sockets and
//! assert the three properties takeover depends on:
//!
//! 1. **Contention is refused.** While one node holds `{Res, NodeA}`, a second
//!    node asking for `{Res, NodeB}` with `Retries = 0` is answered `false`,
//!    and `global:trans` over the same id returns `aborted`. OTP's
//!    `can_set_lock/1` (`global.erl:2098-2106`) returns `false` when the row's
//!    `LockRequesterId` differs.
//! 2. **The same requester shares.** Asking again under the HOLDER's requester
//!    id is granted (`can_set_lock/1` returns `{true, PidRefs}`). Without this
//!    check a green "contention is refused" result could equally mean the lock
//!    was never granted to anyone.
//! 3. **A dead holder's node frees the lock.** When the node holding a lock
//!    disappears mid-transaction, the survivors drop its rows and the lock
//!    becomes grantable again. This is the failover case: a takeover that
//!    could never acquire a lock stranded by a crashed peer would deadlock the
//!    cluster instead of failing over.
//!
//! # Differential gate (ADR 0008)
//!
//! The cluster contains BOTH a DREAM daemon and a genuine C BEAM node from the
//! pinned OTP, registered against the same embedded EPMD. Every contention
//! scenario is driven in both directions -- DREAM holding while C BEAM
//! contends, and C BEAM holding while DREAM contends -- and both must answer
//! identically. The C BEAM node is the live oracle, so there is no committed
//! expectation to drift: if DREAM's `global_name_server` ever answered
//! `{set_lock, ...}` differently from OTP's, the two directions would disagree.
//!
//! This also exercises the DREAM<->C BEAM lock protocol on the wire, which is
//! what a mixed cluster running a distributed application actually needs.
//!
//! # Harness
//!
//! [`harness::cluster_lab::ClusterLab`] boots the daemons and the C BEAM peer
//! on one shared embedded EPMD; `compile_fixture` materialises the
//! `global_lock_probe` driver onto every node's code path from committed
//! `.erl` source using the pinned `erlc`.
//!
//! # Self-skip convention
//!
//! Returns green (printing why) when the pinned OTP or the `dreamvm` binary is
//! unavailable, or when the cluster never forms (a sandboxed-loopback box). A
//! cluster that forms and then disagrees FAILS.

mod harness;

use std::path::{Path, PathBuf};
use std::time::Duration;

use harness::cluster_lab::{ClusterLab, NodeSpec, compile_fixture};

/// A throwaway directory removed on drop. Holds the compiled probe ebin for
/// the nodes' whole life, so it must outlive the [`ClusterLab`].
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("dreamvm-{tag}-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create probe temp dir");
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Compile the committed probe source with the pinned `erlc`. `None` means the
/// toolchain is absent and the caller self-skips.
fn probe_ebin(dir: &Path) -> Option<PathBuf> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/global_trans/global_lock_probe.erl");
    compile_fixture(&src, &dir.join("ebin"))
}

/// Extract the first `Atom(Atom { inner: "X" })` from a printed reply term.
///
/// The control plane prints the decoded reply in Rust `Debug` form, so a bare
/// boolean answer arrives as `Atom(Atom { inner: "true" })`. Matching the atom
/// exactly -- rather than substring-searching the whole line -- keeps `false`
/// from being read as a truthy reply just because some other atom in a larger
/// term happened to contain the letters.
fn atom_reply(printed: &str) -> Option<String> {
    let marker = "Atom(Atom { inner: \"";
    let start = printed.find(marker)? + marker.len();
    let rest = &printed[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

/// `global_lock_probe:F(Res, Peer)` on `node`, returning the reply atom.
fn probe2(lab: &ClusterLab, node: &str, f: &str, res: &str, peer: &str) -> String {
    let printed = lab
        .rpc(node, "global_lock_probe", f, &[res, peer])
        .unwrap_or_else(|e| panic!("{f}({res}, {peer}) on {node} failed: {e}"));
    atom_reply(&printed)
        .unwrap_or_else(|| panic!("{f}({res}, {peer}) on {node} gave no atom: {printed}"))
}

/// Drive one full contention scenario: `holder` takes the lock, `contender` is
/// refused, the same requester id is granted, then the lock is released and the
/// contender succeeds.
///
/// Returns the observed answers so the caller can compare the DREAM-holding and
/// C-BEAM-holding directions against each other.
fn contention_round(
    lab: &ClusterLab,
    holder: &str,
    contender: &str,
    res: &str,
) -> ContentionObservation {
    let granted = probe2(lab, holder, "hold", res, contender);
    assert_eq!(
        granted, "true",
        "{holder} must be granted an uncontended lock {res} over [{holder}, {contender}]"
    );

    let refused = probe2(lab, contender, "try_lock", res, holder);
    let trans = lab
        .rpc(contender, "global_lock_probe", "trans_on", &[res, holder])
        .unwrap_or_else(|e| panic!("trans_on on {contender} failed: {e}"));
    let shared = {
        let printed = lab
            .rpc(
                contender,
                "global_lock_probe",
                "try_lock_as",
                &[res, holder, holder],
            )
            .unwrap_or_else(|e| panic!("try_lock_as on {contender} failed: {e}"));
        atom_reply(&printed).unwrap_or_else(|| panic!("try_lock_as gave no atom: {printed}"))
    };

    let released = {
        let printed = lab
            .rpc(holder, "global_lock_probe", "release", &[res])
            .unwrap_or_else(|e| panic!("release({res}) on {holder} failed: {e}"));
        atom_reply(&printed).unwrap_or_else(|| panic!("release gave no atom: {printed}"))
    };
    assert_eq!(released, "ok", "{holder} must release the lock it holds");
    // The holder's `del_lock` is a synchronous `multi_call` on the holder's own
    // process, but `release/1` only signals it; poll rather than sleep a fixed
    // amount so a slow release does not read as a stuck lock.
    let mut after_release = String::new();
    for _ in 0..40 {
        after_release = probe2(lab, contender, "try_lock", res, holder);
        if after_release == "true" {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }

    ContentionObservation {
        refused,
        aborted: atom_reply(&trans).unwrap_or_default() == "aborted",
        shared,
        after_release,
    }
}

/// What one contention round observed. Compared between the DREAM-holding and
/// C-BEAM-holding directions.
#[derive(Debug, PartialEq, Eq)]
struct ContentionObservation {
    /// `set_lock` under a DIFFERENT requester id while held.
    refused: String,
    /// Whether `global:trans` over the contended id returned `aborted`.
    aborted: bool,
    /// `set_lock` under the HOLDER's requester id while held.
    shared: String,
    /// `set_lock` under a different requester id after release.
    after_release: String,
}

/// Contention is refused, sharing is granted, and release frees the lock --
/// identically whether the holder is a DREAM daemon or a real C BEAM node.
#[test]
#[ignore = "multi-node cluster with a C BEAM peer; run via `cargo test -- --ignored` or `just acceptance`"]
fn global_lock_contention_matches_c_beam() {
    let dream_a = "gtl1@127.0.0.1";
    let dream_b = "gtl2@127.0.0.1";
    let cbeam = "gtlc@127.0.0.1";

    let dir = TempDir::new("global-trans-probe");
    let Some(ebin) = probe_ebin(dir.path()) else {
        return; // compile_fixture printed the skip reason (no pinned erlc).
    };

    let specs = [
        NodeSpec::dream(dream_a).extra_ebins([ebin.clone()]),
        NodeSpec::dream(dream_b)
            .extra_ebins([ebin.clone()])
            .after(Duration::from_secs(2)),
        NodeSpec::cbeam(cbeam)
            .extra_ebins([ebin])
            .after(Duration::from_secs(2)),
    ];

    let Some(lab) = ClusterLab::boot(&specs) else {
        return; // boot() printed the skip reason.
    };

    let _ = lab.await_peer_mesh(dream_a, dream_b, Duration::from_secs(10));

    // The C BEAM node connects on demand; a ping both establishes the link and
    // confirms the cluster formed at all.
    if !lab.ping(dream_a) || !lab.ping(cbeam) {
        eprintln!(
            "SKIP global_lock_contention: the cluster did not answer a ping \
             (likely a sandboxed-loopback environment)."
        );
        return;
    }

    // DREAM<->DREAM: the baseline the distributed-app takeover path runs on.
    let dream_dream = contention_round(&lab, dream_a, dream_b, "res_dd");
    // DREAM holds, C BEAM contends.
    let dream_holds = contention_round(&lab, dream_a, cbeam, "res_dc");
    // C BEAM holds, DREAM contends -- the mirror direction.
    let cbeam_holds = contention_round(&lab, cbeam, dream_a, "res_cd");

    println!("dream/dream: {dream_dream:?}");
    println!("dream holds: {dream_holds:?}");
    println!("cbeam holds: {cbeam_holds:?}");

    // The properties themselves, stated once and asserted for every direction.
    for (label, obs) in [
        ("dream/dream", &dream_dream),
        ("dream holds", &dream_holds),
        ("cbeam holds", &cbeam_holds),
    ] {
        assert_eq!(
            obs.refused, "false",
            "{label}: a DIFFERENT requester must be REFUSED while the lock is \
             held (OTP can_set_lock/1, global.erl:2098-2106). A `true` here \
             means two contenders hold the same lock at once -- the unsound \
             grant every global:trans caller relies on not happening."
        );
        assert!(
            obs.aborted,
            "{label}: global:trans over a contended id must return `aborted` \
             (global.erl:699-707), not run its fun."
        );
        assert_eq!(
            obs.shared, "true",
            "{label}: the HOLDER's own requester id must still be granted \
             (can_set_lock/1 -> {{true, PidRefs}}). A `false` here would mean \
             the refusal above proved nothing about who holds the lock."
        );
        assert_eq!(
            obs.after_release, "true",
            "{label}: releasing the lock must make it grantable again; a lock \
             that is never released deadlocks every later takeover."
        );
    }

    // The differential itself: DREAM and C BEAM must not merely each be
    // self-consistent, they must agree.
    assert_eq!(
        dream_holds, cbeam_holds,
        "DREAM and C BEAM disagreed on the global lock protocol: DREAM-holding \
         gave {dream_holds:?} but C-BEAM-holding gave {cbeam_holds:?} for the \
         identical scenario."
    );

    println!(
        "global_lock_contention: DREAM and C BEAM agree on refusal, \
         same-requester sharing, trans abort, and release."
    );
}

/// A lock whose holder's NODE disappears mid-transaction is released on the
/// survivors, so a takeover can still acquire it.
///
/// This is the failover half of the takeover story. `dist_ac` reacts to
/// `{nodedown, Node}` by re-electing and, on the explicit path, taking the
/// cluster-wide `dist_ac` lock. If the dead primary's lock rows survived it,
/// every survivor would be refused forever and the application would never move
/// -- a cluster-wide deadlock triggered by exactly the event failover exists to
/// handle.
///
/// OTP releases the rows because `insert_lock/4` monitors the requesting pid
/// (`global.erl:2108-2116`) and the survivors also see the connection drop; the
/// resulting DOWN reaches `remove_lock/6` with `Down = true`
/// (`global.erl:2965-2970`).
///
/// EPMD ownership is pinned to the SURVIVOR: killing the node that hosts the
/// embedded EPMD would take the name registry down with it, leaving the
/// survivor unreachable by name even though it is alive and correct.
#[test]
#[ignore = "multi-node cluster with a kill -9 lifecycle; run via `cargo test -- --ignored` or `just acceptance`"]
fn global_lock_released_when_holder_node_dies() {
    let survivor = "gtd1@127.0.0.1";
    let doomed = "gtd2@127.0.0.1";

    let dir = TempDir::new("global-trans-death");
    let Some(ebin) = probe_ebin(dir.path()) else {
        return;
    };

    let specs = [
        // The survivor owns the embedded EPMD and is never killed.
        NodeSpec::dream(survivor)
            .extra_ebins([ebin.clone()])
            .with_embedded_epmd(),
        NodeSpec::dream(doomed)
            .extra_ebins([ebin])
            .after(Duration::from_secs(2)),
    ];

    let Some(mut lab) = ClusterLab::boot(&specs) else {
        return;
    };

    if !lab.await_peer_mesh(survivor, doomed, Duration::from_secs(10)) {
        eprintln!(
            "SKIP global_lock_holder_death: the two daemons never meshed \
             (likely a sandboxed-loopback environment)."
        );
        return;
    }

    // The doomed node takes a lock spanning BOTH nodes and keeps it.
    let granted = probe2(&lab, doomed, "hold", "res_death", survivor);
    assert_eq!(granted, "true", "{doomed} must be granted the fresh lock");

    // The survivor sees the lock and is refused: proof the lock really spans
    // the cluster rather than being a local-only row.
    let refused = probe2(&lab, survivor, "try_lock", "res_death", doomed);
    assert_eq!(
        refused, "false",
        "the survivor must be REFUSED while the doomed node holds the lock; \
         otherwise the kill below would prove nothing."
    );

    // Kill the holder's whole node, mid-transaction -- the lock is never
    // released by its owner.
    lab.kill9(doomed);

    // The survivor must eventually be granted the lock. Poll: the release is
    // driven by the connection teardown and the monitor DOWN it produces, not
    // by anything the test can synchronise on.
    let mut granted_after = String::new();
    for _ in 0..60 {
        granted_after = probe2(&lab, survivor, "try_lock", "res_death", survivor);
        if granted_after == "true" {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    let rows = lab
        .rpc(survivor, "global_lock_probe", "locks", &[])
        .unwrap_or_else(|e| panic!("locks() on {survivor} failed: {e}"));

    assert_eq!(
        granted_after, "true",
        "after the holder's node was killed the survivor must be able to take \
         the lock (surviving rows: {rows}). A permanent `false` is a \
         cluster-wide deadlock: no takeover could ever acquire the dist_ac \
         lock again."
    );
    assert!(
        !rows.contains("res_death"),
        "the dead holder's `global_locks` row must be removed on the survivor, \
         got {rows}"
    );

    println!(
        "global_lock_holder_death: the killed holder's cluster-wide lock was \
         released on the survivor and re-acquired."
    );
}
