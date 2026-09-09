//! Source guards for the root Rust-host admission boundary.

use std::fs;
use std::path::{Path, PathBuf};

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-host-runtime must remain under <workspace>/crates")
        .to_path_buf()
}

fn rust_sources(root: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(root)
        .unwrap_or_else(|error| panic!("failed to list {}: {error}", root.display()))
    {
        let path = entry.expect("source directory entry").path();
        if path.is_dir() {
            rust_sources(&path, files);
        } else if path.extension().and_then(|extension| extension.to_str()) == Some("rs") {
            files.push(path);
        }
    }
}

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
fn every_root_installer_uses_the_single_typed_admission() {
    let root = workspace_root().join("crates/dreamvm-host-runtime/src");
    let installers = [
        ("code_host.rs", "pub fn install_code_host"),
        ("erpc_host.rs", "pub fn install_erpc_host"),
        ("file_host.rs", "pub fn install_file_server_2"),
        ("gen_server_host.rs", "fn prepare_gen_server"),
        ("global_host.rs", "pub fn install_global_host"),
        ("io_host.rs", "pub fn install_io_host"),
        (
            "net_kernel_host.rs",
            "pub fn install_net_kernel_host_with_lifecycle",
        ),
    ];

    for (path, marker) in installers {
        let source = read(root.join(path));
        let installer = rust_item(&source, marker);
        assert!(
            installer.contains("admit_root_rust_host("),
            "{marker} bypasses typed root-host admission"
        );
        for forbidden in [
            "spawn_rust_process",
            "install_rust_host",
            "process_table(",
            "process_table_mut(",
            ".flags.trap_exit",
        ] {
            assert!(
                !installer.contains(forbidden),
                "{marker} regained raw resident authority: {forbidden}"
            );
        }
        if path != "gen_server_host.rs" {
            assert!(
                installer.contains("finish_root_host_start("),
                "{marker} bypasses exact failed-start rollback"
            );
        }
    }
}

#[test]
fn selected_erpc_mailbox_discard_uses_the_live_owned_drive() {
    let root = workspace_root();
    let erpc = read(root.join("crates/dreamvm-host-runtime/src/erpc_host.rs"));
    let implementation = rust_item(
        &erpc,
        "impl dreamvm_rust_process::RustProcess for SupervisedErpcHost",
    );
    assert!(
        implementation.contains(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn handle_message("
        )
    );
    assert!(implementation.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn handle_message_owned("
    ));
    assert!(implementation.contains("_msg: dreamvm_term::OwnedTerm"));
    assert!(implementation.contains(") -> Vec<dreamvm_term::OwnedTerm>"));

    let trait_source = read(root.join("crates/dreamvm-rust-process/src/trait_def.rs"));
    let trait_definition = rust_item(&trait_source, "pub trait RustProcess");
    assert!(
        trait_definition.contains(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn handle_message("
        )
    );
    assert!(trait_definition.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    #[doc(hidden)]\n    fn handle_message_owned("
    ));

    let host_source = read(root.join("crates/dreamvm-rust-process/src/host.rs"));
    let selected_drive = rust_item(&host_source, "fn drive_selected_with_residents(");
    assert_eq!(
        selected_drive
            .matches("impl_ref.handle_message_owned(message)")
            .count(),
        2,
        "both retained and freshly removed selected messages use the owned callback"
    );
    assert!(!selected_drive.contains("impl_ref.handle_message(msg)"));
}

#[test]
fn selected_code_host_mailbox_moves_one_owned_source_to_the_reply_terminal() {
    let root = workspace_root();
    let code = read(root.join("crates/dreamvm-host-runtime/src/code_host.rs"));
    let host = rust_item(
        &code,
        "impl dreamvm_rust_process::RustProcess for SupervisedCodeHost",
    );
    assert!(
        host.contains(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn handle_message("
        )
    );
    assert!(host.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn handle_message_owned("
    ));

    let selected_callback = rust_item(host, "fn handle_message_owned(");
    assert!(selected_callback.contains("self.pending.track(msg)"));
    for forbidden in ["OffHeapTerm", "detach(", "DreamTerm", "dream_to_etf"] {
        assert!(
            !selected_callback.contains(forbidden),
            "selected code host callback retained raw authority: {forbidden}"
        );
    }

    let drive = rust_item(&code, "async fn drive(");
    assert!(drive.contains("PendingMessage<OwnedTerm>"));
    assert!(drive.contains("let dream_term = dream_term.into_inner();"));
    assert!(drive.contains("let Ok(etf_term) = owned_to_etf(dream_term)"));
    let conversion = drive
        .find("owned_to_etf(dream_term)")
        .expect("owned conversion");
    let decode = drive
        .find("GenCallEnvelope::try_from_term(&etf_term)")
        .expect("gen-call decode");
    let terminal = drive
        .find("host.handle_event(&mut tx, event)")
        .expect("code-host terminal");
    assert!(conversion < decode && decode < terminal);

    let host_source = read(root.join("crates/dreamvm-rust-process/src/host.rs"));
    let selected_drive = rust_item(&host_source, "fn drive_selected_with_residents(");
    assert_eq!(
        selected_drive
            .matches("impl_ref.handle_message_owned(message)")
            .count(),
        2,
        "retained and freshly removed messages must use the owned callback"
    );
}

#[test]
fn selected_io_host_mailbox_moves_one_owned_source_to_the_io_reply_terminal() {
    let root = workspace_root();
    let io = read(root.join("crates/dreamvm-host-runtime/src/io_host.rs"));
    let host = rust_item(
        &io,
        "impl dreamvm_rust_process::RustProcess for SupervisedIoHost",
    );
    assert!(
        host.contains(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn handle_message("
        )
    );
    assert!(host.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn handle_message_owned("
    ));

    let selected_callback = rust_item(host, "fn handle_message_owned(");
    assert!(selected_callback.contains("let _ = self.inbound_tx.send(self.pending.track(msg));"));
    for forbidden in ["OffHeapTerm", "detach(", "DreamTerm", "dream_to_etf"] {
        assert!(
            !selected_callback.contains(forbidden),
            "selected IO host callback retained raw authority: {forbidden}"
        );
    }

    let drive = rust_item(&io, "async fn drive(");
    assert!(drive.contains("PendingMessage<OwnedTerm>"));
    assert!(drive.contains("while let Some(dream_term) = inbound_rx.recv().await"));
    assert!(drive.contains("let dream_term = dream_term.into_inner();"));
    assert!(drive.contains("let Ok(etf_term) = owned_to_etf(dream_term)"));
    let conversion = drive
        .find("owned_to_etf(dream_term)")
        .expect("owned conversion");
    let terminal = drive
        .find("host.handle_event(&mut tx, SubstrateEvent::Message(etf_term))")
        .expect("IO host terminal");
    assert!(conversion < terminal);

    let drop = rust_item(&io, "impl Drop for SupervisedIoHost");
    assert!(drop.contains("Dropping `inbound_tx` is the signal"));

    let host_source = read(root.join("crates/dreamvm-rust-process/src/host.rs"));
    let selected_drive = rust_item(&host_source, "fn drive_selected_with_residents(");
    assert_eq!(
        selected_drive
            .matches("impl_ref.handle_message_owned(message)")
            .count(),
        2,
        "retained and freshly removed messages must use the owned callback"
    );
}

#[test]
fn selected_global_host_mailbox_consumes_calls_and_monitor_downs() {
    let root = workspace_root();
    let global = read(root.join("crates/dreamvm-host-runtime/src/global_host.rs"));
    let host = rust_item(
        &global,
        "impl dreamvm_rust_process::RustProcess for SupervisedGlobalHost",
    );
    assert!(
        host.contains(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn handle_message("
        )
    );
    assert!(host.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn handle_message_owned("
    ));

    let selected_callback = rust_item(host, "fn handle_message_owned(");
    assert!(selected_callback.contains("let _ = self.inbound_tx.send(self.pending.track(msg));"));
    for forbidden in ["OffHeapTerm", "detach(", "DreamTerm", "dream_to_etf"] {
        assert!(
            !selected_callback.contains(forbidden),
            "selected global host callback retained raw authority: {forbidden}"
        );
    }

    let drive = rust_item(&global, "async fn drive(");
    assert!(drive.contains("PendingMessage<OwnedTerm>"));
    assert!(drive.contains("let dream_term = dream_term.into_inner();"));
    assert!(drive.contains("let Ok(etf_term) = owned_to_etf(dream_term)"));
    assert!(drive.contains("GenCallEnvelope::try_from_term(&etf_term)"));
    assert!(drive.contains("decode_monitor_down(&etf_term)"));
    assert!(drive.contains("host.handle_event(event);"));
    assert!(drive.contains("tx.reply_gen_call(&envelope, reply)"));

    let installer = rust_item(&global, "pub fn install_global_host");
    assert!(installer.contains("query_tx: Some(sched.substrate_query_sender())"));
    assert!(
        global.contains(
            "#[cfg(all(test, not(feature = \"term-heap-kernel-migration\")))]\nmod tests"
        )
    );

    let host_source = read(root.join("crates/dreamvm-rust-process/src/host.rs"));
    let selected_drive = rust_item(&host_source, "fn drive_selected_with_residents(");
    assert_eq!(
        selected_drive
            .matches("impl_ref.handle_message_owned(message)")
            .count(),
        2,
        "retained and freshly removed messages must use the owned callback"
    );
}

#[test]
fn selected_net_kernel_host_consumes_owned_calls_and_node_events() {
    let root = workspace_root();
    let net_kernel = read(root.join("crates/dreamvm-host-runtime/src/net_kernel_host.rs"));
    let host = rust_item(
        &net_kernel,
        "impl dreamvm_rust_process::RustProcess for SupervisedNetKernelHost",
    );
    assert!(
        host.contains(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn handle_message("
        )
    );
    assert!(host.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn handle_message_owned("
    ));

    let selected_callback = rust_item(host, "fn handle_message_owned(");
    assert!(selected_callback.contains("self.pending.track(msg)"));
    for forbidden in ["OffHeapTerm", "detach(", "DreamTerm", "dream_to_etf"] {
        assert!(
            !selected_callback.contains(forbidden),
            "selected net_kernel callback retained raw authority: {forbidden}"
        );
    }

    let drive = rust_item(&net_kernel, "async fn drive(");
    assert!(drive.contains("PendingMessage<OwnedTerm>"));
    assert!(drive.contains("() = lifecycle.cancelled() => break"));
    assert!(drive.contains("let dream_term = dream_term.into_inner();"));
    assert!(drive.contains("let Ok(etf_term) = owned_to_etf(dream_term)"));
    let conversion = drive
        .find("owned_to_etf(dream_term)")
        .expect("owned conversion");
    let node_event = drive
        .find("node_event_of(&etf_term)")
        .expect("node-event terminal");
    let call = drive
        .find("GenCallEnvelope::try_from_term(&etf_term)")
        .expect("gen-call decode");
    let reply = drive
        .find("tx.reply_gen_call(&envelope, reply)")
        .expect("synchronous reply terminal");
    assert!(conversion < node_event && node_event < call && call < reply);
    for required in [
        "let reply_to = Some(envelope.clone());",
        "spawn_connect_reply(",
        "spawn_net_ticktime_reply(",
    ] {
        assert!(
            drive.contains(required),
            "missing net_kernel route: {required}"
        );
    }

    let connect = rust_item(&net_kernel, "fn spawn_connect_reply(");
    assert!(connect.contains("() = lifecycle.cancelled() => false"));
    assert!(connect.contains("tx.reply_gen_call("));
    let ticktime = rust_item(&net_kernel, "fn spawn_net_ticktime_reply(");
    assert!(ticktime.contains("() = lifecycle.cancelled() => NetTicktimeReply::Unchanged"));
    assert!(ticktime.contains("tx.reply_gen_call(&reply_to, reply)"));

    let drop = rust_item(&net_kernel, "impl Drop for SupervisedNetKernelHost");
    assert!(drop.contains("Dropping `inbound_tx` is the signal"));

    let installer = rust_item(&net_kernel, "pub fn install_net_kernel_host_with_lifecycle");
    assert!(installer.contains("admit_root_rust_host("));
    assert!(installer.contains("finish_root_host_start("));

    let host_source = read(root.join("crates/dreamvm-rust-process/src/host.rs"));
    let selected_drive = rust_item(&host_source, "fn drive_selected_with_residents(");
    assert_eq!(
        selected_drive
            .matches("impl_ref.handle_message_owned(message)")
            .count(),
        2,
        "retained and freshly removed messages must use the owned callback"
    );
}

#[test]
fn selected_supervisor_consumes_owned_child_exit_signals() {
    let root = workspace_root();
    let supervisor = read(root.join("crates/dreamvm-host-runtime/src/gen_supervisor_host.rs"));
    let host = rust_item(&supervisor, "impl RustProcess for SupervisedSupervisor");
    assert!(
        host.contains(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn handle_message("
        )
    );
    assert!(host.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn handle_message_owned("
    ));

    let selected_callback = rust_item(host, "fn handle_message_owned(");
    assert!(selected_callback.contains("self.pending.track(msg)"));
    for forbidden in ["OffHeapTerm", "detach(", "DreamTerm", "dream_to_etf"] {
        assert!(
            !selected_callback.contains(forbidden),
            "selected supervisor callback retained raw authority: {forbidden}"
        );
    }

    assert!(supervisor.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\ntype SupervisorMailboxTerm = OwnedTerm;"
    ));
    assert_eq!(
        supervisor
            .matches("supervisor_mailbox_to_etf(dream_term)")
            .count(),
        2,
        "child-shutdown and main supervisor waits must share the owned terminal"
    );
    let conversion = rust_item(&supervisor, "fn supervisor_mailbox_to_etf(");
    assert!(conversion.contains("owned_to_etf(term)"));
    assert!(conversion.contains("dream_to_etf(term.as_term())"));

    let terminate = rust_item(&supervisor, "async fn terminate_surviving_children(");
    assert!(terminate.contains("PendingMessage<SupervisorMailboxTerm>"));
    assert!(terminate.contains("WaitInput::Mailbox(term.map(PendingMessage::into_inner))"));
    assert!(terminate.contains("decode_supervisor_event(&etf)"));
    assert!(terminate.contains("MonitorDown"));
    assert!(terminate.contains("WaitInput::Mailbox(None) => return mode"));

    let drive = rust_item(&supervisor, "async fn drive(");
    assert!(drive.contains("PendingMessage<SupervisorMailboxTerm>"));
    assert!(drive.contains("DriveInput::Mailbox(term.map(PendingMessage::into_inner))"));
    assert!(drive.contains("DriveInput::Mailbox(None) => return"));
    assert!(drive.contains("decode_supervisor_event(&etf)"));
    assert!(drive.contains("apply_event_until_blocked("));
    assert!(drive.contains("terminate_surviving_children("));
    assert!(drive.contains("stop_supervisor("));

    let selected_stop = rust_item(
        &supervisor,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\nfn stop_supervisor(",
    );
    for required in [
        "TreeExitMode::Shutdown => SelectedNativeExitSource::stop(Atom::known(\"shutdown\"))",
        "TreeExitMode::Killed => SelectedNativeExitSource::kill()",
    ] {
        assert!(
            selected_stop.contains(required),
            "selected supervisor stop lost {required}"
        );
    }
    assert!(
        selected_stop.contains(concat!(
            "if let Err(source) = host_op_tx.send_selected_native_exit_source(",
            "supervisor_pid.clone(), source)\n",
            "    {\n",
            "        crate::retire_selected_native_exit_source(source);\n",
            "    }"
        )),
        "selected supervisor stop must retire the exact source rejected by its typed ingress"
    );
    for forbidden in [
        "HostOp::TerminateLocal",
        "OwnedTerm",
        "OffHeapTerm",
        "detach(",
    ] {
        assert!(
            !selected_stop.contains(forbidden),
            "selected supervisor stop retained raw authority: {forbidden}"
        );
    }

    let default_stop = rust_item(
        &supervisor,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nfn stop_supervisor(",
    );
    assert!(default_stop.contains("OffHeapTerm::detach(&mode.final_reason())"));
    assert!(default_stop.contains("HostOp::TerminateLocal"));

    let drop = rust_item(&supervisor, "impl Drop for SupervisedSupervisor");
    assert!(drop.contains("Dropping both senders wakes the drive task"));
    let seat = rust_item(&supervisor, "pub(crate) fn seat_supervisor_initializing(");
    assert!(seat.contains("admission.seat_rust_process(supervised, config)"));
    assert!(seat.contains("drive("));

    let node = read(root.join("crates/dreamvm-host-runtime/src/node.rs"));
    let install = rust_item(&node, "pub async fn spawn_supervisor(");
    assert!(install.contains("spec.plan_top_level_with_thread_pool("));
    assert!(install.contains("run_child_plan(plan)"));
    assert!(install.contains("finish_ready_claim()"));

    let host_source = read(root.join("crates/dreamvm-rust-process/src/host.rs"));
    let selected_drive = rust_item(&host_source, "fn drive_selected_with_residents(");
    assert_eq!(
        selected_drive
            .matches("impl_ref.handle_message_owned(message)")
            .count(),
        2,
        "retained and freshly removed messages must use the owned callback"
    );
}

#[test]
fn gen_server_uses_service_surfaces_around_typed_admission() {
    let source = read(workspace_root().join("crates/dreamvm-host-runtime/src/gen_server_host.rs"));
    let prepare = rust_item(&source, "fn prepare_gen_server");
    assert!(prepare.contains("sched.atom_table()"));

    let abort = rust_item(&source, "fn abort_prepared_gen_server");
    assert!(abort.contains("sched.reap_failed_hosted_service_start("));
    assert!(!abort.contains("unregister_name("));
    for item in [prepare, abort] {
        assert!(!item.contains("process_table("));
        assert!(!item.contains("process_table_mut("));
    }
}

#[test]
fn deleted_parallel_installer_cannot_return() {
    let root = workspace_root();
    let beam = read(root.join("crates/dreamvm-sched/src/beam.rs"));
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    for source in [&beam, &kernel] {
        assert!(!source.contains("pub fn install_rust_host"));
    }

    let spawn = read(root.join("crates/dreamvm-rust-process/src/spawn.rs"));
    let low_level = rust_item(&spawn, "pub fn spawn_rust_process");
    let prefix = &spawn[..spawn.find(low_level).expect("spawn item offset")];
    assert!(
        prefix.trim_end().ends_with("#[doc(hidden)]"),
        "the bare-table adapter must remain hidden low-level composition"
    );
}

#[test]
fn retired_pg_wrapper_cannot_return() {
    let root = workspace_root();
    let crates = root.join("crates");
    let mut files = Vec::new();
    for entry in fs::read_dir(&crates).expect("workspace crates directory") {
        let source_root = entry.expect("workspace crate entry").path().join("src");
        if source_root.is_dir() {
            rust_sources(&source_root, &mut files);
        }
    }

    for path in files {
        let source = read(&path);
        for retired in ["SupervisedPgHost", "TrackedPeerMessage"] {
            assert!(
                !source.contains(retired),
                "retired pg mailbox authority returned in {}: {retired}",
                path.display()
            );
        }
    }

    let task = read(root.join("crates/dreamvm-host-runtime/src/task.rs"));
    let scope_process = rust_item(&task, "impl RustProcess for PgScopeProcess");
    assert!(scope_process.contains("fn handle_message_owned(&mut self, msg: OwnedTerm)"));
    assert!(scope_process.contains("message: self.pending.track(msg)"));

    let installer = rust_item(&task, "async fn spawn_scope_process(");
    assert!(installer.contains("admission.seat_rust_process("));
    assert!(installer.contains("PgScopeProcess::new(scope, inbound_tx, runtime_receiver)"));

    let cli = read(root.join("crates/dreamvm-cli/src/daemon_cmd.rs"));
    let install_runtime = rust_item(&cli, "fn install_selected_pg_runtime(");
    assert!(install_runtime.contains("PgHostHandle::spawn_in_domain("));
    assert!(install_runtime.contains("node.attach_pg_host(handle.clone())"));
    assert!(install_runtime.contains("install_selected_pg_service("));
}

#[test]
fn production_source_has_no_raw_root_host_callers() {
    let root = workspace_root();
    let mut files = Vec::new();
    for crate_name in ["dreamvm-host-runtime", "dreamvm-sched"] {
        rust_sources(
            &root.join("crates").join(crate_name).join("src"),
            &mut files,
        );
    }

    for path in files {
        if path.file_name().and_then(|name| name.to_str()) == Some("tests.rs") {
            continue;
        }
        let source = read(&path);
        for (line_number, line) in source.lines().enumerate() {
            let code = line.trim_start();
            if code.starts_with("//") {
                continue;
            }
            for forbidden in ["spawn_rust_process(", "install_rust_host("] {
                assert!(
                    !code.contains(forbidden),
                    "production source regained raw host admission at {}:{}: {forbidden}",
                    path.display(),
                    line_number + 1,
                );
            }
        }
    }
}
