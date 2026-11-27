//! Named VMs in one OS process keep their own distribution identity: each has
//! its own cookie table, `erlang:is_alive/0` answer, and `node()` name, and a
//! plain VM beside them stays `nonode@nohost`.

#![cfg(feature = "cluster")]

use std::net::SocketAddr;
use std::time::Duration;

use dreamvm_cluster::{EpmdLease, EpmdStrategy};
use dreamvm_host_runtime::embedded::{NamedNodeConfig, NamedVm};
use dreamvm_host_runtime::{ShutdownOutcome, Vm, VmConfig};
use erly_symbols::{Atom, NodeName};

const TIMEOUT: Duration = Duration::from_secs(10);

fn name(text: &str) -> NodeName {
    NodeName::parse(text).expect("valid node name")
}

async fn private_epmd() -> EpmdLease {
    EpmdLease::start(
        EpmdStrategy::Embedded,
        SocketAddr::from(([127, 0, 0, 1], 0)),
    )
    .await
    .expect("private EPMD starts")
}

async fn start(epmd: &EpmdLease, config: NamedNodeConfig) -> NamedVm {
    let config = config
        .epmd(EpmdStrategy::External, epmd.address())
        .listen(SocketAddr::from(([127, 0, 0, 1], 0)));
    NamedVm::start(VmConfig::new(), config)
        .await
        .expect("named VM starts")
}

/// Whether `from` completes a handshake with `to`.
async fn connects(from: &NamedVm, to: &NamedVm) -> bool {
    matches!(
        tokio::time::timeout(TIMEOUT, from.connect(&to.name()))
            .await
            .expect("the handshake ends before the deadline"),
        Ok(true)
    )
}

async fn stop(vm: NamedVm) {
    assert_eq!(vm.stop().await.expect("VM stops"), ShutdownOutcome::Drained);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_vm_authenticates_with_its_own_cookies() {
    let epmd = private_epmd().await;
    let gamma_name = name("cookie_gamma@127.0.0.1");
    let alpha_one = start(
        &epmd,
        NamedNodeConfig::new(name("cookie_alpha_one@127.0.0.1"), "alpha")
            .peer_cookie(gamma_name.clone(), "gamma"),
    )
    .await;
    let alpha_two = start(
        &epmd,
        NamedNodeConfig::new(name("cookie_alpha_two@127.0.0.1"), "alpha"),
    )
    .await;
    let gamma = start(&epmd, NamedNodeConfig::new(gamma_name, "gamma")).await;
    let empty_one = start(
        &epmd,
        NamedNodeConfig::new(name("cookie_empty_one@127.0.0.1"), ""),
    )
    .await;
    let empty_two = start(
        &epmd,
        NamedNodeConfig::new(name("cookie_empty_two@127.0.0.1"), ""),
    )
    .await;

    assert!(
        connects(&alpha_one, &alpha_two).await,
        "the shared default cookie authenticates"
    );
    assert!(
        connects(&alpha_one, &gamma).await,
        "the per-node cookie authenticates with its peer"
    );
    assert!(
        !connects(&alpha_two, &gamma).await,
        "another VM's per-node cookie does not apply here"
    );
    assert!(
        connects(&empty_one, &empty_two).await,
        "an explicit empty cookie is a cookie"
    );
    assert!(
        !connects(&empty_one, &alpha_two).await,
        "an empty cookie is not replaced by another VM's default"
    );

    for vm in [alpha_one, alpha_two, gamma, empty_one, empty_two] {
        stop(vm).await;
    }
}

async fn identity(vm: &Vm) -> (Atom, bool) {
    let node: Atom = vm
        .node()
        .eval("erlang", "node", Vec::<i64>::new(), TIMEOUT)
        .await
        .expect("erlang:node/0");
    let alive: bool = vm
        .node()
        .eval("erlang", "is_alive", Vec::<i64>::new(), TIMEOUT)
        .await
        .expect("erlang:is_alive/0");
    (node, alive)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_vm_reports_its_own_node_name_and_liveness() {
    let epmd = private_epmd().await;
    let first_name = name("identity_first@127.0.0.1");
    let second_name = name("identity_second@127.0.0.1");
    let first = start(&epmd, NamedNodeConfig::new(first_name.clone(), "identity")).await;
    let second = start(&epmd, NamedNodeConfig::new(second_name.clone(), "identity")).await;
    let plain = Vm::start(VmConfig::new()).await.expect("plain VM starts");

    assert_eq!(
        identity(first.vm()).await,
        (first_name.as_atom().clone(), true)
    );
    assert_eq!(
        identity(second.vm()).await,
        (second_name.as_atom().clone(), true)
    );
    assert_eq!(
        identity(&plain).await,
        (Atom::from_utf8(b"nonode@nohost").expect("atom"), false),
        "a VM without distribution is not alive beside named VMs"
    );

    // Ending one node's distribution changes no other VM's identity.
    stop(first).await;
    assert_eq!(
        identity(second.vm()).await,
        (second_name.as_atom().clone(), true)
    );
    assert_eq!(
        identity(&plain).await,
        (Atom::from_utf8(b"nonode@nohost").expect("atom"), false)
    );

    stop(second).await;
    assert_eq!(
        plain.stop().await.expect("plain VM stops"),
        ShutdownOutcome::Drained
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standalone_vm_agrees_on_is_alive_export_and_callability() {
    use dreamvm_host_runtime::dev::OwnedTerm;

    let plain = Vm::start(VmConfig::new()).await.expect("plain VM starts");
    assert_eq!(
        identity(&plain).await,
        (Atom::from_utf8(b"nonode@nohost").expect("atom"), false)
    );

    let mfa_args = vec![
        OwnedTerm::encode(&Atom::from_utf8(b"erlang").expect("erlang atom")).unwrap(),
        OwnedTerm::encode(&Atom::from_utf8(b"is_alive").expect("is_alive atom")).unwrap(),
        OwnedTerm::encode(&0i64).unwrap(),
    ];
    let exported: bool = plain
        .node()
        .eval("erlang", "function_exported", mfa_args.clone(), TIMEOUT)
        .await
        .expect("function_exported(erlang, is_alive, 0)");
    let builtin: bool = plain
        .node()
        .eval("erlang", "is_builtin", mfa_args, TIMEOUT)
        .await
        .expect("is_builtin(erlang, is_alive, 0)");
    assert!(
        exported,
        "standalone SDK VM must report erlang:is_alive/0 exported"
    );
    assert!(
        !builtin,
        "erlang:is_builtin(erlang, is_alive, 0) must remain false"
    );

    plain
        .node()
        .load_beam_bytes(include_bytes!("../fixtures/sdk_is_alive_probe.beam"))
        .expect("load committed sdk_is_alive_probe fixture");
    let beam_probe: (bool, bool, bool) = plain
        .node()
        .eval("sdk_is_alive_probe", "run", Vec::<i64>::new(), TIMEOUT)
        .await
        .expect("run loaded BEAM probe");
    assert_eq!(beam_probe, (false, true, false));

    let mut vnode_sandbox = dreamvm_host_runtime::script_sandbox::ScriptSandboxBuilder::new()
        .with_surface(dreamvm_host_runtime::script_sandbox::SandboxSurface::VirtualNode)
        .build()
        .expect("VirtualNode sandbox");
    let sb_alive: bool = vnode_sandbox
        .eval_call("erlang", "is_alive", (), 10_000)
        .expect("Ring 3+ ScriptSandbox::eval_call(erlang, is_alive, 0)");
    assert!(!sb_alive);

    plain
        .node()
        .verify_beam_module_exports_for(&[dreamvm_nif::BeamModuleImportDeclaration {
            module: "erlang",
            function: "is_alive",
            arity: 0,
        }])
        .expect("standalone Node::verify_beam_module_exports_for(erlang:is_alive/0)");

    let mut standalone_core = dreamvm_host_runtime::core_vm::VmIsolate::new();
    standalone_core
        .verify_beam_module_exports([("erlang", "is_alive", 0)])
        .expect("standalone VmIsolate::verify_beam_module_exports(erlang:is_alive/0)");

    assert_eq!(
        plain.stop().await.expect("plain VM stops"),
        ShutdownOutcome::Drained
    );
}
