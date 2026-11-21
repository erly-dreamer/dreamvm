//! A Rust process holds a `global` name through OTP's own `global.beam`, the
//! only `global` authority: the name server registers the Rust pid, refuses a
//! second holder, and releases the name when the holder exits, as it does for
//! a BEAM process.

#![cfg(feature = "beam")]

use std::time::{Duration, Instant};

use dreamvm_host_runtime::{ProcessHandle, ProcessSpec, ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::{Atom, Pid};

const TIMEOUT: Duration = Duration::from_secs(10);

fn idle_process(vm: &Vm) -> ProcessHandle {
    vm.node()
        .spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            let _ = ctx.recv::<OwnedTerm>();
            Ok(())
        }))
        .expect("Rust process starts")
}

#[test]
fn a_rust_process_holds_a_global_name_until_it_exits() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .start_application("kernel"),
    )
    .expect("VM boots kernel, which starts global_name_server");
    let node = vm.node();
    let name = OwnedTerm::from_atom(atom("rust_singleton"));
    let register = |holder: &ProcessHandle| -> Atom {
        let pid = OwnedTerm::encode(&holder.pid()).expect("pid encodes");
        node.eval_blocking("global", "register_name", &[name.clone(), pid], TIMEOUT)
            .expect("global:register_name/2")
    };

    let holder = idle_process(&vm);
    let rival = idle_process(&vm);
    assert_eq!(register(&holder), atom("yes"));
    assert_eq!(register(&rival), atom("no"));
    let found: Pid = node
        .eval_blocking(
            "global",
            "whereis_name",
            std::slice::from_ref(&name),
            TIMEOUT,
        )
        .expect("global:whereis_name/1");
    assert_eq!(found, holder.pid());

    // The name server monitors the holder, so its exit frees the name.
    node.send_blocking(&holder, atom("stop"))
        .expect("stop sent");
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let found: OwnedTerm = node
            .eval_blocking(
                "global",
                "whereis_name",
                std::slice::from_ref(&name),
                TIMEOUT,
            )
            .expect("global:whereis_name/1");
        if found.as_atom() == Some(atom("undefined")) {
            break;
        }
        assert!(Instant::now() < deadline, "global kept the exited holder");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(register(&rival), atom("yes"));

    node.send_blocking(&rival, atom("stop")).expect("stop sent");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
