//! Structural laws for selected ETS point, lifecycle, and owner-exit settlement.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-sched remains below <workspace>/crates")
        .to_path_buf()
}

fn source(path: &str) -> String {
    fs::read_to_string(workspace_root().join(path)).expect("guard source must be readable")
}

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body_start..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..=body_start + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

#[test]
fn lookup_and_member_reach_one_rootless_ets_settlement() {
    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let intercept = rust_item(&interp, "fn try_intercept_selected_ets_point(");
    for operation in [
        "(\"lookup\", 2) => (ResidentEtsOperation::Lookup, \"lookup\")",
        "(\"member\", 2) => (ResidentEtsOperation::Member, \"member\")",
    ] {
        assert!(intercept.contains(operation));
    }
    assert!(intercept.contains("begin_ets_settlement"));
    assert!(intercept.contains("InterpError::EtsSettlementRequested"));

    let request = rust_item(&interp, "pub struct ResidentEtsRequest");
    for forbidden in ["ProcessWord", "OwnedTerm", "ResidentEtsTable"] {
        assert!(!request.contains(forbidden), "request retained {forbidden}");
    }
    let driver = rust_item(&interp, "pub fn start_or_resume_ets_settlement(");
    assert!(driver.contains("ResidentEtsAction::ImportCandidate"));
    assert!(driver.contains("ResidentEtsAction::AdvanceLookup"));
    assert!(driver.contains("ResidentEtsAction::Boolean(true)"));
    assert!(driver.contains("ResidentEtsAction::Boolean(false)"));
}

#[test]
fn new_and_delete_table_use_prepublication_resident_transactions() {
    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let intercept = rust_item(&interp, "fn try_intercept_selected_ets_point(");
    for route in [
        "(\"new\", 2) => (ResidentEtsOperation::New, \"new\")",
        "(\"delete\", 1) => (ResidentEtsOperation::DeleteTable, \"delete\")",
        "parse_resident_ets_create_options",
        "registry.prepare_delete(table)",
        "ResidentEtsStage::DeleteTable",
    ] {
        assert!(
            intercept.contains(route),
            "missing lifecycle route: {route}"
        );
    }
    let name = intercept
        .find("with_selected_resident_term(terms, self.process.x_regs[0]")
        .expect("new/2 validates its name atom");
    let options = intercept
        .find("parse_resident_ets_create_options")
        .expect("new/2 validates its option list");
    let table_lookup = intercept
        .find("let locator = if matches!")
        .expect("non-new calls resolve a table locator");
    assert!(name < options && options < table_lookup);
    for access_law in [
        "(_, dreamvm_ets::AccessMode::Public) => true",
        "dreamvm_ets::AccessMode::Protected | dreamvm_ets::AccessMode::Private",
        "table.owner() == *caller",
    ] {
        assert!(
            intercept.contains(access_law),
            "delete/1 lost its DB_WRITE access law: {access_law}"
        );
    }

    let parser = rust_item(&interp, "fn parse_resident_ets_create_options(");
    for option_law in [
        "RegionSetListVisit::Proper",
        "\"set\" | \"protected\" => {}",
        "\"named_table\" => options.named_table = true",
        "\"keypos\"",
        "\"write_concurrency\"",
        "\"heir\"",
        "options.table_type == dreamvm_ets::TableType::OrderedSet",
    ] {
        assert!(
            parser.contains(option_law),
            "missing new/2 option law: {option_law}"
        );
    }
    let prepare = rust_item(&interp, "pub fn prepare_ets_create(");
    assert!(prepare.contains("ResidentEtsStage::NewBuildResult"));
    assert!(prepare.contains("ResidentEtsStage::NewCommit"));
    assert!(prepare.contains("prepared.public_handle()"));
    assert!(prepare.contains("holder.result_root = Some(self.x_regs[0])"));

    let roots = rust_item(&interp, "pub fn visit_execution_roots_mut");
    let counts = rust_item(&interp, "pub fn execution_root_counts(");
    assert!(roots.contains("holder.heir_data_root.as_mut()"));
    assert!(counts.contains("holder.heir_data_root.is_some()"));

    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let settle = rust_item(&kernel, "pub(crate) fn install_running_ets_settlement(");
    for action in [
        "Action::ProjectHeirData",
        "Action::DetachHeirData",
        "Action::PrepareCreate",
        "Action::BuildCreateResult",
        "Action::CommitCreate",
        "Action::CommitDeleteTable",
        "Action::SystemLimit",
    ] {
        assert!(
            settle.contains(action),
            "missing lifecycle action: {action}"
        );
    }
    let build = settle
        .find("Action::BuildCreateResult")
        .expect("scheduler builds an anonymous tid");
    let publish = settle
        .find("Action::CommitCreate")
        .expect("scheduler publishes a prepared table");
    assert!(
        build < publish,
        "anonymous result build must precede publication"
    );
    let delete = settle
        .split_once("Action::CommitDeleteTable")
        .map(|(_, body)| body)
        .expect("scheduler handles exact table deletion");
    let result = delete
        .find("heap_scope.atom(&true_atom)")
        .expect("delete result is resident before commit");
    let publication = delete
        .find("commit_ets_delete_table(&request)")
        .expect("scheduler commits exact deletion");
    assert!(
        result < publication,
        "delete result allocation must precede commit"
    );
}

#[test]
fn owner_exit_moves_selected_tables_before_semantic_transfer_publication() {
    let lower = source("crates/dreamvm-ets/src/selected_registry.rs");
    let settle = rust_item(&lower, "pub fn handle_owner_exit(");
    for law in [
        "owned.sort_unstable_by_key(|table| table.id().0)",
        ".filter(|(heir, _)| heir_is_live(heir))",
        "metadata.owner = heir.clone()",
        "handle: table.public_handle()",
        "references.remove(table.tid.identity())",
        "names.remove(table.name())",
        "*generation = next_generation",
    ] {
        assert!(settle.contains(law), "missing owner-exit law: {law}");
    }

    let helpers = source("crates/dreamvm-sched/src/run_loop/helpers.rs");
    let encode = rust_item(&helpers, "impl Encode for SelectedEtsOwnerTransferEvent");
    for law in [
        "fn selected_owned_role_count(&self) -> usize",
        "context.magic_reference(tid.identity().clone(), tid.payload())",
        "context.owned_role(self.data.clone())",
        "context.tuple(&[tag, handle, previous_owner, data])",
    ] {
        assert!(encode.contains(law), "missing transfer encoding law: {law}");
    }
    let queue = rust_item(&helpers, "pub(crate) fn queue_selected_ets_owner_transfer(");
    assert!(queue.contains("SelectedHostSendSource::from_typed"));
    assert!(queue.contains("SendDest::LocalPid(recipient)"));
    assert!(queue.contains("source.retire_with_incident()"));

    let exit_policy = source("crates/dreamvm-sched/src/run_loop/exit_policy.rs");
    let cleanup = rust_item(&exit_policy, "pub(super) fn cleanup_owned_ets_tables(");
    let transfer = cleanup
        .find("resident_ets_registry")
        .expect("selected cleanup reaches the resident ETS directory");
    let publish = cleanup
        .find("queue_selected_ets_owner_transfer")
        .expect("selected cleanup publishes the semantic transfer source");
    assert!(
        transfer < publish,
        "table transfer must precede mailbox publication"
    );
    assert!(cleanup.contains("self.kernel.resident_is_alive_observed(heir)"));
    assert!(cleanup.contains("host_op_sender_for_resident(transfer.recipient())"));
    assert!(!cleanup.contains("self.kernel.contains_resident(heir)"));

    let run_loop = source("crates/dreamvm-sched/src/run_loop/mod.rs");
    let legacy_cleanup = run_loop
        .find("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn cleanup_owned_ets_tables(")
        .expect("the raw active-slot ETS cleanup remains default-only");
    assert!(legacy_cleanup > 0);
}

#[test]
fn all_uses_one_frozen_directory_and_a_bounded_resident_list_build() {
    let lower = source("crates/dreamvm-ets/src/selected_registry.rs");
    let snapshot = rust_item(&lower, "pub fn snapshot_all(");
    for law in [
        "directory_generation",
        "try_reserve_exact(tables.len())",
        "entries.sort_unstable_by_key(|(id, _)| id.0)",
        "entries.into_boxed_slice()",
    ] {
        assert!(snapshot.contains(law), "missing all/0 snapshot law: {law}");
    }

    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let intercept = rust_item(&interp, "fn try_intercept_selected_ets_point(");
    assert!(intercept.contains("(\"all\", 0) => (ResidentEtsOperation::All, \"all\")"));
    let begin = rust_item(&interp, "pub fn begin_ets_all(");
    assert!(begin.contains("snapshot_all()"));
    assert!(begin.contains("holder.result_root = Some(tail)"));
    let take = rust_item(&interp, "pub fn take_ets_all_build(");
    assert!(take.contains(".handle(ordinal)"));
    assert!(take.contains("Self::ets_all_item_plan(handle)"));
    let finish = rust_item(&interp, "pub fn finish_ets_all_item(");
    assert!(finish.contains("*next -= 1"));
    assert!(finish.contains("holder.result_root = Some(result)"));
    let roots = rust_item(&interp, "pub fn visit_execution_roots_mut");
    assert!(roots.contains("holder.result_root.as_mut()"));

    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let settle = rust_item(&kernel, "pub(crate) fn install_running_ets_settlement(");
    for action in [
        "Action::BeginAll",
        "Action::BuildAllItem",
        "Action::FinishAll",
        "ProcessTermScope::pin_term_ref(&tail)",
        "prepare_term_build_with_pins",
        "finish_ets_all_item(&request, result)",
        "charge_reductions(1)",
    ] {
        assert!(settle.contains(action), "missing all/0 build law: {action}");
    }
}

#[test]
fn info_scalar_snapshot_preserves_otp_precedence_and_resident_builds() {
    let lower = source("crates/dreamvm-ets/src/selected_registry.rs");
    let items = rust_item(&lower, "pub fn from_name(name: &str)");
    for item in [
        "binary",
        "compressed",
        "decentralized_counters",
        "fixed",
        "heir",
        "id",
        "keypos",
        "memory",
        "name",
        "named_table",
        "node",
        "owner",
        "protection",
        "read_concurrency",
        "safe_fixed",
        "safe_fixed_monotonic_time",
        "size",
        "stats",
        "type",
        "write_concurrency",
    ] {
        assert!(items.contains(item), "missing OTP info/2 item: {item}");
    }
    let snapshot = rust_item(&lower, "pub fn snapshot_info(");
    for law in [
        "ResidentEtsInfoItem::Id",
        "self.tid.clone()",
        "ResidentEtsInfoItem::Owner",
        "metadata.owner.clone()",
        "effective_write_concurrency",
        "table.snapshot().statistics()",
    ] {
        assert!(snapshot.contains(law), "missing info snapshot law: {law}");
    }

    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let intercept = rust_item(&interp, "fn try_intercept_selected_ets_point(");
    assert!(intercept.contains("(\"info\", 2) => (ResidentEtsOperation::Info, \"info\")"));
    let missing = intercept
        .find("ResidentEtsTableLookup::Missing)")
        .expect("info must distinguish a stale valid locator");
    let parse = intercept
        .find("ResidentEtsInfoItem::from_name")
        .expect("a live table validates the item atom");
    assert!(
        missing < parse,
        "stale locator must return undefined before item validation"
    );
    assert!(intercept.contains("(ResidentEtsOperation::Info, _) => true"));
    let plan = rust_item(&interp, "fn ets_info_plan(");
    for law in [
        "builder.magic_reference",
        "builder.pid",
        "builder.unsigned_integer",
        "builder.float",
        "builder.tuple(&fields)",
    ] {
        assert!(plan.contains(law), "missing resident info build law: {law}");
    }

    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let settle = rust_item(&kernel, "pub(crate) fn install_running_ets_settlement(");
    for law in [
        "Action::BuildInfo",
        "terminal_term_build_root_map()",
        "with_running_root_inventory",
        "finish_ets_info(&request, result)",
    ] {
        assert!(
            settle.contains(law),
            "missing stopped info build law: {law}"
        );
    }
}

#[test]
fn info_binary_uses_one_frozen_observation_and_inventoried_reverse_build() {
    let lower = source("crates/dreamvm-ets/src/selected_registry.rs");
    let freeze = rust_item(&lower, "pub fn begin_binary_info(");
    assert!(freeze.contains("table.snapshot().begin_objects(false)"));
    assert!(freeze.contains("ResidentEtsBinaryInfoCursor"));
    let advance = rust_item(&lower, "impl ResidentEtsBinaryInfoCursor");
    for law in [
        "OwnedTermVisitCursor::new_for_diagnostic_observation",
        ".resume(&mut observer, 1)",
        "reserve_work_capacity(required)",
        "ResidentEtsBinaryInfoProgress::Descriptor",
    ] {
        assert!(
            advance.contains(law),
            "missing bounded binary walk law: {law}"
        );
    }

    let term = source("crates/dreamvm-term/src/execution_word/owned_term_visit.rs");
    let observation = rust_item(&term, "pub fn new_for_diagnostic_observation(");
    assert!(observation.contains("observe_only: true"));
    let traversal = rust_item(&term, "pub fn resume<V: OwnedTermBoundedVisitor>(");
    assert!(traversal.contains("if self.observe_only"));
    assert!(traversal.contains("joined_binary_observation"));
    assert!(traversal.contains("let visit_chunks = bit_len != 0 && !self.observe_only"));
    assert!(traversal.contains("BeginBinary { bit_len, refc_info }"));

    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let intercept = rust_item(&interp, "fn try_intercept_selected_ets_point(");
    let binary_precedence = intercept
        .find("item.as_str() == \"binary\"")
        .expect("the exact binary sentinel is inspected on a missing locator");
    let undefined = intercept
        .find("install_ets_info_value(ResidentEtsInfoValue::Atom")
        .expect("ordinary missing info returns undefined");
    assert!(
        binary_precedence < undefined,
        "OTP dispatches binary before the ordinary missing-table result"
    );
    assert!(intercept.contains("install_ets_info_binary_table"));

    let scan = rust_item(&interp, "pub fn advance_ets_info_binary(");
    let retain = scan
        .find("*pending = Some((info, work_charged))")
        .expect("the observed descriptor and charge are retained");
    let reserve = scan
        .find("descriptors.try_reserve(1)")
        .expect("descriptor growth is fallible");
    assert!(
        retain < reserve,
        "refusal must not lose an observed descriptor"
    );
    assert!(scan.contains("a refused descriptor and its charge remain retained"));
    let take = rust_item(&interp, "pub fn take_ets_info_binary_build(");
    assert!(take.contains("checked_sub(1)"));
    assert!(take.contains("holder.result_root"));
    let plan = rust_item(&interp, "fn ets_info_binary_item_plan(");
    assert!(plan.contains("builder.tuple(&[id, size, refcount])"));
    assert!(plan.contains("builder.cons(descriptor, tail)"));

    let roots = rust_item(&interp, "pub fn visit_execution_roots_mut");
    assert!(roots.contains("holder.result_root.as_mut()"));
    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let settle = rust_item(&kernel, "pub(crate) fn install_running_ets_settlement(");
    for law in [
        "Action::BeginInfoBinary",
        "Action::AdvanceInfoBinary",
        "Action::BuildInfoBinaryItem",
        "Action::FinishInfoBinary",
        "ProcessTermScope::pin_term_ref(&tail)",
        "prepare_term_build_with_pins",
        "finish_ets_info_binary_item(&request, result)",
        "finish_ets_info_binary(&request)",
    ] {
        assert!(
            settle.contains(law),
            "missing binary-info action law: {law}"
        );
    }
}

#[test]
fn candidate_root_and_import_recipe_survive_collection_and_retry() {
    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let visit = rust_item(&interp, "pub fn visit_execution_roots_mut");
    assert!(visit.contains("InterpreterExecutionRootRole::ResidentEts"));
    assert!(visit.contains("holder.candidate_root.as_mut()"));
    let counts = rust_item(&interp, "pub fn execution_root_counts(");
    assert!(counts.contains("InterpreterExecutionRootRole::ResidentEts"));

    let restore = rust_item(&interp, "pub fn restore_ets_import(");
    assert!(restore.contains("*owned_slot = Some(owned)"));
    assert!(restore.contains("*plan_slot = Some(plan)"));

    let inventory = source("crates/dreamvm-sched/src/root_inventory.rs");
    assert!(inventory.contains("ResidentEts => (MutableSlots, \"resident_ets\")"));
    assert!(
        inventory
            .contains("InterpreterExecutionRootRole::ResidentEts => RootCategory::ResidentEts")
    );

    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let settle = rust_item(&kernel, "pub(crate) fn install_running_ets_settlement(");
    assert!(settle.contains("prepare_guarded_owned_term_term_build"));
    assert!(settle.contains("installer.install_recoverable()"));
    assert!(settle.contains("restore_ets_import"));

    let task = source("crates/dreamvm-sched/src/task.rs");
    assert!(task.contains("Ets(dreamvm_interp::ResidentEtsRequest)"));
    let run_loop = source("crates/dreamvm-sched/src/run_loop/mod.rs");
    assert!(run_loop.contains("InterpError::EtsSettlementRequested { request }"));
    assert!(run_loop.contains("PendingResidentMaterialization::Ets(request)"));
}

#[test]
fn insert_and_insert_new_use_the_resident_atomic_commit_vertical() {
    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let intercept = rust_item(&interp, "fn try_intercept_selected_ets_point(");
    for operation in [
        "(\"insert\", 2) => (ResidentEtsOperation::Insert, \"insert\")",
        "(\"insert_new\", 2) => (ResidentEtsOperation::InsertNew, \"insert_new\")",
    ] {
        assert!(intercept.contains(operation));
    }
    for law in [
        "ResidentEtsStage::ProjectInsertKey",
        "PreparedLexicalSemanticPurpose::TotalOrder",
        "ResidentEtsStage::MissingHashInsert",
        "ResidentEtsStage::MissingOrderedInsert",
        "InterpError::EtsSettlementRequested",
    ] {
        assert!(
            intercept.contains(law),
            "missing selected insert law: {law}"
        );
    }

    let driver = rust_item(&interp, "pub fn start_or_resume_ets_settlement(");
    for action in [
        "ResidentEtsAction::ProjectInsertKey",
        "ResidentEtsAction::DetachInsertKey",
        "ResidentEtsAction::DetachInsertObject",
        "ResidentEtsAction::CommitInsert",
        "ResidentEtsAction::Boolean(false)",
    ] {
        assert!(driver.contains(action), "missing insert action: {action}");
    }

    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let settle = rust_item(&kernel, "pub(crate) fn install_running_ets_settlement(");
    assert!(settle.contains("detach_running_owned_term"));
    assert!(settle.contains("install_ets_insert_source"));
    assert!(settle.contains("commit_ets_insert"));
    assert!(settle.contains("Failure::Retry | Failure::Allocation | Failure::RootInventory"));

    let dispatch = rust_item(&interp, "fn dispatch_resolved_mfa_after_preflight(");
    let ets = dispatch
        .find("if module_name == \"ets\"")
        .map(|start| &dispatch[start..])
        .expect("selected ETS dispatch block remains live");
    let selected = ets
        .find("try_intercept_selected_ets_point")
        .expect("selected point intercept remains registered");
    let legacy = ets.find("ctx.ets_bif_table").unwrap_or(usize::MAX);
    assert!(
        selected < legacy,
        "selected intercept must precede the legacy registry"
    );
    assert!(ets[..legacy].contains("return FallThrough"));
}

#[test]
fn delete_key_uses_one_reversible_exact_bucket_commit() {
    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let intercept = rust_item(&interp, "fn try_intercept_selected_ets_point(");
    assert!(intercept.contains("(\"delete\", 2) => (ResidentEtsOperation::DeleteKey, \"delete\")"));
    for law in [
        "registry.resolve_tid(identity, Some(payload))",
        "PreparedLexicalSemanticPurpose::ExactEquality",
        "PreparedLexicalSemanticPurpose::ArithmeticOrder",
        "ResidentEtsStage::Missing { table }",
    ] {
        assert!(
            intercept.contains(law),
            "missing selected delete law: {law}"
        );
    }
    assert!(
        !intercept.contains("(\"delete\", 1) => (ResidentEtsOperation::DeleteKey, \"delete\")")
    );

    let driver = rust_item(&interp, "pub fn start_or_resume_ets_settlement(");
    for law in [
        "selected.prepare_remove()",
        "ResidentEtsDeleteRoute::HashRetry",
        "Self::prepare_ets_delete(holder)?",
        "ResidentEtsAction::CommitDelete",
        "ResidentEtsAction::Boolean(true)",
    ] {
        assert!(driver.contains(law), "missing delete driver law: {law}");
    }

    let commit = rust_item(&interp, "pub fn commit_ets_delete(");
    for law in [
        "hash.commit(mutation)",
        "ordered.commit(mutation)",
        "StalePublication",
        "ResidentEtsStage::OrderedCandidates",
        "ResidentEtsStage::Hash { table: stale_table }",
    ] {
        assert!(commit.contains(law), "missing delete commit law: {law}");
    }

    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let settle = rust_item(&kernel, "pub(crate) fn install_running_ets_settlement(");
    let commit_action = settle
        .split_once("Action::CommitDelete")
        .map(|(_, tail)| tail)
        .expect("scheduler handles the delete commit");
    let commit_action = commit_action
        .split_once("Action::AdvanceLookup")
        .map(|(body, _)| body)
        .expect("delete commit arm stays bounded");
    for law in [
        "atom_table.intern(\"true\")",
        "heap_scope.atom(&true_atom)",
        "task.interp.commit_ets_delete(&request)",
        "Failure::Retry | Failure::Allocation | Failure::RootInventory",
    ] {
        assert!(
            commit_action.contains(law),
            "missing stopped delete law: {law}"
        );
    }
    let build = commit_action
        .find("heap_scope.atom(&true_atom)")
        .expect("true is built before publication");
    let publish = commit_action
        .find("commit_ets_delete(&request)")
        .expect("delete commit remains visible");
    assert!(
        build < publish,
        "no result allocation may follow publication"
    );

    let fixture = source("crates/dreamvm-test-fixtures/sources/soak_ets_churn.erl");
    for operation in [
        "true = ets:delete(Set, K)",
        "true = ets:delete(Ord, K)",
        "true = ets:delete(Bag, K)",
    ] {
        assert!(
            fixture.contains(operation),
            "missing real delete oracle: {operation}"
        );
    }
    assert!(
        workspace_root()
            .join("crates/dreamvm-test-fixtures/fixtures/soak_ets_churn.beam")
            .is_file()
    );
    let soak = source("scripts/soak.sh");
    assert!(soak.contains("run_dream \"$FIXTURES/soak_ets_churn.beam\""));
    assert!(soak.contains("run_otp \"soak_ets_churn:run($ETS_ROUNDS, $ETS_KEYS)\""));
}

#[test]
fn take_retains_the_result_until_one_generation_checked_removal() {
    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let intercept = rust_item(&interp, "fn try_intercept_selected_ets_point(");
    assert!(intercept.contains("(\"take\", 2) => (ResidentEtsOperation::Take, \"take\")"));
    assert!(intercept.contains("registry.resolve_tid(identity, Some(payload))"));
    assert!(intercept.contains("PreparedLexicalSemanticPurpose::ExactEquality"));
    assert!(intercept.contains("PreparedLexicalSemanticPurpose::ArithmeticOrder"));

    let driver = rust_item(&interp, "pub fn start_or_resume_ets_settlement(");
    for law in [
        "ResidentEtsStage::TakeHash",
        "ResidentEtsStage::TakeOrdered",
        "selected.prepare_remove()",
        "ResidentEtsDeleteRoute::HashRetry",
        "Self::prepare_ets_remove_route(route)?",
        "ResidentEtsAction::CommitTake",
        "ResidentEtsAction::LookupMissing",
    ] {
        assert!(driver.contains(law), "missing take driver law: {law}");
    }
    let hash_take = driver
        .find("if operation == ResidentEtsOperation::Take")
        .map(|start| &driver[start..])
        .expect("hash take route remains present");
    let reserve = hash_take
        .find("try_reserve_exact(cursor.len())")
        .expect("take reserves its exact result owner count");
    let prepare = hash_take
        .find("selected.prepare_remove()")
        .expect("take prepares the selected removal");
    assert!(
        reserve < prepare,
        "take reserves before consuming its selected route"
    );

    let visit = rust_item(&interp, "pub fn visit_execution_roots_mut");
    assert!(visit.contains("holder.result_root.as_mut()"));
    let counts = rust_item(&interp, "pub fn execution_root_counts(");
    assert!(counts.contains("usize::from(holder.result_root.is_some())"));
    let finish_import = rust_item(&interp, "pub fn finish_ets_import_result(");
    assert!(finish_import.contains("holder.result_root = Some(result)"));
    assert!(finish_import.contains("ResidentEtsStage::Delete { route: Some(route) }"));

    let commit = rust_item(&interp, "pub fn commit_ets_take(");
    for law in [
        "hash.commit(mutation)",
        "ordered.commit(mutation)",
        "StalePublication",
        "holder.result_root = None",
        "prepared_operand_destination_slot(destination)",
    ] {
        assert!(commit.contains(law), "missing take commit law: {law}");
    }
    let hash_commit = commit
        .find("hash.commit(mutation)")
        .expect("hash removal is committed");
    let publish = commit
        .find("prepared_operand_destination_slot(destination)")
        .expect("take result is published");
    assert!(
        hash_commit < publish,
        "take publishes only after table commit"
    );

    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let settle = rust_item(&kernel, "pub(crate) fn install_running_ets_settlement(");
    let take_commit = settle
        .split_once("Action::CommitTake")
        .map(|(_, tail)| tail)
        .expect("scheduler handles take commit");
    let take_commit = take_commit
        .split_once("Action::AdvanceLookup")
        .map(|(body, _)| body)
        .expect("take commit arm stays bounded");
    assert!(take_commit.contains("task.interp.commit_ets_take(&request)"));
    assert!(!take_commit.contains("heap_scope."));
}

#[test]
fn lookup_element_projects_each_object_without_losing_retry_ownership() {
    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let intercept = rust_item(&interp, "fn try_intercept_selected_ets_point(");
    assert!(intercept.contains(
        "(\"lookup_element\", 3) => (ResidentEtsOperation::LookupElement, \"lookup_element\")"
    ));

    let access = intercept
        .find("let allowed = match (operation, table.access())")
        .expect("table access is checked");
    let position = intercept
        .find("let position = with_selected_resident_term")
        .expect("lookup_element position is checked");
    assert!(access < position, "OTP checks table access before Pos");
    for law in [
        ".as_small()",
        "usize::try_from(position)",
        ".filter(|position| *position > 0)",
    ] {
        assert!(intercept.contains(law), "missing position law: {law}");
    }

    let driver = rust_item(&interp, "pub fn start_or_resume_ets_settlement(");
    for law in [
        "ResidentEtsStage::LookupElementHash",
        "ResidentEtsStage::LookupElementOrdered",
        "ResidentEtsAction::AdvanceLookup",
        "holder.stage = ResidentEtsStage::Badarg",
        "ResidentEtsAction::Badarg",
    ] {
        assert!(driver.contains(law), "missing lookup_element route: {law}");
    }

    let paths = rust_item(&interp, "fn ets_lookup_element_paths(");
    for law in ["OwnedTermRolePath::root()", ".tuple_field(index)"] {
        assert!(paths.contains(law), "missing path law: {law}");
    }
    let projection = rust_item(&interp, "fn advance_ets_element_projection(");
    for law in [
        ".select_same_backing_roles(projection.paths)",
        "source: failure.source",
        "paths: failure.paths",
        "ResidentEtsFailure::Allocation",
    ] {
        assert!(projection.contains(law), "missing projection law: {law}");
    }
    let retry = projection
        .find("source: failure.source")
        .expect("failed projection source is restored");
    let append = projection
        .find("owned.push(field)")
        .expect("successful projection appends the field");
    assert!(
        append < retry,
        "the refusal arm must retain the exact unadvanced source"
    );

    let advance = rust_item(&interp, "pub fn advance_ets_lookup(");
    assert!(advance.contains("Self::ets_lookup_element_plan(root_count, bag)?"));
    assert!(advance.contains("ResidentEtsStage::ResultImport"));

    let legacy = source("crates/dreamvm-ets/src/table.rs");
    let copy = rust_item(&legacy, "fn copy_lookup_element(");
    assert!(copy.contains("table_type.is_bag()"));
    assert!(copy.contains("for element in selected.into_iter().rev()"));
    assert!(copy.contains("Term::cons"));
}

#[test]
fn lookup_element_default_retains_x3_and_skips_missing_key_replay() {
    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let intercept = rust_item(&interp, "fn try_intercept_selected_ets_point(");
    assert!(intercept.contains("(\"lookup_element\", 4) => ("));
    assert!(intercept.contains("ResidentEtsOperation::LookupElementDefault"));

    let begin = rust_item(&interp, "fn begin_ets_settlement(");
    assert!(begin.contains("operation == ResidentEtsOperation::LookupElementDefault"));
    assert!(begin.contains(".then_some(self.x_regs[3])"));

    let visit = rust_item(&interp, "pub fn visit_execution_roots_mut");
    assert!(visit.contains("holder.default_root.as_mut()"));
    assert!(visit.contains("InterpreterExecutionRootRole::ResidentEts, default"));
    let counts = rust_item(&interp, "pub fn execution_root_counts(");
    assert!(counts.contains("usize::from(holder.default_root.is_some())"));

    let driver = rust_item(&interp, "pub fn start_or_resume_ets_settlement(");
    assert!(driver.contains("operation == ResidentEtsOperation::LookupElementDefault"));
    assert!(driver.contains(".default_root"));
    assert!(driver.contains("ResidentEtsAction::LookupElementDefault(result)"));

    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let settle = rust_item(&kernel, "pub(crate) fn install_running_ets_settlement(");
    let default = settle
        .split_once("Action::LookupElementDefault(result)")
        .map(|(_, body)| body)
        .expect("scheduler publishes the retained default");
    let default = default
        .split_once("Action::Boolean")
        .map(|(body, _)| body)
        .expect("default terminal remains one bounded action");
    assert!(default.contains("finish_ets_result(&request, result)"));
    for forbidden in ["advance_ets_lookup", "prepare_", "install_"] {
        assert!(
            !default.contains(forbidden),
            "missing-key default terminal replayed or allocated through {forbidden}"
        );
    }
}

#[test]
fn anonymous_tid_and_bag_point_semantics_stay_on_the_resident_path() {
    let term = source("crates/dreamvm-term/src/execution_word/region_set/storage.rs");
    let projection = rust_item(&term, "pub fn with_magic_ref");
    assert!(projection.contains("ResidentDescriptorView::MagicRef"));
    assert!(projection.contains("read(&descriptor.identity, &descriptor.payload)"));

    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let intercept = rust_item(&interp, "fn try_intercept_selected_ets_point(");
    assert!(intercept.contains("with_magic_ref"));
    assert!(intercept.contains("registry.resolve_tid(identity, Some(payload))"));
    assert!(intercept.contains("registry.resolve_tid(identity, None)"));
    assert!(intercept.contains("ResidentEtsTableLookup::Foreign"));
    assert!(intercept.contains("ResidentEtsTableLookup::InvalidReference"));
    assert!(intercept.contains("ResidentEtsTableLookup::Invariant"));
    assert!(intercept.contains("ResidentEtsStage::BagCandidates"));
    assert!(intercept.contains("PreparedLexicalSemanticPurpose::ExactEquality"));
    assert!(intercept.contains("ResidentEtsStage::InsertNoop"));

    let driver = rust_item(&interp, "pub fn start_or_resume_ets_settlement(");
    assert!(driver.contains("dreamvm_ets::TableType::Bag"));
    assert!(driver.contains("dreamvm_ets::TableType::DuplicateBag"));
    assert!(driver.contains("ResidentEtsStage::BagObjects"));
    assert!(driver.contains("ResidentEtsCandidateContinuation::Bag"));

    let advance = rust_item(&interp, "pub fn advance_ets_lookup(");
    assert!(advance.contains("ResidentEtsStage::BagObjects"));
    assert!(advance.contains("ResidentEtsStage::BagCandidates"));
    assert!(advance.contains("TableType::DuplicateBag"));
}

#[test]
fn folds_use_one_rooted_lifo_callback_vertical() {
    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let intercept = rust_item(&interp, "fn try_intercept_selected_ets_point(");
    for operation in [
        "(\"foldl\", 3) => (ResidentEtsOperation::FoldLeft, \"foldl\")",
        "(\"foldr\", 3) => (ResidentEtsOperation::FoldRight, \"foldr\")",
    ] {
        assert!(intercept.contains(operation));
    }
    for law in [
        "park_ets_fold_callback",
        "resident_ets_fold: Some(sentinel)",
        "DispatchSite::CallFunLast",
        "dispatch_selected_call_fun",
    ] {
        assert!(intercept.contains(law), "missing fold callback law: {law}");
    }

    let park = rust_item(&interp, "fn park_ets_fold_callback(");
    assert!(park.contains("parked_resident_ets_folds"));
    assert!(park.contains("call_stack"));
    assert!(park.contains("try_reserve(1)"));
    assert!(park.contains("resident_ets"));
    assert!(park.contains(".take()"));
    assert!(park.contains("parked_resident_ets_folds.push(holder)"));

    let finish = rust_item(&interp, "fn finish_ets_fold_callback(");
    assert!(finish.contains("holder.generation != generation"));
    assert!(finish.contains("parked_resident_ets_folds"));
    assert!(finish.contains(".pop()"));
    assert!(finish.contains("self.resident_ets = Some(holder)"));

    let visit = rust_item(&interp, "pub fn visit_execution_roots_mut");
    let counts = rust_item(&interp, "pub fn execution_root_counts(");
    assert!(visit.contains("chain(self.parked_resident_ets_folds.iter_mut())"));
    assert!(counts.contains("chain(self.parked_resident_ets_folds.iter())"));

    let unwind = rust_item(&interp, "pub fn finish_resident_exception_unwind(");
    assert!(unwind.contains("frame.resident_ets_fold"));
    assert!(unwind.contains("crossed_ets_folds"));
    assert!(unwind.contains("parked_resident_ets_folds.truncate"));

    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let settle = rust_item(&kernel, "pub(crate) fn install_running_ets_settlement(");
    assert!(settle.contains("Action::BeginFold"));
    assert!(settle.contains("Action::AdvanceFold"));

    let direct_oracle = source("crates/dreamvm-ets/tests/oracle.rs");
    for test in ["oracle_foldl_sums_values", "oracle_foldr_sums_values"] {
        let marker =
            format!("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n#[test]\nfn {test}()");
        assert!(
            direct_oracle.contains(&marker),
            "selected nonempty fold coverage must not call the direct registry harness: {test}"
        );
    }

    let scheduled = source("crates/dreamvm/tests/nested_ho_bif.rs");
    for entry in [
        "run_scheduled(\"nested_ho_bif_test\", \"nested_foldl\", &[])",
        "run_scheduled(\"nested_ho_bif_test\", \"foldr_receive_park\", &[])",
    ] {
        assert!(
            scheduled.contains(entry),
            "selected folds require real scheduled BEAM coverage: {entry}"
        );
    }
    assert!(scheduled.contains("fn foldr_uses_the_selected_parked_call_fun_continuation()"));

    let fixture = source("crates/dreamvm-test-fixtures/sources/nested_ho_bif_test.erl");
    assert!(fixture.contains("ets:foldl("));
    assert!(fixture.contains("ets:foldr("));
    assert!(fixture.contains("receive after 0 -> ok end"));
}
