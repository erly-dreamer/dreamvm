//! A Rust process joins `pg` groups through OTP's own `pg.beam`, the only `pg`
//! authority: the scope records the Rust pid, answers `get_members/2` with it,
//! and drops it when the process exits, as it does for a BEAM process.

#![cfg(feature = "beam")]

use std::time::{Duration, Instant};

use dreamvm_host_runtime::{ProcessSpec, ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::{Atom, Pid};

const TIMEOUT: Duration = Duration::from_secs(10);

fn boot() -> Vm {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    Vm::start_blocking(VmConfig::new().library_dir(otp.root().join("lib")))
        .expect("VM boots with OTP on the code path")
}

#[test]
fn a_rust_process_is_a_pg_member_until_it_exits() {
    let vm = boot();
    let node = vm.node();
    let scope = OwnedTerm::from_atom(atom("rust_scope"));
    let group = OwnedTerm::from_atom(atom("workers"));
    let members = || -> Vec<Pid> {
        node.eval_blocking(
            "pg",
            "get_members",
            &[scope.clone(), group.clone()],
            TIMEOUT,
        )
        .expect("pg:get_members/2")
    };

    let _scope: OwnedTerm = node
        .eval_blocking("pg", "start", std::slice::from_ref(&scope), TIMEOUT)
        .expect("pg:start/1");
    let member = node
        .spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            let _ = ctx.recv::<OwnedTerm>();
            Ok(())
        }))
        .expect("member starts");
    let pid = OwnedTerm::encode(&member.pid()).expect("pid encodes");
    let joined: Atom = node
        .eval_blocking("pg", "join", &[scope.clone(), group.clone(), pid], TIMEOUT)
        .expect("pg:join/3");
    assert_eq!(joined, atom("ok"));
    assert_eq!(members(), vec![member.pid()]);

    // The scope monitors its members, so the exit removes the Rust pid.
    node.send_blocking(&member, atom("stop"))
        .expect("stop sent");
    let deadline = Instant::now() + TIMEOUT;
    while !members().is_empty() {
        assert!(Instant::now() < deadline, "pg kept the exited Rust member");
        std::thread::sleep(Duration::from_millis(10));
    }

    // `pg:start/1` left the scope unsupervised; stop it so the VM drains.
    let stopped: Atom = node
        .eval_blocking("gen_server", "stop", &[scope], TIMEOUT)
        .expect("gen_server:stop/1");
    assert_eq!(stopped, atom("ok"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
