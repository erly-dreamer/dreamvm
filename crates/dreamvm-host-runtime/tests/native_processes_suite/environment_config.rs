//! Public embedding tests for the VM-owned `BeamEnvironment`.

use dreamvm_host_runtime::{BeamEnvironment, ShutdownOutcome, Vm, VmConfig};

const KEY: &str = "DREAMVM_EMBED_ENVIRONMENT_CONFIG_7D3A";

#[test]
fn vm_config_controls_beam_environment_isolation() {
    let host_marker = std::env::var(KEY).ok();

    let env = BeamEnvironment::from_pairs([(KEY, "configured")]).expect("valid explicit env");
    assert_eq!(env.get(KEY).as_deref(), Some("configured"));

    let vm = Vm::start_blocking(VmConfig::new().native_only().beam_environment(env))
        .expect("start VM with explicit BeamEnvironment");
    // The supplied store must reach the VM, not just leave the host alone.
    assert_eq!(
        dreamvm_host_runtime::internal_seams::node_core(vm.node())
            .env_store()
            .get(KEY)
            .as_deref(),
        Some(std::ffi::OsStr::new("configured")),
        "boot installs the explicit BeamEnvironment into the VM's env store",
    );
    assert_eq!(std::env::var(KEY).ok(), host_marker);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);

    let empty = BeamEnvironment::empty();
    assert_eq!(empty.get("PATH"), None);
    let vm_empty = Vm::start_blocking(VmConfig::new().native_only().beam_environment(empty))
        .expect("start VM with empty BeamEnvironment");
    assert!(
        dreamvm_host_runtime::internal_seams::node_core(vm_empty.node())
            .env_store()
            .snapshot()
            .is_empty(),
        "an empty BeamEnvironment leaves the VM's env store empty",
    );
    assert_eq!(vm_empty.stop_blocking(), ShutdownOutcome::Drained);

    // `BeamEnvironment::get` renders lossily, so compare the lossy host value.
    let snap = BeamEnvironment::host_snapshot();
    match std::env::var_os("PATH") {
        Some(host_path) => assert_eq!(
            snap.get("PATH").as_deref(),
            Some(host_path.to_string_lossy().as_ref()),
        ),
        None => assert_eq!(snap.get("PATH"), None),
    }
}
