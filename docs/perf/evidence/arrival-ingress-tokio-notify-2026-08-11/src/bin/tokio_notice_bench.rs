#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Instant;

use arrival_ingress_tokio_notify::candidate_a::{self, AdmissionPin, WakeClaim, WakeNotice};
use arrival_ingress_tokio_notify::common::{
    CellId, CounterSnapshot, NoticeTransport, Payload, PayloadAudit, StageClass, WaitOutcome,
    full_cycle_key, resident_rss_bytes,
};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::Notify;

const USAGE: &str = "usage: tokio-notice-bench \
WORKLOAD POPULATION PRODUCERS ITERATIONS BURST HOMES PENDING\n\
workloads: pristine-n1 installed-n1 remote burst wait \
movement-restamp close-reuse shutdown-empty shutdown-populated";

#[derive(Debug)]
struct Args {
    workload: String,
    population: usize,
    producers: usize,
    iterations: usize,
    burst: usize,
    homes: usize,
    pending: usize,
}

impl Args {
    fn parse() -> Self {
        let mut values = std::env::args().skip(1);
        let workload = values.next().unwrap_or_else(|| panic!("{USAGE}"));
        let args = Self {
            workload,
            population: parse(values.next(), "population"),
            producers: parse(values.next(), "producers"),
            iterations: parse(values.next(), "iterations"),
            burst: parse(values.next(), "burst"),
            homes: parse(values.next(), "homes"),
            pending: parse(values.next(), "pending"),
        };
        assert!(
            values.next().is_none(),
            "unexpected trailing argument\n{USAGE}"
        );
        args.validate();
        args
    }

    fn validate(&self) {
        assert!(self.population > 0, "population must be nonzero");
        assert!(matches!(self.producers, 1 | 2), "producers must be 1 or 2");
        assert!(self.burst > 0, "burst must be nonzero");
        assert!(self.homes > 0, "homes must be nonzero");
        match self.workload.as_str() {
            "pristine-n1" | "installed-n1" => {
                assert_eq!(self.population, 1, "N=1 workload has one cell");
                assert_eq!(self.producers, 1, "N=1 workload has one producer");
                assert_eq!(self.homes, 1, "N=1 workload has one home");
                assert_eq!(self.pending, 0, "N=1 workload has no shutdown backlog");
            }
            "remote" | "burst" | "wait" => {
                assert_eq!(self.pending, 0, "delivery workload has no shutdown backlog");
            }
            "movement-restamp" => {
                assert_eq!(self.population, 1, "movement row has one stable cell");
                assert_eq!(self.producers, 1, "movement row has one producer");
                assert!(self.homes >= 2, "movement row needs at least two homes");
                assert_eq!(self.pending, 0, "movement row has no shutdown backlog");
            }
            "close-reuse" => {
                assert_eq!(self.population, 1, "reuse row has one stable seat");
                assert_eq!(self.producers, 1, "reuse row has one producer");
                assert_eq!(self.pending, 0, "reuse row has no shutdown backlog");
            }
            "shutdown-empty" => {
                assert_eq!(self.pending, 0, "empty shutdown has no pending entries");
            }
            "shutdown-populated" => {
                assert!(self.pending > 0, "populated shutdown needs pending entries");
            }
            _ => panic!("unknown workload {}\n{USAGE}", self.workload),
        }
    }
}

#[derive(Default)]
struct OrderAudit {
    lanes: HashMap<(u64, u64), LaneSpan>,
    entries: usize,
}

struct LaneSpan {
    first: u64,
    next: u64,
}

impl OrderAudit {
    fn observe(&mut self, cell: CellId, payload: &Payload) {
        let sequence = payload.sequence();
        let lane = self
            .lanes
            .entry((cell.0, payload.sender()))
            .or_insert(LaneSpan {
                first: sequence,
                next: sequence,
            });
        assert_eq!(
            sequence,
            lane.next,
            "sender-target FIFO changed for cell {} sender {}",
            cell.0,
            payload.sender()
        );
        lane.next = lane.next.checked_add(1).expect("FIFO sequence overflowed");
        self.entries += 1;
    }
}

#[derive(Default)]
struct DrainStats {
    checksum: u64,
    applied: usize,
    notices: usize,
    order: OrderAudit,
}

impl DrainStats {
    fn merge(&mut self, other: Self) {
        self.checksum = self.checksum.wrapping_add(other.checksum);
        self.applied += other.applied;
        self.notices += other.notices;
        for (key, span) in other.order.lanes {
            match self.order.lanes.entry(key) {
                std::collections::hash_map::Entry::Occupied(mut old) => {
                    assert_eq!(span.first, old.get().next, "FIFO spans remain contiguous");
                    old.get_mut().next = span.next;
                }
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(span);
                }
            }
        }
        self.order.entries += other.order.entries;
    }
}

#[derive(Default)]
struct RetiredStats {
    accepted: u64,
    observed: u64,
    terminal: u64,
    counters: CounterSnapshot,
}

struct Output {
    setup_ns: u128,
    elapsed_ns: u128,
    rss_before: u64,
    rss_after_setup: u64,
    rss_after: u64,
    installed: usize,
    cell_requested_bytes: usize,
    transport_incremental_requested_bytes: usize,
    transport_harness_total_requested_bytes: usize,
    arc_control_requested_bytes: usize,
    harness_cell_vec_bytes: usize,
    accepted: u64,
    observed: u64,
    recoverable: usize,
    queued: usize,
    terminal: u64,
    reservations: usize,
    active_claims: usize,
    fixed_local_operations: u64,
    fixed_transactions: u64,
    fixed_entries: u64,
    fixed_notices: u64,
    fixed_blocking_waits: u64,
    counters: CounterSnapshot,
    transport_pending: usize,
    transport_enqueued: u64,
    notify_count: u64,
    classified_notices: usize,
    shutdown_notices: usize,
    applied: usize,
    fifo_lanes: usize,
    constructed: usize,
    dropped: usize,
    checksum: u64,
}

fn parse<T: std::str::FromStr>(value: Option<String>, name: &str) -> T {
    value
        .unwrap_or_else(|| panic!("missing {name}\n{USAGE}"))
        .parse()
        .unwrap_or_else(|_| panic!("invalid {name}\n{USAGE}"))
}

fn runtime(homes: usize) -> Runtime {
    Builder::new_multi_thread()
        .worker_threads(homes.max(2))
        .thread_name("tokio-notice-bench")
        .build()
        .expect("Tokio benchmark runtime builds")
}

fn install_empty(seat: &Arc<candidate_a::Seat>, transport: &Arc<NoticeTransport<WakeNotice>>) {
    drop(
        seat.resolve_with_transport(transport)
            .and_then(AdmissionPin::try_reserve_nif)
            .expect("install candidate-A ingress"),
    );
}

fn stage(
    seat: &Arc<candidate_a::Seat>,
    transport: &Arc<NoticeTransport<WakeNotice>>,
    payload: Payload,
) -> Option<WakeClaim> {
    seat.resolve_with_transport(transport)
        .and_then(|pin| pin.try_stage(payload, StageClass::SendPlain))
        .expect("candidate-A stage")
}

fn post(claim: Option<WakeClaim>) {
    if let Some(claim) = claim {
        claim.post().expect("candidate-A wake post");
    }
}

fn checksum_payload(payload: &Payload) -> u64 {
    let rotation = ((payload.sender().wrapping_mul(17) ^ payload.sequence()) % 63) as u32;
    payload.digest().rotate_left(rotation)
}

fn dispatch_notice(
    notice: WakeNotice,
    transport: &Arc<NoticeTransport<WakeNotice>>,
    stats: &mut DrainStats,
) {
    stats.notices += 1;
    let route = notice.route();
    let wake = notice.wake();
    let (cell, _, _) = notice.into_parts();
    let notice = WakeNotice::new(Arc::clone(&cell), route, wake);
    let Some(owner) = cell.accept_notice(notice, transport) else {
        return;
    };
    let mut batch = owner
        .begin_batch()
        .expect("accepted notice begins owner batch");
    while let Some(entry) = batch.next_entry() {
        stats.order.observe(route.cell_id, entry.payload());
        stats.checksum = stats
            .checksum
            .wrapping_add(checksum_payload(entry.payload()));
        entry.commit();
        stats.applied += 1;
    }
    if let Some(claim) = batch.finish().expect("complete owner batch finishes") {
        claim.post().expect("owner repost succeeds");
    }
}

fn dispatch_batch_into(
    notices: impl IntoIterator<Item = WakeNotice>,
    transport: &Arc<NoticeTransport<WakeNotice>>,
    stats: &mut DrainStats,
) {
    for notice in notices {
        dispatch_notice(notice, transport, stats);
    }
}

fn dispatch_home_into(
    transport: &Arc<NoticeTransport<WakeNotice>>,
    home: usize,
    stats: &mut DrainStats,
) {
    dispatch_batch_into(transport.take(home), transport, stats);
}

fn dispatch_all_into(
    transport: &Arc<NoticeTransport<WakeNotice>>,
    homes: usize,
    stats: &mut DrainStats,
) {
    loop {
        let mut saw_notice = false;
        for home in 0..homes {
            let notices = transport.take(home);
            saw_notice |= !notices.is_empty();
            dispatch_batch_into(notices, transport, stats);
        }
        if !saw_notice {
            return;
        }
    }
}

fn add_counters(total: &mut CounterSnapshot, value: CounterSnapshot) {
    total.delivery_attempts += value.delivery_attempts;
    total.delivery_rejects += value.delivery_rejects;
    total.transactions += value.transactions;
    total.entries += value.entries;
    total.initial_notices += value.initial_notices;
    total.reposts += value.reposts;
    total.terminal_notices += value.terminal_notices;
    total.reservation_attempts += value.reservation_attempts;
    total.reservation_commits += value.reservation_commits;
    total.reservation_rejects += value.reservation_rejects;
    total.reservation_drops += value.reservation_drops;
}

fn sum_counters(cells: &[Arc<candidate_a::Seat>]) -> CounterSnapshot {
    let mut total = CounterSnapshot::default();
    for cell in cells {
        add_counters(&mut total, cell.counters());
    }
    total
}

fn producer_range(total: usize, producers: usize, producer: usize) -> std::ops::Range<usize> {
    (total * producer / producers)..(total * (producer + 1) / producers)
}

fn target_for_entry(sequence: usize, args: &Args) -> usize {
    full_cycle_key(sequence, args.population)
}

fn expected_remote_notices(args: &Args) -> u64 {
    let mut touched = HashSet::new();
    for sequence in 0..args.iterations {
        touched.insert(target_for_entry(sequence, args));
    }
    touched.len() as u64
}

fn expected_burst_notices(args: &Args) -> u64 {
    let mut touched = HashSet::new();
    for producer in 0..args.producers {
        let range = producer_range(args.iterations, args.producers, producer);
        for (round, _) in range.clone().step_by(args.burst).enumerate() {
            touched.insert(full_cycle_key(range.start + round, args.population));
        }
    }
    touched.len() as u64
}

fn run_parallel_stage(
    args: &Args,
    cells: &[Arc<candidate_a::Seat>],
    transport: &Arc<NoticeTransport<WakeNotice>>,
    audit: &'static PayloadAudit,
    burst_mode: bool,
) {
    let cells = Arc::new(cells.to_vec());
    let ready = Arc::new(Barrier::new(args.producers + 1));
    thread::scope(|scope| {
        for producer in 0..args.producers {
            let cells = Arc::clone(&cells);
            let transport = Arc::clone(transport);
            let ready = Arc::clone(&ready);
            scope.spawn(move || {
                let mut next_per_target = vec![0_u64; args.population];
                ready.wait();
                let range = producer_range(args.iterations, args.producers, producer);
                if burst_mode {
                    for (round, start) in range.clone().step_by(args.burst).enumerate() {
                        let target = full_cycle_key(range.start + round, args.population);
                        let entries = args.burst.min(range.end - start);
                        let mut first_claim = None;
                        for _ in 0..entries {
                            let sequence = next_per_target[target];
                            next_per_target[target] += 1;
                            let claim = stage(
                                &cells[target],
                                &transport,
                                Payload::new_with_audit(producer as u64, sequence, audit),
                            );
                            if first_claim.is_none() {
                                first_claim = claim;
                            } else {
                                assert!(claim.is_none(), "one quiet-to-live claim per burst");
                            }
                        }
                        post(first_claim);
                    }
                } else {
                    for iteration in range {
                        let target = target_for_entry(iteration, args);
                        let sequence = next_per_target[target];
                        next_per_target[target] += 1;
                        post(stage(
                            &cells[target],
                            &transport,
                            Payload::new_with_audit(producer as u64, sequence, audit),
                        ));
                    }
                }
            });
        }
        ready.wait();
    });
}

async fn wait_receiver(
    transport: Arc<NoticeTransport<WakeNotice>>,
    cells: Arc<Vec<Arc<candidate_a::Seat>>>,
    ready: Arc<Barrier>,
    rounds: usize,
) -> DrainStats {
    let mut stats = DrainStats::default();
    for round in 0..rounds {
        let target = full_cycle_key(round, cells.len());
        let home = target % transport.homes();
        let WaitOutcome::Batch(notices) = transport.wait_and_take_after_ready(home, &ready).await
        else {
            panic!("wait workload transport remains live");
        };
        dispatch_batch_into(notices, &transport, &mut stats);
        assert!(cells[target].park_ready(), "drained owner can park");
    }
    stats
}

fn run_wait(
    runtime: &Runtime,
    args: &Args,
    cells: &[Arc<candidate_a::Seat>],
    transport: &Arc<NoticeTransport<WakeNotice>>,
    audit: &'static PayloadAudit,
) -> DrainStats {
    let rounds = args.iterations.div_ceil(args.producers);
    let ready = Arc::new(Barrier::new(args.producers + 1));
    let staged = Arc::new(Barrier::new(args.producers));
    let receiver = runtime.spawn(wait_receiver(
        Arc::clone(transport),
        Arc::new(cells.to_vec()),
        Arc::clone(&ready),
        rounds,
    ));
    thread::scope(|scope| {
        for producer in 0..args.producers {
            let cells = cells.to_vec();
            let transport = Arc::clone(transport);
            let ready = Arc::clone(&ready);
            let staged = Arc::clone(&staged);
            scope.spawn(move || {
                let mut next_per_target = vec![0_u64; args.population];
                for round in 0..rounds {
                    let target = full_cycle_key(round, args.population);
                    ready.wait();
                    let entry = round * args.producers + producer;
                    let claim = (entry < args.iterations).then(|| {
                        let sequence = next_per_target[target];
                        next_per_target[target] += 1;
                        stage(
                            &cells[target],
                            &transport,
                            Payload::new_with_audit(producer as u64, sequence, audit),
                        )
                    });
                    staged.wait();
                    post(claim.flatten());
                }
            });
        }
    });
    runtime
        .block_on(receiver)
        .expect("dedicated Tokio receiver joins")
}

fn run_pristine_n1(args: &Args) {
    let audit: &'static PayloadAudit = Box::leak(Box::new(PayloadAudit::new()));
    let rss_before = resident_rss_bytes();
    let start = Instant::now();
    let mut checksum = 0_u64;
    for sequence in 0..args.iterations {
        let payload = Payload::new_with_audit(0, sequence as u64, audit);
        checksum = checksum.wrapping_add(candidate_a::Cell::local_n1_bypass(payload));
    }
    let elapsed_ns = start.elapsed().as_nanos();
    let rss_after = resident_rss_bytes();
    let (constructed, dropped) = audit.snapshot();
    assert_eq!(
        constructed, dropped,
        "pristine local payloads are fully consumed"
    );
    print_output(
        args,
        &Output {
            setup_ns: 0,
            elapsed_ns,
            rss_before,
            rss_after_setup: rss_before,
            rss_after,
            installed: 0,
            cell_requested_bytes: 0,
            transport_incremental_requested_bytes: 0,
            transport_harness_total_requested_bytes: 0,
            arc_control_requested_bytes: 0,
            harness_cell_vec_bytes: 0,
            accepted: 0,
            observed: 0,
            recoverable: 0,
            queued: 0,
            terminal: 0,
            reservations: 0,
            active_claims: 0,
            fixed_local_operations: args.iterations as u64,
            fixed_transactions: 0,
            fixed_entries: 0,
            fixed_notices: 0,
            fixed_blocking_waits: 0,
            counters: CounterSnapshot::default(),
            transport_pending: 0,
            transport_enqueued: 0,
            notify_count: 0,
            classified_notices: 0,
            shutdown_notices: 0,
            applied: 0,
            fifo_lanes: 0,
            constructed,
            dropped,
            checksum,
        },
    );
}

fn run_candidate(args: &Args) {
    // Production already owns its runtime and per-scheduler Notify. Only the
    // true blocking-wait row needs a runtime in this standalone process. Keep
    // both the optional runtime and scheduler-owned Notify stand-ins outside
    // candidate setup RSS and the timed operation.
    let runtime = (args.workload == "wait").then(|| runtime(args.homes));
    let scheduler_notifies = (0..args.homes).map(|_| Arc::new(Notify::new())).collect();
    let rss_before = resident_rss_bytes();
    let setup_start = Instant::now();
    let transport = NoticeTransport::from_notifies(scheduler_notifies, 0);
    let queue_capacity = args
        .burst
        .max(args.pending.div_ceil(args.population))
        .max(1);
    let cells: Vec<_> = (0..args.population)
        .map(|index| {
            candidate_a::Seat::new_with_transport(
                index % args.homes,
                queue_capacity,
                &transport,
                CellId((index + 1) as u64),
            )
        })
        .collect();
    for cell in &cells {
        install_empty(cell, &transport);
    }
    let mut covered = vec![false; args.population];
    for iteration in 0..args.population {
        let target = full_cycle_key(iteration, args.population);
        assert!(!covered[target], "full-cycle key repeats before coverage");
        covered[target] = true;
    }
    assert!(covered.into_iter().all(|seen| seen));

    let audit: &'static PayloadAudit = Box::leak(Box::new(PayloadAudit::new()));
    let mut shutdown_expected_notices = 0_u64;
    if args.workload == "shutdown-populated" {
        let mut next_per_lane = vec![vec![0_u64; args.population]; args.producers];
        let mut touched = HashSet::new();
        for entry in 0..args.pending {
            let producer = entry % args.producers;
            let target = full_cycle_key(entry, args.population);
            touched.insert(target);
            let sequence = next_per_lane[producer][target];
            next_per_lane[producer][target] += 1;
            post(stage(
                &cells[target],
                &transport,
                Payload::new_with_audit(producer as u64, sequence, audit),
            ));
        }
        shutdown_expected_notices = touched.len() as u64;
    }

    let installed_at_setup = cells
        .iter()
        .filter(|cell| cell.snapshot().installed)
        .count();
    let cell_requested_bytes_at_setup: usize = cells
        .iter()
        .map(|cell| cell.retained_bytes_excluding_transport())
        .sum();
    let transport_incremental_requested_bytes_at_setup = transport.requested_bytes_for_evidence();
    let transport_harness_total_requested_bytes_at_setup =
        transport.harness_total_requested_bytes_for_evidence();
    let arc_control_requested_bytes_at_setup =
        ((args.population * 2) + installed_at_setup + 1) * 2 * std::mem::size_of::<usize>();
    let harness_cell_vec_bytes = cells.capacity() * std::mem::size_of::<Arc<candidate_a::Seat>>();

    let setup_ns = setup_start.elapsed().as_nanos();
    let rss_after_setup = resident_rss_bytes();
    let start = Instant::now();
    let mut drains = DrainStats::default();
    let mut retired = RetiredStats::default();
    let mut shutdown_notices = 0_usize;
    let (fixed_transactions, fixed_entries, fixed_notices, fixed_waits) =
        match args.workload.as_str() {
            "installed-n1" => {
                assert_eq!(args.burst, 1, "installed N=1 row uses single sends");
                for next in 0..args.iterations {
                    post(stage(
                        &cells[0],
                        &transport,
                        Payload::new_with_audit(0, next as u64, audit),
                    ));
                    dispatch_home_into(&transport, 0, &mut drains);
                }
                let entries = args.iterations as u64;
                (entries, entries, entries, 0)
            }
            "remote" => {
                if args.producers == 1 {
                    let mut next_per_target = vec![0_u64; args.population];
                    for iteration in 0..args.iterations {
                        let target = target_for_entry(iteration, args);
                        let sequence = next_per_target[target];
                        next_per_target[target] += 1;
                        post(stage(
                            &cells[target],
                            &transport,
                            Payload::new_with_audit(0, sequence, audit),
                        ));
                        dispatch_home_into(&transport, target % args.homes, &mut drains);
                    }
                } else {
                    run_parallel_stage(args, &cells, &transport, audit, false);
                    dispatch_all_into(&transport, args.homes, &mut drains);
                }
                let entries = args.iterations as u64;
                let notices = if args.producers == 1 {
                    entries
                } else {
                    expected_remote_notices(args)
                };
                (entries, entries, notices, 0)
            }
            "burst" => {
                if args.producers == 1 {
                    let mut next_per_target = vec![0_u64; args.population];
                    for (round, start) in (0..args.iterations).step_by(args.burst).enumerate() {
                        let target = full_cycle_key(round, args.population);
                        let entries = args.burst.min(args.iterations - start);
                        let mut first_claim = None;
                        for _ in 0..entries {
                            let sequence = next_per_target[target];
                            next_per_target[target] += 1;
                            let claim = stage(
                                &cells[target],
                                &transport,
                                Payload::new_with_audit(0, sequence, audit),
                            );
                            if first_claim.is_none() {
                                first_claim = claim;
                            } else {
                                assert!(claim.is_none(), "one quiet-to-live claim per burst");
                            }
                        }
                        post(first_claim);
                        dispatch_home_into(&transport, target % args.homes, &mut drains);
                    }
                } else {
                    run_parallel_stage(args, &cells, &transport, audit, true);
                    dispatch_all_into(&transport, args.homes, &mut drains);
                }
                let entries = args.iterations as u64;
                let notices = if args.producers == 1 {
                    args.iterations.div_ceil(args.burst) as u64
                } else {
                    expected_burst_notices(args)
                };
                (entries, entries, notices, 0)
            }
            "wait" => {
                drains.merge(run_wait(
                    runtime.as_ref().expect("wait row constructed a runtime"),
                    args,
                    &cells,
                    &transport,
                    audit,
                ));
                let entries = args.iterations as u64;
                let waits = args.iterations.div_ceil(args.producers) as u64;
                (entries, entries, waits, waits)
            }
            "movement-restamp" => {
                let mut home = 0;
                for next in 0..args.iterations {
                    post(stage(
                        &cells[0],
                        &transport,
                        Payload::new_with_audit(0, next as u64, audit),
                    ));
                    home = (home + 1) % args.homes;
                    cells[0]
                        .move_to_with_transport(home, &transport)
                        .expect("movement restamps the armed wake");
                    let before = drains.applied;
                    dispatch_all_into(&transport, args.homes, &mut drains);
                    assert_eq!(
                        drains.applied,
                        before + 1,
                        "exactly one moved entry applies"
                    );
                }
                let entries = args.iterations as u64;
                (entries, entries, entries * 2, 0)
            }
            "close-reuse" => {
                for next in 0..args.iterations {
                    post(stage(
                        &cells[0],
                        &transport,
                        Payload::new_with_audit(0, next as u64, audit),
                    ));
                    dispatch_home_into(&transport, 0, &mut drains);
                    let snapshot = cells[0].snapshot();
                    let counters = cells[0].counters();
                    let terminal = cells[0].close().expect("close live generation");
                    assert!(terminal.is_empty(), "drained generation closes empty");
                    retired.accepted += snapshot.accepted;
                    retired.observed += snapshot.observed;
                    retired.terminal += snapshot.terminal;
                    add_counters(&mut retired.counters, counters);
                    cells[0]
                        .publish_fresh_with_transport(0, &transport)
                        .expect("publish fresh generation after old pins drain");
                }
                let entries = args.iterations as u64;
                (entries, entries, entries, 0)
            }
            "shutdown-empty" | "shutdown-populated" => {
                for cell in &cells {
                    let snapshot = cell.snapshot();
                    let counters = cell.counters();
                    let terminal = cell.close().expect("shutdown terminalizes cell");
                    retired.accepted += snapshot.accepted;
                    retired.observed += snapshot.observed;
                    retired.terminal += terminal.len() as u64;
                    add_counters(&mut retired.counters, counters);
                    for payload in terminal {
                        drains.order.observe(snapshot.route.cell_id, &payload);
                        drains.checksum = drains.checksum.wrapping_add(checksum_payload(&payload));
                        drop(payload);
                    }
                }
                let drained = transport.shutdown();
                for notices in drained {
                    shutdown_notices += notices.len();
                    dispatch_batch_into(notices, &transport, &mut drains);
                }
                let entries = args.pending as u64;
                (entries, entries, shutdown_expected_notices, 0)
            }
            _ => unreachable!("workload was validated"),
        };
    let elapsed_ns = start.elapsed().as_nanos();
    let rss_after = resident_rss_bytes();

    let mut accepted = retired.accepted;
    let mut observed = retired.observed;
    let mut recoverable = 0_usize;
    let mut queued = 0_usize;
    let mut terminal = retired.terminal;
    let mut reservations = 0_usize;
    let mut active_claims = 0_usize;
    for cell in &cells {
        let snapshot = cell.snapshot();
        snapshot.assert_conserved();
        accepted += snapshot.accepted;
        observed += snapshot.observed;
        recoverable += snapshot.recoverable;
        queued += snapshot.queued;
        terminal += snapshot.terminal;
        reservations += snapshot.reservations;
        active_claims += snapshot.active_claims;
        if !matches!(
            args.workload.as_str(),
            "shutdown-empty" | "shutdown-populated"
        ) {
            assert!(cell.park_ready(), "every retained live cell is park-ready");
        }
    }
    assert_eq!(recoverable, 0, "no owner batch retained");
    assert_eq!(queued, 0, "no ingress queue retained");
    assert_eq!(reservations, 0, "no NIF reservation retained");
    assert_eq!(active_claims, 0, "no owner claim retained");
    assert_eq!(transport.pending(), 0, "no typed notice retained");
    assert_eq!(accepted, observed + terminal, "all accepted entries settle");
    assert_eq!(
        accepted, fixed_entries,
        "workload accepts its fixed entry count"
    );
    assert_eq!(
        observed, drains.applied as u64,
        "observed entries were applied"
    );
    assert_eq!(
        drains.order.entries as u64, fixed_entries,
        "every entry is FIFO-audited"
    );
    assert!(
        drains.order.lanes.values().all(|lane| lane.first == 0),
        "every sender-target FIFO begins at zero"
    );

    let mut counters = sum_counters(&cells);
    add_counters(&mut counters, retired.counters);
    assert_eq!(drains.notices as u64, fixed_notices);
    #[cfg(feature = "validation-observers")]
    {
        assert_eq!(
            counters.delivery_rejects, 0,
            "benchmark has no rejected delivery"
        );
        assert_eq!(counters.transactions, fixed_transactions);
        assert_eq!(counters.entries, fixed_entries);
        assert_eq!(counters.delivery_attempts, fixed_transactions);
        assert_eq!(transport.enqueued_count(), fixed_notices);
        assert_eq!(transport.notify_count(), fixed_notices);
        assert_eq!(
            counters.reservation_attempts,
            counters.reservation_commits
                + counters.reservation_rejects
                + counters.reservation_drops,
            "every setup reservation settles"
        );
    }

    let (constructed, dropped) = audit.snapshot();
    #[cfg(feature = "validation-observers")]
    {
        assert_eq!(constructed, fixed_entries as usize);
        assert_eq!(
            constructed, dropped,
            "every payload is applied or terminalized"
        );
    }
    print_output(
        args,
        &Output {
            setup_ns,
            elapsed_ns,
            rss_before,
            rss_after_setup,
            rss_after,
            installed: installed_at_setup,
            cell_requested_bytes: cell_requested_bytes_at_setup,
            transport_incremental_requested_bytes: transport_incremental_requested_bytes_at_setup,
            transport_harness_total_requested_bytes:
                transport_harness_total_requested_bytes_at_setup,
            arc_control_requested_bytes: arc_control_requested_bytes_at_setup,
            harness_cell_vec_bytes,
            accepted,
            observed,
            recoverable,
            queued,
            terminal,
            reservations,
            active_claims,
            fixed_local_operations: 0,
            fixed_transactions,
            fixed_entries,
            fixed_notices,
            fixed_blocking_waits: fixed_waits,
            counters,
            transport_pending: transport.pending(),
            transport_enqueued: transport.enqueued_count(),
            notify_count: transport.notify_count(),
            classified_notices: drains.notices,
            shutdown_notices,
            applied: drains.applied,
            fifo_lanes: drains.order.lanes.len(),
            constructed,
            dropped,
            checksum: drains.checksum,
        },
    );
}

fn print_output(args: &Args, output: &Output) {
    let (seat_bytes, cell_bytes, ingress_bytes, state_bytes) =
        candidate_a::Cell::layout_bytes_for_evidence();
    let requested_incremental_bytes = output
        .cell_requested_bytes
        .saturating_add(output.transport_incremental_requested_bytes)
        .saturating_add(output.arc_control_requested_bytes);
    let requested_harness_total_bytes = output
        .cell_requested_bytes
        .saturating_add(output.transport_harness_total_requested_bytes)
        .saturating_add(output.arc_control_requested_bytes)
        .saturating_add(output.harness_cell_vec_bytes);
    let row_role = match (args.workload.as_str(), args.producers) {
        ("burst" | "wait", 2) => "tokio-contextual-p2",
        ("movement-restamp" | "close-reuse", _) => "correctness-context",
        ("shutdown-empty" | "shutdown-populated", _) => "shutdown-context",
        _ => "matched-control",
    };
    println!(
        concat!(
            "{{\"candidate\":\"A-mutex-cohort\",\"transport\":\"tokio-notify-1.52.3\",",
            "\"workload\":\"{}\",\"row_role\":\"{}\",",
            "\"population\":{},\"producers\":{},",
            "\"iterations\":{},\"burst\":{},\"homes\":{},\"pending\":{},",
            "\"setup_ns\":{},\"elapsed_ns\":{},\"rss_before\":{},",
            "\"rss_after_setup\":{},\"rss_setup_delta\":{},\"rss_after\":{},",
            "\"rss_elapsed_delta\":{},\"installed\":{},",
            "\"requested_incremental_bytes\":{},\"requested_harness_total_bytes\":{},",
            "\"cell_requested_bytes\":{},",
            "\"transport_incremental_requested_bytes\":{},",
            "\"transport_harness_total_requested_bytes\":{},",
            "\"arc_control_requested_bytes\":{},\"harness_cell_vec_bytes\":{},",
            "\"seat_bytes\":{},\"cell_bytes\":{},\"ingress_bytes\":{},",
            "\"state_bytes\":{},\"fixed_local_operations\":{},",
            "\"fixed_transactions\":{},\"fixed_entries\":{},",
            "\"fixed_notices\":{},\"fixed_blocking_waits\":{},",
            "\"accepted\":{},\"observed\":{},\"recoverable\":{},",
            "\"queued\":{},\"terminal\":{},\"reservations\":{},",
            "\"active_claims\":{},\"delivery_attempts\":{},",
            "\"delivery_rejects\":{},\"transactions\":{},\"entries\":{},",
            "\"initial_notices\":{},\"reposts\":{},\"terminal_notices\":{},",
            "\"reservation_attempts\":{},\"reservation_commits\":{},",
            "\"reservation_rejects\":{},\"reservation_drops\":{},",
            "\"transport_pending\":{},\"transport_enqueued\":{},",
            "\"notify_count\":{},\"classified_notices\":{},",
            "\"shutdown_notices\":{},\"applied\":{},\"fifo_checked\":true,",
            "\"fifo_scope\":\"sender-target\",\"fifo_lanes\":{},",
            "\"global_order\":\"variable-unconstrained\",",
            "\"observer_enabled\":{},\"constructed\":{},\"dropped\":{},",
            "\"checksum\":{}}}"
        ),
        args.workload,
        row_role,
        args.population,
        args.producers,
        args.iterations,
        args.burst,
        args.homes,
        args.pending,
        output.setup_ns,
        output.elapsed_ns,
        output.rss_before,
        output.rss_after_setup,
        output.rss_after_setup.saturating_sub(output.rss_before),
        output.rss_after,
        output.rss_after.saturating_sub(output.rss_after_setup),
        output.installed,
        requested_incremental_bytes,
        requested_harness_total_bytes,
        output.cell_requested_bytes,
        output.transport_incremental_requested_bytes,
        output.transport_harness_total_requested_bytes,
        output.arc_control_requested_bytes,
        output.harness_cell_vec_bytes,
        seat_bytes,
        cell_bytes,
        ingress_bytes,
        state_bytes,
        output.fixed_local_operations,
        output.fixed_transactions,
        output.fixed_entries,
        output.fixed_notices,
        output.fixed_blocking_waits,
        output.accepted,
        output.observed,
        output.recoverable,
        output.queued,
        output.terminal,
        output.reservations,
        output.active_claims,
        output.counters.delivery_attempts,
        output.counters.delivery_rejects,
        output.counters.transactions,
        output.counters.entries,
        output.counters.initial_notices,
        output.counters.reposts,
        output.counters.terminal_notices,
        output.counters.reservation_attempts,
        output.counters.reservation_commits,
        output.counters.reservation_rejects,
        output.counters.reservation_drops,
        output.transport_pending,
        output.transport_enqueued,
        output.notify_count,
        output.classified_notices,
        output.shutdown_notices,
        output.applied,
        output.fifo_lanes,
        cfg!(feature = "validation-observers"),
        output.constructed,
        output.dropped,
        output.checksum,
    );
}

fn main() {
    if std::env::args()
        .skip(1)
        .any(|argument| matches!(argument.as_str(), "-h" | "--help"))
    {
        println!("{USAGE}");
        return;
    }
    let args = Args::parse();
    if args.workload == "pristine-n1" {
        // This branch is deliberately before Runtime, Notify, Cell, Arc, and
        // transport construction. It exercises only the local owner bypass.
        run_pristine_n1(&args);
    } else {
        run_candidate(&args);
    }
}
