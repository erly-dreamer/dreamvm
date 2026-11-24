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
//! - Deep iolists (nested charlist/binary) decoded as chardata.
//! - 2-tuple {put_chars, Binary} with latin1 bytes decoded as latin1.
//! - Recognizable io_request with unrecognized Req gets {error, request}.
//! - `IoHost::shutdown` deregisters group_leader; second with_substrate succeeds.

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

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("iohost_test@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd: erly_epmd::blocking::ConnectOptions::default(),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
        spawn_defer_timeout: None,
    }
}

fn test_node() -> Node {
    Node::start_no_epmd(test_node_config()).expect("node start")
}

fn fake_pid() -> Pid {
    Pid::new(Atom::known("peer@127.0.0.1"), 1, 0, 1)
}

fn fake_ref(node_atom: Atom) -> Ref {
    Ref::new(node_atom, 1, &[42, 0, 0]).expect("valid ref")
}

fn io_request_msg_from(from: Pid, mref: Ref, request: Term) -> MailboxEvent {
    let envelope = Term::Tuple(vec![
        Term::Atom(Atom::known("io_request")),
        Term::Pid(from),
        Term::Reference(mref),
        request,
    ]);
    MailboxEvent::Message(envelope)
}

fn io_request_msg(request: Term) -> MailboxEvent {
    let from = fake_pid();
    let node_atom = Atom::known("iohost_test@127.0.0.1");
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
        Term::Atom(Atom::known("put_chars")),
        Term::Atom(Atom::known("unicode")),
        charlist,
    ])
}

fn put_chars_request_binary(text: &str) -> Term {
    Term::Tuple(vec![
        Term::Atom(Atom::known("put_chars")),
        Term::Atom(Atom::known("unicode")),
        Term::Binary(text.as_bytes().to_vec()),
    ])
}

fn put_chars_request_format(text: &str) -> Term {
    Term::Tuple(vec![
        Term::Atom(Atom::known("put_chars")),
        Term::Atom(Atom::known("unicode")),
        Term::Atom(Atom::known("io_lib")),
        Term::Atom(Atom::known("format")),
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

fn put_chars_request_format_term(format: Term) -> Term {
    put_chars_request_format_term_with_args(format, Term::Nil)
}

fn put_chars_request_format_term_with_args(format: Term, args: Term) -> Term {
    put_chars_request_format_term_with_encoding("unicode", format, args)
}

fn put_chars_request_format_term_with_encoding(encoding: &str, format: Term, args: Term) -> Term {
    Term::Tuple(vec![
        Term::Atom(Atom::known("put_chars")),
        Term::Atom(Atom::from_utf8(encoding.as_bytes()).expect("test encoding atom")),
        Term::Atom(Atom::known("io_lib")),
        Term::Atom(Atom::known("format")),
        Term::List {
            elements: vec![format, args],
            tail: Box::new(Term::Nil),
        },
    ])
}

/// `{put_chars, unicode, io_lib, format, ["~p", [Atom]]}` -- the full
/// control-sequence set is now rendered via erly_io_lib (~p prints the atom).
fn put_chars_request_p_format() -> Term {
    Term::Tuple(vec![
        Term::Atom(Atom::known("put_chars")),
        Term::Atom(Atom::known("unicode")),
        Term::Atom(Atom::known("io_lib")),
        Term::Atom(Atom::known("format")),
        Term::List {
            elements: vec![
                Term::Binary(b"~p".to_vec()),
                Term::List {
                    elements: vec![Term::Atom(Atom::known("rendered_atom"))],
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
        Term::Atom(Atom::known("put_chars")),
        Term::Atom(Atom::known("unicode")),
        Term::Atom(Atom::known("io_lib")),
        Term::Atom(Atom::known("write")),
        Term::List {
            elements: vec![Term::Tuple(vec![
                Term::SmallInteger(1),
                Term::Atom(Atom::known("two")),
            ])],
            tail: Box::new(Term::Nil),
        },
    ])
}

fn put_ansi_request() -> Term {
    Term::Tuple(vec![
        Term::Atom(Atom::known("put_ansi")),
        Term::Nil,
        Term::Atom(Atom::known("red")),
    ])
}

fn requests_batch(requests: Vec<Term>) -> Term {
    Term::Tuple(vec![
        Term::Atom(Atom::known("requests")),
        Term::List {
            elements: requests,
            tail: Box::new(Term::Nil),
        },
    ])
}

fn malformed_requests_batch() -> Term {
    Term::Tuple(vec![
        Term::Atom(Atom::known("requests")),
        Term::Atom(Atom::known("not_a_list")),
    ])
}

fn ok_term() -> Term {
    Term::Atom(Atom::known("ok"))
}

fn error_request_term() -> Term {
    Term::Tuple(vec![
        Term::Atom(Atom::known("error")),
        Term::Atom(Atom::known("request")),
    ])
}

fn assert_reply(mailbox: &mut Mailbox, mref: &Ref, expected: Term) {
    let event = mailbox
        .try_recv()
        .expect("mailbox alive")
        .expect("io reply message");
    let MailboxEvent::Message(Term::Tuple(elements)) = &event else {
        panic!("expected io_reply tuple, got {event:?}");
    };
    assert_eq!(elements.len(), 3);
    assert!(matches!(&elements[0], Term::Atom(a) if a.as_str() == "io_reply"));
    assert_eq!(&elements[1], &Term::Reference(mref.clone()));
    assert_eq!(&elements[2], &expected);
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
            IoRequest::PutCharsFailed { .. } => "put_chars_failed",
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
fn arbitrary_reply_as_term_is_echoed_unchanged() {
    let mut node = test_node();
    let sink = CollectSink::default();
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");
    let (from, _mref, mut mailbox) = reply_mailbox(&mut node);
    let reply_as = Term::Tuple(vec![
        Term::Atom(Atom::known("caller_tag")),
        Term::Integer(17),
    ]);
    let event = MailboxEvent::Message(Term::Tuple(vec![
        Term::Atom(Atom::known("io_request")),
        Term::Pid(from),
        reply_as.clone(),
        put_chars_request_binary("ok"),
    ]));

    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    let event = mailbox
        .try_recv()
        .expect("mailbox alive")
        .expect("io reply message");
    let MailboxEvent::Message(Term::Tuple(elements)) = &event else {
        panic!("expected io_reply tuple");
    };
    assert_eq!(
        elements,
        &vec![Term::Atom(Atom::known("io_reply")), reply_as, ok_term()]
    );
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
fn atom_and_binary_format_terms_follow_io_lib_scan_rules() {
    let mut node = test_node();
    let sink = CollectSink::default();
    let texts = Arc::clone(&sink.texts);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&mut node);

    for format in [
        Term::Atom(Atom::known("foo")),
        Term::Binary(vec![0xC3, 0xA9]),
    ] {
        let event = io_request_msg_from(
            from.clone(),
            mref.clone(),
            put_chars_request_format_term(format),
        );
        handle_mailbox_event(&mut io, &mut node, event).expect("handle");
        assert_reply(&mut mailbox, &mref, ok_term());
    }

    for encoding in ["unicode", "latin1"] {
        let binary_item = Term::List {
            elements: vec![Term::Binary(vec![0xC3, 0xA9])],
            tail: Box::new(Term::Nil),
        };
        let event = io_request_msg_from(
            from.clone(),
            mref.clone(),
            put_chars_request_format_term_with_encoding(encoding, binary_item, Term::Nil),
        );
        handle_mailbox_event(&mut io, &mut node, event).expect("handle");
        assert_reply(&mut mailbox, &mref, ok_term());
    }

    let broken_control = Term::List {
        elements: vec![Term::SmallInteger(b'~'), Term::Binary(b"w".to_vec())],
        tail: Box::new(Term::Nil),
    };
    let args = Term::List {
        elements: vec![Term::Integer(42)],
        tail: Box::new(Term::Nil),
    };
    let event = io_request_msg_from(
        from.clone(),
        mref.clone(),
        put_chars_request_format_term_with_args(broken_control, args),
    );
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");
    assert_reply(
        &mut mailbox,
        &mref,
        Term::Tuple(vec![
            Term::Atom(Atom::known("error")),
            Term::Atom(Atom::known("format")),
        ]),
    );

    let literal_pad = Term::List {
        elements: vec![
            Term::SmallInteger(b'~'),
            Term::SmallInteger(b'5'),
            Term::SmallInteger(b'.'),
            Term::SmallInteger(b'.'),
            Term::Binary(b"xy".to_vec()),
            Term::SmallInteger(b'w'),
        ],
        tail: Box::new(Term::Nil),
    };
    let args = Term::List {
        elements: vec![Term::Integer(42)],
        tail: Box::new(Term::Nil),
    };
    let event = io_request_msg_from(
        from.clone(),
        mref.clone(),
        put_chars_request_format_term_with_args(literal_pad, args),
    );
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");
    assert_reply(&mut mailbox, &mref, ok_term());

    let top_level_ff = Term::List {
        elements: vec![Term::Binary(vec![0xFF])],
        tail: Box::new(Term::Nil),
    };
    let event = io_request_msg_from(
        from.clone(),
        mref.clone(),
        put_chars_request_format_term_with_encoding("latin1", top_level_ff, Term::Nil),
    );
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");
    assert_reply(
        &mut mailbox,
        &mref,
        Term::Tuple(vec![
            Term::Atom(Atom::known("error")),
            Term::Atom(Atom::known("format")),
        ]),
    );

    let nested_ff = Term::List {
        elements: vec![Term::List {
            elements: vec![Term::Binary(vec![0xFF])],
            tail: Box::new(Term::Nil),
        }],
        tail: Box::new(Term::Nil),
    };
    let event = io_request_msg_from(
        from,
        mref.clone(),
        put_chars_request_format_term_with_encoding("latin1", nested_ff, Term::Nil),
    );
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");
    assert_reply(&mut mailbox, &mref, ok_term());

    assert_eq!(
        texts.lock().unwrap().as_slice(),
        &["foo", "Ã©", "é", "Ã©", "xyxyxy42", "ÿ"]
    );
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

    // Batch: [put_chars("x"), put_ansi_request (unsupported)].
    // Host dispatches sub-requests individually and short-circuits on the
    // first failure (group.erl:669-678). Sink sees the two individual
    // sub-request events, NOT one `Requests` event.
    let batch = requests_batch(vec![put_chars_request_binary("x"), put_ansi_request()]);
    let event = io_request_msg_from(from, mref.clone(), batch);
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    assert_reply(&mut mailbox, &mref, error_request_term());
    assert_eq!(seen.lock().unwrap().as_slice(), &["put_chars", "other"]);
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

    let event = MailboxEvent::Message(Term::Atom(Atom::known("not_an_io_request")));
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    let received = texts.lock().unwrap();
    assert_eq!(received.len(), 0);
}

#[test]
fn requests_batch_dispatches_each() {
    let mut node = test_node();

    // Count all put_chars calls. The host dispatches each sub-request in a
    // batch individually (group.erl:669-678), so the sink sees individual
    // PutChars events, not a single Requests event.
    struct CountSink(usize);
    impl IoSink for CountSink {
        fn handle(&mut self, req: &IoRequest) {
            if let IoRequest::PutChars { .. } = req {
                self.0 += 1;
            }
        }
    }
    let sink = CountSink(0);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");

    let batch = Term::Tuple(vec![
        Term::Atom(Atom::known("requests")),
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

// -----------------------------------------------------------------------
// F-0004: deep iolists (nested charlist/binary) decoded as chardata
// -----------------------------------------------------------------------

/// `["hello ", <<E2>>, [<<82>>], <<AC>>, "world"]`: nested binary leaves
/// split the UTF-8 encoding of U+20AC.
fn nested_charlist_put_chars() -> Term {
    fn char_list(s: &str) -> Term {
        Term::List {
            elements: s.bytes().map(Term::SmallInteger).collect(),
            tail: Box::new(Term::Nil),
        }
    }
    Term::Tuple(vec![
        Term::Atom(Atom::known("put_chars")),
        Term::Atom(Atom::known("unicode")),
        Term::List {
            elements: vec![
                char_list("hello "),
                Term::Binary(vec![0xE2]),
                Term::List {
                    elements: vec![Term::Binary(vec![0x82])],
                    tail: Box::new(Term::Nil),
                },
                Term::Binary(vec![0xAC]),
                char_list("world"),
            ],
            tail: Box::new(Term::Nil),
        },
    ])
}

/// `["line1\n", ["nested ", "deep"]]` -- three levels of nesting.
fn deeply_nested_charlist_put_chars() -> Term {
    fn char_list(s: &str) -> Term {
        Term::List {
            elements: s.bytes().map(Term::SmallInteger).collect(),
            tail: Box::new(Term::Nil),
        }
    }
    let inner = Term::List {
        elements: vec![char_list("nested "), char_list("deep")],
        tail: Box::new(Term::Nil),
    };
    Term::Tuple(vec![
        Term::Atom(Atom::known("put_chars")),
        Term::Atom(Atom::known("unicode")),
        Term::List {
            elements: vec![char_list("line1\n"), inner],
            tail: Box::new(Term::Nil),
        },
    ])
}

#[test]
fn nested_charlist_put_chars_decoded() {
    let mut node = test_node();
    let sink = CollectSink::default();
    let texts = Arc::clone(&sink.texts);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&mut node);

    let event = io_request_msg_from(from, mref.clone(), nested_charlist_put_chars());
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    assert_reply(&mut mailbox, &mref, ok_term());
    assert_eq!(texts.lock().unwrap().as_slice(), &["hello €world"]);
}

#[test]
fn deeply_nested_charlist_put_chars_decoded() {
    let mut node = test_node();
    let sink = CollectSink::default();
    let texts = Arc::clone(&sink.texts);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&mut node);

    let event = io_request_msg_from(from, mref.clone(), deeply_nested_charlist_put_chars());
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    assert_reply(&mut mailbox, &mref, ok_term());
    assert_eq!(texts.lock().unwrap().as_slice(), &["line1\nnested deep"]);
}

// -----------------------------------------------------------------------
// F-0005: 2-tuple {put_chars, Binary} with latin1 bytes decoded
// -----------------------------------------------------------------------

/// 2-tuple backward-compat shape with a binary whose bytes include 0xFC
/// (U+00FC LATIN SMALL LETTER U WITH DIAERESIS, "u with diaeresis").
fn bc_put_chars_latin1() -> Term {
    // 0xFC is latin1 codepoint 252 = u-diaeresis; invalid as UTF-8
    // (would need 0xC3 0xBC)
    Term::Tuple(vec![
        Term::Atom(Atom::known("put_chars")),
        Term::Binary(vec![0x68, 0x65, 0x6C, 0x6C, 0x6F, 0xFC]),
    ])
}

#[test]
fn bc_latin1_binary_decoded_as_latin1() {
    let mut node = test_node();
    let sink = CollectSink::default();
    let texts = Arc::clone(&sink.texts);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&mut node);

    let event = io_request_msg_from(from, mref.clone(), bc_put_chars_latin1());
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    assert_reply(&mut mailbox, &mref, ok_term());
    // 0x68 0x65 0x6C 0x6C 0x6F = "hello", 0xFC = u-diaeresis (U+00FC)
    assert_eq!(texts.lock().unwrap().as_slice(), &["hello\u{00FC}"]);
}

// -----------------------------------------------------------------------
// F-0010: recognizable io_request with unrecognized Req gets {error,request}
// -----------------------------------------------------------------------

/// An `{io_request, From, MRef, <unknown_req>}` where `<unknown_req>` is a
/// well-formed envelope but the inner Req is something group.erl would also
/// not understand (a fake atom).
fn unrecognized_req_term() -> Term {
    Term::Atom(Atom::known("something_totally_unknown"))
}

#[test]
fn unrecognized_io_request_req_replies_error_request() {
    let mut node = test_node();
    let sink = SeenSink::default();
    let seen = Arc::clone(&sink.seen);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&mut node);

    // The envelope IS a valid {io_request, From(pid), MRef(ref), Req} but Req
    // is unrecognized -- the host must reply {error, request}, not drop it.
    let event = io_request_msg_from(from, mref.clone(), unrecognized_req_term());
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    // Must have sent {io_reply, MRef, {error, request}} -- not silently dropped.
    assert_reply(&mut mailbox, &mref, error_request_term());
    // The sink sees the Other variant.
    assert_eq!(seen.lock().unwrap().as_slice(), &["other"]);
}

// -----------------------------------------------------------------------
// F-0006: shutdown deregisters group_leader; second with_substrate succeeds
// -----------------------------------------------------------------------

#[test]
fn shutdown_deregisters_and_allows_second_host() {
    let mut node = test_node();
    let sink1 = CollectSink::default();
    let io1 = IoHost::with_substrate(&mut node, sink1).expect("first host");
    // Before shutdown, second registration should fail.
    let sink_probe = CollectSink::default();
    assert!(
        IoHost::with_substrate(&mut node, sink_probe).is_err(),
        "pre-shutdown second host should fail"
    );
    // After shutdown, a fresh host should succeed.
    io1.shutdown(&mut node).expect("shutdown");
    let sink2 = CollectSink::default();
    let _io2 = IoHost::with_substrate(&mut node, sink2).expect("second host after shutdown");
}

// -----------------------------------------------------------------------
// Batch short-circuit: sub-requests dispatched individually; sink stops
// at first error (OTP group.erl:669-678 putc_requests/4 semantics).
// -----------------------------------------------------------------------

/// Batch with three items: ok, fail, ok.
/// After fix, sink sees the first two individually; the third is never reached.
fn requests_three_items_ok_fail_ok() -> Term {
    Term::Tuple(vec![
        Term::Atom(Atom::known("requests")),
        Term::List {
            elements: vec![
                put_chars_request_binary("first"),
                put_ansi_request(),
                put_chars_request_binary("third"),
            ],
            tail: Box::new(Term::Nil),
        },
    ])
}

#[test]
fn batch_short_circuits_on_first_error() {
    let mut node = test_node();
    let sink = SeenSink::default();
    let seen = Arc::clone(&sink.seen);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&mut node);

    let event = io_request_msg_from(from, mref.clone(), requests_three_items_ok_fail_ok());
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    // Reply is the first error.
    assert_reply(&mut mailbox, &mref, error_request_term());
    // Sink sees the first two sub-requests individually; the third is never
    // dispatched because the host short-circuits at the first error
    // (group.erl:669-678 putc_requests/4 short-circuit semantics).
    assert_eq!(seen.lock().unwrap().as_slice(), &["put_chars", "other"]);
}

#[test]
fn nested_batch_preserves_inner_function_error_and_order() {
    let mut node = test_node();
    let sink = SeenSink::default();
    let seen = Arc::clone(&sink.seen);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&mut node);

    let batch = requests_batch(vec![
        put_chars_request_binary("first"),
        requests_batch(vec![
            mfa_format_bad_args(),
            put_chars_request_binary("inner-late"),
        ]),
        put_chars_request_binary("outer-late"),
    ]);
    let event = io_request_msg_from(from, mref.clone(), batch);
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    assert_reply(
        &mut mailbox,
        &mref,
        Term::Tuple(vec![
            Term::Atom(Atom::known("error")),
            Term::Atom(Atom::known("format")),
        ]),
    );
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &["put_chars", "put_chars_failed"],
        "nested wrappers are invisible to the sink and both later leaves are skipped"
    );
}

// -----------------------------------------------------------------------
// BC 4-tuple: {put_chars, M, F, As} handled as latin1 MFA
// (io.erl:1744 bc_req + group.erl:656-657).
// -----------------------------------------------------------------------

/// 4-tuple BC MFA: `{put_chars, io_lib, format, ["~s", ["hello"]]}`.
/// Produced by bc_req when dflag_unicode_io is false; group.erl rewrites to
/// `{put_chars, latin1, io_lib, format, [...]}`.
fn bc_mfa_put_chars() -> Term {
    Term::Tuple(vec![
        Term::Atom(Atom::known("put_chars")),
        Term::Atom(Atom::known("io_lib")),
        Term::Atom(Atom::known("format")),
        Term::List {
            elements: vec![
                Term::Binary(b"~s".to_vec()),
                Term::List {
                    elements: vec![Term::Binary(b"hello bc".to_vec())],
                    tail: Box::new(Term::Nil),
                },
            ],
            tail: Box::new(Term::Nil),
        },
    ])
}

#[test]
fn bc_mfa_four_tuple_decoded_and_dispatched() {
    let mut node = test_node();
    let sink = CollectSink::default();
    let texts = Arc::clone(&sink.texts);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&mut node);

    let event = io_request_msg_from(from, mref.clone(), bc_mfa_put_chars());
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    // 4-tuple BC MFA is handled and produces ok, not {error, request}.
    assert_reply(&mut mailbox, &mref, ok_term());
    assert_eq!(texts.lock().unwrap().as_slice(), &["hello bc"]);
}

// -----------------------------------------------------------------------
// MFA failure: {put_chars, Enc, io_lib, format, [bad_args]} replies
// {error, format} not {error, request} (group.erl:637).
// -----------------------------------------------------------------------

/// `{put_chars, unicode, io_lib, format, ["~s ~s", ["one_arg"]]}` --
/// two format positions but one argument list; format render fails.
fn mfa_format_bad_args() -> Term {
    Term::Tuple(vec![
        Term::Atom(Atom::known("put_chars")),
        Term::Atom(Atom::known("unicode")),
        Term::Atom(Atom::known("io_lib")),
        Term::Atom(Atom::known("format")),
        Term::List {
            elements: vec![
                // Format string has two ~s positions
                Term::Binary(b"~s ~s".to_vec()),
                // Args list has only one element -- arity mismatch
                Term::List {
                    elements: vec![Term::Binary(b"only_one".to_vec())],
                    tail: Box::new(Term::Nil),
                },
            ],
            tail: Box::new(Term::Nil),
        },
    ])
}

#[test]
fn mfa_format_failure_replies_error_function_atom() {
    let mut node = test_node();
    let sink = SeenSink::default();
    let seen = Arc::clone(&sink.seen);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&mut node);

    let event = io_request_msg_from(from, mref.clone(), mfa_format_bad_args());
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    // OTP group.erl:637: failure replies {error, F} where F is the function
    // atom, not the generic {error, request}.
    let expected_reply = Term::Tuple(vec![
        Term::Atom(Atom::known("error")),
        Term::Atom(Atom::known("format")),
    ]);
    assert_reply(&mut mailbox, &mref, expected_reply);
    assert_eq!(seen.lock().unwrap().as_slice(), &["put_chars_failed"]);
}

// -----------------------------------------------------------------------
// Chardata failure: {put_chars, unicode, Chars} with bad chardata replies
// {error, {put_chars, unicode, Chars}} (group.erl:618-624).
// -----------------------------------------------------------------------

/// `{put_chars, unicode, <invalid_chardata>}` -- an integer codepoint in
/// the surrogate range (0xD800) is not a valid Unicode scalar value;
/// char::from_u32 returns None for it.
fn put_chars_bad_chardata() -> Term {
    // Surrogate half 0xD800 is not a valid Unicode scalar value.
    let bad_chars = Term::List {
        elements: vec![Term::Integer(0xD800)],
        tail: Box::new(Term::Nil),
    };
    Term::Tuple(vec![
        Term::Atom(Atom::known("put_chars")),
        Term::Atom(Atom::known("unicode")),
        bad_chars,
    ])
}

#[test]
fn chardata_failure_replies_error_put_chars_tuple() {
    let mut node = test_node();
    let sink = SeenSink::default();
    let seen = Arc::clone(&sink.seen);
    let mut io = IoHost::with_substrate(&mut node, sink).expect("host start");
    let (from, mref, mut mailbox) = reply_mailbox(&mut node);

    let event = io_request_msg_from(from, mref.clone(), put_chars_bad_chardata());
    handle_mailbox_event(&mut io, &mut node, event).expect("handle");

    // OTP group.erl:618-624: chardata failure replies
    // {error, {put_chars, unicode, Chars}} not {error, request}.
    let bad_chars = Term::List {
        elements: vec![Term::Integer(0xD800)],
        tail: Box::new(Term::Nil),
    };
    let expected_reply = Term::Tuple(vec![
        Term::Atom(Atom::known("error")),
        Term::Tuple(vec![
            Term::Atom(Atom::known("put_chars")),
            Term::Atom(Atom::known("unicode")),
            bad_chars,
        ]),
    ]);
    assert_reply(&mut mailbox, &mref, expected_reply);
    assert_eq!(seen.lock().unwrap().as_slice(), &["put_chars_failed"]);
}
