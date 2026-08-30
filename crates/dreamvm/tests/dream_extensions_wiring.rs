//! Construction wiring for the `dream_extensions` capability (ADR 0037).
//!
//! Proves the default-off invariant at the VM-construction boundary: a default
//! `Vm` builds a persistent scheduler whose `VmSettings` has extensions OFF (so
//! the VM is OTP-faithful), and `Vm::enable_dream_extensions` threads the flag
//! all the way to that scheduler's `VmSettings` -- the runtime slot the crypto
//! extension paths read. The behavioural half (that the flag gates `aes_ofb`) is
//! proven in `dreamvm-bif-crypto`'s `aes_ofb_dream_extension.rs`.

use dreamvm::Vm;

#[test]
fn default_vm_builds_scheduler_with_extensions_off() {
    let vm = Vm::new();
    let scheduler = vm
        .build_persistent_scheduler()
        .expect("scheduler seed activation");
    assert!(
        !scheduler
            .vm_registries()
            .settings
            .dream_extensions_enabled(),
        "a default VM must build a scheduler with dream_extensions OFF (OTP-faithful)"
    );
}

#[test]
fn enable_dream_extensions_threads_to_scheduler_settings() {
    let mut vm = Vm::new();
    vm.enable_dream_extensions();
    let scheduler = vm
        .build_persistent_scheduler()
        .expect("scheduler seed activation");
    assert!(
        scheduler
            .vm_registries()
            .settings
            .dream_extensions_enabled(),
        "Vm::enable_dream_extensions must set the built scheduler's VmSettings flag"
    );
}
