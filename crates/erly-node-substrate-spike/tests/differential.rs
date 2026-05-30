//! `NodeSubstrate` differential: a real `Node` vs the foreign `StubSubstrate`.
//!
//! The spike's `StubSubstrate` is shared, fidelity-critical test infrastructure:
//! every host crate's `cross_substrate` suite proves "the same host code runs
//! over `Node` and the stub," which is only as trustworthy as the stub's
//! fidelity to `Node`'s contract. A stub that silently diverges (e.g. the
//! `is_process_alive` remote-pid semantics the global-host retrofit caught)
//! weakens every one of those proofs.
//!
//! This test pins that fidelity directly: it runs the *same* observable-contract
//! probe against both substrates and asserts they agree. It compares observable
//! *behaviour* (booleans / resolves-or-not), never concrete pid/ref values --
//! the two substrates allocate different identities, but the contract they
//! expose through the trait must be identical.

use erly_node_substrate::{NodeSubstrate, SpawnOptions};
use erly_node_substrate_spike::StubSubstrate;
use erly_symbols::{Atom, Pid};

use std::time::Duration;

use erly_node_blocking::{
    GlobalStrategy, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig, NodeMode,
};
use erly_symbols::NodeName;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

/// The observable outcome of exercising the `NodeSubstrate` contract. Every
/// field is a behaviour, not an identity, so it is comparable across substrates
/// with different pid/ref allocation schemes.
#[derive(Debug, PartialEq, Eq)]
struct ContractProbe {
    /// A freshly spawned local pid classifies as local.
    spawned_is_local: bool,
    /// A freshly spawned local pid is alive.
    spawned_is_alive: bool,
    /// A pid on a different node is NOT local.
    remote_is_local: bool,
    /// A pid on a different node reads as alive (owning node authoritative).
    remote_is_alive: bool,
    /// A same-node-name pid from a different incarnation (creation) is NOT local.
    stale_incarnation_is_local: bool,
    /// `register` + `whereis` resolves the registered pid.
    register_resolves: bool,
    /// `whereis` returns `None` after `unregister`.
    unregister_clears: bool,
    /// A terminated local pid is no longer alive.
    terminated_is_alive: bool,
    /// `spawn_local_named` registers the name, resolvable via `whereis`.
    named_spawn_resolves: bool,
}

/// Drive the same op sequence against any substrate and capture the observable
/// contract outcomes.
fn probe<S: NodeSubstrate>(s: &mut S) -> ContractProbe {
    // A freshly spawned local pid: local and alive on both substrates.
    let (pid, _mb) = s.spawn_local(SpawnOptions::default()).expect("spawn_local");
    let spawned_is_local = s.is_local_pid(&pid);
    let spawned_is_alive = s.is_process_alive(&pid);

    // Derive this substrate's own (node, creation) identity from the pid it
    // just minted -- the trait exposes no node-name accessor, but a spawned pid
    // carries it.
    let own_node = pid.node().clone();
    let own_creation = pid.creation();

    // A pid on a deliberately-different node: remote to both substrates.
    let remote = Pid::new(atom("remote_peer@elsewhere"), 1, 0, own_creation);
    let remote_is_local = s.is_local_pid(&remote);
    let remote_is_alive = s.is_process_alive(&remote);

    // Same node atom, different incarnation: a stale-incarnation pid.
    let stale = Pid::new(own_node, 7, 0, own_creation.wrapping_add(1));
    let stale_incarnation_is_local = s.is_local_pid(&stale);

    // register / whereis / unregister, keyed on the live spawned pid.
    let reg_name = atom("diff_registered");
    s.register(reg_name.clone(), pid.clone())
        .expect("register the live pid");
    let register_resolves = s.whereis(&reg_name) == Some(pid.clone());
    s.unregister(reg_name.clone()).expect("unregister");
    let unregister_clears = s.whereis(&reg_name).is_none();

    // Terminate the spawned pid: no longer alive on either substrate.
    s.terminate_local(&pid);
    let terminated_is_alive = s.is_process_alive(&pid);

    // Atomic named spawn resolves via whereis.
    let named = atom("diff_named");
    let (named_pid, _mb2) = s
        .spawn_local_named(named.clone(), SpawnOptions::default())
        .expect("spawn_local_named");
    let named_spawn_resolves = s.whereis(&named) == Some(named_pid);

    ContractProbe {
        spawned_is_local,
        spawned_is_alive,
        remote_is_local,
        remote_is_alive,
        stale_incarnation_is_local,
        register_resolves,
        unregister_clears,
        terminated_is_alive,
        named_spawn_resolves,
    }
}

fn real_node() -> Node {
    let config = NodeConfig {
        name: NodeName::parse("differential@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse().expect("valid bind addr"),
        creation: 1,
        epmd: erly_epmd_blocking::ConnectOptions::default(),
        spawn_handler: None,
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
    };
    Node::start_no_epmd(config).expect("node starts")
}

/// The real `Node` and the foreign `StubSubstrate` expose an identical
/// `NodeSubstrate` contract. If this fails, the stub has drifted from `Node`
/// and every `cross_substrate` proof that leans on it is weakened.
#[test]
fn node_and_stub_agree_on_the_substrate_contract() {
    let mut node = real_node();
    let node_probe = probe(&mut node);

    let mut stub = StubSubstrate::new("differential@stub");
    let stub_probe = probe(&mut stub);

    assert_eq!(
        node_probe, stub_probe,
        "Node and StubSubstrate diverge on the NodeSubstrate contract"
    );

    // Pin the expected contract values too, so a *shared* regression (both
    // substrates wrong the same way) is still caught.
    assert_eq!(
        node_probe,
        ContractProbe {
            spawned_is_local: true,
            spawned_is_alive: true,
            remote_is_local: false,
            remote_is_alive: true,
            stale_incarnation_is_local: false,
            register_resolves: true,
            unregister_clears: true,
            terminated_is_alive: false,
            named_spawn_resolves: true,
        },
        "the substrate contract itself regressed"
    );
}
