//! Differential oracle test for the `counters:*` BIF surface.
//!
//! The committed artifact `tests/oracles/counters_oracle.toml` is a FULL
//! regenerator (ADR 0008): `cargo xtask gen-counters-oracle` drives each
//! entry's `otp_expr` through the pinned OTP (29.0.1) and authors
//! `expected_value` from OTP's actual output. This test is the DREAM side of
//! that contract: it parses the same TOML, maps each entry's `oracle_tag` to
//! the equivalent `BifTable` call sequence (no mocking -- a real
//! `Repr::Resource` backed by `Vec<AtomicI64>`), and asserts DREAM's
//! projection equals the OTP-authored `expected_value`.
//!
//! A counter ref is opaque, so each `oracle_tag` constructs a FRESH ref via
//! `counters:new/2`, mutates it, and projects a deterministic scalar -- the
//! exact shape the matching `otp_expr` evaluates in OTP.
//!
//! Curated carve-outs (read through verbatim, no OTP-authored exact scalar):
//! - `info_*_memory`: `memory` is a representation-dependent byte count; the
//!   test asserts only that it is a non-negative integer (OTP returns an int).
//! - `expected_exception` entries: out-of-range index / non-counter ref raise
//!   `badarg`; the otp_expr harness is value-only.

use dreamvm_bif_erlang::BifTable;
use dreamvm_error::Class;
use dreamvm_term::{ReprOwned, ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}

fn atom_term(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

fn nil() -> Term {
    Term::nil()
}

fn list(elems: Vec<Term>) -> Term {
    let mut acc = nil();
    for e in elems.into_iter().rev() {
        acc = Term::cons(e, acc);
    }
    acc
}

/// `[atomics]` / `[write_concurrency]` / `[]` option list for the given kind.
fn opts(kind: &str) -> Term {
    match kind {
        "atomics" => list(vec![atom_term("atomics")]),
        "write_concurrency" => list(vec![atom_term("write_concurrency")]),
        "default" => nil(),
        other => panic!("unknown counter kind {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// BifTable dispatch
// ---------------------------------------------------------------------------

/// Dispatch a `counters:Fn/arity` call through the real table.
fn call(table: &BifTable, func: &str, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    let bif_ref = table
        .lookup("counters", func, args.len() as u32)
        .unwrap_or_else(|| panic!("counters:{func}/{} not registered", args.len()));
    table.dispatch(bif_ref, args).map(|br| match br {
        dreamvm_error::BifReturn::Term(t) => t,
        dreamvm_error::BifReturn::Trap(_) => unreachable!("non-trapping BIF only"),
        dreamvm_error::BifReturn::ApplyFunCall { .. } => unreachable!("not an HO BIF"),
    })
}

fn new_counter(table: &BifTable, size: i64, kind: &str) -> Term {
    call(table, "new", &[int(size), opts(kind)]).expect("counters:new must succeed")
}

/// Read a cell value as an i64 (a value at the i64 extremes returns as a boxed
/// BigInt -- still the same integer; ADR 0013).
fn get_i64(table: &BifTable, r: &Term, ix: i64) -> i64 {
    match call(table, "get", &[r.clone(), int(ix)])
        .expect("get")
        .into_repr_owned()
    {
        ReprOwned::Int(n) => n,
        ReprOwned::BigInt(n) => num_traits::ToPrimitive::to_i64(&n).expect("fits i64"),
        other => panic!("get returned non-int: {other:?}"),
    }
}

/// Look up a key in a `Repr::Map` term as a Term.
fn map_get(m: &Term, key: &str) -> Option<Term> {
    let ReprView::Map(pairs) = m.view() else {
        return None;
    };
    let k = atom_term(key);
    pairs
        .iter()
        .find(|(pk, _)| *pk == k)
        .map(|(_, v)| v.clone())
}

fn map_count(m: &Term) -> i64 {
    let ReprView::Map(pairs) = m.view() else {
        panic!("info did not return a map");
    };
    pairs.len() as i64
}

// ---------------------------------------------------------------------------
// Oracle file model
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
struct CountersOracleEntry {
    name: String,
    #[allow(dead_code)]
    function: String,
    #[allow(dead_code)]
    arity: u32,
    #[allow(dead_code)]
    args: String,
    oracle_tag: String,
    expected_value: Option<String>,
    expected_exception: Option<String>,
    #[serde(default)]
    curated: bool,
    #[allow(dead_code)]
    #[serde(default)]
    curated_reason: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct CountersOracleProvenance {
    otp_version: String,
}

#[derive(Debug, serde::Deserialize)]
struct CountersOracleFile {
    provenance: CountersOracleProvenance,
    entries: Vec<CountersOracleEntry>,
}

/// What an oracle_tag dispatch projects against DREAM.
enum Projection {
    /// A deterministic scalar (compared against `expected_value`).
    Value(Term),
    /// A `badarg` exception (compared against `expected_exception`).
    Badarg,
    /// The curated `memory` field: assert non-negative integer only.
    NonNegativeMemory(i64),
}

/// Map an entry's `oracle_tag` to the equivalent DREAM call sequence + its
/// projection, mirroring the entry's `otp_expr` exactly.
fn dispatch_by_tag(table: &BifTable, tag: &str) -> Projection {
    // Exception tags: dispatch and assert the call errored with `badarg`.
    let badarg = |res: Result<Term, dreamvm_error::Exception>| -> Projection {
        let err = res.expect_err("expected badarg, got Ok");
        assert_eq!(err.class, Class::Error, "exception class must be error");
        assert_eq!(err.value, atom_term("badarg"), "reason must be bare badarg");
        Projection::Badarg
    };

    match tag {
        // --- new/get cell-starts-zero ---
        "new_atomics_get1" => {
            let r = new_counter(table, 3, "atomics");
            Projection::Value(int(get_i64(table, &r, 1)))
        }
        "new_default_get1" => {
            let r = new_counter(table, 4, "default");
            Projection::Value(int(get_i64(table, &r, 1)))
        }
        "new_wc_get2" => {
            let r = new_counter(table, 3, "write_concurrency");
            Projection::Value(int(get_i64(table, &r, 2)))
        }
        // --- add ---
        "add_accum_atomics" => {
            let r = new_counter(table, 3, "atomics");
            call(table, "add", &[r.clone(), int(1), int(41)]).unwrap();
            call(table, "add", &[r.clone(), int(1), int(1)]).unwrap();
            Projection::Value(int(get_i64(table, &r, 1)))
        }
        "add_other_cell" => {
            let r = new_counter(table, 3, "atomics");
            call(table, "add", &[r.clone(), int(1), int(10)]).unwrap();
            Projection::Value(int(get_i64(table, &r, 2)))
        }
        "add_neg_delta" => {
            let r = new_counter(table, 1, "atomics");
            call(table, "add", &[r.clone(), int(1), int(-5)]).unwrap();
            Projection::Value(int(get_i64(table, &r, 1)))
        }
        "add_accum_wc" => {
            let r = new_counter(table, 2, "write_concurrency");
            call(table, "add", &[r.clone(), int(2), int(99)]).unwrap();
            Projection::Value(int(get_i64(table, &r, 2)))
        }
        // --- sub ---
        "sub_atomics" => {
            let r = new_counter(table, 2, "atomics");
            call(table, "sub", &[r.clone(), int(2), int(7)]).unwrap();
            Projection::Value(int(get_i64(table, &r, 2)))
        }
        "sub_neg_delta" => {
            let r = new_counter(table, 1, "atomics");
            call(table, "put", &[r.clone(), int(1), int(10)]).unwrap();
            call(table, "sub", &[r.clone(), int(1), int(-5)]).unwrap();
            Projection::Value(int(get_i64(table, &r, 1)))
        }
        // --- put ---
        "put_overwrite" => {
            let r = new_counter(table, 1, "atomics");
            call(table, "add", &[r.clone(), int(1), int(42)]).unwrap();
            call(table, "put", &[r.clone(), int(1), int(100)]).unwrap();
            Projection::Value(int(get_i64(table, &r, 1)))
        }
        "put_negative" => {
            let r = new_counter(table, 1, "atomics");
            call(table, "put", &[r.clone(), int(1), int(-123)]).unwrap();
            Projection::Value(int(get_i64(table, &r, 1)))
        }
        // --- wraparound ---
        "wrap_max_atomics" => {
            let r = new_counter(table, 1, "atomics");
            call(table, "put", &[r.clone(), int(1), int(i64::MAX)]).unwrap();
            call(table, "add", &[r.clone(), int(1), int(1)]).unwrap();
            Projection::Value(int(get_i64(table, &r, 1)))
        }
        "wrap_min_atomics" => {
            let r = new_counter(table, 1, "atomics");
            call(table, "put", &[r.clone(), int(1), int(i64::MIN)]).unwrap();
            call(table, "sub", &[r.clone(), int(1), int(1)]).unwrap();
            Projection::Value(int(get_i64(table, &r, 1)))
        }
        "wrap_max_wc" => {
            let r = new_counter(table, 1, "write_concurrency");
            call(table, "put", &[r.clone(), int(1), int(i64::MAX)]).unwrap();
            call(table, "add", &[r.clone(), int(1), int(1)]).unwrap();
            Projection::Value(int(get_i64(table, &r, 1)))
        }
        // --- info: deterministic projections ---
        "info_atomics_size" => {
            let r = new_counter(table, 5, "atomics");
            let info = call(table, "info", &[r]).expect("info");
            Projection::Value(map_get(&info, "size").expect("size key"))
        }
        "info_atomics_keycount" => {
            let r = new_counter(table, 5, "atomics");
            let info = call(table, "info", &[r]).expect("info");
            Projection::Value(int(map_count(&info)))
        }
        "info_atomics_max" => {
            let r = new_counter(table, 5, "atomics");
            let info = call(table, "info", &[r]).expect("info");
            Projection::Value(map_get(&info, "max").expect("max key"))
        }
        "info_atomics_min" => {
            let r = new_counter(table, 5, "atomics");
            let info = call(table, "info", &[r]).expect("info");
            Projection::Value(map_get(&info, "min").expect("min key"))
        }
        "info_wc_size" => {
            let r = new_counter(table, 7, "write_concurrency");
            let info = call(table, "info", &[r]).expect("info");
            Projection::Value(map_get(&info, "size").expect("size key"))
        }
        "info_wc_keycount" => {
            let r = new_counter(table, 5, "write_concurrency");
            let info = call(table, "info", &[r]).expect("info");
            Projection::Value(int(map_count(&info)))
        }
        // --- info: curated memory (non-negative int only) ---
        "info_atomics_memory" => {
            let r = new_counter(table, 5, "atomics");
            let info = call(table, "info", &[r]).expect("info");
            let mem = map_get(&info, "memory").expect("memory key");
            let ReprView::Int(m) = mem.view() else {
                panic!("memory must be an integer")
            };
            Projection::NonNegativeMemory(m)
        }
        "info_wc_memory" => {
            let r = new_counter(table, 5, "write_concurrency");
            let info = call(table, "info", &[r]).expect("info");
            let mem = map_get(&info, "memory").expect("memory key");
            let ReprView::Int(m) = mem.view() else {
                panic!("memory must be an integer")
            };
            Projection::NonNegativeMemory(m)
        }
        // --- exception tags ---
        "oob_get_above" => badarg(call(
            table,
            "get",
            &[new_counter(table, 2, "atomics"), int(3)],
        )),
        "oob_get_zero" => badarg(call(
            table,
            "get",
            &[new_counter(table, 2, "atomics"), int(0)],
        )),
        "oob_add_above" => badarg(call(
            table,
            "add",
            &[new_counter(table, 2, "atomics"), int(3), int(1)],
        )),
        "non_counter_ref" => badarg(call(table, "get", &[atom_term("not_a_ref"), int(1)])),
        other => panic!("unknown oracle_tag {other:?}"),
    }
}

fn parse_expected_int(s: &str, name: &str) -> Term {
    int(s
        .trim()
        .parse::<i64>()
        .unwrap_or_else(|_| panic!("oracle entry {name:?}: expected_value {s:?} is not an i64")))
}

#[test]
fn counters_oracle_passes() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/counters_oracle.toml"
    );
    let toml_text = std::fs::read_to_string(oracle_path).unwrap_or_else(|e| panic!("{e}"));
    let oracle: CountersOracleFile = toml::from_str(&toml_text).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(oracle.provenance.otp_version, "29.0.1");

    let table = BifTable::new();
    let mut checked = 0usize;

    for entry in &oracle.entries {
        let projection = dispatch_by_tag(&table, &entry.oracle_tag);
        checked += 1;

        match projection {
            Projection::Value(got) => {
                let expected_str = entry.expected_value.as_deref().unwrap_or_else(|| {
                    panic!(
                        "entry {:?}: value projection but no expected_value",
                        entry.name
                    )
                });
                let expected = parse_expected_int(expected_str, &entry.name);
                assert_eq!(
                    got, expected,
                    "oracle entry {:?} (tag {:?}): expected {}, got {:?}",
                    entry.name, entry.oracle_tag, expected_str, got
                );
            }
            Projection::Badarg => {
                assert!(
                    entry.expected_exception.as_deref() == Some("badarg"),
                    "entry {:?}: badarg projection but expected_exception != badarg",
                    entry.name
                );
            }
            Projection::NonNegativeMemory(m) => {
                assert!(
                    entry.curated,
                    "entry {:?}: memory projection must be a curated entry",
                    entry.name
                );
                assert!(
                    m >= 0,
                    "oracle entry {:?}: memory must be non-negative, got {m}",
                    entry.name
                );
            }
        }
    }

    assert_eq!(
        checked,
        oracle.entries.len(),
        "every oracle entry must be dispatched"
    );
    eprintln!(
        "{checked}/{} counters oracle entries checked",
        oracle.entries.len()
    );
}
