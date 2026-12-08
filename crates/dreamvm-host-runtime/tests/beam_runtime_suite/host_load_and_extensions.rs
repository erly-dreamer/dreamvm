//! `Node::load_beam_bytes_blocking` and its async twin answer every way a load can end, and a VM's
//! extensions live exactly as long as the VM.
//!
//! `load_gate`'s `on_load` function reports its pid through the VM's [`Gate`] extension and
//! then waits for the atom it returns, so each test decides when a load finishes.

use std::future::Future as _;
use std::pin::pin;
use std::process::Command;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, LazyLock, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use dreamvm_bif_macro::bif;
use dreamvm_core_bif::{BifErr, BifRet, BifVal, CoreBifEnv, ExtensionError};
use dreamvm_host_runtime::{
    EvalError, ShutdownOutcome, Vm, VmConfig, VmIsolate, VmIsolateConfig, atom,
};
use dreamvm_nif::core_codec::OwnedTerm;
use dreamvm_test_toolchain::{OtpInstallation, output_bounded};
use erly_symbols::{Atom, Pid};

const TIMEOUT: Duration = Duration::from_secs(30);

struct Gate(Mutex<Sender<()>>);

/// `load_gate_native:started()` tells the test that `on_load` runs.
#[bif(raw, module = "load_gate_native", name = "started", arity = 0)]
fn started<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(gate) = env.extension::<Gate>() else {
        return BifRet::err(BifErr::BadArg);
    };
    let _ = gate.0.lock().expect("gate").send(());
    match env.intern_atom_val("ok") {
        Ok(ok) => BifRet::ok(ok),
        Err(err) => BifRet::err(err),
    }
}

fn compile(module: &str, source: &str) -> Vec<u8> {
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(format!("{module}.erl"));
    std::fs::write(&path, source).expect("write source");
    let mut erlc = Command::new(otp.executable("erlc").expect("erlc path"));
    erlc.arg("-o").arg(dir.path()).arg(&path);
    let out = output_bounded(&mut erlc, TIMEOUT);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    std::fs::read(dir.path().join(format!("{module}.beam"))).expect("read beam")
}

static GATED: LazyLock<Vec<u8>> = LazyLock::new(|| {
    compile(
        "load_gate",
        r"
-module(load_gate).
-on_load(init/0).
-export([hello/0]).

init() ->
    true = register(load_gate_owner, self()),
    ok = load_gate_native:started(),
    receive Answer -> Answer end.

hello() -> world.
",
    )
});

static HELD: LazyLock<Vec<u8>> = LazyLock::new(|| {
    compile(
        "load_held",
        r"
-module(load_held).
-export([hold/0]).

hold() -> spawn(fun() -> receive stop -> ok end end).
",
    )
});

fn gated_vm() -> (Vm, Receiver<()>) {
    let (tx, rx) = channel();
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let config = VmConfig::new()
        .library_dir(otp.root().join("lib"))
        .drain_timeout(Duration::ZERO)
        .with_extension_arc(Arc::new(Gate(Mutex::new(tx))));
    (Vm::start_blocking(config).expect("VM boots"), rx)
}

fn release_on_load(vm: &Vm) {
    vm.node()
        .send_blocking("load_gate_owner", atom("ok"))
        .expect("release on_load");
}

/// A call from BEAM code waits for the first load of its module. `eval_blocking` itself asks
/// `code:ensure_loaded/1` first, which does not.
fn assert_gate_loads(vm: &Vm) {
    let hello: Atom = vm
        .node()
        .eval_blocking(
            "erlang",
            "apply",
            (atom("load_gate"), atom("hello"), OwnedTerm::nil()),
            TIMEOUT,
        )
        .expect("the module answers");
    assert_eq!(hello, atom("world"));
}

#[track_caller]
fn assert_raised<T: std::fmt::Debug>(result: &Result<T, EvalError>, expected: &'static str) {
    assert!(
        matches!(
            result,
            Err(EvalError::Raised { reason, .. }) if reason.as_atom() == Some(atom(expected))
        ),
        "expected {expected}, got {result:?}"
    );
}

#[test]
fn load_beam_bytes_needs_no_tokio_runtime_of_its_own() {
    let (vm, gate) = gated_vm();
    let node = vm.node();
    {
        let mut load = pin!(node.load_beam_bytes(&GATED));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(load.as_mut().poll(&mut cx).is_pending());
        gate.recv_timeout(TIMEOUT).expect("on_load starts");

        // A second image is refused while the first one's `on_load` function runs.
        assert_raised(&node.load_beam_bytes_blocking(&GATED), "pending_on_load");

        release_on_load(&vm);
        assert_gate_loads(&vm);
    }

    // This runtime has no timer.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    assert_eq!(
        runtime
            .block_on(node.load_beam_bytes(&HELD))
            .expect("the module loads"),
        atom("load_held")
    );
    assert_raised(
        &runtime.block_on(node.load_beam_bytes(b"no beam")),
        "badfile",
    );
    assert_raised(&node.load_beam_bytes_blocking(b"no beam"), "badfile");
    let _ = vm.stop_blocking();
}

#[test]
#[should_panic(expected = "cannot call a DREAM *_blocking API directly")]
fn load_beam_bytes_blocking_rejects_current_thread_runtime() {
    let (vm, _gate) = gated_vm();
    let node = vm.node();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    let _ = runtime.block_on(async { node.load_beam_bytes_blocking(&HELD) });
}

#[test]
fn load_beam_bytes_reports_old_code_in_use() {
    let (vm, _gate) = gated_vm();
    let node = vm.node();
    node.load_beam_bytes_blocking(&HELD).expect("first load");
    let _holder: Pid = node
        .eval_blocking::<_>("load_held", "hold", (), TIMEOUT)
        .expect("a process holds the first generation");
    node.load_beam_bytes_blocking(&HELD).expect("second load");
    assert_raised(&node.load_beam_bytes_blocking(&HELD), "not_purged");
    let _ = vm.stop_blocking();
}

#[test]
fn load_beam_future_dropped_mid_load_still_loads() {
    let (vm, gate) = gated_vm();
    let node = vm.node();
    let mut load = Box::pin(node.load_beam_bytes(&GATED));
    let polled = load.as_mut().poll(&mut Context::from_waker(Waker::noop()));
    assert!(matches!(polled, Poll::Pending));
    gate.recv_timeout(TIMEOUT).expect("on_load starts");
    // Returns although `on_load` is still waiting.
    drop(load);
    release_on_load(&vm);
    assert_gate_loads(&vm);
    let _ = vm.stop_blocking();
}

#[test]
fn load_beam_bytes_reports_a_vm_that_stops_mid_load() {
    let (vm, gate) = gated_vm();
    let node = vm.node().clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    let blocked = {
        let node = node.clone();
        std::thread::spawn(move || node.load_beam_bytes_blocking(&GATED))
    };
    gate.recv_timeout(TIMEOUT).expect("on_load starts");
    let _ = vm.stop_blocking();
    let loaded = blocked.join().expect("loading thread");
    assert!(matches!(loaded, Err(EvalError::VmStopped)), "{loaded:?}");
    let loaded = node.load_beam_bytes_blocking(&GATED);
    assert!(matches!(loaded, Err(EvalError::VmStopped)), "{loaded:?}");
    let loaded = runtime.block_on(node.load_beam_bytes(&GATED));
    assert!(matches!(loaded, Err(EvalError::VmStopped)), "{loaded:?}");
}

/// Reports its own drop.
struct Dropped(Mutex<Sender<()>>);

impl Dropped {
    fn new() -> (Self, Receiver<()>) {
        let (tx, rx) = channel();
        (Self(Mutex::new(tx)), rx)
    }
}

impl Drop for Dropped {
    fn drop(&mut self) {
        let _ = self.0.get_mut().expect("drop report").send(());
    }
}

#[test]
fn extension_is_dropped_by_stop_and_refused_afterwards() {
    let (dropped, drops) = Dropped::new();
    let vm =
        Vm::start_blocking(VmConfig::new().with_extension_arc(Arc::new(7_u64))).expect("VM boots");
    let node = vm.node().clone();
    node.insert_extension(dropped).expect("VM runs");
    // `init` can use the VM's extensions itself.
    let text = node
        .get_or_insert_extension_with(|| node.extension::<u64>().expect("seed").to_string())
        .expect("VM runs");
    assert_eq!(*text, "7");
    assert_eq!(node.remove_extension::<u64>().as_deref(), Some(&7));
    assert!(node.extension::<u64>().is_none());
    assert!(drops.try_recv().is_err());

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    drops.try_recv().expect("dropped before the stop returned");
    assert!(node.extension::<String>().is_none());
    assert_eq!(node.insert_extension(1_u8), Err(ExtensionError::VmStopped));
    assert_eq!(
        node.insert_extension_arc(Arc::new(1_u8)),
        Err(ExtensionError::VmStopped)
    );
    assert_eq!(
        node.get_or_insert_extension_with(|| -> u8 { unreachable!("the VM has stopped") }),
        Err(ExtensionError::VmStopped)
    );
}

#[test]
fn extension_is_dropped_when_the_vm_stops_itself() {
    let (dropped, drops) = Dropped::new();
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_extension_arc(Arc::new(dropped)),
    )
    .expect("VM boots");
    // The VM can stop before the call's own reply arrives.
    let _: Result<Atom, _> =
        vm.node()
            .eval_blocking("init", "stop", &[OwnedTerm::from_i64(0)], TIMEOUT);
    drops.recv_timeout(TIMEOUT).expect("the VM stops itself");
    assert_eq!(
        vm.node().insert_extension(1_u8),
        Err(ExtensionError::VmStopped)
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Halted { status: 0 });
}

#[test]
fn extension_reaches_an_isolates_on_load_and_is_dropped_by_its_stop() {
    let (tx, gate) = channel();
    let (dropped, drops) = Dropped::new();
    let module = compile(
        "load_seen",
        "-module(load_seen).\n-on_load(init/0).\ninit() -> load_gate_native:started().\n",
    );
    let vm = VmIsolate::builder()
        .with_extension_arc(Arc::new(Gate(Mutex::new(tx))))
        .with_beam_module(module, "load_seen")
        .build()
        .expect("isolate boots");
    gate.try_recv().expect("on_load found the extension");
    vm.insert_extension(dropped).expect("isolate runs");
    assert!(vm.extension::<Dropped>().is_some());
    let _ = vm.stop_with_timeout(TIMEOUT);
    drops.try_recv().expect("dropped before the stop returned");
}

#[test]
fn extension_schema_keys_are_checked_by_the_node() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node().clone();
    let schema = node
        .pin_atom_map_schema(&[atom("x"), atom("y")])
        .expect("two keys");
    assert_eq!(schema.len(), 2);
    assert_raised(&node.pin_atom_map_schema(&[]), "badarg");
    assert_raised(&node.pin_atom_map_schema(&[atom("x"), atom("x")]), "badarg");
    let many: Vec<Atom> = (0..33)
        .map(|i| Atom::from_utf8(format!("key_{i}").as_bytes()).expect("atom"))
        .collect();
    assert_raised(&node.pin_atom_map_schema(&many), "system_limit");
    let _ = vm.stop_blocking();
    assert!(matches!(
        node.pin_atom_map_schema(&[atom("x")]),
        Err(EvalError::VmStopped)
    ));
}

#[test]
fn boot_image_restore_delivers_extensions_to_on_load() {
    let (tx, gate) = channel();
    let module = compile(
        "load_seen",
        "-module(load_seen).\n-on_load(init/0).\ninit() -> load_gate_native:started().\n",
    );
    let mut base = VmIsolate::with_config(VmIsolateConfig {
        schedulers: 1,
        multi_threaded: false,
        ..VmIsolateConfig::default()
    });
    let image = Arc::new(
        base.capture_snapshot_before_listen()
            .expect("capture boot image"),
    );
    drop(base);
    let restored = VmIsolate::builder()
        .boot_image(image)
        .with_extension_arc(Arc::new(Gate(Mutex::new(tx))))
        .with_beam_module(module, "load_seen")
        .build()
        .expect("restore with extension and on_load module");
    gate.try_recv()
        .expect("on_load must find the extension on a boot-image restore");
    let _ = restored.stop_with_timeout(TIMEOUT);
}
