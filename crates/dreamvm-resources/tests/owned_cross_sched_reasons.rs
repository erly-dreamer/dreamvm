//! Selected cross-scheduler exit and monitor-down reason ownership.

#![cfg(feature = "term-heap-kernel-migration")]

use dreamvm_resources::cross_sched::{Channel, CrossSchedMonitorObject, CrossSchedSignal};
use dreamvm_term::{OwnedTerm, Pid, Ref};
use erly_symbols::{Atom, Pid as ErlPid, Ref as ErlRef};

fn pid(id: u32) -> Pid {
    Pid::external(ErlPid::new(Atom::known("peer@host"), id, 0, 1))
}

#[test]
fn exit_and_down_reasons_cross_fifo_under_immutable_owners() {
    let target = pid(1);
    let source = pid(2);
    let mref = Ref::external(ErlRef::new(Atom::known("peer@host"), 1, &[7]).unwrap());
    let exit_reason = OwnedTerm::portable_atom(Atom::known("boom"));
    let down_reason = OwnedTerm::portable_atom(Atom::known("shutdown"));
    let (sender, receiver) = Channel::new();

    sender.send(CrossSchedSignal::Exit {
        target: target.clone(),
        from: source.clone(),
        reason: exit_reason,
        link_exit: true,
        priority: false,
    });
    sender.send(CrossSchedSignal::MonitorDown {
        target,
        mref,
        object: CrossSchedMonitorObject::Pid(source),
        reason: down_reason,
    });

    let mut drained = receiver.drain().into_iter();
    match drained.next().expect("exit is first") {
        CrossSchedSignal::Exit { reason, .. } => {
            assert_eq!(reason.as_portable_atom().map(Atom::as_str), Some("boom"))
        }
        _ => panic!("first envelope must remain the exit"),
    }
    match drained.next().expect("down is second") {
        CrossSchedSignal::MonitorDown { reason, .. } => assert_eq!(
            reason.as_portable_atom().map(Atom::as_str),
            Some("shutdown")
        ),
        _ => panic!("second envelope must remain the monitor DOWN"),
    }
    assert!(drained.next().is_none());
}
