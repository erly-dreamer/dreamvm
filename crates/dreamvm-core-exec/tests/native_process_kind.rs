#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_panics_doc)]

//! The native view a `PidSlotDirectory` publishes for `dreamvm:native_info`: kind and
//! park state of every live native process, BEAM processes excluded, plus the type
//! name recorded for children started from BEAM.

use std::process::Command;
use std::sync::Arc;

use dreamvm_core_actor::{
    CallAction, CastAction, FiberCoroutine, FiberCtx, FiberStep, GenCallFrom, NativeKind,
    NativePending, NativeProcess, ServiceCtx, TypedGenServer,
};
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_word::{AtomTable, RawWord};

const PEER_SRC: &str = "-module(native_kind_peer).\n\
-export([park/0]).\n\
park() -> receive stop -> ok end.\n";

struct IdleService;

impl TypedGenServer for IdleService {
    type CallReq = i64;
    type CallReply = i64;
    type CastMsg = i64;

    fn handle_call(
        &mut self,
        _: &GenCallFrom,
        req: i64,
        _: &mut ServiceCtx<'_>,
    ) -> CallAction<i64> {
        CallAction::Reply(req)
    }

    fn handle_cast(&mut self, _: i64, _: &mut ServiceCtx<'_>) -> CastAction {
        CastAction::Continue
    }
}

/// Waits for messages forever.
struct ReceivingFiber;

impl FiberCoroutine for ReceivingFiber {
    fn resume(&mut self, _: &mut FiberCtx<'_>) -> FiberStep {
        FiberStep::WaitRecv
    }
}

/// Parks its Rust home under a same-pid BEAM apply that never returns.
struct ApplyingFiber;

impl FiberCoroutine for ApplyingFiber {
    fn resume(&mut self, _: &mut FiberCtx<'_>) -> FiberStep {
        FiberStep::ApplyBeam {
            mod_name: "native_kind_peer".to_owned(),
            fun_name: "park".to_owned(),
            args: Vec::new(),
            catch_exceptions: true,
            unread: Vec::new(),
        }
    }
}

fn peer_beam() -> Vec<u8> {
    let dir = std::env::temp_dir().join(format!("dreamvm_native_kind_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("native_kind_peer.erl");
    std::fs::write(&src, PEER_SRC).unwrap();
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    let status = Command::new(otp.executable("erlc").expect("erlc executable"))
        .arg("-o")
        .arg(&dir)
        .arg(&src)
        .stdin(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "erlc must compile native_kind_peer.erl");
    let bytes = std::fs::read(dir.join("native_kind_peer.beam")).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    bytes
}

#[test]
fn live_native_processes_report_kind_park_state_and_type_name() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    cs.register_module(load_beam_module(&peer_beam(), &atoms).unwrap());
    let mut sim = SimCluster::with_code_and_atoms(2, 7, Arc::new(cs), Arc::clone(&atoms));

    let service = sim.spawn_service(IdleService);
    let receiving = sim.spawn_fiber(ReceivingFiber);
    let applying = sim.spawn_fiber(ApplyingFiber);
    let beam = sim.spawn_beam_mfa("native_kind_peer", "park", &[]);
    let type_atom = atoms.intern("idle_service");
    sim.dir.set_native_type_name(service, type_atom);
    sim.run_until_quiescent(32, 10_000);

    let native = |pid: RawWord, kind, pending, type_name| {
        let actual = sim.dir.native_process(pid).expect("live native");
        NativeProcess {
            pid,
            kind,
            pending,
            type_name,
            origin_slot: actual.origin_slot,
            vm_heap_bytes: actual.vm_heap_bytes,
            queue_depth: actual.queue_depth,
        }
    };
    let mut expected = vec![
        native(
            service,
            NativeKind::RustService,
            NativePending::Await,
            Some(type_atom),
        ),
        native(receiving, NativeKind::RustFiber, NativePending::Await, None),
        native(applying, NativeKind::RustFiber, NativePending::Trap, None),
    ];
    expected.sort_by_key(|p| p.pid.as_pid().map(|(sched, _, slot)| (sched, slot)));
    assert_eq!(sim.dir.native_processes(), expected);
    for process in &expected {
        assert_eq!(sim.dir.native_process(process.pid), Some(*process));
    }
    assert!(sim.dir.is_alive(beam));
    assert_eq!(
        sim.dir.native_process(beam),
        None,
        "a BEAM process is not native"
    );

    // An exited native process leaves the view, name included.
    sim.dir.release_pid(service);
    assert_eq!(sim.dir.native_process(service), None);
    assert!(!sim.dir.native_processes().iter().any(|p| p.pid == service));
}
