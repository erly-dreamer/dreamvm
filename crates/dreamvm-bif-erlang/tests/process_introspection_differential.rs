//! Differential sweep of the process / spawn / fun introspection BIFs against
//! OTP 29.0.5 (`mise exec erlang -- escript`, the `mise.toml`-pinned oracle).
//!
//! The runtime VALUES of these BIFs are environment-dependent (heap sizes,
//! reduction counts, pids), so this battery pins the SHAPES and INVARIANTS the
//! OTP probe established, not the exact numbers:
//!
//!   - `erlang:fun_info/1` -- the exact key SET + ORDER per fun type (local vs
//!     external `fun M:F/A`), and the `undefined`-drop rule. OTP builds the
//!     proplist in `erts/preloaded/src/erlang.erl::fun_info/1` by folding a
//!     fixed key list through `fun_info/2` and PREPENDING each surviving pair.
//!   - `erlang:process_flag/2` -- the PRIOR-value-return contract, plus the
//!     `max_heap_size` integer-and-map forms (prior value is always the 4-key
//!     map `#{error_logger, include_shared_binaries, kill, size}`).
//!   - `erlang:spawn_opt/{2,4}` -- the return SHAPE: a bare pid without
//!     `monitor`, and `{Pid, Ref}` with the bare `monitor` atom OR the
//!     `{monitor, List}` tuple form.
//!   - `erlang:process_info(Pid, garbage_collection)` -- the proplist key ORDER
//!     (`[max_heap_size, min_bin_vheap_size, min_heap_size, fullsweep_after,
//!     minor_gcs]`), which OTP fixes via its CONS-order in `erl_bif_info.c`.
//!
//! OTP probe outputs are quoted inline at each assertion so the next reader can
//! see the oracle without re-running escript. Method per ADR 0008.
//!
//! The process-aware BIFs are driven through the `ProcessBifTable`, matching
//! the established `process_bifs.rs` pattern.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{ProcessBifTable, process_info_single_key};
use dreamvm_process::{ProcessStatus, ProcessTable, SpawnOpts};
use dreamvm_term::{FunClosure, FunKind, Pid, ReprOwned, ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}

fn atom_term(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom"))
}

fn atom_idx(name: &str) -> dreamvm_term::AtomIndex {
    let tmp = AtomTable::default();
    tmp.intern(name).expect("intern")
}

fn make_table() -> ProcessTable {
    ProcessTable::new(Arc::new(AtomTable::default()))
}

fn spawn_in(table: &mut ProcessTable) -> Pid {
    let pid = table.spawn(SpawnOpts::default());
    table.resident_pid(&pid).expect("spawned pid is resident")
}

/// Drive a `wants_process` BIF through the `ProcessBifTable`.
fn call_proc(
    bif_table: &ProcessBifTable,
    func: &str,
    arity: u32,
    caller: &Pid,
    args: &[Term],
    table: &mut ProcessTable,
) -> Result<Term, dreamvm_error::Exception> {
    let idx = bif_table
        .lookup("erlang", func, arity)
        .unwrap_or_else(|| panic!("erlang:{func}/{arity} not in ProcessBifTable"));
    bif_table
        .dispatch(
            idx,
            caller,
            args,
            &mut dreamvm_process::ResidentOps::bind(table, None),
        )
        .into_sync_result()
}

fn call_fun_info(arity: u32, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    let bif_table = ProcessBifTable::new();
    let mut table = make_table();
    let caller = spawn_in(&mut table);
    call_proc(&bif_table, "fun_info", arity, &caller, args, &mut table)
}

/// Collect a proper list of `{Key, Value}` 2-tuples into a `Vec<(key_name, value)>`.
fn proplist_pairs(term: &Term) -> Vec<(String, Term)> {
    let mut out = Vec::new();
    let mut cur = term.clone();
    while let ReprView::Cons(h, t) = cur.view() {
        match h.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                let key = match elems[0].view() {
                    ReprView::Atom(a) => a.atom().as_str().to_owned(),
                    other => panic!("proplist key must be an atom, got {other:?}"),
                };
                out.push((key, elems[1].clone()));
            }
            other => panic!("proplist element must be a 2-tuple, got {other:?}"),
        }
        cur = t.clone();
    }
    assert!(
        matches!(cur.view(), ReprView::Nil),
        "expected a proper list, got improper tail"
    );
    out
}

fn keys(pairs: &[(String, Term)]) -> Vec<&str> {
    pairs.iter().map(|(k, _)| k.as_str()).collect()
}

// ---------------------------------------------------------------------------
// Fun fixtures (local closure + external `fun M:F/A`)
// ---------------------------------------------------------------------------

fn local_fun() -> Term {
    Term::fun(FunClosure {
        module: atom_idx("mymod"),
        function: atom_idx("-fun-0-"),
        arity: 1,
        fun_label: 7,
        env: vec![],
        index: 3,
        old_index: 3,
        old_uniq: 99,
        new_uniq: None,
        kind: FunKind::Local,
        creator: None,
    })
}

fn external_fun() -> Term {
    Term::fun(FunClosure {
        module: atom_idx("lists"),
        function: atom_idx("map"),
        arity: 2,
        fun_label: u32::MAX,
        env: vec![],
        index: 0,
        old_index: 0,
        old_uniq: 0,
        new_uniq: None,
        kind: FunKind::External,
        creator: None,
    })
}

// ---------------------------------------------------------------------------
// erlang:fun_info/1 -- key set + order per fun type
// ---------------------------------------------------------------------------

// OTP 29.0.5 probe (local fun, no resolvable md5):
//   erlang:fun_info(fun(X) -> X+1 end) ->
//     [{pid,<0.0.0>},{module,_},{new_index,0},{new_uniq,<<...>>},
//      {index,0},{uniq,_},{name,_},{arity,1},{env,[]},{type,local}]
//
// OTP builds this by folding [type,env,arity,name,uniq,index,new_uniq,
// new_index,module,pid] and PREPENDING each non-undefined pair, so the
// observable order is the reverse of that list (with undefined entries
// dropped).
//
// `pid` is ALWAYS defined for local funs (OTP `erl_bif_info.c` returns
// `erts_init_process_id` == <0.0.0>), so it always appears.
// `new_uniq` is the module MD5 -- our unit-test fixture has `None` so it
// drops. The surviving local order is therefore:
// [pid, module, new_index, index, uniq, name, arity, env, type].
#[test]
fn fun_info_1_local_key_order_drops_undefined() {
    use dreamvm_term::ReprView;

    let pairs = proplist_pairs(&call_fun_info(1, &[local_fun()]).expect("fun_info/1 local"));
    assert_eq!(
        keys(&pairs),
        vec![
            "pid",
            "module",
            "new_index",
            "index",
            "uniq",
            "name",
            "arity",
            "env",
            "type",
        ],
        "fun_info/1 local: prepend-fold order with undefined (new_uniq) dropped; pid always <0.0.0>"
    );

    // Spot-check the values that are load-bearing.
    let map: std::collections::HashMap<_, _> = pairs.into_iter().collect();
    assert_eq!(map["type"], atom_term("local"));
    assert_eq!(map["module"], atom_term("mymod"));
    assert_eq!(map["name"], atom_term("-fun-0-"));
    assert_eq!(map["arity"], int(1));
    assert_eq!(map["index"], int(3));
    assert_eq!(map["new_index"], int(3));
    assert_eq!(map["uniq"], int(99));
    assert_eq!(map["env"], Term::nil());
    // `pid` must be the init PID <0.0.0> (OTP erts_init_process_id).
    let pid_inner = match map["pid"].view() {
        ReprView::Pid(p) => p.to_erly().clone(),
        other => panic!("pid must be a Pid term, got {other:?}"),
    };
    assert_eq!(pid_inner.id(), 0, "init pid id");
    assert_eq!(pid_inner.serial(), 0, "init pid serial");
    assert_eq!(pid_inner.node().as_str(), "nonode@nohost", "init pid node");
    // `refc` is NOT in OTP's fun_info/1 key list even though fun_info/2 answers it.
    assert!(
        !map.contains_key("refc"),
        "fun_info/1 must not include refc (absent from OTP's /1 key list)"
    );
}

// OTP 29.0.5 probe (external `fun lists:map/2`):
//   erlang:fun_info(fun lists:map/2) ->
//     [{module,lists},{name,map},{arity,2},{env,[]},{type,external}]
//
// Every local-only key (pid/index/uniq/new_index/new_uniq) is `undefined`
// for an external fun and drops out.
#[test]
fn fun_info_1_external_key_order_is_five_keys() {
    let pairs = proplist_pairs(&call_fun_info(1, &[external_fun()]).expect("fun_info/1 external"));
    assert_eq!(
        keys(&pairs),
        vec!["module", "name", "arity", "env", "type"],
        "fun_info/1 external: only the always-defined keys survive"
    );
    let map: std::collections::HashMap<_, _> = pairs.into_iter().collect();
    assert_eq!(map["type"], atom_term("external"));
    assert_eq!(map["module"], atom_term("lists"));
    assert_eq!(map["name"], atom_term("map"));
    assert_eq!(map["arity"], int(2));
    assert_eq!(map["env"], Term::nil());
}

// fun_info/1 on a non-fun is badarg (OTP `fun_info(Fun) -> badarg_with_info`).
#[test]
fn fun_info_1_non_fun_is_badarg() {
    let err = call_fun_info(1, &[int(42)]).unwrap_err();
    assert_eq!(err.value, atom_term("badarg"));
}

// ---------------------------------------------------------------------------
// erlang:fun_info/2 pid -- OTP always returns <0.0.0> for local funs
// ---------------------------------------------------------------------------

// OTP 29.0.5 probe:
//   F = fun() -> ok end,
//   erlang:fun_info(F, pid) -> {pid, <0.0.0>}
//
// OTP `erl_bif_info.c` line 3943-3946:
//   case am_pid:
//     val = is_local_fun(funp) ? erts_init_process_id : am_undefined;
//
// `erts_init_process_id` is the PID of the OTP `init` process, always
// `<0.0.0>` (nonode@nohost, num=0, serial=0, creation=0) in standard OTP.
// DREAM must return the same constant for ALL local funs regardless of which
// process created the fun, and regardless of whether `creator` is populated.
// Returning the actual creating process PID is the wrong behaviour.
#[test]
fn fun_info_2_pid_is_always_init_pid_for_local_funs() {
    use dreamvm_term::ReprView;

    // Local fun with no creator -- still must return <0.0.0>.
    let result = call_fun_info(2, &[local_fun(), atom_term("pid")]).expect("fun_info/2 pid");
    // Shape: {pid, <0.0.0>}
    let elems = match result.view() {
        ReprView::Tuple(e) if e.len() == 2 => e.to_vec(),
        other => panic!("expected {{pid, PidTerm}}, got {other:?}"),
    };
    assert_eq!(
        elems[0],
        atom_term("pid"),
        "first element must be the key atom `pid`"
    );
    let pid_val = match elems[1].view() {
        ReprView::Pid(p) => p,
        other => panic!("fun_info/2 pid must return a Pid term, got {other:?}"),
    };
    // OTP <0.0.0>: nonode@nohost, id=0, serial=0, creation=0.
    let inner = pid_val.to_erly();
    assert_eq!(inner.id(), 0, "init pid id must be 0");
    assert_eq!(inner.serial(), 0, "init pid serial must be 0");
    assert_eq!(
        inner.node().as_str(),
        "nonode@nohost",
        "init pid node must be nonode@nohost"
    );
}

// External funs return `undefined` for the pid key -- not the init pid.
#[test]
fn fun_info_2_pid_is_undefined_for_external_funs() {
    let result = call_fun_info(2, &[external_fun(), atom_term("pid")]).expect("fun_info/2 pid ext");
    let elems = match result.view() {
        ReprView::Tuple(e) if e.len() == 2 => e.to_vec(),
        other => panic!("expected {{pid, _}}, got {other:?}"),
    };
    assert_eq!(elems[0], atom_term("pid"));
    assert_eq!(
        elems[1],
        atom_term("undefined"),
        "external fun pid must be undefined"
    );
}

// ---------------------------------------------------------------------------
// erlang:process_flag/2 -- PRIOR value return contract
// ---------------------------------------------------------------------------

// OTP 29.0.5 probe:
//   process_flag(trap_exit, true)  -> false   (default)
//   process_flag(trap_exit, false) -> true    (the value just set)
// The BIF returns the PRIOR value, never the new one.
#[test]
fn process_flag_trap_exit_returns_prior() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    let prior1 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("trap_exit"), atom_term("true")],
        &mut pt,
    )
    .expect("process_flag trap_exit true");
    assert_eq!(prior1, atom_term("false"), "default trap_exit is false");

    let prior2 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("trap_exit"), atom_term("false")],
        &mut pt,
    )
    .expect("process_flag trap_exit false");
    assert_eq!(
        prior2,
        atom_term("true"),
        "prior must be the value just set"
    );
}

// OTP 29.0.5 probe:
//   process_flag(priority, high)   -> normal  (default)
//   process_flag(priority, normal) -> high
#[test]
fn process_flag_priority_returns_prior() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    let prior1 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("priority"), atom_term("high")],
        &mut pt,
    )
    .expect("process_flag priority high");
    assert_eq!(prior1, atom_term("normal"), "default priority is normal");

    let prior2 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("priority"), atom_term("normal")],
        &mut pt,
    )
    .expect("process_flag priority normal");
    assert_eq!(prior2, atom_term("high"));
}

// OTP 29.0.5 probe:
//   process_flag(message_queue_data, off_heap) -> on_heap   (default)
//   process_flag(message_queue_data, on_heap)  -> off_heap
#[test]
fn process_flag_message_queue_data_returns_prior() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    let prior1 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("message_queue_data"), atom_term("off_heap")],
        &mut pt,
    )
    .expect("mqd off_heap");
    assert_eq!(
        prior1,
        atom_term("on_heap"),
        "default message_queue_data is on_heap"
    );

    let prior2 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("message_queue_data"), atom_term("on_heap")],
        &mut pt,
    )
    .expect("mqd on_heap");
    assert_eq!(prior2, atom_term("off_heap"));
}

// OTP 29.0.5 probe (async_dist is OTP 26+; a valid flag must STORE + return the
// prior bool, never raise):
//   process_flag(async_dist, true)  -> false   (default)
//   process_flag(async_dist, false) -> true
#[test]
fn process_flag_async_dist_returns_prior() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    let prior1 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("async_dist"), atom_term("true")],
        &mut pt,
    )
    .expect("process_flag async_dist true must not raise");
    assert_eq!(prior1, atom_term("false"), "default async_dist is false");

    let prior2 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("async_dist"), atom_term("false")],
        &mut pt,
    )
    .expect("process_flag async_dist false must not raise");
    assert_eq!(prior2, atom_term("true"));
}

// OTP 29.0.5 probe: process_flag(fullsweep_after, 5) -> 65535 (default MAX_GEN_GCS).
#[test]
fn process_flag_fullsweep_after_default_is_65535() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);
    let prior = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("fullsweep_after"), int(5)],
        &mut pt,
    )
    .expect("fullsweep_after");
    assert_eq!(prior, int(65535), "OTP default fullsweep_after is 65535");
}

// Bad flag values raise badarg (OTP).
//   process_flag(priority, bogus)   -> badarg
//   process_flag(trap_exit, perhaps)-> badarg
//   process_flag(nonexistent, true) -> badarg
//   process_flag(max_heap_size, -1) -> badarg
#[test]
fn process_flag_bad_values_are_badarg() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    for (flag, val) in [
        ("priority", atom_term("bogus")),
        ("trap_exit", atom_term("perhaps")),
        ("message_queue_data", atom_term("sideways")),
    ] {
        let err =
            call_proc(&bt, "process_flag", 2, &p, &[atom_term(flag), val], &mut pt).unwrap_err();
        assert_eq!(
            err.value,
            atom_term("badarg"),
            "process_flag({flag}, bad) must be badarg"
        );
    }

    let err = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("nonexistent"), atom_term("true")],
        &mut pt,
    )
    .unwrap_err();
    assert_eq!(err.value, atom_term("badarg"), "unknown flag is badarg");

    let err = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("max_heap_size"), int(-1)],
        &mut pt,
    )
    .unwrap_err();
    assert_eq!(
        err.value,
        atom_term("badarg"),
        "negative max_heap_size is badarg"
    );
}

// ---------------------------------------------------------------------------
// erlang:process_flag(max_heap_size, _) -- integer + map forms, map prior value
// ---------------------------------------------------------------------------

/// Materialise a `max_heap_size` map term into a sorted Vec<(key, value)>.
fn map_pairs(term: &Term) -> Vec<(String, Term)> {
    match term.view() {
        ReprView::Map(m) => {
            let mut v: Vec<(String, Term)> = m
                .iter()
                .map(|pair| {
                    let (k, val) = pair;
                    match k.view() {
                        ReprView::Atom(a) => (a.atom().as_str().to_owned(), val.clone()),
                        other => panic!("map key must be atom, got {other:?}"),
                    }
                })
                .collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        }
        other => panic!("expected a map, got {other:?}"),
    }
}

// OTP 29.0.5 probe: the PRIOR value of max_heap_size is ALWAYS the 4-key map
//   #{error_logger => true, include_shared_binaries => false,
//     kill => true, size => 0}
// even when the flag was set / is being set via the integer form.
//
//   process_flag(max_heap_size, 0)    -> #{... size => 0}  (default, disabled)
//   process_flag(max_heap_size, 1000) -> #{... size => 0}  (prior was disabled)
#[test]
fn process_flag_max_heap_size_integer_form_prior_is_4key_map() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    let prior0 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("max_heap_size"), int(0)],
        &mut pt,
    )
    .expect("max_heap_size 0");
    let pairs = map_pairs(&prior0);
    assert_eq!(
        keys(&pairs),
        vec!["error_logger", "include_shared_binaries", "kill", "size"],
        "max_heap_size prior must be the OTP 4-key map (include_shared_binaries present)"
    );
    let m: std::collections::HashMap<_, _> = pairs.into_iter().collect();
    assert_eq!(m["size"], int(0), "default max_heap_size is 0 (disabled)");
    assert_eq!(m["kill"], atom_term("true"));
    assert_eq!(m["error_logger"], atom_term("true"));
    assert_eq!(m["include_shared_binaries"], atom_term("false"));

    // Setting a non-zero integer: prior is still the disabled (size=>0) map.
    let prior1 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("max_heap_size"), int(1000)],
        &mut pt,
    )
    .expect("max_heap_size 1000");
    let m1: std::collections::HashMap<_, _> = map_pairs(&prior1).into_iter().collect();
    assert_eq!(
        m1["size"],
        int(0),
        "prior to the 1000 set, the limit was disabled"
    );
}

// OTP 29.0.5 probe (map form round-trip):
//   process_flag(max_heap_size, #{size=>2000, kill=>false, error_logger=>true})
//     -> #{... kill => true, size => 1000}   (the previously-set int form)
//   process_flag(max_heap_size, 0)
//     -> #{... kill => false, size => 2000}  (the map we just set, preserved)
#[test]
fn process_flag_max_heap_size_map_form_round_trips() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    // Seed a known integer limit (kill/error_logger default to true).
    call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("max_heap_size"), int(1000)],
        &mut pt,
    )
    .expect("seed 1000");

    // Set the map form; the prior must reflect the seeded integer (size 1000, kill true).
    let map_arg = Term::map_from_pairs(vec![
        (atom_term("size"), int(2000)),
        (atom_term("kill"), atom_term("false")),
        (atom_term("error_logger"), atom_term("true")),
    ]);
    let prior_map = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("max_heap_size"), map_arg],
        &mut pt,
    )
    .expect("set map form");
    let pm: std::collections::HashMap<_, _> = map_pairs(&prior_map).into_iter().collect();
    assert_eq!(pm["size"], int(1000), "prior size was the seeded integer");
    assert_eq!(
        pm["kill"],
        atom_term("true"),
        "prior kill was the integer-form default"
    );

    // Now disable; the prior must reflect the map we just set (size 2000, kill false).
    let prior_after_map = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("max_heap_size"), int(0)],
        &mut pt,
    )
    .expect("disable");
    let am: std::collections::HashMap<_, _> = map_pairs(&prior_after_map).into_iter().collect();
    assert_eq!(am["size"], int(2000), "the map's size must round-trip");
    assert_eq!(
        am["kill"],
        atom_term("false"),
        "the map's kill=false must round-trip"
    );
    assert_eq!(am["error_logger"], atom_term("true"));
    assert_eq!(am["include_shared_binaries"], atom_term("false"));
}

// ---------------------------------------------------------------------------
// erlang:spawn_opt/{2,4} -- return SHAPE
// ---------------------------------------------------------------------------

fn assert_is_pid(t: &Term) {
    assert!(
        matches!(t.view(), ReprView::Pid(_)),
        "expected a bare pid, got {t:?}"
    );
}

fn assert_pid_ref_pair(t: &Term) {
    match t.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            assert!(
                matches!(elems[0].view(), ReprView::Pid(_)),
                "elem 0 must be a pid"
            );
            assert!(
                matches!(elems[1].view(), ReprView::Ref(_)),
                "elem 1 must be a ref"
            );
        }
        other => panic!("expected {{Pid, Ref}}, got {other:?}"),
    }
}

fn zero_arity_fun() -> Term {
    Term::fun(FunClosure {
        module: atom_idx("mymod"),
        function: atom_idx("-spawned-0-"),
        arity: 0,
        fun_label: 1,
        env: vec![],
        index: 0,
        old_index: 0,
        old_uniq: 0,
        new_uniq: None,
        kind: FunKind::Local,
        creator: None,
    })
}

// OTP 29.0.5 probe:
//   spawn_opt(F, [])         -> <0.84.0>            (bare pid)
//   spawn_opt(F, [monitor])  -> {<0.85.0>, #Ref<>}  (pid+ref pair)
#[test]
fn spawn_opt_2_return_shape_bare_pid_vs_monitor_pair() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    let bare = call_proc(
        &bt,
        "spawn_opt",
        2,
        &p,
        &[zero_arity_fun(), Term::nil()],
        &mut pt,
    )
    .expect("spawn_opt/2 []");
    assert_is_pid(&bare);

    let monitored = call_proc(
        &bt,
        "spawn_opt",
        2,
        &p,
        &[
            zero_arity_fun(),
            Term::cons(atom_term("monitor"), Term::nil()),
        ],
        &mut pt,
    )
    .expect("spawn_opt/2 [monitor]");
    assert_pid_ref_pair(&monitored);
}

// `process_info(Child, initial_call)` for a fun spawn must be `{erlang,
// apply, 2}` -- NOT the closure's own `{Mod, '-fun-name-', 0}`.
//
// OTP 29.0.5 probe:
//   P = spawn(fun() -> receive stop -> ok end end),
//   process_info(P, initial_call) -> {initial_call, {erlang, apply, 2}}
//
// OTP lowers `spawn(F)` / `spawn_opt(F, _)` -> `spawn(erlang, apply, [F, []])`
// and records `{erlang, apply, 2}` in `rp->u.initial`
// (`erl_bif_info.c::ERTS_PI_IX_INITIAL_CALL`). recon / observer_cli / the
// shell's `i()` read this to identify a process; the earlier DREAM divergence
// surfaced the closure's lowered `{Mod, '-spawned-0-', 0}` instead, which would
// mislabel every fun-spawned worker in those tools. `spawn/3` (an explicit MFA)
// still reports the literal `{M, F, A}` -- covered by `process_bifs.rs`.
#[test]
fn process_info_initial_call_for_fun_spawn_is_erlang_apply_2() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    let child = call_proc(
        &bt,
        "spawn_opt",
        2,
        &p,
        &[zero_arity_fun(), Term::nil()],
        &mut pt,
    )
    .expect("spawn_opt/2 []");
    assert_is_pid(&child);

    let res = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[child.clone(), atom_term("initial_call")],
        &mut pt,
    )
    .expect("process_info initial_call must not raise");

    // {initial_call, {erlang, apply, 2}}
    match res.into_repr_owned() {
        ReprOwned::Tuple(outer) if outer.len() == 2 => {
            assert_eq!(outer[0], atom_term("initial_call"));
            match outer[1].view() {
                ReprView::Tuple(mfa) if mfa.len() == 3 => {
                    assert_eq!(mfa[0], atom_term("erlang"), "module must be erlang");
                    assert_eq!(mfa[1], atom_term("apply"), "function must be apply");
                    assert_eq!(mfa[2], int(2), "arity must be 2 (apply/2)");
                }
                other => panic!("initial_call value must be {{erlang, apply, 2}}, got {other:?}"),
            }
        }
        other => panic!("expected {{initial_call, MFA}}, got {other:?}"),
    }
}

// OTP 29.0.5 probe:
//   spawn_opt(F, [{monitor, [{alias, demonitor}]}]) -> {<0.87.0>, #Ref<>}
//   spawn_opt(F, [{monitor, []}])                   -> {Pid, Ref}
// The `{monitor, List}` tuple form must ALSO flip the return to {Pid, Ref}.
// (This was the spawn_opt divergence: only the bare `monitor` atom was honoured.)
#[test]
fn spawn_opt_2_monitor_tuple_form_returns_pid_ref() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    let opts_empty = Term::cons(
        Term::tuple(vec![atom_term("monitor"), Term::nil()]),
        Term::nil(),
    );
    let r1 = call_proc(
        &bt,
        "spawn_opt",
        2,
        &p,
        &[zero_arity_fun(), opts_empty],
        &mut pt,
    )
    .expect("spawn_opt/2 [{monitor, []}]");
    assert_pid_ref_pair(&r1);

    let opts_alias = Term::cons(
        Term::tuple(vec![
            atom_term("monitor"),
            Term::cons(
                Term::tuple(vec![atom_term("alias"), atom_term("demonitor")]),
                Term::nil(),
            ),
        ]),
        Term::nil(),
    );
    let r2 = call_proc(
        &bt,
        "spawn_opt",
        2,
        &p,
        &[zero_arity_fun(), opts_alias],
        &mut pt,
    )
    .expect("spawn_opt/2 [{monitor, [{alias, demonitor}]}]");
    assert_pid_ref_pair(&r2);
}

// OTP 29.0.5 probe:
//   spawn_opt(erlang, apply, [F, []], [monitor]) -> {<0.89.0>, #Ref<>}
//   spawn_opt(M, F, A, [])                       -> bare pid
//   spawn_opt(M, F, A, [{monitor, []}])          -> {Pid, Ref}
#[test]
fn spawn_opt_4_return_shape() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    let mfa = |opts: Term| -> [Term; 4] {
        [
            atom_term("erlang"),
            atom_term("apply"),
            Term::cons(zero_arity_fun(), Term::nil()),
            opts,
        ]
    };

    let bare =
        call_proc(&bt, "spawn_opt", 4, &p, &mfa(Term::nil()), &mut pt).expect("spawn_opt/4 []");
    assert_is_pid(&bare);

    let monitored = call_proc(
        &bt,
        "spawn_opt",
        4,
        &p,
        &mfa(Term::cons(atom_term("monitor"), Term::nil())),
        &mut pt,
    )
    .expect("spawn_opt/4 [monitor]");
    assert_pid_ref_pair(&monitored);

    let tuple_mon = Term::cons(
        Term::tuple(vec![atom_term("monitor"), Term::nil()]),
        Term::nil(),
    );
    let r = call_proc(&bt, "spawn_opt", 4, &p, &mfa(tuple_mon), &mut pt)
        .expect("spawn_opt/4 [{monitor, []}]");
    assert_pid_ref_pair(&r);
}

// ---------------------------------------------------------------------------
// erlang:process_info(Pid, garbage_collection) -- proplist key ORDER
// ---------------------------------------------------------------------------

// OTP 29.0.5 probe:
//   process_info(self(), garbage_collection) ->
//     {garbage_collection,
//      [{max_heap_size, #{...}}, {min_bin_vheap_size, _}, {min_heap_size, _},
//       {fullsweep_after, _}, {minor_gcs, _}]}
//
// The CONS-order in erl_bif_info.c fixes the observable proplist order; an
// ascending order was the divergence. The inner list keys must appear in
// exactly this order.
#[test]
fn process_info_garbage_collection_key_order() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);
    let p_term = Term::pid(p.clone());

    let res = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term, atom_term("garbage_collection")],
        &mut pt,
    )
    .expect("process_info garbage_collection");

    // Outer shape: {garbage_collection, List}.
    let inner = match res.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(elems[0], atom_term("garbage_collection"));
            elems[1].clone()
        }
        other => panic!("expected {{garbage_collection, List}}, got {other:?}"),
    };

    let pairs = proplist_pairs(&inner);
    assert_eq!(
        keys(&pairs),
        vec![
            "max_heap_size",
            "min_bin_vheap_size",
            "min_heap_size",
            "fullsweep_after",
            "minor_gcs",
        ],
        "OTP fixes this key order via CONS-order in erl_bif_info.c"
    );

    // max_heap_size value must be the 4-key map.
    let m: std::collections::HashMap<_, _> = pairs.into_iter().collect();
    let mhs = map_pairs(&m["max_heap_size"]);
    assert_eq!(
        keys(&mhs),
        vec!["error_logger", "include_shared_binaries", "kill", "size"],
        "max_heap_size value is the 4-key map"
    );
}

// ---------------------------------------------------------------------------
// erlang:process_info(Pid, garbage_collection_info) -- the recon/observer key
// ---------------------------------------------------------------------------

/// `process_info(Pid, garbage_collection_info)` must return the OTP 11-key
/// proplist (not the old `not_implemented` sentinel). `recon:info/2` and
/// `observer_cli` read this key; an atom value would mis-render every process
/// row in those tools.
///
/// OTP 29.0.5 probe (`erl -noshell -eval 'process_info(self(),
/// garbage_collection_info)'`):
///
/// ```text
/// {garbage_collection_info,[{old_heap_block_size,0},
///                          {heap_block_size,6772},
///                          {mbuf_size,0},
///                          {recent_size,3998},
///                          {stack_size,61},
///                          {old_heap_size,0},
///                          {heap_size,6708},
///                          {bin_vheap_size,92},
///                          {bin_vheap_block_size,98315},
///                          {bin_old_vheap_size,0},
///                          {bin_old_vheap_block_size,196630}]}
/// ```
///
/// The values are runtime-dependent; this pins the OTP key SET + ORDER (which
/// OTP fixes via the `tags[]` array in `erl_gc.c::erts_process_gc_info`) and
/// the non-negative-integer invariant on each value.
#[test]
fn process_info_garbage_collection_info_otp_key_order() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);
    let p_term = Term::pid(p.clone());

    let res = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term, atom_term("garbage_collection_info")],
        &mut pt,
    )
    .expect("process_info garbage_collection_info");

    let inner = match res.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(elems[0], atom_term("garbage_collection_info"));
            elems[1].clone()
        }
        other => panic!("expected {{garbage_collection_info, List}}, got {other:?}"),
    };

    let pairs = proplist_pairs(&inner);
    assert_eq!(
        keys(&pairs),
        vec![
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
        ],
        "OTP fixes this order via the tags[] array in erl_gc.c"
    );

    // Every value is a non-negative integer (the invariant recon relies on).
    for (k, v) in &pairs {
        match v.view() {
            ReprView::Int(n) => assert!(n >= 0, "gc_info `{k}` must be >= 0, got {n}"),
            other => panic!("gc_info `{k}` must be an integer, got {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// recon-style sweep: process_info on every deep key must never hang or badarg
// ---------------------------------------------------------------------------

/// The `recon`/`observer_cli` pattern is `[process_info(P, K) || P <-
/// processes(), K <- DeepKeys]`. A prior lane fixed a HANG on a task-less
/// process; this battery proves the full deep-key sweep returns an OTP-shaped
/// `{Key, Value}` tuple (or the documented bare-sentinel for `registered_name`)
/// for every key -- never a badarg, never a hang.
///
/// The keys are the union of the OTP `ERTS_PI_IX_*` set that production
/// debugging tools read. Values are runtime-dependent; this asserts the
/// SHAPE contract (always a 2-tuple whose head echoes the key, except
/// `registered_name` which OTP returns as bare `[]` when unregistered).
#[test]
fn process_info_deep_key_sweep_never_badargs_or_hangs() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);
    let p_term = Term::pid(p.clone());

    // The deep introspection key set recon/observer_cli/the shell's i() read.
    let deep_keys = [
        "binary",
        "monitors",
        "monitored_by",
        "links",
        "group_leader",
        "dictionary",
        "last_calls",
        "memory",
        "total_heap_size",
        "heap_size",
        "stack_size",
        "min_heap_size",
        "min_bin_vheap_size",
        "garbage_collection",
        "garbage_collection_info",
        "message_queue_len",
        "messages",
        "current_function",
        "current_location",
        "current_stacktrace",
        "initial_call",
        "status",
        "priority",
        "reductions",
        "trap_exit",
        "error_handler",
        "catchlevel",
        "backtrace",
        "magic_ref",
        "async_dist",
        "parent",
        "label",
        "max_heap_size",
        "message_queue_data",
        "fullsweep_after",
        "sequential_trace_token",
        "suspending",
        "trace",
        "priority_messages",
    ];

    for key_name in deep_keys {
        let res = call_proc(
            &bt,
            "process_info",
            2,
            &p,
            &[p_term.clone(), atom_term(key_name)],
            &mut pt,
        )
        .unwrap_or_else(|e| panic!("deep key `{key_name}` raised an exception: {e:?}"));

        match res.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert_eq!(
                    elems[0],
                    atom_term(key_name),
                    "deep key `{key_name}` tuple head must echo the key"
                );
            }
            // `registered_name` on an unregistered process is OTP-bare `[]`;
            // not in this list, but keep the arm honest for future additions.
            ReprView::Nil => {}
            other => panic!("deep key `{key_name}` must return a 2-tuple, got {other:?}"),
        }
    }

    // The `{dictionary, Key}` single-entry tuple-key form must also be safe.
    let dict_lookup = Term::tuple(vec![atom_term("dictionary"), atom_term("missing")]);
    let res = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term.clone(), dict_lookup.clone()],
        &mut pt,
    )
    .expect("`{dictionary, Key}` form must not raise");
    match res.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(elems[0], dict_lookup);
            assert_eq!(
                elems[1],
                atom_term("undefined"),
                "absent dictionary key is OTP `undefined`"
            );
        }
        other => panic!("expected {{{{dictionary, Key}}, undefined}}, got {other:?}"),
    }

    // The list-of-keys form (proc_lib crash-report path) over every deep key
    // must return a proper list of {Key, Value} tuples (ALWAYS_WRAP) -- and
    // not hang or badarg.
    let mut key_list = Term::nil();
    for key_name in deep_keys.iter().rev() {
        key_list = Term::cons(atom_term(key_name), key_list);
    }
    let list_res = call_proc(&bt, "process_info", 2, &p, &[p_term, key_list], &mut pt)
        .expect("list-of-keys form must not raise");
    let pairs = proplist_pairs(&list_res);
    assert_eq!(
        pairs.len(),
        deep_keys.len(),
        "list form returns one {{Key, Value}} per requested key (ALWAYS_WRAP)"
    );
}

// ---------------------------------------------------------------------------
// Hibernated process: current_function must be {erlang, hibernate, 3}
// ---------------------------------------------------------------------------

// OTP 29.0.5 probe:
//   Pid = spawn(fun() -> receive go -> hibernate(erlang, id, [ok]) end end),
//   Pid ! go,
//   timer:sleep(50),
//   process_info(Pid, current_function) -> {current_function, {erlang, hibernate, 3}}
//
// OTP sets `c_p->current = BIF_TRAP_EXPORT(3)` (bif.c hibernate_3) before
// suspending the process.  DREAM mirrors this by checking
// `ProcessStatus::Hibernated` in the cross-process `current_function` arm.
#[test]
fn process_info_hibernated_current_function_is_hibernate_3() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    // Spawn a target and manually put it into Hibernated status to simulate
    // the state the interpreter leaves after running erlang:hibernate/3.
    let target = spawn_in(&mut pt);
    pt.get_mut(&target).unwrap().status = ProcessStatus::Hibernated;

    let res = call_proc(
        &bt,
        "process_info",
        2,
        &caller,
        &[Term::pid(target.clone()), atom_term("current_function")],
        &mut pt,
    )
    .expect("process_info current_function on hibernated target must not raise");

    // Expected: {current_function, {erlang, hibernate, 3}}
    match res.into_repr_owned() {
        ReprOwned::Tuple(outer) if outer.len() == 2 => {
            assert_eq!(outer[0], atom_term("current_function"));
            match outer[1].clone().into_repr_owned() {
                ReprOwned::Tuple(mfa) if mfa.len() == 3 => {
                    assert_eq!(mfa[0], atom_term("erlang"), "module must be erlang");
                    assert_eq!(mfa[1], atom_term("hibernate"), "function must be hibernate");
                    assert_eq!(mfa[2], Term::from(3_i64), "arity must be 3");
                }
                other => panic!("inner value must be {{erlang, hibernate, 3}}, got {other:?}"),
            }
        }
        other => panic!("expected {{current_function, ...}} tuple, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// spawn_opt heap options: message_queue_data, max_heap_size, fullsweep_after
// ---------------------------------------------------------------------------

// OTP 29.0.5 probe:
//   Pid = spawn_opt(fun() -> receive after infinity -> ok end end,
//                   [{message_queue_data, off_heap}]),
//   {message_queue_data, off_heap} = process_info(Pid, message_queue_data).
//
//   Pid2 = spawn_opt(fun() -> receive after infinity -> ok end end,
//                    [{max_heap_size, 100000}]),
//   {max_heap_size, #{size := 100000, kill := true, error_logger := true}} =
//       process_info(Pid2, max_heap_size).
//
//   Pid3 = spawn_opt(fun() -> receive after infinity -> ok end end,
//                    [{fullsweep_after, 5}]),
//   {garbage_collection, GC} = process_info(Pid3, garbage_collection),
//   5 = proplists:get_value(fullsweep_after, GC).

/// `spawn_opt [{message_queue_data, off_heap}]` must produce a child whose
/// `message_queue_data` is `off_heap`.
#[test]
fn spawn_opt_message_queue_data_off_heap_applied() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    // Spawn via spawn_opt/4 with [{message_queue_data, off_heap}].
    let opts = Term::cons(
        Term::tuple(vec![atom_term("message_queue_data"), atom_term("off_heap")]),
        Term::nil(),
    );
    let child_term = call_proc(
        &bt,
        "spawn_opt",
        4,
        &caller,
        &[atom_term("erlang"), atom_term("apply"), Term::nil(), opts],
        &mut pt,
    )
    .expect("spawn_opt/4 [{message_queue_data, off_heap}] must not raise");
    let child_pid = match child_term.view() {
        ReprView::Pid(p) => p.clone(),
        _ => panic!("spawn_opt must return a pid, got {child_term:?}"),
    };

    // Check message_queue_data on the child.
    let res = call_proc(
        &bt,
        "process_info",
        2,
        &caller,
        &[Term::pid(child_pid), atom_term("message_queue_data")],
        &mut pt,
    )
    .expect("process_info message_queue_data must not raise");
    match res.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(elems[0], atom_term("message_queue_data"));
            assert_eq!(
                elems[1],
                atom_term("off_heap"),
                "off_heap spawn_opt must set message_queue_data to off_heap; \
                 OTP probe: process_info(Pid, message_queue_data) -> {{message_queue_data, off_heap}}"
            );
        }
        other => panic!("expected {{message_queue_data, _}} tuple, got {other:?}"),
    }
}

/// `spawn_opt [{max_heap_size, N}]` must produce a child whose
/// `max_heap_size` process flag reflects `N`.
#[test]
fn spawn_opt_max_heap_size_applied() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let opts = Term::cons(
        Term::tuple(vec![atom_term("max_heap_size"), Term::from(100_000_i64)]),
        Term::nil(),
    );
    let child_term = call_proc(
        &bt,
        "spawn_opt",
        4,
        &caller,
        &[atom_term("erlang"), atom_term("apply"), Term::nil(), opts],
        &mut pt,
    )
    .expect("spawn_opt/4 [{max_heap_size, 100000}]");
    let child_pid = match child_term.view() {
        ReprView::Pid(p) => p.clone(),
        _ => panic!("spawn_opt must return a pid"),
    };

    // process_info(Pid, max_heap_size) -> {max_heap_size, #{size => 100000, ...}}
    let res = call_proc(
        &bt,
        "process_info",
        2,
        &caller,
        &[Term::pid(child_pid.clone()), atom_term("max_heap_size")],
        &mut pt,
    )
    .expect("process_info max_heap_size");

    match res.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(elems[0], atom_term("max_heap_size"));
            // Value is a map #{size => N, kill => true, error_logger => true, ...}
            // Verify the `size` key is 100000.
            let map_pairs = proplist_from_map(&elems[1]);
            let size_val = map_pairs
                .iter()
                .find(|(k, _)| k == "size")
                .map(|(_, v)| v.clone())
                .expect("max_heap_size map must have a `size` key");
            assert_eq!(
                size_val,
                Term::from(100_000_i64),
                "OTP probe: max_heap_size map `size` key must equal the spawn_opt value"
            );
        }
        other => panic!("expected {{max_heap_size, Map}} tuple, got {other:?}"),
    }
}

/// `spawn_opt [{fullsweep_after, N}]` must produce a child whose
/// `garbage_collection` proplist reflects `fullsweep_after = N`.
#[test]
fn spawn_opt_fullsweep_after_applied() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    let opts = Term::cons(
        Term::tuple(vec![atom_term("fullsweep_after"), Term::from(5_i64)]),
        Term::nil(),
    );
    let child_term = call_proc(
        &bt,
        "spawn_opt",
        4,
        &caller,
        &[atom_term("erlang"), atom_term("apply"), Term::nil(), opts],
        &mut pt,
    )
    .expect("spawn_opt/4 [{fullsweep_after, 5}]");
    let child_pid = match child_term.view() {
        ReprView::Pid(p) => p.clone(),
        _ => panic!("spawn_opt must return a pid"),
    };

    let res = call_proc(
        &bt,
        "process_info",
        2,
        &caller,
        &[Term::pid(child_pid), atom_term("garbage_collection")],
        &mut pt,
    )
    .expect("process_info garbage_collection");

    let gc_pairs = match res.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(elems[0], atom_term("garbage_collection"));
            proplist_pairs(&elems[1])
        }
        other => panic!("expected {{garbage_collection, List}} tuple, got {other:?}"),
    };

    let fsa = gc_pairs
        .iter()
        .find(|(k, _)| k == "fullsweep_after")
        .map(|(_, v)| v.clone())
        .expect("garbage_collection must include fullsweep_after key");
    assert_eq!(
        fsa,
        Term::from(5_i64),
        "OTP probe: spawn_opt [{{fullsweep_after, 5}}] -> \
         process_info(Pid, garbage_collection) fullsweep_after = 5"
    );
}

/// Collect key-value pairs from a map term (Map or HamtMap) into a Vec.
/// Used to inspect `max_heap_size` map contents in tests.
fn proplist_from_map(map: &Term) -> Vec<(String, Term)> {
    let mut out = Vec::new();
    match map.view() {
        ReprView::Map(m) => {
            for (k, v) in m.iter() {
                let key = match k.view() {
                    ReprView::Atom(a) => a.atom().as_str().to_owned(),
                    other => format!("{other:?}"),
                };
                out.push((key, v.clone()));
            }
        }
        ReprView::HamtMap(h) => {
            for (k, v) in h.iter() {
                let key = match k.view() {
                    ReprView::Atom(a) => a.atom().as_str().to_owned(),
                    other => format!("{other:?}"),
                };
                out.push((key, v.clone()));
            }
        }
        other => panic!("expected a map term, got {other:?}"),
    }
    out
}

// ---------------------------------------------------------------------------
// min_bin_vheap_size default + floor clamp (OTP 29.0.5 probe)
// ---------------------------------------------------------------------------

// OTP 29.0.5: the default `min_bin_vheap_size` for a fresh process is 46422
// (`BIN_VH_MIN_SIZE = erts_next_heap_size(VH_DEFAULT_SIZE, 0)` where
// `VH_DEFAULT_SIZE = 32768`, giving 46422 on 64-bit OTP 29).
//
// Verified differentially:
//   process_info(self(), min_bin_vheap_size) -> {min_bin_vheap_size, 46422}
//   process_flag(min_bin_vheap_size, 0) -> 46422   (default prior value)
//   process_flag(min_bin_vheap_size, 100) stores 46422 (below floor is clamped)
//
// OTP source: `bif.c::process_flag_2` `am_min_bin_vheap_size`:
//   if (i < BIN_VH_MIN_SIZE) { BIF_P->min_vheap_size = BIN_VH_MIN_SIZE; }
//   else { BIF_P->min_vheap_size = erts_next_heap_size(i, 0); }
// `erl_init.c`: BIN_VH_MIN_SIZE = erts_next_heap_size(VH_DEFAULT_SIZE=32768, 0) = 46422.

/// The default `min_bin_vheap_size` for a freshly-spawned process must be 46422.
///
/// This is OTP's `BIN_VH_MIN_SIZE = erts_next_heap_size(VH_DEFAULT_SIZE=32768, 0) = 46422`.
/// DREAM was defaulting to `INITIAL_HEAP_SIZE` (233) which caused every
/// fresh process's `min_bin_vheap_size` readback to diverge from OTP.
#[test]
fn process_info_min_bin_vheap_size_default_is_otp_bin_vh_min_size() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);
    let p_term = Term::pid(p.clone());

    let res = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term, atom_term("min_bin_vheap_size")],
        &mut pt,
    )
    .expect("process_info min_bin_vheap_size must not raise");

    match res.into_repr_owned() {
        dreamvm_term::ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(elems[0], atom_term("min_bin_vheap_size"));
            // OTP 29.0.5 probe: the default is 46422 (BIN_VH_MIN_SIZE).
            // DREAM was returning 233 (INITIAL_HEAP_SIZE) -- divergence.
            assert_eq!(
                elems[1],
                int(dreamvm_gc::BIN_VH_MIN_SIZE as i64),
                "default min_bin_vheap_size must be BIN_VH_MIN_SIZE (46422); \
                 OTP probe: process_info(self(), min_bin_vheap_size) -> \
                 {{min_bin_vheap_size, 46422}}"
            );
        }
        other => panic!("expected {{min_bin_vheap_size, N}}, got {other:?}"),
    }
}

/// `process_flag(min_bin_vheap_size, N)` prior value is the current value (46422 default).
///
/// OTP 29.0.5 probe:
///   process_flag(min_bin_vheap_size, 0) -> 46422   (the default prior)
#[test]
fn process_flag_min_bin_vheap_size_returns_prior_starting_from_default() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);

    // First call: the prior value must be the OTP default (46422).
    let prior1 = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("min_bin_vheap_size"), int(0)],
        &mut pt,
    )
    .expect("process_flag min_bin_vheap_size 0");

    assert_eq!(
        prior1,
        int(dreamvm_gc::BIN_VH_MIN_SIZE as i64),
        "prior min_bin_vheap_size when default must be BIN_VH_MIN_SIZE (46422); \
         OTP probe: process_flag(min_bin_vheap_size, 0) -> 46422"
    );
}

/// Setting `min_bin_vheap_size` below `BIN_VH_MIN_SIZE` clamps to the floor.
///
/// OTP 29.0.5 probe:
///   process_flag(min_bin_vheap_size, 100) -> prior (46422 here)
///   process_info(self(), min_bin_vheap_size) -> {min_bin_vheap_size, 46422}
///
/// OTP source: `bif.c` `am_min_bin_vheap_size`:
///   `if (i < BIN_VH_MIN_SIZE) BIF_P->min_vheap_size = BIN_VH_MIN_SIZE;`
#[test]
fn process_flag_min_bin_vheap_size_below_floor_clamps_to_bin_vh_min_size() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);
    let p_term = Term::pid(p.clone());

    // Set to a value far below BIN_VH_MIN_SIZE.
    call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("min_bin_vheap_size"), int(100)],
        &mut pt,
    )
    .expect("process_flag min_bin_vheap_size 100");

    // Readback must show the clamped value, not 100.
    let res = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term, atom_term("min_bin_vheap_size")],
        &mut pt,
    )
    .expect("process_info min_bin_vheap_size after setting 100");

    match res.into_repr_owned() {
        dreamvm_term::ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(
                elems[1],
                int(dreamvm_gc::BIN_VH_MIN_SIZE as i64),
                "setting min_bin_vheap_size=100 must clamp to BIN_VH_MIN_SIZE (46422); \
                 OTP probe: process_flag(min_bin_vheap_size, 100) stores 46422"
            );
        }
        other => panic!("expected {{min_bin_vheap_size, N}}, got {other:?}"),
    }
}

/// The floor used by `process_flag/2` is the VM-local default, which
/// `system_flag/2` may lower as well as raise.
///
/// OTP 29.0.5 probe: after `system_flag(min_bin_vheap_size, 256)` stores the
/// heap-table ceiling 376, `process_flag(min_bin_vheap_size, 0)` also stores
/// 376 rather than the boot default 46422.
#[test]
fn process_flag_min_bin_vheap_size_uses_the_current_vm_floor() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    pt.spawn_defaults()
        .with_mut(|defaults| defaults.min_bin_vheap_size = 376);
    let p = spawn_in(&mut pt);
    let p_term = Term::pid(p.clone());

    let prior = call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("min_bin_vheap_size"), int(0)],
        &mut pt,
    )
    .expect("process_flag min_bin_vheap_size uses the VM floor");
    assert_eq!(prior, int(376));

    let current = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term, atom_term("min_bin_vheap_size")],
        &mut pt,
    )
    .expect("process_info min_bin_vheap_size after the VM-floor clamp");
    match current.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => assert_eq!(elems[1], int(376)),
        other => panic!("expected {{min_bin_vheap_size, N}}, got {other:?}"),
    }
}

/// Setting `min_bin_vheap_size` above the floor rounds UP to the next heap-size
/// table entry (OTP's `erts_next_heap_size`), it does NOT store the raw value.
///
/// OTP 29.0.5 probe:
///   process_flag(min_bin_vheap_size, 50000)         (50000 > 46422 floor)
///   process_info(self(), min_bin_vheap_size) -> {min_bin_vheap_size, 75113}
///
/// 50000 falls between the `46422` and `75113` heap-size table entries, so OTP
/// rounds it up to `75113`. OTP source: `bif.c` `am_min_bin_vheap_size` ->
/// `erts_next_heap_size(i, 0)` (`erl_gc.c:310-337`).
#[test]
fn process_flag_min_bin_vheap_size_above_floor_rounds_up_to_next_heap_size() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);
    let p_term = Term::pid(p.clone());

    let before_gc_info = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term.clone(), atom_term("garbage_collection_info")],
        &mut pt,
    )
    .expect("process_info garbage_collection_info before flag");
    let before_gc_info = match before_gc_info.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => proplist_pairs(&elems[1])
            .into_iter()
            .collect::<std::collections::HashMap<_, _>>(
        ),
        other => panic!("expected {{garbage_collection_info, List}}, got {other:?}"),
    };

    // 50000 is above the 46422 floor but is not itself a heap-size table entry.
    call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("min_bin_vheap_size"), int(50000)],
        &mut pt,
    )
    .expect("process_flag min_bin_vheap_size 50000");

    let res = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term.clone(), atom_term("min_bin_vheap_size")],
        &mut pt,
    )
    .expect("process_info min_bin_vheap_size after setting 50000");

    match res.into_repr_owned() {
        dreamvm_term::ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(
                elems[1],
                int(75113),
                "setting min_bin_vheap_size=50000 must round UP to the next heap-size \
                 table entry 75113, not store 50000 raw; OTP probe: \
                 process_flag(min_bin_vheap_size, 50000) stores 75113"
            );
        }
        other => panic!("expected {{min_bin_vheap_size, N}}, got {other:?}"),
    }

    let after_gc_info = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term, atom_term("garbage_collection_info")],
        &mut pt,
    )
    .expect("process_info garbage_collection_info after flag");
    let after_gc_info = match after_gc_info.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => proplist_pairs(&elems[1])
            .into_iter()
            .collect::<std::collections::HashMap<_, _>>(
        ),
        other => panic!("expected {{garbage_collection_info, List}}, got {other:?}"),
    };
    assert_eq!(
        after_gc_info["bin_vheap_block_size"], before_gc_info["bin_vheap_block_size"],
        "process_flag changes the floor, not the current young limit",
    );
    assert_eq!(
        after_gc_info["bin_old_vheap_block_size"], before_gc_info["bin_old_vheap_block_size"],
        "process_flag changes the floor, not the current old limit",
    );
}

/// `garbage_collection` proplist `min_bin_vheap_size` entry must equal BIN_VH_MIN_SIZE.
///
/// OTP 29.0.5 probe:
///   {garbage_collection, [{..., {min_bin_vheap_size, 46422}, ...}]}
///
/// DREAM was returning 233 (INITIAL_HEAP_SIZE default), diverging from OTP.
#[test]
fn process_info_garbage_collection_min_bin_vheap_size_is_bin_vh_min_size() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);
    let p_term = Term::pid(p.clone());

    let res = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term, atom_term("garbage_collection")],
        &mut pt,
    )
    .expect("process_info garbage_collection");

    let inner = match res.into_repr_owned() {
        dreamvm_term::ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(elems[0], atom_term("garbage_collection"));
            elems[1].clone()
        }
        other => panic!("expected {{garbage_collection, List}}, got {other:?}"),
    };

    let pairs = proplist_pairs(&inner);
    let m: std::collections::HashMap<_, _> = pairs.into_iter().collect();
    assert_eq!(
        m["min_bin_vheap_size"],
        int(dreamvm_gc::BIN_VH_MIN_SIZE as i64),
        "garbage_collection proplist min_bin_vheap_size must be BIN_VH_MIN_SIZE (46422); \
         OTP probe: {{min_bin_vheap_size, 46422}}"
    );
}

/// `garbage_collection_info` `bin_vheap_block_size` must equal `BIN_VH_MIN_SIZE`.
///
/// OTP 29.0.5 probe:
///   {garbage_collection_info, [{..., {bin_vheap_block_size, 46422}, ...}]}
///
/// DREAM maps `bin_vheap_block_size` to the process heap's live `bin_vheap_sz`
/// (OTP reports the current block size, not the configured floor). A fresh
/// process starts at `BIN_VH_MIN_SIZE`, so the two coincide here.
#[test]
fn process_info_garbage_collection_info_bin_vheap_block_size_is_bin_vh_min_size() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);
    let p_term = Term::pid(p.clone());

    let res = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term, atom_term("garbage_collection_info")],
        &mut pt,
    )
    .expect("process_info garbage_collection_info");

    let inner = match res.into_repr_owned() {
        dreamvm_term::ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(elems[0], atom_term("garbage_collection_info"));
            elems[1].clone()
        }
        other => panic!("expected {{garbage_collection_info, List}}, got {other:?}"),
    };

    let pairs = proplist_pairs(&inner);
    let m: std::collections::HashMap<_, _> = pairs.into_iter().collect();
    assert_eq!(
        m["bin_vheap_block_size"],
        int(dreamvm_gc::BIN_VH_MIN_SIZE as i64),
        "garbage_collection_info bin_vheap_block_size must be BIN_VH_MIN_SIZE (46422); \
         OTP probe: {{bin_vheap_block_size, 46422}}"
    );
}

// ---------------------------------------------------------------------------
// erlang:process_info(Pid, monitors) -- name-target monitor shape
// ---------------------------------------------------------------------------

// OTP 29.0.5 probe:
//   erlang:monitor(process, init),
//   erlang:process_info(self(), monitors)
//   -> {monitors, [{process, {init, nonode@nohost}}]}
//
// For a name-target monitor the inner term must be `{Name, Node}`, NOT a pid.
// The `ERTS_ML_FLG_NAME` flag in C BEAM drives this for both the DOWN message
// object and the `monitors` introspection list. DREAM must match.
//
// This test drives the full BIF path end-to-end:
//   1. Register a target process under a local name.
//   2. Call `erlang:monitor/2` from the watcher -- the typed outgoing monitor
//      record retains the registered-name object.
//   3. Call `erlang:process_info(Watcher, monitors)` -- introspection reads that
//      same record and emits `{process, {Name, Node}}`.
#[test]
fn process_info_monitors_named_returns_name_node_tuple() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();

    // Target process registered under a local name.
    let target = spawn_in(&mut pt);
    let name_idx = atom_idx("test_reg_proc");
    pt.register_name(name_idx, target.clone())
        .expect("register_name must succeed for a live local process");

    // Watcher calls monitor(process, test_reg_proc).
    let watcher = spawn_in(&mut pt);
    let watcher_term = Term::pid(watcher.clone());
    let ref_term = call_proc(
        &bt,
        "monitor",
        2,
        &watcher,
        &[atom_term("process"), atom_term("test_reg_proc")],
        &mut pt,
    )
    .expect("monitor/2 on a registered name must return a ref");
    assert!(
        matches!(ref_term.view(), ReprView::Ref(_)),
        "monitor/2 must return a ref, got {ref_term:?}"
    );

    // process_info(Watcher, monitors) must return {monitors, [{process, {test_reg_proc, Node}}]}.
    let res = call_proc(
        &bt,
        "process_info",
        2,
        &watcher,
        &[watcher_term, atom_term("monitors")],
        &mut pt,
    )
    .expect("process_info/2 monitors must not raise");

    // Outer shape: {monitors, List}
    let mon_list = match res.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(
                elems[0],
                atom_term("monitors"),
                "outer key must be monitors"
            );
            elems[1].clone()
        }
        other => panic!("expected {{monitors, List}}, got {other:?}"),
    };

    // List must have exactly one element.
    let (head, tail) = match mon_list.view() {
        ReprView::Cons(h, t) => (h.clone(), t.clone()),
        other => panic!("monitors list must be non-empty, got {other:?}"),
    };
    assert!(
        matches!(tail.view(), ReprView::Nil),
        "monitors list must have exactly one element"
    );

    // Element shape: {process, {test_reg_proc, Node}}.
    match head.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(
                elems[0],
                atom_term("process"),
                "monitor entry tag must be `process`"
            );
            // Inner must be {Name, Node}, not a pid.
            match elems[1].clone().into_repr_owned() {
                ReprOwned::Tuple(name_node) if name_node.len() == 2 => {
                    assert_eq!(
                        name_node[0],
                        atom_term("test_reg_proc"),
                        "inner first element must be the registered name atom; \
                         OTP returns {{Name, node()}} not a pid for name-target monitors"
                    );
                    // Node must be an atom (nonode@nohost in an isolated table).
                    assert!(
                        matches!(name_node[1].view(), ReprView::Atom(_)),
                        "inner second element must be the node atom, got {:?}",
                        name_node[1]
                    );
                }
                other => panic!(
                    "monitor inner must be {{Name, Node}} tuple, not a pid; got {other:?}; \
                     OTP 29.0.5 probe: process_info(self(), monitors) -> \
                     {{monitors,[{{process,{{init,nonode@nohost}}}}]}}"
                ),
            }
        }
        other => panic!("monitor list element must be {{process, Inner}}, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// erlang:process_info(DeadPid, Key) -> undefined
// ---------------------------------------------------------------------------

// OTP 29.0.5 probe:
//   Pid = spawn(fun() -> ok end),
//   timer:sleep(100),
//   process_info(Pid, status) -> undefined
//   process_info(Pid)         -> undefined
//
// Both /1 and /2 must return the atom `undefined` for a dead (non-alive) pid.
// The /2 list form must also return `undefined` (not a list) -- OTP
// `process_info_bif` short-circuits to undefined for dead targets before
// entering the per-key loop.
#[test]
fn process_info_dead_pid_returns_undefined() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let caller = spawn_in(&mut pt);

    // Build a pid that is guaranteed not in the table.
    let node = "nonode@nohost"
        .parse::<erly_symbols::Atom>()
        .expect("static atom");
    let dead = erly_symbols::Pid::new(node, 99999, 99999, 0);
    let dead_term = Term::pid(
        pt.identity_domain()
            .mint_pid(dead.id(), dead.serial())
            .expect("test pid fields are valid"),
    );

    // /2 single-key form.
    let r2 = call_proc(
        &bt,
        "process_info",
        2,
        &caller,
        &[dead_term.clone(), atom_term("status")],
        &mut pt,
    )
    .expect("process_info/2 on dead pid must not raise");
    assert_eq!(
        r2,
        atom_term("undefined"),
        "process_info/2 on dead pid must return `undefined`"
    );

    // /2 list-of-keys form -- also `undefined` per OTP.
    let key_list = Term::cons(atom_term("status"), Term::nil());
    let r2l = call_proc(
        &bt,
        "process_info",
        2,
        &caller,
        &[dead_term.clone(), key_list],
        &mut pt,
    )
    .expect("process_info/2 list form on dead pid must not raise");
    assert_eq!(
        r2l,
        atom_term("undefined"),
        "process_info/2 list form on dead pid must return `undefined` (OTP short-circuits)"
    );

    // /1 form.
    let r1 = call_proc(&bt, "process_info", 1, &caller, &[dead_term], &mut pt)
        .expect("process_info/1 on dead pid must not raise");
    assert_eq!(
        r1,
        atom_term("undefined"),
        "process_info/1 on dead pid must return `undefined`"
    );
}

// ---------------------------------------------------------------------------
// erlang:process_info(Pid, [K1, K2, K3]) -- returns items in REQUESTED order
// ---------------------------------------------------------------------------

// OTP 29.0.5 probe:
//   process_info(self(), [status, priority, heap_size]) ->
//     [{status,running},{priority,normal},{heap_size,_}]
//   process_info(self(), [heap_size, status, priority]) ->
//     [{heap_size,_},{status,running},{priority,normal}]
//
// The list form MUST return items in the caller-supplied order, not in any
// fixed BIF-internal order. This contract is load-bearing for proc_lib crash
// reports and recon's list-introspection paths.
#[test]
fn process_info_list_form_returns_items_in_requested_order() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);
    let p_term = Term::pid(p.clone());

    let make_list = |keys: &[&str]| -> Term {
        let mut list = Term::nil();
        for k in keys.iter().rev() {
            list = Term::cons(atom_term(k), list);
        }
        list
    };

    let extract_keys = |t: Term| -> Vec<String> {
        let mut keys = Vec::new();
        let mut cur = t;
        while let ReprView::Cons(h, tl) = cur.view() {
            match h.view() {
                ReprView::Tuple(elems) if elems.len() == 2 => {
                    let k = match elems[0].view() {
                        ReprView::Atom(a) => a.atom().as_str().to_owned(),
                        other => panic!("key must be atom, got {other:?}"),
                    };
                    keys.push(k);
                }
                other => panic!("list element must be 2-tuple, got {other:?}"),
            }
            cur = tl.clone();
        }
        keys
    };

    // Forward order: [status, priority, heap_size]
    let fwd_list = make_list(&["status", "priority", "heap_size"]);
    let fwd_res = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term.clone(), fwd_list],
        &mut pt,
    )
    .expect("list form (fwd) must not raise");
    let fwd_keys = extract_keys(fwd_res);
    assert_eq!(
        fwd_keys,
        vec!["status", "priority", "heap_size"],
        "list form must preserve caller-supplied order [status, priority, heap_size]"
    );

    // Reversed order: [heap_size, status, priority]
    let rev_list = make_list(&["heap_size", "status", "priority"]);
    let rev_res = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term.clone(), rev_list],
        &mut pt,
    )
    .expect("list form (rev) must not raise");
    let rev_keys = extract_keys(rev_res);
    assert_eq!(
        rev_keys,
        vec!["heap_size", "status", "priority"],
        "list form must preserve caller-supplied order [heap_size, status, priority]"
    );
}

// ---------------------------------------------------------------------------
// erlang:process_info(Pid, monitored_by) -- list of pids
// ---------------------------------------------------------------------------

// OTP 29.0.5 probe:
//   Pid = self(),
//   spawn(fun() -> monitor(process, Pid), receive stop -> ok end end),
//   timer:sleep(10),
//   process_info(Pid, monitored_by) -> {monitored_by, [<0.N.0>]}
//
// `monitored_by` returns a list of PIDs (not atoms, not tuples) -- each pid
// is the watcher that placed a monitor on this process. The shape is always
// `{monitored_by, [pid()]}` even for name-target monitors (the watcher is
// identified by its pid on the target side).
#[test]
fn process_info_monitored_by_shape_is_pid_list() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();

    // Target: the process being monitored.
    let target = spawn_in(&mut pt);
    let target_term = Term::pid(target.clone());

    // Watcher: places a monitor on the target.
    let watcher = spawn_in(&mut pt);
    call_proc(
        &bt,
        "monitor",
        2,
        &watcher,
        &[atom_term("process"), target_term.clone()],
        &mut pt,
    )
    .expect("monitor/2 must succeed");

    // monitored_by on the target must include the watcher's pid.
    let res = call_proc(
        &bt,
        "process_info",
        2,
        &target,
        &[target_term, atom_term("monitored_by")],
        &mut pt,
    )
    .expect("process_info monitored_by must not raise");

    // Outer shape: {monitored_by, List}
    let mon_list = match res.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(elems[0], atom_term("monitored_by"));
            elems[1].clone()
        }
        other => panic!("expected {{monitored_by, List}}, got {other:?}"),
    };

    // List must have exactly one element, and it must be the watcher pid.
    let (head, tail) = match mon_list.view() {
        ReprView::Cons(h, t) => (h.clone(), t.clone()),
        other => panic!("monitored_by list must be non-empty, got {other:?}"),
    };
    assert!(
        matches!(tail.view(), ReprView::Nil),
        "monitored_by list must have exactly one element"
    );
    // The element must be a pid (the watcher's pid), not an atom or tuple.
    match head.view() {
        ReprView::Pid(p) => assert_eq!(
            p.to_erly(),
            watcher.to_erly(),
            "monitored_by entry must be the watcher's pid"
        ),
        other => panic!("monitored_by entry must be a pid (OTP: [pid()]); got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// erlang:process_info(Pid, memory) -- integer bytes
// ---------------------------------------------------------------------------

// OTP 29.0.5 probe:
//   process_info(self(), memory) -> {memory, 55096}
//
// `memory` must be a non-negative INTEGER (byte count), not an atom or tuple.
// recon / observer_cli use this for the memory column; a wrong type
// would cause arithmetic failures or mis-renders.
#[test]
fn process_info_memory_is_non_negative_integer() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);
    let p_term = Term::pid(p.clone());

    let res = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term, atom_term("memory")],
        &mut pt,
    )
    .expect("process_info memory must not raise");

    match res.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(elems[0], atom_term("memory"));
            match elems[1].view() {
                ReprView::Int(n) => assert!(
                    n >= 0,
                    "memory must be a non-negative integer (byte count), got {n}"
                ),
                other => panic!(
                    "process_info(Pid, memory) value must be an integer (OTP returns byte count); \
                     got {other:?}"
                ),
            }
        }
        other => panic!("expected {{memory, N}}, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// erlang:process_info(Pid, message_queue_data) -- on_heap | off_heap atom
// ---------------------------------------------------------------------------

// OTP 29.0.5 probe:
//   process_info(self(), message_queue_data) -> {message_queue_data, on_heap}
//
// Default is `on_heap`; after `process_flag(message_queue_data, off_heap)` it
// becomes `off_heap`. Must be an ATOM, not an integer.
#[test]
fn process_info_message_queue_data_default_is_on_heap() {
    let bt = ProcessBifTable::new();
    let mut pt = make_table();
    let p = spawn_in(&mut pt);
    let p_term = Term::pid(p.clone());

    let res = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term.clone(), atom_term("message_queue_data")],
        &mut pt,
    )
    .expect("process_info message_queue_data must not raise");

    match res.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(elems[0], atom_term("message_queue_data"));
            assert_eq!(
                elems[1],
                atom_term("on_heap"),
                "default message_queue_data must be `on_heap` (OTP default)"
            );
        }
        other => panic!("expected {{message_queue_data, on_heap}}, got {other:?}"),
    }

    // After process_flag(message_queue_data, off_heap) it flips.
    call_proc(
        &bt,
        "process_flag",
        2,
        &p,
        &[atom_term("message_queue_data"), atom_term("off_heap")],
        &mut pt,
    )
    .expect("process_flag message_queue_data off_heap");

    let res2 = call_proc(
        &bt,
        "process_info",
        2,
        &p,
        &[p_term, atom_term("message_queue_data")],
        &mut pt,
    )
    .expect("process_info message_queue_data after flip");
    match res2.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(
                elems[1],
                atom_term("off_heap"),
                "message_queue_data must be `off_heap` after process_flag flip"
            );
        }
        other => panic!("expected {{message_queue_data, off_heap}}, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// seq_trace token reconstruction
//
// `process_info(P, sequential_trace_token)` reports the live token verbatim,
// and the `seq_trace/2` `sequential_trace_token` whole-token component clears
// it (`set_token([])`). These are the read/clear legs of `seq_trace:get_token/0`
// (= `element(2, process_info(self(), sequential_trace_token))`) and
// `seq_trace:set_token/1`.
//
// OTP 29.0.5 oracle, captured with NO interleaved I/O so the serial counters
// are not perturbed by io:format's group-leader sends (which mutate the live
// token mid-probe):
//
//   no token        -> process_info -> {sequential_trace_token, []}
//   set_token(label,17), set_token('receive',true), set_token(print,true)
//                    -> {sequential_trace_token, {6, 17, 0, self(), 0}}
//                       (Flags=recv|print=6, Label=17, Serial=0, From=self(),
//                        LastCnt=0)
//   seq_trace:set_token([]) -> returns the prior {6,17,0,self(),0}, clears it;
//                       process_info after -> {sequential_trace_token, []}
//   erlang:seq_trace(sequential_trace_token, 7) -> badarg
// ---------------------------------------------------------------------------

/// Drive `erlang:seq_trace/2` through the `ProcessBifTable`.
fn seq_trace_set(
    bt: &ProcessBifTable,
    caller: &Pid,
    table: &mut ProcessTable,
    comp: &str,
    val: Term,
) -> Result<Term, dreamvm_error::Exception> {
    call_proc(bt, "seq_trace", 2, caller, &[atom_term(comp), val], table)
}

/// Read `process_info(Pid, sequential_trace_token)` and unwrap the
/// `{sequential_trace_token, Value}` 2-tuple to its `Value`.
fn pi_seq_token(table: &mut ProcessTable, pid: &Pid) -> Term {
    let res = process_info_single_key(
        pid,
        Term::pid(pid.clone()),
        atom_term("sequential_trace_token"),
        &mut dreamvm_process::ResidentOps::bind(table, None),
    )
    .expect("process_info sequential_trace_token");
    match res.into_repr_owned() {
        ReprOwned::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(elems[0], atom_term("sequential_trace_token"), "pi key tag");
            elems[1].clone()
        }
        other => panic!("expected {{sequential_trace_token, _}}, got {other:?}"),
    }
}

/// Assert a token 5-tuple equals `{Flags, Label, Serial, From, LastCnt}`, with
/// the `From` slot compared against `owner` (OTP reports `self()` for a token
/// that has not yet sent a message -- `new_seq_trace_token`'s initial `From`).
fn assert_token_tuple(tok: &Term, flags: i64, label: Term, serial: i64, owner: &Pid, lastcnt: i64) {
    match tok.view() {
        ReprView::Tuple(e) if e.len() == 5 => {
            assert_eq!(e[0], int(flags), "Flags");
            assert_eq!(e[1], label, "Label");
            assert_eq!(e[2], int(serial), "Serial");
            assert_eq!(e[3], Term::pid(owner.clone()), "From =:= self()");
            assert_eq!(e[4], int(lastcnt), "LastCnt");
        }
        other => panic!("expected a {{F,L,S,From,Lc}} 5-tuple, got {other:?}"),
    }
}

#[test]
fn process_info_sequential_trace_token_reconstructs_live_token() {
    let bt = ProcessBifTable::new();
    let mut table = make_table();
    let pid = spawn_in(&mut table);

    // Baseline: no token -> [].
    assert_eq!(
        pi_seq_token(&mut table, &pid),
        Term::nil(),
        "no-token process_info -> {{sequential_trace_token, []}}"
    );

    // set_token(label,17) returns the default prior label 0.
    assert_eq!(
        seq_trace_set(&bt, &pid, &mut table, "label", int(17)).unwrap(),
        int(0),
        "prior label is the default 0"
    );
    seq_trace_set(&bt, &pid, &mut table, "receive", atom_term("true")).unwrap();
    seq_trace_set(&bt, &pid, &mut table, "print", atom_term("true")).unwrap();

    // process_info now reconstructs {6, 17, 0, self(), 0}.
    let tok = pi_seq_token(&mut table, &pid);
    assert_token_tuple(&tok, 6, int(17), 0, &pid, 0);
}

#[test]
fn seq_trace_set_token_empty_clears_and_returns_prior() {
    let bt = ProcessBifTable::new();
    let mut table = make_table();
    let pid = spawn_in(&mut table);

    seq_trace_set(&bt, &pid, &mut table, "label", int(17)).unwrap();
    seq_trace_set(&bt, &pid, &mut table, "receive", atom_term("true")).unwrap();
    seq_trace_set(&bt, &pid, &mut table, "print", atom_term("true")).unwrap();

    // seq_trace(sequential_trace_token, []) returns the prior whole token and
    // clears it.
    let prior =
        seq_trace_set(&bt, &pid, &mut table, "sequential_trace_token", Term::nil()).unwrap();
    assert_token_tuple(&prior, 6, int(17), 0, &pid, 0);

    // After the clear, process_info reports [] again.
    assert_eq!(
        pi_seq_token(&mut table, &pid),
        Term::nil(),
        "token cleared -> []"
    );

    // Clearing an already-absent token returns [] (not a default 5-tuple).
    let again =
        seq_trace_set(&bt, &pid, &mut table, "sequential_trace_token", Term::nil()).unwrap();
    assert_eq!(again, Term::nil(), "clear with no token -> []");
}

#[test]
fn seq_trace_sequential_trace_token_rejects_non_nil_value() {
    let bt = ProcessBifTable::new();
    let mut table = make_table();
    let pid = spawn_in(&mut table);

    // A non-[] value to the whole-token component is badarg (OTP THE_NON_VALUE).
    assert!(
        seq_trace_set(&bt, &pid, &mut table, "sequential_trace_token", int(7)).is_err(),
        "seq_trace(sequential_trace_token, 7) -> badarg"
    );
    // ...and it must NOT materialize a token (process_info still []).
    assert_eq!(
        pi_seq_token(&mut table, &pid),
        Term::nil(),
        "rejected whole-token set leaves no token"
    );
}
