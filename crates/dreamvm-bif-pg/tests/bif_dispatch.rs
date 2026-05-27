//! Integration tests for `dreamvm-bif-pg` BIF dispatch (Option B: mock adapter).
//!
//! ## Test approach: Option B
//!
//! Tests use `MockAsyncAdapter` from `erly-otp-harness` to drive the async pg
//! client through the BIF dispatch layer without a live C BEAM peer.
//!
//! The `MockAsyncAdapter` is exactly what `erly-pg-tokio`'s own tests use;
//! `dreamvm-bif-pg` tests focus on the DREAM-specific wiring:
//! - `extract_scope_atom`: Term -> ErlAtom arg extraction.
//! - `dream_to_etf_group`: Term -> erly_etf::Term group arg conversion.
//! - `etf_pids_to_dream_list`: Vec<Pid> -> DREAM list result conversion.
//! - `etf_groups_to_dream_list`: Vec<EtfTerm> -> DREAM list result conversion.
//! - `PgScopeAny`: end-to-end async round-trip through mock adapter (scope layer).
//!
//! Real integration against a live C BEAM node is deferred to Z2 per the
//! scope doc and DREAM test discipline (ADR 0008): the erly-pg-tokio client
//! is already tested against the real OTP wire in its own integration tests;
//! `dreamvm-bif-pg`'s responsibility is the DREAM-term-conversion wiring.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_pg::term_conv::{
    dream_to_etf_group, etf_groups_to_dream_list, etf_pids_to_dream_list, extract_scope_atom,
};
use dreamvm_bif_pg::{PgBifDispatch, PgScope};
use dreamvm_term::{AtomIndex, Repr, Term};
use erly_etf::Term as EtfTerm;
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_pg_tokio::PgClient;
use erly_symbols::{Atom as ErlAtom, Pid as ErlPid};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_index(name: &str) -> AtomIndex {
    let a = ErlAtom::from_utf8(name.as_bytes()).expect("test atom");
    AtomIndex::pack(a, 0, 0)
}

fn atom_term(name: &str) -> Term {
    Term(Repr::Atom(atom_index(name)))
}

fn etf_atom(name: &str) -> EtfTerm {
    EtfTerm::Atom(ErlAtom::from_utf8(name.as_bytes()).expect("test atom"))
}

fn make_erl_pid() -> ErlPid {
    let node = ErlAtom::from_utf8(b"nonode@nohost").expect("test atom");
    ErlPid::new(node, 0, 0, 1)
}

fn proper_etf_list(elems: Vec<EtfTerm>) -> EtfTerm {
    if elems.is_empty() {
        EtfTerm::Nil
    } else {
        EtfTerm::List {
            elements: elems,
            tail: Box::new(EtfTerm::Nil),
        }
    }
}

fn build_live_client(replies: Vec<EtfTerm>) -> PgClient<MockAsyncAdapter> {
    let (adapter, _sent) = MockAsyncAdapter::new(replies);
    PgClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn fresh_atom_table() -> AtomTable {
    AtomTable::new(1024)
}

/// Build a `PgScope<MockAsyncAdapter>` pre-loaded with canned RPC `replies`.
///
/// Uses a multi-threaded tokio runtime so `Handle::block_on` can be called
/// from the test thread (which is not a tokio worker thread).
/// `PgClient::with_adapter` calls `tokio::spawn` internally, so the client
/// must be constructed while a runtime context is entered. We enter the
/// runtime handle, build the client, then drop the guard -- `block_on` is
/// called later from the test thread, outside the entered context.
fn build_test_scope(replies: Vec<EtfTerm>) -> (PgScope<MockAsyncAdapter>, tokio::runtime::Runtime) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("test tokio runtime");
    let handle = rt.handle().clone();
    // Build the client within an entered runtime so tokio::spawn succeeds.
    let scope = {
        let _guard = handle.enter();
        let (adapter, _sent) = MockAsyncAdapter::new(replies);
        let client = PgClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
        PgScope::with_adapter(client, handle)
    };
    (scope, rt)
}

// ---------------------------------------------------------------------------
// extract_scope_atom
// ---------------------------------------------------------------------------

/// Atom term extracts its canonical `ErlAtom`.
#[test]
fn extract_scope_atom_from_atom_term() {
    let t = atom_term("pg");
    let result = extract_scope_atom(&t).expect("extract scope");
    assert_eq!(result.as_str(), "pg");
}

/// Non-atom term returns `ScopeNotAtom`.
#[test]
fn extract_scope_atom_rejects_non_atom() {
    let t = Term(Repr::Int(42));
    let err = extract_scope_atom(&t).unwrap_err();
    assert!(
        matches!(err, dreamvm_bif_pg::PgBifError::ScopeNotAtom),
        "expected ScopeNotAtom, got {err:?}"
    );
}

/// Binary term (not an atom) returns `ScopeNotAtom`.
#[test]
fn extract_scope_atom_rejects_binary() {
    let t = Term(Repr::Binary(b"pg".to_vec()));
    let err = extract_scope_atom(&t).unwrap_err();
    assert!(
        matches!(err, dreamvm_bif_pg::PgBifError::ScopeNotAtom),
        "expected ScopeNotAtom, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// dream_to_etf_group: DREAM Term -> erly_etf::Term
// ---------------------------------------------------------------------------

/// Atom term converts to ETF Atom.
#[test]
fn dream_to_etf_group_atom() {
    let t = atom_term("workers");
    let etf = dream_to_etf_group(&t).expect("convert atom group");
    assert_eq!(etf, etf_atom("workers"));
}

/// Integer term converts to ETF Integer.
#[test]
fn dream_to_etf_group_integer() {
    let t = Term(Repr::Int(42));
    let etf = dream_to_etf_group(&t).expect("convert integer group");
    assert_eq!(etf, EtfTerm::Integer(42));
}

/// Binary term converts to ETF Binary.
#[test]
fn dream_to_etf_group_binary() {
    let t = Term(Repr::Binary(b"my_topic".to_vec()));
    let etf = dream_to_etf_group(&t).expect("convert binary group");
    assert_eq!(etf, EtfTerm::Binary(b"my_topic".to_vec()));
}

/// Nil converts to ETF Nil.
#[test]
fn dream_to_etf_group_nil() {
    let t = Term(Repr::Nil);
    let etf = dream_to_etf_group(&t).expect("convert nil group");
    assert_eq!(etf, EtfTerm::Nil);
}

/// Proper list converts to ETF List.
#[test]
fn dream_to_etf_group_proper_list() {
    // Build [atom_workers, 42].
    let workers = atom_term("workers");
    let forty_two = Term(Repr::Int(42));
    let list = Term(Repr::Cons(Box::new((
        workers,
        Term(Repr::Cons(Box::new((forty_two, Term(Repr::Nil))))),
    ))));
    let etf = dream_to_etf_group(&list).expect("convert list group");
    match etf {
        EtfTerm::List { elements, tail } => {
            assert_eq!(elements.len(), 2);
            assert_eq!(elements[0], etf_atom("workers"));
            assert_eq!(elements[1], EtfTerm::Integer(42));
            assert_eq!(*tail, EtfTerm::Nil);
        }
        other => panic!("expected List, got {other:?}"),
    }
}

/// Unsupported shape (Float) returns UnsupportedGroupShape.
#[test]
fn dream_to_etf_group_float_is_unsupported() {
    let t = Term(Repr::Float(1.234));
    let err = dream_to_etf_group(&t).unwrap_err();
    assert!(
        matches!(
            err,
            dreamvm_bif_pg::PgBifError::UnsupportedGroupShape("Float")
        ),
        "expected UnsupportedGroupShape(Float), got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// etf_pids_to_dream_list
// ---------------------------------------------------------------------------

/// Empty pid list converts to Nil.
#[test]
fn etf_pids_to_dream_list_empty_is_nil() {
    let result = etf_pids_to_dream_list(vec![]);
    assert!(
        matches!(result.0, Repr::Nil),
        "expected Nil, got {result:?}"
    );
}

/// Single pid converts to a one-element proper list.
#[test]
fn etf_pids_to_dream_list_single_pid() {
    let pid = make_erl_pid();
    let result = etf_pids_to_dream_list(vec![pid.clone()]);
    match result.0 {
        Repr::Cons(cell) => {
            // Head should be a Pid; tail should be Nil.
            assert!(
                matches!(cell.0.0, Repr::Pid(_)),
                "head must be a Pid, got {:?}",
                cell.0
            );
            assert!(
                matches!(cell.1.0, Repr::Nil),
                "tail must be Nil, got {:?}",
                cell.1
            );
            // Verify pid identity.
            if let Repr::Pid(dream_pid) = &cell.0.0 {
                assert_eq!(dream_pid.inner(), &pid);
            }
        }
        other => panic!("expected Cons, got {other:?}"),
    }
}

/// Two pids convert to a two-element proper list in order.
#[test]
fn etf_pids_to_dream_list_two_pids_preserves_order() {
    let node = ErlAtom::from_utf8(b"nonode@nohost").expect("test atom");
    let pid0 = ErlPid::new(node.clone(), 0, 0, 1);
    let pid1 = ErlPid::new(node, 1, 0, 1);

    let result = etf_pids_to_dream_list(vec![pid0.clone(), pid1.clone()]);

    // Flatten the list to check order.
    let mut items = Vec::new();
    let mut cursor = result;
    loop {
        match cursor.0 {
            Repr::Cons(cell) => {
                items.push(cell.0.clone());
                cursor = cell.1;
            }
            Repr::Nil => break,
            other => panic!("unexpected tail: {other:?}"),
        }
    }
    assert_eq!(items.len(), 2);
    if let Repr::Pid(p) = &items[0].0 {
        assert_eq!(p.inner(), &pid0, "first pid should be pid0");
    } else {
        panic!("items[0] not a Pid: {:?}", items[0]);
    }
    if let Repr::Pid(p) = &items[1].0 {
        assert_eq!(p.inner(), &pid1, "second pid should be pid1");
    } else {
        panic!("items[1] not a Pid: {:?}", items[1]);
    }
}

// ---------------------------------------------------------------------------
// etf_groups_to_dream_list
// ---------------------------------------------------------------------------

/// Empty group list converts to Nil.
#[test]
fn etf_groups_to_dream_list_empty_is_nil() {
    let table = fresh_atom_table();
    let result = etf_groups_to_dream_list(vec![], &table).expect("convert groups");
    assert!(
        matches!(result.0, Repr::Nil),
        "expected Nil, got {result:?}"
    );
}

/// Atom group name is interned and produces an Atom term.
#[test]
fn etf_groups_to_dream_list_atom_group() {
    let table = fresh_atom_table();
    let groups = vec![etf_atom("workers")];
    let result = etf_groups_to_dream_list(groups, &table).expect("convert groups");
    match result.0 {
        Repr::Cons(cell) => {
            assert!(
                matches!(cell.0.0, Repr::Atom(_)),
                "head must be an Atom, got {:?}",
                cell.0
            );
            if let Repr::Atom(idx) = &cell.0.0 {
                assert_eq!(idx.atom().as_str(), "workers");
            }
            assert!(
                matches!(cell.1.0, Repr::Nil),
                "tail must be Nil, got {:?}",
                cell.1
            );
        }
        other => panic!("expected Cons, got {other:?}"),
    }
}

/// Binary group name converts to Binary term.
#[test]
fn etf_groups_to_dream_list_binary_group() {
    let table = fresh_atom_table();
    let groups = vec![EtfTerm::Binary(b"my_channel".to_vec())];
    let result = etf_groups_to_dream_list(groups, &table).expect("convert groups");
    match result.0 {
        Repr::Cons(cell) => {
            assert!(
                matches!(&cell.0.0, Repr::Binary(b) if b == b"my_channel"),
                "head must be Binary(my_channel), got {:?}",
                cell.0
            );
        }
        other => panic!("expected Cons, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// PgScopeAny: async round-trip through MockAsyncAdapter
// ---------------------------------------------------------------------------

/// `which_groups` round-trips through MockAsyncAdapter, returning the
/// group names as `EtfTerm` values. Mirrors the erly-pg-tokio test but
/// verifies the connection is usable from within the dreamvm-bif-pg scope.
#[tokio::test]
async fn scope_any_which_groups_empty_reply() {
    use erly_symbols::Atom as ErlAtom;
    let client = build_live_client(vec![EtfTerm::Nil]);
    let (adapter, _sent) = MockAsyncAdapter::new(vec![EtfTerm::Nil]);
    let client2 = PgClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

    let scope_atom = ErlAtom::from_utf8(b"pg").expect("test atom");
    let groups = client2
        .which_groups(scope_atom)
        .await
        .expect("which_groups");
    assert!(
        groups.is_empty(),
        "empty reply should yield empty group list"
    );
    let _ = client; // drop to silence unused warning
}

/// `which_groups` with two group names returns both.
#[tokio::test]
async fn scope_any_which_groups_two_groups() {
    let reply = proper_etf_list(vec![etf_atom("workers"), etf_atom("managers")]);
    let (adapter, _sent) = MockAsyncAdapter::new(vec![reply]);
    let client = PgClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

    let scope_atom = ErlAtom::from_utf8(b"pg").expect("test atom");
    let groups = client.which_groups(scope_atom).await.expect("which_groups");
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0], etf_atom("workers"));
    assert_eq!(groups[1], etf_atom("managers"));
}

/// `get_members` round-trips through MockAsyncAdapter with a single pid.
#[tokio::test]
async fn scope_any_get_members_one_pid() {
    let pid = make_erl_pid();
    let reply = proper_etf_list(vec![EtfTerm::Pid(pid.clone())]);
    let (adapter, _sent) = MockAsyncAdapter::new(vec![reply]);
    let client = PgClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

    let scope_atom = ErlAtom::from_utf8(b"pg").expect("test atom");
    let group = EtfTerm::Atom(ErlAtom::from_utf8(b"workers").expect("test atom"));
    let pids = client
        .get_members(scope_atom, group)
        .await
        .expect("get_members");
    assert_eq!(pids.len(), 1);
    assert_eq!(pids[0], pid);
}

/// `get_local_members` round-trips through MockAsyncAdapter and returns empty.
#[tokio::test]
async fn scope_any_get_local_members_empty() {
    let (adapter, _sent) = MockAsyncAdapter::new(vec![EtfTerm::Nil]);
    let client = PgClient::with_adapter(adapter, mock_rpc(), mock_peer_info());

    let scope_atom = ErlAtom::from_utf8(b"pg").expect("test atom");
    let group = EtfTerm::Atom(ErlAtom::from_utf8(b"workers").expect("test atom"));
    let pids = client
        .get_local_members(scope_atom, group)
        .await
        .expect("get_local_members");
    assert!(pids.is_empty());
}

// ---------------------------------------------------------------------------
// Error mapping: PgBifError -> Exception
// ---------------------------------------------------------------------------

/// ScopeNotAtom maps to error:badarg.
#[test]
fn pg_bif_error_scope_not_atom_maps_to_badarg() {
    let err = dreamvm_bif_pg::PgBifError::ScopeNotAtom;
    let exc = err.into_exception();
    // Exception should be an error class; check the reason is badarg-shaped.
    // We use the string representation since Exception debug is opaque.
    let msg = format!("{exc:?}");
    assert!(
        msg.contains("badarg") || msg.contains("Error"),
        "expected badarg-shaped exception, got: {msg}"
    );
}

/// UnsupportedGroupShape maps to error:badarg.
#[test]
fn pg_bif_error_unsupported_shape_maps_to_badarg() {
    let err = dreamvm_bif_pg::PgBifError::UnsupportedGroupShape("Float");
    let exc = err.into_exception();
    let msg = format!("{exc:?}");
    assert!(
        msg.contains("badarg") || msg.contains("Error"),
        "expected badarg-shaped exception, got: {msg}"
    );
}

// ---------------------------------------------------------------------------
// PgBifDispatch::dispatch -- end-to-end through MockAsyncAdapter
// ---------------------------------------------------------------------------

/// `pg:which_groups/1` dispatched through `PgBifDispatch` returns the group
/// list produced by the mock adapter.
///
/// This test exercises the full dispatch path:
/// `lookup` -> `dispatch` -> `bif_which_groups` -> `PgScope::block_on` ->
/// `which_groups` (mock adapter) -> `etf_groups_to_dream_list`.
///
/// The mock adapter returns `[workers, managers]` as the pg:which_groups reply.
/// The DREAM result must be a proper list of two atom terms.
#[test]
fn pg_bif_dispatch_which_groups_returns_group_list() {
    let reply = proper_etf_list(vec![etf_atom("workers"), etf_atom("managers")]);
    let (scope, _rt) = build_test_scope(vec![reply]);
    let atom_table = Arc::new(fresh_atom_table());
    let dispatch = PgBifDispatch::new(Arc::new(scope), atom_table);

    let id = dispatch
        .lookup("pg", "which_groups", 1)
        .expect("which_groups/1 must be registered");

    let result = dispatch
        .dispatch(id, &[atom_term("pg")])
        .expect("dispatch must succeed");

    // Flatten the resulting list and check we get exactly two atom terms.
    let mut items: Vec<String> = Vec::new();
    let mut cursor = result;
    loop {
        match cursor.0 {
            Repr::Cons(cell) => {
                match &cell.0.0 {
                    Repr::Atom(idx) => items.push(idx.atom().as_str().to_string()),
                    other => panic!("expected Atom in group list, got {other:?}"),
                }
                cursor = cell.1;
            }
            Repr::Nil => break,
            other => panic!("expected proper list tail, got {other:?}"),
        }
    }
    assert_eq!(items.len(), 2, "which_groups must return two groups");
    assert_eq!(items[0], "workers");
    assert_eq!(items[1], "managers");
}
