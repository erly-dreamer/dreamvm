//! Unit tests for `IoHost` (tokio) io_protocol decoding and dispatch.
//!
//! Tests verify that the host correctly decodes `{io_request, From, MRef, Req}`
//! messages and calls the sink.
//!
//! Coverage:
//! - `with_node` allocates a pid, registers group_leader.
//! - `handle_mailbox_event` with a `put_chars` message calls the sink.
//! - `handle_mailbox_event` with a non-io_request message is a no-op.
//! - Double registration fails with AlreadyRegistered.
//! - Binary-encoded text is decoded correctly.

use std::sync::{Arc, Mutex};

use erly_etf::Term;
use erly_node_tokio::{
    AsyncMailbox, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node, NodeConfig,
};
use erly_symbols::{Atom, NodeName, Pid, Ref};

use erly_io_host_tokio::{IoHost, IoRequest, IoSink};

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn test_node() -> Node {
    Node::new(NodeConfig {
        name: NodeName::parse("iohost_tokio_test@127.0.0.1").expect("valid node name"),
        creation: 1,
        ..NodeConfig::default()
    })
    .expect("node start")
}

fn fake_pid() -> Pid {
    Pid::new(atom("peer@127.0.0.1"), 1, 0, 1)
}

fn fake_ref() -> Ref {
    Ref::new(atom("iohost_tokio_test@127.0.0.1"), 1, &[99, 0, 0]).expect("valid ref")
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
    io_request_msg_from(fake_pid(), fake_ref(), request)
}

async fn reply_mailbox(node: &Node) -> (Pid, Ref, AsyncMailbox) {
    let (pid, mailbox) = node
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;
    let mref = node.local_ref().await;
    (pid, mref, mailbox)
}

fn put_chars_binary(text: &str) -> Term {
    Term::Tuple(vec![
        Term::Atom(atom("put_chars")),
        Term::Atom(atom("unicode")),
        Term::Binary(text.as_bytes().to_vec()),
    ])
}

fn put_chars_format(text: &str) -> Term {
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

fn put_chars_unsupported_format() -> Term {
    Term::Tuple(vec![
        Term::Atom(atom("put_chars")),
        Term::Atom(atom("unicode")),
        Term::Atom(atom("io_lib")),
        Term::Atom(atom("format")),
        Term::List {
            elements: vec![
                Term::Binary(b"~p".to_vec()),
                Term::List {
                    elements: vec![Term::Atom(atom("not_rendered"))],
                    tail: Box::new(Term::Nil),
                },
            ],
            tail: Box::new(Term::Nil),
        },
    ])
}

fn put_chars_write_mfa() -> Term {
    Term::Tuple(vec![
        Term::Atom(atom("put_chars")),
        Term::Atom(atom("unicode")),
        Term::Atom(atom("io_lib")),
        Term::Atom(atom("write")),
        Term::List {
            elements: vec![Term::Atom(atom("not_rendered"))],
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

fn assert_reply(mailbox: &mut AsyncMailbox, mref: &Ref, expected: Term) {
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

#[tokio::test]
async fn with_node_registers_group_leader() {
    let node = test_node();
    let sink = CollectSink::default();
    let io = IoHost::with_node(&node, sink).await.expect("host start");
    let gl_atom = Atom::from_utf8(b"group_leader").unwrap();
    let registered = node.whereis(&gl_atom).await;
    assert_eq!(registered.as_ref(), Some(io.pid()));
}

#[tokio::test]
async fn put_chars_binary_decoded_and_dispatched() {
    let node = test_node();
    let sink = CollectSink::default();
    let texts = Arc::clone(&sink.texts);
    let mut io = IoHost::with_node(&node, sink).await.expect("host start");

    let event = io_request_msg(put_chars_binary("hello tokio"));
    io.handle_mailbox_event(event, &node).await.expect("handle");

    let received = texts.lock().unwrap();
    assert_eq!(received.as_slice(), &["hello tokio"]);
}

#[tokio::test]
async fn supported_put_chars_replies_ok() {
    let node = test_node();
    let sink = CollectSink::default();
    let mut io = IoHost::with_node(&node, sink).await.expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&node).await;

    let event = io_request_msg_from(from, mref.clone(), put_chars_binary("ok"));
    io.handle_mailbox_event(event, &node).await.expect("handle");

    assert_reply(&mut mailbox, &mref, ok_term());
}

#[tokio::test]
async fn supported_formatted_put_chars_replies_ok() {
    let node = test_node();
    let sink = CollectSink::default();
    let texts = Arc::clone(&sink.texts);
    let mut io = IoHost::with_node(&node, sink).await.expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&node).await;

    let event = io_request_msg_from(from, mref.clone(), put_chars_format("formatted"));
    io.handle_mailbox_event(event, &node).await.expect("handle");

    assert_reply(&mut mailbox, &mref, ok_term());
    assert_eq!(texts.lock().unwrap().as_slice(), &["formatted"]);
}

#[tokio::test]
async fn unsupported_top_level_request_replies_error_request() {
    let node = test_node();
    let sink = SeenSink::default();
    let seen = Arc::clone(&sink.seen);
    let mut io = IoHost::with_node(&node, sink).await.expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&node).await;

    let event = io_request_msg_from(from, mref.clone(), put_ansi_request());
    io.handle_mailbox_event(event, &node).await.expect("handle");

    assert_reply(&mut mailbox, &mref, error_request_term());
    assert_eq!(seen.lock().unwrap().as_slice(), &["other"]);
}

#[tokio::test]
async fn unsupported_formatted_put_chars_replies_error_request() {
    let node = test_node();
    let sink = SeenSink::default();
    let seen = Arc::clone(&sink.seen);
    let mut io = IoHost::with_node(&node, sink).await.expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&node).await;

    let event = io_request_msg_from(from, mref.clone(), put_chars_unsupported_format());
    io.handle_mailbox_event(event, &node).await.expect("handle");

    assert_reply(&mut mailbox, &mref, error_request_term());
    assert_eq!(seen.lock().unwrap().as_slice(), &["other"]);
}

#[tokio::test]
async fn unsupported_write_mfa_replies_error_request() {
    let node = test_node();
    let sink = SeenSink::default();
    let seen = Arc::clone(&sink.seen);
    let mut io = IoHost::with_node(&node, sink).await.expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&node).await;

    let event = io_request_msg_from(from, mref.clone(), put_chars_write_mfa());
    io.handle_mailbox_event(event, &node).await.expect("handle");

    assert_reply(&mut mailbox, &mref, error_request_term());
    assert_eq!(seen.lock().unwrap().as_slice(), &["other"]);
}

#[tokio::test]
async fn unsupported_nested_request_replies_error_request() {
    let node = test_node();
    let sink = SeenSink::default();
    let seen = Arc::clone(&sink.seen);
    let mut io = IoHost::with_node(&node, sink).await.expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&node).await;

    let batch = requests_batch(vec![put_chars_binary("x"), put_ansi_request()]);
    let event = io_request_msg_from(from, mref.clone(), batch);
    io.handle_mailbox_event(event, &node).await.expect("handle");

    assert_reply(&mut mailbox, &mref, error_request_term());
    assert_eq!(seen.lock().unwrap().as_slice(), &["requests"]);
}

#[tokio::test]
async fn malformed_requests_batch_replies_error_request() {
    let node = test_node();
    let sink = SeenSink::default();
    let seen = Arc::clone(&sink.seen);
    let mut io = IoHost::with_node(&node, sink).await.expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&node).await;

    let event = io_request_msg_from(from, mref.clone(), malformed_requests_batch());
    io.handle_mailbox_event(event, &node).await.expect("handle");

    assert_reply(&mut mailbox, &mref, error_request_term());
    assert_eq!(seen.lock().unwrap().as_slice(), &["other"]);
}

#[tokio::test]
async fn non_io_request_message_is_no_op() {
    let node = test_node();
    let sink = CollectSink::default();
    let texts = Arc::clone(&sink.texts);
    let mut io = IoHost::with_node(&node, sink).await.expect("host start");

    let event = MailboxEvent::Message(Term::Atom(atom("not_an_io_request")));
    io.handle_mailbox_event(event, &node).await.expect("handle");

    let received = texts.lock().unwrap();
    assert_eq!(received.len(), 0);
}

#[tokio::test]
async fn double_registration_fails() {
    let node = test_node();
    let sink1 = CollectSink::default();
    let sink2 = CollectSink::default();
    let _io1 = IoHost::with_node(&node, sink1).await.expect("first host");
    let result = IoHost::with_node(&node, sink2).await;
    assert!(result.is_err(), "second IoHost should fail");
}
