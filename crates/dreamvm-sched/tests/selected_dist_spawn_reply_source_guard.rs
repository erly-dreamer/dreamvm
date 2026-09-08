//! Source guard for selected distributed-spawn reply ownership.

fn rust_item<'a>(source: &'a str, marker: &str) -> &'a str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
                if depth == 0 {
                    return &source[start..=body + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

#[test]
fn spawn_reply_keeps_the_exact_state_until_precommit_is_complete() {
    let kernel = include_str!("../src/process_kernel.rs");
    let publish = rust_item(kernel, "pub(crate) fn publish_selected_dist_spawn_reply(");

    for required in [
        "dist_spawn_reply_state\n                    .get(request_ref)",
        "try_reserve_selected_process_link",
        "try_reserve_selected_process_monitor_origin",
        "try_reserve_selected_monitor_tag",
        "PreparedTermBuildPlan::build(1",
        "reserve_message_insertion",
        "prepare_guarded_owned_term_term_build",
        "install_recoverable",
        ".dist_spawn_reply_state",
        "publish_reserved_messages",
        "selected_monitor_tags.insert(",
    ] {
        assert!(
            publish.contains(required),
            "missing recoverable reply step: {required}"
        );
    }
    assert!(publish.contains("SelectedDistSpawnReplyPublication::Retry"));
    assert!(!publish.contains("OffHeapTerm"));
    assert!(!publish.contains("dreamvm_term::Term"));
}

#[test]
fn resident_lease_disposition_is_consumed_once_at_both_terminals() {
    let kernel = include_str!("../src/process_kernel.rs");
    let finish = rust_item(kernel, "fn finish_selected_lease_disposition(");
    for terminal in [
        "lease.restore_origin()",
        "lease.finish_parked()",
        "lease.finish_queued(front)",
    ] {
        assert!(
            finish.contains(terminal),
            "missing lease terminal: {terminal}"
        );
    }

    for declaration in [
        "pub(crate) fn publish_selected_dist_spawn_reply(",
        "fn publish_selected_mailbox_payload(",
    ] {
        let publish = rust_item(kernel, declaration);
        assert!(publish.contains("finish_selected_lease_disposition(lease,"));
        assert!(!publish.contains("*disposition"));
        assert!(!publish.contains("map_or(PeerDisposition::Restore"));
    }
}

#[test]
fn dist_spawn_ticket_has_one_yielding_owner_and_no_direct_delivery_fallback() {
    let kernel = include_str!("../src/process_kernel.rs");
    let settle = rust_item(kernel, "pub(crate) fn settle_running_direct_process_bif(");
    let claim = settle
        .find("ResidentStatelessBifInvocation::Yielding(start)")
        .expect("the yielding invocation pairs with the ticket");
    let store = settle
        .find("task.pending_selected_dist_spawn = Some(ticket)")
        .expect("the task owns the ticket before yielding");
    let finish = settle
        .find("finish_direct_process_bif_yielding(call, start)")
        .expect("the lexical call installs its yielding continuation");
    assert!(claim < store && store < finish);

    let generic = rust_item(kernel, "fn prepare_running_selected_process_bif_effect(");
    let rejected = generic
        .split_once("SelectedProcessBifEffect::DistSpawnRequest(ticket)")
        .expect("the generic preparer is exhaustive")
        .1;
    assert!(rejected.contains("drop(ticket)"));
    assert!(rejected.contains("Err(ResidentStatelessBifFailure::Dispatch)"));
    assert!(!rejected.contains("prepare_resident_delivery_route"));
}

#[test]
fn spawn_reply_is_the_durable_distribution_front() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let apply = rust_item(drain, "fn apply_selected_dist_event(");
    let reply = apply
        .find("DistEvent::SpawnReply")
        .expect("selected drain applies SpawnReply");
    let publish = apply[reply..]
        .find("publish_selected_dist_spawn_reply")
        .map(|offset| reply + offset)
        .expect("SpawnReply reaches the purpose publisher");
    let retry = apply[publish..]
        .find("SelectedDistSpawnReplyPublication::Retry => Err(event)")
        .map(|offset| publish + offset)
        .expect("retry restores the exact event front");
    assert!(reply < publish && publish < retry);
}

#[test]
fn host_spawn_reply_uses_canonical_selected_reason_atoms() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let host = rust_item(drain, "fn apply_host_op(");
    let reply = host
        .split_once("HostOp::SpawnReply {")
        .expect("host spawn replies reach the scheduler")
        .1
        .split_once("HostOp::ApplyMfa {")
        .expect("the spawn reply arm remains bounded")
        .0;
    for required in [
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n                        error_reason: Atom::known(\"undefined\")",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n                        error_reason: reason",
    ] {
        assert!(
            reply.contains(required),
            "selected host reply lost its canonical atom mapping: {required}"
        );
    }
    assert!(reply.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"));
}

#[test]
fn custom_down_tag_is_move_only_and_recoverable() {
    let process = include_str!("../../dreamvm-process/src/process.rs");
    let rare = rust_item(process, "pub struct ProcessRareState");
    assert!(rare.contains("selected_monitor_tags: RefRegistryMap<OwnedTerm>"));

    let inbox = include_str!("../../dreamvm-process/src/inbox.rs");
    let tagged = rust_item(inbox, "pub fn tagged_down(");
    assert!(tagged.contains("ResidentSignalRecipeKind::Down"));
    assert!(tagged.contains("tagged: true"));
    let recover = rust_item(inbox, "pub fn into_tagged_down_sources(");
    assert!(recover.contains("Ok((tag, reason))"));

    let kernel = include_str!("../src/process_kernel.rs");
    let publish = rust_item(kernel, "fn publish_selected_dist_monitor_exit_object(");
    let remove = publish
        .find("selected_monitor_tags.remove(ref_)")
        .expect("the one-shot tag is withdrawn before publication");
    let recipe = publish
        .find("ResidentSignalPublicationRecipe::tagged_down")
        .expect("the DOWN recipe retains tag then reason");
    let recover = publish
        .find("into_tagged_down_sources")
        .expect("route rejection recovers both exact roles");
    let restore = publish[recover..]
        .find("selected_monitor_tags\n                                .insert(ref_.clone(), tag)")
        .map(|offset| recover + offset)
        .expect("route rejection restores the exact tag");
    assert!(remove < recipe && recipe < recover && recover < restore);
}

#[test]
fn late_reply_claim_reserves_actions_before_removing_cleanup() {
    let table = include_str!("../../dreamvm-process/src/table.rs");
    let prepare = rust_item(table, "pub fn prepare_selected_dist_spawn_late_reply(");
    let reserve_link = prepare
        .find("pending_dist_spawn_links.try_reserve(1)")
        .expect("late link action reserves its queue");
    let reserve_monitor = prepare
        .find("prepare_selected_dist_demonitor")
        .expect("late monitor teardown is prepared");
    let remove = prepare
        .find(".entries\n            .remove(&key)")
        .expect("cleanup is claimed once");
    assert!(reserve_link < remove && reserve_monitor < remove);
}

#[test]
fn owner_exit_censuses_and_contains_every_spawn_reply_owner() {
    let table = include_str!("../../dreamvm-process/src/table.rs");
    let prepare = rust_item(table, "pub fn prepare_selected_owner_exit<");
    for required in [
        "pending_dist_spawn_request_refs",
        "dist_spawn_reply_state.len()",
        "selected_monitor_tags.len()",
        "DistSpawnCleanupState",
        "SelectedOwnerExitDestination::DistSpawnCleanup",
    ] {
        assert!(
            prepare.contains(required),
            "missing owner-exit census: {required}"
        );
    }

    let commit = rust_item(
        table,
        "pub fn commit_prepared_selected_owner_exit_lifecycle(",
    );
    let remove_request = commit
        .find("pending_dist_spawn_requests\n            .remove(position)")
        .expect("owner exit withdraws each queued request");
    let remove_reply = commit
        .find("dist_spawn_reply_state\n                        .remove")
        .expect("owner exit withdraws each pending reply state");
    let remove_tag = commit
        .find("selected_monitor_tags\n                            .remove")
        .expect("owner exit withdraws each confirmed custom tag");
    let record_cleanup = commit
        .find("commit_selected_dist_spawn_cleanup")
        .expect("sent relationship requests retain late-reply cleanup");
    assert!(remove_request < remove_reply && remove_reply < remove_tag);
    assert!(remove_tag < record_cleanup);
    assert!(commit.contains("catch_unwind"));
    assert!(commit.contains("retain_first_selected_incident"));
}

#[test]
fn inbound_spawn_reply_head_preserves_fifo_source_on_capacity_retry() {
    let driver = include_str!("../../dreamvm-node/src/driver.rs");
    let drive = rust_item(
        driver,
        "fn drive(\n        mut self,\n        node: &mut DreamNode,",
    );
    let prepared = drive
        .find("SelectedDistSpawnReplyStage::Prepared { entry, frame }")
        .expect("the reply head reaches a prepared frame");
    let relationship_retry = drive[prepared..]
        .find("RelationshipStorage {\n                            frame,")
        .map(|offset| prepared + offset)
        .expect("relationship storage retains the frame");
    let backpressure_retry = drive[prepared..]
        .find("Failure::BackpressureStorage { frame }")
        .map(|offset| prepared + offset)
        .expect("backpressure storage retains the frame");
    let queue_busy = drive[prepared..]
        .find("PreparedFrameAdmissionFailureKind::QueueBusy")
        .map(|offset| prepared + offset)
        .expect("queue saturation is a retry");
    let retained = drive[queue_busy..]
        .find("SelectedDistSpawnReplyStage::Prepared { entry, frame }")
        .map(|offset| queue_busy + offset)
        .expect("queue saturation restores the exact head");
    assert!(prepared < relationship_retry);
    assert!(prepared < backpressure_retry);
    assert!(backpressure_retry < queue_busy && queue_busy < retained);
}

#[test]
fn inbound_spawn_reply_loss_is_targeted_before_head_completion() {
    let driver = include_str!("../../dreamvm-node/src/driver.rs");
    let drive = rust_item(
        driver,
        "fn drive(\n        mut self,\n        node: &mut DreamNode,",
    );
    for terminal in [
        "SelectedNodePreparedSpawnReplyFailure::NoConnection",
        "SelectedNodePreparedSpawnReplyCommitFailure::NoConnection",
        "Failure::Routability",
    ] {
        let start = drive
            .find(terminal)
            .unwrap_or_else(|| panic!("missing lost-peer terminal: {terminal}"));
        let arm = &drive[start..];
        let publish = arm
            .find("publish_selected_spawn_reply_lost(entry, scheduler)")
            .expect("lost peer publishes targeted rollback");
        let complete = arm
            .find("return SelectedDistSpawnReplyDrive::Complete")
            .expect("the failed head completes after rollback publication");
        assert!(publish < complete, "rollback must precede head retirement");
    }

    let publish = rust_item(driver, "fn publish_selected_spawn_reply_lost(");
    assert!(publish.contains("DistEvent::SpawnRequestReplyLost"));
    assert!(publish.contains("child"));
    assert!(publish.contains("remote_parent: to"));
    assert!(publish.contains("request_id"));

    let drain = include_str!("../src/run_loop/drain.rs");
    let apply = rust_item(drain, "fn apply_selected_dist_event(");
    let rollback = apply
        .find("DistEvent::SpawnRequestReplyLost")
        .expect("the scheduler consumes targeted rollback");
    assert!(apply[rollback..].contains("rollback_selected_dist_spawn_reply"));
}
