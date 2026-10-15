//! Actual bounded lanes and owned sources, without executing or simulating a VM.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

struct Source {
    id: usize,
    retired: Arc<Vec<AtomicUsize>>,
}
impl dreamvm_nif::Encode for Source {
    fn encode_selected<'build>(
        &self,
        _: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        panic!("ingress transports the original source; this component does not run its encoder")
    }
}
impl Drop for Source {
    fn drop(&mut self) {
        assert_eq!(self.retired[self.id].fetch_add(1, Ordering::SeqCst), 0);
    }
}

struct Fixture {
    domain: dreamvm_term::VmIdentityDomain,
    retired: Arc<Vec<AtomicUsize>>,
}
impl Fixture {
    fn new(count: usize) -> Self {
        Self {
            domain: dreamvm_term::VmIdentityDomain::new(),
            retired: Arc::new((0..count).map(|_| AtomicUsize::new(0)).collect()),
        }
    }
    fn operation(&self, id: usize) -> HostOp {
        let pid = self
            .domain
            .mint_pid((id + 1).try_into().unwrap(), 0)
            .unwrap();
        HostOp::OffVmSendSource {
            from: pid.clone(),
            dest: SendDest::LocalPid(pid),
            source: SelectedHostSendSource::from_typed(Source {
                id,
                retired: Arc::clone(&self.retired),
            }),
        }
    }
    fn accept(&self, op: HostOp, seen: &mut [bool]) -> usize {
        let HostOp::OffVmSendSource { from, dest, source } = op else {
            panic!("original typed source operation")
        };
        assert_eq!(dest, SendDest::LocalPid(from.clone()));
        let (number, serial) = from.local_parts(&self.domain).unwrap();
        assert_eq!(serial, 0);
        let id = number as usize - 1;
        assert!(
            !std::mem::replace(&mut seen[id], true),
            "duplicate operation"
        );
        drop(source);
        assert_eq!(self.retired[id].load(Ordering::SeqCst), 1);
        id
    }
    fn verify(&self, seen: &[bool]) {
        assert!(seen.iter().all(|seen| *seen));
        assert!(
            self.retired
                .iter()
                .all(|count| count.load(Ordering::SeqCst) == 1)
        );
    }
}

fn lane(
    capacity: usize,
) -> (
    SelectedBoundedHostOpSender,
    tokio::sync::mpsc::Receiver<HostOp>,
    SelectedIngressGate,
) {
    let (raw, receiver) = tokio::sync::mpsc::channel(capacity);
    let gate = SelectedIngressGate::new();
    (
        SelectedBoundedHostOpSender::new(raw, gate.clone()),
        receiver,
        gate,
    )
}

fn fast(mode: &str, total: usize, populated: bool) {
    let prefix = if populated { 32 } else { 0 };
    let fixture = Fixture::new(total + prefix);
    let (sender, mut receiver, _gate) = lane(64);
    let mut seen = vec![false; total + prefix];
    for id in 0..prefix {
        sender.try_send(fixture.operation(id)).unwrap();
    }
    let runtime = (mode == "async").then(|| {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
    });
    for id in prefix..total + prefix {
        let op = fixture.operation(id);
        match mode {
            "blocking" => sender.blocking_send(op).unwrap(),
            "async" => runtime.as_ref().unwrap().block_on(sender.send(op)).unwrap(),
            "try" => sender.try_send(op).unwrap(),
            _ => unreachable!("validated fast mode"),
        }
        assert_eq!(
            fixture.accept(receiver.try_recv().unwrap(), &mut seen),
            id - prefix
        );
    }
    for id in total..total + prefix {
        assert_eq!(fixture.accept(receiver.try_recv().unwrap(), &mut seen), id);
    }
    assert!(receiver.try_recv().is_err());
    fixture.verify(&seen);
    println!(
        "accepted={} rejected=0 sources_retired={} prefix={prefix} capacity=64",
        total + prefix,
        total + prefix
    );
}

fn threaded(total: usize, owners: usize, populated: bool) {
    let prefix = if populated { 32 } else { 0 };
    let capacity = if populated { 64 } else { total + 1 };
    let fixture = Fixture::new(total + prefix);
    let (sender, mut receiver, _gate) = lane(capacity);
    let mut seen = vec![false; total + prefix];
    for id in 0..prefix {
        sender.try_send(fixture.operation(id)).unwrap();
    }
    let barrier = Barrier::new(owners + 1);
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for owner in 0..owners {
            let sender = &sender;
            let fixture = &fixture;
            let barrier = &barrier;
            workers.push(scope.spawn(move || {
                barrier.wait();
                for index in 0..total / owners {
                    let id = prefix + owner * (total / owners) + index;
                    sender.blocking_send(fixture.operation(id)).unwrap();
                }
            }));
        }
        barrier.wait();
        // A populated lane has a normal concurrent consumer; capacity misses
        // are genuine scheduler-dependent behavior, not a fixed poll count.
        if populated {
            let mut next = vec![0; owners];
            for ordinal in 0..total + prefix {
                let id = fixture.accept(receiver.blocking_recv().unwrap(), &mut seen);
                if ordinal < prefix {
                    assert_eq!(id, ordinal);
                } else {
                    let owner = (id - prefix) / (total / owners);
                    let index = (id - prefix) % (total / owners);
                    assert_eq!(index, next[owner], "original producer FIFO");
                    next[owner] += 1;
                }
            }
            assert!(next.into_iter().all(|count| count == total / owners));
        }
        for worker in workers {
            worker.join().unwrap();
        }
    });
    if !populated {
        let mut next = vec![0; owners];
        for _ in 0..total {
            let id = fixture.accept(receiver.try_recv().unwrap(), &mut seen);
            let owner = id / (total / owners);
            assert_eq!(id % (total / owners), next[owner], "original producer FIFO");
            next[owner] += 1;
        }
        assert!(next.into_iter().all(|count| count == total / owners));
    }
    assert!(receiver.try_recv().is_err());
    fixture.verify(&seen);
    println!(
        "accepted={} rejected=0 sources_retired={} prefix={prefix} capacity={capacity} producers={owners}",
        total + prefix,
        total + prefix
    );
}

fn pressure(mode: &str, owners: usize, hold: Duration) {
    let fixture = Fixture::new(owners + 1);
    let (sender, receiver, gate) = lane(1);
    let mut receiver = Some(receiver);
    let mut seen = vec![false; owners + 1];
    sender.try_send(fixture.operation(0)).unwrap();
    let ready = Barrier::new(owners + 1);
    let finished = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for owner in 0..owners {
            let sender = &sender;
            let fixture = &fixture;
            let ready = &ready;
            let finished = &finished;
            workers.push(scope.spawn(move || {
                let op = fixture.operation(owner + 1);
                ready.wait();
                let started = Instant::now();
                let result = sender.blocking_send(op);
                let completed = Instant::now();
                finished.fetch_add(1, Ordering::SeqCst);
                (owner + 1, started, completed, result)
            }));
        }
        ready.wait();
        let held_from = Instant::now();
        std::thread::sleep(hold);
        let released = Instant::now();
        assert_eq!(finished.load(Ordering::SeqCst), 0, "capacity remains held");
        match mode {
            "release" => {
                assert_eq!(
                    fixture.accept(receiver.as_mut().unwrap().try_recv().unwrap(), &mut seen),
                    0
                );
                for _ in 0..owners {
                    fixture.accept(
                        receiver.as_mut().unwrap().blocking_recv().unwrap(),
                        &mut seen,
                    );
                }
            }
            "physical-close" => {
                drop(receiver.take());
                // The physical receiver retires its original queued source.
                seen[0] = true;
                assert_eq!(fixture.retired[0].load(Ordering::SeqCst), 1);
            }
            "gate-close" => {
                gate.close();
                assert!(
                    !receiver.as_ref().unwrap().is_closed(),
                    "physical receiver remains open"
                );
            }
            _ => unreachable!("validated pressure mode"),
        }
        for worker in workers {
            let (id, started, completed, result) = worker.join().unwrap();
            assert!(started < released && completed >= released);
            if mode == "release" {
                assert!(result.is_ok());
            } else {
                assert_eq!(fixture.accept(result.unwrap_err().into_op(), &mut seen), id);
            }
            println!(
                "producer={} wait_ns={} after_release_ns={}",
                id - 1,
                completed.duration_since(started).as_nanos(),
                completed.duration_since(released).as_nanos()
            );
        }
        if mode == "gate-close" {
            let receiver = receiver.as_mut().unwrap();
            assert_eq!(fixture.accept(receiver.try_recv().unwrap(), &mut seen), 0);
            assert!(receiver.try_recv().is_err());
        }
        println!(
            "hold_requested_ns={} hold_actual_ns={}",
            hold.as_nanos(),
            released.duration_since(held_from).as_nanos()
        );
    });
    fixture.verify(&seen);
    println!(
        "accepted={} rejected={} sources_retired={} receiver_alive={}",
        if mode == "release" { owners + 1 } else { 1 },
        if mode == "release" { 0 } else { owners },
        owners + 1,
        receiver.is_some()
    );
}

pub(crate) fn run_from_env() {
    let mode = std::env::var("DREAM_INGRESS_WORK").unwrap();
    let owners: usize = std::env::var("DREAM_INGRESS_OWNERS")
        .unwrap()
        .parse()
        .unwrap();
    let total: usize = std::env::var("DREAM_INGRESS_TOTAL")
        .unwrap()
        .parse()
        .unwrap();
    let hold_ms: u64 = std::env::var("DREAM_INGRESS_HOLD_MS")
        .unwrap()
        .parse()
        .unwrap();
    assert!(matches!(owners, 1 | 4) && total > 0 && total <= 65536 && total.is_multiple_of(owners));
    let probe = SelectedIngressGate::new();
    println!(
        "ordinary_library=true test=false component=bounded-ingress parking={} gate_handle_bytes={} gate_backing_bytes={} sender_bytes={} affinity=inherited",
        cfg!(feature = "blocking-ingress-parking"),
        std::mem::size_of_val(&probe),
        std::mem::size_of_val(&*probe.0),
        std::mem::size_of::<SelectedBoundedHostOpSender>()
    );
    match mode.as_str() {
        "blocking" | "populated" if owners == 4 => threaded(total, owners, mode == "populated"),
        "blocking" | "populated" => fast("blocking", total, mode == "populated"),
        "async" | "try" => {
            assert_eq!(owners, 1);
            fast(&mode, total, false);
        }
        "release" | "physical-close" | "gate-close" => {
            assert_eq!(total, owners);
            assert!(hold_ms > 0 && hold_ms <= 1000);
            pressure(&mode, owners, Duration::from_millis(hold_ms));
        }
        _ => panic!("unknown ingress component work"),
    }
    println!("work_digest={mode}:{owners}:{total}:{hold_ms}");
}
