//! `get_until` (the VM-apply trampoline) integration tests.
//!
//! `get_until` is the one device request that cannot be served in pure Rust:
//! it applies an arbitrary BEAM tokenizer MFA (`io_lib:get_until` driving e.g.
//! `erl_scan:tokens`) over each read chunk. The sans-io device yields that
//! single `catch Mod:Func(...)` step to the substrate via
//! [`NodeSubstrate::request_apply`]; the result comes back as an apply-result
//! message that resumes the loop.
//!
//! These tests drive the trampoline with a `StubSubstrate` that *records* each
//! `request_apply` yield, and a test driver that resolves each yield inline by
//! applying a Rust line-splitter standing in for the tokenizer, then feeds the
//! apply-result back through `FileHost::handle_device_event` -- the DREAM
//! transient-process trampoline in miniature, with no real VM.
//!
//! All file I/O is real (`tempfile::TempDir` as the `FileRoot`); only the
//! tokenizer apply is mocked, because that is the one step that genuinely
//! requires a VM.

use std::path::PathBuf;

use erly_etf::Term;
use erly_file_host_core::{FileHost, FileHostConfig, FileRoot, apply_result_message};
use erly_node_substrate::{GenCallEnvelope, GenCallTag, NodeSubstrate, SubstrateEvent};
use erly_node_substrate_conformance::{StubSubstrate, StubSubstrateOp};
use erly_symbols::{Atom, Pid};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
}

fn nil() -> Term {
    Term::Nil
}

fn tuple(elems: Vec<Term>) -> Term {
    Term::Tuple(elems)
}

/// Decode a charlist (or `eof`) to its codepoint sequence.
fn codepoints(term: &Term) -> Vec<u32> {
    match term {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } => {
            assert!(matches!(**tail, Term::Nil), "improper charlist");
            elements
                .iter()
                .map(|e| match e {
                    Term::SmallInteger(n) => u32::from(*n),
                    Term::Integer(n) if *n >= 0 => *n as u32,
                    other => panic!("expected codepoint, got {other:?}"),
                })
                .collect()
        }
        other => panic!("expected charlist, got {other:?}"),
    }
}

fn make_host(substrate: &mut StubSubstrate, root: PathBuf) -> FileHost<()> {
    FileHost::with_substrate(
        substrate,
        FileRoot::new(root),
        FileHostConfig { read_only: true },
    )
    .expect("host construction failed")
}

/// Open `name` with `modes` and return the spawned device pid.
fn open_device(
    host: &mut FileHost<()>,
    substrate: &mut StubSubstrate,
    owner: &Pid,
    name: &str,
    modes: Term,
) -> Pid {
    let envelope = GenCallEnvelope {
        from_pid: owner.clone(),
        tag: GenCallTag::Mref(substrate.local_ref()),
        request: tuple(vec![
            atom("open"),
            Term::Binary(name.as_bytes().to_vec()),
            modes,
        ]),
    };
    let before = substrate.ops().len();
    host.handle_event(substrate, SubstrateEvent::GenCall { envelope })
        .expect("open failed");
    let reply = substrate.ops()[before..]
        .iter()
        .find_map(|op| match op {
            StubSubstrateOp::GenCallReply { reply, .. } => Some(reply.clone()),
            _ => None,
        })
        .expect("expected an open reply");
    match &reply {
        Term::Tuple(t) if t.len() == 2 => match (&t[0], &t[1]) {
            (Term::Atom(a), Term::Pid(p)) if a.as_str() == "ok" => p.clone(),
            other => panic!("expected {{ok, Pid}}, got {other:?}"),
        },
        other => panic!("expected {{ok, Pid}}, got {other:?}"),
    }
}

/// The `{get_until, unicode, Prompt, erl_scan, tokens, [1]}` io_request -- the
/// exact shape `io:read/2` drives (io.erl:709). The user tokenizer is
/// `erl_scan:tokens`, NOT `io_lib:get_until`: the device must apply
/// `io_lib:get_until` with `{erl_scan, tokens, [1]}` as its 4th argument, never
/// `erl_scan:tokens/4` directly (which raises `function_clause` on a real VM).
fn get_until_request() -> Term {
    tuple(vec![
        atom("get_until"),
        atom("unicode"),
        nil(), // Prompt
        atom("erl_scan"),
        atom("tokens"),
        Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::Nil),
        },
    ])
}

/// The `{erl_scan, tokens, [1]}` tokenizer 3-tuple `get_until` is driven with.
fn tokenizer_tuple() -> Term {
    tuple(vec![
        atom("erl_scan"),
        atom("tokens"),
        Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::Nil),
        },
    ])
}

fn io_request(from: &Pid, reply_as: Term, request: Term) -> Term {
    tuple(vec![
        atom("io_request"),
        Term::Pid(from.clone()),
        reply_as,
        request,
    ])
}

/// Extract the `Reply` payload from an `{io_reply, ReplyAs, Reply}` Send op.
fn send_io_reply_payload(op: &StubSubstrateOp) -> Option<Term> {
    let StubSubstrateOp::Send { message, .. } = op else {
        return None;
    };
    match message {
        Term::Tuple(t) if t.len() == 3 => match &t[0] {
            Term::Atom(a) if a.as_str() == "io_reply" => Some(t[2].clone()),
            _ => None,
        },
        _ => None,
    }
}

/// Drive one `get_until` to completion: feed the io_request, then resolve every
/// emitted `request_apply` yield by applying `tokenizer` to its args and feeding
/// the apply-result back, until the host sends the final io_reply.
///
/// Returns `(reply_payload, apply_args_per_step)` -- the io_reply `Reply` and
/// the args of each apply (so a test can count applies / inspect each `Data`).
fn run_get_until(
    host: &mut FileHost<()>,
    substrate: &mut StubSubstrate,
    dev: &Pid,
    from: &Pid,
    reply_as: Term,
    tokenizer: &impl Fn(&[Term]) -> Term,
) -> (Term, Vec<Vec<Term>>) {
    let mut feed = SubstrateEvent::Message(io_request(from, reply_as, get_until_request()));
    let mut apply_args: Vec<Vec<Term>> = Vec::new();
    loop {
        let before = substrate.ops().len();
        host.handle_device_event(substrate, dev, feed)
            .expect("handle_device_event failed");
        let new_ops = substrate.ops()[before..].to_vec();

        if let Some(reply) = new_ops.iter().find_map(send_io_reply_payload) {
            return (reply, apply_args);
        }
        let (token, args) = new_ops
            .iter()
            .find_map(|op| match op {
                StubSubstrateOp::RequestApply { token, args, .. } => Some((*token, args.clone())),
                _ => None,
            })
            .expect("expected a request_apply yield or a final io_reply");
        apply_args.push(args.clone());
        let result = tokenizer(&args);
        feed = SubstrateEvent::Message(apply_result_message(token, result));
    }
}

/// A line-splitter standing in for `io_lib:get_until` driving a tokenizer: it
/// accumulates `Data` (threaded through the continuation `S`) and returns
/// `{stop, Line, Rest}` once it has a newline-terminated line, `{stop, Line,
/// []}` for a trailing line at EOF, `{stop, eof, []}` at EOF with nothing
/// buffered, or a `{cont, Acc}` continuation when it needs more input.
fn line_tokenizer(args: &[Term]) -> Term {
    assert_eq!(args.len(), 4, "apply args are [S, Data, Enc, Xtra]");
    let s = &args[0];
    let data = &args[1];

    // Recover the accumulated codepoints from the continuation state `S`.
    let mut acc: Vec<u32> = match s {
        Term::Atom(a) if a.as_str() == "start" => Vec::new(),
        Term::Tuple(t)
            if t.len() == 2 && matches!(&t[0], Term::Atom(a) if a.as_str() == "cont") =>
        {
            codepoints(&t[1])
        }
        other => panic!("unexpected continuation state: {other:?}"),
    };

    let eof = matches!(data, Term::Atom(a) if a.as_str() == "eof");
    if !eof {
        acc.extend(codepoints(data));
    }

    if let Some(pos) = acc.iter().position(|&c| c == u32::from(b'\n')) {
        let line = cps_to_charlist(&acc[..=pos]);
        let rest = cps_to_charlist(&acc[pos + 1..]);
        return tuple(vec![atom("stop"), line, rest]);
    }
    if eof {
        return if acc.is_empty() {
            tuple(vec![atom("stop"), atom("eof"), nil()])
        } else {
            tuple(vec![atom("stop"), cps_to_charlist(&acc), nil()])
        };
    }
    tuple(vec![atom("cont"), cps_to_charlist(&acc)])
}

fn cps_to_charlist(cps: &[u32]) -> Term {
    if cps.is_empty() {
        return Term::Nil;
    }
    Term::List {
        elements: cps
            .iter()
            .map(|&c| {
                if c <= u32::from(u8::MAX) {
                    Term::SmallInteger(c as u8)
                } else {
                    Term::Integer(c as i32)
                }
            })
            .collect(),
        tail: Box::new(Term::Nil),
    }
}

fn count_request_applies(substrate: &StubSubstrate) -> usize {
    substrate
        .ops()
        .iter()
        .filter(|op| matches!(op, StubSubstrateOp::RequestApply { .. }))
        .count()
}

// ---------------------------------------------------------------------------
// (0) apply-TARGET shape: the device must apply io_lib:get_until with the user
//     tokenizer bundled as the 4th arg -- NOT the tokenizer Mod:Func directly.
//     This is a real-VM regression guard (erl_scan:tokens/4 of this shape
//     raises function_clause) that the mock-resolver behavior tests cannot see.
// ---------------------------------------------------------------------------

#[test]
fn get_until_applies_io_lib_get_until_with_tokenizer_as_xtra_tuple() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("forms.txt"), b"a.\n").unwrap();
    let mut substrate = StubSubstrate::new("test@localhost");
    let mut host = make_host(&mut substrate, dir.path().to_path_buf());
    let owner = substrate.local_pid();
    let caller = substrate.local_pid();
    let dev = open_device(
        &mut host,
        &mut substrate,
        &owner,
        "forms.txt",
        Term::List {
            elements: vec![atom("read")],
            tail: Box::new(Term::Nil),
        },
    );

    // Feed io:read's exact request: {get_until, unicode, _, erl_scan, tokens, [1]}.
    let before = substrate.ops().len();
    host.handle_device_event(
        &mut substrate,
        &dev,
        SubstrateEvent::Message(io_request(&caller, atom("ra"), get_until_request())),
    )
    .expect("handle_device_event failed");

    // Inspect the apply the device handed the substrate (what a real VM runs).
    let (module, function, args) = substrate.ops()[before..]
        .iter()
        .find_map(|op| match op {
            StubSubstrateOp::RequestApply {
                module,
                function,
                args,
                ..
            } => Some((module.clone(), function.clone(), args.clone())),
            _ => None,
        })
        .expect("expected a request_apply yield");

    // The apply target is io_lib:get_until -- HARDCODED, never erl_scan:tokens.
    assert_eq!(module.as_str(), "io_lib", "apply module must be io_lib");
    assert_eq!(
        function.as_str(),
        "get_until",
        "apply function must be get_until"
    );
    // args = [Continuation, Data1, Enc, {Mod, Func, XtraArgs}].
    assert_eq!(args.len(), 4, "io_lib:get_until/4 takes four arguments");
    assert_eq!(
        args[0],
        atom("start"),
        "first apply continuation is `start`"
    );
    assert_eq!(
        args[2],
        atom("unicode"),
        "the request Enc is passed through"
    );
    // The 4th arg bundles the user tokenizer as a 3-tuple {erl_scan, tokens, [1]}
    // -- NOT the bare XtraArgs [1] the buggy verbatim emit produced.
    assert_eq!(
        args[3],
        tokenizer_tuple(),
        "the 4th arg must be the {{Mod, Func, XtraArgs}} tokenizer tuple"
    );
}

// ---------------------------------------------------------------------------
// (1) multi-line consult: each call returns one form + correct leftover Buf
// ---------------------------------------------------------------------------

#[test]
fn get_until_returns_each_line_then_eof_with_correct_leftover() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("forms.txt"), b"one.\ntwo.\nthree.\n").unwrap();
    let mut substrate = StubSubstrate::new("test@localhost");
    let mut host = make_host(&mut substrate, dir.path().to_path_buf());
    let owner = substrate.local_pid();
    let caller = substrate.local_pid();
    let dev = open_device(
        &mut host,
        &mut substrate,
        &owner,
        "forms.txt",
        Term::List {
            elements: vec![atom("read")],
            tail: Box::new(Term::Nil),
        },
    );

    // Each get_until consumes exactly one newline-terminated form and leaves
    // the rest buffered in the device for the next call.
    let (r1, _) = run_get_until(
        &mut host,
        &mut substrate,
        &dev,
        &caller,
        atom("ra"),
        &line_tokenizer,
    );
    assert_eq!(
        codepoints(&r1),
        b"one.\n".iter().map(|&b| u32::from(b)).collect::<Vec<_>>()
    );

    let (r2, _) = run_get_until(
        &mut host,
        &mut substrate,
        &dev,
        &caller,
        atom("ra"),
        &line_tokenizer,
    );
    assert_eq!(
        codepoints(&r2),
        b"two.\n".iter().map(|&b| u32::from(b)).collect::<Vec<_>>()
    );

    let (r3, _) = run_get_until(
        &mut host,
        &mut substrate,
        &dev,
        &caller,
        atom("ra"),
        &line_tokenizer,
    );
    assert_eq!(
        codepoints(&r3),
        b"three.\n"
            .iter()
            .map(|&b| u32::from(b))
            .collect::<Vec<_>>()
    );

    // EOF: nothing left -> the atom `eof`.
    let (r4, _) = run_get_until(
        &mut host,
        &mut substrate,
        &dev,
        &caller,
        atom("ra"),
        &line_tokenizer,
    );
    assert_eq!(r4, atom("eof"));
}

// ---------------------------------------------------------------------------
// (1b) a raising tokenizer -> {error, Func} + the device is torn down
// ---------------------------------------------------------------------------

#[test]
fn get_until_raise_returns_error_func_and_closes_device() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("forms.txt"), b"data\n").unwrap();
    let mut substrate = StubSubstrate::new("test@localhost");
    let mut host = make_host(&mut substrate, dir.path().to_path_buf());
    let owner = substrate.local_pid();
    let caller = substrate.local_pid();
    let dev = open_device(
        &mut host,
        &mut substrate,
        &owner,
        "forms.txt",
        Term::List {
            elements: vec![atom("read")],
            tail: Box::new(Term::Nil),
        },
    );

    // Feed the io_request: the host yields the first apply.
    let before = substrate.ops().len();
    host.handle_device_event(
        &mut substrate,
        &dev,
        SubstrateEvent::Message(io_request(&caller, atom("ra"), get_until_request())),
    )
    .expect("handle_device_event failed");
    let token = substrate.ops()[before..]
        .iter()
        .find_map(|op| match op {
            StubSubstrateOp::RequestApply { token, .. } => Some(*token),
            _ => None,
        })
        .expect("expected a request_apply yield");

    // The substrate evaluates the apply under `catch`; a raise surfaces as
    // {'EXIT', Reason}. Feed that back.
    let before = substrate.ops().len();
    host.handle_device_event(
        &mut substrate,
        &dev,
        SubstrateEvent::Message(apply_result_message(
            token,
            tuple(vec![atom("EXIT"), atom("badarg")]),
        )),
    )
    .expect("handle_device_event failed");
    let new_ops = substrate.ops()[before..].to_vec();

    // The reply is {error, tokens} -- err_func(io_lib, get_until, {_, F, _})
    // returns the *user tokenizer* Func (`tokens`), not the `get_until` wrapper
    // (file_io_server.erl:697-699).
    let reply = new_ops
        .iter()
        .find_map(send_io_reply_payload)
        .expect("expected an io_reply");
    assert_eq!(reply, tuple(vec![atom("error"), atom("tokens")]));

    // The device was torn down (close on fatal error): a Terminate was recorded
    // and the device pid is no longer live.
    assert!(
        new_ops
            .iter()
            .any(|op| matches!(op, StubSubstrateOp::Terminate { pid } if pid == &dev)),
        "expected the device to be terminated on a raising apply"
    );
    assert!(!substrate.is_live(&dev), "device pid should be freed");
}

// ---------------------------------------------------------------------------
// (2) a form straddling the 128-byte READ_SIZE_LIST boundary -> >= 2 applies
// ---------------------------------------------------------------------------

#[test]
fn get_until_form_across_chunk_boundary_needs_multiple_applies() {
    // A single 200-char form + newline: longer than READ_SIZE_LIST (128), so
    // the first chunk has no newline and the tokenizer must be applied again on
    // the next chunk.
    let mut body = vec![b'x'; 200];
    body.push(b'\n');
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("long.txt"), &body).unwrap();
    let mut substrate = StubSubstrate::new("test@localhost");
    let mut host = make_host(&mut substrate, dir.path().to_path_buf());
    let owner = substrate.local_pid();
    let caller = substrate.local_pid();
    let dev = open_device(
        &mut host,
        &mut substrate,
        &owner,
        "long.txt",
        Term::List {
            elements: vec![atom("read")],
            tail: Box::new(Term::Nil),
        },
    );

    let (reply, applies) = run_get_until(
        &mut host,
        &mut substrate,
        &dev,
        &caller,
        atom("ra"),
        &line_tokenizer,
    );

    // The reassembled form is the full 200 x's + newline.
    let expected: Vec<u32> = body.iter().map(|&b| u32::from(b)).collect();
    assert_eq!(codepoints(&reply), expected);
    // It took at least two applies (chunk 1 had no newline, chunk 2 completed
    // the form).
    assert!(
        applies.len() >= 2,
        "expected >= 2 applies for a boundary-straddling form, got {}",
        applies.len()
    );
    assert_eq!(count_request_applies(&substrate), applies.len());
}

// ---------------------------------------------------------------------------
// (3) a UTF-8 multibyte sequence split across the chunk boundary preserves
//     new_buff across applies
// ---------------------------------------------------------------------------

#[test]
fn get_until_utf8_sequence_split_across_boundary_preserves_new_buff() {
    // 127 ASCII bytes, then 'e-acute' (0xC3 0xA9, codepoint 233), then '\n'.
    // The 0xC3 leader lands at byte 127 (the last byte of the first 128-byte
    // chunk); its 0xA9 continuation is in the next chunk. The device must carry
    // the 0xC3 across as `new_buff` and recombine it -- otherwise each half
    // decodes to a replacement char and codepoint 233 never appears.
    let mut body = vec![b'a'; 127];
    body.extend_from_slice(&[0xC3, 0xA9]); // 'é'
    body.push(b'\n');
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("utf8.txt"), &body).unwrap();
    let mut substrate = StubSubstrate::new("test@localhost");
    let mut host = make_host(&mut substrate, dir.path().to_path_buf());
    let owner = substrate.local_pid();
    let caller = substrate.local_pid();
    // Open in utf8 so the on-disk encoding is unicode (InEnc = utf8).
    let dev = open_device(
        &mut host,
        &mut substrate,
        &owner,
        "utf8.txt",
        Term::List {
            elements: vec![
                atom("read"),
                Term::Tuple(vec![atom("encoding"), atom("utf8")]),
            ],
            tail: Box::new(Term::Nil),
        },
    );

    let (reply, applies) = run_get_until(
        &mut host,
        &mut substrate,
        &dev,
        &caller,
        atom("ra"),
        &line_tokenizer,
    );

    // Two applies: the split forced a second chunk read.
    assert!(
        applies.len() >= 2,
        "expected >= 2 applies for a boundary-split multibyte char, got {}",
        applies.len()
    );

    // The 'é' (codepoint 233) is delivered whole -- never as two replacement
    // chars -- proving new_buff carried the 0xC3 across the boundary. The full
    // decoded form is 127 'a' + 233 + '\n'.
    let mut expected: Vec<u32> = vec![u32::from(b'a'); 127];
    expected.push(233);
    expected.push(u32::from(b'\n'));
    assert_eq!(codepoints(&reply), expected);

    // The first apply's Data ended at the 127 a's (the incomplete 0xC3 was held
    // back), and codepoint 233 appears only in the second apply's Data -- the
    // direct observable that new_buff carried the leader across.
    let first_data = codepoints(&applies[0][1]);
    assert_eq!(first_data, vec![u32::from(b'a'); 127], "first chunk Data1");
    assert!(
        !first_data.contains(&233),
        "the split 'é' must not appear yet"
    );
    let second_data = codepoints(&applies[1][1]);
    assert!(
        second_data.contains(&233),
        "the recombined 'é' (233) must appear in the second apply's Data"
    );
}
