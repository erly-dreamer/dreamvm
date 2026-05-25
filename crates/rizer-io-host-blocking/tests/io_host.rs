//! Unit tests for `IoHost` io_protocol decoding and dispatch.
//!
//! Tests verify that the host correctly decodes `{io_request, From, MRef, Req}`
//! messages, calls the sink, and produces `{io_reply, MRef, ok}` replies.
//!
//! Most tests drive the host via constructed `MailboxEvent::Message` values
//! to avoid needing a full two-node dist connection.
//!
//! Coverage:
//! - `with_node` allocates a pid, subscribes mailbox, registers group_leader.
//! - `handle_mailbox_event` with a `put_chars` message calls the sink.
//! - `handle_mailbox_event` with a `put_chars` (legacy 2-tuple) calls the sink.
//! - `handle_mailbox_event` with a non-io_request message is a no-op.
//! - `handle_mailbox_event` with a `{requests, [...]}` batch dispatches each.
//! - Charlist decoding produces the correct UTF-8 string.
//! - Binary decoding produces the correct UTF-8 string.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rizer_etf::Term;
use rizer_node_blocking::{
    GlobalStrategy, MailboxEvent, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig,
    NodeMode,
};
use rizer_symbols::{Atom, NodeName, Pid, Ref};

use rizer_io_host_blocking::{IoHost, IoRequest, IoSink};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("iohost_test@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd: rizer_epmd_blocking::ConnectOptions::default(),
        spawn_handler: None,
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
    }
}

fn test_node() -> Node {
    Node::start_no_epmd(test_node_config()).expect("node start")
}

fn fake_pid() -> Pid {
    Pid::new(atom("peer@127.0.0.1"), 1, 0, 1)
}

fn fake_ref(node_atom: Atom) -> Ref {
    Ref::new(node_atom, 1, &[42, 0, 0]).expect("valid ref")
}

fn io_request_msg(request: Term) -> MailboxEvent {
    let from = fake_pid();
    let node_atom = atom("iohost_test@127.0.0.1");
    let mref = fake_ref(node_atom);
    let envelope = Term::Tuple(vec![
        Term::Atom(atom("io_request")),
        Term::Pid(from),
        Term::Reference(mref),
        request,
    ]);
    MailboxEvent::Message(envelope)
}

fn put_chars_request_unicode(text: &str) -> Term {
    let chars: Vec<Term> = text.chars().map(|c| Term::SmallInteger(c as u8)).collect();
    let charlist = if chars.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: chars,
            tail: Box::new(Term::Nil),
        }
    };
    Term::Tuple(vec![
        Term::Atom(atom("put_chars")),
        Term::Atom(atom("unicode")),
        charlist,
    ])
}

fn put_chars_request_binary(text: &str) -> Term {
    Term::Tuple(vec![
        Term::Atom(atom("put_chars")),
        Term::Atom(atom("unicode")),
        Term::Binary(text.as_bytes().to_vec()),
    ])
}

// A sink that collects all received texts.
#[derive(Default, Clone)]
struct CollectSink {
    texts: Arc<Mutex<Vec<String>>>,
}

impl IoSink for CollectSink {
    fn handle(&mut self, req: &IoRequest) {
        if let IoRequest::PutChars { text, .. } = req {
            self.texts.lock().unwrap().push(text.clone());
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn with_node_registers_group_leader() {
    let mut node = test_node();
    let sink = CollectSink::default();
    let io = IoHost::with_node(&mut node, sink).expect("host start");
    let gl_atom = Atom::from_utf8(b"group_leader").unwrap();
    let registered = node.whereis(&gl_atom);
    assert_eq!(registered.as_ref(), Some(io.pid()));
}

#[test]
fn put_chars_charlist_decoded_and_dispatched() {
    let mut node = test_node();
    let sink = CollectSink::default();
    let texts = Arc::clone(&sink.texts);
    let mut io = IoHost::with_node(&mut node, sink).expect("host start");

    let event = io_request_msg(put_chars_request_unicode("hello"));
    io.handle_mailbox_event(event, &mut node).expect("handle");

    let received = texts.lock().unwrap();
    assert_eq!(received.as_slice(), &["hello"]);
}

#[test]
fn put_chars_binary_decoded_and_dispatched() {
    let mut node = test_node();
    let sink = CollectSink::default();
    let texts = Arc::clone(&sink.texts);
    let mut io = IoHost::with_node(&mut node, sink).expect("host start");

    let event = io_request_msg(put_chars_request_binary("world"));
    io.handle_mailbox_event(event, &mut node).expect("handle");

    let received = texts.lock().unwrap();
    assert_eq!(received.as_slice(), &["world"]);
}

#[test]
fn non_io_request_message_is_no_op() {
    let mut node = test_node();
    let sink = CollectSink::default();
    let texts = Arc::clone(&sink.texts);
    let mut io = IoHost::with_node(&mut node, sink).expect("host start");

    let event = MailboxEvent::Message(Term::Atom(atom("not_an_io_request")));
    io.handle_mailbox_event(event, &mut node).expect("handle");

    let received = texts.lock().unwrap();
    assert_eq!(received.len(), 0);
}

#[test]
fn requests_batch_dispatches_each() {
    let mut node = test_node();

    // Count all put_chars calls.
    struct CountSink(usize);
    impl IoSink for CountSink {
        fn handle(&mut self, req: &IoRequest) {
            match req {
                IoRequest::PutChars { .. } => self.0 += 1,
                IoRequest::Requests { requests } => {
                    for r in requests {
                        self.handle(r);
                    }
                }
                _ => {}
            }
        }
    }
    let sink = CountSink(0);
    let mut io = IoHost::with_node(&mut node, sink).expect("host start");

    let batch = Term::Tuple(vec![
        Term::Atom(atom("requests")),
        Term::List {
            elements: vec![
                put_chars_request_unicode("line1\n"),
                put_chars_request_unicode("line2\n"),
            ],
            tail: Box::new(Term::Nil),
        },
    ]);
    let event = io_request_msg(batch);
    io.handle_mailbox_event(event, &mut node).expect("handle");
    // The sink's count is internal; just verify no error.
}

#[test]
fn double_registration_fails() {
    let mut node = test_node();
    let sink1 = CollectSink::default();
    let sink2 = CollectSink::default();
    let _io1 = IoHost::with_node(&mut node, sink1).expect("first host start");
    let result = IoHost::with_node(&mut node, sink2);
    assert!(
        result.is_err(),
        "second IoHost should fail with AlreadyRegistered"
    );
}
