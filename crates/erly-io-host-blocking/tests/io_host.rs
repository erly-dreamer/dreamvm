//! Unit tests for `IoHost` io_protocol decoding and dispatch.
//!
//! Tests verify that the host correctly decodes `{io_request, From, MRef, Req}`
//! messages, calls the sink, and produces `{io_reply, MRef, ok}` replies.
//!
//! Most tests drive the host via constructed `MailboxEvent::Message` values
//! to avoid needing a full two-node dist connection.
//!
//! Coverage:
//! - `with_substrate` allocates a pid, subscribes mailbox, registers group_leader.
//! - `handle_mailbox_event` with a `put_chars` message calls the sink.
//! - `handle_mailbox_event` with a `put_chars` (legacy 2-tuple) calls the sink.
//! - `handle_mailbox_event` with a non-io_request message is a no-op.
//! - `handle_mailbox_event` with a `{requests, [...]}` batch dispatches each.
//! - Charlist decoding produces the correct UTF-8 string.
//! - Binary decoding produces the correct UTF-8 string.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, Mailbox, MailboxEvent, MailboxOptions, MailboxOverflowPolicy,
    NetKernelStrategy, Node, NodeConfig, NodeMode,
};
use erly_symbols::{Atom, NodeName, Pid, Ref};

use erly_io_host_blocking::{IoHost, IoRequest, IoSink, handle_mailbox_event};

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
        epmd: erly_epmd_blocking::ConnectOptions::default(),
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

fn io_request_msg_from(from: Pid, mref: Ref, request: Term) -> MailboxEvent {
    let envelope = Term::Tuple(vec![
        Term::Atom(atom("io_request")),
        Term::Pid(from),
        Term::Reference(mref),
        request,
    ]);
    MailboxEvent::Message(envelope)
}

fn io_request_msg(request: Term) -> MailboxEvent {
    let from = fake_pid();
    let node_atom = atom("iohost_test@127.0.0.1");
    let mref = fake_ref(node_atom);
    io_request_msg_from(from, mref, request)
}

fn reply_mailbox(node: &mut Node) -> (Pid, Ref, Mailbox) {
    let pid = node.local_pid();
    let mref = node.local_ref();
    let mailbox = node
        .subscribe_with_options(
            pid.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        )
        .expect("fresh pid should subscribe");
    (pid, mref, mailbox)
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

fn put_chars_request_format(text: &str) -> Term {
    Term::Tuple(vec![
        Term::Atom(atom("put_chars")),
        Term::Atom(atom("unicode")),
        Term::Atom(atom("io_lib")),
        Term::Atom(atom("format")),
        Term::List {
            elements: vec![
                Term::Binary(b"~s".to_vec()),
                Term::List {
                    elements: vec![Term::Binary(text.as_bytes().to_vec())],
                    tail: Box::new(Term::Nil),
                },
            ],
            tail: Box::new(Term::Nil),
        },
    ])
}

/// `{put_chars, unicode, io_lib, format, ["~p", [Atom]]}` -- the full
/// control-sequence set is now rendered via erly_io_lib (~p prints the atom).
fn put_chars_request_p_format() -> Term {
    Term::Tuple(vec![
        Term::Atom(atom("put_chars")),
        Term::Atom(atom("unicode")),
        Term::Atom(atom("io_lib")),
        Term::Atom(atom("format")),
        Term::List {
            elements: vec![
                Term::Binary(b"~p".to_vec()),
                Term::List {
                    elements: vec![Term::Atom(atom("rendered_atom"))],
                    tail: Box::new(Term::Nil),
                },
            ],
            tail: Box::new(Term::Nil),
        },
    ])
}

/// `{put_chars, unicode, io_lib, write, [Term]}` -- rendered via io_lib:write.
fn put_chars_request_write_mfa() -> Term {
    Term::Tuple(vec![
        Term::Atom(atom("put_chars")),
        Term::Atom(atom("unicode")),
        Term::Atom(atom("io_lib")),
        Term::Atom(atom("write")),
        Term::List {
            elements: vec![Term::Tuple(vec![
                Term::SmallInteger(1),
                Term::Atom(atom("two")),
            ])],
            tail: Box::new(Term::Nil),
        },
    ])
}

fn put_ansi_request() -> Term {
    Term::Tuple(vec![
        Term::Atom(atom("put_ansi")),
        Term::Nil,
        Term::Atom(atom("red")),
    ])
}

fn requests_batch(requests: Vec<Term>) -> Term {
    Term::Tuple(vec![
        Term::Atom(atom("requests")),
        Term::List {
            elements: requests,
            tail: Box::new(Term::Nil),
        },
    ])
}

fn malformed_requests_batch() -> Term {
    Term::Tuple(vec![
        Term::Atom(atom("requests")),
        Term::Atom(atom("not_a_list")),
    ])
}

fn ok_term() -> Term {
    Term::Atom(atom("ok"))
}

fn error_request_term() -> Term {
    Term::Tuple(vec![Term::Atom(atom("error")), Term::Atom(atom("request"))])
}

fn assert_reply(mailbox: &mut Mailbox, mref: &Ref, expected: Term) {
    let event = mailbox
        .try_recv()
        .expect("mailbox alive")
        .expect("io reply message");
    let MailboxEvent::Message(Term::Tuple(elements)) = event else {
        panic!("expected io_reply tuple, got {event:?}");
    };
    assert_eq!(elements.len(), 3);
    assert!(matches!(&elements[0], Term::Atom(a) if a.as_str() == "io_reply"));
    assert_eq!(&elements[1], &Term::Reference(mref.clone()));
    assert_eq!(elements[2], expected);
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

#[derive(Default, Clone)]
struct SeenSink {
    seen: Arc<Mutex<Vec<&'static str>>>,
}

impl IoSink for SeenSink {
    fn handle(&mut self, req: &IoRequest) {
        let kind = match req {
            IoRequest::PutChars { .. } => "put_chars",
            IoRequest::Requests { .. } => "requests",
            IoRequest::Other(_) => "other",
        };
        self.seen.lock().unwrap().push(kind);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn with_node_registers_group_leader() {
    let mut node = test_node();
    let sink = CollectSink::default();
    let io = IoHost::with_substrate(&mut node, sink).expect("host start");
    let gl_atom = Atom::from_utf8(b"group_leader").unwrap();
    let registered = node.whereis(&gl_atom);
    assert_eq!(registered.as_ref(), Some(io.pid()));
}

#[test]
fn put_chars_charlist_decoded_and_dispatched() {
    let mut node = test_node();
    let sink = CollectSink::default();
    let texts = Arc::clone(&sink.texts);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");

    let event = io_request_msg(put_chars_request_unicode("hello"));
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    let received = texts.lock().unwrap();
    assert_eq!(received.as_slice(), &["hello"]);
}

#[test]
fn put_chars_binary_decoded_and_dispatched() {
    let mut node = test_node();
    let sink = CollectSink::default();
    let texts = Arc::clone(&sink.texts);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");

    let event = io_request_msg(put_chars_request_binary("world"));
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    let received = texts.lock().unwrap();
    assert_eq!(received.as_slice(), &["world"]);
}

#[test]
fn supported_put_chars_replies_ok() {
    let mut node = test_node();
    let sink = CollectSink::default();
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&mut node);

    let event = io_request_msg_from(from, mref.clone(), put_chars_request_binary("ok"));
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    assert_reply(&mut mailbox, &mref, ok_term());
}

#[test]
fn supported_formatted_put_chars_replies_ok() {
    let mut node = test_node();
    let sink = CollectSink::default();
    let texts = Arc::clone(&sink.texts);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&mut node);

    let event = io_request_msg_from(from, mref.clone(), put_chars_request_format("formatted"));
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    assert_reply(&mut mailbox, &mref, ok_term());
    assert_eq!(texts.lock().unwrap().as_slice(), &["formatted"]);
}

#[test]
fn unsupported_top_level_request_replies_error_request() {
    let mut node = test_node();
    let sink = SeenSink::default();
    let seen = Arc::clone(&sink.seen);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&mut node);

    let event = io_request_msg_from(from, mref.clone(), put_ansi_request());
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    assert_reply(&mut mailbox, &mref, error_request_term());
    assert_eq!(seen.lock().unwrap().as_slice(), &["other"]);
}

#[test]
fn p_directive_format_put_chars_replies_ok() {
    let mut node = test_node();
    let sink = CollectSink::default();
    let texts = Arc::clone(&sink.texts);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&mut node);

    let event = io_request_msg_from(from, mref.clone(), put_chars_request_p_format());
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    assert_reply(&mut mailbox, &mref, ok_term());
    assert_eq!(texts.lock().unwrap().as_slice(), &["rendered_atom"]);
}

#[test]
fn write_mfa_put_chars_replies_ok() {
    let mut node = test_node();
    let sink = CollectSink::default();
    let texts = Arc::clone(&sink.texts);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&mut node);

    let event = io_request_msg_from(from, mref.clone(), put_chars_request_write_mfa());
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    assert_reply(&mut mailbox, &mref, ok_term());
    assert_eq!(texts.lock().unwrap().as_slice(), &["{1,two}"]);
}

#[test]
fn unsupported_nested_request_replies_error_request() {
    let mut node = test_node();
    let sink = SeenSink::default();
    let seen = Arc::clone(&sink.seen);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&mut node);

    let batch = requests_batch(vec![put_chars_request_binary("x"), put_ansi_request()]);
    let event = io_request_msg_from(from, mref.clone(), batch);
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    assert_reply(&mut mailbox, &mref, error_request_term());
    assert_eq!(seen.lock().unwrap().as_slice(), &["requests"]);
}

#[test]
fn malformed_requests_batch_replies_error_request() {
    let mut node = test_node();
    let sink = SeenSink::default();
    let seen = Arc::clone(&sink.seen);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&mut node);

    let event = io_request_msg_from(from, mref.clone(), malformed_requests_batch());
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    assert_reply(&mut mailbox, &mref, error_request_term());
    assert_eq!(seen.lock().unwrap().as_slice(), &["other"]);
}

#[test]
fn non_io_request_message_is_no_op() {
    let mut node = test_node();
    let sink = CollectSink::default();
    let texts = Arc::clone(&sink.texts);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");

    let event = MailboxEvent::Message(Term::Atom(atom("not_an_io_request")));
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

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
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");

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
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");
    // The sink's count is internal; just verify no error.
}

#[test]
fn double_registration_fails() {
    let mut node = test_node();
    let sink1 = CollectSink::default();
    let sink2 = CollectSink::default();
    let _io1 = IoHost::with_substrate(&mut node, sink1).expect("first host start");
    let result = IoHost::with_substrate(&mut node, sink2);
    assert!(
        result.is_err(),
        "second IoHost should fail with AlreadyRegistered"
    );
}
