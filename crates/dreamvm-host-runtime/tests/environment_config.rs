//! Public embedding tests for the VM-owned `BeamEnvironment`.

use dreamvm_host_runtime::{BeamEnvironment, ShutdownOutcome, Vm, VmConfig};

const KEY: &str = "DREAMVM_EMBED_ENVIRONMENT_CONFIG_7D3A";

#[test]
fn vm_config_controls_beam_environment_isolation() {
    assert_eq!(std::env::var(KEY), Err(std::env::VarError::NotPresent));

    let env = BeamEnvironment::from_pairs([(KEY, "configured")]).expect("valid explicit env");
    assert_eq!(env.get(KEY).as_deref(), Some("configured"));

    let vm = Vm::start_blocking(VmConfig::new().native_only().beam_environment(env))
        .expect("start VM with explicit BeamEnvironment");
    assert_eq!(std::env::var(KEY), Err(std::env::VarError::NotPresent));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);

    let empty = BeamEnvironment::empty();
    assert_eq!(empty.get("PATH"), None);
    let vm_empty = Vm::start_blocking(VmConfig::new().native_only().beam_environment(empty))
        .expect("start VM with empty BeamEnvironment");
    assert_eq!(vm_empty.stop_blocking(), ShutdownOutcome::Drained);

    if let Ok(host_path) = std::env::var("PATH") {
        let snap = BeamEnvironment::host_snapshot();
        assert_eq!(snap.get("PATH").as_deref(), Some(host_path.as_str()));
    }
}
