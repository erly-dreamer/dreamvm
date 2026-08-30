//! Source boundary for portable activation and exact executable ownership.

use std::fs;
use std::path::Path;

fn read(workspace: &Path, relative: &str) -> String {
    fs::read_to_string(workspace.join(relative)).expect("guarded Rust source")
}

#[test]
fn activation_construction_and_registry_storage_are_exact() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm workspace");
    let activated = read(
        workspace,
        "crates/dreamvm-code-server/src/activated_module.rs",
    );
    let registry = read(workspace, "crates/dreamvm-code-server/src/registry.rs");
    let literals = read(
        workspace,
        "crates/dreamvm-term/src/execution_word/term_domain/module_literal.rs",
    );
    let heap = read(workspace, "crates/dreamvm-gc/src/heap.rs");

    assert_eq!(
        activated
            .matches("pub(crate) fn prepare_candidate(")
            .count(),
        1
    );
    assert_eq!(
        activated.matches("pub(crate) fn bind_candidate(").count(),
        1
    );
    assert!(activated.contains("module: Arc<DreamModule>"));
    assert!(activated.contains("vm: VmIdentityDomain"));
    assert!(activated.contains("atoms: Box<[AtomIndex]>"));
    assert!(activated.contains("literals: ActivatedModuleLiteralCohort"));
    assert!(activated.contains("nifs: Box<[ActivatedNifDescriptor]>"));
    assert!(!activated.contains("operand_activation"));
    assert!(!activated.contains("HashMap<"));
    assert!(!activated.contains("binary_search"));
    assert!(!activated.contains("locus_of"));
    assert!(!activated.contains("ActivatedModuleLiteralValue"));
    assert!(!activated.contains("pub fn prepare_candidate("));
    assert!(!activated.contains("impl Clone for ActivatedExecutionModule"));
    assert!(!activated.contains("Deref"));
    let activated_compact: String = activated
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    for conversion in ["Deref", "AsRef", "Borrow", "Into", "From"] {
        assert!(
            !activated_compact.contains(&format!("{conversion}forActivatedExecutionModule")),
            "activated owner must not gain {conversion}"
        );
    }

    assert!(
        registry.contains("struct ModuleActivationClaimPayload {\n    module: Arc<DreamModule>,")
    );
    assert!(
        registry.contains("pub struct PendingModule {\n    module: Arc<ActivatedExecutionModule>,")
    );
    assert!(registry.contains(
        "struct CallableGenerationRecord {\n    identity: CallableGenerationIdentity,\n    module: Arc<ActivatedExecutionModule>,"
    ));
    assert!(registry.contains("curr: Option<Arc<ActivatedExecutionModule>>"));
    assert!(registry.contains("old: Option<Arc<ActivatedExecutionModule>>"));
    assert!(!registry.contains("curr: Option<Arc<DreamModule>>"));
    assert!(!registry.contains("old: Option<Arc<DreamModule>>"));

    assert_eq!(
        registry
            .matches("pub fn reserve_module_activation(")
            .count(),
        1
    );
    assert_eq!(registry.matches("pub fn stage_activated(").count(), 1);
    assert_eq!(
        registry.matches("pub fn abort_module_activation(").count(),
        1
    );
    let default_stage_module = concat!(
        "#[cfg(not(all(feature = \"term-heap-kernel-migration\", ",
        "target_pointer_width = \"64\")))]\n",
        "    pub fn stage_module(\n",
        "        &mut self,\n",
        "        module: Arc<DreamModule>,",
    );
    assert_eq!(
        registry.matches("pub fn stage_module(").count(),
        1,
        "only the default runtime may stage a raw executable DreamModule"
    );
    assert_eq!(
        registry.matches(default_stage_module).count(),
        1,
        "the raw DreamModule lifecycle must remain cfg-default-only"
    );
    assert!(!registry.contains("pub fn load_module("));
    assert!(
        registry.contains("let module = ActivatedExecutionModule::bind_candidate(&mut candidate);")
    );

    assert!(activated.contains("self.module.atom_image.project_dense(index, &self.atoms)"));
    assert!(
        activated
            .contains(".literal_image\n            .project_dense(index, self.literals.roles())?")
    );
    assert!(literals.contains("Arc::ptr_eq(&role.activation, &self.state.qualification)"));
    assert!(literals.contains("Arc::ptr_eq(&candidate.activation, &value.state.qualification)"));
    assert!(literals.contains("struct ActivatedModuleLiteralHamtCohort"));
    assert!(literals.contains("stores: Box<[Arc<PersistentMapStore>]>"));
    assert!(literals.contains("hamts: Option<Arc<ActivatedModuleLiteralHamtCohort>>"));
    assert!(literals.contains("is_some_and(|lineage| !lineage[0].large_postorder().is_empty())"));

    assert!(registry.contains("fn debug_assert_callable_pairing(&self)"));
    assert!(registry.contains("Arc::ptr_eq(current, &record.module)"));
    assert!(registry.contains("Arc::ptr_eq(old, &generation.record().module)"));
    assert!(registry.contains("debug_assert!(Arc::ptr_eq(&module, &record.module))"));
    assert!(registry.contains("callable: Arc::clone(&record)"));

    let selected_authority = format!("{activated}\n{literals}\n{heap}");
    for retired in [
        "ActivatedModuleLiteralValue",
        "PreparedModuleLiteralValue ",
        "prepare_same_vm_module_literal_install",
        "prepare_same_vm_module_literal_process_import",
        "install_prepared_same_vm_module_literal(",
    ] {
        assert!(
            !selected_authority.contains(retired),
            "retired single-value authority reappeared: {retired}"
        );
    }
    assert!(selected_authority.contains("PreparedModuleLiteralValueBatch"));
    assert!(selected_authority.contains("prepare_same_vm_module_literal_batch_install"));
}
