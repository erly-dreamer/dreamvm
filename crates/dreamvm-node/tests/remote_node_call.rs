//! Public `Node::call` behavior across a live two-VM distribution link.

use dreamvm_host_runtime::raw_gen_server::Context as Ctx;

use std::path::Path;
use std::time::Duration;

use dreamvm_host_runtime::raw_gen_server::{Call, CallReply, CastReply, GenServer, InfoReply};
use dreamvm_host_runtime::{ServiceSpec, ShutdownOutcome, VmConfig};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode};
use dreamvm_node::{LocalCluster, LocalClusterConfig};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, NodeName};

const ALPHA: &str = "call_alpha@127.0.0.1";
const BETA: &str = "call_beta@127.0.0.1";
const COOKIE: &str = "remote_node_call_cookie";
const OPERATION_TIMEOUT: Duration = Duration::from_secs(2);

fn nn(name: &str) -> NodeName {
    NodeName::parse(name).unwrap()
}

struct FixtureLibrary {
    root: tempfile::TempDir,
}

impl FixtureLibrary {
    fn remote_call_probe() -> Self {
        let root = tempfile::tempdir().expect("create fixture library");
        let ebin = root
            .path()
            .join("remote_call_probe_helper-1.0.0")
            .join("ebin");
        std::fs::create_dir_all(&ebin).expect("create fixture library");
        std::fs::write(
            ebin.join("remote_call_probe_helper.beam"),
            dreamvm_test_fixtures::fixture_bytes("remote_call_probe_helper"),
        )
        .expect("write committed remote-call probe");
        Self { root }
    }

    fn root(&self) -> &Path {
        self.root.path()
    }
}

fn atom(value: &str) -> Atom {
    Atom::from_utf8(value.as_bytes()).expect("test atom is valid")
}

#[derive(Clone, Encode, Decode, Request)]
#[term(tuple)]
#[reply(i64)]
struct ProbeRequest {
    action: Atom,
}

struct ProbeServer;

impl GenServer for ProbeServer {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        let action = match &call.request {
            EtfTerm::Tuple(fields)
                if fields.len() == 2
                    && matches!(&fields[0], EtfTerm::Atom(tag) if tag.as_str() == "probe_request") =>
            {
                match &fields[1] {
                    EtfTerm::Atom(action) => action.as_str(),
                    _ => "bad_request",
                }
            }
            _ => "bad_request",
        };
        match action {
            "reply" => call.reply(EtfTerm::Integer(42), state),
            _ => call.reply(EtfTerm::Integer(-1), state),
        }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn selected_public_node_call_crosses_a_live_two_vm_link() {
    let fixture = FixtureLibrary::remote_call_probe();
    let cluster = LocalCluster::start(
        LocalClusterConfig::new(COOKIE)
            .tokio_handle(tokio::runtime::Handle::current())
            .node(nn(ALPHA), VmConfig::new().library_dir(fixture.root()))
            .node(nn(BETA), VmConfig::new().library_dir(fixture.root())),
    )
    .await
    .expect("start a connected selected two-VM cluster");
    let alpha = cluster.node(&nn(ALPHA)).expect("alpha").clone();
    let beta = cluster.node(&nn(BETA)).expect("beta").clone();

    let server = beta
        .spawn_service_blocking(
            ServiceSpec::gen_server::<ProbeServer>(EtfTerm::Nil).registered(atom("remote_probe")),
        )
        .expect("spawn selected remote named server");
    let reply: i64 = alpha
        .call(
            (atom("remote_probe"), nn(BETA)),
            ProbeRequest {
                action: atom("reply"),
            },
            OPERATION_TIMEOUT,
        )
        .await
        .expect("selected public Node::call crosses the live distribution link");
    assert_eq!(reply, 42);

    drop(server);
    let outcomes = cluster.stop().await;
    assert!(
        outcomes
            .iter()
            .all(|(_, outcome)| matches!(outcome, Ok(ShutdownOutcome::Drained)))
    );
}
