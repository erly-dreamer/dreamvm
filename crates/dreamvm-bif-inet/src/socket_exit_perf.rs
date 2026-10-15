// Private owning component workloads. ProcessTable is the documented standalone
// reference owner, not a production Store or scheduler. Its real ProcessState,
// PID directory, LiveSet publication and close observer are used throughout.
use super::*;
use dreamvm_process::{ProcessTable, SpawnOpts};
use dreamvm_resources::OwnedMessagePayload;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    Unrelated,
    Io,
    IoAligned,
    Requestor,
    Controller,
    Populated,
    Stale,
}

#[derive(Default)]
struct Receipts {
    exits: AtomicUsize,
    descriptors: AtomicUsize,
}

fn pin(cpu: usize) {
    let mut affinity = rustix::thread::CpuSet::new();
    affinity.set(cpu);
    rustix::thread::sched_setaffinity(None, &affinity).unwrap();
    assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), affinity);
}

fn publish(table: &mut ProcessTable) -> Pid {
    let pid = table
        .reserve_direct_process(SpawnOpts::default())
        .unwrap()
        .publish(table);
    assert!(table.live_set_handle().contains(&pid));
    pid
}

struct SocketSet {
    registry: Arc<PrimSocketRegistry>,
    inbox: Arc<NativeMessageInbox>,
    controller: Pid,
    sockets: Vec<(RefKey, Arc<Slot>)>,
}

struct Fixture {
    table: ProcessTable,
    receipts: Arc<Receipts>,
    extra: Vec<Pid>,
    component: SocketSet,
}

impl std::ops::Deref for Fixture {
    type Target = SocketSet;
    fn deref(&self) -> &Self::Target {
        &self.component
    }
}
impl std::ops::DerefMut for Fixture {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.component
    }
}

impl Fixture {
    fn new(sockets: usize) -> Self {
        let mut table = ProcessTable::new(Default::default());
        let registry = Arc::new(PrimSocketRegistry::new(table.identity_domain().clone()));
        let receipts = Arc::new(Receipts::default());
        let live = table.live_set_handle();
        live.register_close_observer({
            let registry = Arc::downgrade(&registry);
            let receipts = Arc::clone(&receipts);
            Arc::new(move |pid| {
                let registry = registry
                    .upgrade()
                    .expect("fixture retains registry through process close");
                receipts
                    .descriptors
                    .fetch_add(registry.close_owned_by(pid), Ordering::Relaxed);
                receipts.exits.fetch_add(1, Ordering::Relaxed);
            })
        });
        registry.bind_process_liveness(Arc::new(move |pid| live.contains(pid)));
        // Observer and original liveness view precede every process publication.
        let controller = publish(&mut table);
        Self {
            table,
            receipts,
            extra: Vec::new(),
            component: SocketSet::new(registry, controller, sockets),
        }
    }

    fn participant(&mut self) -> Pid {
        let pid = publish(&mut self.table);
        self.extra.push(pid.clone());
        pid
    }

    fn finish(mut self, aligned: bool) {
        for pid in &self.extra {
            self.table.remove_process_halted(pid);
        }
        self.table.remove_process_halted(&self.component.controller);
        assert!(!self.table.live_set_handle().contains(&self.controller));
        assert!(self.registry.slots.lock().unwrap().is_empty());
        if aligned {
            assert_eq!(self.extra.len(), self.sockets.len());
            assert_eq!(
                self.receipts.descriptors.load(Ordering::Relaxed),
                self.sockets.len()
            );
            assert_eq!(
                self.receipts.exits.load(Ordering::Relaxed),
                self.extra.len() + 1
            );
            for (key, slot) in &self.sockets {
                assert!(matches!(*slot.state.lock().unwrap(), SockState::Closed));
                assert!(self.registry.closed_info(key).is_some());
            }
            assert!(
                self.extra
                    .iter()
                    .all(|pid| !self.table.live_set_handle().contains(pid))
            );
        }
        self.footprint("retired");
        #[cfg(feature = "socket-exit-associations")]
        assert_eq!(self.registry.exit_associations.component_footprint().0, 0);
    }
}

impl SocketSet {
    fn new(registry: Arc<PrimSocketRegistry>, controller: Pid, sockets: usize) -> Self {
        let mut fixture = Self {
            registry,
            controller,
            inbox: Arc::new(NativeMessageInbox::new()),
            sockets: Vec::new(),
        };
        for _ in 0..sockets {
            fixture.add_socket();
        }
        fixture
    }

    fn add_socket(&mut self) {
        self.add_socket_for(self.controller.clone());
    }

    fn add_socket_for(&mut self, controller: Pid) {
        assert!((self.registry.process_liveness.get().unwrap())(&controller));
        let socket = socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::DGRAM,
            Some(socket2::Protocol::UDP),
        )
        .unwrap();
        socket.set_nonblocking(true).unwrap();
        socket
            .bind(&"127.0.0.1:0".parse::<SocketAddr>().unwrap().into())
            .unwrap();
        let key = dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter());
        let reference = self.registry.identity_domain.mint_ref(key).unwrap();
        let slot = Arc::new(Slot::new(
            SocketRegistryEntry::new(reference, Arc::clone(&self.inbox), false),
            SockDomain::Inet,
            SockType::Dgram,
            libc::IPPROTO_UDP,
            Some(controller),
            SockState::Raw(socket),
        ));
        #[cfg(feature = "socket-exit-associations")]
        slot.prepare_exit_associations(&self.registry).unwrap();
        self.registry.insert(key, Arc::clone(&slot));
        self.sockets.push((key, slot));
    }

    fn registration(&self, slot: &Slot, owner: &Pid, read: bool) -> Arc<SelectRegistration> {
        let key = dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter());
        let reference = self.registry.identity_domain.mint_ref(key).unwrap();
        let admission = if read {
            admit_operation_ref(
                &slot.read_queue,
                &slot.pending_recv,
                key,
                reference,
                owner.clone(),
                #[cfg(feature = "socket-exit-associations")]
                slot.exit_associations.get(),
            )
        } else {
            admit_writer_ref(slot, key, reference, owner.clone())
        };
        match admission {
            QueueAdmission::Active(registration) | QueueAdmission::Waiting(registration) => {
                registration
            }
            QueueAdmission::SystemLimit => panic!("bounded qualification admission refused"),
        }
    }

    fn footprint(&self, phase: &str) {
        #[cfg(feature = "socket-exit-associations")]
        let footprint = self.registry.exit_associations.component_footprint();
        #[cfg(not(feature = "socket-exit-associations"))]
        let footprint = (0, 0, 0, 0, 0);
        println!(
            "index_phase={phase} pid_rows={} pairs={} tickets={} pid_capacity={} socket_capacity={}",
            footprint.0, footprint.1, footprint.2, footprint.3, footprint.4
        );
    }
}

fn unrelated(fixture: &mut Fixture, total: usize, cpus: &[usize]) -> usize {
    let exits = fixture.receipts.exits.load(Ordering::Relaxed);
    let descriptors = fixture.receipts.descriptors.load(Ordering::Relaxed);
    assert_eq!(
        cpus.len(),
        1,
        "four-owner exits use the scheduler consumer benchmark"
    );
    for _ in 0..total {
        let pid = publish(&mut fixture.table);
        fixture.table.remove_process_halted(&pid);
        assert!(!fixture.table.live_set_handle().contains(&pid));
    }
    assert_eq!(
        fixture.receipts.exits.load(Ordering::Relaxed) - exits,
        total
    );
    assert_eq!(
        fixture.receipts.descriptors.load(Ordering::Relaxed),
        descriptors
    );
    assert_eq!(
        fixture.registry.slots.lock().unwrap().len(),
        fixture.sockets.len()
    );
    total
}

fn io(fixture: &mut Fixture, total: usize, cpus: &[usize], aligned: bool) -> usize {
    assert_eq!(fixture.sockets.len(), cpus.len());
    let owners: Vec<_> = if aligned {
        fixture
            .sockets
            .iter()
            .map(|(_, slot)| slot.owner().unwrap())
            .collect()
    } else {
        cpus.iter().map(|_| fixture.participant()).collect()
    };
    for (index, owner) in owners.iter().enumerate() {
        assert!(owner.local_parts(fixture.table.identity_domain()).is_some());
        assert!(!owners[..index].contains(owner));
        assert_eq!(
            fixture.sockets[index].1.owner().as_ref() == Some(owner),
            aligned
        );
    }
    let registry = Arc::clone(&fixture.registry);
    let received = std::thread::scope(|scope| {
        let mut workers = Vec::new();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let mut starts = Vec::new();
        for (worker, ((_, slot), &cpu)) in fixture.sockets.iter().zip(cpus).enumerate() {
            let slot = Arc::clone(slot);
            let registry = Arc::clone(&registry);
            let owner = owners[worker].clone();
            let ready_tx = ready_tx.clone();
            let (start_tx, start_rx) = std::sync::mpsc::channel();
            starts.push(start_tx);
            workers.push(scope.spawn(move || {
                pin(cpu);
                assert!((registry.process_liveness.get().unwrap())(&owner));
                let peer = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
                peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let destination = socket2::SockAddr::from(peer.local_addr().unwrap());
                let mut payload = [0_u8; 16];
                payload[..8].copy_from_slice(&(worker as u64).to_le_bytes());
                let mut receipt = [0_u8; 17];
                ready_tx.send(()).unwrap();
                start_rx.recv_timeout(Duration::from_secs(30)).unwrap();
                for round in 0..total / cpus.len() {
                    payload[8..].copy_from_slice(&(round as u64).to_le_bytes());
                    let key = dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter());
                    let reference = registry.identity_domain.mint_ref(key).unwrap();
                    let registration = match admit_writer_ref(&slot, key, reference, owner.clone())
                    {
                        QueueAdmission::Active(registration) => registration,
                        _ => panic!("one writer per I/O socket must be current"),
                    };
                    let sent = {
                        let state = slot.state.lock().unwrap();
                        let SockState::Raw(socket) = &*state else {
                            panic!("original raw descriptor")
                        };
                        socket.send_to(&payload, &destination).unwrap()
                    };
                    assert_eq!(sent, payload.len());
                    assert_eq!(peer.recv(&mut receipt).unwrap(), payload.len());
                    assert_eq!(&receipt[..payload.len()], &payload);
                    complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
                    assert!(matches!(
                        *registration.state.lock().unwrap(),
                        SelectRegistrationState::Cancelled
                    ));
                    drop(registration);
                }
                assert!(slot.pending_send.lock().unwrap().is_empty());
                total / cpus.len()
            }));
        }
        drop(ready_tx);
        for _ in cpus {
            ready_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        }
        for start in starts {
            start.send(()).unwrap();
        }
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .sum::<usize>()
    });
    assert_eq!(received, total);
    received
}

fn requestor(fixture: &mut Fixture, total: usize) -> usize {
    let survivor = fixture.participant();
    let slot = Arc::clone(&fixture.sockets[0].1);
    native_message_inbox::set_current_inbox(Arc::clone(&fixture.inbox));
    for _ in 0..total {
        let owner = publish(&mut fixture.table);
        let first = fixture.registration(&slot, &owner, true);
        let next = fixture.registration(&slot, &survivor, true);
        queue_select_notification(
            &next,
            slot.registry.socket_ref.clone(),
            SelectNotification::Select,
        );
        assert!(fixture.inbox.drain().is_empty());
        let descriptors = fixture.receipts.descriptors.load(Ordering::Relaxed);
        fixture.table.remove_process_halted(&owner);
        assert_eq!(
            fixture.receipts.descriptors.load(Ordering::Relaxed),
            descriptors
        );
        assert!(matches!(
            *first.state.lock().unwrap(),
            SelectRegistrationState::Cancelled
        ));
        let notices = fixture.inbox.drain();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].to, survivor);
        let state = next.state.lock().unwrap();
        let SelectRegistrationState::NotificationQueued(expected) = &*state else {
            panic!("FIFO successor readiness")
        };
        assert!(notices[0].message.same_publication(expected));
        drop(state);
        complete_operation(&slot.read_queue, &slot.pending_recv, Some(&survivor));
        assert!(slot.read_queue.lock().unwrap().current.is_none());
    }
    native_message_inbox::clear_current_inbox();
    total
}

fn controller(fixture: &mut Fixture, total: usize) -> usize {
    let current = fixture.participant();
    let follower = fixture.participant();
    native_message_inbox::set_current_inbox(Arc::clone(&fixture.inbox));
    let mut done = 0;
    for round in 0..total {
        if round != 0 {
            fixture.controller = publish(&mut fixture.table);
            fixture.sockets.clear();
            fixture.add_socket();
        }
        let slot = Arc::clone(&fixture.sockets[0].1);
        let first = fixture.registration(&slot, &current, false);
        let next = fixture.registration(&slot, &follower, false);
        let before = fixture.receipts.descriptors.load(Ordering::Relaxed);
        fixture
            .table
            .remove_process_halted(&fixture.component.controller);
        assert_eq!(
            fixture.receipts.descriptors.load(Ordering::Relaxed) - before,
            1
        );
        assert!(matches!(
            *first.state.lock().unwrap(),
            SelectRegistrationState::Cancelled
        ));
        assert!(matches!(
            *next.state.lock().unwrap(),
            SelectRegistrationState::Cancelled
        ));
        assert!(slot.pending_send.lock().unwrap().is_empty());
        let notices = fixture.inbox.drain();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].to, follower);
        let (payload, _, _, _) = notices[0].message.clone().into_parts();
        let OwnedMessagePayload::Recipe(recipe) = payload else {
            panic!("original socket select recipe")
        };
        let OwnedMessageBuildRecipe::SocketSelect {
            socket,
            event: SocketSelectEvent::Abort { handle, reason },
        } = &*recipe
        else {
            panic!("queued follower receives closed abort")
        };
        assert_eq!(socket, &slot.registry.socket_ref);
        assert!(
            socket
                .local_parts(&fixture.registry.identity_domain)
                .is_some()
        );
        assert_eq!(handle, &next.handle);
        assert_eq!(reason.as_str(), "closed");
        assert!(
            fixture
                .registry
                .closed_info(&fixture.sockets[0].0)
                .is_some()
        );
        done += 1;
    }
    native_message_inbox::clear_current_inbox();
    done
}

fn retained(fixture: &mut Fixture, total: usize, stale: bool) -> usize {
    let first = fixture.participant();
    let next = fixture.participant();
    let mut held = Vec::new();
    for (_, slot) in &fixture.sockets {
        held.push(fixture.registration(slot, &first, false));
        if stale {
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&first));
        } else {
            held.push(fixture.registration(slot, &next, false));
        }
    }
    fixture.footprint(if stale {
        "cancelled-arcs-held"
    } else {
        "populated-queues"
    });
    let digest = unrelated(fixture, total, &[2]);
    for (_, slot) in &fixture.sockets {
        if stale {
            assert!(slot.pending_send.lock().unwrap().is_empty());
        } else {
            assert_eq!(slot.pending_send.lock().unwrap().len(), 2);
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&first));
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&next));
            assert!(slot.pending_send.lock().unwrap().is_empty());
            assert!(slot.write_queue.lock().unwrap().current.is_none());
        }
    }
    drop(held);
    fixture.footprint("held-arcs-released");
    digest
}

pub(crate) fn run_from_env() {
    const {
        assert!(!cfg!(feature = "test-observability"));
    }
    let nofile = rustix::process::getrlimit(rustix::process::Resource::Nofile);
    assert_eq!(
        nofile.current,
        Some(8192),
        "inherit the qualified RLIMIT_NOFILE soft limit"
    );
    println!("nofile_soft=8192 nofile_hard={:?}", nofile.maximum);
    let read = |name| std::env::var(name).unwrap();
    let work = match read("DREAM_SOCKET_EXIT_WORK").as_str() {
        "unrelated" => Work::Unrelated,
        "io" => Work::Io,
        "io-aligned" => Work::IoAligned,
        "requestor" => Work::Requestor,
        "controller" => Work::Controller,
        "populated" => Work::Populated,
        "stale" => Work::Stale,
        _ => panic!("unknown socket exit workload"),
    };
    let sockets: usize = read("DREAM_SOCKET_EXIT_SOCKETS").parse().unwrap();
    let total: usize = read("DREAM_SOCKET_EXIT_TOTAL").parse().unwrap();
    let cpus: Vec<usize> = read("DREAM_SOCKET_EXIT_CPUS")
        .split(',')
        .map(|cpu| cpu.parse().unwrap())
        .collect();
    assert!(matches!(cpus.len(), 1 | 4));
    assert!(sockets <= 4096 && total > 0 && total <= 65536 && total.is_multiple_of(cpus.len()));
    if work != Work::Unrelated {
        assert!(sockets > 0);
    }
    if !matches!(work, Work::Unrelated | Work::Io | Work::IoAligned) {
        assert_eq!(cpus, [2]);
    }
    if work == Work::Controller {
        assert_eq!(sockets, 1);
    }
    let allowed = rustix::thread::sched_getaffinity(None).unwrap();
    for (index, &cpu) in cpus.iter().enumerate() {
        assert!(cpu < rustix::thread::CpuSet::MAX_CPU && allowed.is_set(cpu));
        assert!(!cpus[..index].contains(&cpu));
    }
    pin(cpus[0]);
    let mut fixture = if work == Work::IoAligned {
        assert_eq!(sockets, cpus.len());
        let mut fixture = Fixture::new(0);
        for _ in &cpus {
            let owner = fixture.participant();
            fixture.component.add_socket_for(owner);
        }
        fixture
    } else {
        Fixture::new(sockets)
    };
    println!(
        "ordinary_library=true test=false observers=false associations={} topology=shared-reference-component",
        cfg!(feature = "socket-exit-associations")
    );
    println!(
        "slot_bytes={} registration_bytes={}",
        std::mem::size_of::<Slot>(),
        std::mem::size_of::<SelectRegistration>()
    );
    fixture.footprint("admitted");
    let digest = match work {
        Work::Unrelated => unrelated(&mut fixture, total, &cpus),
        Work::Io => io(&mut fixture, total, &cpus, false),
        Work::IoAligned => io(&mut fixture, total, &cpus, true),
        Work::Requestor => requestor(&mut fixture, total),
        Work::Controller => controller(&mut fixture, total),
        Work::Populated => retained(&mut fixture, total, false),
        Work::Stale => retained(&mut fixture, total, true),
    };
    assert_eq!(digest, total);
    fixture.footprint("completed");
    fixture.finish(work == Work::IoAligned);
    println!(
        "work={work:?} sockets={sockets} total={total} owners={} cpus={cpus:?}",
        cpus.len()
    );
    println!("work_digest={digest}");
}

/// Opaque component seats for the genuine four-scheduler consumer. The caller
/// retains the original Scheduler-created registry, liveness callback and owner.
/// No second close observer or replacement process identity is installed here.
pub struct ParallelSocketExitFixture(SocketSet);

impl ParallelSocketExitFixture {
    /// Populate an empty real scheduler registry under its admitted controller.
    ///
    /// # Panics
    /// Panics for a foreign/dead controller, unbound liveness, nonempty registry,
    /// or failed descriptor/association admission.
    pub fn new(registry: Arc<PrimSocketRegistry>, controller: Pid, sockets: usize) -> Self {
        assert!(controller.local_parts(&registry.identity_domain).is_some());
        assert!((registry
            .process_liveness
            .get()
            .expect("real scheduler liveness"))(&controller));
        assert!(registry.slots.lock().unwrap().is_empty());
        let fixture = Self(SocketSet::new(registry, controller, sockets));
        println!(
            "ordinary_library=true test=false observers=false associations={} topology=shared-scheduler-component",
            cfg!(feature = "socket-exit-associations")
        );
        println!(
            "slot_bytes={} registration_bytes={}",
            std::mem::size_of::<Slot>(),
            std::mem::size_of::<SelectRegistration>()
        );
        fixture.0.footprint("admitted");
        fixture
    }

    /// Check that completed unrelated exits preserved every original socket.
    ///
    /// # Panics
    /// Panics if the controller, exact slots, descriptor state or ownership changed.
    pub fn completed(&self) {
        let fixture = &self.0;
        assert!((fixture.registry.process_liveness.get().unwrap())(
            &fixture.controller
        ));
        let slots = fixture.registry.slots.lock().unwrap();
        assert_eq!(slots.len(), fixture.sockets.len());
        for (key, slot) in &fixture.sockets {
            assert!(Arc::ptr_eq(slots.get(key).unwrap(), slot));
            assert!(matches!(*slot.state.lock().unwrap(), SockState::Raw(_)));
            assert_eq!(slot.owner().as_ref(), Some(&fixture.controller));
        }
        drop(slots);
        assert!(fixture.registry.closed.lock().unwrap().is_empty());
        fixture.footprint("completed");
    }

    /// Check actual controller retirement and emit the verified work receipt.
    ///
    /// # Panics
    /// Panics if the controller remains live, a descriptor/closed record is
    /// missing, associations remain, or the caller does not name four workers.
    pub fn retired(self, total: usize, cpus: &[usize]) {
        let fixture = &self.0;
        assert!(!(fixture.registry.process_liveness.get().unwrap())(
            &fixture.controller
        ));
        assert!(fixture.registry.slots.lock().unwrap().is_empty());
        assert_eq!(
            fixture.registry.closed.lock().unwrap().len(),
            fixture.sockets.len()
        );
        for (_, slot) in &fixture.sockets {
            assert!(matches!(*slot.state.lock().unwrap(), SockState::Closed));
        }
        fixture.footprint("retired");
        #[cfg(feature = "socket-exit-associations")]
        assert_eq!(
            fixture.registry.exit_associations.component_footprint().0,
            0
        );
        assert_eq!(cpus.len(), 4);
        println!(
            "work=Unrelated sockets={} total={total} owners=4 cpus={cpus:?}",
            fixture.sockets.len()
        );
        println!("work_digest={total}");
    }
}
