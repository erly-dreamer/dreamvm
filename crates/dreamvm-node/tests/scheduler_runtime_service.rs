//! Distribution composed as a VM-local `SchedulerRuntime` service.

use std::error::Error;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::mpsc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{SchedulerRuntime, ShutdownOutcome};
use dreamvm_node::{DistributionRuntime, DreamNode, EpmdLease, EpmdStrategy};
use dreamvm_test_epmd::initiator_identity;
use erly_epmd_tokio::{EpmdClient, PortResponse};
use erly_erldist_tokio::{ConnectOptions, DistConnection, DistEvent, connect};
use erly_symbols::NodeName;

const NODE_NAME: &str = "embedded_service@127.0.0.1";
const COOKIE: &str = "scheduler_runtime_service_cookie";

type TestError = Box<dyn Error + Send + Sync>;

#[derive(Debug)]
struct ServiceError(TestError);

impl fmt::Display for ServiceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl Error for ServiceError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.0.as_ref())
    }
}

fn service_error(error: impl Error + Send + Sync + 'static) -> ServiceError {
    ServiceError(Box::new(error))
}

#[derive(Clone, Copy)]
struct Endpoint {
    epmd: SocketAddr,
    dist_port: u16,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scheduler_services_keep_same_named_embedded_nodes_isolated() -> Result<(), TestError> {
    let (runtime_a, endpoint_a) = start_distributed_vm()?;
    let (runtime_b, endpoint_b) = start_distributed_vm()?;
    assert_ne!(endpoint_a.epmd, endpoint_b.epmd);
    assert_ne!(endpoint_a.dist_port, endpoint_b.dist_port);

    let mut peer_a = connect_peer("peer_a@127.0.0.1", endpoint_a.epmd).await?;
    let _peer_b = connect_peer("peer_b@127.0.0.1", endpoint_b.epmd).await?;

    let outcome = tokio::task::spawn_blocking(move || runtime_a.shutdown())
        .await
        .expect("runtime A shutdown task does not panic");
    assert_eq!(outcome, ShutdownOutcome::Drained);
    assert!(peer_closed(&mut peer_a).await);
    assert!(
        tokio::net::TcpStream::connect(endpoint_a.epmd)
            .await
            .is_err()
    );
    std::net::TcpListener::bind(SocketAddr::from((
        Ipv4Addr::LOCALHOST,
        endpoint_a.dist_port,
    )))
    .expect("runtime A distribution listener is released");

    assert!(matches!(
        EpmdClient::new(endpoint_b.epmd)
            .port_please("embedded_service")
            .await
            .expect("runtime B EPMD remains reachable"),
        PortResponse::Found(_)
    ));
    let _second_peer_b = connect_peer("peer_b2@127.0.0.1", endpoint_b.epmd).await?;

    let outcome = tokio::task::spawn_blocking(move || runtime_b.shutdown())
        .await
        .expect("runtime B shutdown task does not panic");
    assert_eq!(outcome, ShutdownOutcome::Drained);

    Ok(())
}

fn start_distributed_vm() -> Result<(SchedulerRuntime, Endpoint), TestError> {
    let scheduler = dreamvm_sched::Scheduler::new(AtomTable::default(), BifTable::new())
        .expect("qualified test VM clock");
    let (endpoint_tx, endpoint_rx) = mpsc::sync_channel(1);
    let runtime = SchedulerRuntime::spawn_with_service(
        scheduler,
        move |scheduler, runtime| -> Result<DistributionRuntime, ServiceError> {
            let atoms = scheduler.arc_atom_table();
            let io_accounting = scheduler.io_accounting();
            runtime.block_on(async move {
                let epmd = EpmdLease::start(
                    EpmdStrategy::Embedded,
                    SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                )
                .await
                .map_err(service_error)?;
                let epmd_address = epmd.address();
                let mut node = DreamNode::with_epmd(
                    erly_symbols::NodeName::parse(NODE_NAME).unwrap(),
                    COOKIE,
                    atoms,
                    epmd_address,
                )
                .map_err(service_error)?
                .with_visibility(true)
                .with_io_accounting(io_accounting);
                let dist_port = node
                    .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
                    .await
                    .map_err(service_error)?;
                endpoint_tx
                    .send(Endpoint {
                        epmd: epmd_address,
                        dist_port,
                    })
                    .expect("embedding test still awaits endpoint");
                Ok(DistributionRuntime::new(node, Some(epmd)))
            })
        },
    )?;
    let endpoint = endpoint_rx
        .recv()
        .expect("runtime service reports its endpoint");
    Ok((runtime, endpoint))
}

async fn connect_peer(name: &str, epmd_address: SocketAddr) -> Result<DistConnection, TestError> {
    let connection = tokio::time::timeout(
        Duration::from_secs(5),
        connect(
            &initiator_identity(name),
            &NodeName::parse(NODE_NAME)?,
            COOKIE,
            &ConnectOptions {
                epmd_address,
                ..ConnectOptions::default()
            },
        ),
    )
    .await??;
    Ok(connection)
}

async fn peer_closed(peer: &mut DistConnection) -> bool {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match peer.poll_with_timeout(Duration::from_millis(50)).await {
                Ok(events)
                    if events
                        .iter()
                        .any(|event| matches!(event, DistEvent::Closed { .. })) =>
                {
                    break true;
                }
                Ok(_) => {}
                Err(_) => break true,
            }
        }
    })
    .await
    .unwrap_or(false)
}
