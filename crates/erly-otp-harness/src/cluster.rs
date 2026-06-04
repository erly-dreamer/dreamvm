//! Multi-node cluster fixture: `OtpClusterSpec` + `OtpClusterFixture`.
//!
//! `OtpFixture::start_cluster` boots N `erl` nodes on a shared EPMD,
//! connects them into a full mesh via `net_kernel:connect_node/1` RPCs,
//! and returns an `OtpClusterFixture` whose `Drop` kills all nodes then
//! the shared EPMD.
//!
//! See `docs/design/otp-fixture-start-cluster.md` for the full design
//! and boot-sequence specification.

use std::thread;
use std::time::{Duration, Instant};

use erly_erldist_blocking::DistConnection;
use erly_etf::Term;
use erly_rpc::{LocalCaller, Rpc};
use erly_symbols::{Atom, NodeName};

use crate::{
    DEFAULT_COOKIE, DEFAULT_EVAL, DEFAULT_READINESS_TIMEOUT, EpmdGuard, FIXTURE_START_LOCK,
    OtpFixture, OtpNodeGuard, OtpNodeSpec, READINESS_POLL_INTERVAL, epmd_available_for,
    erl_available_for, fixture_unavailable_cluster, free_port, otp_command_for, poll_epmd_for_node,
};

/// Cluster-wide boot specification for `OtpFixture::start_cluster`.
///
/// `OtpClusterSpec::new(n)` is the convenience path for a uniform
/// N-node cluster (same cookie, same OTP version, default eval).
/// Builder methods mirror `OtpNodeSpec`'s shape.
///
/// Supported size range: 2..=5. Panics on 0 or 1 (invariant violation:
/// a single-node "cluster" is a plain `OtpFixture`; a zero-node cluster
/// is meaningless). The upper bound of 5 prevents accidental resource
/// exhaustion in tests; it lifts once we have CI data at higher N.
#[derive(Debug, Clone)]
pub struct OtpClusterSpec {
    /// Number of nodes (2..=5).
    pub size: usize,
    /// Prefix for generated short names. Node i gets name
    /// `{prefix}{i}`, e.g. `cluster_n0`, `cluster_n1`, ...
    pub short_name_prefix: String,
    /// Cookie shared by all nodes.
    pub cookie: String,
    /// Readiness timeout applied to each node (EPMD poll +
    /// application readiness + mesh-connect poll).
    pub readiness_timeout: Duration,
    /// Optional `-kernel net_ticktime <secs>` for every node.
    pub net_ticktime: Option<u32>,
    /// Optional explicit OTP version for every node.
    pub otp_version: Option<String>,
}

impl OtpClusterSpec {
    /// Uniform N-node cluster with default cookie, name prefix
    /// `cluster_n`, and all other settings at their defaults.
    ///
    /// Panics when `n` is 0 or 1 -- use `OtpFixture::start` for
    /// single nodes. Panics when `n > 5` -- upper bound to prevent
    /// accidental resource exhaustion; lifts with CI data.
    pub fn new(n: usize) -> Self {
        assert!(n >= 2, "OtpClusterSpec::new: size must be >= 2 (got {n})");
        assert!(
            n <= 5,
            "OtpClusterSpec::new: size {n} exceeds max (5); raise the \
             bound once CI data confirms resource safety"
        );
        Self {
            size: n,
            short_name_prefix: "cluster_n".to_string(),
            cookie: DEFAULT_COOKIE.to_string(),
            readiness_timeout: DEFAULT_READINESS_TIMEOUT,
            net_ticktime: None,
            otp_version: crate::selected_otp_version(),
        }
    }

    /// Override the node-name prefix. Node i gets short name
    /// `{prefix}{i}`.
    pub fn short_name_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.short_name_prefix = prefix.into();
        self
    }

    /// Override the shared cookie.
    pub fn cookie(mut self, c: impl Into<String>) -> Self {
        self.cookie = c.into();
        self
    }

    /// Override the per-node readiness timeout (EPMD + app + mesh
    /// connect polls all use this budget).
    pub fn readiness_timeout(mut self, d: Duration) -> Self {
        self.readiness_timeout = d;
        self
    }

    /// Set `-kernel net_ticktime <secs>` on every node. Use a long
    /// value (e.g. 300) to absorb scheduler starvation under heavy
    /// workspace parallel-test load.
    pub fn net_ticktime(mut self, secs: u32) -> Self {
        self.net_ticktime = Some(secs);
        self
    }

    /// Override the OTP version used for all nodes.
    pub fn otp_version(mut self, version: impl Into<String>) -> Self {
        self.otp_version = Some(version.into());
        self
    }
}

/// A fully-booted, pre-connected cluster.
///
/// Field order is load-bearing: Rust drops fields top-to-bottom.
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

    /// Port of the shared EPMD instance all cluster nodes registered
    /// with.
    pub fn epmd_port(&self) -> u16 {
        self._epmd.port()
    }
}

// ---------------------------------------------------------------------------
// Internal construction helpers
// ---------------------------------------------------------------------------

/// Build an `OtpFixture` for a cluster member that shares an already-
/// running EPMD at `epmd_port`. Does NOT spawn a new EPMD; the fixture's
/// `_epmd` field is set to `None`.
///
/// Called after the shared EPMD is confirmed listening and the `erl`
/// child is already spawned. This function only assembles the struct
/// from its parts; boot and poll steps happen in `start_cluster`.
pub(crate) fn cluster_fixture_from_parts(
    node_guard: OtpNodeGuard,
    epmd_port: u16,
    node_name: String,
    cookie: String,
    otp_version: Option<String>,
) -> Result<OtpFixture, String> {
    let peer_node_name =
        NodeName::parse(&node_name).map_err(|e| format!("invalid node name `{node_name}`: {e}"))?;
    Ok(OtpFixture {
        _node: node_guard,
        _epmd: None,
        epmd_port,
        node_name,
        cookie,
        peer_node_name,
        otp_version,
        _companion_tempdir: None,
        _tls_conf_tempdir: None,
    })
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
    /// `None` when `spec.otp_version` is set (matrix mode).
    ///
    /// Readiness guarantee when `Some(cluster)` is returned:
    /// - All N nodes are EPMD-registered and have `kernel` + `stdlib`
    ///   running on their `application_controller`.
    /// - Every node has an active dist connection to every other node;
    ///   `erlang:nodes()` on any node returns the other N-1 names.
    ///
    /// See `docs/design/otp-fixture-start-cluster.md` for the full
    /// boot sequence and design rationale.
    pub fn start_cluster(spec: &OtpClusterSpec) -> Option<OtpClusterFixture> {
        assert!(
            spec.size >= 2,
            "start_cluster: size must be >= 2 (got {})",
            spec.size
        );

        let otp_version = spec.otp_version.as_deref();

        // Toolchain availability check before taking the lock.
        if !epmd_available_for(otp_version) || !erl_available_for(otp_version) {
            return None;
        }

        // Generate per-node specs from the uniform OtpClusterSpec.
        let node_specs: Vec<OtpNodeSpec> = (0..spec.size)
            .map(|i| {
                let mut ns = OtpNodeSpec::new(format!("{}{}", spec.short_name_prefix, i));
                ns.cookie = spec.cookie.clone();
                ns.eval = DEFAULT_EVAL.to_string();
                ns.readiness_timeout = spec.readiness_timeout;
                ns.net_ticktime = spec.net_ticktime;
                ns.otp_version = spec.otp_version.clone();
                ns
            })
            .collect();

        // Phase 1 + 2 + 3 (under FIXTURE_START_LOCK): allocate ports,
        // spawn EPMD, spawn all erl children. Hold the lock through all
        // spawns to keep port allocation atomic relative to other
        // concurrent fixture starts.
        let (epmd, nodes) = {
            let _guard = FIXTURE_START_LOCK
                .lock()
                .expect("FIXTURE_START_LOCK poisoned");

            let epmd_port = free_port();
            let epmd = match EpmdGuard::start_with_version(epmd_port, otp_version) {
                Some(e) => e,
                None => {
                    return fixture_unavailable_cluster(otp_version, "failed to spawn shared epmd");
                }
            };

            let mut nodes: Vec<OtpFixture> = Vec::with_capacity(spec.size);
            for ns in &node_specs {
                let dist_port = free_port();
                let node_name = format!("{}@127.0.0.1", ns.short_name);

                let mut cmd = otp_command_for(otp_version, "erl");
                cmd.env("ERL_EPMD_PORT", epmd_port.to_string())
                    .arg("-name")
                    .arg(&node_name)
                    .arg("-setcookie")
                    .arg(&ns.cookie)
                    .arg("-noshell")
                    .arg("-noinput")
                    .arg("-kernel")
                    .arg("inet_dist_listen_min")
                    .arg(dist_port.to_string())
                    .arg("-kernel")
                    .arg("inet_dist_listen_max")
                    .arg(dist_port.to_string());
                if let Some(secs) = ns.net_ticktime {
                    cmd.arg("-kernel").arg("net_ticktime").arg(secs.to_string());
                }
                let erl_child = match cmd.arg("-eval").arg(&ns.eval).spawn() {
                    Ok(c) => c,
                    Err(e) => {
                        // nodes drop here, killing already-spawned children.
                        // epmd drops here, killing the shared daemon.
                        return fixture_unavailable_cluster(
                            otp_version,
                            format!("failed to spawn erl for `{}`: {e}", ns.short_name),
                        );
                    }
                };
                let node_guard = OtpNodeGuard { child: erl_child };
                match cluster_fixture_from_parts(
                    node_guard,
                    epmd_port,
                    node_name,
                    ns.cookie.clone(),
                    ns.otp_version.clone(),
                ) {
                    Ok(fixture) => nodes.push(fixture),
                    Err(e) => {
                        return fixture_unavailable_cluster(otp_version, e);
                    }
                }
            }
            (epmd, nodes)
        };
        // Lock released here.

        // Phase 4 (poll): wait for each node to register with EPMD.
        for (i, ns) in node_specs.iter().enumerate() {
            if !poll_epmd_for_node(nodes[i].epmd_port(), &ns.short_name, ns.readiness_timeout) {
                eprintln!(
                    "erly-otp-harness: cluster node `{}` did not register \
                     with epmd within {:?}; tearing down cluster",
                    ns.short_name, ns.readiness_timeout,
                );
                return fixture_unavailable_cluster(
                    otp_version,
                    format!(
                        "cluster node `{}` did not register with epmd within {:?}",
                        ns.short_name, ns.readiness_timeout,
                    ),
                );
            }
        }

        // Phase 5 (app readiness): wait for kernel + stdlib on each node.
        for fixture in &nodes {
            if !fixture.wait_for_applications(&["kernel", "stdlib"], spec.readiness_timeout) {
                let name = fixture.node_name();
                eprintln!(
                    "erly-otp-harness: cluster node `{name}` did not promote \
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
/// Uses the existing `erly-rpc-blocking::drive` pattern borrowed from
/// `wait_for_registered_name`.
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

    let deadline = Instant::now() + timeout;
    let mut attempted = false;
    loop {
        if attempted && Instant::now() >= deadline {
            return false;
        }
        attempted = true;

        let local_id = from.local_identity("harness_cluster_ctrl");
        let peer = from.peer_node_name();
        let mut conn = match erly_erldist_blocking::connect(&local_id, &peer, cookie, &opts) {
            Ok(c) => c,
            Err(_) => {
                thread::sleep(READINESS_POLL_INTERVAL);
                continue;
            }
        };
        let local_caller = match LocalCaller::try_from(&local_id) {
            Ok(lc) => lc,
            Err(_) => return false,
        };
        let mut rpc = Rpc::new(local_caller, false);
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

        match erly_rpc_blocking::drive(&mut conn, &mut rpc, pending_id, attempt_budget) {
            Ok(Term::Atom(a)) if a.as_bytes() == b"true" => return true,
            Ok(Term::Atom(a)) if a.as_bytes() == b"false" => {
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
        let target = nodes[j].node_name().to_string();
        if !connect_node_rpc(&nodes[0], &target, cookie, timeout) {
            eprintln!(
                "erly-otp-harness: connect_node({target}) from {} returned false",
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
                let target = nodes[j].node_name().to_string();
                if !connect_node_rpc(&nodes[i], &target, cookie, timeout) {
                    eprintln!(
                        "erly-otp-harness: connect_node({target}) from {} \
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
    // Collect all node names upfront.
    let all_names: Vec<String> = nodes.iter().map(|f| f.node_name().to_string()).collect();

    for (i, node) in nodes.iter().enumerate() {
        // Expected peers: all names except this node.
        let expected_peers: Vec<&str> = all_names
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(_, name)| name.as_str())
            .collect();

        if !poll_nodes_until_peers_visible(node, cookie, &expected_peers, timeout) {
            eprintln!(
                "erly-otp-harness: erlang:nodes() on `{}` did not list all \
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

    let deadline = Instant::now() + timeout;
    loop {
        let local_id = fixture.local_identity("harness_cluster_ctrl");
        let peer = fixture.peer_node_name();
        let mut conn = match erly_erldist_blocking::connect(&local_id, &peer, cookie, &opts) {
            Ok(c) => c,
            Err(_) => {
                if Instant::now() >= deadline {
                    return false;
                }
                thread::sleep(READINESS_POLL_INTERVAL);
                continue;
            }
        };
        let local_caller = match LocalCaller::try_from(&local_id) {
            Ok(lc) => lc,
            Err(_) => return false,
        };
        let mut rpc = Rpc::new(local_caller, false);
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
        match erly_rpc_blocking::drive(&mut conn, &mut rpc, pending_id, attempt_budget) {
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
    // Collect atom names from the list.
    let mut names: Vec<&[u8]> = Vec::new();
    let mut cur = reply;
    loop {
        match cur {
            Term::List { elements, tail } => {
                for el in elements {
                    if let Term::Atom(a) = el {
                        names.push(a.as_bytes());
                    }
                }
                cur = tail;
            }
            Term::Nil => break,
            _ => break,
        }
    }
    expected.iter().all(|peer| names.contains(&peer.as_bytes()))
}
