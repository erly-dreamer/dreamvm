//! Real named-VM Fiber calls through the OTP `auth:get_cookie/0` callback.
//!
//! Run one fixed row per process with `auth_cookie` or `same_fiber_node`.
//! Keep `callback-ancestry-consumer` enabled for both arms. The OFF arm uses
//! only that feature; the ON arm additionally enables the owning scheduler's
//! candidate directly, for example:
//!
//! ```text
//! cargo bench -p dreamvm-node --bench callback_ancestry_cookie --features callback-ancestry-consumer -- auth_cookie
//! cargo bench -p dreamvm-node --bench callback_ancestry_cookie --features callback-ancestry-consumer,dreamvm-sched/callback-ancestry-walk -- auth_cookie
//! ```
//!
//! Both rows boot the same pinned-OTP named node and assert that its actual
//! `auth` process is registered. The first repeatedly invokes the nested auth
//! callback; the second repeatedly invokes `erlang:node/0` from the same Fiber
//! without that callback. `elapsed_ns` measures only the repeated-call loop
//! and is an internal diagnostic. Whole-command PMU and wait4 measurements
//! also include named-VM boot, setup, and shutdown; do not treat this field as
//! whole-command elapsed time. The output retains a checked result and work
//! digest.

use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use dreamvm_host_runtime::{Fiber, ProcessSpec, ShutdownOutcome, Vm, VmConfig};
use dreamvm_node::{EpmdStrategy, NamedNodeConfig, VmConfigNodeExt};
use dreamvm_term::OwnedTerm;
use erly_symbols::{Atom, NodeName};

const COOKIE: &str = "callback_ancestry_cookie";
const NODE: &str = "callback_ancestry@127.0.0.1";
const ITERATIONS: usize = 256;

#[derive(Clone, Copy)]
enum Case {
    AuthCookie,
    SameFiberNode,
}

impl Case {
    fn parse(value: &str) -> Self {
        match value {
            "auth_cookie" => Self::AuthCookie,
            "same_fiber_node" => Self::SameFiberNode,
            other => panic!("unknown callback-ancestry row {other:?}"),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::AuthCookie => "auth_cookie",
            Self::SameFiberNode => "same_fiber_node",
        }
    }
}

struct RowResult {
    elapsed_ns: u128,
    checksum: u64,
}

fn main() {
    let case = std::env::args()
        .nth(1)
        .as_deref()
        .map(Case::parse)
        .unwrap_or_else(|| panic!("pass one row: auth_cookie or same_fiber_node"));

    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .unwrap_or_else(|error| panic!("the pinned OTP installation is required: {error}"));
    let node = NodeName::parse(NODE).expect("the fixed named-node identity is valid");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .named_node(
                NamedNodeConfig::new(node, COOKIE)
                    .epmd(EpmdStrategy::Embedded, unused_address())
                    .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))),
            )
            .start_application("kernel"),
    )
    .unwrap_or_else(|error| panic!("the pinned-OTP named VM must start: {error}"));

    let (result_tx, result_rx) = mpsc::channel();
    let _fiber = vm
        .node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let result = run_row(fiber, case);
            let _ = result_tx.send(result);
            Ok(())
        }))
        .expect("the real Fiber consumer must start");

    let result = result_rx
        .recv_timeout(Duration::from_secs(60))
        .expect("the Fiber consumer must report its checked result")
        .unwrap_or_else(|error| panic!("the Fiber consumer failed: {error}"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);

    println!(
        "case={} iterations={} auth_registered=true elapsed_ns={} work_digest={}:{}:{}",
        case.label(),
        ITERATIONS,
        result.elapsed_ns,
        case.label(),
        ITERATIONS,
        result.checksum,
    );
}

fn run_row(fiber: &mut Fiber<'_>, case: Case) -> Result<RowResult, String> {
    let auth = fiber
        .apply(
            Atom::known("erlang"),
            Atom::known("whereis"),
            vec![OwnedTerm::portable_atom(Atom::known("auth"))],
        )
        .map_err(|error| format!("whereis(auth) failed: {error}"))?;
    match dreamvm_etf::owned_to_etf(auth)
        .map_err(|error| format!("whereis(auth) result could not be decoded: {error}"))?
    {
        erly_etf::Term::Pid(_) => {}
        other => {
            return Err(format!(
                "expected the real registered auth pid, got {other:?}"
            ));
        }
    }

    let started = Instant::now();
    let mut checksum = 0_u64;
    for iteration in 0..ITERATIONS {
        let value = match case {
            Case::AuthCookie => {
                fiber.apply(Atom::known("erlang"), Atom::known("get_cookie"), vec![])
            }
            Case::SameFiberNode => fiber.apply(Atom::known("erlang"), Atom::known("node"), vec![]),
        }
        .map_err(|error| format!("{} call failed: {error}", case.label()))?;
        let expected = match case {
            Case::AuthCookie => COOKIE,
            Case::SameFiberNode => NODE,
        };
        let observed = match dreamvm_etf::owned_to_etf(value)
            .map_err(|error| format!("{} result could not be decoded: {error}", case.label()))?
        {
            erly_etf::Term::Atom(atom) => atom,
            other => {
                return Err(format!(
                    "{} returned a non-atom result: {other:?}",
                    case.label()
                ));
            }
        };
        if observed.as_str() != expected {
            return Err(format!(
                "{} returned {:?}, expected {expected:?}",
                case.label(),
                observed.as_str()
            ));
        }
        checksum = checksum
            .wrapping_mul(31)
            .wrapping_add(observed.as_str().len() as u64)
            .wrapping_add(iteration as u64);
    }

    Ok(RowResult {
        elapsed_ns: started.elapsed().as_nanos(),
        checksum,
    })
}

fn unused_address() -> SocketAddr {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .expect("reserve an unused embedded EPMD address");
    listener
        .local_addr()
        .expect("read the reserved embedded EPMD address")
}
