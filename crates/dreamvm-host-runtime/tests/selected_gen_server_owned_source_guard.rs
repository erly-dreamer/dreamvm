//! Source contract for the selected generic GenServer ownership boundary.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-host-runtime must remain under <workspace>/crates")
        .to_path_buf()
}

fn source(path: &str) -> String {
    let path = workspace_root().join(path);
    fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
}

fn item_body<'a>(source: &'a str, marker: &str) -> &'a str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing source marker {marker:?}"));
    let open = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("source marker {marker:?} has no body"));
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[open..].iter().copied().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("source marker {marker:?} is unbalanced"));
                if depth == 0 {
                    return &source[start..=open + offset];
                }
            }
            _ => {}
        }
    }
    panic!("source marker {marker:?} has an unterminated body")
}

#[test]
fn selected_resident_reply_recovers_the_exact_unpublished_source() {
    let runtime = source("crates/dreamvm-host-runtime/src/lib.rs");
    let reply = item_body(&runtime, "pub(crate) fn send_selected_reply_source(");

    assert!(reply.contains(
        "Self::Trusted(sender) => sender.send_selected_reply_source(subject, target, source)"
    ));
    assert!(reply.contains("Self::Resident(effects) if effects.pid() == &subject"));
    assert_eq!(
        reply
            .matches(".send_recovering(dreamvm_node_substrate::ResidentHostOp::ReplySource {")
            .count(),
        1
    );
    assert!(!reply.contains(".send_recover("));
    assert!(reply.contains("let rejected = rejected.into_op();"));
    assert!(reply.contains(
        "let dreamvm_node_substrate::ResidentHostOp::ReplySource { target, source } =\n                        rejected"
    ));
    assert!(reply.contains("(target, source)"));
    assert!(reply.contains("Self::Resident(_) => Err((target, source))"));

    for forbidden in [
        ".clone()",
        "OffHeapTerm",
        "OwnedTerm",
        "DreamTerm",
        "TermBuilder",
        "TermRef",
        "Term::",
        "from_raw",
        "as_term()",
        "encode_to_term",
        "encode_owned_to_term",
        "retire_selected_node_reply_source",
        "drop(",
    ] {
        assert!(
            !reply.contains(forbidden),
            "selected resident reply glue retained {forbidden}"
        );
    }
}

#[test]
fn selected_mailbox_classifier_retains_exact_sources_in_both_drive_loops() {
    let messaging = source("crates/dreamvm-messaging/src/selected_delivery.rs");
    let host = source("crates/dreamvm-host-runtime/src/gen_server_host.rs");

    let delivery = item_body(&messaging, "pub enum OpenGenServerDelivery");
    for variant in ["Call {", "Cast(", "System {", "Timeout {", "Info("] {
        assert!(
            delivery.contains(variant),
            "selected classifier lost {variant}"
        );
    }
    assert!(delivery.contains("msg: OwnedTerm"));
    assert!(delivery.contains("from: ReplyTo"));
    assert!(delivery.contains("reference: Ref"));
    assert!(delivery.contains("message: OwnedTerm"));

    let session = item_body(&messaging, "impl OpenGenServerDeliverySession");
    assert!(session.contains("pub fn resume(self, work_budget: usize)"));
    assert!(session.contains("OwnedDecodeProgress::NeedCapacity"));
    assert!(session.contains("select_same_backing_roles"));
    assert!(session.contains("RoleSelectionFailed"));
    assert!(session.contains("retired_source: Some(source)"));
    assert!(session.contains("retired_source: None"));

    let process = item_body(&host, "impl RustProcess for SupervisedGenServer");
    assert!(
        process.contains(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn handle_message("
        )
    );
    assert!(process.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn handle_message_owned("
    ));
    let selected_callback = item_body(process, "fn handle_message_owned(");
    assert!(selected_callback.contains("self.pending.track(msg)"));
    for forbidden in ["DreamTerm", "OffHeapTerm", "detach("] {
        assert!(
            !selected_callback.contains(forbidden),
            "selected callback regained raw authority: {forbidden}"
        );
    }

    let classify = item_body(&host, "async fn classify_owned_gen_server_message(");
    assert!(classify.contains("classify_open_gen_server(source).resume(64)"));
    assert!(classify.contains("OpenGenServerDeliveryProgress::NeedCapacity"));
    assert!(classify.contains("reserve_cursor_capacity(required).resume(64)"));
    assert!(classify.contains("retry.retry_role_selection()"));
    assert!(classify.contains("drop(retired_source)"));
    assert!(classify.contains("drop(source)"));

    for marker in [
        "async fn drive<D: HostedDriver>(",
        "async fn drive_hibernating<D: HostedHibernateDriver>(",
    ] {
        let drive = item_body(&host, marker);
        assert!(drive.contains("classify_owned_gen_server_message(dream_term.into_inner()).await"));
        assert!(drive.contains("timer.intercept_owned(&mut tx, &pid, delivery)"));
        assert!(drive.contains("D::serve_one_owned("));
        assert!(drive.contains("complete_hosted_exit_owned(&mut tx, &pid)"));
        let terminate = drive
            .find("D::terminate_from_vm_exit")
            .expect("selected VM exit runs terminate");
        let complete = drive[terminate..]
            .find("complete_hosted_exit_owned")
            .map(|offset| terminate + offset)
            .expect("selected VM exit completes its owner fence");
        let replay = drive[complete..]
            .find("std::panic::resume_unwind")
            .map(|offset| complete + offset)
            .expect("selected VM exit replays a callback panic");
        assert!(terminate < complete && complete < replay);
    }
}

#[test]
fn selected_timeout_arms_one_owned_payload_and_retires_stale_fires() {
    let host = source("crates/dreamvm-host-runtime/src/gen_server_host.rs");
    let substrate = source("crates/dreamvm-node-substrate/src/lib.rs");
    let host_op = source("crates/dreamvm-node-substrate/src/host_op.rs");
    let drain = source("crates/dreamvm-sched/src/run_loop/drain.rs");

    let intercept = item_body(&host, "fn intercept_owned(");
    assert!(intercept.contains("OpenGenServerDelivery::Timeout { reference, message }"));
    assert!(intercept.contains("Some(pending) if pending == &reference"));
    assert!(intercept.contains("self.pending = None"));
    assert!(intercept.contains("Some(OpenGenServerDelivery::Info(message))"));
    assert!(intercept.contains("_ => None"));
    assert!(intercept.contains("self.cancel(tx, owner)"));

    let start = item_body(&substrate, "fn start_timer(");
    assert!(start.contains("OwnedTerm::portable_atom(atom.clone())"));
    assert!(start.contains("OwnedTerm::portable_nil()"));
    assert!(start.contains("OwnedTerm::portable_small"));
    assert!(start.contains("HostOp::ArmSubstrateTimer"));

    let op = item_body(&host_op, "pub enum HostOp");
    let timer = &op[op
        .find("ArmSubstrateTimer {")
        .expect("substrate timer HostOp")..];
    assert!(
        timer.contains("#[cfg(feature = \"term-heap-kernel-migration\")]\n        msg: OwnedTerm")
    );

    let apply = item_body(&drain, "fn apply_host_op(&mut self, op: HostOp)");
    let timer = &apply[apply
        .find("HostOp::ArmSubstrateTimer {")
        .expect("substrate timer drain arm")..];
    assert!(timer.contains("arm_selected_substrate_timer(dest, after_ms, msg, wrapped)"));
}

#[test]
fn selected_closes_raw_timeout_reply_and_hosted_exit_surfaces() {
    let host = source("crates/dreamvm-host-runtime/src/gen_server_host.rs");
    let raw = source("crates/dreamvm-host-runtime/src/raw_gen_server.rs");
    let substrate = source("crates/dreamvm-node-substrate/src/lib.rs");
    let host_op = source("crates/dreamvm-node-substrate/src/host_op.rs");
    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let drain = source("crates/dreamvm-sched/src/run_loop/drain.rs");

    for raw_timeout in [
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn intercept(",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nfn decode_timeout_fire(",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\npub(crate) fn is_system_message(",
    ] {
        assert!(
            host.contains(raw_timeout),
            "selected retained raw timeout helper {raw_timeout:?}"
        );
    }

    let host_ops = item_body(&host_op, "pub enum HostOp");
    for raw_variant in ["Reply {", "BeginHostedExit {", "CompleteHostedExit {"] {
        assert!(host_ops.contains(&format!(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    {raw_variant}"
        )));
    }
    assert!(host_ops.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    #[doc(hidden)]\n    CompleteHostedExitOwned {"
    ));

    let resident_ops = item_body(&host_op, "pub enum ResidentHostOp");
    for raw_variant in ["Reply {", "BeginHostedExit {", "CompleteHostedExit {"] {
        assert!(resident_ops.contains(&format!(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    {raw_variant}"
        )));
    }

    assert!(
        substrate.contains(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    pub fn reply_term("
        )
    );
    let selected_reply = item_body(
        &substrate,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub fn reply_etf(",
    );
    for required in [
        "reply_to.into_unscoped_etf_parts()",
        "dreamvm_etf::owned_to_etf(reply_tag)",
        "EtfTerm::Tuple(vec![reply_tag, reply])",
        "ReplyTarget::Pid(pid)",
        "SendDest::LocalPid(pid)",
        "SendDest::RemotePid(pid)",
        "ReplyTarget::Alias(alias_ref)",
        "SendDest::LocalAliasRef { alias_ref }",
        "SendDest::AliasRef { alias_ref }",
    ] {
        assert!(
            selected_reply.contains(required),
            "selected raw reply lost route or complete-tag step: {required}",
        );
    }
    assert!(selected_reply.contains("self.push_selected_send(dest, &message)"));

    let selected_send = item_body(&substrate, "fn push_selected_send(");
    let prepare = selected_send
        .find("SelectedHostSendSource::from_etf(message, &self.identity_domain)")
        .expect("selected raw reply prepares one semantic source");
    let publish = selected_send[prepare..]
        .find(".send_host_source(self.send_from(), dest, source)")
        .map(|offset| prepare + offset)
        .expect("selected raw reply publishes through the host source lane");
    let refuse = selected_send[publish..]
        .find(".map_err(|source|")
        .map(|offset| publish + offset)
        .expect("selected raw reply recovers a refused source");
    let retire = selected_send[refuse..]
        .find("drop(source)")
        .map(|offset| refuse + offset)
        .expect("selected raw reply retires the exact refused source");
    assert!(prepare < publish && publish < refuse && refuse < retire);

    assert!(raw.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    pub fn reply(self, value: EtfTerm)"
    ));
    let deferred_reply = item_body(
        &raw,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub fn reply(self, value: EtfTerm)",
    );
    assert!(deferred_reply.contains("tx.reply_etf(self.inner, value)"));
    assert!(deferred_reply.contains("Err(SubstrateError::ChannelClosed)"));
    assert!(deferred_reply.contains("TermConversionErrorKind::Substrate(error)"));
    for forbidden in [
        "DreamTerm",
        "OffHeapTerm",
        "etf_to_dream",
        "reply_term(",
        ".clone()",
    ] {
        assert!(
            !deferred_reply.contains(forbidden),
            "selected deferred raw reply regained legacy authority: {forbidden}",
        );
    }

    let selected_facade = item_body(&host, "fn serve_one_facade_owned<G: RawGenServer>(");
    let system = selected_facade
        .find("OpenGenServerDelivery::System {")
        .expect("selected raw facade retains its system arm");
    let system = &selected_facade[system..];
    let project = system
        .find("dreamvm_etf::owned_to_etf(request)")
        .expect("selected raw system request consumes its exact owner");
    let classify = system[project..]
        .find("classify_system_message(request)")
        .map(|offset| project + offset)
        .expect("selected raw system request is classified directly");
    let retire_source = system[classify..]
        .find("drop(source)")
        .map(|offset| classify + offset)
        .expect("selected raw system arm retires the retained full source");
    let dispatch = system[retire_source..]
        .find("SubstrateEvent::SysCall {")
        .map(|offset| retire_source + offset)
        .expect("selected raw system arm dispatches one system call");
    assert!(project < classify && classify < retire_source && retire_source < dispatch);
    assert!(!system.contains("try_decode_system_message"));

    for apply in [
        item_body(&kernel, "fn apply_host_op(&mut self, op: HostOp)"),
        item_body(&drain, "fn apply_host_op(&mut self, op: HostOp)"),
    ] {
        for raw_arm in [
            "HostOp::Reply { from, to, msg }",
            "HostOp::BeginHostedExit { pid, reason }",
            "HostOp::CompleteHostedExit { pid, reason }",
        ] {
            assert!(apply.contains(&format!(
                "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n            {raw_arm}"
            )));
        }
        assert!(apply.contains(
            "#[cfg(feature = \"term-heap-kernel-migration\")]\n            HostOp::CompleteHostedExitOwned { pid }"
        ));
    }
}

#[test]
fn selected_native_exit_and_shutdown_ingress_keep_one_move_only_source() {
    let host_op = source("crates/dreamvm-node-substrate/src/host_op.rs");
    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let beam = source("crates/dreamvm-sched/src/beam.rs");
    let child = source("crates/dreamvm-sched/src/spawn_child.rs");
    let host = source("crates/dreamvm-host-runtime/src/process_tier.rs");

    let native_kind = item_body(&host_op, "enum SelectedNativeExitSourceKind");
    for variant in ["Normal", "Kill", "SystemLimit", "Semantic(", "RustPanic("] {
        assert!(
            native_kind.contains(variant),
            "selected native exit lost semantic variant {variant}"
        );
    }
    assert!(!native_kind.contains("AlreadyPublished"));

    let native_impl = item_body(&host_op, "impl SelectedNativeExitSource");
    for forbidden in [
        "PreparedTermBuildPlan",
        "SelectedEncodeRecipe",
        "OffHeapTerm",
        "ExecutionWord",
        "into_raw",
    ] {
        assert!(
            !native_impl.contains(forbidden),
            "selected native exit regained {forbidden}"
        );
    }
    assert!(!host_op.contains("impl Clone for SelectedNativeExitSource"));
    assert!(!host_op.contains("SelectedHostSendSourceKind::Prepared"));
    assert!(!host_op.contains("from_prepared_recipe"));

    let ingress = item_body(&host_op, "pub fn send_selected_native_exit_source(");
    assert!(ingress.contains("directory_generation(&subject)"));
    assert!(ingress.contains("SelectedNativeExitEnvelope(source)"));
    assert!(ingress.contains("envelope.into_source()"));

    let accept = item_body(&kernel, "pub(crate) fn accept_selected_native_exit_source(");
    let classify = accept
        .find("source.is_system_limit()")
        .expect("native ingress classifies the fixed system-limit source");
    let disposition = accept[classify..]
        .find("SelectedNativeExitDisposition::SystemLimit")
        .map(|offset| classify + offset)
        .expect("native ingress retains the system-limit disposition");
    let convert = accept[disposition..]
        .find("source.into_host_send_source()")
        .map(|offset| disposition + offset)
        .expect("native ingress converts only after preserving disposition");
    assert!(classify < disposition && disposition < convert);

    let settle = item_body(&kernel, "fn settle_selected_native_exit(");
    assert!(settle.contains(
        "SelectedNativeExitDisposition::SystemLimit => {\n                self.exit_process(&pid, ExitReason::SystemLimit)"
    ));

    let resident_effects = item_body(&host_op, "impl ResidentHostEffects");
    assert!(
        resident_effects
            .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    pub fn send(")
    );
    let recovered = item_body(
        &host_op,
        "pub fn send_recovering(&self, op: ResidentHostOp)",
    );
    assert!(recovered.contains("self.send_recover(op)"));
    assert!(host_op.contains("pub struct ResidentHostOpRejected(Option<Box<ResidentHostOp>>);"));
    assert!(host_op.contains("pub struct SelectedHostOpRejected(Option<Box<HostOp>>);"));
    assert!(!host_op.contains("impl Clone for SelectedHostOpRejected"));
    let rejected = item_body(&host_op, "pub fn reject_process_gone(self)");
    for required in [
        "retire_selected_node_reply_source(source)",
        "retire_selected_host_send_source(source)",
        "retire_selected_native_exit_source(envelope.into_source())",
        "retire_selected_hosted_exit_source(source)",
    ] {
        assert!(
            rejected.contains(required),
            "selected resident rejection lost {required}"
        );
    }

    let bounded = item_body(&host_op, "impl SelectedBoundedHostOpPermit<'_>");
    assert!(bounded.contains("self.gate"));
    assert!(bounded.contains("preserves its exact HostOp"));
    let blocking = item_body(&host_op, "pub fn blocking_send(");
    assert!(blocking.contains("self.sender.try_reserve()"));
    assert!(blocking.contains("SelectedBoundedHostOpPermit"));
    assert!(!blocking.contains("self.sender.blocking_send"));

    let child_sender = item_body(&child, "impl ChildRequestSender");
    assert!(child_sender.contains("self.ingress_gate.with_open"));
    assert!(child_sender.contains("a rejected child lane preserves its exact request"));

    let shutdown = item_body(&kernel, "fn retire_selected_shutdown_ingress(&mut self)");
    for required in [
        "self.selected_ingress_gate.close()",
        "self.bounded_rx.close()",
        "std::mem::replace(&mut self.host_op_rx",
        "std::mem::replace(&mut self.spawn_child_rx",
    ] {
        assert!(shutdown.contains(required), "shutdown lost {required}");
    }

    let scheduler_drop = item_body(&beam, "impl Drop for Scheduler");
    assert_eq!(
        scheduler_drop
            .matches("shutdown.retire_selected_ingress()")
            .count(),
        2,
        "embedded shutdown seals and drains before and after resident cleanup"
    );

    let selected_terminal = item_body(
        &host,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\nfn select_terminal_reason(",
    );
    for forbidden in ["OffHeapTerm", "ExitReason", "into_raw"] {
        assert!(
            !selected_terminal.contains(forbidden),
            "selected finalizer regained {forbidden}"
        );
    }
}

#[test]
fn selected_initialization_reasons_cross_only_owned_authority_boundaries() {
    let host_op = source("crates/dreamvm-node-substrate/src/host_op.rs");
    let child = source("crates/dreamvm-sched/src/spawn_child.rs");
    let host = source("crates/dreamvm-host-runtime/src/gen_server_host.rs");
    let service = source("crates/dreamvm-host-runtime/src/service_spec.rs");
    let typed = source("crates/dreamvm-host-runtime/src/typed_gen_server.rs");
    let node = source("crates/dreamvm-host-runtime/src/node.rs");

    let native_source = item_body(&host_op, "impl SelectedNativeExitSource");
    let from_etf = item_body(native_source, "pub fn from_etf(");
    assert!(from_etf.contains("SelectedHostSendSource::from_etf(reason, identity_domain)"));
    assert!(from_etf.contains("SelectedNativeExitSourceKind::Semantic(source)"));

    let carrier = item_body(&host, "pub(crate) enum SelectedHostedInitReason");
    assert!(carrier.contains("Etf(EtfTerm)"));
    assert!(carrier.contains("Native(SelectedNativeExitSource)"));
    for forbidden in ["OwnedTerm", "OffHeapTerm", "Clone"] {
        assert!(
            !carrier.contains(forbidden),
            "selected init carrier retained {forbidden}"
        );
    }
    let carrier_impl = item_body(&host, "impl SelectedHostedInitReason");
    let carrier_retire = item_body(carrier_impl, "fn retire(self)");
    assert!(carrier_retire.contains("Self::Etf(reason) => drop(reason)"));
    assert!(
        carrier_retire
            .contains("Self::Native(source) => crate::retire_selected_native_exit_source(source)")
    );
    assert!(!carrier_retire.contains("source.retire_with_incident()"));
    let carrier_reason = item_body(
        &host[host
            .find("impl InitFailureReason for SelectedHostedInitReason")
            .expect("selected carrier implementation")..],
        "impl InitFailureReason for SelectedHostedInitReason",
    );
    assert!(carrier_reason.contains("Self::Etf(reason)"));
    assert!(carrier_reason.contains("Self::Native(source) => source"));
    assert!(
        carrier_reason.contains("SelectedNativeExitSource::from_etf(&reason, identity_domain)")
    );
    assert!(carrier_reason.contains("SelectedNativeExitSource::system_limit()"));

    let sealed = item_body(
        &service[service
            .find("#[cfg(feature = \"term-heap-kernel-migration\")]\n    impl<T, E> Sealed")
            .expect("selected sealed service conversion")..],
        "impl<T, E> Sealed<T> for Result<T, E>",
    );
    assert!(sealed.contains("E: dreamvm_nif::Encode + Send + 'static"));
    let selected_conversion = item_body(
        &service[service
            .find("#[cfg(feature = \"term-heap-kernel-migration\")]\nimpl<T, E> IntoServiceInit")
            .expect("selected service conversion")..],
        "impl<T, E> IntoServiceInit<T> for Result<T, E>",
    );
    assert!(selected_conversion.contains("SelectedNativeExitSource::from_typed"));
    for forbidden in ["OwnedTerm", "encode_owned", "from_raw", "OffHeapTerm"] {
        assert!(
            !selected_conversion.contains(forbidden),
            "selected public init conversion regained {forbidden}"
        );
    }
    let wrap = item_body(
        &service[service
            .rfind("#[cfg(feature = \"term-heap-kernel-migration\")]\nfn hosted_owned_init_reason(")
            .expect("selected hosted init wrapper")..],
        "fn hosted_owned_init_reason(",
    );
    assert!(wrap.contains("SelectedHostedInitReason::Native(reason)"));

    let default_sealed = item_body(
        &service[service
            .find("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    impl<T, E> Sealed")
            .expect("default sealed service conversion")..],
        "impl<T, E> Sealed<T> for Result<T, E>",
    );
    assert!(default_sealed.contains("E: dreamvm_nif::Encode"));
    assert!(!default_sealed.contains("Send + 'static"));
    let default_conversion = item_body(
        &service[service
            .find(
                "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nimpl<T, E> IntoServiceInit",
            )
            .expect("default service conversion")..],
        "impl<T, E> IntoServiceInit<T> for Result<T, E>",
    );
    assert!(default_conversion.contains("self.map_err(OwnedTerm::encode_owned)"));
    assert!(!default_conversion.contains("SelectedNativeExitSource"));

    let materialize = item_body(
        &child,
        "pub fn materialize_selected_child_admission_reason(",
    );
    for required in [
        "SelectedHostSendSource::from_etf(reason, &identity_domain)",
        "source.prepare()",
        "reserved.with_initial_term_scope",
        "prepare_guarded_owned_term_term_build",
        "Rootset::with_capacity(0)",
        "installer.build_owned()",
    ] {
        assert!(
            materialize.contains(required),
            "child materializer lost {required}"
        );
    }
    for forbidden in ["HostOp", "send(", "seat_rust_process", "registered("] {
        assert!(
            !materialize.contains(forbidden),
            "pre-seat materializer opened {forbidden} authority"
        );
    }

    let prepare = item_body(&host, "fn prepare_child_gen_server<G, R>(");
    let catch = prepare
        .find("catch_unwind")
        .expect("trap-exit panic boundary");
    let build = prepare[catch..]
        .find("materialize_selected_child_admission_reason")
        .map(|offset| catch + offset)
        .expect("pre-seat reason materialization");
    let fallback = prepare[build..]
        .find("OwnedTerm::portable_atom(Atom::known(\"system_limit\"))")
        .map(|offset| build + offset)
        .expect("pre-seat system-limit fallback");
    let bridge = prepare[fallback..]
        .find("SupervisedGenServer::new()")
        .map(|offset| fallback + offset)
        .expect("mailbox bridge allocation");
    let seat = prepare[bridge..]
        .find(".seat_rust_process(supervised, config)")
        .map(|offset| bridge + offset)
        .expect("child seating");
    assert!(catch < build && build < fallback && fallback < bridge && bridge < seat);

    for driver in [
        item_body(
            &host,
            "pub(crate) fn seat_gen_server_with_init_reason_driver",
        ),
        item_body(
            &host,
            "pub(crate) fn seat_hibernating_gen_server_with_init_reason_driver",
        ),
    ] {
        let active = driver
            .find("wait_active().await")
            .expect("resident activation");
        let convert = driver[active..]
            .find("claim_selected_init_reason(&runtime_authority, reason)")
            .map(|offset| active + offset)
            .expect("post-activation reason conversion");
        let ack = driver[convert..]
            .find("ack_tx.send(InitAck::Failed { cleanup })")
            .map(|offset| convert + offset)
            .expect("cleanup-only initialization acknowledgement");
        assert!(active < convert && convert < ack);
    }
    let claim = item_body(&host, "fn claim_selected_init(");
    assert!(claim.contains("runtime.fail_initialization_claim(source)"));
    assert!(claim.contains("crate::retire_selected_native_exit_source(source)"));
    let async_failure = item_body(
        &host[host
            .find("#[cfg(feature = \"term-heap-kernel-migration\")]\nfn fail_async_init(")
            .expect("selected async init settlement")..],
        "fn fail_async_init(",
    );
    assert!(async_failure.contains("reason.into_selected_source(effects.identity_domain())"));
    assert!(async_failure.contains("claim_selected_init(runtime, source)"));
    assert!(async_failure.contains("ack_tx.send(InitAck::Failed { cleanup })"));
    let wait_reason = item_body(&child, "pub async fn wait_reason(self)");
    assert!(wait_reason.contains("self.ticket.wait_completed().await"));
    assert!(wait_reason.contains(".selected_result"));
    assert!(wait_reason.contains(".take()"));
    assert!(
        wait_reason
            .contains("a selected startup failure publishes its exact reason before completion")
    );
    let await_async = item_body(&host, "async fn await_async_owned_init<S, Fut>(");
    let result = await_async
        .find("let result = tokio::select!")
        .expect("async initialization produces one owned result");
    let cancelled = await_async[result..]
        .find("if init_cancelled(&cancel_rx)")
        .map(|offset| result + offset)
        .expect("post-result cancellation check");
    let recover = await_async[cancelled..]
        .find("if let Ok(Err(reason)) = result")
        .map(|offset| cancelled + offset)
        .expect("cancelled failure recovers its exact carrier");
    let retire = await_async[recover..]
        .find("reason.retire()")
        .map(|offset| recover + offset)
        .expect("cancelled failure retires under containment");
    let return_none = await_async[retire..]
        .find("return None")
        .map(|offset| retire + offset)
        .expect("cancellation settles after source retirement");
    assert!(result < cancelled && cancelled < recover && recover < retire && retire < return_none);
    assert!(
        host_op.contains("fn selected_native_exit_retirement_contains_a_typed_destructor_panic()")
    );

    let default_cfg = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
    assert!(host.contains(&format!(
        "{default_cfg}\nimpl InitFailureReason for OffHeapTerm"
    )));
    assert!(host.contains(
        "#[cfg(all(feature = \"beam\", not(feature = \"term-heap-kernel-migration\")))]\npub(crate) fn spawn_gen_server_with_owned_init_driver"
    ));
    assert!(typed.contains(
        "#[cfg(all(feature = \"beam\", not(feature = \"term-heap-kernel-migration\")))]\npub fn spawn_registered_typed_gen_server"
    ));

    let map_spawn = item_body(&node, "pub(crate) fn map_spawn_error(");
    let raw = map_spawn
        .find("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    return match error.downcast::<GenServerError")
        .expect("raw GenServerError mapping is default-only");
    let selected = map_spawn[raw..]
        .find("#[cfg(feature = \"term-heap-kernel-migration\")]\n    SpawnError::Other { source: error }")
        .map(|offset| raw + offset)
        .expect("selected mapping retains only typed prior arms");
    assert!(raw < selected);
}

#[test]
fn legacy_gen_server_decoders_are_default_only() {
    let host = source("crates/dreamvm-host-runtime/src/gen_server_host.rs");
    let typed = source("crates/dreamvm-host-runtime/src/typed_gen_server.rs");
    let default_cfg = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
    let selected_cfg = "#[cfg(feature = \"term-heap-kernel-migration\")]";

    for declaration in [
        "fn serve_one_facade<G: RawGenServer>(",
        "fn decode_facade_call(",
    ] {
        assert!(
            host.contains(&format!("{default_cfg}\n{declaration}")),
            "legacy raw decoder item lost its default-only boundary: {declaration}",
        );
    }
    for declaration in [
        "enum TypedInbound {",
        "fn classify_typed(term: DreamTerm) -> TypedInbound {",
        "fn serve_typed<T: TypedGenServer>(",
    ] {
        assert!(
            typed.contains(&format!("{default_cfg}\n{declaration}")),
            "legacy typed decoder item lost its default-only boundary: {declaration}",
        );
    }

    let raw_driver = item_body(
        &host,
        "impl<G: RawGenServer> HostedDriver for FacadeDriver<G>",
    );
    assert!(raw_driver.contains(&format!("{default_cfg}\n    fn serve_one(")));
    assert!(raw_driver.contains(&format!("{selected_cfg}\n    fn serve_one_owned(")));
    assert!(item_body(raw_driver, "fn serve_one(").contains("serve_one_facade::<G>("));
    assert!(item_body(raw_driver, "fn serve_one_owned(").contains("serve_one_facade_owned::<G>("));

    let typed_driver = item_body(
        &typed,
        "impl<T: TypedGenServer> HostedDriver for TypedDriver<T>",
    );
    assert!(typed_driver.contains(&format!("{default_cfg}\n    fn serve_one(")));
    assert!(typed_driver.contains(&format!("{selected_cfg}\n    fn serve_one_owned(")));
    assert!(item_body(typed_driver, "fn serve_one(").contains("serve_typed::<T>("));
    assert!(item_body(typed_driver, "fn serve_one_owned(").contains("serve_typed_owned::<T>("));

    let default_raw = item_body(&host, "fn serve_one_facade<G: RawGenServer>(");
    assert!(default_raw.contains("decode_facade_call(&dream_term)"));
    assert_eq!(host.matches("decode_facade_call(").count(), 2);

    let selected_raw = item_body(&host, "fn serve_one_facade_owned<G: RawGenServer>(");
    let selected_typed = item_body(&typed, "async fn serve_typed_owned<T: TypedGenServer>(");
    for selected in [selected_raw, selected_typed] {
        for delivery in ["Call {", "Cast(", "Info(", "System {", "Timeout {"] {
            assert!(
                selected.contains(delivery),
                "selected driver lost the {delivery} delivery arm",
            );
        }
        for forbidden in [
            "decode_facade_call",
            "classify_typed",
            "TypedInbound",
            "TermRef",
            "reply_to_from_wire",
        ] {
            assert!(
                !selected.contains(forbidden),
                "selected driver regained legacy decoder authority: {forbidden}",
            );
        }
    }
    assert!(host.contains(&format!(
        "{selected_cfg}\nfn serve_one_facade_owned<G: RawGenServer>("
    )));
    assert!(typed.contains(&format!(
        "{selected_cfg}\nasync fn serve_typed_owned<T: TypedGenServer>("
    )));
}

#[test]
fn registered_typed_helpers_are_default_only_but_ordinary_spawn_stays_selected_live() {
    let runtime = source("crates/dreamvm-host-runtime/src/lib.rs");
    let typed = source("crates/dreamvm-host-runtime/src/typed_gen_server.rs");
    let default_beam_cfg =
        "#[cfg(all(feature = \"beam\", not(feature = \"term-heap-kernel-migration\")))]";

    assert!(runtime.contains(&format!("{default_beam_cfg}\nmod native_spawn_host;")));
    assert!(runtime.contains(&format!(
        "{default_beam_cfg}\npub use native_spawn_host::{{"
    )));
    assert!(runtime.contains(&format!(
        "#[doc(hidden)]\n{default_beam_cfg}\npub use typed_gen_server::{{seat_registered_typed_gen_server, spawn_registered_typed_gen_server}};"
    )));

    for helper in [
        "pub fn spawn_registered_typed_gen_server<T, I, E, F>(",
        "pub fn seat_registered_typed_gen_server<T, I, E, F>(",
    ] {
        assert!(typed.contains(&format!("#[doc(hidden)]\n{default_beam_cfg}\n{helper}")));
    }

    assert!(runtime.contains("#[doc(hidden)]\npub use typed_gen_server::spawn_typed_gen_server;"));
    assert!(!runtime.contains(&format!(
        "{default_beam_cfg}\npub use typed_gen_server::spawn_typed_gen_server;"
    )));
    assert!(typed.contains("pub fn spawn_typed_gen_server<T: TypedGenServer>("));
}

#[test]
fn selected_typed_decode_finishes_before_the_host_future_can_yield() {
    let host = source("crates/dreamvm-host-runtime/src/gen_server_host.rs");
    let typed = source("crates/dreamvm-host-runtime/src/typed_gen_server.rs");
    let default_cfg = "#[cfg(not(feature = \"term-heap-kernel-migration\"))]";
    let selected_cfg = "#[cfg(feature = \"term-heap-kernel-migration\")]";

    assert!(typed.contains(&format!(
        "{default_cfg}\nimpl Decode for NoMessage {{\n    fn decode(term: TermRef<'_>)"
    )));
    let selected_no_message = item_body(
        &typed[typed
            .find(&format!("{selected_cfg}\nimpl Decode for NoMessage"))
            .expect("selected NoMessage decoder")..],
        "impl Decode for NoMessage",
    );
    assert!(selected_no_message.contains("type State = core::convert::Infallible;"));
    assert!(selected_no_message.contains("document.kind_name(node)"));
    assert!(selected_no_message.contains("match *state {}"));
    for forbidden in ["TermRef", "fn decode("] {
        assert!(
            !selected_no_message.contains(forbidden),
            "selected NoMessage regained {forbidden}"
        );
    }

    let decode = item_body(&typed, "fn decode_selected_owned<T: Decode>(");
    for forbidden in ["async fn", ".await", "tokio::task::yield_now"] {
        assert!(
            !decode.contains(forbidden),
            "selected typed decode retained an async scratch seam: {forbidden}"
        );
    }
    let pending = decode
        .find("OwnedDecodeProgress::Pending")
        .expect("pending decode arm");
    let cursor = decode
        .find("OwnedDecodeCapacityRequest::CursorWork(required)")
        .expect("cursor-capacity arm");
    let retain_pending = decode[pending..cursor]
        .find("session = pending;")
        .map(|offset| pending + offset)
        .expect("pending progress retains the exact session");
    let reserve = decode[cursor..]
        .find("pending.reserve_cursor_capacity(required)")
        .map(|offset| cursor + offset)
        .expect("exact cursor reserve");
    let recover = decode[reserve..]
        .find("return Err(failure.session.into_source())")
        .map(|offset| reserve + offset)
        .expect("cursor reserve recovers the exact source");
    let retained_capacity = decode[recover..]
        .find("OwnedDecodeProgress::NeedCapacity")
        .map(|offset| recover + offset)
        .expect("document or typed-output capacity arm");
    let retain = decode[retained_capacity..]
        .find("session = pending;")
        .map(|offset| retained_capacity + offset)
        .expect("capacity retry retains the exact session");
    let yield_now = decode[retain..]
        .find("std::thread::yield_now()")
        .map(|offset| retain + offset)
        .expect("host-capacity retry yields its OS thread");
    let ready = decode[yield_now..]
        .find("OwnedDecodeProgress::Ready { source, value, .. }")
        .map(|offset| yield_now + offset)
        .expect("ready decode returns the exact source");
    let failed = decode[ready..]
        .find("OwnedDecodeProgress::Failed { source, .. }")
        .map(|offset| ready + offset)
        .expect("failed decode returns the exact source");
    assert!(pending < retain_pending && retain_pending < cursor);
    assert!(cursor < reserve && reserve < recover);
    assert!(recover < retained_capacity && retained_capacity < retain && retain < yield_now);
    assert!(yield_now < ready && ready < failed);
    let production = &typed[..typed
        .find("#[cfg(all(test, feature = \"term-heap-kernel-migration\"))]")
        .expect("selected typed decode unit evidence")];
    assert_eq!(production.matches("decode_selected_owned::<").count(), 4);
    assert!(!typed.contains("decode_selected_owned::<R>(request).await"));
    assert!(!typed.contains("decode_selected_owned::<Head>(request).await"));
    assert!(!typed.contains("decode_selected_owned::<T::Cast>(message).await"));
    assert!(!typed.contains("decode_selected_owned::<T::Info>(message).await"));
    assert!(!typed.contains("Decode>::State: Send"));

    for marker in [
        "impl<S, R> CallSet<S> for R",
        "impl<S, Head, Tail> CallSet<S> for CallCons<Head, Tail>",
    ] {
        let implementation = item_body(&typed, marker);
        let dispatch = item_body(implementation, "fn dispatch_owned(");
        let decode = dispatch
            .find("decode_selected_owned::<")
            .expect("call-set decode");
        let callback = dispatch[decode..]
            .find("handle_call(&mut state, request")
            .map(|offset| decode + offset)
            .expect("typed callback");
        let retire = dispatch[callback..]
            .find("drop(source)")
            .map(|offset| callback + offset)
            .expect("matched source retirement");
        let finish = dispatch[retire..]
            .find("dispatch_call_reply")
            .map(|offset| retire + offset)
            .expect("callback action settlement");
        assert!(decode < callback && callback < retire && retire < finish);
    }
    let single = item_body(&typed, "impl<S, R> CallSet<S> for R");
    let single_dispatch = item_body(single, "fn dispatch_owned(");
    let single_mismatch = item_body(single_dispatch, "Err(request) =>");
    assert!(single_mismatch.contains(
        "return TypedCallDispatch::Unmatched {\n                        state,\n                        reply: reply_context,\n                        request,\n                    };"
    ));
    let cons = item_body(
        &typed,
        "impl<S, Head, Tail> CallSet<S> for CallCons<Head, Tail>",
    );
    let cons_dispatch = item_body(cons, "fn dispatch_owned(");
    let cons_mismatch = item_body(cons_dispatch, "Err(request) =>");
    assert!(
        cons_mismatch.contains("return Tail::dispatch_owned(state, request, reply_context).await;")
    );
    for mismatch in [single_mismatch, cons_mismatch] {
        for forbidden in [
            "request.clone()",
            "drop(request)",
            "OwnedTerm::",
            "decode_selected_owned",
        ] {
            assert!(
                !mismatch.contains(forbidden),
                "selected mismatch branch rebuilt or discarded its exact request: {forbidden}"
            );
        }
    }
    let selected_serve = item_body(&typed, "async fn serve_typed_owned<T: TypedGenServer>(");
    let cast = &selected_serve[selected_serve
        .find("OpenGenServerDelivery::Cast(message)")
        .expect("selected cast arm")
        ..selected_serve
            .find("OpenGenServerDelivery::Info(message)")
            .expect("selected info arm")];
    let info = &selected_serve[selected_serve
        .find("OpenGenServerDelivery::Info(message)")
        .expect("selected info arm")
        ..selected_serve
            .find("OpenGenServerDelivery::System")
            .expect("selected system arm")];
    for (channel, arm) in [("cast", cast), ("info", info)] {
        let decode = arm
            .find("decode_selected_owned::<")
            .unwrap_or_else(|| panic!("selected {channel} decode"));
        let callback = arm[decode..]
            .find(&format!("handle_{channel}"))
            .map(|offset| decode + offset)
            .unwrap_or_else(|| panic!("selected {channel} callback"));
        let retire = arm[callback..]
            .find("drop(source)")
            .map(|offset| callback + offset)
            .unwrap_or_else(|| panic!("selected {channel} source retirement"));
        assert!(decode < callback && callback < retire);
    }

    let hosted = item_body(&host, "pub(crate) trait HostedDriver");
    assert!(hosted.contains("fn serve_one_owned(\n        tx: &mut DreamSubstrateTx,"));
    assert!(hosted.contains(") -> impl Future<Output = Served<Self::State>> + Send;"));
    for implementation in [
        item_body(
            &host,
            "impl<G: RawGenServer> HostedDriver for FacadeDriver<G>",
        ),
        item_body(
            &typed,
            "impl<T: TypedGenServer> HostedDriver for TypedDriver<T>",
        ),
    ] {
        let method = item_body(implementation, "fn serve_one_owned(");
        assert!(method.contains("-> impl Future<Output = Served<Self::State>> + Send"));
        assert!(method.contains("async move"));
    }

    for marker in [
        "async fn drive<D: HostedDriver>(",
        "async fn drive_hibernating<D: HostedHibernateDriver>(",
    ] {
        let drive = item_body(&host, marker);
        let settle = drive
            .find("dream_term.into_inner()")
            .expect("pending-message accounting settles once");
        let classify = drive[settle..]
            .find("classify_owned_gen_server_message")
            .map(|offset| settle + offset)
            .expect("selected envelope classification");
        let intercept = drive[classify..]
            .find("timer.intercept_owned")
            .map(|offset| classify + offset)
            .expect("timeout interception");
        let serve = drive[intercept..]
            .find("D::serve_one_owned")
            .map(|offset| intercept + offset)
            .expect("typed callback settlement");
        let await_serve = drive[serve..]
            .find(".await")
            .map(|offset| serve + offset)
            .expect("hosted driver future is awaited");
        let outcome = drive[await_serve..]
            .find("Served::Continue")
            .map(|offset| await_serve + offset)
            .expect("hosted driver outcome is consumed after await");
        assert!(settle < classify && classify < intercept && intercept < serve);
        assert!(serve < await_serve && await_serve < outcome);
    }
    let hibernating = item_body(
        &host,
        "async fn drive_hibernating<D: HostedHibernateDriver>(",
    );
    assert!(hibernating.contains(
        "Served::Hibernate(nxt) => {\n                            state = nxt;\n                            hibernate_now = true;"
    ));
}

#[test]
fn selected_typed_bad_call_builds_the_exact_reason_before_terminate() {
    let typed = source("crates/dreamvm-host-runtime/src/typed_gen_server.rs");
    let runtime = source("crates/dreamvm-host-runtime/src/lib.rs");

    let foreign = item_body(
        &typed,
        "fn handle_foreign_call(\n        &mut self,\n        request: OwnedTerm",
    );
    assert!(foreign.contains("TypedCallReply::DefaultBadCall { request }"));
    for forbidden in ["DreamTerm", "into_raw", "encode_owned"] {
        assert!(
            !foreign.contains(forbidden),
            "selected foreign-call fallback rebuilt the request: {forbidden}"
        );
    }

    let serve = item_body(&typed, "async fn serve_typed_owned<T: TypedGenServer>(");
    assert!(serve.contains("OpenGenServerDelivery::Call { msg, from }"));
    assert!(serve.contains("T::Calls::dispatch_owned("));
    assert!(serve.contains("OpenGenServerDelivery::Cast(message)"));
    assert!(serve.contains("OpenGenServerDelivery::Info(message)"));
    assert!(serve.contains("OpenGenServerDelivery::System"));
    assert!(serve.contains("OpenGenServerDelivery::Timeout"));

    let apply = item_body(&typed, "async fn apply_call_dispatch<T: TypedGenServer>(");
    let bad_call = &apply[apply
        .find("TypedCallDispatch::DefaultBadCall { state, request }")
        .expect("selected bad-call dispatch")..];
    let begin = bad_call
        .find("begin_hosted_exit_typed(pid.to_erly(), (Atom::known(\"bad_call\"), request))")
        .expect("scheduler-built bad-call reason");
    let terminate = bad_call
        .find("state.terminate(reason, &mut context)")
        .expect("typed terminate callback");
    let complete = bad_call
        .find("ready.complete()")
        .expect("owned completion guard");
    let replay = bad_call
        .find("std::panic::resume_unwind(payload)")
        .expect("termination panic replay");
    assert!(begin < terminate && terminate < complete && complete < replay);

    let failure = item_body(bad_call, "Err(_) =>");
    let construct = failure
        .find("SelectedNativeExitSource::system_limit()")
        .expect("bad-call build failure selects a loud bounded terminal");
    let recover = failure[construct..]
        .find("if let Err(source)")
        .map(|offset| construct + offset)
        .expect("bad-call fallback recovers an unpublished source");
    let publish = failure[recover..]
        .find(".send_selected_native_exit_source(pid.clone(), source)")
        .map(|offset| recover + offset)
        .expect("bad-call fallback uses the exact resident terminal lane");
    let retire = failure[publish..]
        .find("crate::retire_selected_native_exit_source(source)")
        .map(|offset| publish + offset)
        .expect("a refused fallback source is retired with containment");
    let state_drop = failure[retire..]
        .find("drop(state)")
        .map(|offset| retire + offset)
        .expect("service state retires after the first terminal is submitted");
    let stopped = failure[state_drop..]
        .find("return Served::Stopped")
        .map(|offset| state_drop + offset)
        .expect("failed bad-call construction stops the host task");
    assert!(construct < recover && recover < publish && publish < retire);
    assert!(retire < state_drop && state_drop < stopped);
    assert_eq!(
        failure
            .matches("SelectedNativeExitSource::system_limit()")
            .count(),
        1
    );
    assert_eq!(
        failure
            .matches("send_selected_native_exit_source(pid.clone(), source)")
            .count(),
        1
    );
    for forbidden in [
        "tx.terminate_local",
        "state.terminate",
        "ready.complete",
        "begin_hosted_exit_typed",
        "SelectedHostedExitSource",
        "DreamTerm",
        "OffHeapTerm",
        "encode_owned_to_term",
        "request.clone()",
        "source.clone()",
    ] {
        assert!(
            !failure.contains(forbidden),
            "selected bad-call failure retained {forbidden}"
        );
    }

    let terminal_lane = item_body(&runtime, "pub(crate) fn send_selected_native_exit_source(");
    assert!(terminal_lane.contains(
        "Self::Trusted(sender) => sender.send_selected_native_exit_source(subject, source)"
    ));
    assert!(terminal_lane.contains("Self::Resident(effects) if effects.pid() == &subject"));
    assert!(terminal_lane.contains("effects.send_selected_native_exit_source(source)"));
    assert!(terminal_lane.contains("Self::Resident(_) => Err(source)"));
    for forbidden in [
        "source.clone()",
        "drop(source)",
        "retire_selected_native_exit_source",
    ] {
        assert!(
            !terminal_lane.contains(forbidden),
            "selected terminal lane consumed exact refusal authority: {forbidden}"
        );
    }

    let contained_retirement = item_body(&runtime, "fn retire_selected_native_exit_source(");
    assert!(contained_retirement.contains("source.retire_with_incident()"));
    assert!(contained_retirement.contains("std::panic::catch_unwind"));
    assert!(contained_retirement.contains("std::mem::forget(replacement)"));

    let default_apply = item_body(
        &typed,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nfn apply_call_dispatch",
    );
    for forbidden in [
        "SelectedNativeExitSource",
        "send_selected_native_exit_source",
        "retire_selected_native_exit_source",
    ] {
        assert!(
            !default_apply.contains(forbidden),
            "default bad-call path gained selected authority: {forbidden}"
        );
    }

    let selected_stop = &apply[apply
        .find("TypedCallDispatch::Stop")
        .expect("selected typed stop")..];
    let terminate = selected_stop
        .find("state.terminate(reason, &mut context)")
        .expect("typed stop terminate");
    let complete = selected_stop
        .find("tx.complete_hosted_exit_owned(pid.to_erly())")
        .expect("typed stop completion");
    let replay = selected_stop
        .find("std::panic::resume_unwind(payload)")
        .expect("typed stop panic replay");
    assert!(terminate < complete && complete < replay);
}

#[test]
fn scheduler_acknowledges_only_a_parked_owner_exit_and_fences_completion() {
    let substrate = source("crates/dreamvm-node-substrate/src/lib.rs");
    let attachments = source("crates/dreamvm-sched/src/host_attachment.rs");
    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");

    let begin = item_body(&substrate, "pub async fn begin_hosted_exit_typed<T>(");
    assert!(begin.contains("SelectedHostedExitSource::from_typed(reason)"));
    assert!(begin.contains("SelectedHostedExitAck::channel()"));
    assert!(begin.contains("send_hosted_exit_source(pid.clone(), source, Some(ack))"));
    assert!(begin.contains("SelectedHostedExitBuildOutcome::Ready(reason)"));
    assert!(begin.contains("SelectedHostedExitReady"));
    assert!(begin.contains("SelectedHostedExitBuildOutcome::Rejected"));

    let terminal = item_body(&substrate, "impl Drop for SelectedHostedExitReady");
    assert!(terminal.contains("self.publish_completion()"));
    let publish = item_body(&substrate, "fn publish_completion(&mut self)");
    assert!(publish.contains("HostOp::CompleteHostedExitOwned"));
    assert!(publish.contains("self.lane.take()"));

    let pending = item_body(&attachments, "pub(crate) struct PendingSelectedHostedExit");
    assert!(pending.contains("state: Option<PendingSelectedHostedExitState>"));
    assert!(pending.contains("ack: Option<dreamvm_node_substrate::SelectedHostedExitAck>"));
    let pending_drop = item_body(&attachments, "impl Drop for PendingSelectedHostedExit");
    assert!(pending_drop.contains("SelectedHostedExitBuildOutcome::Rejected"));
    assert!(pending_drop.contains("catch_unwind"));

    let cutoff = item_body(
        &attachments,
        "pub(crate) fn selected_operation_pending(&self)",
    );
    assert!(cutoff.contains("entry.pending_send.is_some()"));
    assert!(cutoff.contains("entry.pending_hosted_exit.is_some()"));

    let drive = item_body(&kernel, "pub(crate) fn drive_rust_host_selected_exit(");
    let closed = drive
        .find("SelectedHostedExitAck::is_closed")
        .expect("abandoned pre-build acknowledgement check");
    let state = drive
        .find("let next = match state")
        .expect("hosted-exit state drive");
    assert!(
        closed < state,
        "abandonment is checked before lifecycle mutation"
    );
    assert!(drive.contains("PendingSelectedHostedExitState::Source"));
    assert!(drive.contains("PendingSelectedHostedExitState::Build"));
    assert!(drive.contains("PendingSelectedHostedExitState::Owned"));
    assert!(drive.contains("PendingSelectedHostedExitState::Waiting"));
    assert!(drive.contains("restore_selected_hosted_exit(&pid, directory, key, waiting)"));
    let restore = drive
        .find("restore_selected_hosted_exit(&pid, directory, key, waiting)")
        .expect("restore rootless waiting cutoff");
    let select = drive
        .find("select_owned_replacement_host_exit(&pid, reason)")
        .expect("admit exact owner-exit transaction");
    let ready = drive
        .find("SelectedHostedExitBuildOutcome::Ready")
        .expect("acknowledge callback reason");
    assert!(restore < select && select < ready);

    let release = item_body(
        &attachments,
        "pub(crate) fn complete_selected_hosted_exit_preparation(&mut self, pid: &Pid)",
    );
    assert!(release.contains("matches!(state, PendingSelectedHostedExitState::Waiting)"));
    assert!(release.contains("drop(ack)"));

    let due = item_body(&kernel, "pub(crate) fn drive_due_pending_owner_exit(");
    let abandoned = due
        .find("selected_hosted_exit_callback_abandoned(&due_pid)")
        .expect("post-install callback abandonment observation");
    let commit = due[abandoned..]
        .find("claim.commit_deferred()")
        .map(|offset| abandoned + offset)
        .expect("the complete owner-exit preparation commits once");
    let complete = due[commit..]
        .find("select_hosted_exit_owned_completion(&due_pid)")
        .map(|offset| commit + offset)
        .expect("an abandoned callback advances the sole terminal");
    assert!(abandoned < commit && commit < complete);

    let completion = item_body(&substrate, "pub fn complete_hosted_exit_owned(");
    assert!(completion.contains("HostOp::CompleteHostedExitOwned { pid }"));
    let apply = item_body(&kernel, "fn apply_host_op(&mut self, op: HostOp)");
    let completion = &apply[apply
        .find("HostOp::CompleteHostedExitOwned { pid }")
        .expect("owned completion HostOp")..];
    assert!(completion.contains("select_hosted_exit_owned_completion(&pid)"));
    assert!(completion.contains("finish_prepared_selected_resident_terminal(prepared)"));
}
