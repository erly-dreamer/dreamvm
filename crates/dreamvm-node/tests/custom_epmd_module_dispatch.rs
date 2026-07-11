//! Differential proof that a custom `epmd_module` drives DREAM's distribution
//! registration + peer discovery through its BEAM callbacks -- with NO `epmd`
//! daemon contacted -- exactly as OTP's `inet_tcp_dist` does.
//!
//! DREAM's coordinator ([`DreamNode`]) applies the module's callbacks across the
//! native-callback-into-BEAM boundary (`Scheduler::native_callback_handle`):
//! `register_node/3` at `listen`, `address_please/3` + `port_please/2` at
//! `connect`. This test stands up REAL `Scheduler`s, loads a REAL `my_epmd.beam`
//! compiled by the `mise`-pinned OTP 29 `erlc`, and drives `listen` / `connect`
//! while pumping the scheduler so the callbacks resolve on the VM. Nothing is
//! stubbed: real bytecode, real result routing, real dist sockets.
//!
//! The nodes are built with a BOGUS `epmd` address (`127.0.0.1:1`, nothing
//! listening). Because the custom-`epmd_module` path binds without `epmd` and
//! dials the peer directly, that address is never contacted -- a passing
//! round-trip is the proof that `epmd` was bypassed (any stray `epmd` dial would
//! hang or fail against `127.0.0.1:1`).
//!
//! Coverage:
//!   - listen: `listen_port_please/2` picks the bind port, `register_node/3`
//!     fires with the ACTUAL bound port and its `{ok, Creation}` is adopted.
//!   - connect: `address_please/3` + `port_please/2` resolve the peer; a full
//!     dist handshake completes.
//!   - negative: `register_node/3 -> {error, _}` aborts listen loud;
//!     `port_please/2 -> noport` fails connect cleanly.
//!
//! Skips when the pinned `erlc` is absent (matches the repo's erlc-gated tests).

use std::future::Future;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_node::DreamNode;
use dreamvm_sched::{RunResult, Scheduler};

/// The bogus `epmd` address the nodes carry: nothing listens on port 1, so any
/// accidental `epmd` contact would fail loud. The custom-`epmd_module` path
/// never touches it.
const BOGUS_EPMD: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 1);

const COOKIE: &str = "custom_epmd_cookie";

/// An OS-assigned free TCP port on loopback. Used to pick a unique fixed-port
/// for the `my_epmd` callbacks so parallel test invocations (sibling slots,
/// other workspace tests that bind ephemeral ports) do not collide on a
/// hardcoded port number. A small race window remains (another process could
/// grab the port between the listener drop and the test's bind), but on a
/// loopback test box it is negligible and far better than a constant port that
/// GUARANTEES a collision under parallel load.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind 0")
        .local_addr()
        .expect("local_addr")
        .port()
}

fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1/bin/erlc");
    erlc.is_file().then_some(erlc)
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-custom-epmd-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Compile `module.erl` (given source) with the pinned `erlc` and return the
/// `.beam` bytes.
fn compile(dir: &Path, erlc: &Path, module: &str, src: &str) -> Vec<u8> {
    let erl = dir.join(format!("{module}.erl"));
    std::fs::write(&erl, src).expect("write .erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for {module}");
    std::fs::read(dir.join(format!("{module}.beam"))).expect("read .beam")
}

/// Build a scheduler with `my_epmd` (from the given source) loaded.
fn scheduler_with_module(dir: &Path, erlc: &Path, module: &str, src: &str) -> Scheduler {
    let bytes = compile(dir, erlc, module, src);
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse .beam");
    let lowered: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower");
    sched.register_module(Arc::new(lowered));
    sched
}

/// A happy-path `my_epmd`: fixed listen port, `register_node` demands the exact
/// bound port (proving DREAM passes the real port) and assigns creation 42,
/// `port_please` returns that same port. `start_link` returns `ignore`
/// (a valid `net_sup` child result -- no long-lived process needed).
fn happy_epmd_src(port: u16) -> String {
    format!(
        "-module(my_epmd).
-export([start_link/0, listen_port_please/2, register_node/3, address_please/3, port_please/2]).
start_link() -> ignore.
listen_port_please(_Name, _Host) -> {{ok, {port}}}.
register_node(_Name, {port}, _Family) -> {{ok, 42}};
register_node(_Name, _OtherPort, _Family) -> {{error, wrong_port}}.
address_please(_Name, _Host, _Family) -> {{ok, {{127,0,0,1}}}}.
port_please(_Name, _Ip) -> {{port, {port}, 6}}.
"
    )
}

/// Drive `fut` to completion while pumping the scheduler, so a native-callback
/// apply (a `my_epmd` callback on the VM) resolves. Mirrors the daemon's
/// `pump_scheduler_until`.
async fn drive<F: Future>(scheduler: &mut Scheduler, fut: F) -> F::Output {
    tokio::pin!(fut);
    loop {
        tokio::task::block_in_place(|| {
            for _ in 0..256 {
                if matches!(scheduler.run_one(), RunResult::Drained) {
                    break;
                }
            }
        });
        tokio::select! {
            biased;
            out = &mut fut => return out,
            _ = tokio::time::sleep(Duration::from_millis(1)) => {}
        }
    }
}

fn node(name: &str, sched: &Scheduler) -> DreamNode {
    DreamNode::with_epmd(name, COOKIE, sched.arc_atom_table(), BOGUS_EPMD)
        .expect("valid node")
        .with_visibility(true)
        .with_epmd_module(Some("my_epmd"))
        .with_native_callback_handle(sched.native_callback_handle())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn custom_epmd_module_drives_listen_register_and_a_connect_round_trip() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("roundtrip");
    // Pick a fresh OS-assigned free port so parallel test invocations do not
    // collide on a fixed port number (the previous PORT_BASE constant
    // collided intermittently under full-workspace parallel load).
    let port = free_port();
    let src = happy_epmd_src(port);

    // Two independent VMs (separate nodes), each with my_epmd loaded.
    let mut sched_a = scheduler_with_module(&dir, &erlc, "my_epmd", &src);
    let mut sched_b = scheduler_with_module(&dir, &erlc, "my_epmd", &src);
    let mut node_a = node("a@127.0.0.1", &sched_a);
    let mut node_b = node("b@127.0.0.1", &sched_b);

    // A listens: listen_port_please -> port, bind, register_node -> {ok, 42}.
    let listen_addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let bound = drive(&mut sched_a, node_a.listen(listen_addr))
        .await
        .expect("A.listen via my_epmd");
    assert_eq!(
        bound, port,
        "listen_port_please must fix the bind port to {port}"
    );
    assert_eq!(
        node_a.node_creation(),
        42,
        "register_node's {{ok, 42}} creation must be adopted"
    );

    // B connects to A: address_please + port_please resolve 127.0.0.1:port. Run
    // B's dial (pumped for its callbacks) concurrently with A's accept.
    let (cres, ares) = tokio::join!(
        drive(&mut sched_b, node_b.connect("a@127.0.0.1")),
        node_a.accept_loop(Some(1), Some(Duration::from_secs(10))),
    );
    cres.expect("B.connect via my_epmd");
    let accepted = ares.expect("A.accept_loop");

    assert_eq!(
        accepted,
        vec!["b@127.0.0.1".to_owned()],
        "A must accept the inbound dial from B"
    );
    assert!(
        node_b.nodes_connected().contains(&"a@127.0.0.1".to_owned()),
        "B's pool must hold the outbound connection to A"
    );
    // The seam under test: A's INBOUND acceptor handshake must advertise the
    // register_node-assigned creation (42), not bind_without_epmd's bind-time
    // placeholder (1). B observes this as the creation A's handshake carried
    // over the wire when B dialed in -- exactly the value a real peer's
    // net_kernel would record for A.
    assert_eq!(
        node_b.peer_creation("a@127.0.0.1"),
        Some(42),
        "A's inbound handshake must advertise the register_node creation (42), \
         not the no-EPMD bind-time placeholder"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn register_node_error_aborts_listen_loud() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("reg-err");
    // register_node always errors -> listen must fail, not silently proceed.
    //
    // listen_port_please returns {ok, 0} (OS-assigned ephemeral port) instead
    // of a fixed port: this test only verifies that register_node's error
    // aborts the listen, so the actual bind port is irrelevant, and a fixed
    // port can collide with another test that grabbed the same number out of
    // the OS ephemeral range (32768-60999 on Linux includes 47815). Bind
    // succeeds on whatever free port the OS hands out, then register_node
    // errors and the listen aborts loud -- the contract under test.
    let src = "-module(my_epmd).
-export([start_link/0, listen_port_please/2, register_node/3, address_please/3, port_please/2]).
start_link() -> ignore.
listen_port_please(_Name, _Host) -> {ok, 0}.
register_node(_Name, _Port, _Family) -> {error, already_registered}.
address_please(_Name, _Host, _Family) -> {ok, {127,0,0,1}}.
port_please(_Name, _Ip) -> {port, 0, 6}.
";
    let mut sched = scheduler_with_module(&dir, &erlc, "my_epmd", src);
    let mut n = node("c@127.0.0.1", &sched);

    let res = drive(&mut sched, n.listen(SocketAddr::from(([127, 0, 0, 1], 0)))).await;
    match res {
        Err(dreamvm_node::NodeCoordError::EpmdModuleCallbackFailed {
            module,
            callback,
            reason,
        }) => {
            assert_eq!(module, "my_epmd");
            assert_eq!(callback, "register_node/3");
            assert!(
                reason.contains("already_registered"),
                "reason should name the module's error term, got {reason:?}"
            );
        }
        other => panic!("expected EpmdModuleCallbackFailed(register_node/3), got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn port_please_noport_fails_connect_cleanly() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("noport");
    // address_please returns only the IP; port_please returns noport -> connect
    // fails cleanly (OTP ?shutdown(Node)), NOT a hang.
    let src = "-module(my_epmd).
-export([start_link/0, register_node/3, address_please/3, port_please/2]).
start_link() -> ignore.
register_node(_Name, _Port, _Family) -> {ok, 7}.
address_please(_Name, _Host, _Family) -> {ok, {127,0,0,1}}.
port_please(_Name, _Ip) -> noport.
";
    let mut sched = scheduler_with_module(&dir, &erlc, "my_epmd", src);
    let mut n = node("d@127.0.0.1", &sched);

    let res = drive(&mut sched, n.connect("nosuch@127.0.0.1")).await;
    match res {
        Err(dreamvm_node::NodeCoordError::ConnectFailed { peer, reason }) => {
            assert!(
                reason.contains("noport"),
                "reason should mention noport, got {reason:?}"
            );
            let _ = peer;
        }
        other => panic!("expected ConnectFailed(noport), got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
