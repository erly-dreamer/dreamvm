//! End-to-end IP-tracer live-wiring oracle (observability O9).
//!
//! This is the differential that proves the IP-tracer is fully wired through
//! the *real* scheduler emit path -- not the framing engine in isolation
//! (`dreamvm-port::ip_tracer` unit tests cover that), but the three live pieces
//! the O9 deferred half added:
//!
//!   1. **`open_port` IP-driver recognition** -- a `{spawn, "trace_ip_drv P Q
//!      F"}` port name (the form `dbg:trace_port(ip, {PortNo, QueueSize})` opens)
//!      creates a listener-backed `IpTracerPort` instead of forking a shell.
//!   2. **Emit routing (process-vs-port tracer)** -- a traced process whose
//!      tracer is the IP-tracer *port* has its trace term routed to the port
//!      (queued for the post-slot drain) rather than a process mailbox.
//!   3. **Post-slot flush** -- the scheduler drains the queued trace terms into
//!      the port table and flushes each IP tracer's queue to its socket every
//!      slot, accepting the remote client lazily.
//!
//! The test runs `trace_events:send_msg/2` on a worker under `TRACE_SEND`, with
//! the worker's tracer set to an IP-tracer port opened via the real `open_port`
//! recognition. A loopback client -- standing in for `dbg:trace_client(ip,
//! Host, PortNo)` -- reads the framed record off the socket, decodes it exactly
//! as `dbg.erl`'s `read_term/2` would (5-byte `<<Op, Size:32>>` header +
//! `binary_to_term` payload), and asserts it is the `{trace, From, send, Msg,
//! To}` event the emit path built.
//!
//! OTP source: `lib/runtime_tools/src/dbg.erl:1322` (trace_port ip ->
//! open_port), `lib/runtime_tools/c_src/trace_ip_drv.c` (the wire framing +
//! lazy accept), `erts/emulator/beam/erl_trace.c` (send_to_tracer_nif port
//! dispatch).

use std::io::Read;
use std::net::TcpStream;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{ReprView, Term};
use dreamvm_trace::flags as trace_flags;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn build_sched_with_trace_events() -> (Scheduler, DreamModule) {
    let bytes = dreamvm_test_fixtures::fixture_bytes("trace_events");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module: DreamModule =
        lower(&repr, &TableLowerer(&atom_table), &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table);
    sched.register_module(Arc::new(module.clone()));
    (sched, module)
}

/// Minimal port of `dbg.erl`'s `read_term/2` client decoder
/// (`dbg.erl:2667-2693`): read the 5-byte `<<Op, Size:32>>` header; for `Op ==
/// 0` (OP_BINARY) read `Size` payload bytes and `binary_to_term` them; for `Op
/// == 1` (OP_DROP) yield `{drop, Size}` reading nothing further.
enum Decoded {
    Term(Term),
    Drop(u32),
}

fn client_read_term(sock: &mut TcpStream) -> Decoded {
    let mut header = [0u8; 5];
    sock.read_exact(&mut header)
        .expect("read 5-byte frame header");
    let op = header[0];
    let size = u32::from_be_bytes([header[1], header[2], header[3], header[4]]);
    match op {
        0 => {
            let mut payload = vec![0u8; size as usize];
            sock.read_exact(&mut payload).expect("read frame payload");
            Decoded::Term(dreamvm_etf::binary_to_term(&payload).expect("binary_to_term"))
        }
        1 => Decoded::Drop(size),
        other => panic!("bad trace frame tag {other}"),
    }
}

// ---------------------------------------------------------------------------
// The oracle
// ---------------------------------------------------------------------------

/// A `TRACE_SEND` worker whose tracer is an IP-tracer port streams its
/// `{trace, From, send, Msg, To}` event over the socket to a connected client,
/// framed in the OTP IP-tracer wire format -- the full live path.
#[test]
fn send_trace_streams_to_ip_tracer_client() {
    let (mut sched, module) = build_sched_with_trace_events();

    // --- (1) open_port IP-driver recognition ---
    // `dbg:trace_port(ip, {0, 200})` opens this exact port form (ephemeral TCP
    // port, queue size 200, flags 2). Drive it through the real `open_port`
    // body so the recognition + listener bind is exercised.
    // No process exists yet; synthesize an owner in this scheduler's identity
    // domain for the port table.
    let owner = sched
        .vm_identity_domain()
        .mint_pid(1, 0)
        .expect("the synthetic owner fits this scheduler VM");
    let handle = tokio::runtime::Runtime::new().expect("rt");
    let port_name = Term::tuple(vec![
        Term::atom(erly_symbols::Atom::from_utf8(b"spawn").unwrap()),
        Term::binary(b"trace_ip_drv 0 200 2".to_vec()),
    ]);
    let eof_opt = Term::cons(
        Term::atom(erly_symbols::Atom::from_utf8(b"eof").unwrap()),
        Term::nil(),
    );
    let port_term = dreamvm_port::ops::open_port(
        port_name,
        eof_opt,
        owner,
        sched.port_table_mut(),
        handle.handle(),
    )
    .expect("IP-tracer open_port must succeed");
    let ReprView::Port(port) = port_term.view() else {
        panic!("open_port must return a Port term");
    };
    assert!(
        sched
            .port_table_mut()
            .is_ip_tracer(port)
            .expect("open_port returns a port owned by this scheduler VM"),
        "the opened port must be a registered IP tracer"
    );
    let listen_port = sched
        .port_table_mut()
        .ip_tracer_local_port(port)
        .expect("open_port returns a port owned by this scheduler VM")
        .expect("ephemeral IP-tracer port must report its listen port");

    // --- a sink process to receive the sent message (a valid send target) ---
    // `To ! Msg` requires a pid/port/atom destination; an integer raises badarg.
    // The sink parks in `recv_one/0`'s receive and is the destination pid.
    let sink_fn = sched.atom_table().intern("recv_one").expect("intern");
    let sink = sched.spawn(
        module.clone(),
        EntryPoint {
            function: sink_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let dest = Term::pid(sink.clone());

    // --- worker spawn + TRACE_SEND ---
    let send_fn = sched.atom_table().intern("send_msg").expect("intern");
    let worker = sched.spawn(
        module,
        EntryPoint {
            function: send_fn,
            args: vec![dest.clone(), Term::int(42)],
        },
        SpawnOpts::default(),
    );

    // --- (2) emit routing: install the PORT as the worker's tracer ---
    // The PCB `tracer` field holds an Option<Pid>; a port tracer is recorded in
    // the VM `port_tracers` side map (the real `{tracer, Port}` association).
    sched
        .test_with_resident_mut_preserving_membership(&worker, |proc| {
            proc.flags.trace_flags |= trace_flags::TRACE_SEND;
            // A non-None PCB tracer is still required as the process-tracer fallback
            // resolution; the routing fork diverts to the port before it is used.
            proc.flags.tracer = Some(worker.clone());
        })
        .expect("worker exists");
    sched
        .vm_registries()
        .port_tracers
        .write()
        .unwrap()
        .insert(worker.clone(), port.clone());

    // The remote `dbg:trace_client(ip, Host, PortNo)` connects.
    let mut client =
        TcpStream::connect(("127.0.0.1", listen_port)).expect("client connects to IP tracer");

    // --- (3) run: the emit routes to the port, the slot-boundary drain frames
    // + flushes it to the socket, the lazy accept attaches the client ---
    //
    // The trace term is queued during the worker's emit slot and drained at the
    // START of a subsequent slot (`deliver_async_io_messages`), so we keep
    // running slots after the worker exits to let the drain + flush fire. The
    // `flush_ip_tracers` call every slot also accepts the client lazily.
    let mut worker_exited = false;
    let mut extra_slots = 0;
    for _ in 0..5_000 {
        match sched.run_one() {
            RunResult::Exception(pid, err) if pid == worker => {
                panic!("worker raised: {err:?}");
            }
            RunResult::Exited(pid, _, _) if pid == worker => worker_exited = true,
            _ => {}
        }
        // Once the worker has emitted + exited, run a handful more slots so the
        // slot-boundary drain + socket flush definitely run.
        if worker_exited {
            extra_slots += 1;
            if extra_slots >= 10 {
                break;
            }
        }
    }
    assert!(worker_exited, "worker never ran to completion");

    // --- decode the framed trace event off the socket ---
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    let event = match client_read_term(&mut client) {
        Decoded::Term(t) => t,
        Decoded::Drop(count) => panic!("expected a binary trace frame, got a drop of {count}"),
    };

    // The event is `{trace, Worker, send, 42, 7}`.
    let ReprView::Tuple(elems) = event.view() else {
        panic!("trace event must be a tuple, got {event:?}");
    };
    assert_eq!(elems.len(), 5, "send trace event is a 5-tuple");
    assert!(
        matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "trace"),
        "elem 0 is the 'trace' tag"
    );
    assert!(
        matches!(elems[1].view(), ReprView::Pid(_)),
        "elem 1 is the tracee pid"
    );
    assert!(
        matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == "send"),
        "elem 2 is the 'send' tag, got {:?}",
        elems[2]
    );
    assert!(
        matches!(elems[3].view(), ReprView::Int(42)),
        "elem 3 is the sent message (42), got {:?}",
        elems[3]
    );
    assert!(
        matches!(elems[4].view(), ReprView::Pid(_)),
        "elem 4 is the destination pid, got {:?}",
        elems[4]
    );
}
