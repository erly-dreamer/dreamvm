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
    scheduler_on_node_creation(atom_table, bif_table, node.map(|node| (node, 0)))
}

#[allow(dead_code)]
pub(crate) fn scheduler_on_node_creation(
    atom_table: AtomTable,
    bif_table: BifTable,
    node: Option<(&str, u32)>,
) -> Scheduler {
    let scheduler = Scheduler::new(atom_table, bif_table);
    let Some((node, creation)) = node else {
        return scheduler;
    };
    let domain = scheduler.vm_identity_domain();
    let incarnation = domain
        .begin_distribution_incarnation()
        .expect("test scheduler reserves its distribution incarnation");
    let mut reservation = NodeIdentityReservation::exact(
        NodeName::parse(node).expect("test node name is valid"),
        creation,
    )
    .expect("test node identity is not already live");
    domain
        .activate_distribution(&incarnation, &mut reservation)
        .expect("test scheduler activates its named identity");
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
