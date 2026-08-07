//! Integration tests for the `file_io_server` streaming device.
//!
//! These exercise the `{open, Name, ModeList}` device path end to end against a
//! real `tempfile`-backed root, through the node-agnostic `StubSubstrate`:
//!
//! 1. `{open, ...}` spawns a device pid and replies `{ok, DevicePid}`.
//! 2. The device serves the `io_request` protocol (`get_line` / `get_chars` /
//!    `put_chars` / `setopts`) and the `file_request` protocol (`close`).
//! 3. `close` (and the owner going down) tears the device down.
//! 4. The mode-list error outcomes (`einval` for a non-list mode, `badarg` for
//!    a bad encoding, `enoent` for a missing path) are faithful to OTP.
//!
//! The device replies are delivered to the request's `From` via
//! `substrate.send`, so the assertions read the recorded `StubSubstrateOp::Send`
//! payloads rather than `reply_gen_call`. This mirrors OTP, where the device is
//! a distinct process that `!`s its `{io_reply, ...}` back to the caller.
//!
//! Reference: `kernel/src/file_io_server.erl` (the device gen_server),
//! `kernel/src/file_server.erl:100-105` (the `{open, ...}` clause), OTP 29.0.5.

use std::path::PathBuf;

use erly_etf::Term;
use erly_file_host_core::{FileHost, FileHostConfig, FileRoot};
use erly_node_substrate::{
    GenCallEnvelope, GenCallTag, MonitorDownTarget, NodeSubstrate, SpawnOptions, SubstrateEvent,
};
use erly_node_substrate_conformance::{StubSubstrate, StubSubstrateOp};
use erly_symbols::{Atom, Pid};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_substrate() -> StubSubstrate {
    StubSubstrate::new("test@localhost")
}

fn make_host(substrate: &mut StubSubstrate, root: PathBuf, read_only: bool) -> FileHost<()> {
    let file_root = FileRoot::new(root);
    let config = FileHostConfig { read_only };
    FileHost::with_substrate(substrate, file_root, config).expect("host construction failed")
}

fn atom(s: &'static [u8]) -> Term {
    Term::Atom(Atom::from_utf8(s).unwrap())
}

fn path_binary(s: &str) -> Term {
    Term::Binary(s.as_bytes().to_vec())
}

/// Build a proper list term.
fn list(elems: Vec<Term>) -> Term {
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
}

/// Feed a gen_call envelope (caller = `owner`) and return the recorded reply.
fn open_request(
    host: &mut FileHost<()>,
    substrate: &mut StubSubstrate,
    owner: &Pid,
    name: &str,
    modes: Term,
) -> Term {
    let tag = GenCallTag::Mref(substrate.local_ref());
    let envelope = GenCallEnvelope {
        from_pid: owner.clone(),
        tag,
        request: Term::Tuple(vec![atom(b"open"), path_binary(name), modes]),
    };
    let ops_before = substrate.ops().len();
    host.handle_event(substrate, SubstrateEvent::GenCall { envelope })
        .expect("handle_event failed");
    substrate.ops()[ops_before..]
        .iter()
        .find_map(|op| match op {
            StubSubstrateOp::GenCallReply { reply, .. } => Some(reply.clone()),
            _ => None,
        })
        .expect("expected a GenCallReply for the open")
}

/// Extract the device pid from a `{ok, DevicePid}` open reply.
fn device_pid(reply: &Term) -> Pid {
    match reply {
        Term::Tuple(t) if t.len() == 2 => match (&t[0], &t[1]) {
            (Term::Atom(a), Term::Pid(p)) if a.as_str() == "ok" => p.clone(),
            other => panic!("expected {{ok, Pid}}, got {other:?}"),
        },
        other => panic!("expected {{ok, Pid}} tuple, got {other:?}"),
    }
}

/// Build an `{io_request, From, ReplyAs, Request}` mailbox message.
fn io_request(from: &Pid, reply_as: Term, request: Term) -> Term {
    Term::Tuple(vec![
        atom(b"io_request"),
        Term::Pid(from.clone()),
        reply_as,
        request,
    ])
}

/// Build a `{file_request, From, ReplyAs, Request}` mailbox message.
fn file_request(from: &Pid, reply_as: Term, request: Term) -> Term {
    Term::Tuple(vec![
        atom(b"file_request"),
        Term::Pid(from.clone()),
        reply_as,
        request,
    ])
}

/// Feed a device-pid mailbox message and return the recorded `{_reply, ...}`
/// payload sent back to the caller (the most recent `Send`).
fn device_message_reply(
    host: &mut FileHost<()>,
    substrate: &mut StubSubstrate,
    dev: &Pid,
    message: Term,
) -> Term {
    let ops_before = substrate.ops().len();
    host.handle_device_event(substrate, dev, SubstrateEvent::Message(message))
        .expect("handle_device_event failed");
    substrate.ops()[ops_before..]
        .iter()
        .find_map(|op| match op {
            StubSubstrateOp::Send { message, .. } => Some(message.clone()),
            _ => None,
        })
        .expect("expected a Send carrying the device reply")
}

/// Unwrap an `{io_reply, ReplyAs, Reply}` term to its `Reply` payload.
fn io_reply_payload(term: &Term) -> Term {
    match term {
        Term::Tuple(t) if t.len() == 3 => match &t[0] {
            Term::Atom(a) if a.as_str() == "io_reply" => t[2].clone(),
            other => panic!("expected io_reply tag, got {other:?}"),
        },
        other => panic!("expected io_reply tuple, got {other:?}"),
    }
}

/// Unwrap a `{file_reply, ReplyAs, Reply}` term to its `Reply` payload.
fn file_reply_payload(term: &Term) -> Term {
    match term {
        Term::Tuple(t) if t.len() == 3 => match &t[0] {
            Term::Atom(a) if a.as_str() == "file_reply" => t[2].clone(),
            other => panic!("expected file_reply tag, got {other:?}"),
        },
        other => panic!("expected file_reply tuple, got {other:?}"),
    }
}

/// Render a charlist term to a String (the `list`-mode read shape).
fn charlist_to_string(term: &Term) -> String {
    match term {
        Term::Nil => String::new(),
        Term::List { elements, tail } => {
            assert!(matches!(**tail, Term::Nil), "expected a proper charlist");
            elements
                .iter()
                .map(|e| match e {
                    Term::SmallInteger(n) => char::from(*n),
                    Term::Integer(n) => char::from_u32(*n as u32).expect("valid codepoint"),
                    other => panic!("expected an integer codepoint, got {other:?}"),
                })
                .collect()
        }
        other => panic!("expected a charlist, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Open -> device pid
// ---------------------------------------------------------------------------

#[test]
fn open_read_returns_device_pid_and_spawns_it() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("hello.txt"), b"line one\nline two\n").unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let owner = substrate.local_pid();
    let reply = open_request(
        &mut host,
        &mut substrate,
        &owner,
        "hello.txt",
        list(vec![atom(b"read")]),
    );
    let dev = device_pid(&reply);
    // The device pid is a freshly-spawned, live local process.
    assert!(
        substrate.is_live(&dev),
        "device pid must be live after open"
    );
}

#[test]
fn open_nonexistent_for_read_returns_enoent_and_no_device() {
    let dir = TempDir::new().unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let owner = substrate.local_pid();
    let live_before = substrate.live_count();
    let reply = open_request(
        &mut host,
        &mut substrate,
        &owner,
        "missing.txt",
        list(vec![atom(b"read")]),
    );
    assert_eq!(
        reply,
        Term::Tuple(vec![atom(b"error"), atom(b"enoent")]),
        "missing read target -> {{error, enoent}}"
    );
    // No device process leaked on the error path.
    assert_eq!(substrate.live_count(), live_before);
}

#[test]
fn open_non_list_mode_returns_einval() {
    // file_server.erl:104 -- {open, _Name, _Mode} (non-list) -> {error, einval}.
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let owner = substrate.local_pid();
    let reply = open_request(
        &mut host,
        &mut substrate,
        &owner,
        "f.txt",
        atom(b"read"), // a bare atom, not a list
    );
    assert_eq!(reply, Term::Tuple(vec![atom(b"error"), atom(b"einval")]));
}

#[test]
fn open_bad_encoding_returns_badarg() {
    // file_io_server.erl valid_enc(_) -> {error, badarg}.
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let owner = substrate.local_pid();
    let modes = list(vec![
        atom(b"read"),
        Term::Tuple(vec![atom(b"encoding"), atom(b"bogus_enc")]),
    ]);
    let reply = open_request(&mut host, &mut substrate, &owner, "f.txt", modes);
    assert_eq!(reply, Term::Tuple(vec![atom(b"error"), atom(b"badarg")]));
}

// ---------------------------------------------------------------------------
// get_line / get_chars (the path_consult / host_file read path)
// ---------------------------------------------------------------------------

#[test]
fn get_line_reads_lines_then_eof() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("hosts"), b"alpha\nbeta\n").unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let owner = substrate.local_pid();
    let reply = open_request(
        &mut host,
        &mut substrate,
        &owner,
        "hosts",
        list(vec![atom(b"read")]),
    );
    let dev = device_pid(&reply);

    // {get_line, OutEnc, Prompt} -- R13+ shape.
    let get_line = || Term::Tuple(vec![atom(b"get_line"), atom(b"latin1"), Term::Nil]);

    let r1 = io_reply_payload(&device_message_reply(
        &mut host,
        &mut substrate,
        &dev,
        io_request(&owner, atom(b"tag1"), get_line()),
    ));
    assert_eq!(charlist_to_string(&r1), "alpha\n");

    let r2 = io_reply_payload(&device_message_reply(
        &mut host,
        &mut substrate,
        &dev,
        io_request(&owner, atom(b"tag2"), get_line()),
    ));
    assert_eq!(charlist_to_string(&r2), "beta\n");

    // EOF: the atom `eof`.
    let r3 = io_reply_payload(&device_message_reply(
        &mut host,
        &mut substrate,
        &dev,
        io_request(&owner, atom(b"tag3"), get_line()),
    ));
    assert_eq!(r3, atom(b"eof"));
}

#[test]
fn get_line_final_unterminated_line_then_eof() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("f"), b"only\nno_newline").unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let owner = substrate.local_pid();
    let dev = device_pid(&open_request(
        &mut host,
        &mut substrate,
        &owner,
        "f",
        list(vec![atom(b"read")]),
    ));
    let gl = || Term::Tuple(vec![atom(b"get_line"), atom(b"latin1"), Term::Nil]);

    let r1 = io_reply_payload(&device_message_reply(
        &mut host,
        &mut substrate,
        &dev,
        io_request(&owner, atom(b"a"), gl()),
    ));
    assert_eq!(charlist_to_string(&r1), "only\n");
    // The trailing line has no newline; it is still returned before EOF.
    let r2 = io_reply_payload(&device_message_reply(
        &mut host,
        &mut substrate,
        &dev,
        io_request(&owner, atom(b"b"), gl()),
    ));
    assert_eq!(charlist_to_string(&r2), "no_newline");
    let r3 = io_reply_payload(&device_message_reply(
        &mut host,
        &mut substrate,
        &dev,
        io_request(&owner, atom(b"c"), gl()),
    ));
    assert_eq!(r3, atom(b"eof"));
}

#[test]
fn get_chars_reads_n_chars() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("f"), b"abcdef").unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let owner = substrate.local_pid();
    let dev = device_pid(&open_request(
        &mut host,
        &mut substrate,
        &owner,
        "f",
        list(vec![atom(b"read")]),
    ));

    // {get_chars, OutEnc, Prompt, N}
    let get_chars = |n: u8| {
        Term::Tuple(vec![
            atom(b"get_chars"),
            atom(b"latin1"),
            Term::Nil,
            Term::SmallInteger(n),
        ])
    };

    let r1 = io_reply_payload(&device_message_reply(
        &mut host,
        &mut substrate,
        &dev,
        io_request(&owner, atom(b"t1"), get_chars(3)),
    ));
    assert_eq!(charlist_to_string(&r1), "abc");

    let r2 = io_reply_payload(&device_message_reply(
        &mut host,
        &mut substrate,
        &dev,
        io_request(&owner, atom(b"t2"), get_chars(10)),
    ));
    // Fewer than N left -> the remainder, then EOF on the next read.
    assert_eq!(charlist_to_string(&r2), "def");
}

#[test]
fn binary_mode_get_line_returns_binary() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("f"), b"binline\n").unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let owner = substrate.local_pid();
    let dev = device_pid(&open_request(
        &mut host,
        &mut substrate,
        &owner,
        "f",
        list(vec![atom(b"read"), atom(b"binary")]),
    ));
    let r = io_reply_payload(&device_message_reply(
        &mut host,
        &mut substrate,
        &dev,
        io_request(
            &owner,
            atom(b"t"),
            Term::Tuple(vec![atom(b"get_line"), atom(b"latin1"), Term::Nil]),
        ),
    ));
    assert_eq!(r, Term::Binary(b"binline\n".to_vec()));
}

// ---------------------------------------------------------------------------
// put_chars (write path)
// ---------------------------------------------------------------------------

#[test]
fn put_chars_writes_to_file() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("out.txt");
    let mut substrate = make_substrate();
    // Write surface requires read_only = false.
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), false);

    let owner = substrate.local_pid();
    let dev = device_pid(&open_request(
        &mut host,
        &mut substrate,
        &owner,
        "out.txt",
        list(vec![atom(b"write")]),
    ));

    // {put_chars, Enc, Chars} with Chars a charlist.
    let put = Term::Tuple(vec![
        atom(b"put_chars"),
        atom(b"latin1"),
        list(vec![
            Term::SmallInteger(b'h'),
            Term::SmallInteger(b'i'),
            Term::SmallInteger(b'!'),
        ]),
    ]);
    let r = io_reply_payload(&device_message_reply(
        &mut host,
        &mut substrate,
        &dev,
        io_request(&owner, atom(b"t"), put),
    ));
    assert_eq!(r, atom(b"ok"));

    // Close flushes / drops the handle; then the bytes are on disk.
    device_message_reply(
        &mut host,
        &mut substrate,
        &dev,
        file_request(&owner, atom(b"c"), atom(b"close")),
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"hi!");
}

#[test]
fn put_chars_on_read_only_open_returns_ebadf() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("f"), b"data").unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let owner = substrate.local_pid();
    let dev = device_pid(&open_request(
        &mut host,
        &mut substrate,
        &owner,
        "f",
        list(vec![atom(b"read")]),
    ));
    let put = Term::Tuple(vec![
        atom(b"put_chars"),
        atom(b"latin1"),
        list(vec![Term::SmallInteger(b'x')]),
    ]);
    let r = io_reply_payload(&device_message_reply(
        &mut host,
        &mut substrate,
        &dev,
        io_request(&owner, atom(b"t"), put),
    ));
    assert_eq!(r, Term::Tuple(vec![atom(b"error"), atom(b"ebadf")]));
}

// ---------------------------------------------------------------------------
// close + owner DOWN teardown
// ---------------------------------------------------------------------------

#[test]
fn close_replies_ok_and_tears_device_down() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("f"), b"x").unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let owner = substrate.local_pid();
    let dev = device_pid(&open_request(
        &mut host,
        &mut substrate,
        &owner,
        "f",
        list(vec![atom(b"read")]),
    ));
    assert!(substrate.is_live(&dev));

    let r = file_reply_payload(&device_message_reply(
        &mut host,
        &mut substrate,
        &dev,
        file_request(&owner, atom(b"c"), atom(b"close")),
    ));
    assert_eq!(r, atom(b"ok"));
    // close stops the device: its process slot is freed.
    assert!(
        !substrate.is_live(&dev),
        "device must be terminated after close"
    );
}

#[test]
fn owner_down_tears_device_down() {
    // file_io_server.erl:216 -- the owner DOWN clause stops the device.
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("f"), b"x").unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    // A *live* owner: the host monitors it at open time, and a monitor on a
    // pid the substrate has no trace of answers with an immediate `noproc`
    // and records nothing (OTP `bif.c`'s `monitor` BIF, `local_process:`
    // label), so a bare `local_pid()` owner would leave nothing to assert on.
    let (owner, ()) = substrate
        .spawn_local(SpawnOptions::default())
        .expect("spawn owner");
    let dev = device_pid(&open_request(
        &mut host,
        &mut substrate,
        &owner,
        "f",
        list(vec![atom(b"read")]),
    ));
    assert!(substrate.is_live(&dev));

    // The host monitored the owner from the device pid; the stub records the
    // latest ref keyed by the monitored target (owner).
    let mref = substrate
        .monitor_ref(&owner)
        .expect("host should have monitored the owner");
    assert_eq!(
        substrate.monitor_watcher(&mref),
        Some(dev.clone()),
        "file_io_server takes the owner monitor inside the spawned device \
         process (`M = erlang:monitor(process, Owner)`, file_io_server.erl:84), \
         so the DOWN lands in the device's own mailbox"
    );
    host.handle_device_event(
        &mut substrate,
        &dev,
        SubstrateEvent::MonitorDown {
            ref_: mref,
            target: MonitorDownTarget::Pid(owner.clone()),
            reason: atom(b"noproc"),
        },
    )
    .expect("handle_device_event failed");
    assert!(
        !substrate.is_live(&dev),
        "device must be terminated when its owner goes down"
    );
}

#[test]
fn unknown_device_message_is_ignored() {
    // A non-request envelope to a live device is a no-op (server_loop catch-all).
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("f"), b"x").unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let owner = substrate.local_pid();
    let dev = device_pid(&open_request(
        &mut host,
        &mut substrate,
        &owner,
        "f",
        list(vec![atom(b"read")]),
    ));
    let ops_before = substrate.ops().len();
    host.handle_device_event(
        &mut substrate,
        &dev,
        SubstrateEvent::Message(atom(b"garbage")),
    )
    .expect("handle_device_event failed");
    // No Send, no Terminate -- nothing happened.
    assert_eq!(substrate.ops().len(), ops_before);
    assert!(substrate.is_live(&dev));
}
