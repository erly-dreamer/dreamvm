//! Loom concurrency test for AsyncBifVmState and pid attribution.
//!
//! Activated by `cfg(loom)`; not compiled or run during normal `cargo test`.
//! To run:
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources --test loom_async_bif
//! ```

#![cfg(loom)]

use dreamvm_resources::async_bif::{
    AsyncBifVmState, clear_current_pid, clear_current_vm_state, clear_slot_pid_only, current_pid,
    owning_pid_attribution, set_current_pid, set_current_vm_state, set_slot_pid_only,
};
use dreamvm_term::Pid;
use erly_symbols::Atom;
use loom::sync::Arc;

fn test_pid(n: u32) -> Pid {
    let node = Atom::from_utf8(b"nonode@nohost").expect("atom");
    Pid::external(erly_symbols::Pid::new(node, n, 0, 0))
}

#[test]
fn shared_vm_state_concurrent_pid_and_slot_attribution() {
    loom::model(|| {
        let vm = Arc::new(AsyncBifVmState::new());

        let vm_1 = Arc::clone(&vm);
        let h_1 = loom::thread::spawn(move || {
            set_current_vm_state(Arc::clone(&vm_1));
            let p1 = test_pid(1);

            // Exercise set_slot_pid_only, owning_pid_attribution, and is_executing
            set_slot_pid_only(&vm_1, p1.clone());
            assert_eq!(owning_pid_attribution(), Some(p1.clone()));
            assert!(vm_1.is_executing());
            clear_slot_pid_only(&vm_1);

            // Exercise module-level set_current_pid, current_pid, and clear_current_pid
            set_current_pid(p1.clone());
            let _ = current_pid();
            clear_current_pid();

            // Exercise AsyncBifVmState methods directly
            vm_1.set_current_pid(p1.clone());
            let _ = vm_1.current_pid();
            assert!(vm_1.is_executing());
            vm_1.clear_current_pid();

            clear_current_vm_state();
            assert_eq!(owning_pid_attribution(), None);
        });

        let vm_2 = Arc::clone(&vm);
        let h_2 = loom::thread::spawn(move || {
            set_current_vm_state(Arc::clone(&vm_2));
            let p2 = test_pid(2);

            set_slot_pid_only(&vm_2, p2.clone());
            assert_eq!(owning_pid_attribution(), Some(p2.clone()));
            assert!(vm_2.is_executing());
            clear_slot_pid_only(&vm_2);

            set_current_pid(p2.clone());
            let _ = current_pid();
            clear_current_pid();

            vm_2.set_current_pid(p2.clone());
            let _ = vm_2.current_pid();
            let _ = vm_2.is_executing();
            vm_2.clear_current_pid();

            clear_current_vm_state();
            assert_eq!(owning_pid_attribution(), None);
        });

        h_1.join().unwrap();
        h_2.join().unwrap();

        assert_eq!(vm.current_pid(), None);
        assert!(!vm.is_executing());
    });
}
