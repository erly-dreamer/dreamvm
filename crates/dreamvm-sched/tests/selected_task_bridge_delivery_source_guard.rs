//! Source laws for selected async and thread process-home delivery.
//!
//! The TaskBridge channel owns one feature-specific payload. Selected receive
//! methods must consume that owner once and finish the bounded semantic
//! classifier synchronously, after the channel wait has ended.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-sched lives below the workspace root")
        .to_path_buf()
}

fn read(path: &str) -> String {
    fs::read_to_string(workspace_root().join(path)).expect("read guarded source")
}

fn brace_item(source: &str, needle: &str) -> String {
    let start = source.find(needle).expect("guarded item exists");
    let open = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("guarded item has a body");
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[open..].iter().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return source[start..=open + offset].to_owned();
                }
            }
            _ => {}
        }
    }
    panic!("guarded item body is balanced");
}

fn cfg_block(item: &str, feature: bool) -> String {
    let marker = if feature {
        "#[cfg(feature = \"term-heap-kernel-migration\")]"
    } else {
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]"
    };
    brace_item(item, marker)
}

fn impl_item(source: &str, impl_needle: &str, item_needle: &str) -> String {
    let impl_body = brace_item(source, impl_needle);
    brace_item(&impl_body, item_needle)
}

fn match_arm(source: &str, needle: &str) -> String {
    match_arm_n(source, needle, 0)
}

fn match_arm_n(source: &str, needle: &str, index: usize) -> String {
    let start = source
        .match_indices(needle)
        .nth(index)
        .map(|(offset, _)| offset)
        .expect("guarded match arm exists");
    let arrow = source[start..]
        .find("=>")
        .map(|offset| start + offset)
        .expect("guarded match arm has an arrow");
    brace_item(&source[arrow..], "=>")
}

fn assert_ordered(source: &str, needles: &[&str]) {
    let mut cursor = 0usize;
    for needle in needles {
        let offset = source[cursor..]
            .find(needle)
            .unwrap_or_else(|| panic!("ordered source fragment is missing: {needle}"));
        cursor += offset + needle.len();
    }
}

#[test]
fn task_bridge_uses_one_cfg_payload_and_recovers_rejected_selected_owners() {
    let source = read("crates/dreamvm-host-runtime/src/process_tier.rs");
    assert!(source.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n\
         type TaskBridgePayload = OffHeapTerm;"
    ));
    assert!(source.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n\
         type TaskBridgePayload = OwnedTerm;"
    ));
    assert!(!source.contains("PendingMessage<OffHeapTerm>"));
    assert_eq!(
        source.matches("PendingMessage<TaskBridgePayload>").count(),
        7,
        "bridge homes, contexts, matching fixture, and factories share one payload alias"
    );

    let bridge = brace_item(&source, "impl RustProcess for TaskBridge");
    let default = brace_item(&bridge, "fn handle_message(&mut self, msg: Term)");
    assert!(default.starts_with("fn handle_message"));
    assert!(
        bridge.contains(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn handle_message("
        )
    );
    assert!(default.contains("let msg = OffHeapTerm::detach(&msg);"));

    let selected = brace_item(
        &bridge,
        "fn handle_message_owned(&mut self, msg: OwnedTerm)",
    );
    assert!(bridge.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn handle_message_owned("
    ));
    assert_eq!(selected.matches("self.pending.track(msg)").count(), 1);
    assert_eq!(selected.matches("send(pending)").count(), 2);
    assert_eq!(
        selected
            .matches("tx.send(pending).err().map(|error| error.0)")
            .count(),
        2,
        "both channel families recover the exact rejected wrapper"
    );
    assert_eq!(selected.matches("rejected.into_inner()").count(), 1);
    assert!(selected.contains("Err(_) => (Some(pending), true)"));
    assert_ordered(
        &selected,
        &[
            "let pending = self.pending.track(msg);",
            "let (rejected, poisoned) = match &mut self.home",
            "if let Some(rejected) = rejected",
            "retire_selected_task_bridge_payload(rejected.into_inner());",
            "assert!(!poisoned, \"thread bridge poisoned\");",
        ],
    );
    for forbidden in [
        "OffHeapTerm",
        "Term::",
        "from_raw",
        "from_off_heap",
        ".clone()",
    ] {
        assert!(
            !selected.contains(forbidden),
            "selected bridge recovered a raw or copied carrier: {forbidden}"
        );
    }
}

#[test]
fn selected_retirement_contains_both_destructor_panics() {
    let source = read("crates/dreamvm-host-runtime/src/process_tier.rs");
    let contain = brace_item(
        &source,
        "fn drop_selected_task_bridge_value_contained<T>(value: T)",
    );
    assert_eq!(contain.matches("std::panic::catch_unwind").count(), 2);
    assert_ordered(
        &contain,
        &[
            "std::panic::catch_unwind(AssertUnwindSafe(|| drop(value))).err()",
            "std::panic::catch_unwind(AssertUnwindSafe(|| drop(incident)))",
            "std::mem::forget(replacement);",
        ],
    );
    let retire = brace_item(
        &source,
        "fn retire_selected_task_bridge_payload(source: OwnedTerm)",
    );
    assert_eq!(
        retire
            .matches("drop_selected_task_bridge_value_contained(source);")
            .count(),
        1
    );
}

#[test]
fn selected_driver_classifies_once_and_retries_only_recoverable_refusals() {
    let source = read("crates/dreamvm-host-runtime/src/process_tier.rs");
    let driver = brace_item(
        &source,
        "fn drive_selected_task_bridge_delivery<T: Decode>(",
    );
    assert_eq!(driver.matches("classify_scoped::<T>").count(), 1);
    assert!(source.contains("const TASK_BRIDGE_DELIVERY_WORK_BUDGET: usize = 64;"));

    let pending = match_arm(
        &driver,
        "SelectedDeliveryProgress::Pending { session, .. } =>",
    );
    assert!(pending.contains("session.resume(TASK_BRIDGE_DELIVERY_WORK_BUDGET)"));
    assert!(!pending.contains("yield_now"));

    let cursor = match_arm(
        &driver,
        "request: OwnedDecodeCapacityRequest::CursorWork(required)",
    );
    let reserve = cursor
        .find("reserve_cursor_capacity(required)")
        .expect("cursor storage is reserved before retry");
    let resume = cursor[reserve..]
        .find("resume(TASK_BRIDGE_DELIVERY_WORK_BUDGET)")
        .expect("reserved cursor resumes the same session");
    assert!(resume > 0);

    let semantic_capacity = match_arm(
        &driver,
        "SelectedDeliveryProgress::NeedCapacity { session, .. } =>",
    );
    assert!(semantic_capacity.contains("yield_now"));
    assert!(semantic_capacity.contains("session.resume(TASK_BRIDGE_DELIVERY_WORK_BUDGET)"));

    assert_eq!(driver.matches(".retry_role_selection()").count(), 1);
    let role_retry = match_arm(
        &driver,
        "if failure.rejection == OwnedTermRoleSelectionRejection::Storage =>",
    );
    assert!(role_retry.contains("yield_now"));
    assert!(role_retry.contains("retry_role_selection"));
    assert_eq!(
        driver.matches("std::thread::yield_now();").count(),
        3,
        "only cursor, semantic-capacity, and role-storage refusal may yield"
    );

    let fatal_role = match_arm_n(
        &driver,
        "SelectedDeliveryProgress::RoleSelectionFailed {",
        2,
    );
    let retire = fatal_role
        .find("retire_selected_task_bridge_payload(failure.source)")
        .expect("fatal role source is retired");
    let remainder = fatal_role
        .find("drop_selected_task_bridge_value_contained((failure.paths, draft, scope))")
        .expect("fatal source-free state is dropped under containment");
    let invariant = fatal_role.find("panic!(").expect("fatal role rejects");
    assert!(retire < remainder && remainder < invariant);

    let ready = match_arm(&driver, "SelectedDeliveryProgress::Ready {");
    assert_eq!(
        ready
            .matches("if let Some(source) = retired_source")
            .count(),
        1
    );
    assert_ordered(
        &ready,
        &[
            "if let Some(source) = retired_source",
            "retire_selected_task_bridge_payload(source);",
            "return delivery;",
        ],
    );
    let fatal_projection = match_arm(
        &driver,
        "SelectedDeliveryProgress::Failed { source, .. } =>",
    );
    let retire = fatal_projection
        .find("retire_selected_task_bridge_payload(source)")
        .expect("failed projection source is retired");
    let invariant = fatal_projection
        .find("panic!(")
        .expect("failed projection rejects");
    assert!(retire < invariant);
}

#[test]
fn every_selected_receive_consumes_once_then_finishes_without_awaiting() {
    let source = read("crates/dreamvm-host-runtime/src/process_tier.rs");
    let contexts = [
        brace_item(&source, "impl AsyncCtx"),
        brace_item(&source, "impl ThreadCtx"),
    ];
    let methods = [
        ("pub async fn recv<T: Decode>", "self.inbound.recv()"),
        (
            "pub async fn recv_timeout<T: Decode>",
            "tokio::time::timeout(timeout, self.inbound.recv()).await",
        ),
        ("pub fn try_recv<T: Decode>", "self.inbound.try_recv()"),
        ("pub fn recv<T: Decode>", "self.inbound.recv()"),
        ("pub fn try_recv<T: Decode>", "self.inbound.try_recv()"),
        (
            "pub fn recv_timeout<T: Decode>",
            "self.inbound.recv_timeout(timeout)",
        ),
    ];

    for (index, (signature, channel_op)) in methods.iter().enumerate() {
        let context = if index < 3 {
            &contexts[0]
        } else {
            &contexts[1]
        };
        let method = brace_item(context, signature);
        let selected = cfg_block(&method, true);
        assert_eq!(method.matches("self.ack.fire(InitAck::Ready);").count(), 1);
        assert_ordered(
            &method,
            &[
                "self.ack.fire(InitAck::Ready);",
                "#[cfg(feature = \"term-heap-kernel-migration\")]",
            ],
        );
        assert_eq!(selected.matches(channel_op).count(), 1, "{signature}");
        assert_eq!(selected.matches(".into_inner()").count(), 1, "{signature}");
        assert_eq!(
            selected
                .matches("drive_selected_task_bridge_delivery::<T>")
                .count(),
            1,
            "{signature}"
        );
        assert_ordered(
            &selected,
            &[
                channel_op,
                ".into_inner()",
                "drive_selected_task_bridge_delivery::<T>",
            ],
        );
        let dequeue = selected.find(".into_inner()").expect("selected dequeue");
        assert!(
            !selected[dequeue..].contains(".await"),
            "{signature} awaited after taking exact channel ownership"
        );
        for forbidden in ["from_off_heap", "from_raw", "OffHeapTerm", "Term::"] {
            assert!(
                !selected.contains(forbidden),
                "{signature} rebuilt a raw selected carrier: {forbidden}"
            );
        }
    }
}

#[test]
fn selected_receive_errors_preserve_exact_channel_meanings() {
    let source = read("crates/dreamvm-host-runtime/src/process_tier.rs");
    let async_ctx = brace_item(&source, "impl AsyncCtx");
    let thread_ctx = brace_item(&source, "impl ThreadCtx");

    let async_recv = cfg_block(
        &brace_item(&async_ctx, "pub async fn recv<T: Decode>"),
        true,
    );
    assert!(async_recv.contains("self.inbound.recv().await?.into_inner()"));

    let async_timeout = cfg_block(
        &brace_item(&async_ctx, "pub async fn recv_timeout<T: Decode>"),
        true,
    );
    assert!(async_timeout.contains("Ok(None) => return Err(RecvTimeout::Closed)"));
    assert!(async_timeout.contains("Err(_) => return Err(RecvTimeout::Timeout)"));

    let async_try = cfg_block(&brace_item(&async_ctx, "pub fn try_recv<T: Decode>"), true);
    let empty = match_arm(
        &async_try,
        "Err(tokio::sync::mpsc::error::TryRecvError::Empty)",
    );
    assert!(empty.contains("return Err(TryRecvError::Empty);"));
    let closed = match_arm(
        &async_try,
        "Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)",
    );
    assert!(closed.contains("return Err(TryRecvError::Closed);"));

    let thread_recv = cfg_block(&brace_item(&thread_ctx, "pub fn recv<T: Decode>"), true);
    assert!(thread_recv.contains("self.inbound.recv().ok()?.into_inner()"));

    let thread_timeout = cfg_block(
        &brace_item(&thread_ctx, "pub fn recv_timeout<T: Decode>"),
        true,
    );
    assert!(
        thread_timeout
            .contains("Err(RecvTimeoutError::Timeout) => return Err(RecvTimeout::Timeout)")
    );
    assert!(
        thread_timeout
            .contains("Err(RecvTimeoutError::Disconnected) => return Err(RecvTimeout::Closed)")
    );

    let thread_try = cfg_block(&brace_item(&thread_ctx, "pub fn try_recv<T: Decode>"), true);
    assert!(
        thread_try.contains(
            "Err(std::sync::mpsc::TryRecvError::Empty) => return Err(TryRecvError::Empty)"
        )
    );
    let closed = match_arm(
        &thread_try,
        "Err(std::sync::mpsc::TryRecvError::Disconnected)",
    );
    assert!(closed.contains("return Err(TryRecvError::Closed);"));
}

#[test]
fn default_receive_paths_remain_feature_isolated() {
    let source = read("crates/dreamvm-host-runtime/src/process_tier.rs");
    for impl_needle in ["impl AsyncCtx", "impl ThreadCtx"] {
        let context = brace_item(&source, impl_needle);
        for signature in ["fn recv<T: Decode>", "fn try_recv<T: Decode>"] {
            let method = brace_item(&context, signature);
            let default = cfg_block(&method, false);
            assert!(default.contains("OwnedTerm::from_off_heap"));
            assert!(!default.contains("drive_selected_task_bridge_delivery"));
        }
    }
    let async_timeout = impl_item(
        &source,
        "impl AsyncCtx",
        "pub async fn recv_timeout<T: Decode>",
    );
    let thread_timeout = impl_item(&source, "impl ThreadCtx", "pub fn recv_timeout<T: Decode>");
    assert!(cfg_block(&async_timeout, false).contains("OwnedTerm::from_off_heap"));
    assert!(cfg_block(&thread_timeout, false).contains("OwnedTerm::from_off_heap"));
}
