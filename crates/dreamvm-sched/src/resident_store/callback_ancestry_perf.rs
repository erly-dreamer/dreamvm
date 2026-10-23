// Structural ancestry controls over real Task banks and exact parked homes.
// No callback or fiber execution is simulated or reported as throughput.
use super::*;
use crate::spawn_child::ChildExecutionKind;
use crate::task::{ProcessApplyHome, ProcessApplyParent};
use dreamvm_rust_process::{DriveOutcome, DriveRustProcess, ExitDisposition};
use std::sync::atomic::AtomicUsize;

struct UnenteredHost {
    pid: Pid,
    drops: Arc<AtomicUsize>,
}
impl Drop for UnenteredHost {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::Relaxed);
    }
}
impl DriveRustProcess for UnenteredHost {
    fn pid(&self) -> &Pid {
        &self.pid
    }
    fn type_name(&self) -> &'static str {
        "ancestry-ownership-control"
    }
    fn drive(&mut self, _: &mut dreamvm_process::ResidentOps<'_, '_>) -> DriveOutcome {
        panic!("classification never executes a host")
    }
    fn has_pending_selected_message(&self) -> bool {
        false
    }
    fn exit_owned(&mut self, _: dreamvm_term::OwnedTerm) -> ExitDisposition {
        panic!("classification never calls a host exit hook")
    }
    fn is_closed(&self) -> bool {
        false
    }
}

pub(super) struct Fixture {
    scheduler: crate::Scheduler,
    pid: Pid,
    address: ResidentAddress,
    expected: ChildExecutionKind,
    wrong: ChildExecutionKind,
    drops: Arc<AtomicUsize>,
    rust: bool,
}

impl Fixture {
    pub(super) fn new(home: &str, depth: usize) -> Self {
        assert!(matches!(home, "beam" | "rust" | "fiber" | "fiber-rust"));
        assert!(depth <= 64);
        assert!(home != "fiber-rust" || depth > 0);
        let mut scheduler = crate::Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        )
        .unwrap();
        scheduler.kernel.claim_resident_home().unwrap();
        let repr = dreamvm_loader::parse_beam(include_bytes!(
            "../../../dreamvm-test-fixtures/fixtures/jit_tailchain.beam"
        ))
        .unwrap();
        let module = dreamvm_ir::lower(&repr, scheduler.env.bifs.bif_table.as_ref()).unwrap();
        let activated = scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap();
        let pid = scheduler.spawn_activated_module(
            Arc::clone(&activated),
            crate::EntryPoint {
                function: scheduler.atom_table().intern("run").unwrap(),
                args: vec![dreamvm_term::OwnedTerm::portable_small(0).unwrap()],
            },
            SpawnOpts::default(),
        );
        let address = scheduler.kernel.residents.observe(&pid).unwrap().unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        let rust = matches!(home, "rust" | "fiber-rust");
        let mut original_home = None;
        let mut expected = ChildExecutionKind::BeamIntent;
        if rust {
            let mut hosts = crate::host_attachment::HostAttachmentStore::new(
                scheduler.kernel.state().identity_domain().clone(),
            );
            let admitted = hosts
                .prepare_active(
                    Box::new(UnenteredHost {
                        pid: pid.clone(),
                        drops: Arc::clone(&drops),
                    }),
                    address.directory_generation(),
                )
                .unwrap();
            let key = hosts.install_prepared_active(admitted);
            original_home = Some(hosts.park_for_apply(&pid, key).unwrap());
            assert!(hosts.is_vacant());
            expected = ChildExecutionKind::RustHost(key);
        } else if home == "fiber" {
            expected = ChildExecutionKind::BeamFiber;
        }
        let other_pid = scheduler.kernel.spawn_resident(SpawnOpts::default());
        let other_address = scheduler
            .kernel
            .residents
            .observe(&other_pid)
            .unwrap()
            .unwrap();
        let other_key = HostAttachmentKey::validated(
            scheduler.kernel.state().identity_domain(),
            &other_pid,
            other_address.directory_generation(),
        )
        .unwrap();
        let wrong = match expected {
            ChildExecutionKind::RustHost(_) => ChildExecutionKind::RustHost(other_key),
            ChildExecutionKind::BeamIntent => ChildExecutionKind::BeamFiber,
            ChildExecutionKind::BeamFiber => ChildExecutionKind::BeamIntent,
        };
        let mut lease = scheduler.kernel.residents.lease(address).unwrap();
        let make_task = |heap: &mut ProcessHeap| {
            let interp = heap.with_term_scope(|scope| {
                dreamvm_interp::ProcessImpl::new_in_term_scope(pid.clone(), scope)
            });
            Task::new(pid.clone(), interp, Arc::clone(&activated))
        };
        let mut task = make_task(&mut lease.body_mut().heap);
        if let Some(home) = original_home {
            let (ack, receiver) = dreamvm_node_substrate::ProcessApplyAck::channel();
            drop(receiver);
            task.process_apply_parent = Some(Box::new([ProcessApplyParent {
                home: ProcessApplyHome::Rust {
                    home,
                    generation: 1,
                    ack,
                },
                caught: true,
                result: None,
            }]));
        }
        if matches!(home, "fiber" | "fiber-rust") {
            let mut child = make_task(&mut lease.body_mut().heap);
            child.process_apply_parent = Some(Box::new([ProcessApplyParent {
                home: ProcessApplyHome::Fiber {
                    boot: BeamTaskOwner::new(task),
                    future: Box::pin(std::future::pending()),
                },
                caught: true,
                result: None,
            }]));
            task = child;
        }
        for _ in 0..depth {
            let mut child = make_task(&mut lease.body_mut().heap);
            child.process_apply_parent = Some(Box::new([ProcessApplyParent {
                home: ProcessApplyHome::Callback {
                    caller: BeamTaskOwner::new(task),
                    resume: None,
                },
                caught: true,
                result: None,
            }]));
            task = child;
        }
        let previous = std::mem::replace(
            &mut lease.body_mut().execution,
            ResidentExecution::Active(ActiveExecution::Beam(BeamTaskOwner::new(task))),
        );
        lease.body_mut().startup_cleanup = Some(ExactChildCleanup::new(
            pid.clone(),
            address.directory_generation(),
            expected,
        ));
        lease.finish_parked();
        drop(previous);
        Self {
            scheduler,
            pid,
            address,
            expected,
            wrong,
            drops,
            rust,
        }
    }

    pub(super) fn verify_projection(&mut self) {
        let before = self.scheduler.kernel.residents.next_lease_generation;
        let body = self.scheduler.kernel.residents.resident_body(self.address);
        assert_eq!(
            body.execution.startup_child_kind(&body.process),
            Some(self.expected)
        );
        assert_eq!(
            self.scheduler.kernel.residents.next_lease_generation,
            before
        );
        assert_eq!(self.drops.load(Ordering::Relaxed), 0);
        let mut lease = self
            .scheduler
            .kernel
            .residents
            .lease_pid(&self.pid)
            .unwrap()
            .unwrap();
        lease
            .with_active_beam(|scope| {
                let (_, _, _, resident) = scope.into_parts();
                assert!(resident.startup_cleanup_matches());
            })
            .unwrap();
        // A different exact Rust key, or a different BEAM home kind, cannot
        // satisfy the original cleanup gate under the same resident lease.
        let correct = lease
            .body_mut()
            .startup_cleanup
            .replace(ExactChildCleanup::new(
                self.pid.clone(),
                self.address.directory_generation(),
                self.wrong,
            ));
        lease
            .with_active_beam(|scope| {
                let (_, _, _, resident) = scope.into_parts();
                assert!(!resident.startup_cleanup_matches());
            })
            .unwrap();
        lease.body_mut().startup_cleanup = correct;
        lease.restore_origin().unwrap();
    }
}

#[cfg(not(any(test, feature = "test-observability")))]
pub(crate) fn run_from_env() {
    let home = std::env::var("DREAM_ANCESTRY_HOME").unwrap();
    let depth: usize = std::env::var("DREAM_ANCESTRY_DEPTH")
        .unwrap()
        .parse()
        .unwrap();
    let total: usize = std::env::var("DREAM_ANCESTRY_TOTAL")
        .unwrap()
        .parse()
        .unwrap();
    assert!(total > 0 && total <= 16_777_216);
    let mut fixture = Fixture::new(&home, depth);
    fixture.verify_projection();
    let body = fixture
        .scheduler
        .kernel
        .residents
        .resident_body(fixture.address);
    for _ in 0..total {
        assert_eq!(
            std::hint::black_box(&body.execution)
                .startup_child_kind(std::hint::black_box(&body.process)),
            Some(fixture.expected)
        );
    }
    fixture.verify_projection();
    let drops = Arc::clone(&fixture.drops);
    let expected_drops = usize::from(fixture.rust);
    drop(fixture);
    assert_eq!(drops.load(Ordering::Relaxed), expected_drops);
    println!("work_digest={home}:{depth}:{total}");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn callback_ancestry_preserves_exact_homes_gates_and_retirement() {
        for home in ["beam", "rust", "fiber", "fiber-rust"] {
            for depth in [0, 1, 8, 64] {
                if home == "fiber-rust" && depth == 0 {
                    continue;
                }
                let mut fixture = Fixture::new(home, depth);
                fixture.verify_projection();
                let drops = Arc::clone(&fixture.drops);
                let expected = usize::from(fixture.rust);
                drop(fixture);
                assert_eq!(drops.load(Ordering::Relaxed), expected);
            }
        }
    }
}
