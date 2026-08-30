//! Source guards for portable facade activation and exact dispatch ownership.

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
        .expect("dreamvm must remain under <workspace>/crates")
        .to_path_buf()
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
fn facade_seed_publishes_one_batch_then_uses_the_registry_snapshot() {
    let root = workspace_root();
    let facade = read(root.join("crates/dreamvm/src/lib.rs"));
    let build = rust_item(&facade, "fn try_build_persistent_scheduler_with(");
    assert_eq!(build.matches("activate_portable_module_batch(").count(), 1);
    assert!(!build.contains("register_module("));
    assert!(!build.contains("HashMap<AtomIndex, Arc<DreamModule>>"));

    let execute = rust_item(&facade, "fn execute_entry(");
    let snapshot_lookup = execute
        .find("dispatch\n            .get(&module_idx)")
        .expect("entry execution resolves through the committed snapshot");
    let spawn = execute
        .find("try_spawn_activated_module(")
        .expect("entry execution spawns the exact activated owner");
    assert!(snapshot_lookup < spawn);
    assert!(!execute.contains("register_module("));
    assert!(!execute.contains("Arc<DreamModule>"));
}

#[test]
fn persistent_scheduler_builders_leave_dispatch_with_the_registry() {
    let root = workspace_root();
    let facade = read(root.join("crates/dreamvm/src/lib.rs"));
    for marker in [
        "fn build_persistent_scheduler(&self)",
        "pub fn build_persistent_scheduler_with_environment(",
    ] {
        let build = rust_item(&facade, marker);
        assert!(build.contains("try_build_persistent_scheduler"));
        assert!(build.contains("let (scheduler, _dispatch)"));
        assert!(!build.contains("snapshot.is_empty()"));
        assert!(!build.contains("register_module("));
    }
}

#[test]
fn scheduler_batch_joins_callable_current_and_atomic_dispatch_publication() {
    let root = workspace_root();
    let scheduler = read(root.join("crates/dreamvm-sched/src/beam.rs"));
    let batch = rust_item(&scheduler, "pub fn activate_portable_module_batch(");
    assert_eq!(
        batch
            .matches("prepare_staged_modules_for_publication(tokens)")
            .count(),
        1
    );
    assert_eq!(
        batch
            .matches("prepare_registration_batch(&pending, true)")
            .count(),
        1
    );
    let prepare_callable = batch
        .find("prepare_staged_modules_for_publication(tokens)")
        .expect("callable current is prepared first");
    let prepare_dispatch = batch
        .find("prepare_registration_batch(&pending, true)")
        .expect("the exact dispatch successor is prepared before publication");
    let commit_callable = batch
        .find("prepared_callable.commit_and_seal()")
        .expect("the allocation-free callable commit is present");
    let verify_identity = batch
        .find("Arc::ptr_eq(pending_owner, &current)")
        .expect("callable current retains each exact pending owner");
    let commit_dispatch = batch
        .find("prepared_registration.commit()")
        .expect("the allocation-free dispatch commit is present");
    assert!(prepare_callable < prepare_dispatch);
    assert!(prepare_dispatch < commit_callable);
    assert!(commit_callable < verify_identity);
    assert!(verify_identity < commit_dispatch);
    assert!(!batch.contains("complete_activated_direct("));
    assert!(!batch.contains("activate_default_direct("));

    let single = rust_item(&scheduler, "pub fn activate_portable_module(");
    assert!(single.contains("activate_portable_module_batch(vec![module])"));
    assert!(single.contains("snapshot\n            .get(&name)"));
}

#[test]
fn joined_commit_holds_prevalidated_borrowed_plans_and_has_no_fallible_second_leg() {
    let root = workspace_root();
    let registry = read(root.join("crates/dreamvm-sched/src/module_registry.rs"));
    let code_server = read(root.join("crates/dreamvm-code-server/src/registry.rs"));

    let dispatch_plan = rust_item(&registry, "struct PreparedModuleRegistrationBatch<");
    assert!(dispatch_plan.contains("_writer: MutexGuard<'a, ()>"));
    assert!(dispatch_plan.contains("next: Arc<ModulePublicationSnapshot>"));
    let dispatch_commit = rust_item(&registry, "pub(crate) fn commit(self)");
    assert!(dispatch_commit.contains("self.owner.current.store(self.next)"));
    assert!(dispatch_commit.contains("self.owner.code_load_epoch.bump()"));
    assert!(!dispatch_commit.contains("Result<"));
    assert!(!dispatch_commit.contains("reserve("));

    let callable_plan = rust_item(&code_server, "pub struct PreparedGenerationPublication<");
    assert!(callable_plan.contains("server: &'a mut CodeServer"));
    assert!(callable_plan.contains("tokens: Option<Vec<StagedModuleToken>>"));
    let callable_commit = rust_item(&code_server, "pub fn commit_and_seal(");
    assert!(callable_commit.contains("self.commit_inner()"));
    assert!(callable_commit.contains("finish_prevalidated_generation_publication(receipt)"));
    assert!(!callable_commit.contains("Result<"));

    let rollback = rust_item(
        &code_server,
        "impl Drop for PreparedGenerationPublication<'_>",
    );
    assert!(rollback.contains("roll_back_staged_commit_preparation"));
    assert!(rollback.contains("terminalize_failed_publication_batch"));
}

#[test]
fn portable_lowering_has_no_retired_atom_lowerer_or_eager_code_server() {
    let root = workspace_root();
    let facade = read(root.join("crates/dreamvm/src/lib.rs"));
    let cli = read(root.join("crates/dreamvm-cli/src/lib.rs"));
    let code_server = read(root.join("crates/dreamvm-code-server/src/registry.rs"));

    for source in [&facade, &cli, &code_server] {
        assert!(!source.contains("AtomLowerer"));
        assert!(!source.contains("TableLowerer"));
    }
    assert!(!code_server.contains("pub enum EnsureLoaded"));
    assert!(!code_server.contains("pub enum CodeServerError"));
    assert!(!code_server.contains("fn ensure_loaded("));

    let inspect = rust_item(&cli, "fn cmd_inspect_ir(");
    assert!(inspect.contains("dreamvm_ir::lower(&module_repr, &bif_table)"));
    assert!(inspect.contains("dream_module\n                .atom(f.name)"));
}
