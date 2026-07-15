//! Invariant-range tests that drive the os_mon MFAs through the REGISTERED
//! dispatch path (`BifTable::lookup` + `BifTable::dispatch`) -- the exact path
//! `dreamvm-interp::try_intercept_os_mon` takes -- rather than an inner helper
//! with a self-invented shape (the test-discipline anti-pattern).
//!
//! Load + memory values are nondeterministic (they drift between reads), so
//! these pin the SHAPE and invariant RANGES, not exact values. Where a value
//! IS deterministic against a single host read, the test re-reads the same
//! `/proc` file and recomputes the OTP transform to compare exactly.

use dreamvm_bif_os_mon::{BifTable, read_loadavg, sunify};
use dreamvm_error::NativeOutcome;
use dreamvm_resources::os_monitor::OsMonitorConfig;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

fn atom_term(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("ASCII atom"))
}

/// Dispatch an os_mon MFA through the registered table with the given args.
fn call(table: &BifTable, module: &str, function: &str, args: &[Term]) -> Term {
    let arity = args.len() as u32;
    let bif_ref = table
        .lookup(module, function, arity)
        .unwrap_or_else(|| panic!("no os_mon BIF for {module}:{function}/{arity}"));
    match table.dispatch(bif_ref, args) {
        Ok(NativeOutcome::Return(t)) => t,
        Ok(_) => panic!("os_mon BIF unexpectedly trapped / returned a fun-call"),
        Err(exc) => panic!("os_mon BIF raised: {exc:?}"),
    }
}

/// Dispatch an arity-0 os_mon MFA through the registered table.
fn call0(table: &BifTable, module: &str, function: &str) -> Term {
    call(table, module, function, &[])
}

/// Build an Erlang string term (cons list of byte codepoints).
fn string_term(s: &str) -> Term {
    s.bytes()
        .rev()
        .fold(Term::nil(), |acc, b| Term::cons(Term::int(b as i64), acc))
}

/// Collect a proper list's elements (panics if not a proper list).
fn list_elems(t: &Term) -> Vec<Term> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return out,
            ReprView::Cons(h, tl) => {
                out.push(h.clone());
                cur = tl.clone();
            }
            o => panic!("not a proper list: {o:?}"),
        }
    }
}

fn as_float(t: &Term) -> f64 {
    match t.view() {
        ReprView::Float(f) => f,
        o => panic!("expected float, got {o:?}"),
    }
}

fn as_int(t: &Term) -> i64 {
    match t.view() {
        ReprView::Int(n) => n,
        other => panic!("expected integer, got {other:?}"),
    }
}

fn as_atom(t: &Term) -> &str {
    match t.view() {
        ReprView::Atom(atom) => atom.atom().as_str(),
        other => panic!("expected atom, got {other:?}"),
    }
}

fn proplist_pairs(t: &Term) -> Vec<(String, i64)> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return out,
            ReprView::Cons(h, tl) => {
                match h.view() {
                    ReprView::Tuple(elems) if elems.len() == 2 => {
                        let key = match elems[0].view() {
                            ReprView::Atom(a) => a.atom().as_str().to_string(),
                            o => panic!("proplist key not an atom: {o:?}"),
                        };
                        out.push((key, as_int(&elems[1])));
                    }
                    o => panic!("proplist element not a 2-tuple: {o:?}"),
                }
                cur = tl.clone();
            }
            o => panic!("not a proper list: {o:?}"),
        }
    }
}

#[test]
fn cpu_sup_avgs_are_non_negative_integers_through_dispatch() {
    let table = BifTable::new();
    for f in ["avg1", "avg5", "avg15"] {
        let v = as_int(&call0(&table, "cpu_sup", f));
        assert!(v >= 0, "cpu_sup:{f}/0 must be non-negative, got {v}");
    }
}

#[test]
fn cpu_sup_avg1_matches_sunify_of_a_same_read_snapshot() {
    // Deterministic-against-a-single-read differential: the registered MFA and
    // the OTP transform (`round(load1 * 256)`) recomputed from a fresh read of
    // the SAME /proc/loadavg must land in the same neighbourhood. Load can tick
    // between the two reads, so allow a small band rather than exact equality
    // (the snapshot-exact equality is proven in the proc.rs unit tests).
    if !cfg!(target_os = "linux") {
        return;
    }
    let table = BifTable::new();
    let via_bif = as_int(&call0(&table, "cpu_sup", "avg1"));
    let la = read_loadavg().expect("host /proc/loadavg readable");
    let recomputed = sunify(la.load1);
    // 1-minute load barely moves across two back-to-back reads; bound the
    // delta generously (a 0.25 load swing = 64 units) without asserting exact.
    let delta = (via_bif - recomputed).abs();
    assert!(
        delta <= 64,
        "cpu_sup:avg1 ({via_bif}) diverged from round(load1*256) ({recomputed}) by {delta}"
    );
}

#[test]
fn cpu_sup_nprocs_is_positive_on_linux() {
    let table = BifTable::new();
    let n = as_int(&call0(&table, "cpu_sup", "nprocs"));
    if cfg!(target_os = "linux") {
        assert!(
            n >= 1,
            "a live host has at least one scheduling entity, got {n}"
        );
    } else {
        assert_eq!(n, 0, "non-Linux dummy_reply is 0");
    }
}

#[test]
fn memsup_get_system_memory_data_proplist_invariants() {
    let table = BifTable::new();
    let pairs = proplist_pairs(&call0(&table, "memsup", "get_system_memory_data"));
    if !cfg!(target_os = "linux") {
        assert!(pairs.is_empty(), "non-Linux dummy_reply is []");
        return;
    }
    let keys: Vec<&str> = pairs.iter().map(|(k, _)| k.as_str()).collect();
    for required in ["total_memory", "free_memory", "system_total_memory"] {
        assert!(
            keys.contains(&required),
            "missing key {required} in {keys:?}"
        );
    }
    let get = |k: &str| pairs.iter().find(|(key, _)| key == k).map(|(_, v)| *v);
    let total = get("total_memory").expect("total_memory present");
    let free = get("free_memory").expect("free_memory present");
    assert!(total > 0, "total_memory must be positive bytes");
    assert!(
        free >= 0 && free <= total,
        "0 <= free_memory <= total_memory"
    );
    // system_total_memory repeats total_memory on Linux.
    assert_eq!(get("system_total_memory"), Some(total));
    // Every value is non-negative byte-scale.
    for (k, v) in &pairs {
        assert!(*v >= 0, "{k} bytes must be non-negative, got {v}");
    }
}

/// The BARE BifTable-dispatch path (no process table) yields
/// `Worst = undefined` -- the direct-dispatch fallback. On the real interp
/// path the scheduler's process table is available and the `Worst` element is
/// the `{WorstPid, Bytes}` tuple from the live worst-process scan (covered by
/// the daemon-path fixture test in `crates/dreamvm/tests/`).
#[test]
fn memsup_get_memory_data_triple_invariants() {
    let table = BifTable::new();
    let t = call0(&table, "memsup", "get_memory_data");
    match t.view() {
        ReprView::Tuple(elems) if elems.len() == 3 => {
            let total = as_int(&elems[0]);
            let alloc = as_int(&elems[1]);
            match elems[2].view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "undefined"),
                o => panic!("bare-path Worst must be `undefined`, got {o:?}"),
            }
            if cfg!(target_os = "linux") {
                assert!(total > 0, "Total must be positive");
                assert!(alloc >= 0 && alloc <= total, "0 <= Allocated <= Total");
            }
        }
        o => panic!("get_memory_data must be a 3-tuple, got {o:?}"),
    }
}

#[test]
fn memsup_get_os_wordsize_is_32_or_64() {
    let table = BifTable::new();
    let w = as_int(&call0(&table, "memsup", "get_os_wordsize"));
    assert!(w == 32 || w == 64, "wordsize must be 32 or 64, got {w}");
}

// --- cpu_sup:util/0,1 (O-4) ------------------------------------------------
//
// Utilization is a per-call delta over /proc/stat, so the values are
// nondeterministic. The OTP invariant we pin is Busy + NonBusy == 100% (within
// float rounding) on a non-first call, plus the structural shape. A two-call
// "prime then measure" sequence gets past the documented garbage-first value.

/// Parse a `{Cpus, Busy, NonBusy, []}` desc; returns (busy_pct, non_busy_pct)
/// for the bare (non-detailed) shape.
fn bare_desc_busy_nonbusy(t: &Term) -> (f64, f64) {
    match t.view() {
        ReprView::Tuple(elems) if elems.len() == 4 => {
            // elems[3] is the empty Misc list.
            assert!(matches!(elems[3].view(), ReprView::Nil), "Misc must be []");
            (as_float(&elems[1]), as_float(&elems[2]))
        }
        o => panic!("util_desc must be a 4-tuple, got {o:?}"),
    }
}

#[test]
fn cpu_sup_util_1_bare_busy_plus_nonbusy_is_100() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let table = BifTable::new();
    // Prime (first call is "since boot" garbage), then measure.
    let _ = call(&table, "cpu_sup", "util", &[Term::nil()]);
    let desc = call(&table, "cpu_sup", "util", &[Term::nil()]);
    let (busy, non_busy) = bare_desc_busy_nonbusy(&desc);
    assert!((0.0..=100.0).contains(&busy), "busy in 0..100, got {busy}");
    assert!(
        (busy + non_busy - 100.0).abs() < 1e-6,
        "busy ({busy}) + non_busy ({non_busy}) must sum to 100"
    );
}

#[test]
fn cpu_sup_util_0_is_a_number_in_range() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let table = BifTable::new();
    let _ = call0(&table, "cpu_sup", "util"); // prime
    let busy = as_float(&call0(&table, "cpu_sup", "util"));
    assert!(
        (0.0..=100.0).contains(&busy),
        "util/0 busy in 0..100, got {busy}"
    );
}

#[test]
fn cpu_sup_util_detailed_state_atoms_are_the_documented_set() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let table = BifTable::new();
    let opts = string_or_atom_list(&["detailed"]);
    let _ = call(&table, "cpu_sup", "util", std::slice::from_ref(&opts)); // prime
    let desc = call(&table, "cpu_sup", "util", &[opts]);
    let ReprView::Tuple(elems) = desc.view() else {
        panic!("detailed desc is a 4-tuple");
    };
    // Busy state atoms (elems[1] is a [{State, Share}] list).
    let busy_states = state_atoms(&elems[1]);
    assert_eq!(
        busy_states,
        ["soft_irq", "hard_irq", "kernel", "nice_user", "user"],
        "busy states must be the OTP set in OTP order"
    );
    let non_busy_states = state_atoms(&elems[2]);
    assert_eq!(non_busy_states, ["steal", "idle", "wait"]);
}

#[test]
fn cpu_sup_util_detailed_aggregate_cpus_is_the_index_list_not_all() {
    // The detailed *aggregate* util_desc carries the list of every CPU's index
    // in its Cpus slot (OTP's cpu_util_rel_det folds `cpu = [Cpu|CpuAcc]`), NOT
    // the atom `all`. Verified against the live OTP 29.0.1 oracle:
    // `cpu_sup:util([detailed]) => {[0,1,...,N-1], Busy, NonBusy, []}`. The atom
    // `all` is reserved for the bare (non-detailed) aggregate -- see
    // `cpu_sup_util_bare_aggregate_cpus_is_all`.
    if !cfg!(target_os = "linux") {
        return;
    }
    let table = BifTable::new();
    let opts = string_or_atom_list(&["detailed"]);
    let _ = call(&table, "cpu_sup", "util", std::slice::from_ref(&opts)); // prime
    let desc = call(&table, "cpu_sup", "util", &[opts]);
    let ReprView::Tuple(elems) = desc.view() else {
        panic!("detailed desc is a 4-tuple");
    };
    // Cpus (elems[0]) is the ascending list of every logical CPU index.
    let cpu_ids: Vec<i64> = list_elems(&elems[0]).iter().map(as_int).collect();
    let n_cpus = dreamvm_bif_os_mon::read_proc_stat()
        .expect("/proc/stat readable")
        .len();
    assert_eq!(
        cpu_ids.len(),
        n_cpus,
        "detailed-aggregate Cpus lists one index per logical processor"
    );
    let expected: Vec<i64> = (0..n_cpus as i64).collect();
    assert_eq!(
        cpu_ids, expected,
        "detailed-aggregate Cpus is the ascending CPU-index list [0,1,...]"
    );
}

#[test]
fn cpu_sup_util_bare_aggregate_cpus_is_all() {
    // Contrast: the bare (no options) aggregate's Cpus slot is the atom `all`
    // (OTP `cpu_util_rel(_, false, false) -> {all, BRel, 100-BRel, []}`).
    if !cfg!(target_os = "linux") {
        return;
    }
    let table = BifTable::new();
    let _ = call(&table, "cpu_sup", "util", &[Term::nil()]); // prime
    let desc = call(&table, "cpu_sup", "util", &[Term::nil()]);
    let ReprView::Tuple(elems) = desc.view() else {
        panic!("bare desc is a 4-tuple");
    };
    match elems[0].view() {
        ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "all"),
        o => panic!("bare-aggregate Cpus must be the atom `all`, got {o:?}"),
    }
}

#[test]
fn cpu_sup_util_per_cpu_returns_one_desc_per_processor() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let table = BifTable::new();
    let opts = string_or_atom_list(&["per_cpu"]);
    let _ = call(&table, "cpu_sup", "util", std::slice::from_ref(&opts)); // prime
    let list = call(&table, "cpu_sup", "util", &[opts]);
    let descs = list_elems(&list);
    // One descriptor per /proc/stat cpuN line == logical processor count.
    let n_cpus = dreamvm_bif_os_mon::read_proc_stat()
        .expect("/proc/stat readable")
        .len();
    assert_eq!(descs.len(), n_cpus, "one util_desc per logical processor");
    // Each per_cpu desc's Cpus element is an integer index.
    for d in &descs {
        let ReprView::Tuple(e) = d.view() else {
            panic!("per_cpu desc is a 4-tuple");
        };
        assert!(
            matches!(e[0].view(), ReprView::Int(_)),
            "per_cpu Cpus is an int"
        );
    }
}

#[test]
fn cpu_sup_util_rejects_unknown_options_with_badarg() {
    let table = BifTable::new();
    let bif_ref = table
        .lookup("cpu_sup", "util", 1)
        .expect("util/1 registered");
    let bad = string_or_atom_list(&["bogus_option"]);
    assert!(
        table.dispatch(bif_ref, &[bad]).is_err(),
        "an unrecognised util option must raise badarg"
    );
    // A non-list argument is also badarg.
    assert!(
        table.dispatch(bif_ref, &[Term::int(42)]).is_err(),
        "a non-list util argument must raise badarg"
    );
}

/// Build a list of bare atoms (the option list cpu_sup:util/1 expects).
fn string_or_atom_list(atoms: &[&str]) -> Term {
    use erly_symbols::Atom;
    atoms.iter().rev().fold(Term::nil(), |acc, name| {
        let a = Term::atom(Atom::from_utf8(name.as_bytes()).unwrap());
        Term::cons(a, acc)
    })
}

/// Extract the state atom names from a `[{State, Share}]` list (the detailed
/// busy / non_busy element).
fn state_atoms(t: &Term) -> Vec<String> {
    list_elems(t)
        .iter()
        .map(|pair| match pair.view() {
            ReprView::Tuple(e) if e.len() == 2 => match e[0].view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                o => panic!("state not an atom: {o:?}"),
            },
            o => panic!("detailed entry not a 2-tuple: {o:?}"),
        })
        .collect()
}

// --- disksup (O-5) ---------------------------------------------------------

fn string_from_term(t: &Term) -> String {
    let bytes: Vec<u8> = list_elems(t)
        .iter()
        .map(|c| match c.view() {
            ReprView::Int(n) if (0..=255).contains(&n) => n as u8,
            o => panic!("string element not a byte: {o:?}"),
        })
        .collect();
    String::from_utf8(bytes).expect("utf8 string")
}

#[test]
fn disksup_get_disk_data_shape_and_invariants() {
    let table = BifTable::new();
    let entries = list_elems(&call0(&table, "disksup", "get_disk_data"));
    assert!(!entries.is_empty(), "get_disk_data must be non-empty");
    let mut saw_root = false;
    for e in &entries {
        let ReprView::Tuple(t) = e.view() else {
            panic!("disk_data entry is a 3-tuple");
        };
        assert_eq!(t.len(), 3, "{{Id, KiBTotal, Capacity}}");
        let id = string_from_term(&t[0]);
        let total = as_int(&t[1]);
        let cap = as_int(&t[2]);
        assert!(
            (0..=100).contains(&cap),
            "capacity 0..=100, got {cap} for {id}"
        );
        if cfg!(target_os = "linux") {
            assert!(total > 0, "KiBTotal > 0 for a real mount {id}, got {total}");
        }
        if id == "/" {
            saw_root = true;
        }
    }
    if cfg!(target_os = "linux") {
        assert!(saw_root, "the root mount \"/\" must be present");
    }
}

#[test]
fn disksup_get_disk_info_adds_available_kib() {
    let table = BifTable::new();
    let entries = list_elems(&call0(&table, "disksup", "get_disk_info"));
    assert!(!entries.is_empty());
    for e in &entries {
        let ReprView::Tuple(t) = e.view() else {
            panic!("disk_info entry is a 4-tuple");
        };
        assert_eq!(t.len(), 4, "{{Id, KiBTotal, KiBAvailable, Capacity}}");
        let total = as_int(&t[1]);
        let avail = as_int(&t[2]);
        let cap = as_int(&t[3]);
        assert!((0..=100).contains(&cap), "capacity 0..=100, got {cap}");
        if cfg!(target_os = "linux") {
            assert!(total > 0, "KiBTotal > 0");
            assert!(
                avail >= 0 && avail <= total,
                "0 <= KiBAvailable <= KiBTotal"
            );
        }
    }
}

#[test]
fn disksup_get_disk_info_path_stats_the_root() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let table = BifTable::new();
    let entries = list_elems(&call(
        &table,
        "disksup",
        "get_disk_info",
        &[string_term("/")],
    ));
    assert_eq!(entries.len(), 1, "get_disk_info(\"/\") returns one entry");
    let ReprView::Tuple(t) = entries[0].view() else {
        panic!("4-tuple");
    };
    assert_eq!(string_from_term(&t[0]), "/");
    assert!(as_int(&t[1]) > 0, "root KiBTotal > 0");
}

#[test]
fn disksup_get_disk_info_invalid_path_returns_zeroed_tuple() {
    let table = BifTable::new();
    let entries = list_elems(&call(
        &table,
        "disksup",
        "get_disk_info",
        &[string_term("/no/such/path/really")],
    ));
    // dummy_reply({get_disk_info, Path}) = [{Path, 0, 0, 0}].
    assert_eq!(entries.len(), 1);
    let ReprView::Tuple(t) = entries[0].view() else {
        panic!("4-tuple");
    };
    assert_eq!(string_from_term(&t[0]), "/no/such/path/really");
    assert_eq!(as_int(&t[1]), 0);
    assert_eq!(as_int(&t[2]), 0);
    assert_eq!(as_int(&t[3]), 0);
}

#[test]
fn disksup_config_getters_return_otp_defaults() {
    let table = BifTable::new();
    // disk_space_check_interval default 30 minutes -> 1_800_000 ms.
    assert_eq!(
        as_int(&call0(&table, "disksup", "get_check_interval")),
        1_800_000
    );
    // disk_almost_full_threshold default 0.80 -> round(80) = 80.
    assert_eq!(
        as_int(&call0(&table, "disksup", "get_almost_full_threshold")),
        80
    );
}

#[test]
fn memsup_watermark_and_helper_getters_return_otp_defaults() {
    // These three memsup getters route through os_mon:call(memsup, ...) in OTP;
    // with the default start_memsup=true the noproc handler re-raises rather
    // than answering from dummy_reply, so DREAM must intercept them and serve
    // the OTP default-config integers. Verified against the live OTP 29.0.1
    // oracle: get_sysmem_high_watermark => 80, get_procmem_high_watermark => 5,
    // get_helper_timeout => 30. Without the intercept DREAM would crash with
    // {noproc, {gen_server, call, [memsup, ...]}}.
    let table = BifTable::new();
    // system_memory_high_watermark default 0.80 -> trunc(80.0) = 80.
    assert_eq!(
        as_int(&call0(&table, "memsup", "get_sysmem_high_watermark")),
        80
    );
    // process_memory_high_watermark default 0.05 -> trunc(5.0) = 5.
    assert_eq!(
        as_int(&call0(&table, "memsup", "get_procmem_high_watermark")),
        5
    );
    // memsup_helper_timeout default 30 seconds.
    assert_eq!(as_int(&call0(&table, "memsup", "get_helper_timeout")), 30);
}

#[test]
fn memsup_get_check_interval_returns_otp_default() {
    // OTP `memsup:get_check_interval/0` returns `minutes_to_ms(
    // memory_check_interval)`; the default `memory_check_interval = 1` minute
    // -> 60_000 ms (memsup.erl param_default/1 + minutes_to_ms/1). Verified
    // against the live OTP 29.0.1 oracle (`memsup:get_check_interval =>
    // 60000`). This MFA must be intercepted: os_mon's default env has
    // start_memsup=true, so the real os_mon:call/3 re-raises {noproc,...}
    // rather than answering from dummy_reply when memsup is not running -- the
    // os_mon_callback_probe end-to-end test pins that divergence.
    let table = BifTable::new();
    assert_eq!(
        as_int(&call0(&table, "memsup", "get_check_interval")),
        60_000
    );
}

#[test]
fn running_service_configuration_is_mutable_and_validated() {
    dreamvm_resources::vm_settings::with_current_os_monitor(|state| {
        state.start_config(OsMonitorConfig::default());
    });
    let table = BifTable::new();

    assert_eq!(
        as_atom(&call(
            &table,
            "memsup",
            "set_check_interval",
            &[Term::int(2)],
        )),
        "ok"
    );
    assert_eq!(
        as_int(&call0(&table, "memsup", "get_check_interval")),
        120_000
    );
    assert_eq!(
        as_atom(&call(
            &table,
            "memsup",
            "set_sysmem_high_watermark",
            &[Term::float(0.371)],
        )),
        "ok"
    );
    assert_eq!(
        as_int(&call0(&table, "memsup", "get_sysmem_high_watermark")),
        37
    );
    assert_eq!(
        as_atom(&call(
            &table,
            "disksup",
            "set_check_interval",
            &[Term::tuple(vec![atom_term("second"), Term::int(7)])],
        )),
        "ok"
    );
    assert_eq!(
        as_int(&call0(&table, "disksup", "get_check_interval")),
        7_000
    );
    assert_eq!(
        as_atom(&call(
            &table,
            "disksup",
            "set_almost_full_threshold",
            &[Term::float(0.374)],
        )),
        "ok"
    );
    assert_eq!(
        as_int(&call0(&table, "disksup", "get_almost_full_threshold")),
        37
    );

    let invalid = table
        .lookup("memsup", "set_check_interval", 1)
        .expect("setter registered");
    assert!(table.dispatch(invalid, &[Term::int(0)]).is_err());
}
