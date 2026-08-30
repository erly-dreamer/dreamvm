//! Source laws for the selected native-fiber alias send ingress.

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
fn fiber_alias_send_enters_the_common_move_only_transaction() {
    let task = source("crates/dreamvm-sched/src/task.rs");
    let drain = source("crates/dreamvm-sched/src/run_loop/drain.rs");

    let native = task
        .split("pub(crate) fn native(")
        .nth(1)
        .and_then(|body| body.split("pub(crate) fn native_with_completion(").next())
        .expect("selected native send constructor");
    assert!(native.contains("dreamvm_messaging::runtime::ReplyTarget"));
    assert!(native.contains("target: target.into()"));
    assert!(native.contains("PendingNativeResidentSendSource::Encode(recipe)"));

    let send = drain
        .split("Desire::Send { dest, msg } => {")
        .nth(1)
        .and_then(|body| {
            body.split("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
                .next()
        })
        .expect("selected fiber send ingress");
    assert!(send.contains("dreamvm_messaging::Dest::Pid(target)"));
    assert!(send.contains("dreamvm_messaging::Dest::Alias(alias)"));
    let pid = send
        .split("dreamvm_messaging::Dest::Pid(target) => {")
        .nth(1)
        .and_then(|body| body.split("dreamvm_messaging::Dest::Alias(alias)").next())
        .expect("selected pid send ingress");
    assert!(pid.contains("PendingResidentSend::native("));
    assert!(pid.contains("ReplyTarget::Pid(target)"));
    let alias = send
        .split("dreamvm_messaging::Dest::Alias(alias) => {")
        .nth(1)
        .and_then(|body| body.split("dreamvm_messaging::Dest::Name(name)").next())
        .expect("selected alias send ingress");
    assert!(alias.contains("PendingResidentSend::native("));
    assert!(alias.contains("ReplyTarget::Alias(alias)"));
    assert!(!send.contains("deliver_send("));
}

#[test]
fn common_send_preflights_every_alias_route_before_source_build() {
    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let prepare = kernel
        .split("fn prepare_selected_send_destination_in(")
        .nth(1)
        .and_then(|body| body.split("/// Result of settling").next())
        .expect("common selected send destination preflight");

    let alias = prepare
        .split("PendingResidentSendTarget::Alias(alias) => {")
        .nth(1)
        .expect("alias destination arm");
    assert!(alias.contains("prepare_owned_dist_send("));
    assert!(alias.contains("DistSendTarget::AliasRef"));
    assert!(alias.contains("Destination::LocalAlias"));
    assert!(alias.contains("reserve_selected_channel_alias(alias)"));
    assert!(alias.contains("Destination::ChannelAlias"));
    assert!(alias.contains("Destination::Dead"));

    let settle = kernel
        .split("fn finish_prepared_selected_send(")
        .nth(1)
        .and_then(|body| {
            body.split("fn commit_selected_native_fiber_send_prepublication(")
                .next()
        })
        .expect("common selected send commit terminal");
    let ordinary = settle
        .find("for event in ordinary")
        .expect("ordinary trace commit");
    let sequential = settle
        .find("if let Some(event) = seq_trace")
        .expect("sequential trace commit");
    let alias_payload = settle
        .find("PendingResidentSendPayload::ChannelAlias")
        .expect("channel alias payload commit");
    assert!(ordinary < sequential && sequential < alias_payload);
}
