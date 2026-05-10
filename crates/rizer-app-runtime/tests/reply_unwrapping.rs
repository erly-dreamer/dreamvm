//! Reply-unwrapping tests: exercise each public method's reply variants
//! with the mock adapter.
//!
//! Verifies the `undefined` -> `None` and `{ok, Value}` -> `Some(...)` paths
//! for all five BIF families, as well as malformed reply handling.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use rizer_erldist::{DistEvent, DistMessage, PeerInfo};
use rizer_etf::Term;
use rizer_rpc::{LocalCaller, Rpc};
use rizer_symbols::{Atom, NodeName, Pid, Ref};

use rizer_app_runtime::{
    Adapter, AppRuntimeLive, AppRuntimeLiveError, ApplicationKey, ApplicationKeyValue,
    IntegerOrInfinity,
};

// ---------------------------------------------------------------------------
// RecordingAdapter (minimal copy -- shared between test files)
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct MockError;

impl fmt::Display for MockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "mock error")
    }
}

impl std::error::Error for MockError {}

fn extract_alias(msg: &DistMessage) -> Option<(Ref, Pid)> {
    let DistMessage::RegSend { from, message, .. } = msg else {
        return None;
    };
    let Term::Tuple(elems) = message else {
        return None;
    };
    let Term::Tuple(from_with_alias) = elems.get(1)? else {
        return None;
    };
    let Term::List { elements, tail } = from_with_alias.get(1)? else {
        return None;
    };
    if elements.len() != 1 {
        return None;
    }
    let Term::Reference(alias_ref) = tail.as_ref() else {
        return None;
    };
    Some((alias_ref.clone(), from.clone()))
}

struct RecordingAdapter {
    sent: Rc<RefCell<Vec<DistMessage>>>,
    pending_alias: Option<(Ref, Pid)>,
    replies: VecDeque<Term>,
}

impl RecordingAdapter {
    fn new(replies: Vec<Term>) -> Self {
        Self {
            sent: Rc::new(RefCell::new(Vec::new())),
            replies: VecDeque::from(replies),
            pending_alias: None,
        }
    }
}

impl Adapter for RecordingAdapter {
    type Error = MockError;

    fn send(&mut self, msg: DistMessage) -> Result<(), MockError> {
        self.pending_alias = extract_alias(&msg);
        self.sent.borrow_mut().push(msg);
        Ok(())
    }

    fn poll(&mut self, _timeout: Duration) -> Result<Vec<DistEvent>, MockError> {
        let Some(reply_term) = self.replies.pop_front() else {
            return Ok(vec![]);
        };
        let Some((alias, from)) = self.pending_alias.take() else {
            return Ok(vec![]);
        };
        let tag = Term::List {
            elements: vec![Term::Atom(atom("alias"))],
            tail: Box::new(Term::Reference(alias.clone())),
        };
        let message = Term::Tuple(vec![tag, reply_term]);
        Ok(vec![DistEvent::Message(DistMessage::AliasSend {
            from,
            alias,
            message,
        })])
    }
}

fn build_live(replies: Vec<Term>) -> AppRuntimeLive<RecordingAdapter> {
    let local_node = NodeName::parse("rizer@127.0.0.1").unwrap();
    let local_caller = LocalCaller {
        node: local_node,
        creation: 1,
    };
    let rpc = Rpc::new(local_caller).unwrap();
    let peer_info = PeerInfo {
        name: NodeName::parse("target@127.0.0.1").unwrap(),
        creation: 7,
    };
    let adapter = RecordingAdapter::new(replies);
    AppRuntimeLive::with_adapter(adapter, rpc, peer_info)
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

fn atom_term(s: &str) -> Term {
    Term::Atom(atom(s))
}

fn ok_reply(val: Term) -> Term {
    Term::Tuple(vec![atom_term("ok"), val])
}

fn proper_list(elems: Vec<Term>) -> Term {
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
}

fn charlist(s: &str) -> Term {
    let elements: Vec<Term> = s.chars().map(|c| Term::SmallInteger(c as u8)).collect();
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

fn make_pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 0, 0, 1)
}

// ---------------------------------------------------------------------------
// which_applications
// ---------------------------------------------------------------------------

#[test]
fn which_applications_empty_list() {
    let mut live = build_live(vec![Term::Nil]);
    let apps = live.which_applications().expect("which_applications");
    assert!(apps.is_empty());
}

#[test]
fn which_applications_multiple_entries() {
    let entries = proper_list(vec![
        Term::Tuple(vec![
            atom_term("kernel"),
            charlist("ERTS CXC 138 10"),
            charlist("9.2"),
        ]),
        Term::Tuple(vec![
            atom_term("stdlib"),
            charlist("ERTS stdlib"),
            charlist("5.2"),
        ]),
    ]);
    let mut live = build_live(vec![entries]);
    let apps = live.which_applications().expect("which_applications");
    assert_eq!(apps.len(), 2);
    assert!(apps.iter().any(|a| a.name.as_str() == "kernel"));
    assert!(apps.iter().any(|a| a.name.as_str() == "stdlib"));
}

// ---------------------------------------------------------------------------
// get_all_env
// ---------------------------------------------------------------------------

#[test]
fn get_all_env_empty_for_unloaded() {
    let mut live = build_live(vec![Term::Nil]);
    let pairs = live.get_all_env(atom("no_such_app")).expect("get_all_env");
    assert!(pairs.is_empty());
}

#[test]
fn get_all_env_non_empty_proplist() {
    let pairs = proper_list(vec![
        Term::Tuple(vec![atom_term("key1"), atom_term("val1")]),
        Term::Tuple(vec![atom_term("key2"), Term::SmallInteger(42)]),
    ]);
    let mut live = build_live(vec![pairs]);
    let result = live.get_all_env(atom("myapp")).expect("get_all_env");
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].0.as_str(), "key1");
    assert_eq!(result[1].0.as_str(), "key2");
}

// ---------------------------------------------------------------------------
// get_all_key -- undefined vs {ok, [...]}
// ---------------------------------------------------------------------------

#[test]
fn get_all_key_undefined_returns_none() {
    let mut live = build_live(vec![atom_term("undefined")]);
    let result = live.get_all_key(atom("no_such_app")).expect("get_all_key");
    assert!(result.is_none());
}

#[test]
fn get_all_key_ok_returns_some_app_keys() {
    let kv_list = proper_list(vec![
        Term::Tuple(vec![atom_term("vsn"), charlist("1.0.0")]),
        Term::Tuple(vec![
            atom_term("modules"),
            proper_list(vec![atom_term("mymod")]),
        ]),
        Term::Tuple(vec![
            atom_term("applications"),
            proper_list(vec![atom_term("kernel")]),
        ]),
        Term::Tuple(vec![atom_term("env"), Term::Nil]),
        Term::Tuple(vec![atom_term("registered"), Term::Nil]),
        Term::Tuple(vec![atom_term("included_applications"), Term::Nil]),
    ]);
    let reply = ok_reply(kv_list);
    let mut live = build_live(vec![reply]);
    let result = live.get_all_key(atom("myapp")).expect("get_all_key");
    let keys = result.expect("should be Some");
    assert_eq!(keys.vsn.as_deref(), Some("1.0.0"));
    let modules = keys.modules.expect("modules");
    assert_eq!(modules[0].as_str(), "mymod");
    assert!(keys.other.is_empty());
}

#[test]
fn get_all_key_max_p_and_max_t_typed() {
    let kv_list = proper_list(vec![
        Term::Tuple(vec![atom_term("maxP"), atom_term("infinity")]),
        Term::Tuple(vec![atom_term("maxT"), Term::Integer(3600)]),
    ]);
    let reply = ok_reply(kv_list);
    let mut live = build_live(vec![reply]);
    let result = live.get_all_key(atom("myapp")).expect("get_all_key");
    let keys = result.expect("should be Some");
    assert!(matches!(keys.max_p, Some(IntegerOrInfinity::Infinity)));
    assert!(matches!(keys.max_t, Some(IntegerOrInfinity::Integer(3600))));
}

#[test]
fn get_all_key_mod_callback_library() {
    let kv_list = proper_list(vec![Term::Tuple(vec![atom_term("mod"), Term::Nil])]);
    let reply = ok_reply(kv_list);
    let mut live = build_live(vec![reply]);
    let result = live.get_all_key(atom("stdlib")).expect("get_all_key");
    let keys = result.expect("should be Some");
    assert!(
        matches!(keys.mod_callback, Some(None)),
        "library app mod should be Some(None), got {:?}",
        keys.mod_callback
    );
}

#[test]
fn get_all_key_mod_callback_active() {
    let cb = Term::Tuple(vec![atom_term("kernel"), Term::Nil]);
    let kv_list = proper_list(vec![Term::Tuple(vec![atom_term("mod"), cb])]);
    let reply = ok_reply(kv_list);
    let mut live = build_live(vec![reply]);
    let result = live.get_all_key(atom("kernel")).expect("get_all_key");
    let keys = result.expect("should be Some");
    match &keys.mod_callback {
        Some(Some(cb)) => assert_eq!(cb.module.as_str(), "kernel"),
        other => panic!("expected Some(Some(ModCallback)), got {other:?}"),
    }
}

#[test]
fn get_all_key_start_phases_undefined() {
    let kv_list = proper_list(vec![Term::Tuple(vec![
        atom_term("start_phases"),
        atom_term("undefined"),
    ])]);
    let reply = ok_reply(kv_list);
    let mut live = build_live(vec![reply]);
    let result = live.get_all_key(atom("myapp")).expect("get_all_key");
    let keys = result.expect("should be Some");
    assert!(
        matches!(keys.start_phases, Some(None)),
        "got {:?}",
        keys.start_phases
    );
}

#[test]
fn get_all_key_start_phases_list() {
    let phase_list = proper_list(vec![Term::Tuple(vec![atom_term("init"), Term::Nil])]);
    let kv_list = proper_list(vec![Term::Tuple(vec![
        atom_term("start_phases"),
        phase_list,
    ])]);
    let reply = ok_reply(kv_list);
    let mut live = build_live(vec![reply]);
    let result = live.get_all_key(atom("myapp")).expect("get_all_key");
    let keys = result.expect("should be Some");
    match &keys.start_phases {
        Some(Some(phases)) => {
            assert_eq!(phases.len(), 1);
            assert_eq!(phases[0].phase.as_str(), "init");
        }
        other => panic!("expected Some(Some([...])), got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// get_application
// ---------------------------------------------------------------------------

#[test]
fn get_application_undefined_is_none() {
    let mut live = build_live(vec![atom_term("undefined")]);
    let result = live.get_application(make_pid()).expect("get_application");
    assert!(result.is_none());
}

#[test]
fn get_application_ok_returns_name() {
    let reply = ok_reply(atom_term("kernel"));
    let mut live = build_live(vec![reply]);
    let result = live.get_application(make_pid()).expect("get_application");
    let name = result.expect("should be Some");
    assert_eq!(name.as_str(), "kernel");
}

#[test]
fn get_application_bogus_pid_returns_none() {
    // The BIF returns `undefined` for a pid not in any application.
    // We simulate this with the undefined atom reply.
    let mut live = build_live(vec![atom_term("undefined")]);
    let bogus_pid = Pid::new(atom("nonode@nohost"), 99999, 0, 1);
    let result = live.get_application(bogus_pid).expect("get_application");
    assert!(result.is_none());
}

// ---------------------------------------------------------------------------
// get_key -- undefined vs {ok, Value}
// ---------------------------------------------------------------------------

#[test]
fn get_key_undefined_is_none() {
    let mut live = build_live(vec![atom_term("undefined")]);
    let result = live
        .get_key(atom("no_such_app"), ApplicationKey::Vsn)
        .expect("get_key");
    assert!(result.is_none());
}

#[test]
fn get_key_vsn_returns_string() {
    let reply = ok_reply(charlist("9.2.1"));
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("kernel"), ApplicationKey::Vsn)
        .expect("get_key");
    let val = result.expect("should be Some");
    assert!(
        matches!(val, ApplicationKeyValue::String(ref s) if s == "9.2.1"),
        "got {val:?}"
    );
}

#[test]
fn get_key_applications_returns_atom_list() {
    let apps = proper_list(vec![atom_term("kernel"), atom_term("stdlib")]);
    let reply = ok_reply(apps);
    let mut live = build_live(vec![reply]);
    let result = live
        .get_key(atom("myapp"), ApplicationKey::Applications)
        .expect("get_key");
    match result {
        Some(ApplicationKeyValue::AtomList(atoms)) => {
            assert!(atoms.iter().any(|a| a.as_str() == "kernel"));
        }
        other => panic!("expected AtomList, got {other:?}"),
    }
}

#[test]
fn get_key_no_such_app_and_key_returns_none() {
    let mut live = build_live(vec![atom_term("undefined")]);
    let result = live
        .get_key(atom("no_such_app"), ApplicationKey::MaxP)
        .expect("get_key");
    assert!(result.is_none());
}

// ---------------------------------------------------------------------------
// Error propagation
// ---------------------------------------------------------------------------

#[test]
fn get_all_key_malformed_returns_decode_error() {
    // Not {ok, ...} and not undefined -- something else entirely.
    let mut live = build_live(vec![Term::SmallInteger(42)]);
    let err = live.get_all_key(atom("kernel")).expect_err("should fail");
    assert!(
        matches!(err, AppRuntimeLiveError::DecodeKey { .. }),
        "expected DecodeKey, got {err:?}"
    );
}

#[test]
fn get_key_malformed_outer_returns_unexpected_reply() {
    // {badrpc, timeout} is a shape the BIF could return on error.
    let reply = Term::Tuple(vec![atom_term("badrpc"), atom_term("timeout")]);
    let mut live = build_live(vec![reply]);
    let err = live
        .get_key(atom("kernel"), ApplicationKey::Vsn)
        .expect_err("should fail");
    assert!(
        matches!(err, AppRuntimeLiveError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}
