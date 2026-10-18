//! Real-bytecode IP-tracer setup and live OTP driver framing.

use std::io::Read;
use std::net::TcpStream;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler};
use dreamvm_term::{OwnedTermVisitEvent, OwnedTermVisitor, Port};
use erly_etf::Term;
use erly_symbols::Atom;

#[derive(Default)]
struct PortResult(Option<Port>);
impl OwnedTermVisitor for PortResult {
    type Error = ();
    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermVisitEvent::Port(port) => self.0 = Some(port),
            _ => return Err(()),
        }
        Ok(())
    }
}

fn owned_shape(value: &dreamvm_term::OwnedTerm) -> String {
    struct Shape(Vec<String>);
    impl OwnedTermVisitor for Shape {
        type Error = ();
        fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), ()> {
            self.0.push(match event {
                OwnedTermVisitEvent::Atom(atom) => atom.as_str().to_owned(),
                OwnedTermVisitEvent::Small(value) => value.to_string(),
                OwnedTermVisitEvent::BeginTuple { arity } => format!("tuple({arity})"),
                OwnedTermVisitEvent::BeginCons => "cons".to_owned(),
                OwnedTermVisitEvent::Nil => "[]".to_owned(),
                OwnedTermVisitEvent::End => "end".to_owned(),
                _ => "value".to_owned(),
            });
            Ok(())
        }
    }
    let mut shape = Shape(Vec::new());
    assert!(value.clone().visit_consuming(&mut shape).is_ok());
    format!("{:?}", shape.0)
}

/// Decode the five-byte `<<Op, Size:32>>` prefix used by dbg's IP client.
fn client_read_term(client: &mut TcpStream) -> Term {
    let mut header = [0; 5];
    client.read_exact(&mut header).expect("trace frame header");
    let size = u32::from_be_bytes(header[1..].try_into().unwrap());
    assert_eq!(header[0], 0, "expected a term frame, not a drop of {size}");
    let mut payload = vec![0; size as usize];
    client
        .read_exact(&mut payload)
        .expect("trace frame payload");
    erly_etf::decode_with_prefix(&payload).expect("canonical trace ETF")
}

#[test]
fn send_trace_streams_to_ip_tracer_client() {
    let runtime = tokio::runtime::Runtime::new().expect("port worker runtime");
    let _entered = runtime.enter();
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut bif_table = BifTable::new();
    bif_table.extend_process_bif_resolver();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("trace_events"))
        .expect("parse trace fixture");
    let module: DreamModule = lower(&repr, &bif_table).expect("lower trace fixture");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), bif_table).expect("qualified test VM clock");
    // port_connect/2 is an OTP wrapper over the private internal NIF. Run
    // those real modules rather than relying on a deleted public duplicate.
    for name in ["otp/erlang", "otp/erts_internal"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse pinned Port lifecycle dependency");
        let dependency = lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
            .expect("lower pinned Port lifecycle dependency");
        scheduler
            .activate_portable_module(Arc::new(dependency))
            .expect("activate pinned Port lifecycle dependency");
    }
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate fixture");

    let function = scheduler.atom_table().intern("ip_tracer_owner").unwrap();
    let entry = scheduler
        .prepare_selected_direct_entry(function, &[])
        .expect("owner entry");
    let port_owner =
        scheduler.spawn_activated_module(Arc::clone(&owner), entry, SpawnOpts::default());
    let function = scheduler.atom_table().intern("open_ip_tracer").unwrap();
    let entry = scheduler
        .prepare_selected_direct_entry(function, &[Term::Pid(port_owner.to_erly())])
        .expect("canonical port-owner argument");
    let opener = scheduler.spawn_activated_module(Arc::clone(&owner), entry, SpawnOpts::default());
    let result = scheduler
        .run_entry(&opener)
        .unwrap_or_else(|error| match error {
            dreamvm_sched::SchedulerEntryError::Interpreter(
                dreamvm_interp::InterpError::OwnedUncaughtException(exception),
            ) => {
                let (class, _, reason, stacktrace) = exception.into_parts();
                panic!(
                    "real open_port and owner transfer raises {class:?}: {}, stacktrace: {}",
                    owned_shape(&reason),
                    owned_shape(&stacktrace),
                )
            }
            error => panic!("real open_port and owner transfer fails: {error}"),
        });
    let mut port_result = PortResult::default();
    assert!(result.clone().visit_consuming(&mut port_result).is_ok());
    let port = port_result.0.expect("open returns a canonical port");
    assert!(scheduler.port_table_mut().is_ip_tracer(&port).unwrap());
    assert_eq!(
        scheduler.port_table_mut().owner_snapshot(&port).unwrap(),
        Some(port_owner.clone())
    );
    let listen_port = scheduler
        .port_table_mut()
        .ip_tracer_local_port(&port)
        .expect("exact VM port")
        .expect("listener address");
    let mut client = TcpStream::connect(("127.0.0.1", listen_port)).expect("trace client connects");
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();

    // The live owner also receives the message. Its selective receive retains
    // the message while waiting for `stop`, so it cannot exit before flushing.
    let function = scheduler.atom_table().intern("send_via_ip_tracer").unwrap();
    let mut entry = scheduler
        .prepare_selected_direct_entry(
            function,
            &[Term::Pid(port_owner.to_erly()), Term::SmallInteger(42)],
        )
        .expect("canonical send and tracer arguments");
    entry.args.push(result);
    let worker = scheduler.spawn_activated_module(owner, entry, SpawnOpts::default());
    let mut exited = false;
    for _ in 0..5_000 {
        match scheduler.run_one() {
            RunResult::Exception(pid, error) if pid == worker => {
                let detail = match &error {
                    dreamvm_sched::SchedulerEntryError::Interpreter(
                        dreamvm_interp::InterpError::OwnedUncaughtException(exception),
                    ) => format!(
                        "reason={} stack={}",
                        owned_shape(exception.reason()),
                        owned_shape(exception.stacktrace())
                    ),
                    _ => format!("{error:?}"),
                };
                panic!("worker raised: {detail}");
            }
            RunResult::Exited(pid, _, _) if pid == worker => {
                exited = true;
                break;
            }
            _ => {}
        }
    }
    assert!(exited, "traced worker finishes");
    for _ in 0..10 {
        let _ = scheduler.run_one();
    }
    assert_eq!(
        client_read_term(&mut client),
        Term::Tuple(vec![
            Term::Atom(Atom::known("trace")),
            Term::Pid(worker.to_erly()),
            Term::Atom(Atom::known("send")),
            Term::SmallInteger(42),
            Term::Pid(port_owner.to_erly()),
        ])
    );
}
