#![cfg(feature = "beam")]

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::SchedulerRuntimeService;
use dreamvm_sched::Scheduler;
use dreamvm_term::NodeIdentityReservation;
use erly_symbols::{NodeName, Pid as ErlPid, Ref as ErlRef};

#[allow(dead_code)]
pub(crate) struct NoopRuntimeService;

impl SchedulerRuntimeService for NoopRuntimeService {
    fn drive(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {}

    fn begin_shutdown(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {}

    fn finish_shutdown(
        self: Box<Self>,
        _scheduler: &mut Scheduler,
        _runtime: &tokio::runtime::Handle,
    ) {
    }
}

#[allow(dead_code)]
pub(crate) fn scheduler_on_node(
    atom_table: AtomTable,
    bif_table: BifTable,
    node: Option<&str>,
) -> Scheduler {
    let reservation = node.map(|node| {
        NodeIdentityReservation::select(NodeName::parse(node).expect("test node name is valid"), 0)
    });
    scheduler_with_reservation(atom_table, bif_table, reservation)
}

#[allow(dead_code)]
pub(crate) fn scheduler_on_node_creation(
    atom_table: AtomTable,
    bif_table: BifTable,
    node: Option<(&str, u32)>,
) -> Scheduler {
    let reservation = node.map(|(node, creation)| {
        NodeIdentityReservation::exact(
            NodeName::parse(node).expect("test node name is valid"),
            creation,
        )
        .expect("explicit test node identity is not already live")
    });
    scheduler_with_reservation(atom_table, bif_table, reservation)
}

fn scheduler_with_reservation(
    atom_table: AtomTable,
    bif_table: BifTable,
    reservation: Option<NodeIdentityReservation>,
) -> Scheduler {
    let scheduler = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    let Some(mut reservation) = reservation else {
        return scheduler;
    };
    let domain = scheduler.vm_identity_domain();
    let incarnation = domain
        .begin_distribution_incarnation()
        .expect("test scheduler reserves its distribution incarnation");
    domain
        .activate_distribution(&incarnation, &mut reservation)
        .expect("test scheduler activates its reserved named identity");
    scheduler
}

#[allow(dead_code)]
pub(crate) fn local_pid(scheduler: &Scheduler, pid: ErlPid) -> dreamvm_term::Pid {
    scheduler
        .vm_identity_domain()
        .classify_pid(pid, None)
        .expect("test pid belongs to its scheduler identity")
}

#[allow(dead_code)]
pub(crate) fn local_ref(scheduler: &Scheduler, reference: ErlRef) -> dreamvm_term::Ref {
    scheduler
        .vm_identity_domain()
        .classify_ref(reference, None)
        .expect("test reference belongs to its scheduler identity")
}
