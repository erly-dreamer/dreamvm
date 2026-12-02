//! Hermetic in-process test clusters.
//!
//! [`TestCluster`] is the Rust-facing per-test wrapper over
//! [`dreamvm_cluster::LocalCluster`]. It boots a startup-verified in-process full
//! mesh of independent distribution nodes, runs closures against individual
//! members, kills and restarts members under a stable node identity, injects
//! link and message faults, and tears the whole thing down on drop.
//!
//! ```no_run
//! # async fn demo() -> Result<(), dreamvm_test::TestClusterError> {
//! use dreamvm_test::TestCluster;
//!
//! let mut cluster = TestCluster::start(["a", "b", "c"]).await?;
//! cluster.kill("b").await?;      // b leaves the mesh
//! cluster.restart("b").await?;   // b rejoins under the same node name
//! # Ok(())
//! # }
//! ```
//!
//! # Safety posture
//!
//! The cluster is capability-gated at construction. A [`TestCluster`] built
//! with the test capability present unlocks the inspection and injection hooks
//! ([`TestCluster::on`], [`TestCluster::kill`], [`TestCluster::restart`]); one
//! built without it (`TestClusterConfig::test_capability(false)`) returns
//! [`TestClusterError::CapabilityRequired`] from every hook, modelling a
//! production VM composition that never opted in. The capability is decided at
//! construction and checked on every hook, never inferred from live VM state.
//!
//! # Members
//!
//! Each member is exposed as a [`TestNode`]: a high-level handle for inspecting
//! the node's identity, connected peers, visibility, and links without exposing
//! low-level VM tables. [`TestCluster::on`] hands a closure that member handle,
//! so a test can read `peers()` / `nodes(...)`, check `is_connected(...)`, or
//! call `connect(...)` / `disconnect(...)`.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_cluster::{
    CoreDreamNode, LocalCluster, LocalClusterConfig, LocalClusterMemberError,
    LocalClusterNodeConfig, LocalClusterStartError, NodeVisibility,
};
use erly_symbols::NodeName;

/// The default distribution cookie shared by every member of a cluster built
/// with [`TestCluster::start`].
const DEFAULT_COOKIE: &str = "dreamvm_test_cluster_cookie";

/// The loopback host appended to a bare member name such as `"a"`.
const DEFAULT_HOST: &str = "127.0.0.1";

/// A capability token minted when a [`TestCluster`] is constructed with the
/// test surface enabled.
///
/// It is opaque and unforgeable outside this crate: possessing one is proof the
/// cluster opted into the test surface at construction.
#[derive(Debug, Clone, Copy)]
pub struct TestCapability(());

/// Errors from constructing or driving a [`TestCluster`].
#[derive(Debug, thiserror::Error)]
pub enum TestClusterError {
    /// A member name could not be parsed as an Erlang node name.
    #[error("invalid cluster member name {name:?}")]
    InvalidName {
        /// The offending given name.
        name: String,
    },
    /// A cluster must declare at least one member.
    #[error("a test cluster requires at least one member")]
    NoMembers,
    /// The whole-cluster startup failed. Boxed to keep every `Result` in this
    /// module small.
    #[error("test cluster could not start: {0}")]
    Start(#[source] Box<LocalClusterStartError>),
    /// A single-member kill, restart, or link operation failed. Boxed for the
    /// same reason as [`Self::Start`].
    #[error("test cluster member operation failed: {0}")]
    Member(#[source] Box<LocalClusterMemberError>),
    /// A hook named a node that is not a declared member of this cluster.
    #[error("{node:?} is not a member of this cluster")]
    UnknownMember {
        /// The resolved node name that did not match any member.
        node: NodeName,
    },
    /// A hook targeted a member that is currently down (killed, not restarted).
    #[error("cluster member {node:?} is currently down")]
    MemberDown {
        /// The resolved node name of the down member.
        node: NodeName,
    },
    /// The cluster was built without the test capability, so the inspection and
    /// injection hooks are refused.
    #[error("this cluster was not constructed with the test capability")]
    CapabilityRequired,
    /// A distribution operation initiated on a [`TestNode`] failed.
    #[error("test cluster node operation failed: {0}")]
    Node(String),
}

/// High-level handle to one running member of a [`TestCluster`].
///
/// Obtained inside [`TestCluster::on`]. Exposes node identity, peer views, and
/// distribution link controls without leaking low-level VM table types.
#[derive(Clone)]
pub struct TestNode {
    inner: Arc<CoreDreamNode>,
}

impl TestNode {
    /// Local node name of this cluster member.
    #[must_use]
    pub fn name(&self) -> NodeName {
        self.inner.local_name()
    }

    /// Current incarnation creation number of this member.
    #[must_use]
    pub fn creation(&self) -> u32 {
        self.inner.creation()
    }

    /// Whether this member advertises itself as a visible distribution node.
    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.inner.is_visible()
    }

    /// Visible connected peer nodes (equivalent to `erlang:nodes/0`).
    #[must_use]
    pub fn peers(&self) -> Vec<NodeName> {
        self.inner.nodes(NodeVisibility::Visible)
    }

    /// Nodes matching `visibility` (equivalent to `erlang:nodes/1`).
    #[must_use]
    pub fn nodes(&self, visibility: NodeVisibility) -> Vec<NodeName> {
        self.inner.nodes(visibility)
    }

    /// Deduplicated union of nodes matching any category in `kinds`.
    #[must_use]
    pub fn nodes_list(&self, kinds: &[NodeVisibility]) -> Vec<NodeName> {
        self.inner.nodes_list(kinds)
    }

    /// Whether this member currently has an active distribution connection to `peer`.
    #[must_use]
    pub fn is_connected(&self, peer: &NodeName) -> bool {
        self.inner.is_connected(peer)
    }

    /// Number of currently active distribution connections.
    #[must_use]
    pub fn connection_count(&self) -> usize {
        self.inner.connection_count()
    }

    /// Loopback socket address this member is listening on, if bound.
    #[must_use]
    pub fn listen_addr(&self) -> Option<SocketAddr> {
        self.inner.listen_addr()
    }

    /// Full cluster membership view observed by this member.
    #[must_use]
    pub fn cluster_members(&self) -> Vec<NodeName> {
        self.inner.cluster_members()
    }

    /// Configured distribution `net_ticktime` for this member.
    #[must_use]
    pub fn net_ticktime(&self) -> Duration {
        self.inner.net_ticktime()
    }

    /// Establish a distribution connection to `peer`, returning `true` when
    /// connected.
    ///
    /// # Errors
    ///
    /// Returns [`TestClusterError::Node`] if the dial or handshake fails.
    pub async fn connect(&self, peer: &NodeName) -> Result<bool, TestClusterError> {
        self.inner
            .connect_node(peer)
            .await
            .map_err(|error| TestClusterError::Node(error.to_string()))
    }

    /// Disconnect from `peer`, returning `true` if an active connection was
    /// closed.
    ///
    /// # Errors
    ///
    /// Returns [`TestClusterError::Node`] if disconnecting fails.
    pub async fn disconnect(&self, peer: &NodeName) -> Result<bool, TestClusterError> {
        self.inner
            .disconnect_node(peer)
            .await
            .map_err(|error| TestClusterError::Node(error.to_string()))
    }
}

impl std::fmt::Debug for TestNode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TestNode")
            .field("name", &self.name())
            .field("creation", &self.creation())
            .field("visible", &self.is_visible())
            .field("connections", &self.connection_count())
            .finish()
    }
}

impl From<LocalClusterStartError> for TestClusterError {
    fn from(error: LocalClusterStartError) -> Self {
        Self::Start(Box::new(error))
    }
}

impl From<LocalClusterMemberError> for TestClusterError {
    fn from(error: LocalClusterMemberError) -> Self {
        Self::Member(Box::new(error))
    }
}

/// A declarative configuration for a [`TestCluster`].
///
/// Use [`TestCluster::start`] for the common case (loopback members, default
/// cookie, test capability on). Use this builder to set a custom cookie, attach
/// a per-member [`LocalClusterNodeConfig`] (visibility, tick time, TLS, bound
/// tables), or model a production composition by turning the test capability
/// off.
pub struct TestClusterConfig {
    cookie: String,
    capability: bool,
    members: Vec<(String, LocalClusterNodeConfig)>,
}

impl TestClusterConfig {
    /// Begin an empty cluster configuration with the test capability enabled.
    #[must_use]
    pub fn new() -> Self {
        Self {
            cookie: DEFAULT_COOKIE.to_owned(),
            capability: true,
            members: Vec::new(),
        }
    }

    /// Override the shared distribution cookie.
    #[must_use]
    pub fn cookie(mut self, cookie: impl Into<String>) -> Self {
        self.cookie = cookie.into();
        self
    }

    /// Enable or disable the test capability.
    ///
    /// With it off, every inspection and injection hook returns
    /// [`TestClusterError::CapabilityRequired`]. This models a production VM
    /// composition that never opted into the test surface.
    #[must_use]
    pub fn test_capability(mut self, enabled: bool) -> Self {
        self.capability = enabled;
        self
    }

    /// Add a visible member with default settings. A bare name such as `"a"`
    /// is resolved to `a@127.0.0.1`.
    #[must_use]
    pub fn node(self, name: impl Into<String>) -> Self {
        self.node_with(name, LocalClusterNodeConfig::new())
    }

    /// Add a member with an explicit [`LocalClusterNodeConfig`]. The cluster
    /// supplies the cookie, EPMD lease, and loopback listener.
    #[must_use]
    pub fn node_with(mut self, name: impl Into<String>, config: LocalClusterNodeConfig) -> Self {
        self.members.push((name.into(), config));
        self
    }

    /// Build and start the cluster.
    ///
    /// # Errors
    ///
    /// [`TestClusterError::NoMembers`] for an empty configuration,
    /// [`TestClusterError::InvalidName`] for an unparseable name, and
    /// [`TestClusterError::Start`] for any startup failure.
    pub async fn start(self) -> Result<TestCluster, TestClusterError> {
        if self.members.is_empty() {
            return Err(TestClusterError::NoMembers);
        }
        let mut names = Vec::with_capacity(self.members.len());
        let mut config = LocalClusterConfig::new(self.cookie);
        for (given, member) in self.members {
            let name = resolve_name(&given)?;
            names.push(name.clone());
            config = config.node_with(name, member);
        }
        let inner = LocalCluster::start(config).await?;
        Ok(TestCluster {
            inner,
            names,
            capability: self.capability.then_some(TestCapability(())),
        })
    }
}

impl Default for TestClusterConfig {
    fn default() -> Self {
        Self::new()
    }
}

/// A hermetic in-process cluster of independent distribution nodes for one
/// test.
///
/// Construction boots a startup-verified full mesh: every member observes every
/// other member before [`TestCluster::start`] returns. Each cluster owns its own
/// nodes and a private EPMD lease on an OS-assigned loopback port, so parallel
/// tests never share ports and teardown is automatic on drop.
pub struct TestCluster {
    inner: LocalCluster,
    names: Vec<NodeName>,
    capability: Option<TestCapability>,
}

impl TestCluster {
    /// Start a full mesh of loopback members with the default cookie and the
    /// test capability enabled.
    ///
    /// A bare member name such as `"a"` is resolved to `a@127.0.0.1`; a name
    /// that already contains `@` is used verbatim.
    ///
    /// # Errors
    ///
    /// [`TestClusterError::NoMembers`], [`TestClusterError::InvalidName`], or
    /// [`TestClusterError::Start`].
    pub async fn start<I, S>(names: I) -> Result<Self, TestClusterError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut config = TestClusterConfig::new();
        for name in names {
            config = config.node(name);
        }
        config.start().await
    }

    /// Begin a [`TestClusterConfig`] for custom cookies, per-member configs, or
    /// a capability-off cluster.
    #[must_use]
    pub fn config() -> TestClusterConfig {
        TestClusterConfig::new()
    }

    /// Whether this cluster was constructed with the test capability.
    #[must_use]
    pub fn has_test_capability(&self) -> bool {
        self.capability.is_some()
    }

    /// The resolved node names of every declared member, in declaration order.
    #[must_use]
    pub fn members(&self) -> &[NodeName] {
        &self.names
    }

    /// Whether the named member is currently running.
    ///
    /// Returns `false` for an unknown name and for a member killed but not yet
    /// restarted.
    #[must_use]
    pub fn is_running(&self, node: &str) -> bool {
        resolve_name(node).is_ok_and(|name| self.inner.is_member_running(&name))
    }

    /// Run `f` against one member's [`TestNode`] and return its result.
    ///
    /// The closure receives the member's node and returns a future. This is the
    /// Rust analogue of `Cluster.on(c, :a, fn -> ... end)`: run work in the
    /// context of a member and get the value back.
    ///
    /// # Errors
    ///
    /// [`TestClusterError::CapabilityRequired`] when the cluster lacks the test
    /// capability, [`TestClusterError::InvalidName`] /
    /// [`TestClusterError::UnknownMember`] when `node` does not resolve to a
    /// member, and [`TestClusterError::MemberDown`] when the member is currently
    /// down.
    pub async fn on<F, Fut, R>(&self, node: &str, f: F) -> Result<R, TestClusterError>
    where
        F: FnOnce(TestNode) -> Fut,
        Fut: Future<Output = R>,
    {
        self.require_capability()?;
        let handle = self.running_node(node)?;
        Ok(f(handle).await)
    }

    /// Take one member down while keeping its identity for a later restart.
    ///
    /// The member is gracefully shut down, so its peers observe an ordinary
    /// `nodedown` and its node name is released for a same-identity restart.
    /// The cluster's other members keep running.
    ///
    /// # Errors
    ///
    /// [`TestClusterError::CapabilityRequired`],
    /// [`TestClusterError::InvalidName`], or a
    /// [`TestClusterError::Member`] for an unknown or already-down member.
    pub async fn kill(&mut self, node: &str) -> Result<(), TestClusterError> {
        self.require_capability()?;
        let name = resolve_name(node)?;
        self.inner.kill(&name).await?;
        Ok(())
    }

    /// Restart a downed member under its original node identity and wait for the
    /// full mesh to become visible again.
    ///
    /// # Errors
    ///
    /// [`TestClusterError::CapabilityRequired`],
    /// [`TestClusterError::InvalidName`], or a
    /// [`TestClusterError::Member`] for an unknown, still-running, or
    /// non-converging member.
    pub async fn restart(&mut self, node: &str) -> Result<(), TestClusterError> {
        self.require_capability()?;
        let name = resolve_name(node)?;
        self.inner.restart(&name).await?;
        Ok(())
    }

    /// Sever the distribution link between two members without stopping either.
    ///
    /// One side observes `nodedown`, then the other; a third member bridging the
    /// two stays connected to both. The link stays down until [`Self::heal`].
    /// Both nodes stay alive; only the link goes away. This is the distribution
    /// analogue of `peer`/iptables partition tests.
    ///
    /// # Errors
    ///
    /// [`TestClusterError::CapabilityRequired`],
    /// [`TestClusterError::InvalidName`], or a [`TestClusterError::Member`] for a
    /// down endpoint or a control-lane failure.
    pub async fn sever(&mut self, a: &str, b: &str) -> Result<(), TestClusterError> {
        self.require_capability()?;
        let a = resolve_name(a)?;
        let b = resolve_name(b)?;
        self.inner.sever(&a, &b).await?;
        Ok(())
    }

    /// Partition the cluster: sever every link crossing between `group_a` and
    /// `group_b`, leaving intra-group links up.
    ///
    /// # Errors
    ///
    /// As [`Self::sever`], for the first cross-group pair that fails.
    pub async fn partition(
        &mut self,
        group_a: &[&str],
        group_b: &[&str],
    ) -> Result<(), TestClusterError> {
        self.require_capability()?;
        let group_a = resolve_names(group_a)?;
        let group_b = resolve_names(group_b)?;
        self.inner.partition(&group_a, &group_b).await?;
        Ok(())
    }

    /// Reconnect every severed link and wait for the mesh to reconverge; the
    /// healed links observe `nodeup`.
    ///
    /// # Errors
    ///
    /// [`TestClusterError::CapabilityRequired`] or a [`TestClusterError::Member`]
    /// for a reconnect or convergence failure.
    pub async fn heal(&mut self) -> Result<(), TestClusterError> {
        self.require_capability()?;
        self.inner.heal().await?;
        Ok(())
    }

    /// The links currently severed, as ordered `(low, high)` node-name pairs.
    #[must_use]
    pub fn severed_links(&self) -> Vec<(NodeName, NodeName)> {
        self.inner.severed_links()
    }

    /// Drop the next `count` application messages arriving at `to` from `from`.
    ///
    /// Only messages are dropped; the link stays healthy (control frames pass
    /// through). This is the frame-level message-loss fault, distinct from
    /// [`Self::sever`], which removes the whole link.
    ///
    /// # Errors
    ///
    /// [`TestClusterError::CapabilityRequired`],
    /// [`TestClusterError::InvalidName`], or a [`TestClusterError::Member`] when
    /// `to` is down or its control lane fails.
    pub async fn drop_messages(
        &mut self,
        from: &str,
        to: &str,
        count: usize,
    ) -> Result<(), TestClusterError> {
        self.require_capability()?;
        let from = resolve_name(from)?;
        let to = resolve_name(to)?;
        self.inner.drop_messages(&from, &to, count).await?;
        Ok(())
    }

    /// Deliver the next `count` application messages arriving at `to` from `from`
    /// twice.
    ///
    /// # Errors
    ///
    /// As [`Self::drop_messages`].
    pub async fn duplicate_messages(
        &mut self,
        from: &str,
        to: &str,
        count: usize,
    ) -> Result<(), TestClusterError> {
        self.require_capability()?;
        let from = resolve_name(from)?;
        let to = resolve_name(to)?;
        self.inner.duplicate_messages(&from, &to, count).await?;
        Ok(())
    }

    /// Reorder application messages arriving at `to` from `from`: hold each group
    /// of `window` and release it reversed.
    ///
    /// # Errors
    ///
    /// As [`Self::drop_messages`].
    pub async fn reorder_messages(
        &mut self,
        from: &str,
        to: &str,
        window: usize,
    ) -> Result<(), TestClusterError> {
        self.require_capability()?;
        let from = resolve_name(from)?;
        let to = resolve_name(to)?;
        self.inner.reorder_messages(&from, &to, window).await?;
        Ok(())
    }

    /// Remove any inbound message fault installed on `to` for frames from `from`.
    ///
    /// # Errors
    ///
    /// As [`Self::drop_messages`].
    pub async fn clear_link_fault(&mut self, from: &str, to: &str) -> Result<(), TestClusterError> {
        self.require_capability()?;
        let from = resolve_name(from)?;
        let to = resolve_name(to)?;
        self.inner.clear_link_fault(&from, &to).await?;
        Ok(())
    }

    /// Gracefully stop every member and release the shared EPMD lease.
    ///
    /// Dropping the cluster also tears everything down; call this for a bounded,
    /// deterministic shutdown that awaits application drains.
    pub async fn stop(self) {
        let _ = self.inner.stop().await;
    }

    fn require_capability(&self) -> Result<TestCapability, TestClusterError> {
        self.capability.ok_or(TestClusterError::CapabilityRequired)
    }

    fn running_node(&self, node: &str) -> Result<TestNode, TestClusterError> {
        let name = resolve_name(node)?;
        if !self.names.contains(&name) {
            return Err(TestClusterError::UnknownMember { node: name });
        }
        self.inner
            .node_arc(&name)
            .map(|inner| TestNode { inner })
            .ok_or(TestClusterError::MemberDown { node: name })
    }
}

impl std::fmt::Debug for TestCluster {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TestCluster")
            .field("members", &self.names)
            .field("test_capability", &self.has_test_capability())
            .finish_non_exhaustive()
    }
}

/// Resolve a given member name to a full node name, appending the loopback host
/// when the caller passed a bare short name.
fn resolve_name(given: &str) -> Result<NodeName, TestClusterError> {
    let candidate = if given.contains('@') {
        given.to_owned()
    } else {
        format!("{given}@{DEFAULT_HOST}")
    };
    NodeName::parse(&candidate).map_err(|_| TestClusterError::InvalidName {
        name: given.to_owned(),
    })
}

/// Resolve a slice of given member names.
fn resolve_names(given: &[&str]) -> Result<Vec<NodeName>, TestClusterError> {
    given.iter().map(|name| resolve_name(name)).collect()
}

#[cfg(test)]
mod tests {
    use super::resolve_name;

    #[test]
    fn resolve_name_appends_loopback_host_to_bare_names() {
        assert_eq!(resolve_name("a").unwrap().as_str(), "a@127.0.0.1");
    }

    #[test]
    fn resolve_name_keeps_a_fully_qualified_name() {
        assert_eq!(resolve_name("b@10.0.0.4").unwrap().as_str(), "b@10.0.0.4");
    }

    #[test]
    fn resolve_name_rejects_empty_input() {
        assert!(resolve_name("").is_err());
    }
}
