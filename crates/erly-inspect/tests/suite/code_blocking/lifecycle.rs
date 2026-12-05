use std::sync::Arc;
use std::sync::Mutex;

use dreamvm_test_support::otp_harness::mock::{
    MockAdapter, MockError, atom, atom_term, mock_peer_info, mock_rpc, proper_list,
};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_inspect::code::blocking::{
    CodeClient, CodeClientError, ModuleStatus, PurgeResult, SoftPurgeResult,
};
use erly_inspect::code::{ModuleEntry, ModuleSource};

fn make_module() -> erly_symbols::Atom {
    atom("kernel")
}

/// A valid `all_loaded` reply: single entry, preloaded.
fn all_loaded_reply() -> Term {
    let entry = Term::Tuple(vec![atom_term("kernel"), atom_term("preloaded")]);
    proper_list(vec![entry])
}

/// A valid `which` reply: `preloaded`.
fn which_reply() -> Term {
    atom_term("preloaded")
}

/// A valid `module_status` reply: `loaded`.
fn module_status_reply() -> Term {
    atom_term("loaded")
}

/// A valid `purge` reply: `false` (no process killed).
fn purge_reply() -> Term {
    atom_term("false")
}

/// A valid `soft_purge` reply: `true` (purge succeeded).
fn soft_purge_reply() -> Term {
    atom_term("true")
}

fn build_live_with_replies(
    replies: Vec<Term>,
) -> (CodeClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = CodeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}

/// Extract the call target `(M, F)` and raw args from a RegSend envelope,
/// asserting the complete `{'$gen_call', From, {call, M, F, Args, Gleader}}`
/// request framing: both tuple tags, the `rex` target, and the group-leader
/// slot (unset override means the synthesised originator pid itself).
fn extract_call_target(msg: &DistMessage) -> (String, String, Term) {
    let DistMessage::RegSend {
        from,
        to_name,
        message,
        ..
    } = msg
    else {
        panic!("expected RegSend, got {msg:?}");
    };
    assert_eq!(to_name.as_str(), "rex", "RegSend should target rex");
    let Term::Tuple(envelope) = message else {
        panic!("expected envelope tuple");
    };
    assert_eq!(envelope.len(), 3);
    assert!(
        matches!(&envelope[0], Term::Atom(a) if a.as_str() == "$gen_call"),
        "envelope tag must be $gen_call, got {:?}",
        envelope[0]
    );
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
    };
    assert_eq!(request.len(), 5, "expected {{call, M, F, Args, Gleader}}");
    assert!(
        matches!(&request[0], Term::Atom(a) if a.as_str() == "call"),
        "request tag must be `call`, got {:?}",
        request[0]
    );
    assert_eq!(
        &request[4],
        &Term::Pid(from.clone()),
        "group leader slot must carry the synthesised originator pid"
    );
    let Term::Atom(m) = &request[1] else {
        panic!("M is atom");
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F is atom");
    };
    (
        m.as_str().to_string(),
        f.as_str().to_string(),
        request[3].clone(),
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Five sequential calls record five envelopes in order with the correct
/// (module, function) pair, the selected module-atom arguments, and the
/// decoded reply values (reentrant-in-sequence invariant).
#[test]
fn sequential_calls_send_five_envelopes_in_order() {
    let m = make_module();
    let replies = vec![
        all_loaded_reply(),
        which_reply(),
        module_status_reply(),
        purge_reply(),
        soft_purge_reply(),
    ];
    let (mut live, sent) = build_live_with_replies(replies);

    let modules = live.all_loaded().expect("all_loaded");
    assert_eq!(
        modules,
        vec![ModuleEntry {
            module: atom("kernel"),
            source: ModuleSource::Preloaded,
        }],
        "all_loaded must decode its scripted reply exactly"
    );
    let which = live.which(&m).expect("which");
    assert_eq!(which, Some(ModuleSource::Preloaded), "which reply value");
    let status = live.module_status(&m).expect("module_status");
    assert_eq!(status, ModuleStatus::Loaded, "module_status reply value");
    let purge = live.purge(&m).expect("purge");
    assert_eq!(purge, PurgeResult { did_kill: false }, "purge reply value");
    let soft_purge = live.soft_purge(&m).expect("soft_purge");
    assert_eq!(
        soft_purge,
        SoftPurgeResult::Purged,
        "soft_purge reply value"
    );

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        5,
        "expected 5 envelopes, got {}",
        messages.len()
    );

    // Per envelope: the function name and the raw args. `all_loaded` takes
    // no arguments; the four module calls each select `kernel`.
    let module_arg = proper_list(vec![atom_term("kernel")]);
    let expected: [(&str, Term); 5] = [
        ("all_loaded", Term::Nil),
        ("which", module_arg.clone()),
        ("module_status", module_arg.clone()),
        ("purge", module_arg.clone()),
        ("soft_purge", module_arg),
    ];
    for (i, ((m_name, f_name, args), (expected_fn, expected_args))) in messages
        .iter()
        .map(extract_call_target)
        .zip(expected.iter())
        .enumerate()
    {
        assert_eq!(m_name, "code", "envelope {i} module should be `code`");
        assert_eq!(
            f_name, *expected_fn,
            "envelope {i} function should be `{expected_fn}`"
        );
        assert_eq!(
            &args, expected_args,
            "envelope {i} ({expected_fn}) must select {expected_args:?}"
        );
    }
}

/// Drop does not send any cleanup RPC.
#[test]
fn drop_does_not_send_any_envelope() {
    let (live, sent) = build_live_with_replies(vec![]);
    drop(live);
    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 0, "Drop must not send any envelope");
}

/// A codec error leaves the connection usable; the next call sends a fresh
/// envelope.
#[test]
fn codec_error_connection_remains_usable() {
    // First reply: something completely wrong.
    let bad = Term::SmallInteger(42);
    // Second reply: valid `all_loaded` reply.
    let good = all_loaded_reply();
    let (mut live, sent) = build_live_with_replies(vec![bad, good]);

    let first = live.all_loaded();
    assert!(
        matches!(first, Err(CodeClientError::Codec(_))),
        "first call should fail with Codec error, got {first:?}"
    );

    let second = live.all_loaded();
    let modules = second.expect("second call should succeed");
    assert_eq!(
        modules,
        vec![ModuleEntry {
            module: atom("kernel"),
            source: ModuleSource::Preloaded,
        }],
        "the recovered call must decode the scripted reply exactly"
    );

    let messages = sent.lock().unwrap();
    assert_eq!(
        messages.len(),
        2,
        "two envelopes must have been sent, got {}",
        messages.len()
    );
}

/// `MockAdapter::failing()` surfaces as `CodeClientError::Adapter`, with the
/// adapter's own error preserved as the source.
#[test]
fn send_failure_surfaces_as_adapter_variant() {
    let (adapter, _) = MockAdapter::failing();
    let mut live = CodeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let err = live.all_loaded().unwrap_err();
    let CodeClientError::Adapter(source) = &err else {
        panic!("expected Adapter error, got {err:?}");
    };
    let mock = source
        .downcast_ref::<MockError>()
        .expect("adapter source must be the mock's error");
    assert_eq!(mock.0, "send failure", "source must carry the mock failure");
}

/// `peer()` returns the peer info that was passed at construction, name and
/// creation both.
#[test]
fn peer_returns_constructed_peer_info() {
    let (live, _) = build_live_with_replies(vec![]);
    assert_eq!(live.peer(), &mock_peer_info());
}

/// `Status::Unknown` -> `CodeClientError::NodeDown` routing path, labelled
/// with the call that was in flight.
#[test]
fn channel_close_after_send_surfaces_as_nodedown() {
    let (adapter, _sent) = MockAdapter::dropping_after_send();
    let mut live = CodeClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let result = live.all_loaded();
    assert!(
        matches!(
            result,
            Err(CodeClientError::NodeDown {
                call: "code:all_loaded",
                ..
            })
        ),
        "expected NodeDown for code:all_loaded after channel closure, got {result:?}"
    );
}
