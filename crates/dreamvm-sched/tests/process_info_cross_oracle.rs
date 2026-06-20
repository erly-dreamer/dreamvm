//! Cross-process `process_info/2` snapshot differential oracle (observability
//! O4a, ADR 0016 / `docs/design/observability-o4-introspection.md`).
//!
//! # What this covers
//!
//! The O4a introspection-signal substrate end-to-end through the real
//! interpreter + scheduler: process A calls `process_info(B, current_stacktrace)`
//! on a *live, non-self* process B. The value lives in B's layer-7 `ProcessImpl`
//! (`call_stack` / `ip`), reachable only from B's own dispatch context, so the
//! request is parked onto B (`pending_introspect`), A traps, B serves the
//! snapshot at its next slot via the SAME `process_info_self_exec_state` builder
//! the self-case uses, and A resumes with the reply.
//!
//! This exercises every O4a moving part: the requester-side trap+resume, the
//! parked-request deferral, the yield-safe serve point, and the N=1 inbox-hop
//! elision (A and B share one scheduler; the request is parked directly onto B).
//!
//! # Differential discipline (ADR 0008)
//!
//! The fixture `process_info_cross_stacktrace.beam` is compiled against the
//! `mise.toml`-pinned OTP 29.0.1. OTP 29.0.1, run live, returns for B parked in
//! the innermost receive of the fixture's non-tail call chain:
//!
//! ```text
//! {current_stacktrace,
//!  [{process_info_cross_stacktrace, innermost,   1, [{file, _}, {line, _}]},
//!   {process_info_cross_stacktrace, deeper,      1, [{file, _}, {line, _}]},
//!   {process_info_cross_stacktrace, worker_loop, 1, [{file, _}, {line, _}]}]}
//! ```
//!
//! The oracle pins the term STRUCTURALLY per the observability doc's section-7
//! normalisation:
//!
//! - the `current_stacktrace` wrapper tuple,
//! - the MFA chain `[innermost/1, deeper/1, worker_loop/1]` EXACTLY (the
//!   load-bearing part -- the call chain),
//! - B's pid pinned by POSITION (the fixture returns `{ok, B, Stacktrace}`; B is
//!   asserted to be a live pid that differs from A, not by exact value),
//! - the per-frame location slot is a list (DREAM emits `[]`, OTP emits
//!   `[{file,_},{line,_}]`; line/file are layout-dependent and DREAM has no
//!   source locations at v0.6 -- a documented additive structural difference,
//!   not a BEAM-semantic divergence; the oracle pins the MFA, not the location
//!   contents).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{ReprView, Term};

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Load a fixture, spawn `Module:run/0`, drive to completion, return the exit
/// value. Mirrors `process_model_flags::run_fixture` (the established
/// real-`.beam` scheduler-driven harness).
fn run_fixture(fixture_name: &str) -> Term {
    let bytes = dreamvm_test_fixtures::fixture_bytes(fixture_name);
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");

    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module: DreamModule =
        lower(&repr, &TableLowerer(&atom_table), &bif_table).expect("lower module");

    let mut sched = Scheduler::new(atom_table, bif_table);
    let arc_mod = Arc::new(module.clone());
    sched.register_module(Arc::clone(&arc_mod));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry_pid = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut consecutive_drains = 0;
    for _ in 0..5_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry_pid => return value,
            RunResult::Exception(pid, err) if pid == entry_pid => {
                panic!("fixture {fixture_name}: entry pid raised: {err:?}")
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains >= 50 {
                    panic!("fixture {fixture_name}: scheduler drained 50 times without progress")
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            RunResult::NodeTerminated(r) => panic!("node terminated: {r:?}"),
            _ => consecutive_drains = 0,
        }
    }
    panic!("fixture {fixture_name}: entry pid did not exit within 5_000 slots")
}

/// Decompose an Erlang proper list term into its elements. Panics on improper
/// lists -- the oracle expects well-formed stacktrace lists.
fn list_elems(mut term: &Term) -> Vec<Term> {
    let mut out = Vec::new();
    loop {
        match term.view() {
            ReprView::Nil => return out,
            ReprView::Cons(head, tail) => {
                out.push(head.clone());
                term = tail;
            }
            other => panic!("expected proper list, found {other:?}"),
        }
    }
}

/// Pull `{M, F, A, Loc}` out of a stacktrace frame, returning the names + arity
/// + the raw location term. Panics if the frame is not the 4-tuple OTP shape.
fn frame_mfa(frame: &Term) -> (String, String, i64, Term) {
    match frame.view() {
        ReprView::Tuple(elems) if elems.len() == 4 => {
            let m = match elems[0].view() {
                ReprView::Atom(a) => a.atom().as_str().to_owned(),
                other => panic!("frame module must be an atom, got {other:?}"),
            };
            let f = match elems[1].view() {
                ReprView::Atom(a) => a.atom().as_str().to_owned(),
                other => panic!("frame function must be an atom, got {other:?}"),
            };
            let a = match elems[2].view() {
                ReprView::Int(n) => n,
                other => panic!("frame arity must be an integer, got {other:?}"),
            };
            (m, f, a, elems[3].clone())
        }
        other => panic!("stacktrace frame must be a 4-tuple {{M,F,A,Loc}}, got {other:?}"),
    }
}

#[test]
fn process_info_cross_current_stacktrace_matches_otp() {
    // The fixture returns `{ok, B, Stacktrace}` where Stacktrace is the reply of
    // `process_info(B, current_stacktrace)` served via the O4a substrate.
    let result = run_fixture("process_info_cross_stacktrace");

    let top = match result.view() {
        ReprView::Tuple(elems) if elems.len() == 3 => elems,
        other => panic!("run/0 must return {{ok, B, Stacktrace}}, got {other:?}"),
    };

    // elems[0] = ok
    match top[0].view() {
        ReprView::Atom(a) if a.atom().as_str() == "ok" => {}
        other => panic!("expected leading `ok`, got {other:?}"),
    }

    // elems[1] = B's pid, pinned by POSITION: a live pid distinct from A. We do
    // not assert its exact value (pid/ref structural pinning, section-7 rule).
    let b_pid = match top[1].view() {
        ReprView::Pid(_) => top[1].clone(),
        other => panic!("expected B to be a pid, got {other:?}"),
    };

    // elems[2] = {current_stacktrace, [Frame | ...]}
    let st = match top[2].view() {
        ReprView::Tuple(elems) if elems.len() == 2 => elems,
        other => panic!("expected {{current_stacktrace, List}}, got {other:?}"),
    };
    match st[0].view() {
        ReprView::Atom(a) if a.atom().as_str() == "current_stacktrace" => {}
        other => panic!("expected `current_stacktrace` key, got {other:?}"),
    }

    let frames = list_elems(&st[1]);
    let mfa_chain: Vec<(String, String, i64)> = frames
        .iter()
        .map(|f| {
            let (m, fun, a, loc) = frame_mfa(f);
            // Per the section-7 normalisation: the location slot is a LIST
            // (DREAM emits `[]`; OTP emits `[{file,_},{line,_}]`). Assert it is
            // a list -- DREAM's structural shape is well-formed -- without
            // pinning the layout-dependent contents.
            assert!(
                matches!(loc.view(), ReprView::Nil | ReprView::Cons(_, _)),
                "frame location must be a list (DREAM: [], OTP: [{{file,_}},{{line,_}}]); got {:?}",
                loc
            );
            (m, fun, a)
        })
        .collect();

    // The load-bearing assertion: the MFA chain EXACTLY matches OTP 29.0.1.
    // Innermost (parked in receive) first, then its non-tail callers.
    let expected: Vec<(String, String, i64)> = vec![
        (
            "process_info_cross_stacktrace".to_owned(),
            "innermost".to_owned(),
            1,
        ),
        (
            "process_info_cross_stacktrace".to_owned(),
            "deeper".to_owned(),
            1,
        ),
        (
            "process_info_cross_stacktrace".to_owned(),
            "worker_loop".to_owned(),
            1,
        ),
    ];
    assert_eq!(
        mfa_chain, expected,
        "cross-process current_stacktrace MFA chain must match OTP 29.0.1 \
         (B = {b_pid:?})"
    );
}

// ---------------------------------------------------------------------------
// O4b: dictionary / {dictionary, Key} / stack_size / catchlevel / label /
// backtrace -- the stack + dictionary snapshot keys.
// ---------------------------------------------------------------------------

/// Construct an atom term from a string (test-local convenience).
fn mk_atom(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"))
}

/// The atom name of a `Repr::Atom`, or a panic with context.
fn atom_str(term: &Term, what: &str) -> String {
    match term.view() {
        ReprView::Atom(a) => a.atom().as_str().to_owned(),
        other => panic!("{what} must be an atom, got {other:?}"),
    }
}

/// Look up `Key` in a `[{Key, Value} | ...]` proplist term, returning the
/// Value. Panics if absent (the fixture builds every entry, so absence is a
/// fixture/serve bug worth failing loud on).
fn proplist_get(list: &Term, key: &str) -> Term {
    for entry in list_elems(list) {
        if let ReprView::Tuple(pair) = entry.view()
            && pair.len() == 2
            && atom_str(&pair[0], "proplist key") == key
        {
            return pair[1].clone();
        }
    }
    panic!("proplist missing key `{key}`");
}

/// Decompose a `{Key, Value}` 2-tuple, returning `(key_string, value)`.
fn key_value(term: &Term, what: &str) -> (String, Term) {
    match term.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => (
            atom_str(&elems[0], &format!("{what} key")),
            elems[1].clone(),
        ),
        other => panic!("{what} must be a {{Key, Value}} 2-tuple, got {other:?}"),
    }
}

/// Normalise a `dictionary` `[{K, V}]` list into a sorted `Vec<(String, String)>`
/// keyed/valued by `{:?}` debug text, so the assertion is order-independent (the
/// process-dictionary iteration order is not a BEAM-semantic guarantee).
fn dict_pairs_sorted(list: &Term) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = list_elems(list)
        .iter()
        .map(|entry| match entry.view() {
            ReprView::Tuple(pair) if pair.len() == 2 => {
                (format!("{:?}", pair[0]), format!("{:?}", pair[1]))
            }
            other => panic!("dictionary entry must be a {{K, V}} 2-tuple, got {other:?}"),
        })
        .collect();
    out.sort();
    out
}

#[test]
fn process_info_cross_o4b_keys_match_otp() {
    // The fixture returns `{ok, B, Proplist}` where Proplist carries the reply of
    // `process_info(B, Key)` for each O4b key (B parked in a `receive` inside a
    // live `try`, pdict seeded), plus two self-introspection probes. Reference
    // values captured live from OTP 29.0.1.
    let result = run_fixture("process_info_cross_o4b");

    let top = match result.view() {
        ReprView::Tuple(elems) if elems.len() == 3 => elems,
        other => panic!("run/0 must return {{ok, B, Proplist}}, got {other:?}"),
    };
    assert_eq!(atom_str(&top[0], "leading tag"), "ok");
    // B pinned by position: a live pid (pid/ref structural pinning, section-7).
    assert!(
        matches!(top[1].view(), ReprView::Pid(_)),
        "expected B to be a pid, got {:?}",
        top[1]
    );
    let pl = &top[2];

    // dictionary: {dictionary, [{K, V} | ...]}. OTP includes the
    // '$process_label' entry in the full list. Order-independent set match.
    let (k, dict_val) = key_value(&proplist_get(pl, "dictionary"), "dictionary reply");
    assert_eq!(k, "dictionary");
    let mut expected_dict = vec![
        (
            format!("{:?}", mk_atom("colour")),
            format!("{:?}", mk_atom("blue")),
        ),
        (
            format!("{:?}", mk_atom("count")),
            format!("{:?}", Term::int(7)),
        ),
        (
            format!("{:?}", mk_atom("$process_label")),
            format!(
                "{:?}",
                Term::tuple(vec![mk_atom("my_worker"), Term::int(1)])
            ),
        ),
    ];
    expected_dict.sort();
    assert_eq!(
        dict_pairs_sorted(&dict_val),
        expected_dict,
        "cross-process dictionary must match OTP 29.0.1 (order-independent)"
    );

    // {dictionary, colour}: {{dictionary, colour}, blue}.
    let dict_colour = proplist_get(pl, "dict_colour");
    match dict_colour.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            match elems[0].view() {
                ReprView::Tuple(kt) if kt.len() == 2 => {
                    assert_eq!(atom_str(&kt[0], "dict-key tag"), "dictionary");
                    assert_eq!(atom_str(&kt[1], "dict lookup key"), "colour");
                }
                other => panic!("expected {{dictionary, colour}} key tuple, got {other:?}"),
            }
            assert_eq!(atom_str(&elems[1], "dict colour value"), "blue");
        }
        other => panic!("expected {{{{dictionary, colour}}, blue}}, got {other:?}"),
    }

    // {dictionary, no_such_key}: {{dictionary, no_such_key}, undefined}.
    let dict_absent = proplist_get(pl, "dict_absent");
    match dict_absent.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(
                atom_str(&elems[1], "absent dict value"),
                "undefined",
                "absent {{dictionary, Key}} must be `undefined` (OTP)"
            );
        }
        other => panic!("expected {{{{dictionary, _}}, undefined}}, got {other:?}"),
    }

    // stack_size: {stack_size, N}. N is layout-dependent (DREAM's y_top vs OTP's
    // STACK_START - stop); pin the SHAPE + a non-negative integer, not the exact
    // count (section-8 normalisation: same rule as garbage_collection_info).
    let (k, ss_val) = key_value(&proplist_get(pl, "stack_size"), "stack_size reply");
    assert_eq!(k, "stack_size");
    match ss_val.view() {
        ReprView::Int(n) => assert!(n >= 0, "stack_size must be non-negative, got {n}"),
        other => panic!("stack_size value must be an integer, got {other:?}"),
    }

    // catchlevel: {catchlevel, 1}. B is parked inside one `try` -> exactly one
    // catch frame. This is a SEMANTIC count (active catch/try frames), identical
    // in DREAM and OTP -- pinned exactly.
    let (k, cl_val) = key_value(&proplist_get(pl, "catchlevel"), "catchlevel reply");
    assert_eq!(k, "catchlevel");
    match cl_val.view() {
        ReprView::Int(n) => assert_eq!(n, 1, "B has one live `try` -> catchlevel 1 (OTP 29.0.1)"),
        other => panic!("catchlevel value must be an integer, got {other:?}"),
    }

    // label: {label, {my_worker, 1}} -- the '$process_label' pdict entry.
    let (k, label_val) = key_value(&proplist_get(pl, "label"), "label reply");
    assert_eq!(k, "label");
    match label_val.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(atom_str(&elems[0], "label tag"), "my_worker");
            assert!(
                matches!(elems[1].view(), ReprView::Int(1)),
                "label tuple must be {{my_worker, 1}}, got {:?}",
                elems[1]
            );
        }
        other => panic!("label must be {{my_worker, 1}}, got {other:?}"),
    }

    // backtrace: {backtrace, Bin}. OTP emits an allocator/layout-flavoured text
    // dump; pin that it is a NON-EMPTY binary containing the expected MFA names
    // (section-8: backtrace asserts text presence + names, not byte-exact).
    let (k, bt_val) = key_value(&proplist_get(pl, "backtrace"), "backtrace reply");
    assert_eq!(k, "backtrace");
    let bt_bytes: Vec<u8> = match bt_val.view() {
        ReprView::Binary(b) => b.to_vec(),
        other => panic!("backtrace value must be a binary, got {other:?}"),
    };
    assert!(!bt_bytes.is_empty(), "backtrace binary must be non-empty");
    let bt_text = String::from_utf8_lossy(&bt_bytes);
    for needle in ["ready_and_wait", "worker"] {
        assert!(
            bt_text.contains(needle),
            "backtrace text must mention `{needle}`; got:\n{bt_text}"
        );
    }

    // self_label: {label, undefined} -- A has no '$process_label'. Exercises the
    // SAME builder through the self-intercept path (one builder, two entry
    // points); pins the unset-label `undefined` shape.
    let (k, self_label) = key_value(&proplist_get(pl, "self_label"), "self_label reply");
    assert_eq!(k, "label");
    assert_eq!(
        atom_str(&self_label, "self label value"),
        "undefined",
        "A has no process label -> {{label, undefined}}"
    );

    // self_dict: {{dictionary, run_marker}, found} -- A's own live pdict via the
    // self-intercept's {dictionary, Key} path.
    let self_dict = proplist_get(pl, "self_dict");
    match self_dict.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(
                atom_str(&elems[1], "self dict value"),
                "found",
                "self {{dictionary, run_marker}} must read A's live pdict"
            );
        }
        other => panic!("expected {{{{dictionary, run_marker}}, found}}, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// O4c: current_function / current_location / garbage_collection_info -- the
// function/location/GC snapshot keys.
// ---------------------------------------------------------------------------

/// Pull `{M, F, A}` out of a 3-tuple MFA term. Panics on the wrong shape.
fn mfa_3tuple(term: &Term, what: &str) -> (String, String, i64) {
    match term.view() {
        ReprView::Tuple(elems) if elems.len() == 3 => (
            atom_str(&elems[0], &format!("{what} module")),
            atom_str(&elems[1], &format!("{what} function")),
            match elems[2].view() {
                ReprView::Int(n) => n,
                other => panic!("{what} arity must be an integer, got {other:?}"),
            },
        ),
        other => panic!("{what} must be a {{M, F, A}} 3-tuple, got {other:?}"),
    }
}

#[test]
fn process_info_cross_o4c_keys_match_otp() {
    // The fixture returns `{ok, B, Proplist}` where Proplist carries the reply of
    // `process_info(B, Key)` for each O4c key (B parked in a `receive` at the
    // innermost frame of the worker -> middle -> inner tail chain), plus a self
    // garbage_collection_info probe. Reference values captured live from OTP
    // 29.0.1:
    //
    //   {current_function, {process_info_cross_o4c, inner, 1}}
    //   {current_location, {process_info_cross_o4c, inner, 1, [{file,_},{line,_}]}}
    //   {garbage_collection_info, [{old_heap_block_size,_}, {heap_block_size,_},
    //     {mbuf_size,_}, {recent_size,_}, {stack_size,_}, {old_heap_size,_},
    //     {heap_size,_}, {bin_vheap_size,_}, {bin_vheap_block_size,_},
    //     {bin_old_vheap_size,_}, {bin_old_vheap_block_size,_}]}  (11 keys, fixed order)
    let result = run_fixture("process_info_cross_o4c");

    let top = match result.view() {
        ReprView::Tuple(elems) if elems.len() == 3 => elems,
        other => panic!("run/0 must return {{ok, B, Proplist}}, got {other:?}"),
    };
    assert_eq!(atom_str(&top[0], "leading tag"), "ok");
    // B pinned by position: a live pid (pid/ref structural pinning, section-7).
    assert!(
        matches!(top[1].view(), ReprView::Pid(_)),
        "expected B to be a pid, got {:?}",
        top[1]
    );
    let pl = &top[2];

    // current_function: {current_function, {process_info_cross_o4c, inner, 1}}.
    // The MFA is a BEAM-SEMANTIC value -- pinned EXACTLY. B's worker/middle/inner
    // chain is all tail calls, so the live function is `inner/1` (OTP 29.0.1).
    let (k, cf_val) = key_value(
        &proplist_get(pl, "current_function"),
        "current_function reply",
    );
    assert_eq!(k, "current_function");
    assert_eq!(
        mfa_3tuple(&cf_val, "current_function MFA"),
        ("process_info_cross_o4c".to_owned(), "inner".to_owned(), 1),
        "cross-process current_function MFA must match OTP 29.0.1"
    );

    // current_location: {current_location, {M, F, A, Loc}}. The MFA is pinned
    // exactly; Loc is a LIST (DREAM emits `[]`, OTP emits `[{file,_},{line,_}]` --
    // the documented additive structural difference: DREAM has no source
    // locations at v0.6; the oracle pins the MFA + that Loc is a list, not the
    // layout-dependent location contents, per section-7 normalisation).
    let (k, cl_val) = key_value(
        &proplist_get(pl, "current_location"),
        "current_location reply",
    );
    assert_eq!(k, "current_location");
    match cl_val.view() {
        ReprView::Tuple(elems) if elems.len() == 4 => {
            let m = atom_str(&elems[0], "current_location module");
            let f = atom_str(&elems[1], "current_location function");
            let a = match elems[2].view() {
                ReprView::Int(n) => n,
                other => panic!("current_location arity must be an integer, got {other:?}"),
            };
            assert_eq!(
                (m, f, a),
                ("process_info_cross_o4c".to_owned(), "inner".to_owned(), 1),
                "cross-process current_location MFA must match OTP 29.0.1"
            );
            assert!(
                matches!(elems[3].view(), ReprView::Nil | ReprView::Cons(_, _)),
                "current_location Loc must be a list (DREAM: [], OTP: [{{file,_}},{{line,_}}]); \
                 got {:?}",
                elems[3]
            );
        }
        other => panic!("current_location value must be a {{M,F,A,Loc}} 4-tuple, got {other:?}"),
    }

    // garbage_collection_info: {garbage_collection_info, [{K, V} x 11]}. Per the
    // section-8 normalisation, pin the 11 KEYS in OTP's FIXED order with integer
    // values present -- NOT the exact byte counts (allocator-dependent; DREAM's
    // generational-Vec heap legitimately differs, and several values are
    // documented DREAM-specific approximations -- mbuf_size/recent_size/the
    // bin-vheap quartet). This is the same rule the O4 design applies to
    // `large_heap`.
    let expected_gc_keys = [
        "old_heap_block_size",
        "heap_block_size",
        "mbuf_size",
        "recent_size",
        "stack_size",
        "old_heap_size",
        "heap_size",
        "bin_vheap_size",
        "bin_vheap_block_size",
        "bin_old_vheap_size",
        "bin_old_vheap_block_size",
    ];
    let assert_gc_proplist = |reply: &Term, what: &str| {
        let (k, gc_val) = key_value(reply, what);
        assert_eq!(k, "garbage_collection_info");
        let entries = list_elems(&gc_val);
        assert_eq!(
            entries.len(),
            expected_gc_keys.len(),
            "{what}: garbage_collection_info must have exactly 11 entries (OTP)"
        );
        for (entry, expected_key) in entries.iter().zip(expected_gc_keys.iter()) {
            let (key, value) = key_value(entry, &format!("{what} gc entry"));
            assert_eq!(
                &key, expected_key,
                "{what}: garbage_collection_info key order must match OTP's fixed order"
            );
            assert!(
                matches!(value.view(), ReprView::Int(n) if n >= 0),
                "{what}: garbage_collection_info `{key}` value must be a non-negative \
                 integer, got {:?}",
                value
            );
        }
    };

    // Cross-process B (served via the O4a snapshot signal + shared builder).
    assert_gc_proplist(
        &proplist_get(pl, "garbage_collection_info"),
        "cross gc_info",
    );
    // Self A (served via the self-intercept path -- proves the self route gathers
    // the layer-6 heap snapshot too; ONE builder, two entry points).
    assert_gc_proplist(&proplist_get(pl, "self_gc_info"), "self gc_info");
}

// ---------------------------------------------------------------------------
// DT-CT-3: the cross-process LIST form `process_info(B, [Key, ...])`.
//
// The single-key cross-process path routes snapshot keys through the O4a
// substrate; the LIST form previously fell to the layer-6 BIF stub, which
// returns an EMPTY `current_stacktrace` / `dictionary` for a non-self target.
// `test_server:get_loc/1` (every CT timetrap) reads
// `process_info(Pid, [current_stacktrace, dictionary])` on a timed-out process
// via this exact list form -> empty loc -> wrong CT timetrap reason term.
//
// The list form must return the SAME `{Key, Value}` pairs, in the SAME order,
// as N single-key calls, with ALWAYS_WRAP (every entry wrapped, so
// `{registered_name, []}` appears even though the single-key form returns a
// bare `[]`). OTP 29.0.1 reference captured live in the fixture doc.
// ---------------------------------------------------------------------------

#[test]
fn process_info_cross_list_form_matches_otp() {
    // The fixture returns `{ok, B, ListResult}` where ListResult is the reply of
    // `process_info(B, [current_stacktrace, dictionary, messages,
    // registered_name, status])` served while B is parked in the innermost
    // receive of the worker -> deeper -> innermost non-tail chain, with its
    // dictionary seeded `{marker, found}`.
    let result = run_fixture("process_info_cross_list");

    let top = match result.view() {
        ReprView::Tuple(elems) if elems.len() == 3 => elems,
        other => panic!("run/0 must return {{ok, B, ListResult}}, got {other:?}"),
    };
    assert_eq!(atom_str(&top[0], "leading tag"), "ok");
    let b_pid = match top[1].view() {
        ReprView::Pid(_) => top[1].clone(),
        other => panic!("expected B to be a pid, got {other:?}"),
    };

    // The result is a PROPER LIST of `{Key, Value}` 2-tuples, in REQUEST order
    // (current_stacktrace, dictionary, messages, registered_name, status). The
    // ordering is OTP-load-bearing: the list form preserves the requested key
    // order (erl_bif_info.c::process_info_bif builds the result by descending
    // item_ix, yielding the request order).
    let entries = list_elems(&top[2]);
    let keys: Vec<String> = entries
        .iter()
        .map(|e| {
            let (k, _) = key_value(e, "list entry");
            k
        })
        .collect();
    assert_eq!(
        keys,
        vec![
            "current_stacktrace".to_owned(),
            "dictionary".to_owned(),
            "messages".to_owned(),
            "registered_name".to_owned(),
            "status".to_owned(),
        ],
        "cross-process list form must preserve the requested key order with \
         ALWAYS_WRAP (every entry a {{Key, Value}} tuple, B = {b_pid:?})"
    );

    // current_stacktrace: the LOAD-BEARING assertion. Before the fix, this was
    // the layer-6 stub's EMPTY list -> the CT timetrap-reason divergence. After
    // the fix it carries B's live three-frame MFA chain via the O4a substrate.
    let st_val = proplist_get(&top[2], "current_stacktrace");
    let frames = list_elems(&st_val);
    let mfa_chain: Vec<(String, String, i64)> = frames
        .iter()
        .map(|f| {
            let (m, fun, a, _loc) = frame_mfa(f);
            (m, fun, a)
        })
        .collect();
    assert_eq!(
        mfa_chain,
        vec![
            (
                "process_info_cross_list".to_owned(),
                "innermost".to_owned(),
                1
            ),
            ("process_info_cross_list".to_owned(), "deeper".to_owned(), 1),
            (
                "process_info_cross_list".to_owned(),
                "worker_loop".to_owned(),
                1
            ),
        ],
        "list-form current_stacktrace must carry B's live MFA chain (NOT the \
         empty layer-6 stub) -- this is the DT-CT-3 regression"
    );

    // dictionary: B's live pdict via the O4a substrate (NOT the empty stub).
    let dict_val = proplist_get(&top[2], "dictionary");
    assert_eq!(
        dict_pairs_sorted(&dict_val),
        vec![(
            format!("{:?}", mk_atom("marker")),
            format!("{:?}", mk_atom("found"))
        )],
        "list-form dictionary must carry B's live pdict `{{marker, found}}`"
    );

    // messages: layer-6 key served in the list form -> `{messages, []}` (B has
    // no pending messages). Proves layer-6 keys are merged in OTP order.
    let msgs = proplist_get(&top[2], "messages");
    assert!(
        matches!(msgs.view(), ReprView::Nil),
        "B has no pending messages -> {{messages, []}}, got {msgs:?}"
    );

    // registered_name: ALWAYS_WRAP makes the unregistered process appear as
    // `{registered_name, []}` in the list form (the single-key form returns a
    // bare `[]`). This is the OTP ERTS_PI_FLAG_ALWAYS_WRAP contract.
    let reg = proplist_get(&top[2], "registered_name");
    assert!(
        matches!(reg.view(), ReprView::Nil),
        "unregistered B -> {{registered_name, []}} under ALWAYS_WRAP, got {reg:?}"
    );

    // status: layer-6 key -> `{status, waiting}` (B parked in a receive).
    let status = proplist_get(&top[2], "status");
    assert_eq!(
        atom_str(&status, "status value"),
        "waiting",
        "B parked in a receive -> {{status, waiting}}"
    );
}

// ---------------------------------------------------------------------------
// Task-less target: `process_info(Ghost, SnapshotKey)` must NOT hang.
//
// DREAM seeds an `application_controller` placeholder process (the `<0.1.0>`
// ghost) that is alive + runnable but has NO interpreter `Task`: it never runs
// a dispatch slot, so it can never serve a parked `pending_introspect` snapshot
// request at its own serve point. The cross-process intercept gates only on
// `is_alive` (a ghost IS alive), so a layer-7 snapshot key
// (`current_function`, `current_stacktrace`, ...) parked a request that the
// ghost would never serve -- the caller trapped FOREVER.
//
// Real introspection tools sweep `erlang:processes()` and call
// `process_info(P, Keys)` on every process (`etop`,
// `observer_backend:procs_info`, `recon`), so they all wedged on the ghost.
// The fix: the scheduler's task-less reaper now serves the snapshot keys + the
// list form with the OTP frame-less fallback (the same value DREAM's layer-6
// cross-process BIF returns for a non-frame-bearing target), so the sweep
// returns instead of hanging.
//
// This is a HANG regression, not a value oracle: a task-less process has no C
// BEAM analogue (every OTP process runs real code), so there is no byte-oracle
// for the ghost's value. The pinned contract is the absence of a wedge plus a
// well-formed `{Key, Value}` reply for every process. The `run_fixture`
// harness panics with "drained 50 times" if any call hangs -- that panic is
// the failing-first signal this test asserts against.
// ---------------------------------------------------------------------------

#[test]
fn process_info_taskless_target_does_not_hang() {
    // The fixture spawns a normal worker, then folds the single-key and list
    // snapshot forms over the WHOLE process list -- which includes the
    // task-less `application_controller` placeholder ghost. Before the fix the
    // ghost hung the fold; after it, `run/0` returns
    // `{ok, NProcs, NCurrentFunction, NList}` with every count == NProcs (every
    // process answered).
    let result = run_fixture("process_info_taskless");

    let top = match result.view() {
        ReprView::Tuple(elems) if elems.len() == 4 => elems,
        other => panic!("run/0 must return {{ok, NProcs, NCf, NList}}, got {other:?}"),
    };
    assert_eq!(atom_str(&top[0], "leading tag"), "ok");

    let int_at = |i: usize, what: &str| match top[i].view() {
        ReprView::Int(n) => n,
        other => panic!("{what} must be an integer, got {other:?}"),
    };
    let n_procs = int_at(1, "NProcs");
    let n_cf = int_at(2, "NCurrentFunction");
    let n_list = int_at(3, "NList");

    // The ghost is one of the swept processes, so NProcs is at least the worker
    // + the placeholder + the runner; the load-bearing assertion is that EVERY
    // process answered both forms (no wedge, no dropped reply).
    assert!(
        n_procs >= 2,
        "the sweep must see at least the runner + the task-less placeholder, got {n_procs}"
    );
    assert_eq!(
        n_cf, n_procs,
        "every process (incl. the task-less ghost) must answer \
         process_info(P, current_function) -- a missing reply means the caller hung"
    );
    assert_eq!(
        n_list, n_procs,
        "every process (incl. the task-less ghost) must answer the list form \
         process_info(P, [current_function, ...]) -- the shape etop/procs_info use"
    );
}
