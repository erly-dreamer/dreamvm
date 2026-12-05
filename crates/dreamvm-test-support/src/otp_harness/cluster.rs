//! Multi-node cluster fixture: [`OtpClusterSpec`] + [`OtpClusterFixture`].
//!
//! [`OtpFixture::start_cluster`] boots N `erl` nodes on a shared EPMD,
//! connects them into a full mesh via `net_kernel:connect_node/1` RPCs,
//! and returns an [`OtpClusterFixture`] whose `Drop` kills all nodes then
//! the shared EPMD.

use std::thread;
use std::time::{Duration, Instant};

use erly_dist::blocking::DistConnection;
use erly_dist::rpc::{LocalCaller, Rpc};
use erly_etf::Term;
use erly_symbols::Atom;

use crate::otp_harness::{
    DEFAULT_COOKIE, DEFAULT_EVAL, DEFAULT_READINESS_TIMEOUT, EpmdGuard, FIXTURE_START_LOCK,
    OtpFixture, OtpNodeSpec, READINESS_POLL_INTERVAL, SpawnedNode, assemble_node_fixture,
    check_coverage_support, epmd_available_for, erl_available_for, fixture_unavailable_cluster,
    spawn_node_on_epmd,
};

/// Cluster-wide boot specification for `OtpFixture::start_cluster`.
///
/// Two constructors:
///
/// - [`OtpClusterSpec::new(n)`](Self::new) -- uniform N-node cluster
///   (same cookie, same OTP version, default eval). Builder methods
///   then customise the shared settings.
/// - [`OtpClusterSpec::from_specs`](Self::from_specs) -- heterogeneous
///   cluster from explicit per-node `OtpNodeSpec`s, for tests that
///   need distinct per-node cookies / eval scripts / OTP versions
///   / extra `-pa` paths / TLS configs / etc. Each node uses its
///   own spec verbatim; the cluster-level driver only handles
///   meshing.
///
/// Supported size range: 1..=`MAX_CLUSTER_SIZE`. A 1-node cluster
/// is valid (degenerate but useful for some test shapes -- e.g.
/// "spin up a cluster of one then add nodes"); a 0-node cluster
/// is rejected. The upper bound is a guard against accidental
/// resource exhaustion; tests can pass arbitrary N below it.
#[derive(Debug, Clone)]
pub struct OtpClusterSpec {
    /// Per-node specs. Length defines the cluster size.
    pub node_specs: Vec<OtpNodeSpec>,
    /// Cluster-wide cookie. The mesh-setup `net_kernel:connect_node/1`
    /// calls and the mesh-verification polls run with this single cookie.
    /// Startup readiness polling connects with each node's own spec
    /// cookie. Node boot cookies come from the per-node specs:
    /// [`new`](Self::new) and [`cookie`](Self::cookie) keep every spec
    /// equal to this field, and [`from_specs`](Self::from_specs) defaults
    /// this field to the first spec's cookie. Peers mesh only when their
    /// boot cookies match (the dist-protocol invariant), so a
    /// heterogeneous cluster must share one cookie across the nodes it
    /// wants connected.
    pub cookie: String,
    /// Readiness timeout for cluster-level orchestration steps
    /// (EPMD poll + application readiness + mesh-connect poll).
    /// Per-node specs may carry their own readiness budget for
    /// the node's startup; this one bounds the cluster-wide
    /// readiness loops.
    pub readiness_timeout: Duration,
}

/// Hard upper bound on cluster size. Each node spawns an `erl` child,
/// a TCP listener for dist, and EPMD registration; lots of cluster
/// fixtures multiplied by lots of nodes per fixture can exhaust file
/// descriptors and OS-level resources. Raise with CI data.
pub const MAX_CLUSTER_SIZE: usize = 10;

impl OtpClusterSpec {
    /// Uniform N-node cluster with default cookie, name prefix
    /// `cluster_n`, and all other settings at their defaults.
    ///
    /// Panics when `n` is 0 -- a zero-node cluster is meaningless.
    /// Panics when `n > MAX_CLUSTER_SIZE` -- upper bound to prevent
    /// accidental resource exhaustion.
    pub fn new(n: usize) -> Self {
        assert!(n >= 1, "OtpClusterSpec::new: size must be >= 1 (got {n})");
        assert!(
            n <= MAX_CLUSTER_SIZE,
            "OtpClusterSpec::new: size {n} exceeds MAX_CLUSTER_SIZE ({MAX_CLUSTER_SIZE})"
        );
        let prefix = "cluster_n";
        let cookie = DEFAULT_COOKIE.to_string();
        let readiness_timeout = DEFAULT_READINESS_TIMEOUT;
        let otp_version = crate::otp_harness::selected_otp_version();
        let node_specs: Vec<OtpNodeSpec> = (0..n)
            .map(|i| {
                let mut ns = OtpNodeSpec::new(format!("{prefix}{i}"));
                ns.cookie = cookie.clone();
                ns.eval = DEFAULT_EVAL.to_string();
                ns.readiness_timeout = readiness_timeout;
                ns.otp_version = otp_version.clone();
                ns
            })
            .collect();
        Self {
            node_specs,
            cookie,
            readiness_timeout,
        }
    }

    /// Build a heterogeneous cluster from explicit per-node specs.
    ///
    /// Each node uses its `OtpNodeSpec` verbatim -- per-node cookie,
    /// eval script, extra `-pa` paths, OTP version, and TLS config
    /// flow through unchanged. The cluster's `cookie` field defaults
    /// to the first spec's cookie, and the mesh-setup and verification
    /// calls run with that single cookie, so nodes can only mesh when
    /// their boot cookies match (subject to the dist-protocol invariant
    /// that connecting peers must share a cookie).
    ///
    /// Panics on an empty `specs` vector and when `specs.len()`
    /// exceeds [`MAX_CLUSTER_SIZE`].
    pub fn from_specs(specs: Vec<OtpNodeSpec>) -> Self {
        assert!(
            !specs.is_empty(),
            "OtpClusterSpec::from_specs: at least one node required"
        );
        assert!(
            specs.len() <= MAX_CLUSTER_SIZE,
            "OtpClusterSpec::from_specs: size {} exceeds MAX_CLUSTER_SIZE ({MAX_CLUSTER_SIZE})",
            specs.len()
        );
        let cookie = specs[0].cookie.clone();
        // Use the longest per-node readiness budget as the cluster's,
        // so the mesh-connect loop never deadlines before a still-
        // booting node.
        let readiness_timeout = specs
            .iter()
            .map(|s| s.readiness_timeout)
            .max()
            .expect("non-empty specs have a readiness timeout");
        Self {
            node_specs: specs,
            cookie,
            readiness_timeout,
        }
    }

    /// The number of nodes in the cluster (= `node_specs.len()`).
    pub fn size(&self) -> usize {
        self.node_specs.len()
    }

    /// Override the cookie shared by all nodes. Rewrites every node
    /// spec's cookie to match -- the uniform-spec invariant. For
    /// heterogeneous-cookie clusters, edit the specs before calling
    /// [`from_specs`](Self::from_specs) instead.
    pub fn cookie(mut self, c: impl Into<String>) -> Self {
        let cookie = c.into();
        for ns in &mut self.node_specs {
            ns.cookie = cookie.clone();
        }
        self.cookie = cookie;
        self
    }

    /// Override the cluster's readiness timeout, and propagate to
    /// every node's per-node readiness budget.
    pub fn readiness_timeout(mut self, d: Duration) -> Self {
        self.readiness_timeout = d;
        for ns in &mut self.node_specs {
            ns.readiness_timeout = d;
        }
        self
    }

    /// Set `-kernel net_ticktime <secs>` on every node. Use a long
    /// value (e.g. 300) to absorb scheduler starvation under heavy
    /// workspace parallel-test load.
    pub fn net_ticktime(mut self, secs: u32) -> Self {
        for ns in &mut self.node_specs {
            ns.net_ticktime = Some(secs);
        }
        self
    }

    /// Override the OTP version used for all nodes.
    pub fn otp_version(mut self, version: impl Into<String>) -> Self {
        let v = version.into();
        for ns in &mut self.node_specs {
            ns.otp_version = Some(v.clone());
        }
        self
    }

    /// Override the node-name prefix on a uniform cluster: node i gets
    /// short name `{prefix}{i}`.
    ///
    /// For heterogeneous clusters built with
    /// [`from_specs`](Self::from_specs), per-node names come from each
    /// spec's `short_name`; this method overwrites them all to the
    /// `{prefix}{i}` pattern. To preserve bespoke per-spec names, set
    /// `OtpNodeSpec::short_name` on each spec before calling
    /// [`from_specs`](Self::from_specs) and do not call this method.
    pub fn short_name_prefix(mut self, prefix: impl Into<String>) -> Self {
        let prefix = prefix.into();
        for (i, ns) in self.node_specs.iter_mut().enumerate() {
            ns.short_name = format!("{prefix}{i}");
        }
        self
    }
}

/// A fully-booted, pre-connected cluster.
///
/// Field order matters for `Drop`: Rust drops fields top-to-bottom.
/// `nodes` is declared before `_epmd` so all `erl` children are killed
/// before the shared EPMD daemon. This mirrors the single-node
/// `OtpFixture` field ordering (node guard before epmd guard) extended
/// to the cluster wrapper.
#[derive(Debug)]
pub struct OtpClusterFixture {
    /// Ordered slice of booted nodes. Index 0 was the connect-driver
    /// node (the one that called `net_kernel:connect_node/1` on the
    /// rest). All N nodes are visible to each other via
    /// `erlang:nodes()`.
    nodes: Vec<OtpFixture>,
    /// Shared EPMD guard. Declared AFTER `nodes` so it drops last,
    /// after all `erl` children have exited.
    _epmd: EpmdGuard,
}

impl OtpClusterFixture {
    /// Ordered slice of the booted nodes. Index 0 is the connect
    /// driver; indices 1..N-1 are the joiners. Treat as unordered for
    /// test assertions; the ordering is an implementation detail.
    pub fn nodes(&self) -> &[OtpFixture] {
        &self.nodes
    }

    /// Number of booted nodes in the cluster.
    pub fn size(&self) -> usize {
        self.nodes.len()
    }

    /// Port of the shared EPMD instance all cluster nodes registered
    /// with.
    pub fn epmd_port(&self) -> u16 {
        self._epmd.port()
    }
}

// ---------------------------------------------------------------------------
// start_cluster implementation
// ---------------------------------------------------------------------------

impl OtpFixture {
    /// Boot N BEAM nodes on a shared EPMD, connect them into a full
    /// mesh via `net_kernel:connect_node/1`, and return an
    /// `OtpClusterFixture` whose `Drop` tears down all nodes and the
    /// EPMD.
    ///
    /// Returns `None` when the OTP toolchain is unavailable or any
    /// boot/connect step fails, which self-skips the calling test the
    /// same way `OtpFixture::start` does. Panics instead of returning
    /// `None` when the first node spec's `otp_version` is set (matrix
    /// mode): availability and the cluster-level skip/panic policy both
    /// follow node 0's selection.
    ///
    /// Readiness guarantee when `Some(cluster)` is returned:
    /// - All N nodes are EPMD-registered and, unless their spec set
    ///   [`OtpNodeSpec::skip_application_readiness`], have `kernel` +
    ///   `stdlib` running on their `application_controller`.
    /// - Every node has an active dist connection to every other node;
    ///   `erlang:nodes()` on any node returns the other N-1 names.
    pub fn start_cluster(spec: &OtpClusterSpec) -> Option<OtpClusterFixture> {
        assert!(
            !spec.node_specs.is_empty(),
            "start_cluster: cluster must have at least one node"
        );

        // The cluster-level toolchain check needs one representative
        // version to probe; take it off the first spec. Per-node
        // `otp_version` is still honoured at spawn time -- each node's
        // erl command is built from its own spec by `spawn_node_on_epmd`.
        let otp_version = spec.node_specs[0].otp_version.as_deref();

        // Toolchain availability check before taking the lock.
        if !epmd_available_for(otp_version) || !erl_available_for(otp_version) {
            return None;
        }

        // Per-node coverage probes run before the lock: each spawns its
        // own short-lived erl that never touches EPMD or net_kernel, so
        // holding the fixture-start lock across them would serialise
        // work that does not contend.
        for ns in &spec.node_specs {
            if let Err(msg) = check_coverage_support(ns) {
                return fixture_unavailable_cluster(
                    otp_version,
                    format!("cluster node `{}`: {msg}", ns.short_name),
                );
            }
        }

        let node_specs = &spec.node_specs;

        // Phase 1 + 2 + 3 (under FIXTURE_START_LOCK): choose the epmd port,
        // spawn EPMD, spawn all erl children. Hold the lock through all
        // spawns to limit concurrent boot work in this process. Each node boots from its own spec
        // verbatim -- otp_version, cookie, eval, net_ticktime, extra_pa,
        // companion library, and TLS all flow through.
        let (epmd, spawned_nodes) = {
            // Same unpoison-on-acquire pattern as in OtpFixture::start:
            // a prior panic must not cascade every subsequent test.
            let _guard = FIXTURE_START_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            let epmd = match crate::otp_harness::spawn_epmd_with_retries(otp_version) {
                Some(e) => e,
                None => {
                    return fixture_unavailable_cluster(otp_version, "failed to spawn shared epmd");
                }
            };
            let epmd_port = epmd.port();

            let mut spawned: Vec<SpawnedNode> = Vec::with_capacity(spec.size());
            for ns in node_specs {
                match spawn_node_on_epmd(ns, epmd_port) {
                    Ok(node) => spawned.push(node),
                    Err(msg) => {
                        // spawned drops here, killing already-spawned
                        // children; epmd drops here, killing the daemon.
                        return fixture_unavailable_cluster(otp_version, msg);
                    }
                }
            }
            (epmd, spawned)
        };
        // Lock released here, so the nodes finish booting in parallel
        // while phase 4 polls them one at a time.

        // Phase 4 (poll): wait for each node to register with EPMD, then
        // assemble its fixture.
        let epmd_port = epmd.port();
        let mut nodes: Vec<OtpFixture> = Vec::with_capacity(spawned_nodes.len());
        for spawned in spawned_nodes {
            match assemble_node_fixture(spawned, epmd_port) {
                Ok(fixture) => nodes.push(fixture),
                Err(msg) => {
                    eprintln!("dreamvm-test-support: {msg}; tearing down cluster");
                    return fixture_unavailable_cluster(otp_version, msg);
                }
            }
        }

        // Phase 5 (app readiness): wait for kernel + stdlib on each node
        // that can take a plaintext dist connection. A node whose spec
        // set `skip_application_readiness` (directly, or via `with_tls`
        // which auto-chains it) is skipped: the probe runs over the
        // plaintext client and would only burn the readiness budget.
        for (ns, fixture) in node_specs.iter().zip(&nodes) {
            if ns.skip_application_readiness {
                eprintln!(
                    "dreamvm-test-support: cluster node `{}`: skip_application_readiness \
                     set -- skipping wait_for_applications probe",
                    ns.short_name,
                );
                continue;
            }
            if !fixture.wait_for_applications(&["kernel", "stdlib"], spec.readiness_timeout) {
                let name = fixture.node_name();
                eprintln!(
                    "dreamvm-test-support: cluster node `{name}` did not promote \
                     kernel + stdlib within {:?}; tearing down cluster",
                    spec.readiness_timeout,
                );
                return fixture_unavailable_cluster(
                    otp_version,
                    format!(
                        "cluster node `{name}` did not promote kernel + stdlib \
                         within {:?}",
                        spec.readiness_timeout,
                    ),
                );
            }
        }

        // Phase 6 (connect): drive net_kernel:connect_node/1 from
        // nodes[0] to each peer, then cross-connect non-zero pairs for
        // a full mesh (Option A from the design doc).
        if !connect_all_via_rpc(&nodes, &spec.cookie, spec.readiness_timeout) {
            return fixture_unavailable_cluster(
                otp_version,
                "net_kernel:connect_node/1 failed during cluster mesh setup",
            );
        }

        // Phase 7 (verify): poll erlang:nodes() on every node until
        // the full peer list appears.
        if !verify_mesh_on_all_nodes(&nodes, &spec.cookie, spec.readiness_timeout) {
            return fixture_unavailable_cluster(
                otp_version,
                "cluster mesh verification failed: erlang:nodes() did not \
                 return all expected peers within the readiness timeout",
            );
        }

        Some(OtpClusterFixture { nodes, _epmd: epmd })
    }
}

// ---------------------------------------------------------------------------
// Mesh connect helpers
// ---------------------------------------------------------------------------

/// Drive `net_kernel:connect_node(PeerName)` from a source node to a
/// target peer. Returns `true` when the call returned the atom `true`,
/// `false` on any error or when OTP returned `false`.
///
/// Uses the `erly_dist::blocking::rpc::drive` reply-pump pattern
/// borrowed from `wait_for_registered_name`.
fn connect_node_rpc(
    from: &OtpFixture,
    target_node_name: &str,
    cookie: &str,
    timeout: Duration,
) -> bool {
    let mut opts = from.connect_options();
    opts.connect_timeout = Duration::from_secs(1);

    let target_atom = match Atom::from_utf8(target_node_name.as_bytes()) {
        Ok(a) => a,
        Err(_) => return false,
    };
    let net_kernel_atom = Atom::from_utf8(b"net_kernel").expect("static atom");
    let connect_node_atom = Atom::from_utf8(b"connect_node").expect("static atom");
    let args = Term::List {
        elements: vec![Term::Atom(target_atom)],
        tail: Box::new(Term::Nil),
    };

    // Loop-invariant: the local identity costs a `format!` +
    // `NodeName::parse` per call, and none of these change across
    // retries. Build them once outside the loop.
    let local_id = from.local_identity("harness_cluster_ctrl");
    let peer = from.peer_node_name();
    let local_caller = match LocalCaller::try_from(&local_id) {
        Ok(lc) => lc,
        Err(_) => return false,
    };

    let deadline = Instant::now() + timeout;
    let mut attempted = false;
    loop {
        if attempted && Instant::now() >= deadline {
            return false;
        }
        attempted = true;

        let mut conn = match erly_dist::blocking::connect(&local_id, &peer, cookie, &opts) {
            Ok(c) => c,
            Err(_) => {
                thread::sleep(READINESS_POLL_INTERVAL);
                continue;
            }
        };
        let mut rpc = Rpc::new(local_caller.clone(), false);
        let (pending_id, msg) = rpc.call(
            net_kernel_atom.clone(),
            connect_node_atom.clone(),
            args.clone(),
        );
        if DistConnection::send(&mut conn, msg).is_err() {
            thread::sleep(READINESS_POLL_INTERVAL);
            continue;
        }
        let attempt_budget = (Instant::now() + Duration::from_secs(3))
            .min(deadline)
            .saturating_duration_since(Instant::now());

        match erly_dist::blocking::rpc::drive(&mut conn, &mut rpc, pending_id, attempt_budget) {
            Ok(term) if matches!(&term, Term::Atom(a) if a.as_bytes() == b"true") => return true,
            Ok(term) if matches!(&term, Term::Atom(a) if a.as_bytes() == b"false") => {
                // OTP returned false; retry until deadline.
                drop(conn);
                thread::sleep(READINESS_POLL_INTERVAL);
            }
            Ok(_) | Err(_) => {
                // Transient or unexpected reply; retry.
                drop(conn);
                thread::sleep(READINESS_POLL_INTERVAL);
            }
        }
    }
}

/// Drive full-mesh connectivity:
///
/// Pass 1 (hub-and-spoke from node[0]):
///   For each i in 1..N, call `net_kernel:connect_node(nodes[i])` from
///   node[0]. After this pass every node is connected to node[0] and
///   node[0] is connected to all others.
///
/// Pass 2 (cross-connect non-zero pairs):
///   For each ordered pair (i, j) where i != j and both are non-zero,
///   call `net_kernel:connect_node(nodes[j])` from node[i]. This
///   produces the full mesh required so that `erlang:nodes()` on ANY
///   node returns all other N-1 names.
///
/// Returns `false` on the first `connect_node` that does not return
/// `true`, which tears down the cluster in `start_cluster`.
fn connect_all_via_rpc(nodes: &[OtpFixture], cookie: &str, timeout: Duration) -> bool {
    let n = nodes.len();

    // Pass 1: node[0] -> nodes[1..N-1].
    for j in 1..n {
        let target = nodes[j].node_name();
        if !connect_node_rpc(&nodes[0], target, cookie, timeout) {
            eprintln!(
                "dreamvm-test-support: connect_node({target}) from {} returned false",
                nodes[0].node_name(),
            );
            return false;
        }
    }

    // Pass 2 (only needed for N >= 3): cross-connect non-zero pairs.
    if n >= 3 {
        for i in 1..n {
            for j in 1..n {
                if i == j {
                    continue;
                }
                let target = nodes[j].node_name();
                if !connect_node_rpc(&nodes[i], target, cookie, timeout) {
                    eprintln!(
                        "dreamvm-test-support: connect_node({target}) from {} \
                         returned false (pass 2)",
                        nodes[i].node_name(),
                    );
                    return false;
                }
            }
        }
    }

    true
}

/// Poll `erlang:nodes()` on each node until all expected peers appear
/// in the result. Returns `true` once every node sees all N-1 peers;
/// `false` on deadline exhaustion.
///
/// The expected peer set for node[i] is all node names EXCEPT
/// nodes[i] itself (the Rust-side connector is hidden and does not
/// appear, per the design doc's "Hidden vs visible" section).
fn verify_mesh_on_all_nodes(nodes: &[OtpFixture], cookie: &str, timeout: Duration) -> bool {
    // Collect all node names upfront. `node_name()` already returns a
    // borrow into the fixture, which outlives this function.
    let all_names: Vec<&str> = nodes.iter().map(OtpFixture::node_name).collect();

    for (i, node) in nodes.iter().enumerate() {
        // Expected peers: all names except this node.
        let expected_peers: Vec<&str> = all_names
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(_, name)| *name)
            .collect();

        if !poll_nodes_until_peers_visible(node, cookie, &expected_peers, timeout) {
            eprintln!(
                "dreamvm-test-support: erlang:nodes() on `{}` did not list all \
                 expected peers within {:?}",
                node.node_name(),
                timeout,
            );
            return false;
        }
    }
    true
}

/// Poll `erlang:nodes()` on `fixture` until all `expected_peers` appear
/// in the result, or `timeout` elapses. Returns `true` on success.
fn poll_nodes_until_peers_visible(
    fixture: &OtpFixture,
    cookie: &str,
    expected_peers: &[&str],
    timeout: Duration,
) -> bool {
    let mut opts = fixture.connect_options();
    opts.connect_timeout = Duration::from_secs(1);

    let erlang_atom = Atom::from_utf8(b"erlang").expect("static atom");
    let nodes_atom = Atom::from_utf8(b"nodes").expect("static atom");
    // Call erlang:nodes() with no args -- returns visible nodes only,
    // which is what we want since all cluster nodes are visible (-name).
    let args = Term::Nil;

    // Loop-invariant: built once rather than re-parsed on every 50ms
    // poll iteration for the whole mesh-convergence window.
    let local_id = fixture.local_identity("harness_cluster_ctrl");
    let peer = fixture.peer_node_name();
    let local_caller = match LocalCaller::try_from(&local_id) {
        Ok(lc) => lc,
        Err(_) => return false,
    };

    let deadline = Instant::now() + timeout;
    loop {
        let mut conn = match erly_dist::blocking::connect(&local_id, &peer, cookie, &opts) {
            Ok(c) => c,
            Err(_) => {
                if Instant::now() >= deadline {
                    return false;
                }
                thread::sleep(READINESS_POLL_INTERVAL);
                continue;
            }
        };
        let mut rpc = Rpc::new(local_caller.clone(), false);
        let (pending_id, msg) = rpc.call(erlang_atom.clone(), nodes_atom.clone(), args.clone());
        if DistConnection::send(&mut conn, msg).is_err() {
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(READINESS_POLL_INTERVAL);
            continue;
        }
        let attempt_budget = (Instant::now() + Duration::from_secs(2))
            .min(deadline)
            .saturating_duration_since(Instant::now());
        match erly_dist::blocking::rpc::drive(&mut conn, &mut rpc, pending_id, attempt_budget) {
            Ok(reply) => {
                if nodes_list_contains_all(&reply, expected_peers) {
                    return true;
                }
                // Peers not yet visible -- gossip in flight; retry.
            }
            Err(_) => {
                // Transient; retry.
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(READINESS_POLL_INTERVAL);
    }
}

/// Return `true` when every name in `expected` appears in the
/// `erlang:nodes()` reply term (a list of atoms).
fn nodes_list_contains_all(reply: &Term, expected: &[&str]) -> bool {
    expected
        .iter()
        .all(|peer| list_contains_atom(reply, peer.as_bytes()))
}

/// Walk `term` as a (possibly improper) list, looking for the atom
/// `name`. Non-atom elements and a non-`Nil` tail are ignored: this is
/// a readiness probe, not a decoder, and the caller retries until the
/// mesh converges or the deadline expires.
fn list_contains_atom(term: &Term, name: &[u8]) -> bool {
    let mut cur = term;
    while let Term::List { elements, tail } = cur {
        if elements
            .iter()
            .any(|el| matches!(el, Term::Atom(a) if a.as_bytes() == name))
        {
            return true;
        }
        cur = tail;
    }
    false
}
