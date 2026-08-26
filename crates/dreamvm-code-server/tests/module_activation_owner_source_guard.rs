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
    assert!(activated.contains("operand_activation: ActivatedModuleLiteralCohort"));
    assert!(!activated.contains("pub fn prepare_candidate("));
    assert!(!activated.contains("impl Clone for ActivatedExecutionModule"));
    for conversion in ["Deref", "AsRef", "Borrow", "Into", "From"] {
        assert!(
            !activated.contains(&format!("impl {conversion} for ActivatedExecutionModule")),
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
    assert!(!registry.contains("pub fn stage_module("));
    assert!(!registry.contains("pub fn load_module("));
    assert!(
        registry.contains("let module = ActivatedExecutionModule::bind_candidate(&mut candidate);")
    );
}
