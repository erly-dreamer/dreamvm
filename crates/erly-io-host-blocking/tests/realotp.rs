//! Real OTP regressions for the blocking IO host.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use erly_erldist::Adapter;
use erly_etf::Term;
use erly_io_host_blocking::{IoHost, IoRequest, IoSink, handle_mailbox_event};
use erly_node_blocking::{
    GlobalStrategy, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig, NodeMode,
    NodePeerHandle,
};
use erly_otp_harness::{OtpFixture, OtpNodeSpec, epmd_available, erl_available};
use erly_rpc::{GleaderSlot, Rpc, Status};
use erly_symbols::{Atom, NodeName};

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn fixture_epmd_opts(fixture: &OtpFixture) -> erly_epmd_blocking::ConnectOptions {
    erly_epmd_blocking::ConnectOptions {
        port: fixture.epmd_port(),
        address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        write_timeout: Duration::from_secs(5),
        ..erly_epmd_blocking::ConnectOptions::default()
    }
}

fn node_config_for_fixture(short_name: &str, fixture: &OtpFixture) -> NodeConfig {
    NodeConfig {
        name: NodeName::parse(&format!("{short_name}@127.0.0.1")).expect("valid node name"),
        cookie: fixture.cookie().to_string(),
        mode: NodeMode::Visible,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid bind"),
        creation: 4,
        epmd: fixture_epmd_opts(fixture),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Participate,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
        spawn_defer_timeout: None,
    }
}

#[derive(Default, Clone)]
struct CollectSink {
    texts: Arc<Mutex<Vec<String>>>,
}

impl IoSink for CollectSink {
    fn handle(&mut self, req: &IoRequest) {
        if let IoRequest::PutChars { text, .. } = req {
            self.texts
                .lock()
                .expect("sink lock poisoned")
                .push(text.clone());
        }
    }
}

fn proper_list(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

fn tuple(elements: Vec<Term>) -> Term {
    Term::Tuple(elements)
}

fn io_ansi_fwrite_args() -> Term {
    proper_list(vec![
        proper_list(vec![
            Term::Atom(atom("red")),
            Term::Binary(b"otp29-ansi".to_vec()),
        ]),
        Term::Nil,
        proper_list(vec![tuple(vec![
            Term::Atom(atom("enabled")),
            Term::Atom(atom("true")),
        ])]),
    ])
}

fn drive_io_ansi_fwrite(
    node: &mut Node,
    io: &mut IoHost<CollectSink>,
    handle: &mut NodePeerHandle,
    rpc: &mut Rpc,
) -> Result<Term, String> {
    let (id, msg) = rpc.call_with_gleader(
        GleaderSlot::Pid(io.pid().clone()),
        atom("io_ansi"),
        atom("fwrite"),
        io_ansi_fwrite_args(),
    );
    handle.send(msg).map_err(|e| format!("send: {e}"))?;

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err("io_ansi:fwrite timed out".to_string());
        }

        let events = handle
            .poll(
                deadline
                    .saturating_duration_since(now)
                    .min(Duration::from_millis(100)),
            )
            .map_err(|e| format!("poll: {e}"))?;
        for event in &events {
            rpc.on_event(event);
        }

        while let Some(event) = io.mailbox().try_recv().map_err(|e| format!("{e:?}"))? {
            handle_mailbox_event(io, node, event).map_err(|e| format!("io host: {e}"))?;
        }

        while let Some(out) = rpc.take_outbound() {
            handle.send(out).map_err(|e| format!("send reply: {e}"))?;
        }

        match rpc.poll(id) {
            Status::Ready(reply) => return Ok(reply),
            Status::Pending => {}
            Status::Unknown => return Err("RPC status Unknown".to_string()),
        }
    }
}

fn drive_rpc_call(
    handle: &mut NodePeerHandle,
    rpc: &mut Rpc,
    module: Atom,
    function: Atom,
    args: Term,
) -> Result<Term, String> {
    let (id, msg) = rpc.call(module, function, args);
    handle.send(msg).map_err(|e| format!("send: {e}"))?;

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err("RPC timed out".to_string());
        }
        let events = handle
            .poll(
                deadline
                    .saturating_duration_since(now)
                    .min(Duration::from_millis(100)),
            )
            .map_err(|e| format!("poll: {e}"))?;
        for event in &events {
            rpc.on_event(event);
        }
        while let Some(out) = rpc.take_outbound() {
            handle.send(out).map_err(|e| format!("send reply: {e}"))?;
        }
        match rpc.poll(id) {
            Status::Ready(reply) => return Ok(reply),
            Status::Pending => {}
            Status::Unknown => return Err("RPC status Unknown".to_string()),
        }
    }
}

fn charlist_to_string(term: &Term) -> Option<String> {
    let Term::List { elements, tail } = term else {
        return None;
    };
    if !matches!(tail.as_ref(), Term::Nil) {
        return None;
    }
    let mut out = String::with_capacity(elements.len());
    for element in elements {
        let codepoint = match element {
            Term::SmallInteger(value) => *value as u32,
            Term::Integer(value) if *value >= 0 => *value as u32,
            _ => return None,
        };
        out.push(char::from_u32(codepoint)?);
    }
    Some(out)
}

#[test]
fn io_ansi_fwrite_falls_back_after_error_request() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("iohost_ansi")) {
        Some(fixture) => fixture,
        None => return,
    };
    if !fixture.wait_for_applications(&["kernel", "stdlib"], Duration::from_secs(10)) {
        return;
    }

    let fixture_peer = fixture.peer_node_name();
    let mut node =
        Node::start(node_config_for_fixture("erly_iohansi", &fixture)).expect("Node::start failed");
    node.connect(&fixture_peer).expect("connect fixture peer");

    let (mut rpc, mut handle, _pid, _mailbox) =
        node.start_rpc(&fixture_peer, false).expect("start rpc");
    let release = drive_rpc_call(
        &mut handle,
        &mut rpc,
        atom("erlang"),
        atom("system_info"),
        proper_list(vec![Term::Atom(atom("otp_release"))]),
    )
    .expect("erlang:system_info(otp_release) should complete");
    if charlist_to_string(&release).as_deref() != Some("29") {
        node.shutdown().ok();
        return;
    }

    let sink = CollectSink::default();
    let texts = Arc::clone(&sink.texts);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("io host start");

    let reply = drive_io_ansi_fwrite(&mut node, &mut io, &mut handle, &mut rpc)
        .expect("io_ansi:fwrite should complete");
    assert!(
        matches!(reply, Term::Atom(ref a) if a.as_str() == "ok"),
        "io_ansi:fwrite should return ok, got {reply:?}"
    );

    let output = texts.lock().expect("sink lock poisoned").join("");
    assert!(
        output.contains("otp29-ansi"),
        "fallback output should include payload, got {output:?}"
    );
    assert!(
        output.contains("\x1b["),
        "forced ANSI fallback should include escape sequence, got {output:?}"
    );
}
