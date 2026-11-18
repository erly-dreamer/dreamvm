//! In-process full-mesh composition for embedded DREAM runtimes.
//!
//! Blocking cluster lifecycle methods run directly on ordinary OS threads and
//! in `tokio::task::spawn_blocking`. A direct call from a multi-thread Tokio
//! task hands its worker off. A direct call on a current-thread runtime, DREAM
//! scheduler slot, or fiber panics. Prefer the async methods in async code.

use std::collections::HashSet;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use dreamvm_host_runtime::{BootError, Node, ShutdownError, ShutdownOutcome, Vm, VmConfig};
use erly_symbols::NodeName;

use crate::NamedNodeConfig;
use crate::link_fault::LinkFaultMode;
use crate::runtime::{DistributionControl, DistributionControlError};
use crate::{EpmdLease, EpmdOwnership, EpmdStartError, EpmdStrategy, VmConfigNodeExt};

const CLUSTER_RUNTIME_WORKERS: usize = 2;
const TOPOLOGY_OPERATION_TIMEOUT: Duration = Duration::from_secs(5);
const TOPOLOGY_POLL_INTERVAL: Duration = Duration::from_millis(10);

struct MemberConfig {
    name: NodeName,
    config: VmConfig,
}

/// A running or downed member of a [`LocalCluster`].
///
/// The `base_config` is the caller's declared [`VmConfig`] without the
/// cluster-appended Tokio handle or named-distribution service. A restart
/// re-applies both from the surviving cluster's shared runtime and EPMD lease,
/// so a restarted member keeps its declared code, applications, and process
/// limits while re-registering under the same node identity (local takeover).
struct Member {
    name: NodeName,
    base_config: VmConfig,
    state: MemberState,
}

enum MemberState {
    /// The member VM is booted and its distribution control lane is live. The
    /// `Vm` is boxed to keep the enum small (the down variant carries nothing).
    Running {
        vm: Box<Vm>,
        control: DistributionControl,
    },
    /// The member was taken down by [`LocalCluster::kill`]. Its node name is
    /// free for a same-identity restart; no VM or control lane is held.
    Down,
}

impl Member {
    fn running(&self) -> Option<(&Vm, &DistributionControl)> {
        match &self.state {
            MemberState::Running { vm, control } => Some((vm.as_ref(), control)),
            MemberState::Down => None,
        }
    }

    fn is_running(&self) -> bool {
        matches!(self.state, MemberState::Running { .. })
    }
}

/// Configuration for a full-mesh cluster of embedded DREAM VMs.
///
/// Every member uses the same cookie, Tokio runtime, and EPMD service. Each
/// still owns an independent scheduler, process table, distribution listener,
/// peer pool, and application state. Membership declares a full mesh: startup
/// does not return until every member observes every other member.
///
/// The default owns a private embedded EPMD on an OS-assigned loopback port and
/// a two-worker Tokio runtime. [`Self::tokio_handle`] instead borrows a host
/// runtime. [`Self::epmd`] can borrow an external EPMD or select `Auto` policy.
/// Its [`fmt::Debug`] output redacts the shared distribution cookie.
#[derive(Clone)]
pub struct LocalClusterConfig {
    cookie: String,
    epmd_strategy: EpmdStrategy,
    epmd_address: SocketAddr,
    tokio_handle: Option<tokio::runtime::Handle>,
    members: Vec<MemberConfig>,
}

impl fmt::Debug for LocalClusterConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LocalClusterConfig")
            .field("cookie", &"[REDACTED]")
            .field("epmd_strategy", &self.epmd_strategy)
            .field("epmd_address", &self.epmd_address)
            .field(
                "tokio_runtime",
                &if self.tokio_handle.is_some() {
                    "borrowed"
                } else {
                    "owned"
                },
            )
            .field(
                "members",
                &self
                    .members
                    .iter()
                    .map(|member| &member.name)
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl Clone for MemberConfig {
    fn clone(&self) -> Self {
        Self {
            name: self.name.clone(),
            config: self.config.clone(),
        }
    }
}

impl LocalClusterConfig {
    /// Configure an empty full-mesh cluster using one shared cookie.
    #[must_use]
    pub fn new(cookie: impl Into<String>) -> Self {
        Self {
            cookie: cookie.into(),
            epmd_strategy: EpmdStrategy::Embedded,
            epmd_address: SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            tokio_handle: None,
            members: Vec::new(),
        }
    }

    /// Select how the cluster root acquires its one shared EPMD service.
    ///
    /// `Embedded` with port zero, the default, gives this cluster a private
    /// OS-assigned port. Every member borrows that resulting lease; EPMD is
    /// stopped only after all members have stopped.
    #[must_use]
    pub fn epmd(mut self, strategy: EpmdStrategy, address: SocketAddr) -> Self {
        self.epmd_strategy = strategy;
        self.epmd_address = address;
        self
    }

    /// Lend one host-owned Tokio runtime to the cluster and every member VM.
    ///
    /// The host runtime must outlive the returned [`LocalCluster`]. Stopping or
    /// dropping the cluster does not stop a borrowed runtime.
    #[must_use]
    pub fn tokio_handle(mut self, handle: tokio::runtime::Handle) -> Self {
        self.tokio_handle = Some(handle);
        self
    }

    /// Add one named VM to the declared full mesh.
    ///
    /// `config` sets this member's code, applications, environment, and
    /// process limits. Cluster composition supplies its Tokio handle and named
    /// distribution service. VM-local services already attached to `config`
    /// remain attached and start before the distribution service.
    #[must_use]
    pub fn node(mut self, name: NodeName, config: VmConfig) -> Self {
        self.members.push(MemberConfig { name, config });
        self
    }
}

/// Why an in-process cluster could not establish its declared full mesh.
#[derive(Debug, thiserror::Error)]
pub enum LocalClusterStartError {
    /// A cluster must have at least one VM.
    #[error("a local cluster requires at least one member")]
    NoMembers,
    /// Full-mesh membership is keyed by unique node names.
    #[error("duplicate local-cluster member {node:?}")]
    DuplicateNode {
        /// The repeated name.
        node: NodeName,
    },
    /// The cluster-owned Tokio runtime could not be constructed.
    #[error("could not build the local-cluster Tokio runtime: {source}")]
    TokioRuntime {
        /// Tokio's runtime-construction failure.
        #[source]
        source: std::io::Error,
    },
    /// Tokio cancelled the blocking cluster-start task.
    #[error("Tokio cancelled DREAM's local-cluster startup task")]
    StartTaskCancelled {
        /// The original Tokio task failure.
        #[source]
        source: tokio::task::JoinError,
    },
    /// The blocking startup task panicked before it could report an error.
    #[error("DREAM's local-cluster startup task panicked")]
    StartTaskPanicked {
        /// The original Tokio task failure.
        #[source]
        source: tokio::task::JoinError,
    },
    /// The shared EPMD service could not be acquired.
    #[error("could not acquire local-cluster EPMD: {source}")]
    Epmd {
        /// The EPMD acquisition failure.
        #[source]
        source: EpmdStartError,
    },
    /// One member failed during ordinary `Vm` boot.
    #[error("local-cluster member {node:?} could not boot: {source}")]
    NodeBoot {
        /// The member which failed.
        node: NodeName,
        /// Its typed embedded boot error.
        #[source]
        source: BootError,
    },
    /// A member booted but did not publish its distribution control handle.
    #[error("local-cluster member {node:?} did not publish distribution control")]
    DistributionControlUnavailable {
        /// The affected member.
        node: NodeName,
    },
    /// The initiating distribution runtime could not establish the connection.
    #[error("local-cluster connection {from:?} -> {to:?} failed: {source}")]
    Connect {
        /// The dialing member.
        from: NodeName,
        /// The target member.
        to: NodeName,
        /// The coordinator or transport failure.
        #[source]
        source: crate::NodeCoordError,
    },
    /// A member's distribution control lane stopped during startup.
    #[error("local-cluster distribution control stopped for {node:?} during {operation}")]
    DistributionControlStopped {
        /// The affected member.
        node: NodeName,
        /// The startup operation which lost its owner.
        operation: &'static str,
    },
    /// A member's distribution control operation exceeded its deadline.
    #[error("local-cluster distribution control timed out for {node:?} during {operation}")]
    DistributionControlTimeout {
        /// The affected member.
        node: NodeName,
        /// The startup operation which exceeded its deadline.
        operation: &'static str,
    },
    /// The physical dials completed but the mesh did not converge in time.
    #[error(
        "local-cluster topology did not converge for {node:?}: expected {expected:?}, observed {observed:?}"
    )]
    TopologyTimeout {
        /// The member whose view remained incomplete.
        node: NodeName,
        /// The other declared members.
        expected: Vec<NodeName>,
        /// The last BEAM-visible peer view.
        observed: Vec<NodeName>,
    },
}

/// Why a single-member lifecycle operation on a running [`LocalCluster`] could
/// not complete.
///
/// These are the failure modes of [`LocalCluster::kill`] and
/// [`LocalCluster::restart`], distinct from whole-cluster startup.
#[derive(Debug, thiserror::Error)]
pub enum LocalClusterMemberError {
    /// The named node is not a declared member of this cluster.
    #[error("{node:?} is not a member of this cluster")]
    UnknownMember {
        /// The name that did not match any declared member.
        node: NodeName,
    },
    /// [`LocalCluster::kill`] was asked to take down an already-down member.
    #[error("cluster member {node:?} is already down")]
    AlreadyDown {
        /// The member that was already down.
        node: NodeName,
    },
    /// [`LocalCluster::restart`] was asked to restart a still-running member.
    #[error("cluster member {node:?} is already running")]
    AlreadyRunning {
        /// The member that was still running.
        node: NodeName,
    },
    /// A restart could not re-boot the member or re-establish its mesh edges.
    /// The member is left down; the cluster's other members are unaffected.
    #[error("cluster member could not be restarted: {source}")]
    Restart {
        /// The boot, connection, or convergence failure from the restart.
        #[source]
        source: LocalClusterStartError,
    },
    /// A link operation named a member that is currently down.
    #[error("cluster member {node:?} is currently down")]
    MemberDown {
        /// The down member named by a `sever` / `partition`.
        node: NodeName,
    },
    /// A `sever` could not reach a member's distribution-control lane.
    #[error("cluster member {node:?} distribution control {operation} during a link operation")]
    LinkControl {
        /// The member whose control lane failed.
        node: NodeName,
        /// What the lane did (`"timed out"` / `"stopped"`).
        operation: &'static str,
    },
    /// A `heal` could not reconnect a severed link or reconverge the mesh.
    #[error("cluster links could not be healed: {source}")]
    Heal {
        /// The connection or convergence failure from the heal.
        #[source]
        source: LocalClusterStartError,
    },
    /// Tokio cancelled the blocking member-lifecycle task.
    #[error("Tokio cancelled DREAM's cluster member task")]
    TaskCancelled {
        /// The original Tokio task failure.
        #[source]
        source: tokio::task::JoinError,
    },
    /// The blocking member-lifecycle task panicked.
    #[error("DREAM's cluster member task panicked")]
    TaskPanicked {
        /// The original Tokio task failure.
        #[source]
        source: tokio::task::JoinError,
    },
}

/// A running full-mesh cluster of independent DREAM VMs in one OS process.
///
/// The cluster is a lifecycle and topology convenience, not a security
/// boundary. It does not migrate workloads, reconnect failed peers on a timer,
/// or add production discovery policy. Dropping it aborts each VM and signals
/// the shared EPMD; call [`Self::stop`] for bounded application drains and
/// deterministic network teardown.
pub struct LocalCluster {
    cookie: String,
    members: Vec<Member>,
    /// Links currently severed by [`LocalCluster::sever`] / `partition`, keyed
    /// as an ordered `(low, high)` node-name pair so direction does not matter.
    /// [`LocalCluster::heal`] reconnects exactly these.
    severed: HashSet<(NodeName, NodeName)>,
    epmd: Option<EpmdLease>,
    runtime_handle: tokio::runtime::Handle,
    owned_runtime: Option<tokio::runtime::Runtime>,
}

impl std::fmt::Debug for LocalCluster {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LocalCluster")
            .field(
                "members",
                &self
                    .members
                    .iter()
                    .map(|member| (&member.name, member.is_running()))
                    .collect::<Vec<_>>(),
            )
            .field("epmd_address", &self.epmd_address())
            .field("epmd_ownership", &self.epmd_ownership())
            .finish_non_exhaustive()
    }
}

impl LocalCluster {
    /// Start every member and establish the declared full mesh.
    ///
    /// Partial startup is rolled back in reverse member order. The shared EPMD
    /// listener is released before an error returns.
    ///
    /// # Errors
    ///
    /// Returns [`LocalClusterStartError`] for invalid membership, runtime or
    /// EPMD acquisition failure, member boot failure, a failed connection, or
    /// a mesh which does not become visible to every VM before the deadline.
    /// [`LocalClusterStartError::StartTaskCancelled`] and
    /// [`LocalClusterStartError::StartTaskPanicked`] preserve failures from
    /// Tokio's blocking startup task separately.
    ///
    /// # Cancellation
    ///
    /// Cancelling startup does not leak a partial cluster. Construction
    /// finishes on Tokio's blocking pool and the unobserved cluster is dropped.
    // Preserve the exact typed boot/source failure without allocating to report it.
    #[allow(clippy::result_large_err)]
    pub async fn start(config: LocalClusterConfig) -> Result<Self, LocalClusterStartError> {
        tokio::task::spawn_blocking(move || Self::start_blocking(config))
            .await
            .map_err(classify_start_task_error)?
    }

    /// Blocking twin of [`Self::start`] for callers outside an async runtime.
    ///
    /// # Errors
    ///
    /// The configuration is validated first:
    /// [`LocalClusterStartError::NoMembers`] and
    /// [`LocalClusterStartError::DuplicateNode`] report a `config` that does
    /// not describe a mesh. Startup then reports
    /// [`LocalClusterStartError::TokioRuntime`] or
    /// [`LocalClusterStartError::Epmd`] for the shared resources,
    /// [`LocalClusterStartError::NodeBoot`] for a member that could not boot,
    /// and [`LocalClusterStartError::Connect`] for a mesh edge that could not
    /// be established. A member whose distribution control lane never
    /// appeared, stopped, or timed out reports the matching
    /// `DistributionControl*` variant.
    ///
    /// Any member already started is torn down before the error returns.
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while startup runs.
    // Preserve the exact typed boot/source failure without allocating to report it.
    #[allow(clippy::result_large_err)]
    pub fn start_blocking(config: LocalClusterConfig) -> Result<Self, LocalClusterStartError> {
        dreamvm_host_runtime::blocking::run(|| Self::start_blocking_inner(config))
    }

    // Preserve the exact typed boot/source failure without allocating to report it.
    #[allow(clippy::result_large_err)]
    fn start_blocking_inner(config: LocalClusterConfig) -> Result<Self, LocalClusterStartError> {
        validate_config(&config)?;

        let (runtime_handle, owned_runtime) = match config.tokio_handle {
            Some(handle) => (handle, None),
            None => {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(CLUSTER_RUNTIME_WORKERS)
                    .enable_all()
                    .build()
                    .map_err(|source| LocalClusterStartError::TokioRuntime { source })?;
                (runtime.handle().clone(), Some(runtime))
            }
        };

        let epmd = match runtime_handle
            .block_on(EpmdLease::start(config.epmd_strategy, config.epmd_address))
        {
            Ok(epmd) => epmd,
            Err(source) => {
                release_owned_runtime(owned_runtime);
                return Err(LocalClusterStartError::Epmd { source });
            }
        };
        let epmd_address = epmd.address();
        let mut cluster = Self {
            cookie: config.cookie,
            members: Vec::with_capacity(config.members.len()),
            severed: HashSet::new(),
            epmd: Some(epmd),
            runtime_handle,
            owned_runtime,
        };

        for member in config.members {
            match boot_member(
                &member.name,
                member.config.clone(),
                &cluster.cookie,
                &cluster.runtime_handle,
                epmd_address,
            ) {
                Ok((vm, control)) => cluster.members.push(Member {
                    name: member.name,
                    base_config: member.config,
                    state: MemberState::Running {
                        vm: Box::new(vm),
                        control,
                    },
                }),
                Err(error) => {
                    cluster.rollback_start();
                    return Err(error);
                }
            }
        }

        let snapshot = cluster.running_snapshot();
        if let Err(error) = connect_full_mesh(&snapshot).and_then(|()| await_full_mesh(&snapshot)) {
            cluster.rollback_start();
            return Err(error);
        }
        Ok(cluster)
    }

    /// Borrow the host-facing handle for one named member.
    ///
    /// Returns `None` for an unknown name and for a member that is currently
    /// down (see [`Self::kill`]).
    #[must_use]
    pub fn node(&self, name: &NodeName) -> Option<&Node> {
        self.members
            .iter()
            .find(|member| &member.name == name)
            .and_then(|member| member.running())
            .map(|(vm, _)| vm.node())
    }

    /// Iterate member names in declaration order.
    ///
    /// Down members remain listed; use [`Self::is_member_running`] to
    /// distinguish them.
    pub fn member_names(&self) -> impl ExactSizeIterator<Item = &NodeName> {
        self.members.iter().map(|member| &member.name)
    }

    /// Whether the named member currently has a running VM.
    ///
    /// Returns `false` for an unknown name and for a member taken down by
    /// [`Self::kill`] that has not been restarted.
    #[must_use]
    pub fn is_member_running(&self, name: &NodeName) -> bool {
        self.members
            .iter()
            .any(|member| &member.name == name && member.is_running())
    }

    /// The shared EPMD address used by every member.
    ///
    /// # Panics
    ///
    /// Panics if the cluster no longer holds its EPMD lease. A live
    /// `LocalCluster` always does: the lease is acquired before any member
    /// boots and is released only by [`Self::stop`] / [`Self::stop_blocking`],
    /// which consume the cluster, by the rollback of a failed start, which
    /// returns the error instead of a cluster, or by `Drop`.
    #[must_use]
    pub fn epmd_address(&self) -> SocketAddr {
        self.epmd
            .as_ref()
            .expect("a live cluster owns an EPMD lease")
            .address()
    }

    /// Whether this cluster owns or borrows the shared EPMD service.
    ///
    /// # Panics
    ///
    /// Panics under the same unreachable condition as [`Self::epmd_address`].
    #[must_use]
    pub fn epmd_ownership(&self) -> EpmdOwnership {
        self.epmd
            .as_ref()
            .expect("a live cluster owns an EPMD lease")
            .ownership()
    }

    /// Take one member down while retaining its identity for a later restart.
    ///
    /// The member's VM is gracefully stopped so its peers observe an ordinary
    /// `nodedown` and its node name is released from the shared EPMD. The
    /// declared [`VmConfig`] is retained so [`Self::restart`] can boot a fresh
    /// incarnation under the same node name (local takeover). The cluster's
    /// other members keep running.
    ///
    /// This is the failover primitive: a member goes away and can come back
    /// with a stable identity. It is a deterministic in-process member stop,
    /// not a wire-level fault injection; corrupting or delaying live links is
    /// the distribution transport hook's job, not this method's.
    ///
    /// # Errors
    ///
    /// [`LocalClusterMemberError::UnknownMember`] for an unknown name and
    /// [`LocalClusterMemberError::AlreadyDown`] for a member that is not
    /// currently running.
    // Preserve the exact typed boot/source failure without allocating to report it.
    #[allow(clippy::result_large_err)]
    pub async fn kill(&mut self, name: &NodeName) -> Result<(), LocalClusterMemberError> {
        let (vm, _control) = self.take_member_vm(name)?;
        let _ = vm.stop().await;
        Ok(())
    }

    /// Blocking twin of [`Self::kill`].
    ///
    /// # Errors
    ///
    /// Same conditions as [`Self::kill`]: [`LocalClusterMemberError::UnknownMember`]
    /// for an unknown name and [`LocalClusterMemberError::AlreadyDown`] for a
    /// member that is not currently running.
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    // Preserve the exact typed boot/source failure without allocating to report it.
    #[allow(clippy::result_large_err)]
    pub fn kill_blocking(&mut self, name: &NodeName) -> Result<(), LocalClusterMemberError> {
        let (vm, _control) = self.take_member_vm(name)?;
        dreamvm_host_runtime::blocking::run(move || {
            let _ = vm.stop_blocking();
        });
        Ok(())
    }

    /// Restart a downed member under its original node identity.
    ///
    /// A fresh VM boots from the member's declared [`VmConfig`], the shared
    /// Tokio runtime, and the shared EPMD lease, registering under the same node
    /// name. It then dials every currently-running member and startup returns
    /// only after the full mesh is visible to every member again. On failure the
    /// member is left down and the other members are unaffected.
    ///
    /// # Errors
    ///
    /// [`LocalClusterMemberError::UnknownMember`] for an unknown name,
    /// [`LocalClusterMemberError::AlreadyRunning`] for a member that is still
    /// up, [`LocalClusterMemberError::Restart`] for a boot, connection, or
    /// convergence failure, and the task variants for a cancelled or panicked
    /// blocking boot task.
    // Preserve the exact typed boot/source failure without allocating to report it.
    #[allow(clippy::result_large_err)]
    pub async fn restart(&mut self, name: &NodeName) -> Result<(), LocalClusterMemberError> {
        let index = self.prepare_restart(name)?;
        let member = &self.members[index];
        let boot_name = member.name.clone();
        let base_config = member.base_config.clone();
        let cookie = self.cookie.clone();
        let handle = self.runtime_handle.clone();
        let epmd_address = self.epmd_address();
        let peers = self.running_snapshot();
        let (vm, control) = tokio::task::spawn_blocking(move || {
            dreamvm_host_runtime::blocking::run(move || {
                restart_member_blocking(
                    &boot_name,
                    base_config,
                    &cookie,
                    &handle,
                    epmd_address,
                    peers,
                )
            })
        })
        .await
        .map_err(classify_member_task_error)?
        .map_err(|source| LocalClusterMemberError::Restart { source })?;
        self.members[index].state = MemberState::Running {
            vm: Box::new(vm),
            control,
        };
        Ok(())
    }

    /// Blocking twin of [`Self::restart`].
    ///
    /// # Errors
    ///
    /// Same conditions as [`Self::restart`]: [`LocalClusterMemberError::UnknownMember`]
    /// for an unknown name, [`LocalClusterMemberError::AlreadyRunning`] for a
    /// member that is still up, and [`LocalClusterMemberError::Restart`] for a
    /// boot, connection, or convergence failure.
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    // Preserve the exact typed boot/source failure without allocating to report it.
    #[allow(clippy::result_large_err)]
    pub fn restart_blocking(&mut self, name: &NodeName) -> Result<(), LocalClusterMemberError> {
        let index = self.prepare_restart(name)?;
        let boot_name = &self.members[index].name;
        let base_config = self.members[index].base_config.clone();
        let cookie = &self.cookie;
        let handle = &self.runtime_handle;
        let epmd_address = self.epmd_address();
        let peers = self.running_snapshot();
        let (vm, control) = dreamvm_host_runtime::blocking::run(move || {
            restart_member_blocking(boot_name, base_config, cookie, handle, epmd_address, peers)
        })
        .map_err(|source| LocalClusterMemberError::Restart { source })?;
        self.members[index].state = MemberState::Running {
            vm: Box::new(vm),
            control,
        };
        Ok(())
    }

    /// Sever the link between two running members without stopping either.
    ///
    /// One side disconnects and fanouts `nodedown`; the other observes the
    /// closed link on its next drive. Other links are untouched, so a third
    /// member bridging the two stays connected to both. The severed link stays
    /// down (the cluster runs no reconnect timer) until [`Self::heal`]. This is
    /// the link-level fault OTP models with iptables or `erlang:disconnect_node/1`.
    ///
    /// # Errors
    ///
    /// [`LocalClusterMemberError::UnknownMember`] / `MemberDown` when an
    /// endpoint is not a running member, and `LinkControl` when the
    /// distribution-control lane times out or has stopped.
    // Preserve the exact typed boot/source failure without allocating to report it.
    #[allow(clippy::result_large_err)]
    pub async fn sever(
        &mut self,
        a: &NodeName,
        b: &NodeName,
    ) -> Result<(), LocalClusterMemberError> {
        let control = self.running_control(a)?.clone();
        self.require_running(b)?;
        let target = b.clone();
        let dialer = a.clone();
        tokio::task::spawn_blocking(move || {
            control.disconnect(&target, TOPOLOGY_OPERATION_TIMEOUT)
        })
        .await
        .map_err(classify_member_task_error)?
        .map_err(|error| link_control_error(&dialer, error))?;
        self.severed.insert(link_key(a, b));
        Ok(())
    }

    /// Sever every link that crosses between `group_a` and `group_b`.
    ///
    /// Intra-group links are untouched. This is `sever` applied to every
    /// cross-group pair, so it produces a clean two-way network partition when
    /// the two groups together cover the cluster.
    ///
    /// # Errors
    ///
    /// As [`Self::sever`], for the first pair that fails.
    // Preserve the exact typed boot/source failure without allocating to report it.
    #[allow(clippy::result_large_err)]
    pub async fn partition(
        &mut self,
        group_a: &[NodeName],
        group_b: &[NodeName],
    ) -> Result<(), LocalClusterMemberError> {
        for a in group_a {
            for b in group_b {
                self.sever(a, b).await?;
            }
        }
        Ok(())
    }

    /// Reconnect every severed link and wait for the full mesh to reconverge.
    ///
    /// Each severed pair whose endpoints are both running is redialled; both
    /// ends then observe `nodeup`. A pair with a downed endpoint (later killed)
    /// is dropped from the severed set without a redial. After a successful heal
    /// the cluster is a full mesh among its running members again.
    ///
    /// # Errors
    ///
    /// [`LocalClusterMemberError::Heal`] for a connection or convergence
    /// failure. The severed set is left intact on failure so a retry is precise.
    // Preserve the exact typed boot/source failure without allocating to report it.
    #[allow(clippy::result_large_err)]
    pub async fn heal(&mut self) -> Result<(), LocalClusterMemberError> {
        let mut reconnects = Vec::new();
        for (a, b) in &self.severed {
            if let (Some(from), true) = (self.member_control(a), self.is_member_running(b)) {
                reconnects.push(((a.clone(), from.clone()), b.clone()));
            }
        }
        let snapshot = self.running_snapshot();
        tokio::task::spawn_blocking(move || {
            for (from, to) in &reconnects {
                connect_edge(from, to)?;
            }
            await_full_mesh(&snapshot)
        })
        .await
        .map_err(classify_member_task_error)?
        .map_err(|source| LocalClusterMemberError::Heal { source })?;
        self.severed.clear();
        Ok(())
    }

    /// The links currently severed by [`Self::sever`] / [`Self::partition`], as
    /// ordered `(low, high)` node-name pairs.
    #[must_use]
    pub fn severed_links(&self) -> Vec<(NodeName, NodeName)> {
        let mut links = self.severed.iter().cloned().collect::<Vec<_>>();
        links.sort();
        links
    }

    /// Drop the next `count` application messages arriving at `to` from `from`.
    ///
    /// Only messages are dropped; control frames pass through, so the link stays
    /// healthy (unlike [`Self::sever`]). This is a receiver-side simulation of
    /// message loss at the frame level.
    ///
    /// # Errors
    ///
    /// [`LocalClusterMemberError::UnknownMember`] / `MemberDown` when `to` is not
    /// running, or `LinkControl` when its control lane fails.
    // Preserve the exact typed boot/source failure without allocating to report it.
    #[allow(clippy::result_large_err)]
    pub async fn drop_messages(
        &self,
        from: &NodeName,
        to: &NodeName,
        count: usize,
    ) -> Result<(), LocalClusterMemberError> {
        self.install_link_fault(from, to, Some(LinkFaultMode::Drop { remaining: count }))
            .await
    }

    /// Deliver the next `count` application messages arriving at `to` from `from`
    /// twice.
    ///
    /// # Errors
    ///
    /// As [`Self::drop_messages`].
    // Preserve the exact typed boot/source failure without allocating to report it.
    #[allow(clippy::result_large_err)]
    pub async fn duplicate_messages(
        &self,
        from: &NodeName,
        to: &NodeName,
        count: usize,
    ) -> Result<(), LocalClusterMemberError> {
        self.install_link_fault(
            from,
            to,
            Some(LinkFaultMode::Duplicate { remaining: count }),
        )
        .await
    }

    /// Reorder application messages arriving at `to` from `from`: hold each group
    /// of `window` messages and release it reversed.
    ///
    /// Clearing the fault (or cluster teardown) before a group fills discards the
    /// partially buffered messages.
    ///
    /// # Errors
    ///
    /// As [`Self::drop_messages`].
    // Preserve the exact typed boot/source failure without allocating to report it.
    #[allow(clippy::result_large_err)]
    pub async fn reorder_messages(
        &self,
        from: &NodeName,
        to: &NodeName,
        window: usize,
    ) -> Result<(), LocalClusterMemberError> {
        self.install_link_fault(
            from,
            to,
            Some(LinkFaultMode::Reorder {
                window,
                buffer: Vec::new(),
            }),
        )
        .await
    }

    /// Remove any inbound message fault installed on `to` for frames from `from`.
    ///
    /// # Errors
    ///
    /// As [`Self::drop_messages`].
    // Preserve the exact typed boot/source failure without allocating to report it.
    #[allow(clippy::result_large_err)]
    pub async fn clear_link_fault(
        &self,
        from: &NodeName,
        to: &NodeName,
    ) -> Result<(), LocalClusterMemberError> {
        self.install_link_fault(from, to, None).await
    }

    // Preserve the exact typed boot/source failure without allocating to report it.
    #[allow(clippy::result_large_err)]
    async fn install_link_fault(
        &self,
        from: &NodeName,
        to: &NodeName,
        mode: Option<LinkFaultMode>,
    ) -> Result<(), LocalClusterMemberError> {
        let control = self.running_control(to)?.clone();
        let source = from.clone();
        let receiver = to.clone();
        tokio::task::spawn_blocking(move || {
            control.set_link_fault(source, mode, TOPOLOGY_OPERATION_TIMEOUT)
        })
        .await
        .map_err(classify_member_task_error)?
        .map_err(|error| link_control_error(&receiver, error))?;
        Ok(())
    }

    fn member_control(&self, name: &NodeName) -> Option<&DistributionControl> {
        self.members
            .iter()
            .find(|member| &member.name == name)
            .and_then(|member| member.running())
            .map(|(_, control)| control)
    }

    // Preserve the exact typed boot/source failure without allocating to report it.
    #[allow(clippy::result_large_err)]
    fn running_control(
        &self,
        name: &NodeName,
    ) -> Result<&DistributionControl, LocalClusterMemberError> {
        let member = self
            .members
            .iter()
            .find(|member| &member.name == name)
            .ok_or_else(|| LocalClusterMemberError::UnknownMember { node: name.clone() })?;
        member
            .running()
            .map(|(_, control)| control)
            .ok_or_else(|| LocalClusterMemberError::MemberDown { node: name.clone() })
    }

    // Preserve the exact typed boot/source failure without allocating to report it.
    #[allow(clippy::result_large_err)]
    fn require_running(&self, name: &NodeName) -> Result<(), LocalClusterMemberError> {
        self.running_control(name).map(|_| ())
    }

    /// Gracefully stop every member and then release shared EPMD ownership.
    ///
    /// Members stop in reverse declaration order so dependencies can be
    /// declared first and retained longest. Outcomes are returned in original
    /// declaration order for stable lookup and reporting. Members already down
    /// (via [`Self::kill`]) are omitted from the returned outcomes.
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while shutdown runs.
    pub fn stop_blocking(mut self) -> Vec<(NodeName, ShutdownOutcome)> {
        dreamvm_host_runtime::blocking::run(|| {
            let outcomes = self.stop_members();
            self.stop_epmd();
            self.release_runtime();
            outcomes
        })
    }

    /// Async twin of [`Self::stop_blocking`]. Each member retains a Tokio task
    /// failure separately from its scheduler shutdown outcome. Members already
    /// down (via [`Self::kill`]) are omitted from the returned outcomes.
    pub async fn stop(mut self) -> Vec<(NodeName, Result<ShutdownOutcome, ShutdownError>)> {
        let mut outcomes = Vec::with_capacity(self.members.len());
        while let Some(mut member) = self.members.pop() {
            if let MemberState::Running { vm, .. } =
                std::mem::replace(&mut member.state, MemberState::Down)
            {
                outcomes.push((member.name, (*vm).stop().await));
            }
        }
        outcomes.reverse();
        if let Some(epmd) = self.epmd.take() {
            epmd.shutdown().await;
        }
        self.release_runtime();
        outcomes
    }

    /// Clone the `(name, control)` pair of every currently-running member, in
    /// declaration order. The clone decouples mesh formation from the borrow of
    /// `self`, so it can run on Tokio's blocking pool during a restart.
    fn running_snapshot(&self) -> Vec<(NodeName, DistributionControl)> {
        self.members
            .iter()
            .filter_map(|member| {
                member
                    .running()
                    .map(|(_, control)| (member.name.clone(), control.clone()))
            })
            .collect()
    }

    /// Validate that `name` is a member that can be restarted and return its
    /// index. Does not mutate state.
    // Preserve the exact typed boot/source failure without allocating to report it.
    #[allow(clippy::result_large_err)]
    fn prepare_restart(&self, name: &NodeName) -> Result<usize, LocalClusterMemberError> {
        let index = self
            .members
            .iter()
            .position(|member| &member.name == name)
            .ok_or_else(|| LocalClusterMemberError::UnknownMember { node: name.clone() })?;
        if self.members[index].is_running() {
            return Err(LocalClusterMemberError::AlreadyRunning { node: name.clone() });
        }
        Ok(index)
    }

    /// Move a running member's VM out and mark it down.
    // Preserve the exact typed boot/source failure without allocating to report it.
    #[allow(clippy::result_large_err)]
    fn take_member_vm(
        &mut self,
        name: &NodeName,
    ) -> Result<(Vm, DistributionControl), LocalClusterMemberError> {
        let member = self
            .members
            .iter_mut()
            .find(|member| &member.name == name)
            .ok_or_else(|| LocalClusterMemberError::UnknownMember { node: name.clone() })?;
        match std::mem::replace(&mut member.state, MemberState::Down) {
            MemberState::Running { vm, control } => Ok((*vm, control)),
            MemberState::Down => Err(LocalClusterMemberError::AlreadyDown { node: name.clone() }),
        }
    }

    fn rollback_start(&mut self) {
        let _ = self.stop_members();
        self.stop_epmd();
        self.release_runtime();
    }

    fn stop_members(&mut self) -> Vec<(NodeName, ShutdownOutcome)> {
        let mut outcomes = Vec::with_capacity(self.members.len());
        while let Some(mut member) = self.members.pop() {
            if let MemberState::Running { vm, .. } =
                std::mem::replace(&mut member.state, MemberState::Down)
            {
                outcomes.push((member.name, (*vm).stop_blocking()));
            }
        }
        outcomes.reverse();
        outcomes
    }

    fn stop_epmd(&mut self) {
        if let Some(epmd) = self.epmd.take() {
            self.runtime_handle.block_on(epmd.shutdown());
        }
    }

    fn release_runtime(&mut self) {
        release_owned_runtime(self.owned_runtime.take());
    }
}

impl Drop for LocalCluster {
    fn drop(&mut self) {
        self.members.clear();
        drop(self.epmd.take());
        self.release_runtime();
    }
}

/// Boot one cluster member and wait for its distribution control lane.
///
/// `base_config` is the caller's declared config; the cluster's shared Tokio
/// handle and a fresh named-distribution service pointing at the shared EPMD
/// lease are appended here so every incarnation is composed identically.
// Preserve the exact typed boot/source failure without allocating to report it.
#[allow(clippy::result_large_err)]
fn boot_member(
    name: &NodeName,
    base_config: VmConfig,
    cookie: &str,
    runtime_handle: &tokio::runtime::Handle,
    epmd_address: SocketAddr,
) -> Result<(Vm, DistributionControl), LocalClusterStartError> {
    let (control_publisher, control_receiver) = std::sync::mpsc::sync_channel(1);
    let named = NamedNodeConfig::new(name.clone(), cookie)
        .epmd(EpmdStrategy::External, epmd_address)
        .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .publish_control(control_publisher);
    let config = base_config
        .tokio_handle(runtime_handle.clone())
        .named_node(named);
    match Vm::start_blocking(config) {
        Ok(vm) => match control_receiver.recv() {
            Ok(control) => Ok((vm, control)),
            Err(_) => {
                drop(vm);
                Err(LocalClusterStartError::DistributionControlUnavailable { node: name.clone() })
            }
        },
        Err(source) => Err(LocalClusterStartError::NodeBoot {
            node: name.clone(),
            source,
        }),
    }
}

/// Boot a member and re-establish its edges to every surviving peer, blocking
/// until the full mesh is visible again. Runs entirely off the caller's async
/// thread (Tokio blocking pool or `blocking::run`).
// Preserve the exact typed boot/source failure without allocating to report it.
#[allow(clippy::result_large_err)]
fn restart_member_blocking(
    name: &NodeName,
    base_config: VmConfig,
    cookie: &str,
    runtime_handle: &tokio::runtime::Handle,
    epmd_address: SocketAddr,
    peers: Vec<(NodeName, DistributionControl)>,
) -> Result<(Vm, DistributionControl), LocalClusterStartError> {
    let (vm, control) = boot_member(name, base_config, cookie, runtime_handle, epmd_address)?;
    let restarted = (name.clone(), control.clone());
    if let Err(error) = connect_to_peers(&restarted, &peers) {
        let _ = vm.stop_blocking();
        return Err(error);
    }
    let mut mesh = peers;
    mesh.push(restarted);
    if let Err(error) = await_full_mesh(&mesh) {
        let _ = vm.stop_blocking();
        return Err(error);
    }
    Ok((vm, control))
}

/// Dial every unordered pair of members once, in deterministic order.
// Preserve the exact typed boot/source failure without allocating to report it.
#[allow(clippy::result_large_err)]
fn connect_full_mesh(
    members: &[(NodeName, DistributionControl)],
) -> Result<(), LocalClusterStartError> {
    for (from_idx, from) in members.iter().enumerate() {
        for (to_name, _) in &members[(from_idx + 1)..] {
            connect_edge(from, to_name)?;
        }
    }
    Ok(())
}

/// Dial `from` -> each peer once.
// Preserve the exact typed boot/source failure without allocating to report it.
#[allow(clippy::result_large_err)]
fn connect_to_peers(
    from: &(NodeName, DistributionControl),
    peers: &[(NodeName, DistributionControl)],
) -> Result<(), LocalClusterStartError> {
    for peer in peers {
        connect_edge(from, &peer.0)?;
    }
    Ok(())
}

// Preserve the exact typed boot/source failure without allocating to report it.
#[allow(clippy::result_large_err)]
fn connect_edge(
    from: &(NodeName, DistributionControl),
    to: &NodeName,
) -> Result<(), LocalClusterStartError> {
    from.1
        .connect(to, TOPOLOGY_OPERATION_TIMEOUT)
        .map_err(|error| match error {
            DistributionControlError::Node(source) => LocalClusterStartError::Connect {
                from: from.0.clone(),
                to: to.clone(),
                source,
            },
            DistributionControlError::Timeout => {
                LocalClusterStartError::DistributionControlTimeout {
                    node: from.0.clone(),
                    operation: "peer connection",
                }
            }
            DistributionControlError::Stopped => {
                LocalClusterStartError::DistributionControlStopped {
                    node: from.0.clone(),
                    operation: "peer connection",
                }
            }
        })
}

/// Poll each member's BEAM-visible peer view until every member observes every
/// other member, or the topology deadline elapses.
// Preserve the exact typed boot/source failure without allocating to report it.
#[allow(clippy::result_large_err)]
fn await_full_mesh(
    members: &[(NodeName, DistributionControl)],
) -> Result<(), LocalClusterStartError> {
    let mut sorted_members: Vec<&NodeName> = members.iter().map(|(peer, _)| peer).collect();
    sorted_members.sort();
    let deadline = Instant::now() + TOPOLOGY_OPERATION_TIMEOUT;
    loop {
        let mut incomplete = None;
        for (name, control) in members {
            let mut observed = match control.connected_nodes(TOPOLOGY_OPERATION_TIMEOUT) {
                Ok(observed) => observed,
                Err(DistributionControlError::Timeout) => {
                    return Err(LocalClusterStartError::DistributionControlTimeout {
                        node: name.clone(),
                        operation: "topology observation",
                    });
                }
                Err(DistributionControlError::Stopped | DistributionControlError::Node(_)) => {
                    return Err(LocalClusterStartError::DistributionControlStopped {
                        node: name.clone(),
                        operation: "topology observation",
                    });
                }
            };
            observed.retain(|peer| members.iter().any(|(member, _)| member == peer));
            observed.sort();
            if !observed
                .iter()
                .eq(sorted_members.iter().copied().filter(|&peer| peer != name))
            {
                incomplete = Some((name.clone(), observed));
                break;
            }
        }
        if incomplete.is_none() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            let (node, observed) = incomplete.expect("checked as incomplete");
            let expected = sorted_members
                .iter()
                .copied()
                .filter(|&peer| peer != &node)
                .cloned()
                .collect();
            return Err(LocalClusterStartError::TopologyTimeout {
                node,
                expected,
                observed,
            });
        }
        std::thread::sleep(TOPOLOGY_POLL_INTERVAL);
    }
}

// Preserve the exact typed boot/source failure without allocating to report it.
#[allow(clippy::result_large_err)]
fn validate_config(config: &LocalClusterConfig) -> Result<(), LocalClusterStartError> {
    if config.members.is_empty() {
        return Err(LocalClusterStartError::NoMembers);
    }
    let mut names = HashSet::with_capacity(config.members.len());
    for member in &config.members {
        if !names.insert(&member.name) {
            return Err(LocalClusterStartError::DuplicateNode {
                node: member.name.clone(),
            });
        }
    }
    Ok(())
}

fn release_owned_runtime(runtime: Option<tokio::runtime::Runtime>) {
    if let Some(runtime) = runtime {
        runtime.shutdown_background();
    }
}

fn classify_start_task_error(source: tokio::task::JoinError) -> LocalClusterStartError {
    if source.is_cancelled() {
        LocalClusterStartError::StartTaskCancelled { source }
    } else {
        LocalClusterStartError::StartTaskPanicked { source }
    }
}

fn classify_member_task_error(source: tokio::task::JoinError) -> LocalClusterMemberError {
    if source.is_cancelled() {
        LocalClusterMemberError::TaskCancelled { source }
    } else {
        LocalClusterMemberError::TaskPanicked { source }
    }
}

/// Order a link's endpoints so a severed link is keyed the same regardless of
/// which side `sever` was called from.
fn link_key(a: &NodeName, b: &NodeName) -> (NodeName, NodeName) {
    if a <= b {
        (a.clone(), b.clone())
    } else {
        (b.clone(), a.clone())
    }
}

fn link_control_error(node: &NodeName, error: DistributionControlError) -> LocalClusterMemberError {
    let operation = match error {
        DistributionControlError::Timeout => "timed out",
        // Disconnect never surfaces a Node transport error; treat a stopped or
        // otherwise-unavailable lane uniformly.
        DistributionControlError::Stopped | DistributionControlError::Node(_) => "stopped",
    };
    LocalClusterMemberError::LinkControl {
        node: node.clone(),
        operation,
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::{LocalClusterStartError, classify_start_task_error};

    #[tokio::test]
    async fn async_start_preserves_cancelled_and_panicked_task_sources() {
        let cancelled = tokio::spawn(std::future::pending::<()>());
        cancelled.abort();
        let cancelled = classify_start_task_error(cancelled.await.unwrap_err());
        assert!(matches!(
            &cancelled,
            LocalClusterStartError::StartTaskCancelled { source } if source.is_cancelled()
        ));
        assert!(
            cancelled
                .source()
                .and_then(|source| source.downcast_ref::<tokio::task::JoinError>())
                .is_some_and(tokio::task::JoinError::is_cancelled)
        );

        let panicked = tokio::spawn(async { panic!("injected cluster-start task panic") });
        let panicked = classify_start_task_error(panicked.await.unwrap_err());
        assert!(matches!(
            &panicked,
            LocalClusterStartError::StartTaskPanicked { source } if source.is_panic()
        ));
        assert!(
            panicked
                .source()
                .and_then(|source| source.downcast_ref::<tokio::task::JoinError>())
                .is_some_and(tokio::task::JoinError::is_panic)
        );
    }
}
