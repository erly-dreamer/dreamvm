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
use crate::runtime::{DistributionControl, DistributionControlError};
use crate::{EpmdLease, EpmdOwnership, EpmdStartError, EpmdStrategy, VmConfigNodeExt};

const CLUSTER_RUNTIME_WORKERS: usize = 2;
const TOPOLOGY_OPERATION_TIMEOUT: Duration = Duration::from_secs(5);
const TOPOLOGY_POLL_INTERVAL: Duration = Duration::from_millis(10);

struct MemberConfig {
    name: String,
    config: VmConfig,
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
                    .map(|member| member.name.as_str())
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
    /// distribution service. A config which already carries another VM-local
    /// runtime service is rejected at startup rather than silently replaced.
    #[must_use]
    pub fn node(mut self, name: impl Into<String>, config: VmConfig) -> Self {
        self.members.push(MemberConfig {
            name: name.into(),
            config,
        });
        self
    }
}

/// Why an in-process cluster could not establish its declared full mesh.
#[derive(Debug, thiserror::Error)]
pub enum LocalClusterStartError {
    /// A cluster must have at least one VM.
    #[error("a local cluster requires at least one member")]
    NoMembers,
    /// Distribution authentication does not admit an empty cookie.
    #[error("a local cluster cookie must not be empty")]
    EmptyCookie,
    /// One member name was not a valid `name@host` identity.
    #[error("invalid local-cluster member name {name:?}: {reason}")]
    InvalidNodeName {
        /// The rejected member name.
        name: String,
        /// The parser's reason.
        reason: String,
    },
    /// Full-mesh membership is keyed by unique node names.
    #[error("duplicate local-cluster member {node:?}")]
    DuplicateNode {
        /// The repeated name.
        node: String,
    },
    /// Cluster composition would otherwise replace a VM-local service.
    #[error("local-cluster member {node:?} already has a VM-local runtime service")]
    RuntimeServiceAlreadyConfigured {
        /// The member whose `VmConfig` is already composed.
        node: String,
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
        node: String,
        /// Its typed embedded boot error.
        #[source]
        source: BootError,
    },
    /// A member booted but did not publish its distribution control handle.
    #[error("local-cluster member {node:?} did not publish distribution control")]
    DistributionControlUnavailable {
        /// The affected member.
        node: String,
    },
    /// The initiating distribution runtime could not establish the connection.
    #[error("local-cluster connection {from:?} -> {to:?} failed: {source}")]
    Connect {
        /// The dialing member.
        from: String,
        /// The target member.
        to: String,
        /// The coordinator or transport failure.
        #[source]
        source: crate::NodeCoordError,
    },
    /// A member's distribution control lane stopped during startup.
    #[error("local-cluster distribution control stopped for {node:?} during {operation}")]
    DistributionControlStopped {
        /// The affected member.
        node: String,
        /// The startup operation which lost its owner.
        operation: &'static str,
    },
    /// A member's distribution control operation exceeded its deadline.
    #[error("local-cluster distribution control timed out for {node:?} during {operation}")]
    DistributionControlTimeout {
        /// The affected member.
        node: String,
        /// The startup operation which exceeded its deadline.
        operation: &'static str,
    },
    /// The physical dials completed but the mesh did not converge in time.
    #[error(
        "local-cluster topology did not converge for {node:?}: expected {expected:?}, observed {observed:?}"
    )]
    TopologyTimeout {
        /// The member whose view remained incomplete.
        node: String,
        /// The other declared members.
        expected: Vec<String>,
        /// The last BEAM-visible peer view.
        observed: Vec<String>,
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
    members: Vec<(String, Vm)>,
    controls: Vec<DistributionControl>,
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
                    .map(|(name, _)| name)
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
    pub async fn start(config: LocalClusterConfig) -> Result<Self, LocalClusterStartError> {
        tokio::task::spawn_blocking(move || Self::start_blocking(config))
            .await
            .map_err(classify_start_task_error)?
    }

    /// Blocking twin of [`Self::start`] for callers outside an async runtime.
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while startup runs.
    pub fn start_blocking(config: LocalClusterConfig) -> Result<Self, LocalClusterStartError> {
        dreamvm_host_runtime::blocking::run(|| Self::start_blocking_inner(config))
    }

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
            members: Vec::with_capacity(config.members.len()),
            controls: Vec::with_capacity(config.members.len()),
            epmd: Some(epmd),
            runtime_handle,
            owned_runtime,
        };

        for member in config.members {
            let (control_publisher, control_receiver) = std::sync::mpsc::sync_channel(1);
            let named = NamedNodeConfig::new(&member.name, &config.cookie)
                .epmd(EpmdStrategy::External, epmd_address)
                .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
                .publish_control(control_publisher);
            let config = member
                .config
                .tokio_handle(cluster.runtime_handle.clone())
                .named_node(named);
            match Vm::start_blocking(config) {
                Ok(vm) => match control_receiver.recv() {
                    Ok(control) => {
                        cluster.members.push((member.name, vm));
                        cluster.controls.push(control);
                    }
                    Err(_) => {
                        drop(vm);
                        let error = LocalClusterStartError::DistributionControlUnavailable {
                            node: member.name,
                        };
                        cluster.rollback_start();
                        return Err(error);
                    }
                },
                Err(source) => {
                    let error = LocalClusterStartError::NodeBoot {
                        node: member.name,
                        source,
                    };
                    cluster.rollback_start();
                    return Err(error);
                }
            }
        }

        if let Err(error) = cluster.establish_full_mesh() {
            cluster.rollback_start();
            return Err(error);
        }
        Ok(cluster)
    }

    /// Borrow the host-facing handle for one named member.
    #[must_use]
    pub fn node(&self, name: &str) -> Option<&Node> {
        self.members
            .iter()
            .find(|(member, _)| member == name)
            .map(|(_, vm)| vm.node())
    }

    /// Iterate member names in declaration order.
    pub fn member_names(&self) -> impl ExactSizeIterator<Item = &str> {
        self.members.iter().map(|(name, _)| name.as_str())
    }

    /// The shared EPMD address used by every member.
    #[must_use]
    pub fn epmd_address(&self) -> SocketAddr {
        self.epmd
            .as_ref()
            .expect("a live cluster owns an EPMD lease")
            .address()
    }

    /// Whether this cluster owns or borrows the shared EPMD service.
    #[must_use]
    pub fn epmd_ownership(&self) -> EpmdOwnership {
        self.epmd
            .as_ref()
            .expect("a live cluster owns an EPMD lease")
            .ownership()
    }

    /// Gracefully stop every member and then release shared EPMD ownership.
    ///
    /// Members stop in reverse declaration order so dependencies can be
    /// declared first and retained longest. Outcomes are returned in original
    /// declaration order for stable lookup and reporting.
    ///
    /// # Panics
    ///
    /// Panics on Tokio's current-thread runtime or a DREAM scheduler/fiber.
    /// Multi-thread Tokio tasks hand their worker off while shutdown runs.
    pub fn stop_blocking(mut self) -> Vec<(String, ShutdownOutcome)> {
        dreamvm_host_runtime::blocking::run(|| {
            let outcomes = self.stop_members();
            self.stop_epmd();
            self.release_runtime();
            outcomes
        })
    }

    /// Async twin of [`Self::stop_blocking`]. Each member retains a Tokio task
    /// failure separately from its scheduler shutdown outcome.
    pub async fn stop(mut self) -> Vec<(String, Result<ShutdownOutcome, ShutdownError>)> {
        let mut outcomes = Vec::with_capacity(self.members.len());
        while let Some((name, vm)) = self.members.pop() {
            self.controls.pop();
            outcomes.push((name, vm.stop().await));
        }
        outcomes.reverse();
        if let Some(epmd) = self.epmd.take() {
            epmd.shutdown().await;
        }
        self.release_runtime();
        outcomes
    }

    fn establish_full_mesh(&self) -> Result<(), LocalClusterStartError> {
        for from in 0..self.members.len() {
            for to in (from + 1)..self.members.len() {
                let from_name = &self.members[from].0;
                let to_name = &self.members[to].0;
                if let Err(error) = self.controls[from].connect(to_name, TOPOLOGY_OPERATION_TIMEOUT)
                {
                    return Err(match error {
                        DistributionControlError::Node(source) => LocalClusterStartError::Connect {
                            from: from_name.clone(),
                            to: to_name.clone(),
                            source,
                        },
                        DistributionControlError::Timeout => {
                            LocalClusterStartError::DistributionControlTimeout {
                                node: from_name.clone(),
                                operation: "peer connection",
                            }
                        }
                        DistributionControlError::Stopped => {
                            LocalClusterStartError::DistributionControlStopped {
                                node: from_name.clone(),
                                operation: "peer connection",
                            }
                        }
                    });
                }
            }
        }
        self.await_full_mesh()
    }

    fn await_full_mesh(&self) -> Result<(), LocalClusterStartError> {
        let deadline = Instant::now() + TOPOLOGY_OPERATION_TIMEOUT;
        loop {
            let mut incomplete = None;
            for (index, (name, _vm)) in self.members.iter().enumerate() {
                let mut expected = self
                    .members
                    .iter()
                    .filter(|(peer, _)| peer != name)
                    .map(|(peer, _)| peer.clone())
                    .collect::<Vec<_>>();
                expected.sort();
                let mut observed = match self.controls[index]
                    .connected_nodes(TOPOLOGY_OPERATION_TIMEOUT)
                {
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
                observed.sort();
                if observed != expected {
                    incomplete = Some((name.clone(), expected, observed));
                    break;
                }
            }
            if incomplete.is_none() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                let (node, expected, observed) = incomplete.expect("checked as incomplete");
                return Err(LocalClusterStartError::TopologyTimeout {
                    node,
                    expected,
                    observed,
                });
            }
            std::thread::sleep(TOPOLOGY_POLL_INTERVAL);
        }
    }

    fn rollback_start(&mut self) {
        let _ = self.stop_members();
        self.stop_epmd();
        self.release_runtime();
    }

    fn stop_members(&mut self) -> Vec<(String, ShutdownOutcome)> {
        let mut outcomes = Vec::with_capacity(self.members.len());
        while let Some((name, vm)) = self.members.pop() {
            self.controls.pop();
            outcomes.push((name, vm.stop_blocking()));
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
        while let Some((_name, vm)) = self.members.pop() {
            self.controls.pop();
            drop(vm);
        }
        drop(self.epmd.take());
        self.release_runtime();
    }
}

fn validate_config(config: &LocalClusterConfig) -> Result<(), LocalClusterStartError> {
    if config.cookie.is_empty() {
        return Err(LocalClusterStartError::EmptyCookie);
    }
    if config.members.is_empty() {
        return Err(LocalClusterStartError::NoMembers);
    }
    let mut names = HashSet::with_capacity(config.members.len());
    for member in &config.members {
        NodeName::parse(&member.name).map_err(|error| LocalClusterStartError::InvalidNodeName {
            name: member.name.clone(),
            reason: error.to_string(),
        })?;
        if !names.insert(member.name.clone()) {
            return Err(LocalClusterStartError::DuplicateNode {
                node: member.name.clone(),
            });
        }
        if dreamvm_host_runtime::runtime_assembly::has_runtime_service(&member.config) {
            return Err(LocalClusterStartError::RuntimeServiceAlreadyConfigured {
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
