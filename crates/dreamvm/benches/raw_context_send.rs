// Fixed-work ordinary-consumer comparison for raw GenServer Context::send.
//
// Run one row per process with DREAM_RAW_CONTEXT_SEND_ROW. A raw service sends
// sequence-numbered messages to its own mailbox using a pid, registered name,
// or {Name, Node}; malformed-tuple rows check typed rejection. Each command
// waits for the in-order completion marker, stops the service normally, and
// requires a drained scheduler shutdown.
//
// A valid remote tuple is covered by raw_gen_server's focused destination
// classification test. This local benchmark does not boot a distribution peer
// and makes no remote-delivery claim.

#![allow(missing_docs)]

use std::convert::Infallible;
use std::time::{Duration, Instant};

use dreamvm::Vm as BeamVm;
use dreamvm_host_runtime::raw_gen_server::{
    Action, Call, CallReply, Context, EffectError, GenServer,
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
const NATIVE_TIMEOUT: Duration = Duration::from_secs(10);
const COMPLETION_TIMEOUT: Duration = Duration::from_secs(30);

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
}

impl Row {
    fn parse(name: &str) -> Self {
        match name {
            "pid-1" => Self {
                name: "pid-1",
                count: 1,
                destination: DestinationKind::Pid,
            },
            "pid-4096" => Self {
                name: "pid-4096",
                count: 4096,
                destination: DestinationKind::Pid,
            },
            "atom-1" => Self {
                name: "atom-1",
                count: 1,
                destination: DestinationKind::Name,
            },
            "atom-4096" => Self {
                name: "atom-4096",
                count: 4096,
                destination: DestinationKind::Name,
            },
            "tuple-1" => Self {
                name: "tuple-1",
                count: 1,
                destination: DestinationKind::LocalTuple,
            },
            "tuple-4096" => Self {
                name: "tuple-4096",
                count: 4096,
                destination: DestinationKind::LocalTuple,
            },
            "invalid-tuple-1" => Self {
                name: "invalid-tuple-1",
                count: 1,
                destination: DestinationKind::InvalidTuple,
            },
            "invalid-tuple-4096" => Self {
                name: "invalid-tuple-4096",
                count: 4096,
                destination: DestinationKind::InvalidTuple,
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
        let [EtfTerm::Atom(destination), EtfTerm::Atom(local_node)] = fields.as_slice() else {
            return Err(EtfTerm::Atom(atom("badarg")));
        };
        let destination = DestinationKind::parse(destination.as_str());
        Ok(ProbeState {
            destination,
            local_node: local_node.clone(),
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
        let report = report_term(&state);
        match request_command(&call.request) {
            Some("snapshot") => call.reply(report, state),
            Some("finish") => call.stop(report, EtfTerm::Atom(atom("normal")), state),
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
        let destination = match state.destination {
            DestinationKind::Pid => EtfTerm::Pid(context.self_pid()),
            DestinationKind::Name => EtfTerm::Atom(atom(SERVICE_NAME)),
            DestinationKind::LocalTuple => EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom(SERVICE_NAME)),
                EtfTerm::Atom(state.local_node.clone()),
            ]),
            DestinationKind::InvalidTuple => EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom(SERVICE_NAME)),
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
        Action::Continue { state }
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
            let init_args = EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom(row.destination.name())),
                EtfTerm::Atom(local_node),
            ]);
            spawn_gen_server::<RawProbe>(scheduler, atom(SERVICE_NAME), init_args, handle)
                .expect("raw Context::send probe starts");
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
    runtime
        .node
        .cast_blocking(atom(SERVICE_NAME), SendBatch { count: row.count })
        .expect("the raw service accepts one fixed-work batch");

    let expected_received = row.expected_accepted();
    let deadline = Instant::now() + COMPLETION_TIMEOUT;
    let report = loop {
        let report = decode_run_report(
            runtime
                .node
                .call_blocking(
                    atom(SERVICE_NAME),
                    ProbeCommand {
                        command: atom("snapshot"),
                    },
                    NATIVE_TIMEOUT,
                )
                .expect("probe snapshot returns"),
        );
        if report.barriers == 1 && report.received == expected_received {
            break report;
        }
        assert!(
            Instant::now() < deadline,
            "probe did not complete the ordered batch: {report:?}"
        );
        assert!(report.barriers <= 1, "one batch has one completion marker");
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(report.accepted, row.expected_accepted());
    assert_eq!(report.rejected, row.expected_rejected());
    assert_eq!(report.next_sequence, expected_received);
    assert_eq!(report.order_errors, 0);
    assert_eq!(report.unexpected, 0);

    let final_report = decode_run_report(
        runtime
            .node
            .call_blocking(
                atom(SERVICE_NAME),
                ProbeCommand {
                    command: atom("finish"),
                },
                NATIVE_TIMEOUT,
            )
            .expect("normal stop replies after terminate"),
    );
    assert_eq!(final_report.accepted, report.accepted);
    assert_eq!(final_report.rejected, report.rejected);
    assert_eq!(final_report.received, expected_received);
    assert_eq!(final_report.next_sequence, expected_received);
    assert_eq!(final_report.order_errors, 0);
    assert_eq!(final_report.barriers, 1);
    assert_eq!(final_report.unexpected, 0);

    assert_eq!(
        runtime.finish(),
        ShutdownOutcome::Drained,
        "the raw service stops normally before the scheduler drains"
    );

    println!(
        "schema=dreamvm-raw-context-send:v1 row={} attempts={} accepted={} rejected={} received={} order_errors={} barriers=1 stop=normal-reply shutdown=drained",
        row.name,
        row.count,
        final_report.accepted,
        final_report.rejected,
        final_report.received,
        final_report.order_errors,
    );
    println!(
        "work_digest=dreamvm-raw-context-send:v1:{}:{}:{}:{}:{}:{}",
        row.name,
        row.count,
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
