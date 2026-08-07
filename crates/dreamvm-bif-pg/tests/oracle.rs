//! Differential oracle test for `dreamvm-bif-pg`.
//!
//! Loads the committed oracle TOML from `tests/oracles/pg_oracle.toml`, iterates
//! every entry, and asserts DREAM's behaviour matches the OTP-verified expected
//! value or exception entry-by-entry, per ADR 0008. Until this test existed the
//! oracle was committed but not load-bearing; that was the gap the audit flagged.
//!
//! # Why entries are driven by name, not by parsing `args`
//!
//! Unlike the stateless `lists` / `maps` oracles whose `args` are parseable
//! term-notation strings, `pg`'s BIFs are *stateful*: `get_members/2` only has
//! members after a `join/3`, `demonitor/2` needs a `Ref` from `monitor_scope/1`,
//! and so on. Each oracle entry therefore names an OTP-verified *scenario*; this
//! test reconstructs that scenario against a real supervised pg host (the same
//! spawned `PgHostHandle` the `host_bif_dispatch` integration tests use -- no
//! mocking of the host) and asserts the outcome. The `otp_verification` snippet
//! in each TOML entry is the exact `erl` expression the expected value was read
//! from against the mise-pinned OTP 29.0.5.
//!
//! # Two dispatch surfaces
//!
//! Most entries route through the host surface (`PgHostBifDispatch`). The
//! `which_groups_unknown_scope_raises_badarg` entry pins standalone-pg ETS
//! semantics (`ets:match` on a missing table raises `badarg`) that only the
//! *client* surface (`PgBifDispatch`, querying a peer that has no such scope)
//! reproduces; it is driven through the client mock adapter, exactly as the
//! `pg_bif_error_stopped_scope_badrpc_maps_to_badarg` unit test does.

mod common;

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_pg::PgHostBifDispatch;
use dreamvm_error::Class;
use dreamvm_host_runtime::PgHostHandle;
use dreamvm_term::{AtomIndex, Pid as DreamPid, ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom as ErlAtom, Pid as ErlPid};
use tokio::runtime::Runtime;

use common::SchedulerPump;

const HOST_NODE: &str = "dream@127.0.0.1";

// ---------------------------------------------------------------------------
// Oracle file schema (pg entries carry a `bif` field beyond the shared shape).
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
struct PgOracleEntry {
    name: String,
    bif: String,
    expected_value: Option<String>,
    expected_exception: Option<String>,
    #[serde(default)]
    expected_reason: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct PgOracleFile {
    provenance: dreamvm_test_harness::OracleProvenance,
    entries: Vec<PgOracleEntry>,
}

// ---------------------------------------------------------------------------
// Term / dispatch helpers (mirror host_bif_dispatch.rs).
// ---------------------------------------------------------------------------

fn erl_atom(name: &str) -> ErlAtom {
    ErlAtom::from_utf8(name.as_bytes()).expect("valid atom")
}

fn atom_term(name: &str) -> Term {
    Term::atom_indexed(AtomIndex::pack(erl_atom(name), 0, 0))
}

fn binary_term(s: &str) -> Term {
    Term::binary(s.as_bytes().to_vec())
}

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

struct OracleHost {
    dispatch: PgHostBifDispatch,
    /// The pumped VM the host is bound to. Held for its `Drop`: the pump thread
    /// stops with the host it was started for.
    vm: SchedulerPump,
    runtime: tokio::runtime::Handle,
}

impl OracleHost {
    /// The resident process this test calls `id`.
    ///
    /// Resident, not merely minted: the pg scope monitors every member it is
    /// asked to join, and DREAM answers a monitor on an unknown pid with an
    /// immediate `noproc` DOWN. See `common::SchedulerPump`.
    fn local_pid(&self, id: u32) -> DreamPid {
        self.vm.member(id)
    }

    fn local_pid_term(&self, id: u32) -> Term {
        Term::pid(self.local_pid(id))
    }

    fn caller_pid(&self) -> DreamPid {
        self.local_pid(100)
    }

    fn dispatch(
        &mut self,
        id: dreamvm_bif_pg::PgHostBifId,
        args: &[Term],
        caller: &DreamPid,
    ) -> Result<Term, dreamvm_error::Exception> {
        let _runtime = self.runtime.enter();
        self.dispatch.dispatch(id, args, caller)?.into_sync_result()
    }
}

impl std::ops::Deref for OracleHost {
    type Target = PgHostBifDispatch;

    fn deref(&self) -> &Self::Target {
        &self.dispatch
    }
}

impl std::ops::DerefMut for OracleHost {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.dispatch
    }
}

/// Build the oracle's dispatch over a real host task bound to a real, pumped
/// VM.
///
/// The identity domain comes from the scheduler's own process table rather than
/// a free-standing `VmIdentityDomain`, so the pg host and the thing that drains
/// its host ops share one authority. See `common::SchedulerPump` for why the
/// pump exists and why it runs on its own thread.
fn mk_host(rt: &Runtime) -> (OracleHost, PgHostHandle) {
    let atom_table = Arc::new(AtomTable::new(256));
    let vm = SchedulerPump::start(HOST_NODE);
    let (handle, _events, _outbound) = PgHostHandle::spawn_in_domain(
        vm.identity_domain().clone(),
        erl_atom("pg"),
        vm.wiring(),
        rt.handle().clone(),
    )
    .expect("host task spawns");
    let dispatch = PgHostBifDispatch::new(handle.clone(), atom_table);
    (
        OracleHost {
            dispatch,
            vm,
            runtime: rt.handle().clone(),
        },
        handle,
    )
}

fn pid_list(term: &Term) -> Vec<ErlPid> {
    let mut out = Vec::new();
    let mut cursor = term;
    loop {
        match cursor.view() {
            ReprView::Nil => return out,
            ReprView::Cons(c_h, c_t) => {
                let ReprView::Pid(p) = c_h.view() else {
                    panic!("list element must be a pid, got {:?}", c_h);
                };
                out.push(p.to_erly());
                cursor = c_t;
            }
            other => panic!("expected a proper list, got {other:?}"),
        }
    }
}

fn group_atoms(term: &Term) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = term;
    loop {
        match cursor.view() {
            ReprView::Nil => {
                out.sort();
                return out;
            }
            ReprView::Cons(c_h, c_t) => {
                match c_h.view() {
                    ReprView::Atom(idx) => out.push(idx.atom().as_str().to_string()),
                    ReprView::Binary(b) => out.push(String::from_utf8_lossy(b).into_owned()),
                    other => panic!("unexpected group key shape: {other:?}"),
                }
                cursor = c_t;
            }
            other => panic!("expected a proper list, got {other:?}"),
        }
    }
}

/// Assert the reason atom on an error-class exception equals `reason`.
fn assert_reason_atom(exc: &dreamvm_error::Exception, reason: &str) {
    assert_eq!(exc.class, Class::Error, "expected error class");
    match exc.value.view() {
        ReprView::Atom(idx) => assert_eq!(idx.atom().as_str(), reason, "exception reason atom"),
        other => panic!("expected {reason} atom reason, got {other:?}"),
    }
}

/// Assert an error-class exception's reason is `{nolocal, _}`.
fn assert_nolocal(exc: &dreamvm_error::Exception) {
    assert_eq!(exc.class, Class::Error, "{{nolocal, _}} is error class");
    match exc.value.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => match elems[0].view() {
            ReprView::Atom(idx) => assert_eq!(idx.atom().as_str(), "nolocal", "reason tag"),
            other => panic!("expected nolocal tag, got {other:?}"),
        },
        other => panic!("expected {{nolocal, Bad}} tuple, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Per-entry scenarios. Each arm reconstructs the entry's OTP-verified scenario
// against the real host (or the client mock for the badarg entry) and asserts
// the expected outcome. A `name` with no arm is a hard error -- a new oracle
// entry MUST add its scenario so the oracle never silently stops being
// load-bearing.
// ---------------------------------------------------------------------------

fn run_host_entry(entry: &PgOracleEntry, d: &mut OracleHost) {
    let join = d.lookup("pg", "join", 3).unwrap();
    let leave = d.lookup("pg", "leave", 3).unwrap();
    let get_members = d.lookup("pg", "get_members", 2).unwrap();
    let get_local = d.lookup("pg", "get_local_members", 2).unwrap();
    let which = d.lookup("pg", "which_groups", 1).unwrap();
    let monitor_scope = d.lookup("pg", "monitor_scope", 1).unwrap();
    let demonitor = d.lookup("pg", "demonitor", 2).unwrap();
    let pid = d.caller_pid();

    match entry.name.as_str() {
        "get_members_joined_group" => {
            let member = d.local_pid_term(1);
            d.dispatch(join, &[atom_term("pg"), atom_term("g"), member], &pid)
                .expect("join");
            let got = d
                .dispatch(get_members, &[atom_term("pg"), atom_term("g")], &pid)
                .expect("get_members");
            assert_eq!(
                pid_list(&got),
                vec![d.local_pid(1).to_erly()],
                "{}",
                entry.name
            );
        }
        "get_local_members_joined_group" => {
            let member = d.local_pid_term(1);
            d.dispatch(join, &[atom_term("pg"), atom_term("g"), member], &pid)
                .expect("join");
            let got = d
                .dispatch(get_local, &[atom_term("pg"), atom_term("g")], &pid)
                .expect("get_local_members");
            assert_eq!(
                pid_list(&got),
                vec![d.local_pid(1).to_erly()],
                "{}",
                entry.name
            );
        }
        "which_groups_atom_and_binary" => {
            let atom_member = d.local_pid_term(1);
            d.dispatch(
                join,
                &[atom_term("pg"), atom_term("g_atom"), atom_member],
                &pid,
            )
            .expect("join atom group");
            let binary_member = d.local_pid_term(1);
            d.dispatch(
                join,
                &[atom_term("pg"), binary_term("g_bin"), binary_member],
                &pid,
            )
            .expect("join binary group");
            let got = d
                .dispatch(which, &[atom_term("pg")], &pid)
                .expect("which_groups");
            assert_eq!(group_atoms(&got), vec!["g_atom", "g_bin"], "{}", entry.name);
        }
        "get_members_non_atom_scope_returns_empty" => {
            let got = d
                .dispatch(get_members, &[Term::int(42), atom_term("g")], &pid)
                .expect("non-atom scope must not raise");
            assert!(matches!(got.view(), ReprView::Nil), "{}", entry.name);
        }
        "get_local_members_non_atom_scope_returns_empty" => {
            let got = d
                .dispatch(get_local, &[binary_term("x"), atom_term("g")], &pid)
                .expect("non-atom scope must not raise");
            assert!(matches!(got.view(), ReprView::Nil), "{}", entry.name);
        }
        "get_members_unknown_group_returns_empty" => {
            let got = d
                .dispatch(
                    get_members,
                    &[atom_term("pg"), atom_term("no_such_group")],
                    &pid,
                )
                .expect("unknown group must not raise");
            assert!(matches!(got.view(), ReprView::Nil), "{}", entry.name);
        }
        "which_groups_non_atom_scope_raises_function_clause" => {
            let exc = d
                .dispatch(which, &[Term::int(42)], &pid)
                .expect_err("non-atom scope must raise");
            assert_reason_atom(&exc, "function_clause");
        }
        "join_non_pid_arg_raises_function_clause" => {
            let exc = d
                .dispatch(
                    join,
                    &[atom_term("pg"), atom_term("g"), atom_term("notapid")],
                    &pid,
                )
                .expect_err("non-pid join arg must raise");
            assert_reason_atom(&exc, "function_clause");
        }
        "join_non_local_pid_raises_nolocal" => {
            // A list containing a non-pid takes ensure_local's {nolocal, Bad} path.
            let bad = Term::cons(atom_term("notapid"), Term::nil());
            let exc = d
                .dispatch(join, &[atom_term("pg"), atom_term("g"), bad], &pid)
                .expect_err("non-local pid must raise");
            assert_nolocal(&exc);
        }
        "demonitor_always_ok" => {
            let res = d
                .dispatch(monitor_scope, &[atom_term("pg")], &pid)
                .expect("monitor_scope");
            let ReprView::Tuple(elems) = res.view() else {
                panic!("monitor_scope returns a tuple");
            };
            let ref_term = elems[0].clone();
            let first = d
                .dispatch(demonitor, &[atom_term("pg"), ref_term.clone()], &pid)
                .expect("demonitor");
            assert_eq!(first, atom_term("ok"), "{} (first)", entry.name);
            let second = d
                .dispatch(demonitor, &[atom_term("pg"), ref_term], &pid)
                .expect("demonitor again");
            assert_eq!(second, atom_term("ok"), "{} (second)", entry.name);
        }
        "leave_joined_member_returns_ok" => {
            let member = d.local_pid_term(1);
            d.dispatch(
                join,
                &[atom_term("pg"), atom_term("g"), member.clone()],
                &pid,
            )
            .expect("join");
            let res = d
                .dispatch(leave, &[atom_term("pg"), atom_term("g"), member], &pid)
                .expect("leave");
            assert_eq!(res, atom_term("ok"), "{}", entry.name);
        }
        "leave_non_member_returns_not_joined" => {
            let member = d.local_pid_term(1);
            let res = d
                .dispatch(leave, &[atom_term("pg"), atom_term("g2"), member], &pid)
                .expect("leave non-member");
            assert_eq!(res, atom_term("not_joined"), "{}", entry.name);
        }
        other => panic!(
            "oracle entry {other:?} (bif {:?}) has no scenario arm -- add one so the \
             oracle stays load-bearing",
            entry.bif
        ),
    }
}

/// The lone standalone-pg-ETS-semantics entry: an atom scope naming a missing
/// table raises `badarg`. The host surface (a single registered scope) never
/// sees an "unknown scope", so this entry is validated on the *client* surface:
/// a `which_groups` RPC to a peer that has no such scope returns the OTP-shaped
/// `{badrpc, {'EXIT', {badarg, _}}}` envelope, which the client maps to
/// `error:badarg`. This asserts that exact mapping (the same path the
/// `pg_bif_error_stopped_scope_badrpc_maps_to_badarg` unit test pins).
fn run_client_badarg_entry() {
    let badarg_reason = EtfTerm::Tuple(vec![
        EtfTerm::Atom(erl_atom("EXIT")),
        EtfTerm::Tuple(vec![EtfTerm::Atom(erl_atom("badarg")), EtfTerm::Nil]),
    ]);
    let client_err = erly_pg_tokio::PgClientError::BadRpc {
        call: "pg:which_groups",
        reason: Box::new(badarg_reason),
    };
    let exc = dreamvm_bif_pg::PgBifError::Client(client_err).into_exception();
    assert_reason_atom(&exc, "badarg");
}

// ---------------------------------------------------------------------------
// Main oracle test.
// ---------------------------------------------------------------------------

fn load() -> PgOracleFile {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracles/pg_oracle.toml");
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read oracle {path}: {e}"));
    toml::from_str(&text).unwrap_or_else(|e| panic!("parse oracle {path}: {e}"))
}

/// Every entry in `pg_oracle.toml` holds against DREAM's pg BIF surfaces.
#[test]
fn pg_oracle_passes() {
    let oracle = load();
    assert_eq!(
        oracle.provenance.otp_version, "29.0.5",
        "oracle provenance otp_version mismatch"
    );
    assert!(!oracle.entries.is_empty(), "oracle must have entries");

    let rt = runtime();

    for entry in &oracle.entries {
        // Sanity: exactly one of value / exception is pinned.
        assert!(
            entry.expected_value.is_some() ^ entry.expected_exception.is_some(),
            "oracle entry {:?}: exactly one of expected_value / expected_exception",
            entry.name
        );
        if entry.expected_exception.is_some() {
            assert_eq!(
                entry.expected_exception.as_deref(),
                Some("error"),
                "oracle entry {:?}: pg error entries are all error-class",
                entry.name
            );
            assert!(
                entry.expected_reason.is_some(),
                "oracle entry {:?}: error entries pin a reason",
                entry.name
            );
        }

        if entry.name == "which_groups_unknown_scope_raises_badarg" {
            run_client_badarg_entry();
            continue;
        }

        // Fresh host per entry so state from a prior scenario never leaks.
        let (mut d, handle) = mk_host(&rt);
        run_host_entry(entry, &mut d);
        handle.shutdown();
    }

    eprintln!(
        "pg_oracle_passes: {} entries asserted against OTP {}",
        oracle.entries.len(),
        oracle.provenance.otp_version
    );
}

/// Smoke: the oracle file loads, parses, and pins the expected OTP version.
#[test]
fn pg_oracle_file_loads_cleanly() {
    let oracle = load();
    assert!(!oracle.entries.is_empty());
    assert_eq!(oracle.provenance.otp_version, "29.0.5");
    assert_eq!(oracle.provenance.xtask_command, "cargo xtask gen-pg-oracle");
}
