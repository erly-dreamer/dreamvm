//! An embedded VM's `init` answers OTP's init protocol from `VmConfig`.

#![cfg(feature = "beam")]

use std::time::{Duration, Instant};

use dreamvm_host_runtime::{ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(10);

fn boot(config: VmConfig) -> Vm {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    Vm::start_blocking(config.library_dir(otp.root().join("lib"))).expect("VM boots")
}

fn init<R: for<'a> dreamvm_nif::core_codec::BeamDecode<'a>>(
    vm: &Vm,
    function: &str,
    args: &[OwnedTerm],
) -> R {
    vm.node()
        .eval_blocking("init", function, args, TIMEOUT)
        .unwrap_or_else(|e| panic!("init:{function} answers: {e}"))
}

fn text(charlist: &[i64]) -> String {
    charlist
        .iter()
        .map(|&c| char::from_u32(u32::try_from(c).expect("codepoint")).expect("char"))
        .collect()
}

#[test]
fn init_answers_from_the_configured_arguments() {
    let vm = boot(
        VmConfig::new()
            .argument(atom("sname"), ["alpha"])
            .argument(atom("pa"), ["/x", "/y"])
            .argument(atom("pa"), ["/z"])
            .argument(atom("detached"), Vec::<String>::new())
            .plain_arguments(["one", "two"]),
    );

    // Values come back as charlists, every occurrence in order.
    let (tag, pa): (Atom, Vec<Vec<Vec<i64>>>) =
        init(&vm, "get_argument", &[OwnedTerm::from_atom(atom("pa"))]);
    assert_eq!(tag, atom("ok"));
    let pa: Vec<Vec<String>> = pa
        .iter()
        .map(|values| values.iter().map(|v| text(v)).collect())
        .collect();
    assert_eq!(pa, [vec!["/x", "/y"], vec!["/z"]]);
    let missing: Atom = init(&vm, "get_argument", &[OwnedTerm::from_atom(atom("nope"))]);
    assert_eq!(missing, atom("error"));
    // User flags follow the system flags erlexec would pass.
    let all: Vec<(Atom, Vec<Vec<i64>>)> = init(&vm, "get_arguments", &[]);
    let user: Vec<&Atom> = all[all.len() - 4..].iter().map(|(flag, _)| flag).collect();
    assert_eq!(
        user,
        [&atom("sname"), &atom("pa"), &atom("pa"), &atom("detached")]
    );
    assert_eq!(all[all.len() - 1], (atom("detached"), Vec::new()));
    let plain: Vec<Vec<i64>> = init(&vm, "get_plain_arguments", &[]);
    assert_eq!(
        plain.iter().map(|a| text(a)).collect::<Vec<_>>(),
        ["one", "two"]
    );

    // No boot script ran, so the system counts as started.
    let status: (Atom, Atom) = init(&vm, "get_status", &[]);
    assert_eq!(status, (atom("started"), atom("started")));

    // OTP library code that consults init runs: the scanner asks erl_features.
    let src: Vec<i64> = "ok.".chars().map(|c| i64::from(u32::from(c))).collect();
    let scanned: (Atom, OwnedTerm, OwnedTerm) = vm
        .node()
        .eval_blocking("erl_scan", "string", &[src], TIMEOUT)
        .expect("erl_scan runs");
    assert_eq!(scanned.0, atom("ok"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn init_stop_halts_the_vm_with_its_status() {
    let vm = boot(VmConfig::new());
    // The halt may stop the VM before the eval's own `ok` reply arrives.
    let reply: Result<Atom, _> =
        vm.node()
            .eval_blocking("init", "stop", &[OwnedTerm::from_i64(3)], TIMEOUT);
    assert!(
        matches!(&reply, Ok(ok) if ok == &atom("ok"))
            || matches!(reply, Err(dreamvm_host_runtime::EvalError::VmStopped)),
        "{reply:?}"
    );
    let node = vm.node().clone();
    let deadline = Instant::now() + TIMEOUT;
    while node.make_ref().is_ok() {
        assert!(Instant::now() < deadline, "init:stop stops the VM");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Halted { status: 3 });
}

#[test]
fn an_unconfigured_vm_answers_like_erl_with_no_arguments() {
    let vm = boot(VmConfig::new());
    // erlexec passes -root, -bindir, -progname, and -home (when HOME is set);
    // with no terminal the VM selects DREAM's I/O server as `user`.
    let all: Vec<(Atom, Vec<Vec<i64>>)> = init(&vm, "get_arguments", &[]);
    let flags: Vec<&str> = all.iter().map(|(flag, _)| flag.as_str()).collect();
    let expected: Vec<&str> = if std::env::var_os("HOME").is_some() {
        vec!["root", "bindir", "progname", "home", "user"]
    } else {
        vec!["root", "bindir", "progname", "user"]
    };
    assert_eq!(flags, expected);
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let (tag, root): (Atom, Vec<Vec<Vec<i64>>>) =
        init(&vm, "get_argument", &[OwnedTerm::from_atom(atom("root"))]);
    assert_eq!(tag, atom("ok"));
    assert_eq!(
        std::path::Path::new(&text(&root[0][0])).canonicalize().ok(),
        otp.root().canonicalize().ok()
    );
    let missing: Atom = init(&vm, "get_argument", &[OwnedTerm::from_atom(atom("sname"))]);
    assert_eq!(missing, atom("error"));
    let plain: Vec<OwnedTerm> = init(&vm, "get_plain_arguments", &[]);
    assert!(plain.is_empty());
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
