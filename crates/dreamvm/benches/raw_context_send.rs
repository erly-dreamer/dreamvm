// Fixed-work ordinary-consumer comparison for raw GenServer Context::send.
//
// Run one row per process with DREAM_RAW_CONTEXT_SEND_ROW. A raw service sends
// sequence-numbered messages to its own mailbox using a pid, registered name,
// or {Name, Node}; malformed-tuple rows check typed rejection. Threaded rows
// start two services on distinct Tokio workers behind a bounded rendezvous.
// Every service gets one cast, one bounded completion call, and one normal
// finish call; completion uses a deferred reply instead of snapshot polling.
// Commands then require drained scheduler shutdown.
//
// A valid remote tuple is covered by raw_gen_server's focused destination
// classification test. This local benchmark does not boot a distribution peer
// and makes no remote-delivery claim.

#![allow(missing_docs)]

use std::convert::Infallible;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use dreamvm::Vm as BeamVm;
use dreamvm_host_runtime::raw_gen_server::{
    Action, Call, CallReply, Context, EffectError, GenServer, ReplyTo,
};
use dreamvm_host_runtime::{
    SchedulerRuntime, SchedulerRuntimeService, ShutdownOutcome, spawn_gen_server,
};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode};
use dreamvm_sched::Scheduler;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

const SERVICE_NAME: &str = "raw_context_send_probe";
const SERIAL_SERVICE_NAMES: [&str; 1] = [SERVICE_NAME];
const THREADED_SERVICE_NAMES: [&str; 2] = [
    "raw_context_send_probe_thread_a",
    "raw_context_send_probe_thread_b",
];
const NATIVE_TIMEOUT: Duration = Duration::from_secs(10);
const COMPLETION_TIMEOUT: Duration = Duration::from_secs(30);
const THREAD_START_TIMEOUT: Duration = Duration::from_secs(5);

static THREAD_START_FENCE: OnceLock<Arc<ThreadStartFence>> = OnceLock::new();

struct ThreadStartFence {
    state: Mutex<ThreadStartState>,
    changed: Condvar,
}

#[derive(Default)]
struct ThreadStartState {
    threads: Vec<ThreadId>,
    released: bool,
}

impl ThreadStartFence {
    fn new() -> Self {
        Self {
            state: Mutex::new(ThreadStartState::default()),
            changed: Condvar::new(),
        }
    }

    fn wait_for_pair(&self) {
        let deadline = Instant::now() + THREAD_START_TIMEOUT;
        let current = std::thread::current().id();
        let mut state = self
            .state
            .lock()
            .expect("thread start fence is not poisoned");
        assert!(
            state.threads.len() < 2,
            "only two callbacks enter the start fence"
        );
        state.threads.push(current);
        if state.threads.len() == 2 {
            assert_ne!(state.threads[0], state.threads[1]);
            state.released = true;
            self.changed.notify_all();
            return;
        }

        loop {
            assert!(
                !state.released || state.threads.len() == 2,
                "the start fence releases only after both callbacks arrive"
            );
            if state.released {
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "both callbacks reach the bounded start fence"
            );
            let (next, timeout) = self
                .changed
                .wait_timeout(state, remaining)
                .expect("thread start fence wait succeeds");
            state = next;
            assert!(
                !timeout.timed_out() || state.released,
                "both callbacks reach the bounded start fence"
            );
        }
    }
}

#[derive(Clone, Copy)]
enum DestinationKind {
    Pid,
    Name,
    LocalTuple,
    InvalidTuple,
}

impl DestinationKind {
    fn parse(name: &str) -> Self {
        match name {
            "pid" => Self::Pid,
            "atom" => Self::Name,
            "tuple" => Self::LocalTuple,
            "invalid-tuple" => Self::InvalidTuple,
            _ => panic!("unknown raw-send destination kind: {name}"),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Pid => "pid",
            Self::Name => "atom",
            Self::LocalTuple => "tuple",
            Self::InvalidTuple => "invalid-tuple",
        }
    }

    fn is_valid(self) -> bool {
        !matches!(self, Self::InvalidTuple)
    }
}

#[derive(Clone, Copy)]
struct Row {
    name: &'static str,
    count: u32,
    destination: DestinationKind,
    threaded: bool,
}

impl Row {
    fn parse(name: &str) -> Self {
        match name {
            "pid-1" => Self {
                name: "pid-1",
                count: 1,
                destination: DestinationKind::Pid,
                threaded: false,
            },
            "pid-4096" => Self {
                name: "pid-4096",
                count: 4096,
                destination: DestinationKind::Pid,
                threaded: false,
            },
            "atom-1" => Self {
                name: "atom-1",
                count: 1,
                destination: DestinationKind::Name,
                threaded: false,
            },
            "atom-4096" => Self {
                name: "atom-4096",
                count: 4096,
                destination: DestinationKind::Name,
                threaded: false,
            },
            "tuple-1" => Self {
                name: "tuple-1",
                count: 1,
                destination: DestinationKind::LocalTuple,
                threaded: false,
            },
            "tuple-4096" => Self {
                name: "tuple-4096",
                count: 4096,
                destination: DestinationKind::LocalTuple,
                threaded: false,
            },
            "invalid-tuple-1" => Self {
                name: "invalid-tuple-1",
                count: 1,
                destination: DestinationKind::InvalidTuple,
                threaded: false,
            },
            "invalid-tuple-4096" => Self {
                name: "invalid-tuple-4096",
                count: 4096,
                destination: DestinationKind::InvalidTuple,
                threaded: false,
            },
            "pid-threaded-4096" => Self {
                name: "pid-threaded-4096",
                count: 4096,
                destination: DestinationKind::Pid,
                threaded: true,
            },
            "tuple-threaded-4096" => Self {
                name: "tuple-threaded-4096",
                count: 4096,
                destination: DestinationKind::LocalTuple,
                threaded: true,
            },
            _ => panic!("unknown DREAM_RAW_CONTEXT_SEND_ROW: {name}"),
        }
    }

    fn expected_accepted(self) -> u64 {
        if self.destination.is_valid() {
            u64::from(self.count)
        } else {
            0
        }
    }

    fn expected_rejected(self) -> u64 {
        if self.destination.is_valid() {
            0
        } else {
            u64::from(self.count)
        }
    }

    fn service_names(self) -> &'static [&'static str] {
        if self.threaded {
            &THREADED_SERVICE_NAMES
        } else {
            &SERIAL_SERVICE_NAMES
        }
    }

    fn service_count(self) -> u64 {
        if self.threaded {
            2
        } else {
            1
        }
    }

    fn total_attempts(self) -> u64 {
        u64::from(self.count) * self.service_count()
    }
}

#[derive(Encode)]
#[term(tuple)]
struct SendBatch {
    count: u32,
}

type RunReportReply = (u64, (u64, u64, u64, u64, u64, u64));

#[derive(Debug)]
struct RunReport {
    accepted: u64,
    rejected: u64,
    received: u64,
    next_sequence: u64,
    order_errors: u64,
    barriers: u64,
    unexpected: u64,
}

#[derive(Decode, Encode, Request)]
#[term(tuple)]
#[reply(RunReportReply)]
struct ProbeCommand {
    command: Atom,
}

struct ProbeState {
    destination: DestinationKind,
    local_node: Atom,
    service_name: Atom,
    start_fence: Option<Arc<ThreadStartFence>>,
    pending_completion: Option<ReplyTo>,
    accepted: u64,
    rejected: u64,
    received: u64,
    next_sequence: u64,
    order_errors: u64,
    barriers: u64,
    unexpected: u64,
}

struct RawProbe;

impl GenServer for RawProbe {
    type State = ProbeState;

    fn init(args: EtfTerm) -> Result<Self::State, EtfTerm> {
        let EtfTerm::Tuple(fields) = &args else {
            return Err(EtfTerm::Atom(atom("badarg")));
        };
        let [EtfTerm::Atom(destination), EtfTerm::Atom(local_node), EtfTerm::Atom(service_name)] =
            fields.as_slice()
        else {
            return Err(EtfTerm::Atom(atom("badarg")));
        };
        let destination = DestinationKind::parse(destination.as_str());
        Ok(ProbeState {
            destination,
            local_node: local_node.clone(),
            service_name: service_name.clone(),
            start_fence: THREAD_START_FENCE.get().cloned(),
            pending_completion: None,
            accepted: 0,
            rejected: 0,
            received: 0,
            next_sequence: 0,
            order_errors: 0,
            barriers: 0,
            unexpected: 0,
        })
    }

    fn handle_call(
        state: Self::State,
        call: Call,
        _context: &mut Context<'_>,
    ) -> CallReply<Self::State> {
        match request_command(&call.request) {
            Some("wait_complete") if state.is_complete() => {
                call.reply(report_term(&state), state)
            }
            Some("wait_complete") if state.pending_completion.is_none() => {
                state.pending_completion = Some(call.reply_to);
                CallReply::Defer { state }
            }
            Some("finish") => {
                call.stop(report_term(&state), EtfTerm::Atom(atom("normal")), state)
            }
            _ => call.reply(EtfTerm::Atom(atom("bad_request")), state),
        }
    }

    fn handle_cast(
        mut state: Self::State,
        message: EtfTerm,
        context: &mut Context<'_>,
    ) -> Action<Self::State> {
        let Some(count) = tuple_first_nonnegative(&message) else {
            return Action::Stop {
                reason: EtfTerm::Atom(atom("bad_batch")),
                state,
            };
        };
        if let Some(start_fence) = &state.start_fence {
            start_fence.wait_for_pair();
        }
        let destination = match state.destination {
            DestinationKind::Pid => EtfTerm::Pid(context.self_pid()),
            DestinationKind::Name => EtfTerm::Atom(atom(state.service_name.as_str())),
            DestinationKind::LocalTuple => EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom(state.service_name.as_str())),
                EtfTerm::Atom(state.local_node.clone()),
            ]),
            DestinationKind::InvalidTuple => EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom(state.service_name.as_str())),
                EtfTerm::SmallInteger(1),
            ]),
        };
        for sequence in 0..count {
            let item = EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("item")),
                EtfTerm::Integer(sequence as i32),
            ]);
            match context.send(destination.clone(), item) {
                Ok(()) => state.accepted += 1,
                Err(EffectError::InvalidDestination(_)) => state.rejected += 1,
                Err(error) => panic!("unexpected Context::send failure: {error}"),
            }
        }

        // The same callback lane sends this marker after the sequence so the
        // service can verify all self-messages before the caller stops it.
        context
            .send(
                EtfTerm::Pid(context.self_pid()),
                EtfTerm::Atom(atom("batch_done")),
            )
            .expect("the service accepts its completion marker");
        Action::Continue { state }
    }

    fn handle_info(
        mut state: Self::State,
        message: EtfTerm,
        _context: &mut Context<'_>,
    ) -> Action<Self::State> {
        match &message {
            EtfTerm::Atom(name) if name.as_str() == "batch_done" => state.barriers += 1,
            EtfTerm::Tuple(fields) if fields.len() == 2 => {
                match (&fields[0], nonnegative_integer(&fields[1])) {
                    (EtfTerm::Atom(tag), Some(sequence)) if tag.as_str() == "item" => {
                        if sequence != state.next_sequence {
                            state.order_errors += 1;
                        } else {
                            state.next_sequence += 1;
                        }
                        state.received += 1;
                    }
                    _ => state.unexpected += 1,
                }
            }
            _ => state.unexpected += 1,
        }
        if state.is_complete() && let Some(reply_to) = state.pending_completion.take() {
            reply_to
                .reply(report_term(&state))
                .expect("deferred completion reply queues");
        }
        Action::Continue { state }
    }
}

impl ProbeState {
    fn is_complete(&self) -> bool {
        self.barriers == 1 && self.received == self.accepted
    }
}

struct IdleRuntimeService;

impl SchedulerRuntimeService for IdleRuntimeService {
    fn drive(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {}

    fn begin_shutdown(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {}

    fn finish_shutdown(
        self: Box<Self>,
        _scheduler: &mut Scheduler,
        _runtime: &tokio::runtime::Handle,
    ) {
    }
}

struct BenchRuntime {
    runtime: SchedulerRuntime,
    node: dreamvm_host_runtime::Node,
    _seed: BeamVm,
}

impl BenchRuntime {
    fn start(row: Row) -> Self {
        if row.threaded {
            assert!(
                THREAD_START_FENCE
                    .set(Arc::new(ThreadStartFence::new()))
                    .is_ok(),
                "one threaded row runs per benchmark process"
            );
        }
        let seed = BeamVm::new();
        let scheduler = seed
            .build_persistent_scheduler()
            .expect("persistent scheduler seed activates");
        let runtime = SchedulerRuntime::spawn_with_service(scheduler, move |scheduler, handle| {
            let local_node = scheduler
                .vm_identity_domain()
                .wire_identity()
                .node()
                .as_atom()
                .clone();
            for service_name in row.service_names() {
                let init_args = EtfTerm::Tuple(vec![
                    EtfTerm::Atom(atom(row.destination.name())),
                    EtfTerm::Atom(local_node.clone()),
                    EtfTerm::Atom(atom(service_name)),
                ]);
                spawn_gen_server::<RawProbe>(scheduler, atom(service_name), init_args, handle)
                    .expect("raw Context::send probe starts");
            }
            Ok::<_, Infallible>(IdleRuntimeService)
        })
        .expect("scheduler runtime starts");
        let node = runtime.node().clone();
        Self {
            runtime,
            node,
            _seed: seed,
        }
    }

    fn finish(self) -> ShutdownOutcome {
        let Self {
            runtime,
            node,
            _seed,
        } = self;
        drop(node);
        let outcome = runtime.shutdown();
        drop(_seed);
        outcome
    }
}

fn run_fixed_row(row: Row) {
    let runtime = BenchRuntime::start(row);
    let service_names = row.service_names();
    for service_name in service_names {
        runtime
            .node
            .cast_blocking(atom(service_name), SendBatch { count: row.count })
            .expect("the raw service accepts one fixed-work batch");
    }

    let mut report = RunReport::empty();
    for service_name in service_names {
        let service_report = decode_run_report(
            runtime
                .node
                .call_blocking(
                    atom(service_name),
                    ProbeCommand {
                        command: atom("wait_complete"),
                    },
                    COMPLETION_TIMEOUT,
                )
                .expect("probe completion call returns"),
        );
        assert_eq!(service_report.accepted, row.expected_accepted());
        assert_eq!(service_report.rejected, row.expected_rejected());
        assert_eq!(service_report.received, row.expected_accepted());
        assert_eq!(service_report.next_sequence, row.expected_accepted());
        assert_eq!(service_report.order_errors, 0);
        assert_eq!(service_report.barriers, 1);
        assert_eq!(service_report.unexpected, 0);
        report.add(&service_report);
    }

    let mut final_report = RunReport::empty();
    for service_name in service_names {
        let service_report = decode_run_report(
            runtime
                .node
                .call_blocking(
                    atom(service_name),
                    ProbeCommand {
                        command: atom("finish"),
                    },
                    NATIVE_TIMEOUT,
                )
                .expect("normal stop replies after terminate"),
        );
        assert_eq!(service_report.accepted, row.expected_accepted());
        assert_eq!(service_report.rejected, row.expected_rejected());
        assert_eq!(service_report.received, row.expected_accepted());
        assert_eq!(service_report.next_sequence, row.expected_accepted());
        assert_eq!(service_report.order_errors, 0);
        assert_eq!(service_report.barriers, 1);
        assert_eq!(service_report.unexpected, 0);
        final_report.add(&service_report);
    }
    assert_eq!(final_report.accepted, report.accepted);
    assert_eq!(final_report.rejected, report.rejected);
    assert_eq!(
        final_report.received,
        row.total_attempts(),
        "all services receive their fixed batch"
    );
    assert_eq!(final_report.next_sequence, final_report.received);
    assert_eq!(final_report.order_errors, 0);
    assert_eq!(final_report.barriers, row.service_count());
    assert_eq!(final_report.unexpected, 0);

    assert_eq!(
        runtime.finish(),
        ShutdownOutcome::Drained,
        "the raw service stops normally before the scheduler drains"
    );

    println!(
        "schema=dreamvm-raw-context-send:v1 row={} attempts={} accepted={} rejected={} received={} order_errors={} barriers={} stop=normal-reply shutdown=drained",
        row.name,
        row.total_attempts(),
        final_report.accepted,
        final_report.rejected,
        final_report.received,
        final_report.order_errors,
        final_report.barriers,
    );
    println!(
        "work_digest=dreamvm-raw-context-send:v1:{}:{}:{}:{}:{}:{}",
        row.name,
        row.total_attempts(),
        final_report.accepted,
        final_report.rejected,
        final_report.received,
        final_report.order_errors,
    );
}

fn request_command(request: &EtfTerm) -> Option<&str> {
    let EtfTerm::Tuple(fields) = request else {
        return None;
    };
    let [EtfTerm::Atom(tag), EtfTerm::Atom(command)] = fields.as_slice() else {
        return None;
    };
    (tag.as_str() == "probe_command").then_some(command.as_str())
}

fn tuple_first_nonnegative(term: &EtfTerm) -> Option<u32> {
    let EtfTerm::Tuple(fields) = term else {
        return None;
    };
    let [EtfTerm::Atom(tag), count_term] = fields.as_slice() else {
        return None;
    };
    if tag.as_str() != "send_batch" {
        return None;
    }
    let count = nonnegative_integer(count_term)?;
    u32::try_from(count).ok()
}

fn nonnegative_integer(term: &EtfTerm) -> Option<u64> {
    match term {
        EtfTerm::SmallInteger(value) => Some(u64::from(*value)),
        EtfTerm::Integer(value) if *value >= 0 => Some(*value as u64),
        _ => None,
    }
}

fn report_term(state: &ProbeState) -> EtfTerm {
    EtfTerm::Tuple(vec![
        EtfTerm::Integer(state.accepted as i32),
        EtfTerm::Tuple(vec![
            EtfTerm::Integer(state.rejected as i32),
            EtfTerm::Integer(state.received as i32),
            EtfTerm::Integer(state.next_sequence as i32),
            EtfTerm::Integer(state.order_errors as i32),
            EtfTerm::Integer(state.barriers as i32),
            EtfTerm::Integer(state.unexpected as i32),
        ]),
    ])
}

fn decode_run_report(
    (
        accepted,
        (
        rejected,
        received,
        next_sequence,
        order_errors,
        barriers,
        unexpected,
        ),
    ): RunReportReply,
) -> RunReport {
    RunReport {
        accepted,
        rejected,
        received,
        next_sequence,
        order_errors,
        barriers,
        unexpected,
    }
}

impl RunReport {
    fn empty() -> Self {
        Self {
            accepted: 0,
            rejected: 0,
            received: 0,
            next_sequence: 0,
            order_errors: 0,
            barriers: 0,
            unexpected: 0,
        }
    }

    fn add(&mut self, other: &Self) {
        self.accepted += other.accepted;
        self.rejected += other.rejected;
        self.received += other.received;
        self.next_sequence += other.next_sequence;
        self.order_errors += other.order_errors;
        self.barriers += other.barriers;
        self.unexpected += other.unexpected;
    }
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("benchmark atom is valid")
}

fn main() {
    match std::env::var("DREAM_RAW_CONTEXT_SEND_ROW") {
        Ok(row) => run_fixed_row(Row::parse(&row)),
        Err(std::env::VarError::NotPresent) => {
            panic!("set DREAM_RAW_CONTEXT_SEND_ROW to one deterministic row")
        }
        Err(std::env::VarError::NotUnicode(_)) => {
            panic!("DREAM_RAW_CONTEXT_SEND_ROW must be valid UTF-8")
        }
    }
}
