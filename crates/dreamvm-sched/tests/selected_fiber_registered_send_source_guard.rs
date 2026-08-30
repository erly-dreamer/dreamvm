//! Source laws for selected native-fiber registered-name sends.

use std::fs;
use std::path::PathBuf;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|path| path.parent())
        .expect("dreamvm-sched belongs to the workspace")
        .to_path_buf()
}

fn source(path: &str) -> String {
    fs::read_to_string(workspace_root().join(path)).expect("guard source must be readable")
}

#[test]
fn registered_send_retains_trace_name_and_exact_route_target() {
    let task = source("crates/dreamvm-sched/src/task.rs");
    let target = task
        .split("pub(crate) enum PendingResidentSendTarget {")
        .nth(1)
        .and_then(|body| body.split("impl From<dreamvm_messaging").next())
        .expect("selected send target enum");
    assert!(target.contains("Registered"));
    assert!(target.contains("name: erly_symbols::Atom"));
    assert!(target.contains("target: Pid"));
    assert!(target.contains("RemoteRegistered"));
    assert!(target.contains("reply_ref: Option<dreamvm_term::Ref>"));

    let trace = task
        .split("pub(crate) fn trace_target(&self)")
        .nth(1)
        .and_then(|body| body.split("/// Allocation-complete").next())
        .expect("selected send trace target projection");
    assert!(trace.contains("Self::Registered { name, .. }"));
    assert!(trace.contains("ResidentSendTraceTarget::Registered(name.clone())"));
    assert!(trace.contains("Self::RemoteRegistered { name, .. }"));
    assert!(trace.contains("ResidentSendTraceTarget::Registered(name.atom().clone())"));

    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let preflight = kernel
        .split("fn prepare_selected_send_destination_in(")
        .nth(1)
        .and_then(|body| body.split("/// Result of settling").next())
        .expect("selected send destination preflight");
    let registered = preflight
        .split("PendingResidentSendTarget::Registered")
        .nth(1)
        .expect("registered destination arm");
    assert!(registered.contains("prepare_resident_delivery_route(pid)"));
    assert!(registered.contains("Destination::LocalPid"));
    assert!(registered.contains("Ok(None) => Destination::Dead"));
    let remote = preflight
        .split("PendingResidentSendTarget::RemoteRegistered")
        .nth(1)
        .expect("remote registered destination arm");
    assert!(remote.contains("DistSendTarget::RegName"));
    assert!(remote.contains("prepare_owned_dist_gen_call_send"));
    assert!(remote.contains("prepare_owned_dist_send"));
    assert!(remote.contains("Destination::Remote { admission }"));
}

#[test]
fn ingress_resolves_local_names_and_preserves_remote_names_before_installing_the_holder() {
    let drain = source("crates/dreamvm-sched/src/run_loop/drain.rs");
    let send = drain
        .split("Desire::Send { dest, msg } => {")
        .nth(1)
        .and_then(|body| {
            body.split("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
                .next()
        })
        .expect("selected fiber send ingress");

    assert!(send.contains("dreamvm_messaging::Dest::Name(name)"));
    assert!(send.contains("dreamvm_messaging::Dest::NameOnNode(name, node)"));
    assert!(send.contains("self.kernel.services.is_local_node(node.atom())"));
    assert!(send.contains("self.kernel.services.whereis_name(&registered)"));
    assert!(send.contains("Some(RegName::Pid(target))"));
    assert!(send.contains("PendingResidentSend::native_registered("));
    assert!(send.contains("state().has_distribution_identity()"));
    assert!(send.contains("PendingResidentSend::native_remote_registered("));
    assert!(send.contains("FiberDeliver::EffectUnroutable"));
    assert!(send.contains("retire_panic_contained(incident)"));

    let resolve = send
        .find("whereis_name(&registered)")
        .expect("name resolution precedes mutation");
    let install = send
        .find("pending_resident_materialization =")
        .expect("holder installation");
    assert!(resolve < install);
}
