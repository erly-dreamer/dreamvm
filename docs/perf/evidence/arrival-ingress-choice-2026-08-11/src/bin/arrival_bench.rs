#![forbid(unsafe_code)]

use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Instant;

use arrival_ingress_choice::candidate_a;
use arrival_ingress_choice::candidate_b;
use arrival_ingress_choice::common::{
    CellId, CellSnapshot, CounterSnapshot, NoticeTransport, Payload, PayloadAudit, StageClass,
    WaitOutcome, full_cycle_key, resident_rss_bytes,
};

#[derive(Clone)]
enum AnyCell {
    A(Arc<candidate_a::Seat>),
    B(Arc<candidate_b::Seat>),
}

enum AnyClaim {
    A(candidate_a::WakeClaim),
    B(candidate_b::WakeClaim),
}

#[derive(Clone)]
enum AnyTransport {
    A(Arc<NoticeTransport<candidate_a::WakeNotice>>),
    B(Arc<NoticeTransport<candidate_b::WakeNotice>>),
}

impl AnyTransport {
    fn new(candidate: &str, homes: usize) -> Self {
        match candidate {
            "a" => Self::A(NoticeTransport::new(homes, 0)),
            "b" => Self::B(NoticeTransport::new(homes, 0)),
            _ => panic!("candidate must be a or b"),
        }
    }

    fn pending(&self) -> usize {
        match self {
            Self::A(transport) => transport.pending(),
            Self::B(transport) => transport.pending(),
        }
    }

    fn requested_bytes_for_evidence(&self) -> usize {
        match self {
            Self::A(transport) => transport.requested_bytes_for_evidence(),
            Self::B(transport) => transport.requested_bytes_for_evidence(),
        }
    }

    fn enqueued_count(&self) -> u64 {
        match self {
            Self::A(transport) => transport.enqueued_count(),
            Self::B(transport) => transport.enqueued_count(),
        }
    }

    fn notify_count(&self) -> u64 {
        match self {
            Self::A(transport) => transport.notify_count(),
            Self::B(transport) => transport.notify_count(),
        }
    }
}

impl AnyClaim {
    fn post(self) {
        match self {
            Self::A(claim) => {
                claim.post().expect("candidate A wake post");
            }
            Self::B(claim) => {
                claim.post().expect("candidate B wake post");
            }
        }
    }
}

impl AnyCell {
    fn new(
        candidate: &str,
        home: usize,
        queue_capacity: usize,
        transport: &AnyTransport,
        id: u64,
    ) -> Self {
        match candidate {
            "a" => {
                let AnyTransport::A(transport) = transport else {
                    unreachable!("candidate and transport match")
                };
                Self::A(candidate_a::Seat::new_with_transport(
                    home,
                    queue_capacity,
                    transport,
                    CellId(id),
                ))
            }
            "b" => {
                let AnyTransport::B(transport) = transport else {
                    unreachable!("candidate and transport match")
                };
                Self::B(candidate_b::Seat::new_with_transport(
                    home,
                    queue_capacity,
                    transport,
                    CellId(id),
                ))
            }
            _ => panic!("candidate must be a or b"),
        }
    }

    fn install_empty(&self, transport: &AnyTransport) {
        match (self, transport) {
            (Self::A(cell), AnyTransport::A(transport)) => drop(
                cell.resolve_with_transport(transport)
                    .and_then(candidate_a::AdmissionPin::try_reserve_nif)
                    .expect("install candidate A ingress"),
            ),
            (Self::B(cell), AnyTransport::B(transport)) => drop(
                cell.resolve_with_transport(transport)
                    .and_then(candidate_b::AdmissionPin::try_reserve_nif)
                    .expect("install candidate B ingress"),
            ),
            _ => unreachable!("candidate and transport match"),
        }
    }

    fn stage(&self, transport: &AnyTransport, payload: Payload) -> Option<AnyClaim> {
        match (self, transport) {
            (Self::A(cell), AnyTransport::A(transport)) => cell
                .resolve_with_transport(transport)
                .and_then(|pin| pin.try_stage(payload, StageClass::SendPlain))
                .expect("candidate A stage")
                .map(AnyClaim::A),
            (Self::B(cell), AnyTransport::B(transport)) => cell
                .resolve_with_transport(transport)
                .and_then(|pin| pin.try_stage(payload, StageClass::SendPlain))
                .expect("candidate B stage")
                .map(AnyClaim::B),
            _ => unreachable!("candidate and transport match"),
        }
    }

    fn move_to(&self, transport: &AnyTransport, home: usize) {
        match (self, transport) {
            (Self::A(cell), AnyTransport::A(transport)) => cell
                .move_to_with_transport(home, transport)
                .expect("candidate A move"),
            (Self::B(cell), AnyTransport::B(transport)) => cell
                .move_to_with_transport(home, transport)
                .expect("candidate B move"),
            _ => unreachable!("candidate and transport match"),
        }
    }

    fn close_reuse(
        &self,
        transport: &AnyTransport,
        home: usize,
    ) -> (CellSnapshot, CounterSnapshot) {
        match (self, transport) {
            (Self::A(cell), AnyTransport::A(transport)) => {
                let snapshot = cell.snapshot();
                let counters = cell.counters();
                drop(cell.close().expect("candidate A close"));
                cell.publish_fresh_with_transport(home, transport)
                    .expect("candidate A fresh generation");
                (snapshot, counters)
            }
            (Self::B(cell), AnyTransport::B(transport)) => {
                let snapshot = cell.snapshot();
                let counters = cell.counters();
                drop(cell.close().expect("candidate B close"));
                cell.publish_fresh_with_transport(home, transport)
                    .expect("candidate B fresh generation");
                (snapshot, counters)
            }
            _ => unreachable!("candidate and transport match"),
        }
    }

    fn park_ready(&self) -> bool {
        match self {
            Self::A(cell) => cell.park_ready(),
            Self::B(cell) => cell.park_ready(),
        }
    }

    fn snapshot(&self) -> CellSnapshot {
        match self {
            Self::A(cell) => cell.snapshot(),
            Self::B(cell) => cell.snapshot(),
        }
    }

    fn counters(&self) -> CounterSnapshot {
        match self {
            Self::A(cell) => cell.counters(),
            Self::B(cell) => cell.counters(),
        }
    }

    fn retained_bytes_excluding_transport(&self) -> usize {
        match self {
            Self::A(cell) => cell.retained_bytes_excluding_transport(),
            Self::B(cell) => cell.retained_bytes_excluding_transport(),
        }
    }
}

fn dispatch_all(transport: &AnyTransport, homes: usize) -> (u64, usize) {
    let mut digest = 0_u64;
    let mut applied = 0_usize;
    loop {
        let mut saw_notice = false;
        for home in 0..homes {
            match transport {
                AnyTransport::A(transport) => {
                    for notice in transport.take(home) {
                        saw_notice = true;
                        let (notice_digest, notice_applied) =
                            candidate_a::Cell::dispatch_notice(notice, transport);
                        digest ^= notice_digest.rotate_left((applied % 63) as u32);
                        applied += notice_applied;
                    }
                }
                AnyTransport::B(transport) => {
                    for notice in transport.take(home) {
                        saw_notice = true;
                        let (notice_digest, notice_applied) =
                            candidate_b::Cell::dispatch_notice(notice, transport);
                        digest ^= notice_digest.rotate_left((applied % 63) as u32);
                        applied += notice_applied;
                    }
                }
            }
        }
        if !saw_notice {
            break;
        }
    }
    (digest, applied)
}

fn dispatch_wait_home(transport: &AnyTransport, home: usize) -> (u64, usize) {
    match transport {
        AnyTransport::A(transport) => {
            let WaitOutcome::Batch(notices) = transport.wait_and_take(home) else {
                panic!("live transport remains open")
            };
            notices
                .into_iter()
                .fold((0, 0), |(digest, applied), notice| {
                    let (entry_digest, entry_applied) =
                        candidate_a::Cell::dispatch_notice(notice, transport);
                    (
                        digest ^ entry_digest.rotate_left((applied % 63) as u32),
                        applied + entry_applied,
                    )
                })
        }
        AnyTransport::B(transport) => {
            let WaitOutcome::Batch(notices) = transport.wait_and_take(home) else {
                panic!("live transport remains open")
            };
            notices
                .into_iter()
                .fold((0, 0), |(digest, applied), notice| {
                    let (entry_digest, entry_applied) =
                        candidate_b::Cell::dispatch_notice(notice, transport);
                    (
                        digest ^ entry_digest.rotate_left((applied % 63) as u32),
                        applied + entry_applied,
                    )
                })
        }
    }
}

fn dispatch_wait_home_after_ready(
    transport: &AnyTransport,
    home: usize,
    ready: &Barrier,
) -> (u64, usize) {
    match transport {
        AnyTransport::A(transport) => {
            let WaitOutcome::Batch(notices) = transport.wait_and_take_after_ready(home, ready)
            else {
                panic!("live candidate A transport remains open")
            };
            notices
                .into_iter()
                .fold((0, 0), |(digest, applied), notice| {
                    let (entry_digest, entry_applied) =
                        candidate_a::Cell::dispatch_notice(notice, transport);
                    (
                        digest ^ entry_digest.rotate_left((applied % 63) as u32),
                        applied + entry_applied,
                    )
                })
        }
        AnyTransport::B(transport) => {
            let WaitOutcome::Batch(notices) = transport.wait_and_take_after_ready(home, ready)
            else {
                panic!("live candidate B transport remains open")
            };
            notices
                .into_iter()
                .fold((0, 0), |(digest, applied), notice| {
                    let (entry_digest, entry_applied) =
                        candidate_b::Cell::dispatch_notice(notice, transport);
                    (
                        digest ^ entry_digest.rotate_left((applied % 63) as u32),
                        applied + entry_applied,
                    )
                })
        }
    }
}

fn sum_counters(cells: &[AnyCell]) -> CounterSnapshot {
    let mut total = CounterSnapshot::default();
    for cell in cells {
        add_counters(&mut total, cell.counters());
    }
    total
}

fn add_counters(total: &mut CounterSnapshot, counters: CounterSnapshot) {
    total.delivery_attempts += counters.delivery_attempts;
    total.delivery_rejects += counters.delivery_rejects;
    total.transactions += counters.transactions;
    total.entries += counters.entries;
    total.initial_notices += counters.initial_notices;
    total.reposts += counters.reposts;
    total.terminal_notices += counters.terminal_notices;
    total.reservation_attempts += counters.reservation_attempts;
    total.reservation_commits += counters.reservation_commits;
    total.reservation_rejects += counters.reservation_rejects;
    total.reservation_drops += counters.reservation_drops;
}

fn parse<T: std::str::FromStr>(value: Option<String>, name: &str) -> T {
    value
        .unwrap_or_else(|| panic!("missing {name}"))
        .parse()
        .unwrap_or_else(|_| panic!("invalid {name}"))
}

fn run_pristine_n1(candidate: &str, iterations: usize) {
    let audit: &'static PayloadAudit = Box::leak(Box::new(PayloadAudit::new()));
    let rss_before = resident_rss_bytes();
    let start = Instant::now();
    let mut checksum = 0_u64;
    for sequence in 0..iterations {
        let payload = Payload::new_with_audit(0, sequence as u64, audit);
        let digest = match candidate {
            "a" => candidate_a::Cell::local_n1_bypass(payload),
            "b" => candidate_b::Cell::local_n1_bypass(payload),
            _ => unreachable!("candidate validated"),
        };
        checksum ^= digest.rotate_left((sequence % 63) as u32);
    }
    let elapsed_ns = start.elapsed().as_nanos();
    let rss_after = resident_rss_bytes();
    let (constructed, dropped) = audit.snapshot();
    #[cfg(feature = "validation-observers")]
    assert_eq!(constructed, dropped);
    println!(
        concat!(
            "{{\"candidate\":\"{}\",\"workload\":\"n1-pristine\",",
            "\"population\":1,\"install_percent\":0,\"installed\":0,",
            "\"producers\":1,\"iterations\":{},\"burst\":1,",
            "\"setup_ns\":0,\"elapsed_ns\":{},\"rss_before\":{},",
            "\"rss_after_setup\":{},\"rss_after\":{},",
            "\"requested_representation_bytes\":0,",
            "\"cell_ingress_requested_bytes\":0,",
            "\"shared_transport_requested_bytes\":0,",
            "\"arc_control_requested_bytes\":0,\"harness_cell_vec_bytes\":0,",
            "\"seat_bytes\":0,\"cell_bytes\":0,\"ingress_bytes\":0,",
            "\"state_bytes\":0,",
            "\"accepted\":0,\"observed\":0,\"terminal\":0,",
            "\"fixed_transactions\":0,\"fixed_entries\":0,",
            "\"fixed_blocking_waits\":0,",
            "\"observer_enabled\":{},\"delivery_attempts\":0,",
            "\"delivery_rejects\":0,\"transactions\":0,\"entries\":0,",
            "\"reservation_attempts\":0,\"reservation_commits\":0,",
            "\"reservation_rejects\":0,\"reservation_drops\":0,",
            "\"initial_notices\":0,\"reposts\":0,\"terminal_notices\":0,",
            "\"transport_enqueued\":0,\"notify_count\":0,\"applied\":0,",
            "\"constructed\":{},\"dropped\":{},\"checksum\":{}}}"
        ),
        candidate,
        iterations,
        elapsed_ns,
        rss_before,
        rss_before,
        rss_after,
        cfg!(feature = "validation-observers"),
        constructed,
        dropped,
        checksum,
    );
}

fn main() {
    let mut args = std::env::args().skip(1);
    let candidate = args.next().expect("candidate a or b");
    let workload = args.next().expect("workload");
    let population: usize = parse(args.next(), "population");
    let install_percent: usize = parse(args.next(), "install percent");
    let producers: usize = parse(args.next(), "producer count");
    let iterations: usize = parse(args.next(), "iterations");
    let burst: usize = parse(args.next(), "burst");
    assert!(matches!(candidate.as_str(), "a" | "b"));
    assert!(population > 0);
    assert!(install_percent <= 100);
    assert!(matches!(producers, 1 | 2));
    assert!(burst > 0);
    assert!(args.next().is_none(), "unexpected trailing argument");

    if workload == "n1-pristine" {
        assert_eq!(population, 1);
        assert_eq!(install_percent, 0);
        run_pristine_n1(&candidate, iterations);
        return;
    }

    let homes = if workload.starts_with("n1-") { 1 } else { 2 };
    let transport = AnyTransport::new(&candidate, homes);
    let rss_before = resident_rss_bytes();
    let setup_start = Instant::now();
    let cells: Vec<AnyCell> = (0..population)
        .map(|index| {
            AnyCell::new(
                &candidate,
                index % homes,
                burst.max(1),
                &transport,
                (index + 1) as u64,
            )
        })
        .collect();
    let install_count = population.saturating_mul(install_percent).div_ceil(100);
    for cell in cells.iter().take(install_count) {
        cell.install_empty(&transport);
    }
    if !matches!(
        workload.as_str(),
        "density" | "first-install" | "n1-pristine"
    ) {
        for cell in cells.iter().skip(install_count) {
            cell.install_empty(&transport);
        }
    }
    let mut covered = vec![false; population];
    for iteration in 0..population {
        let key = full_cycle_key(iteration, population);
        assert!(!covered[key], "full-cycle key repeated before coverage");
        covered[key] = true;
    }
    assert!(covered.into_iter().all(|seen| seen));
    let setup_ns = setup_start.elapsed().as_nanos();
    let rss_after_setup = resident_rss_bytes();

    // Every measured payload uses one isolated audit, so construction/drop
    // balance is immune to other tests and setup work.
    let audit: &'static PayloadAudit = Box::leak(Box::new(PayloadAudit::new()));
    let start = Instant::now();
    let mut timed_start = None;
    let mut checksum = 0_u64;
    let mut applied = 0_usize;
    let mut retired_accepted = 0_u64;
    let mut retired_observed = 0_u64;
    let mut retired_terminal = 0_u64;
    let mut retired_counters = CounterSnapshot::default();

    match workload.as_str() {
        "density" => {}
        "first-install" | "n1-installed-external" | "remote" => {
            for iteration in 0..iterations {
                let index = full_cycle_key(iteration, population);
                if let Some(claim) = cells[index].stage(
                    &transport,
                    Payload::new_with_audit(0, iteration as u64, audit),
                ) {
                    claim.post();
                }
                let (drain_digest, drain_applied) = dispatch_wait_home(&transport, index % homes);
                checksum ^= drain_digest.rotate_left((iteration % 63) as u32);
                applied += drain_applied;
            }
        }
        "park" => {
            let ready = Arc::new(Barrier::new(2));
            let done = Arc::new(Barrier::new(2));
            let owner_transport = transport.clone();
            let owner_ready = Arc::clone(&ready);
            let owner_done = Arc::clone(&done);
            let (park_start, park_digest, park_applied) = thread::scope(|scope| {
                let owner = scope.spawn(move || {
                    let mut digest = 0_u64;
                    let mut applied = 0_usize;
                    for iteration in 0..iterations {
                        let index = full_cycle_key(iteration, population);
                        let (entry_digest, entry_applied) = dispatch_wait_home_after_ready(
                            &owner_transport,
                            index % homes,
                            &owner_ready,
                        );
                        digest ^= entry_digest.rotate_left((iteration % 63) as u32);
                        applied += entry_applied;
                        owner_done.wait();
                    }
                    (digest, applied)
                });
                let start = Instant::now();
                for iteration in 0..iterations {
                    let index = full_cycle_key(iteration, population);
                    ready.wait();
                    if let Some(claim) = cells[index].stage(
                        &transport,
                        Payload::new_with_audit(0, iteration as u64, audit),
                    ) {
                        claim.post();
                    }
                    done.wait();
                    assert!(cells[index].park_ready());
                }
                let (digest, applied) = owner.join().expect("park owner joins");
                (start, digest, applied)
            });
            timed_start = Some(park_start);
            checksum ^= park_digest;
            applied += park_applied;
        }
        "burst" => {
            let rounds = iterations.div_ceil(burst);
            let mut sequence = 0_u64;
            for round in 0..rounds {
                let index = full_cycle_key(round, population);
                let mut first = None;
                for _ in 0..burst.min(iterations - (round * burst)) {
                    let claim =
                        cells[index].stage(&transport, Payload::new_with_audit(0, sequence, audit));
                    sequence += 1;
                    if first.is_none() {
                        first = claim;
                    } else {
                        assert!(claim.is_none());
                    }
                }
                if let Some(claim) = first {
                    claim.post();
                }
                let (drain_digest, drain_applied) = dispatch_wait_home(&transport, index % homes);
                checksum ^= drain_digest.rotate_left((round % 63) as u32);
                applied += drain_applied;
            }
        }
        "move-restamp" => {
            assert_eq!(population, 1);
            let mut home = 0;
            for iteration in 0..iterations {
                if let Some(claim) = cells[0].stage(
                    &transport,
                    Payload::new_with_audit(0, iteration as u64, audit),
                ) {
                    claim.post();
                }
                home = 1 - home;
                cells[0].move_to(&transport, home);
                let (drain_digest, drain_applied) = dispatch_wait_home(&transport, home);
                checksum ^= drain_digest.rotate_left((iteration % 63) as u32);
                applied += drain_applied;
                let (stale_digest, stale_applied) = dispatch_all(&transport, homes);
                checksum ^= stale_digest;
                assert_eq!(stale_applied, 0, "old-home prompt is stale after seating");
            }
        }
        "close-reuse" => {
            assert_eq!(population, 1);
            for iteration in 0..iterations {
                if let Some(claim) = cells[0].stage(
                    &transport,
                    Payload::new_with_audit(0, iteration as u64, audit),
                ) {
                    claim.post();
                }
                let (drain_digest, drain_applied) = dispatch_wait_home(&transport, 0);
                checksum ^= drain_digest.rotate_left((iteration % 63) as u32);
                applied += drain_applied;
                let (snapshot, counters) = cells[0].close_reuse(&transport, 0);
                retired_accepted += snapshot.accepted;
                retired_observed += snapshot.observed;
                retired_terminal += snapshot.terminal;
                add_counters(&mut retired_counters, counters);
            }
        }
        "remote-two-producer" => {
            assert_eq!(producers, 2);
            let cells = Arc::new(cells.clone());
            let ready = Arc::new(Barrier::new(3));
            let release = Arc::new(Barrier::new(3));
            timed_start = Some(thread::scope(|scope| {
                for producer in 0..2 {
                    let cells = Arc::clone(&cells);
                    let transport = transport.clone();
                    let ready = Arc::clone(&ready);
                    let release = Arc::clone(&release);
                    scope.spawn(move || {
                        let start = iterations * producer / 2;
                        let end = iterations * (producer + 1) / 2;
                        ready.wait();
                        release.wait();
                        for iteration in start..end {
                            let index = full_cycle_key(iteration, population);
                            if let Some(claim) = cells[index].stage(
                                &transport,
                                Payload::new_with_audit(producer as u64, iteration as u64, audit),
                            ) {
                                claim.post();
                            }
                        }
                    });
                }
                ready.wait();
                let start = Instant::now();
                release.wait();
                start
            }));
            for home in 0..homes {
                let (drain_digest, drain_applied) = dispatch_wait_home(&transport, home);
                checksum ^= drain_digest.rotate_left((home % 63) as u32);
                applied += drain_applied;
            }
            let (drain_digest, drain_applied) = dispatch_all(&transport, homes);
            checksum ^= drain_digest;
            applied += drain_applied;
        }
        _ => panic!("unknown workload {workload}"),
    }

    let elapsed_ns = timed_start.unwrap_or(start).elapsed().as_nanos();
    let rss_after = resident_rss_bytes();
    let installed = cells
        .iter()
        .filter(|cell| cell.snapshot().installed)
        .count();
    let cell_ingress_requested_bytes: usize = cells
        .iter()
        .map(AnyCell::retained_bytes_excluding_transport)
        .sum();
    let shared_transport_requested_bytes = transport.requested_bytes_for_evidence();
    let arc_control_requested_bytes =
        ((population * 2) + installed + 1) * 2 * std::mem::size_of::<usize>();
    let requested_representation_bytes = cell_ingress_requested_bytes
        + shared_transport_requested_bytes
        + arc_control_requested_bytes;
    let harness_cell_vec_bytes = cells.capacity() * std::mem::size_of::<AnyCell>();
    let accepted: u64 = retired_accepted
        + cells
            .iter()
            .map(|cell| cell.snapshot().accepted)
            .sum::<u64>();
    let observed: u64 = retired_observed
        + cells
            .iter()
            .map(|cell| cell.snapshot().observed)
            .sum::<u64>();
    let terminal: u64 = retired_terminal
        + cells
            .iter()
            .map(|cell| cell.snapshot().terminal)
            .sum::<u64>();
    for cell in &cells {
        let snapshot = cell.snapshot();
        snapshot.assert_conserved();
        assert_eq!(snapshot.recoverable, 0);
        assert_eq!(snapshot.queued, 0);
        assert_eq!(snapshot.reservations, 0);
        assert_eq!(snapshot.active_claims, 0);
    }
    assert_eq!(transport.pending(), 0);
    let mut counters = sum_counters(&cells);
    add_counters(&mut counters, retired_counters);
    let fixed_transactions = match workload.as_str() {
        "density" | "n1-pristine" => 0,
        _ => iterations as u64,
    };
    let fixed_entries = fixed_transactions;
    let fixed_blocking_waits = if workload == "park" {
        iterations as u64
    } else {
        0
    };
    let (seat_bytes, cell_bytes, ingress_bytes, state_bytes) = if candidate == "a" {
        candidate_a::Cell::layout_bytes_for_evidence()
    } else {
        candidate_b::Cell::layout_bytes_for_evidence()
    };
    let (constructed, dropped) = audit.snapshot();
    let still_owned = usize::try_from(accepted - observed - terminal).expect("owned count fits");
    #[cfg(feature = "validation-observers")]
    assert_eq!(constructed, dropped + still_owned);
    #[cfg(not(feature = "validation-observers"))]
    let _ = still_owned;
    #[cfg(feature = "validation-observers")]
    assert_eq!(
        counters.reservation_attempts,
        counters.reservation_commits + counters.reservation_rejects + counters.reservation_drops,
        "reservation attempts end in commit, acquisition rejection, or Drop"
    );

    println!(
        concat!(
            "{{\"candidate\":\"{}\",\"workload\":\"{}\",",
            "\"population\":{},\"install_percent\":{},\"installed\":{},",
            "\"producers\":{},\"iterations\":{},\"burst\":{},",
            "\"setup_ns\":{},\"elapsed_ns\":{},\"rss_before\":{},",
            "\"rss_after_setup\":{},\"rss_after\":{},",
            "\"requested_representation_bytes\":{},",
            "\"cell_ingress_requested_bytes\":{},",
            "\"shared_transport_requested_bytes\":{},",
            "\"arc_control_requested_bytes\":{},\"harness_cell_vec_bytes\":{},",
            "\"seat_bytes\":{},\"cell_bytes\":{},\"ingress_bytes\":{},",
            "\"state_bytes\":{},",
            "\"accepted\":{},\"observed\":{},\"terminal\":{},",
            "\"fixed_transactions\":{},\"fixed_entries\":{},",
            "\"fixed_blocking_waits\":{},",
            "\"observer_enabled\":{},\"delivery_attempts\":{},",
            "\"delivery_rejects\":{},\"transactions\":{},\"entries\":{},",
            "\"reservation_attempts\":{},\"reservation_commits\":{},",
            "\"reservation_rejects\":{},\"reservation_drops\":{},",
            "\"initial_notices\":{},\"terminal_notices\":{},",
            "\"reposts\":{},\"transport_enqueued\":{},\"notify_count\":{},",
            "\"applied\":{},\"constructed\":{},\"dropped\":{},",
            "\"checksum\":{}}}"
        ),
        candidate,
        workload,
        population,
        install_percent,
        installed,
        producers,
        iterations,
        burst,
        setup_ns,
        elapsed_ns,
        rss_before,
        rss_after_setup,
        rss_after,
        requested_representation_bytes,
        cell_ingress_requested_bytes,
        shared_transport_requested_bytes,
        arc_control_requested_bytes,
        harness_cell_vec_bytes,
        seat_bytes,
        cell_bytes,
        ingress_bytes,
        state_bytes,
        accepted,
        observed,
        terminal,
        fixed_transactions,
        fixed_entries,
        fixed_blocking_waits,
        cfg!(feature = "validation-observers"),
        counters.delivery_attempts,
        counters.delivery_rejects,
        counters.transactions,
        counters.entries,
        counters.reservation_attempts,
        counters.reservation_commits,
        counters.reservation_rejects,
        counters.reservation_drops,
        counters.initial_notices,
        counters.terminal_notices,
        counters.reposts,
        transport.enqueued_count(),
        transport.notify_count(),
        applied,
        constructed,
        dropped,
        checksum,
    );
}
