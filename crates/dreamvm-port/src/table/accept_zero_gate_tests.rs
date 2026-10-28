//! Real listener/accept conservation laws, independent of the optional gate.
use super::*;
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, NativeCallBrand, RegionTermRefPairVisitor,
    RegionTermRefVisitor, TermScope, TermScopeBackend,
};
use dreamvm_gc::{ProcessHeap, ProcessTermScope};
use dreamvm_process::{ProcessTable, SpawnOpts};
use dreamvm_term::ExecutionWord;

// This lender projects actual heap words; it supplies no execution or result mock.
struct Arguments<'scope, 'heap> {
    words: [ExecutionWord; 2],
    scope: std::cell::RefCell<&'scope mut ProcessTermScope<'heap>>,
}
impl TermScopeBackend for Arguments<'_, '_> {
    fn argument_count(&self) -> usize {
        self.words.len()
    }
    fn with_argument(
        &self,
        index: usize,
        visitor: &mut dyn RegionTermRefVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        let word = *self
            .words
            .get(index)
            .ok_or(BifArgAccessRejection::OutOfRange {
                index,
                len: self.words.len(),
            })?;
        self.scope
            .borrow_mut()
            .with_term_ref(word, |value| visitor.visit(value))
            .map_err(BifArgAccessRejection::Resident)
    }
    fn with_argument_pair(
        &self,
        left: usize,
        right: usize,
        visitor: &mut dyn RegionTermRefPairVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        let get = |index| {
            self.words
                .get(index)
                .copied()
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index,
                    len: self.words.len(),
                })
        };
        self.scope
            .borrow_mut()
            .with_term_ref_pair(get(left)?, get(right)?, |left, right| {
                visitor.visit(left, right)
            })
            .map_err(BifArgAccessRejection::Resident)
    }
    fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
        let word = *self
            .words
            .get(index)
            .ok_or(BifArgAccessRejection::OutOfRange {
                index,
                len: self.words.len(),
            })?;
        self.scope
            .borrow_mut()
            .with_term_ref(word, |value| {
                value.bounded_structural_len(dreamvm_bif_traits::BIF_COST_LIST_CELL_LIMIT)
            })
            .map_err(BifArgAccessRejection::Resident)?
            .map_err(BifArgAccessRejection::Projection)
    }
}

// Test-thread scopes must end even when a real admission assertion panics.
struct ResetTls;
impl Drop for ResetTls {
    fn drop(&mut self) {
        dreamvm_resources::async_bif::clear_current_pid();
        dreamvm_resources::socket_delivery::clear_current_registry();
        dreamvm_bif_inet::clear_current_tcp_registry();
    }
}

struct Fixture {
    // The original admitting executor outlives the table and descriptor sources.
    table: PortTable,
    processes: ProcessTable,
    listener: DreamPort,
    runtime: tokio::runtime::Runtime,
}
impl Fixture {
    fn new() -> Self {
        use dreamvm_bif_inet::{ClassicBirthPlan, ClassicTcpFamily};
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut processes = ProcessTable::new(Default::default());
        let owner = processes
            .reserve_direct_process(SpawnOpts::default())
            .unwrap()
            .publish(&mut processes);
        let domain = processes.identity_domain().clone();
        let mut table = PortTable::new(domain.clone());
        let deliveries = Arc::new(
            dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(domain.clone()),
        );
        let monitors = Arc::new(dreamvm_bif_inet::InetMonitorRegistry::new_in_domain(
            domain.clone(),
        ));
        let registry = Arc::new(dreamvm_bif_inet::TcpRegistry::new());
        registry.bind_classic_membership(domain, Arc::clone(&table.membership));
        let mut admission = table
            .prepare_classic_port_admission(owner.clone(), monitors, Arc::clone(&deliveries))
            .unwrap();
        let listener = admission.port().clone();
        let lease = processes.term_domain_lease();
        let mut heap = ProcessHeap::new_in_term_domain(lease).unwrap();
        let plan = {
            let _entered = runtime.enter();
            let _reset = ResetTls;
            dreamvm_resources::async_bif::set_current_pid(owner);
            dreamvm_resources::socket_delivery::set_current_registry(deliveries);
            dreamvm_bif_inet::set_current_tcp_registry(registry);
            heap.with_term_scope(|mut scope| {
                let words = [scope.small(0).unwrap(), scope.nil()];
                let brand = NativeCallBrand::new();
                let arguments = Arguments {
                    words,
                    scope: std::cell::RefCell::new(&mut scope),
                };
                ClassicBirthPlan::tcp_listen(
                    BifArgs::from_scope(TermScope::from_backend(&brand, &arguments)),
                    ClassicTcpFamily::Inet,
                )
                .unwrap()
            })
        };
        let route = plan.registry().clone();
        if let dreamvm_bif_inet::ClassicBirthRegistry::Tcp(registry) = &route {
            registry
                .prepare_classic_locator(listener.clone(), table.identity_domain())
                .unwrap();
        }
        let ready = runtime
            .block_on(plan.start(listener.clone(), admission.activity_source().clone()))
            .unwrap();
        table
            .prepare_classic_port_resource(
                &mut admission,
                ready.resource(),
                &route,
                ready.backend_override(),
                ready.tcp_runtime(),
            )
            .unwrap();
        let locator = table.prepared_classic_port_locator(&admission).unwrap();
        let domain = table.identity_domain().clone();
        route
            .with_prepared_classic_locator_publication(&listener, &domain, |credit| {
                table
                    .commit_prepared_classic_port_admission(&mut admission)
                    .unwrap();
                credit.commit(locator);
            })
            .unwrap();
        admission.retire().unwrap();
        ready.activate();
        Self {
            table,
            processes,
            listener,
            runtime,
        }
    }
    fn caller(&mut self) -> DreamPid {
        self.processes
            .reserve_direct_process(SpawnOpts::default())
            .unwrap()
            .publish(&mut self.processes)
    }
    fn install(&mut self, caller: &DreamPid) {
        let (reply, retirement) = self.table.prepare_classic_async_accept(
            &self.listener,
            caller,
            &u32::MAX.to_be_bytes(),
            self.processes.pid_directory_handle(),
            self.runtime.handle().clone(),
        );
        retirement.retire().unwrap();
        let reply = reply.unwrap().unwrap();
        assert_eq!(reply.len(), 3);
        assert_eq!(reply[0], 1);
    }
    fn close(&mut self) {
        let reason = normal_owned_down_reason();
        let mut closed = self.table.close_port(&self.listener).unwrap().unwrap();
        closed.finish_close_callbacks(&reason, &reason);
        closed.into_parts().2.retire().unwrap();
    }
}
fn count(table: &PortTable, expected: usize) {
    let actual: usize = table
        .classic_ports
        .values()
        .map(|seat| match seat {
            ClassicPortSeat::Pending { .. }
            | ClassicPortSeat::Closing { .. }
            | ClassicPortSeat::Live { accepts: None, .. } => 0,
            ClassicPortSeat::Live {
                accepts: Some(accepts),
                ..
            } => accepts.operations.len(),
        })
        .sum();
    assert_eq!(actual, expected);
    assert_eq!(table.installed_classic_accepts, expected);
}

#[test]
fn installed_accept_count_tracks_pending_detach_restore_and_close_refusal() {
    let mut f = Fixture::new();
    count(&f.table, 0);
    let reserved = f
        .table
        .reserve_classic_async_accept_slot(&f.listener)
        .unwrap()
        .unwrap();
    count(&f.table, 0);
    drop(reserved);
    let caller = f.caller();
    f.install(&caller);
    count(&f.table, 1);
    let mut work = f.table.take_nominated_classic_operation_cohort().unwrap();
    count(&f.table, 0);
    assert!(!work.poll_host());
    let mut foreign = PortTable::new(f.table.identity_domain().clone());
    let work = foreign
        .restore_classic_operation_cohort(work)
        .err()
        .unwrap();
    count(&foreign, 0);
    assert!(f.table.restore_classic_operation_cohort(work).is_ok());
    count(&f.table, 1);
    assert!(!f.table.has_pending_messages());
    f.close();
    count(&f.table, 0);
    assert!(f.table.has_pending_messages());
    let mut work = f.table.take_classic_async_accept_front().unwrap();
    assert!(matches!(work.operation.ready(), Some(Err(_))));
    assert!(
        !work
            .operation
            .commit_ready_with(&mut f.table, None, |_| false)
    );
    f.table.restore_classic_async_accept_front(work);
    count(&f.table, 0);
    let work = f.table.take_classic_async_accept_front().unwrap();
    work.retire().unwrap();
}

#[test]
fn installed_accept_count_excludes_detached_work_after_listener_close() {
    let mut f = Fixture::new();
    let caller = f.caller();
    f.install(&caller);
    let work = f.table.take_nominated_classic_operation_cohort().unwrap();
    count(&f.table, 0);
    f.close();
    let work = f
        .table
        .restore_classic_operation_cohort(work)
        .err()
        .unwrap();
    work.retire_after_withdrawal(&mut f.table).unwrap();
    count(&f.table, 0);
}

#[test]
fn installed_accept_count_withdraws_mixed_callers_on_shutdown() {
    let mut f = Fixture::new();
    let dead = f.caller();
    let live = f.caller();
    f.install(&dead);
    f.install(&live);
    count(&f.table, 2);
    f.processes.remove_process_halted(&dead);
    assert!(f.table.has_pending_messages());
    let shutdown = f.table.shutdown_take_port(&f.listener).unwrap();
    count(&f.table, 0);
    shutdown.finish().unwrap();
    while let Some(work) = f.table.take_classic_async_accept_front() {
        work.retire().unwrap();
    }
}

#[test]
fn table_drop_retires_an_installed_real_accept_without_a_second_owner() {
    let mut f = Fixture::new();
    let caller = f.caller();
    f.install(&caller);
    count(&f.table, 1);
    // PortTable::drop withdraws all installed listener seats as a terminal;
    // there is no next scan or live count reader after that original owner ends.
    drop(f);
}

#[test]
fn installed_accept_count_preserves_refused_preparation_and_caller_cancellation() {
    let mut f = Fixture::new();
    let caller = f.caller();
    let before = f.table.classic_ports.len();
    f.table.fail_next_port_data_reservation = true;
    let (reply, retirement) = f.table.prepare_classic_async_accept(
        &f.listener,
        &caller,
        &u32::MAX.to_be_bytes(),
        f.processes.pid_directory_handle(),
        f.runtime.handle().clone(),
    );
    assert!(matches!(
        reply,
        Err(crate::ResidentPortControlError::SystemLimit)
    ));
    assert!(!f.table.fail_next_port_data_reservation);
    retirement.retire().unwrap();
    count(&f.table, 0);
    assert_eq!(f.table.classic_ports.len(), before);
    assert_eq!(
        f.table
            .pending_port_delivery_credits
            .load(Ordering::Acquire),
        0
    );
    for seat in f.table.classic_ports.values() {
        if let ClassicPortSeat::Live {
            accepts: Some(accepts),
            ..
        } = seat
        {
            assert_eq!(accepts.reserved.load(Ordering::Acquire), 0);
        }
    }
    f.install(&caller);
    f.install(&caller);
    let mut work = f.table.take_nominated_classic_operation_cohort().unwrap();
    assert!(!work.poll_host());
    assert!(f.table.restore_classic_operation_cohort(work).is_ok());
    f.processes.remove_process_halted(&caller);
    assert!(f.table.has_pending_messages());
    let mut cohort = f.table.take_nominated_classic_operation_cohort().unwrap();
    let mut canceled = cohort.take_cancelled_accept().unwrap();
    assert!(!canceled.caller_is_live());
    canceled.rollback(&mut f.table).unwrap();
    canceled.retire().unwrap();
    assert!(f.table.restore_classic_operation_cohort(cohort).is_ok());
    let key = f.listener.local_parts(f.table.identity_domain()).unwrap();
    let ClassicPortSeat::Live {
        accepts: Some(bank),
        ..
    } = f.table.classic_ports.get(&key).unwrap()
    else {
        panic!("original live bank is restored");
    };
    assert_eq!(
        bank.tcp_input.as_ref().unwrap().current_role(),
        dreamvm_bif_inet::TcpRole::MultiAccepting
    );
    count(&f.table, 1);
    assert!(f.table.has_pending_messages());
    let mut cohort = f.table.take_nominated_classic_operation_cohort().unwrap();
    let mut canceled = cohort.take_cancelled_accept().unwrap();
    canceled.rollback(&mut f.table).unwrap();
    canceled.retire().unwrap();
    assert!(f.table.restore_classic_operation_cohort(cohort).is_ok());
    let ClassicPortSeat::Live {
        accepts: Some(bank),
        ..
    } = f.table.classic_ports.get(&key).unwrap()
    else {
        panic!("original live bank is restored");
    };
    assert_eq!(
        bank.tcp_input.as_ref().unwrap().current_role(),
        dreamvm_bif_inet::TcpRole::Listening
    );
    assert!(bank.tcp_callback.alarm_deadline().is_none());
    count(&f.table, 0);
    assert!(!f.table.has_pending_messages());
    f.close();
}

#[test]
fn accept_core_refusal_preserves_sources_and_original_listener_state() {
    let mut f = Fixture::new();
    let caller = f.caller();
    let directory = f.processes.pid_directory_handle();
    let directory_owners = Arc::strong_count(&directory);
    let key = f.listener.local_parts(f.table.identity_domain()).unwrap();
    let listener_state = |table: &PortTable| {
        let Some(ClassicPortSeat::Live {
            accepts: Some(bank),
            ..
        }) = table.classic_ports.get(&key)
        else {
            panic!("the original listener and operation bank remain live");
        };
        (bank.next_reference, bank.reserved.load(Ordering::Acquire))
    };
    let before = listener_state(&f.table);
    let ports_before = f.table.classic_ports.len();
    let credits_before = f
        .table
        .pending_port_delivery_credits
        .load(Ordering::Acquire);
    accept::REJECT_NEXT_ACCEPT_CORE.with(|reject| reject.set(true));

    let (invalid, retirement) = f.table.prepare_classic_async_accept(
        &f.listener,
        &caller,
        &[1, 2, 3],
        Arc::clone(&directory),
        f.runtime.handle().clone(),
    );
    assert_eq!(invalid.unwrap().unwrap(), b"\0einval");
    assert!(accept::REJECT_NEXT_ACCEPT_CORE.with(|reject| reject.get()));
    retirement.retire().unwrap();

    let (refused, retirement) = f.table.prepare_classic_async_accept(
        &f.listener,
        &caller,
        &u32::MAX.to_be_bytes(),
        Arc::clone(&directory),
        f.runtime.handle().clone(),
    );
    assert!(matches!(
        refused,
        Err(crate::ResidentPortControlError::SystemLimit)
    ));
    assert!(!accept::REJECT_NEXT_ACCEPT_CORE.with(|reject| reject.get()));
    let Some(SelectedPortDriverRetirement::ClassicAcceptPreparation(
        ClassicAcceptPreparation::Incoming {
            directory: Some(retained),
            handle: Some(handle),
        },
    )) = &retirement.driver_retirement
    else {
        panic!("refusal retains both original sources for postlease retirement");
    };
    assert!(Arc::ptr_eq(retained, &directory));
    assert_eq!(handle.runtime_flavor(), f.runtime.handle().runtime_flavor());
    assert_eq!(Arc::strong_count(&directory), directory_owners + 1);
    assert_eq!(listener_state(&f.table), before);
    assert_eq!(f.table.classic_ports.len(), ports_before);
    assert_eq!(
        f.table
            .pending_port_delivery_credits
            .load(Ordering::Acquire),
        credits_before
    );
    count(&f.table, 0);
    retirement.retire().unwrap();
    assert_eq!(Arc::strong_count(&directory), directory_owners);

    f.install(&caller);
    count(&f.table, 1);
    f.close();
}

#[test]
fn accepted_deadline_completes_the_original_operation_and_credit() {
    let mut f = Fixture::new();
    let caller = f.caller();
    let (reply, retirement) = f.table.prepare_classic_async_accept(
        &f.listener,
        &caller,
        &0_u32.to_be_bytes(),
        f.processes.pid_directory_handle(),
        f.runtime.handle().clone(),
    );
    retirement.retire().unwrap();
    let reply = reply.unwrap().unwrap();
    assert_eq!(reply[0], 1);
    let reference = u16::from_be_bytes([reply[1], reply[2]]);
    let mut work = f.table.take_nominated_classic_operation_cohort().unwrap();
    let notify = Arc::clone(&f.table.data_notify);
    f.runtime.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let nominated = notify.notified();
                tokio::pin!(nominated);
                nominated.as_mut().enable();
                if work.poll_host()
                    && let Some(operation) = f.table.stage_classic_operation_accept(&mut work)
                {
                    operation.retire().unwrap();
                }
                if f.table.classic_async_accept_front().is_some() {
                    break;
                }
                nominated.await;
            }
        })
        .await
        .unwrap();
    });
    assert!(f.table.restore_classic_operation_cohort(work).is_ok());
    let mut work = f.table.take_classic_async_accept_front().unwrap();
    assert!(matches!(
        work.operation_mut().ready(),
        Some(Err(dreamvm_bif_inet::ClassicBirthFailure::Error(reason)))
            if reason.as_str() == "timeout"
    ));
    assert_eq!(
        work.operation_mut().destination(),
        (&caller, &f.listener, reference)
    );
    work.operation_mut().rollback(&mut f.table).unwrap();
    work.retire().unwrap();
    assert_eq!(
        f.table
            .pending_port_delivery_credits
            .load(Ordering::Acquire),
        0
    );
    count(&f.table, 0);
    f.close();
}

#[test]
fn original_operation_cohort_preserves_requests_through_loan_and_refusal() {
    let mut f = Fixture::new();
    let caller = f.caller();
    f.install(&caller);
    f.install(&caller);
    count(&f.table, 2);
    let held = f
        .table
        .reserve_classic_async_accept_slot(&f.listener)
        .unwrap()
        .unwrap();
    assert!(f.table.take_nominated_classic_operation_cohort().is_none());
    let notify = Arc::clone(&f.table.data_notify);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    {
        // Consume any original installation permit before observing release.
        let mut prior = std::pin::pin!(notify.notified());
        let _ = std::future::Future::poll(prior.as_mut(), &mut context);
    }
    let mut released = std::pin::pin!(notify.notified());
    assert!(std::future::Future::poll(released.as_mut(), &mut context).is_pending());
    drop(held);
    assert!(std::future::Future::poll(released.as_mut(), &mut context).is_ready());
    let mut work = f.table.take_nominated_classic_operation_cohort().unwrap();
    count(&f.table, 0);
    assert!(f.table.take_nominated_classic_operation_cohort().is_none());
    assert!(f.table.take_classic_operation_cohort(&f.listener).is_none());
    assert!(
        f.table
            .reserve_classic_async_accept_slot(&f.listener)
            .unwrap()
            .is_none()
    );
    work.poll_host();
    let mut foreign = PortTable::new(f.table.identity_domain().clone());
    let work = foreign
        .restore_classic_operation_cohort(work)
        .err()
        .unwrap();
    assert!(f.table.restore_classic_operation_cohort(work).is_ok());
    count(&f.table, 2);
    let work = f.table.take_classic_operation_cohort(&f.listener).unwrap();
    f.close();
    let work = f
        .table
        .restore_classic_operation_cohort(work)
        .err()
        .unwrap();
    work.retire_after_withdrawal(&mut f.table).unwrap();
    count(&f.table, 0);
    assert!(f.table.classic_ports.is_empty());
    assert_eq!(
        f.table
            .pending_port_delivery_credits
            .load(Ordering::Acquire),
        0
    );
}

#[test]
fn multi_deadlines_keep_progress_after_original_completion_retires() {
    let mut f = Fixture::new();
    let caller = f.caller();
    let mut references = Vec::new();
    for _ in 0..2 {
        let (reply, retirement) = f.table.prepare_classic_async_accept(
            &f.listener,
            &caller,
            &0_u32.to_be_bytes(),
            f.processes.pid_directory_handle(),
            f.runtime.handle().clone(),
        );
        retirement.retire().unwrap();
        let reply = reply.unwrap().unwrap();
        assert_eq!(reply[0], 1);
        references.push(u16::from_be_bytes([reply[1], reply[2]]));
    }
    let notify = Arc::clone(&f.table.data_notify);
    let mut completed = Vec::new();
    f.runtime.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let nominated = notify.notified();
                tokio::pin!(nominated);
                nominated.as_mut().enable();
                if let Some(mut work) = f.table.take_nominated_classic_operation_cohort() {
                    if work.poll_host()
                        && let Some(operation) = f.table.stage_classic_operation_accept(&mut work)
                    {
                        operation.retire().unwrap();
                    }
                    assert!(f.table.restore_classic_operation_cohort(work).is_ok());
                }
                while let Some(mut result) = f.table.take_classic_async_accept_front() {
                    assert!(matches!(result.operation.ready(),
                        Some(Err(dreamvm_bif_inet::ClassicBirthFailure::Error(reason)))
                            if reason.as_str() == "timeout"));
                    let (actual_caller, actual_port, reference) = result.operation.destination();
                    assert_eq!(actual_caller, &caller);
                    assert_eq!(actual_port, &f.listener);
                    completed.push(reference);
                    result.operation.rollback(&mut f.table).unwrap();
                    result.retire().unwrap();
                }
                if completed.len() == references.len() {
                    break;
                }
                nominated.await;
            }
        })
        .await
        .expect("each retained multi deadline must nominate the original cohort");
    });
    // The second zero timeout precedes the promoted single timer's 1ms floor.
    assert_eq!(completed, [references[1], references[0]]);
    count(&f.table, 0);
    assert_eq!(
        f.table
            .pending_port_delivery_credits
            .load(Ordering::Acquire),
        0
    );
    f.close();
}

#[test]
fn completed_reply_reservation_preserves_next_original_input_attempt() {
    let mut f = Fixture::new();
    let caller = f.caller();
    let (reply, retirement) = f.table.prepare_classic_async_accept(
        &f.listener,
        &caller,
        &0u32.to_be_bytes(),
        f.processes.pid_directory_handle(),
        f.runtime.handle().clone(),
    );
    retirement.retire().unwrap();
    assert_eq!(reply.unwrap().unwrap()[0], 1);
    let mut work = f.table.take_nominated_classic_operation_cohort().unwrap();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while !work.poll_host() {
        f.runtime.block_on(async {
            tokio::time::timeout_at(deadline, f.table.data_notify.notified())
                .await
                .unwrap();
        });
    }
    assert!(f.table.stage_classic_operation_accept(&mut work).is_none());
    assert!(f.table.restore_classic_operation_cohort(work).is_ok());
    assert!(f.table.classic_async_accept_front().is_some());
    let held = f
        .table
        .reserve_classic_async_accept_slot(&f.listener)
        .unwrap()
        .unwrap();
    assert!(f.table.take_classic_operation_cohort(&f.listener).is_none());
    let notify = Arc::clone(&f.table.data_notify);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    {
        let mut prior = std::pin::pin!(notify.notified());
        let _ = std::future::Future::poll(prior.as_mut(), &mut context);
    }
    let mut released = std::pin::pin!(notify.notified());
    assert!(std::future::Future::poll(released.as_mut(), &mut context).is_pending());
    drop(held);
    assert!(
        std::future::Future::poll(released.as_mut(), &mut context).is_ready(),
        "the final unpublished seat releases eligibility beside a completed FIFO seat"
    );
    f.install(&caller);
    let mut work = f
        .table
        .take_classic_operation_cohort(&f.listener)
        .expect("older completed FIFO must not fence the new request's first attempt");
    assert!(!work.poll_host());
    assert!(f.table.restore_classic_operation_cohort(work).is_ok());
    let key = f.listener.local_parts(f.table.identity_domain()).unwrap();
    let ClassicPortSeat::Live {
        accepts: Some(bank),
        ..
    } = f.table.classic_ports.get(&key).unwrap()
    else {
        panic!("original bank restored after first attempt");
    };
    assert!(!bank.tcp_input.as_ref().unwrap().admission_pending());
    let mut completed = f.table.take_classic_async_accept_front().unwrap();
    assert!(matches!(completed.operation_mut().ready(), Some(Err(_))));
    completed.operation_mut().rollback(&mut f.table).unwrap();
    completed.retire().unwrap();
    count(&f.table, 1);
    f.processes.remove_process_halted(&caller);
    let mut work = f.table.take_nominated_classic_operation_cohort().unwrap();
    let mut cancelled = work.take_cancelled_accept().unwrap();
    cancelled.rollback(&mut f.table).unwrap();
    cancelled.retire().unwrap();
    assert!(f.table.restore_classic_operation_cohort(work).is_ok());
    count(&f.table, 0);
    f.close();
}

#[test]
fn close_after_fdopen_to_open_retires_original_accept_without_reply() {
    use std::os::fd::AsRawFd;
    let mut f = Fixture::new();
    let caller = f.caller();
    f.install(&caller);
    let donor = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut data = vec![1, 1];
    data.extend_from_slice(&donor.as_raw_fd().to_be_bytes());
    let prepared = f
        .table
        .prepare_classic_descriptor_control(&f.listener, 0x03f1_a30d, &data)
        .unwrap()
        .unwrap();
    {
        let _entered = f.runtime.enter();
        assert_eq!(prepared.execute(), [1]);
    }
    f.close();
    assert!(
        f.table.classic_async_accept_front().is_none(),
        "OTP tcp_close_check leaves the original single token unanswered in Open"
    );
    count(&f.table, 0);
    assert_eq!(
        f.table
            .pending_port_delivery_credits
            .load(Ordering::Acquire),
        0
    );
    assert!(donor.local_addr().is_ok());
}

#[test]
fn close_after_fdopen_connected_retires_original_multi_accepts_without_reply() {
    use std::os::fd::AsRawFd;
    let mut f = Fixture::new();
    let caller = f.caller();
    f.install(&caller);
    f.install(&caller);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let donor = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (_peer, _) = listener.accept().unwrap();
    let mut data = vec![1, 1];
    data.extend_from_slice(&donor.as_raw_fd().to_be_bytes());
    let prepared = f
        .table
        .prepare_classic_descriptor_control(&f.listener, 0x03f1_a30d, &data)
        .unwrap()
        .unwrap();
    {
        let _entered = f.runtime.enter();
        assert_eq!(prepared.execute(), [1]);
    }
    f.close();
    assert!(
        f.table.classic_async_accept_front().is_none(),
        "OTP Connected close drains the single async queue, not the old multi list"
    );
    count(&f.table, 0);
    assert_eq!(
        f.table
            .pending_port_delivery_credits
            .load(Ordering::Acquire),
        0
    );
    assert!(donor.peer_addr().is_ok());
}
