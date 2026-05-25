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

use rizer_etf::Term;
use rizer_node_tokio::{MailboxEvent, Node, NodeConfig};
use rizer_symbols::{Atom, NodeName, Pid, Ref};

use rizer_io_host_tokio::{IoHost, IoRequest, IoSink};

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

fn io_request_msg(request: Term) -> MailboxEvent {
    let envelope = Term::Tuple(vec![
        Term::Atom(atom("io_request")),
        Term::Pid(fake_pid()),
        Term::Reference(fake_ref()),
        request,
    ]);
    MailboxEvent::Message(envelope)
}

fn put_chars_binary(text: &str) -> Term {
    Term::Tuple(vec![
        Term::Atom(atom("put_chars")),
        Term::Atom(atom("unicode")),
        Term::Binary(text.as_bytes().to_vec()),
    ])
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
